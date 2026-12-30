//! Extra copies that let a service leave a host without a gap.
//!
//! A copy moves in three committed steps. [`cover`] gives a desired slot (its
//! home slot) an extra copy with a slot number of its own. [`vacate`] tells
//! the home slot to stop and give up its reservation; ordinary placement then
//! finds it a new host. [`retire`] stops the extra copy once the home slot
//! serves again. Every copy has its own reservation throughout, so nothing is
//! reserved twice and a restart of any process finds the same next step.
//!
//! The functions here only keep the record. Which step is due is decided in
//! [`super::placement`].

use super::ServiceView;
use crate::apply::*;
use canaveral_domain_container::MAX_SERVICE_REPLICAS;

/// What the record says about one slot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::apply) struct SlotMove {
    /// The slot is an extra copy.
    pub standin: bool,
    /// The slot's copy must stop and give up its reservation.
    pub withdrawn: bool,
}

pub(in crate::apply) fn moves(reader: &dyn Reader, object: Object) -> StorageResult<ServiceMoves> {
    match ServiceView::of(object) {
        Some(service) => service.moves(&OwnerView::reader(reader)),
        None => Ok(ServiceMoves::default()),
    }
}

/// The slots of the service's extra copies, in order.
pub(in crate::apply) fn standin_slots(
    reader: &dyn Reader,
    object: Object,
) -> StorageResult<Vec<u16>> {
    Ok(moves(reader, object)?.standins.into_keys().collect())
}

/// Whether nothing needs this extra copy any more. One that serves with
/// earlier settings stays after a change, as long as those are kept for it:
/// its home slot may be starting.
pub(in crate::apply) fn over(
    value: &PermanentResource,
    rollout: &ServiceRollout,
    standin: &StandIn,
) -> bool {
    standin.retiring
        || value.state != PermanentState::Desired
        || !has_home(value, standin)
        || (standin.generation != value.generation
            && !rollout.settings.contains_key(&standin.generation))
}

/// Whether the service still has the slot that this extra copy covers. For a
/// change it covers whichever copy is replaced.
pub(in crate::apply) fn has_home(value: &PermanentResource, standin: &StandIn) -> bool {
    let count = value.spec.replica_count();
    match standin.reason {
        MoveReason::Drain => standin.home < count,
        MoveReason::Change => count > 0,
    }
}

/// Whether the last report of the copy in `slot` says that it is ready. The
/// report stays when a restart of control makes the readiness look old.
pub(in crate::apply) fn reported_ready(
    value: &PermanentResource,
    slot: u16,
    generation: Version,
) -> bool {
    value.observed.iter().any(|report| {
        report.replica == slot
            && report.generation == generation
            && report.state == ReplicaState::Ready
    })
}

fn held(reader: &dyn Reader, object: Object, slot: u16) -> StorageResult<Option<WithdrawnSlot>> {
    let slot = crate::cluster_records::slot_reservation(reader, object, slot)?;
    Ok(slot
        .reservation
        .zip(slot.revision)
        .map(|(reservation, revision)| WithdrawnSlot {
            node: reservation.node,
            revision,
        }))
}

pub(in crate::apply) fn slot(
    reader: &dyn Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> StorageResult<SlotMove> {
    let moves = moves(reader, object)?;
    if let Some(standin) = moves.standins.get(&replica) {
        return Ok(SlotMove {
            standin: true,
            withdrawn: over(value, &super::rollout::rollout(reader, object)?, standin),
        });
    }
    let withdrawn = match moves.withdrawn.get(&replica) {
        Some(told) => held(reader, object, replica)? == Some(*told),
        None => false,
    };
    let stopped = match environment::priority_preemption::stopped(reader, object, replica)? {
        Some((revision, _)) => {
            crate::cluster_records::slot_reservation(reader, object, replica)?.revision
                == Some(revision)
        }
        None => false,
    };
    Ok(SlotMove {
        standin: false,
        withdrawn: withdrawn || stopped,
    })
}

/// Whether the service wants a copy in `replica`: a desired slot, or an
/// extra copy that is still needed.
pub(in crate::apply) fn wanted(
    reader: &dyn Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> StorageResult<bool> {
    if replica < value.spec.replica_count() {
        return Ok(true);
    }
    let slot = slot(reader, object, value, replica)?;
    Ok(slot.standin && !slot.withdrawn)
}

/// Whether a copy of the service may have to move: it has extra copies, or a
/// desired slot holds a reservation on a draining host.
pub(in crate::apply) fn moving(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> Decision<bool> {
    if ServiceView::of(object).is_none() || value.state != PermanentState::Desired {
        return Ok(false);
    }
    let rollout = super::rollout::rollout(reader, object)?;
    if !moves(reader, object)?.standins.is_empty()
        || !rollout.kept.is_empty()
        || rollout.unproven
        || rollout.home_trial.is_some()
    {
        return Ok(true);
    }
    for replica in 0..value.spec.replica_count() {
        if let Some(held) = held(reader, object, replica)? {
            if draining(reader, held.node)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `node` is a current member that is being drained. A lost or
/// replaced node is not: its copies move because their host is gone.
pub(in crate::apply) fn draining(reader: &impl Reader, node: NodeActor) -> Decision<bool> {
    match mutation::cluster_view::node_at(reader, node) {
        Ok(node) => Ok(node.cluster.placement.draining && !node.cluster.placement.fenced),
        Err(Failure::Rejected(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether `node` was removed from the cluster and never comes back as itself.
pub(in crate::apply) fn gone(reader: &impl Reader, node: NodeActor) -> Decision<bool> {
    match mutation::cluster_view::node_at(reader, node) {
        Ok(node) => Ok(node.cluster.state == NodeState::Removed),
        Err(Failure::Rejected(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// The slot number the next extra copy takes: the highest one free, counted
/// down from the last slot every host version accepts, so a small scale-up
/// does not run into it. `None` when the service leaves no number free.
pub(in crate::apply) fn free_slot(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<Option<u16>> {
    let moves = moves(reader, object)?;
    let first = permanent::replica_span(reader, object, value)?;
    Ok((first..MAX_SERVICE_REPLICAS)
        .rev()
        .find(|slot| !moves.standins.contains_key(slot)))
}

/// Adds an extra copy of `generation` for the slot `home`, and returns its
/// slot number. The caller has checked that the service may have one.
pub(in crate::apply) fn cover(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    home: u16,
    generation: Version,
    reason: MoveReason,
) -> Decision<u16> {
    let slot = free_slot(reader, object, value)?.ok_or(ErrorCode::PermanentBusy)?;
    let mut moves = moves(reader, object)?;
    // A change has one extra copy at a time, a drain one for each slot.
    if home >= value.spec.replica_count()
        || moves.standins.values().any(|copy| {
            copy.reason == reason && (reason == MoveReason::Change || copy.home == home)
        })
    {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    moves.standins.insert(
        slot,
        StandIn {
            home,
            generation,
            reason,
            replaces: None,
            yielded: None,
            retiring: false,
        },
    );
    save(plan, reader, object, moves)?;
    Ok(slot)
}

pub(in crate::apply) fn adopt_extra(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
    home: u16,
) -> Decision<()> {
    let mut moves = moves(reader, object)?;
    let copy = moves.standins.get_mut(&slot).ok_or(StoreError::Corrupt)?;
    // The permit and assignment stay in the executor's existing slot.
    copy.reason = MoveReason::Drain;
    copy.home = home;
    copy.yielded = None;
    moves.trials.remove(&slot);
    save(plan, reader, object, moves)
}

const STARTUP_GRACE: Timestamp = 90;
const STARTUP_LIMIT: Timestamp = 240;

pub(super) fn startup_trial(
    generation: Version,
    clock: Timestamp,
    downloading: bool,
) -> StartupTrial {
    let limit = clock.saturating_add(STARTUP_LIMIT);
    StartupTrial {
        generation,
        until: if downloading {
            limit
        } else {
            clock.saturating_add(STARTUP_GRACE)
        },
        limit,
    }
}

pub(super) fn advance_startup(trial: &mut StartupTrial, clock: Timestamp, downloading: bool) {
    if clock < trial.until {
        trial.until = if downloading {
            trial.limit
        } else {
            trial.limit.min(clock.saturating_add(STARTUP_GRACE))
        };
    }
}

/// The trial starts when the drain first needs the room. Preparation and
/// download work from before then do not spend any of its time.
pub(in crate::apply) fn start_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
    generation: Version,
    clock: Timestamp,
    downloading: bool,
) -> Decision<()> {
    let mut moves = moves(reader, object)?;
    moves
        .trials
        .insert(slot, startup_trial(generation, clock, downloading));
    save(plan, reader, object, moves)
}

/// A first acknowledgement or a first process start gives the copy time
/// for its next step. A copy that never works cannot delay a drain forever.
pub(in crate::apply) fn progress_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
    clock: Timestamp,
    downloading: bool,
) -> Decision<()> {
    let mut moves = moves(reader, work.object)?;
    if let Some(trial) = moves.trials.get_mut(&work.replica) {
        if trial.generation == work.generation() && clock < trial.until {
            advance_startup(trial, clock, downloading);
            save(plan, reader, work.object, moves)?;
        }
    }
    Ok(())
}

/// Gives back a desired slot's reservation before its cover can claim room.
pub(super) fn yield_home(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
    cover: u16,
    generation: Version,
) -> Decision<()> {
    let held = held(reader, object, replica)?.ok_or(ErrorCode::PermanentReportStale)?;
    let mut moves = moves(reader, object)?;
    moves.trials.remove(&replica);
    moves.withdrawn.insert(replica, held);
    let yielded = Some(YieldedCopy {
        replica,
        generation,
    });
    moves
        .standins
        .get_mut(&cover)
        .ok_or(StoreError::Corrupt)?
        .yielded = yielded;
    // The change's healthy extra now serves in lieu of the home that gave
    // up its room. It must keep serving until that generation can retry.
    let change = moves
        .standins
        .values_mut()
        .find(|copy| copy.reason == MoveReason::Change && !copy.retiring && copy.replaces.is_none())
        .ok_or(StoreError::Corrupt)?;
    change.yielded = yielded;
    save(plan, reader, object, moves)
}

/// Starts a replacement for an extra copy that still serves from its host.
pub(in crate::apply) fn rehome(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    source: u16,
    yielding: Option<u16>,
) -> Decision<()> {
    let slot = free_slot(reader, object, value)?.ok_or(ErrorCode::PermanentBusy)?;
    let mut moves = moves(reader, object)?;
    let copy = *moves
        .standins
        .get(&source)
        .ok_or(ErrorCode::PermanentReportStale)?;
    let yielded = if let Some(replica) = yielding {
        moves.trials.remove(&replica);
        let reservation = held(reader, object, replica)?.ok_or(ErrorCode::PermanentReportStale)?;
        moves.withdrawn.insert(replica, reservation);
        Some(YieldedCopy {
            replica,
            generation: value.generation,
        })
    } else {
        copy.yielded
    };
    moves.standins.insert(
        slot,
        StandIn {
            replaces: Some(source),
            yielded,
            ..copy
        },
    );
    save(plan, reader, object, moves)
}

/// Tells the copy in the desired slot `replica` to stop and give up the
/// reservation it holds now.
pub(in crate::apply) fn vacate(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> Decision<()> {
    let held = held(reader, object, replica)?.ok_or(ErrorCode::PermanentReportStale)?;
    let mut moves = moves(reader, object)?;
    moves.withdrawn.insert(replica, held);
    save(plan, reader, object, moves)
}

/// Stops the extra copy in `slot`.
pub(in crate::apply) fn retire(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
    protects: Option<(u16, Version)>,
) -> Decision<()> {
    let mut moves = moves(reader, object)?;
    moves
        .standins
        .get_mut(&slot)
        .ok_or(ErrorCode::PermanentReportStale)?
        .retiring = true;
    moves.trials.remove(&slot);
    if let Some((cover, generation)) = protects {
        let cover = moves.standins.get_mut(&cover).ok_or(StoreError::Corrupt)?;
        cover.yielded = Some(YieldedCopy {
            replica: cover.home,
            generation,
        });
    }
    save(plan, reader, object, moves)
}

/// Ends the extra copies that an edit from `earlier` to `value` leaves without
/// a use. A waiting extra with proven settings can still recover. A later
/// edit, such as a start right after a stop, does not bring retired copies back.
pub(in crate::apply) fn end_unneeded(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    value: &PermanentResource,
    rollout: &ServiceRollout,
) -> Decision<()> {
    let mut moves = moves(reader, object)?;
    let mut changed = false;
    if (earlier.generation != value.generation || value.spec.stopped()) && !moves.trials.is_empty()
    {
        moves.trials.clear();
        changed = true;
    }
    for (&slot, copy) in &mut moves.standins {
        let waiting = earlier.generation != value.generation
            && !reported_ready(earlier, slot, copy.generation)
            && !rollout
                .settings
                .get(&copy.generation)
                .is_some_and(|settings| !settings.unproven);
        if !copy.retiring && (waiting || over(value, rollout, copy)) {
            copy.retiring = true;
            changed = true;
        }
    }
    if changed {
        save(plan, reader, object, moves)?;
    }
    Ok(())
}

/// Forgets an extra copy that holds nothing any more, or the withdrawal of a
/// slot whose reservation this plan gives back.
pub(in crate::apply) fn forget(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
) -> Decision<()> {
    let mut moves = moves(reader, object)?;
    let standin = moves.standins.remove(&slot);
    let withdrawal = moves.withdrawn.remove(&slot);
    let trial = moves.trials.remove(&slot);
    if standin.is_none() && withdrawal.is_none() && trial.is_none() {
        return Ok(());
    }
    save(plan, reader, object, moves)
}

/// Stages the record without the withdrawals of reservations that are gone,
/// for example because their host was fenced.
fn save(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    mut moves: ServiceMoves,
) -> Decision<()> {
    // A replacement takes the place of the extra copy once that one is told
    // to stop. If both are leaving, keep the link until the replacement goes.
    let replaced: Vec<_> = moves
        .standins
        .iter()
        .filter_map(|(&slot, copy)| {
            let source = copy.replaces?;
            (!copy.retiring && moves.standins.get(&source).is_none_or(|copy| copy.retiring))
                .then_some(slot)
        })
        .collect();
    for slot in replaced {
        moves
            .standins
            .get_mut(&slot)
            .expect("known stand-in")
            .replaces = None;
    }
    let mut gone = Vec::new();
    for (&slot, told) in &moves.withdrawn {
        if held(reader, object, slot)? != Some(*told) {
            gone.push(slot);
        }
    }
    for slot in gone {
        moves.withdrawn.remove(&slot);
    }
    if moves.standins.is_empty() {
        moves.trials.clear();
    }
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    super::rollout::prune_settings(plan, reader, object, &moves)?;
    plan.stage(service.stage_moves(moves));
    Ok(())
}
