//! Reads the plain disk out of a publisher's qcow2 file.
//!
//! A qcow2 file can name other files on the host as its contents. This reader
//! takes one open file, never a name, and refuses every feature that a
//! published image does not need.

use flate2::{Decompress, FlushDecompress};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;

const MAGIC: [u8; 4] = *b"QFI\xfb";
const V3_HEADER: u64 = 104;
const OFFSET: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
const ZERO: u64 = 1;
/// Refcounts that were not written back do not matter to a reader.
const DIRTY: u64 = 1 << 0;
const CORRUPT: u64 = 1 << 1;
const EXTERNAL_DATA: u64 = 1 << 2;
/// Says that the compression byte is used. The byte itself is checked.
const COMPRESSION_TYPE: u64 = 1 << 3;

/// The contents of the disk, from its first byte to its last.
pub(crate) struct Disk {
    file: File,
    size: u64,
    cluster_bits: u32,
    l1: Vec<u64>,
    l2: Vec<u64>,
    /// Which entry of `l1` is loaded in `l2`.
    loaded: Option<usize>,
    /// The next cluster to decode, and what is left of the decoded one.
    next: u64,
    cluster: Vec<u8>,
    used: usize,
    packed: Vec<u8>,
}

#[derive(Debug)]
struct Refused(&'static str);

impl std::fmt::Display for Refused {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(self.0)
    }
}

impl std::error::Error for Refused {}

fn refuse(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, Refused(reason))
}

/// Why this reader refused a file.
pub(crate) fn reason(error: &io::Error) -> &'static str {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Refused>())
        .map_or("it is damaged", |refused| refused.0)
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

fn table(file: &File, offset: u64, entries: usize) -> io::Result<Vec<u64>> {
    let mut bytes = vec![0; entries * 8];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes
        .as_chunks()
        .0
        .iter()
        .map(|entry| u64::from_be_bytes(*entry))
        .collect())
}

/// Whether the file says it is qcow2.
pub(crate) fn detect(file: &File) -> io::Result<bool> {
    let mut magic = [0; 4];
    match file.read_exact_at(&mut magic, 0) {
        Ok(()) => Ok(magic == MAGIC),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

impl Disk {
    pub(crate) fn open(file: File, max_bytes: u64) -> io::Result<Self> {
        let mut head = [0; V3_HEADER as usize + 1];
        file.read_exact_at(&mut head, 0)?;
        if head[..4] != MAGIC {
            return Err(refuse("it is not a qcow2 file"));
        }
        let version = be32(&head, 4);
        if !matches!(version, 2 | 3) {
            return Err(refuse("this version of qcow2 is not supported"));
        }
        if be64(&head, 8) != 0 {
            return Err(refuse("it depends on another file"));
        }
        if be32(&head, 32) != 0 {
            return Err(refuse("it is encrypted"));
        }
        if version == 3 {
            let features = be64(&head, 72);
            if features & EXTERNAL_DATA != 0 {
                return Err(refuse("it depends on another file"));
            }
            if features & CORRUPT != 0 {
                return Err(refuse("it is marked as damaged"));
            }
            if features & !(DIRTY | COMPRESSION_TYPE) != 0 {
                return Err(refuse("it uses a qcow2 feature that is not supported"));
            }
            let length = u64::from(be32(&head, 100));
            if features & COMPRESSION_TYPE != 0 && (length <= V3_HEADER || head[104] != 0) {
                return Err(refuse("it uses a compression that is not supported"));
            }
        }
        let cluster_bits = be32(&head, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(refuse("its cluster size is not valid"));
        }
        let size = be64(&head, 24);
        if size == 0 || !size.is_multiple_of(512) {
            return Err(refuse("its disk size is not valid"));
        }
        if size > max_bytes {
            return Err(refuse("its disk is larger than the limit"));
        }
        // One second-level table is one cluster of eight-byte entries.
        let entries = size.div_ceil(1 << (2 * cluster_bits - 3));
        if u64::from(be32(&head, 36)) < entries {
            return Err(refuse("its tables do not cover the disk"));
        }
        // The table can only be as long as the file, whatever the size says.
        if entries.saturating_mul(8) > file.metadata()?.len() {
            return Err(refuse("its tables do not cover the disk"));
        }
        let l1 = table(&file, be64(&head, 40), entries as usize)?;
        Ok(Self {
            file,
            size,
            cluster_bits,
            l1,
            l2: Vec::new(),
            loaded: None,
            next: 0,
            cluster: Vec::new(),
            used: 0,
            packed: Vec::new(),
        })
    }

    fn decode(&mut self) -> io::Result<()> {
        let bytes = 1_usize << self.cluster_bits;
        let entries = bytes / 8;
        let (index, slot) = (
            (self.next / entries as u64) as usize,
            (self.next % entries as u64) as usize,
        );
        let start = self.next << self.cluster_bits;
        let len = (self.size - start).min(bytes as u64) as usize;
        self.next += 1;
        self.used = 0;
        self.cluster.clear();
        self.cluster.resize(bytes, 0);

        let offset = self.l1[index] & OFFSET;
        if offset != 0 {
            if self.loaded != Some(index) {
                self.loaded = None;
                self.l2 = table(&self.file, offset, entries)?;
                self.loaded = Some(index);
            }
            let entry = self.l2[slot];
            if entry & COMPRESSED != 0 {
                self.inflate(entry)?;
            } else if entry & ZERO == 0 && entry & OFFSET != 0 {
                // The last cluster of a disk may be shorter in the file.
                self.file
                    .read_exact_at(&mut self.cluster[..len], entry & OFFSET)?;
            }
        }
        self.cluster.truncate(len);
        Ok(())
    }

    fn inflate(&mut self, entry: u64) -> io::Result<()> {
        let shift = 62 - (self.cluster_bits - 8);
        let offset = entry & ((1 << shift) - 1);
        let sectors = ((entry & (COMPRESSED - 1)) >> shift) + 1;
        let packed = (sectors * 512 - offset % 512) as usize;
        self.packed.resize(packed, 0);
        let mut read = 0;
        // The last sector may lie beyond the end of the file.
        while read < packed {
            match self
                .file
                .read_at(&mut self.packed[read..], offset + read as u64)?
            {
                0 => break,
                count => read += count,
            }
        }
        let mut stream = Decompress::new(false);
        stream
            .decompress(
                &self.packed[..read],
                &mut self.cluster,
                FlushDecompress::Finish,
            )
            .map_err(|_| refuse("part of it cannot be unpacked"))?;
        if stream.total_out() != self.cluster.len() as u64 {
            return Err(refuse("part of it cannot be unpacked"));
        }
        Ok(())
    }
}

impl Read for Disk {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.used == self.cluster.len() {
            if self.next << self.cluster_bits >= self.size {
                return Ok(0);
            }
            if let Err(error) = self.decode() {
                // A caller that reads on gets the error again, never zeros.
                self.cluster.clear();
                self.next -= 1;
                return Err(error);
            }
        }
        let count = out.len().min(self.cluster.len() - self.used);
        out[..count].copy_from_slice(&self.cluster[self.used..self.used + count]);
        self.used += count;
        Ok(count)
    }
}

#[cfg(test)]
pub(crate) mod tests;
