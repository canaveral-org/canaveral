//! Snapshots of a volume, and volumes filled from one.

use super::*;

const NONE: VolumeSnapshotResult = VolumeSnapshotResult {
    taken_at: 1_000,
    stored_bytes: 1024,
    shares_data: false,
    paused_milliseconds: Some(40),
    took_seconds: 2,
};

impl Volumes {
    pub(super) fn with_snapshots() -> (Self, Object, PermanentWork) {
        let mut f = Self::new();
        for actor in [HOST, SECOND] {
            let mut node = fixture_node(&f.tx, actor);
            node.inventory
                .features
                .insert(VOLUME_SNAPSHOT_FEATURE.into());
            put_node(&mut f.tx, node);
        }
        let (volume, work) = f.in_use();
        f.begin(volume, growth::ATTACH);
        f.complete(volume, VolumeEvent::Attached);
        (f, volume, work)
    }

    pub(super) fn snapshot_object(&self, number: u128) -> Object {
        volume_snapshot_object(self.project, id(number))
    }

    pub(super) fn take(&mut self, number: u128, volume: Object) -> (Object, Applied) {
        let object = self.snapshot_object(number);
        let volume_id = volume.id;
        let create = Mutation::CreateVolumeSnapshot { object, volume_id };
        let result = self.send(self.owner, None, create);
        (object, result)
    }

    pub(super) fn snapshot(&self, object: Object) -> VolumeSnapshot {
        let kind = QueryKind::Get(Subject::Object(object));
        match read_as(&self.tx, self.owner, kind).unwrap() {
            View::Resource(Resource::VolumeSnapshot(value)) => *value,
            other => panic!("no snapshot: {other:?}"),
        }
    }

    pub(super) fn tell(
        &mut self,
        object: Object,
        node: NodeActor,
        report: VolumeSnapshotReport,
    ) -> Applied {
        let report = Mutation::ReportVolumeSnapshot { object, report };
        self.send(Actor::Node(node), None, report)
    }

    pub(super) fn drop_snapshot(&mut self, object: Object) -> Applied {
        let version = self.snapshot(object).version;
        let delete = Mutation::DeleteVolumeSnapshot { object };
        self.send(self.owner, Some(version), delete)
    }

    pub(super) fn job(&self, node: NodeActor) -> Option<VolumeSnapshotJob> {
        let kind = QueryKind::VolumeSnapshotWork { after: None };
        match read_as(&self.tx, Actor::Node(node), kind).unwrap() {
            View::VolumeSnapshotWork { job, .. } => job,
            other => panic!("no work view: {other:?}"),
        }
    }

    fn ask(&self, volume: Object) -> VolumeSnapshotPreview {
        let kind = QueryKind::VolumeSnapshotPreview { object: volume };
        match read_as(&self.tx, self.owner, kind).unwrap() {
            View::VolumeSnapshotPreview(preview) => preview,
            other => panic!("no preview: {other:?}"),
        }
    }

    pub(super) fn restore(
        &mut self,
        number: u128,
        snapshot: Object,
        size_bytes: u64,
    ) -> (Object, Applied) {
        let object = volume_object(self.project, id(number));
        let create = Mutation::CreateVolume {
            object,
            spec: VolumeSpec {
                name: format!("restored-{number}"),
                size_bytes,
                placement: VolumePlacement::Scheduled,
            },
            manager: PermanentManager::Direct,
            snapshot_id: Some(snapshot.id),
        };
        let result = self.send(self.owner, None, create);
        (object, result)
    }

    pub(super) fn charged(&self, snapshot: Object) -> Option<u64> {
        let engine_id = volume_snapshot_engine_id(snapshot);
        self.ledger(HOST).volume_copies.get(&engine_id).copied()
    }

    pub(super) fn used(&self) -> u64 {
        let scope = EphemeralScope::Project {
            project: self.project,
        };
        storage::project_volume_usage(&OwnerView::reader(&self.tx), scope).unwrap()
    }
}

pub(super) fn refused(code: ErrorCode) -> Applied {
    Applied::Rejected(code)
}

pub(super) fn done() -> VolumeSnapshotReport {
    VolumeSnapshotReport::Created { result: NONE }
}

#[test]
fn a_snapshot_is_charged_in_full_until_its_size_is_known() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let before = f.used();
    let (snapshot, taken) = f.take(500, volume);
    assert!(matches!(taken, Applied::Resource(_)), "{taken:?}");
    let value = f.snapshot(snapshot);
    assert_eq!(value.state, VolumeSnapshotState::Creating);
    assert_eq!(value.volume.name, f.volume(volume).spec.name);
    assert_eq!((value.node_id, value.size_bytes), (HOST.node_id, 4096));
    assert_eq!(f.charged(snapshot), Some(4096));
    assert_eq!(f.used(), before + 4096);

    // Only the node that holds the volume sees the work, and only it answers.
    let job = f.job(HOST).unwrap();
    let copy_id = f.copy(volume).id;
    assert_eq!(job.object, snapshot);
    assert_eq!(job.task, VolumeSnapshotTask::Create { volume, copy_id });
    assert_eq!(f.job(SECOND), None);
    assert_eq!(
        f.tell(snapshot, SECOND, done()),
        refused(ErrorCode::VolumeReportAuthority)
    );

    assert_eq!(f.tell(snapshot, HOST, done()), Applied::Empty);
    let ready = f.snapshot(snapshot);
    assert_eq!(ready.state, VolumeSnapshotState::Ready);
    assert_eq!(ready.result, Some(NONE));
    assert_eq!(f.charged(snapshot), Some(1024));
    assert_eq!(f.used(), before + 1024);
    assert_eq!(f.job(HOST), None);
    // The node may send the same answer twice.
    assert_eq!(f.tell(snapshot, HOST, done()), Applied::Empty);
    assert_eq!(f.snapshot(snapshot), ready);

    // The room comes back when the node has removed the data.
    assert!(matches!(f.drop_snapshot(snapshot), Applied::Resource(_)));
    assert_eq!(f.charged(snapshot), Some(1024));
    assert_eq!(f.job(HOST).unwrap().task, VolumeSnapshotTask::Remove);
    let removed = VolumeSnapshotReport::Removed;
    assert_eq!(f.tell(snapshot, HOST, removed), Applied::Empty);
    assert_eq!((f.charged(snapshot), f.used()), (None, before));
    assert_eq!(f.job(HOST), None);
}

#[test]
fn a_service_goes_on_with_a_volume_that_is_copied() {
    let (mut f, volume, work) = Volumes::with_snapshots();
    let (first, _) = f.take(500, volume);
    let busy = ErrorCode::VolumeSnapshotInProgress;
    assert_eq!(f.take(501, volume).1, refused(busy));
    assert_eq!(f.delete(volume), refused(busy));
    // A volume that has to grow would keep its service from starting.
    assert_eq!(f.grow(volume, 8192), refused(busy));
    f.stop(work);
    f.begin(volume, VolumeOperation::Detach);
    let proof_id = f.copy(volume).dispatch.unwrap().proof_id;
    let detached = VolumeEvent::Detached { proof_id };
    assert!(matches!(f.complete(volume, detached), Applied::Resource(_)));

    // A failure says why, costs nothing and leaves the volume free.
    let failure = VolumeSnapshotFailure::PauseTooLong;
    f.tell(first, HOST, VolumeSnapshotReport::Failed { failure });
    let failed = f.snapshot(first);
    assert_eq!(failed.state, VolumeSnapshotState::Failed);
    assert_eq!(failed.failure, Some(failure));
    assert_eq!(f.charged(first), None);
    assert_eq!(f.drop_snapshot(first), Applied::Empty);

    // A finished snapshot does not hold its volume, and outlives it.
    let (second, taken) = f.take(501, volume);
    assert!(matches!(taken, Applied::Resource(_)), "{taken:?}");
    f.tell(second, HOST, done());
    assert!(matches!(f.grow(volume, 8192), Applied::Resource(_)));
    assert_eq!(f.snapshot(second).size_bytes, 4096);
}

#[test]
fn a_restored_volume_is_filled_before_anything_uses_it() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let (snapshot, _) = f.take(500, volume);
    let not_ready = refused(ErrorCode::VolumeSnapshotNotReady);
    assert_eq!(f.restore(301, snapshot, 4096).1, not_ready);
    f.tell(snapshot, HOST, done());
    let invalid = refused(ErrorCode::InvalidRequest);
    assert_eq!(f.restore(301, snapshot, 8192).1, invalid);
    let (restored, created) = f.restore(301, snapshot, 4096);
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    assert_eq!(f.volume(restored).restored_from, Some(snapshot.id));

    // It only fits on the node that has the snapshot. An enrolled node only
    // makes volumes that name it.
    let placement = VolumePlacement::Local {
        node_id: HOST.node_id,
    };
    assert_eq!(f.volume(restored).spec.placement, placement);
    let refusal = refused(ErrorCode::VolumeNotReady);
    assert_eq!(f.allocate(restored, id(401), SECOND), refusal);
    let kind = QueryKind::PlanVolume { object: restored };
    let View::VolumeAllocation(Some(plan)) = read_as(&f.tx, Actor::Node(CONTROL), kind).unwrap()
    else {
        panic!("no plan")
    };
    assert_eq!(plan.node, HOST);
    f.allocate(restored, id(401), HOST);
    assert_eq!(
        f.volume(restored).conditions,
        [VolumeCondition::RestorePending]
    );
    let in_use = refused(ErrorCode::VolumeSnapshotInUse);
    assert_eq!(f.drop_snapshot(snapshot), in_use);

    let engine_id = volume_snapshot_engine_id(snapshot);
    let Applied::VolumeDispatch(dispatch) = f.begin(restored, VolumeOperation::Provision) else {
        panic!("no dispatch")
    };
    assert_eq!(dispatch.restore, Some(engine_id));
    // An engine that has the volume does not say what is in it.
    f.complete(
        restored,
        VolumeEvent::Refused {
            reason: VolumeRefusal::OwnershipMismatch,
        },
    );
    f.begin(restored, VolumeOperation::Observe);
    f.complete(
        restored,
        VolumeEvent::Observed {
            state: VolumeEngineState::Ready,
            size_bytes: Some(4096),
        },
    );
    assert_eq!(f.volume(restored).observed.unwrap().size_bytes, None);
    assert_eq!(f.drop_snapshot(snapshot), in_use);
    let Applied::VolumeDispatch(dispatch) = f.begin(restored, VolumeOperation::Provision) else {
        panic!("the restore is not repeated")
    };
    assert_eq!(dispatch.restore, Some(engine_id));
    f.complete(restored, VolumeEvent::Provisioned { size_bytes: 4096 });
    assert!(f.volume(restored).conditions.is_empty());
    assert!(matches!(f.drop_snapshot(snapshot), Applied::Resource(_)));
}

#[test]
fn a_volume_that_is_not_filled_yet_cannot_grow_or_be_used() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let (snapshot, _) = f.take(500, volume);
    f.tell(snapshot, HOST, done());
    let restored = f.restore(301, snapshot, 4096).0;
    let not_ready = refused(ErrorCode::VolumeNotReady);
    // The snapshot would no longer fit, and the volume would stay empty.
    let larger = |f: &mut Volumes| f.edit(restored, None, Some(8192), PermanentManager::Direct);
    assert_eq!(larger(&mut f), not_ready);

    // Software without snapshots makes an empty volume and calls it done.
    let known = |f: &mut Volumes, known: bool| {
        let mut host = fixture_node(&f.tx, HOST);
        let feature = VOLUME_SNAPSHOT_FEATURE.to_owned();
        match known {
            true => host.inventory.features.insert(feature),
            false => host.inventory.features.remove(&feature),
        };
        put_node(&mut f.tx, host);
    };
    known(&mut f, false);
    assert_eq!(f.allocate(restored, id(401), HOST), not_ready);
    known(&mut f, true);
    f.allocate(restored, id(401), HOST);
    assert_eq!(larger(&mut f), not_ready);
    // What the node looks at, one volume after the other.
    let seen = |f: &Volumes| {
        let (mut seen, mut after) = (Vec::new(), None);
        loop {
            let kind = QueryKind::VolumeScan { after };
            let found = read_as(&f.tx, Actor::Node(HOST), kind).unwrap();
            let View::VolumeScan { object, next_after } = found else {
                panic!("no scan: {found:?}");
            };
            seen.extend(object);
            after = next_after;
            if after.is_none() {
                return seen;
            }
        }
    };
    for asked in [false, true] {
        assert_eq!(seen(&f).len(), 2);
        // It asks for the same work again, after it went back to older software.
        known(&mut f, false);
        assert_eq!(f.begin(restored, VolumeOperation::Provision), not_ready);
        assert_eq!(seen(&f), [volume], "already asked: {asked}");
        known(&mut f, true);
        f.begin(restored, VolumeOperation::Provision);
    }
    f.complete(restored, VolumeEvent::Provisioned { size_bytes: 4096 });
    assert!(matches!(larger(&mut f), Applied::Resource(_)));
    assert_eq!(f.volume(restored).spec.size_bytes, 8192);

    // Older software can still finish one that nobody wants any more.
    let unwanted = f.restore(302, snapshot, 4096).0;
    f.allocate(unwanted, id(402), HOST);
    f.begin(unwanted, VolumeOperation::Provision);
    known(&mut f, false);
    assert!(!seen(&f).contains(&unwanted));
    f.delete(unwanted);
    assert!(seen(&f).contains(&unwanted));
}

#[test]
fn a_service_waits_until_its_volume_is_filled() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let (snapshot, _) = f.take(500, volume);
    f.tell(snapshot, HOST, done());
    let restored = f.restore(301, snapshot, 4096).0;
    f.allocate(restored, id(401), HOST);
    let mut host = fixture_node(&f.tx, HOST);
    host.cluster.budgets.permanent.disk_bytes = 8192;
    put_node(&mut f.tx, host);
    let workload = f.workload(restored, 1);
    let expected_revision = f.ledger(HOST).revision;
    let assign = Mutation::AssignPermanent {
        object: workload,
        replica: 0,
        generation: 1,
        node: HOST,
        expected_revision,
    };
    let early = f.send(Actor::Node(HOST), None, assign);
    assert!(matches!(early, Applied::Rejected(_)), "{early:?}");
    // Nor can anything attach it, whatever a node asks for.
    let not_ready = refused(ErrorCode::VolumeNotReady);
    assert_eq!(f.begin(restored, growth::ATTACH), not_ready);

    f.begin(restored, VolumeOperation::Provision);
    f.complete(restored, VolumeEvent::Provisioned { size_bytes: 4096 });
    let work = f.grant(workload, 0);
    let attach = Mutation::GrantVolumeAttachments { work };
    let ready = f.send(Actor::Node(HOST), None, attach);
    assert_eq!(ready, Applied::Empty);
}

#[test]
fn a_project_can_go_once_its_snapshots_are_gone() {
    let (mut f, volume, work) = Volumes::with_snapshots();
    let (ready, _) = f.take(500, volume);
    f.tell(ready, HOST, done());
    let (failed, _) = f.take(501, volume);
    let failure = VolumeSnapshotFailure::NodeFailed;
    f.tell(failed, HOST, VolumeSnapshotReport::Failed { failure });

    // The service and the volume go first.
    let object = work.object;
    let service = QueryKind::Get(Subject::Object(object));
    let View::Resource(service) = read_as(&f.tx, f.owner, service).unwrap() else {
        panic!("no service")
    };
    let delete = Mutation::DeletePermanent { object };
    f.send(f.owner, Some(service.version()), delete);
    f.stop(work);
    f.begin(volume, VolumeOperation::Detach);
    let proof_id = f.copy(volume).dispatch.unwrap().proof_id;
    f.complete(volume, VolumeEvent::Detached { proof_id });
    let gone = PermanentObservation {
        sequence: 2,
        exits: 0,
        restarts: 0,
        uncertain_if_live: false,
        state: PermanentObservationState::Absent,
    };
    for update in [
        PermanentRunUpdate::Track { retiring: true },
        PermanentRunUpdate::Observe(gone),
        PermanentRunUpdate::Cleaned,
    ] {
        let update = Mutation::UpdatePermanentRun { work, update };
        let updated = f.send(Actor::Node(HOST), None, update);
        assert!(!matches!(updated, Applied::Rejected(_)), "{updated:?}");
    }
    let unassign = Mutation::Unassign {
        node: HOST,
        expected_revision: f.ledger(HOST).revision,
        workload_id: permanent_assignment(object, 0),
    };
    let unassigned = f.send(Actor::Node(CONTROL), None, unassign);
    assert!(
        !matches!(unassigned, Applied::Rejected(_)),
        "{unassigned:?}"
    );
    let confirm = Mutation::ConfirmPermanentRemoval { object };
    let confirmed = f.send(Actor::Node(CONTROL), None, confirm);
    assert_eq!(confirmed, Applied::Empty);
    f.delete(volume);
    f.begin(volume, VolumeOperation::Delete);
    f.complete(volume, VolumeEvent::Deleted);

    let remove = |f: &mut Volumes| {
        let object = project_object(f.project);
        f.send(f.owner, Some(1), Mutation::Delete { object })
    };
    let in_use = refused(ErrorCode::ParentNotEmpty);
    assert_eq!(remove(&mut f), in_use);
    f.drop_snapshot(ready);
    f.tell(ready, HOST, VolumeSnapshotReport::Removed);
    // A failed one takes no room, and still belongs to the project.
    assert_eq!(f.used(), 0);
    assert_eq!(remove(&mut f), in_use);
    assert_eq!(f.drop_snapshot(failed), Applied::Empty);
    assert_eq!(remove(&mut f), Applied::Empty);
}

#[test]
fn a_volume_that_is_never_filled_lets_its_snapshot_go() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let (snapshot, _) = f.take(500, volume);
    f.tell(snapshot, HOST, done());
    let restores = MAX_SNAPSHOT_RESTORES as u128;
    for number in 0..restores {
        let created = f.restore(310 + number, snapshot, 4096).1;
        assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    }
    let in_use = refused(ErrorCode::VolumeSnapshotInUse);
    assert_eq!(f.restore(330, snapshot, 4096).1, in_use);
    for number in 0..restores {
        assert_eq!(f.drop_snapshot(snapshot), in_use);
        let restored = volume_object(f.project, id(310 + number));
        assert_eq!(f.delete(restored), Applied::Empty);
    }
    assert!(matches!(f.drop_snapshot(snapshot), Applied::Resource(_)));
}

#[test]
fn a_preview_says_what_a_snapshot_takes_or_why_there_is_none() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let empty = f.create(301, 4096).0;
    let blocked = Some(VolumeSnapshotBlock::VolumeNotReady);
    assert_eq!(f.ask(empty).block, blocked);
    f.allocate(empty, id(401), HOST);
    f.begin(empty, VolumeOperation::Provision);
    f.complete(empty, VolumeEvent::Provisioned { size_bytes: 4096 });
    let unused = Some(VolumeSnapshotBlock::VolumeUnused);
    assert_eq!(f.ask(empty).block, unused);
    let refusal = refused(ErrorCode::VolumeNotReady);
    assert_eq!(f.take(500, empty).1, refusal);

    let free = f.ask(volume);
    assert_eq!((free.block, free.needed_bytes), (None, 4096));
    assert_eq!((free.pause_seconds, free.measured), (Some(1), false));
    assert_eq!(free.reserved_bytes, 4096);
    let mut host = fixture_node(&f.tx, HOST);
    let budgets = host.cluster.budgets;
    host.cluster.budgets.volume_bytes = 8192;
    put_node(&mut f.tx, host);
    assert_eq!(f.ask(volume).block, Some(VolumeSnapshotBlock::NodeFull));
    assert!(matches!(f.take(500, volume).1, Applied::Rejected(_)));
    let mut host = fixture_node(&f.tx, HOST);
    host.cluster.budgets = budgets;
    host.inventory.features.remove(VOLUME_SNAPSHOT_FEATURE);
    put_node(&mut f.tx, host);
    let outdated = Some(VolumeSnapshotBlock::NodeOutdated);
    assert_eq!(f.ask(volume).block, outdated);
    let refusal = refused(ErrorCode::VolumeSnapshotUnsupported);
    assert_eq!(f.take(500, volume).1, refusal);
}

#[test]
fn a_node_that_follows_the_writes_promises_a_short_pause() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let used_bytes = 10 << 30;
    let mut value = f.volume(volume);
    value.usage = Some(VolumeUsage {
        total_bytes: used_bytes,
        used_bytes,
        available_bytes: 0,
    });
    let row = Record::Resource(Resource::Volume(Box::new(value)));
    f.tx.put(RecordKey::Subject(Subject::Object(volume)), row)
        .unwrap();
    let follow = |f: &mut Volumes, follows: bool| {
        let mut host = fixture_node(&f.tx, HOST);
        let feature = VOLUME_SNAPSHOT_FOLLOW_FEATURE.to_owned();
        match follows {
            true => host.inventory.features.insert(feature),
            false => host.inventory.features.remove(&feature),
        };
        put_node(&mut f.tx, host);
        let asked = f.ask(volume);
        (asked.pause_seconds, asked.measured)
    };
    assert_eq!(follow(&mut f, false), (Some(179), false));
    assert_eq!(follow(&mut f, true), (Some(2), false));

    // Once it is measured, only reading everything takes longer for more data.
    let snapshot = f.take(500, volume).0;
    assert_eq!(f.tell(snapshot, HOST, done()), Applied::Empty);
    let mut value = f.snapshot(snapshot);
    // Control counts no more than the volume, which is small in this fixture.
    value.result.as_mut().unwrap().stored_bytes = 64 << 20;
    let live = Collection::LiveVolumeSnapshots { project: f.project };
    let key = RecordKey::Subject(Subject::Object(obj(live, snapshot.id)));
    let row = Record::Resource(Resource::VolumeSnapshot(Box::new(value)));
    f.tx.put(key, row).unwrap();
    assert_eq!(follow(&mut f, true), (Some(1), true));
    assert_eq!(follow(&mut f, false), (Some(7), true));
}

#[test]
fn a_preview_says_that_the_project_has_no_room() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    for number in 310..313 {
        f.create(number, MAX_VOLUME_BYTES);
    }
    let left = PROJECT_VOLUME_BYTES - f.used();
    f.create(313, left);
    assert_eq!(f.used(), PROJECT_VOLUME_BYTES);
    assert_eq!(f.ask(volume).block, Some(VolumeSnapshotBlock::OverQuota));
    let refusal = refused(ErrorCode::VolumeQuota);
    assert_eq!(f.take(500, volume).1, refusal);
}

#[test]
fn a_copy_of_the_state_holds_only_whole_snapshot_rows() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let (snapshot, _) = f.take(500, volume);
    let value = f.snapshot(snapshot);
    let row = |project, number, value: &VolumeSnapshot| {
        let live = Collection::LiveVolumeSnapshots { project };
        let key = RecordKey::Subject(Subject::Object(obj(live, number)));
        let row = Record::Resource(Resource::VolumeSnapshot(Box::new(value.clone())));
        check_snapshot_row(&key, &row, id(90)).is_ok()
    };
    assert!(row(f.project, value.id, &value));
    assert!(!row(f.project, id(501), &value));
    let other = ProjectScope {
        project_id: id(132),
        ..f.project
    };
    assert!(!row(other, value.id, &value));
    let key = RecordKey::Subject(Subject::Object(obj(
        Collection::LiveVolumeSnapshots { project: f.project },
        value.id,
    )));
    assert!(check_snapshot_row(&key, &Record::Tombstone, id(90)).is_err());
}

#[test]
fn a_lost_node_takes_its_snapshots_with_it() {
    let (mut f, volume, _) = Volumes::with_snapshots();
    let before = f.used();
    let (ready, _) = f.take(500, volume);
    f.tell(ready, HOST, done());
    let restored = f.restore(301, ready, 4096).0;
    let (unfinished, _) = f.take(501, volume);
    let version = fixture_node(&f.tx, HOST).version;
    let remove = Mutation::RemoveNode {
        node: HOST,
        force: true,
    };
    assert_eq!(f.send(f.operator, Some(version), remove), Applied::Empty);
    for snapshot in [ready, unfinished] {
        let lost = f.snapshot(snapshot);
        assert_eq!(lost.state, VolumeSnapshotState::Failed);
        assert_eq!(lost.failure, Some(VolumeSnapshotFailure::NodeLost));
        assert_eq!(f.drop_snapshot(snapshot), Applied::Empty);
        assert_eq!(f.charged(snapshot), None);
    }
    // Nothing can fill the restored volume now, and it can still be deleted.
    let kind = QueryKind::PlanVolume { object: restored };
    let plan = read_as(&f.tx, Actor::Node(CONTROL), kind).unwrap();
    assert_eq!(plan, View::VolumeAllocation(None));
    assert_eq!(f.delete(restored), Applied::Empty);
    assert_eq!(f.used(), before);
}
