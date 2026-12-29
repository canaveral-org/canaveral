//! Copy one volume to another machine over a byte stream.
//!
//! Both sides hash the volume block by block and only blocks that differ
//! cross the stream, so the same exchange makes the first copy, continues an
//! interrupted one and sends the last difference. The stream itself is the
//! caller's: this module neither authenticates nor encrypts it.
//!
//! Neither side can touch a writer's data. The source never writes. The
//! target only opens a copy that has never had a writer, and keeps the copy's
//! exclusive lock while it fills it.

use crate::disk::{exclusive, full_sync, marker, try_exclusive, usage};
use crate::local::snapshot::{restored, Restore};
use crate::local::{Identity, MarkerState};
use crate::{Error, Floors, LocalVolumes, Refusal};
use rustix::fs::{self, FlockOperation, SeekFrom};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};
use uuid::Uuid;

/// Volumes are compared and sent in blocks of this size.
pub const BLOCK_BYTES: usize = 4 << 20;
const MAGIC: &[u8; 8] = b"CNVCOPY1";
const HEADER: usize = 25;
const SAME: u8 = 0;
const ZERO: u8 = 1;
const DATA: u8 = 2;

type Hash = [u8; 32];

/// Whether the source may still have a writer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pass {
    /// A head start while the volume is in use. The result is no volume
    /// state that ever existed and only shortens the final pass.
    Live,
    /// The volume is detached and stays so. Only this result is a copy.
    Final,
}

impl Pass {
    fn tag(self) -> u8 {
        match self {
            Self::Live => 0,
            Self::Final => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Copied {
    pub pass: Pass,
    /// Over the pass, the size, the origin and every block, in order. A live
    /// result therefore never equals a final one.
    pub digest: Hash,
    /// The caller's label for the content, carried unchanged.
    pub origin: Option<Uuid>,
    pub logical: u64,
    /// The bytes that differed and crossed the stream.
    pub sent: u64,
}

/// A copy to read. It holds no lock: a writer that attaches during a final
/// pass makes that pass fail and is never kept out.
#[derive(Debug)]
pub struct CopySource {
    file: File,
    marker: MarkerState,
    restored: Option<Restore>,
    logical: u64,
    pass: Pass,
    block: usize,
}

/// A copy to fill, locked against every writer until it is dropped.
#[derive(Debug)]
pub struct CopyTarget {
    file: File,
    marker: MarkerState,
    logical: u64,
    pass: Pass,
    block: usize,
}

impl Drop for CopyTarget {
    fn drop(&mut self) {
        // A descriptor that a concurrent fork inherited must not keep it.
        let _ = fs::flock(&self.file, FlockOperation::Unlock);
    }
}

impl LocalVolumes {
    /// Open a copy as the source of a transfer.
    pub fn read_copy(
        &self,
        identity: Identity,
        pass: Pass,
        floors: &Floors,
    ) -> Result<Result<CopySource, Refusal>, Error> {
        let admit = |marker: &MarkerState| pass == Pass::Live || !marker.is_attached();
        // A loop device or inherited descriptor can outlive a detach.
        let lock = |file: &File| Ok(pass == Pass::Live || exclusive(file)?.is_some());
        let opened = self.transfer_file(identity, floors, admit, lock)?;
        let (file, marker, logical) = match opened {
            Ok(opened) => opened,
            Err(refusal) => return Ok(Err(refusal)),
        };
        Ok(Ok(CopySource {
            restored: restored(&file)?,
            file,
            marker,
            logical,
            pass,
            block: BLOCK_BYTES,
        }))
    }

    /// Open a provisioned copy that never had a writer, to be filled.
    pub fn fill_copy(
        &self,
        identity: Identity,
        pass: Pass,
        floors: &Floors,
    ) -> Result<Result<CopyTarget, Refusal>, Error> {
        let admit = |marker: &MarkerState| !marker.had_writer();
        let opened = self.transfer_file(identity, floors, admit, try_exclusive)?;
        let (file, marker, logical) = match opened {
            Ok(opened) => opened,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let target = CopyTarget {
            file,
            marker,
            logical,
            pass,
            block: BLOCK_BYTES,
        };
        // It holds a snapshot, and a repeated restore would report it done.
        if restored(&target.file)?.is_some() {
            return Ok(Err(Refusal::Existing));
        }
        Ok(Ok(target))
    }
}

impl CopySource {
    pub fn disk(&self) -> &File {
        &self.file
    }

    /// Answer one target. `origin` labels the content for it. `stop` ends
    /// the exchange at the next block; the caller also closes the stream.
    /// A final pass first stores what the disk does not hold yet, which can
    /// take long.
    pub fn serve(
        &self,
        mut reader: impl Read,
        mut writer: impl Write,
        origin: Option<Uuid>,
        stop: &AtomicBool,
    ) -> Result<Copied, Error> {
        if self.pass == Pass::Final {
            uncached(&self.file)?;
        }
        writer.write_all(&header(self.pass, self.block, self.logical))?;
        writer.write_all(origin.unwrap_or_default().as_bytes())?;
        let mut summary = Summary::new(self.pass, self.logical, origin);
        let mut buffer = vec![0; self.block];
        let mut sent = 0;
        for index in 0..blocks(self.logical, self.block) {
            check(stop)?;
            let (hash, data) = read_block(&self.file, self.logical, index, &mut buffer)?;
            let mut held = [0; 32];
            reader.read_exact(&mut held)?;
            if held == hash {
                writer.write_all(&[SAME])?;
            } else if let Some(data) = data {
                writer.write_all(&[DATA])?;
                writer.write_all(&hash)?;
                writer.write_all(data)?;
                sent += data.len() as u64;
            } else {
                writer.write_all(&[ZERO])?;
            }
            summary.add(&hash);
        }
        // An attach or a restore since the open could have changed any block
        // already read, and a grown volume has more of them.
        if self.pass == Pass::Final
            && (marker(&self.file)? != Some(self.marker)
                || restored(&self.file)? != self.restored
                || usage(&self.file)?.logical != self.logical)
        {
            return Err(Error::Busy);
        }
        let digest = summary.finish();
        writer.write_all(&digest)?;
        writer.flush()?;
        Ok(Copied {
            pass: self.pass,
            digest,
            origin,
            logical: self.logical,
            sent,
        })
    }
}

impl CopyTarget {
    pub fn disk(&self) -> &File {
        &self.file
    }

    /// Make this copy equal to the source. Success means that every block is
    /// on disk and was read from there, and returns the copy still locked.
    /// `close` must end the stream in both directions; either half calls it
    /// when the exchange cannot go on. It first stores what an earlier attempt
    /// left in the cache, which can take long.
    ///
    /// A failure gives the copy up: a write that the disk refused can stay
    /// in the cache as if it were stored. Only the next fetch starts again
    /// from what the disk holds.
    pub fn fetch(
        self,
        mut reader: impl Read,
        writer: impl Write + Send,
        stop: &AtomicBool,
        close: impl Fn() + Sync,
    ) -> Result<(Self, Copied), Error> {
        // An earlier attempt may have left pages that never reached the
        // disk. Compare with what is stored, not with what is cached.
        uncached(&self.file)?;
        let (hashes, received) = std::thread::scope(|scope| {
            // Hash ahead of the replies: the source hashes at the same time.
            // A block is only written after its own hash was sent.
            let hashes = scope.spawn(|| {
                let hashes = self.send_hashes(writer, stop);
                if hashes.is_err() {
                    close();
                }
                hashes
            });
            let received = self.receive(&mut reader, stop);
            if received.is_err() {
                close();
            }
            let hashes = hashes
                .join()
                .unwrap_or_else(|_| Err(invalid("volume copy hashing failed")));
            (hashes, received)
        });
        // The receiving half names the cause when both fail.
        let received = received?;
        let mut hashes = hashes?;
        full_sync(&self.file)?;
        uncached(&self.file)?;
        let mut buffer = vec![0; self.block];
        for (index, sent) in received.written {
            check(stop)?;
            let stored = read_block(&self.file, self.logical, index, &mut buffer)?.0;
            if stored != sent {
                return Err(invalid("volume copy did not reach the disk"));
            }
            hashes[index] = stored;
        }
        let mut summary = Summary::new(self.pass, self.logical, received.origin);
        for hash in &hashes {
            summary.add(hash);
        }
        let digest = summary.finish();
        if digest != received.digest {
            return Err(invalid("volume copy checksum does not match"));
        }
        if marker(&self.file)? != Some(self.marker) {
            return Err(Error::Busy);
        }
        let copied = Copied {
            pass: self.pass,
            digest,
            origin: received.origin,
            logical: self.logical,
            sent: received.sent,
        };
        Ok((self, copied))
    }

    /// Hash what this copy holds and send it. The result covers every block.
    fn send_hashes(&self, mut writer: impl Write, stop: &AtomicBool) -> Result<Vec<Hash>, Error> {
        let mut buffer = vec![0; self.block];
        let mut hashes = Vec::new();
        for index in 0..blocks(self.logical, self.block) {
            check(stop)?;
            let (hash, _) = read_block(&self.file, self.logical, index, &mut buffer)?;
            writer.write_all(&hash)?;
            hashes.push(hash);
        }
        writer.flush()?;
        Ok(hashes)
    }

    fn receive(&self, reader: &mut impl Read, stop: &AtomicBool) -> Result<Received, Error> {
        let mut header = [0; HEADER];
        reader.read_exact(&mut header)?;
        if header != self::header(self.pass, self.block, self.logical) {
            // Nothing is damaged. The source may only be a pass behind.
            let message = "volume copy source does not match";
            return Err(io::Error::new(io::ErrorKind::Unsupported, message).into());
        }
        let mut origin = [0; 16];
        reader.read_exact(&mut origin)?;
        let origin = Uuid::from_bytes(origin);
        let mut received = Received {
            origin: (!origin.is_nil()).then_some(origin),
            digest: [0; 32],
            written: Vec::new(),
            sent: 0,
        };
        let mut buffer = vec![0; self.block];
        for index in 0..blocks(self.logical, self.block) {
            check(stop)?;
            let (offset, length) = span(self.logical, index, self.block);
            let mut kind = [0];
            reader.read_exact(&mut kind)?;
            match kind[0] {
                SAME => {}
                ZERO => {
                    clear(&self.file, offset, length)?;
                    received.written.push((index, zero_hash(length)));
                }
                DATA => {
                    let mut hash = [0; 32];
                    reader.read_exact(&mut hash)?;
                    let data = &mut buffer[..length];
                    reader.read_exact(data)?;
                    if hash != Hash::from(Sha256::digest(&*data)) {
                        return Err(invalid("volume copy block is damaged"));
                    }
                    self.file.write_all_at(data, offset)?;
                    received.written.push((index, hash));
                    received.sent += length as u64;
                }
                _ => return Err(invalid("volume copy reply is unknown")),
            }
        }
        reader.read_exact(&mut received.digest)?;
        Ok(received)
    }
}

/// What the source said, before any of it was read back.
struct Received {
    origin: Option<Uuid>,
    digest: Hash,
    written: Vec<(usize, Hash)>,
    sent: u64,
}

struct Summary(Sha256);

impl Summary {
    fn new(pass: Pass, logical: u64, origin: Option<Uuid>) -> Self {
        let mut hash = Sha256::new();
        hash.update(MAGIC);
        hash.update([pass.tag()]);
        hash.update(logical.to_le_bytes());
        hash.update(origin.unwrap_or_default().as_bytes());
        Self(hash)
    }

    fn add(&mut self, block: &Hash) {
        self.0.update(block);
    }

    fn finish(self) -> Hash {
        self.0.finalize().into()
    }
}

fn header(pass: Pass, block: usize, logical: u64) -> [u8; HEADER] {
    let mut header = [0; HEADER];
    header[..8].copy_from_slice(MAGIC);
    header[8..16].copy_from_slice(&(block as u64).to_le_bytes());
    header[16..24].copy_from_slice(&logical.to_le_bytes());
    header[24] = pass.tag();
    header
}

fn blocks(logical: u64, block: usize) -> usize {
    logical.div_ceil(block as u64) as usize
}

fn span(logical: u64, index: usize, block: usize) -> (u64, usize) {
    let offset = index as u64 * block as u64;
    (offset, (logical - offset).min(block as u64) as usize)
}

fn zero_hash(length: usize) -> Hash {
    static FULL: OnceLock<Hash> = OnceLock::new();
    let hash = |length| Sha256::digest(vec![0; length]).into();
    if length == BLOCK_BYTES {
        *FULL.get_or_init(|| hash(BLOCK_BYTES))
    } else {
        hash(length)
    }
}

/// Hash one block. A block of zeros returns no data.
fn read_block<'a>(
    file: &File,
    logical: u64,
    index: usize,
    buffer: &'a mut [u8],
) -> Result<(Hash, Option<&'a [u8]>), Error> {
    let (offset, length) = span(logical, index, buffer.len());
    // Most of a new volume is a hole. Do not read it to learn that.
    let hole = match fs::seek(file, SeekFrom::Data(offset)) {
        Ok(data) => data >= offset + length as u64,
        Err(Errno::NXIO) => true,
        Err(Errno::INVAL | Errno::OPNOTSUPP) => false,
        Err(error) => return Err(error.into()),
    };
    if hole {
        return Ok((zero_hash(length), None));
    }
    let data = &mut buffer[..length];
    file.read_exact_at(data, offset)?;
    if data.iter().all(|byte| *byte == 0) {
        return Ok((zero_hash(length), None));
    }
    Ok((Sha256::digest(&*data).into(), Some(data)))
}

/// Make a block read as zeros. It keeps its space, which is reserved for the
/// volume.
fn clear(file: &File, offset: u64, length: usize) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        use fs::FallocateFlags as Flags;
        let zero = Flags::ZERO_RANGE | Flags::KEEP_SIZE;
        match fs::fallocate(file, zero, offset, length as u64) {
            Err(Errno::OPNOTSUPP | Errno::NOSYS) => {}
            done => return Ok(done?),
        }
    }
    Ok(file.write_all_at(&vec![0; length], offset)?)
}

/// Flush the file and drop its cached pages, so that a read returns what the
/// disk holds.
fn uncached(file: &File) -> Result<(), Error> {
    full_sync(file)?;
    #[cfg(target_os = "linux")]
    fs::fadvise(file, 0, None, fs::Advice::DontNeed)?;
    #[cfg(target_os = "macos")]
    fs::fcntl_nocache(file, true)?;
    Ok(())
}

fn check(stop: &AtomicBool) -> Result<(), Error> {
    if stop.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "volume copy stopped").into());
    }
    Ok(())
}

fn invalid(message: &'static str) -> Error {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

#[cfg(test)]
mod tests;
