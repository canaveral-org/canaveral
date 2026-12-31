//! Encrypted backups of a cluster's own state, made while it runs.
//!
//! A cluster with one control node keeps everything it knows on that node:
//! services, volumes, sign-ins and certificates. Every few minutes the node
//! writes them to one file that only the owner's recovery key opens, and
//! copies it to a second folder when one is set. [`restore`] turns such a
//! file into the state of a new machine.

pub(crate) mod copies;
mod restore;
mod sealed;

pub(crate) use restore::{Restore, hold, refuse_unfinished};

use crate::{node_enrolment::mesh, private_file};
use canaveral_domain::{Actor, BackupKeyRequest, Query, QueryKind, Store, View};
use canaveral_store::{
    STATE_FORMAT_VERSION, SqliteStore,
    backup::{BackupError, BackupImage, read_stopped},
};
use sealed::{Header, Sealer};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::watch;
use zeroize::Zeroizing;

/// Where the node keeps its backups, in its state directory.
const DIRECTORY: &str = "backups";
const SUFFIX: &str = ".canaveral-backup";
const STORE: &str = "store/state.sqlite3";
/// Work in progress in a folder of backups.
const IMAGE: &str = ".image-";
const PARTIAL: &str = ".partial-";
/// Room that a backup leaves to the store and everything else on the disk.
const LEFT_FREE: u64 = 256 << 20;
/// The same for a copy on another machine. A control node with a host role
/// looks for that too, while it may be making a backup.
const FETCHED: &str = ".fetched-";
pub(crate) const DEFAULT_MINUTES: u64 = 15;
/// How often to look whether a backup is due.
const CHECK: Duration = Duration::from_secs(20);
/// The newest backups to keep, besides the last one of each day.
const RECENT: usize = 4;
const DAYS: u64 = 7;
const DAY: u64 = 24 * 60 * 60;
/// A backup dated later than this many seconds from now was made while the
/// clock was wrong. It must not pass for the newest one.
const AHEAD: u64 = 300;

/// The files a control node cannot be rebuilt without, besides its store.
const IDENTITY: [&str; 3] = [
    "identity.json",
    "control-ca.json",
    crate::node_enrolment::BOOTSTRAP_FILE,
];
/// Files a control node has only with a local host role or a mesh.
const OPTIONAL: [&str; 2] = [crate::node_enrolment::MEMBER_FILE, mesh::KEY_FILE];
/// The keys that seal the certificates of hostnames and the secrets of
/// projects. Without its key, what the state holds of them can't be read.
/// Their paths are settings. A restore puts them at the default ones.
const WRAPPING_KEYS: [&str; 2] = ["hostname-wrapping-key", SECRETS_KEY];
const SECRETS_KEY: &str = "service-secrets-wrapping-key";
const PREVIOUS_SECRETS_KEY: &str = "previous-service-secrets-wrapping-key";

/// The first part of the encrypted content: what follows, in order.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Contents {
    state: BackupImage,
    files: Vec<Part>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Part {
    name: String,
    size: u64,
}

pub(crate) struct Settings {
    pub(crate) state: PathBuf,
    /// In the order of [`WRAPPING_KEYS`].
    pub(crate) wrapping_keys: [PathBuf; 2],
    /// A second place for every backup, such as a mounted disk.
    pub(crate) folder: Option<PathBuf>,
    pub(crate) every: Duration,
}

/// What `canaverald status --local` says about backups.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    /// When the newest backup was made, in seconds since 1970.
    pub(crate) last_backup_at: Option<u64>,
    /// When the newest backup that another machine of the cluster also has
    /// was made.
    #[serde(default)]
    pub(crate) last_copy_at: Option<u64>,
    /// Why the last attempt made none, or left it out of the folder.
    pub(crate) problem: Option<String>,
}

type Files = Vec<(String, Zeroizing<Vec<u8>>)>;

/// Read the node's own files. They change rarely: at an enrolment, and when
/// a certificate or the mesh key is replaced.
fn node_files(settings: &Settings) -> io::Result<Files> {
    let read = |name: &str, path: &Path| -> io::Result<_> {
        let mut file = private_file::open_private(path, false)?;
        let mut bytes = Zeroizing::new(Vec::new());
        io::Read::read_to_end(&mut file, &mut bytes)?;
        Ok((name.to_owned(), bytes))
    };
    let mut files = Files::new();
    for name in IDENTITY {
        files.push(read(name, &settings.state.join(name))?);
    }
    let optional = OPTIONAL
        .into_iter()
        .map(|name| (name, settings.state.join(name)))
        .chain(
            WRAPPING_KEYS
                .into_iter()
                .zip(settings.wrapping_keys.clone())
                .take(1),
        );
    for (name, path) in optional {
        match read(name, &path) {
            Ok(file) => files.push(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(files)
}

fn secrets_query() -> Query {
    Query {
        actor: Actor::Internal,
        at: 0,
        kind: QueryKind::SecretsBackupKeys,
    }
}

fn missing_key(name: &str, values: u64) -> String {
    let kind = if name == PREVIOUS_SECRETS_KEY {
        "previous"
    } else {
        "current"
    };
    let subject = if values == 1 {
        "value needs"
    } else {
        "values need"
    };
    format!(
        "The {kind} project secrets key is missing or unreadable. {values} secret {subject} re-entry if the key cannot be recovered."
    )
}

fn project_keys(view: View, path: &Path, files: &mut Files) -> Result<Option<String>, String> {
    let View::SecretsBackupKeys(keys) = view else {
        return Err("could not read the project secrets in the backup".into());
    };
    Ok([SECRETS_KEY, PREVIOUS_SECRETS_KEY]
        .into_iter()
        .zip(keys)
        .filter_map(
            |(name, (id, values))| match crate::service_secrets::backup_key(path, id) {
                Some(bytes) => {
                    files.push((name.into(), bytes));
                    None
                }
                None => Some(missing_key(name, values)),
            },
        )
        .reduce(|first, second| format!("{first}; {second}")))
}

fn describe(error: BackupError) -> String {
    match error {
        BackupError::RecoveryKeyUnregistered => {
            "no recovery key is registered; run `canaveral recovery-key create`".into()
        }
        BackupError::SeveralControlNodes => {
            "this cluster has more than one control node; backups cover only one so far".into()
        }
        error => format!("could not read the state: {error}"),
    }
}

/// Refuse to write `size` bytes of a backup when they could fill the disk. The
/// store stops when it can't write, and no backup is worth that.
fn refuse_without_room(size: u64, free: u64) -> Result<(), String> {
    let needed = size.saturating_add(LEFT_FREE);
    if free >= needed {
        return Ok(());
    }
    Err(format!(
        "a backup needs {} MB of free disk space and there are {} MB; free some space",
        needed.div_ceil(1_000_000),
        free / 1_000_000
    ))
}

fn free(directory: &Path) -> io::Result<u64> {
    let disk = rustix::fs::statvfs(directory)?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

/// The size of the store on disk.
fn store_size(state: &Path) -> io::Result<u64> {
    let store = state.join(STORE);
    let mut size = fs::metadata(&store)?.len();
    let mut log = store.into_os_string();
    log.push("-wal");
    match fs::metadata(log) {
        Ok(log) => size += log.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    Ok(size)
}

/// Make one backup and return when it was made.
async fn create(
    store: &SqliteStore,
    settings: &Settings,
    at: u64,
) -> Result<(PathBuf, Option<String>), String> {
    let failed = |error: io::Error| format!("could not write the backup: {error}");
    let directory = settings.state.join(DIRECTORY);
    private_file::private_state_dir(&directory).map_err(failed)?;
    // For a moment there are two more copies of the state: the image, and the
    // encrypted file made from it.
    let size = store_size(&settings.state).map_err(failed)?;
    refuse_without_room(size.saturating_mul(2), free(&directory).map_err(failed)?)?;
    if mesh::IdentityFile::pending(&settings.state).map_err(|error| error.to_string())? {
        return Err("a new mesh key is not published yet; trying again soon".into());
    }
    // The store is read last. A roster in the node's files is then never
    // newer than the state, and an unchanged second read shows that both
    // belong together.
    let mut files = node_files(settings).map_err(failed)?;
    let scratch = tempfile::Builder::new()
        .prefix(IMAGE)
        .tempdir_in(&directory)
        .map_err(failed)?;
    let image = scratch.path().join("state.sqlite3");
    let state = store
        .write_backup_image(image.clone())
        .await
        .map_err(describe)?;
    if node_files(settings).map_err(failed)? != files {
        return Err("the node's own files changed; trying again soon".into());
    }
    // Read the exact backup image. A rotation after the copy can make a
    // requested key unavailable, but can never substitute a different key.
    let view = read_stopped(image.clone(), state.identity, secrets_query())
        .await
        .map_err(describe)?;
    let warning = project_keys(view, &settings.wrapping_keys[1], &mut files)?;
    tokio::task::spawn_blocking(move || {
        let path = directory.join(name(at));
        let mut out = partial(&directory, PARTIAL)?;
        seal(&mut out, &state, files, &image, at)?;
        drop(scratch);
        publish(out, &path)?;
        Ok((path, warning))
    })
    .await
    .map_err(|_| "the backup was interrupted".to_owned())?
    .map_err(failed)
}

fn seal(
    out: &mut impl Write,
    state: &BackupImage,
    files: Files,
    image: &Path,
    at: u64,
) -> io::Result<()> {
    let mut random = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *random).map_err(io::Error::other)?;
    let (request, key) = BackupKeyRequest::seal(
        state.identity.installation_id,
        at,
        state.recovery_public_key,
        *random,
    )
    .ok_or_else(|| io::Error::other("the registered recovery key is not usable"))?;
    let key = Zeroizing::new(key);
    let mut image = File::open(image)?;
    let mut parts: Vec<_> = files
        .iter()
        .map(|(name, bytes)| Part {
            name: name.clone(),
            size: bytes.len() as u64,
        })
        .collect();
    parts.push(Part {
        name: STORE.into(),
        size: image.metadata()?.len(),
    });
    let contents = serde_json::to_vec(&Contents {
        state: *state,
        files: parts,
    })?;
    let mut sealer = Sealer::new(
        io::BufWriter::new(out),
        &Header {
            request,
            state_format: STATE_FORMAT_VERSION,
        },
        &key,
    )?;
    sealer.write_all(&(contents.len() as u32).to_be_bytes())?;
    sealer.write_all(&contents)?;
    for (_, bytes) in &files {
        sealer.write_all(bytes)?;
    }
    io::copy(&mut image, &mut sealer)?;
    sealer.finish()?;
    Ok(())
}

fn partial(directory: &Path, prefix: &str) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(directory)
}

/// Remove what a crash left behind. An image is a copy of the state that is
/// not encrypted yet.
fn remove_unfinished(directory: &Path, prefixes: &[&str]) {
    let remove = || {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let unfinished = |prefix: &&str| name.to_str().is_some_and(|n| n.starts_with(prefix));
            if !prefixes.iter().any(unfinished) {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    };
    match remove() {
        Err::<(), io::Error>(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(condition = "state_backup_leftovers", %error, "could not remove an unfinished backup");
        }
        _ => {}
    }
}

/// Give a complete, synced file its name.
fn publish(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    file.as_file().sync_all()?;
    file.persist(path)?;
    File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// `canaveral-20261227T140501Z.canaveral-backup`
fn name(at: u64) -> String {
    let at = i64::try_from(at)
        .ok()
        .and_then(|at| time::OffsetDateTime::from_unix_timestamp(at).ok())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "canaveral-{:04}{:02}{:02}T{:02}{:02}{:02}Z{SUFFIX}",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// The complete backups of `installation` in `directory`, newest first.
fn list(directory: &Path, installation: uuid::Uuid) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.to_str().is_some_and(|path| path.ends_with(SUFFIX)) {
            let Ok((header, _)) =
                File::open(&path).and_then(|mut file| sealed::read_header(&mut file))
            else {
                continue;
            };
            if header.request.installation_id == installation {
                found.push((header.request.created_at, path));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    Ok(found)
}

/// Which of `times`, newest first, to keep: the newest few, and the last one
/// of each of the past days. When some are from the future, the clock was
/// ahead then or is behind now. So neither those nor the others may push the
/// rest out: each group keeps its own.
fn kept(times: &[u64], now: u64) -> Vec<bool> {
    let (ahead, past) = times.split_at(times.partition_point(|at| *at > now + AHEAD));
    [ahead, past]
        .into_iter()
        .flat_map(|times| {
            let mut day = None;
            times.iter().enumerate().map(move |(index, &at)| {
                let last_of_day = day.replace(at / DAY) != Some(at / DAY);
                index < RECENT || (last_of_day && now.saturating_sub(at) < DAYS * DAY)
            })
        })
        .collect()
}

fn prune(directory: &Path, installation: uuid::Uuid, now: u64) -> io::Result<()> {
    let found = list(directory, installation)?;
    let times: Vec<_> = found.iter().map(|(at, _)| *at).collect();
    for ((_, path), keep) in found.iter().zip(kept(&times, now)) {
        if !keep {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn copy(file: &Path, folder: &Path) -> io::Result<()> {
    // Only into a folder that is there: a missing one may be a disk that is
    // not mounted, and the copy would land on the disk below it.
    let mut out = partial(folder, PARTIAL)?;
    io::copy(&mut File::open(file)?, &mut out)?;
    publish(out, &folder.join(file.file_name().unwrap_or_default()))
}

async fn store_copies(
    settings: &Settings,
    file: PathBuf,
    installation: uuid::Uuid,
    now: u64,
) -> Result<(), String> {
    let directory = settings.state.join(DIRECTORY);
    let folder = settings.folder.clone();
    tokio::task::spawn_blocking(move || {
        prune(&directory, installation, now)
            .map_err(|error| format!("could not remove old backups: {error}"))?;
        if let Some(folder) = folder {
            copy(&file, &folder)
                .and_then(|()| prune(&folder, installation, now))
                .map_err(|error| {
                    format!("could not copy the backup to {}: {error}", folder.display())
                })?;
        }
        Ok(())
    })
    .await
    .map_err(|_| "the backup was interrupted".to_owned())?
}

/// What a backup must be renewed for before its time: workers follow a
/// restored node only from a roster and keys it knows.
#[derive(Eq, PartialEq)]
struct Basis {
    roster: canaveral_store::replication::LogPosition,
    recovery_public_key: [u8; 32],
    files: Files,
}

/// Keep backups current until the daemon stops.
pub(crate) async fn run(
    store: &SqliteStore,
    settings: Settings,
    copies: &copies::Copies,
    status: watch::Sender<Status>,
) {
    let installation = store.marker().installation_id;
    remove_unfinished(&settings.state.join(DIRECTORY), &[IMAGE, PARTIAL]);
    status.send_modify(|status| {
        status.last_backup_at = list(&settings.state.join(DIRECTORY), installation)
            .ok()
            .and_then(|found| {
                let limit = crate::node_enrolment::now() + AHEAD;
                found.into_iter().map(|(at, _)| at).find(|at| *at <= limit)
            });
    });
    let mut last: Option<(tokio::time::Instant, Basis)> = None;
    let mut incomplete = None;
    let mut timer = tokio::time::interval(CHECK);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        status.send_if_modified(|status| {
            let newest = copies.newest();
            std::mem::replace(&mut status.last_copy_at, newest) != newest
        });
        let attempt = async {
            let state = store.backup_preview().await.map_err(describe)?;
            let mut files = node_files(&settings)
                .map_err(|error| format!("could not read the node's own files: {error}"))?;
            let view = store
                .read(secrets_query())
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or("could not read the project secrets")?
                .value;
            project_keys(view, &settings.wrapping_keys[1], &mut files)?;
            let basis = Basis {
                roster: state.roster,
                recovery_public_key: state.recovery_public_key,
                files,
            };
            if last
                .as_ref()
                .is_some_and(|(at, made)| at.elapsed() < settings.every && *made == basis)
            {
                return Ok(());
            }
            let at = crate::node_enrolment::now();
            let (file, without_key) = create(store, &settings, at).await?;
            last = Some((tokio::time::Instant::now(), basis));
            status.send_modify(|status| status.last_backup_at = Some(at));
            let uncopied = store_copies(&settings, file, installation, at).await.err();
            incomplete = [without_key, uncopied]
                .into_iter()
                .flatten()
                .reduce(|first, second| format!("{first}; {second}"));
            Ok(())
        }
        .await;
        let failed = attempt.is_err();
        let problem = attempt.err().or_else(|| incomplete.clone());
        if problem != status.borrow().problem {
            match &problem {
                Some(problem) if failed => {
                    tracing::warn!(condition = "state_backup_failed", %problem, "the cluster state is not backed up");
                }
                Some(problem) => tracing::warn!(
                    condition = "state_backup_incomplete", %problem, "the cluster backup completed with a warning"
                ),
                None => tracing::info!(
                    condition = "state_backup_recovered",
                    "the cluster state is backed up again"
                ),
            }
            status.send_modify(|status| status.problem = problem);
        }
    }
}

#[cfg(test)]
#[path = "state_backup/tests.rs"]
mod tests;
#[cfg(test)]
pub(crate) use tests::fixture;
