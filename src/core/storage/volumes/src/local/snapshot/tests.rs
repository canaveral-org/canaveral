use super::super::tests::{LIMITS, NO, attach_as, fixture_with, id, req};
use super::*;
use crate::local::VolumeId;
use crate::{Attachment, Confinement, Exposure, Outcome, Pass, Request};
use std::sync::Mutex;

static RUN: AtomicBool = AtomicBool::new(false);
const PAUSE: Duration = Duration::from_secs(60);
const SIZE: u64 = 3 * CHUNK + 8192;

fn number(value: u128) -> SnapshotId {
    SnapshotId(Uuid::from_u128(value))
}

fn other(volume: u128) -> Identity {
    Identity {
        volume: VolumeId(Uuid::from_u128(volume)),
        copy: CopyId(Uuid::from_u128(volume + 1000)),
        ..id(1)
    }
}

fn made(engine: &LocalVolumes, operation: u64, identity: Identity, size: u64) {
    let request = Request {
        identity,
        ..req(operation, 1)
    };
    let outcome = engine.provision(request, size, NO).unwrap();
    assert!(matches!(outcome, Outcome::Provisioned(..)), "{outcome:?}");
}

fn disk(engine: &LocalVolumes, identity: Identity) -> File {
    let path = engine.root.path.join(identity.name());
    File::options().read(true).write(true).open(path).unwrap()
}

fn content(engine: &LocalVolumes, identity: Identity) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk(engine, identity).read_to_end(&mut bytes).unwrap();
    bytes
}

/// Give the volume its first writer, at epoch 2, and take it away again.
fn used(engine: &LocalVolumes) {
    let sealed = Exposure::Descriptor(Confinement::OtherUser);
    let mut holder = attach_as(engine, req(40, 2), sealed);
    let released = engine.detach(req(41, 2), Some(&mut holder), None, NO);
    assert!(matches!(released, Ok(Outcome::Detached(_))), "{released:?}");
}

/// Data at the start, across a chunk border and in the short last chunk.
/// The third chunk stays a hole.
fn filled() -> (tempfile::TempDir, LocalVolumes, Snapshots) {
    let (dir, engine) = fixture_with(LIMITS);
    made(&engine, 1, id(1), SIZE);
    used(&engine);
    let file = disk(&engine, id(1));
    file.write_all_at(b"start", 0).unwrap();
    file.write_all_at(&[7; 9000], CHUNK - 4096).unwrap();
    file.write_all_at(b"end", SIZE - 3).unwrap();
    fs::fsetxattr(&file, "user.canaveral.note", b"kept", XattrFlags::CREATE).unwrap();
    let snapshots = Snapshots::open(&engine.root.path, LIMITS).unwrap();
    (dir, engine, snapshots)
}

fn create(engine: &LocalVolumes, snapshots: &Snapshots, value: u128) -> Result<Snapshot> {
    let source = engine.snapshot_source(id(2), NO)?;
    snapshots.create(number(value), &source, 1_000, None, PAUSE, &RUN)
}

fn restore(engine: &LocalVolumes, snapshots: &Snapshots, value: u128) -> Result<Snapshot> {
    let target = engine.restore_target(other(2), NO)?;
    snapshots.restore(number(value), &target, &RUN)
}

fn left_behind(snapshots: &Snapshots) -> usize {
    snapshots.directory.scan(MAX_SNAPSHOTS).unwrap().len()
}

/// Runs `during` after the first pass, when nothing is held back yet.
struct Writer<'a> {
    during: Mutex<Option<Box<dyn FnOnce() + Send + 'a>>>,
    calls: Mutex<Vec<&'static str>>,
    freezing: Duration,
    thaw: fn() -> io::Result<()>,
    busy: Mutex<Option<Busy>>,
    before_freeze: Box<dyn Fn() + Send + Sync + 'a>,
}

impl<'a> Writer<'a> {
    fn new(during: impl FnOnce() + Send + 'a) -> Self {
        Self {
            during: Mutex::new(Some(Box::new(during))),
            calls: Mutex::default(),
            freezing: Duration::ZERO,
            thaw: || Ok(()),
            busy: Mutex::default(),
            before_freeze: Box::new(|| {}),
        }
    }
}

impl Freeze for Writer<'_> {
    fn flush(&self) -> io::Result<()> {
        if let Some(during) = self.during.lock().unwrap().take() {
            during();
        }
        Ok(())
    }
    fn freeze(&self) -> io::Result<()> {
        self.calls.lock().unwrap().push("freeze");
        (self.before_freeze)();
        std::thread::sleep(self.freezing);
        Ok(())
    }
    fn thaw(&self) -> io::Result<()> {
        self.calls.lock().unwrap().push("thaw");
        (self.thaw)()
    }
    fn follow(&self) -> io::Result<Box<dyn Writes>> {
        let busy = self.busy.lock().unwrap().take();
        Ok(Box::new(busy.ok_or(io::ErrorKind::Unsupported)?))
    }
}

/// A service that writes each time the copy looks, and names what it wrote.
struct Busy {
    file: File,
    looks: u64,
    unnamed: Vec<Range<u64>>,
    complete: bool,
}

impl Busy {
    fn new(file: &File) -> Self {
        Self {
            file: file.try_clone().unwrap(),
            looks: 0,
            unnamed: Vec::new(),
            complete: true,
        }
    }

    fn write(&mut self) {
        self.looks += 1;
        if self.looks > 40 {
            return;
        }
        for step in 0..3 {
            let at = (self.looks * 7 + step * 11) * 61_440 % (SIZE - 9_000);
            // Some of it goes back to zeros.
            let byte = [self.looks as u8, 0][usize::from(self.looks.is_multiple_of(3))];
            self.file.write_all_at(&[byte; 9_000], at).unwrap();
            self.unnamed.push(at..at + 9_000);
        }
    }
}

impl Writes for Busy {
    fn begin(&self) -> io::Result<()> {
        Ok(())
    }
    fn read(&mut self, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        self.write();
        self.unnamed.drain(..).for_each(seen);
        Ok(())
    }
    fn finish(mut self: Box<Self>, seen: &mut dyn FnMut(Range<u64>)) -> io::Result<()> {
        if !self.complete {
            return Err(io::Error::other("one is missing"));
        }
        self.unnamed.drain(..).for_each(seen);
        Ok(())
    }
}

fn attached(engine: &LocalVolumes) -> Attachment {
    attach_as(engine, req(42, 3), Exposure::Path)
}

fn create_attached(
    engine: &LocalVolumes,
    snapshots: &Snapshots,
    writer: &Writer<'_>,
    pause: Duration,
) -> Result<Snapshot> {
    let source = engine.snapshot_source(id(3), NO)?;
    snapshots.create(number(1), &source, 1_000, Some(writer), pause, &RUN)
}

#[test]
fn a_snapshot_restores_the_same_bytes_into_a_new_volume() {
    let (_dir, engine, snapshots) = filled();
    let before = content(&engine, id(1));
    let snapshot = create(&engine, &snapshots, 1).unwrap();
    assert_eq!((snapshot.logical, snapshot.pause_ms), (SIZE, None));
    // APFS fills small gaps itself, so compare with what the volume uses.
    let used = usage(&disk(&engine, id(1))).unwrap().allocated;
    assert!(snapshot.charged <= used, "the copy must stay sparse");

    // The volume goes its own way. A repeated request changes nothing.
    disk(&engine, id(1)).write_all_at(b"later", 0).unwrap();
    assert_eq!(create(&engine, &snapshots, 1).unwrap(), snapshot);
    assert_eq!(
        snapshots.list().unwrap(),
        [(number(1), Some(snapshot.clone()))]
    );

    made(&engine, 2, other(2), SIZE);
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == before);
    assert!(content(&engine, id(1)).starts_with(b"later"));
    let restored = disk(&engine, other(2));
    assert_eq!(origin(&restored).unwrap(), Some(id(1).copy));
    let mut note = [0; 8];
    let length = fs::fgetxattr(&restored, "user.canaveral.note", &mut note[..]).unwrap();
    assert_eq!(&note[..length], b"kept");

    // A lost reply repeats the restore. It must not undo later writes.
    restored.write_all_at(b"newer", 0).unwrap();
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)).starts_with(b"newer"));

    // A snapshot of the restored volume still names the first filesystem.
    let source = engine.snapshot_source(other(2), NO).unwrap();
    let second = snapshots
        .create(number(2), &source, 2_000, None, PAUSE, &RUN)
        .unwrap();
    assert_eq!(second.origin, id(1).copy);

    assert!(snapshots.delete(number(1)).unwrap());
    assert!(!snapshots.delete(number(1)).unwrap());
    assert!(matches!(
        snapshots.read(number(1)),
        Err(SnapshotError::Missing)
    ));
    assert_eq!(left_behind(&snapshots), 1);
}

#[test]
fn writes_during_the_copy_are_in_the_snapshot_up_to_the_pause() {
    let (_dir, engine, snapshots) = filled();
    let holder = attached(&engine);
    let file = File::from(holder.disk().unwrap().try_clone_to_owned().unwrap());
    let writer = Writer::new(|| {
        // Changed, removed and new data, after the first pass read it all.
        file.write_all_at(b"START", 0).unwrap();
        file.write_all_at(&[0; 9000], CHUNK - 4096).unwrap();
        file.write_all_at(b"new", 2 * CHUNK + 5).unwrap();
    });
    let snapshot = create_attached(&engine, &snapshots, &writer, PAUSE).unwrap();
    assert!(snapshot.pause_ms.is_some());
    assert_eq!(*writer.calls.lock().unwrap(), ["freeze", "thaw"]);
    let at_the_pause = content(&engine, id(1));
    file.write_all_at(b"after", 0).unwrap();

    made(&engine, 3, other(2), SIZE);
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == at_the_pause);
}

#[test]
fn only_what_a_service_wrote_is_copied_again() {
    for complete in [true, false] {
        let (_dir, engine, snapshots) = filled();
        let holder = attached(&engine);
        let file = File::from(holder.disk().unwrap().try_clone_to_owned().unwrap());
        let mut busy = Busy::new(&file);
        busy.complete = complete;
        let writer = Writer::new(|| {});
        *writer.busy.lock().unwrap() = Some(busy);
        create_attached(&engine, &snapshots, &writer, PAUSE).unwrap();
        // Once to start following it, and once for the end of the copy.
        let calls = ["freeze", "thaw", "freeze", "thaw"];
        assert_eq!(*writer.calls.lock().unwrap(), calls);
        let at_the_pause = content(&engine, id(1));
        snapshots.verify(number(1), &RUN).unwrap();
        made(&engine, 3, other(2), SIZE);
        restore(&engine, &snapshots, 1).unwrap();
        assert!(content(&engine, other(2)) == at_the_pause, "{complete}");
    }
}

/// Reading the whole volume again would find this write, and take as long.
#[test]
fn the_pause_does_not_read_what_nothing_wrote() {
    let (_dir, engine, snapshots) = filled();
    let holder = attached(&engine);
    let file = File::from(holder.disk().unwrap().try_clone_to_owned().unwrap());
    let mut busy = Busy::new(&file);
    busy.looks = 40;
    let before = content(&engine, id(1));
    let calls = Mutex::new(0);
    let mut writer = Writer::new(|| {});
    *writer.busy.lock().unwrap() = Some(busy);
    writer.before_freeze = Box::new(|| {
        let mut calls = calls.lock().unwrap();
        *calls += 1;
        if *calls == 2 {
            file.write_all_at(b"unnamed", 0).unwrap();
        }
    });
    create_attached(&engine, &snapshots, &writer, PAUSE).unwrap();
    made(&engine, 3, other(2), SIZE);
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == before);
}

#[test]
fn a_service_is_released_at_the_limit_and_the_snapshot_fails() {
    let (_dir, engine, snapshots) = filled();
    let _holder = attached(&engine);
    let writer = Writer::new(|| {});
    assert!(matches!(
        create_attached(&engine, &snapshots, &writer, Duration::ZERO),
        Err(SnapshotError::PauseTooLong)
    ));
    assert_eq!(*writer.calls.lock().unwrap(), ["freeze", "thaw"]);

    // Writes already wait while the filesystem completes itself.
    let mut slow = Writer::new(|| {});
    slow.freezing = Duration::from_millis(300);
    let limit = Duration::from_millis(250);
    assert!(matches!(
        create_attached(&engine, &snapshots, &slow, limit),
        Err(SnapshotError::PauseTooLong)
    ));

    let mut stuck = Writer::new(|| {});
    stuck.thaw = || Err(io::Error::other("still frozen"));
    assert!(matches!(
        create_attached(&engine, &snapshots, &stuck, PAUSE),
        Err(SnapshotError::StillPaused(_))
    ));
    // A mounted volume is never copied without a pause.
    assert!(matches!(
        snapshots.create(
            number(1),
            &engine.snapshot_source(id(3), NO).unwrap(),
            1_000,
            None,
            PAUSE,
            &RUN
        ),
        Err(SnapshotError::Refused(Refusal::NotDetached))
    ));
    assert_eq!(left_behind(&snapshots), 0);
}

#[test]
fn a_writer_that_arrives_during_the_copy_makes_it_fail() {
    let (_dir, engine, snapshots) = filled();
    let source = engine.snapshot_source(id(2), NO).unwrap();
    let _holder = attached(&engine);
    assert!(matches!(
        snapshots.create(number(1), &source, 1_000, None, PAUSE, &RUN),
        Err(SnapshotError::Changed)
    ));
    assert!(matches!(
        engine.snapshot_source(id(2), NO),
        Err(SnapshotError::Refused(Refusal::Stale))
    ));
    assert_eq!(left_behind(&snapshots), 0);
}

/// An attach that finds the disk locked is refused for good. A snapshot of a
/// stopped service must therefore never lock it, not even for a moment.
#[test]
fn a_snapshot_never_takes_the_lock_that_a_writer_needs() {
    let (_dir, engine, snapshots) = filled();
    let writer = disk(&engine, id(1));
    assert!(try_exclusive(&writer).unwrap());
    create(&engine, &snapshots, 1).unwrap();
}

#[test]
fn an_interruption_at_any_step_leaves_no_partial_snapshot() {
    let mut finished = false;
    for cut in 0..32 {
        let (_dir, engine, snapshots) = filled();
        let holder = attached(&engine);
        let before = content(&engine, id(1));
        snapshots.cut.set(Some(cut));
        let attempt = create_attached(&engine, &snapshots, &Writer::new(|| {}), PAUSE);
        finished = attempt.is_ok();
        drop(snapshots);

        let snapshots = Snapshots::open(&engine.root.path, LIMITS).unwrap();
        let listed = snapshots.list().unwrap();
        assert_eq!(left_behind(&snapshots), listed.len());
        for (id, snapshot) in &listed {
            assert_eq!(
                snapshots.verify(*id, &RUN).unwrap(),
                snapshot.clone().unwrap()
            );
        }
        create_attached(&engine, &snapshots, &Writer::new(|| {}), PAUSE).unwrap();
        made(&engine, 3, other(2), SIZE);
        restore(&engine, &snapshots, 1).unwrap();
        assert!(content(&engine, other(2)) == before);
        drop(holder);
        if finished {
            assert!(cut > 4, "the steps were not cut");
            break;
        }
    }
    assert!(finished);
}

#[test]
fn an_interrupted_restore_gets_no_writer_until_it_is_repeated() {
    let mut finished = false;
    for cut in 0..32 {
        let (_dir, engine, snapshots) = filled();
        create(&engine, &snapshots, 1).unwrap();
        made(&engine, 2, other(2), SIZE);
        snapshots.cut.set(Some(cut));
        finished = restore(&engine, &snapshots, 1).is_ok();
        drop(snapshots);
        let writer = |operation| {
            let request = Request {
                operation: req(operation, 1).operation,
                identity: Identity {
                    epoch: id(2).epoch,
                    ..other(2)
                },
            };
            engine.attach(request, Exposure::Path, NO).unwrap()
        };
        if finished {
            assert!(cut > 2, "the steps were not cut");
        } else {
            assert_eq!(writer(3).outcome, Outcome::Refused(Refusal::Busy));
            assert!(matches!(
                engine.snapshot_source(other(2), NO),
                Err(SnapshotError::Refused(Refusal::Busy))
            ));
        }
        let snapshots = Snapshots::open(&engine.root.path, LIMITS).unwrap();
        restore(&engine, &snapshots, 1).unwrap();
        assert!(content(&engine, other(2)) == content(&engine, id(1)));
        assert!(writer(4).attachment.is_some());
        if finished {
            break;
        }
    }
    assert!(finished);
}

/// A copy to another machine and a snapshot use the same new volumes. None
/// may take what the other has only half filled.
#[test]
fn a_transfer_and_a_restore_never_mix_on_one_volume() {
    let (_dir, engine, snapshots) = filled();
    create(&engine, &snapshots, 1).unwrap();
    made(&engine, 2, other(2), SIZE);
    let read = |pass| engine.read_copy(other(2), pass, NO).unwrap();
    let fill = || engine.fill_copy(other(2), Pass::Final, NO).unwrap().err();

    // While a transfer fills the volume.
    let filling = engine
        .fill_copy(other(2), Pass::Final, NO)
        .unwrap()
        .unwrap();
    assert!(matches!(
        restore(&engine, &snapshots, 1),
        Err(SnapshotError::Refused(Refusal::Busy))
    ));
    let unused = || {
        let source = engine.snapshot_source(other(2), NO);
        matches!(source, Err(SnapshotError::Unused))
    };
    assert!(unused());
    // One that broke off looks the same as one that never began.
    drop(filling);
    assert!(unused());

    // A final read that began before the restore did.
    let early = read(Pass::Final).unwrap();
    snapshots.cut.set(Some(1));
    assert!(restore(&engine, &snapshots, 1).is_err());
    for pass in [Pass::Live, Pass::Final] {
        assert_eq!(read(pass).err(), Some(Refusal::Busy));
    }
    assert_eq!(fill(), Some(Refusal::Busy));
    snapshots.cut.set(None);
    restore(&engine, &snapshots, 1).unwrap();
    // Every block it asks about is one this side does not have.
    let served = early.serve(io::repeat(1), io::sink(), None, &RUN);
    assert!(matches!(served, Err(Error::Busy)), "{served:?}");

    // Once restored it is a volume like any other, and never filled again.
    let served = read(Pass::Final).unwrap();
    served.serve(io::repeat(1), io::sink(), None, &RUN).unwrap();
    assert_eq!(fill(), Some(Refusal::Existing));
    assert!(content(&engine, other(2)) == content(&engine, id(1)));
}

#[test]
fn an_interrupted_removal_is_finished_and_never_listed() {
    let (_dir, engine, snapshots) = filled();
    create(&engine, &snapshots, 1).unwrap();
    snapshots.cut.set(Some(0));
    assert!(snapshots.delete(number(1)).is_err());
    assert_eq!(snapshots.list().unwrap(), []);
    assert_eq!(left_behind(&snapshots), 1);
    let snapshots = Snapshots::open(&engine.root.path, LIMITS).unwrap();
    assert_eq!(left_behind(&snapshots), 0);
}

#[test]
fn a_stopped_copy_leaves_nothing_and_a_busy_root_refuses_a_second() {
    let (_dir, engine, snapshots) = filled();
    let source = engine.snapshot_source(id(2), NO).unwrap();
    let stop = AtomicBool::new(true);
    assert!(matches!(
        snapshots.create(number(1), &source, 1_000, None, PAUSE, &stop),
        Err(SnapshotError::Stopped)
    ));
    assert_eq!(left_behind(&snapshots), 0);
    let _other = snapshots.exclusive().unwrap();
    assert!(matches!(
        create(&engine, &snapshots, 1),
        Err(SnapshotError::Busy)
    ));
}

#[test]
fn room_promised_to_volumes_is_not_used_for_snapshots() {
    let limits = Limits {
        max_logical_bytes: 1 << 43,
        ..LIMITS
    };
    let (_dir, engine) = fixture_with(limits);
    made(&engine, 1, id(1), SIZE);
    used(&engine);
    disk(&engine, id(1)).write_all_at(&[1; 8192], 0).unwrap();
    let snapshots = Snapshots::open(&engine.root.path, limits).unwrap();
    let source = engine.snapshot_source(id(2), NO).unwrap();
    let plan = snapshots.plan(&source).unwrap();
    assert!(plan.fits() && plan.needed >= 8192 && !plan.measured);
    assert_eq!(plan.pause, None);

    // A volume from before space was reserved can be promised more than the test
    // disk has free. The engine no longer makes one, so write it down.
    made(&engine, 2, other(2), SIZE);
    let mut journal = snapshots.journal().unwrap();
    let old = |entry: &&mut Entry| entry.identity.name() == other(2).name();
    journal.entries.iter_mut().find(old).unwrap().logical = 1 << 43;
    engine.save(&journal, false).unwrap();
    assert!(!snapshots.plan(&source).unwrap().fits());
    assert!(matches!(
        snapshots.create(number(1), &source, 1_000, None, PAUSE, &RUN),
        Err(SnapshotError::NoRoom { needed, available: 0 }) if needed == plan.needed
    ));
    assert_eq!(left_behind(&snapshots), 0);
}

#[test]
fn a_plan_uses_the_speed_the_last_snapshot_measured() {
    let (_dir, engine, snapshots) = filled();
    let _holder = attached(&engine);
    let source = engine.snapshot_source(id(3), NO).unwrap();
    let assumed = snapshots.plan(&source).unwrap();
    assert!(!assumed.measured && assumed.pause.is_some());
    create_attached(&engine, &snapshots, &Writer::new(|| {}), PAUSE).unwrap();
    let measured = snapshots.plan(&source).unwrap();
    assert!(measured.measured);
    assert!(measured.pause.unwrap() <= measured.duration);
}

#[test]
fn damage_is_found_before_a_volume_can_use_it() {
    let (_dir, engine, snapshots) = filled();
    create(&engine, &snapshots, 1).unwrap();
    made(&engine, 2, other(2), SIZE);
    let folder = snapshots.folder(number(1)).unwrap();
    let byte = |name, at| {
        let file = folder.open_file(name, OFlags::RDWR).unwrap();
        let mut value = [0];
        file.read_exact_at(&mut value, at).unwrap();
        file.write_all_at(&[value[0] ^ 1], at).unwrap();
    };
    // In data, and in a hole that must read as zeros.
    for at in [2, 2 * CHUNK + 9] {
        byte(DISK, at);
        assert!(matches!(
            snapshots.verify(number(1), &RUN),
            Err(SnapshotError::Damaged)
        ));
        assert!(matches!(
            restore(&engine, &snapshots, 1),
            Err(SnapshotError::Damaged)
        ));
        byte(DISK, at);
    }
    byte(DIGESTS, 0);
    assert!(matches!(
        snapshots.verify(number(1), &RUN),
        Err(SnapshotError::Damaged)
    ));
    byte(DIGESTS, 0);
    // Repaired, the same restore goes on.
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == content(&engine, id(1)));

    byte(MANIFEST, MAGIC.len() as u64 + 40);
    assert_eq!(snapshots.list().unwrap(), [(number(1), None)]);
    assert!(snapshots.delete(number(1)).unwrap());
}

#[test]
fn a_restore_fills_a_new_volume_that_something_has_read() {
    let (_dir, engine, snapshots) = filled();
    create(&engine, &snapshots, 1).unwrap();
    made(&engine, 2, other(2), SIZE);
    assert!(content(&engine, other(2)).iter().all(|byte| *byte == 0));
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == content(&engine, id(2)));
}

#[test]
fn a_restore_never_overwrites_a_volume_that_holds_data() {
    let (_dir, engine, snapshots) = filled();
    create(&engine, &snapshots, 1).unwrap();
    made(&engine, 2, other(2), SIZE);
    disk(&engine, other(2)).write_all_at(b"mine", 9).unwrap();
    assert!(matches!(
        restore(&engine, &snapshots, 1),
        Err(SnapshotError::Conflict)
    ));
    assert_eq!(&content(&engine, other(2))[9..13], b"mine");

    made(&engine, 3, other(3), SIZE + 4096);
    let target = engine.restore_target(other(3), NO).unwrap();
    assert!(matches!(
        snapshots.restore(number(1), &target, &RUN),
        Err(SnapshotError::Refused(Refusal::InvalidSize))
    ));
    assert!(matches!(
        engine.restore_target(id(2), NO),
        Err(SnapshotError::Refused(Refusal::Existing))
    ));
}

/// Pins the manifest bytes: the magic with its NUL, the SHA-256 of the
/// payload, then the JSON. Snapshots outlive the version that made them.
#[test]
fn manifest_golden() {
    const PAYLOAD: &str = include_str!("../../../tests/fixtures/snapshot-manifest-cnsnap1.json");
    let (_dir, _engine, snapshots) = filled();
    let pending = Pending::create(&snapshots, number(0x51)).unwrap();
    let mut file = pending.file(MANIFEST).unwrap();
    file.write_all(b"CNSNAP1\0").unwrap();
    file.write_all(&Sha256::digest(PAYLOAD.trim_end())).unwrap();
    file.write_all(PAYLOAD.trim_end().as_bytes()).unwrap();
    pending.publish().unwrap();
    let snapshot = snapshots.read(number(0x51)).unwrap();
    assert_eq!(
        snapshot,
        Snapshot {
            id: number(0x51),
            source: id(3),
            origin: CopyId(Uuid::from_u128(0x12)),
            created_at_ms: 1_700_000_000_000,
            logical: 8192,
            charged: 4096,
            cloned: true,
            pause_ms: Some(12),
            elapsed_ms: 345,
            content: [9; 32],
            attributes: BTreeMap::from([("user.canaveral.note".into(), b"kept".to_vec())]),
        }
    );
    assert_eq!(
        serde_json::to_string(&snapshot).unwrap(),
        PAYLOAD.trim_end()
    );
}

/// A node can take the whole size of a volume when it makes it. What nothing
/// was written to takes no room in a copy, and a restore fills such a volume.
#[test]
#[cfg(target_os = "linux")]
fn space_that_a_volume_only_holds_is_not_copied() {
    let (_dir, engine, snapshots) = filled();
    let reserve = |identity| {
        let file = disk(&engine, identity);
        fs::fallocate(&file, fs::FallocateFlags::empty(), 0, SIZE).unwrap();
        // What was read stays in memory and would count as written.
        forget(&file).unwrap();
        assert!(usage(&file).unwrap().allocated >= SIZE);
    };
    let source = engine.snapshot_source(id(2), NO).unwrap();
    let written = snapshots.plan(&source).unwrap().needed;
    assert!(written < CHUNK, "{written}");
    let before = content(&engine, id(1));
    reserve(id(1));
    let plan = snapshots.plan(&source).unwrap();
    let snapshot = create(&engine, &snapshots, 1).unwrap();
    if plan.cloned && shares_reserved(&source.file).unwrap() {
        assert!(plan.needed >= SIZE);
    } else {
        assert_eq!(plan.needed, written);
        assert!(snapshot.charged < CHUNK, "{}", snapshot.charged);
        // The copy has read whole chunks. The next one is still as small.
        assert_eq!(snapshots.plan(&source).unwrap().needed, written);
    }
    made(&engine, 2, other(2), SIZE);
    reserve(other(2));
    restore(&engine, &snapshots, 1).unwrap();
    assert!(content(&engine, other(2)) == before);
}

/// Room is asked for what is written, so the last snapshot that fits is made.
#[test]
fn only_the_blocks_that_hold_something_are_charged() {
    let mut chunk = vec![0; 5 * 4096 + 100];
    assert_eq!(written(&chunk).count(), 0);
    chunk[4096] = 1;
    chunk[3 * 4096 - 1] = 1;
    chunk[5 * 4096 + 99] = 1;
    let parts: Vec<_> = written(&chunk).collect();
    assert_eq!(parts, [4096..3 * 4096, 5 * 4096..5 * 4096 + 100]);
    assert_eq!(written(&[]).count(), 0);
}
