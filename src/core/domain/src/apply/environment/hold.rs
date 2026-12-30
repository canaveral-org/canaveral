use super::*;

/// A preemption hold on one node. Its ID is the position of its deadline row,
/// unique for the life of the installation, so a later hold on the same node
/// or for the same trigger never shares it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Hold {
    pub(super) trigger: EphemeralPreemption,
    pub(super) expires_at: Timestamp,
    pub(super) deadline_key: Object,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) notice_at: Option<Timestamp>,
    pub(super) victims: Vec<Victim>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) priority_node: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) offers: Vec<EphemeralOffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) stopping: Vec<(Object, u16)>,
}

impl Hold {
    pub(in crate::apply) fn id(&self) -> Uuid {
        self.deadline_key.id
    }

    pub(super) fn expiry_key(&self) -> Object {
        let sequence = self.id().as_u128() as u64;
        let position = (u128::from(self.expires_at) << 64) | u128::from(sequence);
        obj(Collection::EphemeralHoldDeadline, Uuid::from_u128(position))
    }

    pub(super) fn notice_key(&self) -> Option<Object> {
        self.notice_at.map(|at| {
            let sequence = self.id().as_u128() as u64;
            let position = (u128::from(at) << 64) | u128::from(sequence);
            obj(
                Collection::EphemeralNoticeDeadline,
                Uuid::from_u128(position),
            )
        })
    }
}

/// A lease a hold put under notice. A client ID can name a later request once
/// the first is forgotten, so the victim also records the generation and the
/// lease that received the notice.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Victim {
    pub(super) object: Object,
    pub(super) generation: u64,
    pub(super) lease_id: Uuid,
}

/// Every index that points at a hold (the deadline index and the trigger
/// index) stores this pair, so an entry left over from an earlier hold never
/// reaches a later one.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HoldRef {
    pub(super) node: Uuid,
    pub(super) hold: Uuid,
}

impl HoldRef {
    pub(super) fn of(node: Uuid, hold: &Hold) -> Self {
        Self {
            node,
            hold: hold.id(),
        }
    }
}

/// The hold row stored for a node, whether or not its expiry has passed.
/// A command that uses a reservation for placement reads [`active_hold`] or
/// [`resolve_hold`], since a stored hold may already be out of force.
pub(super) fn stored_hold(reader: &impl Reader, node: Uuid) -> StorageResult<Option<Hold>> {
    records::get(reader, &HoldKey::new(node))
}

/// The stored hold a reference names, expired or not.
pub(super) fn resolve_stored_hold(
    reader: &impl Reader,
    reference: HoldRef,
) -> StorageResult<Option<Hold>> {
    Ok(stored_hold(reader, reference.node)?.filter(|hold| hold.id() == reference.hold))
}

/// The hold in force on a node at commit time `at`. A hold is gone once its
/// expiry is reached or its priority host is lost, even while the bounded
/// sweep has yet to remove its row.
pub(super) fn active_hold(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
) -> StorageResult<Option<Hold>> {
    let hold = stored_hold(reader, node)?.filter(|hold| at < hold.expires_at);
    if hold
        .as_ref()
        .is_some_and(|hold| hold.priority_node.is_some())
        && !priority_host_available(reader, node)?
    {
        return Ok(None);
    }
    Ok(hold)
}

fn priority_host_available(reader: &impl Reader, node: Uuid) -> StorageResult<bool> {
    let Some(Resource::Node(value)) = object_resource(reader, obj(Collection::Nodes, node))? else {
        return Ok(false);
    };
    let actor = NodeActor {
        node_id: node,
        incarnation: value.cluster.incarnation,
    };
    Ok(value.cluster.state == NodeState::Active
        && !value.cluster.placement.fenced
        && !crate::cluster_records::protected_host_authority_closed(reader, actor)?)
}

/// The hold a reference names, if that hold is still the one recorded on its
/// node and still in force at commit time `at`.
pub(super) fn resolve_hold(
    reader: &impl Reader,
    reference: HoldRef,
    at: Timestamp,
) -> StorageResult<Option<Hold>> {
    Ok(active_hold(reader, reference.node, at)?.filter(|hold| hold.id() == reference.hold))
}

/// Whether a hold was taken for this trigger. A priority trigger is its
/// project, request ID and generation. A failover trigger is its node actor
/// (node and incarnation), workload ID and whole placement shape, but not the
/// ledger revision: destroying a victim moves the revision, so a retry
/// necessarily carries a newer one than the hold recorded. The shape and
/// workload are compared in full, so a retry can never recover a hold taken
/// for another workload or another shape.
pub(super) fn same_trigger(held: &EphemeralPreemption, trigger: &EphemeralPreemption) -> bool {
    match (held, trigger) {
        (
            EphemeralPreemption::Failover {
                node,
                workload_id,
                request,
                expected_revision: _,
            },
            EphemeralPreemption::Failover {
                node: retry_node,
                workload_id: retry_workload,
                request: retry_request,
                expected_revision: _,
            },
        ) => node == retry_node && workload_id == retry_workload && request == retry_request,
        (
            EphemeralPreemption::HigherPriority {
                project,
                request_id,
                generation,
            },
            EphemeralPreemption::HigherPriority {
                project: retry_project,
                request_id: retry_request,
                generation: retry_generation,
            },
        ) => {
            project == retry_project
                && request_id == retry_request
                && generation == retry_generation
        }
        (EphemeralPreemption::PermanentPriority { .. }, _) => held == trigger,
        _ => false,
    }
}

/// The victim's request while it is still under this hold's notice: the same
/// generation, the same lease, in notice from this hold. Anything else is a
/// later request, a lease that has moved on or a notice from a later hold,
/// and this hold must not touch it.
pub(super) fn noticed(
    reader: &impl Reader,
    hold: Uuid,
    victim: &Victim,
) -> StorageResult<Option<EphemeralRequest>> {
    Ok(match object_resource(reader, victim.object)? {
        Some(Resource::Ephemeral(value))
            if value.generation == victim.generation
                && value.state == EphemeralState::PreemptionNotice
                && value.lease.is_some_and(|lease| {
                    lease.id == victim.lease_id && lease.notice_hold == Some(hold)
                }) =>
        {
            Some(*value)
        }
        _ => None,
    })
}

/// The notices a hold has issued that are still current.
pub(super) fn current_notices(
    reader: &impl Reader,
    hold: &Hold,
) -> StorageResult<Vec<EphemeralNotice>> {
    let mut notices = Vec::new();
    for victim in &hold.victims {
        let Some(value) = noticed(reader, hold.id(), victim)? else {
            continue;
        };
        let lease = value.lease.ok_or(StoreError::Corrupt)?;
        notices.push(EphemeralNotice {
            project: value.project,
            request_id: value.id,
            generation: value.generation,
            lease_id: lease.id,
            node: lease.node,
            hold_id: hold.id(),
            deadline: lease.notice_deadline.ok_or(StoreError::Corrupt)?,
        });
    }
    Ok(notices)
}

pub(super) fn grant(node: Uuid, hold: &Hold, notices: Vec<EphemeralNotice>) -> Applied {
    Applied::EphemeralHold(Some(EphemeralHoldGrant {
        node_id: node,
        hold_id: hold.id(),
        expires_at: hold.expires_at,
        notices,
    }))
}

pub(super) fn withdraw_hold(
    plan: &mut Plan,
    reader: &impl Reader,
    node: Uuid,
    hold: Hold,
) -> Decision<()> {
    for victim in &hold.victims {
        let Some(mut value) = noticed(reader, hold.id(), victim)? else {
            continue;
        };
        let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
        value.state = lease.notice_from.take().ok_or(StoreError::Corrupt)?;
        lease.notice_deadline = None;
        lease.notice_hold = None;
        if lease.priority_interrupted {
            lease.priority_interrupted = false;
        }
        put_request(plan, value)?;
    }
    clear_hold(plan, reader, node, &hold)?;
    Ok(())
}

/// Remove the old reservation and its notices before the same trigger takes
/// another host. A fenced host may still have the row even though its hold
/// is no longer in force.
pub(super) fn withdraw_replaced_hold(
    plan: &mut Plan,
    reader: &impl Reader,
    reference: Option<HoldRef>,
) -> Decision<()> {
    if let Some(reference) = reference {
        if let Some(hold) = resolve_stored_hold(reader, reference)? {
            withdraw_hold(plan, reader, reference.node, hold)?;
        }
    }
    Ok(())
}

pub(in crate::apply) fn withdraw_permanent_holds(
    plan: &mut Plan,
    reader: &impl Reader,
    object: Object,
    replicas: impl IntoIterator<Item = u16>,
) -> Decision<()> {
    for replica in replicas {
        let key = PlacementKey::new(permanent_assignment(object, replica));
        withdraw_replaced_hold(plan, reader, records::get(reader, &key)?)?;
    }
    Ok(())
}

/// Keep the same reservation while a committed interruption is still
/// returning capacity. Its notice and trigger continue to name the same ID.
pub(super) fn extend_releasing_hold(
    plan: &mut Plan,
    reader: &impl Reader,
    node: Uuid,
    mut hold: Hold,
    at: Timestamp,
) -> Decision<bool> {
    if hold.priority_node.is_none() || !priority_host_available(reader, node)? {
        return Ok(false);
    }
    let Some(mut expires_at) = issuer_deadline(at, lifecycle::HOLD_SECONDS) else {
        return Ok(false);
    };
    match hold.trigger {
        EphemeralPreemption::HigherPriority {
            project,
            request_id,
            generation,
        } => {
            let Some(Resource::Ephemeral(request)) =
                object_resource(reader, request_object(project, request_id))?
            else {
                return Ok(false);
            };
            if request.generation != generation || request.state != EphemeralState::Waiting {
                return Ok(false);
            }
            expires_at = expires_at.min(request.spec.queue_deadline);
        }
        EphemeralPreemption::PermanentPriority {
            object,
            replica,
            generation,
            ..
        } => {
            let Some(Resource::Permanent(value)) = object_resource(reader, object)? else {
                return Ok(false);
            };
            let slot = permanent::slot_resource(reader, object, &value, replica)?;
            if slot.generation != generation
                || value.state != PermanentState::Desired
                || slot.spec.stopped()
                || !compose::work_queue::priority_copy(reader, object, &value, replica)?
                || !container::moves::wanted(reader, object, &value, replica)?
            {
                return Ok(false);
            }
        }
        EphemeralPreemption::Failover { .. } => return Ok(false),
    }
    if at >= expires_at {
        return Ok(false);
    }
    let mut releasing = false;
    for victim in &hold.victims {
        if noticed(reader, hold.id(), victim)?.is_some() {
            // A clock advance past the notice and hold still withdraws a
            // notice that never became a committed interruption.
            return Ok(false);
        }
        releasing |= lifecycle::assigned(reader, victim.lease_id)?.is_some_and(|value| {
            value.generation == victim.generation
                && matches!(
                    value.state,
                    EphemeralState::Pausing | EphemeralState::Preempted
                )
                && value.lease.is_some_and(|lease| {
                    lease.priority_interrupted && !lease.fenced && at < lease.deadline
                })
        });
    }
    for &(object, replica) in &hold.stopping {
        releasing |= priority_preemption::stopped(reader, object, replica)?.is_some();
    }
    if !releasing {
        return Ok(false);
    }
    plan.put(
        RecordKey::Subject(Subject::Object(hold.expiry_key())),
        Record::Pruned,
    );
    hold.expires_at = expires_at;
    plan.put(
        RecordKey::Subject(Subject::Object(hold.expiry_key())),
        Record::EphemeralHoldRef(HoldRef::of(node, &hold)),
    );
    records::stage(plan, HoldKey::new(node), hold);
    Ok(true)
}

/// Removes a hold and the index entries that name it. The trigger index is
/// keyed by client ID and may already name a replacement hold for the same
/// request, which stays.
fn clear_hold(plan: &mut Plan, reader: &impl Reader, node: Uuid, hold: &Hold) -> StorageResult<()> {
    plan.put(
        RecordKey::Subject(Subject::Object(hold.expiry_key())),
        Record::Pruned,
    );
    if let Some(key) = hold.notice_key() {
        plan.put(RecordKey::Subject(Subject::Object(key)), Record::Pruned);
    }
    records::stage_prune(plan, HoldKey::new(node));
    if let EphemeralPreemption::HigherPriority {
        project,
        request_id,
        ..
    } = hold.trigger
    {
        let key = TriggerKey::new(request_object(project, request_id));
        if records::get(reader, &key)? == Some(HoldRef::of(node, hold)) {
            records::stage_prune(plan, key);
        }
    }
    if let EphemeralPreemption::PermanentPriority {
        object, replica, ..
    } = hold.trigger
    {
        let key = PlacementKey::new(permanent_assignment(object, replica));
        if records::get(reader, &key)? == Some(HoldRef::of(node, hold)) {
            records::stage_prune(plan, key);
        }
    }
    Ok(())
}

pub(in crate::apply) fn permanent_hold_node(
    reader: &impl Reader,
    workload: Uuid,
    at: Timestamp,
) -> StorageResult<Option<Uuid>> {
    let Some(reference) = records::get(reader, &PlacementKey::new(workload))? else {
        return Ok(None);
    };
    Ok(resolve_hold(reader, reference, at)?.map(|_| reference.node))
}

fn placement_allowed(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
    workload: Uuid,
    request: &PlacementRequest,
) -> StorageResult<bool> {
    Ok(
        active_hold(reader, node, at)?.is_none_or(|hold| match hold.trigger {
            EphemeralPreemption::Failover {
                workload_id,
                request: placement,
                ..
            } => workload_id == workload && placement == *request,
            EphemeralPreemption::PermanentPriority {
                object,
                replica,
                request: placement,
                ..
            } => permanent_assignment(object, replica) == workload && placement == *request,
            EphemeralPreemption::HigherPriority { .. } => false,
        }),
    )
}

fn assignment_hold(
    reader: &impl Reader,
    node: Uuid,
    at: Timestamp,
    command: &Mutation,
) -> Decision<Option<Hold>> {
    let hold = match active_hold(reader, node, at)? {
        Some(hold) => Some(hold),
        None => {
            let reference = match command {
                Mutation::AssignPermanent {
                    object, replica, ..
                } => {
                    let workload = permanent_assignment(*object, *replica);
                    records::get(reader, &PlacementKey::new(workload))?
                }
                Mutation::AdmitEphemeral { expected, .. }
                | Mutation::AdmitOfferedEphemeral { expected, .. } => {
                    let object = request_object(expected.project, expected.request_id);
                    records::get(reader, &TriggerKey::new(object))?
                }
                _ => None,
            };
            match reference {
                Some(reference) => {
                    // This is cleanup for the request being placed. An
                    // expired or fenced reservation no longer chooses its host.
                    resolve_stored_hold(reader, reference)?
                        .filter(|hold| hold.priority_node.is_some())
                }
                None => None,
            }
        }
    };
    let Some(hold) = hold else {
        return Ok(None);
    };
    let allowed = match (&hold.trigger, command) {
        (
            EphemeralPreemption::HigherPriority {
                project,
                request_id,
                generation,
            },
            Mutation::AdmitEphemeral { expected, .. }
            | Mutation::AdmitOfferedEphemeral { expected, .. },
        ) => {
            expected.project == *project
                && expected.request_id == *request_id
                && expected.generation == *generation
        }
        (
            EphemeralPreemption::Failover {
                workload_id,
                request,
                ..
            },
            Mutation::Assign {
                workload_id: assigned,
                request: shape,
                ..
            },
        ) => workload_id == assigned && request == shape,
        (
            EphemeralPreemption::PermanentPriority {
                object,
                replica,
                generation,
                ..
            },
            Mutation::AssignPermanent {
                object: assigned,
                replica: copy,
                generation: version,
                ..
            },
        ) => (object, replica, generation) == (assigned, copy, version),
        _ => false,
    };
    if allowed {
        Ok(Some(hold))
    } else {
        Err(ErrorCode::Unavailable.into())
    }
}

fn consume_hold(plan: &mut Plan, reader: &impl Reader, node: Uuid, hold: Hold) -> Decision<()> {
    let outcome = plan.outcome.clone();
    withdraw_hold(plan, reader, hold.priority_node.unwrap_or(node), hold)?;
    plan.outcome = outcome;
    Ok(())
}

/// Environment's side of the `PlacementHolds` port Cluster defines.
pub(in crate::apply) struct Holds;

impl mutation::PlacementHolds for Holds {
    type Hold = Hold;
    type Fenced = HeldReturn;

    fn allows(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        workload: Uuid,
        request: &PlacementRequest,
    ) -> StorageResult<bool> {
        placement_allowed(reader, node, at, workload, request)
    }

    fn for_assignment(
        &self,
        reader: &impl Reader,
        node: Uuid,
        at: Timestamp,
        command: &Mutation,
    ) -> Decision<Option<Hold>> {
        assignment_hold(reader, node, at, command)
    }

    fn consume(
        &self,
        plan: &mut Plan,
        reader: &impl Reader,
        node: Uuid,
        hold: Hold,
    ) -> Decision<()> {
        consume_hold(plan, reader, node, hold)
    }

    fn fence(
        &self,
        plan: &mut Plan,
        fenced: &mut HeldReturn,
        reader: &impl Reader,
        workload: Uuid,
        node: NodeActor,
    ) -> Decision<()> {
        fence_lease(plan, fenced, reader, workload, node)
    }

    fn finish_fence(&self, plan: &mut Plan, fenced: HeldReturn) {
        fenced.write(plan);
    }

    fn is_lease(&self, reader: &impl Reader, workload: Uuid) -> StorageResult<bool> {
        records::contains(reader, &AssignmentKey::new(workload))
    }
}
