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
const WRITE: u64 = 1 << 1;
const COMPLETE: u64 = 1 << 7;
/// Such a record is about the trace itself and has no number.
const NOTIFY: u64 = 1 << 10;
const KIND_SHIFT: u32 = 16;
const SECTOR: u64 = 512;
/// For each CPU. Together they have to hold what is written between two reads.
/// Only full ones are read while the disk is followed, so each is small.
const BUFFER_BYTES: u32 = 1 << 10;
const BUFFERS: u32 = 2 << 10;

/// How the kernel writes its records. Since Linux 6.19 the older form leaves
/// out some writes, such as those of zeros, and nothing in it says so. The
/// newer form came with that version, and has them.
#[derive(Clone, Copy, Debug)]
enum Form {
    Older,
    Newer,
}

impl Form {
    fn of(device: &File) -> Self {
        let known = !matches!(
            request(device, BLKTRACESETUP2)
                .err()
                .and_then(|error| error.raw_os_error()),
            Some(libc::EINVAL | libc::ENOTTY)
        );
        if known {
            Self::Newer
        } else {
            Self::Older
        }
    }

    /// "ea" and the version of the record.
    fn magic(self) -> u32 {
        match self {
            Self::Older => 0x6561_7407,
            Self::Newer => 0x6561_7408,
        }
    }

    fn record_bytes(self) -> usize {
        match self {
            Self::Older => 48,
            Self::Newer => 64,
        }
    }

    /// The kinds of a record, and how much follows it.
    fn kinds_and_extra(self, record: &[u8]) -> (u64, u16) {
        let extra = |at: usize| u16::from_ne_bytes([record[at], record[at + 1]]);
        match self {
            Self::Older => (u64::from(word(record, 28) >> KIND_SHIFT), extra(46)),
            Self::Newer => (long(record, 32) >> KIND_SHIFT, extra(50)),
        }
    }
}

fn word(record: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(record[at..at + 4].try_into().expect("4 bytes"))
}

fn long(record: &[u8], at: usize) -> u64 {
    u64::from_ne_bytes(record[at..at + 8].try_into().expect("8 bytes"))
}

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

#[repr(C)]
struct NewerSetup {
    name: [u8; 64],
    kinds: u64,
    buffer_bytes: u32,
    buffers: u32,
    start: u64,
    end: u64,
    process: u32,
    flags: u32,
    reserved: [u64; 11],
}
const _: () = assert!(size_of::<NewerSetup>() == 192);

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
    form: Form,
    /// The number of its last record. They count up from 1.
    last: u32,
}

impl DiskWrites {
    /// Prepare to follow the disk of the filesystem mounted at `directory`.
    /// An error when the kernel or its settings do not allow it.
    pub fn new(directory: BorrowedFd<'_>) -> io::Result<Self> {
        let device = device_of(directory)?;
        let form = Form::of(&device);
        let mut prepared = prepare(&device, form);
        if prepared
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(libc::EBUSY))
        {
            // A process that ended in the middle of a snapshot left it. The
            // disk of a volume has no other user.
            let _ = request(&device, BLKTRACESTOP);
            let _ = request(&device, BLKTRACETEARDOWN);
            prepared = prepare(&device, form);
        }
        let name = prepared?;
        // From here on dropping it ends the trace.
        let mut writes = Self {
            folder: debug_folder(&name).inspect_err(|_| {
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
                form,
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

/// Set the trace up, and say what the kernel calls the disk.
fn prepare(device: &File, form: Form) -> io::Result<Vec<u8>> {
    let mut older = Setup {
        name: [0; 32],
        kinds: COMPLETE as u16,
        buffer_bytes: BUFFER_BYTES,
        buffers: BUFFERS,
        start: 0,
        end: 0,
        process: 0,
    };
    let mut newer = NewerSetup {
        name: [0; 64],
        kinds: COMPLETE,
        buffer_bytes: BUFFER_BYTES,
        buffers: BUFFERS,
        start: 0,
        end: 0,
        process: 0,
        flags: 0,
        reserved: [0; 11],
    };
    let device = device.as_raw_fd();
    // SAFETY: Each request reads and writes one setup of its own form.
    let result = unsafe {
        match form {
            Form::Older => libc::ioctl(device, BLKTRACESETUP as _, &mut older),
            Form::Newer => libc::ioctl(device, BLKTRACESETUP2 as _, &mut newer),
        }
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(match form {
        Form::Older => older.name.to_vec(),
        Form::Newer => newer.name.to_vec(),
    })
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
fn debug_folder(name: &[u8]) -> io::Result<OwnedFd> {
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

/// Whether the kernel keeps its traces from everybody, as it does on many
/// machines with Secure Boot.
pub fn locked_down() -> bool {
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
        let mut record = [0; 64];
        let record = &mut record[..self.form.record_bytes()];
        let read = self.records.read(record)?;
        if read == 0 {
            return Ok(false);
        }
        self.records.read_exact(&mut record[read..])?;
        let (kinds, extra) = self.form.kinds_and_extra(record);
        self.records.read_exact(&mut vec![0; extra.into()])?;
        let (sector, length) = (long(record, 16), word(record, 24));
        if word(record, 0) != self.form.magic() || kinds == 0 {
            return Err(io::Error::other(
                "the kernel records writes in another form",
            ));
        }
        if kinds & NOTIFY != 0 {
            return Ok(true);
        }
        self.last = self.last.wrapping_add(1);
        if word(record, 4) != self.last {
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

    const FORMS: [Form; 2] = [Form::Older, Form::Newer];

    fn record(
        form: Form,
        number: u32,
        action: u64,
        sector: u64,
        length: u32,
        extra: &[u8],
    ) -> Vec<u8> {
        let mut bytes = vec![0; form.record_bytes()];
        let mut put = |at: usize, value: &[u8]| bytes[at..at + value.len()].copy_from_slice(value);
        put(0, &form.magic().to_ne_bytes());
        put(4, &number.to_ne_bytes());
        put(16, &sector.to_ne_bytes());
        put(24, &length.to_ne_bytes());
        let after = (extra.len() as u16).to_ne_bytes();
        match form {
            Form::Older => {
                put(28, &(action as u32).to_ne_bytes());
                put(46, &after);
            }
            Form::Newer => {
                // The process, which is where the older form has the action.
                put(28, &u32::MAX.to_ne_bytes());
                put(32, &action.to_ne_bytes());
                put(50, &after);
            }
        }
        bytes.extend_from_slice(extra);
        bytes
    }

    fn read(form: Form, records: &[u8]) -> io::Result<Vec<Range<u64>>> {
        let mut seen = Vec::new();
        let mut trace = Trace {
            records,
            form,
            last: 0,
        };
        while trace.read_one(&mut |range| seen.push(range))? {}
        Ok(seen)
    }

    const WRITTEN: u64 = 7 | (WRITE | COMPLETE) << KIND_SHIFT;

    #[test]
    fn a_trace_names_every_write_that_reached_the_disk() {
        for form in FORMS {
            let whole = record;
            let record =
                |number, action, sector, length| whole(form, number, action, sector, length, &[]);
            let bytes = [
                whole(form, 0, NOTIFY << KIND_SHIFT, 0, 0, b"a process"),
                whole(form, 1, WRITTEN, 8, 4096, b"a note"),
                record(2, 7 | (1 | COMPLETE) << KIND_SHIFT, 64, 4096),
                // Queued, and not on the disk yet.
                record(3, 1 | (WRITE | 1 << 4) << KIND_SHIFT, 128, 4096),
                // A flush without data.
                record(4, WRITTEN, 0, 0),
                record(5, WRITTEN, 1 << 30, 512),
            ]
            .concat();
            let expected = [4096..8192, 1 << 39..(1 << 39) + 512];
            assert_eq!(read(form, &bytes).unwrap(), expected, "{form:?}");
        }
        // Only the newer form has room for this kind.
        let zeros = WRITTEN | 1 << 22 << KIND_SHIFT;
        let zeros = record(Form::Newer, 1, zeros, 8, 8192, &[]);
        let seen = read(Form::Newer, &zeros).unwrap();
        assert_eq!(seen.first(), Some(&(4096..12288)));
    }

    #[test]
    fn a_trace_with_a_doubtful_record_is_not_used() {
        for (form, unexpected) in [(FORMS[0], FORMS[1]), (FORMS[1], FORMS[0])] {
            let whole = record(form, 1, WRITTEN, 8, 4096, b"a note");
            assert!(read(form, &whole).is_ok());
            let doubtful = [
                record(unexpected, 1, WRITTEN, 8, 4096, b"a note, and a longer one"),
                whole[..form.record_bytes() / 2].to_vec(),
                whole[..form.record_bytes() + 3].to_vec(),
                // The kernel had not filled it in yet.
                record(form, 1, 0, 0, 0, &[]),
                // The one before it is missing.
                record(form, 2, WRITTEN, 8, 4096, &[]),
            ];
            for bytes in doubtful {
                assert!(read(form, &bytes).is_err(), "{form:?} {bytes:?}");
            }
        }
    }
}
