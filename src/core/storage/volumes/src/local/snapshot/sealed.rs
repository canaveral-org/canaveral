//! Copies of a snapshot for another machine, sealed with a key.
//!
//! A sealed copy is one row of bytes that follows from the snapshot and the
//! key alone, so sending it can go on wherever it stopped. The machine that
//! keeps it needs no key, learns only its size, and cannot change, shorten or
//! mix copies unseen. It is a backup only once it was opened: `check_copy` and
//! `restore_copy` read all of it.
//!
//! The front holds the manifest and every digest, and the chunks follow in
//! their order. A chunk of zeros is not there. The nonces only count, which
//! is safe because the key of the data depends on the whole front, and with
//! that on every byte that is sealed.

use super::{
    digest, going, read_chunk, Digest, Errno, Error, File, Refusal, Result, Room, Snapshot,
    SnapshotError, SnapshotId, Snapshots, Target, CHUNK, MAX_SNAPSHOTS, ROOM_STEP, ZEROS,
};
use crate::disk::{full_sync, read_attribute, try_exclusive, write_attribute};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN},
    hkdf::{Prk, Salt, HKDF_SHA256},
    hmac,
};
use rustix::fs::{self, AtFlags, OFlags, XattrFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    io::{self, Read, Write},
    ops::Range,
    os::unix::fs::FileExt,
    sync::atomic::AtomicBool,
};

const MAGIC: &[u8; 8] = b"CNCOPY1\0";
const PURPOSE: &[u8] = b"canaveral-volume-copy-v1";
/// The magic, the ID of the snapshot, the binding and the size of the front.
const HEADER: usize = 8 + 16 + 32 + 4;
const TAG: u64 = 16;
/// Enough for the digests of 8 TB.
const MAX_FRONT: usize = 64 << 20;

const WHOLE: &str = "copy-";
const INCOMING: &str = "incoming-";
/// How much of an incoming copy is on the disk for certain.
const PROGRESS: &str = "user.canaveral.copy-v1";

/// A key for the copies of snapshots. Whoever has it can read them.
pub type CopyKey = [u8; 32];

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Progress {
    pub received: u64,
    pub length: u64,
}

/// Seals and opens the frames of one copy.
struct Frames {
    header: [u8; HEADER],
    key: LessSafeKey,
}

fn secret(key: &CopyKey) -> Prk {
    Salt::new(HKDF_SHA256, PURPOSE).extract(key)
}

fn unusable(_: ring::error::Unspecified) -> SnapshotError {
    SnapshotError::Volume(Error::Io(io::Error::other("the copy could not be sealed")))
}

/// Says which front this is, to those who have the key.
fn binding(secret: &Prk, id: SnapshotId, front: &[u8]) -> Result<[u8; 32]> {
    let info = [&b"front"[..]];
    let key = secret.expand(&info, hmac::HMAC_SHA256).map_err(unusable)?;
    let mut context = hmac::Context::with_key(&key.into());
    context.update(id.0.as_bytes());
    context.update(front);
    let mut binding = [0; 32];
    binding.copy_from_slice(context.sign().as_ref());
    Ok(binding)
}

impl Frames {
    fn new(secret: &Prk, header: [u8; HEADER]) -> Result<Self> {
        let info = [&b"data"[..], &header];
        let key = secret.expand(&info, &CHACHA20_POLY1305).map_err(unusable)?;
        Ok(Self {
            header,
            key: LessSafeKey::new(UnboundKey::from(key)),
        })
    }

    /// The front is frame 0, and chunk 0 is frame 1.
    fn nonce(frame: u64) -> Nonce {
        let mut nonce = [0; NONCE_LEN];
        nonce[NONCE_LEN - 8..].copy_from_slice(&frame.to_be_bytes());
        Nonce::assume_unique_for_key(nonce)
    }

    fn seal(&self, frame: u64, bytes: &mut Vec<u8>) -> Result<()> {
        self.key
            .seal_in_place_append_tag(Self::nonce(frame), Aad::from(&self.header), bytes)
            .map_err(unusable)
    }

    /// Another key, another place and changed bytes all look the same.
    fn open<'a>(&self, frame: u64, bytes: &'a mut [u8]) -> Result<&'a mut [u8]> {
        self.key
            .open_in_place(Self::nonce(frame), Aad::from(&self.header), bytes)
            .map_err(|_| SnapshotError::Damaged)
    }
}

/// Where each chunk that is not empty is in the copy.
fn places(front: usize, logical: u64, digests: &[Digest]) -> Vec<(usize, Range<u64>)> {
    let mut next = HEADER as u64 + front as u64 + TAG;
    let mut places = Vec::new();
    for (index, digest) in digests.iter().enumerate() {
        if *digest != ZEROS {
            let size = CHUNK.min(logical - index as u64 * CHUNK) + TAG;
            places.push((index, next..next + size));
            next += size;
        }
    }
    places
}

/// A snapshot that is ready to be sent to another machine.
pub struct SealedSource {
    frames: Frames,
    front: Vec<u8>,
    snapshot: Snapshot,
    disk: File,
    digests: Vec<Digest>,
}

impl SealedSource {
    pub(super) fn new(
        key: &CopyKey,
        (snapshot, disk, digests): (Snapshot, File, Vec<Digest>),
    ) -> Result<Self> {
        let manifest = serde_json::to_vec(&snapshot).map_err(|_| Error::Journal)?;
        let mut front = (manifest.len() as u32).to_be_bytes().to_vec();
        front.extend_from_slice(&manifest);
        front.extend_from_slice(digests.as_flattened());
        if front.len() > MAX_FRONT {
            return Err(SnapshotError::Refused(Refusal::Capacity));
        }
        let secret = secret(key);
        let binding = binding(&secret, snapshot.id, &front)?;
        let mut header = [0; HEADER];
        let mut rest = &mut header[..];
        for part in [
            &MAGIC[..],
            snapshot.id.0.as_bytes(),
            &binding,
            &(front.len() as u32).to_be_bytes(),
        ] {
            rest.write_all(part)?;
        }
        Ok(Self {
            frames: Frames::new(&secret, header)?,
            front,
            snapshot,
            disk,
            digests,
        })
    }

    fn places(&self) -> Vec<(usize, Range<u64>)> {
        places(self.front.len(), self.snapshot.logical, &self.digests)
    }

    /// The size of the whole copy.
    pub fn length(&self) -> u64 {
        let front = HEADER as u64 + self.front.len() as u64 + TAG;
        self.places().last().map_or(front, |(_, place)| place.end)
    }

    /// Write the copy from its byte `from` on. A chunk that no longer matches
    /// its digest is never sent.
    pub fn send(&self, from: u64, to: &mut dyn Write, stop: &AtomicBool) -> Result<()> {
        let mut send = |place: Range<u64>, bytes: &[u8]| {
            let skip = from.saturating_sub(place.start) as usize;
            to.write_all(bytes.get(skip..).unwrap_or_default())
        };
        send(0..HEADER as u64, &self.frames.header)?;
        let start = HEADER as u64 + self.front.len() as u64 + TAG;
        let mut bytes = Vec::new();
        if from < start {
            bytes.extend_from_slice(&self.front);
            self.frames.seal(0, &mut bytes)?;
            send(HEADER as u64..start, &bytes)?;
        }
        let mut buffer = vec![0; CHUNK as usize];
        for (index, place) in self.places() {
            if place.end <= from {
                continue;
            }
            going(stop)?;
            let at = index as u64 * CHUNK;
            let chunk = read_chunk(&self.disk, at, self.snapshot.logical, &mut buffer)?;
            if digest(chunk) != self.digests[index] {
                return Err(SnapshotError::Damaged);
            }
            bytes.clear();
            bytes.extend_from_slice(chunk);
            self.frames.seal(1 + index as u64, &mut bytes)?;
            send(place, &bytes)?;
        }
        Ok(to.flush()?)
    }
}

/// A whole copy that was opened with its key.
struct Opened {
    frames: Frames,
    file: File,
    snapshot: Snapshot,
    digests: Vec<Digest>,
    places: Vec<(usize, Range<u64>)>,
}

impl Opened {
    fn new(id: SnapshotId, key: &CopyKey, file: File) -> Result<Self> {
        let length = file.metadata()?.len();
        let mut header = [0; HEADER];
        let read = |bytes: &mut [u8], at: u64| match file.read_exact_at(bytes, at) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Err(SnapshotError::Damaged)
            }
            read => Ok(read?),
        };
        read(&mut header, 0)?;
        let size = u32::from_be_bytes(header[HEADER - 4..].try_into().unwrap_or_default()) as usize;
        let named = header[..8] == *MAGIC && header[8..24] == *id.0.as_bytes();
        if !named || size > MAX_FRONT {
            return Err(SnapshotError::Damaged);
        }
        let secret = secret(key);
        let frames = Frames::new(&secret, header)?;
        let mut front = vec![0; size + TAG as usize];
        read(&mut front, HEADER as u64)?;
        let front = &*frames.open(0, &mut front)?;
        if binding(&secret, id, front)? != header[24..56] {
            return Err(SnapshotError::Damaged);
        }
        let (snapshot, digests) = contents(front, id).ok_or(SnapshotError::Damaged)?;
        let places = places(size, snapshot.logical, &digests);
        let end = HEADER as u64 + size as u64 + TAG;
        if length != places.last().map_or(end, |(_, place)| place.end) {
            return Err(SnapshotError::Damaged);
        }
        Ok(Self {
            frames,
            file,
            snapshot,
            digests,
            places,
        })
    }

    /// Hand over every chunk that is not empty, each checked.
    fn chunks(&self, mut each: impl FnMut(usize, &[u8]) -> Result<()>) -> Result<()> {
        let mut buffer = vec![0; (CHUNK + TAG) as usize];
        for (index, place) in &self.places {
            let sealed = &mut buffer[..(place.end - place.start) as usize];
            self.file.read_exact_at(sealed, place.start)?;
            let chunk = &*self.frames.open(1 + *index as u64, sealed)?;
            if digest(chunk) != self.digests[*index] {
                return Err(SnapshotError::Damaged);
            }
            each(*index, chunk)?;
        }
        Ok(())
    }
}

fn contents(front: &[u8], id: SnapshotId) -> Option<(Snapshot, Vec<Digest>)> {
    let (size, rest) = front.split_first_chunk::<4>()?;
    let (manifest, table) = rest.split_at_checked(u32::from_be_bytes(*size) as usize)?;
    let snapshot: Snapshot = serde_json::from_slice(manifest).ok()?;
    let (digests, []) = table.as_chunks::<32>() else {
        return None;
    };
    let whole = snapshot.id == id
        && digests.len() as u64 == snapshot.logical.div_ceil(CHUNK)
        && Sha256::digest(table)[..] == snapshot.content;
    whole.then(|| (snapshot, digests.to_vec()))
}

impl Snapshots {
    /// Open a snapshot to send it to another machine.
    pub fn seal(&self, id: SnapshotId, key: &CopyKey) -> Result<SealedSource> {
        SealedSource::new(key, self.open_snapshot(id)?)
    }

    pub(super) fn copy_file(&self, prefix: &str, id: SnapshotId) -> Result<Option<File>> {
        match self
            .directory
            .open_file(&format!("{prefix}{}", id.0), OFlags::RDWR)
        {
            Ok(file) => Ok(Some(file)),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The copies that this machine keeps for others, and how far each is.
    pub fn copies(&self) -> Result<Vec<(SnapshotId, Progress)>> {
        let mut found = Vec::new();
        for prefix in [WHOLE, INCOMING] {
            for name in self.names(prefix)? {
                let id = name[prefix.len()..].parse::<SnapshotId>()?;
                // One that is whole or gone by now is not in this list twice.
                if let Some(progress) = self.progress_of(prefix, id)? {
                    if !found.iter().any(|(known, _)| *known == id) {
                        found.push((id, progress));
                    }
                }
            }
        }
        found.sort_by_key(|(id, _)| *id);
        Ok(found)
    }

    fn progress_of(&self, prefix: &str, id: SnapshotId) -> Result<Option<Progress>> {
        let Some(file) = self.copy_file(prefix, id)? else {
            return Ok(None);
        };
        if prefix == INCOMING {
            return Ok(Some(read_attribute(&file, PROGRESS)?.unwrap_or_default()));
        }
        let length = file.metadata()?.len();
        Ok(Some(Progress {
            received: length,
            length,
        }))
    }

    /// Where the sender of a copy with this length has to go on.
    pub fn progress(&self, id: SnapshotId, length: u64) -> Result<u64> {
        for prefix in [WHOLE, INCOMING] {
            match self.progress_of(prefix, id)? {
                Some(known) if known.length == length => return Ok(known.received),
                Some(_) if prefix == WHOLE => return Err(SnapshotError::Conflict),
                _ => {}
            }
        }
        Ok(0)
    }

    /// Take the bytes of a copy from `progress` on. What arrived before an
    /// interruption stays, except when there is no room for the rest.
    pub fn receive(
        &self,
        id: SnapshotId,
        length: u64,
        from: &mut dyn Read,
        stop: &AtomicBool,
    ) -> Result<()> {
        let received = self.progress(id, length)?;
        if received == length && self.copy_file(WHOLE, id)?.is_some() {
            return Ok(());
        }
        let name = format!("{INCOMING}{}", id.0);
        let file = match self.copy_file(INCOMING, id)? {
            Some(file) => file,
            None => {
                // Leave a name free for the pending directory of a removal.
                if self.directory.scan(MAX_SNAPSHOTS)?.len() + 1 >= MAX_SNAPSHOTS {
                    return Err(SnapshotError::Refused(Refusal::Capacity));
                }
                let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL;
                self.directory.open_file(&name, flags)?
            }
        };
        if !try_exclusive(&file)? {
            return Err(SnapshotError::Busy);
        }
        let room = self.room(&self.list()?)?;
        let taken = self.fill_incoming(&file, Progress { received, length }, from, &room, stop);
        if let Err(error) = taken {
            let full = match &error {
                SnapshotError::NoRoom { .. } => true,
                SnapshotError::Volume(error) => super::no_space(error),
                _ => false,
            };
            if full {
                self.delete_copy(id)?;
            }
            return Err(error);
        }
        self.boundary()?;
        self.directory
            .rename_new(&name, &format!("{WHOLE}{}", id.0))?;
        full_sync(&self.directory.directory)?;
        self.boundary()
    }

    fn fill_incoming(
        &self,
        file: &File,
        mut progress: Progress,
        from: &mut dyn Read,
        room: &Room,
        stop: &AtomicBool,
    ) -> Result<()> {
        // Nobody knows whether later bytes reached the disk.
        file.set_len(progress.received)?;
        let mut buffer = vec![0; 1 << 20];
        while progress.received < progress.length {
            let left = progress.length - progress.received;
            let available = self.available(room)?;
            if left > available {
                return Err(SnapshotError::NoRoom {
                    needed: left,
                    available,
                });
            }
            let step = progress.received + left.min(ROOM_STEP);
            let mut taken = Ok(());
            while progress.received < step && taken.is_ok() {
                going(stop)?;
                let size = (step - progress.received).min(buffer.len() as u64) as usize;
                taken = match from.read(&mut buffer[..size]) {
                    Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(read) => {
                        file.write_all_at(&buffer[..read], progress.received)?;
                        progress.received += read as u64;
                        Ok(())
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(()),
                    Err(error) => Err(error),
                };
            }
            full_sync(file)?;
            self.boundary()?;
            write_attribute(file, PROGRESS, &progress, XattrFlags::empty())?;
            taken?;
        }
        Ok(full_sync(file)?)
    }

    fn open_copy(&self, id: SnapshotId, key: &CopyKey) -> Result<Opened> {
        let file = self.copy_file(WHOLE, id)?.ok_or(SnapshotError::Missing)?;
        // Read what the disk kept.
        super::forget(&file)?;
        Opened::new(id, key, file)
    }

    /// Open all of a copy, as a restore would, without a new volume.
    pub fn check_copy(&self, id: SnapshotId, key: &CopyKey, stop: &AtomicBool) -> Result<Snapshot> {
        let copy = self.open_copy(id, key)?;
        copy.chunks(|_, _| going(stop))?;
        Ok(copy.snapshot)
    }

    /// Fill a new volume from a copy, as `restore` does from a snapshot.
    pub fn restore_copy(
        &self,
        id: SnapshotId,
        key: &CopyKey,
        target: &Target,
        stop: &AtomicBool,
    ) -> Result<Snapshot> {
        let _lock = self.exclusive()?;
        let copy = self.open_copy(id, key)?;
        self.fill(&copy.snapshot, &copy.digests, target, stop, |write| {
            copy.chunks(|index, chunk| {
                going(stop)?;
                write(index, chunk)
            })
        })?;
        Ok(copy.snapshot)
    }

    /// Remove a copy, whole or not. False when it was already gone.
    pub fn delete_copy(&self, id: SnapshotId) -> Result<bool> {
        let mut found = false;
        for prefix in [WHOLE, INCOMING] {
            let name = format!("{prefix}{}", id.0);
            match fs::unlinkat(&self.directory.directory, name.as_str(), AtFlags::empty()) {
                Ok(()) => found = true,
                Err(Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        if found {
            full_sync(&self.directory.directory)?;
        }
        Ok(found)
    }
}
