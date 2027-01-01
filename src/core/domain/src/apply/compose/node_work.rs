//! What one machine holds, before something is taken from it.

use super::work_queue::{Ranks, Sight, running};
use super::*;
use canaveral_domain_cluster::HeldWork;

/// Every reservation of the machine, also one that only keeps a place for a
/// stopped app or virtual machine.
pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    node_id: Uuid,
) -> Decision<HeldWork> {
    check(
        reader,
        identity,
        route(OperationId::SetNodeRuntimes).action(),
        Target::Installation,
    )?;
    let Resource::Node(node) = required(reader, obj(Collection::Nodes, node_id))? else {
        return Err(StoreError::Corrupt.into());
    };
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node_id)?;
    let mut sight = Sight::new(reader, identity);
    let mut ranks = Ranks::new(reader)?;
    let mut work = Vec::new();
    for (&workload, reservation) in &ledger.reservations {
        if let Some(known) = running(&mut ranks, workload, reservation.resources)? {
            work.push(sight.shown(&known)?);
        }
    }
    Ok(HeldWork {
        // Without a role it takes no work either, and nobody can drain it.
        draining: node.cluster.placement.draining || node.cluster.roles.host.is_empty(),
        work,
    })
}
