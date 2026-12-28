//! Snapshots that a volume gets by itself.

use super::snapshots::{done, refused};
use super::*;

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

impl Volumes {
    fn schedule(&mut self, volume: Object, times: Option<(u16, u16)>) -> Applied {
        let version = self.volume(volume).version;
        let times = times.map(|(every_hours, keep)| VolumeSnapshotTimes { every_hours, keep });
        let object = volume;
        let set = Mutation::SetVolumeSnapshotSchedule { object, times };
        self.send(self.owner, Some(version), set)
    }

    fn plan(&self, volume: Object) -> VolumeSnapshotSchedule {
        self.volume(volume).snapshot_schedule.unwrap()
    }

    fn reason(&self, volume: Object) -> Option<VolumeSnapshotFailure> {
        self.plan(volume).problem.map(|problem| problem.reason)
    }

    fn clock(&self) -> u64 {
        maintenance::clock(&self.tx).unwrap().at
    }

    fn wait(&mut self, seconds: u64) {
        let at = self.clock() + seconds;
        maintenance::advance(&mut self.tx, at).unwrap();
        // The owner signs in again.
        let Actor::Session(verifier) = self.owner else {
            unreachable!()
        };
        let key = RecordKey::Session(verifier);
        let Some(Record::Session {
            mut session,
            revoked,
            generation,
        }) = self.tx.get(&key).unwrap()
        else {
            panic!("no session")
        };
        session.expires_at = at + 20_000;
        let again = Record::Session {
            session,
            revoked,
            generation,
        };
        self.tx.put(key, again).unwrap();
    }

    fn due(&self, node: NodeActor) -> Option<Object> {
        let kind = QueryKind::VolumeSnapshotWork { after: None };
        match read_as(&self.tx, Actor::Node(node), kind).unwrap() {
            View::VolumeSnapshotWork { due, .. } => due,
            other => panic!("no work view: {other:?}"),
        }
    }

    fn start(&mut self, number: u128, volume: Object, node: NodeActor) -> Applied {
        let run = Mutation::RunVolumeSnapshotSchedule {
            object: volume,
            snapshot_id: id(number),
        };
        self.send(Actor::Node(node), None, run)
    }

    /// Everything the node does for one snapshot that is due.
    fn made(&mut self, number: u128, volume: Object) -> Object {
        assert_eq!(self.due(HOST), Some(volume));
        assert_eq!(self.start(number, volume, HOST), Applied::Empty);
        let snapshot = self.snapshot_object(number);
        assert!(self.snapshot(snapshot).scheduled);
        assert_eq!(self.tell(snapshot, HOST, done()), Applied::Empty);
        snapshot
    }

    fn leaving(&self, snapshot: Object) -> bool {
        self.snapshot(snapshot).state == VolumeSnapshotState::Deleting
    }

    fn removed(&mut self, snapshot: Object) {
        let removed = VolumeSnapshotReport::Removed;
        assert_eq!(self.tell(snapshot, HOST, removed), Applied::Empty);
    }

    fn room(&mut self, volume_bytes: u64) {
        let mut host = fixture_node(&self.tx, HOST);
        host.cluster.budgets.volume_bytes = volume_bytes;
        put_node(&mut self.tx, host);
    }
}

#[test]
fn a_schedule_makes_one_snapshot_for_all_the_times_it_missed() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    assert_eq!(f.due(HOST), None);
    for times in [(0, 7), (721, 7), (24, 0), (24, 91)] {
        let invalid = refused(ErrorCode::InvalidRequest);
        assert_eq!(f.schedule(volume, Some(times)), invalid);
    }
    let set = f.schedule(volume, Some((24, 7)));
    assert!(matches!(set, Applied::Resource(_)), "{set:?}");
    let first = f.plan(volume).next_at;

    // Only the node that has the volume is asked, and only it can start one.
    assert_eq!(f.due(SECOND), None);
    let stale = refused(ErrorCode::VolumeReportStale);
    assert_eq!(f.start(500, volume, SECOND), stale);
    let made = f.made(500, volume);
    let made = f.snapshot(made).created_at;
    assert_eq!(f.plan(volume).next_at, first + DAY);
    assert_eq!(f.plan(volume).last_ready_at, Some(made));
    assert_eq!(f.due(HOST), None);
    assert_eq!(f.start(501, volume, HOST), stale);

    // The node was off for three days and an hour.
    f.wait(3 * DAY + HOUR);
    let made = f.made(501, volume);
    let made = f.snapshot(made).created_at;
    assert_eq!(f.plan(volume).next_at, first + 4 * DAY);
    assert_eq!(f.due(HOST), None);

    // A change counts from the last good one, and ending it keeps them.
    f.schedule(volume, Some((48, 7)));
    assert_eq!(f.plan(volume).next_at, made + 2 * DAY);
    f.schedule(volume, None);
    assert_eq!(f.volume(volume).snapshot_schedule, None);
    f.wait(30 * DAY);
    assert_eq!(f.due(HOST), None);
    let ready = VolumeSnapshotState::Ready;
    for number in [500, 501] {
        assert_eq!(f.snapshot(f.snapshot_object(number)).state, ready);
    }
}

#[test]
fn a_schedule_waits_for_a_snapshot_that_somebody_makes() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    f.schedule(volume, Some((24, 7)));
    let (own, _) = f.take(500, volume);
    assert_eq!(f.due(HOST), None);
    f.tell(own, HOST, done());
    f.made(501, volume);

    // A volume that nothing used says so, and is tried again.
    let empty = f.create(301, 4096).0;
    f.schedule(empty, Some((24, 7)));
    assert_eq!(f.due(HOST), None);
    f.allocate(empty, id(401), HOST);
    f.begin(empty, VolumeOperation::Provision);
    f.complete(empty, VolumeEvent::Provisioned { size_bytes: 4096 });
    assert_eq!(f.due(HOST), Some(empty));
    assert_eq!(f.start(502, empty, HOST), Applied::Empty);
    let unused = Some(VolumeSnapshotFailure::VolumeUnused);
    assert_eq!(f.reason(empty), unused);
    assert_eq!(f.due(HOST), None);
    f.wait(HOUR);
    assert_eq!(f.due(HOST), Some(empty));

    // The schedule goes with its volume.
    let version = f.volume(empty).version;
    let delete = Mutation::DeleteVolume { object: empty };
    let deleted = f.send(f.owner, Some(version), delete);
    assert!(matches!(deleted, Applied::Resource(_)), "{deleted:?}");
    assert_eq!(f.due(HOST), None);
}

#[test]
fn the_oldest_go_only_after_a_new_one_is_ready() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    f.schedule(volume, Some((24, 2)));
    let own = f.take(490, volume).0;
    f.tell(own, HOST, done());
    let first = f.made(500, volume);
    f.wait(DAY);
    let second = f.made(501, volume);
    f.wait(DAY);

    // Two are there and the third is on its way. It fails.
    f.start(502, volume, HOST);
    assert!(!f.leaving(first));
    let failure = VolumeSnapshotFailure::PauseTooLong;
    let failed = f.snapshot_object(502);
    f.tell(failed, HOST, VolumeSnapshotReport::Failed { failure });
    let gone = QueryKind::Get(Subject::Object(failed));
    assert_eq!(read_as(&f.tx, f.owner, gone), Err(ErrorCode::NotFound));
    assert_eq!(f.charged(failed), None);
    assert_eq!(f.reason(volume), Some(failure));
    assert!(!f.leaving(first) && !f.leaving(second));

    // The next try works, after an hour. One in use goes another time.
    assert_eq!(f.due(HOST), None);
    f.wait(HOUR);
    let restored = f.restore(301, first, 4096).0;
    let third = f.made(503, volume);
    assert_eq!(f.reason(volume), None);
    assert!(!f.leaving(first) && f.leaving(second));
    f.removed(second);
    assert_eq!(f.delete(restored), Applied::Empty);
    f.wait(DAY);
    let fourth = f.made(504, volume);
    assert!(f.leaving(first) && !f.leaving(third) && !f.leaving(fourth));
    assert!(!f.leaving(own));
}

#[test]
fn a_full_disk_costs_one_old_snapshot_and_never_the_last() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    f.schedule(volume, Some((24, 7)));
    let mut all = Vec::new();
    for number in 500..503 {
        all.push(f.made(number, volume));
        f.wait(DAY);
    }
    f.room(4096 + 3 * 1024);
    let no_room = Some(VolumeSnapshotFailure::NoRoom);
    assert_eq!(f.start(510, volume, HOST), Applied::Empty);
    assert_eq!(f.reason(volume), no_room);
    assert!(f.leaving(all[0]) && !f.leaving(all[1]));
    f.removed(all[0]);

    // It is still full. Trying again must not empty the list.
    for number in 511..515 {
        assert_eq!(f.due(HOST), None);
        f.wait(HOUR);
        assert_eq!(f.due(HOST), Some(volume));
        assert_eq!(f.start(number, volume, HOST), Applied::Empty);
        assert_eq!(f.reason(volume), no_room);
    }
    assert!(!f.leaving(all[1]) && !f.leaving(all[2]));

    // With room again it works, and the next failure may cost one again.
    f.room(MAX_VOLUME_BYTES);
    f.wait(HOUR);
    let new = f.made(520, volume);
    assert_eq!(f.reason(volume), None);
    f.drop_snapshot(all[1]);
    f.drop_snapshot(all[2]);
    f.wait(DAY);
    f.start(521, volume, HOST);
    let failure = VolumeSnapshotFailure::NoRoom;
    let failed = f.snapshot_object(521);
    f.tell(failed, HOST, VolumeSnapshotReport::Failed { failure });
    assert_eq!(f.reason(volume), no_room);
    assert!(!f.leaving(new));
}
