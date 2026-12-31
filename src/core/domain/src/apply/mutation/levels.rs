//! The cluster's priority levels, what each project chose, and since when
//! apps and virtual machines wait for room.

use super::*;
use canaveral_domain_cluster::{
    LevelChoice, LevelId, LevelKind, MAX_WAITING_SLOTS, PriorityLevels, PriorityLevelsEdit,
    ProjectPriority, WaitingSlot, WorkLevel,
};
use std::collections::BTreeMap;

/// The levels, or the ones Canaveral ships with until an operator edits them.
pub(in crate::apply) fn levels(reader: &impl Reader) -> StorageResult<PriorityLevels> {
    match reader.get(&RecordKey::PriorityLevels)? {
        None => Ok(PriorityLevels::default()),
        Some(Record::Resource(Resource::PriorityLevels(value))) => Ok(*value),
        _ => Err(StoreError::Corrupt),
    }
}

pub(in crate::apply) fn project(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<ProjectPriority> {
    match reader.get(&RecordKey::ProjectPriority(project))? {
        None | Some(Record::Pruned) => Ok(ProjectPriority::default()),
        Some(Record::ProjectPriority(value)) => Ok(*value),
        _ => Err(StoreError::Corrupt),
    }
}

/// The project's own maximum, if it has one.
pub(in crate::apply) fn project_maximum(
    reader: &impl Reader,
    scope: ProjectScope,
) -> StorageResult<Option<LevelId>> {
    Ok(project(reader, scope)?.maximum)
}

/// Forgets what a deleted project chose.
pub(in crate::apply) fn drop_project(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<()> {
    let key = RecordKey::ProjectPriority(project);
    if reader.get(&key)?.is_some() {
        plan.put(key, Record::Pruned);
    }
    Ok(())
}

/// Since when apps and virtual machines wait, as the scheduler last saw it.
pub(in crate::apply) fn waiting(reader: &impl Reader) -> StorageResult<Vec<WaitingSlot>> {
    match reader.get(&RecordKey::WaitingForRoom)? {
        None => Ok(Vec::new()),
        Some(Record::WaitingForRoom(slots)) => Ok(slots),
        _ => Err(StoreError::Corrupt),
    }
}

/// What decides the level of one project's apps, virtual machines and
/// databases.
pub(in crate::apply) struct ProjectLevels {
    chosen: ProjectPriority,
    /// The databases of the project that run as one of its services.
    databases: Vec<(Uuid, Uuid)>,
}

impl ProjectLevels {
    pub(in crate::apply) fn read(reader: &impl Reader, scope: ProjectScope) -> StorageResult<Self> {
        let mut databases = Vec::new();
        let mut after = None;
        loop {
            let page = reader.objects(Collection::Databases { project: scope }, after, 128)?;
            let Some((last, _)) = page.last() else {
                break;
            };
            after = Some(last.id);
            for (_, record) in page {
                match record {
                    Record::Resource(Resource::Database(value)) => {
                        // One without a server runs as the service it is bound to.
                        // Otherwise that service only uses the database.
                        let server = match value.runtime {
                            Some(runtime) => Some(runtime.service_id),
                            None => value.service_id,
                        };
                        databases.extend(server.map(|service| (service, value.id)));
                    }
                    Record::Tombstone => {}
                    _ => return Err(StoreError::Corrupt),
                }
            }
        }
        Ok(Self {
            chosen: project(reader, scope)?,
            databases,
        })
    }

    pub(in crate::apply) fn maximum(&self) -> Option<LevelId> {
        self.chosen.maximum
    }

    /// The place of the level of an app or virtual machine. A service that
    /// runs a database counts as that database.
    pub(in crate::apply) fn rank(
        &self,
        levels: &PriorityLevels,
        kind: LevelKind,
        id: Uuid,
    ) -> usize {
        let database = self.databases.iter().find(|(service, _)| *service == id);
        let (kind, id) = match database {
            Some((_, database)) if kind == LevelKind::App => (LevelKind::Database, *database),
            _ => (kind, id),
        };
        let choice = self
            .chosen
            .level(kind, id)
            .map_or(LevelChoice::Default(kind), LevelChoice::Level);
        levels.resolve(choice, self.chosen.maximum)
    }
}

pub(super) fn edit(
    reader: &impl Reader,
    version: Option<Version>,
    edit: &PriorityLevelsEdit,
) -> Decision<Plan> {
    let previous = levels(reader)?;
    expect_version(previous.version, version)?;
    let resource = bumped(Resource::PriorityLevels(Box::new(previous.edited(edit)?)))?;
    let mut plan = Plan::new(Applied::Resource(resource.clone()));
    plan.put(RecordKey::PriorityLevels, Record::Resource(resource));
    Ok(plan)
}

/// Sets the highest level the project may choose. A lower maximum also holds
/// for what the project chose before.
pub(super) fn set_maximum(
    reader: &impl Reader,
    scope: ProjectScope,
    maximum: Option<LevelId>,
) -> Decision<Plan> {
    required(reader, project_object(scope))?;
    if let Some(id) = maximum {
        if !levels(reader)?.has(id) {
            return Err(ErrorCode::InvalidRequest.into());
        }
    }
    let mut value = project(reader, scope)?;
    value.maximum = maximum;
    Ok(write_project(scope, value))
}

pub(super) fn choose(
    reader: &impl Reader,
    scope: ProjectScope,
    kind: LevelKind,
    id: Uuid,
    level: Option<LevelId>,
) -> Decision<Plan> {
    if !exists(reader, scope, kind, id)? {
        return Err(ErrorCode::NotFound.into());
    }
    // A service that runs a database takes the level of the database, so a
    // level of its own would do nothing.
    if kind == LevelKind::App && level.is_some() {
        let databases = ProjectLevels::read(reader, scope)?.databases;
        if databases.iter().any(|(service, _)| *service == id) {
            return Err(ErrorCode::InvalidRequest.into());
        }
    }
    let mut value = project(reader, scope)?;
    if let Some(level) = level {
        levels(reader)?.may_choose(level, value.maximum)?;
    }
    // What was deleted since the last choice is forgotten here, so the list
    // holds no more than the project does.
    let mut work = Vec::with_capacity(value.work.len() + 1);
    for chosen in value.work {
        if (chosen.kind, chosen.id) != (kind, id) && exists(reader, scope, chosen.kind, chosen.id)?
        {
            work.push(chosen);
        }
    }
    work.extend(level.map(|level| WorkLevel { kind, id, level }));
    work.sort_unstable_by_key(|chosen| (chosen.kind, chosen.id));
    value.work = work;
    Ok(write_project(scope, value))
}

/// Records which apps and virtual machines wait for room now. One that was
/// waiting already keeps its place in line.
pub(super) fn note_waiting(
    reader: &impl Reader,
    at: Timestamp,
    slots: &[(Object, u16)],
) -> Decision<Plan> {
    if slots.len() > MAX_WAITING_SLOTS || !slots.is_sorted_by(|a, b| a < b) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let known: BTreeMap<_, _> = waiting(reader)?
        .into_iter()
        .map(|slot| ((slot.object, slot.replica), slot.since))
        .collect();
    let slots = slots
        .iter()
        .map(|&(object, replica)| WaitingSlot {
            object,
            replica,
            since: known.get(&(object, replica)).copied().unwrap_or(at),
        })
        .collect();
    let mut plan = Plan::new(Applied::Empty);
    plan.put(RecordKey::WaitingForRoom, Record::WaitingForRoom(slots));
    Ok(plan)
}

fn write_project(scope: ProjectScope, value: ProjectPriority) -> Plan {
    let mut plan = Plan::new(Applied::Empty);
    let record = if value == ProjectPriority::default() {
        Record::Pruned
    } else {
        Record::ProjectPriority(Box::new(value))
    };
    plan.put(RecordKey::ProjectPriority(scope), record);
    plan
}

/// Whether the project has this app, virtual machine or database. Other
/// kinds choose their level when they are asked for.
fn exists(
    reader: &impl Reader,
    project: ProjectScope,
    kind: LevelKind,
    id: Uuid,
) -> Decision<bool> {
    let permanent = |resource_kind| Collection::Permanent {
        project,
        resource_kind,
    };
    let collection = match kind {
        LevelKind::App => permanent(PermanentKind::Service),
        LevelKind::Vm => permanent(PermanentKind::Vm),
        LevelKind::Database => Collection::Databases { project },
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    match reader.get(&RecordKey::Subject(Subject::Object(obj(collection, id))))? {
        Some(Record::Resource(Resource::Permanent(value))) => {
            Ok(value.state == PermanentState::Desired)
        }
        Some(Record::Resource(Resource::Database(_))) => Ok(true),
        None | Some(Record::Tombstone | Record::Pruned) => Ok(false),
        Some(_) => Err(StoreError::Corrupt.into()),
    }
}
