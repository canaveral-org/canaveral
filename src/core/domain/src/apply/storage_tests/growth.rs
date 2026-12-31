//! Names, managers, reported usage and growing a volume in use.

use super::*;

pub(super) const ATTACH: VolumeOperation = VolumeOperation::Attach {
    exposure: VolumeExposure::Path,
};

impl Volumes {
    pub(super) fn create_named(
        &mut self,
        number: u128,
        name: &str,
        manager: PermanentManager,
    ) -> Applied {
        self.send(
            self.owner,
            None,
            Mutation::CreateVolume {
                snapshot_id: None,
                object: volume_object(self.project, id(number)),
                spec: VolumeSpec {
                    name: name.into(),
                    size_bytes: 4096,
                    placement: VolumePlacement::Scheduled,
                },
                manager,
            },
        )
    }

    pub(super) fn edit(
        &mut self,
        object: Object,
        name: Option<&str>,
        size_bytes: Option<u64>,
        manager: PermanentManager,
    ) -> Applied {
        self.send(
            self.owner,
            Some(self.volume(object).version),
            Mutation::EditVolume {
                object,
                name: name.map(Into::into),
                size_bytes,
                manager,
            },
        )
    }

    pub(super) fn grow(&mut self, object: Object, size_bytes: u64) -> Applied {
        self.edit(object, None, Some(size_bytes), PermanentManager::Direct)
    }

    pub(super) fn delete(&mut self, object: Object) -> Applied {
        let version = self.volume(object).version;
        self.send(self.owner, Some(version), Mutation::DeleteVolume { object })
    }

    /// A provisioned volume with a service that is using it.
    pub(super) fn in_use(&mut self) -> (Object, PermanentWork) {
        let (volume, _) = self.create(300, 4096);
        self.allocate(volume, id(400), HOST);
        self.begin(volume, VolumeOperation::Provision);
        self.complete(volume, VolumeEvent::Provisioned { size_bytes: 4096 });
        let mut host = fixture_node(&self.tx, HOST);
        host.cluster.budgets.permanent.disk_bytes = 4096;
        put_node(&mut self.tx, host);
        let workload = self.workload(volume, 1);
        let work = self.grant(workload, 0);
        let grant = Mutation::GrantVolumeAttachments { work };
        assert_eq!(self.send(Actor::Node(HOST), None, grant), Applied::Empty);
        (volume, work)
    }

    pub(super) fn access(&self, work: PermanentWork) -> VolumeAccess {
        let View::PermanentExecution(view) = read_as(
            &self.tx,
            Actor::Node(HOST),
            QueryKind::PermanentExecution {
                object: work.object,
                replica: work.replica,
            },
        )
        .unwrap() else {
            panic!("no execution")
        };
        view.volumes.access
    }

    pub(super) fn stop(&mut self, work: PermanentWork) {
        let report = ReplicaReport {
            permit_id: work.permit.id,
            replica: work.replica,
            generation: work.generation(),
            sequence: 1,
            exits: 0,
            restarts: 0,
            state: ReplicaState::Stopped,
            stop_evidence: Some(StopEvidence::AbsenceConfirmed),
        };
        let object = work.object;
        assert!(matches!(
            self.send(
                Actor::Node(HOST),
                None,
                Mutation::ReportPermanent { object, report }
            ),
            Applied::Recorded { .. }
        ));
    }

    pub(super) fn report_usage(&mut self, object: Object, epoch: Version, free: u64) -> Applied {
        let copy_id = self.copy(object).id;
        self.send(
            Actor::Node(HOST),
            None,
            Mutation::ReportVolumeUsage {
                object,
                copy_id,
                epoch,
                usage: VolumeUsage {
                    total_bytes: 4000,
                    used_bytes: 4000 - free,
                    available_bytes: free,
                },
            },
        )
    }
}

#[test]
fn a_volume_name_is_unique_until_its_volume_is_gone() {
    let mut f = Volumes::new();
    let taken = Applied::Rejected(ErrorCode::VolumeNameTaken);
    let direct = PermanentManager::Direct;
    let first = volume_object(f.project, id(300));
    let second = volume_object(f.project, id(301));
    assert!(matches!(
        f.create_named(300, "orders", direct),
        Applied::Resource(_)
    ));
    assert_eq!(f.create_named(301, "orders", direct), taken);
    for invalid in ["Orders", "-orders", "orders-", &"o".repeat(64)] {
        assert_eq!(
            f.create_named(301, invalid, direct),
            Applied::Rejected(ErrorCode::InvalidRequest)
        );
    }
    f.create_named(301, "invoices", direct);
    assert_eq!(f.edit(second, Some("orders"), None, direct), taken);

    // A rename frees the old name and leaves the data alone.
    let before = f.volume(first);
    f.edit(first, Some("archive"), None, direct);
    let after = f.volume(first);
    assert_eq!(after.spec.name, "archive");
    assert_eq!(after.generation, before.generation);
    assert!(matches!(
        f.edit(second, Some("orders"), None, direct),
        Applied::Resource(_)
    ));

    // A volume that waits for its host to delete it still has its name.
    f.allocate(first, id(400), HOST);
    f.begin(first, VolumeOperation::Provision);
    f.complete(first, VolumeEvent::Provisioned { size_bytes: 4096 });
    f.delete(first);
    assert_eq!(f.create_named(302, "archive", direct), taken);
    f.begin(first, VolumeOperation::Delete);
    assert_eq!(f.complete(first, VolumeEvent::Deleted), Applied::Empty);
    assert!(matches!(
        f.create_named(302, "archive", direct),
        Applied::Resource(_)
    ));
}

#[test]
fn a_volume_from_before_names_gets_one_from_its_id() {
    let mut f = Volumes::new();
    let object = volume_object(f.project, id(300));
    // The entry an earlier version logged.
    let entry: Mutation = serde_json::from_value(serde_json::json!({
        "kind": "create_volume",
        "object": object,
        "spec": {"sizeBytes": 4096, "placement": {"kind": "scheduled"}},
    }))
    .unwrap();
    assert!(matches!(f.send(f.owner, None, entry), Applied::Resource(_)));
    let volume = f.volume(object);
    let name = default_volume_name(object.id);
    assert_eq!(volume.spec.name, name);
    assert_eq!(volume.managed_by, PermanentManager::Direct);
    // It wrote no name row then, so a replay must not write one either.
    let row = RecordKey::VolumeName(f.project, name.clone());
    assert_eq!(f.tx.get(&row).unwrap(), None);

    // The row an earlier version stored reads the same.
    let mut stored = serde_json::to_value(&volume).unwrap();
    stored["spec"].as_object_mut().unwrap().remove("name");
    for field in ["managedBy", "drift", "usage"] {
        stored.as_object_mut().unwrap().remove(field).unwrap();
    }
    assert_eq!(serde_json::from_value::<Volume>(stored).unwrap(), volume);

    // Nobody else can take its name, and it can be renamed and back.
    let direct = PermanentManager::Direct;
    assert_eq!(
        f.create_named(301, &name, direct),
        Applied::Rejected(ErrorCode::VolumeNameTaken)
    );
    f.edit(object, Some("orders"), None, direct);
    assert_eq!(
        f.create_named(301, &name, direct),
        Applied::Rejected(ErrorCode::VolumeNameTaken)
    );
    f.edit(object, Some(&name), None, direct);
    assert_eq!(f.volume(object).spec.name, name);
}

#[test]
fn a_managed_volume_records_drift_and_is_not_deleted() {
    let mut f = Volumes::new();
    let stack = PermanentManager::Stack { id: id(91) };
    let object = volume_object(f.project, id(300));
    let refused = Applied::Rejected(ErrorCode::PermanentManagementConflict);
    assert_eq!(
        f.create_named(300, "orders", PermanentManager::Gitops { id: id(91) }),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    f.create_named(300, "orders", stack);
    assert_eq!(f.volume(object).managed_by, stack);
    assert_eq!(f.delete(object), refused);

    // No change is no drift.
    f.edit(object, Some("orders"), None, PermanentManager::Direct);
    assert_eq!(f.volume(object).drift, None);
    f.grow(object, 8192);
    let drifted = f.volume(object);
    assert_eq!(drifted.managed_by, stack);
    assert_eq!(drifted.drift, Some(PermanentManager::Direct));
    assert!(
        drifted
            .conditions
            .contains(&VolumeCondition::ManagementDrift)
    );
    assert_eq!(f.edit(object, None, Some(12288), stack), refused);
    assert_eq!(f.delete(object), refused);

    let direct = Mutation::ManageVolume {
        object,
        manager: PermanentManager::Direct,
    };
    f.send(f.owner, Some(drifted.version), direct);
    let settled = f.volume(object);
    assert_eq!(settled.managed_by, PermanentManager::Direct);
    assert_eq!(settled.drift, None);
    assert_eq!(f.delete(object), Applied::Empty);
}

#[test]
fn a_volume_grows_under_the_service_that_uses_it() {
    let mut f = Volumes::new();
    let (volume, work) = f.in_use();
    let busy = Applied::Rejected(ErrorCode::VolumeWriterBusy);
    // While the service starts with the volume, its size is settled.
    assert_eq!(f.grow(volume, 8192), busy);
    f.begin(volume, ATTACH);
    assert_eq!(f.grow(volume, 8192), busy);
    f.complete(volume, VolumeEvent::Attached);
    assert_eq!(f.access(work), VolumeAccess::Ready);

    assert_eq!(
        f.grow(volume, 0),
        Applied::Rejected(ErrorCode::VolumeSizeInvalid)
    );
    assert!(matches!(f.grow(volume, 8192), Applied::Resource(_)));
    assert_eq!(
        f.grow(volume, 4096),
        Applied::Rejected(ErrorCode::VolumeShrink)
    );
    let pending = f.volume(volume);
    assert_eq!(pending.spec.size_bytes, 8192);
    assert_eq!(pending.observed.unwrap().size_bytes, Some(4096));
    assert_eq!(pending.conditions, [VolumeCondition::GrowthPending]);
    // The space is charged first. The service keeps running meanwhile.
    assert_eq!(f.ledger(HOST).volume_copies.get(&id(400)), Some(&8192));
    assert_eq!(f.access(work), VolumeAccess::Ready);

    let Applied::VolumeDispatch(grow) = f.begin(volume, VolumeOperation::Grow) else {
        panic!("no grow dispatch")
    };
    assert_eq!(grow.consumer, Some(work));
    assert_eq!(grow.size_bytes, Some(8192));
    assert_eq!(f.grow(volume, 12288), busy);
    assert_eq!(
        f.complete(volume, VolumeEvent::Grown { size_bytes: 12288 }),
        Applied::Rejected(ErrorCode::VolumeReportStale)
    );
    f.complete(volume, VolumeEvent::Grown { size_bytes: 8192 });
    let grown = f.volume(volume);
    assert_eq!(grown.observed.unwrap().size_bytes, Some(8192));
    assert!(grown.observed.unwrap().attached);
    assert!(grown.conditions.is_empty());
    assert_eq!(f.access(work), VolumeAccess::Ready);
}

#[test]
fn the_grow_entry_of_an_earlier_version_still_refuses_a_volume_in_use() {
    let mut f = Volumes::new();
    let (volume, _) = f.in_use();
    f.begin(volume, ATTACH);
    f.complete(volume, VolumeEvent::Attached);
    let version = f.volume(volume).version;
    let grow = Mutation::GrowVolume {
        object: volume,
        size_bytes: 8192,
    };
    assert_eq!(
        f.send(f.owner, Some(version), grow),
        Applied::Rejected(ErrorCode::VolumeWriterBusy)
    );
}

#[test]
fn a_stopped_service_lets_go_before_its_volume_grows() {
    let mut f = Volumes::new();
    let (volume, work) = f.in_use();
    f.begin(volume, ATTACH);
    f.complete(volume, VolumeEvent::Attached);
    f.grow(volume, 8192);
    f.begin(volume, VolumeOperation::Grow);
    let late = f.report(volume, VolumeEvent::Grown { size_bytes: 8192 });
    // A running service never loses its volume to this.
    assert_eq!(
        f.begin(volume, VolumeOperation::Detach),
        Applied::Rejected(ErrorCode::VolumeNotReady)
    );

    f.stop(work);
    let Applied::VolumeDispatch(detach) = f.begin(volume, VolumeOperation::Detach) else {
        panic!("a pending growth held the detach")
    };
    let late = Mutation::ReportVolume {
        object: volume,
        report: late,
    };
    assert_eq!(
        f.send(Actor::Node(HOST), None, late),
        Applied::Rejected(ErrorCode::VolumeReportStale)
    );
    let proof_id = detach.proof_id;
    f.complete(volume, VolumeEvent::Detached { proof_id });
    assert!(f.copy(volume).attachment.is_none());
    assert_eq!(
        f.volume(volume).conditions,
        [VolumeCondition::GrowthPending]
    );
    // The size is applied before the next start, under a new operation.
    let Applied::VolumeDispatch(grow) = f.begin(volume, VolumeOperation::Grow) else {
        panic!("no grow dispatch")
    };
    assert_eq!(grow.consumer, None);
    f.complete(volume, VolumeEvent::Grown { size_bytes: 8192 });
    assert!(f.volume(volume).conditions.is_empty());
}

#[test]
fn only_the_current_writer_reports_how_full_a_volume_is() {
    let mut f = Volumes::new();
    let (volume, _) = f.in_use();
    let stale = Applied::Rejected(ErrorCode::VolumeReportStale);
    let epoch = f.copy(volume).epoch;
    assert_eq!(f.report_usage(volume, epoch, 1000), stale);
    f.begin(volume, ATTACH);
    f.complete(volume, VolumeEvent::Attached);
    assert_eq!(f.report_usage(volume, epoch - 1, 1000), stale);
    assert_eq!(f.report_usage(volume, epoch, 400), Applied::Empty);
    let roomy = f.volume(volume);
    assert_eq!(roomy.usage.unwrap().available_bytes, 400);
    assert!(roomy.conditions.is_empty());
    // The same report again changes nothing, so it wakes no watcher.
    f.report_usage(volume, epoch, 400);
    assert_eq!(f.volume(volume).version, roomy.version);
    f.report_usage(volume, epoch, 399);
    assert_eq!(f.volume(volume).conditions, [VolumeCondition::NearlyFull]);
}

#[test]
fn a_volume_says_that_its_node_is_full_until_there_is_room() {
    let stale = Applied::Rejected(ErrorCode::VolumeReportStale);
    let full = |f: &Volumes, volume| {
        let conditions = f.volume(volume).conditions;
        conditions.contains(&VolumeCondition::NodeFull)
    };
    let mut f = Volumes::new();
    let (volume, _) = f.create(300, 4096);
    f.allocate(volume, id(400), HOST);
    f.begin(volume, VolumeOperation::Provision);
    f.complete(volume, VolumeEvent::NoRoom);
    assert!(full(&f, volume));
    let waits = f.volume(volume);
    let pending = f.copy(volume).dispatch;
    assert!(pending.is_some());
    // To say it again changes nothing, so it wakes no watcher.
    assert_eq!(f.complete(volume, VolumeEvent::NoRoom), Applied::Empty);
    assert_eq!(f.volume(volume).version, waits.version);
    assert_eq!(f.copy(volume).dispatch, pending);
    f.complete(volume, VolumeEvent::Provisioned { size_bytes: 4096 });
    assert!(f.volume(volume).conditions.is_empty());
    // The rows of other volumes stay as an earlier version wrote them.
    let row = serde_json::to_value(f.copy(volume)).unwrap();
    assert_eq!(row.get("noRoom"), None);

    // The same for more space under a running service, which keeps running.
    let mut f = Volumes::new();
    let (volume, work) = f.in_use();
    f.begin(volume, ATTACH);
    assert_eq!(f.complete(volume, VolumeEvent::NoRoom), stale);
    f.complete(volume, VolumeEvent::Attached);
    f.grow(volume, 8192);
    f.begin(volume, VolumeOperation::Grow);
    f.complete(volume, VolumeEvent::NoRoom);
    assert_eq!(
        f.volume(volume).conditions,
        [VolumeCondition::NodeFull, VolumeCondition::GrowthPending]
    );
    assert_eq!(f.access(work), VolumeAccess::Ready);
    f.complete(volume, VolumeEvent::Grown { size_bytes: 8192 });
    assert!(f.volume(volume).conditions.is_empty());

    // A delete does not wait for room.
    let mut f = Volumes::new();
    let (volume, _) = f.create(300, 4096);
    f.allocate(volume, id(400), HOST);
    f.begin(volume, VolumeOperation::Provision);
    f.complete(volume, VolumeEvent::NoRoom);
    f.delete(volume);
    f.begin(volume, VolumeOperation::Delete);
    assert_eq!(f.complete(volume, VolumeEvent::NoRoom), stale);
    assert_eq!(f.complete(volume, VolumeEvent::Deleted), Applied::Empty);
}

#[test]
fn growth_without_room_does_not_keep_a_service_from_starting() {
    let mut f = Volumes::new();
    let (volume, work) = f.in_use();
    f.begin(volume, ATTACH);
    f.complete(volume, VolumeEvent::Attached);
    f.grow(volume, 8192);
    f.begin(volume, VolumeOperation::Grow);
    f.complete(volume, VolumeEvent::NoRoom);
    f.stop(work);
    let Applied::VolumeDispatch(detach) = f.begin(volume, VolumeOperation::Detach) else {
        panic!("a growth without room held the detach")
    };
    let proof_id = detach.proof_id;
    f.complete(volume, VolumeEvent::Detached { proof_id });
    let waits = [VolumeCondition::NodeFull, VolumeCondition::GrowthPending];
    assert_eq!(f.volume(volume).conditions, waits);

    // Its node tries again without a writer. The next copy of the service does
    // not wait for that either, and a late answer changes nothing.
    f.begin(volume, VolumeOperation::Grow);
    assert_eq!(f.complete(volume, VolumeEvent::NoRoom), Applied::Empty);
    let late = Mutation::ReportVolume {
        object: volume,
        report: f.report(volume, VolumeEvent::Grown { size_bytes: 8192 }),
    };
    let mut host = fixture_node(&f.tx, HOST);
    host.cluster.budgets.permanent.disk_bytes = 8192;
    put_node(&mut f.tx, host);
    let workload = f.workload(volume, 1);
    let next = f.grant(workload, 0);
    let grant = Mutation::GrantVolumeAttachments { work: next };
    assert_eq!(f.send(Actor::Node(HOST), None, grant), Applied::Empty);
    assert_eq!(
        f.send(Actor::Node(HOST), None, late),
        Applied::Rejected(ErrorCode::VolumeReportStale)
    );
    assert!(matches!(
        f.begin(volume, ATTACH),
        Applied::VolumeDispatch(_)
    ));
    assert_eq!(f.access(next), VolumeAccess::RequiresAttachment);
    f.complete(volume, VolumeEvent::Attached);
    assert_eq!(f.access(next), VolumeAccess::Ready);
    assert_eq!(f.volume(volume).conditions, waits);

    // Once there is room, it grows under that service.
    f.begin(volume, VolumeOperation::Grow);
    f.complete(volume, VolumeEvent::Grown { size_bytes: 8192 });
    assert!(f.volume(volume).conditions.is_empty());
}
