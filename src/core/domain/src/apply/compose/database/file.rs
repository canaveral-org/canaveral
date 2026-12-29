//! A SQLite database is a folder of one service: a volume with the database's
//! own ID, made for the first connection so that it lies where the service can
//! run. A volume has one writer, so the service keeps one copy.

use super::*;
use crate::{DatabaseData, NodeState, ServiceSpec, ServiceVolumeRef, DATABASE_FOLDER};
use container::placement::{fits_when_empty, placed_on, project_status};

fn service_of(spec: &mut PermanentSpec) -> Decision<&mut ServiceSpec> {
    match &mut spec.workload {
        PermanentConfig::Service(service) => Ok(service),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The container that has the folder, and where.
fn mounted(service: &ServiceSpec, volume_id: Uuid) -> Option<(String, Option<String>)> {
    service.containers.iter().find_map(|container| {
        let volume = container.volumes.iter().find(|v| v.id == volume_id)?;
        Some((container.name.clone(), volume.destination.clone()))
    })
}

fn unmount(service: &mut ServiceSpec, volume_id: Uuid) {
    for container in &mut service.containers {
        container.volumes.retain(|volume| volume.id != volume_id);
    }
}

/// Gives `service` the folder. What the caller leaves out stays as it is.
fn mount(service: &mut ServiceSpec, volume_id: Uuid, wanted: &DatabaseMount) -> Decision<()> {
    let current = mounted(service, volume_id);
    let (container, path) = current.clone().unzip();
    let path = wanted
        .path
        .clone()
        .or(path.flatten())
        .unwrap_or_else(|| DATABASE_FOLDER.into());
    let container = wanted
        .container
        .clone()
        .or(container)
        .or_else(|| service.containers.first().map(|first| first.name.clone()))
        .ok_or(ErrorCode::InvalidRequest)?;
    if current == Some((container.clone(), Some(path.clone()))) {
        return Ok(());
    }
    unmount(service, volume_id);
    let container = service
        .containers
        .iter_mut()
        .find(|member| member.name == container)
        .ok_or(ErrorCode::InvalidRequest)?;
    // Another volume of this container has the path already.
    if container
        .volumes
        .iter()
        .any(|volume| volume.destination.as_ref() == Some(&path))
    {
        return Err(ErrorCode::AlreadyExists.into());
    }
    container.volumes.push(ServiceVolumeRef {
        id: volume_id,
        destination: Some(path),
    });
    Ok(())
}

pub(super) fn bind(
    reader: &impl Reader,
    object: Object,
    mut database: Database,
    service_id: Option<Uuid>,
    wanted: Option<&DatabaseMount>,
    change_of_service: ServiceChange,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let quota = &environment::Quota;
    let previous = database.service_id;
    let mut link = Plan::new(Applied::Empty);
    records::connect(&mut link, reader, &mut database, service_id)?;
    let mut parts = Vec::new();
    if let Some(id) = previous.filter(|_| previous != service_id) {
        let service = service_object(project, id);
        let mut spec = permanent::row(reader, service)?.spec;
        unmount(service_of(&mut spec)?, object.id);
        let left = permanent::edit_mounts(reader, quota, service, spec, change_of_service.clone())?;
        parts.extend(left.map(|plan| (Owner::Container, plan)));
    }
    if let Some(id) = service_id {
        let service = service_object(project, id);
        let mut value = permanent::row(reader, service)?;
        let wanted = wanted.cloned().unwrap_or_default();
        mount(service_of(&mut value.spec)?, object.id, &wanted)?;
        // Too many copies is the reason to give, before any about nodes.
        value.spec.validate()?;
        let spec = value.spec.clone();
        if let Some(data) = database.data {
            check_node(reader, service, &value, object.id, data.node_id)?;
        } else {
            let file = *database.spec.file.get_or_insert(wanted.file);
            if !file.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let node_id = first_node(reader, service, &value, object.id, file.size_bytes)?;
            let data = volume_object(project, object.id);
            let volume = storage::create_data(reader, data, file.size_bytes, node_id)?;
            parts.push((Owner::Storage, volume));
            database.data = Some(DatabaseData {
                node_id,
                deleting: false,
            });
        }
        let joined = permanent::edit_mounts(reader, quota, service, spec, change_of_service)?;
        parts.extend(joined.map(|plan| (Owner::Container, plan)));
    }
    if parts.is_empty() && previous == service_id {
        return Ok(unchanged(database));
    }
    parts.push((Owner::Storage, link));
    change(object, database, parts)
}

/// The node that holds the other volumes of a service, if it has any.
fn neighbours(
    reader: &impl Reader,
    value: &PermanentResource,
    volume_id: Uuid,
) -> Decision<Option<Uuid>> {
    let mut others = value.spec.volume_ids();
    others.remove(&volume_id);
    storage::home(reader, value.project, &others)
}

/// The folder never moves by itself, so the service has to run where it is.
/// Whether the node has room now is left to placement.
fn check_node(
    reader: &impl Reader,
    service: Object,
    value: &PermanentResource,
    volume_id: Uuid,
    node_id: Uuid,
) -> Decision<()> {
    if value.spec == permanent::row(reader, service)?.spec {
        return Ok(());
    }
    let node = node(reader, node_id)?.ok_or(ErrorCode::NoEligibleNode)?;
    let elsewhere = neighbours(reader, value, volume_id)?.is_some_and(|other| other != node_id);
    if elsewhere || !runs(&node, value)? {
        return Err(ErrorCode::NoEligibleNode.into());
    }
    Ok(())
}

/// Whether `node` could run the service with nothing else on it.
fn runs(node: &Node, value: &PermanentResource) -> Decision<bool> {
    Ok(eligible(node, value.project)
        && supported(node, &value.spec, true)
        && fits_when_empty(value, node)?)
}

/// The node of the first connection. A service stays where it runs when the
/// folder fits there; its own room there is already set aside.
fn first_node(
    reader: &impl Reader,
    service: Object,
    value: &PermanentResource,
    volume_id: Uuid,
    size_bytes: u64,
) -> Decision<Uuid> {
    let wanted = neighbours(reader, value, volume_id)?;
    let cluster = ClusterReservations::reading(reader);
    if let Some(id) = placed_on(reader, service, 0)?.filter(|id| wanted.is_none_or(|w| w == *id)) {
        if let Some(node) = node(reader, id)? {
            if runs(&node, value)?
                && cluster
                    .volume_host(&node, value.project.organisation_id)
                    .is_ok()
                && cluster.probe_volume(&node, size_bytes)?.is_some()
            {
                return Ok(id);
            }
        }
    }
    let spec = |_: &Node| Some(value.spec.clone());
    Ok(choose_node(reader, value.project, size_bytes, wanted, spec)?.id)
}

fn node(reader: &impl Reader, id: Uuid) -> StorageResult<Option<Node>> {
    let object = Subject::Object(obj(Collection::Nodes, id));
    Ok(match reader.get(&RecordKey::Subject(object))? {
        Some(Record::Resource(Resource::Node(node))) => Some(node),
        _ => None,
    })
}

/// Deletes the data of a database that no service uses. The record leaves
/// with the data, which waits until the last copy of a service let go of it.
pub(super) fn delete(
    reader: &impl Reader,
    object: Object,
    mut database: Database,
    data: DatabaseData,
    at: Timestamp,
) -> Decision<Plan> {
    if data.deleting {
        return Ok(unchanged(database));
    }
    let volume = volume_object(project_of(object)?, object.id);
    storage::snapshots::ensure_idle(reader, volume)?;
    let removed = storage::delete_data(reader, volume, at)?;
    if removed.outcome == Applied::Empty {
        // No node had it yet, so the record is gone too.
        let mut plan = Plan::new(Applied::Empty);
        plan.absorb(Owner::Storage, removed);
        return Ok(plan);
    }
    database.data = Some(DatabaseData {
        deleting: true,
        ..data
    });
    change(object, database, vec![(Owner::Storage, removed)])
}

pub(super) fn status(
    reader: &impl Reader,
    object: Object,
    database: &Database,
    data: DatabaseData,
) -> Decision<DatabaseStatus> {
    use DatabasePhase as Phase;
    use VolumeCondition as Wait;
    let project = project_of(object)?;
    let mut status = DatabaseStatus {
        phase: Phase::Ready,
        reason: None,
        address: None,
        path: None,
    };
    let mut contact = true;
    if let Some(id) = database.service_id {
        let service = service_object(project, id);
        let mut value = permanent::row(reader, service)?;
        status.path = mounted(service_of(&mut value.spec)?, object.id).and_then(|(_, path)| path);
        project_status(
            reader,
            &environment::Quota,
            &environment::Holds,
            service,
            &mut value,
        )?;
        contact = !value
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::VolumeNotReady);
    }
    let volume = volume_object(project, object.id);
    let conditions = storage::data_conditions(reader, volume)?.unwrap_or_default();
    let has = |wait| conditions.contains(&wait);
    let gone =
        node(reader, data.node_id)?.is_none_or(|node| node.cluster.state == NodeState::Removed);
    let (phase, reason) = if data.deleting {
        (Phase::Deleting, None)
    } else if gone {
        (Phase::NotReady, Some("host_removed"))
    } else if conditions.is_empty() && contact {
        (Phase::Ready, None)
    } else if has(Wait::DeletionPending) {
        // An operator gave up the only copy.
        (Phase::NotReady, Some("data_discarded"))
    } else if has(Wait::StaleCopy) {
        (Phase::NotReady, Some("stale_copy"))
    } else if has(Wait::EngineRefused) {
        (Phase::NotReady, Some("engine_refused"))
    } else if has(Wait::DetachUnconfirmed) {
        (Phase::NotReady, Some("detach_unconfirmed"))
    } else if has(Wait::Unavailable) || !contact {
        (Phase::NotReady, Some("volume_not_ready"))
    } else if has(Wait::AllocationPending) || has(Wait::ProvisionPending) {
        (Phase::Starting, None)
    } else {
        (Phase::Ready, None)
    };
    status.phase = phase;
    status.reason = reason.map(Into::into);
    Ok(status)
}
