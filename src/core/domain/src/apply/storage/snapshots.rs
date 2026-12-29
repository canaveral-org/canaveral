//! Snapshots of volumes: who may have one, what it is charged and what its
//! node still has to do.
//!
//! A snapshot has its own work and never takes the volume's dispatch, so a
//! service can start, stop and grow its volume during a long copy. Its room
//! is charged at the volume's full size before the node starts.

use super::keys::{
    ActiveSnapshotKey, LiveSnapshotKey, SnapshotDataKey, SnapshotKey, SnapshotWorkKey,
};
use super::*;

/// Careful speeds, those of a slow SD card, until a node measured its own.
const READ_BYTES_PER_SECOND: u64 = 60_000_000;
const WRITE_BYTES_PER_SECOND: u64 = 15_000_000;
/// A node that follows the writes keeps up to 32 MiB for the pause.
const FOLLOWED_PAUSE_SECONDS: u64 = 2;

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::VolumeSnapshots { project } => Ok(project),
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

pub(in crate::apply) fn report_access(object: Object) -> Decision<Access> {
    let mut access = access(object, route(OperationId::GetVolumeSnapshot), false)?;
    access.action = Action::Internal;
    access.method = Some("INTERNAL");
    access.path.push_str("/report");
    Ok(access)
}

pub(super) fn row(reader: &impl Reader, object: Object) -> Decision<VolumeSnapshot> {
    scope(object)?;
    match required(reader, object)? {
        Resource::VolumeSnapshot(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(super) fn data(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<VolumeSnapshotData>> {
    Ok(view(reader).get(&SnapshotDataKey::new(object))?.flatten())
}

fn work_key(node_id: Uuid, object: Object) -> SnapshotWorkKey {
    SnapshotWorkKey {
        node_id,
        engine_id: volume_snapshot_engine_id(object),
    }
}

/// The snapshot that is being made of a volume.
fn active(reader: &impl Reader, volume: Object) -> StorageResult<Option<Object>> {
    Ok(view(reader).get(&ActiveSnapshotKey(volume))?.flatten())
}

/// Refuse to delete or grow a volume while its node copies it. A growth would
/// wait for the whole copy, and a service cannot start in the meantime.
pub(in crate::apply) fn ensure_idle(reader: &impl Reader, volume: Object) -> Decision<()> {
    if in_progress(reader, volume)? {
        return Err(ErrorCode::VolumeSnapshotInProgress.into());
    }
    Ok(())
}

pub(super) fn in_progress(reader: &impl Reader, volume: Object) -> StorageResult<bool> {
    Ok(active(reader, volume)?.is_some())
}

pub(in crate::apply) fn project_has_snapshots(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<bool> {
    Ok(reader
        .next_object_id(Collection::LiveVolumeSnapshots { project }, None)?
        .is_some())
}

fn live_key(value: &VolumeSnapshot) -> LiveSnapshotKey {
    LiveSnapshotKey {
        project: value.project,
        snapshot_id: value.id,
    }
}

/// The project no longer has the snapshot.
fn forget(plan: &mut Plan, object: Object, value: &VolumeSnapshot) -> Decision<()> {
    stage(plan, live_key(value), None);
    plan.delete(object, value.version)?;
    Ok(())
}

fn publish(plan: &mut Plan, object: Object, mut value: VolumeSnapshot) -> Decision<()> {
    value.version = value.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let live = live_key(&value);
    let value = Resource::VolumeSnapshot(Box::new(value));
    stage(plan, SnapshotKey(object), value.clone());
    stage(plan, live, Some(value.clone()));
    plan.events.push((
        Subject::Object(object),
        Change::Upsert {
            resource: value.clone(),
        },
    ));
    plan.outcome = Applied::Resource(value);
    Ok(())
}

/// What keeps a volume from getting a snapshot now.
pub(super) fn obstacle(
    reader: &impl Reader,
    object: Object,
    value: &Volume,
    current: Option<VolumeCopy>,
) -> Decision<Result<(VolumeCopy, Node), VolumeSnapshotBlock>> {
    use VolumeSnapshotBlock::*;
    let Some(current) = current.filter(|copy| {
        value.state == VolumeState::Desired
            && !copy.stale
            && !copy.ownership_uncertain
            && copy.observed_bytes == Some(value.spec.size_bytes)
            && !copy.attachment.is_some_and(|attachment| attachment.held)
    }) else {
        return Ok(Err(VolumeNotReady));
    };
    // Its data leaves once the server is gone, which no copy may hold up.
    if super::database::deleting(reader, value.project, value.id)? {
        return Ok(Err(VolumeNotReady));
    }
    // The first epoch is that of a volume without a writer until now. A moved
    // one starts over with the data it had. Only its copy has an engine ID.
    let moved = current.engine_id.is_some();
    if current.epoch == 1 && value.restored_from.is_none() && !moved {
        return Ok(Err(VolumeUnused));
    }
    if in_progress(reader, object)? {
        return Ok(Err(SnapshotInProgress));
    }
    // The move would leave the snapshot behind, or stop the writer under it.
    if moving::is_open(reader, object)? {
        return Ok(Err(MoveInProgress));
    }
    let node = match mutation::cluster_view::node_at(reader, current.node) {
        Ok(node) if node.cluster.state == NodeState::Active && !node.cluster.placement.fenced => {
            node
        }
        Ok(_) | Err(Failure::Rejected(_)) => return Ok(Err(NodeUnavailable)),
        Err(error) => return Err(error),
    };
    if !node.inventory.features.contains(VOLUME_SNAPSHOT_FEATURE) {
        return Ok(Err(NodeOutdated));
    }
    Ok(Ok((current, node)))
}

fn refusal(block: VolumeSnapshotBlock) -> Failure {
    match block {
        VolumeSnapshotBlock::VolumeNotReady
        | VolumeSnapshotBlock::VolumeUnused
        | VolumeSnapshotBlock::NodeUnavailable => ErrorCode::VolumeNotReady,
        VolumeSnapshotBlock::SnapshotInProgress => ErrorCode::VolumeSnapshotInProgress,
        VolumeSnapshotBlock::MoveInProgress => ErrorCode::VolumeMoving,
        VolumeSnapshotBlock::NodeOutdated => ErrorCode::VolumeSnapshotUnsupported,
        VolumeSnapshotBlock::NodeFull => ErrorCode::BudgetDiskExceeded,
        VolumeSnapshotBlock::OverQuota => ErrorCode::VolumeQuota,
    }
    .into()
}

/// What a snapshot of the volume would take. Whoever may make one may ask.
pub(in crate::apply) fn preview(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
) -> Decision<View> {
    let project = super::scope(object)?;
    let action = route(OperationId::CreateVolumeSnapshot).action();
    check(reader, identity, action, Target::Project(project))?;
    let database = super::database::of_data(reader, project, object.id)?.is_some();
    may_copy(reader, identity, project, database)?;
    let value = super::row(reader, object)?;
    let current = copy(reader, object)?;
    let size = value.spec.size_bytes;
    let (block, node) = match obstacle(reader, object, &value, current)? {
        Err(block) => (Some(block), None),
        Ok((_, node)) => {
            let fits = ClusterReservations::reading(reader).probe_volume(&node, size)?;
            let within = quota(&mut Plan::new(Applied::Empty), reader, project, 0, size);
            let block = match (within, fits) {
                (Err(Failure::Rejected(_)), _) => Some(VolumeSnapshotBlock::OverQuota),
                (Err(error), _) => return Err(error),
                (Ok(()), None) => Some(VolumeSnapshotBlock::NodeFull),
                (Ok(()), Some(_)) => None,
            };
            (block, Some(node))
        }
    };
    let needed = value.usage.map_or(size, |usage| usage.used_bytes);
    let follows = node.as_ref().is_some_and(|node| {
        let features = &node.inventory.features;
        features.contains(VOLUME_SNAPSHOT_FOLLOW_FEATURE)
    });
    let last = match node {
        Some(node) => last_result(reader, project, node.id)?,
        None => None,
    };
    let scaled = |bytes: u64, amount: u64| {
        u64::try_from(u128::from(needed) * u128::from(amount) / u128::from(bytes.max(1)))
            .unwrap_or(u64::MAX)
    };
    let read = needed.div_ceil(READ_BYTES_PER_SECOND);
    let pause = if follows {
        read.min(FOLLOWED_PAUSE_SECONDS)
    } else {
        read
    };
    let in_use = current.is_some_and(|copy| copy.attachment.is_some());
    let measured_pause = last.and_then(|last| {
        let paused = last.paused_milliseconds?;
        // Such a copy waits for the filesystem, not for all of the data.
        Some(match last.shares_data || follows {
            true => paused,
            false => scaled(last.stored_bytes, paused),
        })
    });
    Ok(View::VolumeSnapshotPreview(VolumeSnapshotPreview {
        block,
        needed_bytes: needed,
        reserved_bytes: size,
        copy_seconds: last.map_or(read * 2 + needed.div_ceil(WRITE_BYTES_PER_SECOND), |last| {
            scaled(last.stored_bytes, last.took_seconds.max(1))
        }),
        pause_seconds: in_use.then(|| measured_pause.map_or(pause, |pause| pause.div_ceil(1000))),
        max_pause_seconds: MAX_SNAPSHOT_PAUSE_SECONDS,
        measured: last.is_some() && (!in_use || measured_pause.is_some()),
    }))
}

/// The latest snapshot of the project on that node, for its speed. One of a
/// few megabytes says too little.
fn last_result(
    reader: &impl Reader,
    project: ProjectScope,
    node_id: Uuid,
) -> StorageResult<Option<VolumeSnapshotResult>> {
    let rows = reader.objects(
        Collection::LiveVolumeSnapshots { project },
        None,
        usize::MAX,
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|(_, record)| match record {
            Record::Resource(Resource::VolumeSnapshot(value)) if value.node_id == node_id => {
                value.result
            }
            _ => None,
        })
        .filter(|result| result.stored_bytes >= 64 << 20)
        .max_by_key(|result| result.taken_at))
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    match command.mutation {
        Mutation::CreateVolumeSnapshot { object, volume_id } => {
            let mut plan = create(reader, Some(identity), object, volume_id, command.at)?;
            // A key that only writes cannot read the volume's name or node.
            if let (true, Applied::Resource(made)) = (identity.write_only(), &plan.outcome) {
                plan.outcome = Applied::PermanentReceipt {
                    version: made.version(),
                };
            }
            Ok(plan)
        }
        Mutation::DeleteVolumeSnapshot { object } => {
            delete(reader, object, command.if_match, command.at)
        }
        Mutation::ReportVolumeSnapshot { object, report } => {
            let node = host(reader, identity)?;
            self::report(reader, object, node, report, command.at)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The data of a database is not for everyone who may write volumes, such as
/// a deploy key. Neither is a copy of it.
pub(super) fn may_copy(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    database: bool,
) -> Decision<()> {
    if database {
        let action = route(OperationId::CreateDatabase).action();
        check(reader, identity, action, Target::Project(project))?;
    }
    Ok(())
}

/// `asker` is None when the schedule of the volume makes it.
pub(super) fn create(
    reader: &impl Reader,
    asker: Option<Identity>,
    object: Object,
    volume_id: Uuid,
    at: Timestamp,
) -> Decision<Plan> {
    let project = scope(object)?;
    required(reader, project_object(project))?;
    if object.id.is_nil() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if reader
        .get(&RecordKey::Subject(Subject::Object(object)))?
        .is_some()
    {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let volume = volume_object(project, volume_id);
    let value = super::row(reader, volume)?;
    let database = super::database::of_data(reader, project, volume_id)?.is_some();
    if let Some(identity) = asker {
        may_copy(reader, identity, project, database)?;
    }
    let (copy, node) = obstacle(reader, volume, &value, copy(reader, volume)?)?.map_err(refusal)?;
    let mut plan = Plan::new(Applied::Empty);
    let engine_id = volume_snapshot_engine_id(object);
    let bytes = value.spec.size_bytes;
    quota(&mut plan, reader, project, 0, bytes)?;
    ClusterReservations::new(reader, at)
        .charge_volume(&mut plan, &node, engine_id, bytes)
        .map_err(volume_grow_error)?;
    let owner = CopyOwner::Live(object);
    stage(&mut plan, CopyIdentityKey::new(engine_id), owner);
    let kept = VolumeSnapshotData {
        node: copy.node,
        copy_id: copy.id,
        reserved_bytes: bytes,
        restores: BTreeSet::new(),
    };
    stage(&mut plan, SnapshotDataKey::new(object), Some(kept));
    stage(&mut plan, ActiveSnapshotKey(volume), Some(object));
    stage(&mut plan, work_key(node.id, object), Some(object));
    let snapshot = VolumeSnapshot {
        id: object.id,
        project,
        version: 0,
        volume: VolumeSnapshotSource {
            id: volume_id,
            name: value.spec.name,
            database,
        },
        node_id: node.id,
        size_bytes: bytes,
        state: VolumeSnapshotState::Creating,
        created_at: maintenance::clock(reader)?.at,
        result: None,
        failure: None,
        scheduled: asker.is_none(),
    };
    publish(&mut plan, object, snapshot)?;
    Ok(plan)
}

/// The volume can take another snapshot, unless this was not its latest.
fn deactivate(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &VolumeSnapshot,
) -> StorageResult<()> {
    let volume = volume_object(value.project, value.volume.id);
    if active(reader, volume)? == Some(object) {
        stage(plan, ActiveSnapshotKey(volume), None);
    }
    Ok(())
}

/// Give back everything the snapshot was charged and forget its data.
fn release(
    reader: &impl Reader,
    object: Object,
    value: &VolumeSnapshot,
    kept: &VolumeSnapshotData,
    at: Timestamp,
) -> Decision<Plan> {
    // A node that is gone or came back empty still has its ledger.
    let Resource::Node(node) = required(reader, obj(Collection::Nodes, kept.node.node_id))? else {
        return Err(StoreError::Corrupt.into());
    };
    let engine_id = volume_snapshot_engine_id(object);
    let mut plan = Plan::new(Applied::Empty);
    ClusterReservations::new(reader, at).release_volume(
        &mut plan,
        &node,
        engine_id,
        kept.reserved_bytes,
    )?;
    quota(&mut plan, reader, value.project, kept.reserved_bytes, 0)?;
    stage(
        &mut plan,
        CopyIdentityKey::new(engine_id),
        CopyOwner::Retired,
    );
    stage(&mut plan, SnapshotDataKey::new(object), None);
    stage(&mut plan, work_key(node.id, object), None);
    deactivate(&mut plan, reader, object, value)?;
    Ok(plan)
}

fn delete(
    reader: &impl Reader,
    object: Object,
    expected: Option<Version>,
    at: Timestamp,
) -> Decision<Plan> {
    let value = row(reader, object)?;
    if expected.ok_or(ErrorCode::PreconditionRequired)? != value.version {
        return Ok(Plan::new(Applied::PermanentVersionConflict {
            version: value.version,
        }));
    }
    let kept = data(reader, object)?;
    if kept.as_ref().is_some_and(|kept| !kept.restores.is_empty())
        && value.state != VolumeSnapshotState::Failed
    {
        return Err(ErrorCode::VolumeSnapshotInUse.into());
    }
    match (value.state, kept) {
        (VolumeSnapshotState::Failed, kept) => {
            let mut plan = match kept {
                Some(kept) => release(reader, object, &value, &kept, at)?,
                None => Plan::new(Applied::Empty),
            };
            forget(&mut plan, object, &value)?;
            Ok(plan)
        }
        (VolumeSnapshotState::Deleting, Some(_)) => Ok(Plan::new(Applied::Resource(
            Resource::VolumeSnapshot(Box::new(value)),
        ))),
        (_, Some(kept)) => {
            let mut plan = Plan::new(Applied::Empty);
            remove(&mut plan, object, value, &kept)?;
            Ok(plan)
        }
        (_, None) => Err(StoreError::Corrupt.into()),
    }
}

/// Have the node remove the data. The row stays until it has.
pub(super) fn remove(
    plan: &mut Plan,
    object: Object,
    mut value: VolumeSnapshot,
    kept: &VolumeSnapshotData,
) -> Decision<()> {
    value.state = VolumeSnapshotState::Deleting;
    stage(plan, work_key(kept.node.node_id, object), Some(object));
    publish(plan, object, value)
}

fn report(
    reader: &impl Reader,
    object: Object,
    node: NodeActor,
    report: VolumeSnapshotReport,
    at: Timestamp,
) -> Decision<Plan> {
    let mut value = row(reader, object)?;
    let Some(mut kept) = data(reader, object)?.filter(|kept| kept.node == node) else {
        return Err(ErrorCode::VolumeReportAuthority.into());
    };
    let mut plan = Plan::new(Applied::Empty);
    match (value.state, report) {
        (VolumeSnapshotState::Creating, VolumeSnapshotReport::Created { mut result }) => {
            // Blocks that describe the file can take it past the volume.
            result.stored_bytes = result.stored_bytes.min(kept.reserved_bytes);
            let current = mutation::cluster_view::node_at(reader, node)?;
            let mut charged = Plan::new(Applied::Empty);
            let engine_id = volume_snapshot_engine_id(object);
            match ClusterReservations::new(reader, at).charge_volume(
                &mut charged,
                &current,
                engine_id,
                result.stored_bytes,
            ) {
                Ok(()) => {
                    let (old, new) = (kept.reserved_bytes, result.stored_bytes);
                    quota(&mut charged, reader, value.project, old, new)?;
                    kept.reserved_bytes = new;
                    plan = charged;
                }
                // A node over its budget keeps the larger charge.
                Err(Failure::Rejected(_)) => {}
                Err(error) => return Err(error),
            }
            stage(&mut plan, SnapshotDataKey::new(object), Some(kept));
            stage(&mut plan, work_key(node.node_id, object), None);
            deactivate(&mut plan, reader, object, &value)?;
            value.state = VolumeSnapshotState::Ready;
            value.result = Some(result);
            if value.scheduled {
                schedule::finished(&mut plan, reader, &value, None, at)?;
            }
            publish(&mut plan, object, value)?;
        }
        (VolumeSnapshotState::Creating, VolumeSnapshotReport::Failed { failure }) => {
            plan = release(reader, object, &value, &kept, at)?;
            if value.scheduled {
                // The volume says why, and a row for each hour helps nobody.
                schedule::finished(&mut plan, reader, &value, Some(failure), at)?;
                forget(&mut plan, object, &value)?;
                plan.outcome = Applied::Empty;
                return Ok(plan);
            }
            value.state = VolumeSnapshotState::Failed;
            value.failure = Some(failure);
            publish(&mut plan, object, value)?;
        }
        (VolumeSnapshotState::Deleting, VolumeSnapshotReport::Removed) => {
            plan = release(reader, object, &value, &kept, at)?;
            forget(&mut plan, object, &value)?;
        }
        // The same answer again, or one from before a delete.
        (VolumeSnapshotState::Ready, VolumeSnapshotReport::Created { .. }) => {}
        _ => return Err(ErrorCode::VolumeReportStale.into()),
    }
    plan.outcome = Applied::Empty;
    Ok(plan)
}

/// The next snapshot that the calling node has work for.
pub(in crate::apply) fn work(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
    at: Timestamp,
) -> Decision<View> {
    let node = host(reader, identity)?;
    let due = match after {
        None => schedule::next_due(reader, node, at)?,
        Some(_) => None,
    };
    let collection = Collection::VolumeSnapshotWork {
        node_id: node.node_id,
    };
    let Some((index, record)) = reader.objects(collection, after, 1)?.pop() else {
        return Ok(View::VolumeSnapshotWork {
            job: None,
            next_after: None,
            due,
        });
    };
    let Record::Grant(object) = record else {
        return Err(StoreError::Corrupt.into());
    };
    let value = row(reader, object)?;
    let kept = data(reader, object)?.ok_or(StoreError::Corrupt)?;
    let task = match value.state {
        VolumeSnapshotState::Creating => VolumeSnapshotTask::Create {
            volume: volume_object(value.project, value.volume.id),
            copy_id: kept.copy_id,
        },
        VolumeSnapshotState::Deleting => VolumeSnapshotTask::Remove,
        _ => return Err(StoreError::Corrupt.into()),
    };
    // An earlier life of the node left the data, and this one has none.
    let job = (kept.node == node).then_some(VolumeSnapshotJob { object, task });
    Ok(View::VolumeSnapshotWork {
        job,
        next_after: Some(index.id),
        due,
    })
}

/// The node is gone, or came back without what it had.
pub(super) fn mark_lost(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    node: NodeActor,
) -> Decision<()> {
    let mut value = row(reader, object)?;
    if value.failure == Some(VolumeSnapshotFailure::NodeLost) {
        return Ok(());
    }
    let kept = data(reader, object)?.ok_or(StoreError::Corrupt)?;
    if kept.node != node {
        return Err(StoreError::Corrupt.into());
    }
    stage(plan, work_key(node.node_id, object), None);
    deactivate(plan, reader, object, &value)?;
    value.state = VolumeSnapshotState::Failed;
    value.failure = Some(VolumeSnapshotFailure::NodeLost);
    publish(plan, object, value)
}

pub(super) fn is_lost(reader: &impl Reader, object: Object) -> Decision<bool> {
    Ok(row(reader, object)?.failure == Some(VolumeSnapshotFailure::NodeLost))
}

/// Let a new volume be filled from a snapshot, which then stays until it is.
/// The volume is placed on the node of the snapshot, the only one that can.
pub(super) fn claim(
    plan: &mut Plan,
    reader: &impl Reader,
    identity: Identity,
    snapshot: Object,
    volume: Uuid,
    spec: &mut VolumeSpec,
) -> Decision<()> {
    let value = row(reader, snapshot)?;
    may_copy(reader, identity, value.project, value.volume.database)?;
    let kept = data(reader, snapshot)?;
    let (VolumeSnapshotState::Ready, Some(mut kept)) = (value.state, kept) else {
        return Err(ErrorCode::VolumeSnapshotNotReady.into());
    };
    if spec.size_bytes != value.size_bytes
        || matches!(spec.placement, VolumePlacement::Local { node_id } if node_id != value.node_id)
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if kept.restores.len() >= MAX_SNAPSHOT_RESTORES {
        return Err(ErrorCode::VolumeSnapshotInUse.into());
    }
    spec.placement = VolumePlacement::Local {
        node_id: value.node_id,
    };
    kept.restores.insert(volume);
    stage(plan, SnapshotDataKey::new(snapshot), Some(kept));
    Ok(())
}

/// The volume was filled, or will never be.
pub(super) fn unclaim(plan: &mut Plan, reader: &impl Reader, volume: &Volume) -> Decision<()> {
    let Some(id) = volume.restored_from else {
        return Ok(());
    };
    let snapshot = volume_snapshot_object(volume.project, id);
    if let Some(mut kept) = data(reader, snapshot)? {
        if kept.restores.remove(&volume.id) {
            stage(plan, SnapshotDataKey::new(snapshot), Some(kept));
        }
    }
    Ok(())
}

/// Whether the node of a volume has nothing to do for it because its software
/// is too old to fill it. Older software cannot even read the work it was
/// given, and would stop looking at its other volumes.
pub(super) fn out_of_reach(
    reader: &impl Reader,
    object: Object,
    copy: VolumeCopy,
) -> Decision<bool> {
    let value = super::row(reader, object)?;
    // One that is being deleted is not filled, which every software can do.
    let filled = copy.provisioned || value.restored_from.is_none();
    if filled || value.state != VolumeState::Desired {
        return Ok(false);
    }
    let node = live_copy_node(reader, copy)?;
    Ok(!fits_source(reader, &value, &node)?)
}

/// Whether the node can hold the volume: one that is filled from a snapshot
/// only fits where the snapshot is. Software that knows no snapshots would
/// make an empty volume and call it done.
pub(super) fn fits_source(
    reader: &impl Reader,
    volume: &Volume,
    node: &Node,
) -> StorageResult<bool> {
    let Some(id) = volume.restored_from else {
        return Ok(true);
    };
    let source = data(reader, volume_snapshot_object(volume.project, id))?;
    Ok(source.is_some_and(|source| {
        source.node.node_id == node.id
            && source.node.incarnation == node.cluster.incarnation
            && node.inventory.features.contains(VOLUME_SNAPSHOT_FEATURE)
    }))
}
