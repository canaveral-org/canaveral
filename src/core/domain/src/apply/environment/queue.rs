use super::*;
use canaveral_domain_cluster::{
    DEFAULT_LEVEL, KEEP_ROOM_AFTER_SECONDS, LevelChoice, LevelId, LevelKind, PriorityLevels,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

const PAGE: usize = 512;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Queue {
    pub(in crate::apply::environment) sequence: u64,
    pub(in crate::apply::environment) waiting: u64,
    pub(in crate::apply::environment) floor: u64,
    pub(in crate::apply::environment) sweep_after: Option<Uuid>,
    /// How many requests wait in each class, for those from `counted_from`
    /// on. Older ones were queued before there were levels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::apply::environment) classes: Vec<ClassCount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::apply::environment) counted_from: Option<u64>,
    /// The requests a machine may be kept free for, by their place in the
    /// queue. A plan takes the first that a machine offers to run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::apply::environment) kept: Vec<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClassCount {
    class: u16,
    count: u64,
}

impl Queue {
    /// Counts a request that starts to wait.
    pub(super) fn count(&mut self, class: u16, sequence: u64) -> StorageResult<()> {
        self.counted_from.get_or_insert(sequence);
        match self.classes.binary_search_by_key(&class, |row| row.class) {
            Ok(index) => {
                let count = &mut self.classes[index].count;
                *count = count.checked_add(1).ok_or(StoreError::Corrupt)?;
            }
            Err(index) => self.classes.insert(index, ClassCount { class, count: 1 }),
        }
        Ok(())
    }

    fn uncount(&mut self, class: u16, sequence: u64) -> StorageResult<()> {
        if self.counted_from.is_none_or(|from| sequence < from) {
            return Ok(());
        }
        let index = self
            .classes
            .binary_search_by_key(&class, |row| row.class)
            .map_err(|_| StoreError::Corrupt)?;
        self.classes[index].count -= 1;
        if self.classes[index].count == 0 {
            self.classes.remove(index);
        }
        Ok(())
    }

    /// The classes a request may wait in now.
    fn waiting_classes(&self) -> Vec<u16> {
        let counted: u64 = self.classes.iter().map(|row| row.count).sum();
        let mut classes: Vec<_> = self.classes.iter().map(|row| row.class).collect();
        if counted < self.waiting {
            classes.extend(NUMBERS);
            classes.sort_unstable();
            classes.dedup();
        }
        classes
    }

    #[cfg(test)]
    pub(in crate::apply) fn kept_for(&self) -> &[u64] {
        &self.kept
    }

    #[cfg(test)]
    pub(in crate::apply) fn counted(&self) -> (Option<u64>, BTreeMap<u16, u64>) {
        let counts = self.classes.iter().map(|row| (row.class, row.count));
        (self.counted_from, counts.collect())
    }
}

/// The classes of requests that gave a number from 0 to 7.
const NUMBERS: std::ops::RangeInclusive<u16> = 0..=7;
/// The first class of requests that chose nothing, one for each kind.
const DEFAULTS: u16 = 8;
/// The class of level 0. No level has that ID.
const LEVELS: u16 = 16;

/// The index a waiting request is filed in. All requests of a project in one
/// class are on the same level, whatever the levels are changed to.
pub(in crate::apply) fn class(spec: &EphemeralSpec) -> u16 {
    match spec.level {
        None => spec.priority.into(),
        Some(DEFAULT_LEVEL) => {
            DEFAULTS
                + match spec.kind {
                    EphemeralKind::LinuxSandbox => 0,
                    EphemeralKind::Desktop => 1,
                    EphemeralKind::MobileDevice => 2,
                    EphemeralKind::BrowserSession => 3,
                }
        }
        Some(level) => LEVELS.saturating_add(level),
    }
}

fn choice(class: u16) -> LevelChoice {
    match class {
        0..DEFAULTS => LevelChoice::Number(class as u8),
        8 => LevelChoice::Default(LevelKind::Sandbox),
        9 => LevelChoice::Default(LevelKind::Desktop),
        10 => LevelChoice::Default(LevelKind::Simulator),
        11..LEVELS => LevelChoice::Default(LevelKind::Browser),
        LEVELS.. => LevelChoice::Level(class - LEVELS),
    }
}

/// The place of the level a request waits on, 0 for the highest.
pub(in crate::apply) fn level_rank(
    levels: &PriorityLevels,
    spec: &EphemeralSpec,
    maximum: Option<LevelId>,
) -> usize {
    levels.resolve(choice(class(spec)), maximum)
}

/// How admission orders waiting requests. The log entry says which: an
/// admission chosen by the numbers is replayed by the numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum Order {
    Numbers,
    Levels,
}

/// The machine kept free for the request that waited too long.
pub(super) struct Kept {
    node: Uuid,
    project: ProjectScope,
    request_id: Uuid,
    rank: usize,
}

impl Kept {
    pub(super) fn excludes(&self, node: Uuid, value: &EphemeralRequest, rank: usize) -> bool {
        rank >= self.rank
            && self.node == node
            && (self.project, self.request_id) != (value.project, value.id)
    }
}

/// One pass over the waiting requests, for one level.
struct Pass<'a> {
    levels: &'a PriorityLevels,
    classes: &'a [u16],
    rank: usize,
    kept: Option<&'a Kept>,
}

/// Which requests of one project take part, and in which order.
struct Turn<'a> {
    pass: Option<&'a Pass<'a>>,
    classes: Vec<u16>,
    project_turns: u64,
}

impl<'a> Turn<'a> {
    fn open(
        reader: &impl Reader,
        pass: Option<&'a Pass<'a>>,
        project: ProjectScope,
    ) -> StorageResult<Self> {
        let classes = match pass {
            None => NUMBERS.collect(),
            Some(pass) => {
                let maximum = mutation::levels::project_maximum(reader, project)?;
                pass.classes
                    .iter()
                    .copied()
                    .filter(|class| pass.levels.resolve(choice(*class), maximum) == pass.rank)
                    .collect()
            }
        };
        Ok(Self {
            pass,
            classes,
            project_turns: 0,
        })
    }

    /// Whether the project has a request that takes part.
    fn has_any(&self, reader: &impl Reader, project: ProjectScope) -> StorageResult<bool> {
        if self.pass.is_none() {
            return Ok(true);
        }
        for class in &self.classes {
            if class_head(reader, project, *class, None)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn includes(&self, value: &EphemeralRequest) -> bool {
        self.pass.is_none() || self.classes.contains(&class(&value.spec))
    }

    /// What is served first within the project, lowest first. On one level
    /// the longest waiting goes first.
    fn order(&self, value: &EphemeralRequest) -> (Reverse<u64>, u64) {
        let priority = match self.pass {
            None => effective_priority(
                self.project_turns,
                value.submitted_turn,
                value.spec.priority,
            ),
            Some(_) => 0,
        };
        (Reverse(priority), value.sequence)
    }

    /// The request a machine is kept free for, unless this pass is for a
    /// higher level: that one may use the machine.
    fn kept(&self) -> Option<&'a Kept> {
        let pass = self.pass?;
        pass.kept.filter(|kept| pass.rank >= kept.rank)
    }

    /// Whether the node is kept free for another request.
    fn kept_from(&self, node: Uuid, value: &EphemeralRequest) -> bool {
        self.pass.is_some_and(|pass| {
            pass.kept
                .is_some_and(|kept| kept.excludes(node, value, pass.rank))
        })
    }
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
    pub(in crate::apply) fn seed(
        &mut self,
        waiting: u64,
        sequence: u64,
        classes: BTreeMap<u16, u64>,
    ) {
        self.waiting = waiting;
        self.sequence = sequence;
        self.counted_from = Some(0);
        self.classes = classes
            .into_iter()
            .map(|(class, count)| ClassCount { class, count })
            .collect();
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
    priority: u16,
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
    queue: &Queue,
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
    let shape = (
        spec.placement(project),
        spec.priority,
        spec.duration_seconds,
        spec.image_source,
        &spec.access,
        spec.queue_deadline.saturating_sub(value.created_at),
    );
    // Requests with a number keep the key they were stored under.
    let fit = match spec.level {
        None => serde_json::to_string(&shape),
        Some(_) => serde_json::to_string(&(shape, class(spec))),
    }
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

/// The next request to admit, and where. By levels, a level is served only
/// when nothing on a higher one can start. Within a level organisations and
/// projects take turns, and each project serves its longest waiting first.
pub(in crate::apply) fn choose(
    reader: &impl Reader,
    at: Timestamp,
    order: Order,
) -> Decision<Option<EphemeralAdmission>> {
    plan(reader, at, order, Offers(None), None)
}

/// Like [`choose`], but only among the nodes that offer to run the request.
/// A request that no node offers to run does not hold up the ones behind it.
pub(in crate::apply) fn choose_offered(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<Option<EphemeralAdmission>> {
    plan(reader, at, Order::Levels, Offers(Some(offers)), None)
}

pub(super) fn choose_offered_on(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
    node: Uuid,
) -> Decision<Option<EphemeralAdmission>> {
    plan(reader, at, Order::Levels, Offers(Some(offers)), Some(node))
}

/// Can this still-waiting request run on an unheld offered machine?
pub(super) fn choose_offered_for(
    reader: &impl Reader,
    at: Timestamp,
    value: &EphemeralRequest,
    rank: usize,
    offers: &[EphemeralOffer],
    excluded: Uuid,
) -> Decision<bool> {
    if offers.is_empty() {
        return Ok(false);
    }
    let request = value.spec.placement(value.project);
    let nodes = nodes(reader)?;
    let holds = holds(reader, &nodes, at)?;
    let offers = Offers(Some(offers));
    let kept = choose_kept(reader, at, &queue(reader)?, &nodes, &holds, offers)?;
    for (node, ledger) in &nodes {
        if node.id != excluded
            && offers.include(node, value)
            && !holds.contains_key(&node.id)
            && !kept
                .as_ref()
                .is_some_and(|kept| kept.excludes(node.id, value, rank))
            && crate::cluster::allocation(&request, PlacementNode { node, ledger }).is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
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
        || !load_scopes(reader, project, &queue(reader)?)?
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
                if hold.priority_node.is_none() {
                    held = Some(node.id);
                }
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
pub(super) struct Offers<'a>(pub(super) Option<&'a [EphemeralOffer]>);

impl Offers<'_> {
    pub(super) fn include(self, node: &Node, value: &EphemeralRequest) -> bool {
        self.0.is_none_or(|offers| {
            offers.iter().any(|offer| {
                offer.node.node_id == node.id
                    && offer.node.incarnation == node.cluster.incarnation
                    && offer.covers(value.project, &value.spec)
            })
        })
    }

    /// The nodes among these that offer to run the request.
    fn among<'n>(
        self,
        nodes: &[PlacementNode<'n>],
        value: &EphemeralRequest,
    ) -> Vec<PlacementNode<'n>> {
        let nodes = nodes.iter().copied();
        nodes
            .filter(|host| self.include(host.node, value))
            .collect()
    }
}

fn plan(
    reader: &impl Reader,
    at: Timestamp,
    order: Order,
    offers: Offers<'_>,
    only_node: Option<Uuid>,
) -> Decision<Option<EphemeralAdmission>> {
    let queue = queue(reader)?;
    if queue.waiting == 0 {
        return Ok(None);
    }
    let mut nodes = nodes(reader)?;
    let holds = holds(reader, &nodes, at)?;
    if nodes.is_empty() {
        return Ok(None);
    }
    if order == Order::Numbers {
        return pick(reader, at, &queue, &nodes, &holds, None, offers);
    }
    let levels = mutation::levels::levels(reader)?;
    let classes = queue.waiting_classes();
    let kept = choose_kept(reader, at, &queue, &nodes, &holds, offers)?;
    if let Some(node) = only_node {
        nodes.retain(|(host, _)| host.id == node);
    }
    // A project's own maximum only ever moves a request down, so no level
    // above the highest of these has anything waiting.
    let first = classes
        .iter()
        .map(|class| levels.resolve(choice(*class), levels.levels.first().map(|level| level.id)))
        .min()
        .unwrap_or_default();
    for rank in first..levels.levels.len() {
        let pass = Pass {
            levels: &levels,
            classes: &classes,
            rank,
            kept: kept.as_ref(),
        };
        let chosen = pick(reader, at, &queue, &nodes, &holds, Some(&pass), offers)?;
        if chosen.is_some() {
            return Ok(chosen);
        }
    }
    Ok(None)
}

fn choose_kept(
    reader: &impl Reader,
    at: Timestamp,
    queue: &Queue,
    nodes: &Nodes,
    holds: &BTreeMap<Uuid, Hold>,
    offers: Offers<'_>,
) -> Decision<Option<Kept>> {
    let requests = kept_requests(reader, queue)?;
    if requests.is_empty() {
        return Ok(None);
    }
    let levels = mutation::levels::levels(reader)?;
    for (rank, value) in ranked(reader, &levels, requests)? {
        if let Some(node) = machine_for(reader, at, queue, nodes, holds, &value, offers)? {
            return Ok(Some(Kept {
                node,
                project: value.project,
                request_id: value.id,
                rank,
            }));
        }
    }
    Ok(None)
}

pub(super) fn offered_kept(
    reader: &impl Reader,
    at: Timestamp,
    nodes: &Nodes,
    offers: Offers<'_>,
) -> Decision<Option<Kept>> {
    let queue = queue(reader)?;
    if queue.kept.is_empty() {
        return Ok(None);
    }
    choose_kept(
        reader,
        at,
        &queue,
        nodes,
        &holds(reader, nodes, at)?,
        offers,
    )
}

/// How many requests the queue remembers to keep a machine free for.
const KEPT_REQUESTS: usize = 8;

/// Which requests a machine may be kept free for from now on, by their place
/// in the queue: of the ones so far and `seen`, those that waited longer than
/// [`KEEP_ROOM_AFTER_SECONDS`]. Without this, smaller requests on the same level
/// could take all room that frees, for as long as they keep coming. The sweep
/// decides this as it goes round the queue, so an admission never has to
/// search for it.
///
/// What the nodes offer is not committed state, so the sweep cannot know
/// whether any runs the request. It therefore remembers several, one of each
/// project, and every organisation gets a place before one gets a second.
pub(super) fn keep(
    reader: &impl Reader,
    at: Timestamp,
    mut seen: Vec<EphemeralRequest>,
) -> Decision<Vec<u64>> {
    let queue = queue(reader)?;
    seen.extend(kept_requests(reader, &queue)?);
    seen.retain(|value| waited_too_long(at, value));
    if seen.is_empty() {
        return Ok(Vec::new());
    }
    let levels = mutation::levels::levels(reader)?;
    let nodes = nodes(reader)?;
    let holds = holds(reader, &nodes, at)?;
    let mut projects = BTreeSet::new();
    let mut places = BTreeMap::<Uuid, usize>::new();
    let mut kept = Vec::new();
    for (rank, value) in ranked(reader, &levels, seen)? {
        if projects.contains(&value.project)
            || machine_for(reader, at, &queue, &nodes, &holds, &value, Offers(None))?.is_none()
        {
            continue;
        }
        projects.insert(value.project);
        let place = places.entry(value.project.organisation_id).or_default();
        kept.push((*place, rank, value.sequence));
        *place += 1;
    }
    kept.sort_unstable();
    kept.truncate(KEPT_REQUESTS);
    Ok(kept.into_iter().map(|(_, _, sequence)| sequence).collect())
}

/// These requests with the place of their level, the highest level first and
/// on one level the longest waiting.
fn ranked(
    reader: &impl Reader,
    levels: &PriorityLevels,
    requests: Vec<EphemeralRequest>,
) -> Decision<Vec<(usize, EphemeralRequest)>> {
    let mut ranked = Vec::with_capacity(requests.len());
    for value in requests {
        let maximum = mutation::levels::project_maximum(reader, value.project)?;
        ranked.push((level_rank(levels, &value.spec, maximum), value));
    }
    ranked.sort_unstable_by_key(|(rank, value)| (*rank, value.sequence));
    Ok(ranked)
}

fn waited_too_long(at: Timestamp, value: &EphemeralRequest) -> bool {
    at.saturating_sub(value.created_at) >= KEEP_ROOM_AFTER_SECONDS
}

/// The requests a machine may be kept free for that still wait.
fn kept_requests(reader: &impl Reader, queue: &Queue) -> StorageResult<Vec<EphemeralRequest>> {
    let mut waiting = Vec::with_capacity(queue.kept.len());
    for sequence in &queue.kept {
        match reader.get(&waiting_key(*sequence))? {
            None => {}
            Some(Record::Resource(Resource::Ephemeral(value))) => waiting.push(*value),
            Some(_) => return Err(StoreError::Corrupt),
        }
    }
    Ok(waiting)
}

/// The machine to keep free for `value`: the first that could hold it without
/// other environments, so it is the same one each time. Every environment
/// ends, so the machine empties. Apps and virtual machines do not, so their
/// room counts as taken. A request over a limit of its project or
/// organisation keeps nothing free.
fn machine_for(
    reader: &impl Reader,
    at: Timestamp,
    queue: &Queue,
    nodes: &Nodes,
    holds: &BTreeMap<Uuid, Hold>,
    value: &EphemeralRequest,
    offers: Offers<'_>,
) -> Decision<Option<Uuid>> {
    if at >= value.spec.queue_deadline
        || !organisation(reader, value.project.organisation_id)?
            .is_some_and(|org| org.state == OrganisationState::Active)
        || !load_scopes(reader, value.project, queue)?
            .iter()
            .all(|scope| admission_fits(scope, value))
    {
        return Ok(None);
    }
    let request = value.spec.placement(value.project);
    Ok(nodes
        .iter()
        .filter(|(node, ledger)| {
            if holds.contains_key(&node.id) || !offers.include(node, value) {
                return false;
            }
            let mut ledger = ledger.clone();
            ledger
                .reservations
                .retain(|_, reservation| reservation.bucket != Bucket::Ephemeral);
            let candidate = PlacementNode {
                node,
                ledger: &ledger,
            };
            crate::cluster::allocation(&request, candidate).is_ok()
        })
        .map(|(node, _)| node.id)
        .min())
}

fn holds(
    reader: &impl Reader,
    nodes: &Nodes,
    at: Timestamp,
) -> StorageResult<BTreeMap<Uuid, Hold>> {
    let mut holds = BTreeMap::new();
    for (node, _) in nodes {
        if let Some(hold) = active_hold(reader, node.id, at)? {
            holds.insert(node.id, hold);
        }
    }
    Ok(holds)
}

fn pick(
    reader: &impl Reader,
    at: Timestamp,
    queue: &Queue,
    nodes: &Nodes,
    holds: &BTreeMap<Uuid, Hold>,
    pass: Option<&Pass<'_>>,
    offers: Offers<'_>,
) -> Decision<Option<EphemeralAdmission>> {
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
            let mut turn = Turn::open(reader, pass, project)?;
            if !turn.has_any(reader, project)? {
                return Ok(false);
            }
            let child = load_scope(reader, scope, org.service.floor)?;
            turn.project_turns = child.service.turns;
            if !child.usage.waiting.fits(child.policy.waiting)
                || child.held_total.count >= child.policy.held.count
            {
                return Ok(false);
            }
            if shape_count(reader, project)? == child.usage.waiting.count {
                chosen = fit_indexed_project(
                    reader, at, project, &org, &child, nodes, holds, &turn, offers,
                )?;
                return Ok(chosen.is_some());
            }
            let mut heads = turn
                .classes
                .iter()
                .map(|class| class_head(reader, project, *class, None))
                .collect::<StorageResult<Vec<_>>>()?;
            while let Some((index, value)) = heads
                .iter()
                .enumerate()
                .filter_map(|(i, value)| value.as_ref().map(|value| (i, value)))
                .min_by_key(|(_, value)| turn.order(value))
            {
                if at < value.spec.queue_deadline
                    && admission_fits(&org, value)
                    && admission_fits(&child, value)
                {
                    let reserved = holds.iter().find_map(|(&node, hold)| {
                        (hold.priority_node.is_none() && triggered_by(&hold.trigger, value))
                            .then_some(node)
                    });
                    let placements = nodes
                        .iter()
                        .filter(|(node, _)| {
                            offers.include(node, value)
                                && reserved.map_or_else(
                                    || {
                                        holds
                                            .get(&node.id)
                                            .is_none_or(|hold| triggered_by(&hold.trigger, value))
                                    },
                                    |held| node.id == held,
                                )
                                && !turn.kept_from(node.id, value)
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
                heads[index] = class_head(
                    reader,
                    project,
                    turn.classes[index],
                    Some(Uuid::from_u128(value.sequence.into())),
                )?;
            }
            Ok(false)
        })
    })?;
    Ok(chosen)
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn fit_indexed_project(
    reader: &impl Reader,
    at: Timestamp,
    project: ProjectScope,
    org: &ScopeState,
    child: &ScopeState,
    nodes: &Nodes,
    holds: &BTreeMap<Uuid, Hold>,
    turn: &Turn<'_>,
    offers: Offers<'_>,
) -> Decision<Option<EphemeralAdmission>> {
    let generic = nodes
        .iter()
        .filter(|(node, _)| !holds.contains_key(&node.id))
        .map(|(node, ledger)| PlacementNode { node, ledger })
        .collect::<Vec<_>>();
    let mut best = None;
    let order = |value: &EphemeralRequest| turn.order(value);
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
            PlacementDecision::Blocked { .. } => None,
        };
    let reserved = |value: &EphemeralRequest| {
        holds
            .values()
            .any(|hold| triggered_by(&hold.trigger, value))
    };
    for (node_id, hold) in holds {
        let trigger = &hold.trigger;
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
                || !turn.includes(&value)
                || value.state != EphemeralState::Waiting
                || at >= value.spec.queue_deadline
                || !admission_fits(org, &value)
                || !admission_fits(child, &value)
            {
                continue;
            }
            let hosts = nodes
                .iter()
                .filter(|(node, _)| {
                    offers.include(node, &value)
                        && (node.id == *node_id
                            || (hold.priority_node.is_some()
                                && !holds.contains_key(&node.id)
                                && !turn.kept_from(node.id, &value)))
                })
                .map(|(node, ledger)| PlacementNode { node, ledger })
                .collect::<Vec<_>>();
            if let Some(candidate) = placement(&value, &hosts) {
                let rank = order(&value);
                if best.as_ref().is_none_or(|(current, _)| rank < *current) {
                    best = Some((rank, candidate));
                }
            }
        }
    }
    // The machine that is kept free is open to one request alone, so that one
    // is judged apart from the others of its shape.
    let mut shared = generic.clone();
    if let Some(kept) = turn.kept() {
        shared.retain(|host| host.node.id != kept.node);
        if kept.project == project {
            let value = request(reader, project, kept.request_id)?;
            if turn.includes(&value)
                && !reserved(&value)
                && admission_fits(org, &value)
                && admission_fits(child, &value)
            {
                if let Some(candidate) = placement(&value, &offers.among(&generic, &value)) {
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
            if !turn.includes(&value)
                || !admission_fits(org, &value)
                || !admission_fits(child, &value)
            {
                return Ok(false);
            }
            let Some(anywhere) = placement(&value, &shared) else {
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
                    *by_image
                        .entry(value.spec.image.clone())
                        .or_insert_with(|| placement(&value, &offers.among(&shared, &value)))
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

fn class_head(
    reader: &impl Reader,
    project: ProjectScope,
    priority: u16,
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
    offers: Option<&[EphemeralOffer]>,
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
        let mut value = value;
        lifecycle::extend_pause(reader, &mut value, CommandRules::CURRENT)?;
        if lease_lapsed(&value, at)? {
            Some(ErrorCode::EphemeralTransition)
        } else {
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            resumption(reader, at, &value)?.err().or_else(|| {
                offers
                    .is_some_and(|offers| !offers.iter().any(|offer| offer.node == lease.node))
                    .then_some(ErrorCode::Unavailable)
            })
        }
    } else if value.state != EphemeralState::Waiting || at >= value.spec.queue_deadline {
        Some(ErrorCode::EphemeralTransition)
    } else if load_scopes(reader, project, &queue(reader)?)?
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
            if allowed && Offers(offers).include(&node, &value) {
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
    /// The place of its level, 0 for the highest.
    pub(in crate::apply) rank: usize,
    /// Its project or organisation already uses all it may.
    pub(in crate::apply) limited: bool,
}

/// A project's waiting requests, taken in the order it is served in.
struct Lane {
    project: ProjectScope,
    service: Service,
    heads: Vec<LaneHead>,
}

/// The longest waiting request of one class, and the place of its level.
struct LaneHead {
    class: u16,
    rank: usize,
    value: Option<Box<EphemeralRequest>>,
}

impl Lane {
    fn open(
        reader: &impl Reader,
        levels: &PriorityLevels,
        classes: &[u16],
        project: ProjectScope,
    ) -> StorageResult<Self> {
        let maximum = mutation::levels::project_maximum(reader, project)?;
        Ok(Self {
            project,
            service: service(reader, EphemeralScope::Project { project })?.unwrap_or_default(),
            heads: classes
                .iter()
                .map(|&class| {
                    Ok(LaneHead {
                        class,
                        rank: levels.resolve(choice(class), maximum),
                        value: class_head(reader, project, class, None)?,
                    })
                })
                .collect::<StorageResult<_>>()?,
        })
    }

    fn take(
        &mut self,
        reader: &impl Reader,
        rank: usize,
    ) -> StorageResult<Option<EphemeralRequest>> {
        let Some(head) = self
            .heads
            .iter_mut()
            .filter(|head| head.rank == rank && head.value.is_some())
            .min_by_key(|head| head.value.as_ref().map(|value| value.sequence))
        else {
            return Ok(None);
        };
        let Some(value) = head.value.take() else {
            return Ok(None);
        };
        let after = Some(Uuid::from_u128(value.sequence.into()));
        head.value = class_head(reader, self.project, head.class, after)?;
        Ok(Some(*value))
    }

    fn waits(&self, rank: usize) -> bool {
        self.heads
            .iter()
            .any(|head| head.rank == rank && head.value.is_some())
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
    ordered_line(reader, only, at, limit, false)
}

/// Bound the number of requests examined on each level independently.
pub(super) fn interruption_line(
    reader: &impl Reader,
    at: Timestamp,
    limit: usize,
) -> Decision<Vec<InLine>> {
    ordered_line(reader, None, at, limit, true).map(|(line, _)| line)
}

fn ordered_line(
    reader: &impl Reader,
    only: Option<ProjectScope>,
    at: Timestamp,
    limit: usize,
    per_level: bool,
) -> Decision<(Vec<InLine>, bool)> {
    let queue = queue(reader)?;
    let levels = mutation::levels::levels(reader)?;
    let classes = queue.waiting_classes();
    let lane = |project| Lane::open(reader, &levels, &classes, project);
    let mut floor = queue.floor;
    let mut rotation = queue.sequence;
    let mut organisations: Vec<(Service, Vec<Lane>)> = Vec::new();
    if let Some(project) = only {
        organisations.push((Service::default(), vec![lane(project)?]));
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
                lanes.push(lane(project)?);
                Ok(false)
            })?;
            organisations.push((service(reader, scope)?.unwrap_or_default(), lanes));
            Ok(false)
        })?;
    }
    let mut line = Vec::new();
    let turn = |service: &Service| (service.work, service.active);
    let ranks = levels.levels.len().saturating_sub(usize::from(per_level));
    for rank in 0..ranks {
        let mut examined = 0;
        while let Some((organisation, lanes)) = organisations
            .iter_mut()
            .filter(|(_, lanes)| lanes.iter().any(|lane| lane.waits(rank)))
            .min_by_key(|(service, _)| turn(service))
        {
            if per_level && examined == limit {
                break;
            }
            if !per_level && line.len() == limit {
                return Ok((line, true));
            }
            examined += 1;
            let lane = lanes
                .iter_mut()
                .filter(|lane| lane.waits(rank))
                .min_by_key(|lane| turn(&lane.service))
                .ok_or(StoreError::Corrupt)?;
            let request = lane.take(reader, rank)?.ok_or(StoreError::Corrupt)?;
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
                    limited: load_scopes(reader, request.project, &queue)?
                        .iter()
                        .any(|scope| !admission_fits(scope, &request)),
                    request,
                    rank,
                });
            }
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
    queue.uncount(class(&value.spec), value.sequence)?;
    let scopes = load_scopes(reader, value.project, &queue)?;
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
    let object = request_object(value.project, value.id);
    if priority_preemption::search_limited(reader, object)? {
        priority_preemption::mark_search_limit(plan, object, false);
    }
    index_shape(plan, reader, value, false)?;
    plan.put(waiting_key(value.sequence), Record::Pruned);
    plan.put(
        priority_key(value.project, class(&value.spec), value.sequence),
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
            .filter(|line| !line.starts_with("///") && !line.starts_with("#["))
            .copied()
            .collect()
    }

    // A `compile_fail` doctest runs outside the crate, so it cannot tell
    // `pub(in crate::apply)` from `pub(in crate::apply::environment)`. This
    // pins the narrowing instead: a sibling owner under `apply` cannot read
    // or write the stored queue and service counters.
    #[test]
    fn stored_counters_are_private_to_environment() {
        for (name, count) in [("Queue", 7), ("Service", 4)] {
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
