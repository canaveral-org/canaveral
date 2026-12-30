use super::*;
use crate::{persistence::mesh_fences, LeaseBinding};
use canaveral_domain_cluster::{explain_node, summarize, PlacementDecision, PlacementNode};

/// A durable receipt for one exact source execution. Its operation binds the
/// installation, source, loss confirmation and mesh revocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatelessReplacement {
    pub operation: Uuid,
    pub source: Uuid,
    pub loss: LeasePosition,
    pub revocation: u64,
    pub work: PermanentWork,
    pub execution_generation: Uuid,
}

impl StatelessReplacement {
    pub fn operation_id(
        installation: Uuid,
        source: Uuid,
        loss: LeasePosition,
        revocation: u64,
    ) -> Uuid {
        let identity = (installation, source, loss, revocation);
        let fingerprint =
            Fingerprint::of(&serde_json::to_vec(&identity).expect("serializable identity"));
        Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length"))
    }
}

pub fn replacement_receipt(
    reader: &dyn Reader,
    source: Uuid,
) -> StorageResult<Option<StatelessReplacement>> {
    match reader.get(&RecordKey::StatelessReplacement(source))? {
        None => Ok(None),
        Some(Record::StatelessReplacement(receipt)) if receipt.source == source => {
            Ok(Some(receipt))
        }
        _ => Err(StoreError::Corrupt),
    }
}

/// Apply only under a store-owned savepoint, after checking loss and network
/// exclusion against the committed prefix. A domain refusal rolls back every
/// staged write and change event.
pub fn replace_stateless_vm(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
    loss: LeasePosition,
    revocation: u64,
    observed_at: Option<Timestamp>,
) -> StorageResult<Result<StatelessReplacement, ErrorCode>> {
    match replace(tx, admission, loss, revocation, observed_at) {
        Ok(receipt) => Ok(Ok(receipt)),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn replace(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
    loss: LeasePosition,
    revocation: u64,
    observed_at: Option<Timestamp>,
) -> Decision<StatelessReplacement> {
    let source = admission.execution;
    let operation = StatelessReplacement::operation_id(
        source.installation_id,
        source.execution_generation,
        loss,
        revocation,
    );
    let generation = Fingerprint::of(operation.as_bytes());
    let generation = Uuid::from_bytes(generation.bytes()[..16].try_into().expect("fixed length"));
    if generation.is_nil()
        || generation == source.execution_generation
        || crate::cluster_records::ledger(&scope::OwnerView::reader(tx), generation)?.is_some()
    {
        return Err(ErrorCode::OperationConflict.into());
    }
    let (value, work) = source_work(tx, admission)?;
    if value.generation != source.generation {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    let PermanentWork {
        object,
        replica,
        permit,
    } = work;
    storage::ensure_detached(tx, permit)?;
    let at = maintenance::clock(tx)?.at;
    let (destination, revision) = destination(tx, source.node, &value, permit, observed_at)?;
    let target = mutation::cluster_view::node_at(tx, destination)?;
    let mut request = value
        .spec
        .placement_for(value.project, &target)
        .ok_or(StoreError::Corrupt)?;
    request.failover = true;
    fence_and_release(tx, work, at)?;
    let slot = PermanentSlot {
        object,
        replica,
        generation: source.generation,
    };
    let assign = CommandV2 {
        actor: Actor::Internal,
        at,
        operation: None,
        if_match: None,
        mutation: Mutation::Assign {
            node: destination,
            expected_revision: revision,
            workload_id: source.workload_id,
            request,
            slot: Some(slot),
        },
    };
    let mut plan = super::cluster::prepare(
        tx,
        &environment::Holds,
        Identity::Internal,
        &assign,
        &assign.mutation,
        CommandRules::CURRENT,
    )?;
    super::cluster::record_permanent_assignment(
        &mut plan,
        tx,
        source.workload_id,
        slot,
        destination,
    )?;
    write_plan(tx, plan)?;
    let plan = permanent::prepare(
        tx,
        &environment::Quota,
        Identity::Internal,
        &CommandV2 {
            mutation: Mutation::PermitPermanentReport {
                object,
                replica,
                generation: source.generation,
                node: destination,
            },
            ..assign
        },
    )?;
    let Applied::PermanentPermit(permit) = plan.outcome else {
        return Err(StoreError::Corrupt.into());
    };
    write_plan(tx, plan)?;
    let receipt = StatelessReplacement {
        operation,
        source: source.execution_generation,
        loss,
        revocation,
        work: PermanentWork {
            object,
            replica,
            permit,
        },
        execution_generation: generation,
    };
    tx.put(
        RecordKey::StatelessReplacement(receipt.source),
        Record::StatelessReplacement(receipt),
    )?;
    tx.put(
        RecordKey::ReplacementGeneration(permit.id),
        Record::LeaseExecution(generation),
    )?;
    Ok(receipt)
}

/// The machine that takes over a VM of the lost one, and its ledger revision.
fn destination(
    reader: &impl Reader,
    lost: NodeActor,
    value: &PermanentResource,
    permit: ReportPermit,
    observed_at: Option<Timestamp>,
) -> Decision<(NodeActor, Version)> {
    let fences = mesh_fences(reader)?;
    let nodes = mutation::placement_nodes(reader)?;
    let eligible = |node: &Node| {
        let actor = canaveral_domain_cluster::NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        node.id != lost.node_id
            && (permit.protection == PermanentProtection::Local || permanent::cluster_vm_host(node))
            && fences.allows(actor, &node.cluster.identity.mesh_public_key)
    };
    let observed_at =
        observed_at.filter(|_| permit.protection == PermanentProtection::FailoverProtected);
    let mut candidates = Vec::new();
    for (node, ledger) in nodes.iter().filter(|(node, _)| eligible(node)) {
        if let Some(observed_at) = observed_at {
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            if node.inventory.platform != HostPlatform::Linux
                || !crate::cluster_records::host_contact::vm_host_recent(
                    &scope::OwnerView::reader(reader),
                    actor,
                    observed_at,
                )?
            {
                continue;
            }
        }
        if let Some(mut request) = value.spec.placement_for(value.project, node) {
            request.failover = true;
            candidates.push(explain_node(&request, PlacementNode { node, ledger }));
        }
    }
    match summarize(candidates.into_iter()) {
        PlacementDecision::Place {
            node,
            expected_revision,
            ..
        } => Ok((node, expected_revision)),
        PlacementDecision::Blocked { reason, .. } => Err(reason.into()),
    }
}

/// Decide which VM of a lost machine moves next, by the generation of its
/// execution: the one on the highest level that a machine has room for now.
/// When none fits, it is the highest one, and apply names the reason. The
/// number is the place of its level in the list, and 0 is the highest.
pub fn next_lost_vm(
    reader: &impl Reader,
    lost: &[LeaseAdmission],
    observed_at: Option<Timestamp>,
) -> StorageResult<Option<(Uuid, usize)>> {
    match first_that_fits(reader, lost, observed_at) {
        Ok(next) => Ok(next),
        // Each VM's own refusal is handled there. Levels always have a rank.
        Err(Failure::Rejected(_)) => Err(StoreError::Corrupt),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn first_that_fits(
    reader: &impl Reader,
    lost: &[LeaseAdmission],
    observed_at: Option<Timestamp>,
) -> Decision<Option<(Uuid, usize)>> {
    let mut ranks = work_queue::Ranks::new(reader)?;
    let mut line = Vec::with_capacity(lost.len());
    let mut stuck = None;
    for admission in lost {
        let source = admission.execution;
        match source_work(reader, *admission) {
            Ok((value, work)) => line.push((ranks.permanent(&value)?, source, value, work)),
            Err(Failure::Rejected(_)) => {
                stuck = stuck.or(Some((source.execution_generation, usize::MAX)));
            }
            Err(error) => return Err(error),
        }
    }
    // A stable sort, so one level keeps the order of the inventory.
    line.sort_by_key(|(rank, ..)| *rank);
    for (rank, source, value, work) in &line {
        let fits = storage::ensure_detached(reader, work.permit)
            .and_then(|()| destination(reader, source.node, value, work.permit, observed_at))
            .and_then(|(node, _)| ensure_not_held(reader, node, source.workload_id, value));
        match fits {
            Ok(()) => return Ok(Some((source.execution_generation, *rank))),
            Err(Failure::Rejected(_)) => {}
            Err(error) => return Err(error),
        }
    }
    let highest = line
        .first()
        .map(|(rank, source, ..)| (source.execution_generation, *rank));
    Ok(highest.or(stuck))
}

/// Refuses a machine that is held for other work, as the assignment does.
/// Only the leader's choice asks this. `destination` also runs at apply, where
/// nodes on another version must still pick the same machine.
fn ensure_not_held(
    reader: &impl Reader,
    node: NodeActor,
    workload: Uuid,
    value: &PermanentResource,
) -> Decision<()> {
    let target = mutation::cluster_view::node_at(reader, node)?;
    let mut request = value
        .spec
        .placement_for(value.project, &target)
        .ok_or(StoreError::Corrupt)?;
    request.failover = true;
    let at = maintenance::clock(reader)?.at;
    if mutation::PlacementHolds::allows(
        &environment::Holds,
        reader,
        node.node_id,
        at,
        workload,
        &request,
    )? {
        Ok(())
    } else {
        Err(ErrorCode::Unavailable.into())
    }
}

/// Decide which loss action to propose. Apply rechecks the same condition.
pub fn lost_vm_needs_release(
    reader: &impl Reader,
    admission: LeaseAdmission,
) -> StorageResult<Option<bool>> {
    let source = admission.execution;
    let Some(reservation) = mutation::replacement_reservation(reader, source.workload_id)? else {
        return Ok(None);
    };
    match permanent::row(reader, reservation.object) {
        Ok(value) => Ok(Some(obsolete(&value, source.generation))),
        Err(Failure::Rejected(_)) => Ok(None),
        Err(Failure::Store(error)) => Err(error),
    }
}

/// Release a superseded or deleting VM under the store's verified loss and
/// mesh exclusion proof, inside the same savepoint as a replacement.
pub fn release_lost_vm(
    tx: &mut impl Transaction,
    admission: LeaseAdmission,
) -> StorageResult<Result<(), ErrorCode>> {
    let mut release = || -> Decision<()> {
        let (value, work) = source_work(tx, admission)?;
        if !obsolete(&value, work.generation()) {
            return Err(ErrorCode::PermanentPlacementStale.into());
        }
        storage::ensure_detached(tx, work.permit)?;
        let at = maintenance::clock(tx)?.at;
        fence_and_release(tx, work, at)
    };
    match release() {
        Ok(()) => Ok(Ok(())),
        Err(Failure::Rejected(reason)) => Ok(Err(reason)),
        Err(Failure::Store(error)) => Err(error),
    }
}

fn obsolete(value: &PermanentResource, generation: Version) -> bool {
    value.state == PermanentState::Deleting || value.generation != generation
}

fn source_work(
    reader: &impl Reader,
    admission: LeaseAdmission,
) -> Decision<(PermanentResource, PermanentWork)> {
    let source = admission.execution;
    let Some(reservation) = mutation::replacement_reservation(reader, source.workload_id)? else {
        return Err(ErrorCode::PermanentPlacementStale.into());
    };
    let value = permanent::row(reader, reservation.object)?;
    let object = reservation.object;
    let replica = reservation.replica;
    let Some(permit) = permanent::report_permit(reader, object, replica)? else {
        return Err(ErrorCode::PermanentPlacementStale.into());
    };
    if admission.binding != LeaseBinding::Vm
        || !matches!(&value.spec.workload, PermanentConfig::Vm(vm)
            if matches!(vm.boot, VmBoot::Linux { .. }) && vm.volumes.is_empty())
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if permit.id != admission.permit_id
        || permit.node != source.node
        || reservation.node != source.node
        || reservation.generation != source.generation
        || permanent_assignment(object, replica) != source.workload_id
    {
        return Err(ErrorCode::PermanentPlacementStale.into());
    }
    if permit.protection == PermanentProtection::FailoverProtected && !value.spec.cluster_vm() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok((
        value,
        PermanentWork {
            object,
            replica,
            permit,
        },
    ))
}

fn fence_and_release(
    tx: &mut impl Transaction,
    work: PermanentWork,
    at: Timestamp,
) -> Decision<()> {
    let workload = permanent_assignment(work.object, work.replica);
    let revision = mutation::lease_revision(tx, work.node(), workload)?;
    let mut release = super::cluster::unassign(tx, work.node(), workload, revision, at)?;
    mutation::fence_vm_permit(&mut release, work.permit);
    write_plan(tx, release)?;
    Ok(())
}

pub(super) fn write_plan(tx: &mut impl Transaction, plan: Plan) -> StorageResult<()> {
    for (key, row) in plan.writes {
        tx.put(key, row)?;
    }
    for (subject, event) in plan.events {
        tx.append_change(subject, event)?;
    }
    Ok(())
}
