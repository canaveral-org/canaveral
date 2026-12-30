//! Container's placement policy for one visit to a service replica slot. The
//! control daemon scans, reads the facts, asks [`plan_visit`] what to do and
//! submits at most one placement action; it keeps only the scan, the retry,
//! the image lookup through its resolver port, logging and the submit.
//!
//! The planner is a pure function of the committed execution view and the
//! placement facts the daemon read. It touches no reader and no record name.

use canaveral_domain_cluster::{
    NodeActor, PermanentObservationState, PermanentReservation, PermanentResolution, PermanentRun,
    PlacementDecision, ReportPermit,
};
use canaveral_domain_foundation::{PermanentState, Version};
use uuid::Uuid;

/// The slot number of the visit that only looks up images. No copy ever has
/// it. While every copy stays on earlier settings, nobody else would look up
/// the images of the new ones.
pub const IMAGE_LOOKUP_SLOT: u16 = crate::MAX_SERVICE_REPLICAS;

/// Facts of one service slot at a committed revision.
pub struct ServiceSlot<R> {
    pub state: PermanentState,
    pub generation: Version,
    pub replicas: u16,
    pub retiring_replica: Option<u16>,
    /// The service is stopped: every replica retires at once, not only the
    /// highest one.
    pub stopped: bool,
    /// An extra copy outside the desired slots.
    pub standin: bool,
    /// Told to stop and give up its reservation: a copy that leaves a
    /// draining host, or an extra copy that is no longer needed.
    pub withdrawn: bool,
    /// Its host had to end the permit's run for a drain. The slot keeps its
    /// reservation there.
    pub drained: bool,
    pub permit: Option<ReportPermit>,
    pub reservation: Option<PermanentReservation>,
    /// The reservation is on a node that was removed for good, and there is no
    /// permit: nothing of this slot runs there.
    pub stranded: bool,
    pub runs: R,
    pub restart_blocked: bool,
    pub restart_reserved: bool,
    /// This slot looks up the images of its generation for all others.
    pub resolves_images: bool,
}

/// The placement facts for a slot that may need a new execution.
pub struct VisitPlacement {
    pub images_pinned: bool,
    pub registry_allowed: bool,
    pub decision: PlacementDecision,
}

/// The one action a visit takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitAction {
    /// Hand the permit back to its host for ordered cleanup. A withdrawing
    /// slot (deleted or scaled down) is finished afterwards; otherwise the
    /// slot is visited again for its start offer.
    CleanupOffer {
        permit: ReportPermit,
        withdrawing: bool,
    },
    /// Hand the slot's reservation back to the host's budget.
    Release {
        withdrawing: bool,
    },
    /// Take a wanted copy's reservation back from a node that was removed for
    /// good, so that it starts on another one.
    Replace,
    /// The permit of this slot may still run. Its host says when it no longer
    /// does. A node that was removed for good never will; [`plan_lost`] is
    /// for that one.
    AwaitReport,
    /// The next decision needs the slot's placement facts.
    ReadPlacement,
    /// Resolve and pin the service's images for every slot of a generation.
    ResolveImages {
        registry_allowed: bool,
    },
    /// Reserve capacity on the placed host.
    Reserve {
        node: NodeActor,
        ledger_revision: Version,
    },
    /// Offer the reserved host a permit for this generation.
    StartOffer {
        node: NodeActor,
    },
    Done,
}

impl<R> ServiceSlot<R> {
    fn retiring(&self, replica: u16) -> bool {
        self.retiring_replica
            .is_some_and(|last| replica == last || (self.stopped && replica < last))
    }
}

/// Whether a visit to this slot can act, and if so whether the slot is
/// being withdrawn for good (its service deleted, this replica scaled down or
/// this extra copy no longer needed).
pub fn slot_withdrawing(
    view: &ServiceSlot<impl AsRef<[PermanentRun]>>,
    replica: u16,
) -> Option<bool> {
    let deleting = view.state == PermanentState::Deleting;
    let scaling_down = view.retiring(replica);
    if !scaling_down && !view.standin && replica >= view.replicas {
        return None;
    }
    if view.state != PermanentState::Desired && !deleting {
        return None;
    }
    Some(deleting || scaling_down || (view.standin && view.withdrawn))
}

/// Whether `permit`'s execution is done and its host can be handed the
/// permit back for cleanup: a retired run with its absence proven, a run
/// whose container exited with no hold pending, or a permit that was never
/// dispatched and is being deleted, scaled down, withdrawn, drained or replaced.
///
/// This is a pre-filter on the committed view. The transaction-time check in
/// `apply/container/placement.rs`, which reads the `RemoteProgress` receipts,
/// stays authoritative: an offer the planner sends too early is refused
/// there and tried again on a later pass.
fn cleanup_ready(view: &ServiceSlot<impl AsRef<[PermanentRun]>>, permit: ReportPermit) -> bool {
    let deleting = view.state == PermanentState::Deleting;
    view.runs.as_ref().iter().any(|run| {
        // The view is one slot's, so a run's replica is the visited one.
        let scaling_down = view.retiring(run.work.replica);
        run.work.permit == permit
            && ((run.retiring
                && run.hold.is_none()
                && run.resolution == Some(PermanentResolution::Absent))
                || run.sample.is_some_and(|sample| {
                    matches!(
                        sample.state,
                        PermanentObservationState::Exited {
                            container: Some(_),
                            pending_hold: None,
                            ..
                        }
                    )
                })
                || ((deleting
                    || scaling_down
                    || view.withdrawn
                    || view.drained
                    || permit.generation < view.generation)
                    && run.first_dispatch.is_none()
                    && run.sample.is_none()
                    && run.hold.is_none()))
    })
}

pub fn plan_visit(
    view: &ServiceSlot<impl AsRef<[PermanentRun]>>,
    placement: Option<&VisitPlacement>,
    replica: u16,
) -> VisitAction {
    let Some(withdrawing) = slot_withdrawing(view, replica) else {
        return match placement {
            _ if replica != IMAGE_LOOKUP_SLOT
                || !view.resolves_images
                || view.state != PermanentState::Desired =>
            {
                VisitAction::Done
            }
            None => VisitAction::ReadPlacement,
            Some(placement) if placement.images_pinned => VisitAction::Done,
            Some(placement) => VisitAction::ResolveImages {
                registry_allowed: placement.registry_allowed,
            },
        };
    };
    if withdrawing {
        // Renewal is withdrawn. A possibly running permit waits for
        // the host's ordered report before reconciliation can release it.
        return match view.permit {
            Some(permit) if cleanup_ready(view, permit) => VisitAction::CleanupOffer {
                permit,
                withdrawing,
            },
            Some(_) => VisitAction::AwaitReport,
            // The span contracts from the highest replica down.
            None if view.retiring_replica == Some(replica)
                || view.standin
                || view.reservation.is_some()
                || replica + 1 == view.replicas =>
            {
                VisitAction::Release { withdrawing }
            }
            None => VisitAction::Done,
        };
    }
    if let Some(permit) = view.permit {
        if cleanup_ready(view, permit) {
            return VisitAction::CleanupOffer {
                permit,
                withdrawing,
            };
        }
        return VisitAction::AwaitReport;
    }
    // An older generation's reservation, one on a host this copy must
    // leave, or one the restart policy leaves unused, goes back to the host's budget
    // once the old permit is cleaned up. A timed back-off keeps its
    // reservation for the restart.
    if view
        .reservation
        .is_some_and(|held| held.generation < view.generation)
        || (view.reservation.is_some()
            && (view.withdrawn || (view.restart_blocked && !view.restart_reserved)))
    {
        return VisitAction::Release { withdrawing };
    }
    if view.stranded {
        // Control withdraws an extra copy itself.
        return if view.standin {
            VisitAction::Done
        } else {
            VisitAction::Replace
        };
    }
    if view.restart_blocked {
        return VisitAction::Done;
    }
    let Some(placement) = placement else {
        return VisitAction::ReadPlacement;
    };
    let generation = view.generation;
    if !placement.images_pinned {
        // Other replicas use the same committed pin.
        if view.resolves_images {
            return VisitAction::ResolveImages {
                registry_allowed: placement.registry_allowed,
            };
        }
        return VisitAction::Done;
    }
    if let Some(reservation) = view
        .reservation
        .filter(|reservation| reservation.generation == generation)
    {
        VisitAction::StartOffer {
            node: reservation.node,
        }
    } else if let PlacementDecision::Place {
        node,
        expected_revision,
        ..
    } = placement.decision
    {
        VisitAction::Reserve {
            node,
            ledger_revision: expected_revision,
        }
    } else {
        VisitAction::Done
    }
}

/// What the permit of a slot left on a node that can never report it again,
/// because the node was removed or has enrolled anew since. A node that is
/// only silent leaves none.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LostPermit {
    pub permit: ReportPermit,
    /// The execution whose lease is still on record.
    pub execution: Option<Uuid>,
    /// The copy of a volume on that node is still attached to the permit. Only
    /// an operator gives up a copy.
    pub attached: bool,
}

/// The one step that settles a slot whose permit was lost with its node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LostAction {
    /// Commit that the permit can run nothing any more, then give the slot's
    /// room on `node` back.
    Release { node: NodeActor },
    /// Forget the permit of an extra copy, which has given its room back.
    Forget,
    /// Forget the permit of a copy that is still wanted and has given its room
    /// back, so that it starts on another node.
    Replace,
    /// End the highest slot of a service that was scaled down or stopped.
    FinishScaleDown,
    /// Remove the deleted service.
    ConfirmRemoval,
    /// Another slot or an operator goes first.
    Wait,
}

/// What to do with a slot that lost its permit with its node. A copy that the
/// service still wants then starts on another node. Only for a caller that has
/// waited until every lease the node could still hold has ended: losing the
/// node does not stop its containers.
pub fn plan_lost(
    view: &ServiceSlot<impl AsRef<[PermanentRun]>>,
    lost: &LostPermit,
    replica: u16,
) -> LostAction {
    let Some(withdrawing) = slot_withdrawing(view, replica) else {
        return LostAction::Wait;
    };
    // Control withdraws an extra copy itself, and covers the service again.
    let needed = view.standin && !withdrawing;
    if needed || view.permit != Some(lost.permit) || lost.attached {
        return LostAction::Wait;
    }
    if let Some(reservation) = view.reservation {
        return LostAction::Release {
            node: reservation.node,
        };
    }
    if view.standin {
        LostAction::Forget
    } else if !withdrawing {
        LostAction::Replace
    } else if view.retiring_replica == Some(replica) {
        LostAction::FinishScaleDown
    } else if view.state == PermanentState::Deleting && replica + 1 == view.replicas {
        LostAction::ConfirmRemoval
    } else {
        LostAction::Wait
    }
}

#[cfg(test)]
mod tests;
