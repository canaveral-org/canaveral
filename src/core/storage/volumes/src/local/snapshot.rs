//! Snapshots: complete copies of one volume at one moment, kept in a private
//! directory inside the volume root so they share its filesystem.
//!
//! A snapshot is a directory with the data, one digest per chunk and a
//! manifest. It is built under a pending name, flushed, read back and then
//! renamed, so a listed snapshot is always complete. Whatever an
//! interruption leaves under a pending name was never listed and is removed.
//!
//! Volumes can be sparse, and were then promised more than they use. A
//! snapshot takes only what is free beyond those promises, so it is never the
//! reason that a service finds its disk full.

use super::{
    no_space, usage, Action, CopyId, Entry, Error, Floors, Identity, Journal, Limits, LocalVolumes,
    MarkerState, Refusal, Root, VolumeId,
};
use crate::disk::{
    full_sync, marker, private, read_attribute, read_attributes, try_exclusive, write_attribute,
};
use rustix::{
    fs::{self, AtFlags, FlockOperation, Mode, OFlags, SeekFrom, XattrFlags},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Write},
    ops::Range,
    os::unix::fs::FileExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

mod changes;
mod sealed;

pub use changes::Writes;
use changes::{copy_parts, rehash, Changes};
pub use sealed::{CopyKey, Progress, SealedSource};

pub(crate) const DIRECTORY: &str = ".snapshots";
/// The copy whose filesystem this disk holds. Absent on a disk that was
/// formatted for its own copy.
const ORIGIN: &str = "user.canaveral.origin-v1";
/// The snapshot a new volume is filled from. A volume with an unfinished
/// restore never gets a writer.
const RESTORE: &str = "user.canaveral.restore-v1";

const MAGIC: &[u8] = b"CNSNAP1\0";
const MANIFEST: &str = "manifest";
const DISK: &str = "disk";
const DIGESTS: &str = "digests";
const PENDING: &str = "pending-";
const READY: &str = "snapshot-";
const MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SNAPSHOTS: usize = 4096;

const CHUNK: u64 = 4 << 20;
/// Room is measured again after this many bytes were written.
const ROOM_STEP: u64 = 16 * CHUNK;
/// Part of the filesystem that no snapshot may use, as a divisor.
const MARGIN: u64 = 20;
/// Assumed speeds, those of a slow SD card, until a snapshot measured them.
const WRITE_RATE: u64 = 15 << 20;
const READ_RATE: u64 = 60 << 20;
/// A smaller snapshot says too little about the speed of the disk.
const MEASURABLE: u64 = if cfg!(test) { 1 } else { 64 << 20 };

/// SHA-256 of a chunk. All zero for a chunk that holds only zeros, whether
/// or not the file has blocks for it.
type Digest = [u8; 32];
const ZEROS: Digest = [0; 32];

id!(SnapshotId);

/// Holds back the writes of a mounted filesystem.
pub trait Freeze: Sync {
    /// Write out what is pending, without holding anything back yet.
    fn flush(&self) -> io::Result<()>;
    /// Complete the filesystem on its disk and make later writes wait. Writes
    /// can wait from the start of this call, and nothing can cut it short: a
    /// slow disk can take it past the limit, and the snapshot then fails.
    fn freeze(&self) -> io::Result<()>;
    /// Let writes continue. An error when they were not held back.
    fn thaw(&self) -> io::Result<()>;
    /// Prepare to follow what is written to the disk. Without it, or after an
    /// error, the whole volume is read again while its writes wait.
    fn follow(&self) -> io::Result<Box<dyn Writes>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[derive(Debug)]
pub enum SnapshotError {
    /// The volume root could not be used.
    Volume(Error),
    /// The volume cannot be the source or target now.
    Refused(Refusal),
    NoRoom {
        needed: u64,
        available: u64,
    },
    /// The copy was not finished within the allowed pause.
    PauseTooLong,
    /// The writes of the service could not be let through again.
    StillPaused(io::Error),
    /// Nothing has used the volume here since it was made or moved.
    Unused,
    /// The volume got another writer or size while it was copied.
    Changed,
    /// The stored snapshot no longer matches its digests.
    Damaged,
    Missing,
    /// The ID names another snapshot, or the target holds other data.
    Conflict,
    /// Another snapshot is being made, restored or removed on this root.
    Busy,
    Stopped,
}

impl From<Error> for SnapshotError {
    fn from(error: Error) -> Self {
        Self::Volume(error)
    }
}

impl From<io::Error> for SnapshotError {
    fn from(error: io::Error) -> Self {
        Self::Volume(error.into())
    }
}

impl From<Errno> for SnapshotError {
    fn from(error: Errno) -> Self {
        Self::Volume(error.into())
    }
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Volume(error) => write!(out, "the volume storage failed: {error}"),
            Self::Refused(reason) => write!(out, "the volume is not available: {reason:?}"),
            Self::NoRoom { needed, available } => write!(
                out,
                "not enough room: {needed} bytes needed, {available} available"
            ),
            Self::PauseTooLong => {
                out.write_str("the service would have had to wait longer than allowed")
            }
            Self::StillPaused(error) => {
                write!(out, "the volume could not be released again: {error}")
            }
            Self::Unused => out.write_str("the volume has not been used on this machine yet"),
            Self::Changed => out.write_str("the volume changed hands or size during the copy"),
            Self::Damaged => out.write_str("the snapshot is damaged"),
            Self::Missing => out.write_str("the snapshot does not exist"),
            Self::Conflict => out.write_str("the snapshot or the new volume holds other data"),
            Self::Busy => out.write_str("another snapshot is in progress"),
            Self::Stopped => out.write_str("the copy was stopped"),
        }
    }
}

impl std::error::Error for SnapshotError {}

type Result<T, E = SnapshotError> = std::result::Result<T, E>;

/// What a snapshot is, as recorded in its manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub id: SnapshotId,
    pub source: Identity,
    /// The copy the filesystem was made for, which can be an earlier volume.
    pub origin: CopyId,
    pub created_at_ms: u64,
    /// The size of the volume.
    pub logical: u64,
    /// The room this snapshot counts for.
    pub charged: u64,
    /// The data shares blocks with the volume until either changes.
    pub cloned: bool,
    /// The volume was in use, and its writes waited this long.
    pub pause_ms: Option<u64>,
    pub elapsed_ms: u64,
    /// SHA-256 of the digest of every chunk.
    pub content: Digest,
    /// The node's own records on the disk, such as its format marker.
    attributes: BTreeMap<String, Vec<u8>>,
}

/// What making a snapshot takes, before it starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Plan {
    pub cloned: bool,
    pub needed: u64,
    pub available: u64,
    pub duration: Duration,
    /// How long writes would wait. None when nothing uses the volume.
    pub pause: Option<Duration>,
    /// The times come from an earlier snapshot on this disk, not from a
    /// careful assumption.
    pub measured: bool,
}

impl Plan {
    pub fn fits(&self) -> bool {
        self.needed <= self.available
    }
}

/// A volume that can be copied without holding the root.
pub struct Source {
    identity: Identity,
    marker: MarkerState,
    logical: u64,
    attached: bool,
    origin: CopyId,
    attributes: BTreeMap<String, Vec<u8>>,
    file: File,
}

/// A new volume that never had a writer, locked until it is filled.
pub struct Target {
    logical: u64,
    file: File,
}

impl Drop for Target {
    fn drop(&mut self) {
        // A descriptor that a concurrent fork inherited must not keep it.
        let _ = fs::flock(&self.file, FlockOperation::Unlock);
    }
}

/// Kept on a volume that was filled from a snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Restore {
    snapshot: SnapshotId,
    done: bool,
}

pub(crate) fn restored(file: &File) -> Result<Option<Restore>, Error> {
    read_attribute(file, RESTORE)
}

/// The engine refuses a writer and a transfer while this holds.
pub(super) fn unfinished(file: &File) -> Result<bool, Error> {
    Ok(restored(file)?.is_some_and(|restore| !restore.done))
}

/// The copy whose filesystem identity `disk` carries, when that is not the
/// copy the disk belongs to.
pub fn origin(disk: &File) -> Result<Option<CopyId>, Error> {
    read_attribute(disk, ORIGIN)
}

impl LocalVolumes {
    fn live_entry(&self, id: Identity, floors: &Floors) -> Result<(Entry, File)> {
        let _lock = self.root.lock_existing()?;
        let (journal, _) = self.current_journal(floors)?;
        let entry = journal
            .slot(id)
            .map(|slot| journal.entries[slot])
            .filter(|entry| !entry.deleted)
            .ok_or(SnapshotError::Refused(Refusal::Missing))?;
        if entry.current() != id {
            return Err(SnapshotError::Refused(Refusal::Stale));
        }
        let (file, marker) = self
            .root
            .data(&entry.identity.name(), entry.binding)?
            .map_err(SnapshotError::Refused)?;
        if marker != entry.marker() {
            return Err(SnapshotError::Refused(Refusal::JournalBehind));
        }
        if usage(&file)?.logical != entry.logical {
            return Err(SnapshotError::Refused(Refusal::Ownership));
        }
        Ok((entry, file))
    }

    /// Who uses this copy, used it last or, before that, made it.
    pub fn latest(&self, volume: VolumeId, copy: CopyId, floors: &Floors) -> Result<Identity> {
        let _lock = self.root.lock_existing()?;
        let (journal, _) = self.current_journal(floors)?;
        journal
            .entries
            .iter()
            .find(|entry| {
                !entry.deleted && (entry.identity.volume, entry.identity.copy) == (volume, copy)
            })
            .map(|entry| entry.current())
            .ok_or(SnapshotError::Refused(Refusal::Missing))
    }

    /// Open the volume for a snapshot. `id` names its latest writer, or its
    /// provision when it was restored and not used since.
    ///
    /// A volume without either is refused: a transfer may be filling it, or
    /// may have stopped halfway, and nothing on the disk tells.
    pub fn snapshot_source(&self, id: Identity, floors: &Floors) -> Result<Source> {
        let (entry, file) = self.live_entry(id, floors)?;
        match restored(&file)? {
            Some(restore) if !restore.done => {
                return Err(SnapshotError::Refused(Refusal::Busy));
            }
            None if entry.last_holder.is_none() => return Err(SnapshotError::Unused),
            _ => {}
        }
        Ok(Source {
            identity: id,
            marker: entry.marker(),
            logical: entry.logical,
            attached: entry.attached.is_some(),
            origin: origin(&file)?.unwrap_or(id.copy),
            attributes: read_attributes(&file, &[ORIGIN, RESTORE])?,
            file,
        })
    }

    /// Open a provisioned volume that has never been used, to fill it from a
    /// snapshot before its provision is reported.
    pub fn restore_target(&self, id: Identity, floors: &Floors) -> Result<Target> {
        let (entry, file) = self.live_entry(id, floors)?;
        if entry.last_holder.is_some() {
            return Err(SnapshotError::Refused(Refusal::Existing));
        }
        if !try_exclusive(&file)? {
            return Err(SnapshotError::Refused(Refusal::Busy));
        }
        let target = Target {
            logical: entry.logical,
            file,
        };
        // A writer could have come and gone before the lock.
        if marker(&target.file)? != Some(entry.marker()) {
            return Err(SnapshotError::Refused(Refusal::Busy));
        }
        Ok(target)
    }
}

/// The snapshots of one volume root. Its work can take minutes and holds the
/// root only for moments, so it can run beside the volume engine.
pub struct Snapshots {
    volumes: Root,
    limits: Limits,
    directory: Root,
    clones: bool,
    #[cfg(test)]
    pub(super) cut: std::cell::Cell<Option<usize>>,
}

/// What the filesystem still owes to volumes and to clones.
struct Room {
    volumes: Vec<(String, u64)>,
    clones: u64,
}

impl Snapshots {
    /// Open the snapshots of an initialised volume root and remove what an
    /// interruption left behind.
    pub fn open(path: &Path, limits: Limits) -> Result<Self> {
        let volumes = Root::open(path)?;
        match fs::mkdirat(&volumes.directory, DIRECTORY, Mode::RWXU) {
            Ok(()) => full_sync(&volumes.directory)?,
            Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        let directory = Root::open(&volumes.path.join(DIRECTORY))?;
        let mut snapshots = Self {
            volumes,
            limits,
            directory,
            clones: false,
            #[cfg(test)]
            cut: Default::default(),
        };
        // Pending names of another live process are its own to finish.
        if let Ok(_lock) = snapshots.exclusive() {
            for name in snapshots.names(PENDING)? {
                snapshots.remove_directory(&name)?;
            }
            snapshots.clones = match snapshots.probe_clone() {
                // Removing snapshots is what makes room again.
                Err(SnapshotError::Volume(ref full)) if no_space(full) => false,
                probed => probed?,
            };
        }
        Ok(snapshots)
    }

    fn exclusive(&self) -> Result<File> {
        // A fresh description each time: the lock ends when it closes.
        let lock = Root::open(&self.directory.path)?.directory;
        if try_exclusive(&lock)? {
            Ok(lock)
        } else {
            Err(SnapshotError::Busy)
        }
    }

    fn names(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self
            .directory
            .scan(MAX_SNAPSHOTS)?
            .into_iter()
            .filter_map(|name| String::from_utf8(name).ok())
            .filter(|name| {
                name.strip_prefix(prefix)
                    .is_some_and(|id| id.parse::<SnapshotId>().is_ok())
            })
            .collect())
    }

    fn boundary(&self) -> Result<()> {
        #[cfg(test)]
        if let Some(remaining) = self.cut.get() {
            if remaining == 0 {
                return Err(SnapshotError::Stopped);
            }
            self.cut.set(Some(remaining - 1));
        }
        Ok(())
    }

    /// A test cut stands for a lost process, which cleans up nothing.
    fn lost(&self) -> bool {
        #[cfg(test)]
        return self.cut.get() == Some(0);
        #[cfg(not(test))]
        false
    }

    /// Every snapshot, oldest first. One without a readable manifest is
    /// listed by its ID alone, so that it can be reported and removed.
    pub fn list(&self) -> Result<Vec<(SnapshotId, Option<Snapshot>)>> {
        let mut found = Vec::new();
        for name in self.names(READY)? {
            let id = name[READY.len()..].parse::<SnapshotId>()?;
            match self.read(id) {
                Ok(snapshot) => found.push((id, Some(snapshot))),
                Err(SnapshotError::Damaged) => found.push((id, None)),
                // Removed since the directory was read.
                Err(SnapshotError::Missing) => {}
                Err(error) => return Err(error),
            }
        }
        found.sort_by_key(|(id, snapshot)| (snapshot.as_ref().map(|s| s.created_at_ms), *id));
        Ok(found)
    }

    fn folder(&self, id: SnapshotId) -> Result<Root> {
        Root::open(&self.directory.path.join(format!("{READY}{}", id.0))).map_err(|error| {
            match error {
                Error::Io(error) if error.kind() == io::ErrorKind::NotFound => {
                    SnapshotError::Missing
                }
                error => error.into(),
            }
        })
    }

    pub fn read(&self, id: SnapshotId) -> Result<Snapshot> {
        read_manifest(&self.folder(id)?, id)
    }

    /// What a snapshot of `source` takes, without touching the volume.
    pub fn plan(&self, source: &Source) -> Result<Plan> {
        let listed = self.list()?;
        let needed = self.needed(&source.file)?;
        let last = |paused: bool| {
            listed.iter().rev().find_map(|(_, snapshot)| {
                snapshot.as_ref().filter(|snapshot| {
                    snapshot.charged >= MEASURABLE
                        && snapshot.cloned == self.clones
                        && (!paused || snapshot.pause_ms.is_some())
                })
            })
        };
        let at = |bytes: u64, elapsed_ms: u64| {
            Duration::from_millis(
                (u128::from(needed) * u128::from(elapsed_ms.max(1)) / u128::from(bytes))
                    .try_into()
                    .unwrap_or(u64::MAX),
            )
        };
        let read = Duration::from_secs(needed.div_ceil(READ_RATE));
        let copied = last(false).map(|s| at(s.charged, s.elapsed_ms));
        let paused = last(true).map(|s| match self.clones {
            // A clone waits for the filesystem, not for the data.
            true => Duration::from_millis(s.pause_ms.unwrap_or_default()),
            false => at(s.charged, s.pause_ms.unwrap_or_default()),
        });
        Ok(Plan {
            cloned: self.clones,
            needed,
            available: self.available(&self.room(&listed)?)?,
            duration: copied.unwrap_or(match self.clones {
                true => read,
                false => read * 2 + Duration::from_secs(needed.div_ceil(WRITE_RATE)),
            }),
            pause: source.attached.then(|| {
                paused.unwrap_or(match self.clones {
                    true => Duration::from_secs(1),
                    false => read,
                })
            }),
            measured: copied.is_some() && (!source.attached || paused.is_some()),
        })
    }

    /// Copy `source` as it is at one moment. While a service uses the volume,
    /// `freeze` holds back its writes, and there is no snapshot if that took
    /// longer than `pause`. Repeating a finished call returns the same one.
    pub fn create(
        &self,
        id: SnapshotId,
        source: &Source,
        created_at_ms: u64,
        freeze: Option<&dyn Freeze>,
        pause: Duration,
        stop: &AtomicBool,
    ) -> Result<Snapshot> {
        let _lock = self.exclusive()?;
        match self.read(id) {
            Ok(snapshot)
                if (snapshot.source.volume, snapshot.source.copy)
                    == (source.identity.volume, source.identity.copy) =>
            {
                return Ok(snapshot)
            }
            Err(SnapshotError::Missing) => {}
            Ok(_) => return Err(SnapshotError::Conflict),
            Err(error) => return Err(error),
        }
        if source.attached != freeze.is_some() {
            return Err(SnapshotError::Refused(Refusal::NotDetached));
        }
        self.unchanged(source)?;
        let listed = self.list()?;
        // Leave a name free for the pending directory of a later removal.
        if listed.len() + 1 >= MAX_SNAPSHOTS {
            return Err(SnapshotError::Refused(Refusal::Capacity));
        }
        let room = self.room(&listed)?;
        let refused = || -> Result<_> {
            Ok(SnapshotError::NoRoom {
                needed: self.needed(&source.file)?,
                available: self.available(&room)?,
            })
        };
        if self.needed(&source.file)? > self.available(&room)? {
            return Err(refused()?);
        }
        self.build(id, source, created_at_ms, freeze, pause, &room, stop)
            .map_err(|error| match error {
                // The volume can have grown, and what was copied is gone again.
                SnapshotError::NoRoom { .. } => refused().unwrap_or(error),
                SnapshotError::Volume(ref full) if no_space(full) => refused().unwrap_or(error),
                error => error,
            })
    }

    #[allow(clippy::too_many_arguments)] // Only `create` calls it.
    fn build(
        &self,
        id: SnapshotId,
        source: &Source,
        created_at_ms: u64,
        freeze: Option<&dyn Freeze>,
        limit: Duration,
        room: &Room,
        stop: &AtomicBool,
    ) -> Result<Snapshot> {
        let started = Instant::now();
        let pending = Pending::create(self, id)?;
        let disk = pending.file(DISK)?;
        disk.set_len(source.logical)?;
        let mut digests = vec![ZEROS; source.logical.div_ceil(CHUNK) as usize];
        self.boundary()?;

        // Room to write before the filesystem is asked again. It counts in
        // both passes: a service can write a lot during the first.
        let left = Cell::new(0);
        let take = |bytes: u64| {
            if bytes > left.get() {
                let available = self.available(room)?;
                if bytes > available {
                    return Err(SnapshotError::NoRoom {
                        needed: bytes,
                        available,
                    });
                }
                left.set(available.min(ROOM_STEP));
            }
            left.set(left.get() - bytes);
            Ok(())
        };
        let to = To {
            file: &disk,
            take: &take,
        };
        let pause = match freeze {
            None if self.clones => {
                clone_file(&disk, &source.file)?;
                None
            }
            None => {
                copy(&source.file, Some(&to), &mut digests, |_| going(stop))?;
                None
            }
            Some(freeze) => {
                let mut followed = None;
                if !self.clones {
                    let (mut changes, begin) = Changes::follow(freeze, limit, source.logical)?;
                    copy(&source.file, Some(&to), &mut digests, |_| {
                        changes.read();
                        going(stop)
                    })?;
                    changes.catch_up(&source.file, &to, &mut digests, || going(stop))?;
                    followed = Some((changes, begin));
                }
                self.boundary()?;
                freeze.flush()?;
                let (result, pause) = frozen(freeze, limit, |expired| {
                    if source.file.metadata()?.len() != source.logical {
                        return Err(SnapshotError::Changed);
                    }
                    let Some((changes, _)) = &mut followed else {
                        clone_file(&disk, &source.file)?;
                        return Ok(None);
                    };
                    let in_time = || {
                        if expired.load(Ordering::Relaxed) {
                            return Err(SnapshotError::PauseTooLong);
                        }
                        going(stop)
                    };
                    // What changed since it was copied, and nothing else.
                    if let Some(parts) = changes.finish() {
                        copy_parts(&source.file, &to, &parts, in_time)?;
                        return Ok(Some(parts));
                    }
                    copy(&source.file, Some(&to), &mut digests, |_| in_time())?;
                    Ok(None)
                })?;
                if let Some(parts) = result? {
                    rehash(&disk, &parts, &mut digests, || going(stop))?;
                }
                Some(pause + followed.map_or(Duration::ZERO, |(_, begin)| begin))
            }
        };
        if disk.metadata()?.len() != source.logical {
            return Err(SnapshotError::Changed);
        }
        self.boundary()?;
        full_sync(&disk)?;
        if self.clones {
            // It takes nothing yet, and all of this once the volume has been
            // rewritten. The volume can have grown since the first check.
            let needed = usage(&disk)?.allocated;
            let available = self.available(room)?;
            if needed > available {
                return Err(SnapshotError::NoRoom { needed, available });
            }
            copy(&disk, None, &mut digests, |_| going(stop))?;
        } else {
            // Read what the disk kept, not what memory still holds. Space that
            // the volume only holds would count as written while it is there.
            forget(&disk)?;
            forget(&source.file)?;
            matches(&disk, &digests, |_| going(stop))?;
        }
        self.unchanged(source)?;

        let table = digests.concat();
        let snapshot = Snapshot {
            id,
            source: source.identity,
            origin: source.origin,
            created_at_ms,
            logical: source.logical,
            charged: usage(&disk)?.allocated,
            cloned: self.clones,
            pause_ms: pause.map(millis),
            elapsed_ms: millis(started.elapsed()),
            content: Sha256::digest(&table).into(),
            attributes: source.attributes.clone(),
        };
        let payload = serde_json::to_vec(&snapshot).map_err(|_| Error::Journal)?;
        for (name, parts) in [
            (DIGESTS, [&table[..], &[], &[]]),
            (MANIFEST, [MAGIC, &Sha256::digest(&payload)[..], &payload]),
        ] {
            let mut file = pending.file(name)?;
            for part in parts {
                file.write_all(part)?;
            }
            full_sync(&file)?;
            self.boundary()?;
        }
        pending.publish()?;
        self.boundary()?;
        Ok(snapshot)
    }

    /// The copy counts only when the volume still has the writer, or no
    /// writer, that it had when it was opened.
    fn unchanged(&self, source: &Source) -> Result<()> {
        let journal = self.journal()?;
        let same = journal.slot(source.identity).is_some_and(|slot| {
            let entry = journal.entries[slot];
            !entry.deleted && entry.marker() == source.marker
        });
        same.then_some(()).ok_or(SnapshotError::Changed)
    }

    fn journal(&self) -> Result<Journal> {
        let mut tries = 0;
        let _lock = loop {
            match self.volumes.lock_existing() {
                Err(Error::Busy) if tries < 50 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                lock => break lock?,
            }
        };
        let bytes = self.volumes.read_current(self.limits.journal_bytes())?;
        Ok(Journal::decode(&bytes, self.limits)?)
    }

    fn room(&self, listed: &[(SnapshotId, Option<Snapshot>)]) -> Result<Room> {
        let journal = self.journal()?;
        let mut volumes: Vec<_> = journal
            .entries
            .iter()
            .filter(|entry| !entry.deleted)
            .map(|entry| (entry.identity.name(), entry.logical))
            .collect();
        // An interrupted grow or provision still gets its room.
        if let Some(intent) = journal.pending {
            if let Action::Grow(size) | Action::Provision(size) = intent.action {
                volumes.retain(|(name, _)| *name != intent.request.identity.name());
                volumes.push((intent.request.identity.name(), size));
            }
        }
        Ok(Room {
            volumes,
            // A clone takes its full size once the volume has been rewritten.
            clones: listed
                .iter()
                .filter_map(|(_, snapshot)| snapshot.as_ref())
                .filter(|snapshot| snapshot.cloned)
                .map(|snapshot| snapshot.charged)
                .sum(),
        })
    }

    fn available(&self, room: &Room) -> Result<u64> {
        let stat = fs::fstatvfs(&self.directory.directory)?;
        let mut taken = (stat.f_blocks * stat.f_frsize / MARGIN).saturating_add(room.clones);
        for (name, logical) in &room.volumes {
            let used = match fs::statat(
                &self.volumes.directory,
                name.as_str(),
                AtFlags::SYMLINK_NOFOLLOW,
            ) {
                Ok(stat) => stat.st_blocks as u64 * 512,
                Err(Errno::NOENT) => 0,
                Err(error) => return Err(error.into()),
            };
            taken = taken.saturating_add(logical.saturating_sub(used));
        }
        Ok((stat.f_bavail * stat.f_frsize).saturating_sub(taken))
    }

    /// The room a snapshot of `file` takes. A volume can hold space that nothing
    /// was written to yet. A copy leaves that out, as far as nothing has read it
    /// since the machine started, and so does a clone on XFS. One on Btrfs
    /// shares it.
    fn needed(&self, file: &File) -> Result<u64> {
        if self.clones && shares_reserved(file)? {
            return Ok(usage(file)?.allocated);
        }
        let mut needed = 0;
        let mut next = next_data(file, 0)?;
        while let Some(data) = next {
            let hole = fs::seek(file, SeekFrom::Hole(data))?.max(data + 1);
            needed += hole - data;
            next = next_data(file, hole)?;
        }
        Ok(needed)
    }

    fn open_snapshot(&self, id: SnapshotId) -> Result<(Snapshot, File, Vec<Digest>)> {
        let folder = self.folder(id)?;
        let snapshot = read_manifest(&folder, id)?;
        let open = |name| {
            folder
                .open_file(name, OFlags::RDONLY)
                .map_err(|error| match error {
                    Errno::NOENT => SnapshotError::Damaged,
                    error => error.into(),
                })
        };
        let mut table = Vec::new();
        let chunks = snapshot.logical.div_ceil(CHUNK);
        open(DIGESTS)?
            .take(chunks * 32 + 1)
            .read_to_end(&mut table)?;
        let disk = open(DISK)?;
        if table.len() as u64 != chunks * 32
            || Sha256::digest(&table)[..] != snapshot.content
            || disk.metadata()?.len() != snapshot.logical
        {
            return Err(SnapshotError::Damaged);
        }
        let digests = table.as_chunks().0.to_vec();
        Ok((snapshot, disk, digests))
    }

    /// Read the whole snapshot and compare it with what was copied.
    pub fn verify(&self, id: SnapshotId, stop: &AtomicBool) -> Result<Snapshot> {
        let (snapshot, disk, digests) = self.open_snapshot(id)?;
        matches(&disk, &digests, |_| going(stop))?;
        Ok(snapshot)
    }

    /// Fill a new volume from a snapshot and read it back. An interrupted
    /// call can be repeated with the same snapshot; until one finishes, the
    /// volume gets no writer.
    pub fn restore(&self, id: SnapshotId, target: &Target, stop: &AtomicBool) -> Result<Snapshot> {
        let _lock = self.exclusive()?;
        let (snapshot, disk, digests) = self.open_snapshot(id)?;
        // Compare each chunk before it is written, so that a damaged snapshot
        // is told apart from a target that does not keep what it is given.
        self.fill(&snapshot, &digests, target, stop, |write| {
            let mut buffer = vec![0; CHUNK as usize];
            for (index, expected) in digests.iter().enumerate() {
                going(stop)?;
                let start = index as u64 * CHUNK;
                let chunk = read_chunk(&disk, start, snapshot.logical, &mut buffer)?;
                if digest(chunk) != *expected {
                    return Err(SnapshotError::Damaged);
                }
                if *expected != ZEROS {
                    write(index, chunk)?;
                }
            }
            Ok(())
        })?;
        Ok(snapshot)
    }

    /// `data` hands every chunk that is not empty to the function it gets.
    fn fill(
        &self,
        snapshot: &Snapshot,
        digests: &[Digest],
        target: &Target,
        stop: &AtomicBool,
        data: impl FnOnce(&mut dyn FnMut(usize, &[u8]) -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        if snapshot.logical != target.logical {
            return Err(SnapshotError::Refused(Refusal::InvalidSize));
        }
        let file = &target.file;
        let mut restore = Restore {
            snapshot: snapshot.id,
            done: false,
        };
        match restored(file)? {
            Some(old) if old.snapshot != snapshot.id => return Err(SnapshotError::Conflict),
            Some(old) if old.done => return Ok(()),
            Some(_) => {}
            None => {
                if next_data(file, 0)?.is_some() {
                    return Err(SnapshotError::Conflict);
                }
                write_attribute(file, RESTORE, &restore, XattrFlags::CREATE)?;
                full_sync(file)?;
            }
        }
        self.boundary()?;
        let mut half = false;
        data(&mut |index, chunk| {
            write_data(file, index as u64 * CHUNK, chunk)?;
            if !half && index >= digests.len() / 2 {
                half = true;
                self.boundary()?;
            }
            Ok(())
        })?;
        full_sync(file)?;
        self.boundary()?;
        forget(file)?;
        matches(file, digests, |_| going(stop)).map_err(|error| match error {
            SnapshotError::Damaged => SnapshotError::Volume(Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "the new volume did not keep the restored data",
            ))),
            error => error,
        })?;
        for (name, value) in &snapshot.attributes {
            fs::fsetxattr(file, name.as_str(), value, XattrFlags::empty())?;
        }
        write_attribute(file, ORIGIN, &snapshot.origin, XattrFlags::empty())?;
        full_sync(file)?;
        self.boundary()?;
        restore.done = true;
        write_attribute(file, RESTORE, &restore, XattrFlags::REPLACE)?;
        full_sync(file)?;
        Ok(())
    }

    /// Remove a snapshot. False when it was already gone.
    pub fn delete(&self, id: SnapshotId) -> Result<bool> {
        let _lock = self.exclusive()?;
        let pending = format!("{PENDING}{}", id.0);
        // It stops being a snapshot in one step, before its data goes.
        match self
            .directory
            .rename_new(&format!("{READY}{}", id.0), &pending)
        {
            Ok(()) => {}
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        full_sync(&self.directory.directory)?;
        self.boundary()?;
        self.remove_directory(&pending)?;
        Ok(true)
    }

    /// Remove a directory this engine made, by the names it puts there.
    fn remove_directory(&self, name: &str) -> Result<()> {
        let directory = &self.directory.directory;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let folder = File::from(fs::openat(directory, name, flags, Mode::empty())?);
        if !private(&folder.metadata()?, 0o700) {
            return Err(Error::PrivateRoot.into());
        }
        for file in [MANIFEST, DIGESTS, DISK] {
            match fs::unlinkat(&folder, file, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        fs::unlinkat(directory, name, AtFlags::REMOVEDIR)?;
        full_sync(directory)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn probe_clone(&self) -> Result<bool> {
        let pending = Pending::create(self, SnapshotId(Uuid::new_v4()))?;
        let (from, to) = (pending.file(DISK)?, pending.file(DIGESTS)?);
        from.write_all_at(&[1; 4096], 0)?;
        match fs::ioctl_ficlone(&to, &from) {
            Ok(()) => Ok(true),
            Err(Errno::OPNOTSUPP | Errno::NOTTY | Errno::INVAL | Errno::XDEV | Errno::NOSYS) => {
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(target_os = "macos")]
    fn probe_clone(&self) -> Result<bool> {
        Ok(false)
    }
}

/// A snapshot being built. Dropping it removes everything it made.
struct Pending<'a> {
    owner: &'a Snapshots,
    id: SnapshotId,
    folder: Root,
    published: bool,
}

impl<'a> Pending<'a> {
    fn create(owner: &'a Snapshots, id: SnapshotId) -> Result<Self> {
        let name = format!("{PENDING}{}", id.0);
        match fs::mkdirat(&owner.directory.directory, name.as_str(), Mode::RWXU) {
            // An earlier attempt whose own clean-up failed.
            Err(Errno::EXIST) => {
                owner.remove_directory(&name)?;
                fs::mkdirat(&owner.directory.directory, name.as_str(), Mode::RWXU)?;
            }
            made => made?,
        }
        Ok(Self {
            owner,
            id,
            folder: Root::open(&owner.directory.path.join(name))?,
            published: false,
        })
    }

    fn file(&self, name: &str) -> Result<File> {
        Ok(self
            .folder
            .open_file(name, OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)?)
    }

    fn publish(mut self) -> Result<()> {
        full_sync(&self.folder.directory)?;
        self.owner.directory.rename_new(
            &format!("{PENDING}{}", self.id.0),
            &format!("{READY}{}", self.id.0),
        )?;
        self.published = true;
        full_sync(&self.owner.directory.directory)?;
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.published && !self.owner.lost() {
            // What stays behind is removed when the root is opened again.
            let _ = self
                .owner
                .remove_directory(&format!("{PENDING}{}", self.id.0));
        }
    }
}

/// Run `work` while writes are held back. Another thread lets them continue
/// at the limit, also when a read of the disk hangs, and after a panic. The
/// limit covers the freeze itself, during which writes already wait.
fn frozen<T>(
    freeze: &dyn Freeze,
    limit: Duration,
    work: impl FnOnce(&AtomicBool) -> Result<T>,
) -> Result<(Result<T>, Duration)> {
    let expired = AtomicBool::new(false);
    let started = Instant::now();
    std::thread::scope(|scope| {
        let (ready, is_ready) = mpsc::channel();
        let (finished, is_finished) = mpsc::channel::<()>();
        let expired = &expired;
        let guard = std::thread::Builder::new()
            .name("volume-freeze".into())
            .spawn_scoped(scope, move || {
                let froze = freeze.freeze();
                let held = froze.is_ok();
                let _ = ready.send(froze);
                if !held {
                    return Ok(());
                }
                let left = limit.saturating_sub(started.elapsed());
                if is_finished.recv_timeout(left) == Err(RecvTimeoutError::Timeout) {
                    expired.store(true, Ordering::Relaxed);
                }
                freeze.thaw()
            })?;
        is_ready
            .recv()
            .map_err(|_| io::Error::other("the volume could not be paused"))??;
        let result = work(expired);
        drop(finished);
        let thawed = guard
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("the pause ended unexpectedly")));
        let pause = started.elapsed();
        thawed.map_err(SnapshotError::StillPaused)?;
        // The limit can pass between the last read and the release.
        if expired.load(Ordering::Relaxed) || pause > limit {
            return Err(SnapshotError::PauseTooLong);
        }
        Ok((result, pause))
    })
}

fn going(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(SnapshotError::Stopped);
    }
    Ok(())
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

fn read_manifest(folder: &Root, id: SnapshotId) -> Result<Snapshot> {
    let mut bytes = Vec::new();
    match folder.open_file(MANIFEST, OFlags::RDONLY) {
        Ok(file) => file.take(MANIFEST_BYTES).read_to_end(&mut bytes)?,
        Err(Errno::NOENT) => return Err(SnapshotError::Damaged),
        Err(error) => return Err(error.into()),
    };
    bytes
        .strip_prefix(MAGIC)
        .and_then(|body| body.split_at_checked(32))
        .filter(|(checksum, payload)| *checksum == &Sha256::digest(payload)[..])
        .and_then(|(_, payload)| serde_json::from_slice::<Snapshot>(payload).ok())
        .filter(|snapshot| snapshot.id == id)
        .ok_or(SnapshotError::Damaged)
}

/// The next byte at or after `from` that the file has a block for.
fn next_data(file: &File, from: u64) -> Result<Option<u64>> {
    match fs::seek(file, SeekFrom::Data(from)) {
        Ok(at) => Ok(Some(at)),
        Err(Errno::NXIO) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_chunk<'a>(
    file: &File,
    start: u64,
    length: u64,
    buffer: &'a mut [u8],
) -> Result<&'a mut [u8]> {
    let size = CHUNK.min(length - start) as usize;
    let chunk = &mut buffer[..size];
    file.read_exact_at(chunk, start)?;
    Ok(chunk)
}

fn digest(chunk: &[u8]) -> Digest {
    if chunk.iter().all(|byte| *byte == 0) {
        ZEROS
    } else {
        Sha256::digest(chunk).into()
    }
}

/// A copy being written. `take` is asked before each write.
struct To<'a> {
    file: &'a File,
    take: &'a dyn Fn(u64) -> Result<()>,
}

/// Bring `digests`, and `to` with them, up to date with `from`. Only chunks
/// with another digest are written.
fn copy(
    from: &File,
    to: Option<&To<'_>>,
    digests: &mut [Digest],
    mut before: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    let length = from.metadata()?.len();
    if length.div_ceil(CHUNK) != digests.len() as u64 {
        return Err(SnapshotError::Changed);
    }
    let mut buffer = vec![0; CHUNK as usize];
    let mut data = next_data(from, 0)?;
    for (index, known) in digests.iter_mut().enumerate() {
        before(index)?;
        let start = index as u64 * CHUNK;
        if data.is_some_and(|at| at < start) {
            data = next_data(from, start)?;
        }
        let empty = data.is_none_or(|at| at >= start + CHUNK);
        let chunk: &[u8] = if empty {
            &[]
        } else {
            read_chunk(from, start, length, &mut buffer)?
        };
        let now = digest(chunk);
        if now == *known {
            continue;
        }
        if let Some(to) = to {
            if *known != ZEROS {
                clear(to.file, start, CHUNK.min(length - start))?;
            }
            if now != ZEROS {
                (to.take)(written(chunk).map(|part| part.len() as u64).sum())?;
                write_data(to.file, start, chunk)?;
            }
        }
        *known = now;
    }
    Ok(())
}

fn matches(file: &File, digests: &[Digest], before: impl FnMut(usize) -> Result<()>) -> Result<()> {
    let mut actual = vec![ZEROS; digests.len()];
    copy(file, None, &mut actual, before)?;
    if actual != digests {
        return Err(SnapshotError::Damaged);
    }
    Ok(())
}

/// Write the parts of a chunk that are not zero, so that the copy stays as
/// sparse as the volume.
fn write_data(file: &File, start: u64, chunk: &[u8]) -> Result<()> {
    for part in written(chunk) {
        file.write_all_at(&chunk[part.clone()], start + part.start as u64)?;
    }
    Ok(())
}

/// The runs of blocks in `chunk` that hold something. The rest stays a hole.
fn written(chunk: &[u8]) -> impl Iterator<Item = Range<usize>> + '_ {
    const PART: usize = super::BLOCK as usize;
    let mut next = 0;
    std::iter::from_fn(move || {
        let empty = |at: usize| {
            let part = &chunk[at..chunk.len().min(at + PART)];
            part.iter().all(|byte| *byte == 0)
        };
        while next < chunk.len() && empty(next) {
            next += PART;
        }
        let start = next;
        while next < chunk.len() && !empty(next) {
            next += PART;
        }
        (start < next).then(|| start..next.min(chunk.len()))
    })
}

fn clear(file: &File, start: u64, length: u64) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::FallocateFlags;
        let flags = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
        match fs::fallocate(file, flags, start, length) {
            Err(Errno::OPNOTSUPP | Errno::NOSYS) => {}
            done => return Ok(done?),
        }
    }
    file.write_all_at(&vec![0; length as usize], start)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn clone_file(to: &File, from: &File) -> Result<()> {
    Ok(fs::ioctl_ficlone(to, from)?)
}

/// Whether a clone also takes the space that nothing was written to yet.
#[cfg(target_os = "linux")]
fn shares_reserved(file: &File) -> Result<bool> {
    const XFS: fs::FsWord = 0x5846_5342;
    Ok(fs::fstatfs(file)?.f_type != XFS)
}

#[cfg(target_os = "macos")]
fn shares_reserved(_: &File) -> Result<bool> {
    Ok(true)
}

#[cfg(target_os = "macos")]
fn clone_file(_: &File, _: &File) -> Result<()> {
    Err(Errno::OPNOTSUPP.into())
}

/// Drop a flushed file from memory, so that the next read asks the disk.
#[cfg_attr(target_os = "macos", allow(clippy::unnecessary_wraps))]
fn forget(file: &File) -> Result<()> {
    #[cfg(target_os = "linux")]
    fs::fadvise(file, 0, None, fs::Advice::DontNeed)?;
    let _ = file;
    Ok(())
}

#[cfg(test)]
mod tests;
