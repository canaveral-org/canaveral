//! The earlier settings of a service, and the copies that still run them.
//!
//! A change replaces copies one by one, so for a while a service has copies
//! of two generations. [`kept_version`] names the settings a slot stays on.
//! Every check of one slot reads them through `permanent::slot_resource`.
//! Which copy goes next is decided in [`super::change`].

use super::{moves, ServiceView};
use crate::apply::*;
use crate::{MAX_SERVICE_VERSIONS, SETTLE_SECONDS};
use canaveral_domain_container::IMAGE_LOOKUP_SLOT;
use std::collections::BTreeSet;

pub(in crate::apply) fn rollout(
    reader: &dyn Reader,
    object: Object,
) -> StorageResult<ServiceRollout> {
    match ServiceView::of(object) {
        Some(service) => service.rollout(&OwnerView::reader(reader)),
        None => Ok(ServiceRollout::default()),
    }
}

pub(in crate::apply) fn history(
    reader: &dyn Reader,
    object: Object,
) -> StorageResult<ServiceHistory> {
    match ServiceView::of(object) {
        Some(service) => service.history(&OwnerView::reader(reader)),
        None => Ok(ServiceHistory::default()),
    }
}

/// The generation the slot `replica` runs, when it is not the current one.
fn earlier_generation(
    reader: &dyn Reader,
    object: Object,
    replica: u16,
) -> StorageResult<Option<Version>> {
    if let Some(standin) = moves::moves(reader, object)?.standins.get(&replica) {
        return Ok(Some(standin.generation));
    }
    Ok(rollout(reader, object)?.kept.get(&replica).copied())
}

/// The earlier settings the slot `replica` still runs, or `None` when it runs
/// the current ones.
pub(in crate::apply) fn kept_version(
    reader: &dyn Reader,
    object: Object,
    value: &PermanentResource,
    replica: u16,
) -> StorageResult<Option<ServiceVersion>> {
    let Some(generation) = earlier_generation(reader, object, replica)?
        .filter(|generation| *generation != value.generation)
    else {
        return Ok(None);
    };
    match history(reader, object)?.versions.remove(&generation) {
        Some(version) => Ok(Some(version)),
        // An extra copy that has to go does not hold on to its version.
        None if rollout(reader, object)?.kept.contains_key(&replica) => Err(StoreError::Corrupt),
        None => Ok(None),
    }
}

/// The images an earlier generation of the service ran.
pub(in crate::apply) fn images(
    reader: &dyn Reader,
    object: Object,
    generation: Version,
) -> StorageResult<Option<ServiceImages>> {
    Ok(history(reader, object)?
        .versions
        .remove(&generation)
        .and_then(|version| version.images))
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
/// The number of copies says nothing about one copy, so it does not count.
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
    if rollout.restart_from.is_some_and(|from| generation < from) {
        return Ok(true);
    }
    let version = history(reader, object)?
        .versions
        .remove(&generation)
        .ok_or(StoreError::Corrupt)?;
    let images = storage::pinned_images(reader, object, value.generation)?;
    Ok(
        version.spec.with_replica_count(1) != value.spec.with_replica_count(1)
            || images.is_none()
            || images != version.images,
    )
}

/// Whether a change from `earlier` to `value` can replace the copies one by
/// one. With one copy, a volume or other ports, they stop first.
fn one_by_one(
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    value: &PermanentResource,
) -> StorageResult<bool> {
    let ports = |spec: &PermanentSpec| match &spec.workload {
        PermanentConfig::Service(service) => service
            .containers
            .iter()
            .flat_map(|container| container.ports.clone())
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    Ok(earlier.spec.replica_count() > 1
        && value.spec.replica_count() > 1
        && earlier.spec.volume_ids().is_empty()
        && value.spec.volume_ids().is_empty()
        && ports(&earlier.spec) == ports(&value.spec)
        && permanent::protection(reader, object)? == PermanentProtection::Local)
}

/// Records what an edit from `earlier` to `value` leaves running, and the
/// settings it replaces. Returns the slots that stay on earlier settings.
pub(in crate::apply) fn begin(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    value: &PermanentResource,
) -> Decision<ServiceRollout> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let before = rollout(reader, object)?;
    if value.generation == earlier.generation && !value.spec.stopped() {
        return Ok(before);
    }
    // When a service stops, every copy ends, and a later start uses only the
    // current settings. So a stopped service keeps no slot.
    let mut next = ServiceRollout::default();
    if !earlier.spec.stopped()
        && !value.spec.stopped()
        && one_by_one(reader, object, earlier, value)?
    {
        for slot in 0..earlier.spec.replica_count().min(value.spec.replica_count()) {
            let generation = before
                .kept
                .get(&slot)
                .copied()
                .unwrap_or(earlier.generation);
            // Where nothing runs, there is nothing to keep.
            if permanent::report_permit(reader, object, slot)?
                .is_some_and(|permit| permit.generation == generation)
            {
                next.kept.insert(slot, generation);
            }
        }
    }
    plan.stage(service.stage_rollout(next.clone()));
    // Starting, stopping and scaling keep the settings.
    if next.kept.is_empty()
        && earlier.spec.with_replica_count(1) == value.spec.with_replica_count(1)
    {
        return Ok(next);
    }
    let mut history = history(reader, object)?;
    let version = ServiceVersion {
        generation: earlier.generation,
        spec: earlier.spec.clone(),
        images: storage::pinned_images(reader, object, earlier.generation)?,
        made_at: None,
    };
    let in_use = next.kept.values().copied().collect();
    remember(&mut history, version, &in_use);
    plan.stage(service.stage_history(history));
    Ok(next)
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
    let PermanentConfig::Service(service) = &value.spec.workload else {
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
    let Proof::Unseen(seen) = proof(reader, value, &rollout, copy.work, clock)? else {
        return Err(ErrorCode::PermanentReportStale.into());
    };
    rollout.settling.insert(slot, seen);
    plan.stage(service.stage_rollout(rollout));
    Ok(())
}

/// Forgets how long the new copies ran, once no step asks for it any more.
pub(in crate::apply) fn finish(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let mut rollout = rollout(reader, object)?;
    if rollout.kept.is_empty() && !rollout.settling.is_empty() {
        rollout.settling.clear();
        plan.stage(service.stage_rollout(rollout));
    }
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
    let mut rollout = rollout(reader, object)?;
    if rollout.kept.remove(&replica).is_none() {
        return Ok(());
    }
    // What stood in this slot before says nothing about the next copy.
    rollout.settling.remove(&replica);
    if rollout.kept.is_empty() {
        rollout.restart_from = None;
        // With an extra copy, one more step follows.
        if moves::moves(reader, object)?.standins.is_empty() {
            rollout.settling.clear();
        }
    }
    plan.stage(service.stage_rollout(rollout));
    Ok(())
}

/// Forgets the versions of a deleted service.
pub(in crate::apply) fn forget(plan: &mut Plan, object: Object) {
    if let Some(service) = ServiceView::of(object) {
        plan.stage(service.stage_rollout(ServiceRollout::default()));
        plan.stage(service.stage_history(ServiceHistory::default()));
    }
}

/// Adds `version` and forgets the oldest versions above the limit, except
/// those that a slot is still on.
fn remember(history: &mut ServiceHistory, version: ServiceVersion, in_use: &BTreeSet<Version>) {
    history.versions.insert(version.generation, version);
    let spare: Vec<_> = history
        .versions
        .keys()
        .copied()
        .filter(|generation| !in_use.contains(generation))
        .collect();
    let surplus = spare.len().saturating_sub(MAX_SERVICE_VERSIONS);
    for generation in &spare[..surplus] {
        history.versions.remove(generation);
    }
}
