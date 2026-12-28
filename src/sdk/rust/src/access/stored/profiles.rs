//! Profiles: one sign-in per installation that a person uses.
//!
//! ```text
//! <state>/profiles/
//!   .generation          a number that every change increases
//!   <name>/profile.json  name, API origin, account, cluster
//!   <name>/ca.pem        a copy of the installation's CA certificate
//!   <name>/session.json  the profile's session
//! ```
//!
//! Every change holds an exclusive lock on the `profiles` directory, and every
//! read a shared one.

use super::{
    check_session,
    files::{read_private, write_private, Checked, Lock},
    SessionStore, StoreError, StoredSession,
};
use crate::{link::is_visible, ApiOrigin, ConnectionLink};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};
use uuid::Uuid;

const DEFAULT: &str = "default";
const RECORD: &str = "profile.json";
const CA_CERTIFICATE: &str = "ca.pem";
const SESSION: &str = "session.json";
// No profile name starts with a dot.
const GENERATION: &str = ".generation";
/// The name of the profile that a program with a window used last.
const LAST_USED: &str = ".last-used";
/// A CA certificate bundle is public, but it has a limit all the same.
const MAX_CA_BYTES: u64 = 1024 * 1024;
const MAX_CLUSTER_NAME_CHARS: usize = 64;

/// The name of a profile: 1 to 64 lowercase letters, digits, `-` or `_`,
/// starting with a letter or a digit.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn new(name: &str) -> Result<Self, StoreError> {
        let valid = (1..=64).contains(&name.len())
            && name.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || (index > 0 && matches!(byte, b'-' | b'_'))
            });
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(StoreError::InvalidProfileName)
        }
    }

    /// The profile of a person who names none.
    pub fn default_profile() -> Self {
        Self(DEFAULT.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl FromStr for ProfileName {
    type Err = StoreError;

    fn from_str(name: &str) -> Result<Self, StoreError> {
        Self::new(name)
    }
}

/// One cluster that a person uses, and the account they use it with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    pub name: ProfileName,
    pub origin: ApiOrigin,
    /// The account of the latest sign-in, if the program knew it.
    pub account: Option<Uuid>,
    /// A copy of the PEM CA certificate to trust for an HTTPS origin. Without
    /// it the public authorities are trusted.
    pub ca_certificate: Option<Vec<u8>>,
    /// The person's own name for the cluster.
    pub cluster_name: Option<String>,
    /// The cluster's ID, once a link told it.
    pub installation: Option<Uuid>,
}

impl Profile {
    /// A profile that knows only where the cluster is.
    pub fn new(name: ProfileName, origin: ApiOrigin) -> Self {
        Self {
            name,
            origin,
            account: None,
            ca_certificate: None,
            cluster_name: None,
            installation: None,
        }
    }

    /// The person's own name for the cluster, or else the profile's name.
    pub fn title(&self) -> &str {
        self.cluster_name.as_deref().unwrap_or(self.name.as_str())
    }

    /// Whether the link leads to where this profile already goes.
    fn agrees_with(&self, link: &ConnectionLink) -> bool {
        link.addresses().contains(&self.origin)
            && link.trusts_the_same(self.ca_certificate.as_deref())
    }
}

/// What [`ProfileStore::connect`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Connected {
    /// The cluster is new on this computer.
    Added(ProfileName),
    /// The cluster was saved with this address and certificate. Its session
    /// stays.
    Unchanged(ProfileName),
    /// The cluster has another address or certificate now, and its session is
    /// gone.
    Updated(ProfileName),
}

impl Connected {
    pub fn name(&self) -> &ProfileName {
        match self {
            Self::Added(name) | Self::Unchanged(name) | Self::Updated(name) => name,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    name: String,
    origin: String,
    account: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cluster_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installation: Option<Uuid>,
}

/// The profiles of one user. Clones are cheap and refer to the same files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileStore {
    root: PathBuf,
}

impl ProfileStore {
    /// Keep profiles in a directory of your own, for example in tests.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The profiles that first-party programs share. The first call moves a
    /// session from the single session file of earlier versions into the
    /// profile `default`.
    pub fn shared() -> Result<Self, StoreError> {
        let state = state_directory()?;
        let store = Self::new(state.join("profiles"));
        store.import_session(&state.join(SESSION))?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn lock(&self, exclusive: bool) -> Result<Option<Lock>, StoreError> {
        let otherwise = if exclusive {
            StoreError::UnwritableProfile
        } else {
            StoreError::UnreadableProfile
        };
        Lock::directory(&self.root, exclusive, otherwise)
    }

    fn directory(&self, name: &ProfileName) -> PathBuf {
        self.root.join(name.as_str())
    }

    /// The session of a profile. Saving one creates the profile if there is
    /// none, with the session's origin.
    pub fn session(&self, name: &ProfileName) -> SessionStore {
        SessionStore {
            path: self.directory(name).join(SESSION),
            profile: Some((self.clone(), name.clone())),
        }
    }

    /// A number that grows with every change that any program makes to these
    /// profiles or their sessions. Poll it to notice another program's
    /// sign-in or sign-out: it is one small file read.
    pub fn generation(&self) -> Result<u64, StoreError> {
        match read_private(&self.root.join(GENERATION), Checked::Directory) {
            Ok(text) => text
                .trim()
                .parse()
                .map_err(|_| StoreError::UnreadableProfile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(_) => Err(StoreError::UnreadableProfile),
        }
    }

    /// Record a change. The caller holds the exclusive lock.
    pub(super) fn bump(&self) -> Result<(), StoreError> {
        let next = self.generation()?.wrapping_add(1);
        write_private(&self.root.join(GENERATION), next.to_string().as_bytes())
            .map_err(|_| StoreError::UnwritableProfile)
    }

    /// The profile that a program with a window, such as the Console, used
    /// last. `None` when there is none, or it is no longer saved. One that cannot
    /// be read is still named, so that the program says so instead of using
    /// another. The command line tool does not look at it: it keeps to
    /// `default`.
    pub fn last_used(&self) -> Option<ProfileName> {
        let text = read_private(&self.root.join(LAST_USED), Checked::Directory).ok()?;
        let name = ProfileName::new(text.trim()).ok()?;
        let removed = matches!(self.get(&name), Ok(None));
        (!removed).then_some(name)
    }

    /// Record the profile in use for the next start. This is not a change to
    /// the profiles, so [`Self::generation`] stays the same.
    pub fn set_last_used(&self, name: &ProfileName) -> Result<(), StoreError> {
        let _lock = self.lock(true)?;
        write_private(&self.root.join(LAST_USED), name.as_str().as_bytes())
            .map_err(|_| StoreError::UnwritableProfile)
    }

    /// Every profile, by name. A directory without a record yet is left out.
    pub fn list(&self) -> Result<Vec<Profile>, StoreError> {
        let _lock = self.lock(false)?;
        self.read_all()
    }

    /// Every profile that can be read, by name. One that is damaged does not
    /// hide the others, as it does in [`Self::list`]. This is for showing
    /// them, not for finding out that something is not saved.
    pub fn readable(&self) -> Vec<Profile> {
        let Ok(_lock) = self.lock(false) else {
            return Vec::new();
        };
        let names = self.names().unwrap_or_default();
        let read = |name| self.read(name).ok().flatten();
        names.iter().filter_map(read).collect()
    }

    fn read_all(&self) -> Result<Vec<Profile>, StoreError> {
        let names = self.names()?;
        let read = |name| self.read(name).transpose();
        names.iter().filter_map(read).collect()
    }

    /// The names of the directories that can hold a profile, in order.
    fn names(&self) -> Result<Vec<ProfileName>, StoreError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| StoreError::UnreadableProfile)?;
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            names.extend(name.to_str().and_then(|name| ProfileName::new(name).ok()));
        }
        names.sort();
        Ok(names)
    }

    pub fn get(&self, name: &ProfileName) -> Result<Option<Profile>, StoreError> {
        let _lock = self.lock(false)?;
        self.read(name)
    }

    fn read(&self, name: &ProfileName) -> Result<Option<Profile>, StoreError> {
        let directory = self.directory(name);
        let text = match read_private(&directory.join(RECORD), Checked::Directory) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        let record: Record =
            serde_json::from_str(&text).map_err(|_| StoreError::UnreadableProfile)?;
        let origin = record
            .origin
            .parse()
            .ok()
            .and_then(|url| ApiOrigin::new(url).ok())
            .filter(|_| record.version == 1 && record.name == name.as_str())
            .ok_or(StoreError::UnreadableProfile)?;
        let ca_certificate = match fs::File::open(directory.join(CA_CERTIFICATE)) {
            Ok(file) => {
                let mut bytes = Vec::new();
                io::Read::read_to_end(&mut io::Read::take(file, MAX_CA_BYTES), &mut bytes)
                    .map_err(|_| StoreError::UnreadableProfile)?;
                Some(bytes)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(StoreError::UnreadableProfile),
        };
        Ok(Some(Profile {
            name: name.clone(),
            origin,
            account: record.account,
            ca_certificate,
            cluster_name: record.cluster_name,
            installation: record.installation,
        }))
    }

    /// Create a profile or replace its record and CA certificate. Its session
    /// stays; one for another origin no longer loads.
    pub fn save(&self, profile: &Profile) -> Result<(), StoreError> {
        let _lock = self.lock(true)?;
        self.write(profile)?;
        self.bump()
    }

    /// Save the session of a sign-in, with where it went and what it trusted.
    /// The profile keeps the name and ID of its cluster while the address
    /// stays the same.
    pub fn signed_in(
        &self,
        name: &ProfileName,
        origin: &ApiOrigin,
        account: Uuid,
        ca_certificate: Option<Vec<u8>>,
        token: &str,
    ) -> Result<(), StoreError> {
        check_session(token)?;
        // One lock for both: a session never lands beside a certificate that
        // another program saved in between.
        let _lock = self.lock(true)?;
        self.forget_session(name)?;
        let saved = self.read(name)?.filter(|saved| saved.origin == *origin);
        self.write(&Profile {
            account: Some(account),
            ca_certificate,
            ..saved.unwrap_or_else(|| Profile::new(name.clone(), origin.clone()))
        })?;
        self.session(name).write(origin, token)?;
        self.bump()
    }

    /// The session goes before the address or certificate changes: it must not
    /// survive beside the new ones if that ends halfway. The caller holds the
    /// exclusive lock.
    fn forget_session(&self, name: &ProfileName) -> Result<(), StoreError> {
        match fs::remove_file(self.directory(name).join(SESSION)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(StoreError::UnremovableSession)
            }
            _ => Ok(()),
        }
    }

    /// The profiles of the link's cluster: those with its ID, and those of
    /// before links that already go where it leads.
    pub fn known(&self, link: &ConnectionLink) -> Result<Vec<Profile>, StoreError> {
        let _lock = self.lock(false)?;
        Ok(of_cluster(self.read_all()?, link))
    }

    /// Save the link's cluster, reached at `origin`, under the person's name
    /// for it or else its own. A cluster that is saved already is not saved
    /// twice. When the link gives it another address or certificate, the
    /// caller must have asked the person first and pass `replace`; its
    /// session is then deleted, so that it never goes to the new place.
    pub fn connect(
        &self,
        link: &ConnectionLink,
        origin: &ApiOrigin,
        cluster_name: Option<&str>,
        replace: bool,
    ) -> Result<Connected, StoreError> {
        let _lock = self.lock(true)?;
        let all = self.read_all()?;
        let known = of_cluster(all.clone(), link);
        let taken = |wanted: &str| {
            all.iter()
                .filter(|other| known.iter().all(|known| known.name != other.name))
                .any(|other| other.title().to_lowercase() == wanted.to_lowercase())
        };
        let chosen = match cluster_name {
            Some(name) => {
                let name = name.trim();
                if !(1..=MAX_CLUSTER_NAME_CHARS).contains(&name.chars().count())
                    || !name.chars().all(is_visible)
                {
                    return Err(StoreError::InvalidClusterName);
                }
                Some(name.to_owned())
            }
            None => None,
        };
        if chosen.as_deref().is_some_and(taken) {
            return Err(StoreError::ClusterNameTaken);
        }
        let own_name: String = link.name().chars().take(MAX_CLUSTER_NAME_CHARS).collect();
        let own_name = own_name.trim().to_owned();
        let Some(first) = known.first() else {
            let title = chosen.unwrap_or(own_name);
            if taken(&title) {
                return Err(StoreError::ClusterNameTaken);
            }
            let name = self.free_name(&title);
            self.write(&Profile {
                ca_certificate: link.ca_certificate(),
                cluster_name: Some(title),
                installation: Some(link.installation()),
                ..Profile::new(name.clone(), origin.clone())
            })?;
            self.bump()?;
            return Ok(Connected::Added(name));
        };
        let changed = |profile: &Profile| is_moved(&known, profile, link, origin);
        let moved = known.iter().any(changed);
        if moved && !replace {
            return Err(StoreError::ClusterChanged);
        }
        for profile in &known {
            let mut next = profile.clone();
            next.installation = Some(link.installation());
            next.cluster_name = chosen
                .clone()
                .or(next.cluster_name)
                .or_else(|| (!taken(&own_name)).then(|| own_name.clone()));
            if changed(profile) {
                self.forget_session(&profile.name)?;
                next.origin = origin.clone();
                next.ca_certificate = link.ca_certificate();
            }
            self.write(&next)?;
        }
        self.bump()?;
        let name = first.name.clone();
        Ok(if moved {
            Connected::Updated(name)
        } else {
            Connected::Unchanged(name)
        })
    }

    /// A profile name that resembles the title and is not in use. The caller
    /// holds the exclusive lock.
    fn free_name(&self, title: &str) -> ProfileName {
        let words: Vec<_> = title
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        let mut base = words.join("-");
        base.truncate(48);
        let base = match base.trim_end_matches('-') {
            "" => "cluster",
            base => base,
        };
        (1..)
            .map(|number| match number {
                1 => base.to_owned(),
                number => format!("{base}-{number}"),
            })
            .map(ProfileName)
            // The CLI uses `default` when a person names no profile.
            .find(|name| name.as_str() != DEFAULT && !self.directory(name).exists())
            .expect("a free number")
    }

    fn write(&self, profile: &Profile) -> Result<(), StoreError> {
        let directory = self.directory(&profile.name);
        let failed = |_| StoreError::UnwritableProfile;
        let record = serde_json::to_vec_pretty(&Record {
            version: 1,
            name: profile.name.to_string(),
            origin: profile.origin.to_string(),
            account: profile.account,
            cluster_name: profile.cluster_name.clone(),
            installation: profile.installation,
        })
        .map_err(|_| StoreError::UnwritableProfile)?;
        match &profile.ca_certificate {
            Some(pem) => write_private(&directory.join(CA_CERTIFICATE), pem).map_err(failed)?,
            None => match fs::remove_file(directory.join(CA_CERTIFICATE)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            },
        }
        write_private(&directory.join(RECORD), &record).map_err(failed)
    }

    /// Give a profile whose session is being saved a record, if it has none.
    /// The caller holds the exclusive lock.
    pub(super) fn ensure(&self, name: &ProfileName, origin: &ApiOrigin) -> Result<(), StoreError> {
        if self.read(name)?.is_none() {
            self.write(&Profile::new(name.clone(), origin.clone()))?;
        }
        Ok(())
    }

    /// Delete a profile with its session. Sign the session out first: this
    /// only forgets it. Returns whether there was a profile.
    pub fn remove(&self, name: &ProfileName) -> Result<bool, StoreError> {
        let _lock = self.lock(true)?;
        let directory = self.directory(name);
        // Out of sight in one step, so that a reader never sees half of it.
        let removed = self.root.join(format!(".removed-{}", Uuid::new_v4()));
        match fs::rename(&directory, &removed) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => return Err(StoreError::UnwritableProfile),
        }
        fs::remove_dir_all(&removed).map_err(|_| StoreError::UnwritableProfile)?;
        self.bump()?;
        Ok(true)
    }

    /// Move the session from the single session file of earlier versions into
    /// the profile `default`, once: only while that profile does not exist. A
    /// file that is not a valid session stays where it is. Returns whether a
    /// session moved.
    pub fn import_session(&self, file: &Path) -> Result<bool, StoreError> {
        let name = ProfileName::default_profile();
        let directory = self.directory(&name);
        // Most calls find nothing to do, and need no lock for that.
        if !file.exists() || directory.exists() {
            return Ok(false);
        }
        let _lock = self.lock(true)?;
        if directory.exists() {
            return Ok(false);
        }
        let Ok(text) = read_private(file, Checked::Directory) else {
            return Ok(false);
        };
        let Some(origin) = StoredSession::parse(&text)
            .ok()
            .and_then(|(origin, _)| ApiOrigin::new(origin.parse().ok()?).ok())
        else {
            return Ok(false);
        };
        self.write(&Profile::new(name.clone(), origin))?;
        // The state directory and the profiles share a file system, so the
        // session moves in one step with its permissions.
        fs::rename(file, directory.join(SESSION)).map_err(|_| StoreError::UnwritableProfile)?;
        self.bump()?;
        Ok(true)
    }
}

/// Those of the link's [`ProfileStore::known`] profiles that get another
/// address or certificate when the link is used at `origin`. The person must
/// agree to that before [`ProfileStore::connect`] replaces them.
pub fn moved_by<'a>(
    known: &'a [Profile],
    link: &ConnectionLink,
    origin: &ApiOrigin,
) -> Vec<&'a Profile> {
    known
        .iter()
        .filter(|profile| is_moved(known, profile, link, origin))
        .collect()
}

/// The first one is the one to use from here, and its address was asked first.
/// When another one answered, the saved one no longer works.
fn is_moved(
    known: &[Profile],
    profile: &Profile,
    link: &ConnectionLink,
    origin: &ApiOrigin,
) -> bool {
    let first = known
        .first()
        .is_some_and(|first| first.name == profile.name);
    !profile.agrees_with(link) || (first && profile.origin != *origin)
}

fn of_cluster(mut profiles: Vec<Profile>, link: &ConnectionLink) -> Vec<Profile> {
    profiles.retain(|profile| match profile.installation {
        Some(id) => id == link.installation(),
        None => profile.agrees_with(link),
    });
    profiles
}

/// Where first-party programs keep their state. This only names the directory:
/// it makes and moves nothing.
pub fn state_directory() -> Result<PathBuf, StoreError> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(StoreError::NoHome)?;
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Canaveral Core/state")
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".local/state"))
            .join("canaveral-core")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_credential, CredentialKind, Credentials};

    fn origin(text: &str) -> ApiOrigin {
        ApiOrigin::new(text.parse().unwrap()).unwrap()
    }

    fn token() -> String {
        generate_credential(CredentialKind::Session)
            .unwrap()
            .expose()
            .to_owned()
    }

    #[test]
    fn profile_names_are_safe_file_names() {
        for name in ["default", "prod", "a", "staging-2", "eu_west"] {
            assert_eq!(ProfileName::new(name).unwrap().as_str(), name);
        }
        for name in [
            "",
            "-a",
            "_a",
            "Prod",
            "a/b",
            "..",
            ".hidden",
            "a b",
            &"a".repeat(65),
        ] {
            assert_eq!(ProfileName::new(name), Err(StoreError::InvalidProfileName));
        }
    }

    #[test]
    fn profiles_keep_their_origin_account_certificate_and_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        assert_eq!(store.list(), Ok(Vec::new()));
        assert_eq!(store.generation(), Ok(0));

        let prod = Profile {
            account: Some(Uuid::from_u128(7)),
            ca_certificate: Some(b"-----BEGIN CERTIFICATE-----\n".to_vec()),
            ..Profile::new(
                ProfileName::new("prod").unwrap(),
                origin("https://canaveral.example"),
            )
        };
        store.save(&prod).unwrap();
        assert_eq!(store.generation(), Ok(1));
        let local = ProfileName::new("local").unwrap();
        let here = origin("http://127.0.0.1:8080");
        let session = token();
        store.session(&local).save(&here, &session).unwrap();
        assert_eq!(store.generation(), Ok(2));

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, local);
        assert_eq!(listed[0].origin, here);
        assert_eq!(listed[1], prod);
        assert_eq!(
            store.session(&local).load(&here),
            Ok(Credentials::bearer(session).unwrap())
        );
        assert_eq!(
            store.session(&prod.name).load(&prod.origin),
            Err(StoreError::NotSignedIn)
        );

        // Without its certificate the record keeps the rest.
        let plain = Profile {
            ca_certificate: None,
            ..prod.clone()
        };
        store.save(&plain).unwrap();
        assert_eq!(store.get(&prod.name), Ok(Some(plain)));

        assert_eq!(store.remove(&local), Ok(true));
        assert_eq!(store.remove(&local), Ok(false));
        assert_eq!(store.get(&local), Ok(None));
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.generation(), Ok(4));
    }

    fn link(id: u128, address: &str, authority: u8) -> ConnectionLink {
        let text = format!(
            "canaveral://connect?v=1&id={}&name=Home+lab&at={address}&ca={}&until=1800000001",
            Uuid::from_u128(id),
            ["AAAA", "BBBB"][usize::from(authority)],
        );
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        ConnectionLink::parse(&text, now).unwrap()
    }

    #[test]
    fn a_link_that_moves_a_saved_cluster_never_takes_its_session_along() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let old = "https://192.0.2.1:8443";
        let new = "https://192.0.2.2:8443";
        let first = link(1, old, 0);
        let connect = |link: &ConnectionLink, replace| {
            store.connect(link, &link.addresses()[0], None, replace)
        };
        let name = ProfileName::new("home-lab").unwrap();
        assert_eq!(connect(&first, false), Ok(Connected::Added(name.clone())));
        let session = store.session(&name);
        session.save(&origin(old), &token()).unwrap();
        assert_eq!(
            connect(&first, false),
            Ok(Connected::Unchanged(name.clone()))
        );
        assert!(session.load(&origin(old)).is_ok());

        // Another address, and the same address with another authority.
        for changed in [link(1, new, 0), link(1, old, 1)] {
            let before = store.get(&name).unwrap();
            session
                .save(&before.as_ref().unwrap().origin, &token())
                .unwrap();
            assert_eq!(connect(&changed, false), Err(StoreError::ClusterChanged));
            assert_eq!(store.get(&name).unwrap(), before);
            assert!(session.path().exists());

            assert_eq!(
                connect(&changed, true),
                Ok(Connected::Updated(name.clone()))
            );
            assert!(!session.path().exists());
            let after = store.get(&name).unwrap().unwrap();
            assert_eq!(after.origin, changed.addresses()[0]);
            assert_eq!(after.ca_certificate, changed.ca_certificate());
            assert_eq!(after.title(), "Home lab");
        }
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn a_link_moves_a_cluster_off_an_address_that_no_longer_answers() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let gone = "https://192.0.2.1:8443";
        let link = link(1, &format!("{gone}&at=https://192.0.2.2:8443"), 0);
        let [first, second] = link.addresses() else {
            panic!("two addresses");
        };
        let name = ProfileName::new("home-lab").unwrap();
        store.connect(&link, first, None, false).unwrap();
        store.session(&name).save(first, &token()).unwrap();

        // Only the second one answers, though the link still lists the first.
        assert_eq!(
            store.connect(&link, second, None, false),
            Err(StoreError::ClusterChanged)
        );
        assert_eq!(
            store.connect(&link, second, None, true),
            Ok(Connected::Updated(name.clone()))
        );
        assert_eq!(store.get(&name).unwrap().unwrap().origin, *second);
        assert!(!store.session(&name).path().exists());
    }

    #[test]
    fn a_second_cluster_with_a_known_name_needs_another_one() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let connect = |id, name| {
            let link = link(id, &format!("https://192.0.2.{id}"), 0);
            store.connect(&link, &link.addresses()[0], name, true)
        };
        connect(1, None).unwrap();
        assert_eq!(connect(2, None), Err(StoreError::ClusterNameTaken));
        assert_eq!(
            connect(2, Some("home LAB")),
            Err(StoreError::ClusterNameTaken)
        );
        assert_eq!(
            connect(2, Some("a\u{202e}b")),
            Err(StoreError::InvalidClusterName)
        );
        for (id, name, profile) in [
            (2, "Home: lab", "home-lab-2"),
            (3, "Default", "default-2"),
            (4, "家", "cluster"),
        ] {
            let connected = connect(id, Some(name)).unwrap();
            assert_eq!(connected.name().as_str(), profile);
        }
    }

    #[test]
    fn a_profile_from_before_links_learns_its_cluster_and_stays_signed_in() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let name = ProfileName::new("lab").unwrap();
        let link = link(1, "https://192.0.2.1:8443", 0);
        let here = link.addresses()[0].clone();
        let sign_in = |account| {
            let account = Uuid::from_u128(account);
            store
                .signed_in(&name, &here, account, link.ca_certificate(), &token())
                .unwrap();
            assert!(store.session(&name).load(&here).is_ok());
        };
        sign_in(7);
        assert_eq!(
            store.connect(&link, &here, None, false),
            Ok(Connected::Unchanged(name.clone()))
        );
        assert!(store.session(&name).load(&here).is_ok());

        // A later sign-in keeps what the link told.
        sign_in(8);
        let saved = store.get(&name).unwrap().unwrap();
        assert_eq!(saved.account, Some(Uuid::from_u128(8)));
        assert_eq!(saved.installation, Some(Uuid::from_u128(1)));
        assert_eq!(saved.title(), "Home lab");
        // At another address it is another cluster.
        let elsewhere = origin("https://192.0.2.9");
        store
            .signed_in(&name, &elsewhere, Uuid::nil(), None, &token())
            .unwrap();
        assert_eq!(store.get(&name).unwrap().unwrap().installation, None);
    }

    #[test]
    fn a_sign_out_in_one_program_keeps_the_newer_session_of_another() {
        let directory = tempfile::tempdir().unwrap();
        let first = ProfileStore::new(directory.path().join("profiles"));
        let second = first.clone();
        let name = ProfileName::default_profile();
        let here = origin("http://127.0.0.1:8080");

        first.session(&name).save(&here, &token()).unwrap();
        let signed_out = first.session(&name).load(&here).unwrap();
        let seen = first.generation().unwrap();
        let newer = token();
        second.session(&name).save(&here, &newer).unwrap();
        assert!(first.generation().unwrap() > seen);

        assert_eq!(first.session(&name).forget(&signed_out), Ok(false));
        assert_eq!(
            first.session(&name).load(&here),
            Ok(Credentials::bearer(newer).unwrap())
        );
    }

    #[test]
    fn changes_wait_for_each_other() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let here = origin("http://127.0.0.1:8080");
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let store = store.clone();
                let here = here.clone();
                std::thread::spawn(move || {
                    let name = ProfileName::new(&format!("p{index}")).unwrap();
                    for _ in 0..5 {
                        store.session(&name).save(&here, &token()).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // Every change counted once: none read the generation while another
        // wrote it. Each first save also wrote its record.
        assert_eq!(store.generation(), Ok(40));
        assert_eq!(store.list().unwrap().len(), 8);
    }

    #[test]
    fn a_damaged_profile_does_not_hide_the_others() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        let [broken, work] = ["broken", "work"].map(|name| ProfileName::new(name).unwrap());
        for name in [&broken, &work] {
            store
                .save(&Profile::new(name.clone(), origin("http://127.0.0.1:9")))
                .unwrap();
        }
        fs::write(directory.path().join("profiles/broken/profile.json"), "{").unwrap();
        let names: Vec<_> = store.readable().into_iter().map(|it| it.name).collect();
        assert_eq!(names, [work]);
        assert!(store.list().is_err());
        assert!(store.get(&broken).is_err());
    }

    #[test]
    fn the_last_used_profile_is_one_that_is_still_saved() {
        let directory = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(directory.path().join("profiles"));
        assert_eq!(store.last_used(), None);
        let work = ProfileName::new("work").unwrap();
        store
            .save(&Profile::new(work.clone(), origin("http://127.0.0.1:9")))
            .unwrap();
        let generation = store.generation();
        store.set_last_used(&work).unwrap();
        assert_eq!(store.last_used(), Some(work.clone()));
        // Another program that watches the profiles has nothing to do.
        assert_eq!(store.generation(), generation);
        assert_eq!(store.list().unwrap().len(), 1);

        let record = directory.path().join("profiles/work/profile.json");
        fs::write(record, "{").unwrap();
        assert_eq!(store.last_used(), Some(work.clone()));

        store.remove(&work).unwrap();
        assert_eq!(store.last_used(), None);
        fs::write(directory.path().join("profiles/.last-used"), "../work").unwrap();
        assert_eq!(store.last_used(), None);
    }

    #[test]
    fn the_single_session_file_moves_into_the_default_profile_once() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        let legacy = state.join("session.json");
        let here = origin("http://127.0.0.1:8080");
        let session = token();
        SessionStore::new(legacy.clone())
            .save(&here, &session)
            .unwrap();

        let store = ProfileStore::new(state.join("profiles"));
        assert_eq!(store.import_session(&legacy), Ok(true));
        assert!(!legacy.exists());
        let default = ProfileName::default_profile();
        assert_eq!(store.get(&default).unwrap().unwrap().origin, here);
        assert_eq!(
            store.session(&default).load(&here),
            Ok(Credentials::bearer(session).unwrap())
        );

        // A file that an older program writes later does not replace it.
        SessionStore::new(legacy.clone())
            .save(&here, &token())
            .unwrap();
        assert_eq!(store.import_session(&legacy), Ok(false));
        assert!(legacy.exists());

        // An invalid file stays where it is.
        let other = ProfileStore::new(directory.path().join("other"));
        fs::write(directory.path().join("broken.json"), b"{}").unwrap();
        assert_eq!(
            other.import_session(&directory.path().join("broken.json")),
            Ok(false)
        );
        assert_eq!(other.list(), Ok(Vec::new()));
    }
}
