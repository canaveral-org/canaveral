//! The earlier settings of a service, and the copies that still run them.
//!
//! A change replaces copies one by one, so for a while a service has copies
//! of two generations. [`earlier`] names the settings a slot stays on.
//! Every check of one slot reads them through `permanent::slot_resource`.
//! Which copy goes next is decided in [`super::change`].

use super::{ServiceView, moves};
use crate::apply::*;
use canaveral_domain_container::{IMAGE_LOOKUP_SLOT, SETTLE_SECONDS};
use std::collections::BTreeSet;

const SPREAD_WAIT_SECONDS: Timestamp = 15;

pub(in crate::apply) fn rollout(
    reader: &dyn Reader,
    object: Object,
) -> StorageResult<ServiceRollout> {
    match ServiceView::of(object) {
        Some(service) => service.rollout(&OwnerView::reader(reader)),
        None => Ok(ServiceRollout::default()),
    }
}

/// The earlier settings the slot `replica` still runs with their generation, or
/// `None` when it runs the current ones.
pub(in crate::apply) fn earlier(
    reader: &dyn Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> StorageResult<Option<(Version, EarlierSettings)>> {
    let mut rollout = rollout(reader, object)?;
    let kept = rollout.kept.get(&replica).copied();
    let standin = moves::moves(reader, object)?
        .standins
        .get(&replica)
        .map(|copy| copy.generation);
    let Some(generation) = standin
        .or(kept)
        .filter(|generation| *generation != value.generation)
    else {
        return Ok(None);
    };
    match rollout.settings.remove(&generation) {
        Some(settings) => Ok(Some((generation, settings))),
        // An extra copy that has to go does not hold on to its settings.
        None if kept.is_none() => Ok(None),
        None => Err(StoreError::Corrupt),
    }
}

/// The images an earlier generation of the service runs.
pub(in crate::apply) fn images(
    reader: &dyn Reader,
    object: Object,
    generation: Version,
) -> StorageResult<Option<ServiceImages>> {
    Ok(rollout(reader, object)?
        .settings
        .remove(&generation)
        .and_then(|settings| settings.images))
}

/// Whether the slot looks up images for the others. Slot 0 does, but not while
/// it stays on earlier settings. Then the lookup visit takes over.
pub(in crate::apply) fn resolves_images(
    reader: &dyn Reader,
    object: Object,
    replica: u16,
) -> StorageResult<bool> {
    if replica != 0 && replica != IMAGE_LOOKUP_SLOT {
        return Ok(false);
    }
    let kept = rollout(reader, object)?.kept.contains_key(&0);
    Ok(kept == (replica == IMAGE_LOOKUP_SLOT))
}

/// Whether a visit has to look up the images of the current settings, because
/// no copy that would do it has them yet.
pub(in crate::apply) fn needs_lookup(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<bool> {
    Ok(value.state == PermanentState::Desired
        && resolves_images(reader, object, IMAGE_LOOKUP_SLOT)?
        && storage::pinned_images(reader, object, value.generation)?.is_none())
}

/// Whether the copy in `slot` runs settings that the service no longer wants.
/// What says nothing about one copy, like the number of copies, does not count.
pub(in crate::apply) fn outdated(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    rollout: &ServiceRollout,
    slot: u16,
) -> StorageResult<bool> {
    let Some(&generation) = rollout.kept.get(&slot) else {
        return Ok(false);
    };
    let earlier = rollout
        .settings
        .get(&generation)
        .ok_or(StoreError::Corrupt)?;
    let images = storage::pinned_images(reader, object, value.generation)?;
    Ok(!permanent::same_copies(&earlier.spec, &value.spec)
        || images.is_none()
        || images != earlier.images)
}

/// Shows the copies that stay as they are after a change, like after going
/// back to the settings they run, as copies with the current settings. Their
/// permits keep the generation they started with, so their reports do too.
/// What the reports say about the service then counts every copy that serves.
pub(in crate::apply) fn project_kept(
    reader: &impl Reader,
    object: Object,
    value: &mut PermanentResource,
) -> StorageResult<()> {
    let rollout = rollout(reader, object)?;
    if rollout.kept.is_empty() {
        return Ok(());
    }
    let mut serving = value.clone();
    for (index, report) in value.observed.iter_mut().enumerate() {
        if rollout.kept.get(&report.replica) != Some(&report.generation) {
            continue;
        }
        serving.observed[index].generation = serving.generation;
        if !outdated(reader, object, &serving, &rollout, report.replica)? {
            report.generation = serving.generation;
        }
    }
    permanent::project_report_conditions(value, &serving);
    Ok(())
}

/// Whether a change from `earlier` to `value` can replace the copies one by
/// one. With one copy, a volume or other ports, they stop first.
fn one_by_one(
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    value: &PermanentResource,
) -> StorageResult<bool> {
    Ok(earlier.spec.replica_count() > 1
        && value.spec.replica_count() > 1
        && earlier.spec.volume_ids().is_empty()
        && value.spec.volume_ids().is_empty()
        && compatible_service_ports(&earlier.spec, &value.spec)
        && permanent::protection(reader, object)? == PermanentProtection::Local)
}

pub(in crate::apply) fn compatible_service_ports(
    earlier: &PermanentSpec,
    next: &PermanentSpec,
) -> bool {
    let ports = |spec: &PermanentSpec| match &spec.workload {
        PermanentConfig::Service(service) => service
            .containers
            .iter()
            .flat_map(|container| &container.ports)
            .map(|port| (port.name.clone(), port.port))
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    ports(earlier) == ports(next)
}

fn first_copy_unproven(spec: &PermanentSpec) -> ServiceRollout {
    ServiceRollout {
        unproven: matches!(&spec.workload, PermanentConfig::Service(service) if service.replicas > 1)
            && spec.volume_ids().is_empty(),
        ..ServiceRollout::default()
    }
}

pub(in crate::apply) fn create(plan: &mut Plan, object: Object, spec: &PermanentSpec) {
    if let Some(service) = ServiceView::of(object) {
        let mut rollout = first_copy_unproven(spec);
        if rollout.unproven {
            rollout.unoffered.extend(0..spec.replica_count());
            plan.stage(service.stage_rollout(rollout));
        }
    }
}

fn resize_unoffered(rollout: &mut ServiceRollout, earlier: u16, count: u16) {
    rollout.unoffered.retain(|&slot| slot < count);
    rollout.unoffered.extend(earlier..count);
}

/// Records what an edit from `earlier` to `value` leaves running: the slots
/// that stay on earlier settings, and the extra copies that serve.
pub(in crate::apply) fn begin(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    value: &PermanentResource,
) -> Decision<ServiceRollout> {
    // A VM has one copy.
    let Some(service) = ServiceView::of(object) else {
        return Ok(ServiceRollout::default());
    };
    let before = rollout(reader, object)?;
    let earlier_count = earlier.spec.replica_count();
    let count = value.spec.replica_count();
    if value.generation == earlier.generation && !value.spec.stopped() {
        let mut next = before.clone();
        next.kept.retain(|slot, _| *slot < count);
        next.spread_until.retain(|slot, _| *slot < count);
        if count > earlier_count && !earlier.spec.stopped() {
            let until = maintenance::clock(reader)?
                .at
                .saturating_add(SPREAD_WAIT_SECONDS);
            next.spread_until
                .extend((earlier_count..count).map(|slot| (slot, until)));
        }
        resize_unoffered(&mut next, earlier_count, count);
        if (earlier.spec.stopped() || count > earlier_count)
            && permanent::protection(reader, object)? == PermanentProtection::Local
            && first_copy_unproven(&value.spec).unproven
        {
            next.unproven = true;
            if earlier.spec.stopped() {
                next.unoffered.extend(0..count);
            }
        }
        if next.home_trial.is_some_and(|trial| trial.replica >= count) {
            next.home_trial = None;
        }
        forget_settings(&mut next, &moves::moves(reader, object)?);
        if next != before {
            plan.stage(service.stage_rollout(next.clone()));
        }
        return Ok(next);
    }
    // When a service stops, every copy ends, and a later start uses only the
    // current settings. So a stopped service keeps no slot.
    let mut next = if !value.spec.stopped()
        && permanent::protection(reader, object)? == PermanentProtection::Local
    {
        first_copy_unproven(&value.spec)
    } else {
        ServiceRollout::default()
    };
    if !earlier.spec.stopped()
        && !value.spec.stopped()
        && one_by_one(reader, object, earlier, value)?
    {
        let mut before = before;
        if before.unproven || before.settings.values().any(|settings| settings.unproven) {
            let clock = maintenance::clock(reader)?.at;
            for copy in super::readiness::ready_set(reader, object, earlier, clock)? {
                if copy.host_eligible
                    && proof(reader, earlier, &before, copy.work, clock)? == Proof::Given
                {
                    prove_settings(&mut before, copy.work.generation(), earlier.generation);
                }
            }
        }
        for slot in 0..earlier_count.min(count) {
            let generation = before
                .kept
                .get(&slot)
                .copied()
                .unwrap_or(earlier.generation);
            // A proven generation can serve again even if this slot lost its
            // host or is between restart attempts. A home that was never
            // offered starts with the latest settings.
            if (!before.unoffered.contains(&slot)
                && before.proven(generation, earlier.generation)
                && !permanent::restart_suppressed(reader, object, slot, generation)?)
                || permanent::report_permit(reader, object, slot)?
                    .is_some_and(|permit| permit.generation == generation)
            {
                next.kept.insert(slot, generation);
                if let Some(seen) = before.settling.get(&slot) {
                    next.settling.insert(slot, *seen);
                }
            }
        }
        let mut needed: BTreeSet<_> = next.kept.values().copied().collect();
        for (slot, copy) in moves::moves(reader, object)?.standins {
            if !moves::over(earlier, &before, &copy)
                && moves::has_home(value, &copy)
                && (before.proven(copy.generation, earlier.generation)
                    || moves::reported_ready(earlier, slot, copy.generation))
            {
                needed.insert(copy.generation);
                if let Some(seen) = before.settling.get(&slot) {
                    next.settling.insert(slot, *seen);
                }
            }
        }
        for generation in needed {
            let settings = if generation == earlier.generation {
                EarlierSettings {
                    spec: earlier.spec.clone(),
                    images: storage::pinned_images(reader, object, generation)?,
                    unproven: before.unproven,
                }
            } else {
                before
                    .settings
                    .get(&generation)
                    .ok_or(StoreError::Corrupt)?
                    .clone()
            };
            next.settings.insert(generation, settings);
        }
        next.unoffered = before.unoffered;
        resize_unoffered(&mut next, earlier_count, count);
        next.failures = before.failures;
        let images = storage::current_images(&plan.view(reader), object, value.generation)?;
        next.unproven = !next.settings.values().any(|settings| {
            !settings.unproven
                && permanent::same_copies(&settings.spec, &value.spec)
                && images.is_some()
                && settings.images == images
        });
    } else if next.unproven {
        next.unoffered.extend(0..count);
    }
    plan.stage(service.stage_rollout(next.clone()));
    Ok(next)
}

pub(super) fn note_spread_wait(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    homes: impl IntoIterator<Item = u16>,
    clock: Timestamp,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let mut state = service.rollout(&plan.view(reader))?;
    let mut changed = false;
    for home in homes {
        if let std::collections::btree_map::Entry::Vacant(slot) = state.spread_until.entry(home) {
            slot.insert(clock.saturating_add(SPREAD_WAIT_SECONDS));
            changed = true;
        }
    }
    if changed {
        plan.stage(service.stage_rollout(state));
    }
    Ok(())
}

pub(super) fn clear_spread_wait(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let mut state = service.rollout(&plan.view(reader))?;
    if state.spread_until.remove(&replica).is_some() {
        plan.stage(service.stage_rollout(state));
    }
    Ok(())
}

/// Records that this home received its first permit. Losing the permit later
/// does not make the home new again.
pub(super) fn note_offer(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let mut rollout = service.rollout(&plan.view(reader))?;
    if rollout.unoffered.remove(&slot) {
        plan.stage(service.stage_rollout(rollout));
    }
    Ok(())
}

/// Whether a new copy that is ready has shown that it works.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::apply) enum Proof {
    Given,
    /// It has no health check and has not run long enough.
    Running,
    /// The same, and its time is not noted yet, or it ended since.
    Unseen(SettlingCopy),
}

fn prove_settings(rollout: &mut ServiceRollout, generation: Version, current: Version) {
    if generation == current {
        rollout.unproven = false;
    } else if let Some(settings) = rollout.settings.get_mut(&generation) {
        settings.unproven = false;
    }
}

/// Judges the ready copy `work`, which runs the current settings `value`. A
/// health check is proof by itself. Without one, a program that ends right
/// after its start would look ready in between, so it has to keep running.
pub(in crate::apply) fn proof(
    reader: &impl Reader,
    value: &PermanentResource,
    rollout: &ServiceRollout,
    work: PermanentWork,
    clock: Timestamp,
) -> StorageResult<Proof> {
    if let Some(failure) = tracked_failure(rollout, work.replica, work.generation(), work.node())
        .filter(|failure| failure.count >= PERSISTENT_FAILURES)
    {
        return Ok(
            if recovery_proven(failure, super::readiness::health(reader, work.permit)?) {
                Proof::Given
            } else {
                Proof::Running
            },
        );
    }
    let slot = permanent::slot_resource(reader, work.object, value, work.replica)?;
    let PermanentConfig::Service(service) = &slot.spec.workload else {
        return Err(StoreError::Corrupt);
    };
    if service
        .containers
        .iter()
        .all(|container| container.health_check.is_some())
    {
        return Ok(Proof::Given);
    }
    let exits = permanent::runs(reader, work.object)?
        .get(&work.permit.id)
        .and_then(|run| run.sample)
        .map_or(0, |sample| sample.exits);
    Ok(match rollout.settling.get(&work.replica) {
        Some(seen) if seen.permit == work.permit.id && seen.exits == exits => {
            if clock.saturating_sub(seen.since) >= SETTLE_SECONDS {
                Proof::Given
            } else {
                Proof::Running
            }
        }
        _ => Proof::Unseen(SettlingCopy {
            permit: work.permit.id,
            exits,
            since: clock,
        }),
    })
}

/// Notes since when the new copy in `slot` runs.
pub(in crate::apply) fn settle(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    slot: u16,
    clock: Timestamp,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let mut rollout = rollout(reader, object)?;
    let copy = super::readiness::ready(reader, object, slot, clock)?
        .ok_or(ErrorCode::PermanentReportStale)?;
    let generation = copy.work.generation();
    match proof(reader, value, &rollout, copy.work, clock)? {
        Proof::Unseen(seen) => {
            rollout.settling.insert(slot, seen);
        }
        Proof::Given if !rollout.proven(generation, value.generation) => {
            prove_settings(&mut rollout, generation, value.generation);
        }
        _ => return Err(ErrorCode::PermanentReportStale.into()),
    }
    plan.stage(service.stage_rollout(rollout));
    Ok(())
}

/// Forgets what only the extra copy in `slot` needed, now that it ends.
pub(in crate::apply) fn finish(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    slot: u16,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let before = service.rollout(&plan.view(reader))?;
    let mut rollout = before.clone();
    let mut moves = moves::moves(reader, object)?;
    let ended = moves.standins.remove(&slot);
    rollout.failures.remove(&slot);
    forget_settings(&mut rollout, &moves);
    // How long the new copies ran, once no step asks for it any more.
    if rollout.kept.is_empty() && ended.is_some_and(|copy| copy.reason == MoveReason::Change) {
        rollout.settling.clear();
    }
    if rollout != before {
        plan.stage(service.stage_rollout(rollout));
    }
    Ok(())
}

/// Forgets the settings that no slot and no extra copy runs any more.
fn forget_settings(rollout: &mut ServiceRollout, moves: &ServiceMoves) {
    let needed: BTreeSet<_> = rollout
        .kept
        .values()
        .copied()
        .chain(rollout.home_trial.map(|trial| trial.earlier))
        .chain(
            moves
                .standins
                .values()
                .filter(|copy| !copy.retiring)
                .map(|copy| copy.generation),
        )
        .collect();
    rollout
        .settings
        .retain(|generation, _| needed.contains(generation));
}

/// Prune settings that an edit or a move just left without a slot.
pub(in crate::apply) fn prune_settings(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    moves: &ServiceMoves,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let before = service.rollout(&plan.view(reader))?;
    let mut next = before.clone();
    forget_settings(&mut next, moves);
    if next != before {
        plan.stage(service.stage_rollout(next));
    }
    Ok(())
}

/// Keep the old cover's settings until the desired slot proves its new ones.
pub(in crate::apply) fn try_home(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
    earlier: Version,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut state = service.rollout(&plan.view(reader))?;
    if !state.settings.contains_key(&earlier) || state.home_trial.is_some() {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    state.home_trial = Some(HomeTrial {
        replica,
        earlier,
        startup: None,
        phase: HomeTrialPhase::Starting,
    });
    plan.stage(service.stage_rollout(state));
    Ok(())
}

/// Start timing only when the old cover's room is free or an offer can use it.
pub(super) fn start_home_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
    generation: Version,
    clock: Timestamp,
) -> Decision<bool> {
    let mut state = rollout(reader, object)?;
    let Some(trial) = state
        .home_trial
        .as_mut()
        .filter(|trial| trial.replica == replica && trial.phase == HomeTrialPhase::Starting)
    else {
        return Ok(false);
    };
    if trial.startup.is_none() {
        trial.startup = Some(moves::startup_trial(generation, clock, false));
        let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
        plan.stage(service.stage_rollout(state));
    }
    Ok(true)
}

pub(super) fn progress_home_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
    clock: Timestamp,
    downloading: bool,
) -> Decision<()> {
    let mut state = rollout(reader, work.object)?;
    if let Some(startup) = state
        .home_trial
        .as_mut()
        .filter(|trial| trial.replica == work.replica && trial.phase == HomeTrialPhase::Starting)
        .and_then(|trial| trial.startup.as_mut())
        .filter(|startup| startup.generation == work.generation())
    {
        moves::advance_startup(startup, clock, downloading);
        let service = ServiceView::of(work.object).ok_or(StoreError::Corrupt)?;
        plan.stage(service.stage_rollout(state));
    }
    Ok(())
}

pub(in crate::apply) fn end_home_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut state = rollout(reader, object)?;
    state.home_trial.as_mut().ok_or(StoreError::Corrupt)?.phase = HomeTrialPhase::Withdrawing;
    plan.stage(service.stage_rollout(state));
    Ok(())
}

pub(super) enum HomeTrialEnd {
    Keep,
    Restore,
    Abandon,
}

pub(super) fn finish_home_trial(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    end: HomeTrialEnd,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut state = rollout(reader, object)?;
    let trial = state.home_trial.as_mut().ok_or(StoreError::Corrupt)?;
    state.settling.remove(&trial.replica);
    match end {
        HomeTrialEnd::Restore => {
            state.kept.insert(trial.replica, trial.earlier);
            state.in_place_failed = true;
            trial.phase = HomeTrialPhase::Restoring;
        }
        HomeTrialEnd::Keep => state.home_trial = None,
        HomeTrialEnd::Abandon => {
            state.home_trial = None;
            state.in_place_failed = false;
        }
    }
    forget_settings(&mut state, &moves::moves(reader, object)?);
    plan.stage(service.stage_rollout(state));
    Ok(())
}

/// Gives the slot `replica` the current settings. Its copy loses its permit
/// with that, stops, and is placed again.
pub(in crate::apply) fn replace(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> Decision<()> {
    if !rollout(reader, object)?.kept.contains_key(&replica) {
        return Err(ErrorCode::PermanentReportStale.into());
    }
    release(plan, reader, object, replica)
}

/// Forgets that the slot `replica` stays on earlier settings, if it does.
pub(in crate::apply) fn release(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replica: u16,
) -> Decision<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let mut rollout = service.rollout(&plan.view(reader))?;
    let failures = rollout.failures.remove(&replica);
    if rollout.kept.remove(&replica).is_none() {
        if failures.is_some() {
            plan.stage(service.stage_rollout(rollout));
        }
        return Ok(());
    }
    let moves = moves::moves(reader, object)?;
    forget_settings(&mut rollout, &moves);
    // What stood in this slot before says nothing about the next copy.
    rollout.settling.remove(&replica);
    if rollout.kept.is_empty() {
        // With an extra copy, one more step follows.
        if !moves
            .standins
            .values()
            .any(|copy| copy.reason == MoveReason::Change)
        {
            rollout.settling.clear();
        }
    }
    plan.stage(service.stage_rollout(rollout));
    Ok(())
}

/// Forgets the change of a deleted service.
pub(in crate::apply) fn forget(plan: &mut Plan, object: Object) {
    if let Some(service) = ServiceView::of(object) {
        plan.stage(service.stage_rollout(ServiceRollout::default()));
    }
}
const PERSISTENT_FAILURES: u8 = 3;
// A restart must outlast the run that failed. Bound the evidence from the
// first exit of a long-lived copy so a real recovery can prove itself.
const MAX_FAILED_READY: Timestamp = 90;

fn tracked_failure(
    rollout: &ServiceRollout,
    replica: u16,
    generation: Version,
    node: NodeActor,
) -> Option<&RolloutFailure> {
    rollout
        .failures
        .get(&replica)
        .filter(|failure| failure.node == node && failure.generation == generation)
}

pub(super) fn note_failure(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(work.object) else {
        return Ok(());
    };
    let mut rollout = rollout(reader, work.object)?;
    let previous = tracked_failure(&rollout, work.replica, work.generation(), work.node());
    let count = previous.map_or(1, |failure| failure.count.saturating_add(1));
    let longest_ready = super::readiness::health(reader, work.permit)?
        .rollout_ready_for()
        .min(MAX_FAILED_READY)
        .max(previous.map_or(0, |failure| failure.longest_ready));
    rollout.failures.insert(
        work.replica,
        RolloutFailure {
            generation: work.generation(),
            node: work.node(),
            count,
            longest_ready,
        },
    );
    plan.stage(service.stage_rollout(rollout));
    Ok(())
}

pub(super) fn note_recovery(
    plan: &mut Plan,
    reader: &impl Reader,
    work: PermanentWork,
    health: super::readiness::Health,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(work.object) else {
        return Ok(());
    };
    let view = plan.view(reader);
    let mut rollout = service.rollout(&view)?;
    if tracked_failure(&rollout, work.replica, work.generation(), work.node())
        .is_some_and(|failure| recovery_proven(failure, health))
    {
        rollout.failures.remove(&work.replica);
        plan.stage(service.stage_rollout(rollout));
    }
    Ok(())
}

fn recovery_proven(failure: &RolloutFailure, health: super::readiness::Health) -> bool {
    health.rollout_ready_for() >= SETTLE_SECONDS.saturating_add(failure.longest_ready)
}

pub(super) fn keeps_failing(
    rollout: &ServiceRollout,
    replica: u16,
    generation: Version,
    node: NodeActor,
) -> bool {
    tracked_failure(rollout, replica, generation, node)
        .is_some_and(|failure| failure.count >= PERSISTENT_FAILURES)
}
