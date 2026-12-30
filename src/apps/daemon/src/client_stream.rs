//! One TCP connection from a person's own device to one copy of a service.
//!
//! The control API accepts the connection and a container host dials the
//! copy. Hosts already reach control and control never reaches a host, so
//! the host asks for work: it holds a request open, control answers it with
//! an [`Offer`], and that same mutually authenticated connection then
//! carries the bytes. Nothing listens on the host and no network rule
//! changes.

use canaveral_domain::{
    ClientDoor, ClientPrincipal, NodeActor, Object, PermanentWork, ProjectScope,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{oneshot, Notify, Semaphore},
    time::Instant,
};
use uuid::Uuid;

/// How long control holds a host's request before it answers that there is
/// nothing to do.
pub const POLL_WAIT: Duration = Duration::from_secs(3);
/// How long a host may take to connect to the copy.
pub const DIAL_WAIT: Duration = Duration::from_secs(2);
/// How long the API waits for one host: until its request arrives, and then
/// for its answer. A host that is there asks again within moments.
const OPEN_WAIT: Duration = Duration::from_secs(4);
/// Offers that wait for one host's next request. A host takes them one by
/// one, so all connections that one service may have can arrive at once.
const PENDING_PER_HOST: usize = PER_SERVICE;

/// The most connections of one person or project key.
pub const PER_PRINCIPAL: usize = 32;
/// The most connections to one service.
pub const PER_SERVICE: usize = 64;
/// The most connections into one organisation.
pub const PER_ORGANISATION: usize = 128;
/// The most connections through one API node.
pub const PER_NODE: usize = 256;
/// Bytes a second, both directions together, for one project.
pub const PROJECT_RATE: u64 = 32 * 1024 * 1024;
/// Bytes a second, both directions together, through one API node.
pub const NODE_RATE: u64 = 64 * 1024 * 1024;

/// What control asks of a host: a connection to `door` of the copy `work`. A
/// host that does not know the door cannot read the offer and stays silent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub work: PermanentWork,
    #[serde(flatten)]
    pub door: ClientDoor,
}

/// The host's answer. After `Ready` the connection carries only the bytes of
/// the service's own connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Ready,
    /// The host does not run this copy, or no longer.
    Gone,
    /// The copy runs but did not accept the connection.
    Refused,
    /// The host carries as many connections as it can.
    Busy,
}

pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// The bytes of one connection to a copy.
pub type Tunnel = Box<dyn Duplex>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenFailure {
    Unreachable,
    Gone,
    Refused,
    Busy,
}

/// An offer on its way to the host that `Relay::take` was called for.
pub struct Job {
    pub offer: Offer,
    answer: oneshot::Sender<Result<Tunnel, OpenFailure>>,
}

impl Job {
    /// Hands the API its connection. False if the API stopped waiting, which
    /// closes the connection.
    pub fn ready(self, tunnel: impl Duplex + 'static) -> bool {
        self.answer.send(Ok(Box::new(tunnel))).is_ok()
    }

    pub fn failed(self, failure: OpenFailure) {
        let _ = self.answer.send(Err(failure));
    }

    /// Resolves once the API stopped waiting.
    pub async fn abandoned(&mut self) {
        self.answer.closed().await;
    }
}

/// Matches the API's offers with the requests of the hosts they are for.
pub struct Relay {
    pending: Mutex<BTreeMap<NodeActor, VecDeque<Job>>>,
    wake: Notify,
    /// Requests that hosts hold open.
    pub polls: Semaphore,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            wake: Notify::new(),
            polls: Semaphore::new(256),
        }
    }
}

/// Removes an offer nobody waits for any more.
struct Waiting<'a> {
    relay: &'a Relay,
    node: NodeActor,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut pending = self.relay.pending.lock().expect("client relay");
        if let Some(jobs) = pending.get_mut(&self.node) {
            jobs.retain(|job| !job.answer.is_closed());
            if jobs.is_empty() {
                pending.remove(&self.node);
            }
        }
    }
}

impl Relay {
    /// Has the host of `offer` connect to the copy.
    pub async fn open(&self, offer: Offer) -> Result<Tunnel, OpenFailure> {
        let node = offer.work.node();
        let (answer, receiver) = oneshot::channel();
        // Dropped after the wait, so the offer reads as abandoned.
        let _waiting = Waiting { relay: self, node };
        {
            let mut pending = self.pending.lock().expect("client relay");
            let jobs = pending.entry(node).or_default();
            jobs.retain(|job| !job.answer.is_closed());
            if jobs.len() >= PENDING_PER_HOST {
                return Err(OpenFailure::Busy);
            }
            jobs.push_back(Job { offer, answer });
        }
        self.wake.notify_waiters();
        let answer = tokio::time::timeout(OPEN_WAIT, receiver).await;
        match answer {
            Ok(Ok(answer)) => answer,
            _ => Err(OpenFailure::Unreachable),
        }
    }

    /// Give an undelivered offer its next chance without restarting the
    /// caller's wait or releasing any of its admission limits.
    pub fn return_undelivered(&self, job: Job) {
        {
            let mut pending = self.pending.lock().expect("client relay");
            if job.answer.is_closed() {
                return;
            }
            pending
                .entry(job.offer.work.node())
                .or_default()
                .push_front(job);
        }
        self.wake.notify_waiters();
    }

    /// The next offer for `node`, or `None` after [`POLL_WAIT`].
    pub async fn take(&self, node: NodeActor) -> Option<Job> {
        tokio::time::timeout(POLL_WAIT, async {
            loop {
                // Listen before looking, so no offer falls in between.
                let wake = self.wake.notified();
                tokio::pin!(wake);
                wake.as_mut().enable();
                let job = {
                    let mut pending = self.pending.lock().expect("client relay");
                    pending.get_mut(&node).and_then(|jobs| {
                        jobs.retain(|job| !job.answer.is_closed());
                        jobs.pop_front()
                    })
                };
                if let Some(job) = job {
                    return job;
                }
                wake.await;
            }
        })
        .await
        .ok()
    }
}

/// Spreads bytes evenly over time. A sender may run ahead by a quarter of a
/// second and then waits its turn.
#[derive(Debug)]
struct Pace {
    bytes_per_second: u64,
    /// When everything accepted so far has had its time.
    paid_until: Mutex<Option<Instant>>,
}

const BURST: Duration = Duration::from_millis(250);

impl Pace {
    fn new(bytes_per_second: u64) -> Self {
        Self {
            bytes_per_second,
            paid_until: Mutex::new(None),
        }
    }

    /// Takes `bytes` and returns when they may go.
    fn reserve(&self, bytes: usize, now: Instant) -> Instant {
        let cost = Duration::from_secs_f64(bytes as f64 / self.bytes_per_second as f64);
        let mut paid_until = self.paid_until.lock().expect("client pace");
        let next = paid_until.map_or(now, |until| until.max(now)) + cost;
        *paid_until = Some(next);
        next.checked_sub(BURST).map_or(now, |at| at.max(now))
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Holder {
    Account(Uuid),
    ProjectKey(Uuid),
    Service(Object),
    Organisation(Uuid),
}

impl From<ClientPrincipal> for Holder {
    fn from(principal: ClientPrincipal) -> Self {
        match principal {
            ClientPrincipal::Account(id) => Self::Account(id),
            ClientPrincipal::ProjectKey(id) => Self::ProjectKey(id),
        }
    }
}

impl Holder {
    fn limit(self) -> usize {
        match self {
            Self::Account(_) | Self::ProjectKey(_) => PER_PRINCIPAL,
            Self::Service(_) => PER_SERVICE,
            Self::Organisation(_) => PER_ORGANISATION,
        }
    }
}

#[derive(Default)]
struct Open {
    total: usize,
    held: BTreeMap<Holder, usize>,
    paces: BTreeMap<ProjectScope, (usize, Arc<Pace>)>,
}

/// The open client connections of this API node.
pub(crate) struct Connections {
    open: Mutex<Open>,
    pace: Pace,
    turns: AtomicUsize,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            open: Mutex::default(),
            pace: Pace::new(NODE_RATE),
            turns: AtomicUsize::new(0),
        }
    }
}

impl Connections {
    /// Which copy the next connection tries first, counted over all services.
    pub(crate) fn turn(&self) -> usize {
        self.turns.fetch_add(1, Ordering::Relaxed)
    }

    /// Counts one more connection of `principal` to `service`, or `None` if
    /// one of the limits is reached.
    pub(crate) fn admit(
        self: &Arc<Self>,
        principal: ClientPrincipal,
        service: Object,
    ) -> Option<Admitted> {
        let project = service.collection.project()?;
        let holders = [
            principal.into(),
            Holder::Service(service),
            Holder::Organisation(project.organisation_id),
        ];
        let mut open = self.open.lock().expect("client connections");
        if open.total >= PER_NODE
            || holders
                .iter()
                .any(|one| open.held.get(one).is_some_and(|held| *held >= one.limit()))
        {
            return None;
        }
        open.total += 1;
        for holder in holders {
            *open.held.entry(holder).or_default() += 1;
        }
        let (users, pace) = open
            .paces
            .entry(project)
            .or_insert_with(|| (0, Arc::new(Pace::new(PROJECT_RATE))));
        *users += 1;
        let pace = Arc::clone(pace);
        Some(Admitted {
            connections: Arc::clone(self),
            holders,
            project,
            pace,
        })
    }
}

/// One counted connection, until it is dropped.
pub(crate) struct Admitted {
    connections: Arc<Connections>,
    holders: [Holder; 3],
    project: ProjectScope,
    pace: Arc<Pace>,
}

impl Admitted {
    /// Waits until the project and this node may carry `bytes` more.
    pub(crate) async fn pace(&self, bytes: usize) {
        let now = Instant::now();
        let at = self
            .pace
            .reserve(bytes, now)
            .max(self.connections.pace.reserve(bytes, now));
        if at > now {
            tokio::time::sleep_until(at).await;
        }
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        let mut open = self.connections.open.lock().expect("client connections");
        open.total -= 1;
        for holder in self.holders {
            let held = open.held.get_mut(&holder).expect("counted connection");
            *held -= 1;
            if *held == 0 {
                open.held.remove(&holder);
            }
        }
        let (users, _) = open.paces.get_mut(&self.project).expect("counted project");
        *users -= 1;
        if *users == 0 {
            open.paces.remove(&self.project);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{Collection, PermanentKind, PermanentProtection, ReportPermit};

    fn service(organisation: u128, service: u128) -> Object {
        Object {
            id: Uuid::from_u128(service),
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(organisation),
                    project_id: Uuid::from_u128(organisation + 1),
                },
                resource_kind: PermanentKind::Service,
            },
        }
    }

    fn node(incarnation: u64) -> NodeActor {
        NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation,
        }
    }

    fn offer(incarnation: u64) -> Offer {
        Offer {
            work: PermanentWork {
                object: service(2, 3),
                replica: 0,
                permit: ReportPermit {
                    id: 4,
                    generation: 1,
                    protection: PermanentProtection::Local,
                    node: node(incarnation),
                    reservation_revision: Some(1),
                },
            },
            door: ClientDoor::Port(8080),
        }
    }

    /// Hosts and control of two versions meet during an upgrade.
    #[test]
    fn an_offer_names_a_port_or_the_screen() {
        let port = offer(2);
        let screen = Offer {
            door: ClientDoor::Screen {},
            ..port
        };
        let work = serde_json::to_value(port.work).unwrap();
        for (offer, wire) in [
            (port, serde_json::json!({"work": work, "port": 8080})),
            (screen, serde_json::json!({"work": work, "screen": {}})),
        ] {
            assert_eq!(serde_json::to_value(offer).unwrap(), wire);
            assert_eq!(serde_json::from_value::<Offer>(wire).unwrap(), offer);
        }
        let later = serde_json::json!({"work": work, "window": {}});
        assert!(serde_json::from_value::<Offer>(later).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn an_offer_reaches_only_the_host_it_names() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let relay = Relay::default();
        let (tunnel, ()) = tokio::join!(relay.open(offer(2)), async {
            // The same machine before it joined again is another host.
            assert!(relay.take(node(1)).await.is_none());
            let job = relay.take(node(2)).await.unwrap();
            assert_eq!(job.offer, offer(2));
            let (ours, mut copy) = tokio::io::duplex(16);
            copy.write_all(b"hello").await.unwrap();
            assert!(job.ready(ours));
        });
        let mut read = Vec::new();
        tunnel.unwrap().read_to_end(&mut read).await.unwrap();
        assert_eq!(read, b"hello");
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_host_and_a_full_queue_are_told_apart() {
        use futures_util::poll;
        let relay = Relay::default();
        let started = Instant::now();
        assert_eq!(
            relay.open(offer(2)).await.err(),
            Some(OpenFailure::Unreachable)
        );
        assert_eq!(started.elapsed(), OPEN_WAIT);
        // The offer nobody waits for is gone.
        assert!(relay.take(node(2)).await.is_none());

        let mut waiting: Vec<_> = (0..PENDING_PER_HOST)
            .map(|_| Box::pin(relay.open(offer(2))))
            .collect();
        for open in &mut waiting {
            assert!(poll!(open.as_mut()).is_pending());
        }
        assert_eq!(relay.open(offer(2)).await.err(), Some(OpenFailure::Busy));
        // Giving up frees the place at once.
        waiting.pop();
        let mut next = Box::pin(relay.open(offer(2)));
        assert!(poll!(next.as_mut()).is_pending());
        relay
            .take(node(2))
            .await
            .unwrap()
            .failed(OpenFailure::Refused);
        assert_eq!(waiting.remove(0).await.err(), Some(OpenFailure::Refused));
    }

    #[test]
    fn connections_are_limited_per_caller_service_organisation_and_node() {
        let connections = Arc::new(Connections::default());
        let person = |id| ClientPrincipal::Account(Uuid::from_u128(id));
        let mut held: Vec<_> = (0..PER_PRINCIPAL)
            .map(|_| connections.admit(person(1), service(2, 3)).unwrap())
            .collect();
        assert!(connections.admit(person(1), service(2, 4)).is_none());
        // A key with the same number is someone else.
        let key = ClientPrincipal::ProjectKey(Uuid::from_u128(1));
        held.push(connections.admit(key, service(2, 3)).unwrap());
        while held.len() < PER_SERVICE {
            held.push(connections.admit(person(2), service(2, 3)).unwrap());
        }
        assert!(connections.admit(person(3), service(2, 3)).is_none());
        for number in 0..PER_ORGANISATION - PER_SERVICE {
            let person = person(10 + number as u128 / 8);
            held.push(connections.admit(person, service(2, 4)).unwrap());
        }
        assert!(connections.admit(person(3), service(2, 5)).is_none());
        for number in 0..PER_NODE - PER_ORGANISATION {
            let person = person(100 + number as u128 / 8);
            let service = service(20 + 10 * (number as u128 / 64), 6);
            held.push(connections.admit(person, service).unwrap());
        }
        assert!(connections.admit(person(3), service(90, 7)).is_none());
        drop(held);
        let open = connections.open.lock().unwrap();
        assert_eq!(open.total, 0);
        assert!(open.held.is_empty() && open.paces.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn one_projects_bytes_are_spread_over_time() {
        let connections = Arc::new(Connections::default());
        let person = ClientPrincipal::Account(Uuid::from_u128(1));
        let one = connections.admit(person, service(2, 3)).unwrap();
        let two = connections.admit(person, service(2, 4)).unwrap();
        let other = connections.admit(person, service(8, 3)).unwrap();
        let started = Instant::now();
        // Two connections of one project share its rate.
        for _ in 0..PROJECT_RATE / 32768 {
            one.pace(32768).await;
            two.pace(32768).await;
        }
        let took = started.elapsed();
        assert!(
            (Duration::from_millis(1700)..Duration::from_millis(2050)).contains(&took),
            "{took:?}"
        );
        // Another project does not wait for them.
        let started = Instant::now();
        other.pace(32768).await;
        assert!(started.elapsed() < Duration::from_millis(5));
    }
}
