//! Selection against the same ledger that will admit the waiting work.

use super::*;
use std::cmp::Reverse;

const MAX_REQUESTS_PER_LEVEL: usize = 64;
pub(in crate::apply) const MAX_TRIALS: usize = 16_384;

pub(in crate::apply) struct Scheduled {
    pub(super) trigger: EphemeralPreemption,
    pub(in crate::apply) node: Uuid,
    pub(super) victims: Vec<EphemeralRequest>,
    pub(super) stops: Vec<PermanentReservation>,
}

pub(super) struct Schedule {
    pub(super) selected: Option<Scheduled>,
    pub(super) search_limits: Vec<(Object, bool)>,
}

pub(super) fn schedule(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<Schedule> {
    if offers.is_empty() || waiting(reader)? == 0 {
        return Ok(Schedule {
            selected: None,
            search_limits: Vec::new(),
        });
    }
    let direct = choose_offered(reader, at, offers)?;
    let nodes = queue::nodes(reader)?;
    let work = OfferedSearch::new(
        reader,
        at,
        offers,
        &nodes,
        mutation::levels::levels(reader)?,
    )?;
    let direct_rank = direct
        .map(|next| {
            let value = lifecycle::live(reader, next.project, next.request_id, next.generation)?;
            let maximum = mutation::levels::project_maximum(reader, value.project)?;
            Ok::<_, Failure>(level_rank(&work.levels, &value.spec, maximum))
        })
        .transpose()?;
    let mut notes = Vec::new();
    for (entry, allowance) in work.requests() {
        let value = &entry.request;
        if direct_rank.is_some_and(|rank| rank < entry.rank)
            || direct.is_some_and(|direct| {
                (direct.project, direct.request_id, direct.generation)
                    == (value.project, value.id, value.generation)
            })
        {
            break;
        }
        let Some(result) = work.search(reader, entry, allowance, None)? else {
            continue;
        };
        let object = request_object(value.project, value.id);
        if search_limited(reader, object)? != result.search.exhausted {
            notes.push((object, result.search.exhausted));
        }
        if result.selected.is_some() {
            return Ok(Schedule {
                selected: result.selected,
                search_limits: notes,
            });
        }
    }
    Ok(Schedule {
        selected: None,
        search_limits: notes,
    })
}

struct OfferedSearch<'a> {
    at: Timestamp,
    notice_by: Timestamp,
    offers: queue::Offers<'a>,
    nodes: &'a queue::Nodes,
    levels: PriorityLevels,
    kept: Option<queue::Kept>,
    line: Vec<queue::InLine>,
}

struct Searched {
    selected: Option<Scheduled>,
    search: Search,
    resume_yields: bool,
}

impl<'a> OfferedSearch<'a> {
    fn new(
        reader: &impl Reader,
        at: Timestamp,
        offers: &'a [EphemeralOffer],
        nodes: &'a queue::Nodes,
        levels: PriorityLevels,
    ) -> Decision<Self> {
        let offers = queue::Offers(Some(offers));
        let kept = queue::offered_kept(reader, at, nodes, offers)?;
        let line = queue::interruption_line(reader, at, MAX_REQUESTS_PER_LEVEL)?;
        Ok(Self {
            at,
            notice_by: notice_deadline(at)?,
            offers,
            nodes,
            levels,
            kept,
            line,
        })
    }

    /// Divide the total among levels with eligible requests. Both callers
    /// use the entire search window to decide each request's allowance.
    fn requests(&self) -> impl Iterator<Item = (&queue::InLine, usize)> {
        let levels = self.line.chunk_by(|a, b| a.rank == b.rank);
        let eligible = move |entry: &queue::InLine| {
            !entry.limited && entry.request.spec.queue_deadline > self.notice_by
        };
        let represented = levels
            .clone()
            .filter(|level| level.iter().any(eligible))
            .count();
        let per_level = MAX_TRIALS / represented.max(1);
        levels.flat_map(move |level| {
            let peers = level.iter().filter(|entry| eligible(entry)).count();
            let allowance = per_level / peers.max(1);
            level
                .iter()
                .map(move |entry| (entry, if eligible(entry) { allowance } else { 0 }))
        })
    }

    fn search(
        &self,
        reader: &impl Reader,
        entry: &queue::InLine,
        allowance: usize,
        resuming_on: Option<Uuid>,
    ) -> Decision<Option<Searched>> {
        if allowance == 0 {
            return Ok(None);
        }
        let value = &entry.request;
        let object = request_object(value.project, value.id);
        if let Some(reference) = records::get(reader, &TriggerKey::new(object))? {
            if resolve_hold(reader, reference, self.at)?.is_some() {
                return Ok(None);
            }
        }
        let trigger = EphemeralPreemption::HigherPriority {
            project: value.project,
            request_id: value.id,
            generation: value.generation,
        };
        let placement = value.spec.placement(value.project);
        let mut search = Search::new(allowance);
        let mut selected: Option<Scheduled> = None;
        let mut fits_on_resume_host = false;
        let mut returning_on_resume_host = false;
        for (node, ledger) in self.nodes {
            if search.exhausted {
                break;
            }
            if stored_hold(reader, node.id)?.is_some()
                || !self.offers.include(node, value)
                || self
                    .kept
                    .as_ref()
                    .is_some_and(|kept| kept.excludes(node.id, value, entry.rank))
            {
                continue;
            }
            let resuming_here = resuming_on == Some(node.id);
            let host = PlacementNode { node, ledger };
            match on_host(
                reader,
                self.at,
                &self.levels,
                entry.rank,
                host,
                &placement,
                None,
                &mut search,
            )? {
                Room::AfterInterruption(victims) => {
                    fits_on_resume_host |= resuming_here;
                    if selected
                        .as_ref()
                        .is_none_or(|best| (victims.len(), node.id) < (best.count(), best.node))
                    {
                        selected = Some(Scheduled::new(trigger.clone(), node.id, victims));
                    }
                }
                Room::Now | Room::Returning => returning_on_resume_host |= resuming_here,
                Room::Blocked => {}
            }
        }
        Ok(Some(Searched {
            selected: selected.filter(|_| !search.exhausted),
            resume_yields: returning_on_resume_host || (fits_on_resume_host && !search.exhausted),
            search,
        }))
    }
}

pub(in crate::apply) fn offered(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<bool> {
    let schedule = schedule(reader, at, offers)?;
    Ok(schedule.selected.is_some() || !schedule.search_limits.is_empty())
}

pub(in crate::apply) fn search_limited(
    reader: &impl Reader,
    request: Object,
) -> StorageResult<bool> {
    match reader.get(&RecordKey::PrioritySearchLimit(request))? {
        Some(Record::PrioritySearchLimit) => Ok(true),
        None => Ok(false),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn mark_search_limit(plan: &mut Plan, request: Object, limited: bool) {
    let record = if limited {
        Record::PrioritySearchLimit
    } else {
        Record::Pruned
    };
    plan.put(RecordKey::PrioritySearchLimit(request), record);
}

/// A system-paused sandbox yields to higher work that can use its host,
/// including work that still needs a permitted interruption to fit.
pub(super) fn offered_before_resume(
    reader: &impl Reader,
    resumed: &EphemeralRequest,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<bool> {
    let actor = resumed.lease.ok_or(StoreError::Corrupt)?.node;
    if !offers.iter().any(|offer| offer.node == actor) {
        return Ok(false);
    }
    let nodes = queue::nodes(reader)?;
    let Some((node, ledger)) = nodes.iter().find(|(node, _)| {
        node.id == actor.node_id && node.cluster.incarnation == actor.incarnation
    }) else {
        return Ok(false);
    };
    let levels = mutation::levels::levels(reader)?;
    let maximum = mutation::levels::project_maximum(reader, resumed.project)?;
    let rank = level_rank(&levels, &resumed.spec, maximum);
    if rank == 0 {
        return Ok(false);
    }
    let mut remaining = MAX_TRIALS;
    if waiting(reader)? != 0 {
        if let Some(next) = queue::choose_offered_on(reader, at, offers, node.id)? {
            let next = lifecycle::live(reader, next.project, next.request_id, next.generation)?;
            let maximum = mutation::levels::project_maximum(reader, next.project)?;
            if level_rank(&levels, &next.spec, maximum) < rank {
                return Ok(true);
            }
        }
        let work = OfferedSearch::new(reader, at, offers, &nodes, levels)?;
        for (entry, allowance) in work.requests().take_while(|(entry, _)| entry.rank < rank) {
            if let Some(result) = work.search(reader, entry, allowance, Some(node.id))? {
                if result.resume_yields {
                    return Ok(true);
                }
                remaining -= result.search.trials;
            }
        }
    }
    let host = PlacementNode { node, ledger };
    compose::permanent_before_resume(reader, host, at, rank, &mut Search::new(remaining))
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
            let rank = level_rank(&levels, &target.spec, maximum);
            if queue::choose_offered_for(reader, at, &target, rank, &hold.offers, node)? {
                return Ok(false);
            }
            (target.spec.placement(*project), rank)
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
            let slot = permanent::slot_resource(reader, *object, &value, *replica)?;
            if slot.generation != *generation
                || value.state != PermanentState::Desired
                || slot.spec.stopped()
                || !compose::work_queue::priority_copy(reader, *object, &value, *replica)?
                || !container::moves::wanted(reader, *object, &value, *replica)?
                || mutation::assignment_reserved(reader, permanent_assignment(*object, *replica))?
            {
                return Ok(false);
            }
            if compose::permanent_fits_elsewhere(reader, &slot, *replica, at, node)? {
                return Ok(false);
            }
            let rank = crate::apply::compose::Ranks::new(reader)?.permanent(&slot)?;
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
    let slot = if let EphemeralPreemption::PermanentPriority {
        object, replica, ..
    } = &hold.trigger
    {
        Some((*object, permanent_assignment(*object, *replica)))
    } else {
        None
    };
    // Account for capacity already on its way back, including pauses
    // committed for a request that no longer owns a hold.
    let reservations: Vec<_> = ledger.reservations.keys().copied().collect();
    for id in reservations {
        if let Some(value) = assigned(reader, id)? {
            if let Some(action) = releasing_ephemeral(&value, at) {
                replace_reservation(&mut ledger, id, action);
            }
        } else if let Some(slot) = mutation::replacement_reservation(reader, id)? {
            if stopped(reader, slot.object, slot.replica)?.is_some() {
                ledger.reservations.remove(&id);
            }
        }
    }

    let mut original = Vec::new();
    let mut disk = 0;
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
        disk += replace_reservation(&mut ledger, lease.id, action);
    }

    let fits =
        |ledger: &CapacityLedger| fits_after_interruption(reader, &node, ledger, &request, slot);
    if disk > pause_disk_remaining(reader, &node, CommandRules::PriorityPreemption)?
        || !fits(&ledger)?
    {
        return Ok(false);
    }
    // A strict subset may now suffice, for example after an unrelated
    // reservation was returned. Withdraw and let the scheduler select again.
    for (id, reservation) in original {
        let previous = ledger.reservations.insert(id, reservation);
        if fits(&ledger)? {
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

fn releasing_ephemeral(value: &EphemeralRequest, at: Timestamp) -> Option<Action> {
    if matches!(
        value.state,
        EphemeralState::Pausing | EphemeralState::Preempted
    ) && value
        .lease
        .is_some_and(|lease| lease.priority_interrupted && !lease.fenced && at < lease.deadline)
    {
        return action(value.spec.kind).map(|(_, action)| action);
    }
    None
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

pub(in crate::apply) struct Search {
    limit: usize,
    trials: usize,
    pub(in crate::apply) exhausted: bool,
}

impl Search {
    pub(in crate::apply) fn new(limit: usize) -> Self {
        Self {
            limit,
            trials: 0,
            exhausted: false,
        }
    }

    fn try_combination(&mut self) -> bool {
        if self.trials == self.limit {
            self.exhausted = true;
            return false;
        }
        self.trials += 1;
        true
    }
}

struct Group {
    reservation: crate::cluster::ReservationRequest,
    frees_executor_slot: bool,
    candidates: Vec<Candidate>,
}

fn equivalent_groups(
    reader: &impl Reader,
    candidates: Vec<Candidate>,
    ledger: &CapacityLedger,
    count_executor: bool,
) -> StorageResult<Vec<Group>> {
    let mut groups: Vec<Group> = Vec::new();
    for candidate in candidates {
        let mut reservation = ledger.reservations[&candidate.id].clone();
        let frees_executor_slot = count_executor
            && container::placement::reservation_uses_executor(reader, &reservation)?;
        // Allocation considers the reservation's shape and its charges. It
        // does not distinguish the owner or ID of two equal reservations.
        reservation.workload_id = Uuid::nil();
        reservation.organisation_id = None;
        let equivalent = groups.iter_mut().find(|group| {
            group.reservation == reservation
                && group.candidates[0].rank == candidate.rank
                && group.candidates[0].action == candidate.action
                && group.frees_executor_slot == frees_executor_slot
        });
        if let Some(group) = equivalent {
            group.candidates.push(candidate);
        } else {
            groups.push(Group {
                reservation,
                frees_executor_slot,
                candidates: vec![candidate],
            });
        }
    }
    Ok(groups)
}

fn combinations<'a>(
    groups: &'a [Group],
    remaining: usize,
    capacity: usize,
    chosen: &mut Vec<&'a Candidate>,
    accept: &mut impl FnMut(&[&Candidate], &mut Search) -> StorageResult<bool>,
    search: &mut Search,
) -> StorageResult<bool> {
    if search.exhausted || remaining > capacity {
        return Ok(false);
    }
    if remaining == 0 {
        return accept(chosen, search);
    }
    let Some((group, rest)) = groups.split_first() else {
        return Ok(false);
    };
    let following = capacity - group.candidates.len();
    let first = remaining.saturating_sub(following);
    let last = remaining.min(group.candidates.len());
    let prefix = chosen.len();
    for count in (first..=last).rev() {
        chosen.extend(group.candidates.iter().take(count));
        if combinations(rest, remaining - count, following, chosen, accept, search)? {
            return Ok(true);
        }
        chosen.truncate(prefix);
        if search.exhausted {
            break;
        }
    }
    Ok(false)
}

/// Keep disk reservations and row counts while simulating a pause. A stop
/// releases its reservation only when its host confirms it has finished.
pub(in crate::apply) enum Room {
    Now,
    Returning,
    AfterInterruption(Vec<Displaced>),
    Blocked,
}

impl Room {
    pub(in crate::apply) fn can_start(&self) -> bool {
        !matches!(self, Self::Blocked)
    }
}

fn fits_after_interruption(
    reader: &impl Reader,
    node: &Node,
    ledger: &CapacityLedger,
    request: &PlacementRequest,
    slot: Option<(Object, Uuid)>,
) -> StorageResult<bool> {
    if crate::cluster::allocation(request, PlacementNode { node, ledger }).is_err() {
        return Ok(false);
    }
    if let Some((object, assignment)) = slot {
        return container::placement::has_executor_slot(
            reader,
            ledger,
            request,
            Some(object),
            assignment,
        );
    }
    Ok(true)
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
pub(in crate::apply) fn on_host(
    reader: &impl Reader,
    at: Timestamp,
    levels: &PriorityLevels,
    rank: usize,
    host: PlacementNode<'_>,
    request: &PlacementRequest,
    slot: Option<(Object, Uuid)>,
    search: &mut Search,
) -> Decision<Room> {
    let fits =
        |ledger: &CapacityLedger| fits_after_interruption(reader, host.node, ledger, request, slot);
    let has_resources = crate::cluster::allocation(request, host).is_ok();
    if has_resources && fits(host.ledger)? {
        return Ok(Room::Now);
    }
    let notice_by = notice_deadline(at)?;
    let mut candidates = Vec::new();
    let mut arriving = host.ledger.clone();
    let mut ranks = crate::apply::compose::Ranks::new(reader)?;
    for &id in host.ledger.reservations.keys() {
        let candidate = if let Some(value) = assigned(reader, id)? {
            let Some((kind, action)) = action(value.spec.kind) else {
                continue;
            };
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            if let Some(action) = releasing_ephemeral(&value, at) {
                replace_reservation(&mut arriving, id, action);
                continue;
            }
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
            if stopped(reader, slot.object, slot.replica)?.is_some() {
                arriving.reservations.remove(&id);
                continue;
            }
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
    if fits(&arriving)? {
        return Ok(Room::Returning);
    }
    // Executor capacity alone does not initiate a new interruption.
    if has_resources {
        return Ok(Room::Blocked);
    }
    let mut cleared = arriving.clone();
    for candidate in &candidates {
        candidate.replace(&mut cleared);
    }
    if !fits(&cleared)? {
        return Ok(Room::Blocked);
    }
    let remaining_disk = pause_disk_remaining(reader, host.node, CommandRules::PriorityPreemption)?;
    let count = candidates.len();
    let count_executor = match slot {
        Some((object, _)) => {
            container::placement::needs_executor_slot(reader, request, Some(object))?
        }
        None => false,
    };
    let groups = equivalent_groups(reader, candidates, host.ledger, count_executor)?;
    let mut chosen = Vec::new();
    let mut accept = |set: &[&Candidate], search: &mut Search| {
        if !search.try_combination() {
            return Ok(false);
        }
        let mut ledger = arriving.clone();
        let disk = set
            .iter()
            .map(|candidate| candidate.replace(&mut ledger))
            .sum::<u128>();
        if disk > remaining_disk {
            return Ok(false);
        }
        fits(&ledger)
    };
    for needed in 1..=count {
        if combinations(&groups, needed, count, &mut chosen, &mut accept, search)? {
            return Ok(Room::AfterInterruption(
                chosen
                    .into_iter()
                    .map(|candidate| candidate.value.clone())
                    .collect(),
            ));
        }
        if search.exhausted {
            break;
        }
    }
    Ok(Room::Blocked)
}
