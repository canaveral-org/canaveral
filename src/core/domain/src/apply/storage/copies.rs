//! Copies of a snapshot on other nodes: where one may go, what it is charged
//! and what happens to the snapshot when a node is lost.
//!
//! A copy has its own charge and its own work, so the node that keeps it
//! never depends on the one that made the snapshot, except to fetch it.

use super::keys::{SnapshotDataKey, SnapshotWorkKey};
use super::snapshots::{ending, judge, publish, row};
use super::*;

fn work_key(copy: &VolumeSnapshotCopyData) -> SnapshotWorkKey {
    SnapshotWorkKey {
        node_id: copy.node.node_id,
        engine_id: copy.id,
    }
}

pub(in crate::apply) fn access(object: Object, node_id: Uuid) -> Decision<Access> {
    let operation = route(OperationId::DeleteVolumeSnapshot);
    let mut access = super::snapshots::access(object, operation, false)?;
    access.path.push_str(&format!("/copies/{node_id}"));
    Ok(access)
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    let at = command.at;
    match command.mutation {
        Mutation::CreateVolumeSnapshotCopy {
            object,
            node_id,
            copy_id,
        } => match expected(reader, object, command.if_match)? {
            Ok(value) => create(reader, object, value, node_id, copy_id, at),
            Err(changed) => Ok(changed),
        },
        Mutation::DeleteVolumeSnapshotCopy { object, node_id } => {
            match expected(reader, object, command.if_match)? {
                Ok(value) => delete(reader, object, value, node_id, at),
                Err(changed) => Ok(changed),
            }
        }
        Mutation::ReportVolumeSnapshotCopy {
            object,
            copy_id,
            report,
        } => {
            let node = host(reader, identity)?;
            self::report(reader, object, node, copy_id, report, at)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The snapshot at the version the caller read, or the answer that it changed.
fn expected(
    reader: &impl Reader,
    object: Object,
    version: Option<Version>,
) -> Decision<Result<VolumeSnapshot, Plan>> {
    let value = row(reader, object)?;
    if version.ok_or(ErrorCode::PreconditionRequired)? == value.version {
        return Ok(Ok(value));
    }
    Ok(Err(Plan::new(Applied::PermanentVersionConflict {
        version: value.version,
    })))
}

fn stored(reader: &impl Reader, object: Object) -> Decision<VolumeSnapshotData> {
    Ok(super::snapshots::data(reader, object)?.ok_or(StoreError::Corrupt)?)
}

fn create(
    reader: &impl Reader,
    object: Object,
    mut value: VolumeSnapshot,
    node_id: Uuid,
    copy_id: Uuid,
    at: Timestamp,
) -> Decision<Plan> {
    // It is made from the snapshot itself, not from another copy.
    if value.state != VolumeSnapshotState::Ready || value.node_lost {
        return Err(ErrorCode::VolumeSnapshotNotReady.into());
    }
    if node_id == value.node_id || copy_id.is_nil() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let identity = CopyIdentityKey::new(copy_id);
    if value.copies.iter().any(|copy| copy.node_id == node_id)
        || view(reader).contains(&identity)?
    {
        return Err(ErrorCode::AlreadyExists.into());
    }
    if value.copies.len() >= MAX_SNAPSHOT_COPIES {
        return Err(ErrorCode::VolumeQuota.into());
    }
    let mut kept = stored(reader, object)?;
    let cluster = ClusterReservations::new(reader, at);
    let source = mutation::cluster_view::node_at(reader, kept.node)?;
    let Resource::Node(node) = required(reader, obj(Collection::Nodes, node_id))? else {
        return Err(StoreError::Corrupt.into());
    };
    cluster.volume_host(&node, value.project.organisation_id)?;
    for node in [&source, &node] {
        let features = &node.inventory.features;
        if !features.contains(VOLUME_SNAPSHOT_COPY_FEATURE) {
            return Err(ErrorCode::VolumeSnapshotUnsupported.into());
        }
    }
    // What seals the copy follows from this key.
    if super::secrets::key(reader)?.is_none() {
        return Err(ErrorCode::SecretsKeyUnavailable.into());
    }
    let bytes = sealed_copy_bytes(value.size_bytes);
    let mut plan = Plan::new(Applied::Empty);
    quota(&mut plan, reader, value.project, 0, bytes)?;
    cluster
        .charge_volume(&mut plan, &node, copy_id, bytes)
        .map_err(volume_grow_error)?;
    let copy = VolumeSnapshotCopyData {
        id: copy_id,
        node: NodeActor {
            node_id,
            incarnation: node.cluster.incarnation,
        },
        reserved_bytes: bytes,
    };
    stage(&mut plan, identity, CopyOwner::Live(object));
    stage(&mut plan, work_key(&copy), Some(object));
    kept.copies.insert(node_id, copy);
    stage(&mut plan, SnapshotDataKey::new(object), Some(kept));
    value.copies.push(VolumeSnapshotCopy {
        node_id,
        state: VolumeSnapshotCopyState::Copying,
        created_at: maintenance::clock(reader)?.at,
        stored_bytes: None,
        checked_at: None,
        failure: None,
    });
    publish(&mut plan, object, value)?;
    Ok(plan)
}

/// Whether a volume is still filled from the copy on this node.
fn fills(
    reader: &impl Reader,
    kept: &VolumeSnapshotData,
    value: &VolumeSnapshot,
    node_id: Uuid,
) -> Decision<bool> {
    for id in &kept.restores {
        let volume = super::row(reader, volume_object(value.project, *id))?;
        if volume.spec.placement == (VolumePlacement::Local { node_id }) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn delete(
    reader: &impl Reader,
    object: Object,
    mut value: VolumeSnapshot,
    node_id: Uuid,
    at: Timestamp,
) -> Decision<Plan> {
    let index = position(&value, node_id).ok_or(ErrorCode::NotFound)?;
    let mut plan = Plan::new(Applied::Empty);
    let mut kept = super::snapshots::data(reader, object)?;
    match (&mut kept, value.copies[index].state) {
        (_, VolumeSnapshotCopyState::Removing) => {
            plan.outcome = Applied::Resource(Resource::VolumeSnapshot(Box::new(value)));
            return Ok(plan);
        }
        // Nobody can remove what a lost node had, so its room comes back now.
        (Some(kept), VolumeSnapshotCopyState::Failed) => {
            if let Some(copy) = kept.copies.remove(&node_id) {
                let freed = release(&mut plan, reader, &copy, at)?;
                quota(&mut plan, reader, value.project, freed, 0)?;
                stage(&mut plan, SnapshotDataKey::new(object), Some(kept.clone()));
            }
            value.copies.remove(index);
        }
        (None, VolumeSnapshotCopyState::Failed) => {
            value.copies.remove(index);
        }
        (Some(kept), _) => {
            if fills(reader, kept, &value, node_id)? {
                return Err(ErrorCode::VolumeSnapshotInUse.into());
            }
            discard(&mut plan, object, &mut value, kept, |copy| {
                copy.node_id == node_id
            })?;
            judge(&mut value, kept);
        }
        (None, _) => return Err(StoreError::Corrupt.into()),
    }
    publish(&mut plan, object, value)?;
    Ok(plan)
}

fn position(value: &VolumeSnapshot, node_id: Uuid) -> Option<usize> {
    value.copies.iter().position(|copy| copy.node_id == node_id)
}

/// Have the nodes remove those of the copies that `which` picks and that are
/// not lost.
pub(super) fn discard(
    plan: &mut Plan,
    object: Object,
    value: &mut VolumeSnapshot,
    kept: &VolumeSnapshotData,
    which: impl Fn(&VolumeSnapshotCopy) -> bool,
) -> Decision<()> {
    for copy in &mut value.copies {
        if copy.state == VolumeSnapshotCopyState::Failed || !which(copy) {
            continue;
        }
        let data = kept.copies.get(&copy.node_id).ok_or(StoreError::Corrupt)?;
        copy.state = VolumeSnapshotCopyState::Removing;
        stage(plan, work_key(data), Some(object));
    }
    Ok(())
}

/// Take a copy off its node's ledger. The caller gives the bytes back to the
/// project, once for the whole plan.
fn release(
    plan: &mut Plan,
    reader: &impl Reader,
    copy: &VolumeSnapshotCopyData,
    at: Timestamp,
) -> Decision<u64> {
    let node = obj(Collection::Nodes, copy.node.node_id);
    let Resource::Node(node) = required(reader, node)? else {
        return Err(StoreError::Corrupt.into());
    };
    let bytes = copy.reserved_bytes;
    ClusterReservations::new(reader, at).release_volume(plan, &node, copy.id, bytes)?;
    stage(plan, CopyIdentityKey::new(copy.id), CopyOwner::Retired);
    stage(plan, work_key(copy), None);
    Ok(bytes)
}

/// Give back what lost nodes had, for a snapshot that goes.
pub(super) fn sweep(
    plan: &mut Plan,
    reader: &impl Reader,
    value: &mut VolumeSnapshot,
    kept: &mut VolumeSnapshotData,
    at: Timestamp,
) -> Decision<u64> {
    let mut freed = 0;
    for copy in &value.copies {
        if copy.state == VolumeSnapshotCopyState::Failed {
            if let Some(data) = kept.copies.remove(&copy.node_id) {
                freed += release(plan, reader, &data, at)?;
            }
        }
    }
    value
        .copies
        .retain(|copy| copy.state != VolumeSnapshotCopyState::Failed);
    Ok(freed)
}

fn report(
    reader: &impl Reader,
    object: Object,
    node: NodeActor,
    copy_id: Uuid,
    report: VolumeSnapshotCopyReport,
    at: Timestamp,
) -> Decision<Plan> {
    use VolumeSnapshotCopyState::*;
    let mut value = row(reader, object)?;
    let mut kept =
        super::snapshots::data(reader, object)?.ok_or(ErrorCode::VolumeReportAuthority)?;
    let mine = |copy: &&mut VolumeSnapshotCopyData| copy.node == node && copy.id == copy_id;
    let Some(data) = kept.copies.get_mut(&node.node_id).filter(mine) else {
        return Err(ErrorCode::VolumeReportAuthority.into());
    };
    let index = position(&value, node.node_id).ok_or(StoreError::Corrupt)?;
    let copy = &mut value.copies[index];
    let mut plan = Plan::new(Applied::Empty);
    match (copy.state, report) {
        (Copying, VolumeSnapshotCopyReport::Stored { stored_bytes }) => {
            let (old, new) = (data.reserved_bytes, stored_bytes.min(data.reserved_bytes));
            let current = mutation::cluster_view::node_at(reader, node)?;
            let mut charged = Plan::new(Applied::Empty);
            let cluster = ClusterReservations::new(reader, at);
            match cluster.charge_volume(&mut charged, &current, copy_id, new) {
                Ok(()) => {
                    quota(&mut charged, reader, value.project, old, new)?;
                    data.reserved_bytes = new;
                    plan = charged;
                }
                // A node over its budget keeps the larger charge.
                Err(Failure::Rejected(_)) => {}
                Err(error) => return Err(error),
            }
            stage(&mut plan, work_key(data), None);
            copy.state = Ready;
            copy.stored_bytes = Some(new);
            copy.checked_at = Some(maintenance::clock(reader)?.at);
            stage(&mut plan, SnapshotDataKey::new(object), Some(kept));
            publish(&mut plan, object, value)?;
        }
        (Copying | Ready, VolumeSnapshotCopyReport::Failed { failure }) => {
            let freed = release(&mut plan, reader, data, at)?;
            quota(&mut plan, reader, value.project, freed, 0)?;
            copy.state = Failed;
            copy.stored_bytes = None;
            copy.failure = Some(failure);
            kept.copies.remove(&node.node_id);
            judge(&mut value, &kept);
            stage(&mut plan, SnapshotDataKey::new(object), Some(kept));
            publish(&mut plan, object, value)?;
        }
        // One that was given up may answer that it failed first.
        (Removing, VolumeSnapshotCopyReport::Removed | VolumeSnapshotCopyReport::Failed { .. }) => {
            let freed = release(&mut plan, reader, data, at)?;
            kept.copies.remove(&node.node_id);
            value.copies.remove(index);
            ending(&mut plan, reader, object, value, kept, freed, at)?;
        }
        // The same answer again.
        (Ready, VolumeSnapshotCopyReport::Stored { .. }) => {}
        _ => return Err(ErrorCode::VolumeReportStale.into()),
    }
    plan.outcome = Applied::Empty;
    Ok(plan)
}

/// The node of a copy is gone, or came back without it.
pub(super) fn mark_lost(
    plan: &mut Plan,
    value: &mut VolumeSnapshot,
    kept: &VolumeSnapshotData,
    node: NodeActor,
    copy_id: Uuid,
) -> Decision<()> {
    let data = kept.copies.get(&node.node_id);
    let data = data.filter(|data| data.id == copy_id && data.node == node);
    let data = data.ok_or(StoreError::Corrupt)?;
    let index = position(value, node.node_id).ok_or(StoreError::Corrupt)?;
    let copy = &mut value.copies[index];
    copy.state = VolumeSnapshotCopyState::Failed;
    copy.failure = Some(VolumeSnapshotCopyFailure::NodeLost);
    stage(plan, work_key(data), None);
    Ok(())
}

/// What the node has to do for the copy with this ID.
pub(super) fn task(
    value: &VolumeSnapshot,
    kept: &VolumeSnapshotData,
    copy_id: Uuid,
) -> Decision<(NodeActor, VolumeSnapshotTask)> {
    let data = kept.copies.values().find(|copy| copy.id == copy_id);
    let data = data.ok_or(StoreError::Corrupt)?;
    let index = position(value, data.node.node_id).ok_or(StoreError::Corrupt)?;
    let task = match value.copies[index].state {
        VolumeSnapshotCopyState::Copying => VolumeSnapshotTask::Receive {
            copy_id,
            source: kept.node,
        },
        VolumeSnapshotCopyState::Removing => VolumeSnapshotTask::Discard { copy_id },
        _ => return Err(StoreError::Corrupt.into()),
    };
    Ok((data.node, task))
}
