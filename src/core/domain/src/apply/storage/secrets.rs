//! Project secrets: the rules for their names, revisions and sealed values.
//!
//! Apply never sees a value. It checks that a sealed one names the key this
//! installation uses, so a control node with another key cannot store a value
//! that nobody else can open.

use super::keys::DeliveriesKey;
use super::*;
use mutation::Access;
use std::collections::{BTreeMap, BTreeSet};

fn scope(object: Object) -> Decision<ProjectScope> {
    match object.collection {
        Collection::Secrets { project } => Ok(project),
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

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    match &command.mutation {
        Mutation::RegisterSecretsKey { key_id } => register_key(reader, *key_id),
        Mutation::ReplaceSecretsKey => ask_for_another_key(
            reader,
            command
                .operation
                .as_ref()
                .ok_or(ErrorCode::InvalidRequest)?
                .id,
        ),
        Mutation::ChangeSecretsKey { step } => change_key(reader, step),
        Mutation::CreateSecret {
            object,
            name,
            sealed,
        } => create(reader, *object, name, sealed),
        Mutation::ReplaceSecret {
            object,
            revision,
            sealed,
        } => replace(reader, *object, command.if_match, *revision, sealed),
        Mutation::DeleteSecret { object } => delete(reader, *object, command.if_match),
        _ => Err(StoreError::Corrupt.into()),
    }
}

pub(in crate::apply) fn key(reader: &impl Reader) -> StorageResult<Option<SecretsKeyState>> {
    let rotation = match reader.get(&RecordKey::SecretsKeyChange)? {
        None => None,
        Some(Record::SecretsKeyChange(change)) => Some(change),
        _ => return Err(StoreError::Corrupt),
    };
    match reader.get(&RecordKey::SecretsKey)? {
        None if rotation.is_none() => Ok(None),
        Some(Record::SecretsKey(key_id)) => Ok(Some(SecretsKeyState { key_id, rotation })),
        _ => Err(StoreError::Corrupt),
    }
}

fn put_rotation(plan: &mut Plan, rotation: SecretsRotation) {
    plan.put(
        RecordKey::SecretsKeyChange,
        Record::SecretsKeyChange(rotation),
    );
}

fn ask_for_another_key(reader: &impl Reader, request: Uuid) -> Decision<Plan> {
    if request.is_nil() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let state = key(reader)?.ok_or(ErrorCode::NotFound)?;
    let mut plan = Plan::new(Applied::Empty);
    if matches!(state.change(), None | Some(SecretsKeyChange::Complete)) {
        put_rotation(
            &mut plan,
            SecretsRotation {
                request,
                change: SecretsKeyChange::Asked,
                ready: Vec::new(),
                waiting: Vec::new(),
                old_key_lost: false,
                problem: None,
            },
        );
    }
    Ok(plan)
}

pub(in crate::apply) fn rotation_status(
    reader: &impl Reader,
) -> StorageResult<SecretsRotationStatus> {
    let rotation = key(reader)?.and_then(|state| state.rotation);
    let (state, remaining) = match rotation.as_ref().map(|rotation| rotation.change) {
        None => ("idle", None),
        Some(SecretsKeyChange::Asked) => ("requested", None),
        Some(SecretsKeyChange::Distributing { .. }) => ("distributing", None),
        Some(SecretsKeyChange::Sealing { left, .. }) => ("sealing", Some(left)),
        Some(SecretsKeyChange::Retiring { .. }) => ("retiring", Some(0)),
        Some(SecretsKeyChange::Complete) => ("complete", Some(0)),
    };
    let nodes = |ids: &[Uuid]| -> StorageResult<Vec<_>> {
        ids.iter()
            .map(|&id| {
                let name = match object_resource(reader, obj(Collection::Nodes, id))? {
                    Some(Resource::Node(node)) => node.name,
                    _ => id.to_string(),
                };
                Ok(crate::SecretsRotationNode { id, name })
            })
            .collect()
    };
    let (ready_nodes, waiting_nodes, reentry) = match &rotation {
        Some(rotation) => {
            let mut reentry = Vec::new();
            if matches!(rotation.change, SecretsKeyChange::Sealing { .. }) {
                for candidate in
                    old_values(reader, None, usize::MAX, true).map_err(|_| StoreError::Corrupt)?
                {
                    if !rotation.old_key_lost && !value(reader, candidate.object)?.2 {
                        continue;
                    }
                    let project = candidate
                        .object
                        .collection
                        .project()
                        .ok_or(StoreError::Corrupt)?;
                    let Some(Resource::Secret(secret)) = object_resource(reader, candidate.object)?
                    else {
                        return Err(StoreError::Corrupt);
                    };
                    let Some(Resource::Project(project_row)) =
                        object_resource(reader, project_object(project))?
                    else {
                        return Err(StoreError::Corrupt);
                    };
                    reentry.push(crate::SecretReentry {
                        project,
                        project_name: project_row.name,
                        id: secret.id,
                        name: secret.name,
                    });
                }
            }
            (nodes(&rotation.ready)?, nodes(&rotation.waiting)?, reentry)
        }
        None => Default::default(),
    };
    let problem = rotation.as_ref().and_then(|rotation| rotation.problem);
    let reason = match problem.map(|problem| problem.reason) {
        Some(SecretsRotationReason::KeyFileUnwritable) => Some("key_file_unwritable"),
        Some(SecretsRotationReason::KeyUnavailableOnLeader) => Some("key_unavailable_on_leader"),
        None if rotation
            .as_ref()
            .is_some_and(|rotation| rotation.old_key_lost) =>
        {
            Some("previous_key_lost")
        }
        None if !reentry.is_empty() => Some("unreadable_values"),
        None if !waiting_nodes.is_empty() => Some("waiting_for_voters"),
        None => None,
    };
    let reason_node = problem
        .map(|problem| nodes(&[problem.node]))
        .transpose()?
        .and_then(|nodes| nodes.into_iter().next());
    Ok(SecretsRotationStatus {
        state,
        remaining,
        request: rotation.map(|rotation| rotation.request),
        ready_nodes,
        waiting_nodes,
        reentry,
        old_key_retired: state == "complete",
        retirement_scope: "every_voter",
        reason,
        reason_node,
    })
}

/// Every collection of secrets, in the order of the projects.
fn each_project(
    reader: &impl Reader,
    mut visit: impl FnMut(ProjectScope) -> StorageResult<bool>,
) -> StorageResult<()> {
    let all = |collection, visit: &mut dyn FnMut(Uuid) -> StorageResult<bool>| {
        let mut after = None;
        while let Some(id) = reader.next_object_id(collection, after)? {
            if !visit(id)? {
                return Ok(false);
            }
            after = Some(id);
        }
        Ok(true)
    };
    all(Collection::Organisations, &mut |organisation_id| {
        all(
            Collection::Projects { organisation_id },
            &mut |project_id| {
                visit(ProjectScope {
                    organisation_id,
                    project_id,
                })
            },
        )
    })?;
    Ok(())
}

fn total(reader: &impl Reader) -> StorageResult<u64> {
    let mut total = 0_u64;
    each_project(reader, |project| {
        total = total
            .checked_add(count(reader, project)?)
            .ok_or(StoreError::Corrupt)?;
        Ok(true)
    })?;
    Ok(total)
}

pub(in crate::apply) fn backup_keys(
    reader: &impl Reader,
) -> StorageResult<Vec<(SecretsKeyId, u64)>> {
    let Some(state) = key(reader)? else {
        return Ok(Vec::new());
    };
    let total = total(reader)?;
    if let Some(SecretsKeyChange::Sealing { to, left }) = state.change() {
        let current = total.checked_sub(left).ok_or(StoreError::Corrupt)?;
        let mut keys = vec![(to, current)];
        if left > 0 {
            keys.push((state.key_id, left));
        }
        return Ok(keys);
    }
    Ok(vec![(state.key_id, total)])
}

fn value(reader: &impl Reader, object: Object) -> StorageResult<(Version, SealedSecret, bool)> {
    match reader.get(&RecordKey::SecretValue(object))? {
        Some(Record::SecretValue {
            revision,
            sealed,
            unreadable,
        }) => Ok((revision, sealed, unreadable)),
        _ => Err(StoreError::Corrupt),
    }
}

/// Values that the newest key does not seal, for the leader to seal again.
pub(in crate::apply) fn old_values(
    reader: &impl Reader,
    after: Option<Object>,
    limit: usize,
    include_unreadable: bool,
) -> Decision<Vec<OldSecretValue>> {
    let Some(state) = key(reader)? else {
        return Ok(Vec::new());
    };
    let mut passed = after.map(scope).transpose()?;
    let mut last = after.map(|object| object.id);
    let mut values = Vec::new();
    each_project(reader, |project| {
        // Nothing that another project keeps comes before the cursor.
        if passed.is_some_and(|passed| passed != project) {
            return Ok(true);
        }
        passed = None;
        let mut from = last.take();
        while count(reader, project)? > 0 {
            let collection = Collection::Secrets { project };
            let Some(id) = reader.next_object_id(collection, from)? else {
                break;
            };
            from = Some(id);
            let object = secret_object(project, id);
            if object_resource(reader, object)?.is_none() {
                continue;
            }
            let (revision, sealed, unreadable) = value(reader, object)?;
            if (include_unreadable || !unreadable) && sealed.key_id() != state.sealing() {
                values.push(OldSecretValue {
                    object,
                    revision,
                    sealed,
                });
                if values.len() == limit {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })?;
    Ok(values)
}

fn change_key(reader: &impl Reader, step: &SecretsKeyStep) -> Decision<Plan> {
    use SecretsKeyChange as Phase;
    use SecretsKeyStep as Step;

    let state = key(reader)?.ok_or(ErrorCode::NotFound)?;
    let mut plan = Plan::new(Applied::Empty);
    let request = state
        .rotation
        .as_ref()
        .ok_or(ErrorCode::SecretsKeyChanging)?
        .request;
    let status = |change, ready: &Vec<Uuid>, waiting: &Vec<Uuid>, old_key_lost| SecretsRotation {
        request,
        change,
        ready: ready.clone(),
        waiting: waiting.clone(),
        old_key_lost,
        problem: None,
    };
    let next = match (step, state.change()) {
        (Step::Distribute { from, to }, Some(Phase::Asked))
            if *from == state.key_id && to != from =>
        {
            SecretsRotation {
                request,
                change: Phase::Distributing { to: *to },
                ready: Vec::new(),
                waiting: Vec::new(),
                old_key_lost: false,
                problem: None,
            }
        }
        (
            Step::Prepared {
                to,
                ready,
                waiting,
                old_key_lost,
            },
            Some(Phase::Distributing { to: expected }),
        ) if *to == expected => {
            let change = if waiting.is_empty() && !ready.is_empty() {
                Phase::Sealing {
                    to: *to,
                    left: total(reader)?,
                }
            } else {
                Phase::Distributing { to: *to }
            };
            status(change, ready, waiting, *old_key_lost)
        }
        (
            Step::Prepared {
                to,
                ready,
                waiting,
                old_key_lost,
            },
            Some(Phase::Sealing {
                to: expected,
                left: 0,
            }),
        ) if *to == expected && !waiting.is_empty() => status(
            Phase::Sealing { to: *to, left: 0 },
            ready,
            waiting,
            *old_key_lost,
        ),
        (Step::RetryCandidate { to }, Some(Phase::Distributing { to: expected }))
            if *to == expected =>
        {
            status(Phase::Asked, &Vec::new(), &Vec::new(), false)
        }
        (Step::ReportKeyLoss { to, old_key_lost }, Some(Phase::Sealing { to: expected, .. }))
            if *to == expected =>
        {
            let mut rotation = state.rotation.clone().ok_or(StoreError::Corrupt)?;
            rotation.old_key_lost = *old_key_lost;
            rotation.problem = None;
            rotation
        }
        (
            Step::Waiting {
                request: expected,
                problem,
            },
            Some(phase),
        ) if *expected == request && phase != Phase::Complete => {
            let mut rotation = state.rotation.clone().ok_or(StoreError::Corrupt)?;
            rotation.problem = Some(*problem);
            rotation
        }
        (Step::Unreadable { object, revision }, Some(Phase::Sealing { to, .. })) => {
            scope(*object)?;
            if object_resource(reader, *object)?.is_none() {
                return Ok(plan);
            }
            let (stored, sealed, unreadable) = value(reader, *object)?;
            if stored == *revision && sealed.key_id() != to && !unreadable {
                plan.put(
                    RecordKey::SecretValue(*object),
                    Record::SecretValue {
                        revision: stored,
                        sealed,
                        unreadable: true,
                    },
                );
                if let Some(mut rotation) = state.rotation.filter(|rotation| {
                    rotation.problem.is_some_and(|problem| {
                        problem.reason == SecretsRotationReason::KeyUnavailableOnLeader
                    })
                }) {
                    rotation.problem = None;
                    put_rotation(&mut plan, rotation);
                }
            }
            return Ok(plan);
        }
        (
            Step::Reseal {
                object,
                revision,
                sealed,
            },
            Some(Phase::Sealing { to, .. }),
        ) if sealed.key_id() == to => {
            scope(*object)?;
            // A replace or delete can win the race with a reseal. Its command
            // counted the old value and the stale reseal must do nothing.
            if object_resource(reader, *object)?.is_none() {
                return Ok(plan);
            }
            let (stored, previous, _) = value(reader, *object)?;
            if stored != *revision || previous.key_id() == to {
                return Ok(plan);
            }
            if previous.key_id() != state.key_id {
                return Err(StoreError::Corrupt.into());
            }
            count_down(&mut plan, &state, &previous)?;
            plan.put(
                RecordKey::SecretValue(*object),
                Record::SecretValue {
                    revision: stored,
                    sealed: sealed.clone(),
                    unreadable: false,
                },
            );
            return Ok(plan);
        }
        (
            Step::Finish { to },
            Some(Phase::Sealing {
                to: expected,
                left: 0,
            }),
        ) if *to == expected => {
            let mut rotation = state.rotation.clone().ok_or(StoreError::Corrupt)?;
            rotation.change = Phase::Retiring { from: state.key_id };
            rotation.problem = None;
            plan.put(RecordKey::SecretsKey, Record::SecretsKey(*to));
            rotation
        }
        (Step::Retired { to, ready, waiting }, Some(Phase::Retiring { from }))
            if *to == state.key_id =>
        {
            let change = if waiting.is_empty() && !ready.is_empty() {
                Phase::Complete
            } else {
                Phase::Retiring { from }
            };
            status(change, ready, waiting, false)
        }
        _ => return Err(ErrorCode::SecretsKeyChanging.into()),
    };
    if !next.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if state.rotation.as_ref() != Some(&next) {
        put_rotation(&mut plan, next);
    }
    Ok(plan)
}

/// Count down only when an old value stops being needed.
fn count_down(
    plan: &mut Plan,
    state: &SecretsKeyState,
    previous: &SealedSecret,
) -> StorageResult<()> {
    if previous.key_id() == state.sealing() {
        return Ok(());
    }
    let mut rotation = state.rotation.clone().ok_or(StoreError::Corrupt)?;
    let SecretsKeyChange::Sealing { to, left } = &mut rotation.change else {
        return Err(StoreError::Corrupt);
    };
    if previous.key_id() != state.key_id || previous.key_id() == *to {
        return Err(StoreError::Corrupt);
    }
    *left = left.checked_sub(1).ok_or(StoreError::Corrupt)?;
    rotation.problem = None;
    put_rotation(plan, rotation);
    Ok(())
}

fn forget_value(plan: &mut Plan, reader: &impl Reader, object: Object) -> StorageResult<()> {
    let state = key(reader)?.ok_or(StoreError::Corrupt)?;
    count_down(plan, &state, &value(reader, object)?.1)
}

pub(in crate::apply) fn count(reader: &impl Reader, project: ProjectScope) -> StorageResult<u64> {
    match reader.get(&RecordKey::SecretCount(project))? {
        None => Ok(0),
        Some(Record::SecretCount(count)) if count > 0 => Ok(count),
        _ => Err(StoreError::Corrupt),
    }
}

/// The first key an installation uses stays its key. Taking another one here
/// would leave every stored value unreadable without anybody noticing.
fn register_key(reader: &impl Reader, key_id: SecretsKeyId) -> Decision<Plan> {
    let mut plan = Plan::new(Applied::Empty);
    match key(reader)? {
        None => plan.put(RecordKey::SecretsKey, Record::SecretsKey(key_id)),
        Some(current) if current.key_id == key_id => {}
        Some(_) => return Err(ErrorCode::SecretsKeyUnavailable.into()),
    }
    Ok(plan)
}

fn require_key(reader: &impl Reader, sealed: &SealedSecret) -> Decision<()> {
    let state = key(reader)?.ok_or(ErrorCode::SecretsKeyUnavailable)?;
    let key_id = sealed.key_id();
    if key_id == state.sealing() {
        return Ok(());
    }
    let previous = match state.change() {
        Some(SecretsKeyChange::Sealing { .. }) => Some(state.key_id),
        Some(SecretsKeyChange::Retiring { from }) => Some(from),
        _ => None,
    };
    if previous == Some(key_id) {
        return Err(ErrorCode::SecretsKeyChanging.into());
    }
    Err(ErrorCode::SecretsKeyUnavailable.into())
}

fn create(
    reader: &impl Reader,
    object: Object,
    name: &str,
    sealed: &SealedSecret,
) -> Decision<Plan> {
    let project = scope(object)?;
    required(reader, project_object(project))?;
    if object.id.is_nil() || !canaveral_domain_foundation::label(name) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let subject = Subject::Object(object);
    let name_key = RecordKey::SecretName(project, name.to_owned());
    // A deleted secret keeps its ID, so no value is ever sealed twice for the
    // same ID and revision.
    if reader.get(&RecordKey::Subject(subject))?.is_some() || reader.get(&name_key)?.is_some() {
        return Err(ErrorCode::AlreadyExists.into());
    }
    let count = count(reader, project)?;
    if count >= MAX_PROJECT_SECRETS {
        return Err(ErrorCode::SecretQuota.into());
    }
    require_key(reader, sealed)?;
    let mut plan = Plan::returning(
        subject,
        Resource::Secret(Box::new(Secret {
            id: object.id,
            project,
            name: name.to_owned(),
            version: 1,
            left_on: Vec::new(),
        })),
    );
    plan.put(name_key, Record::SecretName(object.id));
    plan.put(
        RecordKey::SecretValue(object),
        Record::SecretValue {
            revision: 1,
            sealed: sealed.clone(),
            unreadable: false,
        },
    );
    plan.put(
        RecordKey::SecretCount(project),
        Record::SecretCount(count + 1),
    );
    Ok(plan)
}

/// The secret at the version the caller read, or the answer that it changed.
fn expected(
    reader: &impl Reader,
    object: Object,
    version: Option<Version>,
) -> Decision<Result<Box<Secret>, Plan>> {
    let Resource::Secret(secret) = required(reader, object)? else {
        return Err(StoreError::Corrupt.into());
    };
    Ok(
        if version.ok_or(ErrorCode::PreconditionRequired)? == secret.version {
            Ok(secret)
        } else {
            Err(Plan::new(Applied::PermanentVersionConflict {
                version: secret.version,
            }))
        },
    )
}

fn replace(
    reader: &impl Reader,
    object: Object,
    version: Option<Version>,
    revision: Version,
    sealed: &SealedSecret,
) -> Decision<Plan> {
    scope(object)?;
    let mut secret = match expected(reader, object, version)? {
        Ok(secret) => secret,
        Err(conflict) => return Ok(conflict),
    };
    secret.version = secret.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    if revision != secret.version {
        return Err(ErrorCode::InvalidRequest.into());
    }
    require_key(reader, sealed)?;
    let mut plan = Plan::returning(Subject::Object(object), Resource::Secret(secret));
    forget_value(&mut plan, reader, object)?;
    plan.put(
        RecordKey::SecretValue(object),
        Record::SecretValue {
            revision,
            sealed: sealed.clone(),
            unreadable: false,
        },
    );
    Ok(plan)
}

fn delete(reader: &impl Reader, object: Object, version: Option<Version>) -> Decision<Plan> {
    let project = scope(object)?;
    let secret = match expected(reader, object, version)? {
        Ok(secret) => secret,
        Err(conflict) => return Ok(conflict),
    };
    if named_by_a_service(reader, project, object.id)? {
        return Err(ErrorCode::SecretInUse.into());
    }
    let remaining = count(reader, project)?
        .checked_sub(1)
        .ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::new(Applied::Empty);
    plan.delete(object, secret.version)?;
    plan.put(RecordKey::SecretName(project, secret.name), Record::Pruned);
    forget_value(&mut plan, reader, object)?;
    plan.put(RecordKey::SecretValue(object), Record::Pruned);
    stage(&mut plan, DeliveriesKey(object), None);
    plan.put(
        RecordKey::SecretCount(project),
        if remaining == 0 {
            Record::Pruned
        } else {
            Record::SecretCount(remaining)
        },
    );
    Ok(plan)
}

fn references(spec: &PermanentSpec) -> BTreeSet<Uuid> {
    match &spec.workload {
        PermanentConfig::Service(service) => service_references(service),
        _ => BTreeSet::new(),
    }
}

fn service_references(service: &ServiceSpec) -> BTreeSet<Uuid> {
    service
        .containers
        .iter()
        .flat_map(|container| &container.secrets)
        .map(|secret| secret.id)
        .collect()
}

/// Whether `identity` may write `next` over `previous`, for the secrets either
/// one names. Changing a service that names a secret is enough to read it, so
/// an edit that leaves the references alone needs the same permission.
///
/// An added reference must name a secret of the service's own project. One in
/// another project and one that does not exist are the same answer.
pub(in crate::apply) fn authorise_references(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    previous: Option<&PermanentSpec>,
    next: &PermanentSpec,
) -> Decision<()> {
    let previous = previous.map(references).unwrap_or_default();
    let next = references(next);
    if previous.is_empty() && next.is_empty() {
        return Ok(());
    }
    check(
        reader,
        identity,
        Action::UseSecret,
        Target::Project(project),
    )?;
    require_references(reader, project, next.difference(&previous).copied())
}

pub(in crate::apply) fn require_release_references(
    reader: &impl Reader,
    identity: Identity,
    project: ProjectScope,
    previous: Option<&PermanentSpec>,
    next: &PermanentSpec,
) -> Decision<()> {
    let next = references(next);
    if !matches!(identity, Identity::Internal)
        && (!next.is_empty() || previous.is_some_and(|spec| !references(spec).is_empty()))
    {
        check(
            reader,
            identity,
            Action::UseSecret,
            Target::Project(project),
        )?;
    }
    require_references(reader, project, next)
}

fn require_references(
    reader: &impl Reader,
    project: ProjectScope,
    ids: impl IntoIterator<Item = Uuid>,
) -> Decision<()> {
    for id in ids {
        match object_resource(reader, secret_object(project, id))? {
            Some(Resource::Secret(_)) => {}
            None => return Err(ErrorCode::SecretUnresolved.into()),
            Some(_) => return Err(StoreError::Corrupt.into()),
        }
    }
    Ok(())
}

fn deliveries(reader: &impl Reader, object: Object) -> StorageResult<SecretDeliveries> {
    Ok(view(reader)
        .get(&DeliveriesKey(object))?
        .flatten()
        .unwrap_or_default())
}

/// The incarnation of each machine that is still in reach, read once for all
/// the secrets of a page.
#[derive(Default)]
pub(in crate::apply) struct Reach(BTreeMap<Uuid, Option<u64>>);

/// Fill in which machines took the current value with them. A new value leaves
/// none, so what remains is what somebody still has to replace.
pub(in crate::apply) fn project_left_on(
    reader: &impl Reader,
    reach: &mut Reach,
    secret: &mut Secret,
) -> StorageResult<()> {
    let object = secret_object(secret.project, secret.id);
    for (node, received) in deliveries(reader, object)? {
        let mut current = received
            .iter()
            .filter(|(_, version)| **version == secret.version)
            .map(|(incarnation, _)| *incarnation)
            .peekable();
        if current.peek().is_none() {
            continue;
        }
        let in_reach = match reach.0.get(&node) {
            Some(known) => *known,
            None => {
                let read = mutation::cluster_view::in_reach(reader, node)?;
                *reach.0.entry(node).or_insert(read)
            }
        };
        if current.any(|incarnation| Some(incarnation) != in_reach) {
            secret.left_on.push(node);
        }
    }
    Ok(())
}

fn current(reader: &impl Reader, project: ProjectScope, id: Uuid) -> Decision<Box<Secret>> {
    match object_resource(reader, secret_object(project, id))? {
        Some(Resource::Secret(secret)) => Ok(secret),
        // A service stored before its references were checked can name anything.
        None => Err(ErrorCode::SecretUnresolved.into()),
        Some(_) => Err(StoreError::Corrupt.into()),
    }
}

/// Record that `node` receives the current value of each secret of a start, all
/// in one commit, so that a start never mixes values from before and after a
/// replacement and no value leaves before it is on record.
pub(in crate::apply) fn record_delivery(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    service: &ServiceSpec,
    node: NodeActor,
) -> Decision<()> {
    for id in service_references(service) {
        let object = secret_object(project, id);
        let version = current(reader, project, id)?.version;
        let mut nodes = deliveries(reader, object)?;
        let received = nodes.entry(node.node_id).or_default();
        if received.insert(node.incarnation, version) != Some(version) {
            // A value that was replaced says nothing about this one.
            received.retain(|_, received| *received == version);
            stage(plan, DeliveriesKey(object), Some(nodes));
        }
    }
    Ok(())
}

/// The sealed values for one container, and the revisions of the whole start.
/// Refused until the current revision of every one of them is on record for
/// this node: a replacement in between asks for a new record first.
pub(in crate::apply) fn recorded_delivery(
    reader: &impl Reader,
    project: ProjectScope,
    service: &ServiceSpec,
    container: u16,
    node: NodeActor,
) -> Decision<ServiceSecrets> {
    let container = service
        .containers
        .get(usize::from(container))
        .ok_or(ErrorCode::InvalidRequest)?;
    let mut delivery = ServiceSecrets {
        project,
        revisions: BTreeMap::new(),
        values: Vec::new(),
    };
    for id in service_references(service) {
        let secret = current(reader, project, id)?;
        let object = secret_object(project, id);
        let nodes = deliveries(reader, object)?;
        let received = nodes.get(&node.node_id);
        if received.and_then(|received| received.get(&node.incarnation)) != Some(&secret.version) {
            return Err(ErrorCode::PermanentReportStale.into());
        }
        delivery.revisions.insert(id, secret.version);
        if container.secrets.iter().all(|named| named.id != id) {
            continue;
        }
        let Some(Record::SecretValue {
            revision, sealed, ..
        }) = reader.get(&RecordKey::SecretValue(object))?
        else {
            return Err(StoreError::Corrupt.into());
        };
        if revision != secret.version {
            return Err(StoreError::Corrupt.into());
        }
        delivery.values.push(SealedServiceSecret {
            id,
            name: secret.name,
            revision,
            sealed,
        });
    }
    Ok(delivery)
}

/// Only services of the secret's own project count, so nobody outside it can
/// hold on to a secret. A service counts until its removal is confirmed.
fn named_by_a_service(reader: &impl Reader, project: ProjectScope, id: Uuid) -> Decision<bool> {
    let services = Collection::PermanentLive {
        project,
        resource_kind: PermanentKind::Service,
    };
    let mut after = None;
    loop {
        let rows = reader.objects(services, after, MAX_PAGE_SIZE.into())?;
        let done = rows.len() < usize::from(MAX_PAGE_SIZE);
        for (object, row) in rows {
            after = Some(object.id);
            match row {
                Record::Resource(Resource::Permanent(service)) => {
                    if references(&service.spec).contains(&id) {
                        return Ok(true);
                    }
                    // Copies that a change did not replace yet need theirs to
                    // start again.
                    let service = Object {
                        collection: Collection::Permanent {
                            project,
                            resource_kind: PermanentKind::Service,
                        },
                        id: object.id,
                    };
                    let rollout = container::rollout::rollout(reader, service)?;
                    if rollout
                        .settings
                        .values()
                        .any(|earlier| references(&earlier.spec).contains(&id))
                    {
                        return Ok(true);
                    }
                }
                Record::Tombstone => {}
                _ => return Err(StoreError::Corrupt.into()),
            }
        }
        if done {
            return Ok(false);
        }
    }
}
