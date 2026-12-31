use super::*;

fn volume_page(after: Option<Uuid>, enrolment_key: &str, time: PlacementTime) -> QueryKind {
    QueryKind::RemoteVolumeWork {
        after,
        enrolment_key: enrolment_key.into(),
        controller: CONTROL,
        time,
    }
}

impl ServiceWithVolume {
    pub(super) fn volume_work(&self) -> Option<RemoteVolumeWork> {
        let View::RemoteVolumeWork { step, .. } = read_as(
            &self.tx,
            Actor::Node(SECOND),
            volume_page(None, HOST_KEY, SAMPLE),
        )
        .unwrap() else {
            panic!("missing service volume page")
        };
        step.map(|step| *step)
    }

    pub(super) fn on_host(&mut self, seq: u64, mutation: Mutation) -> Applied {
        run(
            &mut self.tx,
            command(Actor::Node(SECOND), seq, None, mutation),
        )
    }

    pub(super) fn copy(&self) -> VolumeCopy {
        let View::VolumeCopy {
            copy: Some(copy), ..
        } = read_as(
            &self.tx,
            Actor::Node(SECOND),
            QueryKind::VolumeCopy {
                object: self.volume,
            },
        )
        .unwrap()
        else {
            panic!("missing service volume")
        };
        *copy
    }

    pub(super) fn begin(&mut self, seq: u64, operation: VolumeOperation) -> Applied {
        let copy = self.copy();
        self.on_host(
            seq,
            Mutation::BeginVolumeOperation {
                object: self.volume,
                copy_id: copy.id,
                generation: self.volume_row().generation,
                epoch: copy.epoch,
                operation,
            },
        )
    }

    pub(super) fn volume_row(&self) -> Volume {
        match self
            .tx
            .get(&RecordKey::Subject(Subject::Object(self.volume)))
        {
            Ok(Some(Record::Resource(Resource::Volume(volume)))) => *volume,
            other => panic!("missing volume: {other:?}"),
        }
    }

    pub(super) fn report_volume(&mut self, seq: u64, event: VolumeEvent) -> Applied {
        let copy = self.copy();
        let pending = copy.dispatch.unwrap();
        self.on_host(
            seq,
            Mutation::ReportVolume {
                object: self.volume,
                report: VolumeReport {
                    operation_id: pending.operation_id,
                    copy_id: copy.id,
                    generation: pending.generation,
                    epoch: pending.epoch,
                    sequence: copy.observed_sequence + 1,
                    consumer: pending.consumer,
                    event,
                },
            },
        )
    }

    pub(super) fn offer(&mut self) -> PermanentWork {
        let object = self.service;
        resource_reply(remote(
            &mut self.tx,
            CONTROL,
            RemotePlacement::ResolveImages {
                failure: None,
                object,
                generation: 1,
                images: Some(images()),
            },
        ));
        assert_eq!(place_replica(&mut self.tx, object, 0), SECOND);
        PermanentWork {
            object,
            replica: 0,
            permit: permanent::report_permit(&self.tx, object, 0)
                .unwrap()
                .unwrap(),
        }
    }

    pub(super) fn attach(&mut self) -> PermanentWork {
        let work = self.offer();
        self.attach_to(work);
        work
    }

    /// The host attaches the volume for its offered `work`.
    pub(super) fn attach_to(&mut self, work: PermanentWork) {
        assert_eq!(
            self.on_host(7, Mutation::GrantVolumeAttachments { work }),
            Applied::Empty
        );
        let attach = self.begin(
            8,
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
        );
        assert!(matches!(attach, Applied::VolumeDispatch(_)), "{attach:?}");
        // A host that loses its runtime now still answers this.
        let features = fixture_node(&self.tx, SECOND).inventory.features;
        for lost in [crate::VM_RUNTIME_ABSENT, crate::CONTAINER_RUNTIME_BROKEN] {
            report_features(&mut self.tx, SECOND, &[lost]);
            assert!(matches!(
                self.volume_work(),
                Some(RemoteVolumeWork::Prepare { .. })
            ));
        }
        let features: Vec<_> = features.iter().map(String::as_str).collect();
        report_features(&mut self.tx, SECOND, &features);
        assert!(matches!(
            self.report_volume(9, VolumeEvent::Attached),
            Applied::Resource(Resource::Volume(_))
        ));
        attest(&mut self.tx, SECOND);
        assert_eq!(dispatch(&self.tx, SECOND, None).0.unwrap().work, work);
        assert_eq!(
            self.begin(10, VolumeOperation::Detach),
            Applied::Rejected(ErrorCode::VolumeNotReady)
        );
    }

    pub(super) fn delete_service(&mut self) {
        let version = permanent::row(&self.tx, self.service).ok().unwrap().version;
        resource_reply(run(
            &mut self.tx,
            command(
                self.owner,
                11,
                Some(version),
                Mutation::DeletePermanent {
                    object: self.service,
                },
            ),
        ));
    }

    pub(super) fn cleanup(&mut self) -> Applied {
        let offer = RemotePlacement::Offer {
            object: self.service,
            replica: 0,
            generation: 1,
            node: SECOND,
        };
        remote(&mut self.tx, CONTROL, offer)
    }

    fn finish(&mut self, work: PermanentWork) {
        assert!(self.volume_work().is_none());
        assert_eq!(self.cleanup(), Applied::Empty);
        // A lost reply can prompt another cleanup before detach starts.
        assert_eq!(self.cleanup(), Applied::Empty);
        let View::PermanentExecution(view) = read_as(
            &self.tx,
            Actor::Node(SECOND),
            QueryKind::PermanentExecution {
                object: self.service,
                replica: 0,
            },
        )
        .unwrap() else {
            panic!("no execution")
        };
        assert_eq!(view.permit, Some(work.permit));
        assert!(!view.runnable);
        assert_eq!(view.granted_volumes, [self.volume]);
        assert!(view.runs.iter().any(|run| run.work == work && run.retiring));
        assert!(matches!(
            crate::container::plan_visit(&view, None, 0),
            crate::container::VisitAction::CleanupOffer { permit, .. } if permit == work.permit
        ));
        assert_eq!(self.copy().attachment.unwrap().work, work);
        assert!(dispatch(&self.tx, SECOND, None).0.is_none());
        self.detach(work);
        attest(&mut self.tx, SECOND);
        assert!(self.volume_work().is_none());
        assert!(!matches!(self.cleanup(), Applied::Rejected(_)));
        assert!(
            permanent::report_permit(&self.tx, self.service, 0)
                .unwrap()
                .is_none()
        );
    }

    /// The host detaches the volume of its ended `work` and proves it.
    pub(super) fn detach(&mut self, work: PermanentWork) {
        attest(&mut self.tx, SECOND);
        assert!(
            matches!(self.volume_work(), Some(RemoteVolumeWork::Release {
            work: owner, copies,
        }) if owner == work && copies.len() == 1 && copies[0].object == self.volume)
        );
        let result = self.begin(15, VolumeOperation::Detach);
        let Applied::VolumeDispatch(detach) = result else {
            panic!("detach blocked: {result:?}")
        };
        assert_eq!(detach.consumer, Some(work));
        let proof = detach.proof_id.unwrap();
        assert_eq!(
            self.report_volume(16, VolumeEvent::Detached { proof_id: None }),
            Applied::Rejected(ErrorCode::VolumeReportStale)
        );
        assert_eq!(self.cleanup(), Applied::Empty);
        assert_eq!(self.copy().attachment.unwrap().work, work);
        assert_eq!(
            permanent::report_permit(&self.tx, self.service, 0).unwrap(),
            Some(work.permit)
        );
        assert!(matches!(
            self.report_volume(
                17,
                VolumeEvent::Detached {
                    proof_id: Some(proof)
                }
            ),
            Applied::Resource(Resource::Volume(_))
        ));
        assert!(self.copy().attachment.is_none());
    }
}

fn assert_volume_wait(f: &ServiceWithVolume, message: Option<&str>) {
    assert_volume_wait_at(
        f,
        RemotePlacementStep::Placed {
            node_id: SECOND.node_id,
        },
        message,
    );
}

fn assert_volume_wait_at(f: &ServiceWithVolume, step: RemotePlacementStep, message: Option<&str>) {
    let stored = permanent::row(&f.tx, f.service).ok().unwrap();
    for query in [
        QueryKind::Get(Subject::Object(f.service)),
        QueryKind::ServiceOutput(f.service),
    ] {
        let View::Resource(Resource::Permanent(value)) = read_as(&f.tx, f.owner, query).unwrap()
        else {
            panic!("expected service status")
        };
        assert_eq!(value.version, stored.version);
        assert_eq!(value.replica_steps[0].remote_placement, step);
        let waits: Vec<_> = value
            .conditions
            .iter()
            .filter(|c| c.kind == PermanentConditionType::VolumeNotReady)
            .map(|c| (c.reason.as_str(), c.message.as_deref()))
            .collect();
        assert_eq!(
            waits,
            message.map(|m| ("volume_not_ready", Some(m))).as_slice()
        );
    }
    assert_eq!(permanent::row(&f.tx, f.service).ok().unwrap(), stored);
}

fn check_volume_contact(f: &mut ServiceWithVolume) {
    let before = f.copy();
    assert_volume_wait(f, None);
    let later = maintenance::clock(&f.tx).unwrap().at + 5;
    maintenance::advance(&mut f.tx, later).unwrap();
    assert_volume_wait(
        f,
        Some("Replica 0 is waiting for contact with the node that holds its volume."),
    );
    assert!(f.volume_work().is_none());
    attest(&mut f.tx, SECOND);
    assert_volume_wait(f, None);
    assert_eq!(f.copy(), before);
}

#[test]
fn reserved_volume_explains_lost_contact_before_the_offer() {
    let mut f = service_with_volume();
    resource_reply(remote(
        &mut f.tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            failure: None,
            object: f.service,
            generation: 1,
            images: Some(images()),
        },
    ));
    assert_eq!(reserve_replica(&mut f.tx, f.service, 0), SECOND);
    assert!(
        permanent::report_permit(&f.tx, f.service, 0)
            .unwrap()
            .is_none()
    );
    check_volume_contact(&mut f);
}

#[test]
fn offered_volume_explains_lost_contact_before_the_grant() {
    let mut f = service_with_volume();
    let work = f.offer();
    assert!(!storage::has_grants(&f.tx, work.permit).unwrap());
    check_volume_contact(&mut f);
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    // A replacement with the same node ID is not the reserved host.
    let mut replacement = fixture_node(&f.tx, SECOND);
    replacement.cluster.incarnation += 1;
    put_node(&mut f.tx, replacement);
    assert_volume_wait(&f, None);
}

fn report_volume_progress(
    f: &mut ServiceWithVolume,
    work: PermanentWork,
    sequence: Version,
    result: RemoteResult,
) {
    let applied = remote(
        &mut f.tx,
        CONTROL,
        RemotePlacement::Report {
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
            enrolment_key: HOST_KEY.into(),
        },
    );
    assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
}

#[test]
fn running_volume_explains_lost_contact_without_withdrawing_the_writer() {
    let mut f = service_with_volume();
    let work = f.attach();
    report_volume_progress(&mut f, work, 1, RemoteResult::Accepted);
    report_volume_progress(&mut f, work, 2, RemoteResult::Started);
    check_volume_contact(&mut f);
    assert_eq!(f.copy().attachment.unwrap().work, work);
}

#[test]
fn a_host_that_became_a_control_node_explains_lost_contact() {
    let mut f = service_with_volume();
    f.attach();
    let mut host = fixture_node(&f.tx, SECOND);
    host.cluster.roles.control = true;
    put_node(&mut f.tx, host.clone());
    let later = maintenance::clock(&f.tx).unwrap().at + 5;
    maintenance::advance(&mut f.tx, later).unwrap();
    // A control node that serves its own volumes explains them itself.
    assert_volume_wait(&f, None);
    host.inventory
        .features
        .insert(EXECUTOR_VOLUMES_FEATURE.into());
    put_node(&mut f.tx, host);
    assert_volume_wait(
        &f,
        Some("Replica 0 is waiting for contact with the node that holds its volume."),
    );
}

#[test]
fn edited_service_explains_lost_contact_until_the_old_writer_can_retire() {
    for (running, keep_volume) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut f = service_with_volume();
        let work = if running {
            let work = f.attach();
            report_volume_progress(&mut f, work, 1, RemoteResult::Accepted);
            report_volume_progress(&mut f, work, 2, RemoteResult::Started);
            work
        } else {
            f.offer()
        };
        let before = f.copy();
        let later = maintenance::clock(&f.tx).unwrap().at + 5;
        maintenance::advance(&mut f.tx, later).unwrap();
        let lost = Some("Replica 0 is waiting for contact with the node that holds its volume.");
        assert_volume_wait(&f, lost);

        let mut value = permanent::row(&f.tx, f.service).ok().unwrap();
        let PermanentConfig::Service(service) = &mut value.spec.workload else {
            unreachable!()
        };
        service.containers[0].args = Some(vec!["revised".into()]);
        if !keep_volume {
            service.containers[0].volumes.clear();
        }
        let edited = resource_reply(run(
            &mut f.tx,
            command(
                f.owner,
                11,
                Some(value.version),
                Mutation::EditPermanent {
                    object: f.service,
                    manager: PermanentManager::Direct,
                    patch: serde_json::to_value(value.spec).unwrap(),
                },
            ),
        ));
        assert!(edited.generation > work.generation());
        // Even removing the mount cannot release an older writer. An empty
        // offer without a remaining volume has no storage reason to wait.
        let expected = if running || keep_volume { lost } else { None };
        assert_volume_wait_at(&f, RemotePlacementStep::Pending, expected);
        assert!(f.volume_work().is_none());
        assert_eq!(f.copy(), before);

        attest(&mut f.tx, SECOND);
        assert_volume_wait_at(&f, RemotePlacementStep::Pending, None);
        assert_eq!(f.copy(), before);
        assert_eq!(
            permanent::report_permit(&f.tx, f.service, 0).unwrap(),
            Some(work.permit)
        );
    }
}

#[test]
fn stopped_volume_explains_lost_contact_while_detach_is_pending() {
    let mut f = service_with_volume();
    let work = f.attach();
    report_volume_progress(&mut f, work, 1, RemoteResult::Accepted);
    report_volume_progress(
        &mut f,
        work,
        2,
        RemoteResult::Refused {
            reason: RemoteRefusal::NoExecutor,
        },
    );
    assert_eq!(f.cleanup(), Applied::Empty);
    assert!(storage::consumer_stopped(&f.tx, work).unwrap());
    check_volume_contact(&mut f);
    assert!(
        matches!(f.volume_work(), Some(RemoteVolumeWork::Release { work: held, .. }) if held == work)
    );
}

#[test]
fn placed_service_explains_its_volume_wait_until_attachment_is_confirmed() {
    let mut f = service_with_volume();
    let work = f.offer();
    assert_eq!(
        f.on_host(7, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    let waiting = Some("Replica 0 is waiting for its assigned node to confirm volume attachment.");
    assert_volume_wait(&f, waiting);
    let enrolled = fixture_node(&f.tx, SECOND);
    let mut local = enrolled.clone();
    local.cluster.roles.control = true;
    put_node(&mut f.tx, local);
    assert_volume_wait(&f, None);
    put_node(&mut f.tx, enrolled);
    assert!(matches!(
        f.begin(
            8,
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
        ),
        Applied::VolumeDispatch(_)
    ));
    let pending = f.copy();
    assert!(matches!(
        f.on_host(
            9,
            Mutation::RefreshPermanentVolumes {
                object: work.object,
                replica: work.replica,
            }
        ),
        Applied::Resource(Resource::Permanent(_))
    ));
    assert_volume_wait(&f, waiting);
    let later = maintenance::clock(&f.tx).unwrap().at + 5;
    maintenance::advance(&mut f.tx, later).unwrap();
    assert_volume_wait(
        &f,
        Some("Replica 0 is waiting for contact with the node that holds its volume."),
    );
    assert!(f.volume_work().is_none());
    attest(&mut f.tx, SECOND);
    assert_volume_wait(&f, waiting);
    assert_eq!(f.copy(), pending);
    assert!(matches!(
        f.report_volume(10, VolumeEvent::Attached),
        Applied::Resource(Resource::Volume(_))
    ));
    assert_volume_wait(&f, None);
    assert_eq!(dispatch(&f.tx, SECOND, None).0.unwrap().work, work);
    let accepted = RemotePlacement::Report {
        progress: RemoteProgress {
            work,
            sequence: 1,
            result: RemoteResult::Accepted,
        },
        enrolment_key: HOST_KEY.into(),
    };
    assert_eq!(remote(&mut f.tx, CONTROL, accepted), Applied::Empty);
    assert_volume_wait(&f, None);
}

/// A host with other replicas gets the volume work in its first request, in
/// whatever order the runs are stored.
#[test]
fn replicas_without_volume_work_need_no_request_of_their_own() {
    let mut f = service_with_volume();
    let mut first = fixture_node(&f.tx, HOST);
    first.cluster.budgets.permanent = Resources::default();
    put_node(&mut f.tx, first);
    let other = f.other_service;
    resource_reply(remote(
        &mut f.tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            failure: None,
            object: other,
            generation: 1,
            images: Some(images()),
        },
    ));
    assert_eq!(place_replica(&mut f.tx, other, 0), SECOND);
    let page = |tx: &MemoryTransaction, after| {
        let View::RemoteVolumeWork { step, next_after } = read_as(
            tx,
            Actor::Node(SECOND),
            volume_page(after, HOST_KEY, SAMPLE),
        )
        .unwrap() else {
            panic!("missing service volume page")
        };
        (step.map(|step| *step), next_after)
    };
    assert_eq!(page(&f.tx, None), (None, None), "one read covers the list");
    let work = f.offer();
    let (step, cursor) = page(&f.tx, None);
    assert_eq!(step, Some(RemoteVolumeWork::Grant { work }));
    assert!(cursor.is_some());
    assert_eq!(page(&f.tx, cursor), (None, None));
}

#[test]
fn service_volume_pages_require_the_enrolled_owner_and_fresh_admission() {
    let mut f = service_with_volume();
    let work = f.offer();
    let host = Actor::Node(SECOND);
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    assert!(f.copy().attachment.is_none());
    assert!(dispatch(&f.tx, SECOND, None).0.is_none());
    assert_eq!(
        read_as(&f.tx, host, volume_page(None, "wrong", SAMPLE)),
        Err(ErrorCode::PermanentReportAuthority)
    );
    assert_eq!(
        read_as(&f.tx, f.owner, volume_page(None, HOST_KEY, SAMPLE)),
        Err(ErrorCode::Unauthenticated)
    );
    let end = Ok(View::RemoteVolumeWork {
        step: None,
        next_after: None,
    });
    assert_eq!(
        read_as(
            &f.tx,
            Actor::Node(HOST),
            volume_page(None, HOST_KEY, SAMPLE)
        ),
        end
    );
    let expired = PlacementTime {
        elapsed_nanos: SAMPLE.elapsed_nanos + 5_000_000_000,
        ..SAMPLE
    };
    // Expired admission gives no step for the run, which is the last one.
    assert_eq!(
        read_as(&f.tx, host, volume_page(None, HOST_KEY, expired)),
        end
    );
    assert!(matches!(
        read_as(&f.tx, host, volume_page(None, HOST_KEY, SAMPLE)),
        Ok(View::RemoteVolumeWork {
            step: Some(_),
            next_after: Some(_)
        })
    ));
    let mut node = fixture_node(&f.tx, SECOND);
    node.cluster.placement.fenced = true;
    put_node(&mut f.tx, node);
    assert_eq!(
        read_as(&f.tx, host, volume_page(None, HOST_KEY, SAMPLE)),
        Err(ErrorCode::PermanentReportAuthority)
    );
}

#[test]
fn id_only_service_skips_new_grants_but_can_release_an_existing_one() {
    let mut f = service_with_destinations(&[None]);
    let work = f.offer();
    assert!(f.volume_work().is_none());
    assert_eq!(
        f.on_host(7, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    assert!(f.volume_work().is_none());
    let version = permanent::row(&f.tx, f.service).ok().unwrap().version;
    resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            8,
            Some(version),
            Mutation::DeletePermanent { object: f.service },
        ),
    ));
    assert!(f.volume_work().is_none());
    assert_eq!(f.cleanup(), Applied::Empty);
    attest(&mut f.tx, SECOND);
    assert!(matches!(f.volume_work(), Some(RemoteVolumeWork::Release {
        work: owner, copies,
    }) if owner == work && copies.len() == 1 && copies[0].object == f.volume));
}

#[test]
fn a_volume_grows_only_once_the_whole_set_of_its_service_is_attached() {
    let mut f = service_with_destinations(&[Some("/data"), Some("/cache")]);
    let work = f.offer();
    let grant = Mutation::GrantVolumeAttachments { work };
    assert_eq!(f.on_host(11, grant), Applied::Empty);
    let attach = VolumeOperation::Attach {
        exposure: VolumeExposure::Path,
    };
    let Some(RemoteVolumeWork::Prepare { copies, .. }) = f.volume_work() else {
        panic!("no preparation after grant");
    };
    let [first, second] = copies[..] else {
        panic!("expected both volumes")
    };
    f.apply_volume_step(12, first, attach);
    let mut host = fixture_node(&f.tx, SECOND);
    host.cluster.budgets.volume_bytes *= 2;
    put_node(&mut f.tx, host);
    let kind = QueryKind::VolumeCopy {
        object: first.object,
    };
    let Ok(View::VolumeCopy { volume, .. }) = read_as(&f.tx, Actor::Node(SECOND), kind) else {
        panic!("missing volume")
    };
    let grow = Mutation::EditVolume {
        object: first.object,
        name: None,
        size_bytes: Some(2 * volume.spec.size_bytes),
        manager: PermanentManager::Direct,
    };
    let grown = run(&mut f.tx, command(f.owner, 14, Some(volume.version), grow));
    assert!(matches!(grown, Applied::Resource(_)), "{grown:?}");

    assert!(matches!(
        f.volume_work(),
        Some(RemoteVolumeWork::Prepare { copies, .. }) if copies.len() == 2
    ));
    f.apply_volume_step(15, second, attach);
    assert!(matches!(
        f.volume_work(),
        Some(RemoteVolumeWork::Grow { work: owner, .. }) if owner == work
    ));
}

#[test]
fn volume_work_prepares_the_whole_set_and_releases_only_remaining_grants_after_edit() {
    let mut f = service_with_destinations(&[Some("/data"), Some("/cache")]);
    let work = f.offer();
    assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
    assert_eq!(
        f.on_host(11, Mutation::GrantVolumeAttachments { work }),
        Applied::Empty
    );
    let Some(RemoteVolumeWork::Prepare {
        work: owner,
        copies,
    }) = f.volume_work()
    else {
        panic!("no preparation after grant");
    };
    assert_eq!(owner, work);
    assert_eq!(copies.len(), 2);
    let attach = VolumeOperation::Attach {
        exposure: VolumeExposure::Path,
    };
    for (i, &copy) in copies.iter().enumerate() {
        assert!(dispatch(&f.tx, SECOND, None).0.is_none());
        assert_eq!(
            f.volume_work(),
            Some(RemoteVolumeWork::Prepare {
                work,
                copies: copies.clone()
            })
        );
        f.apply_volume_step(12 + 2 * i as u64, copy, attach);
    }
    assert!(f.volume_work().is_none());
    assert_eq!(dispatch(&f.tx, SECOND, None).0.unwrap().work, work);

    // Remove both attachments before the offer is accepted. The old
    // permit's cleanup still needs both, regardless of the new spec.
    let mut value = permanent::row(&f.tx, f.service).ok().unwrap();
    let PermanentConfig::Service(service) = &mut value.spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.clear();
    let edited = resource_reply(run(
        &mut f.tx,
        command(
            f.owner,
            16,
            Some(value.version),
            Mutation::EditPermanent {
                object: f.service,
                manager: PermanentManager::Direct,
                patch: serde_json::to_value(value.spec).unwrap(),
            },
        ),
    ));
    assert!(edited.generation > work.generation());
    attest(&mut f.tx, SECOND);
    assert!(f.volume_work().is_none());
    assert_eq!(f.cleanup(), Applied::Empty);
    for (i, &copy) in copies.iter().enumerate() {
        let expected = RemoteVolumeWork::Release {
            work,
            copies: copies[i..].to_vec(),
        };
        assert_eq!(f.volume_work(), Some(expected));
        f.apply_volume_step(17 + 2 * i as u64, copy, VolumeOperation::Detach);
    }
    assert!(f.volume_work().is_none());
    assert!(!matches!(f.cleanup(), Applied::Rejected(_)));
    assert!(
        permanent::report_permit(&f.tx, f.service, 0)
            .unwrap()
            .is_none()
    );
}

impl ServiceWithVolume {
    fn apply_volume_step(&mut self, seq: u64, copy: ServiceVolumeCopy, operation: VolumeOperation) {
        let result = self.on_host(
            seq,
            Mutation::BeginVolumeOperation {
                object: copy.object,
                copy_id: copy.copy_id,
                generation: copy.generation,
                epoch: copy.epoch,
                operation,
            },
        );
        let Applied::VolumeDispatch(pending) = result else {
            panic!("{result:?}")
        };
        let (sequence, event) = match operation {
            VolumeOperation::Attach { .. } => (2, VolumeEvent::Attached),
            VolumeOperation::Detach => (
                3,
                VolumeEvent::Detached {
                    proof_id: pending.proof_id,
                },
            ),
            _ => unreachable!(),
        };
        let result = self.on_host(
            seq + 1,
            Mutation::ReportVolume {
                object: copy.object,
                report: VolumeReport {
                    operation_id: pending.operation_id,
                    copy_id: copy.copy_id,
                    generation: pending.generation,
                    epoch: pending.epoch,
                    sequence,
                    consumer: pending.consumer,
                    event,
                },
            },
        );
        assert!(
            matches!(result, Applied::Resource(Resource::Volume(_))),
            "{result:?}"
        );
        attest(&mut self.tx, SECOND);
    }
}

#[test]
fn refused_launch_keeps_the_permit_until_its_volume_detaches() {
    for (uncertain, reason) in [
        (false, RemoteRefusal::NoExecutor),
        (false, RemoteRefusal::ExecutorRefused),
        (true, RemoteRefusal::ExecutorRefused),
    ] {
        let mut f = service_with_volume();
        let work = f.attach();
        let report = |sequence, result| RemotePlacement::Report {
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
            enrolment_key: HOST_KEY.into(),
        };
        assert_eq!(
            remote(&mut f.tx, CONTROL, report(1, RemoteResult::Accepted)),
            Applied::Empty
        );
        assert_eq!(
            f.begin(11, VolumeOperation::Detach),
            Applied::Rejected(ErrorCode::VolumeNotReady)
        );
        if uncertain {
            assert!(!matches!(
                remote(&mut f.tx, CONTROL, report(2, RemoteResult::Unknown)),
                Applied::Rejected(_)
            ));
            assert_eq!(f.cleanup(), Applied::Empty);
            assert!(f.volume_work().is_none());
            assert_eq!(
                f.begin(12, VolumeOperation::Detach),
                Applied::Rejected(ErrorCode::VolumeNotReady)
            );
        }
        resource_reply(remote(
            &mut f.tx,
            CONTROL,
            report(
                if uncertain { 3 } else { 2 },
                RemoteResult::Refused { reason },
            ),
        ));
        f.finish(work);
    }
}

#[test]
fn withdrawn_offer_keeps_the_permit_until_its_volume_detaches() {
    let mut f = service_with_volume();
    let work = f.attach();
    f.delete_service();
    f.finish(work);
}

#[test]
fn a_host_that_takes_no_new_volumes_still_detaches_and_deletes_its_own() {
    for close in [
        (|n| n.cluster.budgets.volume_bytes = 0) as fn(&mut Node),
        |n| n.cluster.budgets.volume_bytes = 1,
        |n| n.cluster.placement.draining = true,
    ] {
        let mut f = service_with_volume();
        let work = f.attach();
        let mut host = fixture_node(&f.tx, SECOND);
        close(&mut host);
        put_node(&mut f.tx, host);
        f.delete_service();
        f.finish(work);
        let object = f.service;
        for _ in 0..2 {
            let release = RemotePlacement::Release { object, replica: 0 };
            let released = remote(&mut f.tx, CONTROL, release);
            assert!(!matches!(released, Applied::Rejected(_)), "{released:?}");
        }
        let object = f.volume;
        let query = QueryKind::VolumeCopy { object };
        let Ok(View::VolumeCopy { volume, .. }) = read_as(&f.tx, Actor::Node(SECOND), query) else {
            panic!("missing service volume")
        };
        let delete = Mutation::DeleteVolume { object };
        let deleting = run(
            &mut f.tx,
            command(f.owner, 18, Some(volume.version), delete),
        );
        assert!(
            matches!(&deleting, Applied::Resource(Resource::Volume(v)) if v.state == VolumeState::Deleting),
            "{deleting:?}"
        );
        let delete = f.begin(19, VolumeOperation::Delete);
        assert!(matches!(delete, Applied::VolumeDispatch(_)), "{delete:?}");
        assert_eq!(f.report_volume(20, VolumeEvent::Deleted), Applied::Empty);
        let ledger = mutation::cluster_view::ledger(&OwnerView::reader(&f.tx), SECOND.node_id);
        assert!(!ledger.unwrap().has_volume_copies());
    }
}
