use crate::apply::network::Gate;
use crate::apply::permanent::*;
use crate::apply::*;
pub use canaveral_domain_container::{Health, running};
use canaveral_domain_container::{
    healthy, last_seen, observed, observed_until, probe_check, valid_until,
};

pub(super) fn health(reader: &impl Reader, permit: ReportPermit) -> StorageResult<Health> {
    Ok(super::health(&OwnerView::reader(reader), permit.id)?.unwrap_or_default())
}

fn save(plan: &mut Plan, permit: ReportPermit, health: Health) {
    plan.stage(super::stage_health(permit.id, Some(health)));
}

pub(super) fn track_rollout(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &PermanentResource,
    work: PermanentWork,
    clock: Timestamp,
    running: bool,
) -> StorageResult<Option<Health>> {
    let PermanentConfig::Service(service) = &value.spec.workload else {
        return Ok(None);
    };
    let previous = super::health(&plan.view(reader), work.permit.id)?.unwrap_or_default();
    let mut current = previous;
    current.track_rollout(service, clock, running);
    if current != previous {
        save(plan, work.permit, current);
    }
    Ok(Some(current))
}

pub(in crate::apply) fn require_ready(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    permit: ReportPermit,
) -> Decision<()> {
    let slot = slot_resource(reader, object, value, replica)?;
    let PermanentConfig::Service(service) = &slot.spec.workload else {
        return Ok(());
    };
    if !runs(reader, object)?.get(&permit.id).is_some_and(running)
        || !healthy(
            service,
            &health(reader, permit)?,
            maintenance::clock(reader)?.at,
        )
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    Ok(())
}

/// Call no copy ready on the word of a host that went silent: routes and
/// names have stopped using it by then. The stored state stays, because only
/// its host may change it. The checks of a copy of an earlier generation are
/// no longer known, so only the age of its last report counts. A condition
/// that already says why its host is unsure of the copy says enough, and so
/// does the one of a stop, which names the hosts that are away. This therefore
/// comes before `project_expected_holds`, which leaves such conditions out.
pub(in crate::apply) fn project_silence(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> Decision<()> {
    let now = maintenance::clock(reader)?.at;
    for index in 0..value.observed.len() {
        let report = &value.observed[index];
        let (replica, permit) = (report.replica, report.permit_id);
        let slot = slot_resource(reader, object, value, replica)?;
        let PermanentConfig::Service(service) = &slot.spec.workload else {
            return Ok(());
        };
        if report.state != ReplicaState::Ready {
            continue;
        }
        let service = (report.generation == slot.generation).then_some(service);
        let health = super::health(&OwnerView::reader(reader), permit)?.unwrap_or_default();
        if service.map_or_else(
            || observed(&health, now),
            |service| healthy(service, &health, now),
        ) {
            continue;
        }
        let leaving = service.is_none()
            || value.state == PermanentState::Deleting
            || !super::moves::wanted(reader, object, value, replica)?;
        let seen = last_seen(service, &health);
        value.observed[index].state = ReplicaState::Uncertain;
        let message = Some(refusal_message(replica, permit));
        let explained = value.conditions.iter().any(|condition| {
            (condition.kind == PermanentConditionType::HostUncertain
                && condition.message == message)
                || (leaving && condition.kind == PermanentConditionType::Stopping)
        });
        if !(explained || leaving && in_contact(reader, object, replica, permit, now)?) {
            value.conditions.push(PermanentCondition {
                reason: "execution_unreported".into(),
                message,
                since: (seen > 0).then_some(seen),
                ..PermanentConditionType::HostUncertain.condition()
            });
        }
    }
    Ok(())
}

/// Whether control hears from the host of an execution. While such a host
/// ends one that has to go, it sends nothing that keeps it ready.
fn in_contact(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    permit: Version,
    now: Timestamp,
) -> Decision<bool> {
    let Some(permit) = report_permit(reader, object, replica)?.filter(|held| held.id == permit)
    else {
        return Ok(false);
    };
    match mutation::cluster_view::node_at(reader, permit.node) {
        Ok(host) if host.cluster.state != NodeState::Removed => {
            Ok(network::mesh_admitted(reader, &host, now, Gate::Committed)?)
        }
        Ok(_) | Err(Failure::Rejected(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(in crate::apply) fn observe(
    plan: &mut Plan,
    reader: &impl Reader,
    value: Option<&PermanentResource>,
    work: PermanentWork,
    sample: PermanentObservation,
    repeated: bool,
) -> StorageResult<Option<(bool, bool)>> {
    let now = maintenance::clock(reader)?.at;
    let mut health = health(reader, work.permit)?;
    let service = match value.map(|value| &value.spec.workload) {
        Some(PermanentConfig::Service(service)) => Some(service),
        _ => None,
    };
    let ready = health.observe(service, value.is_some(), sample, now, repeated);
    if ready.is_some() {
        save(plan, work.permit, health);
    }
    Ok(ready)
}

pub(in crate::apply) fn needs_refresh(
    reader: &impl Reader,
    value: &PermanentResource,
    permit: Option<ReportPermit>,
    runs: &[PermanentRun],
) -> StorageResult<bool> {
    let (PermanentConfig::Service(service), Some(permit)) = (&value.spec.workload, permit) else {
        return Ok(false);
    };
    if !value
        .observed
        .iter()
        .any(|entry| entry.permit_id == permit.id && entry.state == ReplicaState::Ready)
    {
        return Ok(false);
    }
    Ok(!runs
        .iter()
        .find(|run| run.work.permit.id == permit.id)
        .is_some_and(running)
        || !healthy(
            service,
            &health(reader, permit)?,
            maintenance::clock(reader)?.at,
        ))
}

pub(in crate::apply) fn report(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
    report: ServiceProbeReport,
) -> Decision<()> {
    let slot = slot_resource(reader, work.object, value, work.replica)?.into_owned();
    let PermanentConfig::Service(service) = &slot.spec.workload else {
        return Err(ErrorCode::InvalidRequest.into());
    };
    let check = probe_check(service, report)?;
    let view = execution(
        reader,
        Identity::Node(work.node()),
        work.object,
        work.replica,
    )?;
    if view.permit != Some(work.permit)
        || !view.runnable
        || !view.runs.iter().any(|run| run.work == work && running(run))
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    let now = maintenance::clock(reader)?.at;
    let mut state = health(reader, work.permit)?;
    let (after, changed) = state.report(service, check, report, now)?;
    save(plan, work.permit, state);
    project_ready(plan, value, work, after, changed)
}

pub(in crate::apply) fn refresh(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut PermanentResource,
    work: PermanentWork,
) -> Decision<()> {
    let view = execution(
        reader,
        Identity::Node(work.node()),
        work.object,
        work.replica,
    )?;
    if view.permit != Some(work.permit) {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    if view.refresh_service_readiness {
        project_ready(plan, value, work, false, false)?;
    }
    Ok(())
}

fn project_ready(
    plan: &mut Plan,
    value: &mut PermanentResource,
    work: PermanentWork,
    ready: bool,
    endpoint_changed: bool,
) -> Decision<()> {
    let state = if ready {
        ReplicaState::Ready
    } else {
        ReplicaState::NotReady
    };
    let Some(report) = value.observed.iter_mut().find(|report| {
        report.permit_id == work.permit.id
            && matches!(report.state, ReplicaState::Ready | ReplicaState::NotReady)
    }) else {
        return Ok(());
    };
    let status_changed = report.state != state;
    if status_changed {
        report.state = state;
        report.sequence = report
            .sequence
            .checked_add(1)
            .filter(|sequence| *sequence <= MAX_API_INTEGER)
            .ok_or(StoreError::Corrupt)?;
    }
    if status_changed || endpoint_changed {
        publish(plan, work.object, value.clone())?;
    }
    Ok(())
}

pub(in crate::apply) fn endpoints(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    consumer: Option<PermanentWork>,
    after: Option<ServiceEndpointCursor>,
    limit: u16,
) -> Decision<View> {
    let Collection::Permanent {
        resource_kind: PermanentKind::Service,
        project,
    } = object.collection
    else {
        return Err(ErrorCode::NotFound.into());
    };
    let limit = page_size(limit)?;
    let Identity::Node(actor) = identity else {
        return Err(ErrorCode::Unauthenticated.into());
    };
    let node = mutation::cluster_view::node_at(reader, actor)?;
    if node.cluster.state != NodeState::Active {
        return Err(ErrorCode::Forbidden.into());
    }
    if !node.cluster.roles.control || consumer.is_some() {
        let work = consumer
            .filter(|work| {
                work.node() == actor && work.object.collection.project() == Some(project)
            })
            .ok_or(ErrorCode::NotFound)?;
        let view = execution(reader, identity, work.object, work.replica)?;
        if view.permit != Some(work.permit) || !view.runnable {
            return Err(ErrorCode::NotFound.into());
        }
    }
    let value = row(reader, object)?;
    let PermanentConfig::Service(service) = &value.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    let now = maintenance::clock(reader)?.at;
    let mut ports: Vec<_> = service
        .containers
        .iter()
        .flat_map(|container| &container.ports)
        .collect();
    ports.sort_by_key(|port| port.port);
    let mut items = Vec::new();
    let mut next_after = None;
    let mut more = false;
    // Lazy, so the page stops reading replicas once it is full and never
    // pays for host eligibility, which endpoints do not carry.
    'replicas: for ready in ready_replicas(reader, object, &value, service.desired_replicas(), now)
    {
        let (replica, work, valid_until) = ready?;
        for port in &ports {
            let cursor = ServiceEndpointCursor {
                replica,
                port: port.port,
            };
            if Some(cursor) <= after {
                continue;
            }
            if items.len() == limit {
                more = true;
                break 'replicas;
            }
            next_after = Some(cursor);
            items.push(ServiceEndpoint {
                service_id: value.id,
                service_name: format!("svc-{}", value.id),
                replica_name: format!("svc-{}-{replica}", value.id),
                port_name: port.name.clone(),
                port: port.port,
                assignment_id: permanent_assignment(object, replica),
                execution: work,
                valid_until,
            });
        }
    }
    Ok(View::ServiceEndpoints(ServiceEndpointPage {
        revision: reader.change_bounds()?.1,
        clock: now,
        next_after: if more { next_after } else { None },
        items,
    }))
}

fn ready_replica(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    now: Timestamp,
) -> Decision<Option<(PermanentWork, Timestamp)>> {
    if !super::moves::wanted(reader, object, value, replica)? {
        return Ok(None);
    }
    let Some(permit) = report_permit(reader, object, replica)? else {
        return Ok(None);
    };
    match mutation::cluster_view::node_at(reader, permit.node) {
        Ok(_) => {}
        Err(Failure::Rejected(_)) => return Ok(None),
        Err(error) => return Err(error),
    }
    let view = execution(reader, Identity::Node(permit.node), object, replica)?;
    let work = PermanentWork {
        object,
        replica,
        permit,
    };
    if !view.runnable
        || view.volumes.access != VolumeAccess::Ready
        || !view.runs.iter().any(|run| run.work == work && running(run))
        || !value
            .observed
            .iter()
            .any(|report| report.permit_id == permit.id && report.state == ReplicaState::Ready)
    {
        return Ok(None);
    }
    let health = health(reader, permit)?;
    let until = match &view.resource.spec.workload {
        PermanentConfig::Service(service) => valid_until(service, &health, now),
        // Nothing asks a machine whether it is well. It counts while it runs.
        PermanentConfig::Vm(_) => observed_until(&health, now),
        PermanentConfig::Route(_) => return Err(StoreError::Corrupt.into()),
    };
    Ok(until.map(|until| (work, until)))
}

/// One ready replica of a service or a virtual machine, as Container publishes
/// it to its readers.
///
/// `host_eligible` says whether the replica's host may still serve the
/// service's project, so readers need not judge the host themselves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) struct ReadyReplica {
    pub replica: u16,
    pub work: PermanentWork,
    pub valid_until: Timestamp,
    pub host_eligible: bool,
}

/// The ready replica in `replica` of the service or virtual machine `object`,
/// if it is ready at `now`.
pub(in crate::apply) fn ready(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    now: Timestamp,
) -> Decision<Option<ReadyReplica>> {
    let value = row(reader, object)?;
    ready_in(reader, object, replica, &value, now)
}

/// Every ready replica of the service `object`, in replica order. A service
/// holds at most `MAX_SERVICE_REPLICAS` replicas, which bounds the set.
pub(in crate::apply) fn ready_set(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    now: Timestamp,
) -> Decision<Vec<ReadyReplica>> {
    let PermanentConfig::Service(service) = &value.spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    ready_replicas(reader, object, value, service.desired_replicas(), now)
        .map(|ready| {
            let (replica, work, valid_until) = ready?;
            with_host(reader, object, replica, work, valid_until)
        })
        .collect()
}

/// The ready replicas of `service`, in replica order and without host
/// eligibility. Lazy: a reader that stops early reads no further replicas.
fn ready_replicas<'a, R: Reader>(
    reader: &'a R,
    object: Object,
    value: &'a PermanentResource,
    slots: u16,
    now: Timestamp,
) -> impl Iterator<Item = Decision<(u16, PermanentWork, Timestamp)>> + 'a {
    let (standins, failed) = match super::moves::standin_slots(reader, object) {
        Ok(slots) => (slots, None),
        Err(error) => (Vec::new(), Some(Err(error.into()))),
    };
    let slots = (0..slots).chain(standins);
    failed.into_iter().chain(slots.filter_map(move |replica| {
        ready_replica(reader, object, replica, value, now)
            .map(|ready| ready.map(|(work, valid_until)| (replica, work, valid_until)))
            .transpose()
    }))
}

pub(in crate::apply) fn ready_in(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    value: &PermanentResource,
    now: Timestamp,
) -> Decision<Option<ReadyReplica>> {
    if !matches!(
        value.spec.kind(),
        PermanentKind::Service | PermanentKind::Vm
    ) {
        return Err(StoreError::Corrupt.into());
    }
    let Some((work, valid_until)) = ready_replica(reader, object, replica, value, now)? else {
        return Ok(None);
    };
    with_host(reader, object, replica, work, valid_until).map(Some)
}

fn with_host(
    reader: &impl Reader,
    object: Object,
    replica: u16,
    work: PermanentWork,
    valid_until: Timestamp,
) -> Decision<ReadyReplica> {
    let project = object.collection.project().ok_or(StoreError::Corrupt)?;
    // ready_replica has already accepted this node as current.
    let Collection::Permanent { resource_kind, .. } = object.collection else {
        return Err(StoreError::Corrupt.into());
    };
    let host_eligible = super::placement::keeps_kind(
        &mutation::cluster_view::node_at(reader, work.node())?,
        project,
        resource_kind,
    );
    Ok(ReadyReplica {
        replica,
        work,
        valid_until,
        host_eligible,
    })
}
