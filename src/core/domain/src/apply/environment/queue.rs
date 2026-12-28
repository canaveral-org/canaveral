use super::*;
use std::cmp::Reverse;
use std::collections::BTreeMap;

const PAGE: usize = 512;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    pub(in crate::apply::environment) sequence: u64,
    pub(in crate::apply::environment) waiting: u64,
    pub(in crate::apply::environment) floor: u64,
    pub(in crate::apply::environment) sweep_after: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Service {
    pub(in crate::apply::environment) active: Option<u64>,
    pub(in crate::apply::environment) work: u64,
    pub(in crate::apply::environment) turns: u64,
    pub(in crate::apply::environment) floor: u64,
}

pub(in crate::apply) fn queue(reader: &impl Reader) -> StorageResult<Queue> {
    Ok(records::get(reader, &QueueKey)?.unwrap_or_default())
}

/// How many requests wait in the queue, for the queue summary.
pub(in crate::apply) fn waiting(reader: &impl Reader) -> StorageResult<u64> {
    Ok(queue(reader)?.waiting)
}

#[cfg(test)]
impl Queue {
    /// Sets the counters a test seeds by hand.
    pub(in crate::apply) fn seed(&mut self, waiting: u64, sequence: u64) {
        self.waiting = waiting;
        self.sequence = sequence;
    }
}

#[cfg(test)]
impl Service {
    /// A scope's counters, as a test seeds them by hand.
    pub(in crate::apply) fn seeded(active: Option<u64>, work: u64, turns: u64, floor: u64) -> Self {
        Self {
            active,
            work,
            turns,
            floor,
        }
    }
}

pub(super) fn service(
    reader: &impl Reader,
    scope: EphemeralScope,
) -> StorageResult<Option<Service>> {
    records::get(reader, &ServiceKey::new(scope))
}

pub(super) fn request_object(project: ProjectScope, request_id: Uuid) -> Object {
    obj(Collection::Ephemeral { project }, request_id)
}

pub(super) fn waiting_key(sequence: u64) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(
        Collection::EphemeralWaiting,
        Uuid::from_u128(sequence.into()),
    )))
}

pub(in crate::apply) fn rank_key(scope: EphemeralScope, service: Service) -> Option<RecordKey> {
    let active = service.active?;
    let organisation_id = match scope {
        EphemeralScope::Organisation { .. } => None,
        EphemeralScope::Project { project } => Some(project.organisation_id),
    };
    Some(RecordKey::Subject(Subject::Object(obj(
        Collection::EphemeralRank { organisation_id },
        Uuid::from_u128((u128::from(service.work) << 64) | u128::from(active)),
    ))))
}

pub(in crate::apply) fn priority_key(
    project: ProjectScope,
    priority: u8,
    sequence: u64,
) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(
        Collection::EphemeralPriority { project, priority },
        Uuid::from_u128(sequence.into()),
    )))
}

pub(super) type Nodes = Vec<(Node, CapacityLedger)>;

pub(super) fn objects(
    reader: &impl Reader,
    collection: Collection,
    mut visit: impl FnMut(Object, Record) -> Decision<bool>,
) -> Decision<bool> {
    let mut after = None;
    loop {
        let rows = reader.objects(collection, after, PAGE)?;
        let done = rows.len() < PAGE;
        for (object, row) in rows {
            after = Some(object.id);
            if visit(object, row)? {
                return Ok(true);
            }
        }
        if done {
            return Ok(false);
        }
    }
}

/// Nodes and their ledgers, through Cluster's reservation port.
pub(super) fn nodes(reader: &impl Reader) -> Decision<Nodes> {
    mutation::placement_nodes(reader)
}

fn placements(nodes: &Nodes) -> Vec<PlacementNode<'_>> {
    nodes
        .iter()
        .map(|(node, ledger)| PlacementNode { node, ledger })
        .collect()
}

/// Whether the request could ever be placed, through Cluster's reservation
/// port.
pub(super) fn ever_fits(reader: &impl Reader, spec: &PlacementRequest) -> Decision<bool> {
    mutation::could_ever_place(reader, spec)
}

pub(super) struct ScopeState {
    pub(super) policy: EphemeralPolicy,
    pub(super) usage: EphemeralUsage,
    pub(super) held_total: EphemeralCapacity,
    pub(super) service: Service,
}

fn load_scope(reader: &impl Reader, scope: EphemeralScope, floor: u64) -> Decision<ScopeState> {
    let usage = usage(reader, scope)?;
    let mut service = service(reader, scope)?.unwrap_or_default();
    service.work = service.work.max(floor);
    Ok(ScopeState {
        policy: policy(reader, scope)?,
        held_total: permanent::total_held(reader, scope, usage.held)?,
        usage,
        service,
    })
}

pub(super) fn load_scopes(
    reader: &impl Reader,
    project: ProjectScope,
    queue: Queue,
) -> Decision<[ScopeState; 2]> {
    let [org, project] = EphemeralScope::for_project(project);
    let organisation = load_scope(reader, org, queue.floor)?;
    let project = load_scope(reader, project, organisation.service.floor)?;
    Ok([organisation, project])
}

pub(super) fn exceeds_queue_limit(
    deadline: Timestamp,
    issued: Timestamp,
    policy: &EphemeralPolicy,
) -> bool {
    issuer_deadline(issued, policy.max_queue_seconds.into()).is_some_and(|upper| deadline > upper)
}

pub(super) fn admission_fits(state: &ScopeState, value: &EphemeralRequest) -> bool {
    state.policy.permits(&value.spec)
        && !exceeds_queue_limit(value.spec.queue_deadline, value.created_at, &state.policy)
        && state.usage.waiting.fits(state.policy.waiting)
        && state
            .held_total
            .add(value.spec.resources)
            .fits(state.policy.held)
}

/// Turns wrap rather than saturate, so the age of a waiting request, the
/// number of its project's admissions since it was submitted, stays exact.
fn effective_priority(project_turn: u64, submitted: u64, priority: u8) -> u64 {
    (u64::from(priority) + project_turn.wrapping_sub(submitted) / 8).min(7)
}

fn charge(amount: Resources) -> u64 {
    amount.cpu_millicores.div_ceil(100)
        + amount.memory_bytes.div_ceil(64 << 20)
        + amount.disk_bytes.div_ceil(1 << 30)
        + amount.gpu_memory_bytes.div_ceil(64 << 20)
}

pub(super) fn fit_key(value: &EphemeralRequest) -> StorageResult<ShapeIdKey> {
    // All admission predicates other than queue expiry and aging are identical
    // within this group. Keep base priority so each group's FIFO can age.
    let spec = &value.spec;
    let project = value.project;
    let fit = serde_json::to_string(&(
        spec.placement(project),
        spec.priority,
        spec.duration_seconds,
        spec.image_source,
        &spec.access,
        spec.queue_deadline.saturating_sub(value.created_at),
    ))
    .map_err(|_| StoreError::Corrupt)?;
    Ok(ShapeIdKey::new(project, fit))
}

pub(super) fn shape_id(reader: &impl Reader, key: &ShapeIdKey) -> StorageResult<Option<Uuid>> {
    records::get(reader, key)
}

pub(in crate::apply) fn shape_count(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<u32> {
    Ok(records::get(reader, &ShapeCountKey::new(project))?.unwrap_or(0))
}

pub(super) fn shape_key(collection: Collection, id: Uuid) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(collection, id)))
}

pub(in crate::apply) fn index_shape(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &EphemeralRequest,
    insert: bool,
) -> Decision<()> {
    let project = value.project;
    let key = fit_key(value)?;
    let sequence = Uuid::from_u128(value.sequence.into());
    let shape = match shape_id(reader, &key)? {
        Some(id) => id,
        None if insert => {
            records::stage(plan, key.clone(), sequence);
            sequence
        }
        None => return Ok(()), // A waiting row without its fit-index entry.
    };
    let group = Collection::EphemeralShapeQueue { project, shape };
    let member = shape_key(group, sequence);
    let representative = shape_key(Collection::EphemeralShapes { project }, shape);
    let count = shape_count(reader, project)?;
    let next = if insert {
        let row = Record::Resource(Resource::Ephemeral(Box::new(value.clone())));
        plan.put(representative, row.clone());
        plan.put(member, row);
        count.checked_add(1).ok_or(StoreError::Corrupt)?
    } else {
        if reader.get(&member)?.is_none() {
            return Ok(()); // A waiting row without its fit-index entry.
        }
        plan.put(member, Record::Pruned);
        if reader.objects(group, None, 2)?.len() == 1 {
            plan.put(representative, Record::Pruned);
            records::stage_prune(plan, key);
        }
        count.checked_sub(1).ok_or(StoreError::Corrupt)?
    };
    if next == 0 {
        records::stage_prune(plan, ShapeCountKey::new(project));
    } else {
        records::stage(plan, ShapeCountKey::new(project), next);
    }
    Ok(())
}

pub(in crate::apply) fn choose(
    reader: &impl Reader,
    at: Timestamp,
) -> Decision<Option<EphemeralAdmission>> {
    plan(reader, at, Offers(None))
}

/// Like [`choose`], but only among the nodes that offer to run the request.
/// A request that no node offers to run does not hold up the ones behind it.
pub(in crate::apply) fn choose_offered(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<Option<EphemeralAdmission>> {
    plan(reader, at, Offers(Some(offers)))
}

/// Whether a plan from offers may still be committed: the request waits, its
/// scopes have room, and the node and the holds on it are as planned.
pub(super) fn still_admissible(
    reader: &impl Reader,
    at: Timestamp,
    expected: &EphemeralAdmission,
) -> Decision<bool> {
    let project = expected.project;
    let object = request_object(project, expected.request_id);
    let Some(Resource::Ephemeral(value)) = object_resource(reader, object)? else {
        return Ok(false);
    };
    if value.generation != expected.generation
        || value.state != EphemeralState::Waiting
        || at >= value.spec.queue_deadline
        || !organisation(reader, project.organisation_id)?
            .is_some_and(|org| org.state == OrganisationState::Active)
        || !load_scopes(reader, project, queue(reader)?)?
            .iter()
            .all(|scope| admission_fits(scope, &value))
    {
        return Ok(false);
    }
    let nodes = nodes(reader)?;
    let mut held = None;
    for (node, _) in &nodes {
        if let Some(hold) = active_hold(reader, node.id, at)? {
            if triggered_by(&hold.trigger, &value) {
                held = Some(node.id);
            } else if node.id == expected.node.node_id {
                return Ok(false);
            }
        }
    }
    if held.is_some_and(|id| id != expected.node.node_id) {
        return Ok(false);
    }
    let node: Vec<_> = nodes
        .iter()
        .filter(|(node, _)| node.id == expected.node.node_id)
        .map(|(node, ledger)| PlacementNode { node, ledger })
        .collect();
    Ok(matches!(
        place(PlacementSnapshot {
            request: &value.spec.placement(project),
            nodes: &node,
            assignment_reserved: false,
        }),
        PlacementDecision::Place { node, expected_revision, .. }
            if node == expected.node && expected_revision == expected.expected_revision
    ))
}

/// The nodes' offers, or `None` to plan from committed state alone.
#[derive(Clone, Copy)]
struct Offers<'a>(Option<&'a [EphemeralOffer]>);

impl Offers<'_> {
    fn include(self, node: &Node, value: &EphemeralRequest) -> bool {
        self.0.is_none_or(|offers| {
            offers.iter().any(|offer| {
                offer.node.node_id == node.id
                    && offer.node.incarnation == node.cluster.incarnation
                    && offer.covers(value.project, &value.spec)
            })
        })
    }
}

fn plan(
    reader: &impl Reader,
    at: Timestamp,
    offers: Offers<'_>,
) -> Decision<Option<EphemeralAdmission>> {
    let queue = queue(reader)?;
    if queue.waiting == 0 {
        return Ok(None);
    }
    let nodes = nodes(reader)?;
    let mut holds = BTreeMap::new();
    for (node, _) in &nodes {
        if let Some(hold) = active_hold(reader, node.id, at)? {
            holds.insert(node.id, hold.trigger);
        }
    }
    if nodes.is_empty() {
        return Ok(None);
    }
    let mut chosen = None;
    rank_rows(reader, None, |scope| {
        let EphemeralScope::Organisation { organisation_id } = scope else {
            return Err(StoreError::Corrupt.into());
        };
        if !organisation(reader, organisation_id)?
            .is_some_and(|org| org.state == OrganisationState::Active)
        {
            return Ok(false);
        }
        let org = load_scope(reader, scope, queue.floor)?;
        if !org.usage.waiting.fits(org.policy.waiting)
            || org.held_total.count >= org.policy.held.count
        {
            return Ok(false);
        }
        rank_rows(reader, Some(organisation_id), |scope| {
            let EphemeralScope::Project { project } = scope else {
                return Err(StoreError::Corrupt.into());
            };
            let child = load_scope(reader, scope, org.service.floor)?;
            if !child.usage.waiting.fits(child.policy.waiting)
                || child.held_total.count >= child.policy.held.count
            {
                return Ok(false);
            }
            if shape_count(reader, project)? == child.usage.waiting.count {
                chosen =
                    fit_indexed_project(reader, at, project, &org, &child, &nodes, &holds, offers)?;
                return Ok(chosen.is_some());
            }
            let mut heads = (0..=7)
                .map(|priority| priority_head(reader, project, priority, None))
                .collect::<StorageResult<Vec<_>>>()?;
            while let Some((priority, value)) = heads
                .iter()
                .enumerate()
                .filter_map(|(i, value)| value.as_ref().map(|value| (i, value)))
                .min_by_key(|(_, value)| {
                    (
                        Reverse(effective_priority(
                            child.service.turns,
                            value.submitted_turn,
                            value.spec.priority,
                        )),
                        value.sequence,
                    )
                })
            {
                if at < value.spec.queue_deadline
                    && admission_fits(&org, value)
                    && admission_fits(&child, value)
                {
                    let reserved = holds
                        .iter()
                        .find_map(|(&node, trigger)| triggered_by(trigger, value).then_some(node));
                    let placements = nodes
                        .iter()
                        .filter(|(node, _)| {
                            offers.include(node, value)
                                && reserved.map_or_else(
                                    || !holds.contains_key(&node.id),
                                    |held| node.id == held,
                                )
                        })
                        .map(|(node, ledger)| PlacementNode { node, ledger })
                        .collect::<Vec<_>>();
                    if let PlacementDecision::Place {
                        node,
                        expected_revision,
                        ..
                    } = place(PlacementSnapshot {
                        request: &value.spec.placement(project),
                        nodes: &placements,
                        assignment_reserved: false,
                    }) {
                        chosen = Some(EphemeralAdmission {
                            project,
                            request_id: value.id,
                            generation: value.generation,
                            node,
                            expected_revision,
                        });
                        return Ok(true);
                    }
                }
                heads[priority] = priority_head(
                    reader,
                    project,
                    priority as u8,
                    Some(Uuid::from_u128(value.sequence.into())),
                )?;
            }
            Ok(false)
        })
    })?;
    Ok(chosen)
}

#[allow(clippy::too_many_arguments)]
fn fit_indexed_project(
    reader: &impl Reader,
    at: Timestamp,
    project: ProjectScope,
    org: &ScopeState,
    child: &ScopeState,
    nodes: &Nodes,
    holds: &BTreeMap<Uuid, EphemeralPreemption>,
    offers: Offers<'_>,
) -> Decision<Option<EphemeralAdmission>> {
    let generic = nodes
        .iter()
        .filter(|(node, _)| !holds.contains_key(&node.id))
        .map(|(node, ledger)| PlacementNode { node, ledger })
        .collect::<Vec<_>>();
    let mut best = None;
    let order = |value: &EphemeralRequest| {
        (
            Reverse(effective_priority(
                child.service.turns,
                value.submitted_turn,
                value.spec.priority,
            )),
            value.sequence,
        )
    };
    let placement =
        |value: &EphemeralRequest, hosts: &[PlacementNode<'_>]| match place(PlacementSnapshot {
            request: &value.spec.placement(project),
            nodes: hosts,
            assignment_reserved: false,
        }) {
            PlacementDecision::Place {
                node,
                expected_revision,
                ..
            } => Some(EphemeralAdmission {
                project,
                request_id: value.id,
                generation: value.generation,
                node,
                expected_revision,
            }),
            _ => None,
        };
    let reserved =
        |value: &EphemeralRequest| holds.values().any(|trigger| triggered_by(trigger, value));
    for (node_id, trigger) in holds {
        if let EphemeralPreemption::HigherPriority {
            project: scope,
            request_id,
            ..
        } = trigger
        {
            if *scope != project {
                continue;
            }
            let value = request(reader, project, *request_id)?;
            if !triggered_by(trigger, &value)
                || value.state != EphemeralState::Waiting
                || at >= value.spec.queue_deadline
                || !admission_fits(org, &value)
                || !admission_fits(child, &value)
            {
                continue;
            }
            if let Some((node, ledger)) = nodes
                .iter()
                .find(|(node, _)| node.id == *node_id && offers.include(node, &value))
            {
                if let Some(candidate) = placement(&value, &[PlacementNode { node, ledger }]) {
                    let rank = order(&value);
                    if best.as_ref().is_none_or(|(current, _)| rank < *current) {
                        best = Some((rank, candidate));
                    }
                }
            }
        }
    }
    objects(
        reader,
        Collection::EphemeralShapes { project },
        |shape, row| {
            let Record::Resource(Resource::Ephemeral(value)) = row else {
                return Err(StoreError::Corrupt.into());
            };
            if !admission_fits(org, &value) || !admission_fits(child, &value) {
                return Ok(false);
            }
            let Some(anywhere) = placement(&value, &generic) else {
                return Ok(false);
            };
            // Requests of one shape can name different images, which not
            // every node offers.
            let mut by_image = BTreeMap::new();
            let group = Collection::EphemeralShapeQueue {
                project,
                shape: shape.id,
            };
            let mut after = None;
            while let Some((head, row)) = reader.objects(group, after, 1)?.pop() {
                let Record::Resource(Resource::Ephemeral(value)) = row else {
                    return Err(StoreError::Corrupt.into());
                };
                if at >= value.spec.queue_deadline || reserved(&value) {
                    after = Some(head.id);
                    continue;
                }
                let placed = if offers.0.is_none() {
                    Some(anywhere)
                } else {
                    *by_image.entry(value.spec.image.clone()).or_insert_with(|| {
                        let hosts: Vec<_> = generic
                            .iter()
                            .filter(|host| offers.include(host.node, &value))
                            .map(|host| PlacementNode {
                                node: host.node,
                                ledger: host.ledger,
                            })
                            .collect();
                        placement(&value, &hosts)
                    })
                };
                let Some(mut candidate) = placed else {
                    after = Some(head.id);
                    continue;
                };
                let rank = order(&value);
                if best.as_ref().is_none_or(|(current, _)| rank < *current) {
                    candidate.request_id = value.id;
                    candidate.generation = value.generation;
                    best = Some((rank, candidate));
                }
                break;
            }
            Ok(false)
        },
    )?;
    Ok(best.map(|(_, candidate)| candidate))
}

fn rank_rows(
    reader: &impl Reader,
    organisation_id: Option<Uuid>,
    mut visit: impl FnMut(EphemeralScope) -> Decision<bool>,
) -> Decision<bool> {
    const RANK_PAGE: usize = 8;
    let mut after = None;
    loop {
        let rows = reader.objects(
            Collection::EphemeralRank { organisation_id },
            after,
            RANK_PAGE,
        )?;
        let done = rows.len() < RANK_PAGE;
        for (object, row) in rows {
            let Record::EphemeralRank(scope) = row else {
                return Err(StoreError::Corrupt.into());
            };
            if visit(scope)? {
                return Ok(true);
            }
            after = Some(object.id);
        }
        if done {
            return Ok(false);
        }
    }
}

fn priority_head(
    reader: &impl Reader,
    project: ProjectScope,
    priority: u8,
    after: Option<Uuid>,
) -> StorageResult<Option<Box<EphemeralRequest>>> {
    match reader
        .objects(
            Collection::EphemeralPriority { project, priority },
            after,
            1,
        )?
        .pop()
    {
        Some((_, Record::Resource(Resource::Ephemeral(value)))) => Ok(Some(value)),
        Some(_) => Err(StoreError::Corrupt),
        None => Ok(None),
    }
}

/// Nodes of an older version do not report whether they have KVM.
fn may_have_kvm(node: &Node) -> bool {
    let reported = node.inventory.virtualisation.as_ref();
    node.inventory.platform == HostPlatform::Linux
        && reported.is_none_or(|found| found.kvm != Some(false))
}

/// What a request of this project may name. The offers live outside committed
/// state, so the caller passes them. The answer names no node.
pub(in crate::apply) fn choices(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    offers: &[EphemeralOffer],
) -> Decision<View> {
    let _grant: identity::Grant<'_> = identity::authorize(
        reader,
        identity,
        Action::ReadEphemeral,
        Target::Project(project),
    )?;
    let nodes = nodes(reader)?;
    let mut found = Vec::new();
    for offer in offers {
        // A node without room now still counts: a request for it waits.
        let usable = nodes.iter().any(|(node, _)| {
            node.id == offer.node.node_id
                && node.cluster.incarnation == offer.node.incarnation
                && node.cluster.state == NodeState::Active
                && node.cluster.roles.host.contains(&offer.kind.role())
                && node
                    .cluster
                    .tenancy
                    .permits(Some(project.organisation_id), offer.workload_kind)
        });
        if usable {
            found.extend(offer.images_for(project).map(|image| EphemeralChoice {
                kind: offer.kind,
                workload_kind: offer.workload_kind,
                image: image.name.clone(),
                architecture: image.architecture.clone(),
                access: offer.access.clone(),
                minimum: offer.minimum(),
            }));
        }
    }
    found.sort_by(|a, b| a.key().cmp(&b.key()));
    found.dedup();
    Ok(View::EphemeralChoices(found))
}

pub(in crate::apply) fn explain(
    reader: &impl Reader,
    identity: Identity,
    at: Timestamp,
    project: ProjectScope,
    id: Uuid,
) -> Decision<View> {
    // The grant is bound to `reader`, the snapshot the reads below use.
    let _grant: identity::Grant<'_> = identity::authorize(
        reader,
        identity,
        Action::ReadEphemeral,
        Target::Object(request_object(project, id)),
    )?;
    let value = request(reader, project, id)?;
    let reason = if value.state == EphemeralState::Resuming {
        if lease_lapsed(&value, at)? {
            Some(ErrorCode::EphemeralTransition)
        } else {
            resumption(reader, at, &value)?.err()
        }
    } else if value.state != EphemeralState::Waiting || at >= value.spec.queue_deadline {
        Some(ErrorCode::EphemeralTransition)
    } else if load_scopes(reader, project, queue(reader)?)?
        .iter()
        .any(|scope| !admission_fits(scope, &value))
    {
        Some(ErrorCode::EphemeralQuota)
    } else {
        let mut nodes = nodes(reader)?;
        // A microVM needs KVM. Say so when every node reports that it has none.
        if value.spec.kind == EphemeralKind::LinuxSandbox && !nodes.is_empty() {
            nodes.retain(|(node, _)| may_have_kvm(node));
            if nodes.is_empty() {
                return Ok(View::EphemeralPlacement(EphemeralPlacement {
                    fits: false,
                    reason: Some(ErrorCode::PlatformMismatch),
                }));
            }
        }
        let mut available = Vec::new();
        for (node, ledger) in nodes {
            let allowed = active_hold(reader, node.id, at)?
                .is_none_or(|hold| triggered_by(&hold.trigger, &value));
            if allowed {
                available.push((node, ledger));
            }
        }
        match place(PlacementSnapshot {
            request: &value.spec.placement(project),
            nodes: &placements(&available),
            assignment_reserved: false,
        }) {
            PlacementDecision::Place { .. } => None,
            // A tenant may see current availability, without node identity,
            // another tenant's allocation, or a detailed resource oracle.
            PlacementDecision::Blocked { .. } => Some(ErrorCode::Unavailable),
        }
    };
    Ok(View::EphemeralPlacement(EphemeralPlacement {
        fits: reason.is_none(),
        reason,
    }))
}

/// Whether a node's hold, if it has one, lets this request in.
pub(in crate::apply) fn open_to(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
    value: &EphemeralRequest,
) -> StorageResult<bool> {
    Ok(active_hold(reader, node, at)?.is_none_or(|hold| triggered_by(&hold.trigger, value)))
}

/// One waiting request, at its place in line.
pub(in crate::apply) struct InLine {
    pub(in crate::apply) request: EphemeralRequest,
    /// Its project or organisation already uses all it may.
    pub(in crate::apply) limited: bool,
}

/// A project's waiting requests, taken in the order it is served in.
struct Lane {
    project: ProjectScope,
    service: Service,
    heads: Vec<Option<Box<EphemeralRequest>>>,
}

impl Lane {
    fn open(reader: &impl Reader, project: ProjectScope) -> StorageResult<Self> {
        Ok(Self {
            project,
            service: service(reader, EphemeralScope::Project { project })?.unwrap_or_default(),
            heads: (0..=7)
                .map(|priority| priority_head(reader, project, priority, None))
                .collect::<StorageResult<_>>()?,
        })
    }

    fn take(&mut self, reader: &impl Reader) -> StorageResult<Option<EphemeralRequest>> {
        let turns = self.service.turns;
        let Some((priority, value)) = self
            .heads
            .iter()
            .enumerate()
            .filter_map(|(priority, head)| Some((priority, head.as_ref()?)))
            .min_by_key(|(_, value)| {
                (
                    Reverse(effective_priority(
                        turns,
                        value.submitted_turn,
                        value.spec.priority,
                    )),
                    value.sequence,
                )
            })
            .map(|(priority, value)| (priority, EphemeralRequest::clone(value)))
        else {
            return Ok(None);
        };
        self.heads[priority] = priority_head(
            reader,
            self.project,
            priority as u8,
            Some(Uuid::from_u128(value.sequence.into())),
        )?;
        Ok(Some(value))
    }

    fn waits(&self) -> bool {
        self.heads.iter().any(Option::is_some)
    }
}

impl Service {
    /// The counters after one more admission, as [`remove_waiting`] writes
    /// them.
    fn served(&mut self, floor: u64, resources: Resources, rotation: u64) {
        self.work = self.work.max(floor).saturating_add(charge(resources));
        self.turns = self.turns.wrapping_add(1);
        self.active = Some(rotation);
    }
}

/// The first `limit` waiting requests in the order their turn comes, and
/// whether more wait. This follows [`choose`] as if every request were
/// admitted in turn: one that does not fit yet keeps its place.
pub(in crate::apply) fn line(
    reader: &impl Reader,
    only: Option<ProjectScope>,
    at: Timestamp,
    limit: usize,
) -> Decision<(Vec<InLine>, bool)> {
    let queue = queue(reader)?;
    let mut floor = queue.floor;
    let mut rotation = queue.sequence;
    let mut organisations: Vec<(Service, Vec<Lane>)> = Vec::new();
    if let Some(project) = only {
        organisations.push((Service::default(), vec![Lane::open(reader, project)?]));
    } else {
        rank_rows(reader, None, |scope| {
            let EphemeralScope::Organisation { organisation_id } = scope else {
                return Err(StoreError::Corrupt.into());
            };
            if !organisation(reader, organisation_id)?
                .is_some_and(|org| org.state == OrganisationState::Active)
            {
                return Ok(false);
            }
            let mut lanes = Vec::new();
            rank_rows(reader, Some(organisation_id), |scope| {
                let EphemeralScope::Project { project } = scope else {
                    return Err(StoreError::Corrupt.into());
                };
                lanes.push(Lane::open(reader, project)?);
                Ok(false)
            })?;
            organisations.push((service(reader, scope)?.unwrap_or_default(), lanes));
            Ok(false)
        })?;
    }
    let mut line = Vec::new();
    let turn = |service: &Service| (service.work, service.active);
    while let Some((organisation, lanes)) = organisations
        .iter_mut()
        .filter(|(_, lanes)| lanes.iter().any(Lane::waits))
        .min_by_key(|(service, _)| turn(service))
    {
        if line.len() == limit {
            return Ok((line, true));
        }
        let lane = lanes
            .iter_mut()
            .filter(|lane| lane.waits())
            .min_by_key(|lane| turn(&lane.service))
            .ok_or(StoreError::Corrupt)?;
        let request = lane.take(reader)?.ok_or(StoreError::Corrupt)?;
        let resources = request.spec.resources;
        let project_floor = organisation.floor;
        organisation.floor = project_floor.max(lane.service.work.max(project_floor));
        lane.service.served(project_floor, resources, rotation);
        let organisation_floor = floor;
        floor = floor.max(organisation.work);
        organisation.served(organisation_floor, resources, rotation);
        rotation = rotation.saturating_add(1);
        if at < request.spec.queue_deadline {
            line.push(InLine {
                limited: load_scopes(reader, request.project, queue)?
                    .iter()
                    .any(|scope| !admission_fits(scope, &request)),
                request,
            });
        }
    }
    Ok((line, false))
}

pub(super) fn remove_waiting(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &EphemeralRequest,
    mut queue: Queue,
    admit: bool,
) -> Decision<()> {
    queue.waiting = queue.waiting.checked_sub(1).ok_or(StoreError::Corrupt)?;
    let scopes = load_scopes(reader, value.project, queue)?;
    let project_work = scopes[1].service.work;
    // An admitted scope that keeps waiting work moves behind every peer with
    // the same work. Work saturates, so once peers saturate this rotation is
    // what keeps them taking turns; before that it only orders exact ties.
    let rotation = queue.sequence;
    if admit {
        queue.sequence = queue.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
    }
    let keys = EphemeralScope::for_project(value.project);
    for (i, (scope, key)) in scopes.into_iter().zip(keys).enumerate() {
        let mut usage = scope.usage;
        usage.waiting = usage
            .waiting
            .remove(value.spec.resources)
            .ok_or(StoreError::Corrupt)?;
        let mut service = scope.service;
        if let Some(key) = self::service(reader, key)?.and_then(|previous| rank_key(key, previous))
        {
            plan.put(key, Record::Pruned);
        }
        if admit {
            usage.held = usage.held.add(value.spec.resources);
            if i == 0 {
                queue.floor = queue.floor.max(service.work);
                service.floor = service.floor.max(project_work);
            }
            service.work = service.work.saturating_add(charge(value.spec.resources));
            service.turns = service.turns.wrapping_add(1);
        }
        if usage.waiting.count == 0 {
            service.active = None;
        } else if admit {
            service.active = Some(rotation);
        }
        if let Some(rank) = rank_key(key, service) {
            plan.put(rank, Record::EphemeralRank(key));
        }
        records::stage(plan, ServiceKey::new(key), service);
        records::stage(plan, UsageKey::new(key), usage);
    }
    records::stage(plan, QueueKey, queue);
    index_shape(plan, reader, value, false)?;
    plan.put(waiting_key(value.sequence), Record::Pruned);
    plan.put(
        priority_key(value.project, value.spec.priority, value.sequence),
        Record::Pruned,
    );
    Ok(())
}

pub(in crate::apply) fn relative_queue_deadline(
    reader: &impl Reader,
    project: ProjectScope,
    request_id: Uuid,
    at: Timestamp,
    seconds: Option<u32>,
) -> Decision<Timestamp> {
    let existing = match object_resource(reader, request_object(project, request_id))? {
        Some(Resource::Ephemeral(value)) => Some(value),
        _ => None,
    };
    let anchor = existing.as_ref().map_or(at, |value| value.created_at);
    let duration = match (seconds, existing) {
        (Some(seconds), _) => u64::from(seconds),
        (None, Some(value)) => return Ok(value.spec.queue_deadline),
        (None, None) => self::policy(reader, EphemeralScope::Project { project })?
            .max_queue_seconds
            .into(),
    };
    if duration == 0 {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(issuer_deadline(anchor, duration).ok_or(ErrorCode::InvalidRequest)?)
}

#[cfg(test)]
mod tests {
    const SOURCE: &str = include_str!("queue.rs");

    /// The field lines of the stored struct `name`, trimmed.
    fn fields(name: &str) -> Vec<&'static str> {
        let opening = format!("pub struct {name} {{");
        let lines: Vec<&str> = SOURCE.lines().map(str::trim).collect();
        let start = lines
            .iter()
            .position(|line| *line == opening)
            .unwrap_or_else(|| panic!("no struct {name}"));
        lines[start + 1..]
            .iter()
            .take_while(|line| **line != "}")
            .copied()
            .collect()
    }

    // A `compile_fail` doctest runs outside the crate, so it cannot tell
    // `pub(in crate::apply)` from `pub(in crate::apply::environment)`. This
    // pins the narrowing instead: a sibling owner under `apply` cannot read
    // or write the stored queue and service counters.
    #[test]
    fn stored_counters_are_private_to_environment() {
        for (name, count) in [("Queue", 4), ("Service", 4)] {
            let fields = fields(name);
            assert_eq!(fields.len(), count, "{name}: {fields:?}");
            for line in fields {
                assert!(
                    line.starts_with(concat!("pub(in crate::apply::", "environment) ")),
                    "a stored {name} field is visible outside Environment: {line}"
                );
            }
        }
    }
}
