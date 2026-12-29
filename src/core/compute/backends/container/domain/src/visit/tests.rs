use super::*;
use crate::MAX_SERVICE_REPLICAS;
use canaveral_domain_cluster::{PermanentHold, PermanentProtection, PermanentWork, Resources};
use canaveral_domain_foundation::{Collection, ErrorCode, Object, PermanentKind, ProjectScope};
use uuid::Uuid;

const HOST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};

fn object() -> Object {
    Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(2),
                project_id: Uuid::from_u128(3),
            },
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(4),
    }
}

/// A desired service with two replicas at generation 3.
fn view() -> ServiceSlot<Vec<PermanentRun>> {
    ServiceSlot {
        state: PermanentState::Desired,
        generation: 3,
        replicas: 2,
        retiring_replica: None,
        standin: false,
        withdrawn: false,
        drained: false,
        stopped: false,
        permit: None,
        reservation: None,
        stranded: false,
        runs: Vec::new(),
        restart_blocked: false,
        restart_reserved: false,
        resolves_images: true,
    }
}

fn permit(generation: Version) -> ReportPermit {
    ReportPermit {
        id: 6,
        reservation_revision: Some(5),
        protection: PermanentProtection::Local,
        node: HOST,
        generation,
    }
}

fn reservation(generation: Version) -> PermanentReservation {
    PermanentReservation {
        object: object(),
        replica: 0,
        generation,
        node: HOST,
    }
}

/// An unstarted run of `permit` that a newer generation may clean up.
fn unstarted(permit: ReportPermit) -> PermanentRun {
    PermanentRun {
        work: PermanentWork {
            object: object(),
            replica: 0,
            permit,
        },
        retiring: false,
        first_dispatch: None,
        hold: None,
        resolution: None,
        sample: None,
        exit: None,
    }
}

fn placement(images_pinned: bool, decision: PlacementDecision) -> VisitPlacement {
    VisitPlacement {
        images_pinned,
        registry_allowed: true,
        decision,
    }
}

fn place() -> PlacementDecision {
    PlacementDecision::Place {
        node: HOST,
        expected_revision: 12,
        resources: Resources::default(),
        borrowed: Resources::default(),
    }
}

#[test]
fn a_slot_outside_the_service_is_done() {
    let view = view();
    assert_eq!(slot_withdrawing(&view, 2), None);
    assert_eq!(plan_visit(&view, None, 2), VisitAction::Done);
    assert_eq!(slot_withdrawing(&view, 1), Some(false));
}

#[test]
fn a_withdrawn_slot_cleans_up_its_permit_then_releases() {
    let mut view = view();
    view.state = PermanentState::Deleting;
    // The last replica of a deleted service releases even without a reservation.
    assert_eq!(
        plan_visit(&view, None, 1),
        VisitAction::Release { withdrawing: true }
    );
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.permit = Some(permit(3));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::AwaitReport);
    view.runs.push(unstarted(permit(3)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(3),
            withdrawing: true,
        }
    );
}

#[test]
fn an_older_generation_permit_is_cleaned_up_before_a_start() {
    let mut view = view();
    view.permit = Some(permit(2));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::AwaitReport);
    view.runs.push(unstarted(permit(2)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(2),
            withdrawing: false,
        }
    );
}

#[test]
fn an_unused_reservation_is_released() {
    let mut view = view();
    view.reservation = Some(reservation(2));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: false }
    );
    view.reservation = Some(reservation(3));
    view.restart_blocked = true;
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: false }
    );
    // A timed back-off keeps its reservation for the restart.
    view.restart_reserved = true;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
}

#[test]
fn a_reservation_on_a_removed_node_goes_back_before_the_next_start() {
    let mut view = view();
    view.reservation = Some(reservation(3));
    view.stranded = true;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Replace);
    // A back-off is no reason to keep it.
    view.restart_blocked = true;
    view.restart_reserved = true;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Replace);
    // Control withdraws an extra copy first.
    view.standin = true;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    view.withdrawn = true;
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: true }
    );
}

#[test]
fn unpinned_images_are_resolved_by_the_chosen_slot_only() {
    let mut view = view();
    assert_eq!(plan_visit(&view, None, 0), VisitAction::ReadPlacement);
    let unpinned = placement(false, place());
    assert_eq!(
        plan_visit(&view, Some(&unpinned), 0),
        VisitAction::ResolveImages {
            registry_allowed: true
        }
    );
    view.resolves_images = false;
    assert_eq!(plan_visit(&view, Some(&unpinned), 1), VisitAction::Done);
}

#[test]
fn the_lookup_visit_resolves_images_and_never_places_a_copy() {
    let mut view = view();
    let slot = IMAGE_LOOKUP_SLOT;
    assert_eq!(plan_visit(&view, None, slot), VisitAction::ReadPlacement);
    assert_eq!(
        plan_visit(&view, Some(&placement(false, place())), slot),
        VisitAction::ResolveImages {
            registry_allowed: true
        }
    );
    let pinned = placement(true, place());
    assert_eq!(plan_visit(&view, Some(&pinned), slot), VisitAction::Done);
    view.state = PermanentState::Deleting;
    assert_eq!(plan_visit(&view, None, slot), VisitAction::Done);
}

#[test]
fn pinned_images_reserve_a_host_then_offer_it() {
    let mut view = view();
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Reserve {
            node: HOST,
            ledger_revision: 12,
        }
    );
    let blocked = PlacementDecision::Blocked {
        reason: ErrorCode::VolumeNotReady,
        preemption: None,
    };
    assert_eq!(
        plan_visit(&view, Some(&placement(true, blocked)), 0),
        VisitAction::Done
    );
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::StartOffer { node: HOST }
    );
}

#[test]
fn a_scaled_down_slot_cleans_up_its_permit_then_releases() {
    let mut view = view();
    view.retiring_replica = Some(0);
    assert_eq!(slot_withdrawing(&view, 0), Some(true));
    // Nothing to clean up: the slot's capacity goes back at once.
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: true }
    );
    view.permit = Some(permit(3));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::AwaitReport);
    view.runs.push(unstarted(permit(3)));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::CleanupOffer {
            permit: permit(3),
            withdrawing: true,
        }
    );
}

#[test]
fn a_stopped_service_withdraws_every_slot_but_ends_the_span_from_the_top() {
    let mut view = view();
    view.replicas = 0;
    view.retiring_replica = Some(1);
    assert_eq!(slot_withdrawing(&view, 0), None);
    view.stopped = true;
    for replica in [0, 1] {
        assert_eq!(slot_withdrawing(&view, replica), Some(true));
    }
    assert_eq!(slot_withdrawing(&view, 2), None);
    assert_eq!(plan_visit(&view, None, 0), VisitAction::Done);
    assert_eq!(
        plan_visit(&view, None, 1),
        VisitAction::Release { withdrawing: true }
    );
    // The room of a lower slot goes back at once.
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_visit(&view, None, 0),
        VisitAction::Release { withdrawing: true }
    );
    view.retiring_replica = None;
    assert_eq!(slot_withdrawing(&view, 0), None);
}

#[test]
fn a_blocked_restart_without_a_reservation_waits() {
    let mut view = view();
    view.restart_blocked = true;
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Done
    );
    // With an unused reservation the same slot releases it instead.
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_visit(&view, Some(&placement(true, place())), 0),
        VisitAction::Release { withdrawing: false }
    );
}

#[test]
fn a_permit_is_cleanup_ready_only_when_its_execution_is_done() {
    let mut view = view();
    let current = permit(3);
    view.permit = Some(current);
    // A current permit that never dispatched is not abandoned.
    view.runs.push(unstarted(current));
    assert!(!cleanup_ready(&view, current));
    // Once its generation is replaced it is.
    view.generation = 4;
    assert!(cleanup_ready(&view, current));
    // So it is once its host drained.
    view.generation = 3;
    view.drained = true;
    assert!(cleanup_ready(&view, current));
    view.drained = false;
    // Another permit's run says nothing about this one.
    assert!(!cleanup_ready(&view, permit(2)));
    // A retired run is ready once its absence is proven and nothing holds it.
    view.generation = 3;
    view.runs[0].retiring = true;
    assert!(!cleanup_ready(&view, current));
    view.runs[0].resolution = Some(PermanentResolution::Absent);
    assert!(cleanup_ready(&view, current));
    view.runs[0].hold = Some(PermanentHold::Observe);
    assert!(!cleanup_ready(&view, current));
}

fn lost() -> LostPermit {
    LostPermit {
        permit: permit(3),
        execution: None,
        attached: false,
    }
}

#[test]
fn a_lost_permit_of_a_deleted_service_gives_its_room_back_before_the_service_goes() {
    let mut view = view();
    view.state = PermanentState::Deleting;
    view.permit = Some(permit(3));
    view.reservation = Some(reservation(3));
    for replica in [0, 1] {
        assert_eq!(
            plan_lost(&view, &lost(), replica),
            LostAction::Release { node: HOST }
        );
    }
    view.reservation = None;
    // The last slot ends the service; the others are done.
    assert_eq!(plan_lost(&view, &lost(), 0), LostAction::Wait);
    assert_eq!(plan_lost(&view, &lost(), 1), LostAction::ConfirmRemoval);
}

#[test]
fn a_lost_permit_of_a_retiring_slot_ends_the_span_from_the_top() {
    let mut view = view();
    view.replicas = 0;
    view.stopped = true;
    view.retiring_replica = Some(1);
    view.permit = Some(permit(3));
    view.reservation = Some(reservation(3));
    assert_eq!(
        plan_lost(&view, &lost(), 0),
        LostAction::Release { node: HOST }
    );
    view.reservation = None;
    assert_eq!(plan_lost(&view, &lost(), 0), LostAction::Wait);
    assert_eq!(plan_lost(&view, &lost(), 1), LostAction::FinishScaleDown);
}

#[test]
fn a_lost_permit_of_a_wanted_copy_is_forgotten_after_its_room_is_back() {
    let mut view = view();
    view.permit = Some(permit(3));
    view.reservation = Some(reservation(3));
    assert_eq!(plan_visit(&view, None, 0), VisitAction::AwaitReport);
    assert_eq!(
        plan_lost(&view, &lost(), 0),
        LostAction::Release { node: HOST }
    );
    view.reservation = None;
    assert_eq!(plan_lost(&view, &lost(), 0), LostAction::Replace);
    // Without the permit the slot starts again like a new one.
    view.permit = None;
    assert_eq!(plan_visit(&view, None, 0), VisitAction::ReadPlacement);
}

#[test]
fn a_lost_permit_waits_while_it_is_replaced_or_attached() {
    let mut view = view();
    view.permit = Some(permit(3));
    view.reservation = Some(reservation(3));
    let attached = LostPermit {
        attached: true,
        ..lost()
    };
    assert_eq!(plan_lost(&view, &attached, 0), LostAction::Wait);
    // The slot has moved on to another permit since the read.
    view.permit = Some(ReportPermit { id: 7, ..permit(3) });
    assert_eq!(plan_lost(&view, &lost(), 0), LostAction::Wait);
    view.permit = None;
    assert_eq!(plan_lost(&view, &lost(), 0), LostAction::Wait);
}

#[test]
fn a_lost_permit_of_an_extra_copy_is_forgotten_after_its_room_is_back() {
    let mut view = view();
    view.standin = true;
    view.permit = Some(permit(3));
    view.reservation = Some(reservation(3));
    let slot = MAX_SERVICE_REPLICAS - 1;
    // The service still needs this copy.
    assert_eq!(plan_lost(&view, &lost(), slot), LostAction::Wait);
    view.withdrawn = true;
    assert_eq!(plan_visit(&view, None, slot), VisitAction::AwaitReport);
    assert_eq!(
        plan_lost(&view, &lost(), slot),
        LostAction::Release { node: HOST }
    );
    view.reservation = None;
    assert_eq!(plan_lost(&view, &lost(), slot), LostAction::Forget);
}
