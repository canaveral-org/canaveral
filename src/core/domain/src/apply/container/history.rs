//! Keeps the earlier settings of a service and finds one to go back to.

use super::{ServiceView, rollout};
use crate::{
    apply::*,
    service_history::{PinnedServiceVersion, PinnedSettings, StackServiceProof},
};

fn history(reader: &impl Reader, object: Object) -> StorageResult<ServiceHistory> {
    match ServiceView::of(object) {
        Some(service) => Ok(service
            .history(&OwnerView::reader(reader))?
            .unwrap_or_default()),
        None => Ok(ServiceHistory::default()),
    }
}

/// Who asked for a change, and when. `at` is the time stamped on the
/// proposal, because the service clock stands still while control is off.
pub(in crate::apply) fn change(
    reader: &impl Reader,
    identity: Identity,
    at: Timestamp,
) -> StorageResult<ServiceChange> {
    let changed_by = match identity {
        Identity::Person { account, .. } => Some(ServiceChangeActor::Person {
            account_id: account,
            display_name: identity::account_name(reader, account)?,
        }),
        Identity::Key { object, .. } => Some(ServiceChangeActor::ProjectKey { key_id: object.id }),
        _ => None,
    };
    Ok(ServiceChange {
        changed_at: Some(at),
        changed_by,
        was_ready: false,
    })
}

/// Records how a new service got its first settings.
pub(in crate::apply) fn begin(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    change: ServiceChange,
) -> StorageResult<()> {
    if let Some(service) = ServiceView::of(object) {
        let mut history = release_history(plan, reader, object)?;
        history.current = change;
        plan.stage(service.stage_history(Some(history)));
    }
    Ok(())
}

/// Records an edit of `earlier`. With a `change` the settings are replaced,
/// so the earlier ones are kept. Without one only the number of copies
/// changed, or the service stopped or started.
pub(in crate::apply) fn record(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    change: Option<ServiceChange>,
) -> StorageResult<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let before = history(reader, object)?;
    let mut after = before.clone();
    // After a stop nothing is ready any more, so remember that it was.
    after.current.was_ready |= ready(reader, object, earlier)?;
    if let Some(change) = change {
        let version = KeptServiceVersion {
            generation: earlier.generation,
            change: std::mem::replace(&mut after.current, change),
            spec: earlier.spec.clone(),
            images: storage::pinned_images(reader, object, earlier.generation)?,
        };
        for pinned in &mut after.release_versions {
            if matches!(&pinned.settings, PinnedSettings::Archived(saved)
                if saved.spec == version.spec && saved.images == version.images)
            {
                pinned.settings = PinnedSettings::Kept(version.generation);
            }
        }
        after.versions.push(version);
        let surplus = after.versions.len().saturating_sub(MAX_SERVICE_VERSIONS);
        archive_removed(&mut after, surplus);
        after.versions.drain(..surplus);
    }
    if after != before {
        plan.stage(service.stage_history(Some(after)));
    }
    Ok(())
}

/// Forgets the versions of a deleted service.
pub(in crate::apply) fn forget(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
) -> StorageResult<()> {
    if let Some(service) = ServiceView::of(object) {
        let mut history = history(reader, object)?;
        let length = history.versions.len();
        archive_removed(&mut history, length);
        history.current = ServiceChange::default();
        history.versions.clear();
        history.stack_ready = None;
        history.stack_stopped = false;
        history.stack_written = false;
        plan.stage(service.stage_history(retained(history)));
    }
    Ok(())
}

/// Every reference to these settings belongs to the project being removed.
pub(in crate::apply) fn forget_stack_project(plan: &mut Plan, object: Object) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    plan.stage(service.stage_history(None));
    Ok(())
}

fn archive_removed(history: &mut ServiceHistory, count: usize) {
    for pinned in &mut history.release_versions {
        let PinnedSettings::Kept(generation) = pinned.settings else {
            continue;
        };
        if let Some(version) = history.versions[..count]
            .iter()
            .find(|row| row.generation == generation)
        {
            pinned.settings = PinnedSettings::Archived(Box::new(version.clone()));
        }
    }
}

fn retained(history: ServiceHistory) -> Option<ServiceHistory> {
    (history != ServiceHistory::default()).then_some(history)
}

fn release_history(
    plan: &Plan,
    reader: &impl Reader,
    object: Object,
) -> StorageResult<ServiceHistory> {
    match plan.get(reader, &RecordKey::ServiceHistory(object))? {
        Some(Record::ServiceHistory(history)) => Ok(history),
        None => Ok(ServiceHistory::default()),
        _ => Err(StoreError::Corrupt),
    }
}

pub(in crate::apply) fn stack_ready(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<Box<StackServiceProof>>> {
    Ok(history(reader, object)?.stack_ready)
}

pub(in crate::apply) fn prove_stack_ready(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    proof: StackServiceProof,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    history.stack_ready = Some(Box::new(proof));
    history.stack_stopped = false;
    plan.stage(service.stage_history(Some(history)));
    Ok(())
}

pub(in crate::apply) fn stack_stopped(reader: &impl Reader, object: Object) -> StorageResult<bool> {
    Ok(history(reader, object)?.stack_stopped)
}

pub(in crate::apply) fn set_stack_stopped(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    stopped: bool,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    if history.stack_stopped != stopped {
        history.stack_stopped = stopped;
        plan.stage(service.stage_history(retained(history)));
    }
    Ok(())
}

pub(in crate::apply) fn stack_written(reader: &impl Reader, object: Object) -> StorageResult<bool> {
    Ok(history(reader, object)?.stack_written)
}

pub(in crate::apply) fn stack_restore(
    reader: &impl Reader,
    object: Object,
) -> StorageResult<Option<Box<KeptServiceVersion>>> {
    Ok(history(reader, object)?.stack_restore)
}

pub(in crate::apply) fn remember_stack_restore(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    current: &PermanentResource,
    version: &KeptServiceVersion,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    if history.stack_restore.is_none() && ready(reader, object, current)? {
        history.stack_restore = Some(Box::new(version.clone()));
        plan.stage(service.stage_history(Some(history)));
    }
    Ok(())
}

pub(in crate::apply) fn clear_stack_restore(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    if history.stack_restore.take().is_some() {
        plan.stage(service.stage_history(retained(history)));
    }
    Ok(())
}

pub(in crate::apply) fn set_stack_written(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    written: bool,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    let replaced_restore = !written && history.stack_restore.take().is_some();
    if history.stack_written != written || replaced_restore {
        history.stack_written = written;
        plan.stage(service.stage_history(retained(history)));
    }
    Ok(())
}

fn saved<'a>(
    history: &'a ServiceHistory,
    pinned: &'a PinnedServiceVersion,
) -> StorageResult<&'a KeptServiceVersion> {
    match &pinned.settings {
        PinnedSettings::Archived(version) => Ok(version),
        PinnedSettings::Kept(generation) => history
            .versions
            .iter()
            .find(|version| version.generation == *generation)
            .ok_or(StoreError::Corrupt),
    }
}

pub(in crate::apply) fn pin_release(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    version: KeptServiceVersion,
) -> Decision<Version> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let mut history = release_history(plan, reader, object)?;
    let same = |candidate: &KeptServiceVersion| {
        candidate.spec == version.spec && candidate.images == version.images
    };
    for pos in 0..history.release_versions.len() {
        if same(saved(&history, &history.release_versions[pos])?) {
            let pinned = &mut history.release_versions[pos];
            pinned.references = pinned
                .references
                .checked_add(1)
                .ok_or(StoreError::Corrupt)?;
            let revision = pinned.revision;
            plan.stage(service.stage_history(Some(history)));
            return Ok(revision);
        }
    }
    let revision = history
        .release_versions
        .last()
        .map_or(0, |row| row.revision)
        .checked_add(1)
        .ok_or(StoreError::Corrupt)?;
    let settings = match history.versions.iter().find(|row| same(row)) {
        Some(kept) => PinnedSettings::Kept(kept.generation),
        None => PinnedSettings::Archived(Box::new(version)),
    };
    history.release_versions.push(PinnedServiceVersion {
        revision,
        references: 1,
        settings,
    });
    plan.stage(service.stage_history(Some(history)));
    Ok(revision)
}

pub(in crate::apply) fn release_version(
    reader: &impl Reader,
    object: Object,
    revision: Version,
) -> StorageResult<KeptServiceVersion> {
    let history = history(reader, object)?;
    let pinned = history
        .release_versions
        .iter()
        .find(|row| row.revision == revision)
        .ok_or(StoreError::Corrupt)?;
    Ok(saved(&history, pinned)?.clone())
}

/// Finishes the pin for consistent restores after the registry lookup.
pub(in crate::apply) fn pin_release_images(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    revision: Version,
    images: ServiceImages,
) -> StorageResult<()> {
    let service = ServiceView::of(object).ok_or(StoreError::Corrupt)?;
    let mut history = release_history(plan, reader, object)?;
    let pinned = history
        .release_versions
        .iter_mut()
        .find(|row| row.revision == revision)
        .ok_or(StoreError::Corrupt)?;
    if let PinnedSettings::Archived(version) = &mut pinned.settings {
        if version.images.is_none() {
            version.images = Some(images);
            plan.stage(service.stage_history(Some(history)));
        }
    }
    Ok(())
}

pub(in crate::apply) fn unpin_release(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    revision: Version,
) -> Decision<()> {
    let service = ServiceView::of(object).ok_or(ErrorCode::InvalidRequest)?;
    let mut history = release_history(plan, reader, object)?;
    let row = history
        .release_versions
        .iter_mut()
        .find(|row| row.revision == revision)
        .ok_or(StoreError::Corrupt)?;
    row.references = row.references.checked_sub(1).ok_or(StoreError::Corrupt)?;
    history.release_versions.retain(|row| row.references != 0);
    plan.stage(service.stage_history(retained(history)));
    Ok(())
}

/// The kept version `generation`, with the number of copies and the stop of
/// `value`. Refused while a volume that it uses is gone.
pub(in crate::apply) fn restore(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
    generation: Version,
) -> Decision<KeptServiceVersion> {
    let mut version = history(reader, object)?
        .versions
        .into_iter()
        .find(|version| version.generation == generation)
        .ok_or(ErrorCode::ServiceVersionNotKept)?;
    if !missing_volumes(reader, value.project, &version.spec)?.is_empty() {
        return Err(ErrorCode::ServiceVersionVolumeMissing.into());
    }
    version.spec.keep_run_state(&value.spec);
    Ok(version)
}

/// The kept versions as `identity` may see them. A project key may not read
/// who the people of a project are, so it does not learn who made a change.
pub(in crate::apply) fn versions(
    reader: &impl Reader,
    identity: Identity,
    object: Object,
) -> Decision<ServiceVersions> {
    check(
        reader,
        identity,
        route(OperationId::ListServiceVersions).action(),
        Target::Object(object),
    )?;
    ServiceView::of(object).ok_or(ErrorCode::NotFound)?;
    let value = permanent::row(reader, object)?;
    let history = history(reader, object)?;
    let visible = |mut change: ServiceChange| {
        if matches!(identity, Identity::Key { .. }) {
            change.changed_by = change
                .changed_by
                .filter(|by| !matches!(by, ServiceChangeActor::Person { .. }));
        }
        change
    };
    let mut change = visible(history.current);
    change.was_ready |= ready(reader, object, &value)?;
    Ok(ServiceVersions {
        generation: value.generation,
        change,
        versions: history
            .versions
            .into_iter()
            .rev()
            .map(|version| {
                Ok(ServiceVersion {
                    generation: version.generation,
                    change: visible(version.change),
                    missing_volumes: missing_volumes(reader, value.project, &version.spec)?,
                    spec: version.spec,
                })
            })
            .collect::<StorageResult<_>>()?,
    })
}

/// Whether every copy that should run is ready with the current settings.
fn ready(reader: &impl Reader, object: Object, value: &PermanentResource) -> StorageResult<bool> {
    let mut value = value.clone();
    rollout::project_kept(reader, object, &mut value)?;
    let count = value.spec.replica_count();
    Ok(count > 0
        && (0..count).all(|replica| {
            value.observed.iter().any(|report| {
                report.replica == replica
                    && report.generation == value.generation
                    && report.state == ReplicaState::Ready
            })
        }))
}

fn missing_volumes(
    reader: &impl Reader,
    project: ProjectScope,
    spec: &PermanentSpec,
) -> StorageResult<Vec<Uuid>> {
    let mut missing = Vec::new();
    for id in spec.volume_ids() {
        let volume = object_resource(reader, obj(Collection::Volumes { project }, id))?;
        if !matches!(volume, Some(Resource::Volume(volume)) if volume.state != VolumeState::Deleting)
        {
            missing.push(id);
        }
    }
    Ok(missing)
}

#[cfg(any(test, feature = "testing"))]
pub(in crate::apply) fn check_invariants(
    history: &ServiceHistory,
    value: Option<&PermanentResource>,
) -> Result<(), String> {
    if history
        .release_versions
        .iter()
        .any(|row| row.references == 0 || saved(history, row).is_err())
    {
        return Err("invalid pinned service version".into());
    }
    let Some(value) = value else {
        return if history.versions.is_empty() {
            Ok(())
        } else {
            Err("ordinary versions of a service that does not exist".into())
        };
    };
    let generations: Vec<_> = history
        .versions
        .iter()
        .map(|version| version.generation)
        .collect();
    if generations.len() > MAX_SERVICE_VERSIONS
        || !generations.windows(2).all(|pair| pair[0] < pair[1])
        || generations
            .last()
            .is_some_and(|last| *last >= value.generation)
    {
        return Err(format!(
            "versions {generations:?} of a service at generation {}",
            value.generation
        ));
    }
    Ok(())
}
