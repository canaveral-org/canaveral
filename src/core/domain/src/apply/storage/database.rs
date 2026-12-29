use super::*;
use mutation::Access;

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::Databases { project } => Ok(project),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

pub(in crate::apply) fn access(object: Object, route: HttpRoute, create: bool) -> Decision<Access> {
    let project = scope(object)?;
    Ok(Access {
        action: route.action(),
        target: if create {
            Target::Project(project)
        } else {
            Target::Object(object)
        },
        method: Some(route.method),
        path: route.path(&[project.organisation_id, project.project_id, object.id]),
    })
}

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    match &command.mutation {
        Mutation::CreateDatabase {
            object,
            spec,
            launch: None,
        } => {
            // Server settings without a recipe would never run.
            if spec.server.is_some() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            create(reader, *object, spec, None)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Stages the record of a new database. The caller stages its server.
pub(in crate::apply) fn create(
    reader: &impl Reader,
    object: Object,
    spec: &DatabaseSpec,
    runtime: Option<DatabaseRuntime>,
) -> Decision<Plan> {
    let project = scope(object)?;
    required(reader, project_object(project))?;
    if object.id.is_nil() || !canaveral_domain_foundation::label(&spec.name) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let subject = Subject::Object(object);
    let name = RecordKey::DatabaseName(project, spec.name.clone());
    if reader.get(&RecordKey::Subject(subject))?.is_some() || reader.get(&name)?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let mut plan = Plan::returning(
        subject,
        Resource::Database(Box::new(Database {
            id: object.id,
            project,
            version: 1,
            spec: spec.clone(),
            service_id: None,
            runtime,
            login: None,
            status: None,
        })),
    );
    plan.put(name, Record::DatabaseName(object.id));
    Ok(plan)
}

/// Stages who uses a database. The caller stages the login that goes with it
/// and records it through `amend`.
pub(in crate::apply) fn bind(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    service_id: Option<Uuid>,
    amend: impl FnOnce(&mut Database),
) -> Decision<Plan> {
    let project = scope(object)?;
    let Resource::Database(mut database) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    if expected.ok_or(ErrorCode::PreconditionRequired)? != database.version {
        return Ok(Plan::new(Applied::PermanentVersionConflict {
            version: database.version,
        }));
    }
    if service_id.is_some()
        && database
            .runtime
            .as_ref()
            .is_some_and(|runtime| runtime.state == DatabaseState::Deleting)
    {
        return Err(ErrorCode::PermanentBusy.into());
    }
    if database.service_id == service_id {
        return Ok(Plan::new(Applied::Resource(Resource::Database(database))));
    }

    let service = |id| {
        obj(
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id,
        )
    };
    let next_binding = if let Some(id) = service_id {
        if id.is_nil() {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let object = service(id);
        let Resource::Permanent(value) = required(reader, object)? else {
            return Err(StoreError::Corrupt.into());
        };
        if value.project != project
            || value.id != id
            || !matches!(value.spec.workload, PermanentConfig::Service(_))
        {
            return Err(StoreError::Corrupt.into());
        }
        if value.state != PermanentState::Desired {
            return Err(ErrorCode::PermanentBusy.into());
        }
        // A database's own server is not an application that uses one.
        if matches!(&value.spec.workload, PermanentConfig::Service(service)
            if service.engine.is_some())
        {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        let count = bindings(reader, object)?
            .checked_add(1)
            .ok_or(StoreError::Corrupt)?;
        Some((object, count))
    } else {
        None
    };
    let previous_binding = database.service_id;
    database.service_id = service_id;
    amend(&mut database);
    database.version = database.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::returning(Subject::Object(object), Resource::Database(database));
    if let Some(previous_id) = previous_binding {
        let object = service(previous_id);
        let count = bindings(reader, object)?
            .checked_sub(1)
            .ok_or(StoreError::Corrupt)?;
        put_bindings(&mut plan, object, count);
    }
    if let Some((object, count)) = next_binding {
        put_bindings(&mut plan, object, count);
    }
    Ok(plan)
}

/// The database `object` names, at the version the caller expects.
pub(in crate::apply) fn row(reader: &impl Reader, object: Object) -> Decision<Database> {
    scope(object)?;
    match required(reader, object)? {
        Resource::Database(database) => Ok(*database),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Stages a changed database under its next version.
pub(in crate::apply) fn publish(object: Object, mut database: Database) -> Decision<Plan> {
    database.version = database.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    database.status = None;
    Ok(Plan::returning(
        Subject::Object(object),
        Resource::Database(Box::new(database)),
    ))
}

/// The database whose data the volume `volume_id` holds, if it is one.
pub(in crate::apply) fn of_data(
    reader: &impl Reader,
    project: ProjectScope,
    volume_id: Uuid,
) -> StorageResult<Option<Database>> {
    let object = database_object(project, volume_id);
    match reader.get(&RecordKey::Subject(Subject::Object(object)))? {
        None | Some(Record::Tombstone) => Ok(None),
        Some(Record::Resource(Resource::Database(database))) => {
            Ok(database.runtime.is_some().then_some(*database))
        }
        Some(_) => Err(StoreError::Corrupt),
    }
}

/// Whether the volume `volume_id` holds the data of a database that is
/// being deleted.
pub(in crate::apply) fn deleting(
    reader: &impl Reader,
    project: ProjectScope,
    volume_id: Uuid,
) -> StorageResult<bool> {
    Ok(of_data(reader, project, volume_id)?
        .and_then(|database| database.runtime)
        .is_some_and(|runtime| runtime.state == DatabaseState::Deleting))
}

/// Refuses a direct change or use of a volume that holds a database's data.
pub(in crate::apply) fn require_not_data(
    reader: &impl Reader,
    project: ProjectScope,
    volume_id: Uuid,
) -> Decision<()> {
    if of_data(reader, project, volume_id)?.is_some() {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    Ok(())
}

/// The volume of a deleted database is gone, so its record and name go too.
pub(in crate::apply) fn data_removed(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    volume_id: Uuid,
) -> Decision<()> {
    let Some(database) = of_data(reader, project, volume_id)? else {
        return Ok(());
    };
    remove(plan, database_object(project, volume_id), &database)
}

/// Stages the removal of a database's record and name.
pub(in crate::apply) fn remove(
    plan: &mut Plan,
    object: Object,
    database: &Database,
) -> Decision<()> {
    plan.put(
        RecordKey::DatabaseName(database.project, database.spec.name.clone()),
        Record::Pruned,
    );
    plan.delete(object, database.version)
}

/// The logins of the databases that `service` is connected to.
pub(in crate::apply) fn logins_of(
    reader: &impl Reader,
    service: Object,
) -> Decision<Vec<DatabaseLogin>> {
    let project = service.collection.project();
    let (Some(project), true) = (project, bindings(reader, service)? > 0) else {
        return Ok(Vec::new());
    };
    logins(reader, project, |database| {
        database.service_id == Some(service.id)
    })
}

/// Refuses a direct change of a password that a database keeps.
pub(in crate::apply) fn require_not_login(
    reader: &impl Reader,
    project: ProjectScope,
    secret: Uuid,
) -> Decision<()> {
    if logins(reader, project, |_| true)?
        .iter()
        .any(|login| login.secrets().contains(&secret))
    {
        return Err(ErrorCode::PermanentManagementConflict.into());
    }
    Ok(())
}

fn logins(
    reader: &impl Reader,
    project: ProjectScope,
    wanted: impl Fn(&Database) -> bool,
) -> Decision<Vec<DatabaseLogin>> {
    let mut found = Vec::new();
    let mut after = None;
    loop {
        let rows = reader.objects(
            Collection::Databases { project },
            after,
            MAX_PAGE_SIZE.into(),
        )?;
        let done = rows.len() < usize::from(MAX_PAGE_SIZE);
        for (object, row) in rows {
            after = Some(object.id);
            match row {
                Record::Resource(Resource::Database(database)) => {
                    found.extend(database.login.clone().filter(|_| wanted(&database)));
                }
                Record::Tombstone => {}
                _ => return Err(StoreError::Corrupt.into()),
            }
        }
        if done {
            return Ok(found);
        }
    }
}

pub(in crate::apply) fn require_unbound(reader: &impl Reader, service: Object) -> Decision<()> {
    if bindings(reader, service)? != 0 {
        return Err(ErrorCode::ParentNotEmpty.into());
    }
    Ok(())
}

pub(in crate::apply) fn project_has_databases(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<bool> {
    let collection = Collection::Databases { project };
    let mut after = None;
    // A deleted database leaves its ID reserved in the same list.
    while let Some(id) = reader.next_object_id(collection, after)? {
        let key = RecordKey::Subject(Subject::Object(obj(collection, id)));
        if !matches!(reader.get(&key)?, None | Some(Record::Tombstone)) {
            return Ok(true);
        }
        after = Some(id);
    }
    Ok(false)
}

fn bindings(reader: &impl Reader, service: Object) -> StorageResult<u64> {
    match reader.get(&RecordKey::DatabaseService(service))? {
        None => Ok(0),
        Some(Record::DatabaseServiceCount(count)) if count > 0 => Ok(count),
        _ => Err(StoreError::Corrupt),
    }
}

fn put_bindings(plan: &mut Plan, service: Object, count: u64) {
    let record = if count == 0 {
        Record::Pruned
    } else {
        Record::DatabaseServiceCount(count)
    };
    plan.put(RecordKey::DatabaseService(service), record);
}
