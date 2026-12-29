//! Keeps the earlier settings of a service and finds one to go back to.

use super::ServiceView;
use crate::apply::*;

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
pub(in crate::apply) fn begin(plan: &mut Plan, object: Object, change: ServiceChange) {
    if let Some(service) = ServiceView::of(object) {
        plan.stage(service.stage_history(Some(ServiceHistory {
            current: change,
            versions: Vec::new(),
        })));
    }
}

/// Records an edit of `earlier`. With a `change` the settings are replaced,
/// so the earlier ones are kept. Without one only the number of copies
/// changed, or the service stopped or started. The logins of its databases
/// are not kept: they can be gone by the time it goes back, and the ones it has
/// then stay.
pub(in crate::apply) fn record(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    earlier: &PermanentResource,
    change: Option<ServiceChange>,
) -> Decision<()> {
    let Some(service) = ServiceView::of(object) else {
        return Ok(());
    };
    let before = history(reader, object)?;
    let mut after = before.clone();
    // After a stop nothing is ready any more, so remember that it was.
    after.current.was_ready |= ready(earlier);
    if let Some(change) = change {
        let mut spec = earlier.spec.clone();
        for login in storage::database::logins_of(reader, object)? {
            spec.change_secrets(&login.secrets(), &[]);
        }
        after.versions.push(KeptServiceVersion {
            generation: earlier.generation,
            change: std::mem::replace(&mut after.current, change),
            spec,
            images: storage::pinned_images(reader, object, earlier.generation)?,
        });
        let surplus = after.versions.len().saturating_sub(MAX_SERVICE_VERSIONS);
        after.versions.drain(..surplus);
    }
    if after != before {
        plan.stage(service.stage_history(Some(after)));
    }
    Ok(())
}

/// Forgets the versions of a deleted service.
pub(in crate::apply) fn forget(plan: &mut Plan, object: Object) {
    if let Some(service) = ServiceView::of(object) {
        plan.stage(service.stage_history(None));
    }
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
    change.was_ready |= ready(&value);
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
fn ready(value: &PermanentResource) -> bool {
    let count = value.spec.replica_count();
    count > 0
        && (0..count).all(|replica| {
            value.observed.iter().any(|report| {
                report.replica == replica
                    && report.generation == value.generation
                    && report.state == ReplicaState::Ready
            })
        })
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
    let Some(value) = value else {
        return Err("versions of a service that does not exist".into());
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
