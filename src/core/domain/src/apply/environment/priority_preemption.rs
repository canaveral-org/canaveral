//! Selection against the same ledger that will admit the waiting work.

use super::*;
use std::cmp::Reverse;

const MAX_REQUESTS: usize = 64;
pub(in crate::apply) const MAX_TRIALS: usize = 16_384;

pub(in crate::apply) struct Scheduled {
    pub(super) trigger: EphemeralPreemption,
    pub(in crate::apply) node: Uuid,
    pub(super) victims: Vec<EphemeralRequest>,
    pub(super) stops: Vec<PermanentReservation>,
}

pub(super) fn schedule(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<Option<Scheduled>> {
    if offers.is_empty() || waiting(reader)? == 0 {
        return Ok(None);
    }
    let direct = choose_offered(reader, at, offers)?;
    let levels = mutation::levels::levels(reader)?;
    let nodes = queue::nodes(reader)?;
    let (line, _) = line(reader, None, at, MAX_REQUESTS)?;
    let notice_by = notice_deadline(at)?;
    let mut trials = 0;
    for entry in line {
        let value = entry.request;
        if direct.is_some_and(|direct| {
            (direct.project, direct.request_id, direct.generation)
                == (value.project, value.id, value.generation)
        }) {
            break;
        }
        let trigger = EphemeralPreemption::HigherPriority {
            project: value.project,
            request_id: value.id,
            generation: value.generation,
        };
        if entry.limited || value.spec.queue_deadline <= notice_by {
            continue;
        }
        if let Some(reference) = records::get(
            reader,
            &TriggerKey::new(request_object(value.project, value.id)),
        )? {
            if resolve_hold(reader, reference, at)?.is_some() {
                continue;
            }
        }
        let placement = value.spec.placement(value.project);
        let mut best: Option<Scheduled> = None;
        for (node, ledger) in &nodes {
            if trials >= MAX_TRIALS {
                return Ok(None);
            }
            if stored_hold(reader, node.id)?.is_some()
                || !offers.iter().any(|offer| {
                    offer.node.node_id == node.id
                        && offer.node.incarnation == node.cluster.incarnation
                        && offer.covers(value.project, &value.spec)
                })
            {
                continue;
            }
            let host = PlacementNode { node, ledger };
            let Some(victims) = on_host(
                reader,
                at,
                &levels,
                entry.rank,
                host,
                &placement,
                &mut trials,
            )?
            else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|best| (victims.len(), node.id) < (best.count(), best.node))
            {
                best = Some(Scheduled::new(trigger.clone(), node.id, victims));
            }
        }
        if trials > MAX_TRIALS {
            return Ok(None);
        }
        if best.is_some() {
            return Ok(best);
        }
    }
    Ok(None)
}

pub(in crate::apply) fn offered(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<bool> {
    Ok(schedule(reader, at, offers)?.is_some())
}

fn notice_deadline(at: Timestamp) -> Decision<Timestamp> {
    issuer_deadline(at, PREEMPTION_NOTICE_SECONDS).ok_or(ErrorCode::InvalidRequest.into())
}

/// Revalidate the whole noticed set before committing any interruption.
pub(super) fn still_needed(
    reader: &impl Reader,
    node: Uuid,
    victims: &[EphemeralRequest],
    hold: &Hold,
    at: Timestamp,
) -> Decision<bool> {
    let levels = mutation::levels::levels(reader)?;
    let (request, rank) = match &hold.trigger {
        EphemeralPreemption::HigherPriority {
            project,
            request_id,
            generation,
        } => {
            let Some(Resource::Ephemeral(target)) =
                object_resource(reader, request_object(*project, *request_id))?
            else {
                return Ok(false);
            };
            if target.generation != *generation
                || target.state != EphemeralState::Waiting
                || target.spec.queue_deadline <= at
                || !organisation(reader, project.organisation_id)?
                    .is_some_and(|org| org.state == OrganisationState::Active)
                || !load_scopes(reader, *project, &queue(reader)?)?
                    .iter()
                    .all(|scope| admission_fits(scope, &target))
            {
                return Ok(false);
            }
            let maximum = mutation::levels::project_maximum(reader, *project)?;
            (
                target.spec.placement(*project),
                level_rank(&levels, &target.spec, maximum),
            )
        }
        EphemeralPreemption::PermanentPriority {
            object,
            replica,
            generation,
            request,
        } => {
            let value = match permanent::row(reader, *object) {
                Ok(value) => value,
                Err(Failure::Rejected(ErrorCode::NotFound)) => return Ok(false),
                Err(error) => return Err(error),
            };
            if value.generation != *generation
                || value.state != PermanentState::Desired
                || value.spec.stopped()
                || !container::moves::wanted(reader, *object, &value, *replica)?
                || mutation::assignment_reserved(reader, permanent_assignment(*object, *replica))?
            {
                return Ok(false);
            }
            let rank = crate::apply::compose::work_queue::Ranks::new(reader)?.permanent(&value)?;
            (request.clone(), rank)
        }
        EphemeralPreemption::Failover { .. } => return Ok(false),
    };
    let actor = victims[0].lease.ok_or(StoreError::Corrupt)?.node;
    if actor.node_id != node {
        return Err(StoreError::Corrupt.into());
    }
    let node = match mutation::cluster_view::node_at(reader, actor) {
        Ok(node) => node,
        Err(Failure::Rejected(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut ledger = mutation::cluster_view::ledger(&scope::OwnerView::reader(reader), node.id)?;
    // The permanent stops in the same hold may still be releasing. Their
    // current reservation stays charged until the executor returns it.
    let mut releasing = Vec::new();
    for &id in ledger.reservations.keys() {
        if let Some(slot) = mutation::replacement_reservation(reader, id)? {
            if stopped(reader, slot.object, slot.replica)?.is_some() {
                releasing.push(id);
            }
        }
    }
    for id in releasing {
        ledger.reservations.remove(&id);
    }

    let mut original = Vec::new();
    for victim in victims {
        let Some((kind, action)) = action(victim.spec.kind) else {
            return Ok(false);
        };
        let maximum = mutation::levels::project_maximum(reader, victim.project)?;
        let victim_rank = level_rank(&levels, &victim.spec, maximum);
        let lease = victim.lease.ok_or(StoreError::Corrupt)?;
        if lease.node != actor
            || lease.fenced
            || lease.deadline <= at
            || !levels.may_displace(kind, victim_rank, rank)
        {
            return Ok(false);
        }
        let Some(reservation) = ledger.reservations.get(&lease.id).cloned() else {
            return Ok(false);
        };
        original.push((lease.id, reservation));
        replace_reservation(&mut ledger, lease.id, action);
    }

    let fits = |ledger: &CapacityLedger| {
        crate::cluster::allocation(
            &request,
            PlacementNode {
                node: &node,
                ledger,
            },
        )
        .is_ok()
    };
    if !fits(&ledger) {
        return Ok(false);
    }
    // A strict subset may now suffice, for example after an unrelated
    // reservation was returned. Withdraw and let the scheduler select again.
    for (id, reservation) in original {
        let previous = ledger.reservations.insert(id, reservation);
        if fits(&ledger) {
            return Ok(false);
        }
        match previous {
            Some(reservation) => ledger.reservations.insert(id, reservation),
            None => ledger.reservations.remove(&id),
        };
    }
    Ok(true)
}

/// A permanent slot stays withdrawn until this exact reservation is returned.
pub(in crate::apply) fn stopped(
    reader: &dyn Reader,
    object: Object,
    replica: u16,
) -> StorageResult<Option<(Version, Timestamp)>> {
    match reader.get(&RecordKey::PriorityStop(object, replica))? {
        Some(Record::PriorityStop { revision, since }) => Ok(Some((revision, since))),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

pub(in crate::apply) fn clear_stop(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> StorageResult<()> {
    if stopped(reader, object, replica)?.is_some() {
        plan.put(RecordKey::PriorityStop(object, replica), Record::Pruned);
    }
    Ok(())
}

pub(super) fn stop(
    plan: &mut Plan,
    reader: &impl Reader,
    slot: PermanentReservation,
    at: Timestamp,
) -> Decision<()> {
    let reserved = crate::cluster_records::slot_reservation(reader, slot.object, slot.replica)?;
    let revision = reserved.revision.ok_or(StoreError::Corrupt)?;
    plan.put(
        RecordKey::PriorityStop(slot.object, slot.replica),
        Record::PriorityStop {
            revision,
            since: at,
        },
    );
    Ok(())
}

pub(in crate::apply) fn node_held(reader: &impl Reader, node: Uuid) -> StorageResult<bool> {
    Ok(stored_hold(reader, node)?.is_some())
}

impl Scheduled {
    pub(in crate::apply) fn count(&self) -> usize {
        self.victims.len() + self.stops.len()
    }

    pub(in crate::apply) fn new(
        trigger: EphemeralPreemption,
        node: Uuid,
        selected: Vec<Displaced>,
    ) -> Self {
        let mut scheduled = Self {
            trigger,
            node,
            victims: Vec::new(),
            stops: Vec::new(),
        };
        for candidate in selected {
            match candidate {
                Displaced::Ephemeral(value) => scheduled.victims.push(*value),
                Displaced::Permanent(value) => scheduled.stops.push(value),
            }
        }
        scheduled
    }
}

#[derive(Clone)]
pub(in crate::apply) enum Displaced {
    Ephemeral(Box<EphemeralRequest>),
    Permanent(PermanentReservation),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Action {
    Pause,
    Stop,
}

fn action(kind: EphemeralKind) -> Option<(LevelKind, Action)> {
    match kind {
        EphemeralKind::LinuxSandbox => Some((LevelKind::Sandbox, Action::Pause)),
        EphemeralKind::MobileDevice => Some((LevelKind::Simulator, Action::Stop)),
        // No executor implements pause or cleanup for these kinds.
        EphemeralKind::Desktop | EphemeralKind::BrowserSession => None,
    }
}

struct Candidate {
    value: Displaced,
    id: Uuid,
    rank: usize,
    action: Action,
}

impl Candidate {
    fn replace(&self, ledger: &mut CapacityLedger) -> u128 {
        replace_reservation(ledger, self.id, self.action)
    }
}

fn replace_reservation(ledger: &mut CapacityLedger, id: Uuid, action: Action) -> u128 {
    match action {
        Action::Pause => {
            let reservation = ledger.reservations.get_mut(&id).expect("candidate exists");
            let disk = reservation.resources.disk_bytes;
            reservation.resources = Resources {
                disk_bytes: disk,
                ..Resources::default()
            };
            u128::from(disk)
        }
        Action::Stop => {
            ledger.reservations.remove(&id);
            0
        }
    }
}

/// Keep disk reservations and row counts while simulating a pause. A stop
/// releases its reservation only when its host confirms it has finished.
pub(in crate::apply) fn on_host(
    reader: &impl Reader,
    at: Timestamp,
    levels: &PriorityLevels,
    rank: usize,
    host: PlacementNode<'_>,
    request: &PlacementRequest,
    trials: &mut usize,
) -> Decision<Option<Vec<Displaced>>> {
    let fits = |ledger: &CapacityLedger| {
        crate::cluster::allocation(
            request,
            PlacementNode {
                node: host.node,
                ledger,
            },
        )
        .is_ok()
    };
    if fits(host.ledger) {
        return Ok(None);
    }
    let notice_by = notice_deadline(at)?;
    let mut candidates = Vec::new();
    let mut ranks = crate::apply::compose::work_queue::Ranks::new(reader)?;
    for &id in host.ledger.reservations.keys() {
        let candidate = if let Some(value) = assigned(reader, id)? {
            let Some((kind, action)) = action(value.spec.kind) else {
                continue;
            };
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            if value.state != EphemeralState::Ready || lease.fenced || lease.deadline <= notice_by {
                continue;
            }
            let maximum = mutation::levels::project_maximum(reader, value.project)?;
            let victim_rank = level_rank(levels, &value.spec, maximum);
            (
                kind,
                Candidate {
                    value: Displaced::Ephemeral(Box::new(value)),
                    id,
                    rank: victim_rank,
                    action,
                },
            )
        } else if let Some(slot) = mutation::replacement_reservation(reader, id)? {
            let value = match permanent::row(reader, slot.object) {
                Ok(value) => value,
                Err(Failure::Rejected(ErrorCode::NotFound)) => continue,
                Err(error) => return Err(error),
            };
            let moved = container::moves::slot(reader, slot.object, &value, slot.replica)?;
            if value.state != PermanentState::Desired
                || value.generation != slot.generation
                || value.spec.stopped()
                || moved.withdrawn
                || moved.standin
            {
                continue;
            }
            let victim_rank = ranks.permanent(&value)?;
            // Apps, databases and virtual machines all require Stop.
            let kind = if value.spec.kind() == PermanentKind::Vm {
                LevelKind::Vm
            } else {
                LevelKind::App
            };
            (
                kind,
                Candidate {
                    value: Displaced::Permanent(slot),
                    id,
                    rank: victim_rank,
                    action: Action::Stop,
                },
            )
        } else {
            continue;
        };
        let (kind, candidate) = candidate;
        if levels.may_displace(kind, candidate.rank, rank) {
            candidates.push(candidate);
        }
    }
    candidates.sort_unstable_by_key(|candidate| (Reverse(candidate.rank), candidate.id));
    let mut cleared = host.ledger.clone();
    for candidate in &candidates {
        candidate.replace(&mut cleared);
    }
    if !fits(&cleared) {
        return Ok(None);
    }
    let remaining_disk = pause_disk_remaining(reader, host.node, CommandRules::PriorityPreemption)?;
    for count in 1..=candidates.len() {
        let mut indices = (0..count).collect::<Vec<_>>();
        loop {
            *trials += 1;
            // Do not interrupt anyone if finding the smallest set would
            // exceed the work a scheduling command may do.
            if *trials > MAX_TRIALS {
                return Ok(None);
            }
            let mut ledger = host.ledger.clone();
            let disk = indices
                .iter()
                .map(|&index| candidates[index].replace(&mut ledger))
                .sum::<u128>();
            if disk <= remaining_disk && fits(&ledger) {
                return Ok(Some(
                    indices
                        .into_iter()
                        .map(|index| candidates[index].value.clone())
                        .collect(),
                ));
            }
            let Some(i) = (0..count)
                .rev()
                .find(|&i| indices[i] < candidates.len() - count + i)
            else {
                break;
            };
            for j in (i..count).rev() {
                indices[j] = indices[i] + 1 + j - i;
            }
        }
    }
    Ok(None)
}
