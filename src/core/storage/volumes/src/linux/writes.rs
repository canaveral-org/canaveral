//! Which parts of a mounted disk are written, from the kernel's block trace.
//! A copy of the disk then only has to read those again.
use crate::snapshot::Writes;
use rustix::{
    fs::{self, Mode, OFlags},
    mount::{self, FsMountFlags, FsOpenFlags, MountAttrFlags},
};
use std::{
    fs::File,
    io::{self, Read},
    ops::Range,
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};

// From the kernel's include/uapi/linux/fs.h and blktrace_api.h.
const BLKTRACESETUP: u32 = 0xc048_1273;
const BLKTRACESTART: u32 = 0x1274;
const BLKTRACESTOP: u32 = 0x1275;
const BLKTRACETEARDOWN: u32 = 0x1276;
/// The two kinds of a record that count here. Their bits are the same in the
/// mask of a trace and, shifted, in the action of its records.
const WRITE: u32 = 1 << 1;
const QUEUE: u32 = 1 << 4;
const KIND_SHIFT: u32 = 16;
/// "ea" and the version of the record.
const MAGIC: u32 = 0x6561_7407;
const RECORD: usize = 48;
const SECTOR: u64 = 512;
/// For each CPU. It has to hold what is written between two reads.
const BUFFER_BYTES: u32 = 256 << 10;
const BUFFERS: u32 = 8;

#[repr(C)]
struct Setup {
    name: [u8; 32],
    kinds: u16,
    buffer_bytes: u32,
    buffers: u32,
    start: u64,
    end: u64,
    process: u32,
}
const _: () = assert!(size_of::<Setup>() == 72);

/// The writes to one disk. The kernel stops following them when this is
/// dropped.
pub struct DiskWrites {
    device: File,
    folder: OwnedFd,
    traces: Vec<Trace>,
}

/// What one CPU recorded.
struct Trace {
    file: File,
    /// The start of a record whose end was not there yet.
    partial: Vec<u8>,
}

impl DiskWrites {
    /// Prepare to follow the disk of the filesystem mounted at `directory`.
    /// An error when the kernel or its settings do not allow it.
    pub fn new(directory: BorrowedFd<'_>) -> io::Result<Self> {
        let device = device_of(directory)?;
        let mut setup = Setup {
            name: [0; 32],
            kinds: QUEUE as u16,
            buffer_bytes: BUFFER_BYTES,
            buffers: BUFFERS,
            start: 0,
            end: 0,
            process: 0,
        };
        let mut result = prepare(&device, &mut setup);
        if result
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(libc::EBUSY))
        {
            // A process that ended in the middle of a snapshot left it. The
            // disk of a volume has no other user.
            let _ = request(&device, BLKTRACESTOP);
            let _ = request(&device, BLKTRACETEARDOWN);
            result = prepare(&device, &mut setup);
        }
        result?;
        // From here on dropping it ends the trace.
        let mut writes = Self {
            folder: debug_folder(&setup.name).inspect_err(|_| {
                let _ = request(&device, BLKTRACETEARDOWN);
            })?,
            device,
            traces: Vec::new(),
        };
        for cpu in writes.cpus()? {
            let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let file = fs::openat(&writes.folder, format!("trace{cpu}"), flags, Mode::empty())?;
            writes.traces.push(Trace {
                file: file.into(),
                partial: Vec::new(),
            });
        }
        if writes.traces.is_empty() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(writes)
    }

    fn read_records(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        let mut buffer = vec![0; BUFFER_BYTES as usize];
        for trace in &mut self.traces {
            loop {
                let read = match trace.file.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                };
                trace.partial.extend_from_slice(&buffer[..read]);
                let used = records(&trace.partial, seen)?;
                trace.partial.drain(..used);
            }
        }
        Ok(())
    }

    fn read_last(mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        // It also hands over the buffers that are not full.
        request(&self.device, BLKTRACESTOP)?;
        self.read_records(seen)?;
        let mut dropped = String::new();
        let flags = OFlags::RDONLY | OFlags::CLOEXEC;
        File::from(fs::openat(&self.folder, "dropped", flags, Mode::empty())?)
            .read_to_string(&mut dropped)?;
        let complete = dropped.trim() == "0"
            && self.traces.iter().all(|trace| trace.partial.is_empty())
            // A CPU that came in the meantime has records of its own.
            && self.cpus()?.len() == self.traces.len();
        if !complete {
            return Err(io::Error::other("the kernel did not record every write"));
        }
        Ok(())
    }

    fn cpus(&self) -> io::Result<Vec<u32>> {
        let mut cpus = Vec::new();
        for entry in fs::Dir::read_from(&self.folder)? {
            let name = entry?;
            let number = name.file_name().to_bytes().strip_prefix(b"trace");
            cpus.extend(
                number
                    .and_then(|number| std::str::from_utf8(number).ok())
                    .and_then(|number| number.parse::<u32>().ok()),
            );
        }
        Ok(cpus)
    }
}

impl Writes for DiskWrites {
    /// Nothing may be on its way to the disk, or its record would be missing.
    fn begin(&self) -> io::Result<()> {
        request(&self.device, BLKTRACESTART)
    }

    fn read(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        self.read_records(seen)
    }

    fn finish(self: Box<Self>, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        self.read_last(seen)
    }
}

impl Drop for DiskWrites {
    fn drop(&mut self) {
        let _ = request(&self.device, BLKTRACESTOP);
        let _ = request(&self.device, BLKTRACETEARDOWN);
    }
}

fn request(device: &File, request: u32) -> io::Result<()> {
    // SAFETY: The requests that come here have no argument.
    if unsafe { libc::ioctl(device.as_raw_fd(), request as _, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn prepare(device: &File, setup: &mut Setup) -> io::Result<()> {
    // SAFETY: BLKTRACESETUP reads and writes one Setup for this FD.
    if unsafe { libc::ioctl(device.as_raw_fd(), BLKTRACESETUP as _, setup) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The block device that holds a mounted filesystem. Sysfs knows its name
/// also where nothing makes links in `/dev/block`.
fn device_of(directory: BorrowedFd<'_>) -> io::Result<File> {
    let number = fs::fstat(directory)?.st_dev;
    let (major, minor) = (fs::major(number), fs::minor(number));
    let link = std::fs::read_link(format!("/sys/dev/block/{major}:{minor}"))?;
    let name = link.file_name().ok_or(io::ErrorKind::NotFound)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let device = fs::open(
        std::path::Path::new("/dev").join(name),
        flags,
        Mode::empty(),
    )?;
    if fs::fstat(&device)?.st_rdev != number {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(device.into())
}

/// The kernel's debug files of a disk, through a mount that only this process
/// sees. Not every machine has them mounted.
fn debug_folder(name: &[u8; 32]) -> io::Result<OwnedFd> {
    let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
    let name = std::str::from_utf8(name).map_err(io::Error::other)?;
    let context = mount::fsopen("debugfs", FsOpenFlags::FSOPEN_CLOEXEC)?;
    mount::fsconfig_create(&context)?;
    let read_only = MountAttrFlags::MOUNT_ATTR_RDONLY;
    let root = mount::fsmount(&context, FsMountFlags::FSMOUNT_CLOEXEC, read_only)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(fs::openat(
        &root,
        format!("block/{name}"),
        flags,
        Mode::empty(),
    )?)
}

/// Read the whole records at the start of `bytes`, and say how long they are.
fn records(bytes: &[u8], seen: &mut dyn FnMut(Range<u64>)) -> io::Result<usize> {
    let mut used = 0;
    while let Some(record) = bytes[used..].first_chunk::<RECORD>() {
        let word = |at: usize| u32::from_ne_bytes(record[at..at + 4].try_into().expect("4 bytes"));
        if word(0) != MAGIC {
            return Err(io::Error::other(
                "the kernel records writes in another form",
            ));
        }
        let sector = u64::from_ne_bytes(record[16..24].try_into().expect("8 bytes"));
        let (length, action) = (word(24), word(28));
        let extra = u16::from_ne_bytes([record[46], record[47]]);
        let end = used + RECORD + usize::from(extra);
        if end > bytes.len() {
            break;
        }
        if (action >> KIND_SHIFT) & WRITE != 0 && length != 0 {
            let start = sector.saturating_mul(SECTOR);
            seen(start..start.saturating_add(length.into()));
        }
        used = end;
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(action: u32, sector: u64, length: u32, extra: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; RECORD];
        bytes[..4].copy_from_slice(&MAGIC.to_ne_bytes());
        bytes[16..24].copy_from_slice(&sector.to_ne_bytes());
        bytes[24..28].copy_from_slice(&length.to_ne_bytes());
        bytes[28..32].copy_from_slice(&action.to_ne_bytes());
        bytes[46..].copy_from_slice(&(extra.len() as u16).to_ne_bytes());
        bytes.extend_from_slice(extra);
        bytes
    }

    #[test]
    fn a_trace_names_every_write_and_waits_for_the_rest_of_a_record() {
        let write = 1 | (WRITE | QUEUE) << KIND_SHIFT;
        let read = 1 | (1 | QUEUE) << KIND_SHIFT;
        let bytes = [
            record(write, 8, 4096, b"a note"),
            record(read, 64, 4096, &[]),
            // A flush without data.
            record(write, 0, 0, &[]),
            record(write, 1 << 30, 512, &[]),
        ]
        .concat();
        let expected = [4096..8192, 1 << 39..(1 << 39) + 512];
        for split in 0..bytes.len() {
            let (mut seen, mut partial) = (Vec::new(), Vec::new());
            for part in [&bytes[..split], &bytes[split..]] {
                partial.extend_from_slice(part);
                let used = records(&partial, &mut |range| seen.push(range)).unwrap();
                partial.drain(..used);
            }
            assert_eq!(seen, expected, "split at {split}");
            assert!(partial.is_empty());
        }
        let mut other = bytes;
        other[0] ^= 1;
        assert!(records(&other, &mut |_| {}).is_err());
    }
}
