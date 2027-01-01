use super::mutation::PlacementHolds;
use super::*;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::container::restart::restart_reserved;

const MAX_TRACKED_RUNS: usize = 64;

pub(super) fn usage(
    reader: &impl Reader,
    scope: EphemeralScope,
) -> StorageResult<EphemeralCapacity> {
    match reader.get(&RecordKey::PermanentUsage(scope))? {
        None => Ok(EphemeralCapacity::default()),
        Some(Record::PermanentUsage(value)) => Ok(value),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn total_held(
    reader: &impl Reader,
    scope: EphemeralScope,
    ephemeral: EphemeralCapacity,
) -> StorageResult<EphemeralCapacity> {
    Ok(combine(ephemeral, usage(reader, scope)?))
}

/// What Environment publishes about a tenant scope for the owners of
/// permanent compute: the held ceiling, the largest replica and the image
/// sources the effective policy allows. It is a read-only fact.
#[derive(Clone, Debug)]
pub(in crate::apply) struct TenantLimits {
    pub(in crate::apply) held: EphemeralCapacity,
    pub(in crate::apply) max_size: Resources,
    pub(in crate::apply) image_sources: BTreeSet<ImageSource>,
}

/// The shared quota as the permanent owners see it. Environment owns the
/// ceiling, the policies and ephemeral held usage; composition passes an
/// implementation in. Two methods keep each caller's reads, and their order,
/// as they were.
pub(in crate::apply) trait TenantQuota {
    /// The effective limits for the scope.
    fn limits(&self, reader: &impl Reader, scope: EphemeralScope) -> Decision<TenantLimits>;
    /// What the scope's ephemeral requests hold now.
    fn ephemeral_held(
        &self,
        reader: &impl Reader,
        scope: EphemeralScope,
    ) -> StorageResult<EphemeralCapacity>;
}

fn combine(left: EphemeralCapacity, right: EphemeralCapacity) -> EphemeralCapacity {
    EphemeralCapacity {
        count: left.count.saturating_add(right.count),
        resources: left.resources.add(right.resources),
    }
}

/// Whether the project has room for one more copy of this service. An extra
/// copy during a change is not charged, because it is gone afterwards, but it
/// does not start above the limit either.
pub(in crate::apply) fn quota_allows_one_more(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    value: &PermanentResource,
) -> Decision<bool> {
    let copy = EphemeralCapacity {
        count: 1,
        resources: value.spec.replica_resources(),
    };
    for scope in EphemeralScope::for_project(value.project) {
        let held = combine(usage(reader, scope)?, quota.ephemeral_held(reader, scope)?);
        if !combine(held, copy).fits(quota.limits(reader, scope)?.held) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn update_quota(
    plan: &mut Plan,
    reader: &impl Reader,
    quota: &impl TenantQuota,
    project: ProjectScope,
    before: Option<&PermanentSpec>,
    after: Option<&PermanentSpec>,
) -> Decision<()> {
    for scope in EphemeralScope::for_project(project) {
        let used = usage(reader, scope)?;
        let before_charge = before.map_or_else(EphemeralCapacity::default, PermanentSpec::charge);
        let after_charge = after.map_or_else(EphemeralCapacity::default, PermanentSpec::charge);
        let new = combine(
            EphemeralCapacity {
                count: used
                    .count
                    .checked_sub(before_charge.count)
                    .ok_or(StoreError::Corrupt)?,
                resources: used
                    .resources
                    .subtract(before_charge.resources)
                    .map_err(|_| StoreError::Corrupt)?,
            },
            after_charge,
        );
        if let Some(after) = after {
            let limits = quota.limits(reader, scope)?;
            let held = quota.ephemeral_held(reader, scope)?;
            let previous = combine(used, held);
            let ceiling = EphemeralCapacity {
                count: limits.held.count.max(previous.count),
                resources: limits.held.resources.component_max(previous.resources),
            };
            let max_size = before
                .filter(|old| old.replica_count() >= after.replica_count())
                .map_or(limits.max_size, |old| {
                    limits.max_size.component_max(old.replica_resources())
                });
            if !combine(new, held).fits(ceiling)
                || after.replica_resources().shortage(max_size).is_some()
            {
                return Err(ErrorCode::PermanentQuota.into());
            }
        }
        plan.put(
            RecordKey::PermanentUsage(scope),
            if new.count == 0 {
                Record::Pruned
            } else {
                Record::PermanentUsage(new)
            },
        );
    }
    Ok(())
}

pub(super) fn path(
    object: Object,
    method: &'static str,
    action: Action,
) -> Decision<mutation::Access> {
    let Collection::Permanent {
        project,
        resource_kind: kind,
    } = object.collection
    else {
        return Err(ErrorCode::InvalidRequest.into());
    };
    let suffix = if action == Action::ManagePermanent {
        "/management"
    } else {
        ""
    };
    Ok(mutation::Access {
        action,
        target: if method == "PUT" && suffix.is_empty() {
            Target::Project(project)
        } else {
            Target::Object(object)
        },
        method: Some(method),
        path: format!(
            "/organisations/{}/projects/{}/{}/{}{}",
            project.organisation_id,
            project.project_id,
            kind.path(),
            object.id,
            suffix,
        ),
    })
}

pub(super) fn internal_path(object: Object, action: &str) -> Decision<mutation::Access> {
    let mut access = path(object, "INTERNAL", Action::Internal)?;
    access.path.push('/');
    access.path.push_str(action);
    Ok(access)
}

pub(super) fn row(reader: &impl Reader, object: Object) -> Decision<PermanentResource> {
    match required(reader, object)? {
        Resource::Permanent(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The service or VM as one replica slot has to run it: its settings, its
/// generation and how many slots are wanted. Every check of a single slot
/// reads this. The stored row stays the only value to publish.
pub(crate) fn slot_resource<'a>(
    reader: &dyn Reader,
    object: Object,
    value: &'a PermanentResource,
    replica: u16,
) -> StorageResult<Cow<'a, PermanentResource>> {
    Ok(
        match container::rollout::earlier(reader, object, value, replica)? {
            Some((generation, earlier)) => {
                let mut slot = value.clone();
                slot.generation = generation;
                slot.spec = earlier.spec;
                slot.spec.keep_run_state(&value.spec);
                Cow::Owned(slot)
            }
            None => Cow::Borrowed(value),
        },
    )
}

pub(super) fn report_permit(
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> StorageResult<Option<ReportPermit>> {
    match reader.get(&RecordKey::PermanentPermit(object, replica))? {
        None => Ok(None),
        Some(Record::PermanentPermit(permit)) => Ok(Some(permit)),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn replica_span(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<u16> {
    let stored = match container::ServiceView::of(object) {
        Some(service) => service.replica_span(&OwnerView::reader(reader))?,
        None => match reader.get(&RecordKey::ServiceReplicaSpan(object))? {
            Some(Record::ServiceReplicaSpan(span)) => Some(span),
            None => None,
            _ => return Err(StoreError::Corrupt),
        },
    };
    match stored {
        None => Ok(value.spec.replica_count()),
        Some(span) if span > value.spec.replica_count() && span <= MAX_SERVICE_REPLICAS => Ok(span),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn retiring_replica(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<Option<u16>> {
    let span = replica_span(reader, object, value)?;
    Ok((span > value.spec.replica_count()).then(|| span - 1))
}

fn confirmed(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> Decision<bool> {
    if reader
        .get(&RecordKey::AssignmentNode(permanent_assignment(
            object, replica,
        )))?
        .is_some()
    {
        return Ok(false);
    }
    confirmed_stop(reader, object, value, replica)
}

fn confirmed_stop(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> Decision<bool> {
    let Some(permit) = report_permit(reader, object, replica)? else {
        return Ok(true);
    };
    if let Some(report) = value.observed.iter().find(|report| {
        report.replica == replica
            && report.permit_id == permit.id
            && report.state == ReplicaState::Stopped
    }) {
        let work = PermanentWork {
            object,
            replica,
            permit,
        };
        if report.stop_evidence == Some(StopEvidence::ExitConfirmed)
            || crate::cluster_records::live_vm_admission(&OwnerView::reader(reader), work)?
                .is_none()
        {
            return Ok(true);
        }
    }
    Ok(execution_fenced(reader, object, permit)?)
}

/// A cluster VM permit always needs exact release. For other workload kinds,
/// an existing protected admission also rules out administrative exclusion
/// as stop proof.
pub(super) fn permit_needs_exact_release(
    reader: &impl Reader,
    object: Object,
    permit: ReportPermit,
) -> StorageResult<bool> {
    Ok(permit.protection == PermanentProtection::FailoverProtected
        && (matches!(
            object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Vm,
                ..
            }
        ) || crate::cluster_records::permit_has_admission(
            &OwnerView::reader(reader),
            permit.id,
        )?))
}

fn execution_fenced(
    reader: &impl Reader,
    object: Object,
    permit: ReportPermit,
) -> StorageResult<bool> {
    Ok(reader
        .get(&RecordKey::PermanentExecutionFence(permit.id))?
        .is_some()
        || (!permit_needs_exact_release(reader, object, permit)?
            && execution_revision(reader, RecordKey::PermanentFence(permit.node))? >= permit.id))
}

/// Release follows either confirmed exclusion or the stop check below.
/// Resolve the pre-release reservation before its assignment is pruned.
/// A prior permit can still belong to another host during a move.
pub(super) fn retire_released_vm(
    plan: &mut Plan,
    reader: &impl Reader,
    workload: Uuid,
    node: NodeActor,
) -> StorageResult<()> {
    let Some(Record::PermanentReservation(reservation)) =
        reader.get(&RecordKey::PermanentReservation(workload))?
    else {
        return Ok(());
    };
    let object = reservation.object;
    let replica = reservation.replica;
    if let Some(permit) =
        report_permit(reader, object, replica)?.filter(|permit| permit.node == node)
    {
        retire_vm_admission(
            plan,
            reader,
            PermanentWork {
                object,
                replica,
                permit,
            },
        )?;
    }
    Ok(())
}

pub(super) fn ensure_permanent_stopped(reader: &impl Reader, workload: Uuid) -> Decision<()> {
    if let Some(Record::PermanentReservation(reservation)) =
        reader.get(&RecordKey::PermanentReservation(workload))?
    {
        let resource = row(reader, reservation.object)?;
        if let Some(permit) = report_permit(reader, reservation.object, reservation.replica)? {
            storage::ensure_detached(reader, permit)?;
        }
        if !confirmed_stop(reader, reservation.object, &resource, reservation.replica)? {
            return Err(ErrorCode::PermanentBusy.into());
        }
    }
    Ok(())
}

fn execution_revision(reader: &impl Reader, key: RecordKey) -> StorageResult<Version> {
    match reader.get(&key)? {
        None => Ok(0),
        Some(Record::ExecutionRevision(revision)) => Ok(revision),
        _ => Err(StoreError::Corrupt),
    }
}

/// A committed fencing hold records positive evidence for permits issued
/// to this incarnation up to this point. Later resets cannot erase it.
pub(super) fn fence(plan: &mut Plan, reader: &impl Reader, node: NodeActor) -> StorageResult<()> {
    let through = execution_revision(reader, RecordKey::PermanentPermitSequence)?;
    plan.put(
        RecordKey::PermanentFence(node),
        Record::ExecutionRevision(through),
    );
    Ok(())
}

fn ensure_unbound(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    slots: std::ops::Range<u16>,
) -> Decision<()> {
    for replica in slots {
        if !confirmed(reader, object, value, replica)? {
            return Err(ErrorCode::PermanentBusy.into());
        }
        if let Some(permit) = report_permit(reader, object, replica)? {
            retire_vm_admission(
                plan,
                reader,
                PermanentWork {
                    object,
                    replica,
                    permit,
                },
            )?;
            plan.put(
                RecordKey::PermanentExecutionFence(permit.id),
                Record::Pruned,
            );
        }
        plan.put(RecordKey::PermanentPermit(object, replica), Record::Pruned);
        plan.stage(container::stage_progress(object, replica, None));
        put_restart(plan, object, replica, None);
        put_restart_streak(plan, object, replica);
    }
    Ok(())
}

/// Forgets an extra copy that has given its reservation back. Also forgets
/// the permit of a wanted copy whose node was removed, so that it can start on
/// another node.
pub(super) fn forget_copy(
    reader: &impl Reader,
    object: Object,
    mut value: PermanentResource,
    slot: u16,
) -> Decision<Plan> {
    let mut plan = Plan::new(Applied::Empty);
    let mut runs = runs(reader, object)?;
    if prune_runs(&mut plan, reader, object, &value, &mut runs, |run| {
        run.work.replica == slot
    })? {
        project_run_conditions(&mut value, &runs);
    }
    if !confirmed(reader, object, &value, slot)?
        || runs.values().any(|run| run.work.replica == slot)
    {
        return Err(ErrorCode::PermanentBusy.into());
    }
    if let Some(permit) = report_permit(reader, object, slot)? {
        storage::ensure_detached(reader, permit)?;
        plan.put(
            RecordKey::PermanentExecutionFence(permit.id),
            Record::Pruned,
        );
        plan.put(RecordKey::PermanentPermit(object, slot), Record::Pruned);
    }
    plan.stage(container::stage_progress(object, slot, None));
    put_restart(&mut plan, object, slot, None);
    put_restart_streak(&mut plan, object, slot);
    container::moves::forget(&mut plan, reader, object, slot)?;
    if value.spec.stopped() {
        let span = replica_span(reader, object, &value)?;
        let span = (span > value.spec.replica_count()).then_some(span);
        let mut left = container::moves::standin_slots(reader, object)?;
        left.retain(|standin| *standin != slot);
        project_retiring(&mut plan, reader, object, &mut value, span, &left)?;
    }
    value.observed.retain(|report| report.replica != slot);
    publish(&mut plan, object, value)?;
    plan.outcome = Applied::Empty;
    Ok(plan)
}

fn validate_spec(
    kind: PermanentKind,
    spec: &PermanentSpec,
    manager: PermanentManager,
    rules: CommandRules,
) -> Decision<()> {
    // Only a database command creates the service of an engine.
    if kind != spec.kind() || !manager.enabled() || engine(spec) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    spec.validate()?;
    // Before schema 83, these values were invalid. Replay that refusal even
    // if its original receipt was lost. It comes last, as it did then.
    if !rules.service_folders()
        && matches!(&spec.workload, PermanentConfig::Service(service)
            if service.required_features().contains(SERVICE_FOLDERS_FEATURE))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

fn active_host(reader: &impl Reader, actor: NodeActor) -> Decision<Node> {
    let node = mutation::cluster_view::node_at(reader, actor).map_err(|err| match err {
        Failure::Rejected(_) => Failure::Rejected(ErrorCode::PermanentReportAuthority),
        other @ Failure::Store(_) => other,
    })?;
    if node.cluster.state != NodeState::Active || node.cluster.placement.fenced {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok(node)
}

fn reservation_for_permit(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
    node: &Node,
) -> Decision<Option<Version>> {
    if let Some(request) = value.spec.placement_for(value.project, node) {
        let id = permanent_assignment(object, replica);
        if matches!(reader.get(&RecordKey::PermanentReservation(id))?,
            Some(Record::PermanentReservation(reservation))
                if reservation.generation != value.generation || reservation.node.node_id != node.id
                    || reservation.node.incarnation != node.cluster.incarnation)
        {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
        if !matches!(reader.get(&RecordKey::AssignmentNode(id))?, Some(Record::AssignmentNode(owner)) if owner == node.id)
        {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
        let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
        if !ledger.reservations.get(&id).is_some_and(|reservation| {
            reservation.bucket == Bucket::Permanent
                && reservation.organisation_id == request.organisation_id
                && node
                    .cluster
                    .tenancy
                    .permits(reservation.organisation_id, reservation.workload_kind)
                && reservation.role == request.role
                && reservation.architecture == request.architecture
                && reservation.workload_kind == request.workload_kind
                && reservation.resources == request.resources
        }) {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
        let revision = execution_revision(reader, RecordKey::AssignmentRevision(id))?;
        if revision == 0 {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
        return Ok(Some(revision));
    } else if !node.cluster.roles.host.contains(&HostRole::Ingress)
        || !node
            .cluster
            .tenancy
            .permits(Some(value.project.organisation_id), WorkloadKind::General)
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    Ok(None)
}

/// Whether an extra copy makes up for a desired one that is stopping or
/// starting: as many copies are ready as the service asks for. Only a report
/// from above the desired slots without a scale-down comes from an extra copy.
fn covered(value: &PermanentResource) -> bool {
    let desired = value.spec.replica_count();
    value
        .observed
        .iter()
        .any(|report| report.replica >= desired)
        && !value
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::ScalingDown)
        && value
            .observed
            .iter()
            .filter(|report| {
                report.generation == value.generation && report.state == ReplicaState::Ready
            })
            .count()
            >= usize::from(desired)
}

fn conditions(value: &PermanentResource) -> Vec<PermanentCondition> {
    use PermanentConditionType::*;
    let mut result = BTreeSet::new();
    if matches!(value.spec.workload, PermanentConfig::Route(_)) {
        result.insert(PublicationPending);
    }
    if value.state == PermanentState::Deleting {
        result.insert(DeletionPending);
    }
    if value.drift.is_some() {
        result.insert(ManagementDrift);
    }
    // The replicas of a stopped service are expected to end.
    let expected = !value.spec.stopped();
    let current = value
        .observed
        .iter()
        .filter(|report| report.generation == value.generation);
    if current.clone().count() < usize::from(value.spec.replica_count()) {
        result.insert(ReadinessPending);
    }
    let covered = covered(value);
    for report in &value.observed {
        match report.state {
            ReplicaState::Uncertain => {
                result.insert(HostUncertain);
            }
            _ if covered => {}
            ReplicaState::NotReady | ReplicaState::Stopped
                if expected && report.generation == value.generation =>
            {
                result.insert(NotReady);
            }
            ReplicaState::Starting if expected && report.generation == value.generation => {
                result.insert(ReadinessPending);
            }
            _ => {}
        }
    }
    result
        .into_iter()
        .map(PermanentConditionType::condition)
        .collect()
}

/// Replaces what the reports of `value` say about its readiness by what those
/// of `serving` say.
pub(in crate::apply) fn project_report_conditions(
    value: &mut PermanentResource,
    serving: &PermanentResource,
) {
    use PermanentConditionType::{NotReady, ReadinessPending};
    let reported =
        |condition: &PermanentCondition| matches!(condition.kind, NotReady | ReadinessPending);
    value.conditions.retain(|condition| !reported(condition));
    let shown = conditions(serving).into_iter().filter(reported);
    value.conditions.splice(..0, shown);
}

/// Commit what an edit or a finished replica leaves retiring: `span` when
/// slots above the desired count are still held. A stopped service records
/// since when it is stopping or stopped, and drops conditions about running.
/// It is not stopped while one of the extra copies in `standins` is left.
fn project_retiring(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
    span: Option<u16>,
    standins: &[u16],
) -> StorageResult<()> {
    use PermanentConditionType::{ScalingDown, Stopped, Stopping};
    put_replica_span(plan, object, span);
    let stopping = span.is_some() || !standins.is_empty();
    let wanted = match (value.spec.stopped(), span) {
        (true, _) if stopping => Some(Stopping),
        (true, _) => Some(Stopped),
        (false, Some(_)) => Some(ScalingDown),
        (false, None) => None,
    };
    let known = value
        .conditions
        .iter()
        .any(|condition| Some(condition.kind) == wanted);
    value.conditions.retain(|condition| {
        !matches!(condition.kind, ScalingDown | Stopping | Stopped)
            || Some(condition.kind) == wanted
    });
    if value.spec.stopped() {
        value.conditions.retain(|condition| {
            !is_volume_condition(condition)
                && condition.reason != container::placement::IMAGE_RESOLUTION_UNCONFIRMED
                // A replica that is gone has nothing left to resolve.
                && (stopping || condition.kind == Stopped)
        });
    }
    if let Some(kind) = wanted.filter(|_| !known) {
        value.conditions.push(PermanentCondition {
            since: match kind {
                ScalingDown => None,
                _ => Some(maintenance::clock(reader)?.at),
            },
            message: (kind == Stopped)
                .then(|| "Stopped on request. Its settings and volumes are kept.".into()),
            ..kind.condition()
        });
    }
    Ok(())
}

fn reconcile_key(object: Object) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(
        Collection::PermanentReconcile,
        permanent_assignment(object, 0),
    )))
}

pub(super) fn cluster_vm_host(node: &Node) -> bool {
    !node.cluster.roles.control && node.cluster.roles.host.contains(&HostRole::Vm)
}

pub(super) fn plan_cluster_vm(
    reader: &impl Reader,
    object: Object,
    vm: &PermanentResource,
    at: Timestamp,
) -> Decision<PlacementDecision> {
    if !vm.spec.cluster_vm()
        || protection(reader, object)? != PermanentProtection::FailoverProtected
        || vm.state != PermanentState::Desired
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    if crate::cluster_records::slot_reservation(reader, object, 0)?
        .reservation
        .is_some()
    {
        return Ok(PlacementDecision::blocked(
            ErrorCode::AssignmentAlreadyReserved,
        ));
    }
    let mut candidates = Vec::new();
    for (node, ledger) in mutation::placement_nodes(reader)? {
        if cluster_vm_ready(reader, &node, at)? {
            let request = vm
                .spec
                .placement_for(vm.project, &node)
                .ok_or(StoreError::Corrupt)?;
            if !environment::Holds.allows(
                reader,
                node.id,
                maintenance::clock(reader)?.at,
                permanent_assignment(object, 0),
                &request,
            )? {
                continue;
            }
            candidates.push(crate::cluster::explain_node(
                &request,
                PlacementNode {
                    node: &node,
                    ledger: &ledger,
                },
            ));
        }
    }
    Ok(crate::cluster::summarize(candidates.into_iter()))
}

/// Whether a node may take a cluster virtual machine, apart from its room:
/// a Linux VM host outside the control set, in the mesh and heard from
/// recently.
pub(super) fn cluster_vm_ready(reader: &impl Reader, node: &Node, at: Timestamp) -> Decision<bool> {
    let actor = NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    };
    Ok(cluster_vm_host(node)
        && node.provides(Ability::Assignments)
        && crate::persistence::mesh_fences(reader)?
            .allows(actor, &node.cluster.identity.mesh_public_key)
        && crate::cluster_records::host_contact::vm_host_recent(
            &OwnerView::reader(reader),
            actor,
            at,
        )?)
}

pub(super) fn cluster_vm_offer(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
) -> Decision<View> {
    use std::ops::Bound::{Excluded, Unbounded};

    let Identity::Node(host) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let node = mutation::cluster_view::node_at(reader, host)?;
    let empty = |next_after| View::ClusterVmOffers {
        offer: None,
        next_after,
    };
    if !node.provides(Ability::Assignments) || !cluster_vm_host(&node) {
        return Ok(empty(None));
    }
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.id)?;
    let mut visited = None;
    for (&workload, _) in ledger
        .reservations
        .range((after.map_or(Unbounded, Excluded), Unbounded))
        .take(32)
    {
        visited = Some(workload);
        let Some(slot) = mutation::replacement_reservation(reader, workload)? else {
            continue;
        };
        if slot.node != host
            || slot.replica != 0
            || !matches!(
                slot.object.collection,
                Collection::Permanent {
                    resource_kind: PermanentKind::Vm,
                    ..
                }
            )
        {
            continue;
        }
        if !report_permit(reader, slot.object, slot.replica)?.is_some_and(|permit| {
            permit.node == host && permit.protection == PermanentProtection::FailoverProtected
        }) {
            continue;
        }
        let current = authorise(reader, identity, slot.object, slot.replica)?;
        let Some(permit) = current.permit.filter(|permit| {
            current.runnable && permit.protection == PermanentProtection::FailoverProtected
        }) else {
            continue;
        };
        let PermanentConfig::Vm(spec) = current.resource.spec.workload else {
            return Err(StoreError::Corrupt.into());
        };
        let work = PermanentWork {
            object: slot.object,
            replica: slot.replica,
            permit,
        };
        let replacement =
            crate::cluster_records::protected::replacement_generation(reader, permit.id)?;
        return Ok(View::ClusterVmOffers {
            offer: Some(Box::new(ClusterVmOffer {
                work,
                spec,
                replacement,
            })),
            next_after: visited,
        });
    }
    Ok(empty(visited))
}

pub(super) fn cluster_vm_withdrawn(
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<bool> {
    Ok(
        work.permit.protection == PermanentProtection::FailoverProtected
            && matches!(
                work.object.collection,
                Collection::Permanent {
                    resource_kind: PermanentKind::Vm,
                    ..
                }
            )
            && work.replica == 0
            && crate::cluster_records::slot_reservation(reader, work.object, work.replica)?
                .revision
                != work.permit.reservation_revision
            && reader
                .get(&RecordKey::PermanentExecutionFence(work.permit.id))?
                .is_some()
            && !crate::cluster_records::permit_has_admission(
                &OwnerView::reader(reader),
                work.permit.id,
            )?,
    )
}

pub(super) fn project_cluster_vm_wait(
    reader: &impl Reader,
    object: Object,
    vm: &mut PermanentResource,
    at: Timestamp,
) -> Decision<()> {
    if vm.state == PermanentState::Desired
        && vm.spec.cluster_vm()
        && protection(reader, object)? == PermanentProtection::FailoverProtected
    {
        if let PlacementDecision::Blocked { reason, .. } = plan_cluster_vm(reader, object, vm, at)?
        {
            if reason != ErrorCode::AssignmentAlreadyReserved {
                let mut condition = PermanentConditionType::PlacementBlocked.condition();
                condition.message = Some("Waiting for a compatible Linux VM host with recent contact and available permanent capacity.".into());
                vm.conditions.push(condition);
            }
        }
    }
    Ok(())
}

pub(super) fn protection(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<PermanentProtection> {
    match reader.get(&RecordKey::PermanentProtection(object))? {
        None => Ok(PermanentProtection::Local),
        Some(Record::PermanentProtection(value)) => Ok(value),
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn drain(plan: &mut Plan, reader: &impl Reader, node: NodeActor) -> StorageResult<()> {
    let through = execution_revision(reader, RecordKey::PermanentPermitSequence)?;
    plan.put(
        RecordKey::PermanentDrain(node),
        Record::ExecutionRevision(through),
    );
    Ok(())
}

/// Whether `work` is the run of a VM that got its permit before the last drain
/// of its node, which has to end it. That stays so after the drain is over: the
/// VM comes back under a new permit.
pub(super) fn drained(reader: &impl Reader, work: PermanentWork) -> StorageResult<bool> {
    let Collection::Permanent {
        resource_kind: PermanentKind::Vm,
        ..
    } = work.object.collection
    else {
        return Ok(false);
    };
    let through = execution_revision(reader, RecordKey::PermanentDrain(work.node()))?;
    Ok(through >= work.permit.id)
}

pub(in crate::apply) fn runs(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<BTreeMap<Version, PermanentRun>> {
    match reader.get(&RecordKey::PermanentRuns(object))? {
        None => Ok(BTreeMap::new()),
        Some(Record::PermanentRuns(value)) => {
            let count = value.len();
            let runs: BTreeMap<_, _> = value
                .into_iter()
                .map(|run| (run.work.permit.id, run))
                .collect();
            if count > MAX_TRACKED_RUNS
                || runs.len() != count
                || runs.values().any(|run| run.work.object != object)
            {
                return Err(StoreError::Corrupt);
            }
            Ok(runs)
        }
        _ => Err(StoreError::Corrupt),
    }
}

pub(super) fn track_offer(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> Decision<()> {
    let mut tracked = runs(reader, work.object)?;
    if tracked.len() >= MAX_TRACKED_RUNS
        || tracked.values().any(|run| run.work.replica == work.replica)
    {
        return Err(ErrorCode::PermanentBusy.into());
    }
    tracked.insert(
        work.permit.id,
        PermanentRun {
            work,
            retiring: false,
            first_dispatch: None,
            hold: None,
            resolution: None,
            sample: None,
            exit: None,
        },
    );
    plan.put(run_key(work), Record::PermanentWork(work));
    put_runs(plan, work.object, Some(tracked.into_values().collect()));
    Ok(())
}

pub(super) fn retire_refused_remote_run(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
) -> Decision<()> {
    let mut tracked = runs(reader, work.object)?;
    let run = tracked
        .get_mut(&work.permit.id)
        .filter(|run| {
            run.work == work
                && run.sample.is_none()
                && matches!(run.hold, None | Some(PermanentHold::Start))
        })
        .ok_or(ErrorCode::PermanentReportStale)?;
    run.retiring = true;
    run.hold = None;
    run.resolution = Some(PermanentResolution::Absent);
    let message = format!("Replica {}, permit {}", work.replica, work.permit.id);
    value.conditions.retain(|condition| {
        !PermanentHold::is_start_reason(&condition.reason)
            || condition.message.as_deref() != Some(message.as_str())
    });
    put_runs(plan, work.object, Some(tracked.into_values().collect()));
    Ok(())
}

pub(super) fn clean_retired_remote_run(
    plan: &mut Plan,
    reader: &impl Reader,
    mut value: PermanentResource,
    work: PermanentWork,
    receipt: Option<RemoteProgress>,
) -> Decision<()> {
    if let Some(RemoteProgress {
        sequence,
        result: RemoteResult::Exited { .. },
        ..
    }) = receipt
    {
        let run = runs(reader, work.object)?;
        if run
            .get(&work.permit.id)
            .is_some_and(|run| run.resolution != Some(PermanentResolution::Absent))
        {
            if retire_absent_remote_run(plan, reader, &mut value, work, sequence, true)? {
                publish(plan, work.object, value)?;
            }
            return Ok(());
        }
    }
    let waiting_for_detach = storage::has_grants(reader, work.permit)?;
    if waiting_for_detach && storage::consumer_stopped(reader, work)? {
        return Ok(());
    }
    let change = RunChange::CleanRemote {
        unstarted: receipt.is_none(),
        waiting_for_detach,
    };
    change_run(plan, reader, &mut value, work, change)?;
    if waiting_for_detach {
        return Ok(());
    }
    plan.put(
        RecordKey::PermanentPermit(work.object, work.replica),
        Record::Pruned,
    );
    // Control fenced it if it settled the replica of a removed node.
    plan.put(
        RecordKey::PermanentExecutionFence(work.permit.id),
        Record::Pruned,
    );
    publish(plan, work.object, value)
}

fn run_key(work: PermanentWork) -> RecordKey {
    RecordKey::Subject(Subject::Object(obj(
        Collection::PermanentRuns { node: work.node() },
        Uuid::from_u128(work.permit.id.into()),
    )))
}

/// What `node` may forget, read from one committed state. A service permit is
/// committed together with its run row, and every dispatch, launch grant and
/// report of it needs that row or its cleanup row. Neither comes back for the
/// same permit once it is gone, and a number is never issued twice.
pub(super) fn settled_permits(reader: &impl Reader, node: NodeActor) -> Decision<View> {
    let through = execution_revision(reader, RecordKey::PermanentPermitSequence)?;
    let rows = reader.objects(
        Collection::PermanentRuns { node },
        None,
        crate::MAX_OPEN_PERMITS + 1,
    )?;
    if rows.len() > crate::MAX_OPEN_PERMITS {
        return Err(ErrorCode::Unavailable.into());
    }
    let open = rows
        .into_iter()
        .map(|(_, record)| match record {
            Record::PermanentWork(work) => Ok(work),
            Record::PermanentCleanupRun { run, .. } => Ok(run.work),
            _ => Err(StoreError::Corrupt),
        })
        .collect::<StorageResult<_>>()?;
    Ok(View::SettledPermits { through, open })
}

pub(super) fn prune_node_cleanup(
    plan: &mut Plan,
    reader: &impl Reader,
    node: NodeActor,
) -> StorageResult<()> {
    // Tracked runs still belong to their resource and may owe stop proof.
    for (index, record) in reader.objects(Collection::PermanentRuns { node }, None, usize::MAX)? {
        match record {
            Record::PermanentCleanupRun { run, .. } => {
                plan.put(RecordKey::Subject(Subject::Object(index)), Record::Pruned);
                plan.stage(container::stage_health(run.work.permit.id, None));
            }
            Record::PermanentWork(_) => {}
            _ => return Err(StoreError::Corrupt),
        }
    }
    Ok(())
}

fn obsolete_node(reader: &impl Reader, node: NodeActor) -> Decision<bool> {
    match mutation::cluster_view::node_at(reader, node) {
        Ok(node) => Ok(node.cluster.state == NodeState::Removed),
        Err(Failure::Rejected(ErrorCode::NotFound | ErrorCode::StaleIncarnation)) => Ok(true),
        Err(error) => Err(error),
    }
}

pub(super) fn is_service(object: Object) -> bool {
    matches!(
        object.collection,
        Collection::Permanent {
            resource_kind: PermanentKind::Service,
            ..
        }
    )
}

/// Whether a service replica without a permit holds room on a node that was
/// removed for good. Its container was cleaned up, or never offered, so
/// nothing runs there. Such a node takes no offer, and gives no room back.
pub(super) fn stranded(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    reservation: Option<PermanentReservation>,
) -> Decision<bool> {
    let Some(held) = reservation.filter(|_| is_service(object)) else {
        return Ok(false);
    };
    Ok(report_permit(reader, object, replica)?.is_none() && obsolete_node(reader, held.node)?)
}

/// The permit of a service replica, or of a VM that a host's executor runs,
/// when its node can never report it again. This is no stop proof either: it
/// runs on until its lease ends.
pub(super) fn lost_permit(
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> Decision<Option<crate::LostPermit>> {
    let Some(permit) = report_permit(reader, object, replica)? else {
        return Ok(None);
    };
    // A VM that moves between hosts is settled on its own path.
    if !container::placement::for_executor(reader, object, &row(reader, object)?)? {
        return Ok(None);
    }
    let work = PermanentWork {
        object,
        replica,
        permit,
    };
    if !obsolete_node(reader, permit.node)? {
        return Ok(None);
    }
    Ok(Some(crate::LostPermit {
        permit,
        execution: crate::cluster_records::live_container_execution(
            &OwnerView::reader(reader),
            work,
        )?,
        attached: storage::has_grants(reader, permit)?,
    }))
}

// Loss of host authority is enough to discard tracking, but is not stop proof.
fn obsolete_run(reader: &impl Reader, run: PermanentRun) -> Decision<bool> {
    Ok(execution_fenced(reader, run.work.object, run.work.permit)?
        || obsolete_node(reader, run.work.node())?)
}

fn prune_runs(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    resource: &PermanentResource,
    runs: &mut BTreeMap<Version, PermanentRun>,
    selected: impl Fn(PermanentRun) -> bool,
) -> Decision<bool> {
    let mut obsolete = Vec::new();
    for (&id, &run) in runs.iter() {
        if !selected(run) {
            continue;
        }
        let record = if obsolete_node(reader, run.work.node())? {
            plan.stage(container::stage_health(run.work.permit.id, None));
            Record::Pruned
        } else if execution_fenced(reader, run.work.object, run.work.permit)? {
            // Fencing releases the slot. The same incarnation can still clean
            // up its engine objects even after the desired resource is gone.
            let mut run = run;
            if !run.retiring {
                run.retiring = true;
                run.resolution = None;
            }
            Record::PermanentCleanupRun {
                run,
                revision: resource.version.checked_add(1).ok_or(StoreError::Corrupt)?,
                reported: has_run_report(resource, run.work),
            }
        } else {
            continue;
        };
        obsolete.push(id);
        plan.put(run_key(run.work), record);
    }
    for id in &obsolete {
        runs.remove(id);
    }
    if !obsolete.is_empty() {
        write_runs(plan, object, runs);
    }
    Ok(!obsolete.is_empty())
}

fn cleanup_run(reader: &impl Reader, work: PermanentWork) -> Decision<Option<View>> {
    match reader.get(&run_key(work))? {
        Some(Record::PermanentCleanupRun {
            run,
            revision,
            reported,
        }) => {
            if run.work != work || obsolete_node(reader, work.node())? {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            Ok(Some(View::PermanentCleanupRun {
                run,
                revision,
                reported,
            }))
        }
        Some(Record::PermanentWork(_)) | None => Ok(None),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn cleanup_run_view(
    reader: &impl Reader,
    identity: Identity,
    work: PermanentWork,
) -> Decision<View> {
    if !matches!(identity, Identity::Node(node) if node == work.node()) {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    cleanup_run(reader, work)?.ok_or(ErrorCode::NotFound.into())
}

/// Stage only on an accepted terminal transition. A raw driver stop,
/// exit or uncertain absence does not prove that the permit is finished.
fn retire_vm_admission(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<()> {
    if let Some(retirement) =
        crate::cluster_records::vm_admission_retirement(&plan.view(reader), work)?
    {
        plan.stage(retirement);
    }
    Ok(())
}

fn validate_report(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    actor: NodeActor,
    permit: ReportPermit,
    report: &ReplicaReport,
    allow_duplicate_stop: bool,
) -> Decision<()> {
    let stopped = report.state == ReplicaState::Stopped;
    let slot = slot_resource(reader, object, value, report.replica)?;
    let moved = container::moves::slot(reader, object, value, report.replica)?;
    if report.generation != permit.generation
        || (!moved.standin && report.replica >= replica_span(reader, object, value)?)
        || (!stopped
            && (moved.withdrawn || (!moved.standin && report.replica >= slot.spec.replica_count())))
        || !(1..=MAX_API_INTEGER).contains(&report.sequence)
        || (!stopped
            && (value.state == PermanentState::Deleting || report.generation != slot.generation))
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    if !stopped {
        active_host(reader, actor)?;
    }
    if !stopped
        && (execution_revision(reader, RecordKey::PermanentFence(actor))? >= permit.id
            // A service leaves a draining host copy by copy instead.
            || (value.spec.kind() != PermanentKind::Service
                && execution_revision(reader, RecordKey::PermanentDrain(actor))? >= permit.id)
            || runs(reader, object)?
                .get(&permit.id)
                .is_some_and(|run| run.retiring)
            || reader
                .get(&RecordKey::PermanentExecutionFence(permit.id))?
                .is_some())
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    if stopped != report.stop_evidence.is_some() || report.restarts > report.exits {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if let Some(revision) = permit.reservation_revision.filter(|_| !stopped) {
        let id = permanent_assignment(object, report.replica);
        if execution_revision(reader, RecordKey::AssignmentRevision(id))? != revision
            || reader.get(&RecordKey::AssignmentNode(id))?
                != Some(Record::AssignmentNode(actor.node_id))
        {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
    }
    if allow_duplicate_stop && stopped && has_reported_stop(value, report) {
        return Ok(());
    }
    if value.observed.iter().any(|before| {
        before.replica == report.replica
            && before.permit_id == report.permit_id
            && (report.sequence <= before.sequence
                || report.exits < before.exits
                || report.restarts < before.restarts
                || (before.state == ReplicaState::Stopped && !stopped))
    }) {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    Ok(())
}

fn has_reported_stop(value: &PermanentResource, report: &ReplicaReport) -> bool {
    value.observed.iter().any(|before| {
        before.replica == report.replica
            && before.permit_id == report.permit_id
            && before.state == ReplicaState::Stopped
    })
}

fn project_report(value: &mut PermanentResource, report: ReplicaReport) {
    match value
        .observed
        .binary_search_by_key(&report.replica, |item| item.replica)
    {
        Ok(index) => value.observed[index] = report,
        Err(index) => value.observed.insert(index, report),
    }
}

pub(super) fn restart_blocked(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    generation: Version,
) -> StorageResult<bool> {
    match restart_state(reader, object, replica, generation)? {
        None => Ok(false),
        Some(restart) => match restart.retry_at {
            Some(at) => Ok(maintenance::clock(reader)?.at < at),
            None => Ok(true),
        },
    }
}

fn restart_state(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    generation: Version,
) -> StorageResult<Option<PermanentRestart>> {
    match reader.get(&RecordKey::PermanentRestart(object, replica))? {
        None => Ok(None),
        Some(Record::PermanentRestart(restart)) => {
            Ok((restart.generation == generation).then_some(restart))
        }
        _ => Err(StoreError::Corrupt),
    }
}

/// Let what the restart policy decided at generation `from` hold at `to`.
pub(super) fn carry_restart(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
    from: Version,
    to: Version,
) -> StorageResult<()> {
    if let Some(restart) = restart_state(reader, object, replica, from)? {
        let restart = PermanentRestart {
            generation: to,
            ..restart
        };
        put_restart(plan, object, replica, Some(restart));
    }
    Ok(())
}

/// Whether the restart policy declined another execution of this slot at
/// this generation. Unlike a timed back-off, nothing at this generation
/// reuses the slot's reservation.
pub(super) fn restart_suppressed(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    generation: Version,
) -> StorageResult<bool> {
    match reader.get(&RecordKey::PermanentRestart(object, replica))? {
        None => Ok(false),
        Some(Record::PermanentRestart(restart)) => {
            Ok(restart.generation == generation && restart.retry_at.is_none())
        }
        _ => Err(StoreError::Corrupt),
    }
}

/// The restart back-off after `attempts` counted exits: it doubles per exit
/// from one tick and is capped at 64 ticks.
pub(super) fn restart_delay(attempts: u32) -> u64 {
    1_u64 << attempts.min(6)
}

/// Whether a committed exit asks for an in-place restart whose back-off has
/// passed at `now`.
pub(super) fn in_place_restart_due(exit: PermanentExit, now: Timestamp) -> bool {
    exit.restart && now.saturating_sub(exit.observed_at) >= restart_delay(exit.count)
}

fn record_exit_restart(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
    exit: PermanentExit,
    service: bool,
    observation: ExitObservation,
) -> StorageResult<()> {
    let mut attempts = restart_state(reader, work.object, work.replica, work.generation())?
        .map_or(0, |restart| restart.attempts)
        .saturating_add(exit.count);
    if service {
        attempts = super::container::restart::service_attempts(plan, reader, work)?;
    }
    let delay = restart_delay(attempts);
    let retry_at = if !exit.restart {
        None
    } else if observation == ExitObservation::Member {
        Some(exit.observed_at.saturating_add(delay))
    } else {
        // A remote exit can arrive with up to two clock ticks outstanding.
        issuer_deadline(exit.observed_at, delay)
    };
    put_restart(
        plan,
        work.object,
        work.replica,
        Some(PermanentRestart {
            generation: work.generation(),
            attempts,
            retry_at,
        }),
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitObservation {
    Member,
    RemoteReplica,
    PromoteCommitted,
}

fn accept_observation(
    plan: &mut Plan,
    reader: &impl Reader,
    value: Option<&mut PermanentResource>,
    run: &mut PermanentRun,
    sample: PermanentObservation,
    exit_observation: ExitObservation,
) -> Decision<(bool, bool)> {
    use PermanentObservationState::*;
    let work = run.work;
    let current =
        value.is_some() && report_permit(reader, work.object, work.replica)? == Some(work.permit);
    let previous = value.as_ref().and_then(|value| {
        value
            .observed
            .iter()
            .find(|report| report.permit_id == work.permit.id)
    });
    if !(1..=MAX_API_INTEGER).contains(&sample.sequence)
        || run.sample.is_some_and(|last| {
            sample.sequence < last.sequence
                || (sample.sequence == last.sequence
                    && exit_observation != ExitObservation::PromoteCommitted)
        })
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    let sample = if matches!(sample.state, Indeterminate { .. }) {
        let exits = run
            .sample
            .map_or(0, |last| last.exits)
            .max(previous.map_or(0, |last| last.exits));
        let restarts = run
            .sample
            .map_or(0, |last| last.restarts)
            .max(previous.map_or(0, |last| last.restarts));
        PermanentObservation {
            exits,
            restarts,
            ..sample
        }
    } else {
        sample
    };
    if sample.restarts > sample.exits
        || run
            .sample
            .is_some_and(|last| sample.exits < last.exits || sample.restarts < last.restarts)
        || previous.is_some_and(|last| sample.exits < last.exits || sample.restarts < last.restarts)
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    let resolution = match sample.state {
        Running { .. } => Some(PermanentResolution::Running),
        Stopped
        | Exited {
            container: None, ..
        } => Some(PermanentResolution::Stopped),
        Absent => Some(PermanentResolution::Absent),
        Exited {
            container: Some(_), ..
        }
        | Indeterminate { .. } => None,
    };
    let repeated = run.sample.is_some_and(|last| {
        last.state == sample.state
            && (!matches!(sample.state, Absent | Stopped)
                || last.uncertain_if_live == sample.uncertain_if_live)
            && match sample.state {
                Indeterminate { reason }
                | Exited {
                    pending_hold: Some(reason),
                    ..
                } => run.hold == Some(reason) && run.resolution.is_none(),
                _ => resolution.is_none_or(|resolution| {
                    run.hold.is_none() && run.resolution == Some(resolution)
                }),
            }
    });
    let slot = match value.as_deref() {
        Some(value) => Some(slot_resource(reader, work.object, value, work.replica)?.into_owned()),
        None => None,
    };
    let Some((ready, endpoint_changed)) =
        container::readiness::observe(plan, reader, slot.as_ref(), work, sample, repeated)?
    else {
        return Ok((false, false));
    };
    if let Indeterminate { reason } = sample.state {
        run.sample = Some(sample);
        run.hold = Some(reason);
        run.resolution = None;
        return Ok((false, false));
    }

    let live = current && !run.retiring;
    if live {
        if let Exited {
            container, failed, ..
        } = sample.state
        {
            let slot = slot.as_ref().ok_or(StoreError::Corrupt)?;
            let restart = match (&slot.spec.workload, container) {
                // The executor reports a whole VM as its first member.
                (PermanentConfig::Vm(_), Some(0))
                    if exit_observation == ExitObservation::RemoteReplica =>
                {
                    true
                }
                (PermanentConfig::Vm(_), container) => {
                    canaveral_domain_compute::vm_exit_restarts(container)?
                }
                (PermanentConfig::Service(service), Some(index)) => service.exit_restarts(
                    index,
                    failed,
                    exit_observation == ExitObservation::RemoteReplica,
                )?,
                _ => return Err(ErrorCode::InvalidRequest.into()),
            };
            if sample.exits == 0 {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            if run.exit.is_none_or(|exit| exit.count != sample.exits) {
                run.exit = Some(PermanentExit {
                    count: sample.exits,
                    observed_at: maintenance::clock(reader)?.at,
                    restart,
                });
            }
        }
        // Once the engine runs again, its previous exit no longer justifies
        // treating later absence as completion of that exit.
        if matches!(sample.state, Running { .. }) {
            run.exit = None;
        }
    }
    let service = value
        .as_ref()
        .is_some_and(|value| value.spec.kind() == PermanentKind::Service);
    let retire_after_exit = live
        && run.exit.is_some_and(|exit| {
            exit.count == sample.exits
                && (sample.state == Absent
                    || ((service || exit_observation == ExitObservation::RemoteReplica)
                        && exit.restart
                        && run.hold.is_none()
                        && matches!(
                            sample.state,
                            Exited {
                                pending_hold: None,
                                ..
                            }
                        )))
        });
    if retire_after_exit {
        let exit = run.exit.ok_or(StoreError::Corrupt)?;
        record_exit_restart(plan, reader, work, exit, service, exit_observation)?;
        run.retiring = true;
    }

    let state = match sample.state {
        Absent if current && run.retiring => Some(ReplicaState::Stopped),
        Running { .. } if live => Some(if ready {
            ReplicaState::Ready
        } else {
            ReplicaState::NotReady
        }),
        Exited { .. } if live => Some(ReplicaState::NotReady),
        Absent | Stopped if live && sample.uncertain_if_live => Some(ReplicaState::Uncertain),
        _ => None,
    };
    if state == Some(ReplicaState::Stopped)
        && run.first_dispatch.is_none()
        && crate::cluster_records::live_vm_admission(&plan.view(reader), work)?.is_some()
    {
        return Err(ErrorCode::PermanentBusy.into());
    }
    let changed = state.is_some_and(|state| {
        previous.is_none_or(|last| {
            last.state != state
                || last.exits != sample.exits
                || last.restarts != sample.restarts
                || (state == ReplicaState::Stopped
                    && last.stop_evidence != Some(StopEvidence::AbsenceConfirmed))
        })
    });
    if let Some(state) = state {
        let report = ReplicaReport {
            permit_id: work.permit.id,
            replica: work.replica,
            generation: work.generation(),
            sequence: previous.map_or(1, |last| last.sequence.saturating_add(1)),
            exits: sample.exits,
            restarts: sample.restarts,
            state,
            stop_evidence: (state == ReplicaState::Stopped)
                .then_some(StopEvidence::AbsenceConfirmed),
        };
        let value = value.ok_or(StoreError::Corrupt)?;
        validate_report(
            reader,
            work.object,
            value,
            work.node(),
            work.permit,
            &report,
            false,
        )?;
        if changed {
            project_report(value, report);
        }
    }
    if state == Some(ReplicaState::Stopped) {
        retire_vm_admission(plan, reader, work)?;
        storage::mark_stopped(plan, reader, work)?;
    }
    // A definite observation clears a matching hold only after all report
    // checks pass. Both updates are published by the same transaction plan.
    if let Exited {
        pending_hold: Some(reason),
        ..
    } = sample.state
    {
        run.hold = Some(reason);
        run.resolution = None;
    } else {
        if resolution.is_some() {
            run.hold = None;
        }
        run.resolution = resolution;
    }
    run.sample = Some(sample);
    Ok((changed, live && endpoint_changed))
}

fn has_run_report(resource: &PermanentResource, work: PermanentWork) -> bool {
    resource
        .observed
        .iter()
        .any(|report| report.permit_id == work.permit.id)
}

/// A remote host proved stop, destroy and detach of this exact execution
/// or supplied a committed exit receipt that already proves the same cleanup.
/// One plan retires the run and records its absence.
pub(super) fn retire_absent_remote_run(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
    sequence: Version,
    promote_committed_exit: bool,
) -> Decision<bool> {
    change_run(
        plan,
        reader,
        value,
        work,
        RunChange::RetireAbsent {
            sequence,
            promote_committed_exit,
        },
    )
}

enum RunChange {
    Update(PermanentRunUpdate),
    RemoteExit(PermanentObservation),
    CleanRemote {
        unstarted: bool,
        waiting_for_detach: bool,
    },
    RetireAbsent {
        sequence: Version,
        promote_committed_exit: bool,
    },
}

fn update_run(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
    update: PermanentRunUpdate,
) -> Decision<bool> {
    change_run(plan, reader, value, work, RunChange::Update(update))
}

fn change_run(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
    change: RunChange,
) -> Decision<bool> {
    let mut runs = runs(reader, work.object)?;
    let before = runs.get(&work.permit.id).copied();
    if let Some(run) = before {
        if run.work != work {
            return Err(ErrorCode::PermanentReportAuthority.into());
        }
    } else if !matches!(
        change,
        RunChange::Update(
            PermanentRunUpdate::Track { .. } | PermanentRunUpdate::AbandonVmStart { .. }
        )
    ) || report_permit(reader, work.object, work.replica)? != Some(work.permit)
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let run = before.unwrap_or(PermanentRun {
        work,
        retiring: false,
        first_dispatch: None,
        hold: None,
        resolution: None,
        sample: None,
        exit: None,
    });
    let reported = has_run_report(value, work);
    let (after, report_changed, freshness_changed) =
        apply_run_update(plan, reader, Some(value), run, change, reported)?;
    if after == before {
        return Ok(before.is_none() && report_changed);
    }
    if let Some(run) = after {
        if before.is_none() {
            if runs.len() >= MAX_TRACKED_RUNS {
                return Err(ErrorCode::PermanentBusy.into());
            }
            plan.put(run_key(work), Record::PermanentWork(work));
        }
        runs.insert(work.permit.id, run);
    } else {
        plan.put(run_key(work), Record::Pruned);
        runs.remove(&work.permit.id);
    }
    let relabelled = value.conditions.iter().any(|condition| {
        condition.reason == PermanentHold::Start.reason()
            && !runs
                .values()
                .filter_map(hold_condition)
                .any(|hold| &hold == condition)
    });
    let condition_changed = relabelled
        || before.and_then(|run| run.hold) != after.and_then(|run| run.hold)
        || before.is_some_and(missing_exit_evidence) != after.is_some_and(missing_exit_evidence);
    if condition_changed {
        project_run_conditions(value, &runs);
    }
    write_runs(plan, work.object, &runs);
    let endpoint_changed = value.spec.kind() == PermanentKind::Service
        && (freshness_changed
            || before.as_ref().is_some_and(container::readiness::running)
                != after.as_ref().is_some_and(container::readiness::running));
    Ok(condition_changed || report_changed || endpoint_changed)
}

fn apply_run_update(
    plan: &mut Plan,
    reader: &impl Reader,
    value: Option<&mut PermanentResource>,
    mut run: PermanentRun,
    change: RunChange,
    reported: bool,
) -> Decision<(Option<PermanentRun>, bool, bool)> {
    let work = run.work;
    let unobserved = run.first_dispatch.is_none() && run.sample.is_none() && !reported;
    let mut report_changed = false;
    let mut freshness_changed = false;
    let exit_observation = match change {
        RunChange::RemoteExit(_) => ExitObservation::RemoteReplica,
        RunChange::RetireAbsent {
            promote_committed_exit: true,
            ..
        } => ExitObservation::PromoteCommitted,
        _ => ExitObservation::Member,
    };
    let update = match change {
        RunChange::Update(PermanentRunUpdate::AbandonVmStart {
            execution,
            start_challenge,
        }) => {
            let Some(value) = value.as_ref() else {
                return Err(ErrorCode::PermanentReportAuthority.into());
            };
            if value.spec.kind() != PermanentKind::Vm
                || work.permit.reservation_revision.is_none()
                || report_permit(reader, work.object, work.replica)? != Some(work.permit)
                || execution.node != work.node()
                || execution.workload_id != permanent_assignment(work.object, work.replica)
                || execution.generation != work.generation()
                || execution.epoch != crate::persistence::installation_epoch(reader)?
                || execution.execution_generation.is_nil()
                || execution.boot_origin.is_nil()
                || execution.supervisor_origin == 0
                || !matches!(
                    reader.get(&RecordKey::Subject(Subject::Installation))?,
                    Some(Record::Resource(Resource::Installation(installation)))
                        if installation.id == execution.installation_id
                )
                || crate::cluster_records::live_vm_admission(&plan.view(reader), work)?
                    .is_some_and(|entry| entry.admission().execution != execution)
            {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            // The first grant can be lost before dispatch. A different
            // challenge requires the supervisor to have run and armed the VM.
            if !unobserved
                || run.hold.is_some()
                || crate::cluster_records::ledger(
                    &plan.view(reader),
                    execution.execution_generation,
                )?
                .is_some_and(|entry| {
                    entry.admission().execution == execution
                        && entry.admission().permit_id == work.permit.id
                        && start_challenge
                            .is_some_and(|challenge| entry.renewed_after_start(challenge))
                })
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            // A committed stop also makes a delayed first admission for this
            // permit ineligible if the original request never reached apply.
            retire_vm_admission(plan, reader, work)?;
            run.retiring = true;
            PermanentRunUpdate::Cleaned
        }
        RunChange::Update(update) => update,
        RunChange::RemoteExit(sample) => {
            // A remote exit receipt follows confirmed host cleanup. A
            // generic engine exit sample need not prove whole-replica stop.
            if run.hold == Some(PermanentHold::Start) {
                run.hold = None;
            }
            PermanentRunUpdate::Observe(sample)
        }
        RunChange::CleanRemote { unstarted, .. } => {
            if unstarted {
                if !unobserved || run.hold.is_some() {
                    return Err(ErrorCode::PermanentBusy.into());
                }
                run.retiring = true;
            }
            PermanentRunUpdate::Cleaned
        }
        RunChange::RetireAbsent { sequence, .. } => {
            let value = value.as_ref().ok_or(StoreError::Corrupt)?;
            if exit_observation == ExitObservation::PromoteCommitted {
                if !run.sample.is_some_and(|sample| {
                    sample.sequence == sequence
                        && matches!(
                            sample.state,
                            PermanentObservationState::Exited {
                                container: Some(_),
                                pending_hold: None,
                                ..
                            }
                        )
                }) {
                    return Err(ErrorCode::PermanentReportStale.into());
                }
                if !run.retiring
                    && value.state == PermanentState::Desired
                    && slot_resource(reader, work.object, value, work.replica)?.generation
                        == work.generation()
                {
                    let exit = run.exit.ok_or(StoreError::Corrupt)?;
                    record_exit_restart(plan, reader, work, exit, true, exit_observation)?;
                }
            }
            let reported = value
                .observed
                .iter()
                .find(|report| report.permit_id == work.permit.id);
            run.retiring = true;
            run.resolution = None;
            PermanentRunUpdate::Observe(PermanentObservation {
                sequence,
                exits: run
                    .sample
                    .map_or(0, |last| last.exits)
                    .max(reported.map_or(0, |last| last.exits)),
                restarts: run
                    .sample
                    .map_or(0, |last| last.restarts)
                    .max(reported.map_or(0, |last| last.restarts)),
                state: PermanentObservationState::Absent,
                uncertain_if_live: false,
            })
        }
    };
    let after = match update {
        PermanentRunUpdate::AbandonVmStart { .. } => unreachable!("checked above"),
        PermanentRunUpdate::Track { retiring } => {
            if retiring && !run.retiring {
                run.retiring = true;
                run.resolution = None;
            }
            Some(run)
        }
        PermanentRunUpdate::MarkDispatched {
            operation_id,
            unstarted,
        } => {
            if run.hold.is_some() || operation_id.is_nil() {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            if unstarted && (value.is_none() || !unobserved) {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            // One read of the typed execution facts serves both checks; the
            // standing, budget and volume facts cannot change within this
            // transaction.
            let view = if unstarted || !run.retiring {
                Some(execution(
                    reader,
                    Identity::Node(work.node()),
                    work.object,
                    work.replica,
                )?)
            } else {
                None
            };
            if unstarted && !view.as_ref().is_some_and(|view| view.runnable) {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            // Every Create and Start of a live run is committed here before the
            // driver call, so each one needs a runnable current permit.
            if let Some(view) = view.filter(|_| !run.retiring) {
                if view.permit != Some(work.permit)
                    || !view.runnable
                    || view.volumes.access != VolumeAccess::Ready
                {
                    return Err(ErrorCode::PermanentReportStale.into());
                }
            }
            run.first_dispatch.get_or_insert(operation_id);
            Some(run)
        }
        PermanentRunUpdate::Hold(reason) => {
            run.hold = Some(reason);
            run.resolution = None;
            Some(run)
        }
        PermanentRunUpdate::Observe(sample) => {
            (report_changed, freshness_changed) =
                accept_observation(plan, reader, value, &mut run, sample, exit_observation)?;
            Some(run)
        }
        PermanentRunUpdate::Resolve(resolution) => {
            if resolution != PermanentResolution::Operator {
                return Err(ErrorCode::InvalidRequest.into());
            }
            run.hold = None;
            run.resolution = Some(resolution);
            Some(run)
        }
        PermanentRunUpdate::Cleaned => {
            if !run.retiring
                || run.hold.is_some()
                || (!unobserved && run.resolution != Some(PermanentResolution::Absent))
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            // An admission may already have returned a signed start to a
            // protected VM owner. An empty local run log alone cannot
            // establish absence in that case.
            if unobserved
                && crate::cluster_records::live_vm_admission(&plan.view(reader), work)?.is_some()
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if matches!(
                change,
                RunChange::CleanRemote {
                    waiting_for_detach: true,
                    ..
                }
            ) {
                // Detach needs committed stop evidence. Keep this permit and
                // its retired run until the host confirms every release.
                storage::mark_stopped(plan, reader, work)?;
                return Ok((Some(run), false, false));
            }
            if value.is_some()
                && unobserved
                && report_permit(reader, work.object, work.replica)? == Some(work.permit)
            {
                let value = value.ok_or(StoreError::Corrupt)?;
                let report = ReplicaReport {
                    permit_id: work.permit.id,
                    replica: work.replica,
                    generation: work.generation(),
                    sequence: 1,
                    exits: 0,
                    restarts: 0,
                    state: ReplicaState::Stopped,
                    stop_evidence: Some(StopEvidence::AbsenceConfirmed),
                };
                validate_report(
                    reader,
                    work.object,
                    value,
                    work.node(),
                    work.permit,
                    &report,
                    false,
                )?;
                project_report(value, report);
                report_changed = true;
            }
            retire_vm_admission(plan, reader, work)?;
            storage::mark_stopped(plan, reader, work)?;
            plan.stage(container::stage_health(work.permit.id, None));
            None
        }
    };
    Ok((after, report_changed, freshness_changed))
}

fn project_run_conditions(value: &mut PermanentResource, runs: &BTreeMap<Version, PermanentRun>) {
    value
        .conditions
        .retain(|condition| !is_run_condition(condition));
    value
        .conditions
        .extend(runs.values().filter_map(hold_condition));
    value.conditions.extend(
        runs.values()
            .filter(|run| missing_exit_evidence(**run))
            .map(|run| PermanentCondition {
                kind: PermanentConditionType::HostUncertain,
                reason: "exit_evidence_missing".into(),
                message: Some(format!(
                    "Replica {}, permit {} is absent without matching exit evidence",
                    run.work.replica, run.work.permit.id
                )),
                choices: vec!["observe_again".into(), "delete_workload".into()],
                since: None,
            }),
    );
}

fn write_runs(plan: &mut Plan, object: Object, runs: &BTreeMap<Version, PermanentRun>) {
    put_runs(
        plan,
        object,
        (!runs.is_empty()).then(|| runs.values().copied().collect()),
    );
}

/// Writes an object's tracked runs; `None` prunes them. A virtual machine's
/// go through Compute's port and a service's through Container's.
fn put_runs(plan: &mut Plan, object: Object, runs: Option<Vec<PermanentRun>>) {
    if let Some(vm) = compute::VmView::of(object) {
        plan.stage(vm.runs(runs));
    } else if let Some(service) = container::ServiceView::of(object) {
        plan.stage(service.runs(runs));
    } else {
        plan.put(
            RecordKey::PermanentRuns(object),
            runs.map_or(Record::Pruned, Record::PermanentRuns),
        );
    }
}

/// Writes an object's retiring replica span; `None` prunes it. A virtual
/// machine's goes through Compute's port and a service's through
/// Container's.
fn put_replica_span(plan: &mut Plan, object: Object, span: Option<u16>) {
    if let Some(vm) = compute::VmView::of(object) {
        plan.stage(vm.replica_span(span));
    } else if let Some(service) = container::ServiceView::of(object) {
        plan.stage(service.stage_replica_span(span));
    } else {
        plan.put(
            RecordKey::ServiceReplicaSpan(object),
            span.map_or(Record::Pruned, Record::ServiceReplicaSpan),
        );
    }
}

/// Prunes one replica slot's restart streak, which only a service has.
fn put_restart_streak(plan: &mut Plan, object: Object, replica: u16) {
    if let Some(service) = container::ServiceView::of(object) {
        plan.stage(service.stage_restart_streak(replica, None));
    }
}

/// Writes one replica's restart state; `None` prunes it. A virtual
/// machine's goes through Compute's port and a service's through
/// Container's.
fn put_restart(plan: &mut Plan, object: Object, replica: u16, restart: Option<PermanentRestart>) {
    if let Some(vm) = compute::VmView::of(object) {
        plan.stage(vm.restart(replica, restart));
    } else if let Some(service) = container::ServiceView::of(object) {
        plan.stage(service.stage_restart(replica, restart));
    } else {
        plan.put(
            RecordKey::PermanentRestart(object, replica),
            restart.map_or(Record::Pruned, Record::PermanentRestart),
        );
    }
}

/// Writes an object's protection class; `None` prunes it. A virtual
/// machine's goes through Compute's port and a service's through
/// Container's.
fn put_protection(plan: &mut Plan, object: Object, protection: Option<PermanentProtection>) {
    if let Some(vm) = compute::VmView::of(object) {
        plan.stage(vm.protection(protection));
    } else if let Some(service) = container::ServiceView::of(object) {
        plan.stage(service.protection(protection));
    } else {
        plan.put(
            RecordKey::PermanentProtection(object),
            protection.map_or(Record::Pruned, Record::PermanentProtection),
        );
    }
}

pub(super) fn observe_remote_exit(
    plan: &mut Plan,
    reader: &impl Reader,
    mut value: PermanentResource,
    work: PermanentWork,
    sequence: Version,
    container: u16,
    exit_status: u32,
) -> Decision<()> {
    let sample = PermanentObservation {
        sequence,
        exits: 1,
        restarts: 0,
        uncertain_if_live: true,
        state: PermanentObservationState::Exited {
            container: Some(container),
            failed: exit_status != 0,
            pending_hold: None,
        },
    };
    if change_run(
        plan,
        reader,
        &mut value,
        work,
        RunChange::RemoteExit(sample),
    )? {
        publish(plan, work.object, value)?;
    }
    Ok(())
}

fn missing_exit_evidence(run: PermanentRun) -> bool {
    !run.retiring
        && run.sample.is_some_and(|sample| {
            sample.state == PermanentObservationState::Absent
                && sample.uncertain_if_live
                && run.exit.is_none_or(|exit| exit.count != sample.exits)
        })
}

/// The object a stored permanent resource is addressed by.
pub(super) fn resource_object(value: &PermanentResource) -> Object {
    obj(
        Collection::Permanent {
            project: value.project,
            resource_kind: value.spec.kind(),
        },
        value.id,
    )
}

/// The facts Storage needs about one permanent execution to grant or keep
/// its volume attachments: the consumer, the volumes it names, its current
/// permit and whether that permit may run. Storage reads these instead of
/// the whole [`PermanentExecution`] view.
pub(super) struct ExecutionAuthority {
    pub(super) consumer: Object,
    pub(super) resource_project: ProjectScope,
    pub(super) volume_ids: BTreeSet<Uuid>,
    pub(super) permit: Option<ReportPermit>,
    pub(super) runnable: bool,
}

/// What an authorised caller may learn about one replica's execution.
struct Authorised {
    actor: NodeActor,
    control: bool,
    visible_runs: Vec<PermanentRun>,
    resource: PermanentResource,
    protection: PermanentProtection,
    permit: Option<ReportPermit>,
    runnable: bool,
    moved: container::moves::SlotMove,
}

fn authorise(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    replica: u16,
) -> Decision<Authorised> {
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let caller = mutation::cluster_view::node_at(reader, actor)?;
    let permit = report_permit(reader, object, replica)?;
    let mut visible_runs = Vec::new();
    for run in runs(reader, object)?.into_values() {
        // A reachable owner may still clean up its current permit. Obsolete
        // predecessors need no host acknowledgement to unblock a replacement.
        if run.work.replica != replica
            || Some(run.work.permit) == permit
            || !obsolete_run(reader, run)?
        {
            visible_runs.push(run);
        }
    }
    let control = caller.cluster.roles.control && caller.cluster.state == NodeState::Active;
    if !(control
        || permit.is_some_and(|grant| grant.node == actor)
        || visible_runs.iter().any(|run| run.work.node() == actor))
    {
        return Err(ErrorCode::PermanentReportAuthority.into());
    }
    let value = row(reader, object)?;
    let resource = slot_resource(reader, object, &value, replica)?.into_owned();
    let protection = protection(reader, object)?;
    let moved = container::moves::slot(reader, object, &value, replica)?;
    let runnable = match permit {
        Some(grant)
            if grant.node == actor
                && !moved.withdrawn
                && grant.protection == protection
                && (protection == PermanentProtection::Local
                    || (resource.spec.cluster_vm() && cluster_vm_host(&caller)))
                && !visible_runs.iter().any(|run| {
                    run.work.replica == replica && (run.work.permit.id != grant.id || run.retiring)
                })
                && !resource.observed.iter().any(|report| {
                    report.permit_id == grant.id && report.state == ReplicaState::Stopped
                }) =>
        {
            // Cluster decides whether this node still stands to run the
            // grant; Compute and Container decide the rest.
            let standing =
                crate::cluster_records::execution_standing(reader, &caller, actor, grant.id)?;
            let request = resource.spec.placement_for(resource.project, &caller);
            match request {
                Some(request)
                    if standing.admits(grant, resource.spec.kind())
                        && grant.generation == resource.generation
                        && resource.state == PermanentState::Desired
                        && (moved.standin || replica < resource.spec.replica_count())
                        && standing.host_roles.contains(&request.role) =>
                {
                    match reservation_for_permit(reader, object, &resource, replica, &caller) {
                        Ok(revision) => revision == grant.reservation_revision,
                        Err(Failure::Rejected(_)) => false,
                        Err(error) => return Err(error),
                    }
                }
                _ => false,
            }
        }
        _ => false,
    };
    Ok(Authorised {
        actor,
        control,
        visible_runs,
        resource,
        protection,
        permit,
        runnable,
        moved,
    })
}

pub(super) fn execution_authority(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    replica: u16,
) -> Decision<ExecutionAuthority> {
    let authorised = authorise(reader, identity, object, replica)?;
    Ok(ExecutionAuthority {
        consumer: resource_object(&authorised.resource),
        resource_project: authorised.resource.project,
        volume_ids: authorised.resource.spec.volume_ids(),
        permit: authorised.permit,
        runnable: authorised.runnable,
    })
}

pub(super) fn execution(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    replica: u16,
) -> Decision<PermanentExecution> {
    let Authorised {
        actor,
        control,
        visible_runs,
        resource,
        protection,
        permit,
        runnable,
        moved,
    } = authorise(reader, identity, object, replica)?;
    let slot = crate::cluster_records::slot_reservation(reader, object, replica)?;
    // Compute owns the in-place restart of a virtual machine that a local
    // agent runs; a service, and a VM that an executor runs, restarts through
    // a fresh permit. Only a runnable permit restarts.
    let exit = permit
        .filter(|_| runnable)
        .and_then(|permit| visible_runs.iter().find(|run| run.work.permit == permit))
        .and_then(|run| run.exit)
        .filter(|exit| exit.restart && resource.spec.kind() == PermanentKind::Vm);
    let restart_due = match exit {
        Some(exit) => in_place_restart_due(exit, maintenance::clock(reader)?.at),
        None => false,
    };
    let resolves_images = container::rollout::resolves_images(reader, object, replica)?;
    Ok(PermanentExecution {
        restart_due,
        resolves_images,
        granted_volumes: match permit {
            Some(permit)
                if permit.node == actor && resource.spec.kind() != PermanentKind::Route =>
            {
                storage::execution_volumes(
                    reader,
                    PermanentWork {
                        object,
                        replica,
                        permit,
                    },
                )?
            }
            _ => Vec::new(),
        },
        volumes: storage::requirements(
            reader,
            resource_object(&resource),
            resource.project,
            &resource.spec.volume_ids(),
            replica,
            permit,
        )?,
        restart_blocked: restart_blocked(reader, object, replica, resource.generation)?,
        // A permit that is gone was cleaned up, which only happens after an
        // executor ran the work. A local agent keeps its permit for a restart.
        restart_reserved: restart_reserved(reader, object, replica, &resource)?
            || (permit.is_none()
                && restart_state(reader, object, replica, resource.generation)?
                    .is_some_and(|restart| restart.retry_at.is_some())),
        refresh_service_readiness: container::readiness::needs_refresh(
            reader,
            &resource,
            permit,
            &visible_runs,
        )?,
        retiring_replica: retiring_replica(reader, object, &resource)?,
        runtime_missing: match slot.reservation {
            // Only control offers a start, and only without a permit.
            Some(held) if control && permit.is_none() => {
                container::placement::lacks_runtime(reader, held.node.node_id, object, &resource)?
            }
            _ => false,
        },
        standin: moved.standin,
        withdrawn: moved.withdrawn,
        drained: match permit {
            Some(permit) => drained(
                reader,
                PermanentWork {
                    object,
                    replica,
                    permit,
                },
            )?,
            None => false,
        },
        resource,
        permit,
        runnable,
        stranded: stranded(reader, object, replica, slot.reservation)?,
        reservation: slot.reservation,
        reservation_revision: slot.revision,
        protection,
        runs: visible_runs
            .into_iter()
            .filter(|run| control || run.work.node() == actor)
            .collect(),
    })
}

fn is_volume_condition(condition: &PermanentCondition) -> bool {
    matches!(
        condition.kind,
        PermanentConditionType::VolumeNotReady
            | PermanentConditionType::VolumeWriterBusy
            | PermanentConditionType::VolumeDetachHeld
    )
}

pub(super) fn refresh_volumes(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    replica: u16,
) -> Decision<Plan> {
    let view = execution(reader, identity, object, replica)?;
    let mut value = row(reader, object)?;
    let access = view.volumes.access;
    let message = format!("Replica {replica}");
    let wanted = match access {
        VolumeAccess::Blocked(ErrorCode::VolumeWriterBusy) => {
            Some(PermanentConditionType::VolumeWriterBusy)
        }
        VolumeAccess::Blocked(ErrorCode::VolumeDetachHeld) => {
            Some(PermanentConditionType::VolumeDetachHeld)
        }
        VolumeAccess::Blocked(_) | VolumeAccess::RequiresAttachment => {
            Some(PermanentConditionType::VolumeNotReady)
        }
        VolumeAccess::Ready => None,
    };
    let current = value.conditions.iter().find(|condition| {
        is_volume_condition(condition) && condition.message.as_deref() == Some(&message)
    });
    let mut plan = Plan::new(Applied::Empty);
    if current.map(|condition| condition.kind) != wanted {
        value.conditions.retain(|condition| {
            !is_volume_condition(condition) || condition.message.as_deref() != Some(&message)
        });
        if let Some(kind) = wanted {
            let mut condition = kind.condition();
            condition.message = Some(message);
            value.conditions.push(condition);
        }
        publish(&mut plan, object, value)?;
    }
    Ok(plan)
}

/// The operation id control records when it dispatches a remote run. A local
/// driver records its own journal operation id instead.
pub(super) fn remote_operation(work: PermanentWork) -> Uuid {
    Uuid::from_u128(work.permit.id.into())
}

/// The condition a held run shows. A remote start hold names what control
/// knows: the host accepted the launch but never confirmed a start, or it
/// reported a start and then stopped confirming supervision. The hold, its
/// choices and its release are the same for both.
fn hold_condition(run: &PermanentRun) -> Option<PermanentCondition> {
    let hold = run.hold?;
    let remote = run.first_dispatch == Some(remote_operation(run.work));
    let reason = match hold {
        PermanentHold::Start if remote && run.sample.is_some() => PermanentHold::SUPERVISION_LOST,
        PermanentHold::Start if remote => PermanentHold::LAUNCH_UNCONFIRMED,
        hold => hold.reason(),
    };
    Some(PermanentCondition {
        kind: PermanentConditionType::HostUncertain,
        reason: reason.into(),
        message: Some(hold_message(run.work)),
        choices: vec!["observe_again".into(), "clear_hold".into()],
        since: None,
    })
}

/// How a hold names its run.
pub(super) fn hold_message(work: PermanentWork) -> String {
    format!("Replica {}, permit {}", work.replica, work.permit.id)
}

/// The runs on other hosts that are held at their start, and whether their
/// launch was never confirmed.
pub(super) fn held_remote_starts(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Vec<(PermanentWork, bool)>> {
    Ok(runs(reader, object)?
        .into_values()
        .filter(|run| {
            run.hold == Some(PermanentHold::Start)
                && run.first_dispatch == Some(remote_operation(run.work))
        })
        .map(|run| (run.work, run.sample.is_none()))
        .collect())
}

fn is_run_condition(condition: &PermanentCondition) -> bool {
    matches!(
        condition.reason.as_str(),
        "exit_evidence_missing" | "registry_resolution_unconfirmed"
    ) || PermanentHold::is_start_reason(&condition.reason)
        || [
            PermanentHold::Create,
            PermanentHold::Stop,
            PermanentHold::Destroy,
            PermanentHold::Observe,
        ]
        .iter()
        .any(|hold| condition.reason == hold.reason())
}

/// A refused launch names its replica and retired permit. Only the newest
/// refusal of each replica stays, and none once a later permit of that
/// replica has reported, so a ready service shows no refusal of a permit it
/// has moved past. Returns the indexes of the refusals to keep.
fn current_refusals(
    conditions: &[PermanentCondition],
    observed: &[ReplicaReport],
) -> BTreeSet<usize> {
    let refusals: Vec<_> = conditions
        .iter()
        .enumerate()
        .filter(|(_, condition)| {
            matches!(
                condition.reason.as_str(),
                "no_executor"
                    | "remote_executor_refused"
                    | "host_executor_execution_capacity"
                    | "host_executor_slot_held"
            )
        })
        .map(|(index, condition)| (index, refused_slot(condition)))
        .collect();
    refusals
        .iter()
        .filter(|(_, slot)| {
            let Some((replica, permit)) = *slot else {
                return true;
            };
            !refusals.iter().any(|(_, other)| {
                other.is_some_and(|(other_replica, other_permit)| {
                    other_replica == replica && other_permit > permit
                })
            }) && !observed
                .iter()
                .any(|report| report.replica == replica && report.permit_id > permit)
        })
        .map(|(index, _)| *index)
        .collect()
}

/// The replica and permit a refusal names, as `refusal_message` writes them.
fn refused_slot(condition: &PermanentCondition) -> Option<(u16, Version)> {
    let (replica, permit) = condition
        .message
        .as_deref()?
        .strip_prefix("Replica ")?
        .split_once(", permit ")?;
    Some((replica.parse().ok()?, permit.parse().ok()?))
}

pub(super) fn refusal_message(replica: u16, permit: Version) -> String {
    format!("Replica {replica}, permit {permit}")
}

/// Drop conditions that no code sets any more from a stored record that
/// predates their removal. `resolver_pending` was always present and said
/// nothing; image pins are committed by digest.
pub(super) fn strip_retired_conditions(value: &mut PermanentResource) {
    value.conditions.retain(|condition| {
        !(condition.kind == PermanentConditionType::ReferenceUnresolved
            && condition.reason == "resolver_pending")
    });
}

pub(super) fn publish(
    plan: &mut Plan,
    object: Object,
    mut value: PermanentResource,
) -> Decision<()> {
    value.version = value.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let mut projected = conditions(&value);
    let refusals = current_refusals(&value.conditions, &value.observed);
    projected.extend(
        value
            .conditions
            .into_iter()
            .enumerate()
            .filter(|(index, condition)| {
                is_run_condition(condition)
                    || is_volume_condition(condition)
                    || matches!(
                        condition.kind,
                        PermanentConditionType::ScalingDown
                            | PermanentConditionType::Stopping
                            | PermanentConditionType::Stopped
                    )
                    || refusals.contains(index)
            })
            .map(|(_, condition)| condition),
    );
    value.conditions = projected;
    value.replica_steps.clear();
    value.ingress_routes.clear();
    let list_key = RecordKey::Subject(Subject::Object(obj(
        Collection::PermanentLive {
            project: value.project,
            resource_kind: value.spec.kind(),
        },
        value.id,
    )));
    let resource = Resource::Permanent(Box::new(value));
    plan.put(list_key, Record::Resource(resource.clone()));
    plan.upsert(Subject::Object(object), resource.clone());
    plan.outcome = Applied::Resource(resource);
    Ok(())
}

/// Binds an `Assign` to the permanent slot it names, at commit. A slot
/// identity is reserved only through its named slot, and only while the
/// resource is desired, at the named generation, with the slot inside the
/// replica count and the spec-derived fields matching placement on `node`
/// now. Failover and exclusions are evaluated by the scheduler. Deletion,
/// removal, an edit and a tenancy change all invalidate a
/// placement computed before them.
pub(super) fn bind_slot(
    reader: &impl Reader,
    node: &Node,
    workload_id: Uuid,
    request: &PlacementRequest,
    slot: Option<&PermanentSlot>,
) -> Decision<()> {
    let Some(slot) = slot else {
        if crate::permanent::is_permanent_slot(workload_id) {
            return Err(ErrorCode::InvalidRequest.into());
        }
        return Ok(());
    };
    if !matches!(slot.object.collection, Collection::Permanent { .. })
        || workload_id != permanent_assignment(slot.object, slot.replica)
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let value = match reader.get(&RecordKey::Subject(Subject::Object(slot.object)))? {
        Some(Record::Resource(Resource::Permanent(value))) => *value,
        None | Some(Record::Tombstone) => {
            return Err(ErrorCode::PermanentPlacementStale.into());
        }
        Some(_) => return Err(StoreError::Corrupt.into()),
    };
    if protection(reader, slot.object)? == PermanentProtection::FailoverProtected
        && value.spec.kind() == PermanentKind::Vm
        && !(value.spec.cluster_vm() && cluster_vm_host(node))
    {
        return Err(ErrorCode::NoEligibleNode.into());
    }
    let wanted = container::moves::wanted(reader, slot.object, &value, slot.replica)?;
    let value = slot_resource(reader, slot.object, &value, slot.replica)?;
    let expected = value.spec.placement_for(value.project, node);
    if value.state != PermanentState::Desired
        || value.generation != slot.generation
        || !wanted
        || !expected.is_some_and(|expected| {
            expected.architecture == request.architecture
                && expected.role == request.role
                && expected.bucket == request.bucket
                && expected.resources == request.resources
                && expected.organisation_id == request.organisation_id
                && expected.workload_kind == request.workload_kind
                && expected.preemptible == request.preemptible
                && expected.required_node == request.required_node
        })
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    Ok(())
}

pub(super) fn guard(reader: &impl Reader, identity: Identity, mutation: &Mutation) -> Decision<()> {
    use Mutation::*;
    match mutation {
        PermitPermanentReport { .. }
        | SetPermanentProtection { .. }
        | FencePermanentExecution { .. }
        | FinishServiceScaleDown { .. }
        | ConfirmPermanentRemoval { .. } => scheduler_control(reader, identity),
        UpdatePermanentRun { work, .. }
        | ReportServiceProbe { work, .. }
        | RefreshServiceReadiness { work } => {
            if !matches!(identity, Identity::Node(node) if node == work.node()) {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            mutation::cluster_view::node_at(reader, work.node())?;
            Ok(())
        }
        ReportPermanent { .. } => {
            let Identity::Node(actor) = identity else {
                return Err(ErrorCode::PermanentReportAuthority.into());
            };
            mutation::cluster_view::node_at(reader, actor)
                .map(|_| ())
                .map_err(|error| match error {
                    Failure::Rejected(_) => Failure::Rejected(ErrorCode::PermanentReportAuthority),
                    other @ Failure::Store(_) => other,
                })
        }
        _ => Ok(()),
    }
}

/// The settings that `patch` makes of `value`, under the rules of the entry.
fn edited(
    kind: PermanentKind,
    value: &PermanentResource,
    patch: &serde_json::Value,
    rules: CommandRules,
) -> Decision<PermanentSpec> {
    if !patch.is_object() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut merged = serde_json::to_value(&value.spec).map_err(|_| StoreError::Corrupt)?;
    crate::permanent::merge_patch(&mut merged, patch);
    // Before schema 62, `stopped` was an unknown write field. Replay
    // that rejection even if its original receipt was lost.
    if kind == PermanentKind::Service
        && !rules.service_stop()
        && merged.pointer("/workload/config/stopped").is_some()
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for temporary folders before schema 83, whatever else the
    // edit has: nothing after this may answer first.
    if kind == PermanentKind::Service
        && !rules.service_folders()
        && merged
            .pointer("/workload/config/containers")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|members| {
                members
                    .iter()
                    .any(|member| member.get("temporaryFolders").is_some())
            })
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for a VM's `stopped` and `sshKeys` before schema 64.
    if kind == PermanentKind::Vm
        && !rules.vm_settings()
        && ["stopped", "sshKeys"].iter().any(|field| {
            merged
                .pointer(&format!("/workload/config/{field}"))
                .is_some()
        })
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for `internetAccess` before schema 72.
    if kind == PermanentKind::Service
        && !rules.service_internet()
        && merged.pointer("/workload/config/internetAccess").is_some()
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let spec = PermanentSpec::decode_write(merged)?;
    // Likewise for a volume destination before schema 59.
    if !rules.service_volume_destinations()
        && matches!(&spec.workload, PermanentConfig::Service(service)
            if service.containers.iter().flat_map(|member| &member.volumes)
                .any(|volume| volume.destination.is_some()))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for a registry image or a variable before schema 61. What
    // later versions added is not for this rule to refuse.
    if !rules.service_inputs()
        && matches!(&spec.workload, PermanentConfig::Service(service)
            if service.names_image_or_environment())
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for an AI model or an HTTP health path before schema 88.
    if !rules.service_models()
        && matches!(&spec.workload, PermanentConfig::Service(service)
        if service.containers.iter().any(|member| {
            member.model.is_some()
                || member.health_check.as_ref().is_some_and(|check| check.path.is_some())
        }))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for a port open to clients before schema 67.
    if !rules.service_client_ports()
        && matches!(&spec.workload, PermanentConfig::Service(service)
            if service.containers.iter().flat_map(|member| &member.ports)
                .any(|port| port.clients.is_some()))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Likewise for the variable of a secret before it had a rule of its own.
    if !rules.secret_variables()
        && matches!(&spec.workload, PermanentConfig::Service(service)
            if service.containers.iter().flat_map(|member| &member.secrets)
                .any(|secret| secret.environment_variable.is_some()))
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    // Before schema 66, so was a route's HTTP redirect choice.
    if !rules.route_redirects()
        && matches!(
            &spec.workload,
            PermanentConfig::Route(RouteSpec {
                listener: RouteListener::Https {
                    redirect_http: Some(_),
                    ..
                },
                ..
            })
        )
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(spec)
}

pub(super) fn prepare(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let rules = CommandRules::CURRENT;
    prepare_under(reader, quota, identity, command, rules, command.at)
}

/// Stages a new resource. The caller validated the spec.
fn create(
    plan: &mut Plan,
    reader: &impl Reader,
    quota: &impl TenantQuota,
    project: ProjectScope,
    object: Object,
    spec: PermanentSpec,
    manager: PermanentManager,
) -> Decision<()> {
    if object.id.is_nil() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if reader
        .get(&RecordKey::Subject(Subject::Object(object)))?
        .is_some()
    {
        return Err(ErrorCode::AlreadyExists.into());
    }
    storage::models::require(reader, spec.model_ids())?;
    update_quota(plan, reader, quota, project, None, Some(&spec))?;
    storage::update_references(plan, object, project, &BTreeSet::new(), &spec.volume_ids());
    plan.put(reconcile_key(object), Record::PermanentObject(object));
    let mut value = new_permanent(object, project, spec, manager);
    if value.spec.stopped() {
        project_retiring(plan, reader, object, &mut value, None, &[])?;
    }
    publish(plan, object, value)
}

pub(super) fn new_permanent(
    object: Object,
    project: ProjectScope,
    spec: PermanentSpec,
    manager: PermanentManager,
) -> PermanentResource {
    PermanentResource {
        id: object.id,
        project,
        spec,
        version: 0,
        generation: 1,
        state: PermanentState::Desired,
        managed_by: manager,
        drift: None,
        observed: Vec::new(),
        conditions: Vec::new(),
        replica_steps: Vec::new(),
        ingress_routes: Vec::new(),
    }
}

/// Stages the service that runs a database's server.
pub(in crate::apply) fn create_engine(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    project: ProjectScope,
    object: Object,
    spec: PermanentSpec,
) -> Decision<Plan> {
    spec.validate()?;
    let mut plan = Plan::new(Applied::Empty);
    create(
        &mut plan,
        reader,
        quota,
        project,
        object,
        spec,
        PermanentManager::Direct,
    )?;
    Ok(plan)
}

/// Stops or starts the service of a database, or gives it a newer recipe.
pub(in crate::apply) fn edit_engine(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    object: Object,
    spec: PermanentSpec,
    images: Option<ServiceImages>,
) -> Decision<Plan> {
    spec.validate()?;
    let mut value = row(reader, object)?;
    if value.state == PermanentState::Deleting {
        return Err(ErrorCode::PermanentBusy.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    if value.spec != spec {
        let next = Next {
            spec,
            images: NextImages::Known(images),
            in_steps: false,
        };
        respec(&mut plan, reader, quota, object, &mut value, next)?;
        publish(&mut plan, object, value)?;
    }
    Ok(plan)
}

/// Asks the service of a deleted database to leave. `None` when
/// it is gone; an empty plan when it is already leaving.
pub(in crate::apply) fn retire_engine(
    reader: &impl Reader,
    object: Object,
) -> Decision<Option<Plan>> {
    let mut plan = Plan::new(Applied::Empty);
    let Some(mut value) = engine_service(reader, object)? else {
        return Ok(None);
    };
    if value.state != PermanentState::Deleting {
        withdraw_placement_holds(&mut plan, reader, object, value.spec.replica_count())?;
        value.state = PermanentState::Deleting;
        publish(&mut plan, object, value)?;
    }
    Ok(Some(plan))
}

/// The service that runs a database's server, until its removal is confirmed.
pub(in crate::apply) fn engine_service(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<PermanentResource>> {
    match reader.get(&RecordKey::Subject(Subject::Object(object)))? {
        None | Some(Record::Tombstone) => Ok(None),
        Some(Record::Resource(Resource::Permanent(value))) => Ok(Some(*value)),
        Some(_) => Err(StoreError::Corrupt),
    }
}

fn engine(spec: &PermanentSpec) -> bool {
    matches!(&spec.workload, PermanentConfig::Service(service) if service.engine.is_some())
}

/// The images that new copies start with after a change of the settings.
enum NextImages {
    /// These. When they are not known, the current ones stay as long as the
    /// copies do, and otherwise they are looked up.
    Known(Option<ServiceImages>),
    /// Those of a kept version. Going back always starts new copies, because
    /// the images can differ where the settings do not.
    Restored(Option<ServiceImages>),
}

/// What a change of the settings leads to.
struct Next {
    spec: PermanentSpec,
    images: NextImages,
    /// Copies may stay on the earlier settings until their turn. Entries from
    /// before that rule replaced every copy at once.
    in_steps: bool,
}

pub(super) struct ReleaseInstall<'a> {
    pub object: Object,
    pub manager: PermanentManager,
    pub adopt: bool,
    pub version: &'a KeptServiceVersion,
}

pub(super) fn validate_release_settings(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    manager: PermanentManager,
    earlier: Option<&PermanentResource>,
    spec: &PermanentSpec,
) -> Decision<()> {
    validate_spec(PermanentKind::Service, spec, manager, CommandRules::CURRENT)?;
    for volume in spec.volume_ids() {
        database::require_not_data(reader, project, volume)?;
        let current = object_resource(reader, volume_object(project, volume))?;
        if !matches!(current, Some(Resource::Volume(volume)) if volume.state != VolumeState::Deleting)
        {
            return Err(ErrorCode::ServiceVersionVolumeMissing.into());
        }
    }
    secrets::require_release_references(
        reader,
        identity,
        project,
        earlier.map(|row| &row.spec),
        spec,
    )?;

    storage::models::require(reader, spec.model_ids())?;
    Ok(())
}

pub(super) fn release_requires_stop(earlier: &PermanentSpec, next: &PermanentSpec) -> bool {
    !earlier.stopped()
        && !next.stopped()
        && (earlier.placement_shape() != next.placement_shape()
            || !container::rollout::compatible_service_ports(earlier, next))
}

pub(super) fn preflight_release_quota(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    earlier: Option<&PermanentSpec>,
    next: &PermanentSpec,
) -> Decision<()> {
    update_quota(
        plan,
        reader,
        &environment::Quota,
        project,
        earlier,
        Some(next),
    )
}

/// Installs a version selected by its release. The client can retry the same
/// step after a stop or a lost response. The release owns the chosen settings.
pub(super) fn install_release(
    reader: &impl Reader,
    actor: Option<ServiceChangeActor>,
    install: ReleaseInstall<'_>,
    at: Timestamp,
) -> Decision<(Plan, bool)> {
    let ReleaseInstall {
        object,
        manager,
        adopt,
        version,
    } = install;
    let project = object
        .collection
        .project()
        .ok_or(ErrorCode::InvalidRequest)?;
    let spec = &version.spec;
    let change = || ServiceChange {
        changed_at: Some(at),
        changed_by: actor.clone(),
        was_ready: false,
    };
    let quota = &environment::Quota;
    let mut plan = Plan::new(Applied::Empty);
    let mut value = match object_resource(reader, object)? {
        Some(Resource::Permanent(value)) => *value,
        None => {
            validate_release_settings(reader, Identity::Internal, project, manager, None, spec)?;
            create(
                &mut plan,
                reader,
                quota,
                project,
                object,
                spec.clone(),
                manager,
            )?;
            container::history::begin(&mut plan, reader, object, change())?;
            container::history::set_stack_written(&mut plan, reader, object, true)?;
            if let Some(images) = &version.images {
                storage::pin_images(&mut plan, object, 1, images.clone());
            }
            return Ok((plan, true));
        }
        _ => return Err(StoreError::Corrupt.into()),
    };
    if engine(&value.spec)
        || value.spec.name != spec.name
        || (value.managed_by != manager && !(adopt && value.managed_by.is_direct()))
    {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    if value.state == PermanentState::Deleting {
        return Err(ErrorCode::PermanentBusy.into());
    }
    validate_release_settings(
        reader,
        Identity::Internal,
        project,
        manager,
        Some(&value),
        spec,
    )?;

    let earlier_images = storage::pinned_images(reader, object, value.generation)?;
    let different_pins = version.images.is_some() && version.images != earlier_images;
    if value.spec.stopped()
        && !spec.stopped()
        && value
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::Stopping)
    {
        return Err(ErrorCode::PermanentBusy.into());
    }
    if release_requires_stop(&value.spec, spec) {
        let mut stopped = value.spec.clone();
        let PermanentConfig::Service(service) = &mut stopped.workload else {
            return Err(StoreError::Corrupt.into());
        };
        service.stopped = true;
        container::history::record(&mut plan, reader, object, &value, None)?;
        respec(
            &mut plan,
            reader,
            quota,
            object,
            &mut value,
            Next {
                spec: stopped,
                images: NextImages::Known(earlier_images),
                in_steps: true,
            },
        )?;
        container::history::set_stack_stopped(&mut plan, reader, object, true)?;
        publish(&mut plan, object, value)?;
        return Ok((plan, false));
    }

    if &value.spec != spec || different_pins {
        let version_changed = different_pins || !same_copies(&value.spec, spec);
        let change = version_changed.then(change);
        container::history::record(&mut plan, reader, object, &value, change)?;
        let images = if different_pins {
            NextImages::Restored(version.images.clone())
        } else {
            NextImages::Known(version.images.clone())
        };
        respec(
            &mut plan,
            reader,
            quota,
            object,
            &mut value,
            Next {
                spec: spec.clone(),
                images,
                in_steps: true,
            },
        )?;
        if version_changed {
            container::history::set_stack_written(&mut plan, reader, object, true)?;
        }
    } else if value.managed_by == manager && value.drift.is_none() {
        if spec.stopped() {
            container::history::set_stack_stopped(&mut plan, reader, object, false)?;
        }
        plan.outcome = Applied::Resource(Resource::Permanent(Box::new(value)));
        return Ok((plan, true));
    }
    if spec.stopped() {
        container::history::set_stack_stopped(&mut plan, reader, object, false)?;
    }
    value.managed_by = manager;
    value.drift = None;
    publish(&mut plan, object, value)?;
    Ok((plan, true))
}

/// Release rollback can retire a service from its own stack. This does not
/// remove or change any volume or database the service used.
pub(super) fn remove_release_service(
    reader: &impl Reader,
    mut value: PermanentResource,
    manager: PermanentManager,
) -> Decision<Plan> {
    let object = resource_object(&value);
    if value.spec.kind() != PermanentKind::Service
        || engine(&value.spec)
        || value.managed_by != manager
    {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    database::require_unbound(reader, object)?;
    value.state = PermanentState::Deleting;
    let mut plan = Plan::new(Applied::Empty);
    publish(&mut plan, object, value)?;
    Ok(plan)
}

/// Whether a change from `earlier` to `next` leaves the settings of each copy
/// alone. Which ports are open to clients changes nothing that runs.
pub(in crate::apply) fn same_copies(earlier: &PermanentSpec, next: &PermanentSpec) -> bool {
    let running = |spec: &PermanentSpec| {
        spec.with_replica_count(next.replica_count())
            .without_client_ports()
    };
    running(earlier) == running(next)
}

/// Stages the change of a resource to `spec`. `images` are the pins of the new
/// spec when the caller knows them; otherwise control resolves new images.
fn respec(
    plan: &mut Plan,
    reader: &impl Reader,
    quota: &impl TenantQuota,
    object: Object,
    value: &mut PermanentResource,
    next: Next,
) -> Decision<()> {
    let Next {
        spec,
        images,
        in_steps,
    } = next;
    // A service whose model is gone can still be stopped or edited.
    let known = value.spec.model_ids();
    storage::models::require(reader, spec.model_ids().difference(&known).copied())?;
    let project = value.project;
    let cluster_vm = value.spec.kind() == PermanentKind::Vm
        && protection(reader, object)? == PermanentProtection::FailoverProtected;
    let previous_count = value.spec.replica_count();
    let next_count = spec.replica_count();
    let count_only = !matches!(images, NextImages::Restored(_)) && same_copies(&value.spec, &spec);
    let stop = value.spec.stopped() || spec.stopped();
    let span = replica_span(reader, object, value)?;
    let retiring = span > previous_count;
    if retiring && !stop && (!count_only || next_count > previous_count) {
        return Err(ErrorCode::PermanentBusy.into());
    }
    // An extra copy keeps its slot number until it is gone.
    let standins = container::moves::standin_slots(reader, object)?;
    if standins.iter().any(|slot| *slot < next_count) {
        return Err(ErrorCode::PermanentBusy.into());
    }
    let earlier = value.clone();
    let mut held = span;
    if count_only && !(retiring && next_count > previous_count) {
        if next_count > previous_count {
            update_quota(plan, reader, quota, project, Some(&value.spec), Some(&spec))?;
        } else {
            environment::withdraw_permanent_holds(
                plan,
                reader,
                object,
                next_count..previous_count,
            )?;
        }
    } else {
        let same_shape = cluster_vm || value.spec.placement_shape() == spec.placement_shape();
        // Replicas that a stop still retires keep their slots.
        // They end before a slot is used again.
        let first = match (same_shape, stop) {
            (true, true) => span,
            (true, false) => next_count,
            (false, _) => 0,
        };
        // Every copy must be stopped, the extra ones too.
        if !same_shape && !standins.is_empty() {
            return Err(ErrorCode::PermanentBusy.into());
        }
        ensure_unbound(plan, reader, object, value, first..span)?;
        let mut runs = runs(reader, object)?;
        if prune_runs(plan, reader, object, value, &mut runs, |run| {
            run.work.replica >= first
        })? {
            project_run_conditions(value, &runs);
        }
        held = first.min(span);
        let kept = held.max(next_count);
        // An extra copy may go on serving during the change.
        let extra = in_steps && !stop;
        value.observed.retain(|report| {
            report.replica < kept || (extra && standins.contains(&report.replica))
        });
        update_quota(
            plan,
            reader,
            quota,
            project,
            Some(&value.spec.with_replica_count(span)),
            Some(&spec.with_replica_count(kept)),
        )?;
        storage::update_references(
            plan,
            object,
            project,
            &value.spec.volume_ids(),
            &spec.volume_ids(),
        );
        value
            .conditions
            .retain(|condition| !is_volume_condition(condition));
        let generation = value.generation.checked_add(1).ok_or(StoreError::Corrupt)?;
        // The same images start again, also without a registry.
        let images = match images {
            NextImages::Known(None) if count_only => {
                storage::pinned_images(reader, object, value.generation)?
            }
            NextImages::Known(images) | NextImages::Restored(images) => images,
        };
        if let Some(images) = images {
            storage::pin_images(plan, object, generation, images);
        }
        environment::withdraw_permanent_holds(
            plan,
            reader,
            object,
            (0..span).chain(standins.iter().copied()),
        )?;
        value.generation = generation;
    }
    value.spec = spec;
    if value.spec.kind() == PermanentKind::Service || stop {
        let span = (held > next_count).then_some(held);
        project_retiring(plan, reader, object, value, span, &standins)?;
        let rollout = if in_steps {
            container::rollout::begin(plan, reader, object, &earlier, value)?
        } else {
            ServiceRollout::default()
        };
        container::moves::end_unneeded(plan, reader, object, &earlier, value, &rollout)?;
    }
    Ok(())
}

pub(super) fn prepare_under(
    reader: &impl Reader,
    quota: &impl TenantQuota,
    identity: Identity,
    command: &CommandV2,
    rules: CommandRules,
    proposed_at: Timestamp,
) -> Decision<Plan> {
    use Mutation::*;
    let object = match command.mutation {
        CreatePermanent { object, .. }
        | CreateClusterVm { object, .. }
        | EditPermanent { object, .. }
        | RollBackService { object, .. }
        | DeletePermanent { object }
        | ManagePermanent { object, .. }
        | PermitPermanentReport { object, .. }
        | ReportPermanent { object, .. }
        | FencePermanentExecution { object, .. }
        | SetPermanentProtection { object, .. }
        | FinishServiceScaleDown { object, .. }
        | ConfirmPermanentRemoval { object } => object,
        UpdatePermanentRun { work, .. }
        | ReportServiceProbe { work, .. }
        | RefreshServiceReadiness { work } => work.object,
        _ => return Err(StoreError::Corrupt.into()),
    };
    let Collection::Permanent {
        project,
        resource_kind: kind,
    } = object.collection
    else {
        return Err(ErrorCode::InvalidRequest.into());
    };
    if !matches!(identity, Identity::Internal)
        && matches!(
            command.mutation,
            CreatePermanent {
                manager: PermanentManager::Stack { .. },
                ..
            } | CreateClusterVm {
                manager: PermanentManager::Stack { .. },
                ..
            } | EditPermanent {
                manager: PermanentManager::Stack { .. },
                ..
            } | RollBackService {
                manager: PermanentManager::Stack { .. },
                ..
            }
        )
    {
        check(
            reader,
            identity,
            Action::ManagePermanent,
            Target::Project(project),
        )?;
    }
    let mut plan = Plan::new(Applied::Empty);
    if let UpdatePermanentRun { work, update } = command.mutation {
        if let Some(View::PermanentCleanupRun {
            run,
            revision,
            reported,
        }) = cleanup_run(reader, work)?
        {
            if command.if_match.ok_or(ErrorCode::PreconditionRequired)? != revision {
                return Ok(Plan::new(Applied::PermanentVersionConflict {
                    version: revision,
                }));
            }
            let (after, ..) = apply_run_update(
                &mut plan,
                reader,
                None,
                run,
                RunChange::Update(update),
                reported,
            )?;
            if after != Some(run) {
                let record = match after {
                    Some(run) => {
                        let revision = revision.checked_add(1).ok_or(StoreError::Corrupt)?;
                        plan.outcome = Applied::PermanentReceipt { version: revision };
                        Record::PermanentCleanupRun {
                            run,
                            revision,
                            reported,
                        }
                    }
                    None => Record::Pruned,
                };
                plan.put(run_key(work), record);
            }
            return Ok(plan);
        }
    }
    if let CreatePermanent { spec, manager, .. } | CreateClusterVm { spec, manager, .. } =
        &command.mutation
    {
        required(reader, project_object(project))?;
        validate_spec(kind, spec, *manager, rules)?;
        for volume in spec.volume_ids() {
            database::require_not_data(reader, project, volume)?;
        }
        if rules.service_secrets() {
            secrets::authorise_references(reader, identity, project, None, spec)?;
        }
        if matches!(command.mutation, CreateClusterVm { .. }) {
            if !spec.cluster_vm() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            put_protection(
                &mut plan,
                object,
                Some(PermanentProtection::FailoverProtected),
            );
        }
        create(
            &mut plan,
            reader,
            quota,
            project,
            object,
            spec.as_ref().clone(),
            *manager,
        )?;
        if kind == PermanentKind::Service && rules.service_history() {
            let change = container::history::change(reader, identity, proposed_at)?;
            container::history::begin(&mut plan, reader, object, change)?;
        }
        if rules.service_steps() {
            container::rollout::create(&mut plan, object, spec);
        }
        redact_write(&mut plan, identity);
        return Ok(plan);
    }
    // A different host must get the same refusal for a missing object.
    let report_authority = match (&command.mutation, identity) {
        (ReportPermanent { report, .. }, Identity::Node(actor)) => {
            let Some(permit) = report_permit(reader, object, report.replica)? else {
                return Err(ErrorCode::PermanentReportAuthority.into());
            };
            if permit.node != actor || permit.id != report.permit_id {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            Some((actor, permit))
        }
        _ => None,
    };
    let mut value = row(reader, object)?;
    if engine(&value.spec)
        && matches!(
            command.mutation,
            EditPermanent { .. }
                | RollBackService { .. }
                | DeletePermanent { .. }
                | ManagePermanent { .. }
                | SetPermanentProtection { .. }
        )
    {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    let previous_generation = value.generation;
    if matches!(
        command.mutation,
        EditPermanent { .. }
            | RollBackService { .. }
            | DeletePermanent { .. }
            | ManagePermanent { .. }
    ) {
        let expected = command.if_match.ok_or(ErrorCode::PreconditionRequired)?;
        if expected != value.version {
            return Ok(Plan::new(Applied::PermanentVersionConflict {
                version: value.version,
            }));
        }
    }
    if kind == PermanentKind::Route
        && matches!(
            command.mutation,
            EditPermanent { .. } | DeletePermanent { .. } | ConfirmPermanentRemoval { .. }
        )
    {
        network::require_route_unclaimed(reader, object)?;
    }
    match &command.mutation {
        ReportServiceProbe { work, report } => {
            container::readiness::report(&mut plan, reader, &mut value, *work, *report)?;
            return Ok(plan);
        }
        RefreshServiceReadiness { work } => {
            container::readiness::refresh(&mut plan, reader, &mut value, *work)?;
            return Ok(plan);
        }
        UpdatePermanentRun { work, update } => {
            if update_run(&mut plan, reader, &mut value, *work, *update)? {
                publish(&mut plan, object, value)?;
            }
            return Ok(plan);
        }
        SetPermanentProtection {
            protection: class, ..
        } => {
            if kind == PermanentKind::Vm {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if value.state != PermanentState::Desired {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if protection(reader, object)? == *class {
                return Ok(plan);
            }
            put_protection(&mut plan, object, Some(*class));
            withdraw_placement_holds(&mut plan, reader, object, value.spec.replica_count())?;
            // Every copy starts again under the new protection.
            container::rollout::forget(&mut plan, object);
            value.generation = value.generation.checked_add(1).ok_or(StoreError::Corrupt)?;
        }
        EditPermanent { manager, .. } | RollBackService { manager, .. } => {
            let (spec, restored) = match &command.mutation {
                EditPermanent { patch, .. } => (edited(kind, &value, patch, rules)?, None),
                RollBackService { generation, .. } => {
                    let version = container::history::restore(reader, object, &value, *generation)?;
                    (version.spec, Some(version.images))
                }
                _ => return Err(StoreError::Corrupt.into()),
            };
            validate_spec(kind, &spec, *manager, rules)?;
            for volume in spec.volume_ids() {
                database::require_not_data(reader, project, volume)?;
            }
            if rules.service_secrets() {
                secrets::authorise_references(reader, identity, project, Some(&value.spec), &spec)?;
            }
            let cluster_vm = kind == PermanentKind::Vm
                && protection(reader, object)? == PermanentProtection::FailoverProtected;
            if cluster_vm && !spec.cluster_vm() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if value.state == PermanentState::Deleting {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if value.drift.is_some_and(|drifter| *manager != drifter) {
                return Err(ErrorCode::PermanentManagementConflict.into());
            }
            if value.spec != spec || restored.is_some() {
                let count_only = restored.is_none() && same_copies(&value.spec, &spec);
                if kind == PermanentKind::Service && rules.service_history() {
                    let change = (!count_only)
                        .then(|| container::history::change(reader, identity, proposed_at))
                        .transpose()?;
                    container::history::record(&mut plan, reader, object, &value, change)?;
                    if !count_only {
                        container::history::set_stack_written(&mut plan, reader, object, false)?;
                    }
                }
                let next = Next {
                    spec,
                    images: match restored {
                        Some(images) => NextImages::Restored(images),
                        None => NextImages::Known(None),
                    },
                    in_steps: rules.service_steps(),
                };
                respec(&mut plan, reader, quota, object, &mut value, next)?;
                if *manager != value.managed_by {
                    value.drift = Some(*manager);
                }
            }
            if kind == PermanentKind::Service
                && matches!(&command.mutation, EditPermanent { patch, .. }
                    if patch.pointer("/workload/config/stopped").is_some())
            {
                container::history::set_stack_stopped(&mut plan, reader, object, false)?;
            }
        }
        DeletePermanent { .. } => {
            if kind == PermanentKind::Service {
                database::require_unbound(reader, object)?;
            }
            if value.managed_by != PermanentManager::Direct || value.drift.is_some() {
                return Err(ErrorCode::PermanentManagementConflict.into());
            }
            withdraw_placement_holds(&mut plan, reader, object, value.spec.replica_count())?;
            value.state = PermanentState::Deleting;
        }
        ManagePermanent { manager, .. } => {
            if !manager.enabled() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if value.state != PermanentState::Desired {
                return Err(ErrorCode::PermanentBusy.into());
            }
            value.managed_by = *manager;
            value.drift = None;
        }
        PermitPermanentReport {
            replica,
            generation,
            node,
            ..
        } => {
            let slot = slot_resource(reader, object, &value, *replica)?.into_owned();
            if value.state != PermanentState::Desired
                || *generation != slot.generation
                || !container::moves::wanted(reader, object, &value, *replica)?
            {
                return Err(ErrorCode::PermanentReportStale.into());
            }
            if restart_blocked(reader, object, *replica, *generation)? {
                return Err(ErrorCode::PermanentBusy.into());
            }
            let host = active_host(reader, *node)?;
            if kind == PermanentKind::Vm
                && protection(reader, object)? == PermanentProtection::FailoverProtected
                && !(slot.spec.cluster_vm() && cluster_vm_host(&host))
            {
                return Err(ErrorCode::NoEligibleNode.into());
            }
            let reservation_revision =
                reservation_for_permit(reader, object, &slot, *replica, &host)?;
            if let Some(previous) = report_permit(reader, object, *replica)? {
                storage::ensure_detached(reader, previous)?;
                // Revisions belong to a node's ledger. Another host may
                // assign the same number to a new reservation after a move.
                if previous.node == *node
                    && reservation_revision.is_some()
                    && reservation_revision == previous.reservation_revision
                    && reader
                        .get(&RecordKey::PermanentReservation(permanent_assignment(
                            object, *replica,
                        )))?
                        .is_some()
                    && (!restart_reserved(reader, object, *replica, &slot)?
                        || runs(reader, object)?
                            .values()
                            .any(|run| run.work.replica == *replica))
                {
                    return Err(ErrorCode::PermanentBusy.into());
                }
                if !confirmed_stop(reader, object, &value, *replica)? {
                    return Err(ErrorCode::PermanentBusy.into());
                }
                // A stop or fence committed before VM retirement was
                // introduced may still have a live admission.
                retire_vm_admission(
                    &mut plan,
                    reader,
                    PermanentWork {
                        object,
                        replica: *replica,
                        permit: previous,
                    },
                )?;
                plan.put(
                    RecordKey::PermanentExecutionFence(previous.id),
                    Record::Pruned,
                );
            }
            let id = execution_revision(reader, RecordKey::PermanentPermitSequence)?
                .checked_add(1)
                .filter(|id| *id <= MAX_API_INTEGER)
                .ok_or(StoreError::Corrupt)?;
            let permit = ReportPermit {
                id,
                node: *node,
                generation: *generation,
                reservation_revision,
                protection: protection(reader, object)?,
            };
            plan.put(
                RecordKey::PermanentPermitSequence,
                Record::ExecutionRevision(id),
            );
            plan.put(
                RecordKey::PermanentPermit(object, *replica),
                Record::PermanentPermit(permit),
            );
            // Same-generation replacements inherit the prior exit attempts.
            if restart_state(reader, object, *replica, *generation)?.is_none() {
                put_restart(&mut plan, object, *replica, None);
            }
            let mut runs = runs(reader, object)?;
            let pruned = prune_runs(&mut plan, reader, object, &value, &mut runs, |run| {
                run.work.replica == *replica
            })?;
            if pruned {
                project_run_conditions(&mut value, &runs);
            }
            let before = value.observed.len();
            value.observed.retain(|report| report.replica != *replica);
            if pruned || before != value.observed.len() {
                publish(&mut plan, object, value)?;
            }
            plan.outcome = Applied::PermanentPermit(permit);
            return Ok(plan);
        }
        ReportPermanent { report, .. } => {
            let (actor, permit) = report_authority.ok_or(StoreError::Corrupt)?;
            validate_report(reader, object, &value, actor, permit, report, true)?;
            let work = PermanentWork {
                object,
                replica: report.replica,
                permit,
            };
            if report.state == ReplicaState::Stopped {
                if report.stop_evidence != Some(StopEvidence::ExitConfirmed)
                    && crate::cluster_records::live_vm_admission(&plan.view(reader), work)?
                        .is_some()
                {
                    return Err(ErrorCode::PermanentReportAuthority.into());
                }
                retire_vm_admission(&mut plan, reader, work)?;
                if has_reported_stop(&value, report) {
                    plan.outcome = Applied::Resource(Resource::Permanent(Box::new(value)));
                    return Ok(plan);
                }
                storage::mark_stopped(&mut plan, reader, work)?;
            }
            if report.state == ReplicaState::Ready {
                container::readiness::require_ready(
                    reader,
                    object,
                    report.replica,
                    &value,
                    permit,
                )?;
            }
            project_report(&mut value, report.clone());
        }
        FencePermanentExecution {
            replica, permit_id, ..
        } => {
            let permit = report_permit(reader, object, *replica)?
                .ok_or(ErrorCode::PermanentReportAuthority)?;
            if permit.id != *permit_id {
                return Err(ErrorCode::PermanentReportAuthority.into());
            }
            if permit_needs_exact_release(reader, object, permit)? {
                return Err(ErrorCode::PermanentBusy.into());
            }
            retire_vm_admission(
                &mut plan,
                reader,
                PermanentWork {
                    object,
                    replica: *replica,
                    permit,
                },
            )?;
            if execution_revision(reader, RecordKey::PermanentFence(permit.node))? >= permit.id
                || reader
                    .get(&RecordKey::PermanentExecutionFence(permit.id))?
                    .is_some()
            {
                // The fence itself is already recorded.
                return Ok(plan);
            }
            plan.put(
                RecordKey::PermanentExecutionFence(permit.id),
                Record::ExecutionRevision(permit.id),
            );
            if kind == PermanentKind::Service {
                // The fenced execution no longer serves endpoints.
                publish(&mut plan, object, value)?;
                plan.outcome = Applied::Empty;
            }
            return Ok(plan);
        }
        FinishServiceScaleDown { replica, .. } => {
            let mut runs = runs(reader, object)?;
            if prune_runs(&mut plan, reader, object, &value, &mut runs, |run| {
                run.work.replica == *replica
            })? {
                project_run_conditions(&mut value, &runs);
            }
            if retiring_replica(reader, object, &value)? != Some(*replica)
                || !confirmed(reader, object, &value, *replica)?
                || runs.values().any(|run| run.work.replica == *replica)
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if let Some(permit) = report_permit(reader, object, *replica)? {
                storage::ensure_detached(reader, permit)?;
                plan.put(
                    RecordKey::PermanentExecutionFence(permit.id),
                    Record::Pruned,
                );
            }
            plan.put(RecordKey::PermanentPermit(object, *replica), Record::Pruned);
            put_restart(&mut plan, object, *replica, None);
            environment::priority_preemption::clear_stop(&mut plan, reader, object, *replica)?;
            put_restart_streak(&mut plan, object, *replica);
            let remaining = *replica;
            let span = (remaining > value.spec.replica_count()).then_some(remaining);
            let standins = container::moves::standin_slots(reader, object)?;
            project_retiring(&mut plan, reader, object, &mut value, span, &standins)?;
            update_quota(
                &mut plan,
                reader,
                quota,
                project,
                Some(&value.spec.with_replica_count(remaining + 1)),
                Some(&value.spec.with_replica_count(remaining)),
            )?;
            value.observed.retain(|report| report.replica != *replica);
            // A later scale-up starts this slot with the current settings.
            container::rollout::release(&mut plan, reader, object, *replica)?;
        }
        ConfirmPermanentRemoval { .. } => {
            let span = replica_span(reader, object, &value)?;
            if span > value.spec.replica_count() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if value.state != PermanentState::Deleting
                || !container::moves::standin_slots(reader, object)?.is_empty()
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            let mut runs = runs(reader, object)?;
            prune_runs(&mut plan, reader, object, &value, &mut runs, |_| true)?;
            if !runs.is_empty() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            if kind == PermanentKind::Service {
                database::require_unbound(reader, object)?;
            }
            ensure_unbound(&mut plan, reader, object, &value, 0..span)?;
            for replica in 0..span {
                environment::priority_preemption::clear_stop(&mut plan, reader, object, replica)?;
            }
            update_quota(&mut plan, reader, quota, project, Some(&value.spec), None)?;
            storage::update_references(
                &mut plan,
                object,
                project,
                &value.spec.volume_ids(),
                &BTreeSet::new(),
            );
            plan.put(
                RecordKey::Subject(Subject::Object(obj(
                    Collection::PermanentLive {
                        project,
                        resource_kind: kind,
                    },
                    object.id,
                ))),
                Record::Pruned,
            );
            plan.put(reconcile_key(object), Record::Pruned);
            put_protection(&mut plan, object, None);
            storage::forget_images(&mut plan, object);
            container::rollout::forget(&mut plan, object);
            container::history::forget(&mut plan, reader, object)?;
            plan.delete(object, value.version)?;
            return Ok(plan);
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    if value.generation != previous_generation {
        value.conditions.retain(|condition| {
            condition.reason != super::container::placement::IMAGE_RESOLUTION_UNCONFIRMED
        });
    }
    publish(&mut plan, object, value)?;
    redact_write(&mut plan, identity);
    Ok(plan)
}

/// Stops the service and starts it again as a new generation, wherever its
/// volumes then let it run. The images stay as they are.
pub(super) fn replace_execution(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    rules: CommandRules,
) -> Decision<()> {
    let mut value = row(reader, object)?;
    if value.state != PermanentState::Desired {
        return Ok(());
    }
    if replica_span(reader, object, &value)? != value.spec.replica_count() {
        return Err(ErrorCode::PermanentBusy.into());
    }
    if rules.service_history() {
        // Nothing is ready for a while, so note first whether it was.
        container::history::record(plan, reader, object, &value, None)?;
    }
    let images = storage::pinned_images(reader, object, value.generation)?;
    withdraw_placement_holds(plan, reader, object, value.spec.replica_count())?;
    value.generation = value.generation.checked_add(1).ok_or(StoreError::Corrupt)?;
    if let Some(images) = images {
        storage::pin_images(plan, object, value.generation, images);
    }
    value
        .conditions
        .retain(|condition| !is_volume_condition(condition));
    publish(plan, object, value)
}

pub(in crate::apply) fn withdraw_placement_holds(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replicas: u16,
) -> Decision<()> {
    let standins = container::moves::standin_slots(reader, object)?;
    environment::withdraw_permanent_holds(plan, reader, object, (0..replicas).chain(standins))
}

fn redact_write(plan: &mut Plan, identity: Identity) {
    if let (true, Applied::Resource(resource)) = (identity.write_only(), &plan.outcome) {
        plan.outcome = Applied::PermanentReceipt {
            version: resource.version(),
        };
    }
}

/// Checks the permanent state against its invariants: the live-list copy and
/// the quota totals agree with the resources, permits, observations and
/// execution fences name live slots and issued permit IDs, retired slots hold
/// no assignment, every assignment carries the ledger revision it was placed
/// at, and no shared node holds a direct reservation (A4). Domain tests,
/// and the in-memory store in test and fixture builds, run it after every
/// applied command, with the ephemeral check.
#[cfg(any(test, feature = "testing"))]
pub(super) fn check_invariants(tx: &crate::store::MemoryTransaction) -> Result<(), String> {
    use crate::MAX_SERVICE_REPLICAS;
    use std::collections::BTreeMap;
    let fail = |what: String| Err::<(), String>(what);
    let rows = tx.rows();
    let sequence = match rows.get(&RecordKey::PermanentPermitSequence) {
        None => 0,
        Some(Record::ExecutionRevision(id)) => *id,
        Some(row) => return fail(format!("permit sequence holds {row:?}")),
    };
    let mut resources = BTreeMap::new();
    let mut tombstones = Vec::new();
    let mut live = BTreeMap::new();
    let mut usages = BTreeMap::new();
    let mut permits = BTreeMap::new();
    let mut fences = Vec::new();
    let mut assignments = BTreeMap::new();
    let mut revisions = BTreeMap::new();
    let mut tracked_runs = BTreeMap::new();
    let mut indexed_runs = BTreeMap::new();
    // A service scale-down keeps the retiring ordinals charged and assignable
    // until each one finishes, from the highest down.
    let mut spans = BTreeMap::new();
    let mut standins = BTreeMap::new();
    let mut rollouts = BTreeMap::new();
    let mut cleanup_runs = BTreeSet::new();
    // Execution evidence: health records and the permits of tracked or
    // cleanup runs that may own them.
    let mut health = Vec::new();
    let mut histories = Vec::new();
    let mut run_permits = BTreeSet::new();
    for (key, row) in rows {
        match (key, row) {
            (RecordKey::ServiceReplicaSpan(object), Record::ServiceReplicaSpan(span)) => {
                spans.insert(*object, *span);
            }
            (RecordKey::ServiceMoves(object), Record::ServiceMoves(moves)) => {
                standins.insert(*object, moves.standins.clone());
            }
            (RecordKey::ServiceRollout(object), Record::ServiceRollout(rollout)) => {
                rollouts.insert(*object, rollout.clone());
            }
            (
                RecordKey::ServiceReplicaSpan(_)
                | RecordKey::ServiceMoves(_)
                | RecordKey::ServiceRollout(_),
                row,
            ) => {
                return fail(format!("{key:?} holds {row:?}"));
            }
            (RecordKey::ServiceHistory(object), Record::ServiceHistory(history)) => {
                histories.push((*object, history));
            }
            (RecordKey::ServiceHistory(_), row) => {
                return fail(format!("{key:?} holds {row:?}"));
            }
            (RecordKey::ServiceHealth(id), Record::ServiceHealth(_)) => health.push(*id),
            (RecordKey::ServiceHealth(_), row) => {
                return fail(format!("{key:?} holds {row:?}"));
            }
            (RecordKey::Subject(Subject::Object(object)), row) => match object.collection {
                Collection::Permanent { .. } => match row {
                    Record::Resource(Resource::Permanent(value)) => {
                        resources.insert(*object, (**value).clone());
                    }
                    Record::Tombstone => tombstones.push(*object),
                    other => return fail(format!("permanent {object:?} holds {other:?}")),
                },
                Collection::PermanentLive {
                    project,
                    resource_kind,
                } => {
                    let Record::Resource(Resource::Permanent(value)) = row else {
                        return fail(format!("live row {object:?} holds {row:?}"));
                    };
                    let canonical = obj(
                        Collection::Permanent {
                            project,
                            resource_kind,
                        },
                        object.id,
                    );
                    live.insert(canonical, (**value).clone());
                }
                Collection::PermanentRuns { .. } => match row {
                    Record::PermanentWork(work) => {
                        indexed_runs.insert(key.clone(), *work);
                    }
                    Record::PermanentCleanupRun { run, revision, .. } => {
                        if *key != run_key(run.work)
                            || !run.retiring
                            || *revision == 0
                            || !matches!(obsolete_node(tx, run.work.node()), Ok(false))
                        {
                            return fail(format!("invalid permanent cleanup row {key:?}: {row:?}"));
                        }
                        cleanup_runs.insert(key.clone());
                        run_permits.insert(run.work.permit.id);
                    }
                    _ => return fail(format!("permanent run index {key:?} holds {row:?}")),
                },
                _ => {}
            },
            (RecordKey::PermanentUsage(scope), Record::PermanentUsage(value)) => {
                usages.insert(*scope, *value);
            }
            (RecordKey::PermanentPermit(object, replica), Record::PermanentPermit(permit)) => {
                permits.insert((*object, *replica), *permit);
            }
            (RecordKey::PermanentExecutionFence(id), Record::ExecutionRevision(through)) => {
                fences.push((*id, *through));
            }
            (RecordKey::PermanentFence(node), Record::ExecutionRevision(through)) => {
                if *through > sequence {
                    return fail(format!("fence of {node:?} at {through} passes {sequence}"));
                }
            }
            (RecordKey::AssignmentNode(workload), Record::AssignmentNode(node)) => {
                assignments.insert(*workload, *node);
            }
            (RecordKey::AssignmentRevision(workload), Record::ExecutionRevision(revision)) => {
                revisions.insert(*workload, *revision);
            }
            (RecordKey::PermanentRuns(object), Record::PermanentRuns(runs)) => {
                for run in runs {
                    if run.work.object != *object
                        || !matches!(
                            rows.get(&RecordKey::Subject(Subject::Object(*object))),
                            Some(Record::Resource(Resource::Permanent(_)))
                        )
                        || tracked_runs.insert(run_key(run.work), run.work).is_some()
                    {
                        return fail(format!("invalid tracked run for {object:?}: {run:?}"));
                    }
                    run_permits.insert(run.work.permit.id);
                }
            }
            (
                RecordKey::PermanentUsage(_)
                | RecordKey::PermanentPermit(..)
                | RecordKey::PermanentExecutionFence(_)
                | RecordKey::PermanentFence(_)
                | RecordKey::AssignmentRevision(_)
                | RecordKey::PermanentRuns(_),
                row,
            ) => return fail(format!("{key:?} holds {row:?}")),
            _ => {}
        }
    }
    if indexed_runs != tracked_runs
        || cleanup_runs
            .iter()
            .any(|key| tracked_runs.contains_key(key))
    {
        return fail("the permanent run index differs from the tracked runs".into());
    }
    if let Some(id) = health.iter().find(|id| !run_permits.contains(*id)) {
        return fail(format!(
            "health record for permit {id} names no tracked or cleanup run"
        ));
    }
    if live != resources {
        return fail("the live list differs from the permanent resources".into());
    }
    for (object, history) in histories {
        container::history::check_invariants(history, resources.get(&object))
            .map_err(|error| format!("{object:?}: {error}"))?;
    }
    for (object, span) in &spans {
        if !resources.get(object).is_some_and(|value| {
            let most = match value.spec.kind() {
                PermanentKind::Service => MAX_SERVICE_REPLICAS,
                PermanentKind::Vm => 1,
                PermanentKind::Route => 0,
            };
            *span > value.spec.replica_count() && *span <= most
        }) {
            return fail(format!("{object:?} holds an invalid replica span {span}"));
        }
    }
    let span = |object: &Object, value: &PermanentResource| {
        spans
            .get(object)
            .copied()
            .unwrap_or_else(|| value.spec.replica_count())
    };
    for (object, copies) in &standins {
        // A change has one extra copy, whichever slot it covers. While an
        // extra copy is moving its replacement must have the same settings.
        let mut homes = BTreeSet::new();
        let mut sources = BTreeSet::new();
        let invalid = copies.values().filter(|copy| !copy.retiring).any(|copy| {
            if let Some(source) = copy.replaces {
                !sources.insert(source)
                    || copies.get(&source).is_none_or(|original| {
                        original.replaces.is_some()
                            || original.retiring
                            || (copy.home, copy.reason, copy.generation)
                                != (original.home, original.reason, original.generation)
                    })
            } else {
                !homes.insert(match copy.reason {
                    MoveReason::Drain => Some(copy.home),
                    MoveReason::Change => None,
                })
            }
        });
        if invalid
            || !resources.get(object).is_some_and(|value| {
                copies
                    .keys()
                    .all(|slot| (span(object, value)..MAX_SERVICE_REPLICAS).contains(slot))
            })
        {
            return fail(format!("{object:?} holds invalid extra copies {copies:?}"));
        }
    }
    for (object, rollout) in &rollouts {
        let kept: BTreeSet<_> = rollout
            .kept
            .values()
            .copied()
            .chain(rollout.home_trial.map(|trial| trial.earlier))
            .collect();
        let settings: BTreeSet<_> = rollout.settings.keys().copied().collect();
        // An extra copy that serves can need earlier settings as well.
        let extra: BTreeSet<_> = standins
            .get(object)
            .into_iter()
            .flat_map(BTreeMap::values)
            .map(|copy| copy.generation)
            .collect();
        if !settings.is_superset(&kept)
            || !settings
                .iter()
                .all(|generation| kept.contains(generation) || extra.contains(generation))
            || !resources.get(object).is_some_and(|value| {
                settings
                    .iter()
                    .all(|generation| *generation < value.generation)
                    && rollout.kept.keys().all(|slot| *slot < span(object, value))
                    && rollout
                        .home_trial
                        .is_none_or(|trial| trial.replica < value.spec.replica_count())
            })
        {
            return fail(format!(
                "{object:?} holds invalid earlier settings {rollout:?}"
            ));
        }
    }
    let extra = |object: &Object, slot: u16| {
        standins
            .get(object)
            .is_some_and(|copies| copies.contains_key(&slot))
    };
    let mut expected = BTreeMap::new();
    for (object, value) in &resources {
        let charge = value.spec.with_replica_count(span(object, value)).charge();
        for scope in EphemeralScope::for_project(value.project) {
            let total = expected
                .entry(scope)
                .or_insert_with(EphemeralCapacity::default);
            *total = combine(*total, charge);
        }
    }
    expected.retain(|_, total: &mut EphemeralCapacity| total.count != 0);
    if usages != expected {
        return fail(format!(
            "permanent usage {usages:?} differs from intent {expected:?}"
        ));
    }
    for (object, value) in &resources {
        let count = span(object, value);
        if value.generation == 0 || value.generation > MAX_API_INTEGER {
            return fail(format!("{object:?} has generation {}", value.generation));
        }
        if value
            .observed
            .windows(2)
            .any(|pair| pair[0].replica >= pair[1].replica)
        {
            return fail(format!("{object:?} observations are not ordered by slot"));
        }
        for report in &value.observed {
            if (report.replica >= count && !extra(object, report.replica))
                || report.permit_id == 0
                || report.permit_id > sequence
                || report.generation > value.generation
            {
                return fail(format!("{object:?} keeps an impossible report {report:?}"));
            }
            if permits
                .get(&(*object, report.replica))
                .is_some_and(|permit| permit.id != report.permit_id)
            {
                return fail(format!(
                    "{object:?} report {report:?} names a replaced permit"
                ));
            }
        }
        for replica in (count..=MAX_SERVICE_REPLICAS).filter(|_| !assignments.is_empty()) {
            if !extra(object, replica)
                && assignments.contains_key(&permanent_assignment(*object, replica))
            {
                return fail(format!(
                    "{object:?} retired slot {replica} is still assigned"
                ));
            }
        }
    }
    for object in &tombstones {
        for replica in (0..=MAX_SERVICE_REPLICAS).filter(|_| !assignments.is_empty()) {
            if assignments.contains_key(&permanent_assignment(*object, replica)) {
                return fail(format!(
                    "removed {object:?} slot {replica} is still assigned"
                ));
            }
        }
    }
    let mut ids = BTreeSet::new();
    for ((object, replica), permit) in &permits {
        let Some(value) = resources.get(object) else {
            return fail(format!("permit for missing {object:?}"));
        };
        if (*replica >= span(object, value) && !extra(object, *replica))
            || permit.id == 0
            || permit.id > sequence
            || permit.generation > value.generation
            || !ids.insert(permit.id)
        {
            return fail(format!("{object:?} slot {replica} holds {permit:?}"));
        }
        // What `settled_permits` tells a host rests on this: while a permit a
        // host works on is current, that host has a run row for it.
        let remote = container::progress(&OwnerView::reader(tx), *object, *replica)
            .map_err(|error| format!("{object:?} slot {replica} progress: {error:?}"))?
            .map(|progress| progress.work)
            .filter(|work| work.permit.id == permit.id);
        if let Some(work) = remote {
            if !rows.contains_key(&run_key(work))
                && matches!(obsolete_node(tx, work.node()), Ok(false))
            {
                return fail(format!("current remote permit {work:?} has no run row"));
            }
        }
    }
    for (id, through) in fences {
        if id != through || !ids.contains(&id) {
            return fail(format!("execution fence {id} names no current permit"));
        }
    }
    let assigned: BTreeSet<_> = assignments.keys().copied().collect();
    let revised: BTreeSet<_> = revisions.keys().copied().collect();
    if assigned != revised {
        return fail("assignment index and assignment revisions differ".into());
    }
    for (workload, node) in &assignments {
        let ledger = match rows.get(&RecordKey::CapacityLedger(*node)) {
            Some(Record::CapacityLedger(ledger)) => ledger,
            other => return fail(format!("assignment {workload} names a node with {other:?}")),
        };
        if !ledger.reservations.contains_key(workload) || revisions[workload] > ledger.revision {
            return fail(format!(
                "assignment {workload} at {} is not reserved on {node}",
                revisions[workload]
            ));
        }
    }
    for (key, row) in rows {
        let (
            RecordKey::Subject(Subject::Object(Object {
                collection: Collection::Nodes,
                id,
            })),
            Record::Resource(Resource::Node(node)),
        ) = (key, row)
        else {
            continue;
        };
        if node.cluster.tenancy != NodeTenancy::Shared {
            continue;
        }
        if let Some(Record::CapacityLedger(ledger)) = rows.get(&RecordKey::CapacityLedger(*id)) {
            if let Some(workload) = ledger
                .reservations
                .values()
                .find(|request| crate::cluster::runs_direct(request.role, request.workload_kind))
            {
                return fail(format!(
                    "shared node {id} holds direct reservation {}",
                    workload.workload_id
                ));
            }
        }
    }
    Ok(())
}
