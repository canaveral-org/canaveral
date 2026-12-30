//! Whether each machine can go down now, and whether it is back afterwards.
//! It reads each owner's own rules and explains them. It changes nothing.

use super::work_queue::{permanent_work, running, Ranks, Sight};
use super::*;
use crate::apply::container::{moves, placement, readiness};
use crate::apply::network::Gate;
use canaveral_domain_cluster::{
    allocation, Leaving, LeavingWork, MaintenanceBlockReason, MaintenanceBlocker, NodeMaintenance,
    NodeMaintenanceReport, NodeSoftware, PlacementNode, Presence, WorkRef,
};
use canaveral_domain_container::SERVICE_OBSERVATION_STALE_SECONDS;
use std::collections::BTreeMap;

/// How long after its start a host's containers can still look ready from
/// before: the last committed report lapses, and before that the receipt it
/// was made from, which is good for three seconds.
const SETTLE_SECONDS: Timestamp = SERVICE_OBSERVATION_STALE_SECONDS + 5;

/// A copy of an app that should serve and does not.
struct NotReady {
    node: Option<Uuid>,
    /// Where an extra copy serves in its place. It concerns only that
    /// machine: everywhere else nothing is missing.
    extra: Option<Uuid>,
    work: WorkRef,
}

pub(in crate::apply) fn read(
    reader: &impl Reader,
    identity: Identity,
    observed_at: Timestamp,
) -> Decision<NodeMaintenanceReport> {
    check(
        reader,
        identity,
        route(OperationId::GetNodeMaintenance).action(),
        Target::Installation,
    )?;
    let (_, nodes) = cluster_nodes(reader)?;
    let mut hosts = Vec::new();
    for node in nodes {
        if node.cluster.state == NodeState::Active {
            let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
            hosts.push((node, ledger));
        }
    }
    hosts.sort_by(|(a, _), (b, _)| {
        (!a.cluster.roles.control, &a.name, a.id).cmp(&(!b.cluster.roles.control, &b.name, b.id))
    });
    let mut sight = Sight::new(reader, identity);
    let mut ranks = Ranks::new(reader)?;
    let not_ready = not_ready(reader, &mut sight, &mut ranks)?;
    let mut nodes = Vec::new();
    for (node, _) in &hosts {
        let software = NodeSoftware::from_features(&node.inventory.features);
        nodes.push(NodeMaintenance {
            node_id: node.id,
            name: node.name.clone(),
            control: node.cluster.roles.control,
            host: !node.cluster.roles.host.is_empty(),
            draining: node.cluster.placement.draining,
            not_back: presence(reader, node, &software)?.missing(observed_at, SETTLE_SECONDS),
            software,
            starting: not_ready
                .iter()
                .filter(|copy| copy.node == Some(node.id))
                .map(|copy| copy.work.clone())
                .collect(),
            blockers: Vec::new(),
            leaving: Vec::new(),
            pauses_control: false,
        });
    }
    let others = blockers(&nodes, &not_ready);
    for (index, (node, _)) in hosts.iter().enumerate() {
        let (leaving, no_room) = leaving(reader, &mut sight, &mut ranks, &hosts, index)?;
        let entry = &mut nodes[index];
        (entry.blockers, entry.pauses_control) = others[&node.id].clone();
        entry
            .blockers
            .extend(no_room.into_iter().map(|work| MaintenanceBlocker {
                reason: MaintenanceBlockReason::NoRoom,
                node_id: None,
                work: Some(work),
            }));
        entry.leaving = leaving;
    }
    Ok(NodeMaintenanceReport { items: nodes })
}

fn presence(reader: &impl Reader, node: &Node, software: &NodeSoftware) -> Decision<Presence> {
    let actor = NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    };
    // A worker's contact carries the time of the control node that heard it.
    // Only a machine that runs work has a new one with each report. A control
    // machine is back once its own copy of the state keeps up, whichever
    // control node wrote its report down. An old contact from before a change
    // of roles says nothing about either.
    let roles = &node.cluster.roles;
    let contact = if roles.control {
        software
            .daemon
            .as_ref()
            .and_then(|daemon| daemon.state_read_at)
    } else if roles.host.is_empty() {
        None
    } else {
        crate::cluster_records::host_contact::read(&OwnerView::reader(reader), actor)?
            .and_then(|contact| contact.last_report_at)
    };
    Ok(Presence {
        fenced: node.cluster.placement.fenced,
        healthy: node
            .inventory
            .health
            .as_ref()
            .is_none_or(|health| health.healthy),
        last_report_at: contact.unwrap_or(node.inventory.reported_at),
        started_at: [&software.daemon, &software.executor]
            .into_iter()
            .flatten()
            .map(|program| program.started_at)
            .max(),
    })
}

/// Every wanted copy of an app that does not serve. A copy that ended for
/// good is left out, and so is one that was told to leave its machine or
/// waits until the machine with its data takes work again.
fn not_ready<R: Reader>(
    reader: &R,
    sight: &mut Sight<'_, R>,
    ranks: &mut Ranks<'_, R>,
) -> Decision<Vec<NotReady>> {
    let clock = maintenance::clock(reader)?.at;
    let mut found = Vec::new();
    let mut after = None;
    loop {
        let rows = reader.objects(Collection::PermanentReconcile, after, 128)?;
        let Some((last, _)) = rows.last() else {
            return Ok(found);
        };
        after = Some(last.id);
        for (_, record) in rows {
            let value = match record {
                Record::Resource(Resource::Permanent(value)) => *value,
                Record::PermanentObject(object) => permanent::row(reader, object)?,
                _ => return Err(StoreError::Corrupt.into()),
            };
            if value.state != PermanentState::Desired || value.spec.kind() != PermanentKind::Service
            {
                continue;
            }
            let object = permanent::resource_object(&value);
            let moves = moves::moves(reader, object)?;
            for replica in 0..value.spec.replica_count() {
                let slot = permanent::slot_resource(reader, object, &value, replica)?;
                if permanent::restart_suppressed(reader, object, replica, slot.generation)?
                    || moves::slot(reader, object, &value, replica)?.withdrawn
                    || readiness::ready(reader, object, replica, clock)?.is_some()
                    || placement::waits_for_drained_host(reader, object, &value, replica)?
                {
                    continue;
                }
                let workload = permanent_assignment(object, replica);
                let rank = ranks.permanent(&value)?;
                let known = permanent_work(
                    &slot,
                    replica,
                    slot.spec.replica_resources(),
                    ranks.shown(rank),
                );
                let extra = moves
                    .standins
                    .iter()
                    .find(|(_, copy)| copy.home == replica)
                    .map(|(slot, _)| *slot);
                let extra = match extra {
                    Some(slot) if readiness::ready(reader, object, slot, clock)?.is_some() => {
                        mutation::replacement_reservation(
                            reader,
                            permanent_assignment(object, slot),
                        )?
                        .map(|held| held.node.node_id)
                    }
                    _ => None,
                };
                found.push(NotReady {
                    extra,
                    node: mutation::replacement_reservation(reader, workload)?
                        .map(|held| held.node.node_id),
                    work: sight.shown(&known)?,
                });
            }
        }
    }
}

/// What outside each machine stops it from going down, and whether going
/// down pauses the control role.
fn blockers(
    nodes: &[NodeMaintenance],
    not_ready: &[NotReady],
) -> BTreeMap<Uuid, (Vec<MaintenanceBlocker>, bool)> {
    let down = |node: &NodeMaintenance| !node.not_back.is_empty();
    let voters: Vec<_> = nodes.iter().filter(|node| node.control).collect();
    let majority = voters.len() / 2 + 1;
    nodes
        .iter()
        .map(|node| {
            let mut found = Vec::new();
            let others = || nodes.iter().filter(|other| other.node_id != node.node_id);
            for other in others() {
                for (stops, reason) in [
                    (down(other), MaintenanceBlockReason::OtherNodeDown),
                    (other.draining, MaintenanceBlockReason::OtherNodeDraining),
                ] {
                    if stops {
                        found.push(MaintenanceBlocker {
                            reason,
                            node_id: Some(other.node_id),
                            work: None,
                        });
                    }
                }
            }
            let left = others()
                .filter(|other| other.control && !down(other))
                .count();
            // One or two never leave a majority, whatever anyone waits for.
            let pauses = node.control && voters.len() <= 2;
            if node.control && !pauses && left < majority {
                found.push(MaintenanceBlocker {
                    reason: MaintenanceBlockReason::ControlMajority,
                    node_id: None,
                    work: None,
                });
            }
            found.extend(
                not_ready
                    .iter()
                    .filter(|copy| copy.node != Some(node.node_id))
                    .filter(|copy| copy.extra.is_none_or(|on| on == node.node_id))
                    .map(|copy| MaintenanceBlocker {
                        reason: MaintenanceBlockReason::AppNotReady,
                        node_id: copy.node,
                        work: Some(copy.work.clone()),
                    }),
            );
            (node.node_id, (found, pauses))
        })
        .collect()
}

/// What still runs on the machine at `index`, and the copies that would have
/// to move and find no room anywhere else.
fn leaving<R: Reader>(
    reader: &R,
    sight: &mut Sight<'_, R>,
    ranks: &mut Ranks<'_, R>,
    hosts: &[(Node, CapacityLedger)],
    index: usize,
) -> Decision<(Vec<LeavingWork>, Vec<WorkRef>)> {
    let (_, ledger) = &hosts[index];
    // The other machines fill up as this one empties.
    let mut others: Vec<_> = hosts
        .iter()
        .enumerate()
        .filter(|(other, _)| *other != index)
        .map(|(_, (node, ledger))| (node, ledger.clone()))
        .collect();
    let mut leaving = Vec::new();
    let mut no_room = Vec::new();
    for (&workload, reservation) in &ledger.reservations {
        let Some(known) = running(ranks, workload, reservation.resources)? else {
            continue;
        };
        let work = sight.shown(&known)?;
        if known.borrowed() {
            leaving.push(LeavingWork {
                work,
                how: Leaving::Ends,
                only_copy: true,
                until: known.until,
            });
            continue;
        }
        let Some(slot) = mutation::replacement_reservation(reader, workload)? else {
            return Err(StoreError::Corrupt.into());
        };
        let value = permanent::row(reader, slot.object)?;
        let told = moves::slot(reader, slot.object, &value, slot.replica)?;
        let started = permanent::report_permit(reader, slot.object, slot.replica)?
            .is_some_and(|permit| permit.node == slot.node);
        let stays = !value.spec.volume_ids().is_empty();
        // It stopped, and only its place is kept.
        if !started && (told.withdrawn || stays || value.spec.stopped()) {
            continue;
        }
        let how = match value.spec.kind() {
            PermanentKind::Vm => Leaving::Stops,
            _ if stays => Leaving::WaitsWithData,
            _ => Leaving::Moves,
        };
        let covered = moves::moves(reader, slot.object)?
            .standins
            .values()
            .any(|copy| copy.home == slot.replica);
        if how == Leaving::Moves
            && value.state == PermanentState::Desired
            && !(told.standin || told.withdrawn || covered)
            && !find_room(reader, &mut others, &value, workload, reservation)?
        {
            no_room.push(work.clone());
        }
        leaving.push(LeavingWork {
            work,
            how,
            only_copy: value.spec.replica_count() == 1,
            until: None,
        });
    }
    Ok((leaving, no_room))
}

/// Gives the copy a place on one of `others` and takes the room there, so
/// the next copy finds that much less.
fn find_room(
    reader: &impl Reader,
    others: &mut [(&Node, CapacityLedger)],
    value: &PermanentResource,
    workload: Uuid,
    reservation: &ReservationRequest,
) -> Decision<bool> {
    let clock = maintenance::clock(reader)?.at;
    for (node, ledger) in others {
        let Ok(request) = placement::host_request(
            reader,
            &environment::Holds,
            node,
            value,
            workload,
            None,
            clock,
            Gate::Committed,
            true,
        )?
        else {
            continue;
        };
        if allocation(&request, PlacementNode { node, ledger }).is_ok() {
            ledger.reservations.insert(workload, reservation.clone());
            return Ok(true);
        }
    }
    Ok(false)
}
