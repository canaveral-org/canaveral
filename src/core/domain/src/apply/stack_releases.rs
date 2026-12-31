use crate::apply::container::{
    history,
    placement::{self, ReleaseRoom},
};
use crate::apply::scope::{OwnedKey, OwnerView, Staged};
use crate::apply::*;
use crate::service_history::StackServiceProof;
use std::collections::{BTreeMap, BTreeSet};

mod resources;
mod transfers;

const MAX_PROJECT_STACKS: usize = 64;
const MAX_PROJECT_SERVICES_SCANNED: usize = 4_096;
const STABILITY_SECONDS: Timestamp = 10;
const PROGRESS_WAIT_SECONDS: Timestamp = 10 * 60;
/// The final check visits services in order, and again when one fails after its
/// turn. A repeated visit keeps `RENEWALS_SPENT - renewals left` in `ready`, far
/// above any real count, so it survives a new leader and its proofs add nothing.
/// There is one renewal per changed service; then all visits share one limit.
/// So the final check ends within 3 * copies + 2 limits per changed service:
/// one for its first visit, one per counted proof and one renewal.
const RENEWALS_SPENT: u16 = u16::MAX;
/// One readiness proof and the clock ticks at both ends of it.
const LAST_PROOF_SECONDS: Timestamp = STABILITY_SECONDS + 2 * CLOCK_TICK_CAP as Timestamp;

struct HistoryKey(ProjectScope, Uuid);

impl OwnedKey for HistoryKey {
    type Value = Option<StackReleaseHistory>;
    const OWNER: Owner = Owner::Container;

    fn record_key(&self) -> RecordKey {
        RecordKey::StackReleaseHistory(self.0, self.1)
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        match record {
            Record::StackReleaseHistory(history) => Ok(Some(history)),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: Self::Value) -> Record {
        value.map_or(Record::Pruned, Record::StackReleaseHistory)
    }
}

struct PlanKey(ProjectScope, Uuid);

impl OwnedKey for PlanKey {
    type Value = StackReleaseWork;
    const OWNER: Owner = Owner::Container;

    fn record_key(&self) -> RecordKey {
        RecordKey::StackReleasePlan(self.0, self.1)
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        match record {
            Record::StackReleasePlan(steps) => Ok(steps),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(work: Self::Value) -> Record {
        if work == StackReleaseWork::default() {
            Record::Pruned
        } else {
            Record::StackReleasePlan(work)
        }
    }
}

struct ActiveKey(Uuid);

impl OwnedKey for ActiveKey {
    type Value = Option<StackReleaseActive>;
    const OWNER: Owner = Owner::Container;

    fn record_key(&self) -> RecordKey {
        RecordKey::Subject(Subject::Object(obj(
            Collection::ActiveStackReleases,
            self.0,
        )))
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        match record {
            Record::StackReleaseActive(active) => Ok(Some(*active)),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: Self::Value) -> Record {
        value.map_or(Record::Pruned, |active| {
            Record::StackReleaseActive(Box::new(active))
        })
    }
}

struct IndexKey(ProjectScope, Uuid);

impl OwnedKey for IndexKey {
    type Value = bool;
    const OWNER: Owner = Owner::Container;

    fn record_key(&self) -> RecordKey {
        RecordKey::Subject(Subject::Object(obj(
            Collection::ProjectStackReleases { project: self.0 },
            self.1,
        )))
    }

    fn decode(record: Record) -> StorageResult<Self::Value> {
        match record {
            Record::StackReleaseIndex => Ok(true),
            _ => Err(StoreError::Corrupt),
        }
    }

    fn encode(value: Self::Value) -> Record {
        if value {
            Record::StackReleaseIndex
        } else {
            Record::Pruned
        }
    }
}

const RELEASE_PAGE: usize = 32;

pub(super) fn active(
    reader: &impl Reader,
    identity: Identity,
    after: Option<Uuid>,
) -> Decision<View> {
    if !matches!(identity, Identity::Internal) {
        return Err(ErrorCode::Forbidden.into());
    }
    let page = reader.objects(Collection::ActiveStackReleases, after, RELEASE_PAGE)?;
    let next_after = if page.len() == RELEASE_PAGE {
        page.last().map(|(object, _)| object.id)
    } else {
        None
    };
    let mut items = Vec::with_capacity(page.len());
    for (_, record) in page {
        let Record::StackReleaseActive(active) = record else {
            return Err(StoreError::Corrupt.into());
        };
        items.push(active.cursor);
    }
    Ok(View::ActiveStackReleases { items, next_after })
}

pub(super) fn forget_project(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
) -> Decision<()> {
    let mut pinned_services = BTreeSet::new();
    let collection = Collection::ProjectStackReleases { project };
    for (object, _) in reader.objects(collection, None, MAX_PROJECT_STACKS)? {
        let stack = object.id;
        let history = book(reader, project, stack)?;
        pinned_services.extend(
            history
                .releases
                .into_iter()
                .flat_map(|release| release.services.into_iter().map(|member| member.service)),
        );
        if let Some(active) = OwnerView::reader(reader).get(&ActiveKey(stack))?.flatten() {
            if let Some(wait) = active.progress.waiting {
                pinned_services.insert(wait.service);
            }
            plan.stage(Staged::new(ActiveKey(stack), None));
        }
        let work_key = PlanKey(project, stack);
        if let Some(work) = OwnerView::reader(reader).get(&work_key)? {
            pinned_services.extend(
                work.transfers
                    .into_iter()
                    .map(|transfer| transfer.donor.service),
            );
            plan.stage(Staged::new(work_key, StackReleaseWork::default()));
        }
        plan.stage(Staged::new(HistoryKey(project, stack), None));
        plan.stage(Staged::new(IndexKey(project, stack), false));
    }
    for id in pinned_services {
        history::forget_stack_project(plan, service(project, id))?;
    }
    Ok(())
}

fn managed_stack(resource: &Resource) -> Option<Uuid> {
    let manager = match resource {
        Resource::Permanent(resource) => resource.managed_by,
        Resource::Volume(resource) => resource.managed_by,
        _ => return None,
    };
    match manager {
        PermanentManager::Stack { id } => Some(id),
        _ => None,
    }
}

fn managed_stacks(
    reader: &impl Reader,
    project: ProjectScope,
) -> StorageResult<Option<BTreeSet<Uuid>>> {
    let mut stacks = BTreeSet::new();
    for collection in [
        Collection::PermanentLive {
            project,
            resource_kind: PermanentKind::Service,
        },
        Collection::PermanentLive {
            project,
            resource_kind: PermanentKind::Route,
        },
        Collection::Volumes { project },
    ] {
        let rows = reader.objects(collection, None, MAX_PROJECT_SERVICES_SCANNED + 1)?;
        if rows.len() > MAX_PROJECT_SERVICES_SCANNED {
            return Ok(None);
        }
        stacks.extend(rows.into_iter().filter_map(|(_, record)| match record {
            Record::Resource(resource) => managed_stack(&resource),
            _ => None,
        }));
    }
    Ok(Some(stacks))
}

fn pending_volumes(history: &StackReleaseHistory) -> impl Iterator<Item = Uuid> + '_ {
    history
        .releases
        .iter()
        .flat_map(|release| &release.steps)
        .filter_map(|step| {
            (step.action == StackReleaseStepAction::DeletionPending)
                .then_some(step.id)
                .flatten()
        })
}

fn has_pending_volume(
    reader: &impl Reader,
    project: ProjectScope,
    history: &StackReleaseHistory,
) -> StorageResult<bool> {
    for id in pending_volumes(history) {
        if object_resource(reader, obj(Collection::Volumes { project }, id))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Track when a managed stack loses its last resource, including deletes
/// that finish after the release. The history index makes eviction bounded.
pub(super) fn follow_resources(
    plan: &mut Plan,
    reader: &impl Reader,
    at: Timestamp,
) -> StorageResult<()> {
    let mut changed = BTreeSet::new();
    let mut finished_volumes = BTreeSet::new();
    for (subject, event) in &plan.events {
        let Subject::Object(object) = subject else {
            continue;
        };
        let project = match object.collection {
            Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service | PermanentKind::Route,
            }
            | Collection::Volumes { project } => project,
            _ => continue,
        };
        let before = object_resource(reader, *object)?;
        let before = before.as_ref().and_then(managed_stack);
        let after = match event {
            Change::Upsert { resource } => managed_stack(resource),
            Change::Delete { .. } => None,
            _ => continue,
        };
        if before != after {
            changed.extend(
                before
                    .into_iter()
                    .chain(after)
                    .map(|stack| (project, stack)),
            );
        } else if before.is_none()
            && matches!(object.collection, Collection::Volumes { .. })
            && matches!(event, Change::Delete { .. })
        {
            finished_volumes.insert((project, object.id));
        }
    }
    let overlay = resources::Overlay::new(reader, &plan.writes);
    for (project, volume) in finished_volumes {
        for (object, _) in overlay.objects(
            Collection::ProjectStackReleases { project },
            None,
            MAX_PROJECT_STACKS,
        )? {
            if pending_volumes(&book(&overlay, project, object.id)?).any(|id| id == volume) {
                changed.insert((project, object.id));
            }
        }
    }
    let mut updates = Vec::new();
    let mut previous = None;
    for (project, stack) in changed {
        let mut history = book(&overlay, project, stack)?;
        if history.releases.is_empty() {
            continue;
        }
        if previous.as_ref().is_none_or(|(scope, _)| *scope != project) {
            previous = Some((project, managed_stacks(&overlay, project)?));
        }
        let living = previous.as_ref().and_then(|(_, living)| living.as_ref());
        let empty = living.is_some_and(|stacks| !stacks.contains(&stack))
            && !has_pending_volume(&overlay, project, &history)?;
        let empty_at = empty.then(|| history.empty_at.unwrap_or(at));
        if history.empty_at != empty_at {
            history.empty_at = empty_at;
            updates.push((HistoryKey(project, stack), history));
        }
    }
    for (key, history) in updates {
        plan.stage(Staged::new(key, Some(history)));
    }
    Ok(())
}

fn make_history_room(plan: &mut Plan, reader: &impl Reader, project: ProjectScope) -> Decision<()> {
    let rows = reader.objects(
        Collection::ProjectStackReleases { project },
        None,
        MAX_PROJECT_STACKS,
    )?;
    if rows.len() < MAX_PROJECT_STACKS {
        return Ok(());
    }
    let living = managed_stacks(reader, project)?.ok_or(ErrorCode::StackHistoryFull)?;
    let mut oldest = None;
    for (object, _) in rows {
        let stack = object.id;
        if living.contains(&stack)
            || OwnerView::reader(reader)
                .get(&ActiveKey(stack))?
                .flatten()
                .is_some()
        {
            continue;
        }
        let history = book(reader, project, stack)?;
        if has_pending_volume(reader, project, &history)? {
            continue;
        }
        let empty_at = history
            .empty_at
            .or_else(|| {
                history.releases.last().map(|release| {
                    release
                        .steps
                        .last()
                        .map_or(release.created_at, |step| step.at)
                })
            })
            .unwrap_or(0);
        let order = (empty_at, stack);
        if oldest.as_ref().is_none_or(|(best, _)| order < *best) {
            oldest = Some((order, history));
        }
    }
    let ((_, stack), history) = oldest.ok_or(ErrorCode::StackHistoryFull)?;
    for release in history.releases {
        for member in release.services {
            history::unpin_release(
                plan,
                reader,
                service(project, member.service),
                member.revision,
            )?;
        }
    }
    plan.stage(Staged::new(HistoryKey(project, stack), None));
    plan.stage(Staged::new(IndexKey(project, stack), false));
    Ok(())
}

fn stack_id(project: ProjectScope, name: &str) -> Uuid {
    Uuid::new_v5(&project.project_id, format!("stack/{name}").as_bytes())
}

fn service(project: ProjectScope, id: Uuid) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id,
    )
}

fn allowed(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    name: &str,
) -> Decision<()> {
    check(
        reader,
        identity,
        Action::ManagePermanent,
        Target::Project(project),
    )?;
    required(reader, project_object(project))?;
    mutation::name(name)
}

fn book(
    reader: &impl Reader,
    project: ProjectScope,
    stack: Uuid,
) -> StorageResult<StackReleaseHistory> {
    Ok(OwnerView::reader(reader)
        .get(&HistoryKey(project, stack))?
        .flatten()
        .unwrap_or_default())
}

pub(super) fn list(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    name: &str,
) -> Decision<Vec<StackRelease>> {
    allowed(reader, identity, project, name)?;
    let stack = stack_id(project, name);
    let mut releases = book(reader, project, stack)?.releases;
    if let Some(release) = releases
        .iter_mut()
        .rev()
        .find(|release| release.result == StackReleaseResult::Installed)
    {
        let current = live_services(reader, project)?;
        release.current = matches_release(
            reader,
            project,
            PermanentManager::Stack { id: stack },
            release,
            &current,
            false,
        )?;
    }
    let active = OwnerView::reader(reader).get(&ActiveKey(stack))?.flatten();
    if let Some((active, release)) = active.zip(releases.last_mut()).filter(|(active, release)| {
        release.number == active.cursor.number
            && matches!(release.result, StackReleaseResult::Installing { .. })
    }) {
        release.pending = Some(pending(reader, &active, release)?);
    }
    for member in releases
        .iter_mut()
        .flat_map(|release| &mut release.services)
    {
        let version =
            history::release_version(reader, service(project, member.service), member.revision)?;
        if let PermanentConfig::Service(spec) = version.spec.workload {
            member.images = spec
                .containers
                .into_iter()
                .filter_map(|container| {
                    let digest = match &container.image {
                        ServiceImage::Registry(image) => Some(image.digest.clone()),
                        ServiceImage::Imported(_) => version
                            .images
                            .as_ref()
                            .and_then(|images| images.get(&container.image.key()))
                            .map(|image| image.root.digest.clone()),
                    }?;
                    Some((container.name, digest))
                })
                .collect();
        }
    }
    releases.reverse();
    Ok(releases)
}

fn pending(
    reader: &impl Reader,
    active: &StackReleaseActive,
    release: &StackRelease,
) -> Decision<StackReleasePending> {
    use StackReleasePendingReason::*;
    let progress = &active.progress;
    if let Some(name) = &progress.finishing {
        return Ok(StackReleasePending {
            reason: Readiness,
            name: Some(name.clone()),
        });
    }
    let last = release.steps.last();
    let last_name = || last.map(|step| step.service.clone());
    if progress.room_since.is_some() {
        return Ok(StackReleasePending {
            reason: waiting_on_executor(reader, active.cursor.project, progress.waiting.as_ref())?
                .or_else(|| release.pending.as_ref().map(|pending| pending.reason))
                .unwrap_or(ExtraCapacity),
            name: last_name(),
        });
    }
    if progress.recovering.is_some() {
        return Ok(StackReleasePending {
            reason: Restoring,
            name: last_name(),
        });
    }
    let project = active.cursor.project;
    if let Some(wait) = &progress.waiting {
        let object = service(project, wait.service);
        let reason = if !wait.installed {
            StoppingCopies
        } else if wait.room_blocked {
            waiting_on_executor(reader, project, Some(wait))?.unwrap_or(ExtraCapacity)
        } else if wait.attempted {
            Readiness
        } else if pulling_images(
            reader,
            object,
            wait.generation,
            permanent::runs(reader, object)?.values(),
        )? {
            PullingImages
        } else {
            waiting_on_executor(reader, project, Some(wait))?.unwrap_or(StartingCopy)
        };
        return Ok(StackReleasePending {
            reason,
            name: last_name(),
        });
    }
    if last.is_some_and(|step| step.action == StackReleaseStepAction::Parking)
        && progress.deadline.is_some()
    {
        return Ok(StackReleasePending {
            reason: MovingVolume,
            name: last_name(),
        });
    }

    let stack = stack_id(project, &active.cursor.name);
    let work = OwnerView::reader(reader)
        .get(&PlanKey(project, stack))?
        .unwrap_or_default();
    if let Some(object) = progress.removing {
        let name = work
            .resources
            .iter()
            .find(|step| step.object == object)
            .map(|step| step.name.clone());
        return Ok(StackReleasePending {
            reason: Removal,
            name,
        });
    }
    let preceding_resources = work
        .resources
        .iter()
        .filter(|step| step.before_services() || step.route())
        .count();
    let position = usize::from(active.cursor.position);
    if let Some(name) = position
        .checked_sub(preceding_resources + release.services.len())
        .and_then(|index| release.removed_services.get(index))
    {
        return Ok(StackReleasePending {
            reason: Removal,
            name: Some(name.clone()),
        });
    }
    Ok(StackReleasePending {
        reason: StartingStep,
        name: None,
    })
}

fn pulling_images<'a>(
    reader: &impl Reader,
    object: Object,
    generation: Version,
    runs: impl Iterator<Item = &'a PermanentRun>,
) -> StorageResult<bool> {
    let view = OwnerView::reader(reader);
    for run in runs.filter(|run| {
        run.work.generation() == generation
            && !run.retiring
            && run.sample.is_none()
            && run.exit.is_none()
    }) {
        if container::progress(&view, object, run.work.replica)?.is_some_and(|entry| {
            entry.work == run.work
                && matches!(
                    entry.result,
                    RemoteResult::Accepted
                        | RemoteResult::Downloading { .. }
                        | RemoteResult::Unknown
                )
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn preview(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    name: &str,
    action: &StackReleaseAction,
    at: Timestamp,
) -> Decision<Applied> {
    match action {
        StackReleaseAction::Apply {
            services,
            removals,
            preview: true,
            ..
        } => {
            let collection = service(project, Uuid::nil()).collection;
            check(
                reader,
                identity,
                collection.list_action(),
                collection.target(),
            )?;
            required(reader, project_object(project))?;
            mutation::name(name)?;
            if services.len() > MAX_RELEASE_SERVICES || removals.len() > MAX_RELEASE_SERVICES {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let target = ReleaseTarget {
                project,
                stack: stack_id(project, name),
                name,
                identity,
                at,
            };
            let mut answer = target.new_release(reader, &StackReleaseHistory::default())?;
            let current = live_services(reader, project)?;
            let next: BTreeMap<_, _> = services
                .iter()
                .map(|service| (service.spec.name.as_str(), service.spec.volume_ids()))
                .collect();
            for wanted in services {
                let object = service(project, wanted.service);
                let earlier = match object_resource(reader, object)? {
                    Some(Resource::Permanent(earlier))
                        if earlier.state == PermanentState::Desired
                            && earlier.spec.name == wanted.spec.name =>
                    {
                        Some(earlier)
                    }
                    None => None,
                    _ => continue,
                };
                let returning = transfers::preview_returns(
                    target.manager(),
                    &current,
                    &next,
                    removals,
                    &wanted.spec,
                );
                let room = placement::release_room(
                    reader,
                    object,
                    earlier.as_deref(),
                    &wanted.spec,
                    &returning,
                )?;
                record_room(&mut answer, room, &wanted.spec.name);
            }
            Ok(Applied::StackRelease(Box::new(answer)))
        }
        StackReleaseAction::RollBack { preview: true, .. } => {
            let command = CommandV2 {
                actor: Actor::Internal,
                at,
                operation: None,
                if_match: None,
                mutation: Mutation::StackRelease {
                    project,
                    name: name.to_owned(),
                    action: action.clone(),
                },
            };
            Ok(prepare(reader, identity, &command, at)?.outcome)
        }
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

pub(super) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    at: Timestamp,
) -> Decision<Plan> {
    let Mutation::StackRelease {
        project,
        name,
        action,
    } = &command.mutation
    else {
        return Err(StoreError::Corrupt.into());
    };
    if matches!(action, StackReleaseAction::Advance { .. }) {
        if !matches!(identity, Identity::Internal) {
            return Err(ErrorCode::Forbidden.into());
        }
    } else {
        allowed(reader, identity, *project, name)?;
    }
    let stack = stack_id(*project, name);
    let mut book = book(reader, *project, stack)?;
    let mut plan = Plan::new(Applied::Empty);
    let prior = book.clone();
    let mut active = OwnerView::reader(reader).get(&ActiveKey(stack))?.flatten();
    let prior_active = active.clone();
    let target = ReleaseTarget {
        project: *project,
        stack,
        name,
        identity,
        at: if matches!(action, StackReleaseAction::Advance { .. }) {
            command.at
        } else {
            at
        },
    };
    match action {
        StackReleaseAction::Apply {
            intent,
            services,
            removals,
            confirm,
            preview,
            resources,
        } => {
            if let Some(previous) = book.releases.iter().rev().find(|release| {
                release.intent == Some(*intent)
                    && matches!(release.result, StackReleaseResult::Installing { .. })
            }) {
                plan.outcome = Applied::StackRelease(Box::new(previous.clone()));
                return Ok(plan);
            }
            if intent.is_nil()
                || services.len() > MAX_RELEASE_SERVICES
                || removals.len() > MAX_RELEASE_SERVICES
                || resources.len() > MAX_RELEASE_RESOURCES
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let mut names = BTreeSet::new();
            if services
                .iter()
                .any(|target| !names.insert(&target.spec.name))
                || removals.iter().any(|name| !names.insert(name))
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let current = live_services(reader, target.project)?;
            let prepared = resources::prepare(target, reader, resources)?;
            let validation = resources::Overlay::new(reader, &prepared.volumes.writes);
            let remove = checked_removals(&current, target.manager(), removals)?;
            if book.releases.is_empty() {
                target.seed_baseline(&mut plan, reader, &mut book, &current, services)?;
            }
            let mut release = target.new_release(reader, &book)?;
            let mut quota = Plan::new(Applied::Empty);
            for requested in services {
                if requested.service.is_nil() {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                let object = service(target.project, requested.service);
                let actual = current
                    .get(&requested.spec.name)
                    .and_then(|values| values.iter().find(|row| row.id == object.id));
                target.guard_name(
                    &current,
                    &requested.spec.name,
                    requested.service,
                    requested.adopt,
                )?;
                let PermanentConfig::Service(spec) = &requested.spec.workload else {
                    return Err(ErrorCode::InvalidRequest.into());
                };
                if spec.engine.is_some()
                    || spec
                        .containers
                        .iter()
                        .any(|container| !matches!(container.image, ServiceImage::Registry(_)))
                {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                let identical = actual.is_some_and(|row| row.spec == requested.spec);
                if !identical
                    && !requested.overwrite
                    && actual.is_some_and(|row| row.drift.is_some())
                {
                    return Err(ErrorCode::PermanentManagementConflict.into());
                }
                if let Some(refused) =
                    validate_settings(target, &validation, actual, &requested.spec)?
                {
                    return Ok(refused);
                }
                if actual.is_none()
                    && reader
                        .get(&RecordKey::Subject(Subject::Object(object)))?
                        .is_some()
                {
                    return Err(ErrorCode::AlreadyExists.into());
                }
                check_quota(
                    &mut quota,
                    &validation,
                    target.project,
                    actual,
                    &requested.spec,
                )?;
                if actual
                    .is_some_and(|row| permanent::release_requires_stop(&row.spec, &requested.spec))
                {
                    release
                        .interrupted_services
                        .push(requested.spec.name.clone());
                }
                let generation = actual.map_or(0, |row| row.generation);
                let images = if identical {
                    storage::pinned_images(reader, object, generation)?
                } else {
                    None
                };
                let revision = history::pin_release(
                    &mut plan,
                    reader,
                    object,
                    KeptServiceVersion {
                        generation,
                        change: ServiceChange::default(),
                        spec: requested.spec.clone(),
                        images,
                    },
                )?;
                let name = requested.spec.name.clone();
                let proven = match actual {
                    Some(row) if identical => proved_settings(reader, object, row)?,
                    _ => false,
                };
                if !proven
                    || actual.is_some_and(|row| {
                        row.managed_by != target.manager() || row.drift.is_some()
                    })
                {
                    release.changed_services.push(name.clone());
                }
                release.services.push(StackReleaseMember {
                    name,
                    service: object.id,
                    revision,
                    images: BTreeMap::new(),
                    adopt: requested.adopt,
                    overwrite: requested.overwrite,
                    expected_state: actual.map(service_state).transpose()?,
                });
            }
            release.removed_services = remove;
            let mut final_references = Plan::new(Applied::Empty);
            for requested in services {
                let object = service(target.project, requested.service);
                let before = current
                    .get(&requested.spec.name)
                    .and_then(|rows| rows.first())
                    .map(|row| row.spec.volume_ids())
                    .unwrap_or_default();
                storage::update_references(
                    &mut final_references,
                    object,
                    target.project,
                    &before,
                    &requested.spec.volume_ids(),
                );
            }
            for row in release
                .removed_services
                .iter()
                .filter_map(|name| current.get(name))
                .flatten()
                .filter(|row| row.managed_by == target.manager())
            {
                permanent::remove_release_service(reader, row.clone(), target.manager())?;
                storage::update_references(
                    &mut final_references,
                    service(target.project, row.id),
                    target.project,
                    &row.spec.volume_ids(),
                    &BTreeSet::new(),
                );
            }
            for step in prepared.steps.iter().filter(|step| step.service()) {
                let row = permanent::row(reader, step.object)?;
                storage::update_references(
                    &mut final_references,
                    step.object,
                    target.project,
                    &row.spec.volume_ids(),
                    &BTreeSet::new(),
                );
            }
            resources::preflight_removals(
                target,
                &resources::Overlay::new(&validation, &final_references.writes),
                &prepared.steps,
            )?;
            target.keep_extras(&mut plan, reader, &mut release, &current, false)?;
            if active.is_none()
                && release.changed_services.is_empty()
                && release.removed_services.is_empty()
                && resources.is_empty()
            {
                return Ok(Plan::new(Applied::Empty));
            }
            let transfers = transfers::prepare(target, &mut plan, reader, &mut release, &current)?;
            target.capacity(&validation, &plan, &current, &mut release, &transfers)?;
            if *preview {
                return Ok(Plan::new(Applied::StackRelease(Box::new(release))));
            }
            target.require_confirmation(&release, *confirm)?;
            let work = StackReleaseWork {
                resources: prepared.steps,
                transfers,
                removals: removal_guards(&release, &current)?,
            };
            release.intent = Some(*intent);
            target.replace(&mut plan, reader, &mut book, &mut active, &release)?;
            target.append(&mut plan, reader, &mut book, release)?;
            plan.stage(Staged::new(PlanKey(*project, stack), work));
            active = Some(new_active(
                *project,
                name,
                book.releases.last().ok_or(StoreError::Corrupt)?.number,
            ));
        }
        StackReleaseAction::RollBack {
            to,
            remove,
            preview,
            confirm,
        } => {
            let current = live_services(reader, target.project)?;
            let previous = book
                .releases
                .iter()
                .rev()
                .find(|release| release.result == StackReleaseResult::Installed);
            let selected = match to {
                Some(number) => book.releases.iter().find(|release| {
                    release.number == *number && release.result == StackReleaseResult::Installed
                }),
                None => {
                    let pending = active.as_ref().and(book.releases.last());
                    let undoing = pending.and_then(|release| release.rollback_of);
                    let mut good = book.releases.iter().rev().filter(|release| {
                        release.result == StackReleaseResult::Installed
                            && release.restored_from.is_none()
                            && !release.rolled_back
                            && Some(release.number) != undoing
                    });
                    // A second rollback can replace the running rollback, but
                    // must not select the release that it is still undoing.
                    let continuing = pending
                        .and_then(|release| release.restored_from)
                        .and_then(|number| good.clone().find(|release| release.number == number));
                    let newest = good.next();
                    match (continuing, newest) {
                        (Some(continuing), _) => Some(continuing),
                        (None, Some(newest)) if active.is_none() => {
                            let running = previous
                                .filter(|release| release.restored_from == Some(newest.number))
                                .unwrap_or(newest);
                            let newer_work = book.releases.iter().any(|release| {
                                release.number > running.number && !release.steps.is_empty()
                            });
                            if !newer_work
                                || matches_release(
                                    reader,
                                    target.project,
                                    target.manager(),
                                    running,
                                    &current,
                                    true,
                                )?
                            {
                                good.next()
                            } else {
                                Some(newest)
                            }
                        }
                        (None, newest) => newest,
                    }
                }
            };
            let Some(selected) = selected else {
                if to.is_some() {
                    return Err(ErrorCode::NotFound.into());
                }
                return Ok(Plan::new(Applied::StackReleaseRefused {
                    reason: ErrorCode::NotFound,
                    detail: format!(
                        concat!(
                            "This app has no earlier working release to go back to. ",
                            "Run `stack releases {name}` to list releases. ",
                            "Use `stack rollback {name} --to NUMBER` to install a specific release.",
                        ),
                        name = name,
                    ),
                }));
            };
            let mut release = target.new_release(reader, &book)?;
            release.restored_from = Some(selected.number);
            release.rollback_of = previous
                .map(|release| release.restored_from.unwrap_or(release.number))
                .filter(|number| *number != selected.number);
            let mut quota = Plan::new(Applied::Empty);
            let mut restored_volumes = BTreeSet::new();
            for member in &selected.services {
                let object = service(target.project, member.service);
                let mut version = history::release_version(reader, object, member.revision)?;
                let earlier = match current.get(&member.name).map(Vec::as_slice) {
                    None => None,
                    Some([row])
                        if row.state == PermanentState::Desired
                            && (row.managed_by == target.manager()
                                || member.adopt
                                    && row.managed_by.is_direct()
                                    && row.id == member.service) =>
                    {
                        Some(row)
                    }
                    Some([row])
                        if row.managed_by == target.manager()
                            && row.state == PermanentState::Deleting =>
                    {
                        None
                    }
                    _ => return Err(ErrorCode::PermanentManagementConflict.into()),
                };
                if let Some(earlier) = earlier {
                    keep_release_run_state(reader, earlier, &mut version.spec)?;
                }
                if let Some(refused) = validate_settings(target, reader, earlier, &version.spec)? {
                    return Ok(refused);
                }
                check_quota(&mut quota, reader, target.project, earlier, &version.spec)?;
                if earlier
                    .is_some_and(|row| permanent::release_requires_stop(&row.spec, &version.spec))
                {
                    release.interrupted_services.push(member.name.clone());
                }
                let unchanged =
                    earlier.is_some_and(|row| row.drift.is_none() && row.spec == version.spec);
                let unchanged = match (unchanged, version.images.as_ref(), earlier) {
                    (true, Some(images), Some(row)) => {
                        storage::pinned_images(
                            reader,
                            service(target.project, row.id),
                            row.generation,
                        )?
                        .as_ref()
                            == Some(images)
                    }
                    _ => unchanged,
                };
                let proven = match earlier {
                    Some(row) if unchanged => {
                        proved_settings(reader, permanent::resource_object(row), row)?
                    }
                    _ => false,
                };
                if !version.spec.stopped() {
                    restored_volumes.extend(version.spec.volume_ids());
                }
                let revision = history::pin_release(&mut plan, reader, object, version)?;
                release.services.push(StackReleaseMember {
                    revision,
                    overwrite: false,
                    expected_state: earlier.map(service_state).transpose()?,
                    ..member.clone()
                });
                if !proven {
                    release.changed_services.push(member.name.clone());
                }
            }
            // Any extra service that still names a volume returned to an
            // earlier service must go, even when other extras are kept.
            for (name, rows) in &current {
                if !release.services.iter().any(|member| member.name == *name)
                    && rows.iter().any(|row| {
                        row.managed_by == target.manager()
                            && row.state == PermanentState::Desired
                            && !row.spec.volume_ids().is_disjoint(&restored_volumes)
                    })
                {
                    release.removed_services.push(name.clone());
                }
            }
            target.keep_extras(&mut plan, reader, &mut release, &current, *remove)?;
            for row in release
                .removed_services
                .iter()
                .filter_map(|name| current.get(name))
                .flatten()
                .filter(|row| row.managed_by == target.manager())
            {
                permanent::remove_release_service(reader, row.clone(), target.manager())?;
            }
            let transfers = transfers::prepare(target, &mut plan, reader, &mut release, &current)?;
            target.capacity(reader, &plan, &current, &mut release, &transfers)?;
            let work = StackReleaseWork {
                resources: Vec::new(),
                transfers,
                removals: removal_guards(&release, &current)?,
            };
            if *preview {
                return Ok(Plan::new(Applied::StackRelease(Box::new(release))));
            }
            target.require_confirmation(&release, *confirm)?;
            target.replace(&mut plan, reader, &mut book, &mut active, &release)?;
            target.append(&mut plan, reader, &mut book, release)?;
            plan.stage(Staged::new(PlanKey(*project, stack), work));
            active = Some(new_active(
                *project,
                name,
                book.releases.last().ok_or(StoreError::Corrupt)?.number,
            ));
        }
        StackReleaseAction::Advance {
            number,
            position,
            epoch,
        } => {
            let Some(running) = active.as_mut().filter(|active| {
                active.cursor.number == *number && active.cursor.position == *position
            }) else {
                return Ok(plan);
            };
            let progress = &mut running.progress;
            let finishing = progress.finishing.is_some();
            let new_epoch = progress.epoch != *epoch;
            if new_epoch {
                progress.epoch = *epoch;
                // Ready copies must prove a fresh interval, so their readiness
                // window restarts. The overall progress limit keeps running:
                // the cluster clock barely moves without a leader, and without
                // that limit repeated elections could keep a stuck release alive.
                if [&progress.waiting, &progress.donor_wait]
                    .into_iter()
                    .flatten()
                    .any(|wait| wait.installed)
                {
                    progress.deadline = None;
                }
                for wait in [&mut progress.waiting, &mut progress.donor_wait]
                    .into_iter()
                    .flatten()
                {
                    wait.settling.clear();
                }
            }
            let release = book.releases.last_mut().ok_or(StoreError::Corrupt)?;
            let steps = OwnerView::reader(reader)
                .get(&PlanKey(*project, stack))?
                .unwrap_or_default();
            let decision = if finishing {
                Ok(())
            } else {
                target.advance(&mut plan, reader, release, progress, &steps, *position)
            };
            match decision {
                Ok(()) => {}
                Err(Failure::Rejected(reason)) => {
                    // A step only publishes writes when its entire decision succeeds.
                    plan = Plan::new(Applied::Empty);
                    *release = prior.releases.last().ok_or(StoreError::Corrupt)?.clone();
                    *progress = prior_active
                        .as_ref()
                        .ok_or(StoreError::Corrupt)?
                        .progress
                        .clone();
                    let service = release
                        .steps
                        .last()
                        .map_or_else(|| name.clone(), |step| step.service.clone());
                    target.clear_wait(&mut plan, reader, &mut progress.waiting)?;
                    release.result = StackReleaseResult::Stopped {
                        service,
                        reason,
                        recovery_error: progress.recovering.map(|_| reason),
                    };
                }
                Err(error) => return Err(error),
            }
            if finishing || release.result == StackReleaseResult::Installed {
                target.finish(&mut plan, reader, release, progress, *position)?;
            }
            if let StackReleaseResult::Installing { position } = release.result {
                if running.cursor.position != position {
                    progress.progress_at = None;
                }
                running.cursor.position = position;
            } else {
                if release.result == StackReleaseResult::Installed {
                    if let Some(rolled_back) = release.rollback_of {
                        if let Some(row) =
                            book.releases.iter_mut().find(|r| r.number == rolled_back)
                        {
                            row.rolled_back = true;
                        }
                    }
                }
                active = None;
                forget_work(&mut plan, reader, *project, stack)?;
            }
        }
    }
    let mut release = book.releases.last().cloned().ok_or(StoreError::Corrupt)?;
    if !matches!(action, StackReleaseAction::Advance { .. }) && prior.releases.is_empty() {
        make_history_room(&mut plan, reader, *project)?;
        plan.stage(Staged::new(IndexKey(*project, stack), true));
    }
    if prior != book {
        plan.stage(Staged::new(HistoryKey(*project, stack), Some(book)));
    }
    if prior_active != active {
        plan.stage(Staged::new(ActiveKey(stack), active));
    }
    release.current = release.result == StackReleaseResult::Installed;
    plan.outcome = Applied::StackRelease(Box::new(release));
    Ok(plan)
}

fn new_active(project: ProjectScope, name: &str, number: Version) -> StackReleaseActive {
    StackReleaseActive {
        cursor: StackReleaseCursor {
            project,
            name: name.to_owned(),
            number,
            position: 0,
        },
        progress: StackReleaseProgress::default(),
    }
}

fn forget_work(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    stack: Uuid,
) -> Decision<()> {
    let key = PlanKey(project, stack);
    if let Some(work) = OwnerView::reader(reader).get(&key)? {
        for transfer in work.transfers {
            history::unpin_release(
                plan,
                reader,
                service(project, transfer.donor.service),
                transfer.donor.revision,
            )?;
        }
        plan.stage(Staged::new(key, StackReleaseWork::default()));
    }
    Ok(())
}

fn removal_guards(
    release: &StackRelease,
    current: &BTreeMap<String, Vec<PermanentResource>>,
) -> StorageResult<BTreeMap<String, Fingerprint>> {
    release
        .removed_services
        .iter()
        .filter_map(|name| {
            let row = current.get(name)?.first()?;
            Some(service_state(row).map(|state| (name.clone(), state)))
        })
        .collect()
}

fn validate_settings(
    target: ReleaseTarget<'_>,
    reader: &impl Reader,
    earlier: Option<&PermanentResource>,
    spec: &PermanentSpec,
) -> Decision<Option<Plan>> {
    match permanent::validate_release_settings(
        reader,
        target.identity,
        target.project,
        target.manager(),
        earlier,
        spec,
    ) {
        Ok(()) => Ok(None),
        Err(Failure::Rejected(reason)) => {
            let item = match reason {
                ErrorCode::ServiceVersionVolumeMissing => {
                    let mut missing = None;
                    for id in spec.volume_ids() {
                        if !matches!(object_resource(reader, obj(Collection::Volumes { project: target.project }, id))?,
                            Some(Resource::Volume(volume)) if volume.state != VolumeState::Deleting)
                        {
                            missing = Some(format!("volume {id}"));
                            break;
                        }
                    }
                    missing
                }
                ErrorCode::SecretUnresolved => {
                    let mut missing = None;
                    if let PermanentConfig::Service(service) = &spec.workload {
                        for reference in service
                            .containers
                            .iter()
                            .flat_map(|container| &container.secrets)
                        {
                            if object_resource(
                                reader,
                                obj(
                                    Collection::Secrets {
                                        project: target.project,
                                    },
                                    reference.id,
                                ),
                            )?
                            .is_none()
                            {
                                missing = Some(format!("secret {}", reference.id));
                                break;
                            }
                        }
                    }
                    missing
                }
                ErrorCode::ModelUnresolved
                | ErrorCode::ModelNotFound
                | ErrorCode::ModelRemoving => {
                    let mut missing = None;
                    for id in spec.model_ids() {
                        if matches!(
                            storage::models::require(reader, [id]),
                            Err(Failure::Rejected(_))
                        ) {
                            missing = Some(format!("model {id}"));
                            break;
                        }
                    }
                    missing
                }
                _ => return Err(reason.into()),
            };
            let detail = item.map_or_else(
                || format!("Service {:?} has an unavailable dependency.", spec.name),
                |item| format!("Service {:?} needs {item}.", spec.name),
            );
            Ok(Some(Plan::new(Applied::StackReleaseRefused {
                reason,
                detail,
            })))
        }
        Err(error) => Err(error),
    }
}

fn check_quota(
    accumulated: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    earlier: Option<&PermanentResource>,
    next: &PermanentSpec,
) -> Decision<()> {
    let mut step = Plan::new(Applied::Empty);
    let view = resources::Overlay::new(reader, &accumulated.writes);
    permanent::preflight_release_quota(
        &mut step,
        &view,
        project,
        earlier.map(|row| &row.spec),
        next,
    )?;
    accumulated.writes.extend(step.writes);
    Ok(())
}

fn service_state(row: &PermanentResource) -> StorageResult<Fingerprint> {
    let encoded = serde_json::to_vec(&(&row.spec, row.generation, row.managed_by, row.drift))
        .map_err(|_| StoreError::Corrupt)?;
    Ok(Fingerprint::of(&encoded))
}

#[derive(Clone, Copy)]
struct ReleaseTarget<'a> {
    project: ProjectScope,
    stack: Uuid,
    name: &'a str,
    identity: Identity,
    at: Timestamp,
}

impl ReleaseTarget<'_> {
    fn manager(self) -> PermanentManager {
        PermanentManager::Stack { id: self.stack }
    }

    fn new_release(
        self,
        reader: &impl Reader,
        book: &StackReleaseHistory,
    ) -> Decision<StackRelease> {
        let number = book
            .releases
            .last()
            .map_or(0, |release| release.number)
            .checked_add(1)
            .ok_or(StoreError::Corrupt)?;
        Ok(StackRelease {
            stack: self.name.to_owned(),
            number,
            current: false,
            created_at: self.at,
            created_by: history::change(reader, self.identity, self.at)?.changed_by,
            restored_from: None,
            rollback_of: None,
            rolled_back: false,
            intent: None,
            services: Vec::new(),
            changed_services: Vec::new(),
            kept_services: Vec::new(),
            removed_services: Vec::new(),
            interrupted_services: Vec::new(),
            room_risks: Vec::new(),
            room_unknown: Vec::new(),
            pending: None,
            result: StackReleaseResult::Installing { position: 0 },
            steps: Vec::new(),
        })
    }

    fn require_confirmation(self, release: &StackRelease, confirmed: bool) -> Decision<()> {
        if !confirmed
            && (!release.interrupted_services.is_empty() || !release.removed_services.is_empty())
        {
            return Err(ErrorCode::ServiceReleaseRequiresStop.into());
        }
        Ok(())
    }

    fn seed_baseline(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        book: &mut StackReleaseHistory,
        current: &BTreeMap<String, Vec<PermanentResource>>,
        services: &[StackReleaseTarget],
    ) -> Decision<()> {
        let mut baseline = self.new_release(reader, book)?;
        baseline.number = 0;
        baseline.created_by = None;
        baseline.result = StackReleaseResult::Installed;
        for row in current
            .values()
            .flatten()
            .filter(|row| row.state == PermanentState::Desired)
        {
            let adopt = row.managed_by.is_direct()
                && services
                    .iter()
                    .any(|target| target.adopt && target.service == row.id);
            if row.managed_by != self.manager() && !adopt {
                continue;
            }
            if baseline.services.len() == MAX_RELEASE_SERVICES {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let revision = history::pin_release(
                plan,
                reader,
                service(self.project, row.id),
                version_of(reader, row)?,
            )?;
            baseline.services.push(StackReleaseMember {
                name: row.spec.name.clone(),
                service: row.id,
                revision,
                images: BTreeMap::new(),
                adopt,
                overwrite: false,
                expected_state: Some(service_state(row)?),
            });
        }
        if !baseline.services.is_empty() {
            book.releases.push(baseline);
        }
        Ok(())
    }

    fn replace(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        book: &mut StackReleaseHistory,
        active: &mut Option<StackReleaseActive>,
        next: &StackRelease,
    ) -> Decision<()> {
        if let Some(active) = active.take() {
            let previous = book.releases.last_mut().ok_or(StoreError::Corrupt)?;
            previous.result = StackReleaseResult::Replaced {
                number: next.number,
                at: next.created_at,
                by: next.created_by.clone(),
            };
            let mut waiting = active.progress.waiting;
            self.clear_wait(plan, reader, &mut waiting)?;
            forget_work(plan, reader, self.project, self.stack)?;
        }
        Ok(())
    }

    fn append(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        book: &mut StackReleaseHistory,
        release: StackRelease,
    ) -> Decision<()> {
        book.releases.push(release);
        if book.releases.len() > MAX_STACK_RELEASES {
            let installed: BTreeSet<_> = book
                .releases
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, row)| {
                    row.result == StackReleaseResult::Installed
                        && row.restored_from.is_none()
                        && !row.rolled_back
                })
                .take(2)
                .map(|(index, _)| index)
                .collect();
            let discard = (0..book.releases.len())
                .find(|index| !installed.contains(index))
                .ok_or(StoreError::Corrupt)?;
            for member in book.releases.remove(discard).services {
                history::unpin_release(
                    plan,
                    reader,
                    service(self.project, member.service),
                    member.revision,
                )?;
            }
        }
        Ok(())
    }

    fn keep_extras(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        release: &mut StackRelease,
        current: &BTreeMap<String, Vec<PermanentResource>>,
        remove: bool,
    ) -> Decision<()> {
        let mut restarting = Vec::new();
        for (name, rows) in current {
            if release.services.iter().any(|member| member.name == *name)
                || release.removed_services.contains(name)
            {
                continue;
            }
            let Some(row) = rows.iter().find(|row| {
                row.managed_by == self.manager() && row.state == PermanentState::Desired
            }) else {
                continue;
            };
            if remove {
                release.removed_services.push(name.clone());
            } else {
                let object = service(self.project, row.id);
                let restarting_service = history::stack_stopped(reader, object)?;
                let fallback = if restarting_service {
                    fallback_version(reader, object, row)?
                } else {
                    None
                };
                let version = match fallback {
                    Some(version) => version,
                    None => {
                        let mut version = version_of(reader, row)?;
                        keep_release_run_state(reader, row, &mut version.spec)?;
                        version
                    }
                };
                let revision = history::pin_release(plan, reader, object, version)?;
                release.kept_services.push(name.clone());
                let member = StackReleaseMember {
                    name: name.clone(),
                    service: row.id,
                    revision,
                    images: BTreeMap::new(),
                    adopt: false,
                    overwrite: false,
                    expected_state: Some(service_state(row)?),
                };
                if restarting_service {
                    release.changed_services.push(name.clone());
                    restarting.push(member);
                } else {
                    release.services.push(member);
                }
            }
        }
        // Undo abandoned stops before trying a new change that could fail.
        release.services.splice(..0, restarting);
        if release.services.len() > MAX_RELEASE_SERVICES
            || release.removed_services.len() > MAX_RELEASE_SERVICES
        {
            return Err(ErrorCode::InvalidRequest.into());
        }
        Ok(())
    }

    fn guard_name(
        self,
        current: &BTreeMap<String, Vec<PermanentResource>>,
        name: &str,
        service: Uuid,
        adopt: bool,
    ) -> Decision<()> {
        match current.get(name).map(Vec::as_slice).unwrap_or_default() {
            [] if !adopt => Ok(()),
            [row]
                if row.id == service
                    && row.state == PermanentState::Desired
                    && (row.managed_by == self.manager()
                        || (adopt && row.managed_by.is_direct())) =>
            {
                Ok(())
            }
            _ => Err(ErrorCode::PermanentManagementConflict.into()),
        }
    }

    fn capacity(
        self,
        reader: &impl Reader,
        plan: &Plan,
        current: &BTreeMap<String, Vec<PermanentResource>>,
        release: &mut StackRelease,
        transfers: &[StackVolumeTransfer],
    ) -> Decision<()> {
        let view = resources::Overlay::new(reader, &plan.writes);
        for member in &release.services {
            if release.kept_services.contains(&member.name)
                && !release.changed_services.contains(&member.name)
            {
                continue;
            }
            let source = service(self.project, member.service);
            let version = history::release_version(&view, source, member.revision)?;
            let earlier = current
                .get(&member.name)
                .and_then(|rows| rows.iter().find(|row| row.state == PermanentState::Desired));
            let object = earlier.map_or(source, permanent::resource_object);
            let returning: Vec<_> = transfers
                .iter()
                .filter(|transfer| transfer.receiver == member.name)
                .map(|transfer| service(self.project, transfer.donor.service))
                .collect();
            match placement::release_room(&view, object, earlier, &version.spec, &returning)? {
                ReleaseRoom::Available => {}
                ReleaseRoom::Unavailable | ReleaseRoom::ExecutorCapacity => {
                    release.room_risks.push(member.name.clone());
                }
                ReleaseRoom::Unknown => release.room_unknown.push(member.name.clone()),
            }
        }
        Ok(())
    }

    /// Check the changed services again after the last step. A copy that
    /// restarted since its turn gets the ordinary readiness window.
    fn finish(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        release: &mut StackRelease,
        progress: &mut StackReleaseProgress,
        position: u16,
    ) -> Decision<()> {
        let mut checked = None;
        if let Some(name) = progress.finishing.take() {
            let member = release
                .services
                .iter()
                .find(|member| member.name == name)
                .ok_or(StoreError::Corrupt)?;
            let wait = progress.waiting.as_mut().ok_or(StoreError::Corrupt)?;
            let version = history::release_version(
                reader,
                service(self.project, member.service),
                member.revision,
            )?;
            let (ready, proven) = (wait.ready, wait.proven.clone());
            let result = self.install(
                plan,
                reader,
                member.adopt,
                &version,
                wait,
                release.created_by.as_ref(),
            );
            if wait.ready > ready {
                progress.progress_at = Some(self.at);
            }
            if wait.proven != proven {
                progress.deadline = None;
            }
            let since = *progress.progress_at.get_or_insert(self.at);
            let stalled = limit_reached(self.at, since, Some(wait));
            let deadline = *progress
                .deadline
                .get_or_insert(self.completion_deadline(&version.spec));
            match result {
                Ok(true) => {
                    let left = RENEWALS_SPENT - wait.ready;
                    let renewals = release.changed_services.len() as u16;
                    checked = if left <= renewals {
                        Some((usize::MAX, left))
                    } else {
                        let index = release.services.iter().position(|row| row.name == name);
                        index.map(|index| (index, renewals))
                    };
                    progress.waiting = None;
                    progress.deadline = None;
                    if release.kept_services.contains(&name) {
                        self.record_step(
                            reader,
                            release,
                            &name,
                            StackReleaseStepAction::Installed,
                        )?;
                    }
                }
                Ok(false) if self.at < deadline && !stalled => {
                    progress.finishing = Some(name);
                    return Ok(());
                }
                Ok(false) => {
                    return self.stop_at_finish(
                        reader,
                        release,
                        name,
                        ErrorCode::ReleaseServiceUnready,
                    );
                }
                Err(Failure::Rejected(reason)) => {
                    return self.stop_at_finish(reader, release, name, reason);
                }
                Err(error) => return Err(error),
            }
        }

        let view = resources::Overlay::new(reader, &plan.writes);
        let current = live_services(&view, self.project)?;
        for (index, member) in release.services.iter().enumerate() {
            if !release.changed_services.contains(&member.name) {
                continue;
            }
            let name = member.name.clone();
            let Some([row]) = current.get(&name).map(Vec::as_slice) else {
                return self.stop_at_finish(
                    reader,
                    release,
                    name,
                    ErrorCode::PermanentManagementConflict,
                );
            };
            let version = history::release_version(
                &view,
                service(self.project, member.service),
                member.revision,
            )?;
            let object = permanent::resource_object(row);
            if row.state != PermanentState::Desired
                || row.managed_by != self.manager()
                || row.spec != version.spec
                || version.images.is_some()
                    && version.images != storage::pinned_images(&view, object, row.generation)?
            {
                return self.stop_at_finish(
                    reader,
                    release,
                    name,
                    ErrorCode::PermanentManagementConflict,
                );
            }
            if !ready_for_release(&view, object, row)? {
                let left = checked.and_then(|(last, left)| (index <= last).then_some(left));
                if left != Some(0) {
                    progress.progress_at = Some(self.at);
                }
                progress.finishing = Some(name);
                progress.waiting = Some(StackReleaseWait {
                    service: row.id,
                    generation: row.generation,
                    installed: true,
                    ready: left.map_or(0, |left| RENEWALS_SPENT - left.saturating_sub(1)),
                    ..StackReleaseWait::default()
                });
                progress.deadline = Some(self.completion_deadline(&row.spec));
                release.result = StackReleaseResult::Installing { position };
                return Ok(());
            }
        }
        for member in &release.services {
            if release.kept_services.contains(&member.name)
                && !release.changed_services.contains(&member.name)
            {
                continue;
            }
            if let Some([row]) = current.get(&member.name).map(Vec::as_slice) {
                if row.managed_by == self.manager() {
                    history::clear_stack_restore(plan, reader, permanent::resource_object(row))?;
                }
            }
        }
        release.result = StackReleaseResult::Installed;
        Ok(())
    }

    fn completion_deadline(self, spec: &PermanentSpec) -> Timestamp {
        self.at
            .saturating_add(health_window(spec).min(PROGRESS_WAIT_SECONDS))
    }

    fn stop_at_finish(
        self,
        reader: &impl Reader,
        release: &mut StackRelease,
        service: String,
        reason: ErrorCode,
    ) -> Decision<()> {
        self.record_step(reader, release, &service, StackReleaseStepAction::Stopped)?;
        release.result = StackReleaseResult::Stopped {
            service,
            reason,
            recovery_error: None,
        };
        Ok(())
    }

    fn advance(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        release: &mut StackRelease,
        book: &mut StackReleaseProgress,
        work: &StackReleaseWork,
        position: u16,
    ) -> Decision<()> {
        let resources = &work.resources;
        let before = resources
            .iter()
            .take_while(|step| step.before_services())
            .count();
        let routes = resources.iter().filter(|step| step.route()).count();
        let services_end = before + release.services.len();
        let routes_end = services_end + routes;
        let removals_end = routes_end + release.removed_services.len();
        let total = release.services.len() + release.removed_services.len() + resources.len();
        let index = usize::from(position);
        let resource = if index < before {
            resources.get(index)
        } else if (services_end..routes_end).contains(&index) {
            resources.get(before + index - services_end)
        } else if index >= removals_end {
            resources.get(before + routes + index - removals_end)
        } else {
            None
        };
        if let Some(step) = resource {
            let mut action = step.completed();
            let outcome = if book.removing == Some(step.object) {
                if object_resource(reader, step.object)?.is_some() {
                    let until = book
                        .deadline
                        .get_or_insert(self.at.saturating_add(PROGRESS_WAIT_SECONDS));
                    if self.at < *until {
                        return Ok(());
                    }
                    if step.route() || step.service() {
                        Err(ErrorCode::ReleaseNoProgress.into())
                    } else {
                        book.removing = None;
                        book.deadline = None;
                        action = StackReleaseStepAction::DeletionPending;
                        Ok(())
                    }
                } else {
                    book.removing = None;
                    book.deadline = None;
                    Ok(())
                }
            } else {
                resources::execute(self, reader, step, false).map(|staged| {
                    let wait = step.deletes() && matches!(staged.outcome, Applied::Resource(_));
                    plan.absorb(step.owner(), staged);
                    if wait {
                        book.removing = Some(step.object);
                    }
                })
            };
            match outcome {
                Ok(()) if book.removing.is_some() => {}
                Ok(()) => {
                    self.record_step(reader, release, &step.name, action)?;
                    if let Some(event) = release.steps.last_mut() {
                        event.kind = if step.service() {
                            None
                        } else {
                            Some(if step.route() { "route" } else { "volume" }.to_owned())
                        };
                        event.id = Some(step.object.id);
                    }
                    release.result = next_result(position, total)?;
                }
                Err(Failure::Rejected(ErrorCode::VolumeWriterBusy))
                    if step.deletes()
                        && !step.route()
                        && !step.service()
                        && self.at
                            < *book
                                .deadline
                                .get_or_insert(self.at.saturating_add(PROGRESS_WAIT_SECONDS)) => {}
                Err(Failure::Rejected(reason)) => {
                    release.result = StackReleaseResult::Stopped {
                        service: step.name.clone(),
                        reason,
                        recovery_error: None,
                    };
                }
                Err(error) => return Err(error),
            }
            return Ok(());
        }
        let member = index
            .checked_sub(before)
            .and_then(|index| release.services.get(index))
            .cloned();
        if let Some(member) = &member {
            if release.kept_services.contains(&member.name) {
                if !release.changed_services.contains(&member.name) {
                    release.result = next_result(position, total)?;
                    return Ok(());
                }
                let object = service(self.project, member.service);
                if book.waiting.is_none() && !history::stack_stopped(reader, object)? {
                    return self.stop_at_finish(
                        reader,
                        release,
                        member.name.clone(),
                        ErrorCode::PermanentManagementConflict,
                    );
                }
                if book.waiting.as_ref().is_some_and(|wait| wait.installed) {
                    // This kept service is starting. Let the requested services
                    // go ahead, then prove the keeper's readiness at the end.
                    self.clear_wait(plan, reader, &mut book.waiting)?;
                    book.deadline = None;
                    release.result = next_result(position, total)?;
                    return Ok(());
                }
            }
            if book.restoring_donors {
                return transfers::restore(self, plan, reader, release, book, work, &member.name);
            }
            if book.waiting.is_none() && book.recovering.is_none() {
                if reader.executor_slots()
                    && !transfers::has_parked_donors(work, book, &member.name)
                    && self.wait_before_parking(reader, release, book, work, member)?
                {
                    return Ok(());
                }
                match transfers::park(self, plan, reader, release, book, work, &member.name) {
                    Ok(true) => {}
                    Ok(false) => return Ok(()),
                    Err(Failure::Rejected(reason)) => {
                        book.recovering = Some(reason);
                        book.restoring_donors = true;
                        book.progress_at = None;
                        book.deadline = None;
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if let Some(reason) = book.recovering {
            let member = member.as_ref().ok_or(StoreError::Corrupt)?;
            let wait = book.waiting.as_mut().ok_or(StoreError::Corrupt)?;
            let previous = wait.clone();
            let object = service(self.project, wait.service);
            let fallback = wait.fallback.ok_or(StoreError::Corrupt)?;
            let version = history::release_version(reader, object, fallback)?;
            let result = self.install(
                plan,
                reader,
                member.adopt,
                &version,
                wait,
                release.created_by.as_ref(),
            );
            let result = check_recovery_progress(
                self.at,
                result,
                Some(&previous),
                Some(wait),
                &mut book.progress_at,
                &mut book.room_since,
            );
            let deadline = if book.room_since.is_some() {
                book.deadline = None;
                Timestamp::MAX
            } else {
                self.deadline(
                    reader,
                    Some(wait),
                    &mut book.deadline,
                    wait.ready > previous.ready,
                )?
            };
            let recovery_error = match result {
                Ok(true) => None,
                Ok(false) | Err(Failure::Rejected(ErrorCode::PermanentBusy))
                    if self.at < deadline =>
                {
                    return Ok(());
                }
                Ok(false) => Some(ErrorCode::Unavailable),
                Err(Failure::Rejected(error)) => Some(error),
                Err(error) => return Err(error),
            };
            let name = member.name.clone();
            if recovery_error.is_none() {
                self.record_step(reader, release, &name, StackReleaseStepAction::Restored)?;
            }
            if recovery_error.is_none() && transfers::has_parked_donors(work, book, &name) {
                self.clear_wait(plan, reader, &mut book.waiting)?;
                book.restoring_donors = true;
                book.deadline = None;
                book.progress_at = None;
                return Ok(());
            }
            mark_recovery_wait(release, &name, recovery_error);
            self.record_step(reader, release, &name, StackReleaseStepAction::Stopped)?;
            release.result = StackReleaseResult::Stopped {
                service: name,
                reason,
                recovery_error,
            };
            self.clear_wait(plan, reader, &mut book.waiting)?;
            book.recovering = None;
            book.deadline = None;
            return Ok(());
        }
        let previous_wait = book.waiting.clone();
        let starting = previous_wait.is_none();
        let (name, result, completed) = if let Some(member) = &member {
            let mut member = member.clone();
            member.expected_state = book
                .parked
                .get(&member.service)
                .copied()
                .or(member.expected_state);
            let result = self.advance_member(
                plan,
                reader,
                &member,
                release.restored_from.is_some(),
                &mut book.waiting,
                release.created_by.as_ref(),
            );
            let installed = (release.changed_services.contains(&member.name)
                || book.waiting.is_some())
            .then_some(StackReleaseStepAction::Installed);
            (member.name.clone(), result, installed)
        } else if let Some(name) = index
            .checked_sub(routes_end)
            .and_then(|index| release.removed_services.get(index))
        {
            (
                name.clone(),
                self.remove_member(
                    plan,
                    reader,
                    name,
                    work.removals.get(name).copied(),
                    &book.parked,
                ),
                Some(StackReleaseStepAction::Removed),
            )
        } else {
            release.result = StackReleaseResult::Installed;
            return Ok(());
        };
        if starting {
            if let Some(wait) = &book.waiting {
                self.record_step(reader, release, &name, StackReleaseStepAction::Started)?;
                release.steps.last_mut().ok_or(StoreError::Corrupt)?.id = Some(wait.service);
            }
        }
        let (progressed, stalled) = check_progress(
            self.at,
            previous_wait.as_ref(),
            book.waiting.as_ref(),
            &mut book.progress_at,
        );
        let waiting_for_room = matches!(result, Err(Failure::Rejected(ErrorCode::ReleaseNoRoom)))
            || matches!(result, Ok(false))
                && book
                    .waiting
                    .as_ref()
                    .is_some_and(|wait| wait.room_blocked && !wait.attempted);
        let result = if waiting_for_room {
            book.deadline = None;
            if book.room_since.is_none() {
                book.room_since = Some(self.at);
                if !release.steps.last().is_some_and(|step| {
                    step.service == name && step.action == StackReleaseStepAction::WaitingForRoom
                }) {
                    self.record_step(
                        reader,
                        release,
                        &name,
                        StackReleaseStepAction::WaitingForRoom,
                    )?;
                }
            }
            if !stalled {
                return Ok(());
            }
            Err(ErrorCode::ReleaseNoRoom.into())
        } else {
            book.room_since = None;
            if stalled
                && matches!(
                    result,
                    Ok(false) | Err(Failure::Rejected(ErrorCode::PermanentBusy))
                )
            {
                Err(ErrorCode::ReleaseNoProgress.into())
            } else {
                result
            }
        };
        let deadline = self.deadline(
            reader,
            book.waiting.as_ref(),
            &mut book.deadline,
            progressed,
        )?;
        let reason = match result {
            Ok(true) => {
                if let Some(action) = completed {
                    self.record_step(reader, release, &name, action)?;
                    release.steps.last_mut().ok_or(StoreError::Corrupt)?.id =
                        book.waiting.as_ref().map(|wait| wait.service);
                }
                release.result = next_result(position, total)?;
                self.clear_wait(plan, reader, &mut book.waiting)?;
                book.deadline = None;
                return Ok(());
            }
            Ok(false) | Err(Failure::Rejected(ErrorCode::PermanentBusy))
                if progressed || self.at < deadline =>
            {
                return Ok(());
            }
            Ok(false) => self.unready_reason(reader, book.waiting.as_ref())?,
            Err(Failure::Rejected(ErrorCode::PermanentBusy)) => ErrorCode::ReleaseNoProgress,
            Err(Failure::Rejected(reason)) => reason,
            Err(error) => return Err(error),
        };
        if matches!(
            reason,
            ErrorCode::ReleaseNoProgress | ErrorCode::ReleaseNoRoom
        ) {
            use StackReleasePendingReason::*;
            let why = if let Some(wait) = &book.waiting {
                let object = service(self.project, wait.service);
                if !wait.installed {
                    StoppingCopies
                } else if let Some(executor) =
                    waiting_on_executor(reader, self.project, Some(wait))?
                {
                    executor
                } else if reason == ErrorCode::ReleaseNoRoom {
                    ExtraCapacity
                } else if pulling_images(
                    reader,
                    object,
                    wait.generation,
                    permanent::runs(reader, object)?.values(),
                )? {
                    PullingImages
                } else {
                    StartingCopy
                }
            } else if reason == ErrorCode::ReleaseNoRoom {
                ExtraCapacity
            } else if completed == Some(StackReleaseStepAction::Removed) {
                Removal
            } else {
                StoppingCopies
            };
            if reader.executor_slots() || reason == ErrorCode::ReleaseNoProgress {
                release.pending = Some(StackReleasePending {
                    reason: why,
                    name: Some(name.clone()),
                });
            }
        }
        if let Some(wait) = book.waiting.as_mut().filter(|wait| wait.fallback.is_some()) {
            if reason != ErrorCode::PermanentManagementConflict {
                wait.installed = false;
                wait.ready = 0;
                wait.attempted = false;
                wait.room_blocked = false;
                wait.settling.clear();
                wait.proven.clear();
                wait.downloaded.clear();
                wait.idle_since = None;
                book.recovering = Some(reason);
                book.progress_at = Some(self.at);
                book.deadline = None;
                self.record_step(reader, release, &name, StackReleaseStepAction::Restoring)?;
                return Ok(());
            }
        }
        if let Some(wait) = &book.waiting {
            if wait.created && reason != ErrorCode::PermanentManagementConflict {
                let object = service(self.project, wait.service);
                if let Some(Resource::Permanent(row)) = object_resource(reader, object)? {
                    let staged = permanent::remove_release_service(reader, *row, self.manager())?;
                    plan.absorb(Owner::Container, staged);
                }
            }
        }
        if transfers::has_parked_donors(work, book, &name) {
            self.clear_wait(plan, reader, &mut book.waiting)?;
            book.recovering = Some(reason);
            book.restoring_donors = true;
            book.deadline = None;
            book.progress_at = None;
            return Ok(());
        }
        self.record_step(reader, release, &name, StackReleaseStepAction::Stopped)?;
        release.result = StackReleaseResult::Stopped {
            service: name,
            reason,
            recovery_error: None,
        };
        self.clear_wait(plan, reader, &mut book.waiting)?;
        book.deadline = None;
        Ok(())
    }

    fn deadline(
        self,
        reader: &impl Reader,
        waiting: Option<&StackReleaseWait>,
        stored: &mut Option<Timestamp>,
        progressed: bool,
    ) -> Decision<Timestamp> {
        let duration = match waiting {
            Some(wait) if wait.installed => {
                let object = service(self.project, wait.service);
                let Some(Resource::Permanent(value)) = object_resource(reader, object)? else {
                    return Ok(Timestamp::MAX);
                };
                if value.generation != wait.generation {
                    *stored = None;
                    return Ok(Timestamp::MAX);
                }
                if value.conditions.iter().any(|condition| {
                    condition.reason == placement::IMAGE_RESOLUTION_UNCONFIRMED
                        && condition.message.is_some()
                }) {
                    return Ok(self.at);
                }
                if !wait.attempted && !value.spec.stopped() {
                    // There is no readiness clock before a runtime has attempted
                    // the image. A download and a blocked placement can take longer.
                    *stored = None;
                    return Ok(Timestamp::MAX);
                }
                health_window(&value.spec).min(PROGRESS_WAIT_SECONDS)
            }
            _ => PROGRESS_WAIT_SECONDS,
        };
        if progressed {
            *stored = None;
        }
        Ok(*stored.get_or_insert_with(|| self.at.saturating_add(duration)))
    }

    fn unready_reason(
        self,
        reader: &impl Reader,
        wait: Option<&StackReleaseWait>,
    ) -> Decision<ErrorCode> {
        let Some(wait) = wait else {
            return Ok(ErrorCode::Unavailable);
        };
        let value = permanent::row(reader, service(self.project, wait.service))?;
        if value.conditions.iter().any(|condition| {
            condition.kind == PermanentConditionType::ReferenceUnresolved
                && condition.reason == placement::IMAGE_RESOLUTION_UNCONFIRMED
        }) {
            return Ok(ErrorCode::ImageRegistryUnavailable);
        }
        Ok(ErrorCode::ReleaseServiceUnready)
    }

    fn record_step(
        self,
        _reader: &impl Reader,
        release: &mut StackRelease,
        name: &str,
        action: StackReleaseStepAction,
    ) -> StorageResult<()> {
        release.steps.push(StackReleaseStep {
            service: name.to_owned(),
            at: self.at,
            by: release.created_by.clone(),
            action,
            kind: None,
            id: None,
        });
        Ok(())
    }

    fn clear_wait(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        waiting: &mut Option<StackReleaseWait>,
    ) -> Decision<()> {
        if let Some(wait) = waiting.take() {
            if let Some(revision) = wait.fallback {
                history::unpin_release(
                    plan,
                    reader,
                    service(self.project, wait.service),
                    revision,
                )?;
            }
        }
        Ok(())
    }

    fn advance_member(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        member: &StackReleaseMember,
        restoring: bool,
        waiting: &mut Option<StackReleaseWait>,
        actor: Option<&ServiceChangeActor>,
    ) -> Decision<bool> {
        let source = service(self.project, member.service);
        let version = history::release_version(reader, source, member.revision)?;
        if let Some(wait) = waiting {
            if !self.install(plan, reader, member.adopt, &version, wait, actor)? {
                return Ok(false);
            }
            if version.images.is_none() {
                let object = service(self.project, wait.service);
                if let Some(images) = storage::pinned_images(reader, object, wait.generation)? {
                    history::pin_release_images(plan, reader, source, member.revision, images)?;
                }
            }
            return Ok(true);
        }

        let current = live_services(reader, self.project)?;
        let existing = match current
            .get(&member.name)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            [] if restoring || !member.adopt => None,
            [row]
                if row.managed_by == self.manager()
                    && restoring
                    && row.state == PermanentState::Deleting =>
            {
                return Err(ErrorCode::PermanentBusy.into());
            }
            [row]
                if restoring
                    && (row.managed_by == self.manager()
                        || member.adopt
                            && row.managed_by.is_direct()
                            && row.id == member.service) =>
            {
                Some(row)
            }
            _ if !restoring => {
                self.guard_name(&current, &member.name, member.service, member.adopt)?;
                current.get(&member.name).and_then(|rows| rows.first())
            }
            _ => return Err(ErrorCode::PermanentManagementConflict.into()),
        };
        let actual = existing.map(service_state).transpose()?;
        if actual != member.expected_state && !member.overwrite {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        let id = match existing {
            Some(row) => row.id,
            None if !restoring
                && reader
                    .get(&RecordKey::Subject(Subject::Object(source)))?
                    .is_none() =>
            {
                member.service
            }
            None => self.free_service(reader, &member.name)?,
        };
        let object = service(self.project, id);
        if let Some(row) = existing {
            if row.managed_by == self.manager()
                && row.drift.is_none()
                && row.spec == version.spec
                && (version.images.is_none()
                    || version.images == storage::pinned_images(reader, object, row.generation)?)
                && proved_settings(reader, object, row)?
            {
                if version.images.is_none() {
                    if let Some(images) = storage::pinned_images(reader, object, row.generation)? {
                        history::pin_release_images(plan, reader, source, member.revision, images)?;
                    }
                }
                return Ok(true);
            }
            if permanent::release_requires_stop(&row.spec, &version.spec)
                && placement::release_room(reader, object, Some(row), &version.spec, &[])?
                    .unavailable()
            {
                return Err(ErrorCode::ReleaseNoRoom.into());
            }
        }
        let (staged, installed) =
            self.install_settings(reader, object, member.adopt, &version, actor)?;
        let generation = release_generation(&staged)?;
        plan.absorb(Owner::Container, staged);
        let fallback = match existing {
            Some(row) => {
                let fallback = fallback_version(reader, object, row)?;
                if let Some(version) = &fallback {
                    if !history::stack_written(reader, object)? {
                        history::remember_stack_restore(plan, reader, object, row, version)?;
                    }
                }
                fallback
                    .map(|version| history::pin_release(plan, reader, object, version))
                    .transpose()?
            }
            None => None,
        };
        *waiting = Some(StackReleaseWait {
            service: id,
            generation,
            fallback,
            installed,
            created: existing.is_none(),
            ..StackReleaseWait::default()
        });
        Ok(false)
    }

    fn install(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        adopt: bool,
        version: &KeptServiceVersion,
        wait: &mut StackReleaseWait,
        actor: Option<&ServiceChangeActor>,
    ) -> Decision<bool> {
        let object = service(self.project, wait.service);
        let mut value = permanent::row(reader, object)?;
        if value.generation != wait.generation
            || (value.managed_by != self.manager() && !(adopt && value.managed_by.is_direct()))
        {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        if !wait.installed {
            if permanent::release_requires_stop(&value.spec, &version.spec)
                && placement::release_room(reader, object, Some(&value), &version.spec, &[])?
                    .unavailable()
            {
                return Err(ErrorCode::ReleaseNoRoom.into());
            }
            let (staged, installed) =
                self.install_settings(reader, object, adopt, version, actor)?;
            wait.generation = release_generation(&staged)?;
            wait.installed = installed;
            plan.absorb(Owner::Container, staged);
            return Ok(false);
        }
        if value.spec != version.spec {
            return Err(ErrorCode::PermanentManagementConflict.into());
        }
        if value.spec.stopped() {
            return Ok(value
                .conditions
                .iter()
                .any(|condition| condition.kind == PermanentConditionType::Stopped));
        }
        placement::project_status(
            reader,
            &environment::Quota,
            &environment::Holds,
            object,
            &mut value,
        )?;
        wait.room_blocked = value
            .conditions
            .iter()
            .any(|condition| condition.reason == "waiting_for_room")
            || value.replica_steps.iter().any(|step| {
                matches!(
                    step.remote_placement,
                    RemotePlacementStep::Blocked {
                        reason: PlacementBlockReason::InsufficientBudget
                            | PlacementBlockReason::CapacityHeld
                            | PlacementBlockReason::ExecutorCapacity,
                    }
                )
            });
        let runs = permanent::runs(reader, object)?;
        let active = |replica, permit| wait.proven.get(&replica) != Some(&permit);
        wait.attempted |= value.observed.iter().any(|report| {
            report.generation == wait.generation
                && active(report.replica, report.permit_id)
                && matches!(
                    report.state,
                    ReplicaState::Ready | ReplicaState::NotReady | ReplicaState::Stopped
                )
        }) || runs.values().any(|run| {
            run.work.generation() == wait.generation
                && active(run.work.replica, run.work.permit.id)
                && (run.exit.is_some() || run.sample.is_some())
        }) || container::rollout::rollout(reader, object)?
            .failures
            .values()
            .any(|failure| failure.generation == wait.generation);
        let mut settling = BTreeMap::new();
        let mut stable = 0;
        let mut progressed = false;
        for report in value.observed.iter().filter(|report| {
            report.state == ReplicaState::Ready && report.generation == value.generation
        }) {
            let copy = wait
                .settling
                .get(&report.replica)
                .copied()
                .filter(|copy| {
                    copy.permit == report.permit_id
                        && copy.exits == report.exits
                        && copy.restarts == report.restarts
                })
                .unwrap_or(StackReadyCopy {
                    permit: report.permit_id,
                    exits: report.exits,
                    restarts: report.restarts,
                    since: self.at,
                });
            if self.at.saturating_sub(copy.since) >= STABILITY_SECONDS {
                if report.replica < value.spec.replica_count() {
                    stable += 1;
                }
                // A proven stand-in is real progress even before its home
                // has stopped and the replacement copy returned there.
                // Every copy may prove itself once there and once at home. More
                // proofs come from copies that keep failing. They cannot use up
                // the first proof of another copy, so at most 3 * copies count.
                let copies = value.spec.replica_count();
                let counted = match wait.proven.insert(report.replica, copy.permit) {
                    None if report.replica < copies => 3 * copies,
                    Some(permit) if permit == copy.permit => 0,
                    _ => 2 * copies,
                };
                if wait.ready < counted {
                    wait.ready += 1;
                    progressed = true;
                }
            }
            settling.insert(report.replica, copy);
        }
        wait.settling = settling;
        if progressed {
            wait.attempted = false;
        }
        let complete = stable == value.spec.replica_count()
            && !value
                .conditions
                .iter()
                .any(|condition| condition.kind == PermanentConditionType::Changing);
        if complete {
            let mut version = version_of(reader, &value)?;
            version.change.was_ready = true;
            history::prove_stack_ready(
                plan,
                reader,
                object,
                StackServiceProof {
                    version,
                    copies: wait.settling.clone(),
                },
            )?;
        }
        if complete || progressed || wait.attempted || wait.room_blocked {
            wait.idle_since = None;
        } else {
            let view = OwnerView::reader(reader);
            for run in runs
                .values()
                .filter(|run| run.work.generation() == wait.generation && !run.retiring)
            {
                let progress = container::progress(&view, object, run.work.replica)?
                    .filter(|progress| progress.work == run.work);
                let Some(RemoteProgress {
                    work,
                    result: RemoteResult::Downloading { bytes },
                    ..
                }) = progress
                else {
                    continue;
                };
                let received = wait.downloaded.entry(work.replica).or_default();
                if bytes > *received {
                    *received = bytes;
                    wait.idle_since = None;
                }
            }
            let since = *wait.idle_since.get_or_insert(self.at);
            if limit_reached(self.at, since, Some(wait)) {
                return Err(ErrorCode::ReleaseNoProgress.into());
            }
        }
        Ok(complete)
    }

    fn wait_before_parking(
        self,
        reader: &impl Reader,
        release: &mut StackRelease,
        book: &mut StackReleaseProgress,
        work: &StackReleaseWork,
        member: &StackReleaseMember,
    ) -> Decision<bool> {
        let returning: Vec<_> = work
            .transfers
            .iter()
            .filter(|transfer| transfer.receiver == member.name)
            .map(|transfer| service(self.project, transfer.donor.service))
            .collect();
        if returning.is_empty() {
            return Ok(false);
        }
        let object = service(self.project, member.service);
        let version = history::release_version(reader, object, member.revision)?;
        if placement::transfer_room(reader, object, &version.spec, &returning)?
            != ReleaseRoom::ExecutorCapacity
        {
            if book.room_since.take().is_some() {
                release.pending = None;
            }
            return Ok(false);
        }
        book.room_since.get_or_insert(self.at);
        let (_, stalled) = check_progress(self.at, None, None, &mut book.progress_at);
        if release.pending.is_none() {
            release.pending = Some(StackReleasePending {
                reason: StackReleasePendingReason::ExecutorCapacity,
                name: Some(member.name.clone()),
            });
            self.record_step(
                reader,
                release,
                &member.name,
                StackReleaseStepAction::WaitingForRoom,
            )?;
        }
        if stalled {
            self.stop_at_finish(
                reader,
                release,
                member.name.clone(),
                ErrorCode::ReleaseNoRoom,
            )?;
        }
        Ok(true)
    }

    fn install_settings(
        self,
        reader: &impl Reader,
        object: Object,
        adopt: bool,
        version: &KeptServiceVersion,
        actor: Option<&ServiceChangeActor>,
    ) -> Decision<(Plan, bool)> {
        permanent::install_release(
            reader,
            actor.cloned(),
            permanent::ReleaseInstall {
                object,
                manager: self.manager(),
                adopt,
                version,
            },
            self.at,
        )
    }

    fn free_service(self, reader: &impl Reader, name: &str) -> Decision<Uuid> {
        for attempt in 0..1024 {
            let id = Uuid::new_v5(&self.stack, format!("service/{name}/{attempt}").as_bytes());
            if reader
                .get(&RecordKey::Subject(Subject::Object(service(
                    self.project,
                    id,
                ))))?
                .is_none()
            {
                return Ok(id);
            }
        }
        Err(ErrorCode::PermanentBusy.into())
    }

    fn remove_member(
        self,
        plan: &mut Plan,
        reader: &impl Reader,
        name: &str,
        expected: Option<Fingerprint>,
        parked: &BTreeMap<Uuid, Fingerprint>,
    ) -> Decision<bool> {
        let current = live_services(reader, self.project)?;
        let row = match current.get(name).map(Vec::as_slice) {
            None => return Ok(true),
            Some([row]) if row.managed_by == self.manager() => row,
            _ => return Err(ErrorCode::PermanentManagementConflict.into()),
        };
        if row.state != PermanentState::Deleting {
            if parked.get(&row.id).copied().or(expected) != Some(service_state(row)?) {
                return Err(ErrorCode::PermanentManagementConflict.into());
            }
            let staged = permanent::remove_release_service(reader, row.clone(), self.manager())?;
            plan.absorb(Owner::Container, staged);
        }
        Ok(false)
    }
}

fn waiting_on_executor(
    reader: &impl Reader,
    project: ProjectScope,
    wait: Option<&StackReleaseWait>,
) -> Decision<Option<StackReleasePendingReason>> {
    let Some(wait) = wait.filter(|wait| wait.installed && reader.executor_slots()) else {
        return Ok(None);
    };
    let object = service(project, wait.service);
    let Some(Resource::Permanent(value)) = object_resource(reader, object)? else {
        return Ok(None);
    };
    if value.generation != wait.generation {
        return Ok(None);
    }
    let steps = placement::replica_steps(
        reader,
        &environment::Quota,
        &environment::Holds,
        object,
        &value,
    )?;
    if steps.iter().any(|step| {
        step.remote_placement
            == RemotePlacementStep::Blocked {
                reason: PlacementBlockReason::ExecutorCapacity,
            }
    }) {
        return Ok(Some(StackReleasePendingReason::ExecutorCapacity));
    }
    if wait.room_blocked {
        let mut extra = value.spec.clone();
        let PermanentConfig::Service(spec) = &mut extra.workload else {
            return Err(StoreError::Corrupt.into());
        };
        spec.replicas = 1;
        // The placed homes already have reservations. Forecast a new slot
        // with its own assignment so they cannot count as room for it.
        let extra_object = Object {
            id: Uuid::new_v5(&object.id, b"release-extra-copy"),
            ..object
        };
        if placement::transfer_room(reader, extra_object, &extra, &[])?
            == ReleaseRoom::ExecutorCapacity
        {
            return Ok(Some(StackReleasePendingReason::ExecutorCapacity));
        }
    }
    for step in steps {
        let last = container::progress(&OwnerView::reader(reader), object, step.replica)?;
        if let Some(last) = last.filter(|last| last.work.generation() == wait.generation) {
            match last.result {
                RemoteResult::Refused {
                    reason: RemoteRefusal::ExecutorCapacity,
                } => {
                    return Ok(Some(StackReleasePendingReason::ExecutorCapacity));
                }
                RemoteResult::Refused {
                    reason: RemoteRefusal::ExecutorSlotHeld,
                } => {
                    return Ok(Some(StackReleasePendingReason::ExecutorSlotHeld));
                }
                _ => {}
            }
        }
    }
    Ok(None)
}

fn record_room(release: &mut StackRelease, room: ReleaseRoom, name: &str) {
    match room {
        ReleaseRoom::Available => {}
        ReleaseRoom::Unavailable | ReleaseRoom::ExecutorCapacity => {
            release.room_risks.push(name.to_owned());
        }
        ReleaseRoom::Unknown => release.room_unknown.push(name.to_owned()),
    }
}

fn check_progress(
    at: Timestamp,
    previous: Option<&StackReleaseWait>,
    waiting: Option<&StackReleaseWait>,
    progress_at: &mut Option<Timestamp>,
) -> (bool, bool) {
    let progressed = waiting.is_some_and(|wait| wait.ready > previous.map_or(0, |wait| wait.ready));
    if waiting.is_some_and(|wait| {
        previous.is_none_or(|previous| {
            previous.generation != wait.generation
                || previous.installed != wait.installed
                || !previous.attempted && wait.attempted
                || previous.downloaded != wait.downloaded
        })
    }) || progressed
    {
        *progress_at = Some(at);
    }
    let stalled = limit_reached(at, *progress_at.get_or_insert(at), waiting);
    (progressed, stalled)
}

/// Whether nothing progressed for the whole limit. A ready copy may finish its
/// proof, in one window that no later election can move.
fn limit_reached(at: Timestamp, since: Timestamp, waiting: Option<&StackReleaseWait>) -> bool {
    let proving = waiting.is_some_and(|wait| {
        let recent = |copy: &StackReadyCopy| at.saturating_sub(copy.since) < STABILITY_SECONDS;
        wait.settling.values().any(recent)
    });
    let last_proof = if proving { LAST_PROOF_SECONDS } else { 0 };
    at.saturating_sub(since) >= PROGRESS_WAIT_SECONDS + last_proof
}

fn check_recovery_progress(
    at: Timestamp,
    result: Decision<bool>,
    previous: Option<&StackReleaseWait>,
    waiting: Option<&StackReleaseWait>,
    progress_at: &mut Option<Timestamp>,
    room_since: &mut Option<Timestamp>,
) -> Decision<bool> {
    let (_, stalled) = check_progress(at, previous, waiting, progress_at);
    let no_room = matches!(result, Err(Failure::Rejected(ErrorCode::ReleaseNoRoom)))
        || matches!(result, Ok(false)) && waiting.is_some_and(|wait| wait.room_blocked);
    if no_room {
        room_since.get_or_insert(at);
        return if stalled {
            Err(ErrorCode::ReleaseNoRoom.into())
        } else {
            Ok(false)
        };
    }
    *room_since = None;
    if stalled
        && matches!(
            result,
            Ok(false) | Err(Failure::Rejected(ErrorCode::PermanentBusy))
        )
    {
        return Err(ErrorCode::ReleaseNoProgress.into());
    }
    result
}

fn mark_recovery_wait(release: &mut StackRelease, name: &str, error: Option<ErrorCode>) {
    let reason = match error {
        Some(ErrorCode::ReleaseNoRoom) => StackReleasePendingReason::ExtraCapacity,
        Some(ErrorCode::ReleaseNoProgress) => StackReleasePendingReason::Restoring,
        _ => return,
    };
    release.pending = Some(StackReleasePending {
        reason,
        name: Some(name.to_owned()),
    });
}

pub(super) fn health_window(spec: &PermanentSpec) -> Timestamp {
    let PermanentConfig::Service(service) = &spec.workload else {
        return STABILITY_SECONDS;
    };
    service
        .containers
        .iter()
        .filter_map(|container| container.health_check.as_ref())
        .map(|check| {
            Timestamp::from(check.start_period_seconds)
                + Timestamp::from(check.interval_seconds)
                    * (Timestamp::from(check.failure_threshold)
                        + Timestamp::from(check.success_threshold))
                + Timestamp::from(check.timeout_seconds)
                + STABILITY_SECONDS
                + Timestamp::from(CLOCK_TICK_CAP)
        })
        .max()
        .unwrap_or(STABILITY_SECONDS * 3)
}

fn next_result(position: u16, total: usize) -> StorageResult<StackReleaseResult> {
    let next = position.checked_add(1).ok_or(StoreError::Corrupt)?;
    Ok(if usize::from(next) == total {
        StackReleaseResult::Installed
    } else {
        StackReleaseResult::Installing { position: next }
    })
}

fn release_generation(staged: &Plan) -> StorageResult<Version> {
    match &staged.outcome {
        Applied::Resource(Resource::Permanent(value)) => Ok(value.generation),
        _ => Err(StoreError::Corrupt),
    }
}

fn version_of(
    reader: &impl Reader,
    value: &PermanentResource,
) -> StorageResult<KeptServiceVersion> {
    Ok(KeptServiceVersion {
        generation: value.generation,
        change: ServiceChange::default(),
        spec: value.spec.clone(),
        images: storage::pinned_images(
            reader,
            permanent::resource_object(value),
            value.generation,
        )?,
    })
}

fn keep_release_run_state(
    reader: &impl Reader,
    current: &PermanentResource,
    spec: &mut PermanentSpec,
) -> StorageResult<()> {
    spec.keep_run_state(&current.spec);
    if current.spec.stopped()
        && history::stack_stopped(reader, permanent::resource_object(current))?
    {
        let PermanentConfig::Service(service) = &mut spec.workload else {
            return Err(StoreError::Corrupt);
        };
        service.stopped = false;
    }
    Ok(())
}

fn ready_for_release(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> Decision<bool> {
    if value.spec.stopped() {
        return Ok(!history::stack_stopped(reader, object)?
            && value
                .conditions
                .iter()
                .any(|condition| condition.kind == PermanentConditionType::Stopped));
    }
    let Some(proof) = history::stack_ready(reader, object)? else {
        return Ok(false);
    };
    if proof.version.generation != value.generation {
        return Ok(false);
    }
    let mut value = value.clone();
    placement::project_status(
        reader,
        &environment::Quota,
        &environment::Holds,
        object,
        &mut value,
    )?;
    Ok(!value
        .conditions
        .iter()
        .any(|condition| condition.kind == PermanentConditionType::Changing)
        && (0..value.spec.replica_count()).all(|slot| {
            proof.copies.get(&slot).is_some_and(|copy| {
                value.observed.iter().any(|report| {
                    report.replica == slot
                        && report.generation == value.generation
                        && report.state == ReplicaState::Ready
                        && report.permit_id == copy.permit
                        && report.exits == copy.exits
                        && report.restarts == copy.restarts
                })
            })
        }))
}

/// A proven version may be temporarily unready while another service is
/// being repaired. The release only waits for copies whose settings change.
fn proved_settings(
    reader: &impl Reader,
    object: Object,
    value: &PermanentResource,
) -> StorageResult<bool> {
    if history::stack_stopped(reader, object)? {
        return Ok(false);
    }
    if value.spec.stopped() {
        return Ok(value
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::Stopped));
    }
    let Some(proof) = history::stack_ready(reader, object)? else {
        return Ok(false);
    };
    Ok(proof.version.generation == value.generation
        && (0..value.spec.replica_count()).all(|slot| proof.copies.contains_key(&slot))
        && permanent::same_copies(&proof.version.spec, &value.spec)
        && proof.version.images == storage::pinned_images(reader, object, value.generation)?)
}

fn fallback_version(
    reader: &impl Reader,
    object: Object,
    current: &PermanentResource,
) -> Decision<Option<KeptServiceVersion>> {
    let mut fallback = if !history::stack_written(reader, object)? {
        version_of(reader, current)?
    } else if let Some(version) = history::stack_restore(reader, object)? {
        *version
    } else if proved_settings(reader, object, current)? {
        version_of(reader, current)?
    } else if let Some(proof) = history::stack_ready(reader, object)? {
        proof.version
    } else {
        return Ok(None);
    };
    keep_release_run_state(reader, current, &mut fallback.spec)?;
    Ok(Some(fallback))
}

fn live_services(
    reader: &impl Reader,
    project: ProjectScope,
) -> Decision<BTreeMap<String, Vec<PermanentResource>>> {
    let collection = Collection::PermanentLive {
        project,
        resource_kind: PermanentKind::Service,
    };
    let mut current = BTreeMap::<_, Vec<_>>::new();
    let mut after = None;
    let mut seen = 0;
    loop {
        let page = reader.objects(collection, after, 128)?;
        if page.is_empty() {
            break;
        }
        for (index, record) in page {
            after = Some(index.id);
            seen += 1;
            if seen > MAX_PROJECT_SERVICES_SCANNED {
                return Err(ErrorCode::PermanentQuota.into());
            }
            let Record::Resource(Resource::Permanent(resource)) = record else {
                return Err(StoreError::Corrupt.into());
            };
            current
                .entry(resource.spec.name.clone())
                .or_default()
                .push(*resource);
        }
    }
    Ok(current)
}

fn checked_removals(
    current: &BTreeMap<String, Vec<PermanentResource>>,
    manager: PermanentManager,
    names: &[String],
) -> Decision<Vec<String>> {
    let mut remove = Vec::new();
    for name in names {
        mutation::name(name)?;
        if current
            .get(name)
            .is_some_and(|rows| rows.iter().any(|row| row.managed_by == manager))
        {
            remove.push(name.clone());
        }
    }
    Ok(remove)
}

fn matches_release(
    reader: &impl Reader,
    project: ProjectScope,
    manager: PermanentManager,
    release: &StackRelease,
    current: &BTreeMap<String, Vec<PermanentResource>>,
    keep_run_state: bool,
) -> StorageResult<bool> {
    let members: BTreeMap<_, _> = release
        .services
        .iter()
        .map(|member| (&member.name, member))
        .collect();
    let mut matched = 0;
    for (name, rows) in current {
        for row in rows
            .iter()
            .filter(|row| row.managed_by == manager && row.state == PermanentState::Desired)
        {
            let Some(member) = members.get(name) else {
                return Ok(false);
            };
            if rows.len() != 1 || (!keep_run_state && row.drift.is_some()) {
                return Ok(false);
            }
            if keep_run_state && history::stack_stopped(reader, permanent::resource_object(row))? {
                return Ok(false);
            }
            if keep_run_state && row.drift.is_some() {
                matched += 1;
                continue;
            }
            let mut version = history::release_version(
                reader,
                service(project, member.service),
                member.revision,
            )?;
            if keep_run_state {
                version.spec.keep_run_state(&row.spec);
            }
            if row.spec != version.spec
                || (version.images.is_some()
                    && version.images
                        != storage::pinned_images(
                            reader,
                            service(project, row.id),
                            row.generation,
                        )?)
            {
                return Ok(false);
            }
            matched += 1;
        }
    }
    Ok(matched == members.len())
}
