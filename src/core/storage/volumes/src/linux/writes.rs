//! Which parts of a mounted disk are written, from the kernel's block trace.
//! A copy of the disk then only has to read those again.
use crate::snapshot::Writes;
use rustix::{
    event::{self, PollFd, PollFlags, Timespec},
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
const BLKTRACESETUP2: u32 = 0xc0c0_128e;
/// The two kinds of a record that count here. Their bits are the same in the
/// mask of a trace and, shifted, in the action of its records. A write that is
/// only queued may still reach the disk after somebody copied that part, so
/// only its completion counts.
const WRITE: u32 = 1 << 1;
const COMPLETE: u32 = 1 << 7;
/// Such a record is about the trace itself and has no number.
const NOTIFY: u32 = 1 << 10;
const KIND_SHIFT: u32 = 16;
/// "ea" and the version of the record.
const MAGIC: u32 = 0x6561_7407;
const RECORD: usize = 48;
const SECTOR: u64 = 512;
/// For each CPU. Together they have to hold what is written between two reads.
/// Only full ones are read while the disk is followed, so each is small.
const BUFFER_BYTES: u32 = 1 << 10;
const BUFFERS: u32 = 2 << 10;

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
    traces: Vec<Trace<File>>,
}

/// What one CPU recorded.
struct Trace<R> {
    records: R,
    /// The number of its last record. They count up from 1.
    last: u32,
}

impl DiskWrites {
    /// Prepare to follow the disk of the filesystem mounted at `directory`.
    /// An error when the kernel or its settings do not allow it.
    pub fn new(directory: BorrowedFd<'_>) -> io::Result<Self> {
        let device = device_of(directory)?;
        if skips_writes(&device) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let mut setup = Setup {
            name: [0; 32],
            kinds: COMPLETE as u16,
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
            let flags = OFlags::RDONLY | OFlags::CLOEXEC;
            let file = fs::openat(&writes.folder, format!("trace{cpu}"), flags, Mode::empty())?;
            writes.traces.push(Trace {
                records: file.into(),
                last: 0,
            });
        }
        if writes.traces.is_empty() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        Ok(writes)
    }

    /// The kernel makes room for a record before it fills it in. A read that
    /// comes in between gets an older record there, and never sees the right
    /// one. No record goes into a full buffer any more.
    fn read_full(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        for trace in &mut self.traces {
            while has_full_buffer(&trace.records)? && trace.read_one(seen)? {}
        }
        Ok(())
    }

    fn read_last(mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        // Writes are held back, so after this the record of every write is
        // whole, also in a buffer that is not full.
        request(&self.device, BLKTRACESTOP)?;
        let mut written = false;
        for trace in &mut self.traces {
            while trace.read_one(&mut |range| {
                written = true;
                seen(range);
            })? {}
        }
        let mut dropped = String::new();
        let flags = OFlags::RDONLY | OFlags::CLOEXEC;
        File::from(fs::openat(&self.folder, "dropped", flags, Mode::empty())?)
            .read_to_string(&mut dropped)?;
        let dropped = dropped.trim();
        // A CPU that came in the meantime has records of its own.
        let (cpus, followed) = (self.cpus()?.len(), self.traces.len());
        // The pause itself writes to the disk. The kernel hands every record to
        // somebody else while its own tracer is on.
        if !written || dropped != "0" || cpus != followed {
            return Err(io::Error::other(format!(
                "the kernel did not record every write: {dropped} dropped, {followed} of \
                 {cpus} CPUs followed, the pause recorded: {written}"
            )));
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
        self.read_full(seen)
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
    // SAFETY: No request here has an argument, except BLKTRACESETUP2. That one
    // gets a null pointer, which the kernel refuses.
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

/// The kernel's debug files of a disk.
fn debug_folder(name: &[u8; 32]) -> io::Result<OwnedFd> {
    let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
    let name = std::str::from_utf8(name).map_err(io::Error::other)?;
    let root = kernel_files("debugfs")?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(fs::openat(
        &root,
        format!("block/{name}"),
        flags,
        Mode::empty(),
    )?)
}

/// Files of the kernel, through a mount that only this process sees. Not every
/// machine has them mounted.
fn kernel_files(filesystem: &str) -> io::Result<OwnedFd> {
    let context = mount::fsopen(filesystem, FsOpenFlags::FSOPEN_CLOEXEC)?;
    mount::fsconfig_create(&context)?;
    let read_only = MountAttrFlags::MOUNT_ATTR_RDONLY;
    Ok(mount::fsmount(
        &context,
        FsMountFlags::FSMOUNT_CLOEXEC,
        read_only,
    )?)
}

/// Since Linux 6.19 a trace of this form leaves out the writes of zeros, and
/// nothing in it says so. Such a kernel also knows the request for the newer
/// form, and then looks for its argument.
fn skips_writes(device: &File) -> bool {
    !matches!(
        request(device, BLKTRACESETUP2)
            .err()
            .and_then(|error| error.raw_os_error()),
        Some(libc::EINVAL | libc::ENOTTY)
    )
}

/// Whether a trace on this machine can name every write to a disk.
pub fn can_follow() -> bool {
    let disk = || {
        let disks = std::fs::read_dir("/sys/block").ok()?;
        disks.flatten().find_map(|disk| {
            let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
            let path = std::path::Path::new("/dev").join(disk.file_name());
            fs::open(path, flags, Mode::empty()).ok().map(File::from)
        })
    };
    !locked_down() && disk().is_some_and(|disk| !skips_writes(&disk))
}

/// Whether the kernel keeps its traces from everybody, as it does on many
/// machines with Secure Boot.
fn locked_down() -> bool {
    let read = || {
        let flags = OFlags::RDONLY | OFlags::CLOEXEC;
        let root = kernel_files("securityfs")?;
        let mut state = String::new();
        File::from(fs::openat(&root, "lockdown", flags, Mode::empty())?)
            .read_to_string(&mut state)?;
        io::Result::Ok(state)
    };
    match read() {
        Ok(state) => !state.contains("[none]"),
        // A kernel that is built without it.
        Err(error) => !matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENODEV)),
    }
}

fn has_full_buffer(trace: &File) -> io::Result<bool> {
    let mut wanted = [PollFd::new(trace, PollFlags::IN)];
    event::poll(&mut wanted, Some(&Timespec::default()))?;
    Ok(wanted[0].revents().contains(PollFlags::IN))
}

impl<R: Read> Trace<R> {
    /// Read one record, or say that there is none. A record never lies in two
    /// buffers.
    fn read_one(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<bool> {
        let mut record = [0; RECORD];
        let read = self.records.read(&mut record)?;
        if read == 0 {
            return Ok(false);
        }
        self.records.read_exact(&mut record[read..])?;
        let word = |at: usize| u32::from_ne_bytes(record[at..at + 4].try_into().expect("4 bytes"));
        let extra = u16::from_ne_bytes([record[46], record[47]]);
        self.records.read_exact(&mut vec![0; extra.into()])?;
        let sector = u64::from_ne_bytes(record[16..24].try_into().expect("8 bytes"));
        let (length, kinds) = (word(24), word(28) >> KIND_SHIFT);
        if word(0) != MAGIC || kinds == 0 {
            return Err(io::Error::other(
                "the kernel records writes in another form",
            ));
        }
        if kinds & NOTIFY != 0 {
            return Ok(true);
        }
        self.last = self.last.wrapping_add(1);
        if word(4) != self.last {
            return Err(io::Error::other("a record of the kernel is missing"));
        }
        if kinds & WRITE != 0 && kinds & COMPLETE != 0 && length != 0 {
            let start = sector.saturating_mul(SECTOR);
            seen(start..start.saturating_add(length.into()));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(number: u32, action: u32, sector: u64, length: u32, extra: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; RECORD];
        bytes[..4].copy_from_slice(&MAGIC.to_ne_bytes());
        bytes[4..8].copy_from_slice(&number.to_ne_bytes());
        bytes[16..24].copy_from_slice(&sector.to_ne_bytes());
        bytes[24..28].copy_from_slice(&length.to_ne_bytes());
        bytes[28..32].copy_from_slice(&action.to_ne_bytes());
        bytes[46..].copy_from_slice(&(extra.len() as u16).to_ne_bytes());
        bytes.extend_from_slice(extra);
        bytes
    }

    fn read(records: &[u8]) -> io::Result<Vec<Range<u64>>> {
        let (mut seen, mut trace) = (Vec::new(), Trace { records, last: 0 });
        while trace.read_one(&mut |range| seen.push(range))? {}
        Ok(seen)
    }

    const WRITTEN: u32 = 7 | (WRITE | COMPLETE) << KIND_SHIFT;

    #[test]
    fn a_trace_names_every_write_that_reached_the_disk() {
        let bytes = [
            record(0, NOTIFY << KIND_SHIFT, 0, 0, b"a process"),
            record(1, WRITTEN, 8, 4096, b"a note"),
            record(2, 7 | (1 | COMPLETE) << KIND_SHIFT, 64, 4096, &[]),
            // Queued, and not on the disk yet.
            record(3, 1 | (WRITE | 1 << 4) << KIND_SHIFT, 128, 4096, &[]),
            // A flush without data.
            record(4, WRITTEN, 0, 0, &[]),
            record(5, WRITTEN, 1 << 30, 512, &[]),
        ]
        .concat();
        let expected = [4096..8192, 1 << 39..(1 << 39) + 512];
        assert_eq!(read(&bytes).unwrap(), expected);
    }

    #[test]
    fn a_trace_with_a_doubtful_record_is_not_used() {
        let whole = record(1, WRITTEN, 8, 4096, b"a note");
        assert!(read(&whole).is_ok());
        let mut other = whole.clone();
        other[0] ^= 1;
        let doubtful = [
            other,
            whole[..RECORD / 2].to_vec(),
            whole[..RECORD + 3].to_vec(),
            // The kernel had not filled it in yet.
            record(1, 0, 0, 0, &[]),
            // The one before it is missing.
            record(2, WRITTEN, 8, 4096, &[]),
        ];
        for bytes in doubtful {
            assert!(read(&bytes).is_err(), "{bytes:?}");
        }
    }
}
