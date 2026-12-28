use super::*;
use std::collections::BTreeSet;

/// What moving a restored control node past its predecessor changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Superseded {
    /// Executions the backup had not seen end or be cleaned up, now recorded
    /// as ended.
    pub executions: u64,
    /// Volume copies whose next writer outranks every earlier one.
    pub volumes: u64,
}

/// Put restored state ahead of everything the node it replaces may have
/// issued after the backup, so no number a worker has seen is used again.
///
/// `keys` lists the store's record keys. Every counter a worker compares
/// rises by `margin`, also one that had no record yet. The executions the
/// backup knew are recorded as ended: without a control node their leases
/// lapsed, and the caller waits a lease out before it serves. Their volumes
/// are released under a raised writer epoch, for which a worker lets go of
/// whichever writer it still holds. Each service, and each virtual machine
/// that a host's executor runs, moves to a raised generation, because a host
/// that ran a later one refuses an earlier one. What its restart policy
/// decided moves with it.
///
/// Run it offline in the transaction that rewrites the restored image.
pub fn supersede_predecessor(
    tx: &mut impl Transaction,
    keys: Vec<RecordKey>,
    margin: u64,
) -> StorageResult<Superseded> {
    supersede(tx, keys, margin).map_err(|failure| match failure {
        Failure::Store(error) => error,
        Failure::Rejected(_) => StoreError::Corrupt,
    })
}

fn supersede(tx: &mut impl Transaction, keys: Vec<RecordKey>, margin: u64) -> Decision<Superseded> {
    let mut counters = BTreeSet::from([
        RecordKey::PermanentPermitSequence,
        RecordKey::IngressSequence,
        network::network_sequence_counter(),
    ]);
    let mut nodes = Vec::new();
    let mut projects = Vec::new();
    let mut volumes = Vec::new();
    let mut workloads = Vec::new();
    let mut environments = Vec::new();
    let mut executed = Vec::new();
    for key in keys {
        match key {
            RecordKey::Subject(Subject::Object(object)) => match object.collection {
                Collection::Nodes => nodes.push(object.id),
                Collection::Projects { organisation_id } => projects.push(ProjectScope {
                    organisation_id,
                    project_id: object.id,
                }),
                Collection::Permanent {
                    resource_kind: PermanentKind::Service | PermanentKind::Vm,
                    ..
                } => workloads.push(object),
                Collection::Ephemeral { .. } => environments.push(object),
                _ => {}
            },
            RecordKey::VolumeCopy(key) => volumes.push(key.get()),
            RecordKey::PermanentRuns(object) => executed.push(object),
            RecordKey::IngressProjectionRevision(_) => {
                counters.insert(key);
            }
            key if environment::is_generation_counter(&key) => {
                counters.insert(key);
            }
            _ => {}
        }
    }
    for id in nodes {
        let Some(node) = crate::persistence::node_row(tx, id)? else {
            continue;
        };
        counters.insert(RecordKey::IngressProjectionRevision(NodeActor {
            node_id: id,
            incarnation: node.cluster.incarnation,
        }));
        counters.extend(storage::node_counters(id));
    }
    counters.extend(projects.into_iter().map(environment::generation_counter));
    for key in counters {
        let raised = |value: u64| {
            value
                .checked_add(margin)
                .filter(|value| *value <= MAX_API_INTEGER)
                .ok_or(StoreError::Corrupt)
        };
        let record = match (&key, tx.get(&key)?) {
            (key, None) if environment::is_generation_counter(key) => {
                Record::EphemeralGeneration(margin)
            }
            (_, None) => Record::ExecutionRevision(margin),
            (_, Some(Record::EphemeralGeneration(value))) => {
                Record::EphemeralGeneration(raised(value)?)
            }
            (_, Some(Record::ExecutionRevision(value))) => {
                Record::ExecutionRevision(raised(value)?)
            }
            _ => return Err(StoreError::Corrupt.into()),
        };
        tx.put(key, record)?;
    }

    let mut result = Superseded::default();
    // Before the executions: an ended execution keeps its permit until its
    // volumes are released.
    for object in volumes {
        if let Some(plan) = storage::release_lapsed_writer(tx, object, margin)? {
            replace_vm::write_plan(tx, plan)?;
            result.volumes += 1;
        }
    }
    for object in executed {
        for run in permanent::runs(tx, object)?.into_values() {
            if let Some(plan) = container::placement::end_lapsed(tx, run)? {
                replace_vm::write_plan(tx, plan)?;
                result.executions += 1;
            }
        }
    }
    for object in workloads {
        if let Some(plan) = container::placement::raise_generation(tx, object, margin)? {
            replace_vm::write_plan(tx, plan)?;
        }
    }
    for object in environments {
        if let Some(plan) = environment::raise_version(tx, object, margin)? {
            replace_vm::write_plan(tx, plan)?;
        }
    }
    Ok(result)
}
