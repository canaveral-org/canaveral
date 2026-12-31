use crate::permanent::PermanentExecution;
use canaveral_domain_cluster::PermanentRun;
use canaveral_domain_container::{self as owner, ServiceSlot};
use canaveral_domain_foundation::PermanentKind;
pub use owner::{LostAction, LostPermit, VisitAction, VisitPlacement};

fn slot(view: &PermanentExecution) -> ServiceSlot<&[PermanentRun]> {
    ServiceSlot {
        state: view.resource.state,
        generation: view.resource.generation,
        replicas: view.resource.visited_slots(),
        retiring_replica: view.retiring_replica,
        standin: view.standin,
        withdrawn: view.withdrawn,
        drained: view.drained,
        stopped: view.resource.spec.stopped(),
        permit: view.permit,
        reservation: view.reservation,
        stranded: view.stranded,
        runs: &view.runs,
        restart_blocked: view.restart_blocked,
        restart_reserved: view.restart_reserved,
        resolves_images: view.resolves_images,
    }
}

pub fn slot_withdrawing(view: &PermanentExecution, replica: u16) -> Option<bool> {
    owner::slot_withdrawing(&slot(view), replica)
}

pub fn plan_visit(
    view: &PermanentExecution,
    placement: Option<&VisitPlacement>,
    replica: u16,
) -> VisitAction {
    match owner::plan_visit(&slot(view), placement, replica) {
        VisitAction::StartOffer { .. } if view.runtime_missing => VisitAction::Done,
        action => action,
    }
}

pub fn plan_lost(view: &PermanentExecution, lost: &LostPermit, replica: u16) -> LostAction {
    let service = view.resource.spec.kind() == PermanentKind::Service;
    if !service && slot_withdrawing(view, replica) != Some(true) {
        // The disk of a VM is on its node, so a wanted one waits.
        return LostAction::Wait;
    }
    owner::plan_lost(&slot(view), lost, replica)
}
