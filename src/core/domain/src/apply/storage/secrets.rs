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

pub(in crate::apply) fn key(reader: &impl Reader) -> StorageResult<Option<SecretsKeyId>> {
    match reader.get(&RecordKey::SecretsKey)? {
        None => Ok(None),
        Some(Record::SecretsKey(key_id)) => Ok(Some(key_id)),
        _ => Err(StoreError::Corrupt),
    }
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
        Some(current) if current == key_id => {}
        Some(_) => return Err(ErrorCode::SecretsKeyUnavailable.into()),
    }
    Ok(plan)
}

fn require_key(reader: &impl Reader, sealed: &SealedSecret) -> Decision<()> {
    if key(reader)? != Some(sealed.key_id()) {
        return Err(ErrorCode::SecretsKeyUnavailable.into());
    }
    Ok(())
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
    plan.put(
        RecordKey::SecretValue(object),
        Record::SecretValue {
            revision,
            sealed: sealed.clone(),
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
    for id in next.difference(&previous) {
        match object_resource(reader, secret_object(project, *id))? {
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
        let Some(Record::SecretValue { revision, sealed }) =
            reader.get(&RecordKey::SecretValue(object))?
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
