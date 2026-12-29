//! A volume's move to another node.
//!
//! The current copy stays under [`VolumeCopyKey`], the only place a writer is
//! granted from. The second copy lives inside the move's own record until
//! [`switch`] exchanges them in one plan, so at every committed state exactly
//! one copy can be written.

use super::keys::MoveKey;
use super::*;

/// Careful speeds for an estimate made before anything was measured.
const COPY_BYTES_PER_SECOND: u64 = 50_000_000;
const COMPARE_BYTES_PER_SECOND: u64 = 150_000_000;
/// Stopping the service, releasing its volume and starting it again.
const RESTART_SECONDS: u64 = 30;
const PAGE: usize = 128;

pub(in crate::apply) fn of(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<VolumeMove>> {
    Ok(view(reader).get(&MoveKey(object))?.flatten())
}

/// The second copy, with the move that holds it.
pub(super) fn other(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<(VolumeMove, VolumeCopy)>> {
    Ok(of(reader, object)?.and_then(|record| record.other.map(|copy| (record, copy))))
}

/// No writer is granted while the last difference is copied.
pub(super) fn holds_writer(reader: &impl Reader, object: Object) -> StorageResult<bool> {
    Ok(of(reader, object)?.is_some_and(|record| record.status.phase == VolumeMovePhase::Finishing))
}

/// Refuse a change that a move in progress could not follow.
pub(super) fn ensure_settled(reader: &impl Reader, object: Object) -> Decision<()> {
    if is_open(reader, object)? {
        return Err(ErrorCode::VolumeMoving.into());
    }
    Ok(())
}

/// Whether the volume is still to switch.
pub(super) fn is_open(reader: &impl Reader, object: Object) -> StorageResult<bool> {
    Ok(of(reader, object)?.is_some_and(|record| record.status.phase.is_open()))
}

/// Refuse to lose track of a second copy.
pub(super) fn ensure_single(reader: &impl Reader, object: Object) -> Decision<()> {
    if other(reader, object)?.is_some() {
        return Err(ErrorCode::VolumeMoving.into());
    }
    Ok(())
}

/// The volume as the node with the second copy handles it: a detached copy
/// of its own size, to be provisioned and later deleted.
pub(super) fn other_row(
    reader: &impl Reader,
    row: &Volume,
    record: &VolumeMove,
    copy: &VolumeCopy,
) -> Decision<Volume> {
    let mut row = row.clone();
    row.spec.size_bytes = copy.reserved_bytes;
    // This copy is filled by the move, not from the snapshot.
    row.restored_from = None;
    row.spec.placement = VolumePlacement::Local {
        node_id: copy.node.node_id,
    };
    // The volume may grow while this copy's last operation is outstanding.
    if let Some(dispatch) = copy.dispatch {
        row.generation = dispatch.generation;
    }
    row.state = if removable(reader, record)? {
        VolumeState::Deleting
    } else {
        VolumeState::Desired
    };
    Ok(row)
}

/// The second copy as its node may handle it now. A removal that was allowed
/// earlier is withheld while the volume itself is not there.
pub(super) fn other_copy(
    reader: &impl Reader,
    record: &VolumeMove,
    mut copy: VolumeCopy,
) -> Decision<VolumeCopy> {
    let deletes = |dispatch: &VolumeDispatch| dispatch.operation == VolumeOperation::Delete;
    if copy.dispatch.as_ref().is_some_and(deletes) && !removable(reader, record)? {
        copy.dispatch = None;
    }
    Ok(copy)
}

/// Whether the second copy may be deleted now. Without the volume itself it
/// may hold the only data that is left, and only a person gives that up.
fn removable(reader: &impl Reader, record: &VolumeMove) -> Decision<bool> {
    Ok(record.status.phase == VolumeMovePhase::Removing
        && (record.given_up || present(reader, record.object)?))
}

fn save(plan: &mut Plan, reader: &impl Reader, object: Object, record: VolumeMove) -> Decision<()> {
    let current = copy(reader, object)?;
    save_with(plan, object, row(reader, object)?, current, record)
}

fn save_with(
    plan: &mut Plan,
    object: Object,
    mut value: Volume,
    current: Option<VolumeCopy>,
    record: VolumeMove,
) -> Decision<()> {
    value.relocation = Some(record.status);
    // The volume's own row keeps how the move ended.
    let open = record.status.phase != VolumeMovePhase::Ended;
    stage(plan, MoveKey(object), open.then_some(record));
    publish(plan, object, value, current)
}

fn node(reader: &impl Reader, node_id: Uuid) -> Decision<Option<Node>> {
    match reader.get(&RecordKey::Subject(Subject::Object(obj(
        Collection::Nodes,
        node_id,
    ))))? {
        Some(Record::Resource(Resource::Node(node))) => Ok(Some(node)),
        _ => Ok(None),
    }
}

/// The workloads that name the volume.
fn consumers(reader: &impl Reader, project: ProjectScope, id: Uuid) -> StorageResult<Vec<Object>> {
    reader
        .objects(references(project, id), None, usize::MAX)?
        .into_iter()
        .map(|(_, record)| match record {
            Record::Grant(consumer) => Ok(consumer),
            _ => Err(StoreError::Corrupt),
        })
        .collect()
}

/// Whether `node` is up, on the cluster network and takes work.
fn reachable(reader: &impl Reader, node: &Node) -> Decision<bool> {
    // A draining node is told neither to stop a service nor to let go of its
    // volume, so a move would only keep the service down.
    Ok(!node.cluster.placement.draining && answers(reader, node)?)
}

fn answers(reader: &impl Reader, node: &Node) -> Decision<bool> {
    Ok(node.cluster.state == NodeState::Active
        && !node.cluster.placement.fenced
        && network::mesh_admitted(
            reader,
            node,
            maintenance::clock(reader)?.at,
            network::Gate::Committed,
        )?)
}

/// What keeps the volume from switching to `target` now. Asked before the
/// move starts and again before its services stop for it.
fn obstacle(
    reader: &impl Reader,
    value: &Volume,
    current: Option<VolumeCopy>,
    target: Uuid,
) -> Decision<Option<VolumeMoveBlock>> {
    use VolumeMoveBlock::*;
    let Some(current) = current.filter(|copy| {
        value.state == VolumeState::Desired
            && !copy.stale
            && !copy.ownership_uncertain
            && copy.observed_bytes == Some(value.spec.size_bytes)
            && !copy.attachment.is_some_and(|attachment| attachment.held)
    }) else {
        return Ok(Some(VolumeNotReady));
    };
    if value.spec.placement
        != (VolumePlacement::Local {
            node_id: current.node.node_id,
        })
    {
        return Ok(Some(PlacementUnsupported));
    }
    if target == current.node.node_id {
        return Ok(Some(SameNode));
    }
    let source = match node(reader, current.node.node_id)? {
        Some(source) if source.cluster.roles.control => return Ok(Some(PlacementUnsupported)),
        Some(source) if reachable(reader, &source)? => source,
        _ => return Ok(Some(SourceUnavailable)),
    };
    let Some(target) = node(reader, target)? else {
        return Ok(Some(NodeNotFound));
    };
    let cluster = &target.cluster;
    if cluster.roles.control
        || target.inventory.platform != HostPlatform::Linux
        || !cluster.roles.host.contains(&HostRole::Volume)
        || !cluster.roles.host.contains(&HostRole::Container)
        || cluster.tenancy
            != (NodeTenancy::Dedicated {
                organisation_id: value.project.organisation_id,
            })
    {
        return Ok(Some(NodeUnsuitable));
    }
    if !reachable(reader, &target)? {
        return Ok(Some(NodeUnavailable));
    }
    // Earlier software would leave the move standing still.
    let moves = |node: &Node| node.inventory.features.contains(VOLUME_MOVE_FEATURE);
    if !moves(&source) || !moves(&target) {
        return Ok(Some(NodeOutdated));
    }
    for consumer in consumers(reader, value.project, value.id)? {
        let service = permanent::row(reader, consumer)?;
        if service.state != PermanentState::Desired {
            continue;
        }
        if service.spec.kind() != PermanentKind::Service {
            return Ok(Some(PlacementUnsupported));
        }
        if service.spec.volume_ids().len() > 1 {
            return Ok(Some(SeveralVolumes));
        }
        if !container::placement::fits_on(reader, &environment::Holds, &service, &target)? {
            return Ok(Some(ServiceDoesNotFit));
        }
    }
    Ok(None)
}

fn expected_downtime(size_bytes: u64) -> u64 {
    RESTART_SECONDS + size_bytes.div_ceil(COMPARE_BYTES_PER_SECOND)
}

/// What a move to `target` would do. Whoever may start one may ask.
pub(in crate::apply) fn preview(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
    target: Uuid,
) -> Decision<View> {
    let action = route(OperationId::EditVolume).action();
    check(reader, identity, action, Target::Object(object))?;
    let value = row(reader, object)?;
    let current = copy(reader, object)?;
    let block = start_obstacle(reader, object, &value, current, target)?;
    let readable = !identity.write_only();
    let mut services = Vec::new();
    for consumer in consumers(reader, value.project, value.id)? {
        if !permanent::row(reader, consumer)?.spec.stopped() {
            services.push(consumer.id);
        }
    }
    Ok(View::VolumeMovePreview(VolumeMovePreview {
        block,
        size_bytes: readable.then_some(value.spec.size_bytes),
        services: readable.then_some(services),
        copy_seconds: value.spec.size_bytes.div_ceil(COPY_BYTES_PER_SECOND),
        downtime_seconds: expected_downtime(value.spec.size_bytes),
    }))
}

fn start_obstacle(
    reader: &impl Reader,
    object: Object,
    value: &Volume,
    current: Option<VolumeCopy>,
    target: Uuid,
) -> Decision<Option<VolumeMoveBlock>> {
    if other(reader, object)?.is_some() {
        return Ok(Some(VolumeMoveBlock::MoveInProgress));
    }
    // Its record names the node that its server runs on.
    if database::of_data(reader, value.project, value.id)?.is_some() {
        return Ok(Some(VolumeMoveBlock::PlacementUnsupported));
    }
    if snapshots::in_progress(reader, object)? {
        return Ok(Some(VolumeMoveBlock::SnapshotInProgress));
    }
    if let Some(block) = obstacle(reader, value, current, target)? {
        return Ok(Some(block));
    }
    let target = node(reader, target)?.ok_or(StoreError::Corrupt)?;
    let cluster = ClusterReservations::reading(reader);
    Ok(cluster
        .probe_volume(&target, value.spec.size_bytes)?
        .is_none()
        .then_some(VolumeMoveBlock::NodeFull))
}

pub(super) struct Request {
    pub(super) id: Uuid,
    pub(super) copy_id: Uuid,
    pub(super) node_id: Uuid,
    pub(super) keep_seconds: u64,
}

/// Reserve the second copy. The volume stays where it is.
pub(super) fn start(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    value: Volume,
    current: Option<VolumeCopy>,
    request: Request,
) -> Decision<Plan> {
    let Request {
        id,
        copy_id,
        node_id: target,
        keep_seconds,
    } = request;
    if id.is_nil() || copy_id.is_nil() || keep_seconds > MAX_VOLUME_MOVE_KEEP_SECONDS {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if view(reader).contains(&CopyIdentityKey::new(copy_id))? {
        return Err(ErrorCode::AlreadyExists.into());
    }
    match start_obstacle(reader, object, &value, current, target)? {
        None => {}
        Some(VolumeMoveBlock::MoveInProgress) => return Err(ErrorCode::VolumeMoving.into()),
        Some(VolumeMoveBlock::SnapshotInProgress) => {
            return Err(ErrorCode::VolumeSnapshotInProgress.into())
        }
        Some(_) => return Err(ErrorCode::VolumeMoveRefused.into()),
    }
    let from = current.ok_or(StoreError::Corrupt)?.node;
    let target = node(reader, target)?.ok_or(StoreError::Corrupt)?;
    let to = NodeActor {
        node_id: target.id,
        incarnation: target.cluster.incarnation,
    };
    let bytes = value.spec.size_bytes;
    let mut plan = Plan::new(Applied::Empty);
    ClusterReservations::new(reader, at).charge_volume(&mut plan, &target, copy_id, bytes)?;
    stage(
        &mut plan,
        CopyIdentityKey::new(copy_id),
        CopyOwner::Live(object),
    );
    let copy = VolumeCopy {
        id: copy_id,
        node: to,
        reserved_bytes: bytes,
        engine_id: Some(moved_volume_engine_id(object, copy_id)),
        engine_generation: value.generation,
        engine_consumer: copy_id,
        provision_started: false,
        provisioned: false,
        ownership_uncertain: false,
        refusal: None,
        stale: false,
        answered_epoch: None,
        observed_bytes: None,
        observed_sequence: 0,
        epoch: 1,
        attachment: None,
        dispatch: None,
        no_room: false,
    };
    write_floor(&mut plan, object, copy, false);
    bump_floor_revision(&mut plan, reader, to.node_id)?;
    let record = VolumeMove {
        object,
        from,
        to,
        status: VolumeMoveStatus {
            id,
            from_node_id: from.node_id,
            to_node_id: to.node_id,
            phase: VolumeMovePhase::Copying,
            moved: false,
            failure: None,
            waiting: None,
            first_copy: None,
            downtime_seconds: expected_downtime(bytes),
            keep_seconds,
            remove_at: None,
        },
        other: Some(copy),
        access: None,
        sent: None,
        received: None,
        failures: 0,
        given_up: false,
    };
    save_with(&mut plan, object, value, current, record)?;
    Ok(plan)
}

/// Give the second copy up. The service may start where the volume is.
fn abandon(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    mut record: VolumeMove,
    failure: VolumeMoveFailure,
) -> Decision<Plan> {
    let copy = record.other.ok_or(StoreError::Corrupt)?;
    record.status.failure = Some(failure);
    record.status.waiting = None;
    record.access = None;
    record.sent = None;
    record.received = None;
    // Only a copy the node was never told about is gone without its word.
    let untouched = !copy.provision_started && !copy.stale && copy.dispatch.is_none();
    if untouched && live_copy_node(reader, copy).is_ok() {
        return removed(reader, at, object, record);
    }
    record.status.phase = VolumeMovePhase::Removing;
    let mut plan = Plan::new(Applied::Empty);
    save(&mut plan, reader, object, record)?;
    Ok(plan)
}

/// The second copy no longer exists. Return its space.
fn removed(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    mut record: VolumeMove,
) -> Decision<Plan> {
    let copy = record.other.take().ok_or(StoreError::Corrupt)?;
    let mut plan = release_copy(reader, copy, at)?;
    stage(&mut plan, CopyIdentityKey::new(copy.id), CopyOwner::Retired);
    write_floor(&mut plan, object, copy, true);
    bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
    record.status.phase = VolumeMovePhase::Ended;
    save(&mut plan, reader, object, record)?;
    Ok(plan)
}

fn named(reader: &impl Reader, object: Object, id: Uuid) -> Decision<VolumeMove> {
    of(reader, object)?
        .filter(|record| record.status.id == id)
        .ok_or_else(|| ErrorCode::NotFound.into())
}

/// The state of move `id`, also once it is over.
fn status(reader: &impl Reader, object: Object, id: Uuid) -> Decision<VolumeMoveStatus> {
    row(reader, object)?
        .relocation
        .filter(|status| status.id == id)
        .ok_or_else(|| ErrorCode::NotFound.into())
}

/// A request that is already met changes nothing.
fn unchanged(reader: &impl Reader, object: Object) -> Decision<Plan> {
    let value = row(reader, object)?;
    Ok(Plan::new(Applied::Resource(Resource::Volume(Box::new(
        value,
    )))))
}

pub(super) fn cancel(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    id: Uuid,
) -> Decision<Plan> {
    let status = status(reader, object, id)?;
    if status.moved {
        return Err(ErrorCode::VolumeMoveFinished.into());
    }
    if !status.phase.is_open() {
        return unchanged(reader, object);
    }
    let record = named(reader, object, id)?;
    abandon(reader, at, object, record, VolumeMoveFailure::Cancelled)
}

/// Stop keeping the second copy. `even_if_last` also gives it up while the
/// volume itself is not there.
pub(super) fn remove_copy(
    reader: &impl Reader,
    object: Object,
    id: Uuid,
    even_if_last: bool,
) -> Decision<Plan> {
    let status = status(reader, object, id)?;
    if status.phase.is_open() {
        return Err(ErrorCode::VolumeMoving.into());
    }
    if status.phase == VolumeMovePhase::Ended {
        return unchanged(reader, object);
    }
    if !even_if_last && !present(reader, object)? {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let mut record = named(reader, object, id)?;
    let before = record;
    record.status.phase = VolumeMovePhase::Removing;
    record.given_up |= even_if_last;
    if record == before {
        return unchanged(reader, object);
    }
    let mut plan = Plan::new(Applied::Empty);
    save(&mut plan, reader, object, record)?;
    Ok(plan)
}

/// Retire a second copy whose node will not come back. An operator says so.
pub(super) fn discard(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    object: Object,
    epoch: Version,
    record: VolumeMove,
) -> Decision<Plan> {
    let copy = record.other.ok_or(StoreError::Corrupt)?;
    if copy.epoch != epoch {
        return Err(ErrorCode::VolumeReportStale.into());
    }
    if !copy.stale {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let mut plan = removed(reader, command.at, object, record)?;
    let action = VolumeRecoveryAction::Discard;
    audit_recovery(&mut plan, reader, identity, command, object, copy, action)?;
    plan.outcome = Applied::Empty;
    Ok(plan)
}

/// The node of the second copy was removed or came back as another. The
/// copy may still exist there, so only an operator can write it off.
pub(super) fn mark_stale(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    mut record: VolumeMove,
    mut copy: VolumeCopy,
) -> Decision<()> {
    copy.stale = true;
    copy.observed_bytes = None;
    write_floor(plan, object, copy, false);
    record.other = Some(copy);
    if record.status.phase.is_open() {
        record.status.failure = Some(VolumeMoveFailure::TargetFailed);
        record.status.waiting = None;
        record.status.phase = VolumeMovePhase::Removing;
        record.access = None;
        record.sent = None;
        record.received = None;
    }
    save(plan, reader, object, record)
}

/// Engine work on the second copy, if that is the copy `command` names.
/// Nothing here can attach it.
pub(super) fn engine_step(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Option<Plan>> {
    let (object, copy_id) = match command.mutation {
        Mutation::BeginVolumeOperation {
            object, copy_id, ..
        } => (object, copy_id),
        Mutation::ReportVolume { object, report } => (object, report.copy_id),
        _ => return Ok(None),
    };
    let Some((mut record, mut copy)) =
        other(reader, object)?.filter(|(_, copy)| copy.id == copy_id)
    else {
        return Ok(None);
    };
    if copy.stale || !matches!(identity, Identity::Node(node) if node == copy.node) {
        return Err(ErrorCode::VolumeReportAuthority.into());
    }
    let seen = other_row(reader, &row(reader, object)?, &record, &copy)?;
    let mut plan = Plan::new(Applied::Empty);
    match command.mutation {
        Mutation::BeginVolumeOperation {
            generation,
            epoch,
            operation,
            ..
        } => {
            if generation != seen.generation || epoch != copy.epoch {
                return Err(ErrorCode::VolumeReportStale.into());
            }
            if gives_way(&copy, operation) {
                copy.dispatch = None;
            }
            if let Some(dispatch) = copy.dispatch {
                if dispatch.operation != operation
                    || other_copy(reader, &record, copy)?.dispatch.is_none()
                {
                    return Err(ErrorCode::VolumeNotReady.into());
                }
                return Ok(Some(Plan::new(Applied::VolumeDispatch(dispatch))));
            }
            if !matches!(
                operation,
                VolumeOperation::Provision | VolumeOperation::Observe | VolumeOperation::Delete
            ) {
                return Err(ErrorCode::VolumeNotReady.into());
            }
            let dispatch = begin(&mut plan, reader, &seen, &mut copy, operation)?;
            record.other = Some(copy);
            stage(&mut plan, MoveKey(object), Some(record));
            plan.outcome = Applied::VolumeDispatch(dispatch);
        }
        Mutation::ReportVolume { report, .. } => {
            let before = copy;
            let deleted = apply_report(&mut plan, reader, object, &seen, &mut copy, report)?;
            if copy == before {
                return Ok(Some(plan));
            }
            record.other = Some(copy);
            if copy.no_room && record.status.phase.is_open() {
                // The volume is better off where it is than waiting for room.
                let failure = VolumeMoveFailure::TargetFull;
                return failed(reader, command.at, object, record, failure, true).map(Some);
            }
            if deleted {
                return removed(reader, command.at, object, record).map(Some);
            }
            if copy.answered_epoch != before.answered_epoch {
                write_floor(&mut plan, object, copy, false);
                bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
            }
            save(&mut plan, reader, object, record)?;
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    Ok(Some(plan))
}

/// Whether the volume itself is there, so that another copy may go: whole,
/// and on a node that answers.
fn present(reader: &impl Reader, object: Object) -> Decision<bool> {
    let Some(copy) = copy(reader, object)?
        .filter(|copy| !copy.stale && !copy.ownership_uncertain && copy.observed_bytes.is_some())
    else {
        return Ok(false);
    };
    match node(reader, copy.node.node_id)? {
        Some(node) if node.cluster.incarnation == copy.node.incarnation => answers(reader, &node),
        _ => Ok(false),
    }
}

/// Whether the second copy could become the volume.
fn whole(copy: &VolumeCopy) -> bool {
    copy.provisioned
        && !copy.stale
        && !copy.ownership_uncertain
        && copy.refusal.is_none()
        && copy.dispatch.is_none()
        && copy.observed_bytes == Some(copy.reserved_bytes)
}

/// Whether the volume has no writer and cannot get one behind this check.
fn released(copy: &VolumeCopy) -> bool {
    !copy.stale && !copy.ownership_uncertain && copy.attachment.is_none() && copy.dispatch.is_none()
}

fn job(
    reader: &impl Reader,
    record: &VolumeMove,
    actor: NodeActor,
) -> Decision<Option<VolumeMoveJob>> {
    let (Some(target), Some(source)) = (record.other, copy(reader, record.object)?) else {
        return Ok(None);
    };
    let pass = match record.status.phase {
        VolumeMovePhase::Copying if record.status.first_copy.is_none() => VolumeMovePass::First,
        VolumeMovePhase::Finishing if released(&source) => VolumeMovePass::Final,
        _ => return Ok(None),
    };
    if !whole(&target) || source.stale {
        return Ok(None);
    }
    let (side, mine, peer) = if actor == record.to {
        (VolumeMoveSide::Target, target, record.from)
    } else if record.access.is_some() {
        (VolumeMoveSide::Source, source, record.to)
    } else {
        return Ok(None);
    };
    let floor = view(reader)
        .get(&FloorKey {
            node_id: actor.node_id,
            volume_id: mine.engine_volume(record.object),
        })?
        .filter(|floor| floor.copy_id == mine.id && !floor.deleted)
        .ok_or(StoreError::Corrupt)?;
    Ok(Some(VolumeMoveJob {
        id: record.status.id,
        side,
        pass,
        peer,
        floor,
        engine_consumer: mine.engine_consumer,
        access: record.access,
    }))
}

/// The next pass this node takes part in, in a stable order.
pub(in crate::apply) fn work(
    reader: &impl Reader,
    identity: Identity,
    mut after: Option<Uuid>,
) -> Decision<View> {
    let actor = host(reader, identity)?;
    loop {
        let page = reader.objects(Collection::VolumeMoves, after, PAGE)?;
        let last = page.len() < PAGE;
        for (index, record) in page {
            after = Some(index.id);
            let Record::VolumeMove(record) = record else {
                return Err(StoreError::Corrupt.into());
            };
            if record.from != actor && record.to != actor {
                continue;
            }
            if let Some(job) = job(reader, &record, actor)? {
                return Ok(View::VolumeMoveWork {
                    work: Some(Box::new((record.object, job))),
                    next_after: after,
                });
            }
        }
        if last {
            return Ok(View::VolumeMoveWork {
                work: None,
                next_after: None,
            });
        }
    }
}

/// One node's word about its half.
pub(super) fn report(
    reader: &impl Reader,
    identity: Identity,
    at: Timestamp,
    object: Object,
    id: Uuid,
    report: VolumeMoveReport,
) -> Decision<Plan> {
    use VolumeMoveReport::*;
    let actor = host(reader, identity)?;
    let mut record = named(reader, object, id)?;
    let side = if actor == record.to {
        VolumeMoveSide::Target
    } else if actor == record.from {
        VolumeMoveSide::Source
    } else {
        return Err(ErrorCode::VolumeReportAuthority.into());
    };
    let phase = record.status.phase;
    let current = copy(reader, object)?.ok_or(StoreError::Corrupt)?;
    let before = record;
    match (report, side) {
        (Access { digest }, VolumeMoveSide::Target) if phase.is_open() => {
            record.access = Some(digest);
        }
        (
            FirstCopied {
                sent_bytes,
                seconds,
            },
            VolumeMoveSide::Target,
        ) if phase == VolumeMovePhase::Copying => {
            if sent_bytes > MAX_VOLUME_BYTES || seconds > MAX_API_INTEGER {
                return Err(ErrorCode::InvalidRequest.into());
            }
            record.failures = 0;
            record.status.first_copy = Some(VolumeMoveFirstCopy {
                sent_bytes,
                seconds,
            });
            // The last pass reads what the first one read and sends less.
            record.status.downtime_seconds = RESTART_SECONDS.saturating_add(seconds);
        }
        (Sent { proof }, VolumeMoveSide::Source)
            if phase == VolumeMovePhase::Finishing
                && released(&current)
                && proof.epoch == current.epoch =>
        {
            record.sent = Some(proof);
        }
        (Received { digest }, VolumeMoveSide::Target) if phase == VolumeMovePhase::Finishing => {
            record.received = Some(digest);
        }
        (Failed { failure }, _) if phase.is_open() => {
            use VolumeMoveFailure::*;
            let own = match side {
                VolumeMoveSide::Source => failure == SourceFailed,
                VolumeMoveSide::Target => {
                    matches!(failure, TargetFailed | TargetFull | ChecksumMismatch)
                }
            };
            if !own {
                return Err(ErrorCode::InvalidRequest.into());
            }
            return failed(reader, at, object, record, failure, failure == TargetFull);
        }
        _ => return Err(ErrorCode::VolumeReportStale.into()),
    }
    if record == before {
        return Ok(Plan::new(Applied::Empty));
    }
    if let (Some(sent), Some(received)) = (record.sent, record.received) {
        if sent.digest != received {
            let failure = VolumeMoveFailure::ChecksumMismatch;
            return failed(reader, at, object, record, failure, false);
        }
        if record.other.is_some_and(|copy| copy.dispatch.is_some()) {
            // Its answer names the volume as it is before the switch. The
            // nodes repeat the pass until the move goes on.
            return Err(ErrorCode::VolumeNotReady.into());
        }
        if sent.epoch == current.epoch && released(&current) {
            return switch(reader, at, object, record, current);
        }
        record.sent = None;
        record.received = None;
    }
    let mut plan = Plan::new(Applied::Empty);
    save(&mut plan, reader, object, record)?;
    Ok(plan)
}

fn failed(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    mut record: VolumeMove,
    failure: VolumeMoveFailure,
    last: bool,
) -> Decision<Plan> {
    record.failures = record.failures.saturating_add(1);
    record.sent = None;
    record.received = None;
    if (last || record.failures >= MAX_VOLUME_MOVE_FAILURES) && !source_lost(reader, object)? {
        return abandon(reader, at, object, record, failure);
    }
    let mut plan = Plan::new(Applied::Empty);
    save(&mut plan, reader, object, record)?;
    Ok(plan)
}

/// With the source gone for good the second copy may be all that is left.
/// Only a person gives that up.
fn source_lost(reader: &impl Reader, object: Object) -> StorageResult<bool> {
    Ok(copy(reader, object)?.is_some_and(|copy| copy.stale))
}

/// Exchange the two copies. This one plan is the whole switch: before it the
/// old copy is the volume, after it the new one.
fn switch(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    mut record: VolumeMove,
    old: VolumeCopy,
) -> Decision<Plan> {
    let new = record.other.ok_or(StoreError::Corrupt)?;
    let mut value = row(reader, object)?;
    value.spec.placement = VolumePlacement::Local {
        node_id: new.node.node_id,
    };
    let fits = whole(&new)
        && value.state == VolumeState::Desired
        && new.observed_bytes == Some(value.spec.size_bytes)
        && match mutation::cluster_view::node_at(reader, new.node) {
            Ok(node) => candidate(&ClusterReservations::reading(reader), &node, &value).is_ok(),
            Err(Failure::Rejected(_)) => false,
            Err(error) => return Err(error),
        };
    if !fits {
        return abandon(reader, at, object, record, VolumeMoveFailure::TargetFailed);
    }
    value.generation = value.generation.checked_add(1).ok_or(StoreError::Corrupt)?;
    record.other = Some(old);
    record.access = None;
    record.status.moved = true;
    record.status.phase = VolumeMovePhase::Keeping;
    record.status.remove_at = Some(
        maintenance::clock(reader)?
            .at
            .saturating_add(record.status.keep_seconds),
    );
    let mut plan = Plan::new(Applied::Empty);
    for copy in [old, new] {
        write_floor(&mut plan, object, copy, false);
        bump_floor_revision(&mut plan, reader, copy.node.node_id)?;
    }
    save_with(&mut plan, object, value, Some(new), record)?;
    Ok(plan)
}

/// Whether control has something to decide for this move.
fn due(reader: &impl Reader, record: &VolumeMove) -> Decision<bool> {
    Ok(match record.status.phase {
        VolumeMovePhase::Copying if record.status.first_copy.is_some() => {
            let value = row(reader, record.object)?;
            let current = copy(reader, record.object)?;
            let block = obstacle(reader, &value, current, record.to.node_id)?;
            block.is_none() || block != record.status.waiting
        }
        VolumeMovePhase::Keeping => {
            let now = maintenance::clock(reader)?.at;
            record.status.remove_at.is_some_and(|at| at <= now) && present(reader, record.object)?
        }
        _ => false,
    })
}

/// The moves that are not over, for control to drive.
pub(in crate::apply) fn moves(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
) -> Decision<View> {
    scheduler_control(reader, identity)?;
    let page = reader.objects(Collection::VolumeMoves, after, PAGE)?;
    let next_after = (page.len() == PAGE)
        .then(|| page.last().map(|(index, _)| index.id))
        .flatten();
    let mut items = Vec::new();
    for (_, record) in page {
        let Record::VolumeMove(record) = record else {
            return Err(StoreError::Corrupt.into());
        };
        if record.status.phase != VolumeMovePhase::Ended {
            items.push(VolumeMoveStep {
                object: record.object,
                id: record.status.id,
                phase: record.status.phase,
                downtime_seconds: record.status.downtime_seconds,
                due: due(reader, &record)?,
            });
        }
    }
    Ok(View::VolumeMoves { items, next_after })
}

/// Take the step that is due. `give_up` ends a last part that takes too long.
pub(super) fn advance(
    reader: &impl Reader,
    at: Timestamp,
    object: Object,
    id: Uuid,
    give_up: bool,
    rules: CommandRules,
) -> Decision<Plan> {
    let mut record = named(reader, object, id)?;
    let mut plan = Plan::new(Applied::Empty);
    match record.status.phase {
        VolumeMovePhase::Copying if record.status.first_copy.is_some() => {
            let value = row(reader, object)?;
            let current = copy(reader, object)?;
            let block = obstacle(reader, &value, current, record.to.node_id)?;
            let block = block.or_else(|| {
                (!record.other.as_ref().is_some_and(whole))
                    .then_some(VolumeMoveBlock::NodeUnavailable)
            });
            if block.is_some() {
                if block == record.status.waiting {
                    return Ok(plan);
                }
                record.status.waiting = block;
            } else {
                record.status.waiting = None;
                record.status.phase = VolumeMovePhase::Finishing;
                record.failures = 0;
                for consumer in consumers(reader, value.project, value.id)? {
                    permanent::replace_execution(&mut plan, reader, consumer, rules)?;
                }
            }
        }
        VolumeMovePhase::Finishing if give_up && !source_lost(reader, object)? => {
            plan = abandon(reader, at, object, record, VolumeMoveFailure::TimedOut)?;
            plan.outcome = Applied::Empty;
            return Ok(plan);
        }
        VolumeMovePhase::Keeping if due(reader, &record)? => {
            record.status.phase = VolumeMovePhase::Removing;
        }
        _ => return Ok(plan),
    }
    save(&mut plan, reader, object, record)?;
    plan.outcome = Applied::Empty;
    Ok(plan)
}
