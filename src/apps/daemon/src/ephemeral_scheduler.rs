//! One control-side iteration over committed ephemeral requests.

use canaveral_domain::{
    Actor, Applied, Command, CommandV2, EphemeralExpiryCursor, EphemeralExpiryTarget,
    EphemeralOffer, EphemeralState, ErrorCode, Fingerprint, Mutation, NodeActor, Operation,
    Outcome, Query, QueryKind, ReadResult, Resource, StorageResult, StoreError, View, WorkloadKind,
};
use std::{
    collections::BTreeMap,
    future::Future,
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long an offer counts after its node last made it. Nodes poll each
/// second, so a node that stopped is soon left out of new plans.
const OFFER_LIFETIME: Duration = Duration::from_secs(10);

/// How long a node says nothing before control calls it silent.
const SILENCE: Duration = Duration::from_secs(15);
/// Control looks each second whether it is the one that nodes poll. After a
/// longer gap it was itself stopped and could not hear them.
const STALLED: Duration = Duration::from_secs(10);

// A resume can still lose room after the expiry read or yield to higher
// work at apply time. Retry after a short delay, keeping other hosts eligible.
const RESUME_BACKOFF: Duration = Duration::from_secs(5);
const MAX_RESUME_BACKOFFS: usize = 64;

/// What nodes last said and when they polled. Nothing here is committed.
#[derive(Default)]
pub struct Offers(Mutex<Observations>);

#[derive(Default)]
struct Observations {
    offers: BTreeMap<Uuid, (Instant, EphemeralOffer)>,
    polled: BTreeMap<NodeActor, Instant>,
    /// Since when, and when last, control was the one that all nodes poll.
    attending: Option<(Instant, Instant)>,
}

impl Offers {
    pub fn polled(&self, node: NodeActor) {
        self.lock().polled.insert(node, Instant::now());
    }

    pub fn record(&self, offer: EphemeralOffer) {
        self.lock()
            .offers
            .insert(offer.node.node_id, (Instant::now(), offer));
    }

    pub fn withdraw(&self, node_id: Uuid) {
        self.lock().offers.remove(&node_id);
    }

    /// Tells whether all nodes poll this control process. Called each second.
    pub fn attend(&self, attending: bool, now: Instant) {
        let mut observed = self.lock();
        let since = observed.attending_since(now).unwrap_or(now);
        observed.attending = attending.then_some((since, now));
    }

    /// How long control has not heard from `node`, when that is too long.
    pub fn silence(&self, node: NodeActor, now: Instant) -> Option<Duration> {
        let observed = self.lock();
        let since = observed.attending_since(now)?;
        let contact = observed.polled.get(&node).copied().unwrap_or(since);
        let elapsed = now.saturating_duration_since(contact.max(since));
        (elapsed > SILENCE).then_some(elapsed)
    }

    /// The offers to explain a waiting request with, or none while control may
    /// not know them all.
    pub fn for_explanation(&self) -> Option<Vec<EphemeralOffer>> {
        let now = Instant::now();
        let mut observed = self.lock();
        let since = observed.attending_since(now)?;
        // Before that, some nodes may not have made their offers yet.
        (now.saturating_duration_since(since) > SILENCE).then(|| observed.current(now))
    }

    /// Count a new lease against the node's offer. The memory that simulators
    /// may take is known again only after the new one runs, so their node starts
    /// nothing else until it says so.
    pub fn spend(&self, node_id: Uuid) {
        if let Some((_, offer)) = self.lock().offers.get_mut(&node_id) {
            if offer.workload_kind == WorkloadKind::IosSimulator {
                offer.largest.memory_bytes = 0;
            }
        }
    }

    pub fn current(&self) -> Vec<EphemeralOffer> {
        self.lock().current(Instant::now())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Observations> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Observations {
    fn attending_since(&self, now: Instant) -> Option<Instant> {
        let (since, last) = self.attending?;
        (now.saturating_duration_since(last) < STALLED).then_some(since)
    }

    fn current(&mut self, now: Instant) -> Vec<EphemeralOffer> {
        self.offers
            .retain(|_, (made, _)| now.saturating_duration_since(*made) < OFFER_LIFETIME);
        self.offers
            .values()
            .map(|(_, offer)| offer.clone())
            .collect()
    }
}

#[derive(Default)]
pub struct Scheduler {
    expiry: EphemeralExpiryCursor,
    resume_backoffs: BTreeMap<NodeActor, (EphemeralExpiryTarget, tokio::time::Instant)>,
}

pub trait Control: Sync {
    fn actor(&self) -> NodeActor;
    /// Require local scheduler authority and an available committed clock.
    fn check(&self) -> impl Future<Output = ReadResult<()>> + Send;
    /// Read at a committed barrier.
    fn read(&self, query: Query) -> impl Future<Output = ReadResult<View>> + Send;
    /// What nodes offer to start now. A host role alone is insufficient.
    fn offers(&self) -> Vec<EphemeralOffer>;
    /// The node of this admission has a new lease.
    fn admitted(&self, node_id: Uuid);
    /// Commit locally under the same scheduler authority and clock
    /// qualification.
    fn commit(&self, command: Command) -> impl Future<Output = StorageResult<Outcome>> + Send;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    NoCandidate,
    NoOffer,
    CandidateChanged,
    Noticed,
    Admitted,
    /// A paused environment starts again. New requests wait for the next step.
    Resumed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Iteration {
    pub examined: usize,
    pub expired: usize,
    pub retention_extended: usize,
    pub admission: Admission,
}

impl Iteration {
    pub fn admitted(&self) -> bool {
        matches!(self.admission, Admission::Admitted | Admission::Resumed)
    }

    pub fn notify_changes(&self, signal: &crate::watch::ChangeSignal) {
        if self.admitted()
            || self.admission == Admission::Noticed
            || self.expired > 0
            || self.retention_extended > 0
        {
            signal.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Store(StoreError),
    Rejected(ErrorCode),
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl Scheduler {
    /// Read one committed page of expiry work and consider one admission: a
    /// paused environment that can start again, or else a fair new one.
    /// On uncertain expiry submission, rescan the page on the next step.
    pub async fn step(&mut self, control: &impl Control) -> Result<Iteration, Failure> {
        control.check().await?.map_err(Failure::Rejected)?;
        let actor = Actor::Node(control.actor());
        let View::EphemeralExpiry(page) =
            read(control, actor, QueryKind::ScanEphemeralExpiry(self.expiry)).await?
        else {
            return Err(StoreError::Corrupt.into());
        };
        let (expired, retention_extended) = expire(control, actor, &page.due).await?;
        self.expiry = page.next;
        let admission = if resume(control, actor, &page.resuming, &mut self.resume_backoffs).await?
        {
            Admission::Resumed
        } else {
            admit(control, actor).await?
        };
        if expired > 0
            || matches!(
                admission,
                Admission::Admitted | Admission::Noticed | Admission::Resumed
            )
        {
            // The queue or its reservations changed since a resume was refused.
            self.resume_backoffs.clear();
        }
        Ok(Iteration {
            examined: page.examined,
            expired,
            retention_extended,
            admission,
        })
    }
}

async fn expire(
    control: &impl Control,
    actor: Actor,
    targets: &[EphemeralExpiryTarget],
) -> Result<(usize, usize), Failure> {
    let mut expired = 0;
    let mut retention_extended = 0;
    for &target in targets {
        match commit(
            control,
            actor,
            Mutation::ExpireEphemeral {
                project: target.project,
                request_id: target.request_id,
                generation: target.generation,
            },
        )
        .await?
        {
            Applied::Resource(Resource::Ephemeral(request))
                // A resumed environment that never started is paused again.
                if matches!(
                    request.state,
                    EphemeralState::DeadlinePassed
                        | EphemeralState::Expired
                        | EphemeralState::Pausing
                        | EphemeralState::Preempted
                ) =>
            {
                expired += 1;
            }
            Applied::Resource(Resource::Ephemeral(request)) if request.state.paused() => {
                retention_extended += 1;
            }
            Applied::Empty | Applied::Rejected(ErrorCode::EphemeralTransition | ErrorCode::NotFound) => {}
            Applied::Rejected(code) => return Err(Failure::Rejected(code)),
            _ => return Err(StoreError::Corrupt.into()),
        }
    }
    Ok((expired, retention_extended))
}

/// Starts the first of `targets` again whose node takes work now.
async fn resume(
    control: &impl Control,
    actor: Actor,
    targets: &[(EphemeralExpiryTarget, NodeActor)],
    backoffs: &mut BTreeMap<NodeActor, (EphemeralExpiryTarget, tokio::time::Instant)>,
) -> Result<bool, Failure> {
    let now = tokio::time::Instant::now();
    backoffs.retain(|_, (_, retry_at)| now < *retry_at);
    if targets.is_empty() {
        return Ok(false);
    }
    let offers = control.offers();
    for (target, node) in targets
        .iter()
        .filter(|(_, node)| offers.iter().any(|offer| offer.node == *node))
    {
        if backoffs
            .get(node)
            .is_some_and(|(previous, _)| target == previous)
        {
            continue;
        }
        let resumed = Mutation::AdmitResumedEphemeral {
            project: target.project,
            request_id: target.request_id,
            generation: target.generation,
            offers: offers.clone(),
        };
        match commit(control, actor, resumed).await? {
            Applied::Resource(Resource::Ephemeral(request))
                if request.state == EphemeralState::Admitted =>
            {
                return Ok(true);
            }
            Applied::Rejected(ErrorCode::EphemeralAdmissionChanged) => {
                if backoffs.len() < MAX_RESUME_BACKOFFS || backoffs.contains_key(node) {
                    backoffs.insert(
                        *node,
                        (*target, tokio::time::Instant::now() + RESUME_BACKOFF),
                    );
                }
            }
            Applied::Rejected(ErrorCode::EphemeralTransition | ErrorCode::NotFound) => {}
            Applied::Rejected(code) => return Err(Failure::Rejected(code)),
            _ => return Err(StoreError::Corrupt.into()),
        }
    }
    Ok(false)
}

async fn admit(control: &impl Control, actor: Actor) -> Result<Admission, Failure> {
    let offers = control.offers();
    if offers.is_empty() {
        return Ok(Admission::NoOffer);
    }
    let View::PriorityPreemption(preempt) = read(
        control,
        actor,
        QueryKind::PlanPriorityPreemption(offers.clone()),
    )
    .await?
    else {
        return Err(StoreError::Corrupt.into());
    };
    if preempt {
        match commit(
            control,
            actor,
            Mutation::SchedulePriorityPreemption {
                offers: offers.clone(),
            },
        )
        .await?
        {
            Applied::EphemeralHold(Some(_)) => return Ok(Admission::Noticed),
            Applied::EphemeralHold(None) => {}
            Applied::Rejected(code) => return Err(Failure::Rejected(code)),
            _ => return Err(StoreError::Corrupt.into()),
        }
    }
    let View::EphemeralAdmission(expected) =
        read(control, actor, QueryKind::PlanOfferedEphemeral(offers)).await?
    else {
        return Err(StoreError::Corrupt.into());
    };
    let Some(expected) = expected else {
        return Ok(Admission::NoCandidate);
    };
    let lease_id = Uuid::new_v4();
    match commit(
        control,
        actor,
        Mutation::AdmitOfferedEphemeral { expected, lease_id },
    )
    .await?
    {
        Applied::Resource(Resource::Ephemeral(request))
            if request.state == EphemeralState::Admitted =>
        {
            control.admitted(expected.node.node_id);
            Ok(Admission::Admitted)
        }
        Applied::Rejected(ErrorCode::EphemeralAdmissionChanged) => Ok(Admission::CandidateChanged),
        Applied::Rejected(code) => Err(Failure::Rejected(code)),
        _ => Err(StoreError::Corrupt.into()),
    }
}

async fn read(control: &impl Control, actor: Actor, kind: QueryKind) -> Result<View, Failure> {
    control
        .read(Query { actor, at: 0, kind })
        .await?
        .map_err(Failure::Rejected)
}

async fn commit(
    control: &impl Control,
    actor: Actor,
    mutation: Mutation,
) -> StorageResult<Applied> {
    let id = Uuid::new_v4();
    let Outcome::V1(applied) = control
        .commit(Command::V2(CommandV2 {
            actor,
            at: 0,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            if_match: None,
            mutation,
        }))
        .await?;
    Ok(applied)
}

#[cfg(test)]
mod tests;
