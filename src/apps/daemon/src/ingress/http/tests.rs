use super::*;
use canaveral_domain::{HostnameChallengeGrant, HostnameChallengeResponse};
use http_body_util::BodyExt;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NAME: &str = "app.example.com";
const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAA";
const LIMIT: Duration = Duration::from_secs(3);

struct TestClock {
    boot: Uuid,
    now: AtomicU64,
}

impl Clock for TestClock {
    fn sample(&self) -> Option<(Uuid, u64)> {
        Some((self.boot, self.now.load(Ordering::Relaxed)))
    }
}

struct UnusedConnector;
impl Connector for UnusedConnector {
    fn connect<'a>(
        &'a self,
        _: &'a IngressPublication,
        _: IngressBackend,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send + 'a>> {
        panic!("port 80 must never dial a workload");
    }
}

struct Fixture {
    projection: IngressProjection,
    clock: Arc<TestClock>,
    addresses: [IpAddr; 2],
}

impl Fixture {
    fn new() -> Self {
        let clock = Arc::new(TestClock {
            boot: Uuid::from_u128(1),
            now: AtomicU64::new(0),
        });
        let addresses = ["192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap()];
        let listener = IngressRetirement {
            route: Object {
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(2),
                        project_id: Uuid::from_u128(3),
                    },
                    resource_kind: PermanentKind::Route,
                },
                id: Uuid::from_u128(4),
            },
            generation: 1,
        };
        let node = NodeActor {
            node_id: Uuid::from_u128(5),
            incarnation: 1,
        };
        let projection = IngressProjection {
            version: INGRESS_PROJECTION_VERSION,
            node,
            revision: 1,
            clock: 10,
            certificate_clock: None,
            grant_deadline: 45,
            limits: Default::default(),
            publications: Vec::new(),
            preparations: Vec::new(),
            withdrawals: Vec::new(),
            hostname_http: vec![HostnameHttpGrant {
                listener,
                hostname: NAME.into(),
                addresses: addresses.to_vec(),
                redirect: true,
            }],
            hostname_https: Vec::new(),
            hostname_upstreams: Vec::new(),
            tunnel: None,
            hostname_challenges: vec![HostnameChallengeGrant {
                listener,
                attempt_id: Uuid::from_u128(6),
                hostname: NAME.into(),
                addresses: addresses.to_vec(),
                response: HostnameChallengeResponse::new(
                    TOKEN.into(),
                    format!("{TOKEN}.{}", "B".repeat(43)),
                )
                .unwrap(),
            }],
        };
        Self {
            projection,
            clock,
            addresses,
        }
    }

    fn horizon(&self) -> Horizon {
        Horizon {
            boot: self.clock.boot,
            sent_nanos: self.clock.now.load(Ordering::Relaxed),
            lease_deadline_nanos: nanos(Duration::from_secs(30)),
        }
    }

    fn table(&self) -> Table {
        Table::new(
            self.projection.node,
            self.clock.as_ref(),
            self.horizon(),
            &self.projection,
        )
        .unwrap()
    }

    fn access(&self) -> Access {
        let (_, table) = watch::channel(Some(Arc::new(self.table())));
        Access {
            address: self.addresses[0],
            clock: self.clock.clone(),
            table,
        }
    }
}

fn request(method: Method, host: &str, path: &str) -> Request<()> {
    Request::builder()
        .method(method)
        .header(HOST, host)
        .uri(path)
        .body(())
        .unwrap()
}

#[tokio::test]
async fn shared_http_answers_exact_tokens_and_redirects_only_known_hosts() {
    let fixture = Fixture::new();
    let table = fixture.table();
    let handle = |method, host: &str, path: &str| {
        table.answer(
            fixture.clock.as_ref(),
            fixture.addresses[0],
            &request(method, host, path),
        )
    };
    let path = format!("{CHALLENGE_PATH}{TOKEN}");
    let token = handle(Method::GET, NAME, &path);
    assert_eq!(token.status(), StatusCode::OK);
    assert_eq!(token.headers()[CONTENT_TYPE], "application/octet-stream");
    assert_eq!(
        token.into_body().collect().await.unwrap().to_bytes(),
        fixture.projection.hostname_challenges[0]
            .response
            .key_authorization()
    );
    assert_eq!(
        handle(Method::POST, NAME, &path).status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        handle(Method::GET, NAME, &(path.clone() + "X")).status(),
        StatusCode::PERMANENT_REDIRECT
    );
    let redirect = handle(Method::GET, "APP.example.com:80", "/items/%2F?q=a%20b&x=1");
    assert_eq!(redirect.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        redirect.headers()[LOCATION],
        "https://app.example.com/items/%2F?q=a%20b&x=1"
    );

    let first = handle(Method::GET, "unknown.example.com", &path);
    let second = handle(Method::GET, "another.example.com", &path);
    assert_eq!(first.status(), StatusCode::NOT_FOUND);
    assert_eq!(first.status(), second.status());
    assert_eq!(first.headers(), second.headers());
    assert_eq!(
        first.into_body().collect().await.unwrap().to_bytes(),
        second.into_body().collect().await.unwrap().to_bytes()
    );
    assert_eq!(
        table
            .answer(
                fixture.clock.as_ref(),
                fixture.addresses[0],
                &Request::new(())
            )
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        handle(Method::GET, NAME, "http://other.example.com/path").status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        handle(
            Method::GET,
            NAME,
            &format!("/{}", "x".repeat(MAX_REQUEST_LINE_BYTES))
        )
        .status(),
        StatusCode::NOT_FOUND
    );

    fixture
        .clock
        .now
        .store(nanos(MAX_SNAPSHOT_AGE), Ordering::Relaxed);
    assert_eq!(
        handle(Method::GET, NAME, &path).status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn shared_http_keeps_a_name_reserved_after_commit_inert_and_serves_the_rest() {
    // 0.10.0-rc.1 accepted claims under `cvl`, and control still projects a
    // committed one. The node accepts the projection, never serves or
    // answers that name, and keeps serving the others.
    let mut fixture = Fixture::new();
    let legacy = IngressRetirement {
        route: Object {
            id: Uuid::from_u128(7),
            ..fixture.projection.hostname_http[0].listener.route
        },
        generation: 1,
    };
    let legacy_token = "CCCCCCCCCCCCCCCCCCCCCC";
    fixture.projection.hostname_http.push(HostnameHttpGrant {
        listener: legacy,
        hostname: "legacy.cvl".into(),
        addresses: fixture.addresses.to_vec(),
        redirect: true,
    });
    fixture
        .projection
        .hostname_challenges
        .push(HostnameChallengeGrant {
            listener: legacy,
            attempt_id: Uuid::from_u128(8),
            hostname: "legacy.cvl".into(),
            addresses: fixture.addresses.to_vec(),
            response: HostnameChallengeResponse::new(
                legacy_token.into(),
                format!("{legacy_token}.{}", "D".repeat(43)),
            )
            .unwrap(),
        });
    let table = fixture.table();
    let handle = |host: &str, path: &str| {
        table.answer(
            fixture.clock.as_ref(),
            fixture.addresses[0],
            &request(Method::GET, host, path),
        )
    };
    let token = handle(NAME, &format!("{CHALLENGE_PATH}{TOKEN}"));
    assert_eq!(token.status(), StatusCode::OK);
    assert_eq!(
        handle(NAME, "/items").status(),
        StatusCode::PERMANENT_REDIRECT
    );
    for (host, path) in [
        ("legacy.cvl", format!("{CHALLENGE_PATH}{legacy_token}")),
        ("legacy.cvl", "/items".into()),
        ("LEGACY.cvl:80", "/items".into()),
    ] {
        assert_eq!(
            handle(host, &path).status(),
            StatusCode::NOT_FOUND,
            "{host}"
        );
    }
    assert!(!table.names.contains_key("legacy.cvl"));

    // A row without the exact canonical shape still refuses the projection.
    for malformed in ["Legacy.cvl", "legacy.cvl.", "legacy.cnv"] {
        let mut bad = Fixture::new();
        bad.projection.hostname_http.push(HostnameHttpGrant {
            listener: legacy,
            hostname: malformed.into(),
            addresses: bad.addresses.to_vec(),
            redirect: true,
        });
        assert!(
            Table::new(
                bad.projection.node,
                bad.clock.as_ref(),
                bad.horizon(),
                &bad.projection
            )
            .is_err(),
            "{malformed}"
        );
    }
}

#[tokio::test]
async fn shared_http_without_the_redirect_answers_only_the_authority() {
    let mut fixture = Fixture::new();
    fixture.projection.hostname_http[0].redirect = false;
    let table = fixture.table();
    let handle = |path: &str| {
        table
            .answer(
                fixture.clock.as_ref(),
                fixture.addresses[0],
                &request(Method::GET, NAME, path),
            )
            .status()
    };
    assert_eq!(handle(&format!("{CHALLENGE_PATH}{TOKEN}")), StatusCode::OK);
    assert_eq!(handle("/items"), StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn shared_http_bounds_headers_slow_reads_and_keep_alive() {
    let fixture = Fixture::new();
    for (wire, expected) in [
        (
            format!(
                "GET / HTTP/1.1\r\nHost: {NAME}\r\nX-Large: {}\r\n\r\n",
                "x".repeat(MAX_HEADER_BYTES)
            ),
            "HTTP/1.1 431",
        ),
        (
            format!("GET / HTTP/1.1\r\nHost: {NAME}\r\nHost: other.example.com\r\n\r\n"),
            "HTTP/1.1 404",
        ),
        ("GET / HTTP/1.1\r\n\r\n".to_owned(), "HTTP/1.1 404"),
        (
            format!(
                "GET /one HTTP/1.1\r\nHost: {NAME}\r\n\r\nGET /two HTTP/1.1\r\nHost: {NAME}\r\n\r\n"
            ),
            "HTTP/1.1 308",
        ),
        (
            format!("POST /one HTTP/1.1\r\nHost: {NAME}\r\nContent-Length: 1000000\r\n\r\n"),
            "HTTP/1.1 308",
        ),
    ] {
        let (mut client, server) = tokio::io::duplex(MAX_HEADER_BYTES * 2);
        let task = tokio::spawn(serve(fixture.access(), server));
        client.write_all(wire.as_bytes()).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        task.await.unwrap();
        assert!(response.starts_with(expected), "{response:?}");
        assert_eq!(response.matches("HTTP/1.1").count(), 1);
    }
    let (mut client, server) = tokio::io::duplex(MAX_HEADER_BYTES);
    let task = tokio::spawn(serve(fixture.access(), server));
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: app")
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    task.await.unwrap();
    assert!(started.elapsed() >= HEADER_TIMEOUT);
    assert!(started.elapsed() <= CONNECTION_TIMEOUT);
    assert!(!response.contains("HTTP/1.1 308"));
}

#[tokio::test]
async fn shared_http_refuses_fragments_in_the_raw_challenge_path() {
    let fixture = Fixture::new();
    for leading in ["", "\r\n"] {
        let (mut client, server) = tokio::io::duplex(MAX_HEADER_BYTES);
        let task = tokio::spawn(serve(fixture.access(), server));
        client
            .write_all(
                format!(
                    "{leading}GET {CHALLENGE_PATH}{TOKEN}#suffix HTTP/1.1\r\nHost: {NAME}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        task.await.unwrap();
        assert!(!response.contains("HTTP/1.1 200"));
        assert!(!response.contains("HTTP/1.1 308"));
    }
}

type Bound = Arc<Mutex<BTreeMap<IpAddr, SocketAddr>>>;

fn binder(bindings: Bound, blocked: Arc<AtomicBool>, second: IpAddr) -> Binder {
    Box::new(move |address| {
        if address == second && blocked.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
        bindings
            .lock()
            .unwrap()
            .insert(address, socket.local_addr()?);
        Ok(socket)
    })
}

async fn get(address: SocketAddr, path: &str) -> String {
    tokio::time::timeout(LIMIT, async {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: {NAME}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn shared_http_acknowledges_only_after_all_binds_and_retries() {
    let mut fixture = Fixture::new();
    let bindings = Bound::default();
    let blocked = Arc::new(AtomicBool::new(true));
    let engine = Engine::spawn_inner(
        fixture.projection.node,
        fixture.clock.clone(),
        Arc::new(UnusedConnector),
        binder(bindings.clone(), blocked.clone(), fixture.addresses[1]),
        false,
    )
    .unwrap();
    let path = format!("{CHALLENGE_PATH}{TOKEN}");
    engine
        .reconcile(fixture.horizon(), fixture.projection.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(engine.challenge_acknowledgement().await.unwrap(), None);
    let first = bindings.lock().unwrap()[&fixture.addresses[0]];
    assert!(get(first, &path).await.starts_with("HTTP/1.1 200"));
    blocked.store(false, Ordering::Relaxed);
    fixture.projection.revision += 1;
    engine
        .reconcile(fixture.horizon(), fixture.projection.clone(), Vec::new())
        .await
        .unwrap();
    assert_eq!(engine.challenge_acknowledgement().await.unwrap(), None);
    fixture
        .clock
        .now
        .store(nanos(BIND_RETRY), Ordering::Relaxed);
    fixture.projection.revision += 1;
    fixture.projection.clock += 1;
    fixture.projection.grant_deadline += 1;
    engine
        .reconcile(fixture.horizon(), fixture.projection, Vec::new())
        .await
        .unwrap();
    assert_eq!(engine.challenge_acknowledgement().await.unwrap(), Some(3));
    let second = bindings.lock().unwrap()[&fixture.addresses[1]];
    assert!(get(second, &path).await.starts_with("HTTP/1.1 200"));
    fixture
        .clock
        .now
        .store(nanos(BIND_RETRY + MAX_SNAPSHOT_AGE), Ordering::Relaxed);
    assert_eq!(engine.challenge_acknowledgement().await.unwrap(), None);
}

async fn ask(address: SocketAddr, host: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(format!("GET /a HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    stream
}

async fn assert_let_go(stream: &mut TcpStream) {
    let heard = tokio::time::timeout(LIMIT, stream.read(&mut [0]))
        .await
        .expect("nobody waits for an answer that cannot come");
    assert!(!matches!(heard, Ok(1..)));
}

async fn reply(stream: &mut TcpStream) -> String {
    let mut response = String::new();
    tokio::time::timeout(LIMIT, stream.read_to_string(&mut response))
        .await
        .expect("the visitor must hear something")
        .unwrap();
    response
}

async fn assert_silent(stream: &mut TcpStream) {
    assert!(
        tokio::time::timeout(WATCH_INTERVAL * 4, stream.read(&mut [0]))
            .await
            .is_err(),
        "a visitor must wait while control is late"
    );
}

#[tokio::test]
async fn shared_http_holds_visitors_while_control_is_late_and_closes_with_the_lease() {
    const OTHER: &str = "other.example.com";
    let mut fixture = Fixture::new();
    let projection = &mut fixture.projection;
    projection.hostname_challenges.clear();
    let mut other = projection.hostname_http[0].clone();
    other.hostname = OTHER.into();
    other.addresses.remove(0);
    projection.hostname_http[0].addresses.truncate(1);
    projection.hostname_http.push(other);
    let bindings = Bound::default();
    let engine = Engine::spawn_inner(
        fixture.projection.node,
        fixture.clock.clone(),
        Arc::new(UnusedConnector),
        binder(
            bindings.clone(),
            Arc::new(AtomicBool::new(false)),
            fixture.addresses[1],
        ),
        false,
    )
    .unwrap();
    let now = |after: Duration| fixture.clock.now.store(nanos(after), Ordering::Relaxed);
    let mut projection = fixture.projection.clone();
    engine
        .reconcile(fixture.horizon(), projection.clone(), Vec::new())
        .await
        .unwrap();
    let [first, second] = fixture.addresses.map(|ip| bindings.lock().unwrap()[&ip]);

    // The last answer is too old, and the lease has not ended.
    now(MAX_SNAPSHOT_AGE);
    let mut visitors = [ask(first, NAME).await, ask(second, OTHER).await];
    for visitor in &mut visitors {
        assert_silent(visitor).await;
    }
    projection.revision += 1;
    projection.clock += 3;
    projection.grant_deadline += 3;
    engine
        .reconcile(fixture.horizon(), projection.clone(), Vec::new())
        .await
        .unwrap();
    for visitor in &mut visitors {
        assert!(reply(visitor).await.starts_with("HTTP/1.1 308"));
    }

    // A withdrawn address lets its visitor go, and the other one still waits.
    now(MAX_SNAPSHOT_AGE * 2);
    let mut kept = ask(first, NAME).await;
    let mut withdrawn = ask(second, OTHER).await;
    assert_silent(&mut kept).await;
    assert_silent(&mut withdrawn).await;
    projection.revision += 1;
    projection.clock += 3;
    projection.grant_deadline += 3;
    projection.hostname_http.pop();
    let sent = nanos(MAX_SNAPSHOT_AGE * 2);
    engine
        .restrict(fixture.clock.boot, sent, projection.clone())
        .await
        .unwrap();
    assert_let_go(&mut withdrawn).await;
    assert!(TcpStream::connect(second).await.is_err());
    assert_silent(&mut kept).await;
    projection.revision += 1;
    engine
        .reconcile(fixture.horizon(), projection, Vec::new())
        .await
        .unwrap();
    assert!(reply(&mut kept).await.starts_with("HTTP/1.1 308"));

    // Without another answer the port closes with the lease, and it lets
    // everyone go who still waits.
    now(MAX_SNAPSHOT_AGE * 3);
    let mut waiting = ask(first, NAME).await;
    assert_silent(&mut waiting).await;
    now(Duration::from_secs(30));
    assert_let_go(&mut waiting).await;
    assert!(TcpStream::connect(first).await.is_err());
}

#[tokio::test]
async fn shared_http_keeps_every_visitor_of_an_address_that_stays() {
    const OTHER: &str = "other.example.com";
    let mut fixture = Fixture::new();
    let projection = &mut fixture.projection;
    projection.hostname_challenges.clear();
    let mut other = projection.hostname_http[0].clone();
    other.hostname = OTHER.into();
    other.addresses.remove(0);
    projection.hostname_http[0].addresses.truncate(1);
    projection.hostname_http.push(other);
    let bindings = Bound::default();
    let mut listeners = Listeners::new(
        fixture.clock.clone(),
        binder(
            bindings.clone(),
            Arc::new(AtomicBool::new(false)),
            fixture.addresses[1],
        ),
    );
    listeners.install(fixture.table()).await;
    let address = bindings.lock().unwrap()[&fixture.addresses[0]];

    // One visitor is taken from the queue just when control becomes late, and
    // the queue fills up behind it.
    let mut clients = Vec::new();
    {
        let mut next = Box::pin(listeners.next());
        assert!(futures_util::poll!(&mut next).is_pending());
        let late = nanos(MAX_SNAPSHOT_AGE);
        fixture.clock.now.store(late, Ordering::Relaxed);
        clients.push(TcpStream::connect(address).await.unwrap());
        assert!(
            tokio::time::timeout(WATCH_INTERVAL * 4, &mut next)
                .await
                .is_err()
        );
    }
    assert_eq!(listeners.waiting.len(), 1);
    for _ in 0..ACCEPT_QUEUE {
        clients.push(TcpStream::connect(address).await.unwrap());
    }
    tokio::time::timeout(LIMIT, async {
        while listeners.receiver.len() < ACCEPT_QUEUE {
            tokio::time::sleep(WATCH_INTERVAL).await;
        }
    })
    .await
    .unwrap();

    fixture.projection.hostname_http.pop();
    listeners.restrict(&fixture.table()).await;
    assert_eq!(listeners.listeners.len(), 1);
    listeners.install(fixture.table()).await;
    for _ in &clients {
        let (ip, _) = tokio::time::timeout(LIMIT, listeners.next())
            .await
            .expect("a visitor of the address that stays was dropped");
        assert_eq!(ip, fixture.addresses[0]);
    }
    listeners.stop().await;
}

#[tokio::test(start_paused = true)]
async fn shared_http_answers_a_late_request_after_the_next_answer() {
    let fixture = Fixture::new();
    let (tables, table) = watch::channel(Some(Arc::new(fixture.table())));
    let access = Access {
        clock: fixture.clock.clone(),
        address: fixture.addresses[0],
        table,
    };
    let (mut client, server) = tokio::io::duplex(4096);
    let served = tokio::spawn(serve(access, server));
    // The visitor connected in time, and its request came too late.
    fixture
        .clock
        .now
        .store(nanos(MAX_SNAPSHOT_AGE), Ordering::Relaxed);
    client
        .write_all(format!("GET /a HTTP/1.1\r\nHost: {NAME}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    // Control may stay away longer than a slow visitor may take.
    assert!(
        tokio::time::timeout(CONNECTION_TIMEOUT * 3, client.read(&mut [0]))
            .await
            .is_err()
    );
    tables.send_replace(Some(Arc::new(fixture.table())));
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 308"), "{response}");
    served.await.unwrap();
}

#[tokio::test]
async fn shared_http_two_nodes_answer_and_fenced_node_closes() {
    let first = Fixture::new();
    let mut second = Fixture::new();
    second.projection.node.node_id = Uuid::from_u128(7);
    let paths = format!("{CHALLENGE_PATH}{TOKEN}");
    let mut serving = Vec::new();
    for f in [&first, &second] {
        let bound = Bound::default();
        let engine = Engine::spawn_inner(
            f.projection.node,
            f.clock.clone(),
            Arc::new(UnusedConnector),
            binder(
                bound.clone(),
                Arc::new(AtomicBool::new(false)),
                f.addresses[1],
            ),
            false,
        )
        .unwrap();
        engine
            .reconcile(f.horizon(), f.projection.clone(), Vec::new())
            .await
            .unwrap();
        assert_eq!(engine.challenge_acknowledgement().await.unwrap(), Some(1));
        let address = bound.lock().unwrap()[&f.addresses[0]];
        serving.push((engine, address, get(address, &paths).await));
    }
    let [
        (fenced, fenced_addr, first_response),
        (healthy, healthy_addr, second_response),
    ] = serving.as_slice()
    else {
        panic!("two serving nodes expected");
    };
    assert!(first_response.starts_with("HTTP/1.1 200"));
    assert_eq!(first_response, second_response);
    let mut revoked = first.projection.clone();
    revoked.revision += 1;
    revoked.hostname_http.clear();
    revoked.hostname_challenges.clear();
    fenced.restrict(first.clock.boot, 0, revoked).await.unwrap();
    assert_eq!(fenced.challenge_acknowledgement().await.unwrap(), None);
    assert!(
        tokio::time::timeout(LIMIT, TcpStream::connect(fenced_addr))
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(get(*healthy_addr, &paths).await, *second_response);

    let mut withdrawn = second.projection;
    withdrawn.revision += 1;
    let retirement = withdrawn.hostname_http[0].listener;
    withdrawn.withdrawals.push(retirement);
    withdrawn.hostname_http.clear();
    withdrawn.hostname_challenges.clear();
    let report = healthy
        .restrict(second.clock.boot, 0, withdrawn)
        .await
        .unwrap();
    assert_eq!(report.closed, [retirement]);
    assert_eq!(healthy.challenge_acknowledgement().await.unwrap(), None);
}

#[tokio::test]
async fn shared_http_admission_stays_inside_the_node_connection_budget() {
    let fixture = Fixture::new();
    let bindings = Bound::default();
    let mut listeners = Listeners::new(
        fixture.clock.clone(),
        binder(
            bindings.clone(),
            Arc::new(AtomicBool::new(false)),
            fixture.addresses[1],
        ),
    );
    listeners.install(fixture.table()).await;
    let address = bindings.lock().unwrap()[&fixture.addresses[0]];
    let mut sockets = Vec::new();
    for _ in 0..2 + MAX_CONNECTIONS {
        let client = TcpStream::connect(address).await.unwrap();
        let (ip, stream) = tokio::time::timeout(LIMIT, listeners.next()).await.unwrap();
        sockets.push((client, ip, stream));
    }
    let mut clients = Vec::new();
    for (client, ip, stream) in sockets {
        listeners.accept(ip, stream, 2);
        clients.push(client);
        assert!(listeners.connections() <= 2);
    }
    assert_eq!(listeners.connections(), 2);
    for mut excess in clients.drain(2..) {
        assert_eq!(
            tokio::time::timeout(LIMIT, excess.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
    listeners.stop().await;
    assert_eq!(listeners.connections(), 0);
}
