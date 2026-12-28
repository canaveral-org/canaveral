//! The image folder of one node: gets each image once, keeps it as a read-only
//! base for many machines, and removes what nothing uses.

use super::{ImageFile, ImageFiles, ImageProblem, ImageState};
use crate::{
    download::{self, Checksum, DownloadError, Downloader, Progress, Request},
    qcow2, Cache, Cancellation, Classification, Digest, Error, Exposure, Floors, ImageId, Limits,
    MediaKind, OperationId, Origin, OriginStream, Revision,
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File};
use std::io::{self, Cursor, Read, Seek};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio_util::io::StreamReader;
use uuid::Uuid;

/// Owns the files of listed images. No project can have this ID.
const LISTED: Uuid = Uuid::from_u128(0xca7a_1061_0000_8000_8000_0000_0000_0001);
const DOWNLOADS: usize = 2;
/// A caller that polls must not turn one failure into constant retries.
const RETRY_AFTER: Duration = Duration::from_secs(60);
const CHUNK: usize = 1 << 20;

/// How the publisher packs a disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Packing {
    Plain,
    Qcow2,
}

/// Where the exact bytes of one image come from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Source {
    /// The project that added the image, or none for a listed image.
    pub project: Option<Uuid>,
    pub url: String,
    pub checksum: Checksum,
    pub size: Option<u64>,
    pub packing: Packing,
    pub media: MediaKind,
}

/// Finds the image that `project` knows by this ID.
pub trait Sources: Send + Sync + 'static {
    fn find(&self, project: Uuid, image: Uuid) -> Option<Source>;
}

/// What one image takes on this node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stored {
    pub checksum: Checksum,
    pub project: Option<Uuid>,
    /// The length of the plain file.
    pub size: u64,
    /// The room it takes. Empty parts of a disk take none.
    pub used: u64,
    /// The machines and leases that hold it.
    pub users: BTreeSet<Uuid>,
}

type Key = (Uuid, Checksum);

/// What was learned about an image when it arrived. The file's modification
/// time is the last time that somebody used the image.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fact {
    revision: Revision,
}

enum Job {
    Running(watch::Receiver<ImageState>),
    Failed(ImageProblem, Instant),
}

#[derive(Clone)]
pub struct NodeImages(Arc<Inner>);

struct Inner {
    cache: Cache,
    library: PathBuf,
    partial: PathBuf,
    facts: PathBuf,
    limits: Limits,
    keep_free: u64,
    sources: Box<dyn Sources>,
    downloader: Downloader,
    runtime: Handle,
    turns: Semaphore,
    jobs: Mutex<BTreeMap<Key, Job>>,
    /// The last operation number given to the cache. Held across every short
    /// cache operation, so that numbers reach the cache in order.
    operation: Mutex<u64>,
}

impl From<Error> for ImageProblem {
    fn from(error: Error) -> Self {
        match error {
            Error::Missing => Self::NotReady,
            Error::Corrupt => Self::Damaged,
            error => Self::Storage(error),
        }
    }
}

impl From<io::Error> for ImageProblem {
    fn from(error: io::Error) -> Self {
        Self::Storage(error.into())
    }
}

fn private_folder(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

impl NodeImages {
    /// Opens the image folder, or makes it on first use. Its parent must be
    /// private to the daemon. Leave `keep_free` bytes of the disk alone.
    pub fn open(
        root: &Path,
        limits: Limits,
        keep_free: u64,
        sources: impl Sources,
        runtime: Handle,
    ) -> Result<Self, ImageProblem> {
        let [library, partial, facts] = ["library", "partial", "facts"].map(|name| root.join(name));
        private_folder(root)?;
        let fresh = !library.exists();
        for folder in [&library, &partial, &facts] {
            private_folder(folder)?;
        }
        // An interrupted first start leaves an empty folder behind.
        let cache = if fresh || fs::read_dir(&library)?.next().is_none() {
            Cache::create(&library, limits)?
        } else {
            Cache::open(&library, limits)?.0
        };
        Ok(Self(Arc::new(Inner {
            cache,
            library,
            partial,
            facts,
            limits,
            keep_free,
            sources: Box::new(sources),
            downloader: Downloader::new().map_err(ImageProblem::Download)?,
            runtime,
            turns: Semaphore::new(DOWNLOADS),
            jobs: Mutex::default(),
            operation: Mutex::default(),
        })))
    }
}

impl ImageFiles for NodeImages {
    fn prepare(&self, project: Uuid, image: Uuid, media: MediaKind) -> ImageState {
        let source = match self.source(project, image, media) {
            Ok(source) => source,
            Err(problem) => return ImageState::Failed(problem),
        };
        let key = source.key();
        let mut jobs = self.0.jobs.lock().unwrap();
        match jobs.get(&key) {
            Some(Job::Running(state)) => {
                let now = *state.borrow();
                match now {
                    ImageState::Failed(problem) => {
                        jobs.insert(key, Job::Failed(problem, Instant::now()));
                        return now;
                    }
                    ImageState::Ready => {}
                    now => return now,
                }
            }
            Some(Job::Failed(problem, at)) if at.elapsed() < RETRY_AFTER => {
                return ImageState::Failed(*problem);
            }
            _ => {}
        }
        jobs.remove(&key);
        match self.present(key) {
            Ok(true) => return ImageState::Ready,
            Ok(false) => {}
            Err(problem) => return ImageState::Failed(problem),
        }
        let state = watch::Sender::new(ImageState::Waiting);
        jobs.insert(key, Job::Running(state.subscribe()));
        let images = self.clone();
        self.0.runtime.spawn(async move {
            let result = images.get(&source, &state).await;
            state.send_replace(match result {
                Ok(()) => ImageState::Ready,
                Err(problem) => ImageState::Failed(problem),
            });
        });
        ImageState::Waiting
    }

    fn open(
        &self,
        project: Uuid,
        image: Uuid,
        media: MediaKind,
        user: Uuid,
    ) -> Result<ImageFile, ImageProblem> {
        let key = self.source(project, image, media)?.key();
        let fact = self.fact(key)?.ok_or(ImageProblem::NotReady)?;
        let id = ImageId::new(key.0, fact.revision.digest)?;
        let pin = self.operate(key.0, |operation| {
            self.0.cache.pin(id, user, Exposure::Path, operation)
        })?;
        self.touch(key)?;
        Ok(ImageFile {
            path: pin.path().ok_or(Error::Io)?.to_owned(),
            file: pin.file().try_clone()?,
            media,
            digest: fact.revision.digest,
            size: fact.revision.size,
        })
    }

    fn release(&self, project: Uuid, image: Uuid, user: Uuid) -> Result<(), ImageProblem> {
        let key = self.known(project, image)?.key();
        let Some(fact) = self.fact(key)? else {
            return Ok(());
        };
        let id = ImageId::new(key.0, fact.revision.digest)?;
        match self.operate(key.0, |operation| self.0.cache.unpin(id, user, operation)) {
            Ok(()) => Ok(self.touch(key)?),
            Err(Error::Missing) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

impl Source {
    fn key(&self) -> Key {
        (self.project.unwrap_or(LISTED), self.checksum)
    }
}

impl NodeImages {
    fn known(&self, project: Uuid, image: Uuid) -> Result<Source, ImageProblem> {
        self.0
            .sources
            .find(project, image)
            .filter(|source| source.project.is_none_or(|owner| owner == project))
            .ok_or(ImageProblem::Unknown)
    }

    fn source(&self, project: Uuid, image: Uuid, media: MediaKind) -> Result<Source, ImageProblem> {
        let source = self.known(project, image)?;
        if source.media != media {
            return Err(ImageProblem::WrongKind);
        }
        Ok(source)
    }

    /// Runs one short cache operation under a number that no earlier one had,
    /// and drops its receipt: a repeated call is decided by the current state.
    fn operate<T>(
        &self,
        scope: Uuid,
        run: impl FnOnce(OperationId) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut last = self.0.operation.lock().unwrap();
        let operation = self.0.cache.next_operation(scope, *last)?;
        *last = operation.get();
        let result = run(operation)?;
        match self.0.cache.retire(scope, operation) {
            // A running download has an earlier number. A later operation
            // retires both.
            Ok(()) | Err(Error::Busy) => Ok(result),
            Err(error) => Err(error),
        }
    }

    fn fact_path(&self, (scope, checksum): Key) -> PathBuf {
        let checksum = checksum.to_string().replace(':', "-");
        self.0.facts.join(format!("{scope}-{checksum}.json"))
    }

    fn fact(&self, key: Key) -> Result<Option<Fact>, ImageProblem> {
        match fs::read(self.fact_path(key)) {
            // A damaged note costs one more download, nothing else.
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn touch(&self, key: Key) -> io::Result<()> {
        File::options()
            .write(true)
            .open(self.fact_path(key))?
            .set_modified(SystemTime::now())
    }

    fn present(&self, key: Key) -> Result<bool, ImageProblem> {
        let Some(fact) = self.fact(key)? else {
            return Ok(false);
        };
        let id = ImageId::new(key.0, fact.revision.digest)?;
        Ok(self.0.cache.inspect()?.observations.iter().any(|seen| {
            seen.image == Some(id)
                && matches!(
                    seen.state,
                    Classification::Verified | Classification::Unverified
                )
        }))
    }

    async fn get(
        &self,
        source: &Source,
        state: &watch::Sender<ImageState>,
    ) -> Result<(), ImageProblem> {
        let _turn = self.0.turns.acquire().await.map_err(|_| Error::Io)?;
        let request = Request {
            url: source.url.clone(),
            checksum: source.checksum,
            size: source.size,
            max_bytes: self.0.limits.fetch_bytes,
            keep_free: self.0.keep_free,
            bearer_token: None,
        };
        let progress = watch::Sender::<Progress>::default();
        let mut seen = progress.subscribe();
        let never = Cancellation::default();
        let file = loop {
            let download = self
                .0
                .downloader
                .fetch(&request, &self.0.partial, &progress, &never);
            tokio::pin!(download);
            let result = loop {
                tokio::select! {
                    result = &mut download => break result,
                    Ok(()) = seen.changed() => {
                        state.send_replace(ImageState::Downloading(*seen.borrow_and_update()));
                    }
                }
            };
            match result {
                Ok(done) => break done.file,
                Err(DownloadError::DiskFull { .. }) if self.remove_oldest().await? => {}
                Err(error) => return Err(ImageProblem::Download(error)),
            }
        };
        state.send_replace(ImageState::Preparing);

        let (scope, checksum) = source.key();
        let (packing, media, limit) = (source.packing, source.media, self.0.limits.fetch_bytes);
        let measured = file.try_clone()?;
        let revision = tokio::task::spawn_blocking(move || {
            measure(contents(measured, packing, media, limit)?, media)
        })
        .await
        .map_err(|_| Error::Io)??;
        let id = ImageId::new(scope, revision.digest)?;
        // A note without its image is harmless. An image without its note would
        // take room that nobody can see or free, so the note comes first.
        let fact = Fact { revision };
        self.remember((scope, checksum), fact)?;
        let origin = Arc::new(Unpacked {
            file,
            packing,
            limit,
        });
        loop {
            let operation = {
                let mut last = self.0.operation.lock().unwrap();
                let operation = self.0.cache.next_operation(scope, *last)?;
                *last = operation.get();
                operation
            };
            let result = self
                .0
                .cache
                .fetch(id, revision, operation, origin.clone(), &never)
                .await;
            match result {
                Ok(()) => break,
                // Another operation finished first and retired this number.
                Err(Error::Retired) => {}
                Err(Error::Quota | Error::DiskFull) if self.remove_oldest().await? => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Again, because a removal during the fetch takes the first note away.
        self.remember((scope, checksum), fact)?;
        drop(origin);
        // The image is ready either way. `remove_unused` tries again later.
        let _ = download::discard(&self.0.partial, checksum);
        Ok(())
    }

    fn remember(&self, key: Key, fact: Fact) -> Result<(), ImageProblem> {
        let path = self.fact_path(key);
        let next = path.with_extension("new");
        let bytes = serde_json::to_vec(&fact).map_err(|_| Error::Io)?;
        fs::write(&next, bytes)?;
        File::open(&next)?.sync_all()?;
        fs::rename(next, path)?;
        File::open(&self.0.facts)?.sync_all()?;
        Ok(())
    }

    /// Everything that is stored here, the longest unused first.
    pub fn stored(&self) -> Result<Vec<Stored>, ImageProblem> {
        Ok(self.entries()?.into_iter().map(|(_, _, row)| row).collect())
    }

    fn entries(&self) -> Result<Vec<(SystemTime, ImageId, Stored)>, ImageProblem> {
        let seen = self.0.cache.inspect()?.observations;
        let mut rows = Vec::new();
        for entry in fs::read_dir(&self.0.facts)? {
            let entry = entry?;
            let name = entry.file_name().into_string().unwrap_or_default();
            let Some(key) = parse_fact_name(&name) else {
                continue;
            };
            let Some(fact) = self.fact(key)? else {
                continue;
            };
            let id = ImageId::new(key.0, fact.revision.digest)?;
            let Some(observed) = seen.iter().find(|row| row.image == Some(id)) else {
                continue;
            };
            let used = fs::symlink_metadata(self.0.library.join(&observed.name))
                .map_or(0, |file| file.blocks() * 512);
            rows.push((
                entry.metadata()?.modified()?,
                id,
                Stored {
                    checksum: key.1,
                    project: (key.0 != LISTED).then_some(key.0),
                    size: fact.revision.size,
                    used,
                    users: observed.pins.clone(),
                },
            ));
        }
        rows.sort_by_key(|(used, ..)| *used);
        Ok(rows)
    }

    /// Removes one image. Refused while a machine or lease holds it.
    pub fn remove(&self, project: Option<Uuid>, checksum: Checksum) -> Result<(), ImageProblem> {
        let key = (project.unwrap_or(LISTED), checksum);
        let Some(fact) = self.fact(key)? else {
            return Ok(());
        };
        let id = ImageId::new(key.0, fact.revision.digest)?;
        let result = self.operate(key.0, |operation| {
            // The pins decide here. Committed references are the caller's.
            let floors = Floors {
                position: self.0.cache.next_floor()?,
                referenced: BTreeSet::new(),
            };
            self.0.cache.collect(id, operation, &floors)
        });
        match result {
            Ok(()) | Err(Error::Missing) => Ok(fs::remove_file(self.fact_path(key))?),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes what nobody held for `idle`, and returns how many images. Also
    /// removes downloads that nobody continued for that long.
    pub fn remove_unused(&self, idle: Duration) -> Result<usize, ImageProblem> {
        for entry in fs::read_dir(&self.0.partial)? {
            let entry = entry?;
            let name = entry.file_name().into_string().unwrap_or_default();
            let Some(checksum) = name.strip_suffix(".part").and_then(parse_checksum) else {
                continue;
            };
            let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
            if age >= idle {
                match download::discard(&self.0.partial, checksum) {
                    Ok(()) | Err(DownloadError::Busy) => {}
                    Err(error) => return Err(ImageProblem::Download(error)),
                }
            }
        }
        let mut removed = 0;
        for (used, _, row) in self.entries()? {
            let age = used.elapsed().unwrap_or_default();
            if row.users.is_empty() && age >= idle && self.try_remove(&row)? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn try_remove(&self, row: &Stored) -> Result<bool, ImageProblem> {
        match self.remove(row.project, row.checksum) {
            Ok(()) => Ok(true),
            // Somebody opened it in the meantime.
            Err(ImageProblem::Storage(Error::Pinned | Error::Busy)) => Ok(false),
            Err(problem) => Err(problem),
        }
    }

    /// Makes room for a new image. Returns false when everything is in use.
    async fn remove_oldest(&self) -> Result<bool, ImageProblem> {
        let images = self.clone();
        tokio::task::spawn_blocking(move || {
            for (_, _, row) in images.entries()? {
                if row.users.is_empty() && images.try_remove(&row)? {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|_| Error::Io)?
    }
}

fn parse_fact_name(name: &str) -> Option<Key> {
    let name = name.strip_suffix(".json")?;
    let (scope, checksum) = (name.get(..36)?, name.get(37..)?);
    Some((scope.parse().ok()?, parse_checksum(checksum)?))
}

/// Reads a checksum in a file name, where a dash takes the place of the colon.
fn parse_checksum(name: &str) -> Option<Checksum> {
    name.replacen('-', ":", 1).parse().ok()
}

/// The plain bytes of a checked publisher file.
fn contents(
    mut file: File,
    packing: Packing,
    media: MediaKind,
    limit: u64,
) -> Result<Box<dyn Read + Send>, ImageProblem> {
    let is_qcow2 = qcow2::detect(&file)?;
    match packing {
        Packing::Qcow2 => Ok(Box::new(
            qcow2::Disk::open(file, limit).map_err(|error| unusable(&error))?,
        )),
        Packing::Plain if is_qcow2 && media == MediaKind::RawDisk => Err(ImageProblem::Unusable(
            "it is a qcow2 file, but was added as a plain disk",
        )),
        Packing::Plain => {
            file.rewind()?;
            Ok(Box::new(file))
        }
    }
}

fn unusable(error: &io::Error) -> ImageProblem {
    match error.kind() {
        io::ErrorKind::InvalidData => ImageProblem::Unusable(qcow2::reason(error)),
        io::ErrorKind::UnexpectedEof => ImageProblem::Unusable("it ends too early"),
        _ => ImageProblem::Storage(Error::Io),
    }
}

fn measure(mut input: Box<dyn Read + Send>, media: MediaKind) -> Result<Revision, ImageProblem> {
    let mut hash = Sha256::new();
    let size = io::copy(&mut input, &mut hash).map_err(|error| unusable(&error))?;
    if size == 0 || (media == MediaKind::RawDisk && !size.is_multiple_of(512)) {
        return Err(ImageProblem::Unusable("its size is not that of a disk"));
    }
    Ok(Revision {
        digest: Digest(hash.finalize().into()),
        size,
        media,
    })
}

/// Hands the plain bytes to the cache without a second copy on the disk.
struct Unpacked {
    file: File,
    packing: Packing,
    limit: u64,
}

impl Origin for Unpacked {
    async fn open(&self, _: ImageId, revision: Revision) -> Result<OriginStream, Error> {
        let mut input = contents(
            self.file.try_clone()?,
            self.packing,
            revision.media,
            self.limit,
        )
        .map_err(|_| Error::Origin)?;
        let (send, receive) = mpsc::channel(2);
        tokio::task::spawn_blocking(move || loop {
            let mut chunk = Vec::with_capacity(CHUNK);
            let result = input.by_ref().take(CHUNK as u64).read_to_end(&mut chunk);
            let last = !matches!(result, Ok(count) if count != 0);
            if last && result.is_ok() {
                return;
            }
            // The receiver is gone when the cache gave up.
            if send
                .blocking_send(result.map(|_| Cursor::new(chunk)))
                .is_err()
                || last
            {
                return;
            }
        });
        let chunks = stream::unfold(receive, |mut receive| async move {
            receive.recv().await.map(|chunk| (chunk, receive))
        });
        Ok(Box::new(StreamReader::new(Box::pin(chunks))))
    }
}

#[cfg(test)]
mod tests;
