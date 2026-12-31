//! The model files of one node.
//!
//! A file is stored once, under its checksum. A model is a folder of hard
//! links with the names its publisher gave them, so two models that share a
//! file share its bytes. The folder appears only when every file in it was
//! checked, so a model that has a path is complete.

use super::hub::{ListedFile, ModelName, PUBLISHER};
use crate::{
    Cancellation, Digest,
    download::{self, Checksum, DownloadError, Downloader, Options, Request},
};
use rustix::fs::{self as unix, AtFlags, FlockOperation, Mode, OFlags};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, Permissions};
use std::io;
use std::num::NonZeroU64;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::sync::watch;
use uuid::Uuid;

/// Room that model files leave for everything else on the disk.
const KEEP_FREE: u64 = 10 << 30;

/// The files that one model needs, as an operator accepted them.
#[derive(Clone, Debug)]
pub struct WantedModel {
    pub id: Uuid,
    pub name: ModelName,
    pub files: Vec<ListedFile>,
}

impl WantedModel {
    /// Every stored file with its size. A repeated content counts once.
    pub fn contents(&self) -> BTreeMap<[u8; 32], u64> {
        let sizes = self.files.iter().map(|file| (file.sha256.0, file.size));
        sizes.collect()
    }
}

/// Where model files come from. The publisher sends a download on to other
/// hosts, and each of them must be on the list too.
#[derive(Clone, Debug)]
pub struct Publisher {
    origin: String,
    downloader: Downloader,
}

impl Publisher {
    pub fn new(
        hosts: Vec<String>,
        bytes_per_second: Option<NonZeroU64>,
    ) -> Result<Self, DownloadError> {
        Ok(Self {
            origin: format!("https://{PUBLISHER}"),
            downloader: Downloader::with(Options {
                hosts: Some(hosts),
                public_only: true,
                bytes_per_second,
            })?,
        })
    }

    /// A publisher on this machine, for tests.
    #[cfg(any(test, feature = "testing"))]
    pub fn loopback(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        Self {
            origin: format!("http://{address}"),
            downloader: Downloader::with(Options {
                hosts: Some(vec![address.ip().to_string()]),
                ..Options::default()
            })
            .unwrap(),
        }
    }

    pub fn refused_hosts(&self) -> Vec<String> {
        self.downloader.refused_hosts()
    }
}

/// A model that a user holds.
#[derive(Debug)]
pub struct HeldModel {
    pub path: PathBuf,
    /// The folder itself, opened without following a link. A process with more
    /// rights than the owner of the shelf mounts this one, not the path.
    pub folder: File,
}

/// The model folder of one node. Everything it knows is on the disk.
///
/// One process owns it: it calls [`Self::open`] and adds and removes models.
/// Another one, also under another account that can write here, may only find,
/// hold and release models through [`Self::existing`]. It creates nothing that
/// the owner could not remove.
#[derive(Clone, Debug)]
pub struct Shelf {
    root: PathBuf,
    keep_free: u64,
}

impl Shelf {
    pub fn open(root: &Path) -> io::Result<Self> {
        let shelf = Self {
            root: root.into(),
            keep_free: KEEP_FREE,
        };
        for folder in [
            root.into(),
            shelf.partial(),
            shelf.files(),
            shelf.models(),
            shelf.holds(),
        ] {
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(folder)?;
        }
        File::create(root.join("lock"))?;
        Ok(shelf)
    }

    /// The shelf that its owner already made, or `None` when there is none.
    /// This creates nothing.
    pub fn existing(root: &Path) -> io::Result<Option<Self>> {
        let shelf = Self {
            root: root.into(),
            keep_free: KEEP_FREE,
        };
        Ok(found(shelf.lock_file())?.map(|_| shelf))
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn keeping_free(mut self, bytes: u64) -> Self {
        self.keep_free = bytes;
        self
    }

    /// Where a complete model is on this node. Nothing keeps it there: use
    /// [`Self::hold`] before opening its files.
    pub fn path(&self, model: Uuid) -> Option<PathBuf> {
        let path = self.models().join(model.to_string());
        path.is_dir().then_some(path)
    }

    /// Keeps a complete model in place for `user`, also after a restart, until
    /// `release`. `None` means that the model is not on this node. Holding it
    /// again for the same user is harmless.
    pub fn hold(&self, model: Uuid, user: Uuid) -> io::Result<Option<HeldModel>> {
        let _lock = self.lock()?;
        let Some(folder) = found(self.folder("models", model))? else {
            return Ok(None);
        };
        let holds = self.folder("holds", model)?;
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mark = unix::openat(&holds, user.to_string(), flags, Mode::RUSR | Mode::WUSR)?;
        File::from(mark).sync_all()?;
        holds.sync_all()?;
        Ok(Some(HeldModel {
            path: self.models().join(model.to_string()),
            folder,
        }))
    }

    /// Ends the hold of `user`, if it has one.
    pub fn release(&self, model: Uuid, user: Uuid) -> io::Result<()> {
        let _lock = self.lock()?;
        let Some(holds) = found(self.folder("holds", model))? else {
            return Ok(());
        };
        absent_is_fine(
            unix::unlinkat(holds, user.to_string(), AtFlags::empty()).map_err(io::Error::from),
        )
    }

    pub fn held(&self, model: Uuid) -> io::Result<bool> {
        match fs::read_dir(self.holds().join(model.to_string())) {
            Ok(mut users) => Ok(users.next().transpose()?.is_some()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The models that are complete on this node.
    pub fn list(&self) -> io::Result<Vec<Uuid>> {
        Ok(names(&self.models())?
            .iter()
            .filter_map(|name| name.parse().ok())
            .collect())
    }

    /// Takes a model away and says whether it is gone. It stays while someone
    /// holds it. Its files go with the next [`Self::sweep`].
    pub fn remove(&self, model: Uuid) -> io::Result<bool> {
        let _lock = self.lock()?;
        if self.held(model)? {
            return Ok(false);
        }
        let leaving = self.models().join(format!(".old-{model}"));
        absent_is_fine(fs::remove_dir_all(&leaving))?;
        absent_is_fine(fs::rename(self.models().join(model.to_string()), &leaving))?;
        sync(&self.models())?;
        absent_is_fine(fs::remove_dir_all(leaving))?;
        absent_is_fine(fs::remove_dir(self.holds().join(model.to_string())))?;
        Ok(true)
    }

    /// Deletes every stored or partly downloaded file that is neither in
    /// `wanted` nor part of a model on this node.
    pub fn sweep(&self, wanted: &BTreeSet<[u8; 32]>) -> io::Result<()> {
        let _lock = self.lock()?;
        for name in names(&self.models())? {
            // A stop in the middle of `remove` or `link` left it.
            if name.starts_with('.') {
                fs::remove_dir_all(self.models().join(name))?;
            }
        }
        let unwanted = |name: &str| {
            let mut digest = [0; 32];
            (hex::decode_to_slice(name, &mut digest).is_ok() && !wanted.contains(&digest))
                .then_some(digest)
        };
        for name in names(&self.files())? {
            let path = self.files().join(&name);
            // Every model on this node adds a link.
            if unwanted(&name).is_some() && fs::symlink_metadata(&path)?.nlink() == 1 {
                fs::remove_file(path)?;
            }
        }
        for name in names(&self.partial())? {
            let digest = name
                .strip_prefix("sha256-")
                .and_then(|name| name.strip_suffix(".part"))
                .and_then(unwanted);
            if let Some(digest) = digest {
                match download::discard(&self.partial(), Checksum::Sha256(digest)) {
                    Ok(()) | Err(DownloadError::Busy) => {}
                    Err(DownloadError::Io(kind)) => return Err(kind.into()),
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
        }
        Ok(())
    }

    /// Whether every file of the model is in place with its full length.
    pub fn complete(&self, model: &WantedModel) -> bool {
        self.path(model.id).is_some_and(|path| {
            model
                .files
                .iter()
                .all(|file| has_length(&path.join(&file.path), file.size))
        })
    }

    /// How many bytes of the model are on the disk, for its progress.
    pub fn received(&self, model: &WantedModel) -> u64 {
        let contents = model.contents();
        let on_disk = contents.into_iter().map(|(digest, size)| {
            if has_length(&self.file(digest), size) {
                return size;
            }
            let partial = self.partial().join(Checksum::Sha256(digest).file_name());
            fs::symlink_metadata(partial).map_or(0, |found| found.len().min(size))
        });
        on_disk.sum()
    }

    /// Downloads what is missing and makes the model appear. It checks the
    /// room for the whole model first. Files that arrived stay for the next
    /// attempt when it fails.
    pub async fn fetch(
        &self,
        model: &WantedModel,
        publisher: &Publisher,
        cancellation: &Cancellation,
    ) -> Result<(), DownloadError> {
        let total: u64 = model.contents().values().sum();
        let needed = total.saturating_sub(self.received(model));
        let mount = unix::statvfs(&self.root)?;
        let available = mount
            .f_bavail
            .saturating_mul(mount.f_frsize)
            .saturating_sub(self.keep_free);
        if needed > available {
            return Err(DownloadError::DiskFull { needed, available });
        }
        for file in &model.files {
            let target = self.file(file.sha256.0);
            if has_length(&target, file.size) {
                continue;
            }
            let request = Request {
                url: format!(
                    "{}/{}/resolve/{}/{}",
                    publisher.origin,
                    model.name.repository(),
                    model.name.revision(),
                    file.path.replace('+', "%2B"),
                ),
                checksum: Checksum::Sha256(file.sha256.0),
                size: Some(file.size),
                max_bytes: file.size,
                keep_free: self.keep_free,
                bearer_token: None,
            };
            let progress = watch::Sender::default();
            let done = publisher
                .downloader
                .fetch(&request, &self.partial(), &progress, cancellation)
                .await?;
            // Moved before the lock on it ends, so no other download takes it.
            // `link` makes it read-only: a partial file has to stay writable.
            done.file.sync_all()?;
            fs::rename(&done.path, target)?;
            sync(&self.files())?;
        }
        Ok(self.link(model)?)
    }

    /// Builds the folder of a model whose files are all stored.
    fn link(&self, model: &WantedModel) -> io::Result<()> {
        let _lock = self.lock()?;
        let coming = self.models().join(format!(".new-{}", model.id));
        absent_is_fine(fs::remove_dir_all(&coming))?;
        let mut folders = BTreeSet::from([coming.clone()]);
        for file in &model.files {
            let link = coming.join(&file.path);
            let mut parent = link.parent();
            while let Some(folder) = parent.filter(|folder| folder.starts_with(&coming)) {
                folders.insert(folder.into());
                parent = folder.parent();
            }
        }
        // A folder sorts before the folders in it. Whoever uses the model can
        // have another account, and the umask must not lock it out.
        for folder in &folders {
            DirBuilder::new().create(folder)?;
            fs::set_permissions(folder, Permissions::from_mode(0o755))?;
        }
        for file in &model.files {
            let stored = self.file(file.sha256.0);
            fs::set_permissions(&stored, Permissions::from_mode(0o444))?;
            fs::hard_link(stored, coming.join(&file.path))?;
        }
        for folder in &folders {
            sync(folder)?;
        }
        // Made here, so that whoever holds the model only adds a file to it.
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(self.holds().join(model.id.to_string()))?;
        sync(&self.holds())?;
        // An incomplete folder can only be a damaged one.
        let target = self.models().join(model.id.to_string());
        absent_is_fine(fs::remove_dir_all(&target))?;
        fs::rename(coming, target)?;
        sync(&self.models())
    }

    /// Taking a model away and starting to use it exclude each other.
    fn lock(&self) -> io::Result<File> {
        let lock = self.lock_file()?;
        unix::flock(&lock, FlockOperation::LockExclusive)?;
        Ok(lock)
    }

    fn lock_file(&self) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(unix::open(self.root.join("lock"), flags, Mode::empty())?.into())
    }

    /// Opens the folder of a model without following a link, because the owner
    /// of the shelf can have fewer rights than this process.
    fn folder(&self, kind: &str, model: Uuid) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let kind = unix::open(self.root.join(kind), flags, Mode::empty())?;
        Ok(unix::openat(kind, model.to_string(), flags, Mode::empty())?.into())
    }

    fn partial(&self) -> PathBuf {
        self.root.join("partial")
    }

    fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    fn models(&self) -> PathBuf {
        self.root.join("models")
    }

    fn holds(&self) -> PathBuf {
        self.root.join("holds")
    }

    fn file(&self, digest: [u8; 32]) -> PathBuf {
        self.files().join(Digest(digest).to_string())
    }
}

fn has_length(path: &Path, size: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_file() && found.len() == size)
}

fn names(folder: &Path) -> io::Result<Vec<String>> {
    fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn absent_is_fine(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn sync(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

#[cfg(test)]
mod tests;
