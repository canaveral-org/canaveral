//! A worker's simulators without CoreSimulator: the real driver and records
//! against a simulated Mac.

#[path = "../../../../../core/compute/backends/mobile/tests/common/mod.rs"]
mod common;

use super::*;
use canaveral_domain::{
    EphemeralLease, EphemeralRequest, EphemeralSpec, ImageSource, NodeBudgets, SIMULATOR_RESOURCES,
};
use canaveral_mobile::TreeState;
use common::{memory_pages, World};
use std::path::PathBuf;

const PHONE: &str = "iPhone-17e@iOS-27-2";
const NODE: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};

struct Mac {
    world: Arc<World>,
    state: tempfile::TempDir,
    settings: Settings,
    host: Arc<Host>,
}

impl Mac {
    fn new() -> Self {
        let world = World::new();
        let state = private_scratch();
        let settings = Settings {
            enabled: true,
            storage: world.root.clone(),
            idb: world.root.join("idb"),
            idb_companion: world.root.join("idb_companion"),
            devices: [PHONE.to_owned()].into(),
        };
        let host = Self::open(&world, state.path(), &settings);
        Self {
            world,
            state,
            settings,
            host,
        }
    }

    /// The daemon with these settings of the owner.
    fn open(world: &Arc<World>, state: &Path, settings: &Settings) -> Arc<Host> {
        settings.write(state).unwrap();
        let host = Host::open(state, settings, world.clone(), world.clone());
        Arc::new(host.unwrap())
    }

    /// The daemon starts again, perhaps with other settings.
    fn restart(&mut self) {
        self.host = Self::open(&self.world, self.state.path(), &self.settings);
    }

    /// The loop of the daemon on this Mac.
    fn worker(&self, node: NodeActor) -> Worker<'_> {
        let subject = SubjectId {
            installation_id: Uuid::nil(),
            node_id: node.node_id,
            incarnation: node.incarnation,
        };
        let mut worker = Worker::new(self.state.path(), subject);
        worker.host = Some((self.settings.clone(), Arc::clone(&self.host)));
        worker
    }

    fn device_set(&self, request: &EphemeralRequest) -> PathBuf {
        let lease = request.lease.unwrap().id.to_string();
        self.world
            .root
            .join("devices")
            .join(lease)
            .join("device-set")
    }

    fn boots(&self, request: &EphemeralRequest) {
        let set = self.device_set(request);
        for device in self.world.state().simulators.get_mut(&set).unwrap() {
            device["state"] = "Booted".into();
        }
        self.world.state().tree = TreeState::Present;
    }

    fn step(&self, request: &EphemeralRequest) -> Option<LeaseOutcome> {
        self.step_at(request, 100, host::continuous())
    }

    fn step_at(
        &self,
        request: &EphemeralRequest,
        at: u64,
        sampled: Duration,
    ) -> Option<LeaseOutcome> {
        self.host.step(NODE, request, at, sampled)
    }

    fn ready(&self, request: &EphemeralRequest) {
        assert_eq!(self.step(request), None);
        self.boots(request);
        assert_eq!(self.step(request), Some(LeaseOutcome::Ready));
    }

    /// Repeats a step while the simulator stops.
    fn settled(&self, request: &EphemeralRequest) -> LeaseOutcome {
        for _ in 0..20 {
            if let Some(outcome) = self.step(request) {
                return outcome;
            }
            self.world.advance(2.5);
        }
        panic!("the lease never settled");
    }

    fn assert_nothing_left(&self, request: &EphemeralRequest) {
        assert!(!self.device_set(request).parent().unwrap().exists());
        assert!(self.host.leases().is_empty());
        let removals = std::fs::read_dir(self.world.root.join("removals")).unwrap();
        let removals: Vec<_> = removals
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        assert_eq!(removals, Vec::<PathBuf>::new());
    }
}

fn request() -> EphemeralRequest {
    EphemeralRequest {
        id: Uuid::new_v4(),
        generation: 1,
        project: ProjectScope {
            organisation_id: Uuid::from_u128(2),
            project_id: Uuid::from_u128(3),
        },
        spec: EphemeralSpec {
            kind: EphemeralKind::MobileDevice,
            image: PHONE.into(),
            image_source: ImageSource::Installation,
            architecture: "aarch64".into(),
            workload_kind: WorkloadKind::IosSimulator,
            resources: SIMULATOR_RESOURCES,
            duration_seconds: 600,
            access: [NetworkAccess::Internet].into(),
            priority: 1,
            level: None,
            preemptible: false,
            pause_at_end: false,
            queue_deadline: 500,
        },
        created_at: 90,
        sequence: 1,
        submitted_turn: 0,
        version: 2,
        state: EphemeralState::Admitted,
        refusal: None,
        lease: Some(EphemeralLease {
            id: Uuid::new_v4(),
            node: NODE,
            admitted_at: 100,
            deadline: 700,
            max_deadline: 700,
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
        }),
    }
}

fn becomes(mut request: EphemeralRequest, state: EphemeralState) -> EphemeralRequest {
    request.state = state;
    request.version += 1;
    if !state.running() {
        let lease = request.lease.as_mut().unwrap();
        lease.ended_as = Some(state);
        lease.fenced = true;
    }
    request
}

#[test]
fn a_borrowed_simulator_goes_with_everything_in_it() {
    for ended in [EphemeralState::Released, EphemeralState::Expired] {
        let mac = Mac::new();
        let lease = request();
        mac.ready(&lease);
        let lease = becomes(lease, EphemeralState::Ready);
        assert_eq!(mac.step(&lease), None);

        let app = mac.device_set(&lease).join("app-data");
        std::fs::write(&app, "private").unwrap();
        let lease = becomes(lease, ended);
        assert_eq!(mac.settled(&lease), LeaseOutcome::Removed);
        assert!(!app.exists());
        // The answer to this report may get lost, so it can come again.
        assert_eq!(mac.step(&lease), Some(LeaseOutcome::Removed));
        mac.host.forget(lease.lease.unwrap().id);
        mac.assert_nothing_left(&lease);
    }
}

#[test]
fn a_restarted_daemon_finds_or_removes_every_simulator_it_started() {
    let mut mac = Mac::new();
    let (kept, forgotten) = (request(), request());
    mac.ready(&kept);
    mac.ready(&forgotten);
    let boots = mac.world.boots();
    mac.restart();
    assert_eq!(mac.host.leases().len(), 2);
    assert_eq!(
        mac.step(&becomes(kept.clone(), EphemeralState::Ready)),
        None
    );
    assert_eq!(mac.world.boots(), boots);

    // Control no longer knows the second one.
    let id = forgotten.lease.unwrap().id;
    for _ in 0..20 {
        mac.host.forget(id);
        mac.world.advance(2.5);
    }
    assert_eq!(mac.host.leases(), [kept.lease.unwrap().id]);
    assert!(!mac.device_set(&forgotten).exists());
    assert!(mac.device_set(&kept).exists());
}

#[test]
fn a_simulator_waits_for_memory_but_not_for_ever() {
    let mac = Mac::new();
    let lease = request();
    mac.world.state().vm_stat = memory_pages(1000, 0, 0);
    assert!(mac.host.free_memory() < SIMULATOR_RESOURCES.memory_bytes >> 20);
    assert_eq!(mac.step(&lease), None);
    assert!(!mac.device_set(&lease).exists());
    let late = 100 + 5 * 60 + 1;
    let now = host::continuous();
    assert_eq!(mac.step_at(&lease, late, now), Some(LeaseOutcome::Failed));

    mac.world.state().vm_stat = memory_pages(524_288, 0, 0);
    assert!(mac.host.free_memory() >= SIMULATOR_RESOURCES.memory_bytes >> 20);
    mac.world.state().memory_pressure = "2";
    assert_eq!(mac.host.free_memory(), 0);
    let next = request();
    assert_eq!(mac.step(&next), None);
    assert!(!mac.device_set(&next).exists());
    mac.world.state().memory_pressure = "1";
    mac.ready(&next);
}

#[test]
fn turning_simulators_off_ends_the_borrowed_ones() {
    let mut mac = Mac::new();
    assert_eq!(mac.host.devices().unwrap(), mac.settings.devices);
    let lease = request();
    mac.ready(&lease);
    let lease = becomes(lease, EphemeralState::Ready);
    mac.settings.enabled = false;
    mac.restart();
    assert_eq!(mac.host.devices().unwrap(), BTreeSet::new());
    assert_eq!(mac.settled(&lease), LeaseOutcome::Failed);
    assert!(!mac.device_set(&lease).exists());
    // A lease that was granted a moment before starts nothing.
    let next = request();
    assert_eq!(mac.settled(&next), LeaseOutcome::Failed);
    assert!(!mac.device_set(&next).exists());
}

/// The owner turns them off while a turn of the worker already waits for control.
#[test]
fn a_grant_that_arrives_after_turning_them_off_starts_nothing() {
    let mut mac = Mac::new();
    // The same while the folder moves: only a daemon with the new one may start it.
    let moved = Settings {
        storage: mac.world.root.join("moved"),
        ..mac.settings.clone()
    };
    moved.write(mac.state.path()).unwrap();
    let early = request();
    assert_eq!(mac.step(&early), None);
    assert!(!mac.device_set(&early).exists());
    std::fs::remove_file(mac.host.record(early.lease.unwrap().id)).unwrap();

    mac.settings.enabled = false;
    mac.settings.write(mac.state.path()).unwrap();
    assert_eq!(mac.host.withdraw(), []);
    let granted = request();
    assert_eq!(mac.step(&granted), None);
    assert!(!mac.device_set(&granted).exists());
    assert_eq!(mac.host.withdraw(), []);
    assert_eq!(mac.settled(&granted), LeaseOutcome::Failed);
    assert!(!mac.device_set(&granted).exists());
}

#[test]
fn the_simulators_move_only_while_they_are_off_and_gone() {
    let mut settings = Mac::new().settings;
    let (here, there) = (settings.storage.clone(), Path::new("/elsewhere"));
    assert!(command::may_move(&settings, &here, true).is_ok());
    assert!(command::may_move(&settings, there, false).is_err());
    settings.enabled = false;
    assert!(command::may_move(&settings, there, true).is_err());
    assert!(command::may_move(&settings, there, false).is_ok());
}

/// Control is away, and so is the daemon when only the command runs.
#[tokio::test]
async fn turning_simulators_off_needs_no_answer_from_control() {
    for daemon in [false, true] {
        let mut mac = Mac::new();
        let (first, second) = (request(), request());
        mac.ready(&first);
        mac.ready(&second);
        mac.settings.enabled = false;
        mac.restart();
        let mut worker = mac.worker(NODE);
        // Nobody may read the record of the third, so nothing is known about it.
        let third = mac.host.record(Uuid::new_v4());
        std::fs::write(&third, "").unwrap();
        for _ in 0..20 {
            if daemon {
                let away = |_| async { Err(Failure::Network) };
                assert!(worker.turn(away).await.is_err());
            } else {
                assert!(!mac.host.withdraw().is_empty());
            }
            mac.world.advance(2.5);
        }
        assert!(!mac.device_set(&first).exists());
        assert!(!mac.device_set(&second).exists());
        assert_eq!(mac.host.withdraw().len(), 1);
        std::fs::remove_file(&third).unwrap();
        assert_eq!(mac.host.withdraw(), []);

        // Control hears it later, whatever it thinks of the lease by then.
        let running = becomes(first, EphemeralState::Ready);
        assert_eq!(mac.step(&running), Some(LeaseOutcome::Failed));
        let ended = becomes(second, EphemeralState::Expired);
        assert_eq!(mac.step(&ended), Some(LeaseOutcome::Removed));
    }
}

#[test]
fn a_mac_that_lends_does_not_become_a_control_node() {
    let mut mac = Mac::new();
    let state = mac.state.path().to_owned();
    refuse_control(private_scratch().path()).unwrap();
    assert!(refuse_control(&state).is_err());
    mac.settings.enabled = false;
    mac.settings.write(&state).unwrap();
    refuse_control(&state).unwrap();
    // One that may still run is as bad.
    std::fs::write(mac.host.record(Uuid::new_v4()), "").unwrap();
    assert!(refuse_control(&state).is_err());
}

#[tokio::test]
async fn a_failed_listing_does_not_hide_what_the_mac_lends() {
    let mac = Mac::new();
    let mut worker = mac.worker(NODE);
    let listed = async |worker: &mut Worker<'_>| {
        worker.list_at = Instant::now();
        worker.devices(&mac.host).unwrap();
        while !worker.listing.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
            worker.devices(&mac.host).unwrap();
        }
        worker.devices(&mac.host).unwrap()
    };
    assert_eq!(listed(&mut worker).await, mac.settings.devices);
    assert_eq!(worker.unlisted, None);
    mac.world.state().simctl_fails = true;
    assert_eq!(listed(&mut worker).await, mac.settings.devices);
    assert!(worker.unlisted.is_some());
    // But not for ever.
    worker.listed.as_mut().unwrap().0 -= LISTED;
    assert_eq!(listed(&mut worker).await, BTreeSet::new());
}

/// Control with one project, and the Mac that lends to it.
struct Control {
    store: Arc<canaveral_store::SqliteStore>,
    operator: Actor,
    controller: NodeActor,
    node: NodeActor,
    offers: Offers,
    _directory: tempfile::TempDir,
}

impl Control {
    async fn new() -> Self {
        let directory = private_scratch();
        let path = directory.path().join("store.sqlite3");
        let (store, operator, [controller, node]) =
            control::tests::fixture_with_mac(directory.path(), &path, HostRole::MobileDevice).await;
        let this = Self {
            store,
            operator,
            controller,
            node,
            offers: Offers::default(),
            _directory: directory,
        };
        let project = request().project;
        this.change(Mutation::CreateOrganisation {
            organisation_id: project.organisation_id,
            name: "Example".into(),
            first_owner_id: Uuid::new_v4(),
            setup: None,
        })
        .await;
        this.change(Mutation::CreateProject {
            project,
            name: "Phones".into(),
            first_owner_id: Uuid::new_v4(),
        })
        .await;
        let View::Resource(Resource::Node(mac)) = this
            .read(
                Actor::Internal,
                QueryKind::LocalNode {
                    node_id: node.node_id,
                },
            )
            .await
        else {
            panic!("no node")
        };
        let configure = Mutation::ConfigureNode {
            node,
            name: None,
            roles: None,
            budgets: Some(NodeBudgets {
                ephemeral: SIMULATOR_RESOURCES,
                ..NodeBudgets::default()
            }),
            tenancy: Some(NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            }),
        };
        this.change_at(configure, Some(mac.version)).await;
        this
    }

    async fn read(&self, actor: Actor, kind: QueryKind) -> View {
        let at = now();
        let reply = self.store.read(Query { actor, at, kind }).await;
        reply.unwrap().unwrap().value
    }

    async fn change(&self, mutation: Mutation) {
        self.change_at(mutation, None).await;
    }

    async fn change_at(&self, mutation: Mutation, if_match: Option<u64>) {
        let id = Uuid::new_v4();
        let command = canaveral_domain::Command::V2(CommandV2 {
            actor: self.operator,
            at: now(),
            if_match,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            mutation,
        });
        let Outcome::V1(applied) = self.store.propose(command).await.unwrap();
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    }

    async fn request(&self, id: Uuid) -> EphemeralRequest {
        let object = Object {
            collection: Collection::Ephemeral {
                project: request().project,
            },
            id,
        };
        let View::Resource(Resource::Ephemeral(found)) = self
            .read(
                self.operator,
                QueryKind::Get(canaveral_domain::Subject::Object(object)),
            )
            .await
        else {
            panic!("no request")
        };
        *found
    }

    /// One turn of the worker, with the answer that control gives to a node.
    async fn turn(&self, worker: &mut Worker<'_>) {
        let answer = |request| async move {
            let Request::SimulatorsV1 { poll } = request else {
                panic!("another request")
            };
            let (controller, node) = (self.controller, self.node);
            let sampled = host::continuous();
            answer(&self.store, None, &self.offers, controller, node, poll)
                .await
                .map(|answer| (answer, sampled))
        };
        worker.turn(answer).await.unwrap();
    }
}

#[tokio::test]
async fn both_kinds_of_poll_count_even_when_the_worker_offers_nothing() {
    let control = Control::new().await;
    let (controller, node) = (control.controller, control.node);
    let now = std::time::Instant::now();
    let offers = &control.offers;
    let microvms = super::super::microvm_agents::MicroVms::default();
    for offers in [offers, microvms.offers.as_ref()] {
        for ago in [30, 21, 12, 3] {
            offers.attend(true, now - Duration::from_secs(ago));
        }
        assert!(offers.silence(node, now).is_some());
    }
    answer(
        &control.store,
        None,
        offers,
        controller,
        node,
        Poll {
            architecture: std::env::consts::ARCH.into(),
            devices: BTreeSet::new(),
            memory_mib: 0,
            reports: vec![],
        },
    )
    .await
    .unwrap();
    microvm::answer(
        &control.store,
        None,
        &microvms,
        controller,
        node,
        microvm::Poll {
            capacity: None,
            reports: vec![],
        },
    )
    .await
    .unwrap();
    for offers in [offers, microvms.offers.as_ref()] {
        assert_eq!(offers.silence(node, std::time::Instant::now()), None);
        assert_eq!(offers.for_explanation(), Some(vec![]));
    }
}

#[tokio::test]
async fn control_and_a_worker_take_a_simulator_from_its_request_to_its_removal() {
    let mac = Mac::new();
    let control = Control::new().await;
    let mut worker = mac.worker(control.node);
    let mut asked = request();
    asked.spec.queue_deadline = now() + 300;
    asked.spec.architecture = std::env::consts::ARCH.into();
    let (project, id) = (asked.project, asked.id);
    let lifecycle = async {
        control
            .change(Mutation::SubmitEphemeral {
                project,
                request_id: id,
                spec: asked.spec.clone(),
            })
            .await;
        let admitted = loop {
            control.turn(&mut worker).await;
            let request = control.request(id).await;
            if request.state != EphemeralState::Waiting {
                break request;
            }
        };
        assert_eq!(admitted.state, EphemeralState::Admitted);
        // Its memory is not known yet, so nothing else starts beside it.
        control.turn(&mut worker).await;
        assert_eq!(control.offers.current()[0].largest.memory_bytes, 0);
        while !mac.device_set(&admitted).exists() {
            control.turn(&mut worker).await;
        }
        mac.boots(&admitted);
        while control.request(id).await.state != EphemeralState::Ready {
            control.turn(&mut worker).await;
        }
        control.turn(&mut worker).await;
        assert_ne!(control.offers.current()[0].largest.memory_bytes, 0);
        control
            .change(Mutation::ReleaseEphemeral {
                project,
                request_id: id,
                generation: admitted.generation,
            })
            .await;
        while !mac.host.leases().is_empty() {
            control.turn(&mut worker).await;
            mac.world.advance(2.5);
        }
        mac.assert_nothing_left(&admitted);
        assert_eq!(control.request(id).await.state, EphemeralState::Destroyed);
    };
    tokio::select! {
        () = lifecycle => {}
        () = crate::microvm_scheduler::run(&control.store, control.controller, false, &control.offers, None) => {}
        () = tokio::time::sleep(Duration::from_secs(120)) => panic!("the lease never settled"),
    }
}

#[test]
fn a_lease_in_its_last_moments_is_left_to_control() {
    let mac = Mac::new();
    let lease = request();
    mac.ready(&lease);
    let lease = becomes(lease, EphemeralState::Ready);
    let now = host::continuous();
    assert_eq!(mac.step_at(&lease, 699, now), None);
    assert_eq!(mac.step_at(&lease, 800, now), None);
    assert!(mac.device_set(&lease).exists());
}

#[test]
fn a_lease_without_its_simulator_or_a_known_device_fails() {
    let mac = Mac::new();
    let lost = becomes(request(), EphemeralState::Ready);
    assert_eq!(mac.step(&lost), Some(LeaseOutcome::Failed));
    let mut unknown = request();
    unknown.spec.image = "small".into();
    assert_eq!(mac.step(&unknown), Some(LeaseOutcome::Failed));
    let never_started = becomes(request(), EphemeralState::Released);
    assert_eq!(mac.step(&never_started), Some(LeaseOutcome::Removed));
    assert!(mac.host.leases().is_empty());
}

#[test]
fn simulators_are_off_until_the_owner_turns_them_on() {
    let mac = Mac::new();
    assert!(Settings::read(private_scratch().path()).unwrap().is_none());
    let state = mac.state.path();
    assert_eq!(Settings::read(state).unwrap().unwrap(), mac.settings);
    // Settings that another account could have written are refused.
    use std::os::unix::fs::PermissionsExt;
    let file = state.join("simulators.json");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(Settings::read(state).is_err());
}

#[test]
fn a_full_list_of_devices_fits_one_poll() {
    let name = |index| format!("iPad-Pro-13-inch-M5-16GB@iOS-27-{index:03}");
    let report = Report {
        project: request().project,
        request_id: Uuid::nil(),
        generation: u64::MAX,
        lease_id: Uuid::nil(),
        outcome: LeaseOutcome::Removed,
        report_id: Some(Uuid::nil()),
        startup_millis: None,
        admitted_at: None,
    };
    let request = Request::SimulatorsV1 {
        poll: Poll {
            architecture: "aarch64".into(),
            devices: (0..MAX_DEVICES).map(name).collect(),
            memory_mib: u64::MAX,
            reports: vec![report; MAX_REPORTS],
        },
    };
    assert!(serde_json::to_vec(&request).unwrap().len() <= REQUEST_LIMIT);
}

#[test]
fn one_offer_starts_one_simulator() {
    let offers = Offers::default();
    let devices = BTreeSet::from([PHONE.to_owned()]);
    let spec = request().spec;
    let project = request().project;
    let covers = || offers.current()[0].covers(project, &spec);
    offers.record(offer(NODE, "aarch64".into(), devices, 16 * 1024));
    assert!(covers());
    offers.spend(NODE.node_id);
    // The device still shows as one that can be borrowed, after a wait.
    assert!(!covers());
    assert_eq!(offers.current()[0].images.len(), 1);
}

#[tokio::test]
async fn simulator_lines_follow_voters_across_address_failure_and_removal() {
    use crate::node_enrolment::control::renewal_tests::{add_line_voter, heartbeat_tls};
    use tokio::{net::TcpListener, sync::oneshot, time::timeout};

    let mut tls = heartbeat_tls().await;
    let mac = Mac::new();
    let request = request();
    mac.ready(&request);
    let lease = request.lease.unwrap().id;
    let alias = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_address = tls.listener.local_addr().unwrap();
    let alias_address = alias.local_addr().unwrap();
    let second_address = second.local_addr().unwrap();
    let primary_id = tls.checkpoint.position.leader;
    tls.checkpoint
        .endpoints
        .insert(primary_id, vec![primary_address, alias_address]);
    let (second_id, second_tls) = add_line_voter(&mut tls.checkpoint, second_address);
    let subject = tls.issued.subject;
    let enrol = |directory: &Path, checkpoint: &Checkpoint, endpoints| {
        MemberState::enrolled_fixture(
            directory,
            &tls.key,
            tls.issued.clone(),
            checkpoint,
            endpoints,
        )
    };
    enrol(
        mac.state.path(),
        &tls.checkpoint,
        vec![primary_address, alias_address, second_address],
    );

    let listen = |socket: TcpListener, acceptor: tokio_rustls::TlsAcceptor| {
        let (opened, ready) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (stream, _) = socket.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.unwrap();
            let Request::SimulatorLineV1 { lease: asked, .. } =
                read_frame(&mut stream, REQUEST_LIMIT).await.unwrap()
            else {
                panic!("expected a simulator line");
            };
            assert_eq!(asked, lease);
            write_frame(&mut stream, &Reply::SimulatorLineV1, REPLY_LIMIT)
                .await
                .unwrap();
            opened.send(()).unwrap();
            // Read until the worker removes this line from its roster.
            let mut bytes = [0; 1024];
            while stream.read(&mut bytes).await.is_ok_and(|count| count != 0) {}
        });
        (ready, task)
    };
    let (primary_ready, primary) = listen(tls.listener, tls.acceptor.clone());
    let (mut alias_ready, alias) = listen(alias, tls.acceptor);
    let (second_ready, second) = listen(second, second_tls);
    let worker = tokio::spawn(line::hold(
        mac.state.path().to_owned(),
        subject,
        mac.host.clone(),
        lease,
    ));
    let within = Duration::from_secs(5);
    timeout(within, primary_ready)
        .await
        .expect("missing primary line")
        .unwrap();
    timeout(within, second_ready)
        .await
        .expect("missing second voter line")
        .unwrap();
    assert!(
        timeout(Duration::from_millis(300), &mut alias_ready)
            .await
            .is_err(),
        "one voter opened two lines"
    );

    primary.abort();
    assert!(primary.await.unwrap_err().is_cancelled());
    timeout(within, alias_ready)
        .await
        .expect("missing line on the surviving address")
        .unwrap();
    assert!(!second.is_finished(), "the other voter lost its line");

    tls.checkpoint.voter_sets[0].remove(&second_id);
    tls.checkpoint.authorities.remove(&second_id);
    tls.checkpoint.endpoints.remove(&second_id);
    let changed = private_scratch();
    let member = enrol(
        changed.path(),
        &tls.checkpoint,
        vec![primary_address, alias_address],
    );
    save(&mac.state.path().join(MEMBER_FILE), &member, true).unwrap();
    timeout(within, second)
        .await
        .expect("removed voter kept its line")
        .unwrap();
    assert!(!alias.is_finished(), "the retained voter lost its line");
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    timeout(within, alias).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_borrower_reaches_a_simulator_over_the_line_of_its_mac() {
    use canaveral_capability::{Bytes, Error, Manifest, Operation, Request as Call};
    use canaveral_domain::LeaseTarget;
    use canaveral_domain_access::{RefusingConnector, TargetConnector};
    use canaverald::capability_lines::{CarriedConnector, CarriedTargets};
    use serde_json::{json, Value};

    let mac = Mac::new();
    let lease = request();
    mac.ready(&lease);
    let lease = becomes(lease, EphemeralState::Ready);
    let id = lease.lease.unwrap().id;
    let host = Mac::open(&mac.world, mac.state.path(), &mac.settings);
    let targets = Arc::new(CarriedTargets::default());
    let connector = CarriedConnector {
        targets: Arc::clone(&targets),
        others: Arc::new(RefusingConnector),
    };
    let target = LeaseTarget {
        scope: LeaseScope {
            project: lease.project,
            request_id: lease.id,
            lease_id: id,
        },
        node: NODE,
    };
    let control = Arc::new(host.control(id).unwrap());
    let open = |targets: &Arc<CarriedTargets>| {
        let offer = canaveral_mobile_control::SimulatorControl::advertisement();
        let carrier = targets.carry(NODE, id, offer).unwrap();
        // Small, so that a file does not pass in one piece.
        let (near, far) = tokio::io::duplex(1000);
        let carried = line::carry(far, Arc::clone(&control), Arc::clone(&host), id);
        let serving = tokio::spawn(line::serve(near, carrier));
        (serving, tokio::spawn(carried))
    };
    let (serving, carrying) = open(&targets);

    assert!(connector.reaches(NODE));
    let simulator = targets.provider();
    let channel = Uuid::from_u128(8);
    let ask = async |operation, mutation, arguments: Value| {
        let call = Call::new(operation, mutation, arguments).unwrap();
        let reply = simulator.invoke(target, channel, call).await?;
        Ok::<_, ErrorCode>(reply.decode::<Value>())
    };
    let app = vec![7; 20_000];
    let begin = |path: &str| {
        json!({"step": "begin", "path": path, "manifest": Manifest::of(&app),
        "replace": true, "mode": 0o600})
    };
    let begun = ask(Operation::FilesUpload, Some(1), begin("app.ipa")).await;
    assert_eq!(begun, Ok(Ok(json!({"transfer": 1, "offset": 0}))));
    let chunk = json!({"step": "chunk", "transfer": 1, "offset": 0,
        "data": Bytes::new(app.clone()).unwrap()});
    ask(Operation::FilesUpload, Some(2), chunk)
        .await
        .unwrap()
        .unwrap();
    let finish = json!({"step": "finish", "transfer": 1});
    ask(Operation::FilesUpload, Some(3), finish)
        .await
        .unwrap()
        .unwrap();
    // It is in the lease's own directory, which goes with the lease.
    let storage = mac.device_set(&lease).parent().unwrap().to_owned();
    let uploaded: Vec<_> = walk(&storage)
        .into_iter()
        .filter(|path| path.ends_with("uploads/app.ipa"))
        .collect();
    assert_eq!(std::fs::read(&uploaded[0]).unwrap(), app);
    // This simulated Mac has no companion to ask, and says so.
    let list = json!({"cursor": null, "limit": 5});
    assert_eq!(
        ask(Operation::AppsList, None, list.clone()).await,
        Ok(Err(Error::Io))
    );
    // One that says nothing keeps no call forever.
    let silent = uploaded[0].ancestors().nth(2).unwrap().join("idb.sock");
    let silent = tokio::net::UnixListener::bind(silent).unwrap();
    tokio::time::pause();
    assert_eq!(
        ask(Operation::AppsList, None, list.clone()).await,
        Err(ErrorCode::CapabilityDeadlineExceeded)
    );
    // An app may take longer than that.
    let began = tokio::time::Instant::now();
    assert_eq!(
        ask(Operation::AppsInstall, Some(4), json!({"path": "app.ipa"})).await,
        Err(ErrorCode::CapabilityDeadlineExceeded)
    );
    assert!(began.elapsed() > Duration::from_secs(120));
    tokio::time::resume();
    drop(silent);

    // A newer line takes over, and what was unfinished on the older one is gone.
    let parts = || {
        let files = walk(&storage).into_iter();
        files
            .filter(|path| path.extension() == Some("part".as_ref()))
            .count()
    };
    ask(Operation::FilesUpload, Some(5), begin("other.ipa"))
        .await
        .unwrap()
        .unwrap();
    let follower = Arc::new(CarriedTargets::default());
    let (follower_serving, follower_carrying) = open(&follower);
    let call = Call::new(Operation::FilesUpload, Some(1), begin("follower.ipa")).unwrap();
    follower
        .provider()
        .invoke(target, Uuid::from_u128(9), call)
        .await
        .unwrap();
    assert_eq!(parts(), 2);
    let (older, (serving, carrying)) = ((serving, carrying), open(&targets));
    older.0.await.unwrap();
    assert!(older.1.await.unwrap().is_err());
    // The other control's line and unfinished upload are still live.
    assert_eq!(parts(), 1);
    follower_serving.abort();
    let _ = follower_serving.await;
    assert!(follower_carrying.await.unwrap().is_err());
    assert_eq!(parts(), 0);
    let status = json!({"step": "status", "transfer": 5});
    assert_eq!(
        ask(Operation::FilesUpload, None, status).await,
        Ok(Err(Error::NotFound))
    );

    // After its end the simulator does nothing more for its borrower.
    let ended = becomes(lease.clone(), EphemeralState::Released);
    assert_eq!(mac.settled(&ended), LeaseOutcome::Removed);
    assert!(!storage.exists());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        ask(Operation::AppsList, None, list.clone()).await,
        Err(ErrorCode::CapabilityLeaseEnded)
    );
    assert!(host.control(id).is_err());

    // Without its Mac the simulator is out of reach.
    carrying.abort();
    serving.await.unwrap();
    assert!(!connector.reaches(NODE));
    assert_eq!(
        ask(Operation::AppsList, None, list).await,
        Err(ErrorCode::CapabilityUnavailable)
    );
}

fn walk(directory: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(directory).unwrap();
    entries
        .map(|entry| entry.unwrap().path())
        .flat_map(|path| match path.is_dir() {
            true => walk(&path),
            false => vec![path],
        })
        .collect()
}
