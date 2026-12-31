use super::*;
use crate::settings::{PAUSED_MICROVM_DISK_BUDGET, PAUSED_MICROVM_RETENTION, SettingsPlace};
use std::collections::BTreeMap;

pub(super) const HOLD_SECONDS: u64 = 60;
const REFUSALS_PER_MINUTE: u16 = 128;
const DAY: u64 = 86_400;
// These numbers are part of the pre-settings rule and must replay unchanged.
const LEGACY_RETENTION: u64 = 14 * DAY;
const LEGACY_DISK_PERCENT: u64 = 20;

pub(super) fn request(
    reader: &impl Reader,
    project: ProjectScope,
    request_id: Uuid,
) -> Decision<EphemeralRequest> {
    match required(reader, request_object(project, request_id))? {
        Resource::Ephemeral(value) => Ok(*value),
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// The request in the named generation. Another generation under the same
/// client ID is a different request, which this command must leave alone.
pub(super) fn live(
    reader: &impl Reader,
    project: ProjectScope,
    request_id: Uuid,
    generation: u64,
) -> Decision<EphemeralRequest> {
    let value = request(reader, project, request_id)?;
    if value.generation != generation {
        return Err(ErrorCode::EphemeralTransition.into());
    }
    Ok(value)
}

fn next_generation(plan: &mut Plan, reader: &impl Reader, project: ProjectScope) -> Decision<u64> {
    let key = GenerationKey::new(project);
    let last = records::get(reader, &key)?.unwrap_or(0);
    let next = last.checked_add(1).ok_or(StoreError::Corrupt)?;
    records::stage(plan, key, next);
    Ok(next)
}

pub(super) fn put_request(plan: &mut Plan, request: EphemeralRequest) -> Decision<()> {
    let mut request = request;
    request.version = request.version.checked_add(1).ok_or(StoreError::Corrupt)?;
    let object = request_object(request.project, request.id);
    match request.state {
        EphemeralState::Waiting => {}
        // Its node can pause it without the step in between.
        EphemeralState::Pausing | EphemeralState::Paused => {
            plan.lease_generation(LeaseGeneration::Suspended { object });
        }
        state if state.running() || state.paused() => {}
        _ => plan.lease_generation(LeaseGeneration::Ended { object }),
    }
    let subject = Subject::Object(object);
    let resource = Resource::Ephemeral(Box::new(request));
    plan.outcome = Applied::Resource(resource.clone());
    if let Resource::Ephemeral(value) = &resource {
        if value.state == EphemeralState::Waiting {
            plan.put(
                waiting_key(value.sequence),
                Record::Resource(resource.clone()),
            );
            plan.put(
                priority_key(value.project, class(&value.spec), value.sequence),
                Record::Resource(resource.clone()),
            );
        }
    }
    plan.upsert(subject, resource);
    Ok(())
}

/// Raise the version of a request that may still run on its node past what the
/// control node before a restore can have used. The node keeps the last version
/// it saw and refuses an older one, also to end the lease. `None` when no node
/// has the request.
pub(in crate::apply) fn raise_version(
    reader: &impl Reader,
    object: Object,
    margin: u64,
) -> Decision<Option<Plan>> {
    let Some(Record::Resource(Resource::Ephemeral(mut value))) =
        reader.get(&RecordKey::Subject(Subject::Object(object)))?
    else {
        return Ok(None);
    };
    if value.lease.is_none() || value.state == EphemeralState::Destroyed {
        return Ok(None);
    }
    value.version = value
        .version
        .checked_add(margin)
        .filter(|version| *version <= MAX_API_INTEGER)
        .ok_or(StoreError::Corrupt)?;
    let mut plan = Plan::new(Applied::Empty);
    plan.upsert(Subject::Object(object), Resource::Ephemeral(value));
    Ok(Some(plan))
}

pub(in crate::apply) fn internal_command(mutation: &Mutation) -> bool {
    matches!(
        mutation,
        Mutation::AdmitEphemeral { .. }
            | Mutation::AdmitOfferedEphemeral { .. }
            | Mutation::ReadyEphemeral { .. }
            | Mutation::FailEphemeral { .. }
            | Mutation::PausedEphemeral { .. }
            | Mutation::AdmitResumedEphemeral { .. }
            | Mutation::ExpireEphemeral { .. }
            | Mutation::SchedulePriorityPreemption { .. }
            | Mutation::SchedulePermanentPreemption { .. }
            | Mutation::NoticeEphemeralPreemption { .. }
            | Mutation::CancelEphemeralPreemption { .. }
            | Mutation::FinishEphemeralPreemption { .. }
            | Mutation::DestroyEphemeral { .. }
    )
}

/// Checks who may send a lifecycle command, before its receipt is read.
/// Nothing here reads the request, so a retried command whose request has
/// since been forgotten still reaches its receipt.
pub(in crate::apply) fn guard(
    reader: &impl Reader,
    identity: Identity,
    mutation: &Mutation,
) -> Decision<()> {
    match *mutation {
        Mutation::ReadyEphemeral { .. }
        | Mutation::DestroyEphemeral { .. }
        | Mutation::PausedEphemeral { .. }
        | Mutation::FailEphemeral { .. } => {
            let Identity::Node(actor) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            let node = mutation::cluster_view::node_at(reader, actor)?;
            if node.cluster.state != NodeState::Active {
                return Err(ErrorCode::Forbidden.into());
            }
            Ok(())
        }
        _ if internal_command(mutation) => scheduler_control(reader, identity),
        _ => Ok(()),
    }
}

/// Runs after the receipt lookup and before the command is prepared: a host
/// acts only on the lease assigned to it, in the generation it names.
pub(in crate::apply) fn bind(
    reader: &impl Reader,
    identity: Identity,
    mutation: &Mutation,
) -> Decision<()> {
    match *mutation {
        Mutation::ReadyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
            ..
        }
        | Mutation::DestroyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::FailEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::PausedEphemeral {
            project,
            request_id,
            generation,
            lease_id,
            ..
        } => {
            let Identity::Node(actor) = identity else {
                return Err(ErrorCode::Unauthenticated.into());
            };
            let value = request(reader, project, request_id)?;
            if value.generation != generation
                || !value
                    .lease
                    .is_some_and(|lease| lease.node == actor && lease.id == lease_id)
            {
                return Err(ErrorCode::NotFound.into());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Held quota returned by one command. Each scope's usage row is read once
/// and written once by [`Self::write`], however many leases the command ends,
/// so fencing a node is linear in its leases: a command that ends L leases
/// across S scopes reads and writes S usage rows, not 2L.
#[derive(Default)]
pub(in crate::apply) struct HeldReturn(BTreeMap<EphemeralScope, EphemeralUsage>);

impl HeldReturn {
    fn free(
        &mut self,
        plan: &mut Plan,
        reader: &impl Reader,
        value: &EphemeralRequest,
        lease_id: Uuid,
    ) -> Decision<()> {
        for scope in EphemeralScope::for_project(value.project) {
            let current = match self.0.entry(scope) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(usage(reader, scope)?)
                }
            };
            current.held = current
                .held
                .remove(value.held())
                .ok_or(StoreError::Corrupt)?;
        }
        records::stage_prune(plan, AssignmentKey::new(lease_id));
        Ok(())
    }

    pub(in crate::apply) fn write(self, plan: &mut Plan) {
        for (scope, usage) in self.0 {
            records::stage(plan, UsageKey::new(scope), usage);
        }
    }
}

/// The live request that holds `lease_id`. The assignment index names the
/// request by client ID, so the request found there must still carry this
/// lease: a later generation under the same ID never answers for it. The
/// entry is removed when the lease's capacity returns, so a mismatch is
/// corruption.
pub(in crate::apply) fn assigned(
    reader: &impl Reader,
    lease_id: Uuid,
) -> Decision<Option<EphemeralRequest>> {
    let Some(object) = records::get(reader, &AssignmentKey::new(lease_id))? else {
        return Ok(None);
    };
    match object_resource(reader, object)? {
        Some(Resource::Ephemeral(value))
            if value.state != EphemeralState::Destroyed
                && value.lease.is_some_and(|lease| lease.id == lease_id) =>
        {
            Ok(Some(*value))
        }
        _ => Err(StoreError::Corrupt.into()),
    }
}

/// Every request that still holds capacity on `node`, ended ones included
/// until the node confirms that they are gone.
pub(in crate::apply) fn on_node(
    reader: &impl Reader,
    node: NodeActor,
) -> Decision<Vec<EphemeralRequest>> {
    let ledger = mutation::cluster_view::ledger(&OwnerView::reader(reader), node.node_id)?;
    let mut found = Vec::new();
    for (id, reservation) in &ledger.reservations {
        if reservation.bucket != Bucket::Ephemeral {
            continue;
        }
        if let Some(value) = assigned(reader, *id)? {
            if value.lease.is_some_and(|lease| lease.node == node) {
                found.push(value);
            }
        }
    }
    Ok(found)
}

pub(in crate::apply) fn fence_lease(
    plan: &mut Plan,
    returned: &mut HeldReturn,
    reader: &impl Reader,
    workload_id: Uuid,
    node: NodeActor,
) -> Decision<()> {
    let Some(mut value) = assigned(reader, workload_id)? else {
        return Ok(());
    };
    let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
    if lease.node != node {
        return Err(StoreError::Corrupt.into());
    }
    lease.fenced = true;
    lease.ended_as = Some(lease.ended_as.unwrap_or(EphemeralState::Expired));
    value.state = EphemeralState::Destroyed;
    returned.free(plan, reader, &value, workload_id)?;
    let outcome = plan.outcome.clone();
    put_request(plan, value)?;
    plan.outcome = outcome;
    Ok(())
}

pub(in crate::apply) fn prepare(
    reader: &impl Reader,
    identity: Identity,
    command: &CommandV2,
    rules: CommandRules,
) -> Decision<Plan> {
    let at = command.at;
    let order = if rules.level_order() {
        Order::Levels
    } else {
        Order::Numbers
    };
    let mut plan = Plan::new(Applied::Empty);
    match &command.mutation {
        Mutation::SetEphemeralCeiling {
            organisation_id,
            policy,
        } => {
            ceiling(reader, *organisation_id)?;
            if !policy.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let scope = EphemeralScope::Organisation {
                organisation_id: *organisation_id,
            };
            plan.outcome = policy_impact(reader, scope, policy)?;
            records::stage(&mut plan, CeilingKey::new(*organisation_id), policy.clone());
        }
        Mutation::SetEphemeralPolicy {
            scope,
            policy: replacement,
        } => {
            let policy = replacement;
            existing_scope(reader, *scope)?;
            if !policy.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let parent = match *scope {
                EphemeralScope::Organisation { organisation_id } => {
                    ceiling(reader, organisation_id)?
                }
                EphemeralScope::Project { project } => self::policy(
                    reader,
                    EphemeralScope::Organisation {
                        organisation_id: project.organisation_id,
                    },
                )?,
            };
            if policy.narrowed(&parent) != *policy {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            plan.outcome = policy_impact(reader, *scope, policy)?;
            records::stage(&mut plan, PolicyKey::new(*scope), policy.clone());
        }
        Mutation::SubmitEphemeral {
            project,
            request_id,
            spec,
        } => {
            existing_scope(reader, EphemeralScope::Project { project: *project })?;
            let object = request_object(*project, *request_id);
            if let Some(Resource::Ephemeral(value)) = object_resource(reader, object)? {
                if value.spec != *spec {
                    return Err(ErrorCode::EphemeralIntentConflict.into());
                }
                return Ok(Plan::new(Applied::Resource(Resource::Ephemeral(value))));
            }
            spec.validate(*project)?;
            if let Some(level) = spec.level.filter(|level| *level != DEFAULT_LEVEL) {
                let maximum = mutation::levels::project(reader, *project)?.maximum;
                mutation::levels::levels(reader)?.may_choose(level, maximum)?;
            }
            let mut queue = queue(reader)?;
            let scopes = load_scopes(reader, *project, &queue)?;
            let refusal = if scopes.iter().any(|scope| {
                !scope.policy.permits(spec)
                    || exceeds_queue_limit(spec.queue_deadline, at, &scope.policy)
            }) {
                Some(ErrorCode::EphemeralPolicyDenied)
            } else if scopes.iter().any(|scope| {
                !scope
                    .usage
                    .waiting
                    .add(spec.resources)
                    .fits(scope.policy.waiting)
                    || !EphemeralCapacity::default()
                        .add(spec.resources)
                        .fits(scope.policy.held)
            }) {
                Some(ErrorCode::EphemeralQuota)
            } else if at < spec.queue_deadline && !ever_fits(reader, &spec.placement(*project))? {
                Some(ErrorCode::EphemeralUnsatisfiable)
            } else {
                None
            };
            let state = if refusal.is_some() {
                charge_refusal(&mut plan, reader, *project, at)?;
                EphemeralState::Refused
            } else if at >= spec.queue_deadline {
                EphemeralState::DeadlinePassed
            } else {
                EphemeralState::Waiting
            };
            let value = EphemeralRequest {
                project: *project,
                id: *request_id,
                generation: next_generation(&mut plan, reader, *project)?,
                spec: spec.clone(),
                created_at: at,
                version: 0,
                state,
                refusal,
                lease: None,
                sequence: queue.sequence,
                submitted_turn: scopes[1].service.turns,
            };
            queue.sequence = queue.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
            if state == EphemeralState::Waiting {
                plan.lease_generation(LeaseGeneration::Started {
                    object,
                    generation: value.generation,
                });
                index_shape(&mut plan, reader, &value, true)?;
                queue.waiting = queue.waiting.checked_add(1).ok_or(StoreError::Corrupt)?;
                if order == Order::Levels {
                    queue.count(class(&value.spec), value.sequence)?;
                }
                for (key, scope) in EphemeralScope::for_project(*project)
                    .into_iter()
                    .zip(scopes)
                {
                    let mut usage = scope.usage;
                    usage.waiting = usage.waiting.add(spec.resources);
                    records::stage(&mut plan, UsageKey::new(key), usage);
                    if usage.waiting.count == 1 {
                        let mut service = scope.service;
                        service.active = Some(value.sequence);
                        if let Some(rank) = rank_key(key, service) {
                            plan.put(rank, Record::EphemeralRank(key));
                        }
                        records::stage(&mut plan, ServiceKey::new(key), service);
                    }
                }
            }
            records::stage(&mut plan, QueueKey, queue);
            put_request(&mut plan, value)?;
        }
        Mutation::AdmitEphemeral { expected, lease_id }
        | Mutation::AdmitOfferedEphemeral { expected, lease_id } => {
            let holds = if matches!(command.mutation, Mutation::AdmitEphemeral { .. }) {
                choose(reader, at, order)? == Some(*expected)
            } else {
                still_admissible(reader, at, expected)?
            };
            if !holds {
                return Err(ErrorCode::EphemeralAdmissionChanged.into());
            }
            let mut value = live(
                reader,
                expected.project,
                expected.request_id,
                expected.generation,
            )?;
            let queue = queue(reader)?;
            let max_lifetime = load_scopes(reader, expected.project, &queue)?
                .into_iter()
                .map(|scope| scope.policy.max_lifetime_seconds)
                .min()
                .expect("two scopes");
            let lease = EphemeralLease {
                id: *lease_id,
                node: expected.node,
                admitted_at: at,
                deadline: issuer_deadline(at, value.spec.duration_seconds.into())
                    .ok_or(ErrorCode::InvalidRequest)?,
                max_deadline: issuer_deadline(at, max_lifetime.into())
                    .ok_or(ErrorCode::InvalidRequest)?,
                notice_deadline: None,
                notice_from: None,
                notice_hold: None,
                priority_interrupted: false,
                ended_as: None,
                fenced: false,
                startup_millis: None,
                kept_until: None,
                paused_since: None,
                resumed_until: None,
                pause_problem: None,
            };
            plan = mutation::ephemeral_assign(
                reader,
                &Holds,
                identity,
                command,
                expected,
                *lease_id,
                value.spec.placement(value.project),
            )?;
            remove_waiting(&mut plan, reader, &value, queue, true)?;
            value.state = EphemeralState::Admitted;
            value.lease = Some(lease);
            records::stage(
                &mut plan,
                AssignmentKey::new(*lease_id),
                request_object(value.project, value.id),
            );
            put_request(&mut plan, value)?;
        }
        Mutation::CancelEphemeral {
            project,
            request_id,
            generation,
        }
        | Mutation::ExpireEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            let cancel = matches!(command.mutation, Mutation::CancelEphemeral { .. });
            let lapsed = at >= value.spec.queue_deadline;
            if value.state == EphemeralState::Waiting && (cancel || lapsed) {
                remove_waiting(&mut plan, reader, &value, queue(reader)?, false)?;
                withdraw_request_hold(&mut plan, reader, &value, at)?;
                // The deadline wins: a cancellation applied at or after the
                // queue deadline records the deadline, as the sweep would.
                value.state = if lapsed {
                    EphemeralState::DeadlinePassed
                } else {
                    EphemeralState::Cancelled
                };
            } else if !cancel
                && rules.priority_preemption()
                && priority_notice_due(reader, &value, at)?
            {
                finish_request_notice(reader, &mut plan, &value, at)?;
                return Ok(plan);
            } else if !cancel
                && value.state == EphemeralState::Admitted
                && value
                    .lease
                    .is_some_and(|lease| lease.resumed_until.is_some())
                && lease_lapsed(&value, at)?
            {
                // It never started again, so its files are still there.
                value.state = EphemeralState::Pausing;
            } else if !cancel && pauses_now(reader, &value, at, rules)? {
                value.state = EphemeralState::Pausing;
            } else if !cancel && (value.state.running() || value.state.paused()) {
                let extended = extend_pause(reader, &mut value, rules)?;
                if lease_lapsed(&value, at)? {
                    end(&mut value, EphemeralState::Expired)?;
                } else if !extended {
                    return Err(ErrorCode::EphemeralTransition.into());
                }
            } else {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            put_request(&mut plan, value)?;
        }
        Mutation::ReadyEphemeral {
            project,
            request_id,
            generation,
            startup_millis,
            admitted_at,
            ..
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            let lease = value.lease.as_mut().ok_or(ErrorCode::EphemeralTransition)?;
            if at >= lease.deadline || admitted_at.is_some_and(|at| at != lease.admitted_at) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            // A retry without the measurement may already have made this start ready.
            let measuring_ready = value.state == EphemeralState::Ready
                && admitted_at.is_some()
                && startup_millis.is_some()
                && lease.startup_millis.is_none();
            if value.state != EphemeralState::Admitted && !measuring_ready {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            value.state = EphemeralState::Ready;
            lease.resumed_until = None;
            lease.paused_since = None;
            if rules.priority_preemption() {
                lease.priority_interrupted = false;
            }
            lease.startup_millis = *startup_millis;
            put_request(&mut plan, value)?;
        }
        Mutation::RenewEphemeral {
            project,
            request_id,
            generation,
            deadline,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if !matches!(
                value.state,
                EphemeralState::Admitted | EphemeralState::Ready
            ) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
            if at >= lease.deadline || *deadline <= lease.deadline {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let scopes = load_scopes(reader, *project, &queue(reader)?)?;
            if scopes.iter().any(|scope| {
                !scope.held_total.fits(scope.policy.held) || !scope.policy.permits(&value.spec)
            }) {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            let max_lifetime = scopes
                .into_iter()
                .map(|scope| scope.policy.max_lifetime_seconds)
                .min()
                .expect("two scopes");
            if *deadline
                > lease.max_deadline.min(
                    issuer_deadline(lease.admitted_at, max_lifetime.into())
                        .unwrap_or(Timestamp::MAX),
                )
            {
                return Err(ErrorCode::EphemeralPolicyDenied.into());
            }
            lease.deadline = *deadline;
            put_request(&mut plan, value)?;
        }
        Mutation::ReleaseEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if !(value.state.running() || pausing_or_paused(&value)) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let ended = ending(&value, at, EphemeralState::Released)?;
            end(&mut value, ended)?;
            put_request(&mut plan, value)?;
        }
        Mutation::PauseEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            value.state = match value.state {
                EphemeralState::Ready if !lease_lapsed(&value, at)? => {
                    if value.spec.kind != EphemeralKind::LinuxSandbox {
                        return Err(ErrorCode::EphemeralPauseUnsupported.into());
                    }
                    if !pause_fits(reader, &value, rules)? {
                        return Err(ErrorCode::EphemeralPausedDiskFull.into());
                    }
                    EphemeralState::Pausing
                }
                // It stops waiting for room and stays as it is.
                EphemeralState::Resuming => EphemeralState::Paused,
                _ => return Err(ErrorCode::EphemeralTransition.into()),
            };
            put_request(&mut plan, value)?;
        }
        Mutation::PausedEphemeral {
            project,
            request_id,
            generation,
            lease_id,
            files_missing,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            let mut lease = value.lease.ok_or(StoreError::Corrupt)?;
            let expected = match value.state {
                EphemeralState::Pausing => true,
                // One that is ready was paused before a restore, or was resumed
                // and stopped just as control heard that it was ready. Its disk
                // is kept already, so a refusal would only cost the files. At
                // its end the share decides, as it does when control is first.
                EphemeralState::Ready => !value.pause_due(at) || pause_fits(reader, &value, rules)?,
                // A resumed environment that cannot start is paused again.
                EphemeralState::Admitted => lease.resumed_until.is_some(),
                _ => false,
            };
            if !expected {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let resumed = lease.resumed_until.take();
            lease.kept_until = if rules.paused_settings() {
                if resumed.is_none() {
                    lease.paused_since = Some(at);
                }
                Some(match resumed {
                    Some(until) => until,
                    None => issuer_deadline(at, retention(reader, value.project, rules)?)
                        .ok_or(ErrorCode::InvalidRequest)?,
                })
            } else {
                let until =
                    issuer_deadline(at, LEGACY_RETENTION).ok_or(ErrorCode::InvalidRequest)?;
                Some(resumed.unwrap_or(until))
            };
            lease.pause_problem = if *files_missing {
                Some(PauseProblem::FilesMissing)
            } else {
                resumed.map(|_| PauseProblem::StartFailed)
            };
            let before = value.held();
            value.lease = Some(lease);
            value.state = if rules.priority_preemption()
                && lease.priority_interrupted
                && resumed.is_none()
                && !*files_missing
            {
                EphemeralState::Resuming
            } else {
                EphemeralState::Paused
            };
            if resumed.is_some() {
                extend_pause(reader, &mut value, rules)?;
            }
            plan = mutation::ephemeral_shrink(reader, lease.node, *lease_id, value.held(), at)?;
            exchange_held(&mut plan, reader, value.project, before, value.held())?;
            put_request(&mut plan, value)?;
        }
        Mutation::ResumeEphemeral {
            project,
            request_id,
            generation,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            lease_key::check_owner(
                reader,
                identity,
                *project,
                request_object(*project, *request_id),
            )?;
            extend_pause(reader, &mut value, rules)?;
            if value.state != EphemeralState::Paused || lease_lapsed(&value, at)? {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            value.state = EphemeralState::Resuming;
            put_request(&mut plan, value)?;
        }
        Mutation::AdmitResumedEphemeral {
            project,
            request_id,
            generation,
            offers,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            extend_pause(reader, &mut value, rules)?;
            if value.state != EphemeralState::Resuming || lease_lapsed(&value, at)? {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            plan = match resumption(reader, at, &value)? {
                Ok(plan) => plan,
                Err(_) => return Err(ErrorCode::EphemeralAdmissionChanged.into()),
            };
            if rules.priority_preemption() && resume_yields(reader, &value, at, offers)? {
                return Err(ErrorCode::EphemeralAdmissionChanged.into());
            }
            let before = value.held();
            let max_lifetime = load_scopes(reader, *project, &queue(reader)?)?
                .into_iter()
                .map(|scope| scope.policy.max_lifetime_seconds)
                .min()
                .expect("two scopes");
            let duration = value.spec.duration_seconds.into();
            let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
            lease.admitted_at = at;
            lease.startup_millis = None;
            lease.deadline = issuer_deadline(at, duration).ok_or(ErrorCode::InvalidRequest)?;
            lease.max_deadline =
                issuer_deadline(at, max_lifetime.into()).ok_or(ErrorCode::InvalidRequest)?;
            lease.resumed_until = lease.kept_until.take();
            lease.pause_problem = None;
            exchange_held(&mut plan, reader, *project, before, value.held())?;
            value.state = EphemeralState::Admitted;
            put_request(&mut plan, value)?;
        }
        Mutation::CancelEphemeralPreemption {
            node,
            workload_id,
            hold_id,
        } => {
            mutation::cluster_view::node_at(reader, *node)?;
            let reference = HoldRef {
                node: node.node_id,
                hold: *hold_id,
            };
            // A hold that has gone, whether withdrawn, consumed, swept or
            // past its expiry awaiting the sweep, leaves nothing to cancel;
            // the sweep restores an expired hold's notices. A later hold on
            // the node, even for the same workload, has another ID and is
            // left alone.
            if let Some(hold) = resolve_hold(reader, reference, at)? {
                if !matches!(hold.trigger, EphemeralPreemption::Failover { workload_id: pending, .. } if pending == *workload_id)
                {
                    return Err(ErrorCode::NotFound.into());
                }
                withdraw_hold(&mut plan, reader, node.node_id, hold)?;
            }
            plan.outcome = Applied::Empty;
        }
        Mutation::FinishEphemeralPreemption {
            project,
            request_id,
            generation,
            lease_id,
            hold_id,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            // The notice must be the one this hold issued: a lease that was
            // restored and noticed again by a later hold keeps its ID and
            // generation, so only the hold ID tells the notices apart.
            let Some(lease) = value.lease.filter(|lease| {
                value.state == EphemeralState::PreemptionNotice
                    && lease.id == *lease_id
                    && lease.notice_hold == Some(*hold_id)
                    && lease.notice_deadline.is_some_and(|deadline| at >= deadline)
            }) else {
                return Err(ErrorCode::EphemeralTransition.into());
            };
            // The hold must still be in force. Once its expiry passes, the
            // sweep restores the notice even if it has not reached the hold
            // yet, so a delayed finish must not end the lease first.
            let reference = HoldRef {
                node: lease.node.node_id,
                hold: *hold_id,
            };
            if resolve_hold(reader, reference, at)?.is_none() {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            if rules.priority_preemption() && lease.priority_interrupted {
                finish_request_notice(reader, &mut plan, &value, at)?;
                return Ok(plan);
            } else {
                let ended = ending(&value, at, EphemeralState::Preempted)?;
                end(&mut value, ended)?;
            }
            put_request(&mut plan, value)?;
        }
        Mutation::DestroyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        }
        | Mutation::FailEphemeral {
            project,
            request_id,
            generation,
            lease_id,
        } => {
            let mut value = live(reader, *project, *request_id, *generation)?;
            if matches!(command.mutation, Mutation::FailEphemeral { .. })
                && (value.state.running() || pausing_or_paused(&value))
            {
                let ended = ending(&value, at, EphemeralState::Failed)?;
                end(&mut value, ended)?;
            } else if !matches!(
                value.state,
                EphemeralState::Released | EphemeralState::Expired | EphemeralState::Preempted
            ) {
                return Err(ErrorCode::EphemeralTransition.into());
            }
            let lease = value.lease.ok_or(StoreError::Corrupt)?;
            plan = mutation::ephemeral_unassign(reader, lease.node, *lease_id, at)?;
            let mut returned = HeldReturn::default();
            returned.free(&mut plan, reader, &value, *lease_id)?;
            returned.write(&mut plan);
            value.state = EphemeralState::Destroyed;
            put_request(&mut plan, value)?;
        }
        Mutation::NoticeEphemeralPreemption { .. }
        | Mutation::SchedulePriorityPreemption { .. }
        | Mutation::SchedulePermanentPreemption { .. } => {
            let scheduled = match &command.mutation {
                Mutation::SchedulePriorityPreemption { offers } if rules.priority_preemption() => {
                    let schedule = priority_preemption::schedule(reader, at, offers)?;
                    for (request, limited) in schedule.search_limits {
                        priority_preemption::mark_search_limit(&mut plan, request, limited);
                    }
                    schedule.selected
                }
                Mutation::SchedulePermanentPreemption {
                    object,
                    replica,
                    generation,
                    time,
                    observed_at,
                } if rules.priority_preemption() => compose::priority_preemption(
                    reader,
                    identity,
                    *object,
                    *replica,
                    *generation,
                    *time,
                    *observed_at,
                )?,
                Mutation::NoticeEphemeralPreemption { trigger } if !rules.priority_preemption() => {
                    match victims(reader, at, trigger)? {
                        Selection::None => return Ok(Plan::new(Applied::EphemeralHold(None))),
                        // A retry under a new operation ID finds the hold it first took.
                        Selection::Held(node, hold) => {
                            let notices = current_notices(reader, &hold)?;
                            return Ok(Plan::new(grant(node, &hold, notices)));
                        }
                        Selection::Take(node, selected) => Some(priority_preemption::Scheduled {
                            trigger: trigger.clone(),
                            node,
                            victims: selected,
                            stops: Vec::new(),
                        }),
                    }
                }
                _ => return Err(ErrorCode::Unavailable.into()),
            };
            let Some(priority_preemption::Scheduled {
                trigger,
                node,
                victims: selected,
                stops,
            }) = scheduled
            else {
                plan.outcome = Applied::EphemeralHold(None);
                return Ok(plan);
            };
            let priority = !matches!(command.mutation, Mutation::NoticeEphemeralPreemption { .. });
            let trigger = &trigger;
            let notice_at =
                issuer_deadline(at, PREEMPTION_NOTICE_SECONDS).unwrap_or(Timestamp::MAX);
            let mut leases = Vec::new();
            let taken = {
                let mut expires_at =
                    issuer_deadline(at, HOLD_SECONDS).ok_or(ErrorCode::InvalidRequest)?;
                if let EphemeralPreemption::HigherPriority {
                    project,
                    request_id,
                    generation,
                } = trigger
                {
                    expires_at = expires_at.min(
                        live(reader, *project, *request_id, *generation)?
                            .spec
                            .queue_deadline,
                    );
                }
                let mut queue = queue(reader)?;
                let position = (u128::from(expires_at) << 64) | u128::from(queue.sequence);
                queue.sequence = queue.sequence.checked_add(1).ok_or(StoreError::Corrupt)?;
                records::stage(&mut plan, QueueKey, queue);
                let hold = Hold {
                    trigger: trigger.clone(),
                    expires_at,
                    deadline_key: obj(Collection::EphemeralHoldDeadline, Uuid::from_u128(position)),
                    notice_at: (priority && !selected.is_empty()).then_some(notice_at),
                    priority_node: priority.then_some(node),
                    offers: match &command.mutation {
                        Mutation::SchedulePriorityPreemption { offers } => offers.clone(),
                        _ => Vec::new(),
                    },
                    stopping: stops
                        .iter()
                        .map(|slot| (slot.object, slot.replica))
                        .collect(),
                    victims: selected
                        .iter()
                        .map(|value| {
                            Ok(Victim {
                                object: request_object(value.project, value.id),
                                generation: value.generation,
                                lease_id: value.lease.ok_or(StoreError::Corrupt)?.id,
                            })
                        })
                        .collect::<StorageResult<_>>()?,
                };
                let reference = HoldRef::of(node, &hold);
                if let EphemeralPreemption::HigherPriority {
                    project,
                    request_id,
                    ..
                } = trigger
                {
                    let key = TriggerKey::new(request_object(*project, *request_id));
                    if priority {
                        withdraw_replaced_hold(&mut plan, reader, records::get(reader, &key)?)?;
                    }
                    records::stage(&mut plan, key, reference);
                }
                if let EphemeralPreemption::PermanentPriority {
                    object, replica, ..
                } = trigger
                {
                    let key = PlacementKey::new(permanent_assignment(*object, *replica));
                    withdraw_replaced_hold(&mut plan, reader, records::get(reader, &key)?)?;
                    records::stage(&mut plan, key, reference);
                }
                plan.put(
                    RecordKey::Subject(Subject::Object(hold.expiry_key())),
                    Record::EphemeralHoldRef(reference),
                );
                if let Some(key) = hold.notice_key() {
                    plan.put(
                        RecordKey::Subject(Subject::Object(key)),
                        Record::EphemeralHoldRef(reference),
                    );
                }
                records::stage(&mut plan, HoldKey::new(node), hold.clone());
                hold
            };
            for mut value in selected {
                let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
                lease.notice_from = Some(value.state);
                value.state = EphemeralState::PreemptionNotice;
                let deadline = notice_at.min(lease.deadline);
                lease.notice_deadline = Some(deadline);
                lease.notice_hold = Some(taken.id());
                if priority {
                    lease.priority_interrupted = true;
                }
                leases.push(EphemeralNotice {
                    project: value.project,
                    request_id: value.id,
                    generation: value.generation,
                    lease_id: lease.id,
                    node: lease.node,
                    hold_id: taken.id(),
                    deadline,
                });
                put_request(&mut plan, value)?;
            }
            for slot in stops {
                priority_preemption::stop(&mut plan, reader, slot, at)?;
            }
            plan.outcome = grant(node, &taken, leases);
        }
        _ => return Err(StoreError::Corrupt.into()),
    }
    Ok(plan)
}

pub(super) fn priority_notice_due(
    reader: &impl Reader,
    value: &EphemeralRequest,
    at: Timestamp,
) -> StorageResult<bool> {
    let Some(lease) = value.lease.filter(|lease| {
        value.state == EphemeralState::PreemptionNotice
            && lease.priority_interrupted
            && lease.notice_deadline.is_some_and(|deadline| at >= deadline)
    }) else {
        return Ok(false);
    };
    let reference = HoldRef {
        node: lease.node.node_id,
        hold: lease.notice_hold.ok_or(StoreError::Corrupt)?,
    };
    Ok(resolve_hold(reader, reference, at)?.is_some())
}

fn finish_request_notice(
    reader: &impl Reader,
    plan: &mut Plan,
    value: &EphemeralRequest,
    at: Timestamp,
) -> Decision<()> {
    let lease = value.lease.ok_or(StoreError::Corrupt)?;
    let reference = HoldRef {
        node: lease.node.node_id,
        hold: lease.notice_hold.ok_or(StoreError::Corrupt)?,
    };
    let hold = resolve_hold(reader, reference, at)?.ok_or(ErrorCode::EphemeralTransition)?;
    finish_priority_notices(
        reader,
        plan,
        reference.node,
        hold,
        at,
        Some(request_object(value.project, value.id)),
    )
}

pub(super) fn finish_priority_notices(
    reader: &impl Reader,
    plan: &mut Plan,
    node: Uuid,
    hold: Hold,
    at: Timestamp,
    requested: Option<Object>,
) -> Decision<()> {
    let mut victims = Vec::new();
    for victim in &hold.victims {
        if let Some(value) = noticed(reader, hold.id(), victim)? {
            victims.push(value);
        }
    }
    if victims.is_empty() {
        return Ok(());
    }
    if !priority_preemption::still_needed(reader, node, &victims, &hold, at)? {
        withdraw_hold(plan, reader, node, hold)?;
        plan.outcome = Applied::Empty;
        return Ok(());
    }

    let mut outcome = None;
    for mut value in victims {
        let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
        lease.notice_from = None;
        lease.notice_hold = None;
        lease.notice_deadline = None;
        if value.spec.kind == EphemeralKind::LinuxSandbox {
            value.state = EphemeralState::Pausing;
        } else {
            end(&mut value, EphemeralState::Preempted)?;
        }
        let is_requested = requested == Some(request_object(value.project, value.id));
        put_request(plan, value)?;
        if is_requested {
            outcome = Some(plan.outcome.clone());
        }
    }
    if let Some(outcome) = outcome {
        plan.outcome = outcome;
    }
    Ok(())
}

fn charge_refusal(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    at: Timestamp,
) -> Decision<()> {
    let key = RefusalsKey::new(project);
    let minute = at / 60;
    let count = match records::get(reader, &key)? {
        Some(RefusalRow {
            minute: previous,
            count,
        }) if previous == minute => count,
        _ => 0,
    };
    if count >= REFUSALS_PER_MINUTE {
        return Err(ErrorCode::RateLimited.into());
    }
    records::stage(
        plan,
        key,
        RefusalRow {
            minute,
            count: count + 1,
        },
    );
    Ok(())
}

/// Whether the lease deadline has passed at `at`, the committed clock at
/// apply. Every deadline is inclusive: at the deadline itself it has passed.
/// A paused environment has only the deadline of its disk.
pub(super) fn lease_lapsed(value: &EphemeralRequest, at: Timestamp) -> Decision<bool> {
    let lease = value.lease.ok_or(StoreError::Corrupt)?;
    Ok(at >= lease.kept_until.unwrap_or(lease.deadline))
}

fn retention(
    reader: &impl Reader,
    project: ProjectScope,
    rules: CommandRules,
) -> StorageResult<u64> {
    if !rules.paused_settings() {
        return Ok(LEGACY_RETENTION);
    }
    let days = mutation::settings::integer_in_use(
        reader,
        &PAUSED_MICROVM_RETENTION,
        SettingsPlace::Project { project },
    )?;
    Ok(days * DAY)
}

/// A published deadline is a promise. Refresh it from the original pause
/// time when the new setting keeps the files longer. A shorter setting only
/// changes future pauses, so it cannot bypass the owner's wipe warning.
pub(super) fn extend_pause(
    reader: &impl Reader,
    value: &mut EphemeralRequest,
    rules: CommandRules,
) -> Decision<bool> {
    if !rules.paused_settings() || !value.state.paused() {
        return Ok(false);
    }
    let lease = value.lease.as_mut().ok_or(StoreError::Corrupt)?;
    let until = lease.kept_until.ok_or(StoreError::Corrupt)?;
    // Old pauses always used the same duration, including after a failed resume.
    let legacy_offset = issuer_deadline(0, LEGACY_RETENTION).expect("fixed duration");
    let since = lease
        .paused_since
        .or_else(|| until.checked_sub(legacy_offset))
        .ok_or(StoreError::Corrupt)?;
    let extended = issuer_deadline(since, retention(reader, value.project, rules)?)
        .ok_or(ErrorCode::InvalidRequest)?;
    if extended <= until {
        return Ok(false);
    }
    lease.kept_until = Some(extended);
    lease.paused_since = Some(since);
    Ok(true)
}

fn pausing_or_paused(value: &EphemeralRequest) -> bool {
    value.state == EphemeralState::Pausing || value.state.paused()
}

/// Whether `value` is paused now because its time runs out. Without room for
/// its disk it runs on until its deadline and is then wiped.
pub(super) fn pauses_now(
    reader: &impl Reader,
    value: &EphemeralRequest,
    at: Timestamp,
    rules: CommandRules,
) -> Decision<bool> {
    Ok(value.pause_due(at) && pause_fits(reader, value, rules)?)
}

/// Whether the disk of `value` fits in the share of its node's disk that all
/// paused environments there may use together.
fn pause_fits(
    reader: &impl Reader,
    value: &EphemeralRequest,
    rules: CommandRules,
) -> Decision<bool> {
    let lease = value.lease.ok_or(StoreError::Corrupt)?;
    let node = mutation::cluster_view::node_at(reader, lease.node)?;
    Ok(u128::from(value.spec.resources.disk_bytes) <= pause_disk_remaining(reader, &node, rules)?)
}

pub(super) fn pause_disk_remaining(
    reader: &impl Reader,
    node: &Node,
    rules: CommandRules,
) -> Decision<u128> {
    let disk = node.inventory.capacity().disk_bytes;
    let percent = if rules.paused_settings() {
        mutation::settings::integer_in_use(
            reader,
            &PAUSED_MICROVM_DISK_BUDGET,
            SettingsPlace::Machine { node_id: node.id },
        )?
    } else {
        LEGACY_DISK_PERCENT
    };
    let limit = u128::from(disk) * u128::from(percent) / 100;
    let actor = NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    };
    let paused = on_node(reader, actor)?
        .iter()
        .filter(|other| {
            let committed_pause = rules.priority_preemption()
                && other.spec.kind == EphemeralKind::LinuxSandbox
                && other.state == EphemeralState::PreemptionNotice
                && other.lease.is_some_and(|lease| lease.priority_interrupted);
            // One that starts again is paused once more if it cannot.
            let resumed = other
                .lease
                .is_some_and(|lease| lease.resumed_until.is_some());
            pausing_or_paused(other) || resumed || committed_pause
        })
        .map(|other| u128::from(other.spec.resources.disk_bytes))
        .sum::<u128>();
    Ok(limit.saturating_sub(paused))
}

/// The paused environments that can start again now, with their node: the first
/// submitted of each node. This looks at every node, so that a new request
/// never takes the room that a paused environment already waited for.
pub(super) fn resuming(
    reader: &impl Reader,
    at: Timestamp,
) -> Decision<Vec<(EphemeralRequest, NodeActor)>> {
    let mut found = Vec::new();
    let levels = mutation::levels::levels(reader)?;
    for (node, ledger) in super::queue::nodes(reader)? {
        let mut waiting = Vec::new();
        for (id, reservation) in &ledger.reservations {
            // Only an environment without its programs holds no processor.
            if reservation.bucket != Bucket::Ephemeral || reservation.resources.cpu_millicores != 0
            {
                continue;
            }
            if let Some(value) =
                assigned(reader, *id)?.filter(|value| value.state == EphemeralState::Resuming)
            {
                let maximum = mutation::levels::project_maximum(reader, value.project)?;
                let rank = level_rank(&levels, &value.spec, maximum);
                waiting.push((rank, value));
            }
        }
        waiting.sort_by_key(|(rank, value)| (*rank, value.sequence));
        for (rank, mut value) in waiting {
            extend_pause(reader, &mut value, CommandRules::CURRENT)?;
            let actor = value.lease.ok_or(StoreError::Corrupt)?.node;
            if actor.node_id == node.id
                && !lease_lapsed(&value, at)?
                && resumption(reader, at, &value)?.is_ok()
            {
                found.push((rank, value, actor));
                break;
            }
        }
    }
    found.sort_by_key(|(rank, value, _)| (*rank, value.sequence));
    Ok(found
        .into_iter()
        .map(|(_, value, actor)| (value, actor))
        .collect())
}

pub(in crate::apply) fn plan_offered_resume(
    reader: &impl Reader,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<Option<EphemeralExpiryTarget>> {
    if offers.is_empty() {
        return Ok(None);
    }
    for (value, node) in resuming(reader, at)? {
        if offers.iter().any(|offer| offer.node == node)
            && !resume_yields(reader, &value, at, offers)?
        {
            return Ok(Some(EphemeralExpiryTarget {
                project: value.project,
                request_id: value.id,
                generation: value.generation,
            }));
        }
    }
    Ok(None)
}

fn resume_yields(
    reader: &impl Reader,
    value: &EphemeralRequest,
    at: Timestamp,
    offers: &[EphemeralOffer],
) -> Decision<bool> {
    Ok(value.lease.is_some_and(|lease| lease.priority_interrupted)
        && priority_preemption::offered_before_resume(reader, value, at, offers)?)
}

/// The assignment that gives a resuming environment its room back, or why its
/// node or its quota has none now.
pub(super) fn resumption(
    reader: &impl Reader,
    at: Timestamp,
    value: &EphemeralRequest,
) -> Decision<Result<Plan, ErrorCode>> {
    let project = value.project;
    let lease = value.lease.ok_or(StoreError::Corrupt)?;
    if !organisation(reader, project.organisation_id)?
        .is_some_and(|org| org.state == OrganisationState::Active)
    {
        return Ok(Err(ErrorCode::Unavailable));
    }
    let whole = value.spec.resources;
    for scope in load_scopes(reader, project, &queue(reader)?)? {
        let others = scope
            .held_total
            .remove(value.held())
            .ok_or(StoreError::Corrupt)?;
        if !scope.policy.permits(&value.spec) || !others.add(whole).fits(scope.policy.held) {
            return Ok(Err(ErrorCode::EphemeralQuota));
        }
    }
    // A node that is cleared for another request lets nobody else in.
    if active_hold(reader, lease.node.node_id, at)?.is_some() {
        return Ok(Err(ErrorCode::Unavailable));
    }
    let grown = mutation::ephemeral_grow(
        reader,
        lease.node,
        lease.id,
        &value.spec.placement(project),
        at,
    );
    match grown {
        Ok(plan) => Ok(Ok(plan)),
        Err(Failure::Rejected(_)) => Ok(Err(ErrorCode::Unavailable)),
        Err(error) => Err(error),
    }
}

/// Replace what one lease holds of the quota of its scopes.
fn exchange_held(
    plan: &mut Plan,
    reader: &impl Reader,
    project: ProjectScope,
    before: Resources,
    after: Resources,
) -> Decision<()> {
    for scope in EphemeralScope::for_project(project) {
        let mut current = usage(reader, scope)?;
        current.held = current
            .held
            .remove(before)
            .ok_or(StoreError::Corrupt)?
            .add(after);
        records::stage(plan, UsageKey::new(scope), current);
    }
    Ok(())
}

/// The one rule for a running lease that ends at its deadline boundary: the
/// deadline wins. Release, preemption and a host's failure report applied at
/// or after the lease deadline record `expired`, as expiry itself would, so
/// the terminal reason does not depend on which command commits first.
fn ending(
    value: &EphemeralRequest,
    at: Timestamp,
    requested: EphemeralState,
) -> Decision<EphemeralState> {
    Ok(if lease_lapsed(value, at)? {
        EphemeralState::Expired
    } else {
        requested
    })
}

fn end(value: &mut EphemeralRequest, state: EphemeralState) -> Decision<()> {
    value.lease.as_mut().ok_or(StoreError::Corrupt)?.ended_as = Some(state);
    value.state = state;
    Ok(())
}
