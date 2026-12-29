//! A replica whose node was removed for good. Control commits the end of its
//! container itself. The control scan decides when it may, and is tested with
//! that wait; here the lease has ended.

use super::stop::{drive, edit, execution, held, only, report, running, start, stop, tick, work};
use super::*;
use crate::container::{plan_lost, LostAction, LostPermit};
use std::sync::atomic::{AtomicU64, Ordering};

const OPERATOR: fn() -> Actor = || Actor::Session(verifier(1));

fn commit(tx: &mut MemoryTransaction, actor: Actor, mutation: Mutation) -> Applied {
    static SEQUENCE: AtomicU64 = AtomicU64::new(1_000_000);
    let version = match &mutation {
        Mutation::RemoveNode { node, .. } => Some(fixture_node(tx, *node).version),
        Mutation::DeletePermanent { object } => {
            Some(permanent::row(tx, *object).ok().unwrap().version)
        }
        _ => None,
    };
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    at_committed_clock(tx, command(actor, sequence, version, mutation))
}

fn lost(tx: &MemoryTransaction, object: Object, replica: u16) -> Option<LostPermit> {
    let kind = QueryKind::LostPermit { object, replica };
    match read_as(tx, Actor::Internal, kind).unwrap() {
        View::LostPermit(lost) => lost,
        view => panic!("no lost permit: {view:?}"),
    }
}

/// The step control takes for a slot whose lease has ended.
pub(super) fn settle(tx: &mut MemoryTransaction, object: Object, replica: u16) {
    let Some(lost) = lost(tx, object, replica) else {
        return;
    };
    let steps = match plan_lost(&execution(tx, object, replica), &lost, replica) {
        LostAction::Wait => vec![],
        LostAction::Release { node } => vec![
            Mutation::FencePermanentExecution {
                object,
                replica,
                permit_id: lost.permit.id,
            },
            Mutation::Unassign {
                node,
                expected_revision: mutation::cluster_view::ledger(
                    &OwnerView::reader(tx),
                    node.node_id,
                )
                .unwrap()
                .revision,
                workload_id: permanent_assignment(object, replica),
            },
        ],
        LostAction::Forget => {
            let applied = remote(tx, CONTROL, RemotePlacement::Release { object, replica });
            assert_eq!(applied, Applied::Empty);
            vec![]
        }
        LostAction::Replace => {
            let applied = remote(tx, CONTROL, RemotePlacement::Replace { object, replica });
            assert_eq!(applied, Applied::Empty);
            vec![]
        }
        LostAction::FinishScaleDown => vec![Mutation::FinishServiceScaleDown { object, replica }],
        LostAction::ConfirmRemoval => vec![Mutation::ConfirmPermanentRemoval { object }],
    };
    for step in steps {
        let applied = commit(tx, Actor::Node(CONTROL), step);
        assert!(
            !matches!(applied, Applied::Rejected(code) if code != ErrorCode::PermanentBusy),
            "{applied:?}"
        );
    }
}

fn delete(tx: &mut MemoryTransaction, owner: Actor, object: Object) {
    resource_reply(commit(tx, owner, Mutation::DeletePermanent { object }));
}

pub(super) fn remove(tx: &mut MemoryTransaction, node: NodeActor) {
    let remove = Mutation::RemoveNode { node, force: true };
    assert_eq!(commit(tx, OPERATOR(), remove), Applied::Empty);
}

/// The node joins again as a new incarnation, and speaks with its old key: the
/// strongest claim it can make. The hosts of the fixture share that key, so it
/// enrols with another one first.
fn rejoin(tx: &mut MemoryTransaction, node: NodeActor) -> NodeActor {
    let before = fixture_node(tx, node);
    let token = verifier(96);
    let join = Mutation::CreateJoinToken {
        id: id(99_701),
        verifier: token,
        ttl_seconds: None,
        name: None,
        roles: Some(NodeRoles {
            control: false,
            host: [HostRole::Container].into(),
        }),
    };
    assert!(matches!(commit(tx, OPERATOR(), join), Applied::Resource(_)));
    let enrol = Mutation::EnrolNode {
        node_id: node.node_id,
        previous_incarnation: Some(node.incarnation),
        name: "Returning host".into(),
        inventory: before.inventory.clone(),
        mesh_public_key: STANDARD.encode([77; 32]),
        enrolment_public_key: Some("fixture-returned-spki".into()),
        endpoints: before.cluster.identity.endpoints.clone(),
    };
    let enrolled = commit(tx, Actor::Join(token), enrol);
    assert!(matches!(enrolled, Applied::Resource(_)), "{enrolled:?}");
    let returned = NodeActor {
        incarnation: node.incarnation + 1,
        ..node
    };
    let mut active = fixture_node(tx, returned);
    active.cluster.state = NodeState::Active;
    active.cluster.roles = before.cluster.roles;
    active.cluster.budgets = before.cluster.budgets;
    active.cluster.tenancy = before.cluster.tenancy;
    active.cluster.identity.enrolment_public_key = Some(HOST_KEY.into());
    put_node(tx, active);
    attest(tx, returned);
    returned
}

/// Reports `work` in every way a host could still speak of it.
fn assert_unheard(tx: &mut MemoryTransaction, work: PermanentWork) {
    for (sequence, result) in [
        (3, RemoteResult::Started),
        (4, RemoteResult::Unknown),
        (5, RemoteResult::Absent),
    ] {
        let progress = RemoteProgress {
            work,
            sequence,
            result,
        };
        let applied = remote(
            tx,
            CONTROL,
            RemotePlacement::Report {
                progress,
                enrolment_key: HOST_KEY.into(),
            },
        );
        assert!(matches!(applied, Applied::Rejected(_)), "{applied:?}");
    }
}

#[test]
fn a_permit_is_lost_only_once_its_node_was_removed() {
    let (mut tx, object, _, works) = running();
    // Out of contact, draining or not: the node may still report.
    let later = maintenance::clock(&tx).unwrap().at + 600;
    maintenance::advance(&mut tx, later).unwrap();
    assert_eq!(lost(&tx, object, 0), None);
    remove(&mut tx, HOST);
    assert_eq!(
        lost(&tx, object, 0),
        Some(LostPermit {
            permit: works[0].permit,
            execution: None,
            attached: false,
        })
    );
    assert_eq!(lost(&tx, object, 1), None);
    // A slot without a permit has none to lose.
    assert_eq!(lost(&tx, object, 9), None);
    // Only control itself reads this.
    let kind = QueryKind::LostPermit { object, replica: 0 };
    assert!(read_as(&tx, Actor::Node(CONTROL), kind).is_err());
}

#[test]
fn a_node_that_comes_back_cannot_revive_a_service_that_control_settled() {
    let (mut tx, object, owner, works) = running();
    delete(&mut tx, owner, object);
    drive(&mut tx, object);
    assert!((0..3).all(|replica| assigned(&tx, object, replica).is_some()));

    remove(&mut tx, HOST);
    drive(&mut tx, object);
    // The replica on the other node still waits for its own host.
    assert_eq!(
        [0, 1, 2].map(|replica| assigned(&tx, object, replica)),
        [None, Some(SECOND.node_id), None]
    );
    assert_unheard(&mut tx, works[0]);

    confirm_network_cleanup(&mut tx, object, HOST);
    let returned = rejoin(&mut tx, HOST);
    assert!(lost(&tx, object, 0).is_some());
    let claimed = PermanentWork {
        permit: ReportPermit {
            node: returned,
            ..works[0].permit
        },
        ..works[0]
    };
    for work in [works[0], works[2], claimed] {
        assert_unheard(&mut tx, work);
    }
    assert!(dispatch(&tx, returned, None).0.is_none());

    attest(&mut tx, SECOND);
    report(&mut tx, works[1], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    assert!(permanent::row(&tx, object).is_err());
    assert_eq!(held(&tx, object), 0);
    for work in [works[0], works[2], claimed] {
        assert_unheard(&mut tx, work);
    }
    assert!(dispatch(&tx, returned, None).0.is_none());
    assert!(permanent::row(&tx, object).is_err());
}

#[test]
fn a_container_that_had_ended_before_the_removal_is_cleaned_up_as_usual() {
    let (mut tx, object, owner, works) = running();
    delete(&mut tx, owner, object);
    for work in works {
        report(&mut tx, work, 3, RemoteResult::Absent);
    }
    remove(&mut tx, HOST);
    drive(&mut tx, object);
    assert!(permanent::row(&tx, object).is_err());
}

#[test]
fn a_stopped_service_lets_go_of_a_removed_node_and_starts_elsewhere() {
    let (mut tx, object, owner, works) = running();
    stop(&mut tx, owner, object, 50);
    report(&mut tx, works[1], 3, RemoteResult::Absent);
    drive(&mut tx, object);
    remove(&mut tx, HOST);
    assert_eq!(
        only(&shown(&tx, owner, object)).message,
        Some(format!(
            "2 copies still have to stop. Control confirms it for node {}, which left the cluster, once nothing can run there any more.",
            HOST.node_id
        ))
    );
    drive(&mut tx, object);
    let stopped = shown(&tx, owner, object);
    assert_eq!(only(&stopped).kind, PermanentConditionType::Stopped);
    assert_eq!(held(&tx, object), 0);
    // The live host confirms that the old network there is gone, as before
    // every start. The removed one never does.
    confirm_network_cleanup(&mut tx, object, SECOND);
    start(&mut tx, owner, object, 51);
    drive(&mut tx, object);
    assert_eq!(work(&tx, object, 0).node(), SECOND);
    assert_unheard(&mut tx, works[0]);
}

#[test]
fn a_copy_that_is_still_wanted_starts_on_another_node() {
    let (mut tx, object, _, works) = running();
    let refused = |tx: &mut MemoryTransaction, action, code| {
        assert_eq!(remote(tx, CONTROL, action), Applied::Rejected(code));
    };
    let replace = RemotePlacement::Replace { object, replica: 0 };
    // Its node may still report it.
    refused(&mut tx, replace.clone(), ErrorCode::PermanentReportStale);
    remove(&mut tx, HOST);
    // The room, and with it the proof of the end, goes first.
    refused(&mut tx, replace, ErrorCode::PermanentBusy);
    // This command answers as it did before the new one.
    let release = RemotePlacement::Release { object, replica: 0 };
    refused(&mut tx, release, ErrorCode::PermanentReportStale);
    drive(&mut tx, object);
    // The copy on the other node was never touched.
    assert_eq!(work(&tx, object, 1), works[1]);
    for replica in [0, 2] {
        let moved = work(&tx, object, replica);
        assert_eq!(moved.node(), SECOND);
        assert!(moved.permit.id > works[usize::from(replica)].permit.id);
        assert_eq!(assigned(&tx, object, replica), Some(SECOND.node_id));
        assert_eq!(lost(&tx, object, replica), None);
        assert_unheard(&mut tx, works[usize::from(replica)]);
        report(&mut tx, moved, 1, RemoteResult::Accepted);
        report(&mut tx, moved, 2, RemoteResult::Started);
    }
    assert_eq!(held(&tx, object), 3);
    assert_invariants(&tx, &"copies of a removed node that moved");
    // The node comes back as a new incarnation and gets nothing old to run.
    confirm_network_cleanup(&mut tx, object, HOST);
    let returned = rejoin(&mut tx, HOST);
    assert!(dispatch(&tx, returned, None).0.is_none());
    for replica in [0, 2] {
        assert_unheard(&mut tx, works[replica]);
    }
}

/// The container ended and its permit is gone, but the room is still held for
/// the next start when the node is removed. Nothing runs there, so the copy
/// needs no wait.
#[test]
fn a_copy_that_had_ended_before_the_removal_starts_on_another_node() {
    let exited = RemoteResult::Exited {
        container: 0,
        exit_status: 17,
    };
    for (ended, cleaned) in [
        (RemoteResult::Absent, false),
        (RemoteResult::Absent, true),
        (exited, false),
        (exited, true),
    ] {
        let (mut tx, object, _, works) = running();
        let replace = RemotePlacement::Replace { object, replica: 0 };
        report(&mut tx, works[0], 3, ended);
        if cleaned {
            let cleanup = RemotePlacement::Offer {
                object,
                replica: 0,
                generation: works[0].permit.generation,
                node: HOST,
            };
            // An exit is recorded first, and then its permit goes.
            while execution(&tx, object, 0).permit == Some(works[0].permit) {
                let before = tx.change_bounds().unwrap().1;
                let applied = remote(&mut tx, CONTROL, cleanup.clone());
                assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
                assert_ne!(tx.change_bounds().unwrap().1, before);
            }
            let view = execution(&tx, object, 0);
            assert_eq!((view.permit, view.stranded), (None, false));
            assert_eq!(view.reservation.map(|held| held.node), Some(HOST));
            // Its node is there, and takes the next start.
            assert_eq!(
                remote(&mut tx, CONTROL, replace.clone()),
                Applied::Rejected(ErrorCode::PermanentReportStale)
            );
        }
        remove(&mut tx, HOST);
        if cleaned {
            assert!(execution(&tx, object, 0).stranded);
            // This command answers as it did before the new one.
            let release = RemotePlacement::Release { object, replica: 0 };
            assert_eq!(
                remote(&mut tx, CONTROL, release),
                Applied::Rejected(ErrorCode::PermanentReportStale)
            );
        }
        drive(&mut tx, object);
        // The room is back at once, also while a restart still has to wait.
        assert_ne!(assigned(&tx, object, 0), Some(HOST.node_id));
        tick(&mut tx, 60);
        attest(&mut tx, SECOND);
        drive(&mut tx, object);
        let case = format!("{ended:?} {cleaned}");
        assert_eq!(work(&tx, object, 0).node(), SECOND, "{case}");
        assert_eq!(assigned(&tx, object, 0), Some(SECOND.node_id), "{case}");
        assert_eq!(work(&tx, object, 1), works[1]);
        assert_unheard(&mut tx, works[0]);
        assert_eq!(held(&tx, object), 3);
        assert_invariants(&tx, &case);
        // No room is left there, so the node can join again.
        confirm_network_cleanup(&mut tx, object, HOST);
        rejoin(&mut tx, HOST);
    }
}

#[test]
fn a_scale_down_ends_on_a_removed_node_and_moves_the_wanted_replicas() {
    let (mut tx, object, owner, works) = running();
    let fewer = serde_json::json!({"replicas":2});
    resource_reply(edit(&mut tx, owner, object, 50, fewer));
    remove(&mut tx, HOST);
    drive(&mut tx, object);
    assert_eq!(assigned(&tx, object, 2), None);
    assert_eq!(held(&tx, object), 2);
    assert_eq!(work(&tx, object, 1), works[1]);
    for replica in [0, 1] {
        assert_eq!(assigned(&tx, object, replica), Some(SECOND.node_id));
    }
}

#[test]
fn a_volume_on_a_removed_node_holds_its_service_until_the_copy_is_given_up() {
    let mut f = service_with_volume();
    let work = f.attach();
    report(&mut f.tx, work, 1, RemoteResult::Accepted);
    report(&mut f.tx, work, 2, RemoteResult::Started);
    let copy = f.copy();
    f.delete_service();
    remove(&mut f.tx, SECOND);
    assert!(lost(&f.tx, f.service, 0).unwrap().attached);
    let revision = f.tx.change_bounds().unwrap().1;
    drive(&mut f.tx, f.service);
    // Nothing is tried again and again while the operator decides.
    assert_eq!(f.tx.change_bounds().unwrap().1, revision);
    assert_eq!(assigned(&f.tx, f.service, 0), Some(SECOND.node_id));

    let discard = Mutation::DiscardVolumeCopy {
        object: f.volume,
        copy_id: copy.id,
        epoch: copy.epoch,
    };
    assert_eq!(commit(&mut f.tx, OPERATOR(), discard), Applied::Empty);
    assert!(!lost(&f.tx, f.service, 0).unwrap().attached);
    drive(&mut f.tx, f.service);
    assert!(permanent::row(&f.tx, f.service).is_err());
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(&f.tx), SECOND.node_id).unwrap();
    assert!(ledger.reservations.is_empty() && ledger.volume_copies.is_empty());
}

#[test]
fn a_restore_lets_go_of_a_replica_that_control_had_just_settled() {
    for deleted in [false, true] {
        let (mut tx, object, owner, works) = running();
        if deleted {
            delete(&mut tx, owner, object);
        } else {
            stop(&mut tx, owner, object, 50);
        }
        remove(&mut tx, HOST);
        // The replica is settled, and its permit not cleaned up yet.
        settle(&mut tx, object, 0);
        let fence = RecordKey::PermanentExecutionFence(works[0].permit.id);
        assert!(tx.get(&fence).unwrap().is_some());
        super::restored_control::restore(&mut tx);
        assert_invariants(&tx, &"a restore after a settled replica");
        attest(&mut tx, SECOND);
        drive(&mut tx, object);
        assert_eq!(tx.get(&fence), Ok(None));
        assert_invariants(&tx, &"its clean-up");
        assert_eq!(held(&tx, object), 0);
        assert_eq!(permanent::row(&tx, object).is_err(), deleted);
    }
}

#[test]
fn a_linux_vm_on_a_removed_node_is_settled_once_its_disk_is_given_up() {
    for deleted in [false, true] {
        let (mut f, first) = super::vm::running_vm();
        let vm = f.service;
        let copy = f.copy();
        if deleted {
            f.delete_service();
        } else {
            stop(&mut f.tx, f.owner, vm, 50);
        }
        // Its host may still report.
        assert_eq!(lost(&f.tx, vm, 0), None);
        remove(&mut f.tx, SECOND);
        let lost_vm = lost(&f.tx, vm, 0).unwrap();
        assert_eq!(lost_vm.permit, first.permit);
        assert!(lost_vm.execution.is_some() && lost_vm.attached);
        // The disk is there and nowhere else, so the operator decides.
        drive(&mut f.tx, vm);
        assert_eq!(assigned(&f.tx, vm, 0), Some(SECOND.node_id));

        let discard = Mutation::DiscardVolumeCopy {
            object: f.volume,
            copy_id: copy.id,
            epoch: copy.epoch,
        };
        assert_eq!(commit(&mut f.tx, OPERATOR(), discard), Applied::Empty);
        drive(&mut f.tx, vm);
        assert_unheard(&mut f.tx, first);
        assert_eq!(assigned(&f.tx, vm, 0), None);
        assert_eq!(permanent::report_permit(&f.tx, vm, 0), Ok(None));
        assert_eq!(permanent::row(&f.tx, vm).is_err(), deleted);
        if !deleted {
            assert_eq!(
                only(&shown(&f.tx, f.owner, vm)).kind,
                PermanentConditionType::Stopped
            );
        }
    }
}

/// A new home would give the VM an empty disk. Control waits, also when the
/// operator gave the disk up.
#[test]
fn a_wanted_linux_vm_never_leaves_a_removed_node_by_itself() {
    let (mut f, first) = super::vm::running_vm();
    let vm = f.service;
    let copy = f.copy();
    remove(&mut f.tx, SECOND);
    let discard = Mutation::DiscardVolumeCopy {
        object: f.volume,
        copy_id: copy.id,
        epoch: copy.epoch,
    };
    assert_eq!(commit(&mut f.tx, OPERATOR(), discard), Applied::Empty);
    let found = lost(&f.tx, vm, 0).unwrap();
    assert!(!found.attached);
    let action = plan_lost(&execution(&f.tx, vm, 0), &found, 0);
    assert_eq!(action, LostAction::Wait);
    let replace = RemotePlacement::Replace {
        object: vm,
        replica: 0,
    };
    assert_eq!(
        remote(&mut f.tx, CONTROL, replace),
        Applied::Rejected(ErrorCode::PermanentReportStale)
    );
    drive(&mut f.tx, vm);
    assert_eq!(work(&f.tx, vm, 0), first);
    assert_eq!(assigned(&f.tx, vm, 0), Some(SECOND.node_id));
}
