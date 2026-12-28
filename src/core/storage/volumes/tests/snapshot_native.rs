//! Snapshots of a mounted ext4 volume that is being written, on real
//! filesystems. `tools/ci/volume-fixture.sh` prepares one private directory
//! per filesystem and runs this as root in a disposable Linux guest.
#![cfg(target_os = "linux")]

use canaveral_volume::{
    linux,
    snapshot::{Freeze, SnapshotError, SnapshotId, Snapshots, Writes},
    Attachment, ConsumerId, CopyId, Exposure, Floors, Identity, Limits, LocalVolumes, Outcome,
    Request, VolumeId,
};
use rustix::{
    fs,
    mount::{mount, unmount, MountFlags, UnmountFlags},
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Write},
    num::NonZeroU64,
    ops::Range,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{DirBuilderExt, FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use uuid::Uuid;

const NO: &Floors = &Floors::unplaced();
const SIZE: u64 = 48 << 20;
const PAUSE: Duration = Duration::from_secs(30);
const LIMITS: Limits = Limits {
    max_volumes: 8,
    max_receipts: 64,
    max_logical_bytes: SIZE,
};
static RUN: AtomicBool = AtomicBool::new(false);
const KEY: [u8; 32] = [9; 32];

fn fixture(filesystem: &str) -> PathBuf {
    let base = std::env::var_os("CNV_VOLUME_FIXTURE")
        .expect("run tools/ci/volume-fixture.sh in a disposable Linux guest");
    let root = Path::new(&base).join(filesystem).join("volumes");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .unwrap();
    root
}

fn number(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn request(operation: u64, volume: u128, epoch: u64) -> Request {
    Request {
        operation: number(operation),
        identity: Identity {
            volume: VolumeId::try_from(Uuid::from_u128(volume)).unwrap(),
            copy: CopyId::try_from(Uuid::from_u128(volume + 100)).unwrap(),
            generation: number(1),
            epoch: number(epoch),
            consumer: ConsumerId::try_from(Uuid::from_u128(200 + u128::from(epoch))).unwrap(),
        },
    }
}

fn provision(engine: &LocalVolumes, operation: u64, volume: u128) {
    provision_sized(engine, operation, volume, SIZE);
}

fn provision_sized(engine: &LocalVolumes, operation: u64, volume: u128, size: u64) {
    let made = engine
        .provision(request(operation, volume, 1), size, NO)
        .unwrap();
    assert!(matches!(made, Outcome::Provisioned(..)), "{made:?}");
}

/// The writer of a volume, mounted the way a service gets it.
struct Mounted {
    writer: Attachment,
    path: PathBuf,
    /// Whether its writes go around the page cache of the node.
    direct: bool,
    frozen: Mutex<Option<File>>,
    before_pause: Box<dyn Fn() + Send + Sync>,
    /// What the disk holds at the end of each pause, when a test asks for it.
    at_pause: Option<Mutex<Vec<u8>>>,
    followed: Arc<Followed>,
}

/// How a snapshot followed the volume.
#[derive(Default)]
struct Followed {
    /// The parts of 64 KiB that were named before the pause.
    before: Mutex<BTreeSet<u64>>,
    complete: AtomicBool,
}

struct Watched {
    writes: linux::DiskWrites,
    followed: Arc<Followed>,
}

impl Writes for Watched {
    fn begin(&self) -> io::Result<()> {
        self.writes.begin()
    }
    fn read(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        let mut before = self.followed.before.lock().unwrap();
        self.writes.read(&mut |range| {
            before.extend(range.start >> 16..(range.end + 0xffff) >> 16);
            seen(range);
        })
    }
    fn finish(self: Box<Self>, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        Box::new(self.writes)
            .finish(seen)
            .inspect_err(|error| println!("{error}"))?;
        self.followed.complete.store(true, Ordering::Relaxed);
        Ok(())
    }
}

fn content(writer: &Attachment) -> Vec<u8> {
    let disk = File::from(writer.disk().unwrap().try_clone_to_owned().unwrap());
    let mut bytes = vec![0; disk.metadata().unwrap().len() as usize];
    disk.read_exact_at(&mut bytes, 0).unwrap();
    bytes
}

impl Mounted {
    fn new(engine: &LocalVolumes, operation: u64, volume: u128, format: bool) -> Self {
        let writer = engine
            .attach(request(operation, volume, 2), Exposure::Path, NO)
            .unwrap()
            .attachment
            .unwrap();
        let disk = writer.disk().unwrap();
        if format {
            let status = Command::new("mke2fs")
                .args(["-t", "ext4", "-F", "-q", "/proc/self/fd/0"])
                .stdin(Stdio::from(disk.try_clone_to_owned().unwrap()))
                .status()
                .unwrap();
            assert!(status.success());
        }
        let device = linux::loop_device(disk).unwrap();
        let number = device.metadata().unwrap().rdev();
        let (major, minor) = (fs::major(number), fs::minor(number));
        let direct = std::fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/loop/dio"));
        let path = std::env::temp_dir().join(format!("volume-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        let source = format!("/proc/self/fd/{}", device.as_raw_fd());
        mount(source, &path, "ext4", MountFlags::empty(), None).unwrap();
        Self {
            writer,
            path,
            direct: direct.unwrap().trim() == "1",
            frozen: Mutex::default(),
            before_pause: Box::new(|| {}),
            at_pause: None,
            followed: Arc::default(),
        }
    }

    fn snapshot(
        &self,
        engine: &LocalVolumes,
        snapshots: &Snapshots,
        id: SnapshotId,
    ) -> Result<canaveral_volume::snapshot::Snapshot, SnapshotError> {
        let source = engine.snapshot_source(self.writer.identity(), NO)?;
        snapshots.create(id, &source, 1, Some(self), PAUSE, &RUN)
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = unmount(&self.path, UnmountFlags::empty());
        let _ = std::fs::remove_dir(&self.path);
    }
}

impl Freeze for Mounted {
    fn flush(&self) -> io::Result<()> {
        (self.before_pause)();
        Ok(fs::syncfs(File::open(&self.path)?)?)
    }
    fn freeze(&self) -> io::Result<()> {
        let directory = File::open(&self.path)?;
        linux::freeze(directory.as_fd())?;
        *self.frozen.lock().unwrap() = Some(directory);
        Ok(())
    }
    fn thaw(&self) -> io::Result<()> {
        if let Some(kept) = &self.at_pause {
            *kept.lock().unwrap() = content(&self.writer);
        }
        linux::thaw(self.frozen.lock().unwrap().take().unwrap().as_fd())
    }
    fn follow(&self) -> io::Result<Box<dyn Writes>> {
        let writes = linux::DiskWrites::new(File::open(&self.path)?.as_fd());
        Ok(Box::new(Watched {
            writes: writes.expect("the kernel of this guest can trace a disk"),
            followed: self.followed.clone(),
        }))
    }
}

/// Append numbered records, each flushed in `first` before it goes to
/// `second`, as a database does with its log and its tables.
fn write_records(path: &Path, stop: &AtomicBool, flushed: &AtomicU64) {
    let open = |name| File::create(path.join(name)).unwrap();
    let (mut first, mut second) = (open("first"), open("second"));
    for record in 1.. {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        for file in [&mut first, &mut second] {
            file.write_all(&u64::to_le_bytes(record)).unwrap();
            file.sync_all().unwrap();
        }
        flushed.store(record, Ordering::Relaxed);
    }
}

fn wait_for(flushed: &AtomicU64, record: u64) {
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while flushed.load(Ordering::Relaxed) < record {
        assert!(std::time::Instant::now() < until, "the writer is stuck");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The number of records, all of them whole and in order.
fn records(path: &Path) -> u64 {
    let bytes = std::fs::read(path).unwrap();
    assert!(bytes.len().is_multiple_of(8), "a torn record");
    for (index, record) in bytes.as_chunks().0.iter().enumerate() {
        assert_eq!(*record, u64::to_le_bytes(index as u64 + 1));
    }
    bytes.len() as u64 / 8
}

fn snapshot_under_load(filesystem: &str, clones: bool) {
    let root = fixture(filesystem);
    let engine = LocalVolumes::open(&root, LIMITS, NO).unwrap();
    provision(&engine, 1, 1);
    let volume = Mounted::new(&engine, 2, 1, true);
    assert_eq!(volume.direct, filesystem != "btrfs", "{filesystem}");
    let fill: Vec<u8> = (0..12_u32 << 20).map(|byte| (byte >> 9) as u8).collect();
    std::fs::write(volume.path.join("large"), &fill).unwrap();
    let snapshots = Snapshots::open(&root, LIMITS).unwrap();
    let id = SnapshotId::try_from(Uuid::from_u128(9)).unwrap();

    let (stop, flushed) = (AtomicBool::new(false), AtomicU64::new(0));
    let (before, after) = std::thread::scope(|scope| {
        scope.spawn(|| write_records(&volume.path, &stop, &flushed));
        wait_for(&flushed, 20);
        let source = engine
            .snapshot_source(volume.writer.identity(), NO)
            .unwrap();
        let plan = snapshots.plan(&source).unwrap();
        assert!(plan.fits() && plan.cloned == clones && plan.pause.is_some());
        let before = flushed.load(Ordering::Relaxed);
        let snapshot = volume.snapshot(&engine, &snapshots, id).unwrap();
        let after = flushed.load(Ordering::Relaxed) + 1;
        println!(
            "{filesystem}: {} bytes, cloned {}, paused {} ms of {} ms, records {before} to {after}",
            snapshot.charged,
            snapshot.cloned,
            snapshot.pause_ms.unwrap(),
            snapshot.elapsed_ms
        );
        assert_eq!(snapshot.cloned, clones);
        // The service goes on after the pause.
        wait_for(&flushed, after + 20);
        stop.store(true, Ordering::Relaxed);
        (before, after)
    });
    std::fs::remove_file(volume.path.join("large")).unwrap();

    provision(&engine, 3, 2);
    let target = engine
        .restore_target(request(3, 2, 1).identity, NO)
        .unwrap();
    snapshots.restore(id, &target, &RUN).unwrap();
    drop(target);
    let holds = |engine: &LocalVolumes, root: &Path| {
        let (volume_id, copy_id) = (Uuid::from_u128(2), Uuid::from_u128(102));
        let check = Command::new("e2fsck")
            .args(["-f", "-n"])
            .arg(root.join(format!("volume-{volume_id}-{copy_id}-1")))
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stdout)
        );
        // The old volume is still in use beside the restored one.
        let restored = Mounted::new(engine, 4, 2, false);
        let first = records(&restored.path.join("first"));
        let second = records(&restored.path.join("second"));
        assert!(first == second || first == second + 1, "{first} {second}");
        assert!((before..=after).contains(&second), "{second}");
        assert!(std::fs::read(restored.path.join("large")).unwrap() == fill);
    };
    holds(&engine, &root);

    // The same from a sealed copy, on a machine that never had the volume.
    // The connection breaks halfway.
    let away = root.with_file_name("away");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&away)
        .unwrap();
    let engine = LocalVolumes::open(&away, LIMITS, NO).unwrap();
    let keeper = Snapshots::open(&away, LIMITS).unwrap();
    let sealed = snapshots.seal(id, &KEY).unwrap();
    let length = sealed.length();
    for breaks in [true, false] {
        let from = keeper.progress(id, length).unwrap();
        assert_eq!(from, [length / 2, 0][usize::from(breaks)]);
        let mut bytes = Vec::new();
        sealed.send(from, &mut bytes, &RUN).unwrap();
        if breaks {
            bytes.truncate(length as usize / 2);
        }
        let received = keeper.receive(id, length, &mut &bytes[..], &RUN);
        assert_eq!(received.is_err(), breaks, "{received:?}");
    }
    snapshots.delete(id).unwrap();
    keeper.check_copy(id, &KEY, &RUN).unwrap();
    provision(&engine, 3, 2);
    let target = engine
        .restore_target(request(3, 2, 1).identity, NO)
        .unwrap();
    keeper.restore_copy(id, &KEY, &target, &RUN).unwrap();
    drop(target);
    holds(&engine, &away);
}

#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn a_busy_ext4_volume_is_copied_with_a_pause() {
    snapshot_under_load("ext4", false);
}

#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn a_busy_volume_is_cloned_where_the_filesystem_can() {
    snapshot_under_load("xfs", true);
    snapshot_under_load("btrfs", true);
}

/// Write in every way that a service can, for two seconds.
fn write_in_every_way(path: &Path) {
    use rustix::mm::{mmap, msync, munmap, MapFlags, MsyncFlags, ProtFlags};
    const MAPPED: usize = 1 << 20;
    let open = |name: &str, flags| {
        let flags = flags | fs::OFlags::CREATE | fs::OFlags::RDWR;
        File::from(fs::open(path.join(name), flags, fs::Mode::RWXU).unwrap())
    };
    let (buffered, mapped) = (
        open("buffered", fs::OFlags::empty()),
        open("mapped", fs::OFlags::empty()),
    );
    let direct = open("direct", fs::OFlags::DIRECT);
    mapped.set_len(MAPPED as u64).unwrap();
    let (protection, null) = (ProtFlags::READ | ProtFlags::WRITE, std::ptr::null_mut());
    // SAFETY: Only this function uses the mapping, inside its length.
    let memory = unsafe { mmap(null, MAPPED, protection, MapFlags::SHARED, &mapped, 0) }.unwrap();
    let mut blocks = vec![0_u8; 3 * 4096];
    let aligned = blocks.as_ptr().align_offset(4096);
    let until = std::time::Instant::now() + Duration::from_secs(2);
    for round in 1_u64.. {
        let (byte, at) = (round as u8 | 1, round * 7919 % 256 * 4096);
        buffered.write_all_at(&[byte; 5000], at).unwrap();
        blocks.fill(byte);
        direct
            .write_all_at(&blocks[aligned..aligned + 4096], at)
            .unwrap();
        // SAFETY: `at` is below the length of the mapping.
        unsafe { memory.cast::<u8>().add(at as usize).write_volatile(byte) };
        let gone = path.join("gone");
        std::fs::write(&gone, &blocks).unwrap();
        if round.is_multiple_of(16) {
            // SAFETY: The whole mapping is still there.
            unsafe { msync(memory, MAPPED, MsyncFlags::SYNC) }.unwrap();
            buffered.sync_all().unwrap();
        }
        std::fs::remove_file(gone).unwrap();
        if std::time::Instant::now() > until {
            break;
        }
    }
    // SAFETY: Nothing uses the mapping any more.
    unsafe { munmap(memory, MAPPED) }.unwrap();
    // The space of the removed files goes back to the disk.
    let trim = Command::new("fstrim").arg(path).status().unwrap();
    assert!(trim.success());
}

/// At the start of every block that `write_from_many_sides` writes. The number
/// of the write to that block follows.
const COUNTED: u64 = 0x4e55_4d42_4552_4544;

/// Many small writes at once to all of a file, so that some are always on
/// their way.
fn write_from_many_sides(path: &Path, writers: u64, going: impl Fn() -> bool + Sync) {
    let flags = fs::OFlags::DIRECT | fs::OFlags::WRONLY;
    let file = File::from(fs::open(path, flags, fs::Mode::empty()).unwrap());
    let blocks = file.metadata().unwrap().len() / 4096;
    std::thread::scope(|scope| {
        for writer in 0..writers {
            let (file, going) = (&file, &going);
            scope.spawn(move || {
                let mut block = vec![0_u8; 2 * 4096];
                let aligned = block.as_ptr().align_offset(4096);
                let own = blocks / writers;
                for round in (0_u64..).take_while(|_| going()) {
                    let block = &mut block[aligned..aligned + 4096];
                    block[..8].copy_from_slice(&COUNTED.to_le_bytes());
                    block[8..16].copy_from_slice(&(round / own + 1).to_le_bytes());
                    // Each writer has blocks of its own.
                    let at = round % own * 7919 % own * writers + writer;
                    file.write_all_at(block, at * 4096).unwrap();
                    // The kernel keeps only so many records for a slow reader.
                    std::thread::sleep(Duration::from_micros(200));
                }
            });
        }
    });
}

/// A write that is not named, or is named before it reached the disk, would be
/// missing from a snapshot.
#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn the_kernel_names_every_write_to_the_disk_of_a_volume() {
    let root = fixture("traced");
    let engine = LocalVolumes::open(&root, LIMITS, NO).unwrap();
    provision(&engine, 1, 1);
    let volume = Mounted::new(&engine, 2, 1, true);
    std::fs::write(volume.path.join("old"), vec![7; 8 << 20]).unwrap();
    let many = volume.path.join("many");
    std::fs::write(&many, vec![7; 16 << 20]).unwrap();
    let disk = File::from(volume.writer.disk().unwrap().try_clone_to_owned().unwrap());
    // As a process that ended while it followed the disk.
    std::mem::forget(volume.follow().unwrap());
    let mut writes = volume.follow().unwrap();
    volume.freeze().unwrap();
    writes.begin().unwrap();
    let before = content(&volume.writer);
    let mut copy = before.clone();
    volume.thaw().unwrap();
    let mut named = vec![0; SIZE as usize / 4096];
    let mut early = 0_u64;
    let mut take = |ranges: &mut Vec<Range<u64>>| {
        for range in ranges.iter() {
            let blocks = range.start as usize / 4096..(range.end as usize).div_ceil(4096);
            named[blocks].iter_mut().for_each(|times| *times += 1);
        }
        // The newest first, before it can get to the disk after all.
        for range in ranges.drain(..).rev() {
            let bytes = &mut copy[range.start as usize..range.end as usize];
            disk.read_exact_at(bytes, range.start).unwrap();
            let first = range.start as usize / 4096;
            for (block, times) in bytes.chunks(4096).zip(&named[first..]) {
                let word = |at: usize| u64::from_le_bytes(block[at..at + 8].try_into().unwrap());
                early += u64::from(word(0) == COUNTED && word(8) < *times);
            }
        }
    };
    let mut ranges = Vec::new();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    std::thread::scope(|scope| {
        let every_way = scope.spawn(|| write_in_every_way(&volume.path));
        let many = scope.spawn(|| {
            write_from_many_sides(&many, 8, || std::time::Instant::now() < until);
        });
        while !(every_way.is_finished() && many.is_finished()) {
            writes.read(&mut |range| ranges.push(range)).unwrap();
            take(&mut ranges);
        }
        every_way.join().unwrap();
        many.join().unwrap();
    });
    volume.freeze().unwrap();
    writes.finish(&mut |range| ranges.push(range)).unwrap();
    take(&mut ranges);
    let after = content(&volume.writer);
    volume.thaw().unwrap();
    let mut changed = 0;
    let blocks = before.chunks(4096).zip(after.chunks(4096));
    for (index, (old, new)) in blocks.enumerate() {
        if old != new {
            changed += 1;
            assert!(
                named[index] > 0,
                "block {index} changed, and nothing said so"
            );
        }
    }
    let blocks = copy.chunks(4096).zip(after.chunks(4096));
    let old = blocks.filter(|(copy, disk)| copy != disk).count();
    assert_eq!((early, old), (0, 0), "named before it reached the disk");
    // Each block says how often it was written.
    for (index, block) in after.chunks(4096).enumerate() {
        let word = |at: usize| u64::from_le_bytes(block[at..at + 8].try_into().unwrap());
        assert!(
            word(0) != COUNTED || word(8) == named[index],
            "block {index}"
        );
    }
    let named = named.iter().filter(|times| **times > 0).count();
    println!("{changed} blocks changed, {named} of {} named", SIZE / 4096);
    // The trim names all free space, and what the filesystem keeps for itself
    // was not touched.
    assert!(
        changed > 300 && named < SIZE as usize / 4096,
        "{changed} {named}"
    );
}

/// More changes than may wait for the pause, so the copy goes over them while
/// the service writes on.
#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn a_snapshot_of_a_very_busy_volume_holds_what_the_disk_held_at_the_pause() {
    const BIG: u64 = 192 << 20;
    let limits = Limits {
        max_logical_bytes: BIG,
        ..LIMITS
    };
    let root = fixture("busy");
    let engine = LocalVolumes::open(&root, limits, NO).unwrap();
    provision_sized(&engine, 1, 1, BIG);
    let mut volume = Mounted::new(&engine, 2, 1, true);
    volume.at_pause = Some(Mutex::default());
    let many = volume.path.join("many");
    std::fs::write(&many, vec![7; 128 << 20]).unwrap();
    let snapshots = Snapshots::open(&root, limits).unwrap();
    let id = SnapshotId::try_from(Uuid::from_u128(9)).unwrap();
    let stop = AtomicBool::new(false);
    let snapshot = std::thread::scope(|scope| {
        scope.spawn(|| write_from_many_sides(&many, 32, || !stop.load(Ordering::Relaxed)));
        let snapshot = volume.snapshot(&engine, &snapshots, id);
        stop.store(true, Ordering::Relaxed);
        snapshot.unwrap()
    });
    let before = volume.followed.before.lock().unwrap().len() << 16;
    println!(
        "paused {} ms of {} ms, {} MiB written before",
        snapshot.pause_ms.unwrap(),
        snapshot.elapsed_ms,
        before >> 20
    );
    // The snapshot did not have to read everything during the pause, and more
    // than 32 MiB had to be copied again before it.
    assert!(volume.followed.complete.load(Ordering::Relaxed));
    assert!(before > 32 << 20);
    provision_sized(&engine, 3, 2, BIG);
    let target = engine
        .restore_target(request(3, 2, 1).identity, NO)
        .unwrap();
    snapshots.restore(id, &target, &RUN).unwrap();
    drop(target);
    let restored = engine
        .attach(request(4, 2, 2), Exposure::Path, NO)
        .unwrap()
        .attachment
        .unwrap();
    let expected = volume.at_pause.as_ref().unwrap().lock().unwrap();
    let restored = content(&restored);
    let blocks = restored.chunks(4096).zip(expected.chunks(4096));
    let other = blocks.filter(|(restored, disk)| restored != disk).count();
    assert_eq!((restored.len(), other), (expected.len(), 0));
}

/// Take every block that the filesystem still has.
fn fill_up(path: &Path) {
    let mut fill = File::create(path).unwrap();
    for size in [1 << 16, 4096] {
        let block = vec![1; size];
        while fill.write_all(&block).is_ok() {}
    }
    let _ = fill.sync_all();
}

/// A disk with large sectors cannot take the small writes of a volume, and one
/// that checks sums must not see a page change while it is written.
#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn a_volume_stays_in_the_page_cache_where_its_disk_needs_that() {
    for filesystem in ["sectors", "stable"] {
        let root = fixture(filesystem);
        let engine = LocalVolumes::open(&root, LIMITS, NO).unwrap();
        provision(&engine, 1, 1);
        let volume = Mounted::new(&engine, 2, 1, true);
        assert!(!volume.direct, "{filesystem}");
        let file = volume.path.join("data");
        let mut data = File::create(&file).unwrap();
        data.write_all(b"kept").unwrap();
        data.sync_all().unwrap();
        assert_eq!(std::fs::read(file).unwrap(), b"kept", "{filesystem}");
    }
}

#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn a_disk_that_fills_during_the_copy_leaves_no_snapshot_and_a_working_volume() {
    let root = fixture("small");
    let engine = LocalVolumes::open(&root, LIMITS, NO).unwrap();
    provision(&engine, 1, 1);
    let mut volume = Mounted::new(&engine, 2, 1, true);
    let data = volume.path.join("data");
    std::fs::write(&data, vec![5; 8 << 20]).unwrap();
    File::open(&data).unwrap().sync_all().unwrap();
    let snapshots = Snapshots::open(&root, LIMITS).unwrap();
    let id = SnapshotId::try_from(Uuid::from_u128(9)).unwrap();

    // Another program takes the last block just before the pause, while the
    // volume has new data that the snapshot must still write.
    let other = root.parent().unwrap().join("other");
    let fill = other.clone();
    volume.before_pause = Box::new(move || {
        let new = File::create(data.with_file_name("new")).unwrap();
        new.write_all_at(&vec![7; 8 << 20], 0).unwrap();
        new.sync_all().unwrap();
        fill_up(&fill);
    });
    let refused = volume.snapshot(&engine, &snapshots, id);
    assert!(
        matches!(refused, Err(SnapshotError::NoRoom { .. })),
        "{refused:?}"
    );
    assert_eq!(snapshots.list().unwrap(), []);
    let left = std::fs::read_dir(root.join(".snapshots")).unwrap();
    assert_eq!(left.count(), 0);
    // The next attempt is refused before it copies or pauses anything.
    let source = engine
        .snapshot_source(volume.writer.identity(), NO)
        .unwrap();
    assert!(!snapshots.plan(&source).unwrap().fits());

    // Without a single block left they can still be opened, to remove one.
    drop(snapshots);
    let rest = root.parent().unwrap().join("rest");
    fill_up(&rest);
    let snapshots = Snapshots::open(&root, LIMITS).unwrap();
    std::fs::remove_file(rest).unwrap();

    // With room again the volume still works, and so does a snapshot.
    std::fs::remove_file(other).unwrap();
    volume.before_pause = Box::new(|| {});
    std::fs::write(volume.path.join("after"), b"still here").unwrap();
    volume.snapshot(&engine, &snapshots, id).unwrap();
    snapshots.verify(id, &RUN).unwrap();
}

/// The disk is not full here. What is left was promised to another volume.
#[test]
#[ignore = "requires the prepared Linux volume fixture"]
fn data_written_during_the_copy_does_not_use_room_promised_to_a_volume() {
    let root = fixture("promised");
    let engine = LocalVolumes::open(&root, LIMITS, NO).unwrap();
    provision(&engine, 1, 1);
    let mut volume = Mounted::new(&engine, 2, 1, true);
    let snapshots = Snapshots::open(&root, LIMITS).unwrap();
    let id = SnapshotId::try_from(Uuid::from_u128(9)).unwrap();
    let plan = || {
        let source = engine.snapshot_source(volume.writer.identity(), NO);
        snapshots.plan(&source.unwrap()).unwrap()
    };
    // Leave room for what the volume holds now and one small change.
    let now = plan();
    let promised = (now.available - now.needed - (10 << 20)) & !4095;
    provision_sized(&engine, 3, 2, promised);
    let tight = plan();
    assert!(tight.fits(), "{tight:?}");

    let data = volume.path.join("data");
    volume.before_pause = Box::new(move || {
        let new = File::create(&data).unwrap();
        new.write_all_at(&vec![7; 24 << 20], 0).unwrap();
        new.sync_all().unwrap();
    });
    let refused = volume.snapshot(&engine, &snapshots, id);
    assert!(
        matches!(refused, Err(SnapshotError::NoRoom { needed, available })
            if needed > 24 << 20 && available < needed),
        "{refused:?}"
    );
    assert_eq!(snapshots.list().unwrap(), []);
}
