//! The real HTTP server with a store whose answer each test controls, and a
//! test that plays the host at the other end of the relay.

use super::*;
use crate::client_stream::PER_PRINCIPAL;
use std::sync::{atomic::AtomicBool, Mutex as StdMutex};
use tokio::io::DuplexStream;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{self, client::IntoClientRequest},
    MaybeTlsStream, WebSocketStream,
};

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const PORT: u16 = 8080;

fn id(number: u128) -> Uuid {
    Uuid::from_u128(number)
}

fn service() -> Object {
    Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                organisation_id: id(1),
                project_id: id(2),
            },
            resource_kind: PermanentKind::Service,
        },
        id: id(3),
    }
}

fn copy(replica: u16) -> PermanentWork {
    PermanentWork {
        object: service(),
        replica,
        permit: ReportPermit {
            id: 10 + u64::from(replica),
            reservation_revision: Some(1),
            protection: PermanentProtection::Local,
            node: NodeActor {
                node_id: id(20 + u128::from(replica)),
                incarnation: 1,
            },
            generation: 1,
        },
    }
}

fn machine() -> Object {
    let mut machine = service();
    if let Collection::Permanent { resource_kind, .. } = &mut machine.collection {
        *resource_kind = PermanentKind::Vm;
    }
    machine
}

fn target(copies: Vec<PermanentWork>) -> ClientTarget {
    ClientTarget {
        principal: ClientPrincipal::Account(id(7)),
        door: ClientDoor::Port(PORT),
        copies,
    }
}

/// Answers the one read that a client connection makes, unless it hangs.
struct Access {
    target: StdMutex<Result<ClientTarget, ErrorCode>>,
    blocked: AtomicBool,
    use_due: AtomicBool,
    last_used_writes: AtomicUsize,
    history: StdMutex<Vec<ClientHistoryRow>>,
}

impl Access {
    fn new(answer: Result<ClientTarget, ErrorCode>) -> Self {
        Self {
            target: StdMutex::new(answer),
            blocked: AtomicBool::new(false),
            use_due: AtomicBool::new(false),
            last_used_writes: AtomicUsize::new(0),
            history: StdMutex::new(Vec::new()),
        }
    }

    fn set(&self, answer: Result<ClientTarget, ErrorCode>) {
        *self.target.lock().unwrap() = answer;
    }
}

impl Store for Access {
    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        assert!(matches!(query.actor, Actor::Session(_)));
        let with_device = matches!(query.kind, QueryKind::ClientDeviceTarget { .. });
        match query.kind {
            QueryKind::Replay(command)
                if matches!(command.mutation, Mutation::UseClientDevice { .. }) =>
            {
                return Ok(Ok(Versioned {
                    cursor: Cursor(0),
                    value: View::Replay(None),
                }));
            }
            QueryKind::ClientTarget { object, port }
            | QueryKind::ClientDeviceTarget { object, port, .. } => {
                assert_eq!((object, port.as_str()), (service(), "http"));
            }
            QueryKind::VmTarget { object, door } => {
                assert_eq!(object, machine());
                if let Ok(target) = &*self.target.lock().unwrap() {
                    assert_eq!(ClientDoor::from(door), target.door);
                }
            }
            _ => return Err(StoreError::Unavailable),
        }
        if self.blocked.load(Ordering::Relaxed) {
            std::future::pending::<()>().await;
        }
        Ok(self.target.lock().unwrap().clone().map(|target| Versioned {
            cursor: Cursor(0),
            value: if with_device {
                View::ClientDeviceTarget {
                    target,
                    use_due: self.use_due.load(Ordering::Relaxed),
                }
            } else {
                View::ClientTarget(target)
            },
        }))
    }

    async fn propose(&self, Command::V2(command): Command) -> StorageResult<Outcome> {
        match command.mutation {
            Mutation::UseClientDevice { .. } => {
                self.last_used_writes.fetch_add(1, Ordering::Relaxed);
            }
            Mutation::RecordClientHistory { rows } => self.history.lock().unwrap().extend(rows),
            _ => panic!("unexpected connection mutation"),
        }
        Ok(Applied::Empty.into())
    }

    async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
        Err(StoreError::Unavailable)
    }
}

struct Fixture {
    store: Arc<Access>,
    relay: Arc<Relay>,
    signal: ChangeSignal,
    address: std::net::SocketAddr,
    server: tokio::task::JoinHandle<()>,
    journal_directory: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn diagnostics(
    relay: &Arc<Relay>,
    journal: Arc<crate::client_history::Journal>,
) -> Diagnostics<Access> {
    Diagnostics {
        container_renewal: None,
        incarnation: 1,
        hostname_resolver: Arc::new(crate::api::hostname::SystemResolver),
        tunnel_credentials: None,
        acme_directory: crate::acme::Directory::default(),
        enrolment_address: None,
        node_id: id(9),
        started: std::time::Instant::now(),
        host_enabled: false,
        health: |_| Box::pin(async { Err(StoreError::Unavailable) }),
        join_material: None,
        control_set: None,
        membership: None,
        output: None,
        images: None,
        metrics: Arc::default(),
        systems: Arc::default(),
        clients: Some(Arc::clone(relay)),
        client_history: Some(journal),
        secrets: None,
        models: None,
        offers: Arc::default(),
    }
}

impl Fixture {
    async fn start(answer: Result<ClientTarget, ErrorCode>) -> Self {
        Self::with_limits(answer, Limits::default()).await
    }

    async fn with_limits(answer: Result<ClientTarget, ErrorCode>, limits: Limits) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let store = Arc::new(Access::new(answer));
        let relay = Arc::<Relay>::default();
        let signal = ChangeSignal::default();
        let journal_directory = tempfile::tempdir().unwrap();
        let journal =
            crate::client_history::Journal::open(journal_directory.path().join("history")).unwrap();
        let router = build(
            ApiPorts {
                store: Arc::clone(&store),
                diagnostics: Some(diagnostics(&relay, journal)),
                capabilities: CapabilityPorts::Refusing,
            },
            ApiConfig {
                origin: format!("http://{address}"),
                secure: false,
                limits,
                change_signal: signal.clone(),
            },
            None,
        )
        .await
        .unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            store,
            relay,
            signal,
            address,
            server,
            journal_directory,
        }
    }

    fn request(&self) -> tungstenite::handshake::client::Request {
        self.request_for("services", "ports/http/connect")
    }

    fn request_for(&self, kind: &str, way: &str) -> tungstenite::handshake::client::Request {
        let mut request = format!(
            "ws://{}/api/v1/organisations/{}/projects/{}/{kind}/{}/{way}",
            self.address,
            id(1),
            id(2),
            id(3)
        )
        .into_client_request()
        .unwrap();
        let token = CredentialKind::Session.generate().unwrap();
        let headers = request.headers_mut();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        if kind == "services" {
            let device = CredentialKind::ClientDevice.generate().unwrap();
            headers.insert(
                "canaveral-client-device",
                format!("{} {device}", id(32)).parse().unwrap(),
            );
            headers.insert("sec-websocket-protocol", DEVICE_PROTOCOL.parse().unwrap());
        } else {
            headers.insert("sec-websocket-protocol", SUBPROTOCOL.parse().unwrap());
        }
        request
    }

    /// The status and code of a refused upgrade.
    async fn refused(
        &self,
        request: tungstenite::handshake::client::Request,
    ) -> (u16, String, Option<String>) {
        let Err(tungstenite::Error::Http(response)) = connect_async(request).await else {
            panic!("the upgrade was not refused");
        };
        let retry = response.headers().get("retry-after");
        let retry = retry.map(|value| value.to_str().unwrap().to_owned());
        let status = response.status().as_u16();
        let body: serde_json::Value =
            serde_json::from_slice(response.body().as_ref().unwrap()).unwrap();
        (status, body["code"].as_str().unwrap().to_owned(), retry)
    }

    /// A connection to `work`, from the caller's end and the service's end.
    async fn connected(&self, work: PermanentWork) -> (Client, DuplexStream) {
        let (client, service) = tokio::join!(connect_async(self.request()), async {
            let job = self.relay.take(work.node()).await.expect("an offer");
            let door = ClientDoor::Port(PORT);
            assert_eq!(job.offer, Offer { work, door });
            let (ours, service) = tokio::io::duplex(1024);
            assert!(job.ready(ours));
            service
        });
        let mut client = client.unwrap().0;
        assert_eq!(event(&mut client).await, json!({"type": "open"}));
        for _ in 0..WINDOW / CHUNK {
            assert_eq!(
                event(&mut client).await,
                json!({"type": "credit", "bytes": CHUNK})
            );
        }
        (client, service)
    }
}

async fn message(client: &mut Client) -> tungstenite::Message {
    let next = timeout(Duration::from_secs(10), client.next());
    next.await.expect("a frame").unwrap().unwrap()
}

async fn event(client: &mut Client) -> serde_json::Value {
    let message = message(client).await;
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

async fn say(client: &mut Client, control: serde_json::Value) {
    let text = tungstenite::Message::Text(control.to_string().into());
    client.send(text).await.unwrap();
}

/// The problem and close code that end a connection.
async fn ending(client: &mut Client) -> (String, u16) {
    let problem = event(client).await;
    assert_eq!(problem["type"], "problem");
    let tungstenite::Message::Close(Some(close)) = message(client).await else {
        panic!("no close frame");
    };
    let code = problem["problem"]["code"].as_str().unwrap().to_owned();
    assert_eq!(close.reason.as_str(), code);
    (code, close.code.into())
}

#[tokio::test]
async fn bytes_pass_both_ways_and_each_side_ends_its_own_direction() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    let (mut client, mut service) = fixture.connected(copy(0)).await;
    client
        .send(tungstenite::Message::Binary(b"GET /".to_vec().into()))
        .await
        .unwrap();
    let mut request = [0; 5];
    service.read_exact(&mut request).await.unwrap();
    assert_eq!(&request, b"GET /");
    assert_eq!(
        event(&mut client).await,
        json!({"type": "credit", "bytes": 5})
    );
    // The caller is done sending and still gets the whole answer.
    say(&mut client, json!({"type": "half_close"})).await;
    assert_eq!(service.read(&mut request).await.unwrap(), 0);
    let answer = vec![7; 3 * CHUNK + 1];
    let sent = answer.clone();
    let service = tokio::spawn(async move {
        service.write_all(&sent).await.unwrap();
        service.shutdown().await.unwrap();
        service
    });
    let mut received = Vec::new();
    while received.len() < answer.len() {
        let data = message(&mut client).await.into_data();
        assert!((1..=CHUNK).contains(&data.len()));
        received.extend_from_slice(&data);
    }
    assert_eq!(received, answer);
    assert_eq!(event(&mut client).await, json!({"type": "half_close"}));
    assert_eq!(event(&mut client).await, json!({"type": "close"}));
    let tungstenite::Message::Close(Some(close)) = message(&mut client).await else {
        panic!("no close frame");
    };
    assert_eq!(u16::from(close.code), 1000);
    drop(service.await.unwrap());
}

#[tokio::test]
async fn a_refusal_is_a_plain_problem_before_the_upgrade() {
    let fixture = Fixture::start(Err(ErrorCode::ClientPortClosed)).await;
    let refused = async || {
        let (status, code, _) = fixture.refused(fixture.request()).await;
        (status, code)
    };
    assert_eq!(refused().await, (403, "client_port_closed".into()));
    fixture.store.set(Err(ErrorCode::NotFound));
    assert_eq!(refused().await, (404, "not_found".into()));
    fixture.store.set(Ok(target(vec![])));
    assert_eq!(refused().await, (503, "client_no_healthy_copy".into()));

    // The host is there and the service does not listen.
    fixture.store.set(Ok(target(vec![copy(0)])));
    let (answer, ()) = tokio::join!(refused(), async {
        let job = fixture.relay.take(copy(0).node()).await.unwrap();
        job.failed(OpenFailure::Refused);
    });
    assert_eq!(answer, (502, "client_connection_refused".into()));
    let reasons = history_receipts(&fixture)
        .into_iter()
        .filter_map(|row| row.end_reason)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        reasons,
        [
            "client_no_healthy_copy".to_owned(),
            "client_connection_refused".to_owned()
        ]
        .into()
    );

    let mut other = fixture.request();
    other.headers_mut().insert(
        "sec-websocket-protocol",
        "canaveral.network.v1".parse().unwrap(),
    );
    let (status, code, _) = fixture.refused(other).await;
    assert_eq!((status, code.as_str()), (426, "upgrade_required"));

    // A page from elsewhere cannot use the browser's reach to this API.
    let mut foreign = fixture.request();
    foreign
        .headers_mut()
        .insert("origin", "https://elsewhere.example".parse().unwrap());
    let (status, code, _) = fixture.refused(foreign).await;
    assert_eq!((status, code.as_str()), (403, "origin_rejected"));
}

#[tokio::test]
async fn the_connection_ends_when_access_the_port_the_service_or_the_copy_goes() {
    for (answer, notify, code, close) in [
        (Err(ErrorCode::Forbidden), true, "forbidden", 4403),
        (
            Err(ErrorCode::Unauthenticated),
            false,
            "unauthenticated",
            4401,
        ),
        (
            Err(ErrorCode::ClientPortClosed),
            true,
            "client_port_closed",
            4403,
        ),
        (Err(ErrorCode::NotFound), true, "not_found", 4404),
        (Ok(target(vec![copy(1)])), true, "client_copy_lost", 1013),
    ] {
        let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
        let (mut client, mut service) = fixture.connected(copy(0)).await;
        let changed = Instant::now();
        fixture.store.set(answer);
        if notify {
            fixture.signal.notify();
        }
        assert_eq!(ending(&mut client).await, (code.into(), close));
        // A session that runs out notifies nobody, so the clock finds it.
        let limit = if notify { 800 } else { 3000 };
        assert!(changed.elapsed() < Duration::from_millis(limit), "{code}");
        // The service's end is closed as well.
        let mut rest = Vec::new();
        assert_eq!(service.read_to_end(&mut rest).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn sending_more_than_the_credit_ends_the_connection() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    // The service reads nothing, so nothing is given back.
    let (mut client, _service) = fixture.connected(copy(0)).await;
    for _ in 0..WINDOW / CHUNK + 1 {
        let frame = tungstenite::Message::Binary(vec![1; CHUNK].into());
        client.send(frame).await.unwrap();
    }
    assert_eq!(ending(&mut client).await, ("limit_exceeded".into(), 4400));
}

#[tokio::test]
async fn one_caller_has_a_limited_number_of_connections() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    let mut open = Vec::new();
    for _ in 0..PER_PRINCIPAL {
        open.push(fixture.connected(copy(0)).await);
    }
    assert_eq!(
        fixture.refused(fixture.request()).await,
        (429, "client_connection_limit".into(), Some("1".into()))
    );
    let (mut client, _service) = open.pop().unwrap();
    say(&mut client, json!({"type": "close"})).await;
    assert_eq!(event(&mut client).await, json!({"type": "close"}));
    open.push(fixture.connected(copy(0)).await);
}

#[tokio::test]
async fn all_connections_of_one_caller_may_come_at_once() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    // The host takes the first offer only when all of them are there.
    let clients = futures_util::future::join_all(
        (0..PER_PRINCIPAL).map(|_| timeout(OPEN_LIMIT, connect_async(fixture.request()))),
    );
    let (clients, _services) = tokio::join!(clients, async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut services = Vec::new();
        for _ in 0..PER_PRINCIPAL {
            let job = fixture.relay.take(copy(0).node()).await.expect("an offer");
            let (ours, service) = tokio::io::duplex(1024);
            assert!(job.ready(ours));
            services.push(service);
        }
        services
    });
    assert!(clients.iter().all(|client| matches!(client, Ok(Ok(_)))));
}

#[tokio::test]
async fn a_caller_that_vanished_goes_soon_and_one_that_paused_stays() {
    let interval = Duration::from_millis(200);
    let limits = Limits {
        watch_ping_interval: interval,
        ..Limits::default()
    };
    let fixture = Fixture::with_limits(Ok(target(vec![copy(0)])), limits).await;
    let quiet = interval * MISSED_PINGS * 3;
    let mut end = [0; 1];

    // This client answers pings only while the test reads from it.
    let (_vanished, mut service) = fixture.connected(copy(0)).await;
    let read = timeout(quiet, service.read(&mut end)).await;
    assert_eq!(read.expect("the place is free again").unwrap(), 0);

    let (mut client, mut service) = fixture.connected(copy(0)).await;
    let listening = async { while client.next().await.unwrap().unwrap().is_ping() {} };
    assert!(timeout(quiet, listening).await.is_err());

    // It has not read this yet, so it may only have paused.
    service.write_all(b"later").await.unwrap();
    assert!(timeout(quiet, service.read(&mut end)).await.is_err());
    let data = loop {
        let next = message(&mut client).await;
        if !next.is_ping() {
            break next.into_data();
        }
    };
    assert_eq!(&data[..], b"later");
}

#[tokio::test(start_paused = true)]
async fn another_copy_is_tried_when_one_does_not_take_the_connection() {
    let relay = Relay::default();
    let wanted = target(vec![copy(0), copy(1)]);
    let (opened, ()) = tokio::join!(open(Some(&relay), 0, &wanted), async {
        let job = relay.take(copy(0).node()).await.unwrap();
        job.failed(OpenFailure::Refused);
        let job = relay.take(copy(1).node()).await.unwrap();
        assert!(job.ready(tokio::io::duplex(8).0));
    });
    assert_eq!(opened.ok().unwrap().0, copy(1));

    // The next connection starts with the other copy.
    let (opened, ()) = tokio::join!(open(Some(&relay), 1, &wanted), async {
        let job = relay.take(copy(1).node()).await.unwrap();
        assert!(job.ready(tokio::io::duplex(8).0));
    });
    assert_eq!(opened.ok().unwrap().0, copy(1));

    // A silent host is asked once, however many copies it runs.
    let mut second = copy(1);
    second.permit.node = copy(0).node();
    let started = Instant::now();
    let silent = open(Some(&relay), 0, &target(vec![copy(0), second])).await;
    assert_eq!(silent.err(), Some(ErrorCode::ClientHostUnreachable));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        open(None, 0, &wanted).await.err(),
        Some(ErrorCode::ClientHostUnreachable)
    );
}

#[tokio::test(start_paused = true)]
async fn a_short_store_outage_is_survived_and_a_longer_one_is_not() {
    let store = Arc::new(Access::new(Ok(target(vec![copy(0)]))));
    let config = ApiConfig {
        origin: "http://127.0.0.1".into(),
        secure: false,
        limits: Limits::default(),
        change_signal: ChangeSignal::default(),
    };
    let state = build_state(Arc::clone(&store), config, None, None)
        .await
        .unwrap();
    let wanted = Wanted {
        device: None,
        actor: Actor::Session(
            CredentialKind::Session
                .verifier(&CredentialKind::Session.generate().unwrap())
                .unwrap(),
        ),
        object: service(),
        way: Way::Port("http".into()),
    };
    let changes = state.config.change_signal.subscribe();
    let watching = monitor(&state, &wanted, copy(0), changes);
    tokio::pin!(watching);
    let still_open = async |watching: &mut std::pin::Pin<&mut _>, seconds| {
        timeout(Duration::from_secs(seconds), watching)
            .await
            .is_err()
    };
    assert!(still_open(&mut watching, 60).await);
    store.set(Err(ErrorCode::ServiceClockUnavailable));
    assert!(still_open(&mut watching, 3).await);
    store.set(Ok(target(vec![copy(0)])));
    assert!(still_open(&mut watching, 60).await);
    store.set(Err(ErrorCode::Unavailable));
    let since = Instant::now();
    assert_eq!(watching.await, ErrorCode::Unavailable);
    let in_time = BLIND_LIMIT - RECHECK * 2..BLIND_LIMIT + RECHECK_PAUSE * 2;
    let took = since.elapsed();
    assert!(in_time.contains(&took), "{took:?}");

    // A store that does not answer at all gets no more time than that.
    store.set(Ok(target(vec![copy(0)])));
    let changes = state.config.change_signal.subscribe();
    let watching = monitor(&state, &wanted, copy(0), changes);
    tokio::pin!(watching);
    assert!(still_open(&mut watching, 60).await);
    store.blocked.store(true, Ordering::Relaxed);
    let since = Instant::now();
    assert_eq!(watching.await, ErrorCode::Unavailable);
    let took = since.elapsed();
    assert!(in_time.contains(&took), "{took:?}");
}

#[tokio::test]
async fn a_virtual_machine_has_a_screen_and_an_ssh_server() {
    let mut work = copy(0);
    work.object = machine();
    for (way, door) in [
        ("screen", ClientDoor::Screen {}),
        ("ssh", ClientDoor::Port(22)),
    ] {
        let fixture = Fixture::start(Ok(ClientTarget {
            door,
            ..target(vec![work])
        }))
        .await;
        let request = fixture.request_for("vms", way);
        let (client, mut server) = tokio::join!(connect_async(request), async {
            let job = fixture.relay.take(work.node()).await.expect("an offer");
            assert_eq!(job.offer, Offer { work, door });
            let (ours, server) = tokio::io::duplex(1024);
            assert!(job.ready(ours));
            server
        });
        let mut client = client.unwrap().0;
        assert_eq!(event(&mut client).await, json!({"type": "open"}));
        for _ in 0..WINDOW / CHUNK {
            assert_eq!(event(&mut client).await["type"], "credit");
        }
        server.write_all(b"RFB or SSH").await.unwrap();
        assert_eq!(&message(&mut client).await.into_data()[..], b"RFB or SSH");

        // Whoever may no longer operate the machine is out at once.
        fixture.store.set(Err(ErrorCode::NotFound));
        fixture.signal.notify();
        assert_eq!(ending(&mut client).await, ("not_found".into(), 4404));
        assert_eq!(server.read(&mut [0; 1]).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn an_old_service_client_gets_device_upgrade_and_remote_revocation_closes_a_stream() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    let mut old = fixture.request();
    old.headers_mut().remove("canaveral-client-device");
    old.headers_mut()
        .insert("sec-websocket-protocol", SUBPROTOCOL.parse().unwrap());
    assert_eq!(
        fixture.refused(old).await,
        (426, "client_device_required".into(), None)
    );
    let (mut client, _service) = fixture.connected(copy(0)).await;
    // A write served by another voter does not notify this fixture's local
    // change signal. Its one-second read must pick up the committed change.
    fixture.store.set(Err(ErrorCode::ClientDeviceRevoked));
    assert_eq!(
        timeout(Duration::from_secs(2), ending(&mut client))
            .await
            .unwrap(),
        ("client_device_revoked".into(), 4401),
    );
    assert_eq!(
        fixture.refused(fixture.request()).await,
        (401, "client_device_revoked".into(), None)
    );
}

#[tokio::test]
async fn a_failed_history_journal_refuses_before_contacting_the_service() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    let history = fixture.journal_directory.path().join("history");
    std::fs::remove_dir(&history).unwrap();
    std::fs::write(&history, b"a file where the private journal should be").unwrap();
    let refusal = timeout(Duration::from_secs(2), fixture.refused(fixture.request()))
        .await
        .unwrap();
    assert_eq!(
        (refusal.0, refusal.1.as_str()),
        (503, "client_history_unavailable")
    );
}

#[tokio::test]
async fn a_real_stream_refreshes_its_device_and_replicates_its_receipt() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    fixture.store.use_due.store(true, Ordering::Relaxed);
    let (_client, _host) = fixture.connected(copy(0)).await;
    assert_eq!(fixture.store.last_used_writes.load(Ordering::Relaxed), 1);
    timeout(Duration::from_secs(20), async {
        loop {
            if fixture
                .store
                .history
                .lock()
                .unwrap()
                .iter()
                .any(|row| row.service_id == service().id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the control should share the stream receipt");
}

#[tokio::test]
async fn a_legacy_probe_header_cannot_bypass_history() {
    let fixture = Fixture::start(Ok(target(vec![copy(0)]))).await;
    let mut request = fixture.request();
    request
        .headers_mut()
        .insert("canaveral-connect-probe", "1".parse().unwrap());
    let (client, mut host) = tokio::join!(connect_async(request), async {
        let job = fixture.relay.take(copy(0).node()).await.unwrap();
        let (daemon, host) = tokio::io::duplex(128);
        assert!(job.ready(daemon));
        host
    });
    let mut client = client.unwrap().0;
    assert_eq!(event(&mut client).await, json!({"type": "open"}));
    client
        .send(tungstenite::Message::Binary(vec![9].into()))
        .await
        .unwrap();
    let mut byte = [0];
    timeout(Duration::from_secs(2), host.read_exact(&mut byte))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(byte, [9]);
    let receipts = history_receipts(&fixture);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].service_id, service().id);
    assert!(receipts[0].attempts.is_none());
}

fn history_receipts(fixture: &Fixture) -> Vec<ClientHistoryRow> {
    std::fs::read_dir(fixture.journal_directory.path().join("history"))
        .unwrap()
        .map(|entry| {
            serde_json::from_slice(&std::fs::read(entry.unwrap().path()).unwrap()).unwrap()
        })
        .collect()
}
