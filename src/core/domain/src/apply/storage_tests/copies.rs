//! Copies of a snapshot on another node, and what a lost node leaves.

use super::snapshots::{done, refused};
use super::*;

const STORED: u64 = 2048;

/// A volume with one finished snapshot, on two nodes that know copies.
fn ready() -> (Volumes, Object, u64) {
    let (mut f, volume, _) = Volumes::with_snapshots();
    for actor in [HOST, SECOND] {
        let mut node = fixture_node(&f.tx, actor);
        let feature = VOLUME_SNAPSHOT_COPY_FEATURE.to_owned();
        node.inventory.features.insert(feature);
        put_node(&mut f.tx, node);
    }
    let key = Record::SecretsKey(SecretsKeyId([7; 32]));
    f.tx.put(RecordKey::SecretsKey, key).unwrap();
    let before = f.used();
    let snapshot = f.take(500, volume).0;
    f.tell(snapshot, HOST, done());
    (f, snapshot, before)
}

impl Volumes {
    fn copy_to(&mut self, snapshot: Object, node: NodeActor, copy_id: u128) -> Applied {
        let version = self.snapshot(snapshot).version;
        let create = Mutation::CreateVolumeSnapshotCopy {
            object: snapshot,
            node_id: node.node_id,
            copy_id: id(copy_id),
        };
        self.send(self.owner, Some(version), create)
    }

    fn drop_copy(&mut self, snapshot: Object, node: NodeActor) -> Applied {
        let version = self.snapshot(snapshot).version;
        let delete = Mutation::DeleteVolumeSnapshotCopy {
            object: snapshot,
            node_id: node.node_id,
        };
        self.send(self.owner, Some(version), delete)
    }

    fn answer(
        &mut self,
        snapshot: Object,
        copy_id: u128,
        report: VolumeSnapshotCopyReport,
    ) -> Applied {
        let report = Mutation::ReportVolumeSnapshotCopy {
            object: snapshot,
            copy_id: id(copy_id),
            report,
        };
        self.send(Actor::Node(SECOND), None, report)
    }

    fn lose(&mut self, node: NodeActor) {
        let version = fixture_node(&self.tx, node).version;
        let remove = Mutation::RemoveNode { node, force: true };
        assert_eq!(
            self.send(self.operator, Some(version), remove),
            Applied::Empty
        );
    }

    fn copy_charge(&self, copy_id: u128) -> Option<u64> {
        let copies = self.ledger(SECOND).volume_copies;
        copies.get(&id(copy_id)).copied()
    }

    fn gone(&self, snapshot: Object) -> bool {
        let kind = QueryKind::Get(Subject::Object(snapshot));
        read_as(&self.tx, self.owner, kind).is_err()
    }
}

fn stored() -> VolumeSnapshotCopyReport {
    VolumeSnapshotCopyReport::Stored {
        stored_bytes: STORED,
    }
}

const REMOVED: VolumeSnapshotCopyReport = VolumeSnapshotCopyReport::Removed;

#[track_caller]
fn accepted(applied: Applied) {
    assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
}

#[test]
fn a_copy_is_charged_to_its_own_node_until_that_removed_it() {
    let (mut f, snapshot, before) = ready();
    let alone = f.used();
    accepted(f.copy_to(snapshot, SECOND, 600));
    let full = sealed_copy_bytes(4096);
    assert!(full > 4096);
    assert_eq!((f.copy_charge(600), f.used()), (Some(full), alone + full));
    let copy = f.snapshot(snapshot).copies[0];
    assert_eq!(copy.state, VolumeSnapshotCopyState::Copying);
    assert_eq!((copy.stored_bytes, copy.checked_at), (None, None));

    // Only its node hears of it, and from whom to fetch it.
    assert_eq!(f.job(HOST), None);
    let receive = VolumeSnapshotTask::Receive {
        copy_id: id(600),
        source: HOST,
    };
    assert_eq!(f.job(SECOND).unwrap().task, receive);
    let again = refused(ErrorCode::AlreadyExists);
    assert_eq!(f.copy_to(snapshot, SECOND, 601), again);

    assert_eq!(f.answer(snapshot, 600, stored()), Applied::Empty);
    let value = f.snapshot(snapshot);
    assert_eq!(value.copies[0].state, VolumeSnapshotCopyState::Ready);
    assert_eq!(value.copies[0].stored_bytes, Some(STORED));
    assert!(value.copies[0].checked_at.is_some());
    assert_eq!(f.used(), alone + STORED);
    assert_eq!(f.job(SECOND), None);
    assert_eq!(f.answer(snapshot, 600, stored()), Applied::Empty);
    assert_eq!(f.snapshot(snapshot), value);

    // The snapshot stays when only the copy goes.
    accepted(f.drop_copy(snapshot, SECOND));
    let discard = VolumeSnapshotTask::Discard { copy_id: id(600) };
    assert_eq!(f.job(SECOND).unwrap().task, discard);
    assert_eq!(f.copy_charge(600), Some(STORED));
    assert_eq!(f.answer(snapshot, 600, REMOVED), Applied::Empty);
    assert_eq!((f.copy_charge(600), f.used()), (None, alone));
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Ready);
    assert!(value.copies.is_empty());

    // A late answer about the first copy says nothing about the second.
    accepted(f.copy_to(snapshot, SECOND, 601));
    let late = refused(ErrorCode::VolumeReportAuthority);
    assert_eq!(f.answer(snapshot, 600, stored()), late);
    assert_eq!(f.answer(snapshot, 601, stored()), Applied::Empty);

    // The snapshot goes once both nodes removed their part.
    accepted(f.drop_snapshot(snapshot));
    let removed = VolumeSnapshotReport::Removed;
    assert_eq!(f.tell(snapshot, HOST, removed), Applied::Empty);
    assert_eq!((f.charged(snapshot), f.used()), (None, before + STORED));
    assert_eq!(f.snapshot(snapshot).state, VolumeSnapshotState::Deleting);
    let twice = refused(ErrorCode::VolumeReportAuthority);
    assert_eq!(f.tell(snapshot, HOST, removed), twice);
    assert_eq!(f.answer(snapshot, 601, REMOVED), Applied::Empty);
    assert!(f.gone(snapshot));
    assert_eq!(f.used(), before);
}

#[test]
fn a_copy_needs_another_node_that_can_keep_it() {
    let (mut f, snapshot, _) = ready();
    let invalid = refused(ErrorCode::InvalidRequest);
    assert_eq!(f.copy_to(snapshot, HOST, 600), invalid);
    let mut second = fixture_node(&f.tx, SECOND);
    let budgets = second.cluster.budgets;
    second.cluster.budgets.volume_bytes = 4096;
    put_node(&mut f.tx, second);
    let full = f.copy_to(snapshot, SECOND, 600);
    assert!(matches!(full, Applied::Rejected(_)), "{full:?}");
    let mut second = fixture_node(&f.tx, SECOND);
    second.cluster.budgets = budgets;
    let features = &mut second.inventory.features;
    features.remove(VOLUME_SNAPSHOT_COPY_FEATURE);
    put_node(&mut f.tx, second);
    let outdated = refused(ErrorCode::VolumeSnapshotUnsupported);
    assert_eq!(f.copy_to(snapshot, SECOND, 600), outdated);
    assert!(f.snapshot(snapshot).copies.is_empty());
}

#[test]
fn a_copy_needs_the_key_of_the_installation() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    for actor in [HOST, SECOND] {
        let mut node = fixture_node(&f.tx, actor);
        let feature = VOLUME_SNAPSHOT_COPY_FEATURE.to_owned();
        node.inventory.features.insert(feature);
        put_node(&mut f.tx, node);
    }
    let snapshot = f.take(500, volume).0;
    let early = refused(ErrorCode::VolumeSnapshotNotReady);
    assert_eq!(f.copy_to(snapshot, SECOND, 600), early);
    f.tell(snapshot, HOST, done());
    let no_key = refused(ErrorCode::SecretsKeyUnavailable);
    assert_eq!(f.copy_to(snapshot, SECOND, 600), no_key);
}

#[test]
fn a_snapshot_survives_its_node_in_a_copy() {
    let (mut f, snapshot, before) = ready();
    f.copy_to(snapshot, SECOND, 600);
    f.answer(snapshot, 600, stored());
    f.lose(HOST);
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Ready);
    assert_eq!((value.node_lost, value.failure), (true, None));

    // A volume is filled from the copy, on the node that has it.
    let (restored, created) = f.restore(301, snapshot, 4096);
    accepted(created);
    let placement = VolumePlacement::Local {
        node_id: SECOND.node_id,
    };
    assert_eq!(f.volume(restored).spec.placement, placement);
    f.allocate(restored, id(401), SECOND);
    let Applied::VolumeDispatch(dispatch) = f.begin(restored, VolumeOperation::Provision) else {
        panic!("no dispatch")
    };
    let engine_id = volume_snapshot_engine_id(snapshot);
    assert_eq!(dispatch.restore, Some(engine_id));
    let in_use = refused(ErrorCode::VolumeSnapshotInUse);
    assert_eq!(f.drop_copy(snapshot, SECOND), in_use);
    assert_eq!(f.drop_snapshot(snapshot), in_use);
    let filled = VolumeEvent::Provisioned { size_bytes: 4096 };
    f.complete(restored, filled);
    let restored_bytes = 4096;

    // What the lost node was charged comes back with the last part.
    accepted(f.drop_snapshot(snapshot));
    assert_eq!(f.answer(snapshot, 600, REMOVED), Applied::Empty);
    assert!(f.gone(snapshot));
    assert_eq!((f.charged(snapshot), f.copy_charge(600)), (None, None));
    assert_eq!(f.used(), before + restored_bytes);
}

#[test]
fn a_copy_that_was_not_whole_is_lost_with_the_original() {
    let (mut f, snapshot, before) = ready();
    f.copy_to(snapshot, SECOND, 600);
    f.lose(HOST);
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Failed);
    assert_eq!(value.failure, Some(VolumeSnapshotFailure::NodeLost));
    let discard = VolumeSnapshotTask::Discard { copy_id: id(600) };
    assert_eq!(f.job(SECOND).unwrap().task, discard);

    // It goes once the other node has removed what it had received.
    accepted(f.drop_snapshot(snapshot));
    assert_eq!(f.snapshot(snapshot).state, VolumeSnapshotState::Deleting);
    assert_eq!(f.answer(snapshot, 600, REMOVED), Applied::Empty);
    assert!(f.gone(snapshot));
    assert_eq!(f.used(), before);
}

#[test]
fn a_lost_or_damaged_copy_leaves_the_snapshot() {
    let (mut f, snapshot, before) = ready();
    let alone = f.used();
    f.copy_to(snapshot, SECOND, 600);
    f.answer(snapshot, 600, stored());
    let failure = VolumeSnapshotCopyFailure::Damaged;
    let damaged = VolumeSnapshotCopyReport::Failed { failure };
    assert_eq!(f.answer(snapshot, 600, damaged), Applied::Empty);
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Ready);
    assert_eq!(value.copies[0].failure, Some(failure));
    assert_eq!((f.copy_charge(600), f.used()), (None, alone));
    accepted(f.drop_copy(snapshot, SECOND));
    assert!(f.snapshot(snapshot).copies.is_empty());

    f.copy_to(snapshot, SECOND, 601);
    f.answer(snapshot, 601, stored());
    f.lose(SECOND);
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Ready);
    let lost = Some(VolumeSnapshotCopyFailure::NodeLost);
    assert_eq!(value.copies[0].failure, lost);
    assert_eq!(f.used(), alone + STORED);

    // Nobody can answer for the lost copy, so the other node's answer ends it.
    accepted(f.drop_snapshot(snapshot));
    let removed = VolumeSnapshotReport::Removed;
    assert_eq!(f.tell(snapshot, HOST, removed), Applied::Empty);
    assert!(f.gone(snapshot));
    assert_eq!((f.copy_charge(601), f.used()), (None, before));
}

#[test]
fn a_snapshot_whose_last_part_is_lost_can_still_be_deleted() {
    let (mut f, snapshot, before) = ready();
    f.copy_to(snapshot, SECOND, 600);
    f.answer(snapshot, 600, stored());
    accepted(f.drop_snapshot(snapshot));
    let removed = VolumeSnapshotReport::Removed;
    assert_eq!(f.tell(snapshot, HOST, removed), Applied::Empty);
    f.lose(SECOND);
    assert_eq!(f.snapshot(snapshot).state, VolumeSnapshotState::Failed);
    assert_eq!(f.drop_snapshot(snapshot), Applied::Empty);
    assert!(f.gone(snapshot));
    assert_eq!(f.used(), before);
}
