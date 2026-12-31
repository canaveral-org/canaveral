//! The image folder of one node: gets each image once, keeps it as a read-only
//! base for many machines, and removes what nothing uses.

use super::{ImageFile, ImageFiles, ImageProblem, ImageState};
use crate::{
    Cache, Cancellation, Classification, Digest, Error, Exposure, Floors, ImageId, Limits,
    MediaKind, OperationId, Origin, OriginStream, Revision,
    download::{self, Checksum, DownloadError, Downloader, Progress, Request},
    qcow2,
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File};
use std::io::{self, Cursor, Read, Seek};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio_util::io::StreamReader;
use uuid::Uuid;

mod room;
use room::{Need, Row};

/// Owns the files of listed images. No project can have this ID.
const LISTED: Uuid = Uuid::from_u128(0xca7a_1061_0000_8000_8000_0000_0000_0001);

/// The ID under which a node keeps what one project added. Project IDs are
/// chosen by who creates them and unique only within their organisation.
pub fn project_scope(organisation: Uuid, project: Uuid) -> Uuid {
    let digest = Sha256::new()
        .chain_update(b"canaveral project images")
        .chain_update(organisation)
        .chain_update(project)
        .finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(id).into_uuid()
}

const DOWNLOADS: usize = 2;
/// A caller that polls must not turn one failure into constant retries.
const RETRY_AFTER: Duration = Duration::from_secs(60);
const CHUNK: usize = 1 << 20;
/// How many chunks are written before the free room is looked at again.
const CHUNKS_PER_LOOK: usize = 32;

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
    /// The [`project_scope`] that added the image, or none for a listed image.
    pub project: Option<Uuid>,
    pub url: String,
    pub checksum: Checksum,
    pub size: Option<u64>,
    pub packing: Packing,
    pub media: MediaKind,
}

/// Finds the image that `project`, a [`project_scope`], knows by this ID. An image must stay known
/// for as long as something holds it, or that hold can never end.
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
    /// For addresses that a project chose. It must not reach this machine or
    /// its network through the node.
    public_downloader: Downloader,
    runtime: Handle,
    turns: Turns,
    /// Held while an image is unpacked, so that each one finds the room that
    /// was made for it.
    unpacking: tokio::sync::Mutex<()>,
    jobs: Mutex<BTreeMap<Key, Job>>,
    /// The last operation number given to the cache. Held across every short
    /// cache operation, so that numbers reach the cache in order.
    operation: Mutex<u64>,
}

/// Who may download now. Listed images come from known publishers. Images that
/// projects add can come from a very slow server, so they never hold up listed
/// ones, and each project has one turn.
struct Turns {
    listed: Semaphore,
    added: Semaphore,
    projects: Mutex<BTreeMap<Uuid, Arc<Semaphore>>>,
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
            public_downloader: Downloader::with(download::Options {
                public_only: true,
                ..download::Options::default()
            })
            .map_err(ImageProblem::Download)?,
            runtime,
            turns: Turns {
                listed: Semaphore::new(DOWNLOADS),
                added: Semaphore::new(DOWNLOADS),
                projects: Mutex::default(),
            },
            unpacking: tokio::sync::Mutex::default(),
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
        let Some(fact) = self.readable_fact(key)? else {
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

    /// Like `fact`, for callers that must not take a damaged note for an image
    /// that is not here. `prepare` writes the note again.
    fn readable_fact(&self, key: Key) -> Result<Option<Fact>, ImageProblem> {
        match self.fact(key)? {
            None if self.fact_path(key).exists() => Err(ImageProblem::Damaged),
            fact => Ok(fact),
        }
    }

    fn forget(&self, key: Key) -> io::Result<()> {
        match fs::remove_file(self.fact_path(key)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Unchecked bytes of one project. Another project must never find them,
    /// or wait for them.
    fn partial(&self, scope: Uuid) -> PathBuf {
        self.0.partial.join(scope.to_string())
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
        let (scope, checksum) = source.key();
        let turns = &self.0.turns;
        let mut project = None;
        let lane = if source.project.is_some() {
            let own = {
                let mut projects = turns.projects.lock().unwrap();
                let own = projects.entry(scope);
                own.or_insert_with(|| Arc::new(Semaphore::new(1))).clone()
            };
            project = Some(own.acquire_owned().await.map_err(|_| Error::Io)?);
            &turns.added
        } else {
            &turns.listed
        };
        let _turns = (project, lane.acquire().await.map_err(|_| Error::Io)?);
        let partial = self.partial(scope);
        private_folder(&partial)?;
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
        let mut tries = 0;
        let downloader = match source.project {
            Some(_) => &self.0.public_downloader,
            None => &self.0.downloader,
        };
        let file = loop {
            let download = downloader.fetch(&request, &partial, &progress, &never);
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
                Err(error @ DownloadError::DiskFull { needed, .. }) if tries < 5 => {
                    tries += 1;
                    let need = Need {
                        scope,
                        image: None,
                        size: 0,
                        disk: needed.max(1),
                    };
                    match self.make_room(need).await {
                        Err(ImageProblem::Storage(Error::DiskFull)) => {
                            return Err(ImageProblem::Download(error));
                        }
                        result => result?,
                    }
                }
                Err(error) => return Err(ImageProblem::Download(error)),
            }
        };
        state.send_replace(ImageState::Preparing);

        let (packing, media, limit) = (source.packing, source.media, self.0.limits.fetch_bytes);
        let measured = file.try_clone()?;
        let (revision, disk) = tokio::task::spawn_blocking(move || {
            measure(contents(measured, packing, media, limit)?, media)
        })
        .await
        .map_err(|_| Error::Io)??;
        let id = ImageId::new(scope, revision.digest)?;
        let _unpacking = self.0.unpacking.lock().await;
        self.make_room(Need {
            scope,
            image: Some(id),
            size: revision.size,
            disk,
        })
        .await?;
        // A note without its image is harmless. An image without its note would
        // take room that nobody can see or free, so the note comes first.
        let fact = Fact { revision };
        self.remember((scope, checksum), fact)?;
        let origin = Arc::new(Unpacked {
            file,
            packing,
            limit,
            folder: self.0.library.clone(),
            keep_free: self.0.keep_free,
            full: Arc::default(),
        });
        loop {
            // The first `open` after a restart can hold this lock for long.
            let images = self.clone();
            let operation = tokio::task::spawn_blocking(move || {
                let mut last = images.0.operation.lock().unwrap();
                let operation = images.0.cache.next_operation(scope, *last)?;
                *last = operation.get();
                Ok::<_, Error>(operation)
            })
            .await
            .map_err(|_| Error::Io)??;
            let result = self
                .0
                .cache
                .fetch(id, revision, operation, origin.clone(), &never)
                .await;
            match result {
                Ok(()) => break,
                // Another operation finished first and retired this number.
                Err(Error::Retired) => {}
                Err(Error::Origin) if origin.full.load(Ordering::Relaxed) => {
                    return Err(Error::DiskFull.into());
                }
                Err(error) => return Err(error.into()),
            }
        }
        // Again, because a removal during the fetch takes the first note away.
        self.remember((scope, checksum), fact)?;
        drop(origin);
        // The image is ready either way. `remove_unused` tries again later.
        let _ = download::discard(&partial, checksum);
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

    fn entries(&self) -> Result<Vec<Row>, ImageProblem> {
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
            let touched = match entry.metadata() {
                Ok(note) => note.modified()?,
                // The image was removed in the meantime.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let used = fs::symlink_metadata(self.0.library.join(&observed.name))
                .map_or(0, |file| file.blocks() * 512);
            rows.push((
                touched,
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
        let Some(fact) = self.readable_fact(key)? else {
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
            Ok(()) | Err(Error::Missing) => Ok(self.forget(key)?),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes what nobody held for `idle`, and returns how many images. Also
    /// removes downloads that nobody continued for that long.
    pub fn remove_unused(&self, idle: Duration) -> Result<usize, ImageProblem> {
        for folder in fs::read_dir(&self.0.partial)? {
            let folder = folder?.path();
            for entry in fs::read_dir(&folder)? {
                let entry = entry?;
                let name = entry.file_name().into_string().unwrap_or_default();
                let Some(checksum) = name.strip_suffix(".part").and_then(parse_checksum) else {
                    continue;
                };
                let modified = match entry.metadata() {
                    Ok(found) => found.modified()?,
                    // Its download finished in the meantime.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                if modified.elapsed().unwrap_or_default() >= idle {
                    match download::discard(&folder, checksum) {
                        Ok(()) | Err(DownloadError::Busy) => {}
                        Err(error) => return Err(ImageProblem::Download(error)),
                    }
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

    /// Removes unused images until `need` fits. Removes nothing when it cannot
    /// fit. An image that turns out to be in use is passed over.
    async fn make_room(&self, mut need: Need) -> Result<(), ImageProblem> {
        let images = self.clone();
        let mut refused = BTreeSet::new();
        tokio::task::spawn_blocking(move || {
            loop {
                let seen = images.0.cache.inspect()?;
                // The cache already counts an image that it knows.
                if let Some(known) = seen
                    .observations
                    .iter()
                    .find(|row| need.image.is_some() && row.image == need.image)
                {
                    need.size = 0;
                    if matches!(
                        known.state,
                        Classification::Verified | Classification::Unverified
                    ) {
                        return Ok(());
                    }
                }
                let mut rows = images.entries()?;
                rows.retain(|(_, id, _)| !refused.contains(id));
                let free = room::available(&images.0.library, images.0.keep_free)?;
                let chosen = room::choose(need, &images.0.limits, &seen.projects, free, &rows)?;
                let mut complete = true;
                for (_, id, row) in chosen {
                    if !images.try_remove(row)? {
                        refused.insert(*id);
                        complete = false;
                    }
                }
                if complete {
                    return Ok(());
                }
            }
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

fn next_chunk(input: &mut (dyn Read + Send)) -> io::Result<Vec<u8>> {
    let mut chunk = Vec::with_capacity(CHUNK);
    input.take(CHUNK as u64).read_to_end(&mut chunk)?;
    Ok(chunk)
}

/// Returns what the image is and how much room it takes at most: the cache
/// leaves out the empty chunks of a disk.
fn measure(
    mut input: Box<dyn Read + Send>,
    media: MediaKind,
) -> Result<(Revision, u64), ImageProblem> {
    let mut hash = Sha256::new();
    let (mut size, mut disk) = (0, 0);
    loop {
        let chunk = next_chunk(&mut input).map_err(|error| unusable(&error))?;
        if chunk.is_empty() {
            break;
        }
        hash.update(&chunk);
        size += chunk.len() as u64;
        if media != MediaKind::RawDisk || chunk.iter().any(|byte| *byte != 0) {
            disk += chunk.len() as u64;
        }
    }
    if size == 0 || (media == MediaKind::RawDisk && !size.is_multiple_of(512)) {
        return Err(ImageProblem::Unusable("its size is not that of a disk"));
    }
    let digest = Digest(hash.finalize().into());
    Ok((
        Revision {
            digest,
            size,
            media,
        },
        disk,
    ))
}

/// Hands the plain bytes to the cache without a second copy on the disk.
struct Unpacked {
    file: File,
    packing: Packing,
    limit: u64,
    folder: PathBuf,
    keep_free: u64,
    /// It stopped because something else used up the room.
    full: Arc<AtomicBool>,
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
        let (folder, keep_free, full) = (self.folder.clone(), self.keep_free, self.full.clone());
        tokio::task::spawn_blocking(move || {
            for index in 0_usize.. {
                let mut chunk = next_chunk(&mut input);
                if matches!(&chunk, Ok(chunk) if chunk.is_empty()) {
                    return;
                }
                // Room was made for all of it, but others use the disk too.
                if index.is_multiple_of(CHUNKS_PER_LOOK)
                    && matches!(room::available(&folder, keep_free), Ok(0))
                {
                    full.store(true, Ordering::Relaxed);
                    chunk = Err(io::ErrorKind::StorageFull.into());
                }
                let last = chunk.is_err();
                // The receiver is gone when the cache gave up.
                if send.blocking_send(chunk.map(Cursor::new)).is_err() || last {
                    return;
                }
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
