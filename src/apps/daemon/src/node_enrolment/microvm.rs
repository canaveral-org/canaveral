//! MicroVMs between a worker and control. The worker's microVM process opens
//! every connection: it says what it can start now and what became of its
//! leases, and control answers with every lease the node still holds.

use super::{
    microvm_agents::{AgentRequest, MicroVms},
    *,
};
use canaveral_domain::{
    EphemeralImage, EphemeralKind, EphemeralOffer, EphemeralRequest, Resources, WorkloadKind,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::Mutex,
};

/// Bounds that keep a poll within one request frame.
pub(super) const MAX_IMAGES: usize = 32;
pub(super) const MAX_IMAGE_NAME: usize = 128;
pub(super) const MAX_REPORTS: usize = 16;
pub(super) const REPLY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Poll {
    /// Absent while the node cannot start a microVM. Without images it can
    /// start only what it paused before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) capacity: Option<Capacity>,
    pub(super) reports: Vec<Report>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Capacity {
    pub(super) vcpus: u16,
    pub(super) memory_mib: u64,
    pub(super) images: BTreeSet<EphemeralImage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Report {
    pub(super) project: ProjectScope,
    pub(super) request_id: Uuid,
    pub(super) generation: u64,
    pub(super) lease_id: Uuid,
    pub(super) outcome: LeaseOutcome,
    /// Identifies this observation across retries, even for the same lease
    /// after it resumes. Older workers omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) report_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) startup_millis: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) admitted_at: Option<canaveral_domain::Timestamp>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LeaseOutcome {
    /// The guest's agent answered.
    Ready,
    /// The microVM ended early or never started, and nothing of it is left.
    Failed,
    /// The lease had ended, and nothing of the microVM is left.
    Removed,
    /// The microVM is stopped, and its disk is kept.
    Paused,
    /// The microVM is stopped, and the node does not find its disk now.
    PausedWithoutFiles,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Leases {
    /// The committed clock in the same snapshot as the leases.
    pub(super) at: canaveral_domain::Timestamp,
    pub(super) leases: Vec<EphemeralRequest>,
    /// Connections to agents that the node must open now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) agents: Vec<AgentRequest>,
}

impl Report {
    fn mutation(self) -> Mutation {
        let Self {
            project,
            request_id,
            generation,
            lease_id,
            outcome,
            report_id: _,
            startup_millis,
            admitted_at,
        } = self;
        match outcome {
            LeaseOutcome::Ready => Mutation::ReadyEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                startup_millis,
                admitted_at,
            },
            LeaseOutcome::Failed => Mutation::FailEphemeral {
                project,
                request_id,
                generation,
                lease_id,
            },
            LeaseOutcome::Removed => Mutation::DestroyEphemeral {
                project,
                request_id,
                generation,
                lease_id,
            },
            LeaseOutcome::Paused | LeaseOutcome::PausedWithoutFiles => Mutation::PausedEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                files_missing: outcome == LeaseOutcome::PausedWithoutFiles,
            },
        }
    }
}

/// Answer one poll of an authenticated node.
pub(super) async fn answer(
    store: &canaveral_store::SqliteStore,
    signal: Option<&canaverald::ChangeSignal>,
    microvms: &MicroVms,
    controller: NodeActor,
    node: NodeActor,
    poll: Poll,
) -> Result<Leases, Failure> {
    let valid = poll.capacity.as_ref().is_none_or(|capacity| {
        capacity.images.len() <= MAX_IMAGES
            && capacity
                .images
                .iter()
                .all(|image| image.project.is_some() && image.name.len() <= MAX_IMAGE_NAME)
    });
    if !valid {
        return Err(Failure::Api(ErrorCode::InvalidRequest));
    }
    microvms.offers.polled(node);
    commit(store, signal, node, poll.reports).await?;
    match poll.capacity {
        Some(capacity) => microvms.offers.record(EphemeralOffer {
            node,
            kind: EphemeralKind::LinuxSandbox,
            workload_kind: WorkloadKind::General,
            access: BTreeSet::new(),
            largest: Resources {
                cpu_millicores: u64::from(capacity.vcpus) * 1000,
                memory_bytes: capacity.memory_mib.saturating_mul(1 << 20),
                // The node's disk budget bounds this.
                disk_bytes: u64::MAX,
                gpu_memory_bytes: 0,
            },
            images: capacity.images,
        }),
        None => microvms.offers.withdraw(node.node_id),
    }
    let leases = held(store, controller, node).await?;
    Ok(Leases {
        agents: microvms.polled(node),
        ..leases
    })
}

/// Commit what a node reports about its own leases.
pub(super) async fn commit(
    store: &canaveral_store::SqliteStore,
    signal: Option<&canaverald::ChangeSignal>,
    node: NodeActor,
    reports: Vec<Report>,
) -> Result<(), Failure> {
    if reports.len() > MAX_REPORTS {
        return Err(Failure::Api(ErrorCode::InvalidRequest));
    }
    for report in reports {
        // An ambiguous reply can make the worker retry through a new leader.
        // Bind the receipt to the authenticated worker and the exact report.
        let operation = if report.report_id.is_some() {
            let encoded = serde_json::to_vec(&("ephemeral lease report", node, report))
                .map_err(|_| crypto_error())?;
            let fingerprint = Fingerprint::of(&encoded);
            Operation {
                id: Uuid::from_bytes(fingerprint.bytes()[..16].try_into().expect("fixed length")),
                fingerprint,
            }
        } else {
            let id = Uuid::new_v4();
            Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }
        };
        let actor = Actor::Node(node);
        match control::propose(store, signal, actor, report.mutation(), Some(operation)).await {
            // The request moved on. The leases below say how.
            Ok(_) | Err(Failure::Api(ErrorCode::EphemeralTransition | ErrorCode::NotFound)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Every lease that the node still holds.
pub(super) async fn held(
    store: &canaveral_store::SqliteStore,
    controller: NodeActor,
    node: NodeActor,
) -> Result<Leases, Failure> {
    let reply = store
        .read(Query {
            actor: Actor::Node(controller),
            at: 0,
            kind: QueryKind::NodeEphemerals { node },
        })
        .await
        .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
        .map_err(Failure::Api)?;
    let View::NodeEphemerals { leases, at } = reply.value else {
        return Err(crypto_error());
    };
    Ok(Leases {
        at,
        leases,
        agents: vec![],
    })
}

type PollWork = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Each endpoint runs one poll and keeps the newest turn waiting behind it.
/// The worker keeps any unacknowledged reports in subsequent turns.
#[derive(Default)]
struct PollQueue {
    pending: Mutex<Option<PollWork>>,
    ready: tokio::sync::Notify,
}

impl PollQueue {
    fn schedule(&self, work: PollWork) {
        *self.pending.lock().unwrap() = Some(work);
        self.ready.notify_one();
    }

    async fn run(&self) {
        loop {
            self.ready.notified().await;
            loop {
                let work = self.pending.lock().unwrap().take();
                let Some(work) = work else { break };
                work.await;
            }
        }
    }
}

struct EndpointPolls {
    queue: Arc<PollQueue>,
    task: tokio::task::AbortHandle,
}

/// A slow control finishes its bounded polls independently. Only a reply
/// from the current turn can direct the worker's lease engine.
#[derive(Default)]
pub(super) struct Polls {
    tasks: tokio::task::JoinSet<()>,
    endpoints: BTreeMap<SocketAddr, EndpointPolls>,
}

impl Polls {
    pub(super) async fn exchange<T: Send + 'static>(
        &mut self,
        state: MemberState,
        subject: SubjectId,
        request: Request,
        sample: impl Fn() -> Result<T, Failure> + Clone + Send + Sync + 'static,
        agents: impl Fn(SocketAddr, Vec<AgentRequest>) + Clone + Send + Sync + 'static,
    ) -> Result<(Leases, T), Failure> {
        while self.tasks.try_join_next().is_some() {}
        self.endpoints.retain(|endpoint, polls| {
            if !state.endpoints().contains(endpoint) {
                polls.task.abort();
                return false;
            }
            !polls.task.is_finished()
        });

        if self.endpoints.is_empty() && state.endpoints().len() == 1 {
            let endpoint = &state.endpoints()[0];
            let (mut answer, sampled) =
                exchange_at(&state, subject, *endpoint, &request, &sample).await?;
            if !answer.agents.is_empty() {
                agents(*endpoint, std::mem::take(&mut answer.agents));
            }
            return Ok((answer, sampled));
        }

        let mut offer = request.clone();
        let reports = reports_mut(&mut offer)?;
        let advertise_again = state.endpoints().len() > 1 && !reports.is_empty();
        reports.clear();

        // Only answers to this turn can drive the lease engine. The read
        // behind each successful answer is linearizable, including on a
        // follower. A follower that has not applied the boundary must wait.
        let state = Arc::new(state);
        let (send, mut replies) = tokio::sync::mpsc::unbounded_channel();
        for &endpoint in state.endpoints() {
            let polls = self.endpoints.entry(endpoint).or_insert_with(|| {
                let queue = Arc::new(PollQueue::default());
                let running = queue.clone();
                let task = self.tasks.spawn(async move { running.run().await });
                EndpointPolls { queue, task }
            });
            let (state, send, agents) = (state.clone(), send.clone(), agents.clone());
            let (request, offer, sample) = (request.clone(), offer.clone(), sample.clone());
            polls.queue.schedule(Box::pin(async move {
                let reply = exchange_at(&state, subject, endpoint, &request, &sample).await;
                let rejected =
                    reply.is_err() && !matches!(reply, Err(Failure::Api(ErrorCode::RateLimited)));
                let deliver = |(mut answer, sampled): (Leases, T)| {
                    if !answer.agents.is_empty() {
                        agents(endpoint, std::mem::take(&mut answer.agents));
                    }
                    (answer, sampled)
                };
                let _ = send.send(reply.map(deliver));
                drop(send);
                // A follower cannot commit a worker's report. It
                // still needs the offer and may have agent tickets.
                if rejected && advertise_again {
                    if let Ok(answer) =
                        exchange_at(&state, subject, endpoint, &offer, &sample).await
                    {
                        deliver(answer);
                    }
                }
            }));
        }
        drop(send);
        let mut failed = Failure::Network;
        while let Some(reply) = replies.recv().await {
            match reply {
                Ok(answer) => return Ok(answer),
                Err(error) => failed = error,
            }
        }
        Err(failed)
    }
}

fn reports_mut(request: &mut Request) -> Result<&mut Vec<Report>, Failure> {
    match request {
        Request::MicroVmV1 { poll } => Ok(&mut poll.reports),
        Request::SimulatorsV1 { poll } => Ok(&mut poll.reports),
        _ => Err(crypto_error()),
    }
}

async fn exchange_at<T>(
    state: &MemberState,
    subject: SubjectId,
    endpoint: SocketAddr,
    request: &Request,
    sample: &impl Fn() -> Result<T, Failure>,
) -> Result<(Leases, T), Failure> {
    tokio::time::timeout(DEADLINE, async {
        let reply = send_poll(state, subject, endpoint, request, sample).await;
        if matches!(
            reply,
            Err(Failure::Network | Failure::Api(ErrorCode::InvalidRequest))
        ) {
            let mut legacy = request.clone();
            let mut stripped = false;
            for report in reports_mut(&mut legacy)? {
                stripped |= report.report_id.take().is_some();
            }
            // Earlier controls may close the connection on an unknown field.
            // Keep the measurements if that control understands them.
            if stripped {
                return send_poll(state, subject, endpoint, &legacy, sample).await;
            }
        }
        reply
    })
    .await
    .unwrap_or(Err(Failure::Network))
}

async fn send_poll<T>(
    state: &MemberState,
    subject: SubjectId,
    endpoint: SocketAddr,
    request: &Request,
    sample: &impl Fn() -> Result<T, Failure>,
) -> Result<(Leases, T), Failure> {
    let mut stream = member::connect_as(state, subject, std::slice::from_ref(&endpoint)).await?;
    // A reply's committed clock counts from its own worker clock sample,
    // including after a retry on an earlier control.
    let sampled = sample()?;
    write_frame(&mut stream, request, REQUEST_LIMIT).await?;
    match read_frame(&mut stream, REPLY_BYTES).await? {
        Reply::MicroVmV1 { leases } | Reply::SimulatorsV1 { leases } => Ok((leases, sampled)),
        Reply::Rejected { code } => Err(Failure::Api(code)),
        _ => Err(crypto_error()),
    }
}

/// When a worker offers its measured start times again after a failed poll. An
/// older control and a short network failure look the same, so the wait starts
/// at a second and doubles up to a minute.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(super) struct StartupRetry {
    backoff: Option<(tokio::time::Instant, Duration)>,
    plain_pending: bool,
}

#[cfg(any(target_os = "linux", test))]
impl StartupRetry {
    fn due(&self) -> bool {
        !self.plain_pending
            && self
                .backoff
                .is_none_or(|(at, _)| tokio::time::Instant::now() >= at)
    }

    fn later(&mut self) {
        let wait = self.backoff.map_or(Duration::from_secs(1), |(_, last)| {
            (last * 2).min(Duration::from_secs(60))
        });
        self.backoff = Some((tokio::time::Instant::now() + wait, wait));
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) async fn poll_with_startup<T>(
    poll: Poll,
    measurements: &[Report],
    retry: &mut StartupRetry,
    mut send: impl AsyncFnMut(Poll) -> Result<T, Failure>,
) -> Result<(T, bool), Failure> {
    let has_measurements = !measurements.is_empty()
        || poll
            .reports
            .iter()
            .any(|report| report.startup_millis.is_some());
    let try_measurements = has_measurements && retry.due();
    // Queueing behind an earlier poll and retrying an older control share
    // one turn. On timeout, the worker keeps every unacknowledged report.
    let turn = tokio::time::timeout(DEADLINE, async {
        if !has_measurements {
            return send(poll).await.map(|answer| (answer, true));
        }

        if try_measurements {
            let mut measured = poll.clone();
            measured.reports.extend_from_slice(measurements);
            if let Ok(answer) = send(measured).await {
                *retry = StartupRetry::default();
                return Ok((answer, true));
            }
        }

        // Earlier control rejects reports with fields it cannot read.
        let mut plain = poll;
        for report in &mut plain.reports {
            report.startup_millis = None;
            report.admitted_at = None;
        }
        let answer = send(plain).await?;
        if try_measurements {
            retry.later();
        }
        retry.plain_pending = false;
        Ok((answer, false))
    })
    .await;
    if turn.is_err() && try_measurements {
        retry.later();
        // A slow peer can use up the budget before the plain poll.
        // Send it next even if the worker has been busy past the backoff.
        retry.plain_pending = true;
    }
    turn.unwrap_or(Err(Failure::Network))
}

/// Runs microVMs on this enrolled Linux worker.
#[derive(clap::Args)]
pub(crate) struct Host {
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    pub(super) state_dir: PathBuf,
    /// The node's microVM settings and images. Without the file the node
    /// offers no image.
    #[arg(long, default_value = "/etc/canaveral/microvm.json")]
    pub(super) config: PathBuf,
}

#[cfg(not(target_os = "linux"))]
impl Host {
    pub(crate) async fn run(self) -> Result<(), Failure> {
        Err(local("microvm_host_requires_linux"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hung_controls_queued_report_uses_one_turn_deadline() {
        check_queued_report_with_a_hung_control(false).await;
    }

    #[tokio::test]
    async fn a_hung_control_does_not_block_a_plain_report_to_an_older_leader() {
        check_queued_report_with_a_hung_control(true).await;
    }

    async fn check_queued_report_with_a_hung_control(leader_refuses_measurements: bool) {
        use crate::node_enrolment::control::renewal_tests::heartbeat_tls;
        use std::{cell::Cell, future::pending};
        use tokio::{net::TcpListener, sync::Notify, time::timeout};

        let fixture = heartbeat_tls().await;
        let successor = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let follower = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let subject = fixture.issued.subject;
        let directory = private_scratch();
        let state = MemberState::enrolled_fixture(
            directory.path(),
            &fixture.key,
            fixture.issued,
            &fixture.checkpoint,
            vec![
                fixture.listener.local_addr().unwrap(),
                successor.local_addr().unwrap(),
                follower.local_addr().unwrap(),
            ],
        );
        let acceptor = fixture.acceptor;
        let read = async |listener: &TcpListener| {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.unwrap();
            let Request::MicroVmV1 { poll } = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a worker poll");
            };
            assert!(poll.capacity.is_some());
            (stream, poll)
        };
        let report = Report {
            project: ProjectScope {
                organisation_id: Uuid::new_v4(),
                project_id: Uuid::new_v4(),
            },
            request_id: Uuid::new_v4(),
            generation: 1,
            lease_id: Uuid::new_v4(),
            outcome: LeaseOutcome::Ready,
            report_id: Some(Uuid::new_v4()),
            startup_millis: leader_refuses_measurements.then_some(412),
            admitted_at: leader_refuses_measurements.then_some(1),
        };
        let plain = Report {
            startup_millis: None,
            admitted_at: None,
            ..report
        };
        let entered = Notify::new();
        let hung_control = async {
            let (first, poll) = read(&fixture.listener).await;
            assert!(poll.reports.is_empty());
            entered.notify_one();
            // Both exchanges can finish TLS and send their polls. Neither gets a reply.
            let (second, poll) = read(&fixture.listener).await;
            assert_eq!(poll.reports, [report]);
            pending::<()>().await;
            drop((first, second));
        };
        let elected = Cell::new(leader_refuses_measurements);
        let committed = Cell::new(0);
        let (offered, mut offers) = tokio::sync::mpsc::unbounded_channel();
        let serve = async |socket: &TcpListener, id| loop {
            let (mut stream, poll) = read(socket).await;
            let at = if poll.reports.is_empty() {
                offered.send(id).unwrap();
                2
            } else {
                if leader_refuses_measurements
                    && id == 0
                    && poll.reports[0].startup_millis.is_some()
                {
                    // The older leader closes the connection on an unknown field.
                    drop(stream);
                    continue;
                }
                assert!(poll.reports == [report] || poll.reports == [plain]);
                if id != 0 || !elected.get() {
                    write_frame(
                        &mut stream,
                        &Reply::Rejected {
                            code: ErrorCode::Unavailable,
                        },
                        REPLY_BYTES,
                    )
                    .await
                    .unwrap();
                    continue;
                }
                assert_eq!(poll.reports, [plain]);
                committed.set(committed.get() + 1);
                3
            };
            let reply = Reply::MicroVmV1 {
                leases: Leases {
                    at,
                    leases: vec![],
                    agents: vec![],
                },
            };
            write_frame(&mut stream, &reply, REPLY_BYTES).await.unwrap();
        };
        let worker = async {
            let mut polls = Polls::default();
            let capacity = Capacity {
                vcpus: 1,
                memory_mib: 128,
                images: BTreeSet::new(),
            };
            let poll = |reports| Poll {
                capacity: Some(capacity.clone()),
                reports,
            };
            let mut send = async |poll| {
                polls
                    .exchange(
                        state.clone(),
                        subject,
                        Request::MicroVmV1 { poll },
                        || Ok(()),
                        |_, _| {},
                    )
                    .await
            };
            send(poll(vec![])).await.unwrap();
            entered.notified().await;
            let mut both = async || {
                let mut seen = BTreeSet::new();
                while seen.len() < 2 {
                    seen.insert(offers.recv().await.unwrap());
                }
            };
            both().await;

            let pending = poll(vec![report]);
            let mut retry = StartupRetry::default();
            let (outcome, advertised) = tokio::join!(
                timeout(
                    DEADLINE + Duration::from_secs(2),
                    poll_with_startup(pending.clone(), &[], &mut retry, &mut send),
                ),
                timeout(Duration::from_secs(2), both()),
            );
            let outcome = outcome.expect("the queued report exceeded one turn deadline");
            assert!(matches!(outcome, Err(Failure::Network)));
            assert_eq!(committed.get(), 0);
            advertised.expect("the healthy controls were kept waiting for the offer");

            elected.set(true);
            if leader_refuses_measurements {
                // A worker can take longer than the initial backoff to start its next turn.
                tokio::time::sleep(Duration::from_millis(1250)).await;
            }
            let ((leases, ()), measured) = timeout(
                Duration::from_secs(2),
                poll_with_startup(pending, &[], &mut retry, send),
            )
            .await
            .expect("the leader never received the report on the second turn")
            .unwrap();
            assert_eq!(leases.at, 3);
            assert_ne!(measured, leader_refuses_measurements);
            assert_eq!(committed.get(), 1);
        };

        timeout(DEADLINE + Duration::from_secs(6), async {
            tokio::select! {
                () = worker => {},
                () = hung_control => unreachable!(),
                () = serve(&successor, 0) => unreachable!(),
                () = serve(&follower, 1) => unreachable!(),
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_report_waits_for_the_leaders_previous_poll() {
        use crate::node_enrolment::control::renewal_tests::heartbeat_tls;
        use tokio::{net::TcpListener, sync::Notify};

        let fixture = heartbeat_tls().await;
        let follower = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let subject = fixture.issued.subject;
        let directory = private_scratch();
        let state = MemberState::enrolled_fixture(
            directory.path(),
            &fixture.key,
            fixture.issued,
            &fixture.checkpoint,
            vec![
                follower.local_addr().unwrap(),
                fixture.listener.local_addr().unwrap(),
            ],
        );
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let acceptor = fixture.acceptor;
        let reply = |at| Reply::MicroVmV1 {
            leases: Leases {
                at,
                leases: vec![],
                agents: vec![],
            },
        };
        let read = async |listener: &TcpListener| {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.unwrap();
            let Request::MicroVmV1 { poll } = read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a worker poll");
            };
            (stream, poll)
        };
        let leader = async {
            let (mut stream, poll) = read(&fixture.listener).await;
            assert!(poll.reports.is_empty());
            entered.notify_one();
            release.notified().await;
            write_frame(&mut stream, &reply(1), REPLY_BYTES)
                .await
                .unwrap();
            let (mut stream, poll) = read(&fixture.listener).await;
            assert_eq!(poll.reports.len(), 1);
            write_frame(&mut stream, &reply(3), REPLY_BYTES)
                .await
                .unwrap();
        };
        let follows = async {
            let (mut stream, poll) = read(&follower).await;
            assert!(poll.reports.is_empty());
            entered.notified().await;
            write_frame(&mut stream, &reply(2), REPLY_BYTES)
                .await
                .unwrap();
            let (mut stream, poll) = read(&follower).await;
            assert_eq!(poll.reports.len(), 1);
            write_frame(
                &mut stream,
                &Reply::Rejected {
                    code: ErrorCode::Unavailable,
                },
                REPLY_BYTES,
            )
            .await
            .unwrap();
        };
        let worker = async {
            let mut polls = Polls::default();
            let request = |reports| Request::MicroVmV1 {
                poll: Poll {
                    capacity: None,
                    reports,
                },
            };
            let offer = polls
                .exchange(
                    state.clone(),
                    subject,
                    request(vec![]),
                    || Ok(()),
                    |_, _| {},
                )
                .await
                .unwrap();
            assert_eq!(offer.0.at, 2);
            let report = Report {
                project: ProjectScope {
                    organisation_id: Uuid::new_v4(),
                    project_id: Uuid::new_v4(),
                },
                request_id: Uuid::new_v4(),
                generation: 1,
                lease_id: Uuid::new_v4(),
                outcome: LeaseOutcome::Ready,
                report_id: Some(Uuid::new_v4()),
                startup_millis: None,
                admitted_at: None,
            };
            let reporting =
                polls.exchange(state, subject, request(vec![report]), || Ok(()), |_, _| {});
            tokio::pin!(reporting);
            assert!(futures_util::poll!(&mut reporting).is_pending());
            release.notify_one();
            assert_eq!(
                reporting
                    .await
                    .expect("the leader never received the report")
                    .0
                    .at,
                3
            );
        };
        tokio::time::timeout(DEADLINE, async {
            tokio::join!(worker, leader, follows);
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_ready_poll_retries_without_its_measurement_then_offers_it_again() {
        use tokio::time::advance;

        let report = Report {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            },
            request_id: Uuid::from_u128(3),
            generation: 1,
            lease_id: Uuid::from_u128(4),
            outcome: LeaseOutcome::Ready,
            report_id: None,
            startup_millis: Some(412),
            admitted_at: Some(10),
        };
        let pending = Report {
            request_id: Uuid::from_u128(5),
            lease_id: Uuid::from_u128(6),
            ..report
        };
        let plain = Report {
            startup_millis: None,
            admitted_at: None,
            ..report
        };
        let poll = Poll {
            capacity: None,
            reports: vec![report],
        };
        let reply = || Leases {
            at: 11,
            leases: vec![],
            agents: vec![],
        };
        let mut retry = StartupRetry::default();
        let mut sent = Vec::new();

        let failed =
            poll_with_startup::<Leases>(poll.clone(), &[pending], &mut retry, async |poll| {
                sent.push(poll.reports);
                Err(Failure::Network)
            })
            .await;
        assert!(matches!(failed, Err(Failure::Network)));
        assert_eq!(sent, [vec![report, pending], vec![plain]]);
        assert!(retry.due());
        sent.clear();

        let (_, accepted) = poll_with_startup(poll.clone(), &[pending], &mut retry, async |poll| {
            sent.push(poll.reports);
            if sent.len() == 1 {
                Err(Failure::Api(ErrorCode::InvalidRequest))
            } else {
                Ok(reply())
            }
        })
        .await
        .unwrap();
        assert!(!accepted);
        assert_eq!(sent, [vec![report, pending], vec![plain]]);
        assert!(!retry.due());
        let old_wire = serde_json::to_value(plain).unwrap();
        assert!(old_wire.get("startupMillis").is_none());
        assert!(old_wire.get("admittedAt").is_none());
        sent.clear();

        advance(Duration::from_millis(999)).await;
        let ordinary = Poll {
            capacity: None,
            reports: vec![],
        };
        let (_, accepted) = poll_with_startup(
            ordinary.clone(),
            &[report, pending],
            &mut retry,
            async |poll| {
                sent.push(poll.reports);
                Ok(reply())
            },
        )
        .await
        .unwrap();
        assert!(!accepted);
        assert_eq!(sent, [vec![]]);
        sent.clear();

        advance(Duration::from_millis(1)).await;
        let (_, accepted) =
            poll_with_startup(ordinary, &[report, pending], &mut retry, async |poll| {
                sent.push(poll.reports);
                Ok(reply())
            })
            .await
            .unwrap();
        assert!(accepted);
        assert_eq!(sent, [vec![report, pending]]);
        assert!(retry.due());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_start_time_is_offered_less_and_less_often() {
        let mut retry = StartupRetry::default();
        for seconds in [1, 2, 4, 8, 16, 32, 60, 60] {
            retry.later();
            tokio::time::advance(Duration::from_secs(seconds) - Duration::from_millis(1)).await;
            assert!(!retry.due(), "before {seconds} s");
            tokio::time::advance(Duration::from_millis(1)).await;
            assert!(retry.due(), "after {seconds} s");
        }
    }
}
