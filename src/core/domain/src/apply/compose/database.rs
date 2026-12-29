//! A database with a server is three records of three owners: Storage's
//! database and volume, and Container's service. One command changes them
//! together, so none of them exists without the others.

use super::*;
use crate::apply::{
    container::placement::supported, ports::ClusterReservations, storage::database as records,
};
use crate::{
    DatabaseCredentials, DatabaseLaunch, DatabaseLogin, DatabaseStart, DatabaseStatus,
    ServiceImages,
};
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
    verifier: Option<&str>,
) -> PermanentSpec {
    let mut service = launch.service(
        architecture,
        id,
        server.cpu_millicores,
        server.memory_bytes,
        server.size_bytes,
    );
    if let Some(verifier) = verifier {
        process(&mut service).push(verifier.to_owned());
    }
    PermanentSpec {
        schema_version: 1,
        name: database_service_name(&database.name),
        workload: PermanentConfig::Service(service),
    }
}

/// The process of a server: the recipe's own arguments, the memory and the
/// volume size in bytes and, while an application is connected, the verifier
/// of its password.
fn process(service: &mut ServiceSpec) -> &mut Vec<String> {
    service.containers[0].command.get_or_insert_default()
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
            let request = server_spec(spec, id, server, launch, architecture, None);
            // Earlier software would not know that this is a database.
            if !supported(&node, &request, true) {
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

/// The image of a server on a host of `architecture`, already pinned.
fn server_images(launch: &DatabaseLaunch, architecture: &str) -> Decision<ServiceImages> {
    let image = launch
        .image_for(architecture)
        .ok_or(ErrorCode::NoEligibleNode)?;
    Ok(ServiceImages::from([(launch.image.key(), image.clone())]))
}

/// The images that `service` runs now. They start again after a change that is
/// not about them, also without a registry.
fn current_images(reader: &impl Reader, service: Object) -> Decision<Option<ServiceImages>> {
    let generation = permanent::row(reader, service)?.generation;
    Ok(storage::pinned_images(reader, service, generation)?)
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

/// Stages the volume and the service of a database.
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
    let architecture = &node.inventory.architecture;
    let service_id = database_service_id(object);
    let id = service_object(project, service_id);
    let mut service = permanent::create_engine(
        reader,
        &environment::Quota,
        project,
        id,
        server_spec(spec, object.id, server, launch, architecture, None),
    )?;
    storage::pin_images(&mut service, id, 1, server_images(launch, architecture)?);
    Ok((
        DatabaseRuntime {
            state: DatabaseState::Running,
            node_id: node.id,
            service_id,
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
    if runtime.state == DatabaseState::Deleting {
        return Err(ErrorCode::PermanentBusy.into());
    }
    let id = service_object(project, runtime.service_id);
    let mut spec = permanent::row(reader, id)?.spec;
    let PermanentConfig::Service(service) = &mut spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    let images = match (runtime.state, start) {
        (DatabaseState::Running, Some(_)) | (DatabaseState::Stopped, None) => {
            return unchanged(database);
        }
        (_, None) => {
            service.stopped = true;
            runtime.state = DatabaseState::Stopped;
            None
        }
        // A start takes the recipe of today, which may be newer.
        (_, Some(DatabaseStart { launch, .. })) => {
            let server = database.spec.server.ok_or(StoreError::Corrupt)?;
            let architecture = service.architecture.clone();
            let verifier = database
                .login
                .is_some()
                .then(|| process(service).last().cloned())
                .flatten();
            spec = server_spec(
                &database.spec,
                object.id,
                &server,
                launch,
                &architecture,
                verifier.as_deref(),
            );
            runtime.state = DatabaseState::Running;
            runtime.engine_version.clone_from(&launch.engine_version);
            Some(server_images(launch, &architecture)?)
        }
    };
    let edited = permanent::edit_engine(reader, &environment::Quota, id, spec, images)?;
    database.runtime = Some(runtime);
    change(object, database, vec![(Owner::Container, edited)])
}

/// `SCRAM-SHA-256$<iterations>:<salt>$<stored key>:<server key>`. The server
/// puts it in a statement, so nothing else may pass.
fn verifier_valid(verifier: &str) -> bool {
    verifier.len() <= 256
        && verifier.strip_prefix("SCRAM-SHA-256$").is_some_and(|rest| {
            rest.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=$:".contains(&byte))
        })
}

/// Gives a database to an application, or takes it away. An application that
/// gets a database with a server also gets a login of its own: two new
/// secrets, which it and nobody else reads when it starts. The one before it
/// loses its login in the same step.
pub(in crate::apply) fn bind(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    service_id: Option<Uuid>,
    credentials: Option<&DatabaseCredentials>,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let before = records::row(reader, object)?;
    let login = match credentials {
        None => None,
        Some(new)
            if service_id.is_some()
                && before.runtime.is_some()
                && verifier_valid(&new.verifier)
                && new.password.id != new.url.id =>
        {
            Some(DatabaseLogin {
                user: new.user.clone(),
                database: new.database.clone(),
                password_secret_id: new.password.id,
                url_secret_id: new.url.id,
            })
        }
        Some(_) => return Err(ErrorCode::InvalidRequest.into()),
    };
    let record = records::bind(reader, object, expected, service_id, |database| {
        database.login.clone_from(&login);
        if let (Some(runtime), Some(new)) = (&mut database.runtime, credentials) {
            runtime
                .engine_version
                .clone_from(&new.launch.engine_version);
        }
    })?;
    let mut plan = Plan::new(Applied::Empty);
    plan.outcome = record.outcome.clone();
    let changed = !record.writes.is_empty();
    plan.absorb(Owner::Storage, record);
    if !changed || (login.is_none() && before.login.is_none()) {
        return Ok(plan);
    }
    let runtime = before.runtime.as_ref().ok_or(StoreError::Corrupt)?;
    let old = before.login.as_ref().map(DatabaseLogin::secrets);
    let old = old.as_ref().map_or(&[][..], |ids| &ids[..]);
    let app = |id| service_object(project, id);
    let new = credentials.map_or(Vec::new(), |new| {
        let name = database_login_name(&before.spec.name);
        vec![
            (format!("{name}-password"), &new.password),
            (format!("{name}-url"), &new.url),
        ]
    });
    let exchanged = secrets::exchange(reader, project, before.service_id, old, &new)?;
    plan.absorb(Owner::Storage, exchanged);

    let server = app(runtime.service_id);
    let mut spec = permanent::row(reader, server)?.spec;
    let PermanentConfig::Service(service) = &mut spec.workload else {
        return Err(StoreError::Corrupt.into());
    };
    let images = match credentials {
        Some(new) => {
            let size = before.spec.server.ok_or(StoreError::Corrupt)?;
            let (architecture, stopped) = (service.architecture.clone(), service.stopped);
            spec = server_spec(
                &before.spec,
                object.id,
                &size,
                &new.launch,
                &architecture,
                Some(&new.verifier),
            );
            if let PermanentConfig::Service(service) = &mut spec.workload {
                service.stopped = stopped;
            }
            Some(server_images(&new.launch, &architecture)?)
        }
        // The next start takes the login away from the server.
        None => {
            process(service).pop();
            current_images(reader, server)?
        }
    };
    let edited = permanent::edit_engine(reader, &environment::Quota, server, spec, images)?;
    plan.absorb(Owner::Container, edited);

    let none: &[Uuid] = &[];
    let next = login.as_ref().map(DatabaseLogin::secrets);
    let next = next.as_ref().map_or(none, |ids| &ids[..]);
    for (service, remove, add) in [(before.service_id, old, none), (service_id, none, next)] {
        let Some(service) = service.map(app).filter(|_| remove != add) else {
            continue;
        };
        let mut spec = permanent::row(reader, service)?.spec;
        spec.change_secrets(remove, add);
        let images = current_images(reader, service)?;
        let edited = permanent::edit_engine(reader, &environment::Quota, service, spec, images)?;
        plan.absorb(Owner::Container, edited);
    }
    Ok(plan)
}

/// Deletes a database that no application uses. The service leaves first,
/// then the data, then the record.
pub(in crate::apply) fn delete(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
) -> Decision<Plan> {
    let project = project_of(object)?;
    let mut database = records::row(reader, object)?;
    if expected.ok_or(ErrorCode::PreconditionRequired)? != database.version {
        return Ok(conflict(&database));
    }
    if database.service_id.is_some() {
        return Err(ErrorCode::ParentNotEmpty.into());
    }
    let Some(mut runtime) = database.runtime.clone() else {
        let mut plan = Plan::new(Applied::Empty);
        let mut record = Plan::new(Applied::Empty);
        records::remove(&mut record, object, &database)?;
        plan.absorb(Owner::Storage, record);
        return Ok(plan);
    };
    storage::snapshots::ensure_idle(reader, volume_object(project, object.id))?;
    let service = service_object(project, runtime.service_id);
    let Some(retired) = permanent::retire_engine(reader, service)? else {
        // Asked again while only the data is left, which is leaving already.
        return Ok(Plan::new(Applied::Resource(Resource::Database(Box::new(
            database,
        )))));
    };
    runtime.state = DatabaseState::Deleting;
    database.runtime = Some(runtime);
    change(object, database, vec![(Owner::Container, retired)])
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
        disk: None,
    };
    let Some(runtime) = &database.runtime else {
        return Ok(plain(Phase::Declared));
    };
    let project = project_of(object)?;
    let id = service_object(project, runtime.service_id);
    let Some(mut service) = permanent::engine_service(reader, id)? else {
        // Only the data is left to remove.
        return Ok(plain(Phase::Deleting));
    };
    let mut phase = match runtime.state {
        DatabaseState::Deleting => Phase::Deleting,
        DatabaseState::Stopped => {
            let gone = service
                .conditions
                .iter()
                .any(|condition| condition.kind == PermanentConditionType::Stopped);
            if gone {
                Phase::Stopped
            } else {
                Phase::Stopping
            }
        }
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
    if phase == Phase::Running {
        // The last report of a node says nothing once the node is out of reach
        // or its copy of the data was given up, also when it comes back empty.
        if !storage::has_current_copy(reader, volume_object(project, object.id))? {
            return Ok(DatabaseStatus {
                reason: Some(PermanentConditionType::VolumeNotReady.condition().reason),
                ..plain(Phase::NotReady)
            });
        }
        let out_of_reach = |condition: &PermanentCondition| {
            condition.kind == PermanentConditionType::VolumeNotReady
        };
        // Reading the service also calls a node silent that stopped reporting.
        let silent = service.observed.iter().any(|report| {
            report.generation == service.generation && report.state != ReplicaState::Ready
        });
        if silent || service.conditions.iter().any(out_of_reach) {
            phase = Phase::NotReady;
        }
    }
    // The most specific condition is projected last.
    let reason = (!matches!(phase, Phase::Running | Phase::Stopped))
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
            .then(|| database_address(&database.spec.name)),
        disk: storage::reported_usage(reader, volume_object(project, object.id))?.map(Into::into),
    })
}
