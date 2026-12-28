//! The system images a project adds itself: how many, and when one may go.

use super::*;
use mutation::Access;

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::OwnImages { project } => Ok(project),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

pub(in crate::apply) fn access(object: Object, route: HttpRoute, add: bool) -> Decision<Access> {
    let project = scope(object)?;
    Ok(Access {
        action: route.action(),
        target: if add {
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
        Mutation::AddOwnImage { object, spec } => add(reader, *object, spec),
        Mutation::RemoveOwnImage { object } => remove(reader, *object, command.if_match),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(in crate::apply) fn count(reader: &impl Reader, project: ProjectScope) -> StorageResult<u64> {
    match reader.get(&RecordKey::OwnImageCount(project))? {
        None => Ok(0),
        Some(Record::OwnImageCount(count)) if count > 0 => Ok(count),
        _ => Err(StoreError::Corrupt),
    }
}

fn add(reader: &impl Reader, object: Object, spec: &OwnImageSpec) -> Decision<Plan> {
    let project = scope(object)?;
    required(reader, project_object(project))?;
    if object.id.is_nil() || !spec.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let subject = Subject::Object(object);
    // A removed image keeps its ID: a node may still hold the file under it.
    if reader.get(&RecordKey::Subject(subject))?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let count = count(reader, project)?;
    if count >= MAX_OWN_IMAGES {
        return Err(ErrorCode::SystemImageQuota.into());
    }
    let mut plan = Plan::returning(
        subject,
        Resource::OwnImage(Box::new(OwnImage {
            id: object.id,
            project,
            version: 1,
            spec: spec.clone(),
        })),
    );
    plan.put(
        RecordKey::OwnImageCount(project),
        Record::OwnImageCount(count + 1),
    );
    Ok(plan)
}

fn remove(reader: &impl Reader, object: Object, expected: Option<Version>) -> Decision<Plan> {
    let project = scope(object)?;
    let Resource::OwnImage(image) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    if expected.ok_or(ErrorCode::PreconditionRequired)? != image.version {
        return Ok(Plan::new(Applied::PermanentVersionConflict {
            version: image.version,
        }));
    }
    if starts_a_machine(reader, project, object.id)? {
        return Err(ErrorCode::SystemImageInUse.into());
    }
    let remaining = count(reader, project)?
        .checked_sub(1)
        .ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::new(Applied::Empty);
    plan.delete(object, image.version)?;
    plan.put(
        RecordKey::OwnImageCount(project),
        if remaining == 0 {
            Record::Pruned
        } else {
            Record::OwnImageCount(remaining)
        },
    );
    Ok(plan)
}

/// A machine counts until its removal is confirmed, because its node holds the
/// image until then.
fn starts_a_machine(reader: &impl Reader, project: ProjectScope, id: Uuid) -> Decision<bool> {
    let machines = Collection::PermanentLive {
        project,
        resource_kind: PermanentKind::Vm,
    };
    let mut after = None;
    loop {
        let rows = reader.objects(machines, after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < usize::from(MAX_PAGE_SIZE);
        for (object, row) in rows {
            after = Some(object.id);
            match row {
                Record::Resource(Resource::Permanent(machine)) => {
                    if let PermanentConfig::Vm(vm) = &machine.spec.workload {
                        if vm.boot.image().id == id {
                            return Ok(true);
                        }
                    }
                }
                Record::Tombstone => {}
                _ => return Err(StoreError::Corrupt.into()),
            }
        }
        if done {
            return Ok(false);
        }
    }
}
