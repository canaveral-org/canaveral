//! Snapshots that a volume gets by itself, and how many of them stay.
//!
//! Nothing here runs on a timer. The node of the volume asks control for its
//! snapshot work anyway, and control then looks for a volume whose time has
//! come. A node that was off is asked once, not once for each time it missed.

use super::snapshots::{create, data, may_copy, obstacle, remove};
use super::*;

const HOUR: Timestamp = 60 * 60;

/// The schedule, if a snapshot can be made for it now. A volume that cannot
/// have one yet stays due, so its `next_at` in the past shows that.
fn due(
    reader: &impl Reader,
    object: Object,
    value: &Volume,
    node: NodeActor,
    at: Timestamp,
) -> Decision<Option<VolumeSnapshotSchedule>> {
    let Some(schedule) = value.snapshot_schedule else {
        return Ok(None);
    };
    let copy = copy(reader, object)?.filter(|copy| copy.node == node);
    if copy.is_none() || schedule.due_at() > at {
        return Ok(None);
    }
    Ok(match obstacle(reader, object, value, copy)? {
        Ok(_) | Err(VolumeSnapshotBlock::VolumeUnused) => Some(schedule),
        Err(_) => None,
    })
}

/// The first volume of the node that is due.
pub(super) fn next_due(
    reader: &impl Reader,
    node: NodeActor,
    at: Timestamp,
) -> Decision<Option<Object>> {
    for (_, record) in reader.objects(floor_collection(node.node_id), None, usize::MAX)? {
        let Record::VolumeEngineFloor(floor) = record else {
            return Err(StoreError::Corrupt.into());
        };
        if floor.deleted {
            continue;
        }
        let Some(CopyOwner::Live(object)) =
            view(reader).get(&CopyIdentityKey::new(floor.copy_id))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        if due(reader, object, &row(reader, object)?, node, at)?.is_some() {
            return Ok(Some(object));
        }
    }
    Ok(None)
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
) -> Decision<Plan> {
    match command.mutation {
        Mutation::SetVolumeSnapshotSchedule { object, times } => {
            let database = database::of_data(reader, scope(object)?, object.id)?.is_some();
            may_copy(reader, identity, scope(object)?, database)?;
            set(reader, object, times, command.if_match, command.at)
        }
        Mutation::RunVolumeSnapshotSchedule {
            object,
            snapshot_id,
        } => {
            let node = host(reader, identity)?;
            run(reader, object, snapshot_id, node, command.at)
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn set(
    reader: &impl Reader,
    object: Object,
    times: Option<VolumeSnapshotTimes>,
    expected: Option<Version>,
    at: Timestamp,
) -> Decision<Plan> {
    let mut value = row(reader, object)?;
    if expected.ok_or(ErrorCode::PreconditionRequired)? != value.version {
        return Ok(Plan::new(Applied::PermanentVersionConflict {
            version: value.version,
        }));
    }
    if times.is_some_and(|times| !times.valid()) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if value.state != VolumeState::Desired {
        return Err(ErrorCode::VolumeNotReady.into());
    }
    let before = value.snapshot_schedule;
    let last_ready_at = before.and_then(|before| before.last_ready_at);
    value.snapshot_schedule = times.map(|times| VolumeSnapshotSchedule {
        every_hours: times.every_hours,
        keep: times.keep,
        next_at: last_ready_at.map_or(at, |last| {
            at.max(last.saturating_add(Timestamp::from(times.every_hours) * HOUR))
        }),
        last_ready_at,
        problem: before.and_then(|before| before.problem),
    });
    let copy = copy(reader, object)?;
    let mut plan = Plan::new(Applied::Empty);
    publish(&mut plan, object, value, copy)?;
    Ok(plan)
}

/// Start the snapshot that is due, or write down why there is none.
fn run(
    reader: &impl Reader,
    object: Object,
    snapshot_id: Uuid,
    node: NodeActor,
    at: Timestamp,
) -> Decision<Plan> {
    let project = scope(object)?;
    let mut value = row(reader, object)?;
    let mut schedule =
        due(reader, object, &value, node, at)?.ok_or(ErrorCode::VolumeReportStale)?;
    if schedule.next_at <= at {
        // The next one keeps the time of day, however late this one is.
        let every = Timestamp::from(schedule.every_hours) * HOUR;
        let missed = (at - schedule.next_at) / every;
        schedule.next_at += (missed + 1) * every;
    }
    let stored = copy(reader, object)?;
    let mut plan = Plan::new(Applied::Empty);
    if matches!(
        obstacle(reader, object, &value, stored)?,
        Err(VolumeSnapshotBlock::VolumeUnused)
    ) {
        failed(&mut schedule, VolumeSnapshotFailure::VolumeUnused, at);
    } else {
        let snapshot = volume_snapshot_object(project, snapshot_id);
        match create(reader, None, snapshot, object.id, at) {
            Ok(made) => plan = made,
            Err(Failure::Rejected(code))
                if !matches!(code, ErrorCode::AlreadyExists | ErrorCode::InvalidRequest) =>
            {
                failed(&mut schedule, VolumeSnapshotFailure::NoRoom, at);
                // An old one gives back nothing else that can be short.
                if matches!(
                    code,
                    ErrorCode::VolumeContribution
                        | ErrorCode::VolumeQuota
                        | ErrorCode::BudgetDiskExceeded
                ) {
                    // The quota counts the snapshots on every node.
                    let full = (code != ErrorCode::VolumeQuota).then_some(node.node_id);
                    make_room(&mut plan, reader, object, &mut schedule, full)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    value.snapshot_schedule = Some(schedule);
    publish(&mut plan, object, value, stored)?;
    plan.outcome = Applied::Empty;
    Ok(plan)
}

fn failed(schedule: &mut VolumeSnapshotSchedule, reason: VolumeSnapshotFailure, at: Timestamp) {
    let made_room = schedule.problem.is_some_and(|before| before.made_room);
    schedule.problem = Some(VolumeSnapshotProblem {
        at,
        reason,
        made_room,
    });
}

/// Give up one old snapshot, and no other until a new one is ready. A disk
/// that something else fills would otherwise cost them all. The newest stays,
/// and so do those that a moved volume left elsewhere if one node is `full`.
fn make_room(
    plan: &mut Plan,
    reader: &impl Reader,
    volume: Object,
    schedule: &mut VolumeSnapshotSchedule,
    full: Option<Uuid>,
) -> Decision<()> {
    let Some(problem) = schedule.problem.as_mut().filter(|now| !now.made_room) else {
        return Ok(());
    };
    let mut ready = scheduled(reader, volume)?;
    ready.pop();
    ready.retain(|value| full.is_none_or(|node_id| value.node_id == node_id));
    problem.made_room = thin(plan, reader, ready, 1)?;
    Ok(())
}

/// The snapshots that the schedule made of the volume, the oldest first.
fn scheduled(reader: &impl Reader, volume: Object) -> Decision<Vec<VolumeSnapshot>> {
    let project = scope(volume)?;
    let live = Collection::LiveVolumeSnapshots { project };
    let rows = reader.objects(live, None, usize::MAX)?;
    let mut ready: Vec<_> = rows
        .into_iter()
        .filter_map(|(_, record)| match record {
            Record::Resource(Resource::VolumeSnapshot(value))
                if value.scheduled
                    && value.volume.id == volume.id
                    && value.state == VolumeSnapshotState::Ready =>
            {
                Some(*value)
            }
            _ => None,
        })
        .collect();
    ready.sort_by_key(|value| (value.created_at, value.id));
    Ok(ready)
}

/// Remove the first `count` of these, and say whether any went. One that fills
/// a volume goes another time, and no newer one goes in its place.
fn thin(
    plan: &mut Plan,
    reader: &impl Reader,
    ready: Vec<VolumeSnapshot>,
    count: usize,
) -> Decision<bool> {
    let mut any = false;
    for value in ready.into_iter().take(count) {
        let object = volume_snapshot_object(value.project, value.id);
        let kept = data(reader, object)?.ok_or(StoreError::Corrupt)?;
        if kept.restores.is_empty() {
            remove(plan, object, value, &kept)?;
            any = true;
        }
    }
    Ok(any)
}

/// The node answered for a snapshot that the schedule asked for. Its volume
/// may have lost the schedule, or be gone.
pub(super) fn finished(
    plan: &mut Plan,
    reader: &impl Reader,
    snapshot: &VolumeSnapshot,
    failure: Option<VolumeSnapshotFailure>,
    at: Timestamp,
) -> Decision<()> {
    let volume = volume_object(snapshot.project, snapshot.volume.id);
    let mut value = match view(reader).get(&VolumeKey(volume))? {
        Some(Resource::Volume(value)) => *value,
        Some(_) => return Err(StoreError::Corrupt.into()),
        None => return Ok(()),
    };
    let Some(mut schedule) = value.snapshot_schedule else {
        return Ok(());
    };
    match failure {
        None => {
            schedule.problem = None;
            schedule.last_ready_at = Some(snapshot.created_at);
            // The new one is not in the rows yet, and it counts.
            let ready = scheduled(reader, volume)?;
            let excess = (ready.len() + 1).saturating_sub(schedule.keep.into());
            thin(plan, reader, ready, excess)?;
        }
        Some(reason) => {
            failed(&mut schedule, reason, at);
            if reason == VolumeSnapshotFailure::NoRoom {
                make_room(plan, reader, volume, &mut schedule, Some(snapshot.node_id))?;
            }
        }
    }
    value.snapshot_schedule = Some(schedule);
    let copy = copy(reader, volume)?;
    super::publish(plan, volume, value, copy)
}
