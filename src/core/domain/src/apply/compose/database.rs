//! A database with a server is three records of three owners: Storage's
//! database and volume, and Container's service. One command changes them
//! together, so none of them exists without the others.

use super::*;
use crate::apply::{
    container::placement::supported, ports::ClusterReservations, storage::database as records,
};
use crate::{DatabaseLaunch, DatabaseStart, DatabaseStatus, ServiceImages};
use canaveral_domain_cluster::{explain_node, PlacementDecision, PlacementNode};
use canaveral_domain_container::eligible;

fn service_object(project: ProjectScope, id: Uuid) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id,
    )
}

fn server_spec(
    database: &DatabaseSpec,
    id: Uuid,
    server: &DatabaseServer,
    launch: &DatabaseLaunch,
    architecture: &str,
) -> PermanentSpec {
    PermanentSpec {
        schema_version: 1,
        name: service_name(&database.name),
        workload: PermanentConfig::Service(launch.service(
            architecture,
            id,
            server.cpu_millicores,
            server.memory_bytes,
            server.size_bytes,
        )),
    }
}

/// An application often shares its database's name, and two services with one
/// name leave both without it.
fn service_name(database: &str) -> String {
    format!("{database}-db")
}

/// The node that gets the data: one that can run the server and hold the
/// volume now. The node with the fewest volumes wins, then the lowest ID.
/// The data never moves by itself, so this is decided once.
fn choose_node(
    reader: &impl Reader,
    project: ProjectScope,
    id: Uuid,
    spec: &DatabaseSpec,
    server: &DatabaseServer,
    launch: &DatabaseLaunch,
) -> Decision<Node> {
    let cluster = ClusterReservations::reading(reader);
    let mut best: Option<(usize, Node)> = None;
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Nodes, after, 128)?;
        if page.is_empty() {
            break;
        }
        for (index, record) in page {
            after = Some(index.id);
            let Record::Resource(Resource::Node(node)) = record else {
                continue;
            };
            let architecture = &node.inventory.architecture;
            if server.node_id.is_some_and(|wanted| wanted != node.id)
                || !eligible(&node, project)
                || launch.image_for(architecture).is_none()
                || cluster.volume_host(&node, project.organisation_id).is_err()
                || cluster.probe_volume(&node, server.size_bytes)?.is_none()
            {
                continue;
            }
            let request = server_spec(spec, id, server, launch, architecture);
            // Earlier software would not know that this is a database.
            if !supported(&node, &request) {
                continue;
            }
            let request = request
                .placement_for(project, &node)
                .ok_or(StoreError::Corrupt)?;
            let ledger = cluster.ledger(node.id)?.ledger;
            let fits = explain_node(
                &request,
                PlacementNode {
                    node: &node,
                    ledger: &ledger,
                },
            );
            let volumes = ledger.volume_copies.len();
            if matches!(fits.decision, PlacementDecision::Place { .. })
                && best.as_ref().is_none_or(|(fewest, _)| volumes < *fewest)
            {
                best = Some((volumes, node));
            }
        }
    }
    best.map(|(_, node)| node)
        .ok_or_else(|| ErrorCode::NoEligibleNode.into())
}

/// Stages start number `start` of the server and pins its image.
fn launch_server(
    reader: &impl Reader,
    object: Object,
    database: &DatabaseSpec,
    server: &DatabaseServer,
    launch: &DatabaseLaunch,
    node: &Node,
    start: u64,
) -> Decision<(Uuid, Plan)> {
    let project = project_of(object)?;
    let architecture = &node.inventory.architecture;
    let image = launch
        .image_for(architecture)
        .ok_or(ErrorCode::NoEligibleNode)?;
    let id = database_service_id(object, start);
    let service = service_object(project, id);
    let mut plan = permanent::create_engine(
        reader,
        &environment::Quota,
        project,
        service,
        server_spec(database, object.id, server, launch, architecture),
    )?;
    storage::pin_images(
        &mut plan,
        service,
        1,
        ServiceImages::from([(launch.image.key(), image.clone())]),
    );
    Ok((id, plan))
}

fn project_of(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::Databases { project } => Ok(project),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

fn check_server(spec: &DatabaseSpec, server: &DatabaseServer) -> Decision<()> {
    if !server.valid()
        || spec.engine != DatabaseEngine::Postgresql
        || spec.name.len() > MAX_SERVED_DATABASE_NAME
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

pub(in crate::apply) fn create(
    reader: &impl Reader,
    object: Object,
    spec: &DatabaseSpec,
    launch: &DatabaseLaunch,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let server = spec.server.ok_or(ErrorCode::InvalidRequest)?;
    check_server(spec, &server)?;
    let (runtime, parts) = first_start(reader, object, project, spec, &server, launch)?;
    let mut plan = Plan::new(Applied::Empty);
    let record = records::create(reader, object, spec, Some(runtime))?;
    plan.outcome = record.outcome.clone();
    plan.absorb(Owner::Storage, record);
    for (owner, part) in parts {
        plan.absorb(owner, part);
    }
    Ok(plan)
}

/// Stages the volume and the first service of a database.
fn first_start(
    reader: &impl Reader,
    object: Object,
    project: ProjectScope,
    spec: &DatabaseSpec,
    server: &DatabaseServer,
    launch: &DatabaseLaunch,
) -> Decision<(DatabaseRuntime, [(Owner, Plan); 2])> {
    let node = choose_node(reader, project, object.id, spec, server, launch)?;
    let volume = storage::create_data(
        reader,
        volume_object(project, object.id),
        server.size_bytes,
        node.id,
    )?;
    let (service_id, service) = launch_server(reader, object, spec, server, launch, &node, 1)?;
    Ok((
        DatabaseRuntime {
            state: DatabaseState::Running,
            node_id: node.id,
            service_id,
            starts: 1,
            engine_version: launch.engine_version.clone(),
        },
        [(Owner::Storage, volume), (Owner::Container, service)],
    ))
}

fn conflict(database: &Database) -> Plan {
    Plan::new(Applied::PermanentVersionConflict {
        version: database.version,
    })
}

/// Combines a database's changed record with the parts it changes.
fn change(object: Object, database: Database, parts: Vec<(Owner, Plan)>) -> Decision<Plan> {
    let mut plan = Plan::new(Applied::Empty);
    let record = records::publish(object, database)?;
    plan.outcome = record.outcome.clone();
    plan.absorb(Owner::Storage, record);
    for (owner, part) in parts {
        plan.absorb(owner, part);
    }
    Ok(plan)
}

pub(in crate::apply) fn set_running(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    start: Option<&DatabaseStart>,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let mut database = records::row(reader, object)?;
    if expected.ok_or(ErrorCode::PreconditionRequired)? != database.version {
        return Ok(conflict(&database));
    }
    let unchanged = |database| {
        Ok(Plan::new(Applied::Resource(Resource::Database(Box::new(
            database,
        )))))
    };
    let Some(mut runtime) = database.runtime.clone() else {
        // A database from before Canaveral ran servers gets one now.
        let Some(start) = start else {
            return unchanged(database);
        };
        let server = *database.spec.server.get_or_insert(start.server);
        check_server(&database.spec, &server)?;
        let (runtime, parts) = first_start(
            reader,
            object,
            project,
            &database.spec,
            &server,
            &start.launch,
        )?;
        database.runtime = Some(runtime);
        return change(object, database, parts.into());
    };
    let service = service_object(project, runtime.service_id);
    match (runtime.state, start) {
        (DatabaseState::Deleting, _) => Err(ErrorCode::PermanentBusy.into()),
        (DatabaseState::Running, Some(_)) | (DatabaseState::Stopped, None) => unchanged(database),
        (DatabaseState::Running, None) => {
            let retired = permanent::retire_engine(reader, service)?;
            runtime.state = DatabaseState::Stopped;
            database.runtime = Some(runtime);
            let parts = retired.map(|plan| (Owner::Container, plan));
            change(object, database, parts.into_iter().collect())
        }
        (DatabaseState::Stopped, Some(start)) => {
            // Two servers must never share one data directory.
            if permanent::engine_service(reader, service)?.is_some() {
                return Err(ErrorCode::PermanentBusy.into());
            }
            let Some(Resource::Node(node)) = resource(
                reader,
                Subject::Object(obj(Collection::Nodes, runtime.node_id)),
            )?
            else {
                return Err(ErrorCode::NoEligibleNode.into());
            };
            let server = database.spec.server.ok_or(StoreError::Corrupt)?;
            runtime.starts = runtime.starts.checked_add(1).ok_or(StoreError::Corrupt)?;
            let (service_id, plan) = launch_server(
                reader,
                object,
                &database.spec,
                &server,
                &start.launch,
                &node,
                runtime.starts,
            )?;
            runtime.state = DatabaseState::Running;
            runtime.service_id = service_id;
            runtime
                .engine_version
                .clone_from(&start.launch.engine_version);
            database.runtime = Some(runtime);
            change(object, database, vec![(Owner::Container, plan)])
        }
    }
}

/// Deletes a database that no application uses. The service leaves first,
/// then the data, then the record.
pub(in crate::apply) fn delete(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    at: Timestamp,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let mut database = records::row(reader, object)?;
    if expected.ok_or(ErrorCode::PreconditionRequired)? != database.version {
        return Ok(conflict(&database));
    }
    if database.service_id.is_some() {
        return Err(ErrorCode::ParentNotEmpty.into());
    }
    let mut plan = Plan::new(Applied::Empty);
    let Some(mut runtime) = database.runtime.clone() else {
        let mut record = Plan::new(Applied::Empty);
        records::remove(&mut record, object, &database)?;
        plan.absorb(Owner::Storage, record);
        return Ok(plan);
    };
    let service = service_object(project, runtime.service_id);
    if let Some(retired) = permanent::retire_engine(reader, service)? {
        runtime.state = DatabaseState::Deleting;
        database.runtime = Some(runtime);
        return change(object, database, vec![(Owner::Container, retired)]);
    }
    // The volume may go at once and take the record with it, so the changed
    // record is staged first.
    runtime.state = DatabaseState::Deleting;
    database.runtime = Some(runtime);
    let volume = storage::delete_data(reader, volume_object(project, object.id), at)?;
    let gone = removes(&volume, object);
    let mut plan = if gone {
        plan
    } else {
        change(object, database, Vec::new())?
    };
    plan.absorb(Owner::Storage, volume);
    Ok(plan)
}

fn removes(plan: &Plan, object: Object) -> bool {
    let key = RecordKey::Subject(Subject::Object(object));
    plan.writes
        .iter()
        .any(|(written, record)| *written == key && matches!(record, Record::Tombstone))
}

/// Continues a deletion once the server of the database is gone for good.
/// The removal waits while the volume is still attached.
pub(in crate::apply) fn confirm_removal(
    reader: &impl Reader,
    object: Object,
    at: Timestamp,
    mut plan: Plan,
) -> Decision<Plan> {
    let Collection::Permanent { project, .. } = object.collection else {
        return Ok(plan);
    };
    let Some(value) = permanent::engine_service(reader, object)? else {
        return Ok(plan);
    };
    if !matches!(&value.spec.workload, PermanentConfig::Service(service)
        if service.engine.is_some())
    {
        return Ok(plan);
    }
    for volume in value.spec.volume_ids() {
        let deleting = records::of_data(reader, project, volume)?.is_some_and(|database| {
            database.runtime.is_some_and(|runtime| {
                runtime.state == DatabaseState::Deleting && runtime.service_id == object.id
            })
        });
        if deleting {
            let data = storage::delete_data(reader, volume_object(project, volume), at)?;
            plan.absorb(Owner::Storage, data);
        }
    }
    Ok(plan)
}

/// What the database does now, from the committed state of its parts.
pub(in crate::apply) fn status(
    reader: &impl Reader,
    object: Object,
    database: &Database,
) -> Decision<DatabaseStatus> {
    use DatabasePhase as Phase;
    let plain = |phase| DatabaseStatus {
        phase,
        reason: None,
        address: None,
    };
    let Some(runtime) = &database.runtime else {
        return Ok(plain(Phase::Declared));
    };
    let project = project_of(object)?;
    let id = service_object(project, runtime.service_id);
    let Some(mut service) = permanent::engine_service(reader, id)? else {
        return Ok(plain(match runtime.state {
            DatabaseState::Deleting => Phase::Deleting,
            DatabaseState::Running | DatabaseState::Stopped => Phase::Stopped,
        }));
    };
    let phase = match runtime.state {
        DatabaseState::Deleting => Phase::Deleting,
        DatabaseState::Stopped => Phase::Stopping,
        DatabaseState::Running => match service
            .observed
            .iter()
            .find(|report| report.generation == service.generation)
            .map(|report| report.state)
        {
            Some(ReplicaState::Ready) => Phase::Running,
            Some(ReplicaState::NotReady | ReplicaState::Stopped | ReplicaState::Uncertain) => {
                Phase::NotReady
            }
            Some(ReplicaState::Starting) | None => Phase::Starting,
        },
    };
    container::placement::project_status(
        reader,
        &environment::Quota,
        &environment::Holds,
        id,
        &mut service,
    )?;
    // The most specific condition is projected last.
    let reason = (phase != Phase::Running)
        .then(|| {
            service
                .conditions
                .last()
                .map(|condition| condition.reason.clone())
        })
        .flatten();
    Ok(DatabaseStatus {
        phase,
        reason,
        address: (runtime.state == DatabaseState::Running)
            .then(|| format!("{}.cvl", service_name(&database.spec.name))),
    })
}
