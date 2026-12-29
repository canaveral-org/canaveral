//! A control node restored from a backup starts past the one it replaces.

use super::*;
use crate::container::{plan_visit, VisitAction, VisitPlacement};
use crate::persistence::supersede_predecessor;

pub(super) const MARGIN: u64 = 1 << 40;

pub(super) fn restore(tx: &mut MemoryTransaction) -> crate::persistence::Superseded {
    let keys = tx.rows().keys().cloned().collect();
    supersede_predecessor(tx, keys, MARGIN).unwrap()
}

/// The numbers a worker compares with what it saw before.
fn counters(tx: &MemoryTransaction) -> Vec<(String, u64)> {
    tx.rows()
        .iter()
        .filter_map(|(key, record)| match (key, record) {
            (
                RecordKey::PermanentPermitSequence
                | RecordKey::IngressSequence
                | RecordKey::ProjectNetworkSequence
                | RecordKey::IngressProjectionRevision(_)
                | RecordKey::VolumeFloorRevision(_)
                | RecordKey::VolumeOperationSequence(_),
                Record::ExecutionRevision(value),
            )
            | (RecordKey::EphemeralGeneration(_), Record::EphemeralGeneration(value)) => {
                Some((format!("{key:?}"), *value))
            }
            _ => None,
        })
        .collect()
}

/// Drive the slot as the controller does until it hands out a new permit or
/// has nothing left to do.
pub(super) fn offer_again(tx: &mut MemoryTransaction, object: Object) -> Option<ReportPermit> {
    for _ in 0..8 {
        let query = QueryKind::PermanentExecution { object, replica: 0 };
        let view = match read_as(tx, Actor::Node(CONTROL), query) {
            Ok(View::PermanentExecution(view)) => view,
            // Its deletion is complete.
            Err(ErrorCode::NotFound) => return None,
            other => panic!("no execution view: {other:?}"),
        };
        let mut action = plan_visit(&view, None, 0);
        if action == VisitAction::ReadPlacement {
            let View::ServicePlacement {
                decision,
                images_pinned,
                registry_allowed,
            } = placement(tx, object, 0)
            else {
                panic!("no placement view")
            };
            let placement = VisitPlacement {
                images_pinned,
                registry_allowed,
                decision,
            };
            action = plan_visit(&view, Some(&placement), 0);
        }
        let generation = view.resource.generation;
        let action = match action {
            VisitAction::CleanupOffer { permit, .. } => RemotePlacement::Offer {
                object,
                replica: 0,
                generation: permit.generation,
                node: permit.node,
            },
            VisitAction::Release { .. } => RemotePlacement::Release { object, replica: 0 },
            VisitAction::Replace => RemotePlacement::Replace { object, replica: 0 },
            VisitAction::ResolveImages { .. } => RemotePlacement::ResolveImages {
                object,
                generation,
                images: Some(images()),
                failure: None,
            },
            VisitAction::Reserve {
                node,
                ledger_revision,
            } => RemotePlacement::Reserve {
                object,
                replica: 0,
                generation,
                node,
                ledger_revision,
            },
            VisitAction::StartOffer { node } => RemotePlacement::Offer {
                object,
                replica: 0,
                generation,
                node,
            },
            VisitAction::Done => return None,
            VisitAction::AwaitReport => {
                panic!("the controller waits for an execution that no host knows")
            }
            VisitAction::ReadPlacement => panic!("the planner asks twice"),
        };
        match remote(tx, CONTROL, action.clone()) {
            Applied::PermanentPermit(permit) => return Some(permit),
            Applied::Rejected(code) => panic!("{action:?}: {code:?}"),
            _ => {}
        }
        // The host confirms the network that a release emptied.
        let project = object.collection.project().unwrap();
        let emptied = committed_project_network(tx, project)
            .unwrap()
            .and_then(|network| network.slices().find(|slice| slice.empty));
        if let Some(slice) = emptied {
            confirm_network_cleanup(tx, object, slice.node);
        }
    }
    panic!("the controller never settles")
}

/// What the backup knew about the service's execution.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Known {
    Reserved,
    Offered,
    Attached,
    Running,
}

#[test]
fn a_restored_service_runs_again_as_a_writer_nobody_has_seen() {
    for known in [
        Known::Reserved,
        Known::Offered,
        Known::Attached,
        Known::Running,
    ] {
        let mut f = service_with_volume();
        let old = match known {
            Known::Reserved => {
                resource_reply(remote(
                    &mut f.tx,
                    CONTROL,
                    RemotePlacement::ResolveImages {
                        object: f.service,
                        generation: 1,
                        images: Some(images()),
                        failure: None,
                    },
                ));
                reserve_replica(&mut f.tx, f.service, 0);
                None
            }
            Known::Offered => Some(f.offer()),
            Known::Attached | Known::Running => Some(f.attach()),
        };
        if known == Known::Running {
            for (sequence, result) in [(1, RemoteResult::Accepted), (2, RemoteResult::Started)] {
                report(&mut f, old.unwrap(), sequence, result);
            }
            // It passed its health checks when the backup was made.
            let mut value = permanent::row(&f.tx, f.service).ok().unwrap();
            for report in &mut value.observed {
                report.state = ReplicaState::Ready;
            }
            assert!(!value.observed.is_empty());
            f.tx.put(
                RecordKey::Subject(Subject::Object(f.service)),
                Record::Resource(Resource::Permanent(Box::new(value))),
            )
            .unwrap();
        }
        let copy = f.copy();
        let before = counters(&f.tx);
        let superseded = restore(&mut f.tx);
        assert_eq!(superseded.volumes, 1, "{known:?}");
        assert_eq!(superseded.executions, u64::from(old.is_some()), "{known:?}");

        // Every number a worker compares moved on.
        let after: std::collections::BTreeMap<_, _> = counters(&f.tx).into_iter().collect();
        assert!(!before.is_empty());
        for (key, value) in before {
            assert!(after[&key] >= value + MARGIN, "{known:?} {key}");
        }
        let released = f.copy();
        assert_eq!((released.attachment, released.dispatch), (None, None));
        assert!(released.epoch >= copy.epoch + MARGIN);
        assert_eq!(released.id, copy.id);

        // A host that ran a later edit of the service refuses this one unless
        // its generation is higher still. It keeps the images it had.
        let service = permanent::row(&f.tx, f.service).ok().unwrap();
        assert_eq!(service.generation, 1 + MARGIN, "{known:?}");
        // Its host has not said how it is since.
        assert!(
            (service.observed.iter()).all(|report| report.state != ReplicaState::Ready),
            "{known:?}"
        );

        // The usual path runs the service again on the host of its volume.
        attest(&mut f.tx, HOST);
        attest(&mut f.tx, SECOND);
        assert!(dispatch(&f.tx, SECOND, None).0.is_none(), "{known:?}");
        let permit = offer_again(&mut f.tx, f.service)
            .unwrap_or_else(|| panic!("{known:?}: the service is not offered again"));
        assert!(permit.id > MARGIN, "{known:?} {permit:?}");
        assert_eq!(permit.generation, service.generation, "{known:?}");
        let work = PermanentWork {
            object: f.service,
            replica: 0,
            permit,
        };
        assert_eq!(
            f.on_host(20, Mutation::GrantVolumeAttachments { work }),
            Applied::Empty,
            "{known:?}"
        );
        let attach = f.begin(
            21,
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
        );
        let Applied::VolumeDispatch(attach) = attach else {
            panic!("{known:?}: {attach:?}")
        };
        assert!(attach.epoch > copy.epoch + MARGIN);
        assert_eq!(attach.consumer, Some(work));

        // The execution of the lost node can no longer report.
        if let Some(old) = old {
            let late = remote(
                &mut f.tx,
                CONTROL,
                RemotePlacement::Report {
                    progress: RemoteProgress {
                        work: old,
                        sequence: 9,
                        result: RemoteResult::Started,
                    },
                    enrolment_key: HOST_KEY.into(),
                },
            );
            assert!(matches!(late, Applied::Rejected(_)), "{known:?} {late:?}");
        }
    }
}

fn report(f: &mut ServiceWithVolume, work: PermanentWork, sequence: Version, result: RemoteResult) {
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
fn a_second_restore_moves_on_from_the_first() {
    let mut f = service_with_volume();
    f.attach();
    restore(&mut f.tx);
    let first = counters(&f.tx);
    let epoch = f.copy().epoch;
    let again = restore(&mut f.tx);
    assert_eq!((again.executions, again.volumes), (0, 1));
    let second: std::collections::BTreeMap<_, _> = counters(&f.tx).into_iter().collect();
    for (key, value) in first {
        assert!(second[&key] >= value + MARGIN, "{key}");
    }
    assert!(f.copy().epoch >= epoch + MARGIN);
    // Numbers stop where clients can no longer read them exactly.
    let keys = f.tx.rows().keys().cloned().collect();
    assert_eq!(
        supersede_predecessor(&mut f.tx, keys, MAX_API_INTEGER),
        Err(StoreError::Corrupt)
    );
}

/// The engine keeps the lost writer on record until the next one attaches, and
/// grows no volume before that.
#[test]
fn a_volume_that_was_growing_is_attached_after_a_restore() {
    const ATTACH: VolumeOperation = VolumeOperation::Attach {
        exposure: VolumeExposure::Path,
    };
    // Whether the host asks the engine to grow it before the service starts.
    for asked in [false, true] {
        let mut f = service_with_volume();
        f.attach();
        give_volume_room(&mut f.tx, 8192);
        let (owner, version) = (f.owner, f.volume_row().version);
        let edited = run(
            &mut f.tx,
            command(
                owner,
                30,
                Some(version),
                Mutation::EditVolume {
                    object: f.volume,
                    name: None,
                    size_bytes: Some(8192),
                    manager: PermanentManager::Direct,
                },
            ),
        );
        assert!(
            matches!(edited, Applied::Resource(Resource::Volume(_))),
            "{edited:?}"
        );
        assert_eq!(f.copy().observed_bytes, Some(4096));
        assert!(!f.copy().no_room);

        restore(&mut f.tx);
        attest(&mut f.tx, HOST);
        attest(&mut f.tx, SECOND);
        if asked {
            let grow = f.begin(31, VolumeOperation::Grow);
            assert!(matches!(grow, Applied::VolumeDispatch(_)), "{grow:?}");
            let refused = VolumeEvent::Refused {
                reason: VolumeRefusal::Rejected,
            };
            f.report_volume(32, refused);
        }
        let permit = offer_again(&mut f.tx, f.service).expect("the service is not offered again");
        let work = PermanentWork {
            object: f.service,
            replica: 0,
            permit,
        };
        let grant = Mutation::GrantVolumeAttachments { work };
        assert_eq!(f.on_host(33, grant), Applied::Empty, "{asked}");
        let attach = f.begin(34, ATTACH);
        assert!(matches!(attach, Applied::VolumeDispatch(_)), "{attach:?}");
        f.report_volume(35, VolumeEvent::Attached);
        assert_eq!(f.copy().refusal, None);

        // Now it grows under the service.
        let grow = f.begin(36, VolumeOperation::Grow);
        assert!(matches!(grow, Applied::VolumeDispatch(_)), "{grow:?}");
        f.report_volume(37, VolumeEvent::Grown { size_bytes: 8192 });
        let copy = f.copy();
        assert_eq!(copy.observed_bytes, Some(8192));
        assert!(!copy.no_room && copy.attachment.unwrap().attached);
        assert!(f.volume_row().conditions.is_empty());
    }
}

/// Offer both services and return their permits.
fn offer_all(tx: &mut MemoryTransaction, services: [Object; 2]) -> Vec<Version> {
    services
        .into_iter()
        .map(|object| {
            let generation = permanent::row(tx, object).ok().unwrap().generation;
            resource_reply(remote(
                tx,
                CONTROL,
                RemotePlacement::ResolveImages {
                    object,
                    generation,
                    images: Some(images()),
                    failure: None,
                },
            ));
            place_replica(tx, object, 0);
            let permit = permanent::report_permit(tx, object, 0).unwrap().unwrap();
            permit.id
        })
        .collect()
}

#[test]
fn a_host_that_used_later_permits_accepts_the_restored_ones() {
    let mut f = service_with_volume();
    let services = [f.service, f.other_service];
    let mut lost = f.tx.clone();
    // The lost node hands these out after the backup. A host never takes one
    // of them twice, and may refuse every one up to the last it finished.
    let used = offer_all(&mut lost, services);
    let floor = *used.iter().max().unwrap();

    // Without the restore step the same numbers come again.
    let mut repeated = f.tx.clone();
    assert_eq!(offer_all(&mut repeated, services), used);

    restore(&mut f.tx);
    attest(&mut f.tx, HOST);
    attest(&mut f.tx, SECOND);
    for permit in offer_all(&mut f.tx, services) {
        assert!(permit > floor + MARGIN / 2, "{permit} after {floor}");
    }
}

#[test]
fn a_service_that_finished_does_not_run_again_after_a_restore() {
    use RestartPolicy::{Always, Never, OnFailure};
    for (policy, runs_again) in [(Never, false), (OnFailure, false), (Always, true)] {
        // Whether the exited execution was cleaned up before the backup.
        for cleaned in [false, true] {
            let (mut tx, service, _, _) = fixture_with_restart_policy(Some(policy));
            attest(&mut tx, HOST);
            resource_reply(remote(
                &mut tx,
                CONTROL,
                RemotePlacement::ResolveImages {
                    object: service,
                    generation: 1,
                    images: Some(images()),
                    failure: None,
                },
            ));
            assert_eq!(place_replica(&mut tx, service, 0), HOST);
            let work = dispatch(&tx, HOST, None).0.unwrap().work;
            let exited = RemoteResult::Exited {
                container: 0,
                exit_status: 0,
            };
            let results = [RemoteResult::Accepted, RemoteResult::Started, exited];
            for (sequence, result) in (1..).zip(results) {
                let progress = RemoteProgress {
                    work,
                    sequence,
                    result,
                };
                let report = RemotePlacement::Report {
                    progress,
                    enrolment_key: HOST_KEY.into(),
                };
                let applied = remote(&mut tx, CONTROL, report);
                assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
            }
            if cleaned {
                assert_eq!(offer_again(&mut tx, service), None);
            }
            let superseded = restore(&mut tx);
            assert_eq!(superseded.executions, u64::from(!cleaned));

            assert_eq!(offer_again(&mut tx, service), None, "{policy:?} {cleaned}");
            assert_eq!(permanent::report_permit(&tx, service, 0), Ok(None));
            // The back-off of one that runs again has passed.
            let later = maintenance::clock(&tx).unwrap().at + 64;
            maintenance::advance(&mut tx, later).unwrap();
            attest(&mut tx, HOST);
            let permit = offer_again(&mut tx, service);
            assert_eq!(permit.is_some(), runs_again, "{policy:?} {cleaned}");
            assert!(permit.is_none_or(|permit| permit.generation == 1 + MARGIN));
        }
    }
}

#[test]
fn a_deleted_service_does_not_stop_a_restore() {
    let mut f = service_with_volume();
    let deleted = f.other_service;
    let version = permanent::row(&f.tx, deleted).ok().unwrap().version;
    let delete = Mutation::DeletePermanent { object: deleted };
    resource_reply(run(&mut f.tx, command(f.owner, 40, Some(version), delete)));
    // Once on its way out, and once gone.
    let mut leaving = f.tx.clone();
    restore(&mut leaving);
    for tx in [&mut f.tx, &mut leaving] {
        assert_eq!(offer_again(tx, deleted), None);
        assert!(permanent::row(tx, deleted).is_err());
        restore(tx);
        assert!(permanent::row(tx, deleted).is_err());
    }
}

#[test]
fn a_restored_linux_vm_runs_again_beside_its_disk() {
    for started in [false, true] {
        let (mut f, old) = if started {
            super::vm::running_vm()
        } else {
            // Offered to its host, which may have started it since.
            let mut f = super::vm::vm_with_disk();
            for host in [HOST, SECOND] {
                report_features(&mut f.tx, host, &[LINUX_VM_FEATURE]);
            }
            super::stop::drive(&mut f.tx, f.service);
            let work = super::stop::work(&f.tx, f.service, 0);
            f.attach_to(work);
            (f, work)
        };
        let copy = f.copy();
        let superseded = restore(&mut f.tx);
        assert_eq!((superseded.executions, superseded.volumes), (1, 1));
        assert_eq!(super::vm::retired_lease(&f.tx, old), started);
        assert_eq!(f.copy().attachment, None);

        // Its host may have run a later edit, and refuses an earlier one.
        let vm = permanent::row(&f.tx, f.service).ok().unwrap();
        assert_eq!(vm.generation, 1 + MARGIN);
        for host in [HOST, SECOND] {
            attest(&mut f.tx, host);
        }
        assert!(dispatch(&f.tx, SECOND, None).0.is_none());
        let permit = offer_again(&mut f.tx, f.service).expect("the VM is not offered again");
        assert_eq!((permit.node, permit.generation), (SECOND, vm.generation));
        assert!(permit.id > MARGIN);
        let work = PermanentWork {
            object: f.service,
            replica: 0,
            permit,
        };
        assert_eq!(f.volume_work(), Some(RemoteVolumeWork::Grant { work }));
        assert_eq!(f.copy().id, copy.id);
        let late = RemotePlacement::Report {
            progress: RemoteProgress {
                work: old,
                sequence: 9,
                result: RemoteResult::Started,
            },
            enrolment_key: HOST_KEY.into(),
        };
        let late = remote(&mut f.tx, CONTROL, late);
        assert!(matches!(late, Applied::Rejected(_)), "{late:?}");
    }
}
