//! Which AI models the installation wants on which nodes, and what the nodes
//! say about them. Operators declare; each node reports only its own copy.

use super::*;
use keys::ModelKey;

pub(in crate::apply) fn prepare(reader: &impl Reader, command: &CommandV2) -> Decision<Plan> {
    match &command.mutation {
        Mutation::AddModel { id, spec, nodes } => add(reader, *id, spec, nodes),
        Mutation::SetModelNodes { id, nodes } => set_nodes(reader, *id, command.if_match, nodes),
        Mutation::RemoveModel { id } => remove(reader, *id, command.if_match),
        Mutation::ReportModel { node, id, report } => report_copy(reader, *node, *id, *report),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn model_object(id: Uuid) -> Object {
    obj(Collection::Models, id)
}

fn model(reader: &impl Reader, id: Uuid) -> Decision<Model> {
    match required(reader, model_object(id))? {
        Resource::Model(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn add(reader: &impl Reader, id: Uuid, spec: &ModelSpec, nodes: &[Uuid]) -> Decision<Plan> {
    if id.is_nil() || !spec.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let nodes = wanted(nodes)?;
    mutation::free(reader, model_object(id))?;
    for &node in &nodes {
        require_node(reader, node)?;
    }
    let value = Model {
        id,
        version: 1,
        spec: spec.clone(),
        removing: false,
        copies: nodes.into_iter().map(ModelCopy::waiting).collect(),
    };
    Ok(returning(value))
}

fn set_nodes(
    reader: &impl Reader,
    id: Uuid,
    expected: Option<Version>,
    nodes: &[Uuid],
) -> Decision<Plan> {
    let mut value = model(reader, id)?;
    mutation::expect_version(value.version, expected)?;
    let nodes = wanted(nodes)?;
    if value.removing {
        return Err(ErrorCode::ModelRemoving.into());
    }
    for copy in &mut value.copies {
        if nodes.contains(&copy.node_id) {
            if copy.removing {
                // The node may have deleted files already, so ask it again.
                *copy = ModelCopy {
                    in_use: copy.in_use,
                    ..ModelCopy::waiting(copy.node_id)
                };
            }
        } else {
            release(copy)?;
        }
    }
    for node in nodes {
        if value.copies.iter().all(|copy| copy.node_id != node) {
            require_node(reader, node)?;
            value.copies.push(ModelCopy::waiting(node));
        }
    }
    value.copies.sort_by_key(|copy| copy.node_id);
    bump(&mut value)?;
    Ok(returning(value))
}

fn remove(reader: &impl Reader, id: Uuid, expected: Option<Version>) -> Decision<Plan> {
    let mut value = model(reader, id)?;
    mutation::expect_version(value.version, expected)?;
    let mut plan = Plan::new(Applied::Empty);
    if value.removing {
        return Ok(plan);
    }
    for copy in &mut value.copies {
        release(copy)?;
    }
    value.removing = true;
    bump(&mut value)?;
    save(&mut plan, value);
    Ok(plan)
}

/// Refused while the node says the files are in use. A use that starts at the
/// same moment is the node's to protect: it reports `Gone` only once it could
/// delete. Such a copy was released before, so it blocks no later change.
fn release(copy: &mut ModelCopy) -> Decision<()> {
    if copy.in_use && !copy.removing {
        return Err(ErrorCode::ModelInUse.into());
    }
    copy.removing = true;
    Ok(())
}

fn report_copy(
    reader: &impl Reader,
    node: NodeActor,
    id: Uuid,
    report: ModelReport,
) -> Decision<Plan> {
    let mut value = model(reader, id)?;
    let copy = value
        .copies
        .iter()
        .position(|copy| copy.node_id == node.node_id)
        .ok_or(ErrorCode::NotFound)?;
    let before = value.copies[copy];
    match report {
        ModelReport::Gone if before.removing => {
            value.copies.remove(copy);
        }
        // The copy is wanted again since the node was told to delete it.
        ModelReport::Gone => {
            value.copies[copy] = ModelCopy::waiting(node.node_id);
        }
        ModelReport::Held { progress, in_use } => {
            if !value.accepts(progress) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            value.copies[copy] = ModelCopy {
                progress,
                in_use,
                ..before
            };
        }
    }
    let mut plan = Plan::new(Applied::Empty);
    let after = value
        .copies
        .get(copy)
        .filter(|copy| copy.node_id == node.node_id);
    if after == Some(&before) {
        return Ok(plan);
    }
    // Byte counts change often. They must not fail an operator's edit, which
    // names the version it was based on.
    let counts = |copy: &ModelCopy| {
        matches!(copy.progress, ModelProgress::Downloading { .. }) && !copy.removing && !copy.in_use
    };
    if !(counts(&before) && after.is_some_and(counts)) {
        bump(&mut value)?;
    }
    save(&mut plan, value);
    Ok(plan)
}

/// A removed node cannot delete anything, so nothing waits for it.
pub(in crate::apply) fn forget_node(
    plan: &mut Plan,
    reader: &impl Reader,
    node_id: Uuid,
) -> Decision<()> {
    let mut after = None;
    loop {
        let page = reader.objects(Collection::Models, after, 128)?;
        let Some((last, _)) = page.last() else {
            return Ok(());
        };
        after = Some(last.id);
        for (_, record) in page {
            let mut value = match record {
                Record::Tombstone => continue,
                Record::Resource(Resource::Model(value)) => *value,
                _ => return Err(StoreError::Corrupt.into()),
            };
            let held = value.copies.len();
            value.copies.retain(|copy| copy.node_id != node_id);
            if value.copies.len() != held {
                bump(&mut value)?;
                save(plan, value);
            }
        }
    }
}

/// The models with a copy on this node, also one that must go.
pub(in crate::apply) fn on_node(
    reader: &impl Reader,
    node: Uuid,
    mut after: Option<Uuid>,
    limit: usize,
) -> Decision<Page> {
    let mut items = Vec::new();
    loop {
        let rows = reader.objects(Collection::Models, after, 128)?;
        let Some((last, _)) = rows.last() else {
            return Ok(Page {
                items,
                next_after: None,
                watch: None,
            });
        };
        after = Some(last.id);
        for (object, record) in rows {
            let value = match record {
                Record::Tombstone => continue,
                Record::Resource(Resource::Model(value)) => value,
                _ => return Err(StoreError::Corrupt.into()),
            };
            if value.copies.iter().any(|copy| copy.node_id == node) {
                items.push(Resource::Model(value));
                if items.len() == limit {
                    return Ok(Page {
                        items,
                        next_after: Some(object.id),
                        watch: None,
                    });
                }
            }
        }
    }
}

fn wanted(nodes: &[Uuid]) -> Decision<BTreeSet<Uuid>> {
    let wanted: BTreeSet<_> = nodes.iter().copied().collect();
    if wanted.len() != nodes.len() || !(1..=MAX_MODEL_NODES).contains(&wanted.len()) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(wanted)
}

/// Refuses a service that names a model this installation does not have or is
/// about to delete.
pub(in crate::apply) fn require(
    reader: &impl Reader,
    models: impl IntoIterator<Item = Uuid>,
) -> Decision<()> {
    for id in models {
        match view(reader).get(&ModelKey(id))?.flatten() {
            Some(Resource::Model(model)) if model.removing => {
                return Err(ErrorCode::ModelRemoving.into());
            }
            Some(Resource::Model(_)) => {}
            Some(_) => return Err(StoreError::Corrupt.into()),
            None => return Err(ErrorCode::ModelUnresolved.into()),
        }
    }
    Ok(())
}

/// Whether the node has a complete copy of every model and keeps it.
pub(in crate::apply) fn ready_on(
    reader: &impl Reader,
    models: &BTreeSet<Uuid>,
    node_id: Uuid,
) -> StorageResult<bool> {
    for &id in models {
        let ready = match view(reader).get(&ModelKey(id))?.flatten() {
            Some(Resource::Model(model)) => model.copies.iter().any(|copy| {
                copy.node_id == node_id && copy.progress == ModelProgress::Ready && !copy.removing
            }),
            Some(_) => return Err(StoreError::Corrupt),
            None => false,
        };
        if !ready {
            return Ok(false);
        }
    }
    Ok(true)
}

fn require_node(reader: &impl Reader, id: Uuid) -> Decision<()> {
    match required(reader, obj(Collection::Nodes, id))? {
        Resource::Node(node) if node.cluster.state == NodeState::Active => Ok(()),
        Resource::Node(_) => Err(ErrorCode::NodeNotActive.into()),
        _ => Err(StoreError::Corrupt.into()),
    }
}

fn bump(value: &mut Model) -> Decision<()> {
    value.version = value.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    Ok(())
}

fn returning(value: Model) -> Plan {
    let mut plan = Plan::new(Applied::Resource(Resource::Model(Box::new(value.clone()))));
    save(&mut plan, value);
    plan
}

/// The last copy of a removed model takes the model with it.
fn save(plan: &mut Plan, value: Model) {
    let gone = value.removing && value.copies.is_empty();
    stage(
        plan,
        ModelKey(value.id),
        (!gone).then(|| Resource::Model(Box::new(value))),
    );
}
