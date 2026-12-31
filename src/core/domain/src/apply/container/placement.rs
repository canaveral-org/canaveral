use crate::apply::container::{change, moves, readiness, rollout};
use crate::apply::mutation::PlacementHolds;
use crate::apply::network::Gate;
use crate::apply::permanent::TenantQuota;
use crate::apply::*;
use canaveral_domain_container::{
    EXECUTOR_VOLUMES_FEATURE, HOST_EXECUTION_SLOTS, MAX_SERVICE_REPLICAS, eligible, eligible_as,
    serves, serves_as,
};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::apply) const IMAGE_RESOLUTION_UNCONFIRMED: &str = "registry_resolution_unconfirmed";
const MAX_RESOLUTION_FAILURE_BYTES: usize = 512;

/// Whether the software this node reports carries out the whole spec.
/// `secret_files` is false only for an entry from before hosts delivered
/// secrets, which was answered without asking for that.
pub(in crate::apply) fn supported(node: &Node, spec: &PermanentSpec, secret_files: bool) -> bool {
    match &spec.workload {
        PermanentConfig::Service(service) => service
            .required_features()
            .into_iter()
            .filter(|feature| secret_files || *feature != SERVICE_SECRETS_FEATURE)
            .all(|feature| node.inventory.features.contains(feature)),
        PermanentConfig::Vm(_) => node.inventory.features.contains(LINUX_VM_FEATURE),
        PermanentConfig::Route(_) => true,
    }
}

/// Whether this node says that it lacks a working runtime for the workload.
/// An older executor says nothing, and may run it.
fn runtime_missing(node: &Node, spec: &PermanentSpec) -> bool {
    let names = match spec.kind() {
        PermanentKind::Vm => [crate::VM_RUNTIME_ABSENT, crate::VM_RUNTIME_BROKEN],
        PermanentKind::Service => [
            crate::CONTAINER_RUNTIME_ABSENT,
            crate::CONTAINER_RUNTIME_BROKEN,
        ],
        PermanentKind::Route => return false,
    };
    names
        .iter()
        .any(|name| node.inventory.features.contains(*name))
}

/// Whether this host says that it lacks the runtime. One that was removed says
/// nothing any more. Only the executor says it, so it means nothing for a VM
/// that a supervisor runs.
pub(in crate::apply) fn lacks_runtime(
    reader: &impl Reader,
    node: Uuid,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<bool> {
    Ok(for_executor(reader, object, value)?
        && nodes(reader)?
            .iter()
            .any(|host| host.id == node && runtime_missing(host, &value.spec)))
}

/// Whether the host that the placement rules choose lacks the runtime. Only a
/// service that asks for no feature gets that far. Earlier control nodes
/// apply those rules too, so they stay as they are, and control does not
/// propose the choice instead.
fn chosen_without_runtime(
    reader: &impl Reader,
    decision: &PlacementDecision,
    spec: &PermanentSpec,
) -> Decision<bool> {
    let PlacementDecision::Place { node, .. } = decision else {
        return Ok(false);
    };
    let node = mutation::cluster_view::node_at(reader, *node)?;
    Ok(runtime_missing(&node, spec))
}

/// The role a host needs to run this workload.
fn host_role(spec: &PermanentSpec) -> HostRole {
    match spec.kind() {
        PermanentKind::Vm => HostRole::Vm,
        _ => HostRole::Container,
    }
}

fn eligible_host(node: &Node, value: &PermanentResource) -> bool {
    eligible_as(node, value.project, host_role(&value.spec))
}

/// Whether the host may go on with what it already runs. A draining host keeps
/// its services until control withdraws them. It lets go of a VM at once.
fn keeps(node: &Node, value: &PermanentResource) -> bool {
    keeps_kind(node, value.project, value.spec.kind())
}

/// Whether the host has to tell how a VM ended that it had to let go of for a
/// drain.
fn ends_drained(node: &Node, view: &PermanentExecution) -> bool {
    view.drained && serves_as(node, view.resource.project, HostRole::Vm)
}

/// The same for any workload of this kind.
pub(in crate::apply) fn keeps_kind(
    node: &Node,
    project: ProjectScope,
    kind: PermanentKind,
) -> bool {
    match kind {
        PermanentKind::Vm => eligible_as(node, project, HostRole::Vm),
        _ => serves(node, project),
    }
}

/// The images a launch at `generation` runs, once control has pinned them. A
/// VM names an image of the built-in list, which has nothing to look up.
fn launch_images(
    reader: &impl Reader,
    object: Object,
    spec: &PermanentSpec,
    generation: Version,
) -> StorageResult<Option<ServiceImages>> {
    match spec.kind() {
        PermanentKind::Vm => Ok(Some(ServiceImages::new())),
        _ => storage::pinned_images(reader, object, generation),
    }
}

/// Whether the project may use the source of this workload's images.
fn source_allowed(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    value: &PermanentResource,
) -> Decision<bool> {
    match value.spec.kind() {
        PermanentKind::Vm => Ok(true),
        _ => registry_allowed(reader, quota, value.project),
    }
}

/// Whether this node can give the service the internet access it asks for now.
/// Only for choosing a node: a copy that has one keeps it.
fn internet_ready(node: &Node, spec: &PermanentSpec) -> bool {
    match &spec.workload {
        PermanentConfig::Service(service) => {
            !service.internet_access || node.inventory.features.contains(INTERNET_READY_FEATURE)
        }
        _ => true,
    }
}

fn value_reservation(
    reader: &impl Reader,
    workload_id: Uuid,
) -> StorageResult<Option<PermanentReservation>> {
    match reader.get(&RecordKey::PermanentReservation(workload_id))? {
        Some(Record::PermanentReservation(reservation)) => Ok(Some(reservation)),
        None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

fn service(reader: &impl Reader, object: Object) -> Decision<(PermanentResource, ServiceSpec)> {
    let value = permanent::row(reader, object)?;
    let PermanentConfig::Service(spec) = value.spec.workload.clone() else {
        return Err(ErrorCode::InvalidRequest.into());
    };
    Ok((value, spec))
}

/// Whether a host's executor can run this workload: a service, or a VM with a
/// Linux guest.
fn remotely_placed(value: &PermanentResource) -> bool {
    match &value.spec.workload {
        PermanentConfig::Service(_) => true,
        PermanentConfig::Vm(vm) => matches!(vm.boot, VmBoot::Linux { .. }),
        PermanentConfig::Route(_) => false,
    }
}

/// Whether control places this workload on a host and offers it to the
/// executor there. A VM that moves between hosts has its own path.
pub(in crate::apply) fn for_executor(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<bool> {
    Ok(remotely_placed(value)
        && (value.spec.kind() != PermanentKind::Vm
            || permanent::protection(reader, object)? == PermanentProtection::Local))
}

/// A workload that control places through this path.
fn placed(reader: &impl Reader, object: Object) -> Decision<PermanentResource> {
    let value = permanent::row(reader, object)?;
    if !for_executor(reader, object, &value)? {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(value)
}

/// Whether a VM of `project` holds an address on `node`, which lets a host
/// that only runs VMs join that network. Leader commands are applied without
/// their `CommandRules`, and this needs none: an earlier version never gave a
/// VM an address, so none of its entries can meet one here.
fn holds_vm_address(
    reader: &impl Reader,
    project: ProjectScope,
    node: NodeActor,
) -> StorageResult<bool> {
    for assignment in project_network::assignments(reader, project, node)? {
        let held = value_reservation(reader, assignment)?;
        if held.is_some_and(|held| {
            held.node == node
                && permanent_assignment(held.object, held.replica) == assignment
                && matches!(
                    held.object.collection,
                    Collection::Permanent {
                        project: owner,
                        resource_kind: PermanentKind::Vm,
                    } if owner == project
                )
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn admitted(
    reader: &impl Reader,
    node: &Node,
    clock: u64,
    controller: NodeActor,
    time: PlacementTime,
) -> StorageResult<bool> {
    network::mesh_admitted(reader, node, clock, Gate::Controller { controller, time })
}

fn registry_allowed(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    project: ProjectScope,
) -> Decision<bool> {
    Ok(quota
        .limits(reader, EphemeralScope::Project { project })?
        .image_sources
        .contains(&ImageSource::Registry))
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn choose(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    controller: NodeActor,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    time: PlacementTime,
    secret_files: bool,
    service_steps: bool,
) -> Decision<PlacementDecision> {
    if !moves::wanted(reader, object, value, replica)? {
        return Ok(PlacementDecision::blocked(ErrorCode::PermanentBusy));
    }
    let active = moves::moves(reader, object)?;
    let rollout = rollout::rollout(reader, object)?;
    if let Some(trial) = rollout.home_trial {
        if trial.replica == replica && trial.phase == HomeTrialPhase::Withdrawing {
            return Ok(PlacementDecision::blocked(ErrorCode::PermanentBusy));
        }
        // The retiring cover promised its room to this trial. Other homes
        // can claim room again after the trial's home has a reservation.
        if replica != trial.replica
            && replica < value.spec.replica_count()
            && value_reservation(reader, permanent_assignment(object, trial.replica))?.is_none()
        {
            return Ok(PlacementDecision::blocked(ErrorCode::PermanentBusy));
        }
    }
    for (&slot, copy) in &active.standins {
        if copy.yielded
            == Some(YieldedCopy {
                replica,
                generation: value.generation,
            })
            && !moves::over(value, &rollout, copy)
            && value_reservation(reader, permanent_assignment(object, slot))?.is_none()
        {
            return Ok(PlacementDecision::blocked(ErrorCode::PermanentBusy));
        }
    }
    let gate = Gate::Controller { controller, time };
    Ok(place(
        reader,
        holds,
        object,
        replica,
        value,
        gate,
        secret_files,
        service_steps,
    )?
    .decision)
}

struct PlacementSelection {
    decision: PlacementDecision,
    waiting: Option<PlacementBlockReason>,
}

/// Places the slot `replica`, whether or not the service wants it yet.
#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn place(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    gate: Gate,
    secret_files: bool,
    prefer_homes: bool,
) -> Decision<PlacementSelection> {
    let settings = permanent::slot_resource(reader, object, value, replica)?;
    place_with_settings(
        reader,
        holds,
        object,
        replica,
        value,
        &settings,
        gate,
        secret_files,
        prefer_homes,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn place_with_settings(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    replica: u16,
    service: &PermanentResource,
    value: &PermanentResource,
    gate: Gate,
    secret_files: bool,
    prefer_homes: bool,
) -> Decision<PlacementSelection> {
    let blocked = |reason| PlacementSelection {
        decision: PlacementDecision::blocked(reason),
        waiting: None,
    };
    if value.state != PermanentState::Desired
        || permanent::protection(reader, object)? != PermanentProtection::Local
        || permanent::restart_blocked(reader, object, replica, value.generation)?
    {
        return Ok(blocked(ErrorCode::PermanentBusy));
    }
    let clock = maintenance::clock(reader)?.at;
    let assignment = permanent_assignment(object, replica);
    let VolumesPlacement {
        required,
        blocked: volume_block,
    } = volume_target(reader, value, replica)?;
    if let Some(reason) = volume_block {
        return Ok(blocked(reason));
    }
    let held = replicas_by_node(reader, object, service, replica, prefer_homes)?;
    let spread_wait = prefer_homes
        && replica < service.spec.replica_count()
        && rollout::rollout(reader, object)?
            .spread_until
            .get(&replica)
            .is_some_and(|&until| clock < until);
    let rank = |node| held.get(&node).copied().unwrap_or_default();
    let mut candidates = Vec::new();
    let mut waiting = None;
    for node in nodes(reader)? {
        match host_verdict(
            reader,
            holds,
            &node,
            value,
            assignment,
            required,
            clock,
            gate,
            secret_files,
        )? {
            HostVerdict::Candidate(explanation) => candidates.push((explanation, rank(node.id))),
            HostVerdict::Refused(reason)
                if spread_wait
                    && transient_placement_refusal(reason)
                    && network::placement_contact_recent(reader, &node, clock)? =>
            {
                if let Ok(request) = check_host_request(
                    reader,
                    holds,
                    &node,
                    value,
                    assignment,
                    required,
                    clock,
                    gate,
                    secret_files,
                    true,
                )? {
                    if matches!(
                        explain_host_room(reader, &node, &request, object, assignment)?,
                        HostVerdict::Candidate(NodePlacementExplanation {
                            decision: PlacementDecision::Place { .. },
                            ..
                        })
                    ) {
                        let candidate = (rank(node.id), reason);
                        waiting =
                            Some(waiting.map_or(candidate, |old| std::cmp::min(old, candidate)));
                    }
                }
            }
            _ => {}
        }
    }
    // A confirmed refusal applies to this generation on this host. Prefer
    // another host that can actually take the copy, keeping the old one as
    // an option when a volume or available capacity requires it.
    if reader.executor_slots() && value.spec.kind() == PermanentKind::Service {
        if let Some(refused) = super::progress(&OwnerView::reader(reader), object, replica)?
            .filter(|progress| {
                progress.work.generation() == value.generation
                    && matches!(progress.result, RemoteResult::Refused { .. })
            })
            .map(|progress| progress.work.node())
        {
            let order = |id| (rank(id), id);
            let refused_order = order(refused.node_id);
            let retry = candidates
                .iter()
                .filter(|(candidate, _)| {
                    candidate.node != refused
                        && matches!(candidate.decision, PlacementDecision::Place { .. })
                })
                .map(|(candidate, _)| candidate.node)
                .min_by_key(|node| {
                    let candidate = order(node.node_id);
                    (candidate <= refused_order, candidate)
                });
            if let Some(retry) = retry {
                candidates.retain(|(candidate, _)| candidate.node == retry);
                waiting = None;
            }
        }
    }
    let best_homes = candidates
        .iter()
        .filter(|(candidate, _)| matches!(candidate.decision, PlacementDecision::Place { .. }))
        .map(|(_, (homes, _))| *homes)
        .min();
    if let Some(((homes, _), reason)) = waiting {
        if best_homes.is_none_or(|best| homes < best) {
            let code = match reason {
                PlacementBlockReason::ProjectNetworkCleanupPending => {
                    ErrorCode::ProjectNetworkCleanupPending
                }
                _ => ErrorCode::NoEligibleNode,
            };
            return Ok(PlacementSelection {
                decision: PlacementDecision::blocked(code),
                waiting: Some(reason),
            });
        }
    }
    let decision = crate::cluster::summarize_spread(candidates.into_iter().filter_map(
        |(candidate, (homes, temporary))| {
            (!matches!(candidate.decision, PlacementDecision::Place { .. })
                || best_homes == Some(homes))
            .then_some((candidate, temporary))
        },
    ));
    Ok(PlacementSelection {
        decision,
        waiting: None,
    })
}

fn transient_placement_refusal(reason: PlacementBlockReason) -> bool {
    matches!(
        reason,
        PlacementBlockReason::MeshAdmissionMissing
            | PlacementBlockReason::ProjectNetworkCleanupPending
    )
}

pub(in crate::apply) fn architectures(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
) -> Decision<BTreeSet<String>> {
    check(
        reader,
        identity,
        route(OperationId::LookupImage).action(),
        Target::Project(project),
    )?;
    required(reader, project_object(project))?;
    Ok(nodes(reader)?
        .into_iter()
        .filter(|node| eligible(node, project))
        // An earlier host would only refuse the service.
        .filter(|node| node.inventory.features.contains(SERVICE_IMAGE_FEATURE))
        .map(|node| node.inventory.architecture)
        .collect())
}

fn nodes(reader: &impl Reader) -> StorageResult<Vec<Node>> {
    let mut nodes = Vec::new();
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Nodes, after, 128)?;
        if page.is_empty() {
            return Ok(nodes);
        }
        for (index, record) in page {
            after = Some(index.id);
            if let Record::Resource(Resource::Node(node)) = record {
                nodes.push(node);
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(in crate::apply) enum HostVerdict {
    /// A host the service's organisation must not learn about.
    Hidden,
    Refused(PlacementBlockReason),
    /// Passed every host check; the scheduler explanation says whether its
    /// budget fits.
    Candidate(NodePlacementExplanation),
}

/// Judge one host for one replica slot. Placement takes only candidates;
/// the public status also reads the refusals.
#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
pub(in crate::apply) fn host_verdict(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: &Node,
    value: &PermanentResource,
    assignment: Uuid,
    required: Option<NodeActor>,
    clock: u64,
    gate: Gate,
    secret_files: bool,
) -> Decision<HostVerdict> {
    let request = match host_request(
        reader,
        holds,
        node,
        value,
        assignment,
        required,
        clock,
        gate,
        secret_files,
    )? {
        Ok(request) => request,
        Err(refusal) => return Ok(refusal),
    };
    explain_host_room(
        reader,
        node,
        &request,
        permanent::resource_object(value),
        assignment,
    )
}

fn explain_host_room(
    reader: &impl Reader,
    node: &Node,
    request: &PlacementRequest,
    object: Object,
    assignment: Uuid,
) -> Decision<HostVerdict> {
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    if !has_executor_slot(reader, &ledger, request, Some(object), assignment)? {
        return Ok(HostVerdict::Refused(PlacementBlockReason::ExecutorCapacity));
    }
    Ok(HostVerdict::Candidate(crate::cluster::explain_node(
        request,
        PlacementNode {
            node,
            ledger: &ledger,
        },
    )))
}

/// Count reservations from commitment through confirmed teardown. The same
/// ledger includes stand-ins and copies still running under their old permit.
pub(in crate::apply) fn has_executor_slot(
    reader: &impl Reader,
    ledger: &CapacityLedger,
    request: &PlacementRequest,
    object: Option<Object>,
    assignment: Uuid,
) -> StorageResult<bool> {
    if ledger.reservations.contains_key(&assignment)
        || !needs_executor_slot(reader, request, object)?
    {
        return Ok(true);
    }
    let mut occupied = 0;
    for reservation in ledger.reservations.values() {
        if reservation_uses_executor(reader, reservation)? {
            occupied += 1;
            if occupied == HOST_EXECUTION_SLOTS {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(in crate::apply) fn needs_executor_slot(
    reader: &impl Reader,
    request: &PlacementRequest,
    object: Option<Object>,
) -> StorageResult<bool> {
    Ok(reader.executor_slots()
        && request.bucket == Bucket::Permanent
        && request.workload_kind == WorkloadKind::General
        && uses_executor(request.role, object, reader)?)
}

pub(in crate::apply) fn reservation_uses_executor(
    reader: &impl Reader,
    reservation: &ReservationRequest,
) -> StorageResult<bool> {
    if reservation.bucket != Bucket::Permanent || reservation.workload_kind != WorkloadKind::General
    {
        return Ok(false);
    }
    let object = if reservation.role == HostRole::Vm {
        value_reservation(reader, reservation.workload_id)?.map(|slot| slot.object)
    } else {
        None
    };
    uses_executor(reservation.role, object, reader)
}

fn uses_executor(
    role: HostRole,
    object: Option<Object>,
    reader: &impl Reader,
) -> StorageResult<bool> {
    match (role, object) {
        (HostRole::Container, _) => Ok(true),
        (HostRole::Vm, Some(object)) => {
            Ok(permanent::protection(reader, object)? == PermanentProtection::Local)
        }
        _ => Ok(false),
    }
}

/// Every check of [`host_verdict`] apart from the host's room: what the
/// replica asks of a host that passes, or why the host is refused.
#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
pub(in crate::apply) fn host_request(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: &Node,
    value: &PermanentResource,
    assignment: Uuid,
    required: Option<NodeActor>,
    clock: u64,
    gate: Gate,
    secret_files: bool,
) -> Decision<Result<PlacementRequest, HostVerdict>> {
    check_host_request(
        reader,
        holds,
        node,
        value,
        assignment,
        required,
        clock,
        gate,
        secret_files,
        false,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn check_host_request(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    node: &Node,
    value: &PermanentResource,
    assignment: Uuid,
    required: Option<NodeActor>,
    clock: u64,
    gate: Gate,
    secret_files: bool,
    allow_transient: bool,
) -> Decision<Result<PlacementRequest, HostVerdict>> {
    use PlacementBlockReason::*;
    let cluster = &node.cluster;
    let has_role = cluster.roles.host.contains(&host_role(&value.spec));
    if cluster.tenancy
        != (NodeTenancy::Dedicated {
            organisation_id: value.project.organisation_id,
        })
    {
        // Another organisation's host stays invisible. A shared host that
        // offers containers only says that it is not dedicated.
        return Ok(Err(if cluster.tenancy == NodeTenancy::Shared && has_role {
            HostVerdict::Refused(TenancyNotDedicated)
        } else {
            HostVerdict::Hidden
        }));
    }
    let actor = NodeActor {
        node_id: node.id,
        incarnation: cluster.incarnation,
    };
    let refusal = if !node.provides(Ability::Assignments) {
        Some(PlatformUnsupported)
    } else if !has_role {
        Some(RoleMissing)
    } else if cluster.state == NodeState::Joining {
        Some(HostJoining)
    } else if cluster.state == NodeState::Removed {
        Some(HostRemoved)
    } else if cluster.placement.fenced {
        Some(HostFenced)
    } else if cluster.placement.draining {
        Some(HostDraining)
    } else if cluster.identity.enrolment_public_key.is_none() {
        Some(HostNotEnrolled)
    } else if required.is_some_and(|required| required != actor) {
        Some(VolumeHostMismatch)
    } else if !supported(node, &value.spec, secret_files) {
        Some(HostOutdated)
    } else if !allow_transient && !network::mesh_admitted(reader, node, clock, gate)? {
        Some(MeshAdmissionMissing)
    } else if !internet_ready(node, &value.spec) {
        Some(InternetAccessUnavailable)
    } else if !storage::models::ready_on(reader, &value.spec.model_ids(), node.id)? {
        Some(ModelNotReady)
    } else {
        None
    };
    debug_assert!(refusal.is_some() || eligible_host(node, value));
    if let Some(reason) = refusal {
        return Ok(Err(HostVerdict::Refused(reason)));
    }
    if let Some(reason) = project_network::refusal(reader, value.project, actor, assignment)? {
        if !allow_transient || !transient_placement_refusal(reason) {
            return Ok(Err(HostVerdict::Refused(reason)));
        }
    }
    let request = value
        .spec
        .placement_for(value.project, node)
        .ok_or(StoreError::Corrupt)?;
    if !holds.allows(reader, node.id, clock, assignment, &request)? {
        return Ok(Err(HostVerdict::Refused(CapacityHeld)));
    }
    Ok(Ok(request))
}

/// Whether `node` could take `value` now if its volumes were there.
pub(in crate::apply) fn fits_on(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    value: &PermanentResource,
    node: &Node,
) -> Decision<bool> {
    let verdict = host_verdict(
        reader,
        holds,
        node,
        value,
        permanent_assignment(permanent::resource_object(value), 0),
        None,
        maintenance::clock(reader)?.at,
        Gate::Committed,
        true,
    )?;
    Ok(matches!(
        verdict,
        HostVerdict::Candidate(NodePlacementExplanation {
            decision: PlacementDecision::Place { .. },
            ..
        })
    ))
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::apply) enum ReleaseRoom {
    Available,
    Unavailable,
    ExecutorCapacity,
    Unknown,
}

impl ReleaseRoom {
    pub(in crate::apply) fn unavailable(self) -> bool {
        matches!(self, Self::Unavailable | Self::ExecutorCapacity)
    }
}

/// Check room for a stack update, counting returned reservations for a stop-first change.
pub(in crate::apply) fn release_room(
    reader: &impl Reader,
    object: Object,
    earlier: Option<&PermanentResource>,
    spec: &PermanentSpec,
    stopped_writers: &[Object],
) -> Decision<ReleaseRoom> {
    if spec.stopped() {
        return Ok(ReleaseRoom::Available);
    }
    let Some(earlier) = earlier else {
        let project = object.collection.project().ok_or(StoreError::Corrupt)?;
        let candidate =
            permanent::new_permanent(object, project, spec.clone(), PermanentManager::Direct);
        return release_copies_fit(reader, &candidate, stopped_writers);
    };
    if earlier.spec.stopped() || permanent::release_requires_stop(&earlier.spec, spec) {
        let mut candidate = earlier.clone();
        candidate.spec = spec.clone();
        let mut returning = stopped_writers.to_vec();
        returning.push(object);
        return release_copies_fit(reader, &candidate, &returning);
    }
    if earlier.spec.replica_count() < 2
        || spec.replica_count() < 2
        || !earlier.spec.volume_ids().is_empty()
        || !spec.volume_ids().is_empty()
        || permanent::same_copies(&earlier.spec, spec)
    {
        return Ok(ReleaseRoom::Available);
    }
    let mut candidate = earlier.clone();
    candidate.spec = spec.clone();
    let Some(slot) = moves::free_slot(reader, object, earlier)? else {
        return Ok(ReleaseRoom::Unavailable);
    };
    if !permanent::quota_allows_one_more(reader, &environment::Quota, &candidate)? {
        return Ok(ReleaseRoom::Unavailable);
    }
    let selection = place_with_settings(
        reader,
        &environment::Holds,
        object,
        slot,
        earlier,
        &candidate,
        Gate::Committed,
        true,
        true,
    )?;
    if matches!(selection.decision, PlacementDecision::Place { .. }) || selection.waiting.is_some()
    {
        return Ok(ReleaseRoom::Available);
    }
    Ok(
        if nodes(reader)?
            .iter()
            .any(|node| reports_release_room(node, &candidate))
        {
            ReleaseRoom::Unavailable
        } else {
            ReleaseRoom::Unknown
        },
    )
}

fn reports_release_room(node: &Node, value: &PermanentResource) -> bool {
    node.provides(Ability::Assignments)
        && node.inventory.reported_at > 0
        && node.inventory.logical_cpus > 0
        && node.inventory.memory_bytes > 0
        && node.cluster.state == NodeState::Active
        && node.cluster.roles.host.contains(&HostRole::Container)
        && node.cluster.identity.enrolment_public_key.is_some()
        && node.cluster.tenancy
            == (NodeTenancy::Dedicated {
                organisation_id: value.project.organisation_id,
            })
}

pub(in crate::apply) fn transfer_room(
    reader: &impl Reader,
    object: Object,
    spec: &PermanentSpec,
    stopped_writers: &[Object],
) -> Decision<ReleaseRoom> {
    let project = object.collection.project().ok_or(StoreError::Corrupt)?;
    let candidate =
        permanent::new_permanent(object, project, spec.clone(), PermanentManager::Direct);
    release_copies_fit(reader, &candidate, stopped_writers)
}

/// Simulate all desired slots together on private ledgers. A stop-first
/// change returns the old reservations, and each simulated copy takes room
/// that the next copy cannot count again.
fn release_copies_fit(
    reader: &impl Reader,
    value: &PermanentResource,
    stopped_writers: &[Object],
) -> Decision<ReleaseRoom> {
    let object = permanent::resource_object(value);
    let clock = maintenance::clock(reader)?.at;
    let view = OwnerView::reader(reader);
    let nodes = nodes(reader)?;
    if !nodes.iter().any(|node| reports_release_room(node, value)) {
        return Ok(ReleaseRoom::Unknown);
    }
    let mut returned = BTreeSet::new();
    for &writer in stopped_writers {
        if let Some(Resource::Permanent(earlier)) = object_resource(reader, writer)? {
            let slots = 0..permanent::replica_span(reader, writer, &earlier)?;
            returned.extend(
                slots
                    .chain(moves::standin_slots(reader, writer)?)
                    .map(|slot| permanent_assignment(writer, slot)),
            );
        }
    }
    let mut ledgers = nodes
        .into_iter()
        .map(|node| {
            let mut ledger = mutation::cluster_view::ledger(&view, node.id)?;
            ledger
                .reservations
                .retain(|assignment, _| !returned.contains(assignment));
            Ok((node, ledger))
        })
        .collect::<StorageResult<Vec<_>>>()?;
    for replica in 0..value.spec.replica_count() {
        let volumes = storage::requirements_after_stopping(
            reader,
            object,
            value.project,
            &value.spec.volume_ids(),
            replica,
            stopped_writers,
        )?;
        if matches!(volumes.access, VolumeAccess::Blocked(_)) {
            return Ok(ReleaseRoom::Unavailable);
        }
        let assignment = permanent_assignment(object, replica);
        let mut placed = false;
        let mut executor_full = false;
        for (node, ledger) in &mut ledgers {
            let Ok(request) = host_request(
                reader,
                &environment::Holds,
                node,
                value,
                assignment,
                volumes.node,
                clock,
                Gate::Committed,
                true,
            )?
            else {
                continue;
            };
            let facts = AssignmentFacts {
                slot: Ok(()),
                hold: Ok(()),
                reserved: ledger.reservations.contains_key(&assignment),
            };
            if let Ok(reservation) =
                crate::cluster::admit_assignment(node, ledger, assignment, &request, &facts)
            {
                if !has_executor_slot(reader, ledger, &request, Some(object), assignment)? {
                    executor_full = true;
                    continue;
                }
                if ledger.reserve(node, ledger.revision, reservation).is_ok() {
                    placed = true;
                    break;
                }
            }
        }
        if !placed {
            return Ok(if executor_full {
                ReleaseRoom::ExecutorCapacity
            } else {
                ReleaseRoom::Unavailable
            });
        }
    }
    Ok(ReleaseRoom::Available)
}

/// Scheduler refusals left once every host check has passed.
fn allocation_refusal(code: ErrorCode) -> PlacementBlockReason {
    match code {
        ErrorCode::ArchitectureMismatch => PlacementBlockReason::ArchitectureMismatch,
        _ => PlacementBlockReason::InsufficientBudget,
    }
}

/// The public placement step of each desired replica slot, a pure function
/// of committed state. A slot is placed while it holds a reservation for
/// the current generation. Otherwise it is blocked when committed state
/// leaves no host for it, and pending when a host qualifies or the slot is
/// not control's to place now (older reservation, restart policy, failover
/// protection). Among hosts that refuse, the greatest reason in progress
/// order is shown.
pub(in crate::apply) fn replica_steps(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    object: Object,
    value: &PermanentResource,
) -> Decision<Vec<ReplicaSteps>> {
    if value.state != PermanentState::Desired || !for_executor(reader, object, value)? {
        return Ok(Vec::new());
    }
    let source_allowed = source_allowed(reader, quota, value)?;
    let unresolved = value
        .conditions
        .iter()
        .any(|condition| condition.reason == IMAGE_RESOLUTION_UNCONFIRMED);
    let local = permanent::protection(reader, object)? == PermanentProtection::Local;
    let clock = maintenance::clock(reader)?.at;
    let nodes = nodes(reader)?;
    let mut steps = Vec::new();
    let service = value;
    for replica in 0..service.spec.replica_count() {
        let value = &*permanent::slot_resource(reader, object, service, replica)?;
        let images_pinned = launch_images(reader, object, &value.spec, value.generation)?.is_some();
        let service_block = if !source_allowed {
            Some(PlacementBlockReason::ImageSourceNotAllowed)
        } else if !images_pinned && unresolved {
            Some(PlacementBlockReason::ImagesUnresolved)
        } else {
            None
        };
        let reservation = value_reservation(reader, permanent_assignment(object, replica))?;
        let remote_placement = match reservation {
            // It waits for the runtime of the host that it was promised to,
            // which takes no permit that control sent before it knew.
            Some(held)
                if held.generation == value.generation
                    && !taken(reader, object, replica)?
                    && nodes.iter().any(|node| {
                        node.id == held.node.node_id && runtime_missing(node, &value.spec)
                    }) =>
            {
                RemotePlacementStep::Blocked {
                    reason: PlacementBlockReason::RoleMissing,
                }
            }
            Some(held) if held.generation == value.generation => RemotePlacementStep::Placed {
                node_id: held.node.node_id,
            },
            Some(_) => RemotePlacementStep::Pending,
            None if !local
                || permanent::restart_blocked(reader, object, replica, value.generation)? =>
            {
                RemotePlacementStep::Pending
            }
            None => match service_block {
                Some(reason) => RemotePlacementStep::Blocked { reason },
                None if !images_pinned => RemotePlacementStep::Pending,
                None => host_step(
                    reader, holds, object, replica, service, value, &nodes, clock,
                )?,
            },
        };
        steps.push(ReplicaSteps {
            replica,
            remote_placement,
        });
    }
    Ok(steps)
}

/// Where a VM is that the executor path does not place: one that moves between
/// hosts, or one with a macOS guest. It says so only while the VM holds a
/// reservation for the current generation, and gives no reason to wait.
fn other_vm_steps(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<Vec<ReplicaSteps>> {
    if value.state != PermanentState::Desired
        || value.spec.kind() != PermanentKind::Vm
        || value.spec.stopped()
        || for_executor(reader, object, value)?
    {
        return Ok(Vec::new());
    }
    let held = value_reservation(reader, permanent_assignment(object, 0))?;
    Ok(held
        .filter(|held| held.generation == value.generation)
        .map(|held| ReplicaSteps {
            replica: 0,
            remote_placement: RemotePlacementStep::Placed {
                node_id: held.node.node_id,
            },
        })
        .into_iter()
        .collect())
}

/// Whether control may place the service at all: this installation runs it,
/// its registry is allowed and its images are pinned.
pub(in crate::apply) fn ready(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    object: Object,
    value: &PermanentResource,
) -> Decision<bool> {
    Ok(
        permanent::protection(reader, object)? == PermanentProtection::Local
            && source_allowed(reader, quota, value)?
            && launch_images(reader, object, &value.spec, value.generation)?.is_some(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn host_step(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    replica: u16,
    service: &PermanentResource,
    value: &PermanentResource,
    nodes: &[Node],
    clock: u64,
) -> Decision<RemotePlacementStep> {
    if rollout::rollout(reader, object)?
        .spread_until
        .get(&replica)
        .is_some_and(|&until| clock < until)
    {
        if let Some(reason) = place_with_settings(
            reader,
            holds,
            object,
            replica,
            service,
            value,
            Gate::Committed,
            true,
            true,
        )?
        .waiting
        {
            return Ok(RemotePlacementStep::Blocked { reason });
        }
    }
    let VolumesPlacement { required, blocked } = volume_target(reader, value, replica)?;
    if blocked.is_some() {
        return Ok(RemotePlacementStep::Blocked {
            reason: PlacementBlockReason::VolumeUnavailable,
        });
    }
    if nodes.iter().any(|node| runtime_missing(node, &value.spec)) {
        let chosen = place_with_settings(
            reader,
            holds,
            object,
            replica,
            service,
            value,
            Gate::Committed,
            true,
            true,
        )?
        .decision;
        if chosen_without_runtime(reader, &chosen, &value.spec)? {
            return Ok(RemotePlacementStep::Blocked {
                reason: PlacementBlockReason::RoleMissing,
            });
        }
    }
    let assignment = permanent_assignment(object, replica);
    // Ranked by whether the host could ever take the replica, then by
    // progress, so a host waiting on admission, a network slot, a hold or
    // budget in use is shown over one that never could.
    let mut shown = None;
    for node in nodes {
        let reason = match host_verdict(
            reader,
            holds,
            node,
            value,
            assignment,
            required,
            clock,
            Gate::Committed,
            true,
        )? {
            HostVerdict::Hidden => continue,
            HostVerdict::Refused(reason) => {
                use PlacementBlockReason::*;
                // Only what people see tells the two apart. The rules that
                // voters apply know nothing of a missing runtime.
                let reason = if reason == HostOutdated && runtime_missing(node, &value.spec) {
                    RoleMissing
                } else {
                    reason
                };
                let possible = match reason {
                    InternetAccessUnavailable
                    | ProjectNetworkPoolExhausted
                    | ProjectHostSlicesExhausted
                    | ProjectHostAddressesExhausted
                    | HostProjectNetworkLimit
                    | ProjectNetworkCleanupPending
                    | CapacityHeld
                    | ExecutorCapacity => fits_when_empty(value, node)?,
                    // Only the host that holds the volumes counts, so its
                    // own reason is shown over every other host's mismatch.
                    VolumeHostMismatch => false,
                    // A runtime can come, unlike the role itself.
                    RoleMissing => node.cluster.roles.host.contains(&host_role(&value.spec)),
                    _ => !never_eligible(reason),
                };
                (possible, reason)
            }
            HostVerdict::Candidate(NodePlacementExplanation {
                decision: PlacementDecision::Place { .. },
                ..
            }) => return Ok(RemotePlacementStep::Pending),
            HostVerdict::Candidate(NodePlacementExplanation {
                decision: PlacementDecision::Blocked { reason, .. },
                ..
            }) => (fits_when_empty(value, node)?, allocation_refusal(reason)),
        };
        shown = shown.max(Some(reason));
    }
    Ok(RemotePlacementStep::Blocked {
        reason: shown.map_or(PlacementBlockReason::NoEligibleHost, |(_, reason)| reason),
    })
}

/// Host refusals that no change of state, admission or use can lift.
fn never_eligible(reason: PlacementBlockReason) -> bool {
    use PlacementBlockReason::*;
    matches!(
        reason,
        TenancyNotDedicated | PlatformUnsupported | RoleMissing | HostRemoved
    )
}

/// Whether the host could take the replica with nothing reserved on it:
/// false for an architecture mismatch or a budget below the replica.
fn fits_when_empty(value: &PermanentResource, node: &Node) -> Decision<bool> {
    let request = value
        .spec
        .placement_for(value.project, node)
        .ok_or(StoreError::Corrupt)?;
    let empty = CapacityLedger::default();
    Ok(crate::cluster::allocation(
        &request,
        PlacementNode {
            node,
            ledger: &empty,
        },
    )
    .is_ok())
}

/// Add the derived placement status to a service read. A blocked slot also
/// raises one `placement_blocked` condition naming the lowest blocked slot.
pub(in crate::apply) fn project_status(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    permanent::strip_retired_conditions(value);
    super::readiness::project_silence(reader, object, value)?;
    rollout::project_kept(reader, object, value)?;
    project_expected_holds(reader, object, value)?;
    value.replica_steps = replica_steps(reader, quota, holds, object, value)?;
    project_volume_wait(reader, object, value)?;
    if value.replica_steps.is_empty() {
        value.replica_steps = other_vm_steps(reader, object, value)?;
    }
    project_stopping(reader, object, value)?;
    project_change(reader, quota, holds, object, value)?;
    if let Some((replica, reason)) =
        value
            .replica_steps
            .iter()
            .find_map(|step| match step.remote_placement {
                RemotePlacementStep::Blocked { reason } => Some((step.replica, reason)),
                _ => None,
            })
    {
        value.conditions.push(PermanentCondition {
            reason: reason.reason().into(),
            message: Some(format!("Replica {replica}")),
            ..PermanentConditionType::PlacementBlocked.condition()
        });
    }
    Ok(())
}

/// How long a stopped service may take before a hold on one of its replicas
/// counts as more than its own clean-up. A replica gets 10 seconds to end, and
/// letting go of a volume can take half a minute.
const PLANNED_END_SECONDS: u64 = 120;

/// Leave out the holds that a planned end or a start brings by itself. The
/// host answers "unknown" while it cleans up a replica that has to go, and
/// while a launch is under way. As long as control is in contact with it, the
/// host settles both without anyone's help, so nobody has to clear them.
/// Contact does not prove that the clean-up works, so a hold is left out only
/// where another condition says what the service waits for.
pub(in crate::apply) fn project_expected_holds(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    use PermanentConditionType::{DeletionPending, ReadinessPending, ScalingDown, Stopping};
    if !value
        .conditions
        .iter()
        .any(|condition| PermanentHold::is_start_reason(&condition.reason))
    {
        return Ok(());
    }
    let clock = maintenance::clock(reader)?.at;
    let mut waiting: BTreeMap<usize, BTreeSet<(u16, &str)>> = BTreeMap::new();
    let mut expected = BTreeSet::new();
    for (work, launching) in permanent::held_remote_starts(reader, object)? {
        let slot = permanent::slot_resource(reader, object, value, work.replica)?;
        let movement = moves::slot(reader, object, value, work.replica)?;
        let leaving = value.state == PermanentState::Deleting
            || work.generation() != slot.generation
            || movement.withdrawn
            || (!movement.standin && work.replica >= value.spec.replica_count());
        let (what, carriers) = match (leaving, launching) {
            (true, _) => (
                "end",
                &[Stopping, DeletionPending, ScalingDown, ReadinessPending][..],
            ),
            (false, true) => ("start", &[ReadinessPending][..]),
            (false, false) => continue,
        };
        // The first that is there, of those that have nothing else to say.
        let Some(carrier) = carriers.iter().find_map(|kind| {
            value.conditions.iter().position(|condition| {
                condition.kind == *kind && (*kind == Stopping || condition.message.is_none())
            })
        }) else {
            continue;
        };
        let stopping = &value.conditions[carrier];
        if stopping.kind == Stopping
            && stopping
                .since
                .is_none_or(|since| clock.saturating_sub(since) > PLANNED_END_SECONDS)
        {
            continue;
        }
        let host = match mutation::cluster_view::node_at(reader, work.node()) {
            Ok(host) if host.cluster.state != NodeState::Removed => host,
            Ok(_) | Err(Failure::Rejected(_)) => continue,
            Err(error) => return Err(error),
        };
        if !network::mesh_admitted(reader, &host, clock, Gate::Committed)? {
            continue;
        }
        expected.insert(permanent::hold_message(work));
        waiting
            .entry(carrier)
            .or_default()
            .insert((work.replica, what));
    }
    for (carrier, replicas) in waiting {
        let condition = &mut value.conditions[carrier];
        // This one counts its own replicas.
        if condition.kind == Stopping {
            continue;
        }
        let replicas: Vec<_> = replicas
            .into_iter()
            .map(|(replica, what)| format!("the {what} of replica {replica}"))
            .collect();
        condition.message = Some(format!(
            "Waiting for confirmation of {}",
            replicas.join(" and ")
        ));
    }
    value.conditions.retain(|condition| {
        !PermanentHold::is_start_reason(&condition.reason)
            || condition
                .message
                .as_ref()
                .is_none_or(|message| !expected.contains(message))
    });
    Ok(())
}

/// Say how many replicas of a stopped service are left, and which nodes have
/// to come back before they can confirm that theirs are gone. Control confirms
/// it for a node that was removed, except while a volume is attached there.
fn project_stopping(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    if !value.spec.stopped() {
        return Ok(());
    }
    let standins = moves::standin_slots(reader, object)?;
    let last = permanent::retiring_replica(reader, object, value)?;
    if last.is_none() && standins.is_empty() {
        return Ok(());
    }
    let clock = maintenance::clock(reader)?.at;
    let mut left = 0_u16;
    let mut away = std::collections::BTreeSet::new();
    let mut removed = std::collections::BTreeSet::new();
    let mut attached = std::collections::BTreeSet::new();
    for replica in (0..last.map_or(0, |last| last + 1)).chain(standins) {
        let permit = permanent::report_permit(reader, object, replica)?;
        let held = value_reservation(reader, permanent_assignment(object, replica))?;
        if permit.is_none() && held.is_none() {
            continue;
        }
        left += 1;
        let Some(permit) = permit else { continue };
        match mutation::cluster_view::node_at(reader, permit.node) {
            Ok(host) if host.cluster.state != NodeState::Removed => {
                if !network::mesh_admitted(reader, &host, clock, Gate::Committed)? {
                    away.insert(permit.node.node_id);
                }
            }
            // It does not come back to confirm anything.
            Ok(_) | Err(Failure::Rejected(_)) => {
                let nodes = if storage::has_grants(reader, permit)? {
                    &mut attached
                } else {
                    &mut removed
                };
                nodes.insert(permit.node.node_id);
            }
            Err(error) => return Err(error),
        }
    }
    let Some(condition) = value
        .conditions
        .iter_mut()
        .find(|condition| condition.kind == PermanentConditionType::Stopping)
    else {
        return Ok(());
    };
    let mut message = match left {
        0 => "The last copy has stopped and is being cleaned up.".to_owned(),
        1 => "1 copy still has to stop.".to_owned(),
        left => format!("{left} copies still have to stop."),
    };
    let named = |nodes: std::collections::BTreeSet<Uuid>| {
        let noun = if nodes.len() == 1 { "node" } else { "nodes" };
        let ids: Vec<_> = nodes.iter().map(Uuid::to_string).collect();
        format!("{noun} {}", ids.join(", "))
    };
    if !(away.is_empty() && removed.is_empty() && attached.is_empty()) {
        condition.reason = "host_unreachable".into();
    }
    if !away.is_empty() {
        message.push_str(&format!(
            " Waiting for contact with {} to confirm it.",
            named(away)
        ));
    }
    if !removed.is_empty() {
        message.push_str(&format!(
            " Control confirms it for {}, which left the cluster, once nothing can run there any more.",
            named(removed)
        ));
    }
    if !attached.is_empty() {
        message.push_str(&format!(
            " An operator first has to give up the volume copy on {}, which left the cluster.",
            named(attached)
        ));
    }
    condition.message = Some(message);
    Ok(())
}

/// Say how far a change of the settings is, and whether it waits for a new
/// copy. When new copies never become healthy, it stays at that.
fn project_change(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    if value.state != PermanentState::Desired || value.spec.stopped() {
        return Ok(());
    }
    let rollout = rollout::rollout(reader, object)?;
    let moves = moves::moves(reader, object)?;
    let extra = moves
        .standins
        .iter()
        .find(|(_, copy)| {
            copy.reason == MoveReason::Change
                && copy.replaces.is_none()
                && !moves::over(value, &rollout, copy)
        })
        .map(|(&slot, _)| slot);
    let count = value.spec.replica_count();
    let mut new = Vec::new();
    for slot in 0..count {
        if !rollout::outdated(reader, object, value, &rollout, slot)? {
            new.push(slot);
        }
    }
    let changed = new.len();
    if changed == usize::from(count) && extra.is_none() {
        return Ok(());
    }
    let clock = maintenance::clock(reader)?.at;
    let can_plan = ready(reader, quota, object, value)?;
    let mut waiting = false;
    let mut waiting_for_room = false;
    let mut waiting_for_spread = None;
    for slot in new.into_iter().chain(extra) {
        let missing = readiness::ready(reader, object, slot, clock)?.is_none();
        waiting |= missing;
        if missing
            && can_plan
            && slot < count
            && value_reservation(reader, permanent_assignment(object, slot))?.is_none()
        {
            let placement = place(
                reader,
                holds,
                object,
                slot,
                value,
                Gate::Committed,
                true,
                true,
            )?;
            waiting_for_spread = waiting_for_spread.or(placement.waiting);
            waiting_for_room |= placement.waiting.is_none()
                && !matches!(placement.decision, PlacementDecision::Place { .. });
        }
    }
    let current_extra =
        extra.is_some_and(|slot| moves.standins[&slot].generation == value.generation);
    if !waiting && changed < usize::from(count) && !current_extra && can_plan {
        let room = match moves::free_slot(reader, object, value)? {
            Some(slot) if permanent::quota_allows_one_more(reader, quota, value)? => {
                matches!(
                    place(
                        reader,
                        holds,
                        object,
                        slot,
                        value,
                        Gate::Committed,
                        true,
                        true
                    )?
                    .decision,
                    PlacementDecision::Place { .. }
                )
            }
            _ => false,
        };
        waiting_for_room |= !room;
    }
    let mut condition = PermanentConditionType::Changing.condition();
    let mut message = format!("{changed} of {count} copies have the new settings.");
    if waiting_for_room {
        condition.reason = "waiting_for_room".into();
        message.push_str(" Waiting for room for one more copy so the earlier copies can stay.");
    } else if let Some(reason) = waiting_for_spread {
        condition.reason = reason.reason().into();
        message.push_str(" Waiting briefly for a host with fewer copies.");
    } else if waiting {
        condition.reason = "waiting_for_new_copy".into();
        message.push_str(" No other copy stops until the newest one is healthy.");
    }
    condition.message = Some(message);
    value.conditions.push(condition);
    Ok(())
}

/// Derive contact from the volume host's reservation. An edit can leave
/// the new generation pending while the previous writer still has to stop.
fn project_volume_wait(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    // Writable volumes require a single desired replica.
    let [step] = value.replica_steps.as_slice() else {
        return Ok(());
    };
    let replica = step.replica;
    let slot = permanent::slot_resource(reader, object, value, replica)?;
    let generation = slot.generation;
    let volumes = slot.spec.volume_ids();
    drop(slot);
    if volumes.is_empty() && step.remote_placement != RemotePlacementStep::Pending {
        return Ok(());
    }
    let Some(held) = value_reservation(reader, permanent_assignment(object, replica))? else {
        return Ok(());
    };
    let permit = permanent::report_permit(reader, object, replica)?;
    if held.generation != generation {
        // The edit may also change the volumes. Attribute this wait only to
        // an outstanding writer or a volume still pinned to the same host.
        let writer = match permit {
            Some(p) if p.node == held.node && p.generation == held.generation => {
                storage::has_grants(reader, p)?
            }
            _ => false,
        };
        if !writer && volume_target(reader, value, replica)?.required != Some(held.node) {
            return Ok(());
        }
    }
    let host = match mutation::cluster_view::node_at(reader, held.node) {
        Ok(host) => host,
        Err(Failure::Rejected(ErrorCode::NotFound | ErrorCode::StaleIncarnation)) => return Ok(()),
        Err(error) => return Err(error),
    };
    // A local reconciler maintains its own conditions.
    if serves_own_volumes(&host) || !keeps(&host, value) {
        return Ok(());
    }
    let clock = maintenance::clock(reader)?.at;
    if !network::mesh_admitted(reader, &host, clock, Gate::Committed)? {
        set_volume_wait(
            value,
            replica,
            Some("is waiting for contact with the node that holds its volume."),
        );
        return Ok(());
    }
    let Some(permit) = permit else {
        return Ok(());
    };
    let work = PermanentWork {
        object,
        replica,
        permit,
    };
    if permit.generation != generation
        || permit.node != held.node
        || !storage::has_grants(reader, permit)?
        || storage::consumer_stopped(reader, work)?
    {
        return Ok(());
    }
    let requirements = storage::requirements(
        reader,
        object,
        value.project,
        &volumes,
        replica,
        Some(permit),
    )?;
    if matches!(requirements.access, VolumeAccess::Blocked(_)) {
        return Ok(());
    }
    let pending = requirements.access == VolumeAccess::RequiresAttachment
        && progress(reader, work)?.is_none();
    set_volume_wait(
        value,
        replica,
        pending.then_some("is waiting for its assigned node to confirm volume attachment."),
    );
    Ok(())
}

// Replace a generic wait from the last refresh in this view only, and
// remove it when the host confirms attachment.
fn set_volume_wait(value: &mut PermanentResource, replica: u16, wait: Option<&str>) {
    let label = format!("Replica {replica}");
    value.conditions.retain(|c| {
        c.kind != PermanentConditionType::VolumeNotReady || c.message.as_ref() != Some(&label)
    });
    if let Some(wait) = wait {
        let mut condition = PermanentConditionType::VolumeNotReady.condition();
        condition.message = Some(format!("{label} {wait}"));
        value.conditions.push(condition);
    }
}

/// The next step that moves this service off its draining hosts, if one is
/// due. A pure function of committed state and the controller's own admission
/// clock, so a restart of control or of a host changes nothing.
///
/// A started copy first gets an extra copy elsewhere, and stops once that one
/// is ready. A slot where nothing runs just moves. Without room elsewhere a
/// copy stays where it is and the drain waits. A slot that ended
/// for good needs no cover, and if the extra copy did without an error, the
/// copy moves without one. After an error it stays: elsewhere it may fail too.
/// A service with volumes stays with them: it stops once no service that can
/// move is left on the host, and comes back when the host does.
#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn due_move(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    controller: NodeActor,
    object: Object,
    value: &PermanentResource,
    time: PlacementTime,
    secret_files: bool,
    service_steps: bool,
) -> Decision<Option<ServiceMove>> {
    if value.state != PermanentState::Desired
        || permanent::protection(reader, object)? != PermanentProtection::Local
    {
        return Ok(None);
    }
    let clock = maintenance::clock(reader)?.at;
    let moves = moves::moves(reader, object)?;
    let rollout = rollout::rollout(reader, object)?;
    let generation = |slot: u16| match moves.standins.get(&slot) {
        Some(copy) => copy.generation,
        None => rollout.kept.get(&slot).copied().unwrap_or(value.generation),
    };
    let proven = |slot| rollout.proven(generation(slot), value.generation);
    let gate = Gate::Controller { controller, time };
    let fits_under = |slot, gate| -> Decision<bool> {
        Ok(matches!(
            place(
                reader,
                holds,
                object,
                slot,
                value,
                gate,
                secret_files,
                service_steps
            )?
            .decision,
            PlacementDecision::Place { .. }
        ))
    };
    let fits = |slot| fits_under(slot, gate);
    let serving_copy = |slot| -> Decision<Option<readiness::ReadyReplica>> {
        Ok(readiness::ready(reader, object, slot, clock)?.filter(|copy| copy.host_eligible))
    };
    let proves = |slot, watch: &mut Option<u16>| -> Decision<bool> {
        let Some(copy) = serving_copy(slot)? else {
            return Ok(false);
        };
        match rollout::proof(reader, value, &rollout, copy.work, clock)? {
            rollout::Proof::Given if !service_steps || proven(slot) => Ok(true),
            rollout::Proof::Running => Ok(false),
            rollout::Proof::Given | rollout::Proof::Unseen(_) => {
                watch.get_or_insert(slot);
                Ok(false)
            }
        }
    };
    // The copy in `slot` serves from a host that is not draining.
    let settled = |slot| -> Decision<bool> {
        Ok(match serving_copy(slot)? {
            Some(copy) => !moves::draining(reader, copy.work.node())?,
            None => false,
        })
    };
    // The committed report, which stays when a restart of control only makes
    // the readiness look old.
    let reported = |slot| {
        value
            .observed
            .iter()
            .find(|report| report.replica == slot && report.generation == generation(slot))
            .map(|report| report.state)
    };
    // The restart policy starts nothing more in this slot.
    let ended = |slot| permanent::restart_suppressed(reader, object, slot, generation(slot));
    let finished = |slot| -> Decision<bool> {
        Ok(ended(slot)?
            && super::progress(&OwnerView::reader(reader), object, slot)?.is_some_and(|last| {
                last.work.generation() == generation(slot)
                    && matches!(last.result, RemoteResult::Exited { exit_status: 0, .. })
            }))
    };
    // When giving up a healthy copy, every other copy must keep serving.
    // A copy in a crash loop can report Ready between exits.
    let others_stay =
        |replica, retiring: Option<u16>, proof: bool, watch: &mut Option<u16>| -> Decision<bool> {
            let mut available = |slot| -> Decision<bool> {
                if proof {
                    proves(slot, watch)
                } else {
                    Ok(serving_copy(slot)?.is_some())
                }
            };
            for slot in (0..value.spec.replica_count()).filter(|slot| Some(*slot) != replica) {
                if finished(slot)? {
                    continue;
                }
                let ready = if service_steps {
                    available(slot)?
                } else {
                    reported(slot) == Some(ReplicaState::Ready)
                };
                if ready && !moves::slot(reader, object, value, slot)?.withdrawn {
                    continue;
                }
                let mut covered = false;
                if service_steps {
                    for (&extra, cover) in &moves.standins {
                        if Some(extra) != retiring
                            && cover.home == slot
                            && !moves::over(value, &rollout, cover)
                            && available(extra)?
                        {
                            covered = true;
                            break;
                        }
                    }
                }
                if !covered {
                    return Ok(false);
                }
            }
            Ok(true)
        };
    let reservation = |slot| value_reservation(reader, permanent_assignment(object, slot));
    let keeps_failing = |slot| -> Decision<bool> {
        let Some(held) = reservation(slot)? else {
            return Ok(false);
        };
        let generation = generation(slot);
        let Some(entry) =
            super::progress(&OwnerView::reader(reader), object, slot)?.filter(|entry| {
                entry.work.generation() == generation && entry.work.node() == held.node
            })
        else {
            return Ok(false);
        };
        let node = match mutation::cluster_view::node_at(reader, held.node) {
            Ok(node) => node,
            Err(Failure::Rejected(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        if !network::mesh_admitted(reader, &node, clock, Gate::Committed)? {
            return Ok(false);
        }
        Ok(match entry.result {
            RemoteResult::Accepted
            | RemoteResult::Exited {
                exit_status: 1.., ..
            } => rollout::keeps_failing(&rollout, slot, generation, held.node),
            RemoteResult::Started | RemoteResult::Probe { .. }
                if permanent::report_permit(reader, object, slot)? == Some(entry.work.permit) =>
            {
                super::readiness::health(reader, entry.work.permit)?.rollout_failing(clock)
            }
            _ => false,
        })
    };
    let can_replace_unready = |slot| -> Decision<bool> {
        if proven(slot) {
            return Ok(false);
        }
        let generation = generation(slot);
        let progress = super::progress(&OwnerView::reader(reader), object, slot)?
            .filter(|entry| entry.work.generation() == generation);
        Ok(match progress.map(|entry| entry.result) {
            Some(RemoteResult::Accepted) => true,
            Some(RemoteResult::Exited { exit_status, .. }) if exit_status != 0 => {
                permanent::restart_blocked(reader, object, slot, generation)?
            }
            _ => false,
        })
    };
    let keeps_earlier_settings = |home| -> Decision<bool> {
        for (&slot, copy) in &moves.standins {
            if copy.reason == MoveReason::Drain
                && copy.home == home
                && copy.generation == generation(home)
                && !moves::over(value, &rollout, copy)
                && serving_copy(slot)?.is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let startup = |slot| {
        moves.trials.get(&slot).copied().or_else(|| {
            rollout
                .home_trial
                .filter(|trial| trial.replica == slot)
                .and_then(|trial| trial.startup)
        })
    };
    let mut settle_room = None;
    for (&slot, copy) in moves.standins.iter().filter(|_| service_steps) {
        if moves::over(value, &rollout, copy) {
            continue;
        }
        let held = reservation(slot)?;
        if let Some(held) = held {
            if moves::gone(reader, held.node)?
                || (copy.replaces.is_some() && moves::draining(reader, held.node)?)
            {
                return Ok(Some(ServiceMove::Retire { slot }));
            }
        }
        if let Some(source) = copy.replaces {
            if settled(slot)? && proves(slot, &mut settle_room)? {
                return Ok(Some(ServiceMove::Retire { slot: source }));
            }
            if held.is_none() && !fits(slot)? && !fits_under(slot, Gate::Committed)? {
                if let Some(yielded) = copy.yielded {
                    if moves::slot(reader, object, value, yielded.replica)?.withdrawn {
                        continue;
                    }
                }
                return Ok(Some(ServiceMove::Retire { slot }));
            }
        }
    }
    let live = |reason| {
        moves
            .standins
            .iter()
            .filter(move |(_, copy)| copy.reason == reason)
            .filter(|(_, copy)| copy.replaces.is_none())
            .filter(|(_, copy)| !moves::over(value, &rollout, copy))
            .map(|(&slot, _)| slot)
    };
    // A change goes first: the copies it replaces leave a draining host by
    // themselves. While it only waits, the drain goes on with extra copies of
    // its own, because new settings may never become healthy.
    let mut unseen = None;
    let mut healthy = |slot, proof: bool| -> Decision<bool> {
        if proof {
            proves(slot, &mut unseen)
        } else {
            Ok(serving_copy(slot)?.is_some())
        }
    };
    let extra = match moves
        .standins
        .iter()
        .find(|(_, copy)| copy.reason == MoveReason::Change && copy.replaces.is_none())
    {
        Some((&slot, copy)) => {
            let leaving = moves::over(value, &rollout, copy);
            let new = copy.generation == value.generation;
            let proves = !leaving;
            Some(change::Extra {
                slot,
                healthy: healthy(slot, proves)? || (new && proves && finished(slot)?),
                protected: proven(slot) && !keeps_failing(slot)?,
                new,
                leaving,
            })
        }
        None => None,
    };
    let needs_home_proof = |copy: &StandIn| {
        service_steps
            && copy.reason == MoveReason::Drain
            && copy.generation != generation(copy.home)
    };
    let mut drain_waits_for_proof = false;
    let mut copies = Vec::new();
    for slot in 0..value.spec.replica_count() {
        let old = rollout::outdated(reader, object, value, &rollout, slot)?;
        let earlier_cover = moves.standins.values().any(|copy| {
            copy.home == slot && needs_home_proof(copy) && !moves::over(value, &rollout, copy)
        });
        drain_waits_for_proof |= earlier_cover;
        let healthy = healthy(
            slot,
            earlier_cover || !proven(slot) || (!old && !rollout.kept.contains_key(&slot)),
        )?;
        copies.push(change::Copy {
            slot,
            old,
            healthy,
            replaceable: service_steps
                && old
                && !healthy
                && !rollout.in_place_failed
                && reservation(slot)?.is_some()
                && !moves::slot(reader, object, value, slot)?.withdrawn
                && can_replace_unready(slot)?
                && !keeps_earlier_settings(slot)?,
            ended: if old { ended(slot)? } else { finished(slot)? },
        });
    }
    let changing = copies.iter().any(|copy| copy.old);
    // While only the extra copy still has to stop, nobody asks.
    if service_steps
        && (changing
            || rollout.unproven
            || drain_waits_for_proof
            || rollout.home_trial.is_some()
            || extra.is_some_and(|extra| !extra.leaving))
    {
        if let Some(slot) = unseen {
            return Ok(Some(ServiceMove::Settle { slot }));
        }
    }
    if service_steps {
        if let Some(trial) = rollout.home_trial {
            let replica = trial.replica;
            let held = reservation(replica)?;
            let permit = permanent::report_permit(reader, object, replica)?;
            let host = held
                .map(|held| held.node)
                .or(permit.map(|permit| permit.node));
            let timed_out = trial.phase != HomeTrialPhase::Starting
                || trial.startup.is_some_and(|startup| clock >= startup.until);
            let interrupted = if let Some(host) = host {
                match mutation::cluster_view::node_at(reader, host) {
                    Ok(node) => {
                        !keeps(&node, value)
                            || (timed_out
                                && !network::mesh_admitted(reader, &node, clock, Gate::Committed)?)
                    }
                    Err(Failure::Rejected(_)) => true,
                    Err(error) => return Err(error),
                }
            } else {
                trial.phase == HomeTrialPhase::Restoring
                    && !permanent::restart_blocked(reader, object, replica, generation(replica))?
                    && !fits_under(replica, Gate::Committed)?
                    && !restoring_home_waits_for_network_cleanup(
                        reader,
                        holds,
                        object,
                        value,
                        trial,
                        clock,
                        secret_files,
                    )?
            };
            if interrupted {
                // This stops only the rollout trial. Normal permit, lease
                // and reservation handling still owns the copy on the host.
                return Ok(Some(ServiceMove::AbandonHomeTrial { replica }));
            }
            if trial.phase == HomeTrialPhase::Withdrawing {
                if held.is_none() && permit.is_none() {
                    return Ok(Some(ServiceMove::RestoreHome { replica }));
                }
            } else if copies
                .iter()
                .any(|copy| copy.slot == replica && (copy.healthy || copy.ended))
            {
                return Ok(Some(ServiceMove::KeepHome { replica }));
            } else if trial.phase == HomeTrialPhase::Starting {
                match trial.startup {
                    Some(startup) if clock >= startup.until => {
                        return Ok(Some(ServiceMove::EndHomeTrial { replica }));
                    }
                    None if !moves.standins.values().any(|copy| copy.retiring) => {
                        return Ok(Some(ServiceMove::Trial { slot: replica }));
                    }
                    _ => {}
                }
            }
        }
        if !changing && rollout.home_trial.is_none() {
            if let Some(extra) = extra.filter(|copy| copy.new && copy.healthy && !copy.leaving) {
                if settled(extra.slot)? {
                    let mut missing = Vec::new();
                    for copy in &copies {
                        if copy.healthy || copy.ended {
                            continue;
                        }
                        let mut covered = false;
                        for slot in live(MoveReason::Drain) {
                            if moves.standins[&slot].home == copy.slot
                                && generation(slot) == value.generation
                                && settled(slot)?
                                && proves(slot, &mut settle_room)?
                            {
                                covered = true;
                                break;
                            }
                        }
                        if !covered {
                            missing.push(copy.slot);
                        }
                    }
                    match missing.as_slice() {
                        [] => return Ok(Some(ServiceMove::Retire { slot: extra.slot })),
                        [home] if reservation(*home)?.is_none() => {
                            let selection = place(
                                reader,
                                holds,
                                object,
                                *home,
                                value,
                                Gate::Committed,
                                secret_files,
                                service_steps,
                            )?;
                            if selection.waiting.is_none()
                                && !matches!(selection.decision, PlacementDecision::Place { .. })
                            {
                                let previous_cover = live(MoveReason::Drain)
                                    .find(|slot| moves.standins[slot].home == *home);
                                return Ok(Some(match previous_cover {
                                    Some(slot) => ServiceMove::Retire { slot },
                                    None => ServiceMove::AdoptExtra {
                                        slot: extra.slot,
                                        home: *home,
                                    },
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    // Until the images are known, nobody can say that a new copy would start
    // at all.
    if service_steps
        && rollout.home_trial.is_none()
        && ((changing && ready(reader, quota, object, value)?) || (!changing && extra.is_some()))
    {
        let step = match change::due(&copies, extra) {
            change::Due::Finish => extra
                .filter(|extra| !extra.leaving)
                .map(|extra| ServiceMove::Retire { slot: extra.slot }),
            change::Due::Cover { home } => {
                let mut yields = false;
                let mut covered = false;
                let mut retained = false;
                for slot in live(MoveReason::Drain) {
                    let cover = &moves.standins[&slot];
                    if cover.home == home && reported(slot) == Some(ReplicaState::Ready) {
                        covered = true;
                        retained |= cover
                            .yielded
                            .is_some_and(|copy| copy.generation == value.generation);
                    }
                    yields |= reservation(slot)?.is_none() && fits(slot)?;
                }
                let spare = !yields && permanent::quota_allows_one_more(reader, quota, value)?;
                let slot = moves::free_slot(reader, object, value)?.filter(|_| spare);
                let serves = serving_copy(home)?.is_some();
                match slot {
                    // The room goes to a copy that has to leave its host.
                    _ if yields => None,
                    Some(slot) if fits(slot)? => Some(ServiceMove::StartNew { home }),
                    // After a restart control first has to admit every host
                    // again. Do not take that for a full cluster.
                    Some(slot) if fits_under(slot, Gate::Committed)? => None,
                    // A full cluster can reuse room held by an old copy that
                    // has never proved its settings and is not serving.
                    // Leave the room alone while a drain cover serves for it.
                    _ if !(!change::in_place(&copies, home)
                        || serves
                        || proven(home)
                        || rollout.in_place_failed
                        || retained
                        || covered && reservation(home)?.is_some())
                        && takes_over(reader, holds, value, home, clock, gate, secret_files)? =>
                    {
                        Some(ServiceMove::Replace { replica: home })
                    }
                    _ => None,
                }
            }
            change::Due::Replace { slot } => {
                // The change's extra can cover this replacement only once.
                // Other homes need their own proven copy first.
                let retiring = extra.map(|copy| copy.slot);
                (serving_copy(slot)?.is_none()
                    || others_stay(Some(slot), retiring, true, &mut settle_room)?)
                .then_some(ServiceMove::Replace { replica: slot })
            }
            // The room for the extra copy went to something else before it was
            // placed. Give it up, so the change goes on without.
            change::Due::AwaitHealthy { slot }
                if moves.standins.contains_key(&slot)
                    && reservation(slot)?.is_none()
                    && permanent::report_permit(reader, object, slot)?.is_none()
                    && !permanent::restart_blocked(reader, object, slot, value.generation)?
                    && !fits(slot)?
                    && !fits_under(slot, Gate::Committed)? =>
            {
                Some(ServiceMove::Retire { slot })
            }
            change::Due::GiveUp { slot } if reported(slot) != Some(ReplicaState::Ready) => {
                Some(ServiceMove::Retire { slot })
            }
            change::Due::AwaitHealthy { .. }
            | change::Due::GiveUp { .. }
            | change::Due::AwaitGone { .. } => None,
        };
        if step.is_some() {
            return Ok(step);
        }
        if changing && !rollout.in_place_failed {
            for copy in &copies {
                if copy.old
                    && !copy.healthy
                    && proven(copy.slot)
                    && keeps_failing(copy.slot)?
                    && !moves::slot(reader, object, value, copy.slot)?.withdrawn
                    && takes_over(reader, holds, value, copy.slot, clock, gate, secret_files)?
                {
                    return Ok(Some(ServiceMove::TryReplace { replica: copy.slot }));
                }
            }
        }
    }
    // The extra copy of a change that waits, as long as it is not ready.
    let stuck = extra
        .filter(|copy| {
            !copy.leaving && !copy.protected && reported(copy.slot) != Some(ReplicaState::Ready)
        })
        .map(|copy| copy.slot);
    if let Some(slot) = stuck {
        if let Some(held) = reservation(slot)? {
            if moves::draining(reader, held.node)? {
                return Ok(Some(ServiceMove::Retire { slot }));
            }
            if service_steps {
                for copy in &copies {
                    if !copy.old
                        || !proven(copy.slot)
                        || copy.ended
                        || reservation(copy.slot)?.is_some()
                        || keeps_earlier_settings(copy.slot)?
                        || fits_under(copy.slot, Gate::Committed)?
                    {
                        continue;
                    }
                    let settings = permanent::slot_resource(reader, object, value, copy.slot)?;
                    if fits_after_release(
                        reader,
                        holds,
                        object,
                        &settings,
                        held.node,
                        copy.slot,
                        slot,
                        clock,
                        gate,
                        secret_files,
                    )? {
                        return Ok(Some(ServiceMove::Retire { slot }));
                    }
                }
            }
        }
    }
    // Whether it holds the room that a copy with the settings of `leaving`
    // needs, to leave its host.
    let in_the_way = |leaving: &PermanentResource, target| -> Decision<Option<u16>> {
        if let Some(slot) = stuck {
            if reservation(slot)?.is_some()
                && takes_over(reader, holds, leaving, slot, clock, gate, secret_files)?
            {
                return Ok(Some(slot));
            }
        }
        if service_steps && extra.is_some_and(|copy| copy.healthy) {
            for copy in &copies {
                let slot = copy.slot;
                if copy.old
                    || copy.healthy
                    || copy.ended
                    || reported(slot) == Some(ReplicaState::Ready)
                    || moves::slot(reader, object, value, slot)?.withdrawn
                {
                    continue;
                }
                if let Some(held) = reservation(slot)? {
                    if fits_after_release(
                        reader,
                        holds,
                        object,
                        leaving,
                        held.node,
                        target,
                        slot,
                        clock,
                        gate,
                        secret_files,
                    )? {
                        return Ok(Some(slot));
                    }
                }
            }
        }
        Ok(None)
    };
    // Let an active retirement finish before taking room from another cover.
    let returning_room = moves.standins.values().any(|copy| copy.retiring);
    // Let a home already trying the desired settings finish before giving
    // up a healthy cover to start another trial.
    let mut starting_home = false;
    if service_steps {
        for copy in copies
            .iter()
            .filter(|copy| !copy.old && !copy.healthy && !copy.ended)
        {
            if generation(copy.slot) == value.generation
                && reservation(copy.slot)?.is_some()
                && !moves::slot(reader, object, value, copy.slot)?.withdrawn
            {
                starting_home = true;
                break;
            }
        }
    }
    let mut give_room = None;
    let mut blocked_room = None;
    for (&slot, copy) in &moves.standins {
        if moves::over(value, &rollout, copy) || copy.replaces.is_some() {
            continue;
        }
        let held = reservation(slot)?;
        // A drain cover running earlier settings should keep serving while
        // the home proves the settings it started with.
        let home_proven = !needs_home_proof(copy) || copies[usize::from(copy.home)].healthy;
        let home_settled = || -> Decision<bool> { Ok(home_proven && settled(copy.home)?) };
        if let Some(held) = held.filter(|_| service_steps) {
            let serves = serving_copy(slot)?.is_some();
            let settings = permanent::slot_resource(reader, object, value, slot)?;
            // A failing cover can hold the only room in which its vacant
            // home could try the corrected settings.
            if copy.reason == MoveReason::Drain
                && copy.generation != value.generation
                && !serves
                && !returning_room
                && rollout.home_trial.is_none()
                && !rollout.in_place_failed
                && reservation(copy.home)?.is_none()
                && keeps_failing(slot)?
                && ready(reader, quota, object, value)?
                && !matches!(
                    place_with_settings(
                        reader,
                        holds,
                        object,
                        copy.home,
                        value,
                        value,
                        Gate::Committed,
                        secret_files,
                        service_steps,
                    )?
                    .decision,
                    PlacementDecision::Place { .. }
                )
                && fits_after_release(
                    reader,
                    holds,
                    object,
                    value,
                    held.node,
                    copy.home,
                    slot,
                    clock,
                    gate,
                    secret_files,
                )?
            {
                return Ok(Some(ServiceMove::TryHome {
                    cover: slot,
                    replica: copy.home,
                }));
            }
            if moves::draining(reader, held.node)?
                && serves
                && (copy.reason == MoveReason::Change || !home_settled()?)
                && !moves
                    .standins
                    .values()
                    .any(|other| other.replaces == Some(slot))
            {
                if let Some(target) = moves::free_slot(reader, object, value)? {
                    if matches!(
                        place_with_settings(
                            reader,
                            holds,
                            object,
                            target,
                            value,
                            &settings,
                            gate,
                            secret_files,
                            service_steps,
                        )?
                        .decision,
                        PlacementDecision::Place { .. }
                    ) {
                        return Ok(Some(ServiceMove::Rehome {
                            slot,
                            yield_replica: None,
                        }));
                    }
                    // This copy already serves. A new copy that has yet to
                    // serve can yield the room so the drain finishes.
                    if !returning_room {
                        for waiting in copies
                            .iter()
                            .filter(|copy| !copy.old && !copy.healthy && !copy.ended)
                        {
                            let replica = waiting.slot;
                            if reported(replica) == Some(ReplicaState::Ready)
                                || moves::slot(reader, object, value, replica)?.withdrawn
                            {
                                continue;
                            }
                            if let Some(held) = reservation(replica)? {
                                if fits_after_release(
                                    reader,
                                    holds,
                                    object,
                                    &settings,
                                    held.node,
                                    target,
                                    replica,
                                    clock,
                                    gate,
                                    secret_files,
                                )? {
                                    match startup(replica) {
                                        None => {
                                            return Ok(Some(ServiceMove::Trial { slot: replica }));
                                        }
                                        Some(trial) if clock < trial.until => continue,
                                        Some(_) => {}
                                    }
                                    return Ok(Some(ServiceMove::Rehome {
                                        slot,
                                        yield_replica: Some(replica),
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            // The new copy can use only this cover's room. Only one desired
            // copy may be unavailable while a cover lets go.
            if !returning_room
                && !starting_home
                && rollout.home_trial.is_none()
                && ready(reader, quota, object, value)?
            {
                for home in copies.iter().filter(|home| {
                    !home.old
                        && !home.healthy
                        && !home.ended
                        && (copy.reason == MoveReason::Change || copy.home == home.slot)
                }) {
                    let replica = home.slot;
                    if (copy.reason == MoveReason::Drain && copy.generation == generation(replica))
                        || (copy.generation != value.generation
                            && copy.yielded
                                == Some(YieldedCopy {
                                    replica,
                                    generation: value.generation,
                                }))
                        || (rollout.in_place_failed && copy.generation != value.generation)
                        || reservation(replica)?.is_some()
                        || permanent::restart_blocked(reader, object, replica, generation(replica))?
                        || fits_under(replica, Gate::Committed)?
                    {
                        continue;
                    }
                    let settings = permanent::slot_resource(reader, object, value, replica)?;
                    if fits_after_release(
                        reader,
                        holds,
                        object,
                        &settings,
                        held.node,
                        replica,
                        slot,
                        clock,
                        gate,
                        secret_files,
                    )? && others_stay(Some(replica), Some(slot), true, &mut settle_room)?
                    {
                        let redundant = match copy.reason {
                            MoveReason::Drain => match extra {
                                Some(extra) if extra.healthy && !extra.leaving => {
                                    // The change extra can take this cover's
                                    // place only if no other home needs it.
                                    others_stay(
                                        Some(replica),
                                        Some(extra.slot),
                                        true,
                                        &mut settle_room,
                                    )?
                                }
                                _ => false,
                            },
                            // A change extra can give its room back only if every
                            // desired home has an independent serving copy.
                            MoveReason::Change => {
                                copy.generation != value.generation
                                    && others_stay(None, Some(slot), true, &mut settle_room)?
                            }
                        };
                        if (serves || proven(slot)) && !redundant {
                            continue;
                        }
                        let step = if !redundant && rollout.settings.contains_key(&copy.generation)
                        {
                            ServiceMove::TryHome {
                                cover: slot,
                                replica,
                            }
                        } else {
                            ServiceMove::Retire { slot }
                        };
                        give_room.get_or_insert(step);
                    }
                }
            }
        }
        if copy.reason != MoveReason::Drain {
            continue;
        }
        // The home slot still has to leave its host.
        let leaving = || -> Decision<bool> {
            Ok(
                match value_reservation(reader, permanent_assignment(object, copy.home))? {
                    Some(held) => {
                        moves::draining(reader, held.node)?
                            && !moves::slot(reader, object, value, copy.home)?.withdrawn
                    }
                    None => false,
                },
            )
        };
        // An extra copy whose own host drains now leaves again while the home
        // slot still serves, so another host can take its place. One on a
        // removed host covers nothing any more.
        let displaced = || -> Decision<bool> {
            let Some(held) = value_reservation(reader, permanent_assignment(object, slot))? else {
                return Ok(false);
            };
            if moves::gone(reader, held.node)? {
                return Ok(true);
            }
            if !moves::draining(reader, held.node)? || !home_proven {
                return Ok(false);
            }
            let home_serves = if service_steps {
                serving_copy(copy.home)?.is_some()
            } else {
                reported(copy.home) == Some(ReplicaState::Ready)
            };
            Ok(home_serves && !moves::slot(reader, object, value, copy.home)?.withdrawn)
        };
        // The home slot got other settings, and this copy serves nobody.
        let overtaken = copy.generation != generation(copy.home)
            && (!service_steps || !proven(slot))
            && reported(slot) != Some(ReplicaState::Ready);
        let home_ended = if needs_home_proof(copy) {
            finished(copy.home)?
        } else {
            ended(copy.home)?
        };
        if overtaken
            || home_settled()?
            || displaced()?
            || home_ended
            || (ended(slot)? && !leaving()?)
        {
            return Ok(Some(ServiceMove::Retire { slot }));
        }
        // It waits for the room of a new copy that may never become healthy.
        // That one starts again after the drain.
        if reservation(slot)?.is_none() && !fits(slot)? && !fits_under(slot, Gate::Committed)? {
            let settings = permanent::slot_resource(reader, object, value, slot)?;
            if let Some(blocking) = in_the_way(&settings, slot)? {
                // A wanted home can run the current settings under an older
                // generation after rollback. Only a stand-in can be retired.
                if service_steps
                    && (blocking < value.spec.replica_count()
                        || generation(blocking) == value.generation)
                {
                    let step = match startup(blocking) {
                        None => ServiceMove::Trial { slot: blocking },
                        Some(trial) if clock < trial.until => continue,
                        Some(_) => ServiceMove::MakeRoom {
                            slot: blocking,
                            cover: slot,
                        },
                    };
                    blocked_room.get_or_insert(step);
                    continue;
                }
                return Ok(Some(ServiceMove::Retire { slot: blocking }));
            }
        }
    }
    if blocked_room.is_some() {
        return Ok(blocked_room);
    }
    for replica in 0..value.spec.replica_count() {
        let Some(held) = value_reservation(reader, permanent_assignment(object, replica))? else {
            continue;
        };
        if held.generation != generation(replica)
            || !moves::draining(reader, held.node)?
            || moves::slot(reader, object, value, replica)?.withdrawn
        {
            continue;
        }
        let cover = moves
            .standins
            .iter()
            .find(|(_, copy)| copy.home == replica && copy.reason == MoveReason::Drain)
            .map(|(&slot, copy)| (slot, moves::over(value, &rollout, copy)));
        let vacate = if !value.spec.volume_ids().is_empty() {
            !holds_movable_service(reader, held.node)?
        } else if let Some((slot, over)) = cover {
            // A copy that is up but unhealthy gains nothing from waiting for
            // an extra copy that is up and unhealthy too.
            !over
                && (settled(slot)?
                    || (finished(slot)? && fits(replica)?)
                    || (reported(slot).is_some() && reported(replica) != Some(ReplicaState::Ready)))
        } else if permanent::report_permit(reader, object, replica)?.is_none() {
            // Nothing runs, so there is nothing to cover.
            fits(replica)?
        } else if reported(replica) != Some(ReplicaState::Ready)
            && live(MoveReason::Change).any(|slot| reported(slot).is_some())
        {
            // The same with the extra copy of a change.
            true
        } else {
            match moves::free_slot(reader, object, value)? {
                Some(slot) => {
                    let settings = permanent::slot_resource(reader, object, value, replica)?;
                    let room = matches!(
                        place(
                            reader,
                            holds,
                            object,
                            slot,
                            &settings,
                            gate,
                            secret_files,
                            service_steps
                        )?
                        .decision,
                        PlacementDecision::Place { .. }
                    );
                    if room || in_the_way(&settings, slot)?.is_some() {
                        return Ok(Some(ServiceMove::Cover { home: replica }));
                    }
                    false
                }
                // Every slot number is in use, so the other copies do the
                // covering and one copy moves at a time.
                None => {
                    value.spec.replica_count() == MAX_SERVICE_REPLICAS
                        && others_stay(Some(replica), None, false, &mut settle_room)?
                        && fits(replica)?
                }
            }
        };
        if vacate {
            return Ok(Some(ServiceMove::Vacate { replica }));
        }
    }
    Ok(give_room.or(settle_room.map(|slot| ServiceMove::Settle { slot })))
}

/// Whether returning this reservation gives the target enough room on its host.
#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn fits_after_release(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    value: &PermanentResource,
    host: NodeActor,
    target: u16,
    released: u16,
    clock: Timestamp,
    gate: Gate,
    secret_files: bool,
) -> Decision<bool> {
    let node = mutation::cluster_view::node_at(reader, host)?;
    let request = host_request(
        reader,
        holds,
        &node,
        value,
        permanent_assignment(object, target),
        None,
        clock,
        gate,
        secret_files,
    )?;
    let Ok(request) = request else {
        return Ok(false);
    };
    let mut ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    ledger
        .reservations
        .remove(&permanent_assignment(object, released));
    if !has_executor_slot(
        reader,
        &ledger,
        &request,
        Some(object),
        permanent_assignment(object, target),
    )? {
        return Ok(false);
    }
    Ok(crate::cluster::allocation(
        &request,
        PlacementNode {
            node: &node,
            ledger: &ledger,
        },
    )
    .is_ok())
}

/// A failed trial keeps its failure flag while its host can still finish
/// releasing the project's network. The last receipt identifies that host
/// even after the permit and reservation are gone.
fn restoring_home_waits_for_network_cleanup(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    object: Object,
    value: &PermanentResource,
    trial: HomeTrial,
    clock: Timestamp,
    secret_files: bool,
) -> Decision<bool> {
    let Some(progress) = super::progress(&OwnerView::reader(reader), object, trial.replica)?
        .filter(|progress| {
            trial
                .startup
                .is_some_and(|startup| startup.generation == progress.work.generation())
        })
    else {
        return Ok(false);
    };
    let host = match mutation::cluster_view::node_at(reader, progress.work.node()) {
        Ok(host) => host,
        Err(Failure::Rejected(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let settings = permanent::slot_resource(reader, object, value, trial.replica)?;
    Ok(matches!(
        host_request(
            reader,
            holds,
            &host,
            &settings,
            permanent_assignment(object, trial.replica),
            None,
            clock,
            Gate::Committed,
            secret_files,
        )?,
        Err(HostVerdict::Refused(
            PlacementBlockReason::ProjectNetworkCleanupPending
        ))
    ))
}

/// Whether the host of the copy in `slot` can also run one with the settings
/// `value`, in the room that the copy gives back. An edit cannot change how
/// much a running copy uses.
fn takes_over(
    reader: &impl Reader,
    holds: &impl PlacementHolds,
    value: &PermanentResource,
    slot: u16,
    clock: u64,
    gate: Gate,
    secret_files: bool,
) -> Decision<bool> {
    let assignment = permanent_assignment(permanent::resource_object(value), slot);
    let Some(held) = value_reservation(reader, assignment)? else {
        return Ok(true);
    };
    let node = match mutation::cluster_view::node_at(reader, held.node) {
        Ok(node) => node,
        Err(Failure::Rejected(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(host_request(
        reader,
        holds,
        &node,
        value,
        assignment,
        None,
        clock,
        gate,
        secret_files,
    )?
    .is_ok())
}

/// Whether the node still holds a copy of a service that can run elsewhere.
fn holds_movable_service(reader: &impl Reader, node: NodeActor) -> Decision<bool> {
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.node_id)?;
    for &workload in ledger.reservations.keys() {
        let Some(held) = value_reservation(reader, workload)? else {
            continue;
        };
        if matches!(
            held.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            }
        ) && permanent::row(reader, held.object)?
            .spec
            .volume_ids()
            .is_empty()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(in crate::apply) fn next_move(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    identity: Identity,
    object: Object,
    time: PlacementTime,
) -> Decision<View> {
    scheduler_control(reader, identity)?;
    let Identity::Node(controller) = identity else {
        return Err(StoreError::Corrupt.into());
    };
    let (value, _) = service(reader, object)?;
    Ok(View::ServiceMove(due_move(
        reader, quota, holds, controller, object, &value, time, true, true,
    )?))
}

/// Count the service's other replica slots that hold a committed assignment
/// on each node. A slot counts from the commit of its reservation (admitted)
/// through running, retiring and cleanup until its release prunes the
/// assignment, whatever generation reserved it. Slots of a scale-down that
/// have not been released yet count too. The slot being placed never counts.
/// Everything read here is committed state, so every control node and every
/// replay of `Reserve` derives the same counts.
fn replicas_by_node(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
    prefer_homes: bool,
) -> StorageResult<BTreeMap<Uuid, (u16, u16)>> {
    let span = permanent::retiring_replica(reader, object, value)?
        .map_or(value.spec.replica_count(), |last| last + 1);
    let mut held = BTreeMap::new();
    let standins = moves::standin_slots(reader, object)?;
    for other in (0..span).chain(standins).filter(|other| *other != replica) {
        match reader.get(&RecordKey::AssignmentNode(permanent_assignment(
            object, other,
        )))? {
            Some(Record::AssignmentNode(node)) => {
                let (homes, temporary) = held.entry(node).or_default();
                if prefer_homes && other >= value.spec.replica_count() {
                    *temporary += 1;
                } else {
                    *homes += 1;
                }
            }
            None => {}
            _ => return Err(StoreError::Corrupt),
        }
    }
    Ok(held)
}

/// Whether the copy waits for the machine that keeps its volume, because
/// that machine is being emptied.
pub(in crate::apply) fn waits_for_drained_host(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> Decision<bool> {
    let value = permanent::slot_resource(reader, object, value, replica)?;
    match volume_target(reader, &value, replica)?.required {
        Some(node) => super::moves::draining(reader, node),
        None => Ok(false),
    }
}

struct VolumesPlacement {
    required: Option<NodeActor>,
    blocked: Option<ErrorCode>,
}

fn volume_target(
    reader: &impl Reader,
    value: &PermanentResource,
    replica: u16,
) -> Decision<VolumesPlacement> {
    let requirements = storage::requirements(
        reader,
        permanent::resource_object(value),
        value.project,
        &value.spec.volume_ids(),
        replica,
        None,
    )?;
    Ok(VolumesPlacement {
        required: requirements.node,
        blocked: match requirements.access {
            VolumeAccess::Blocked(code) => Some(code),
            _ => None,
        },
    })
}

pub(in crate::apply) fn placement(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    identity: Identity,
    object: Object,
    replica: u16,
    time: PlacementTime,
) -> Decision<View> {
    scheduler_control(reader, identity)?;
    let Identity::Node(controller) = identity else {
        return Err(StoreError::Corrupt.into());
    };
    let value = placed(reader, object)?;
    let slot = permanent::slot_resource(reader, object, &value, replica)?;
    let mut decision = choose(
        reader, holds, controller, object, replica, &value, time, true, true,
    )?;
    if chosen_without_runtime(reader, &decision, &slot.spec)? {
        decision = PlacementDecision::blocked(ErrorCode::NoEligibleNode);
    }
    Ok(View::ServicePlacement {
        images_pinned: launch_images(reader, object, &slot.spec, slot.generation)?.is_some(),
        registry_allowed: source_allowed(reader, quota, &value)?,
        decision,
    })
}

fn standing(reader: &impl Reader, node: NodeActor) -> Decision<Node> {
    let node = mutation::cluster_view::node_at(reader, node)?;
    if node.cluster.state != NodeState::Active || node.cluster.placement.fenced {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok(node)
}

fn progress(reader: &impl Reader, work: PermanentWork) -> StorageResult<Option<RemoteProgress>> {
    Ok(
        super::progress(&OwnerView::reader(reader), work.object, work.replica)?
            .filter(|progress| progress.work == work),
    )
}

/// Whether the host has said anything about the permit of this slot.
fn taken(reader: &impl Reader, object: Object, replica: u16) -> StorageResult<bool> {
    let Some(permit) = permanent::report_permit(reader, object, replica)? else {
        return Ok(false);
    };
    let work = PermanentWork {
        object,
        replica,
        permit,
    };
    Ok(progress(reader, work)?.is_some())
}

pub(in crate::apply) fn committed_container_work(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    node: &Node,
    project: ProjectScope,
    work: PermanentWork,
    launch: Fingerprint,
) -> StorageResult<bool> {
    let check = || -> Decision<bool> {
        let view = permanent::execution(
            reader,
            Identity::Node(work.node()),
            work.object,
            work.replica,
        )?;
        Ok(keeps(node, &view.resource)
            && view.runnable
            && view.permit == Some(work.permit)
            && view.reservation
                == Some(PermanentReservation {
                    object: work.object,
                    replica: work.replica,
                    generation: work.generation(),
                    node: work.node(),
                })
            && view.reservation_revision == work.permit.reservation_revision
            && view.resource.project == project
            && view.volumes.access == VolumeAccess::Ready
            && source_allowed(reader, quota, &view.resource)?
            && launch_images(reader, work.object, &view.resource.spec, work.generation())?
                .is_some_and(|images| {
                    container_launch_digest(&view.resource.spec, &images) == launch
                })
            && progress(reader, work)?.is_some_and(|entry| {
                matches!(
                    entry.result,
                    RemoteResult::Accepted
                        | RemoteResult::Started
                        | RemoteResult::Probe { .. }
                        | RemoteResult::Unknown
                )
            }))
    };
    match check() {
        Ok(result) => Ok(result),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// The project and service of an execution that may receive its secrets: the
/// exact permit this enrolled host holds, still runnable, accepted and never
/// reported running. The host reports an unknown result as soon as the start is
/// queued, so that result alone does not end the delivery: the run says whether
/// the start ever ran, also when a later report is unknown again. A start that
/// is over or belongs to another host never gets a value, and neither does the
/// same start a second time once it ran. A draining host finishes what it
/// accepted before, until control withdraws the copy.
fn starting(
    reader: &impl Reader,
    work: PermanentWork,
    enrolment_key: &str,
) -> Decision<(ProjectScope, ServiceSpec)> {
    let node = standing(reader, work.node())?;
    if node.cluster.identity.enrolment_public_key.as_deref() != Some(enrolment_key) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let view = permanent::execution(
        reader,
        Identity::Node(work.node()),
        work.object,
        work.replica,
    )?;
    let ran = view
        .runs
        .iter()
        .any(|run| run.work == work && run.sample.is_some());
    if !view.runnable
        || view.permit != Some(work.permit)
        || view.withdrawn
        || !serves(&node, view.resource.project)
        || ran
        || !matches!(
            progress(reader, work)?.map(|entry| entry.result),
            Some(RemoteResult::Accepted | RemoteResult::Downloading { .. } | RemoteResult::Unknown)
        )
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    match view.resource.spec.workload {
        PermanentConfig::Service(service) => Ok((view.resource.project, service)),
        _ => Err(ErrorCode::PermanentReportAuthority.into()),
    }
}

pub(in crate::apply) fn service_secrets(
    reader: &impl Reader,
    identity: Identity,
    work: PermanentWork,
    container: u16,
    enrolment_key: &str,
) -> Decision<ServiceSecrets> {
    if !matches!(identity, Identity::Node(node) if node == work.node()) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let (project, service) = starting(reader, work, enrolment_key)?;
    secrets::recorded_delivery(reader, project, &service, container, work.node())
}

fn scaling_down(view: &PermanentExecution, replica: u16) -> bool {
    view.retiring_replica
        .is_some_and(|last| (view.resource.spec.replica_count()..=last).contains(&replica))
}

fn dispatch_host(
    reader: &impl Reader,
    identity: Identity,
    enrolment_key: &str,
    controller: NodeActor,
) -> Decision<(NodeActor, Node)> {
    scheduler_control(reader, Identity::Node(controller))?;
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let node = standing(reader, actor)?;
    if node.cluster.identity.enrolment_public_key.as_deref() != Some(enrolment_key) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok((actor, node))
}

/// Whether a control node serves its volumes itself. One that joined as a host
/// leaves them to its host executor and says so.
fn serves_own_volumes(node: &Node) -> bool {
    node.cluster.roles.control && !node.inventory.features.contains(EXECUTOR_VOLUMES_FEATURE)
}

/// A new host has no run to walk yet: its local pin must be provisioned
/// before placement can issue a permit. Keep this discovery on control and
/// require the same live identity and controller-specific mesh grant. Every
/// volume request passes here first, so a host that takes no new volumes has
/// no candidate: an error would also keep it from deleting those it holds.
pub(in crate::apply) fn enrolled_volume_candidate(
    reader: &impl Reader,
    identity: Identity,
    host: NodeActor,
    enrolment_key: &str,
    organisation_id: Uuid,
    time: PlacementTime,
    cursor: Option<LocalVolumeCursor>,
) -> Decision<View> {
    use LocalVolumeCursor::{Organisations, Projects, Volumes};
    let Identity::Node(controller) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let (_, node) = dispatch_host(reader, Identity::Node(host), enrolment_key, controller)?;
    let cluster = &node.cluster;
    if serves_own_volumes(&node)
        || !cluster.roles.host.contains(&HostRole::Volume)
        || !(cluster.roles.host.contains(&HostRole::Container)
            || cluster.roles.host.contains(&HostRole::Vm))
        || cluster.tenancy != (NodeTenancy::Dedicated { organisation_id })
        || !node.provides(Ability::Assignments)
        || !admitted(
            reader,
            &node,
            maintenance::clock(reader)?.at,
            controller,
            time,
        )?
    {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let cursor = match cursor {
        None => Projects {
            organisation_id,
            after: None,
        },
        Some(
            c @ Projects {
                organisation_id: tenant,
                ..
            },
        ) if tenant == organisation_id => c,
        Some(c @ Volumes { project, .. }) if project.organisation_id == organisation_id => c,
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    if cluster.budgets.volume_bytes == 0 || cluster.placement.draining {
        return Ok(View::LocalVolumeCandidate {
            object: None,
            next: None,
        });
    }
    Ok(match storage::volume_candidate(reader, host, cursor)? {
        View::LocalVolumeCandidate {
            next: Some(Organisations { .. }),
            ..
        } => View::LocalVolumeCandidate {
            object: None,
            next: None,
        },
        page => page,
    })
}

const VOLUME_WORK_PAGE: usize = 32;

/// Walk the same node index as dispatch, without treating a volume request
/// as permission to start a replica. Each read passes over the runs without
/// volume work, at most a page of them, so a host with many replicas does not
/// need a request for each to find the one whose volume changes hands.
pub(in crate::apply) fn volume_work(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    after: Option<Uuid>,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
) -> Decision<View> {
    let (actor, node) = dispatch_host(reader, identity, enrolment_key, controller)?;
    let page = reader.objects(
        Collection::PermanentRuns { node: actor },
        after,
        VOLUME_WORK_PAGE,
    )?;
    let more = page.len() == VOLUME_WORK_PAGE;
    let mut last = None;
    for (index, record) in page {
        last = Some(index.id);
        let work = match record {
            Record::PermanentWork(work) if work.node() == actor => work,
            Record::PermanentCleanupRun { .. } => continue,
            _ => return Err(StoreError::Corrupt.into()),
        };
        if !matches!(
            work.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service | PermanentKind::Vm,
                ..
            }
        ) {
            continue;
        }
        let view = permanent::execution(reader, identity, work.object, work.replica)?;
        // A draining host still has to release a stopped writer.
        if view.permit != Some(work.permit)
            || !serves_as(&node, view.resource.project, host_role(&view.resource.spec))
            || !admitted(
                reader,
                &node,
                maintenance::clock(reader)?.at,
                controller,
                time,
            )?
        {
            continue;
        }
        if let Some(step) = volume_step(reader, quota, &node, work, &view)? {
            return Ok(View::RemoteVolumeWork {
                step: Some(Box::new(step)),
                next_after: last,
            });
        }
    }
    Ok(View::RemoteVolumeWork {
        step: None,
        next_after: last.filter(|_| more),
    })
}

fn volume_step(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    node: &Node,
    work: PermanentWork,
    view: &PermanentExecution,
) -> Decision<Option<RemoteVolumeWork>> {
    let Some(run) = view.runs.iter().find(|run| run.work == work) else {
        return Ok(None);
    };
    let grants = &view.granted_volumes;
    if !view.runnable {
        // A superseded or uncertain run alone is not proof of stop. Read the
        // original permit's grants, since its replacement can name other disks.
        if grants.is_empty() || !storage::consumer_stopped(reader, work)? {
            return Ok(None);
        }
        return Ok(storage::service_copies(reader, work, grants)?
            .map(|copies| RemoteVolumeWork::Release { work, copies }));
    }
    if view.volumes.access == VolumeAccess::Ready
        && view.volumes.node == Some(work.node())
        && storage::growing(reader, grants)?
    {
        return Ok(storage::service_copies(reader, work, grants)?
            .map(|copies| RemoteVolumeWork::Grow { work, copies }));
    }
    if view.volumes.access != VolumeAccess::RequiresAttachment
        || view.volumes.node != Some(work.node())
        || run.hold.is_some()
        || run.first_dispatch.is_some()
        || run.sample.is_some()
        || progress(reader, work)?.is_some()
        // A host without the runtime could only hold on to the disk. One that
        // was asked to attach it still says whether it did.
        || (runtime_missing(node, &view.resource.spec)
            && !storage::attaching(reader, work, grants)?)
        || !source_allowed(reader, quota, &view.resource)?
        || launch_images(reader, work.object, &view.resource.spec, work.generation())?.is_none()
    {
        return Ok(None);
    }
    // ID-only references are still readable, but the runner cannot bind
    // them. Avoid taking a writer for an unlaunchable service. A VM has no
    // such path: its volume is its disk.
    if matches!(&view.resource.spec.workload, PermanentConfig::Service(service)
        if service.containers.iter().flat_map(|c| &c.volumes).any(|v| v.destination.is_none()))
    {
        return Ok(None);
    }
    let mut missing = view.resource.spec.volume_ids();
    for grant in grants {
        if *grant != volume_object(view.resource.project, grant.id) || !missing.remove(&grant.id) {
            return Err(StoreError::Corrupt.into());
        }
    }
    if !missing.is_empty() {
        return Ok(Some(RemoteVolumeWork::Grant { work }));
    }
    Ok(storage::service_copies(reader, work, grants)?
        .map(|copies| RemoteVolumeWork::Prepare { work, copies }))
}

pub(in crate::apply) fn dispatch(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    after: Option<Uuid>,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
) -> Decision<View> {
    let (actor, node) = dispatch_host(reader, identity, enrolment_key, controller)?;
    let collection = Collection::PermanentRuns { node: actor };
    let page = reader.objects(collection, after, 1)?;
    let Some((index, record)) = page.into_iter().next() else {
        return Ok(View::RemoteDispatch {
            dispatch: None,
            next_after: None,
        });
    };
    let Record::PermanentWork(work) = record else {
        return Err(StoreError::Corrupt.into());
    };
    let view = permanent::execution(reader, identity, work.object, work.replica)?;
    let previous = progress(reader, work)?;
    let superseded = work.generation() < view.resource.generation;
    let cleanup_only = superseded || view.withdrawn || scaling_down(&view, work.replica);
    let drained = ends_drained(&node, &view);
    // Keep polling a retiring permit for cleanup. Its dispatch carries no
    // launch images. The host reads only its durable terminal result.
    let retiring = (cleanup_only || drained || view.resource.state == PermanentState::Deleting)
        && previous.is_some_and(|entry| {
            matches!(
                entry.result,
                RemoteResult::Accepted
                    | RemoteResult::Started
                    | RemoteResult::Probe { .. }
                    | RemoteResult::Unknown
            )
        });
    // A host that accepted this work keeps its dispatch, whatever it reports now.
    let readable = supported(&node, &view.resource.spec, true);
    let startable = readable && !runtime_missing(&node, &view.resource.spec);
    let dispatch = if (retiring
        || ((startable || previous.is_some())
            && view.runnable
            && view.volumes.access == VolumeAccess::Ready
            && source_allowed(reader, quota, &view.resource)?))
        && view.permit == Some(work.permit)
        && (drained || keeps(&node, &view.resource))
        && admitted(
            reader,
            &node,
            maintenance::clock(reader)?.at,
            controller,
            time,
        )? {
        let images = if cleanup_only {
            Some(ServiceImages::new())
        } else {
            launch_images(reader, work.object, &view.resource.spec, work.generation())?
        };
        let own_image = if cleanup_only {
            None
        } else {
            own_image(reader, work.object, &view.resource.spec)?
        };
        let mut spec = view.resource.spec;
        // The desired spec can be newer than this permit. An earlier host
        // that could not read it would never finish cleaning up.
        if let PermanentConfig::Service(service) = &mut spec.workload {
            if cleanup_only && !readable {
                *service = service.for_earlier_host();
            }
        }
        images.map(|images| {
            Box::new(RemoteDispatch {
                work,
                assignment_id: permanent_assignment(work.object, work.replica),
                spec,
                images,
                own_image,
                progress: previous,
            })
        })
    } else {
        None
    };
    Ok(View::RemoteDispatch {
        dispatch,
        next_after: Some(index.id),
    })
}

/// What the VM's host has to know about an image that its project added. None
/// for a listed image, or one that nobody knows: the host then refuses it.
fn own_image(
    reader: &impl Reader,
    vm: Object,
    spec: &PermanentSpec,
) -> Decision<Option<Box<OwnImageSpec>>> {
    let (PermanentConfig::Vm(vm_spec), Some(project)) = (&spec.workload, vm.collection.project())
    else {
        return Ok(None);
    };
    let image = own_image_object(project, vm_spec.boot.image().id);
    match object_resource(reader, image)? {
        Some(Resource::OwnImage(image)) => Ok(Some(Box::new(image.spec))),
        None => Ok(None),
        Some(_) => Err(StoreError::Corrupt.into()),
    }
}

fn nested(command: &CommandV2, mutation: Mutation) -> CommandV2 {
    CommandV2 {
        mutation,
        ..command.clone()
    }
}

/// Returns the room of a workload on `node` to that host's budget.
fn give_back(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    node: NodeActor,
    workload_id: Uuid,
) -> Decision<Plan> {
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.node_id)?;
    mutation::prepare(
        reader,
        identity,
        &nested(
            command,
            Mutation::Unassign {
                node,
                expected_revision: ledger.revision,
                workload_id,
            },
        ),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    holds: &impl PlacementHolds,
    identity: Identity,
    command: &CommandV2,
    secret_files: bool,
    service_steps: bool,
    controller: NodeActor,
    time: PlacementTime,
    action: &RemotePlacement,
) -> Decision<Plan> {
    use RemotePlacement::*;
    if !matches!(identity, Identity::Internal) {
        return Err(ErrorCode::Forbidden.into());
    }
    let identity = Identity::Node(controller);
    scheduler_control(reader, identity)?;
    if let Report {
        progress,
        enrolment_key,
    } = action
    {
        return report(
            reader,
            quota,
            command,
            *progress,
            enrolment_key,
            controller,
            time,
            service_steps,
        );
    }
    let clock = maintenance::clock(reader)?.at;
    let mut plan = Plan::new(Applied::Empty);
    match *action {
        AttestMesh {
            node,
            identity_revision,
            expires_at,
            observed,
        } => {
            let target = standing(reader, node)?;
            network::attest_mesh(
                &mut plan,
                controller,
                time,
                clock,
                &target,
                node,
                identity_revision,
                expires_at,
                observed,
            )?;
        }
        ResolveImages {
            object,
            generation,
            ref images,
            ref failure,
        } => {
            let (mut value, spec) = service(reader, object)?;
            if value.generation != generation
                || value.state != PermanentState::Desired
                || value.spec.stopped()
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            let before = storage::pinned_images(reader, object, generation)?;
            if let Some(known) = before {
                if images.as_ref() != Some(&known) {
                    return Err(ErrorCode::OperationConflict.into());
                }
                return Ok(plan);
            }
            let reason = IMAGE_RESOLUTION_UNCONFIRMED;
            if let Some(images) = images {
                let ids: std::collections::BTreeSet<_> = spec
                    .containers
                    .iter()
                    .map(|container| container.image.key())
                    .collect();
                if !registry_allowed(reader, quota, value.project)?
                    || !images.keys().copied().eq(ids)
                    || !spec.containers.iter().all(|container| {
                        images
                            .get(&container.image.key())
                            .is_some_and(|pin| container.image.is_pinned_by(pin))
                    })
                    || images
                        .values()
                        .any(|image| !image.valid(&spec.architecture))
                {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                storage::pin_images(&mut plan, object, generation, images.clone());
                if service_steps {
                    let state = rollout::rollout(reader, object)?;
                    rollout::note_spread_wait(&mut plan, reader, object, state.unoffered, clock)?;
                }
                value
                    .conditions
                    .retain(|condition| condition.reason != reason);
                permanent::publish(&mut plan, object, value)?;
            } else {
                if failure
                    .as_ref()
                    .is_some_and(|text| text.len() > MAX_RESOLUTION_FAILURE_BYTES)
                {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                let condition = PermanentCondition {
                    reason: reason.into(),
                    message: failure.clone(),
                    ..PermanentConditionType::ReferenceUnresolved.condition()
                };
                if !value.conditions.contains(&condition) {
                    value.conditions.retain(|known| known.reason != reason);
                    value.conditions.push(condition);
                    permanent::publish(&mut plan, object, value)?;
                }
            }
        }
        Reserve {
            object,
            replica,
            generation,
            node,
            ledger_revision,
        } => {
            let value = placed(reader, object)?;
            let slot = permanent::slot_resource(reader, object, &value, replica)?;
            if slot.generation != generation
                || launch_images(reader, object, &slot.spec, generation)?.is_none()
                || !source_allowed(reader, quota, &value)?
            {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            if !matches!(
                choose(reader, holds, controller, object, replica, &value, time, secret_files, service_steps)?,
                PlacementDecision::Place { node: selected, expected_revision, .. }
                    if selected == node && expected_revision == ledger_revision
            ) {
                return Err(ErrorCode::NoEligibleNode.into());
            }
            plan = mutation::prepare(
                reader,
                identity,
                &nested(
                    command,
                    Mutation::AssignPermanent {
                        object,
                        replica,
                        generation,
                        node,
                        expected_revision: ledger_revision,
                    },
                ),
            )?;
            project_network::reserve(
                &mut plan,
                reader,
                value.project,
                node,
                permanent_assignment(object, replica),
            )?;
            if service_steps {
                rollout::clear_spread_wait(&mut plan, reader, object, replica)?;
            }
        }
        Offer {
            object,
            replica,
            generation,
            node,
        } => {
            let value = placed(reader, object)?;
            let slot = permanent::slot_resource(reader, object, &value, replica)?.into_owned();
            if let Some(permit) = permanent::report_permit(reader, object, replica)? {
                let work = PermanentWork {
                    object,
                    replica,
                    permit,
                };
                if permit.node == node && permit.generation == generation {
                    let receipt = progress(reader, work)?;
                    let ready_to_clean = if let Some(entry) = receipt {
                        matches!(
                            entry.result,
                            RemoteResult::Exited { .. }
                                | RemoteResult::Refused { .. }
                                | RemoteResult::Absent
                        )
                    } else {
                        generation < slot.generation
                            || value.state == PermanentState::Deleting
                            || moves::slot(reader, object, &value, replica)?.withdrawn
                            || permanent::drained(reader, work)?
                            || (replica >= slot.spec.replica_count()
                                && permanent::retiring_replica(reader, object, &value)?
                                    .is_some_and(|last| replica <= last))
                    };
                    if ready_to_clean {
                        let move_refused = reader.executor_slots()
                            && permanent::is_service(object)
                            && receipt.is_some_and(|receipt| {
                                matches!(receipt.result, RemoteResult::Refused { .. })
                            })
                            && !storage::has_grants(reader, permit)?
                            && matches!(
                                choose(reader, holds, controller, object, replica, &value, time, secret_files, service_steps)?,
                                PlacementDecision::Place { node: next, .. } if next != node
                            );
                        permanent::clean_retired_remote_run(
                            &mut plan, reader, value, work, receipt,
                        )?;
                        // Cleanup staged the permit's retirement. Return the
                        // reservation in the same commit, so the next visit
                        // chooses a host instead of reoffering it here.
                        if move_refused {
                            let workload = permanent_assignment(object, replica);
                            let revision = mutation::lease_revision(reader, node, workload)?;
                            let released = compose::cluster::unassign(
                                reader, node, workload, revision, clock,
                            )?;
                            plan.absorb(Owner::Cluster, released);
                        }
                    }
                }
                return Ok(plan);
            }
            let target = standing(reader, node)?;
            if slot.generation != generation
                || !keeps(&target, &value)
                || !supported(&target, &slot.spec, secret_files)
                || moves::slot(reader, object, &value, replica)?.withdrawn
                || launch_images(reader, object, &slot.spec, generation)?.is_none()
                || !admitted(reader, &target, clock, controller, time)?
                || !source_allowed(reader, quota, &value)?
            {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            plan = permanent::prepare(
                reader,
                quota,
                identity,
                &nested(
                    command,
                    Mutation::PermitPermanentReport {
                        object,
                        replica,
                        generation,
                        node,
                    },
                ),
            )?;
            let Applied::PermanentPermit(permit) = plan.outcome else {
                return Err(StoreError::Corrupt.into());
            };
            let work = PermanentWork {
                object,
                replica,
                permit,
            };
            permanent::track_offer(&mut plan, reader, work)?;
            if service_steps {
                rollout::start_home_trial(&mut plan, reader, object, replica, generation, clock)?;
                rollout::note_offer(&mut plan, reader, object, replica)?;
            }
        }
        Release { object, replica } => {
            let value = placed(reader, object)?;
            let slot = permanent::slot_resource(reader, object, &value, replica)?;
            let workload_id = permanent_assignment(object, replica);
            let reservation = value_reservation(reader, workload_id)?;
            let deleting = value.state == PermanentState::Deleting;
            let retiring = permanent::retiring_replica(reader, object, &value)?
                .is_some_and(|last| replica == last || (value.spec.stopped() && replica < last));
            let moved = moves::slot(reader, object, &value, replica)?;
            let superseded = value.state == PermanentState::Desired
                && reservation.is_some_and(|held| held.generation < slot.generation);
            // The restart policy declined another execution at this
            // generation, so nothing will reuse the host's reservation.
            let suppressed = value.state == PermanentState::Desired
                && reservation.is_some_and(|held| held.generation == slot.generation)
                && permanent::restart_suppressed(reader, object, replica, slot.generation)?;
            if !retiring
                && !moved.withdrawn
                && (!(deleting || superseded || suppressed)
                    || (!moved.standin && replica >= slot.visited_slots()))
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            // Unassign can accept committed stop evidence with a permit
            // still present. Remote release waits for the run cleanup too, but
            // no host cleans up an extra copy whose node was removed.
            let lost = moved.standin
                && reservation.is_none()
                && permanent::lost_permit(reader, object, replica)?.is_some();
            if !lost && permanent::report_permit(reader, object, replica)?.is_some() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if let Some(reservation) = reservation {
                let mut plan = give_back(reader, identity, command, reservation.node, workload_id)?;
                if !moved.standin {
                    moves::forget(&mut plan, reader, object, replica)?;
                    if service_steps
                        && !retiring
                        && !deleting
                        && !value.spec.stopped()
                        && (superseded || moved.withdrawn)
                    {
                        rollout::note_spread_wait(&mut plan, reader, object, [replica], clock)?;
                    }
                }
                return Ok(plan);
            }
            if moved.standin {
                return permanent::forget_copy(reader, object, value, replica);
            }
            if retiring {
                return permanent::prepare(
                    reader,
                    quota,
                    identity,
                    &nested(
                        command,
                        Mutation::FinishServiceScaleDown { object, replica },
                    ),
                );
            }
            if deleting && replica + 1 == value.visited_slots() {
                return mutation::prepare(
                    reader,
                    identity,
                    &nested(command, Mutation::ConfirmPermanentRemoval { object }),
                );
            }
        }
        Replace { object, replica } => {
            let value = placed(reader, object)?;
            let slot = permanent::slot_resource(reader, object, &value, replica)?;
            let retiring = permanent::retiring_replica(reader, object, &value)?
                .is_some_and(|last| replica == last || (value.spec.stopped() && replica < last));
            let moved = moves::slot(reader, object, &value, replica)?;
            // The disk of a VM is on its node, so a wanted one waits.
            if !permanent::is_service(object)
                || value.state != PermanentState::Desired
                || retiring
                || moved.standin
                || replica >= slot.visited_slots()
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            let workload_id = permanent_assignment(object, replica);
            let reservation = value_reservation(reader, workload_id)?;
            if let Some(held) = reservation {
                if permanent::stranded(reader, object, replica, reservation)? {
                    let mut plan = give_back(reader, identity, command, held.node, workload_id)?;
                    moves::forget(&mut plan, reader, object, replica)?;
                    return Ok(plan);
                }
            }
            if permanent::lost_permit(reader, object, replica)?.is_none() {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            if reservation.is_some() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            return permanent::forget_copy(reader, object, value, replica);
        }
        Move { object, next } => {
            let (value, _) = service(reader, object)?;
            if due_move(
                reader,
                quota,
                holds,
                controller,
                object,
                &value,
                time,
                secret_files,
                service_steps,
            )? != Some(next)
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            match next {
                ServiceMove::Rehome {
                    slot,
                    yield_replica,
                } => {
                    moves::rehome(&mut plan, reader, object, &value, slot, yield_replica)?;
                    if yield_replica.is_some() {
                        permanent::publish(&mut plan, object, value)?;
                        plan.outcome = Applied::Empty;
                    }
                }
                ServiceMove::Cover { home } => {
                    moves::cover(
                        &mut plan,
                        reader,
                        object,
                        &value,
                        home,
                        permanent::slot_resource(reader, object, &value, home)?.generation,
                        MoveReason::Drain,
                    )?;
                }
                ServiceMove::StartNew { home } => {
                    moves::cover(
                        &mut plan,
                        reader,
                        object,
                        &value,
                        home,
                        value.generation,
                        MoveReason::Change,
                    )?;
                }
                ServiceMove::AdoptExtra { slot, home } => {
                    moves::adopt_extra(&mut plan, reader, object, slot, home)?;
                    rollout::clear_spread_wait(&mut plan, reader, object, home)?;
                }
                ServiceMove::Replace { replica } => {
                    rollout::replace(&mut plan, reader, object, replica)?;
                    // The copy no longer serves endpoints.
                    permanent::publish(&mut plan, object, value)?;
                    plan.outcome = Applied::Empty;
                }
                ServiceMove::Settle { slot } => {
                    rollout::settle(&mut plan, reader, object, &value, slot, clock)?;
                }
                ServiceMove::Trial { slot } => {
                    let settings = permanent::slot_resource(reader, object, &value, slot)?;
                    if !rollout::start_home_trial(
                        &mut plan,
                        reader,
                        object,
                        slot,
                        settings.generation,
                        clock,
                    )? {
                        let downloading =
                            super::progress(&OwnerView::reader(reader), object, slot)?.is_some_and(
                                |entry| {
                                    entry.work.generation() == settings.generation
                                        && entry.result == RemoteResult::Accepted
                                },
                            );
                        moves::start_trial(
                            &mut plan,
                            reader,
                            object,
                            slot,
                            settings.generation,
                            clock,
                            downloading,
                        )?;
                    }
                }
                ServiceMove::TryHome { cover, replica } => {
                    let settings = permanent::slot_resource(reader, object, &value, cover)?;
                    rollout::try_home(&mut plan, reader, object, replica, settings.generation)?;
                    if rollout::rollout(reader, object)?
                        .kept
                        .contains_key(&replica)
                    {
                        rollout::replace(&mut plan, reader, object, replica)?;
                    }
                    moves::retire(&mut plan, reader, object, cover, None)?;
                    rollout::finish(&mut plan, reader, object, cover)?;
                    permanent::publish(&mut plan, object, value)?;
                    plan.outcome = Applied::Empty;
                }
                ServiceMove::TryReplace { replica } => {
                    let settings = permanent::slot_resource(reader, object, &value, replica)?;
                    rollout::try_home(&mut plan, reader, object, replica, settings.generation)?;
                    rollout::replace(&mut plan, reader, object, replica)?;
                    permanent::publish(&mut plan, object, value)?;
                    plan.outcome = Applied::Empty;
                }
                ServiceMove::EndHomeTrial { replica } => {
                    rollout::end_home_trial(&mut plan, reader, object)?;
                    if value_reservation(reader, permanent_assignment(object, replica))?.is_some() {
                        moves::vacate(&mut plan, reader, object, replica)?;
                        permanent::publish(&mut plan, object, value)?;
                        plan.outcome = Applied::Empty;
                    }
                }
                ServiceMove::RestoreHome { .. }
                | ServiceMove::KeepHome { .. }
                | ServiceMove::AbandonHomeTrial { .. } => {
                    let end = match next {
                        ServiceMove::RestoreHome { .. } => rollout::HomeTrialEnd::Restore,
                        ServiceMove::AbandonHomeTrial { .. } => rollout::HomeTrialEnd::Abandon,
                        _ => rollout::HomeTrialEnd::Keep,
                    };
                    rollout::finish_home_trial(&mut plan, reader, object, end)?;
                }
                ServiceMove::Vacate { replica } => {
                    moves::vacate(&mut plan, reader, object, replica)?;
                    // The copy no longer serves endpoints.
                    permanent::publish(&mut plan, object, value)?;
                    plan.outcome = Applied::Empty;
                }
                ServiceMove::Retire { slot } | ServiceMove::MakeRoom { slot, .. } => {
                    let protects = match next {
                        ServiceMove::MakeRoom { cover, .. } => Some((cover, value.generation)),
                        _ => None,
                    };
                    if let Some((cover, generation)) =
                        protects.filter(|_| slot < value.spec.replica_count())
                    {
                        moves::yield_home(&mut plan, reader, object, slot, cover, generation)?;
                    } else {
                        moves::retire(&mut plan, reader, object, slot, protects)?;
                        rollout::finish(&mut plan, reader, object, slot)?;
                    }
                    permanent::publish(&mut plan, object, value)?;
                    plan.outcome = Applied::Empty;
                }
            }
        }
        ActivateNetwork {
            project,
            node,
            generation,
            range_base,
            range_prefix,
        } => {
            project_network::check_activation_range(range_base, range_prefix)?;
            let host = standing(reader, node)?;
            project_network::acknowledge_activation(
                &mut plan,
                reader,
                &host,
                serves(&host, project)
                    || eligible_as(&host, project, HostRole::Vm)
                        && holds_vm_address(reader, project, node)?,
                project,
                node,
                generation,
            )?;
        }
        ReleaseNetworkAddress {
            project,
            node,
            generation,
            retirement,
        } => {
            mutation::cluster_view::node_at(reader, node)?;
            project_network::acknowledge_address_release(
                &mut plan, reader, project, node, generation, retirement,
            )?;
        }
        ReleaseNetwork {
            project,
            node,
            generation,
        } => {
            mutation::cluster_view::node_at(reader, node)?;
            project_network::acknowledge_release(&mut plan, reader, project, node, generation)?;
        }
        DeliverSecrets {
            work,
            ref enrolment_key,
        } => {
            let (project, service) = starting(reader, work, enrolment_key)?;
            secrets::record_delivery(&mut plan, reader, project, &service, work.node())?;
        }
        Report { .. } => unreachable!(),
    }
    Ok(plan)
}

/// Retire the work's live protected admission in this transaction. Cluster
/// owns the admission and names the record; Container only applies it.
fn retire_admission(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<()> {
    if let Some(staged) = crate::cluster_records::container_admission_retirement(reader, work)? {
        plan.stage(staged);
    }
    Ok(())
}

/// End an execution on a host's executor whose lease lapsed with the control
/// node a restore replaces, as if its host had reported it absent. Cleanup
/// and the replacement then follow their usual path. An exit that is recorded
/// already decides now whether the workload runs again, as its cleanup would
/// have: that looks at the generation, which a restore raises. `None` when
/// nothing is left to record, or when control did not place the run.
pub(in crate::apply) fn end_lapsed(
    reader: &impl Reader,
    run: PermanentRun,
) -> Decision<Option<Plan>> {
    let work = run.work;
    if work.permit.reservation_revision.is_none() {
        return Ok(None);
    }
    let mut value = permanent::row(reader, work.object)?;
    if !for_executor(reader, work.object, &value)? {
        return Ok(None);
    }
    let previous = progress(reader, work)?;
    let mut plan = Plan::new(Applied::Empty);
    let previous = match previous {
        // Offered but never acknowledged. The host may have taken it since.
        None => {
            permanent::clean_retired_remote_run(&mut plan, reader, value, work, None)?;
            return Ok(Some(plan));
        }
        Some(RemoteProgress {
            result: RemoteResult::Exited { .. },
            ..
        }) if run.resolution != Some(PermanentResolution::Absent) => {
            permanent::clean_retired_remote_run(&mut plan, reader, value, work, previous)?;
            return Ok(Some(plan));
        }
        Some(RemoteProgress {
            result:
                RemoteResult::Exited { .. } | RemoteResult::Refused { .. } | RemoteResult::Absent,
            ..
        }) => return Ok(None),
        Some(previous) => previous,
    };
    let next = RemoteProgress {
        work,
        sequence: previous
            .sequence
            .checked_add(1)
            .filter(|sequence| *sequence <= MAX_API_INTEGER)
            .ok_or(StoreError::Corrupt)?,
        result: RemoteResult::Absent,
    };
    if permanent::retire_absent_remote_run(
        &mut plan,
        reader,
        &mut value,
        work,
        next.sequence,
        false,
    )? {
        permanent::publish(&mut plan, work.object, value)?;
    }
    retire_admission(&mut plan, reader, work)?;
    plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
    Ok(Some(plan))
}

/// Move a workload `margin` generations on without changing what it runs. Its
/// images stay the ones it was resolved to, so a tag that moved since changes
/// nothing and no registry has to answer. A replica that finished for good
/// stays finished, and one in back-off waits it out. None is ready until its
/// host says so. `None` when it is deleted or on its way out, and when no
/// executor runs it.
pub(in crate::apply) fn raise_generation(
    reader: &impl Reader,
    object: Object,
    margin: u64,
) -> Decision<Option<Plan>> {
    let Some(Record::Resource(Resource::Permanent(value))) =
        reader.get(&RecordKey::Subject(Subject::Object(object)))?
    else {
        return Ok(None);
    };
    let mut value = *value;
    if value.state != PermanentState::Desired || !for_executor(reader, object, &value)? {
        return Ok(None);
    }
    let mut plan = Plan::new(Applied::Empty);
    let raised = value
        .generation
        .checked_add(margin)
        .filter(|generation| *generation <= MAX_API_INTEGER)
        .ok_or(StoreError::Corrupt)?;
    if let Some(images) = storage::pinned_images(reader, object, value.generation)? {
        storage::pin_images(&mut plan, object, raised, images);
    }
    for replica in 0..value.spec.replica_count() {
        permanent::carry_restart(&mut plan, reader, object, replica, value.generation, raised)?;
    }
    permanent::withdraw_placement_holds(&mut plan, reader, object, value.spec.replica_count())?;
    // Nobody has told the restored node how its replicas are.
    for report in &mut value.observed {
        if report.state == ReplicaState::Ready {
            report.state = ReplicaState::NotReady;
            report.sequence = report.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
        }
    }
    value.generation = raised;
    permanent::publish(&mut plan, object, value)?;
    Ok(Some(plan))
}

#[allow(
    clippy::too_many_arguments,
    reason = "every argument is a separate fact"
)]
fn report(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    command: &CommandV2,
    next: RemoteProgress,
    enrolment_key: &str,
    controller: NodeActor,
    time: PlacementTime,
    service_steps: bool,
) -> Decision<Plan> {
    let work = next.work;
    let node = standing(reader, work.node())?;
    if node.cluster.identity.enrolment_public_key.as_deref() != Some(enrolment_key) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let previous = progress(reader, work)?;
    let reported_result = next.result;
    // A terminal receipt accounts for cleanup, but a newly reported exit
    // after committed retirement cannot decide this replica's restart policy.
    let next = if previous != Some(next)
        && matches!(next.result, RemoteResult::Exited { .. })
        && crate::cluster_records::retired_container_execution(reader, work)?.is_some()
    {
        RemoteProgress {
            result: RemoteResult::Absent,
            ..next
        }
    } else {
        next
    };
    if (previous == Some(next)
        || reader.executor_slots()
            && previous.is_some_and(|prior| executor_refusal_retry(prior, next)))
        && matches!(
            next.result,
            RemoteResult::Exited { .. } | RemoteResult::Refused { .. } | RemoteResult::Absent
        )
    {
        let mut plan = Plan::new(Applied::Empty);
        retire_admission(&mut plan, reader, work)?;
        return Ok(plan);
    }
    let identity = Identity::Node(work.node());
    let view = permanent::execution(reader, identity, work.object, work.replica)?;
    let superseded = work.generation() < view.resource.generation;
    let drained = ends_drained(&node, &view);
    if view.permit != Some(work.permit)
        || work.generation() > view.resource.generation
        || crate::cluster_records::execution_standing(reader, &node, work.node(), work.permit.id)?
            .execution_fenced
        || (!superseded
            && launch_images(reader, work.object, &view.resource.spec, work.generation())?
                .is_none())
        || !(drained || keeps(&node, &view.resource))
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    // Deletion, an edit and the drain of a VM's host withdraw renewal. The host
    // still reports how the exact dispatched permit ended: unknown keeps it
    // held and a proven absence retires it, so deletion can finish and a VM can
    // start again. Started and probe reports are acknowledged without a
    // transition.
    let retiring = (superseded
        || view.withdrawn
        || view.resource.state == PermanentState::Deleting
        || scaling_down(&view, work.replica)
        || drained)
        && previous.is_some()
        && matches!(
            next.result,
            RemoteResult::Downloading { .. }
                | RemoteResult::Started
                | RemoteResult::Probe { .. }
                | RemoteResult::Unknown
                | RemoteResult::Absent
                | RemoteResult::Exited { .. }
                | RemoteResult::Refused { .. }
        );
    if !view.runnable && !retiring {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    if previous == Some(next) {
        return Ok(Plan::new(Applied::Empty));
    }
    if next.sequence != previous.map_or(1, |previous| previous.sequence.saturating_add(1))
        || next.sequence > MAX_API_INTEGER
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    use RemoteResult::*;
    if retiring && matches!(next.result, Started | Probe { .. } | Downloading { .. }) {
        return Ok(Plan::new(Applied::Empty));
    }
    if let Exited { container, .. } = reported_result {
        let count = match &view.resource.spec.workload {
            // One machine, reported as the only member.
            PermanentConfig::Vm(_) => 1,
            PermanentConfig::Service(_) if superseded => MAX_SERVICE_CONTAINERS,
            PermanentConfig::Service(spec) => spec.containers.len(),
            PermanentConfig::Route(_) => return Err(StoreError::Corrupt.into()),
        };
        if usize::from(container) >= count {
            return Err(ErrorCode::InvalidRequest.into());
        }
    }
    let update = |update| Mutation::UpdatePermanentRun { work, update };
    let mutation = match (previous.map(|previous| previous.result), next.result) {
        (None, Accepted)
            if view.volumes.access == VolumeAccess::Ready
                && admitted(
                    reader,
                    &node,
                    maintenance::clock(reader)?.at,
                    controller,
                    time,
                )?
                && source_allowed(reader, quota, &view.resource)? =>
        {
            update(PermanentRunUpdate::MarkDispatched {
                operation_id: permanent::remote_operation(work),
                unstarted: true,
            })
        }
        (Some(Accepted | Downloading { .. } | Unknown), Downloading { bytes })
            if bytes > 0
                && bytes <= MAX_API_INTEGER
                && view
                    .runs
                    .iter()
                    .any(|run| run.work == work && run.sample.is_none()) =>
        {
            let mut plan = Plan::new(Applied::Empty);
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        (Some(Accepted | Downloading { .. } | Started | Probe { .. } | Unknown), Started) => {
            update(PermanentRunUpdate::Observe(PermanentObservation {
                sequence: next.sequence,
                exits: 0,
                restarts: 0,
                uncertain_if_live: true,
                state: PermanentObservationState::Running { ready: true },
            }))
        }
        (Some(Started | Probe { .. }), Probe { sample }) => Mutation::ReportServiceProbe {
            work,
            report: sample,
        },
        (
            Some(Accepted | Downloading { .. } | Started | Probe { .. } | Unknown),
            Exited {
                container,
                exit_status,
            },
        ) if !retiring => {
            let mut plan = Plan::new(Applied::Empty);
            permanent::observe_remote_exit(
                &mut plan,
                reader,
                permanent::row(reader, work.object)?,
                work,
                next.sequence,
                container,
                exit_status,
            )?;
            if service_steps && exit_status != 0 {
                rollout::note_failure(&mut plan, reader, work)?;
            }
            retire_admission(&mut plan, reader, work)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        (Some(Accepted | Downloading { .. } | Started | Probe { .. }), Unknown) => {
            update(PermanentRunUpdate::Hold(PermanentHold::Start))
        }
        (
            Some(Accepted | Downloading { .. } | Started | Probe { .. } | Unknown),
            Absent | Exited { .. },
        ) => {
            // Only a cleanup that proved stop, destroy and detach reports
            // absence. It clears a start hold and releases the permit for a
            // fresh offer through the same path as a refused launch.
            let mut value = permanent::row(reader, work.object)?;
            let mut plan = Plan::new(Applied::Empty);
            if permanent::retire_absent_remote_run(
                &mut plan,
                reader,
                &mut value,
                work,
                next.sequence,
                false,
            )? {
                permanent::publish(&mut plan, work.object, value)?;
            }
            retire_admission(&mut plan, reader, work)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        (Some(Accepted | Downloading { .. }), Refused { reason })
        | (
            Some(Unknown),
            Refused {
                reason:
                    reason @ (RemoteRefusal::ExecutorRefused
                    | RemoteRefusal::ExecutorCapacity
                    | RemoteRefusal::ExecutorSlotHeld),
            },
        ) if view
            .runs
            .iter()
            .any(|run| run.work == work && run.sample.is_none()) =>
        {
            let mut value = permanent::row(reader, work.object)?;
            value.conditions.push(PermanentCondition {
                reason: reason.reason().into(),
                message: Some(permanent::refusal_message(work.replica, work.permit.id)),
                ..PermanentConditionType::HostUncertain.condition()
            });
            let mut plan = Plan::new(Applied::Empty);
            permanent::retire_refused_remote_run(&mut plan, reader, &mut value, work)?;
            retire_admission(&mut plan, reader, work)?;
            permanent::publish(&mut plan, work.object, value)?;
            plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
            return Ok(plan);
        }
        _ => return Err(ErrorCode::PermanentReportStale.into()),
    };
    let mut plan = permanent::prepare(reader, quota, identity, &nested(command, mutation))?;
    plan.stage(super::stage_progress(work.object, work.replica, Some(next)));
    if service_steps && matches!(next.result, Started | Probe { .. } | Unknown) {
        let clock = maintenance::clock(reader)?.at;
        if let Some(health) = super::readiness::track_rollout(
            &mut plan,
            reader,
            &view.resource,
            work,
            clock,
            next.result != Unknown,
        )? {
            rollout::note_recovery(&mut plan, reader, work, health)?;
        }
    }
    if service_steps
        && matches!(
            (previous.map(|last| last.result), next.result),
            (None, Accepted) | (Some(Accepted | Downloading { .. }), Started)
        )
    {
        let clock = maintenance::clock(reader)?.at;
        let downloading = next.result == Accepted;
        moves::progress_trial(&mut plan, reader, work, clock, downloading)?;
        rollout::progress_home_trial(&mut plan, reader, work, clock, downloading)?;
    }
    Ok(plan)
}

// A host retries a detailed refusal as ExecutorRefused when it receives no
// reply. Either acknowledgement can be lost. Recognize the original receipt
// without changing the reason the leader first committed.
fn executor_refusal_retry(previous: RemoteProgress, next: RemoteProgress) -> bool {
    use RemoteRefusal::{ExecutorCapacity, ExecutorRefused, ExecutorSlotHeld};
    use RemoteResult::Refused;
    previous.work == next.work
        && previous.sequence == next.sequence
        && matches!(
            (previous.result, next.result),
            (
                Refused {
                    reason: ExecutorRefused
                },
                Refused {
                    reason: ExecutorCapacity | ExecutorSlotHeld
                }
            ) | (
                Refused {
                    reason: ExecutorCapacity | ExecutorSlotHeld
                },
                Refused {
                    reason: ExecutorRefused
                }
            )
        )
}
