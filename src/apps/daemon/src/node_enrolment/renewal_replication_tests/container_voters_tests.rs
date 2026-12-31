//! A running container's lease while its cluster goes from one voter to three
//! and back to one, over real stores and the real renewal listener.

use super::{
    super::renewal_tests::{
        fixture_node,
        project_endpoint_tests::{
            MESH_KEY, attest_host, container_host, container_inventory, fixture_service,
            offer_service,
        },
    },
    *,
};
use crate::{
    node_enrolment::{
        first_placement,
        member::{
            self, HeartbeatWorker,
            host_trust::{Identity, Pin},
        },
    },
    remote_placement::submit_at,
};
use canaveral_supervisor::{
    self as ss, BootClock, ClockOrigin, Request as LeaseRequest,
    renewal::{Execution, LeaseDuration, LogId, RenewalGrant, Roster, VerifiedEnvelope},
};
use canaveral_vm::{
    Architecture, Boot, BootDisk, Driver, Network, SupervisorToken, VmSpec, VmState,
    testing::MemoryDriver,
};
use canaverald::{
    ControlMembershipRequest, MembershipRefusal,
    control_membership::{self, ServicesAtRisk},
    control_renewal::{AuthorityEpoch, HostRenewalTrust, roster_from_verified_checkpoint},
};

const EPOCH: AuthorityEpoch = AuthorityEpoch::BOOTSTRAP;
const PATIENCE: Duration = Duration::from_secs(45);

/// A clock query can briefly return no value. A sample is only a way to
/// observe the lease timeline, whose progress is asserted separately.
async fn sample_clock(clock: &BootClock) -> (Uuid, ss::Instant) {
    tokio::time::timeout(PATIENCE, async {
        loop {
            if let Some(sample) = clock.sample_non_decreasing() {
                return sample;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("no native boot clock sample")
}

/// A container and its host's half of the lease, as the container worker holds
/// them. The memory driver stands in for the container runtime. `member` is
/// the daemon's, and `executor` is what a separate account may use of it.
struct Container<'a> {
    directory: &'a Path,
    key: &'a KeyPair,
    features: BTreeSet<String>,
    /// When it last reported. Control takes only a newer report.
    reported_at: u64,
    member: MemberState,
    executor: Identity,
    contact: Result<(), String>,
    trust: HostRenewalTrust,
    clock: BootClock,
    elapsed: u64,
    worker: HeartbeatWorker,
    driver: Arc<MemoryDriver>,
    binding: ss::DriverBinding<'a, MemoryDriver, ss::FileStore>,
}

impl Container<'_> {
    fn advance_to(&mut self, now: u64) {
        self.driver
            .advance(Duration::from_nanos(now - self.elapsed));
        self.elapsed = now;
        self.binding.dispatch(ss::Event::Tick);
    }

    fn state(&self) -> VmState {
        self.binding.report().inventory.state()
    }

    /// When the container stops unless a voter renews it.
    fn due(&self) -> u64 {
        let report = self.binding.report();
        assert_eq!(report.inventory.state(), VmState::Running);
        report.inventory.armed().unwrap().deadline.due.0
    }

    async fn heartbeat(&mut self) -> Heartbeat {
        self.advance_to(sample_clock(&self.clock).await.1.0);
        self.binding.renewal_client().record_request(None).unwrap()
    }

    /// Reads the voters again, as the member loop does every report interval.
    async fn refresh(&mut self) {
        self.reported_at += 1;
        let inventory = NodeInventory {
            features: self.features.clone(),
            reported_at: self.reported_at,
            ..container_inventory()
        };
        self.contact = member::report_once(&mut self.member, self.directory, self.key, inventory)
            .await
            .map_err(|error| error.to_string());
    }

    /// Reports until control accepts it. It takes one report in five seconds.
    async fn report(&mut self) {
        tokio::time::timeout(PATIENCE, async {
            self.refresh().await;
            while self.contact.is_err() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                self.refresh().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("seed {SEED}: control took no report: {:?}", self.contact));
    }

    /// Reports as the daemon does, until control knows that the executor of
    /// `host` serves its volumes.
    async fn report_volumes(&mut self, store: &SqliteStore, host: Uuid) {
        let (observed, _latest) = tokio::sync::watch::channel(self.member.clone());
        // Control refuses a report soon after the last one.
        let (early, soon) = tokio::sync::watch::channel(());
        early.send(()).unwrap();
        let reporting = member::report_inventory(
            &mut self.member,
            self.directory,
            self.key,
            0,
            true,
            observed,
            soon,
        );
        let known = async {
            loop {
                let node = fixture_node(store, host).await;
                if node.inventory.features.contains(EXECUTOR_VOLUMES_FEATURE) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(PATIENCE, async {
            tokio::select! {
                () = reporting => unreachable!("the reports ended"),
                () = known => {}
            }
        })
        .await
        .expect("control does not know who serves the volumes");
    }

    /// Follows the voters to `position`. That alone never moves the deadline.
    async fn follow(&mut self, position: u64) {
        let due = self.due();
        tokio::time::timeout(PATIENCE, async {
            while self.trust.configuration().roster.id.index < position {
                self.refresh().await;
                let member = self.executor.member().unwrap();
                match member.follow_voters(&mut self.trust, |previous, next| {
                    self.binding.activate_renewal_configuration(previous, next)
                }) {
                    Some(followed) => followed.unwrap(),
                    None => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "seed {SEED}: the host did not reach voters {position}: {:?}",
                self.contact
            )
        });
        assert_eq!(self.due(), due);
    }

    /// Renews through whichever voter answers, until the deadline moves.
    async fn renew(&mut self, step: &str) {
        let due = self.due();
        tokio::time::timeout(PATIENCE, async {
            loop {
                let heartbeat = self.heartbeat().await;
                let reply = member::submit_heartbeat(
                    &self.executor.member().unwrap(),
                    self.key,
                    heartbeat,
                    Some(&self.clock),
                    &mut self.worker,
                )
                .await;
                if let Some(reply) = reply {
                    let renewed = self.binding.dispatch(ss::Event::Renewal(&reply));
                    assert!(
                        matches!(renewed.outcome, Some(ss::Outcome::Accepted(_))),
                        "{step}: {:?}",
                        renewed.outcome
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                self.refresh().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("seed {SEED}: no voter renewed the container: {step}"));
        assert!(self.due() > due, "{step}");
    }

    /// Keep moving the real lease past the deadline set before an outage.
    async fn renew_past_original_deadline(&mut self, step: &str) {
        let original = self.due();
        let until = sample_clock(&self.clock).await.1.0 + LEASE_DURATION_NS + 1_000_000_000;
        while sample_clock(&self.clock).await.1.0 < until {
            self.renew(step).await;
            tokio::time::sleep(Duration::from_secs(8)).await;
        }
        self.renew(step).await;
        assert!(self.due() > original);
        assert_eq!(self.state(), VmState::Running);
    }

    /// Reads what the host needs for its running container. Only a voter with
    /// a quorum may answer, and one that cannot is not waited for.
    async fn read(&self, work: PermanentWork, step: &str) {
        for (name, answer, took) in self.answers(work).await {
            if let Err(error) = answer {
                panic!("{step}: {name}: {error}");
            }
            // A connection to a voter that hangs is given up after 4 seconds.
            assert!(took < Duration::from_secs(4), "{step}: {name}: {took:?}");
        }
    }

    /// The voter that stays may not know the authority of the certificate any
    /// more. That is no refusal, so the host keeps what it has. A voter that
    /// hangs up on a read of readable names is asked again without them, and
    /// the mesh says that it could not complete TLS with one that hangs.
    async fn read_or_wait(&self, work: PermanentWork, step: &str) {
        for (name, answer, _) in self.answers(work).await {
            let waits = match &answer {
                Ok(())
                | Err(
                    Failure::Network
                    | Failure::Api(ErrorCode::Unavailable)
                    | Failure::Local(placement::NAMES_UNANSWERED),
                ) => true,
                Err(error) => {
                    member::control_contact_condition(error) == Some("control_tls_incomplete")
                }
            };
            assert!(waits, "{step}: {name}: {answer:?}");
        }
    }

    async fn answers(
        &self,
        work: PermanentWork,
    ) -> Vec<(&'static str, Result<(), Failure>, Duration)> {
        let member = self.executor.member().unwrap();
        let nonce = Uuid::new_v4();
        let requests = [
            (
                "fences",
                placement::Request::FenceFloor {
                    nonce,
                    executions: vec![Uuid::from_u128(98)],
                },
            ),
            (
                "networks",
                placement::Request::NetworkSync {
                    nonce,
                    change: None,
                    member: None,
                },
            ),
            (
                "names",
                placement::Request::ProjectEndpointsV2 {
                    nonce,
                    consumer: work,
                },
            ),
        ];
        let mut answers = vec![];
        for (name, request) in requests {
            let started = std::time::Instant::now();
            let (probe, _unused) = mesh::probe_channel();
            let reply = member::contact_placement(&member, self.key, request, probe).await;
            let answer = reply.map(|reply| {
                assert!(matches!(
                    reply,
                    placement::Reply::FenceFloor { .. }
                        | placement::Reply::NetworkSync { .. }
                        | placement::Reply::ProjectEndpointsV2 { .. }
                ));
            });
            answers.push((name, answer, started.elapsed()));
        }
        let request = mesh::Request {
            nonce,
            public_key: MESH_KEY,
            endpoint: "192.0.2.33:51820".parse().unwrap(),
            publish_new_key: false,
            previous_public: None,
            floor: None,
            applied: None,
        };
        let started = std::time::Instant::now();
        let plan = member::contact_mesh(&member, self.key, request).await;
        answers.push(("network plan", plan.map(drop), started.elapsed()));
        answers
    }

    /// Asks for the first lease of `work`, as the worker does for a container
    /// that it was offered. Answers who granted it.
    async fn start(&self, work: PermanentWork, host: SubjectId, step: &str) -> Uuid {
        let member = self.executor.member().unwrap();
        let roster = self.trust.configuration().roster;
        let (spec, images) = fixture_service("api");
        let (boot, now) = sample_clock(&self.clock).await;
        let claim = || first_placement::Claim {
            nonce: Uuid::new_v4(),
            work,
            launch: container_launch_digest(&spec, &images),
            heartbeat: Heartbeat {
                execution: Execution {
                    target: ss::Target {
                        installation: host.installation_id,
                        host: host.node_id,
                        workload: permanent_assignment(work.object, work.replica),
                    },
                    placement: ss::Placement {
                        epoch: EPOCH.get(),
                        incarnation: host.incarnation,
                        generation: work.generation(),
                    },
                    generation: Uuid::from_u128(100),
                },
                request: LeaseRequest {
                    origin: ClockOrigin {
                        boot,
                        supervisor: 1,
                    },
                    challenge: 1,
                    sent: now,
                },
                policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
                term_floor: roster.id.term,
            },
            retry: false,
        };
        let mut last = None;
        let granted = tokio::time::timeout(PATIENCE, async {
            loop {
                let claim = Box::new(claim());
                let request = placement::Request::Authorize { claim };
                let (probe, _unused) = mesh::probe_channel();
                match member::contact_placement(&member, self.key, request, probe).await {
                    Ok(placement::Reply::Authority { grant }) => break grant,
                    Ok(_) => panic!("{step}: another reply"),
                    Err(error) => last = Some(error.to_string()),
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("seed {SEED}: no voter starts a container: {step}: {last:?}"));
        granted.issuer().unwrap()
    }

    /// What the voter at `endpoint` alone answers to requests that change
    /// what a container has, and whether it logs that its store failed.
    async fn change(
        &self,
        work: PermanentWork,
        endpoint: SocketAddr,
    ) -> (Vec<(&'static str, Result<(), Failure>)>, bool) {
        let member = self.executor.member().unwrap().only_at(endpoint);
        let nonce = Uuid::new_v4();
        let Collection::Permanent { project, .. } = work.object.collection else {
            panic!("a service belongs to a project");
        };
        let requests = [
            ("offers", placement::Request::Poll { nonce, after: None }),
            (
                "report",
                placement::Request::Report {
                    nonce,
                    progress: RemoteProgress {
                        work,
                        sequence: 1,
                        result: RemoteResult::Accepted,
                    },
                },
            ),
            (
                "volumes",
                placement::Request::Volume {
                    nonce,
                    organisation_id: project.organisation_id,
                    action: Box::new(canaverald::member_volumes::Request::Next { after: None }),
                },
            ),
            (
                "networks",
                placement::Request::NetworkSync {
                    nonce,
                    change: Some(placement::NetworkChange::Cleanup {
                        project,
                        generation: work.generation(),
                        retirement: None,
                    }),
                    member: None,
                },
            ),
        ];
        let (subscriber, log) = mesh::tests::condition_log();
        let _log = tracing::subscriber::set_default(subscriber);
        let mut answers = vec![];
        for (name, request) in requests {
            let (probe, _unused) = mesh::probe_channel();
            let reply = member::contact_placement(&member, self.key, request, probe).await;
            answers.push((name, reply.map(drop)));
        }
        let failed = log
            .events()
            .iter()
            .any(|(_, condition)| condition == "control_store_unavailable");
        (answers, failed)
    }

    /// One voter's own final answer to this container.
    async fn ask(&mut self, voter: &TestVoter, endpoint: SocketAddr) -> Reply {
        let heartbeat = self.heartbeat().await;
        let (_, certificate) = self.member.pins();
        let client = (self.key, certificate.unwrap());
        let mut attempt = None;
        loop {
            let mut stream = connect_heartbeat(endpoint, &voter.ca.certificate, client).await;
            send_heartbeat(&mut stream, heartbeat, attempt).await;
            let reply = tokio::time::timeout(DEADLINE, read_frame(&mut stream, REPLY_LIMIT))
                .await
                .unwrap()
                .unwrap();
            match reply {
                Reply::RenewalReady { term } => {
                    attempt = Some(renewal::Attempt::new(term, attempt.is_some()));
                }
                Reply::RenewalRefused {
                    reason: renewal::Refused::Busy,
                    ..
                } => tokio::time::sleep(Duration::from_millis(100)).await,
                reply => return reply,
            }
        }
    }
}

fn voter_options(
    options: ReplicationOptions,
    voter: &TestVoter,
    feature: OrdinaryRenewal,
) -> ReplicationOptions {
    let key = key_from_base64(&voter.ca.private_key).unwrap();
    ReplicationOptions {
        gate: Arc::new(ControlRenewalGate::new(feature, EPOCH).with_seal_key(Arc::new(key))),
        ..options
    }
}

/// A grant that `voter` signs for `heartbeat` without asking anyone, checked
/// against `roster` as a host would.
fn rogue_grant(
    voter: &TestVoter,
    heartbeat: Heartbeat,
    roster: &Roster,
) -> Option<VerifiedEnvelope> {
    let bytes = Message::Grant(RenewalGrant {
        heartbeat,
        issuer: voter.subject.node_id,
        renewal: LogId {
            term: heartbeat.term_floor + 100,
            index: heartbeat.policy.roster.index + 100,
            leader: voter.subject.node_id,
        },
        required_revocation: 0,
    })
    .encode()
    .unwrap();
    let signature = key_from_base64(&voter.ca.private_key)
        .unwrap()
        .sign(&Message::signing_bytes(&bytes))
        .unwrap();
    VerifiedEnvelope::verify(&bytes, &signature, roster).ok()
}

/// Asks control for `change` as an operator does, up to its intent. A busy
/// machine can hold up the leader for longer than its lease, and it then has
/// no quorum for a moment.
async fn request(
    store: &SqliteStore,
    sequence: u128,
    change: MembershipChange,
) -> Result<serde_json::Value, MembershipRefusal> {
    let id = Uuid::from_u128(sequence);
    tokio::time::timeout(PATIENCE, async {
        loop {
            let expected_revision = store.view().await.unwrap().committed.revision.unwrap();
            let request = ControlMembershipRequest::Prepare {
                expected_revision,
                change: change.clone(),
            };
            let answer =
                control_membership::execute(
                    store,
                    id,
                    request,
                    None,
                    async |_| Ok(BTreeMap::new()),
                );
            match answer.await {
                Err(refused)
                    if matches!(
                        refused.code,
                        ErrorCode::ControlQuorumUnavailable
                            | ErrorCode::ControlLeaderRequired
                            | ErrorCode::Unavailable
                    ) =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                answer => return answer,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("seed {SEED}: no quorum for change {sequence}"))
}

/// Asks for `change`, after which machines could not find `voter`.
async fn refuse_unknown_address(
    store: &SqliteStore,
    sequence: u128,
    change: MembershipChange,
    voter: &TestVoter,
) {
    let refused = request(store, sequence, change).await;
    let refused = refused.expect_err("machines cannot find this voter");
    assert_eq!(refused.code, ErrorCode::ParentNotEmpty);
    let node = fixture_node(store, voter.subject.node_id).await;
    let machine = format!("{} ({})", node.name, node.id);
    assert_eq!(refused.services, Some(ServicesAtRisk::NoAddress(machine)));
}

/// One voter becomes three, the first leader is cut off, and the cluster goes
/// back to one voter without it. The container keeps running through all of it
/// on leases from the current voters. The cut-off and removed voters can
/// neither renew it nor stop it, and it ends with its last lease.
#[test]
fn container_lease_follows_one_voter_to_three_and_back() {
    tests::run_large_fixture(|| container_lease_through_voter_changes(OrdinaryRenewal::LeaseAware));
}

#[test]
fn automatic_container_lease_survives_follower_and_leader_outages() {
    tests::run_large_fixture(|| container_lease_through_voter_changes(OrdinaryRenewal::Automatic));
}

async fn container_lease_through_voter_changes(feature: OrdinaryRenewal) {
    let automatic = feature == OrdinaryRenewal::Automatic;
    let _cluster = CLUSTER.lock().await;
    let network = MemoryNetwork::new(SEED, Arc::new(TokioClock));
    let mut voters = Vec::new();
    for id in 78..=80 {
        voters.push(TestVoter::new(id, tempfile::tempdir().unwrap()).await);
    }
    let endpoints = voters.iter().map(TestVoter::address).collect::<Vec<_>>();
    let ids = voters
        .iter()
        .map(|voter| voter.subject.node_id)
        .collect::<Vec<_>>();
    let mut options = Vec::new();
    for voter in &voters {
        let base = voter.options(&network, &voters[0], feature).await;
        options.push(voter_options(base, voter, feature));
    }
    let mut options = options.into_iter();
    let first = voters[0].subject;
    let mut stores = vec![Arc::new(
        SqliteStore::create_replicated(
            voters[0].path(),
            OpenOptions {
                installation_id: Some(first.installation_id),
                node_id: Some(first.node_id),
            },
            options.next().unwrap(),
        )
        .await
        .unwrap(),
    )];
    let operator = tests::bootstrap_operator(&stores[0], voters[0].directory.path()).await;
    tests::setup_write(
        stores[0].as_ref(),
        None,
        Actor::Node(first.actor()),
        Mutation::PublishControlCa {
            node: first.actor(),
            ca: voters[0].ca.certificate.clone(),
            enrolment_public_key: Some(public_key(&voters[0].leaf_key)),
        },
        operation(105),
    )
    .await;
    let mut servers = vec![voters[0].serve_with(stores[0].clone(), feature)];

    let time = PlacementTime {
        boot: Uuid::from_u128(94),
        elapsed_nanos: 1,
    };
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let (key, issued) = container_host(
        &stores[0],
        operator,
        first.actor(),
        (endpoints[0], &voters[0].ca.certificate),
        &[(project, "Shop")],
        time,
    )
    .await;
    // The second one starts later, under other voters.
    let mut offered = Vec::new();
    for (id, name) in [(96, "web"), (99, "api")] {
        let service = Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(id),
        };
        let work = offer_service(
            &stores[0],
            operator,
            first.actor(),
            &issued,
            time,
            service,
            name,
        )
        .await;
        let accepted = RemotePlacement::Report {
            enrolment_key: public_key(&key),
            progress: RemoteProgress {
                work,
                sequence: 1,
                result: RemoteResult::Accepted,
            },
        };
        submit_at(&stores[0], true, first.actor(), accepted, None, time)
            .await
            .unwrap();
        offered.push(work);
    }
    let (work, later) = (offered[0], offered[1]);

    // Start the container under the only voter, as the worker does.
    let checkpoint = control_proof::current(&stores[0]).await.unwrap();
    let trust = HostRenewalTrust::from_verified_checkpoint(&checkpoint, EPOCH).unwrap();
    let applied = ss::AppliedPlacement {
        target: ss::Target {
            installation: first.installation_id,
            host: issued.subject.node_id,
            workload: permanent_assignment(work.object, work.replica),
        },
        placement: ss::Placement {
            epoch: EPOCH.get(),
            incarnation: issued.subject.incarnation,
            generation: work.generation(),
        },
    };
    let host = tempfile::tempdir().unwrap();
    let state = host.path().join("state");
    crate::private_file::private_state_dir(&state).unwrap();
    let member = MemberState::enrolled_fixture(
        &state,
        &key,
        issued.clone(),
        &checkpoint,
        vec![endpoints[0]],
    );
    let queue = host.path().join("queue");
    crate::private_file::private_state_dir(&queue).unwrap();
    let account = rustix::process::geteuid().as_raw();
    Pin::accept(&state, account)
        .unwrap()
        .store(&queue, &state, account, false)
        .unwrap();
    let owner = SupervisorToken::issue();
    let mut authority = ss::FileStore::new(host.path().join("authority"));
    authority
        .provision(
            ss::FirstPlacement::from_verified_new_placement(applied, owner)
                .with_renewal_configuration(trust.configuration())
                .unwrap(),
        )
        .unwrap();
    let clock = BootClock::open().unwrap();
    let (boot, now) = sample_clock(&clock).await;
    let driver = Arc::new(MemoryDriver::new(first.installation_id));
    driver.advance(Duration::from_nanos(now.0));
    let prepared = driver
        .for_supervisor(&owner)
        .prepare(
            applied.target.workload,
            &VmSpec {
                architecture: Architecture::Aarch64,
                vcpus: 1,
                memory_mib: 512,
                disk: BootDisk {
                    base: "base.img".into(),
                    sha256: [1; 32],
                },
                boot: Boot::Efi,
                network: Network::Isolated,
                serial_log: false,
                agent_channel: true,
                additional_devices: vec![],
            },
        )
        .unwrap();
    let mut binding = ss::DriverBinding::recover(
        driver.clone(),
        &mut authority,
        prepared.instance,
        ss::Config {
            target: applied.target,
            boot,
            timing: ss::Timing::new(ss::TimingLimits {
                fast_rate_ppm: 1_001_000,
                max_duration_ns: LEASE_DURATION_NS,
                initiation_real_ns: 500_000_000,
                completion_host_ns: 8_000_000_000,
                lost_host_ns: 250_000_000,
                timer_quantum_ns: 25_000_000,
            })
            .unwrap(),
            protected: true,
            has_other_node: true,
        },
        Duration::from_secs(8),
    )
    .unwrap();
    binding
        .apply_renewal_configuration(Some(trust.configuration()))
        .unwrap();
    let (reserved, heartbeat) = binding
        .reserve_start_generation(Some(Uuid::from_u128(97)))
        .unwrap();
    let (spec, images) = fixture_service("web");
    let claim = first_placement::Claim {
        nonce: Uuid::new_v4(),
        work,
        launch: container_launch_digest(&spec, &images),
        heartbeat,
        retry: false,
    };
    let grant = first_placement::issue(
        &stores[0],
        &checkpoint,
        issued.subject,
        (&voters[0].ca.certificate, &voters[0].ca.private_key),
        &Arc::new(renewal::Lane::for_integration_test(feature)),
        claim,
    )
    .await
    .unwrap();
    grant
        .verify(claim, issued.subject, first.actor(), &checkpoint)
        .unwrap();
    let (_, _, signed) = grant.vm_start_wire().unwrap();
    let roster = roster_from_verified_checkpoint(&checkpoint, EPOCH).unwrap();
    let started = binding.start_reserved(
        reserved,
        VerifiedEnvelope::verify(&signed.envelope, &signed.signature, &roster).unwrap(),
        applied,
        ss::Admission {
            target: applied.target,
            placement: applied.placement,
            admitted: true,
            required_revocation: 0,
            applied_revocation: 0,
        },
    );
    assert_eq!(
        started.report.inventory.state(),
        VmState::Running,
        "{:?}",
        started.outcome
    );
    let mut container = Container {
        directory: &state,
        key: &key,
        features: BTreeSet::new(),
        reported_at: container_inventory().reported_at,
        member,
        executor: Identity::pinned(state.clone(), account, &queue),
        contact: Ok(()),
        trust,
        clock,
        elapsed: now.0,
        worker: HeartbeatWorker::default(),
        driver,
        binding,
    };
    let first_due = container.due();
    container.renew("under the only voter").await;
    container.read(work, "under the only voter").await;

    // One voter becomes three. The last one joins without an address, and
    // without one it gets no vote.
    let identities: Vec<_> = voters.iter().map(|voter| voter.peer().identity).collect();
    let announce = |index: usize, enrolment| MembershipChange::UpdateEndpoints {
        identity: identities[index],
        endpoints: ControlEndpoints {
            replication: vec![],
            enrolment,
            api: Some(endpoints[index]),
        },
        leaf_spki: None,
    };
    let all_vote = MembershipChange::Transition {
        voters: voters.iter().map(|voter| voter.subject.node_id).collect(),
        departing: BTreeMap::new(),
    };
    for (index, voter) in voters.iter().enumerate().skip(1) {
        enrol_voter(&stores[0], operator, &voters[0], voter, index as u128).await;
        let change = MembershipChange::AddLearner {
            peer: voter.peer(),
            ca: voter.ca.certificate.clone(),
            endpoints: match index {
                1 => vec![endpoints[index]],
                _ => vec![],
            },
            leaf_spki: Some(voter.leaf_key.subject_public_key_info()),
        };
        if index == 1 {
            // The host's first software would lose the container.
            let refused = request(&stores[0], 201, change.clone()).await;
            let refused = refused.expect_err("the host cannot follow this");
            assert_eq!(refused.code, ErrorCode::ParentNotEmpty);
            let node = fixture_node(&stores[0], issued.subject.node_id).await;
            let machine = format!("{} ({})", node.name, node.id);
            assert_eq!(
                refused.services,
                Some(ServicesAtRisk::EarlierVersion(machine))
            );
            container.features = [canaverald::CONTROL_CHANGE_FEATURE.to_owned()].into();
            container.report().await;
            let accepted = request(&stores[0], 201, change.clone()).await;
            assert!(accepted.is_ok(), "{:?}", accepted.err().map(|e| e.code));
        }
        commit_membership(&stores[0], change, 200 + index as u128, &voters).await;
        if index == 2 {
            refuse_unknown_address(&stores[0], 220, all_vote.clone(), voter).await;
        }
        let change = announce(index, vec![endpoints[index]]);
        commit_membership(&stores[0], change, 210 + index as u128, &voters).await;
    }
    for (voter, options) in voters[1..].iter().zip(options) {
        let marker = StoreMarker {
            installation_id: voter.subject.installation_id,
            node_id: voter.subject.node_id,
            epoch: EPOCH.get(),
        };
        stores.push(Arc::new(
            SqliteStore::create_replicated_learner(voter.path(), marker, options)
                .await
                .unwrap(),
        ));
    }
    for (voter, store) in voters.iter_mut().zip(&stores).skip(1) {
        servers.push(voter.serve_with(store.clone(), feature));
    }
    let learners = control_proof::current(&stores[0]).await.unwrap();
    wait_applied(&stores, learners.position.index).await;
    if automatic {
        commit_membership(
            &stores[0],
            MembershipChange::Transition {
                voters: ids[..2].iter().copied().collect(),
                departing: BTreeMap::new(),
            },
            219,
            &voters,
        )
        .await;
        let checkpoint = control_proof::current(&stores[0]).await.unwrap();
        container.follow(checkpoint.position.index).await;
        container.renew("under two voters").await;
    }
    commit_membership(&stores[0], all_vote, 220, &voters).await;

    // The old list no longer renews. That refusal leaves the lease alone.
    let old = elected(&voters, &stores, None).await;
    let due = container.due();
    let refused = container.ask(&voters[old], endpoints[old]).await;
    assert!(
        matches!(
            refused,
            Reply::RenewalRefused {
                reason: renewal::Refused::RenewalMembershipChanged,
                ..
            }
        ),
        "{}",
        renewal_reply_summary(&refused)
    );
    assert_eq!(container.due(), due);
    let three = control_proof::current(&stores[old]).await.unwrap();
    container.follow(three.position.index).await;
    container.renew("under three voters").await;
    container.read(work, "under three voters").await;
    // A voter keeps an address while the container runs.
    refuse_unknown_address(&stores[old], 221, announce(1, vec![]), &voters[1]).await;
    // Only the leader answers what changes a container. Another voter works as
    // it should, so it logs no fault.
    for index in (0..voters.len()).filter(|index| *index != old) {
        let (answers, failed) = container.change(work, endpoints[index]).await;
        for (name, answer) in answers {
            assert!(
                matches!(answer, Err(Failure::Api(ErrorCode::Unavailable))),
                "{name}: {answer:?}"
            );
        }
        assert!(!failed);
    }
    // The leader looks into each of them, once it has its lease.
    tokio::time::timeout(PATIENCE, async {
        let refused = |answer: &Result<(), Failure>| {
            matches!(answer, Err(Failure::Api(ErrorCode::Unavailable)))
        };
        loop {
            let (answers, _) = container.change(work, endpoints[old]).await;
            if !answers.iter().any(|(_, answer)| refused(answer)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the leader takes changes beside other voters");

    // Keep an offered copy on its earlier settings through a replicated edit
    // and the election that follows. The next leader still starts its permit.
    let execution = |replica| Query {
        actor: Actor::Node(voters[old].subject.actor()),
        at: crate::node_enrolment::now(),
        kind: QueryKind::PermanentExecution {
            object: later.object,
            replica,
        },
    };
    let View::PermanentExecution(before) =
        stores[old].read(execution(0)).await.unwrap().unwrap().value
    else {
        panic!("no execution for the offered service");
    };
    let edit = |patch| Mutation::EditPermanent {
        object: later.object,
        manager: PermanentManager::Direct,
        patch,
    };
    let scaled = tests::setup_write(
        &stores[old],
        Some(before.resource.version),
        operator,
        edit(serde_json::json!({"workload": {"config": {"replicas": 2}}})),
        operation(222),
    )
    .await;
    let Applied::Resource(Resource::Permanent(scaled)) = scaled else {
        panic!("the offered service did not scale");
    };
    let edited = tests::setup_write(
        &stores[old],
        Some(scaled.version),
        operator,
        edit(serde_json::json!({"name": "new-api"})),
        operation(223),
    )
    .await;
    let Applied::Resource(Resource::Permanent(edited)) = edited else {
        panic!("the service edit was not committed");
    };
    let position = stores[old].health().await.unwrap().last_applied.unwrap();
    wait_applied(&stores, position).await;
    for replica in 0..2 {
        let View::PermanentExecution(view) = stores[old]
            .read(execution(replica))
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("no execution after the edit");
        };
        let expected = if replica == 0 {
            later.generation()
        } else {
            edited.generation
        };
        assert_eq!(view.resource.generation, expected);
        assert_eq!(view.permit, (replica == 0).then_some(later.permit));
    }

    if automatic {
        // An unavailable quorum holds mode discovery open. That discovery
        // must never own the serial guard used by admitted grants.
        for index in (0..voters.len()).filter(|&index| index != old) {
            network.cut(ids[old], ids[index], true);
            network.cut(ids[index], ids[old], true);
        }
        {
            let store = &stores[old];
            let term = store.leader_command_authority().await.unwrap().term;
            let lane = Arc::new(renewal::Lane::for_integration_test(feature));
            let grant = renewal::grant(
                store,
                &three,
                container.heartbeat().await,
                (&voters[old].ca.certificate, &voters[old].ca.private_key),
                renewal::Attempt::new(term, false),
                &lane,
            );
            tokio::pin!(grant);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = &mut grant => panic!("the renewal stopped waiting before the guard could be checked"),
            }
            assert!(
                lane.serial_available(),
                "mode discovery took the serial grant lock"
            );
        }
        for index in (0..voters.len()).filter(|&index| index != old) {
            network.cut(ids[old], ids[index], false);
            network.cut(ids[index], ids[old], false);
        }
        let follower = (old + 1) % voters.len();
        for index in (0..voters.len()).filter(|&index| index != follower) {
            network.cut(ids[follower], ids[index], true);
            network.cut(ids[index], ids[follower], true);
        }
        container
            .renew_past_original_deadline("with a follower cut")
            .await;
        for index in (0..voters.len()).filter(|&index| index != follower) {
            network.cut(ids[follower], ids[index], false);
            network.cut(ids[index], ids[follower], false);
        }
        for mode in [OrdinaryRenewal::Disabled, OrdinaryRenewal::Automatic] {
            let (stop, server) = servers.remove(follower);
            stop.send(()).unwrap();
            server.await.unwrap();
            let former = Arc::try_unwrap(stores.remove(follower)).ok().unwrap();
            let marker = former.marker();
            former.shutdown().await.unwrap();
            voters[follower].listener = Some(TcpListener::bind(endpoints[follower]).await.unwrap());
            let options = voters[follower].options(&network, &voters[0], mode).await;
            let store = SqliteStore::open_replicated(
                voters[follower].path(),
                marker,
                voter_options(options, &voters[follower], mode),
            )
            .await
            .unwrap();
            stores.insert(follower, Arc::new(store));
            servers.insert(
                follower,
                voters[follower].serve_with(stores[follower].clone(), mode),
            );
            container
                .renew(if mode == OrdinaryRenewal::Disabled {
                    "after the follower restarts with renewal disabled"
                } else {
                    "after the follower re-enables renewal"
                })
                .await;
        }
    }

    // The leader loses the others. The container renews with its successor.
    for index in (0..voters.len()).filter(|index| *index != old) {
        network.cut(ids[old], ids[index], true);
        network.cut(ids[index], ids[old], true);
    }
    let new = elected(&voters, &stores, Some(old)).await;
    let due = container.due();
    let deposed = container.ask(&voters[old], endpoints[old]).await;
    assert!(!matches!(deposed, Reply::Renewal { .. }));
    assert_eq!(container.due(), due);
    if automatic {
        container
            .renew_past_original_deadline("while the old leader remains cut")
            .await;
    } else {
        container.renew("after a failover").await;
    }
    container.read(work, "after a failover").await;
    // The host still asks the cut-off voter first when that one led.
    let granted = container
        .start(later, issued.subject, "after a failover")
        .await;
    assert_eq!(granted, ids[new]);
    // The new leader places another service on the host by itself.
    let controller = voters[new].subject.actor();
    attest_host(&stores[new], controller, issued.subject.actor(), time).await;
    let service = Object {
        id: Uuid::from_u128(101),
        ..later.object
    };
    let store = &stores[new];
    let late = offer_service(store, operator, controller, &issued, time, service, "late").await;
    assert_eq!(late.node(), issued.subject.actor());

    // The voter that the host asks first now accepts connections and then says
    // nothing. The host does not wait for it to give up.
    let (stop, server) = servers.remove(old);
    stop.send(()).unwrap();
    server.await.unwrap();
    let hanging = TcpListener::bind(endpoints[old]).await.unwrap();
    container.read(work, "beside a voter that hangs").await;
    drop(hanging);
    voters[old].listener = Some(TcpListener::bind(endpoints[old]).await.unwrap());
    servers.insert(old, voters[old].serve_with(stores[old].clone(), feature));

    // Three voters become one. The cut-off voter, which the host asks first,
    // answers that it has no quorum. The other departing voter accepts
    // connections and then says nothing.
    let silent = 3 - old - new;
    let (stop, server) = servers.remove(silent);
    stop.send(()).unwrap();
    server.await.unwrap();
    let hanging = TcpListener::bind(endpoints[silent]).await.unwrap();
    let removed = (0..voters.len())
        .filter(|index| *index != new)
        .collect::<Vec<_>>();
    let change = MembershipChange::Transition {
        voters: [voters[new].subject.node_id].into(),
        departing: removed
            .iter()
            .map(|index| (voters[*index].subject.node_id, DepartingVoter::Remove))
            .collect(),
    };
    commit_membership(&stores[new], change, 230, &voters).await;
    container
        .read_or_wait(work, "before it knows the last voter")
        .await;
    let last = control_proof::current(&stores[new]).await.unwrap();
    container.follow(last.position.index).await;
    container.renew("under the last voter").await;
    container.read(work, "under the last voter").await;
    drop(hanging);
    voters[silent].listener = Some(TcpListener::bind(endpoints[silent]).await.unwrap());
    servers.push(voters[silent].serve_with(stores[silent].clone(), feature));

    let due = container.due();
    let former = roster_from_verified_checkpoint(&three, EPOCH).unwrap();
    let current = roster_from_verified_checkpoint(&last, EPOCH).unwrap();
    for index in removed {
        let voter = &voters[index];
        let reply = container.ask(voter, endpoints[index]).await;
        assert!(!matches!(reply, Reply::Renewal { .. }));
        let mut heartbeat = container.heartbeat().await;
        assert!(rogue_grant(voter, heartbeat, &current).is_none());
        heartbeat.policy = former.policy(LeaseDuration(LEASE_DURATION_NS));
        let grant = rogue_grant(voter, heartbeat, &former).unwrap();
        let refused = container.binding.dispatch(ss::Event::Renewal(&grant));
        assert_eq!(refused.outcome, Some(ss::Outcome::WrongRenewalPolicy));
        assert_eq!(container.due(), due);
    }

    // The fixture is a Linux host, and the daemon reports the real platform.
    if cfg!(target_os = "linux") {
        container
            .report_volumes(&stores[new], issued.subject.node_id)
            .await;
    }

    // It outlives its first lease and ends with its last one.
    container.advance_to(first_due.max(container.elapsed) + 1);
    assert_eq!(container.state(), VmState::Running);
    container.advance_to(due + 1);
    assert_ne!(container.state(), VmState::Running);

    for (stop, server) in servers {
        stop.send(()).unwrap();
        server.await.unwrap();
    }
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn public_dns_settings_reach_the_executor_and_survive_a_control_outage() {
    use crate::node_enrolment::executor::public_dns::ResolverSettings;
    use canaveral_domain::settings::{PUBLIC_DNS_RESOLVERS, SettingsPlace, edit};
    use std::net::Ipv4Addr;

    let _cluster = CLUSTER.lock().await;
    let network = MemoryNetwork::new(SEED, Arc::new(TokioClock));
    let mut voter = TestVoter::new(78, tempfile::tempdir().unwrap()).await;
    let feature = OrdinaryRenewal::LeaseAware;
    let first = voter.subject;
    let endpoint = voter.address();
    let options = voter_options(
        voter.options(&network, &voter, feature).await,
        &voter,
        feature,
    );
    let store = Arc::new(
        SqliteStore::create_replicated(
            voter.path(),
            OpenOptions {
                installation_id: Some(first.installation_id),
                node_id: Some(first.node_id),
            },
            options,
        )
        .await
        .unwrap(),
    );
    let operator = tests::bootstrap_operator(&store, voter.directory.path()).await;
    tests::setup_write(
        &store,
        None,
        Actor::Node(first.actor()),
        Mutation::PublishControlCa {
            node: first.actor(),
            ca: voter.ca.certificate.clone(),
            enrolment_public_key: Some(public_key(&voter.leaf_key)),
        },
        operation(105),
    )
    .await;
    let (stop, server) = voter.serve_with(store.clone(), feature);
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let (key, issued) = container_host(
        &store,
        operator,
        first.actor(),
        (endpoint, &voter.ca.certificate),
        &[(project, "Shop")],
        PlacementTime {
            boot: Uuid::from_u128(94),
            elapsed_nanos: 1,
        },
    )
    .await;
    let host = tempfile::tempdir().unwrap();
    let state = host.path().join("state");
    let queue = host.path().join("queue");
    crate::private_file::private_state_dir(&state).unwrap();
    crate::private_file::private_state_dir(&queue).unwrap();
    let subject = issued.subject;
    let checkpoint = control_proof::current(&store).await.unwrap();
    let member = MemberState::enrolled_fixture(&state, &key, issued, &checkpoint, vec![endpoint]);
    let read = async || {
        let request = placement::Request::PublicDnsResolvers {
            nonce: Uuid::new_v4(),
        };
        let (probe, _) = mesh::probe_channel();
        let placement::Reply::PublicDnsResolvers { resolvers, .. } =
            member::contact_placement(&member, &key, request, probe).await?
        else {
            return Err(crypto_error());
        };
        Ok(resolvers)
    };

    let mut settings = ResolverSettings::open(&queue, subject).unwrap();
    let defaults = Vec::from([[1, 1, 1, 1].into(), [9, 9, 9, 9].into()]);
    let chosen: Vec<Ipv4Addr> = Vec::from([
        [8, 8, 8, 8].into(),
        [1, 0, 0, 1].into(),
        [208, 67, 222, 222].into(),
    ]);
    // The listener's next trust refresh admits the newly enrolled certificate.
    let initial = tokio::time::timeout(PATIENCE, async {
        loop {
            match read().await {
                Err(Failure::Network | Failure::Api(ErrorCode::Unavailable)) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                answer => break answer,
            }
        }
    })
    .await
    .expect("listener did not accept the newly enrolled host");
    assert!(settings.refresh(initial).unwrap());
    assert_eq!(settings.resolvers(), defaults);
    let place = SettingsPlace::Cluster;
    let key = PUBLIC_DNS_RESOLVERS.key;
    for (version, value, expected) in [
        (1, Some(serde_json::json!(chosen)), &chosen),
        (2, None, &defaults),
    ] {
        let edit = edit(place, key, value.is_none(), value, None).unwrap();
        assert_eq!(
            tests::setup_write(
                &store,
                Some(version),
                operator,
                Mutation::ChangeSetting {
                    place,
                    key: key.into(),
                    edit
                },
                operation(110 + u128::from(version)),
            )
            .await,
            Applied::Empty
        );
        assert!(settings.refresh(read().await).unwrap());
        assert_eq!(settings.resolvers(), expected);
        assert_eq!(
            ResolverSettings::open(&queue, subject).unwrap().resolvers(),
            expected
        );
    }
    stop.send(()).unwrap();
    server.await.unwrap();
    assert!(settings.refresh(read().await).is_err());
    assert_eq!(settings.resolvers(), defaults);
    assert_eq!(
        ResolverSettings::open(&queue, subject).unwrap().resolvers(),
        defaults
    );
    let another = SubjectId {
        incarnation: subject.incarnation + 1,
        ..subject
    };
    assert!(
        ResolverSettings::open(&queue, another)
            .unwrap()
            .resolvers()
            .is_empty()
    );
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}
