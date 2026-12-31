//! The production worker behind the production engine and front, on loopback:
//! real TLS clients, a real HTTP replica, and the projection as control
//! would send it.

use super::*;
use crate::ingress::*;
use canaveral_domain::{HostnameCertificateLifetime, IngressLimits};
use futures_util::SinkExt;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};
use uuid::Uuid;

const APP: &str = "app.example.com";
const LIMIT: Duration = Duration::from_secs(20);
const MIB: usize = 1024 * 1024;

type Tls = tokio_rustls::client::TlsStream<TcpStream>;

struct TestClock(AtomicU64);

impl Clock for TestClock {
    fn sample(&self) -> Option<(Uuid, u64)> {
        Some((Uuid::from_u128(1), self.0.load(Ordering::Relaxed)))
    }
}

/// A port that answers nothing, as the port of a machine without power.
const SILENT: u16 = 1;

#[derive(Default)]
struct Loopback {
    unanswered: Arc<AtomicUsize>,
    /// How long every other port takes to accept.
    slow: Arc<AtomicU64>,
}

impl Connector for Loopback {
    fn connect<'a>(
        &'a self,
        _: &'a IngressPublication,
        backend: canaveral_domain::IngressBackend,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send + 'a>> {
        if backend.port == SILENT {
            self.unanswered.fetch_add(1, Ordering::Relaxed);
            return Box::pin(std::future::pending());
        }
        let slow = Duration::from_millis(self.slow.load(Ordering::Relaxed));
        Box::pin(async move {
            tokio::time::sleep(slow).await;
            TcpStream::connect((backend.address, backend.port)).await
        })
    }
}

use canaveral_domain::{
    Collection, INGRESS_PROJECTION_VERSION, IngressBackend, IngressProjection, IngressPublication,
    NodeActor, Object, PermanentKind, ProjectScope,
};

/// A replica that describes what it was asked.
struct Replica {
    port: u16,
    connections: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for Replica {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn replica(name: &'static str) -> Replica {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&connections);
    let task = tokio::spawn(async move {
        let mut serving = tokio::task::JoinSet::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::Relaxed);
            serving.spawn(async move {
                let _ = server::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |request| replica_answer(name, request)),
                    )
                    .with_upgrades()
                    .await;
            });
        }
    });
    Replica {
        port,
        connections,
        task,
    }
}

type ReplicaBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn replica_answer(
    name: &'static str,
    mut request: Request<Incoming>,
) -> Result<Response<ReplicaBody>, hyper::Error> {
    let full = |bytes: String| Full::new(Bytes::from(bytes)).boxed();
    Ok(match request.uri().path() {
        "/upload" => {
            let mut size = 0_usize;
            while let Some(frame) = request.body_mut().frame().await {
                size += frame?.data_ref().map_or(0, Bytes::len);
            }
            Response::new(full(format!("{size}")))
        }
        "/large" => {
            let chunk = Bytes::from(vec![7; 64 * 1024]);
            let frames = futures_util::stream::iter(
                std::iter::repeat_n(chunk, 64 * MIB / (64 * 1024))
                    .map(|chunk| Ok::<_, Infallible>(Frame::data(chunk))),
            );
            Response::new(BodyExt::boxed(StreamBody::new(frames)))
        }
        "/silent" => std::future::pending().await,
        "/socket" => {
            let key = request.headers()["sec-websocket-key"].as_bytes();
            let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key);
            let upgrade = hyper::upgrade::on(&mut request);
            tokio::spawn(async move {
                let stream = TokioIo::new(upgrade.await.unwrap());
                let mut socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
                    stream,
                    tokio_tungstenite::tungstenite::protocol::Role::Server,
                    None,
                )
                .await;
                while let Some(Ok(message)) = socket.next().await {
                    if message.is_text() && socket.send(message).await.is_err() {
                        break;
                    }
                }
            });
            Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-accept", accept)
                .body(full(String::new()))
                .unwrap()
        }
        _ => {
            let mut lines = vec![
                format!("replica: {name}"),
                format!("uri: {}", request.uri()),
            ];
            lines.extend(request.headers().iter().map(|(name, value)| {
                format!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))
            }));
            Response::builder()
                .header("keep-alive", "timeout=9")
                .header("x-replica", name)
                .body(full(lines.join("\n")))
                .unwrap()
        }
    })
}

struct Issued {
    chain: String,
    key: Vec<u8>,
}

struct Fixture {
    engine: Engine,
    clock: Arc<TestClock>,
    certificates: Arc<Certificates>,
    projection: IngressProjection,
    bound: Arc<Mutex<Option<SocketAddr>>>,
    unanswered: Arc<AtomicUsize>,
    slow: Arc<AtomicU64>,
    ca: rcgen::CertifiedIssuer<'static, rcgen::KeyPair>,
}

impl Fixture {
    async fn new(ports: &[u16]) -> Self {
        Self::with_origin(ports, None).await
    }

    async fn with_origin(ports: &[u16], origin: Option<TunnelDirectory>) -> Self {
        let mut params = rcgen::CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().unwrap())
            .unwrap();
        let node = NodeActor {
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        let listener = IngressRetirement {
            route: Object {
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(3),
                        project_id: Uuid::from_u128(4),
                    },
                    resource_kind: PermanentKind::Route,
                },
                id: Uuid::from_u128(5),
            },
            generation: 1,
        };
        let projection = IngressProjection {
            version: INGRESS_PROJECTION_VERSION,
            node,
            revision: 1,
            clock: 10,
            certificate_clock: None,
            grant_deadline: 45,
            limits: IngressLimits::default(),
            preparations: Vec::new(),
            withdrawals: Vec::new(),
            publications: Vec::new(),
            hostname_challenges: Vec::new(),
            hostname_http: Vec::new(),
            hostname_https: vec![HostnameHttpsGrant {
                listener,
                hostname: APP.into(),
                addresses: vec!["192.0.2.1".parse().unwrap()],
                certificate: HostnameCertificate {
                    attempt_id: Uuid::from_u128(6),
                    lifetime: HostnameCertificateLifetime {
                        not_before: 10,
                        expires_at: 10_000,
                    },
                },
                hostname_connections: 40,
                project_connections: 40,
            }],
            tunnel: None,
            hostname_upstreams: vec![IngressPublication {
                route: listener.route,
                generation: 1,
                port: 443,
                addresses: Vec::new(),
                assignment_id: Uuid::from_u128(7),
                source: "127.0.0.1".parse().unwrap(),
                source_slice_generation: 1,
                project_connections: 40,
                backends: (1..)
                    .zip(ports)
                    .map(|(permit, &port)| IngressBackend {
                        permit,
                        node,
                        slice_generation: 1,
                        slice_base: "10.128.0.0".parse().unwrap(),
                        address: "127.0.0.1".parse().unwrap(),
                        port,
                        valid_until: 10_000,
                    })
                    .collect(),
            }],
        };
        let clock = Arc::new(TestClock(AtomicU64::new(1)));
        let certificates = Arc::new(Certificates::default());
        let bound = Arc::new(Mutex::new(None));
        let address = Arc::clone(&bound);
        let connector = Loopback::default();
        let unanswered = Arc::clone(&connector.unanswered);
        let slow = Arc::clone(&connector.slow);
        let engine = Engine::spawn_configured(
            node,
            clock.clone(),
            Arc::new(connector),
            Box::new(|_| panic!("no port 80 grant")),
            Some((
                Box::new(move |_| {
                    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
                    *address.lock().unwrap() = Some(listener.local_addr()?);
                    Ok(listener)
                }),
                Box::new(HttpWorker::new(certificates.clone())),
            )),
            origin,
            false,
        )
        .unwrap();
        let fixture = Self {
            engine,
            clock,
            certificates,
            projection,
            bound,
            unanswered,
            slow,
            ca,
        };
        fixture.deliver(&fixture.issue(APP));
        fixture
    }

    fn issue(&self, name: &str) -> Issued {
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = rcgen::CertificateParams::new(vec![name.to_owned()])
            .unwrap()
            .signed_by(&key, &self.ca)
            .unwrap();
        Issued {
            chain: certificate.pem(),
            key: key.serialize_der(),
        }
    }

    fn deliver(&self, issued: &Issued) {
        self.certificates
            .deliver(
                &self.projection.hostname_https[0],
                &issued.chain,
                &issued.key,
            )
            .unwrap();
    }

    async fn apply(&mut self) -> Report {
        let (horizon, projection) = self.next();
        self.engine
            .reconcile(horizon, projection, Vec::new())
            .await
            .unwrap()
    }

    /// Refresh with gates that no longer admit a new connection.
    async fn lapse(&mut self) {
        let (horizon, projection) = self.next();
        let upstream = &projection.hostname_upstreams[0];
        let gates = upstream.backends.iter().map(|backend| {
            let window = GateWindow {
                accept_until: 0,
                flow_until: u64::MAX,
            };
            ((upstream.route, backend.permit), window)
        });
        let prepared = PreparedPorts {
            ports: Vec::new(),
            gates: gates.collect(),
            address_in_use: BTreeSet::new(),
        };
        self.engine
            .reconcile_prepared(horizon, projection, prepared)
            .await
            .unwrap();
    }

    fn next(&mut self) -> (Horizon, IngressProjection) {
        self.projection.revision += 1;
        self.projection.clock += 1;
        self.projection.grant_deadline += 1;
        let horizon = Horizon {
            boot: Uuid::from_u128(1),
            sent_nanos: self.clock.0.load(Ordering::Relaxed),
            lease_deadline_nanos: u64::MAX,
        };
        (horizon, self.projection.clone())
    }

    fn connector(&self, alpn: &[&[u8]]) -> tokio_rustls::TlsConnector {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca.der().clone()).unwrap();
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|name| name.to_vec()).collect();
        Arc::new(config).into()
    }

    async fn tls(&self) -> Tls {
        let address = self.bound.lock().unwrap().expect("HTTPS listener bound");
        let stream = TcpStream::connect(address).await.unwrap();
        self.connector(&[b"h2", b"http/1.1"])
            .connect(ServerName::try_from(APP).unwrap(), stream)
            .await
            .unwrap()
    }

    async fn client(&self) -> Client {
        Client::over(self.tls().await).await
    }

    /// A WebSocket that has had one answer from a replica.
    async fn socket(&self) -> WebSocketStream<Tls> {
        let (mut socket, _) =
            tokio_tungstenite::client_async(format!("wss://{APP}/socket"), self.tls().await)
                .await
                .unwrap();
        socket.send(Message::text("hello")).await.unwrap();
        let answer = tokio::time::timeout(LIMIT, socket.next()).await.unwrap();
        assert_eq!(answer.unwrap().unwrap(), Message::text("hello"));
        socket
    }
}

struct Client {
    sender: SendRequest<ReplicaBody>,
    task: JoinHandle<()>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Client {
    async fn over(tls: Tls) -> Self {
        let (sender, connection) = client::handshake(TokioIo::new(tls)).await.unwrap();
        let task = tokio::spawn(async move {
            let _ = connection.await;
        });
        Self { sender, task }
    }

    async fn get(&mut self, path: &str) -> Response<Incoming> {
        let request = Request::get(path).header("host", APP);
        self.send(request.body(empty()).unwrap()).await
    }

    async fn send(&mut self, request: Request<ReplicaBody>) -> Response<Incoming> {
        tokio::time::timeout(LIMIT, async {
            self.sender.ready().await.unwrap();
            self.sender.send_request(request).await.unwrap()
        })
        .await
        .unwrap()
    }
}

fn empty() -> ReplicaBody {
    Full::default().boxed()
}

async fn body(response: Response<Incoming>) -> String {
    let bytes = tokio::time::timeout(LIMIT, response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// Send raw bytes and read until the connection closes.
async fn raw(fixture: &Fixture, request: &str) -> String {
    let mut tls = fixture.tls().await;
    // A refused request can be answered and closed before all of it is sent.
    let _ = tls.write_all(request.as_bytes()).await;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(LIMIT, tls.read_to_end(&mut answer))
        .await
        .expect("connection stays open");
    String::from_utf8_lossy(&answer).into_owned()
}

#[tokio::test]
async fn https_forwards_to_every_ready_replica_and_describes_the_real_client() {
    let (first, second) = (replica("first").await, replica("second").await);
    let mut fixture = Fixture::new(&[first.port, second.port]).await;
    let report = fixture.apply().await;
    let listener = fixture.projection.hostname_https[0].listener;
    assert_eq!(
        report.hostnames,
        [(listener, canaveral_domain::IngressRuntimeState::Listening)]
    );

    let mut client = fixture.client().await;
    let request = Request::get("/path?query=1")
        .header("host", "APP.example.com:443")
        .header("x-forwarded-for", "203.0.113.9")
        .header("forwarded", "for=203.0.113.9")
        .header("x-real-ip", "203.0.113.9")
        .header("x_forwarded_for", "203.0.113.9")
        .header("x_real_ip", "203.0.113.9")
        .header("x-forwarded-prefix", "/claimed")
        .header("x-forwarded-port", "1")
        .header("x-forwarded-ssl", "claimed-off")
        .header("x-secret-hop", "1")
        .header("connection", "x-secret-hop")
        .header("upgrade", "h2c")
        .header("cookie", "a=b")
        .body(empty())
        .unwrap();
    let answer = client.send(request).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(!answer.headers().contains_key("keep-alive"));
    let text = body(answer).await;
    for expected in [
        "replica: first",
        "uri: /path?query=1",
        "host: app.example.com",
        "x-forwarded-for: 127.0.0.1",
        "x-forwarded-host: app.example.com",
        "x-forwarded-proto: https",
        "cookie: a=b",
    ] {
        assert!(
            text.lines().any(|line| line == expected),
            "{expected}: {text}"
        );
    }
    for hidden in [
        "203.0.113.9",
        "claimed",
        "x-forwarded-port",
        "x-secret-hop",
        "h2c",
        "upgrade",
    ] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    // The client's connection keeps its replica connection.
    assert_eq!(
        body(client.get("/").await).await.lines().next(),
        Some("replica: first")
    );
    assert_eq!(first.connections.load(Ordering::Relaxed), 1);
    let mut other = fixture.client().await;
    assert_eq!(other.get("/").await.headers()["x-replica"], "second");

    // A replica that loses its permit is left at once. The client is not.
    fixture.projection.hostname_upstreams[0].backends.remove(0);
    fixture.apply().await;
    assert_eq!(client.get("/").await.headers()["x-replica"], "second");

    // A search may send its question as the body of a GET.
    let answer = raw(
        &fixture,
        "GET /upload HTTP/1.1\r\nhost: app.example.com\r\nconnection: close\r\n\
         transfer-encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
    )
    .await;
    assert!(answer.ends_with("\r\n\r\n5"), "{answer}");
}

#[tokio::test]
async fn https_explains_what_it_refuses() {
    let working = replica("working").await;
    // A port that nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = closed.local_addr().unwrap().port();
    drop(closed);
    let mut fixture = Fixture::new(&[dead, working.port]).await;
    fixture.apply().await;
    // An unreachable replica costs a retry, not an error.
    for _ in 0..2 {
        assert_eq!(
            fixture.client().await.get("/").await.headers()["x-replica"],
            "working"
        );
    }
    for (request, status) in [
        ("GET / HTTP/1.1\r\nhost: other.example.com\r\n\r\n", "421"),
        (
            "GET / HTTP/1.1\r\nhost: app.example.com:8443\r\n\r\n",
            "421",
        ),
        (
            "GET https://other.example.com/ HTTP/1.1\r\nhost: app.example.com\r\n\r\n",
            "421",
        ),
        ("GET / HTTP/1.1\r\n\r\n", "400"),
        (
            "GET / HTTP/1.1\r\nhost: app.example.com\r\nhost: app.example.com\r\n\r\n",
            "400",
        ),
        (
            "CONNECT app.example.com:443 HTTP/1.1\r\nhost: app.example.com\r\n\r\n",
            "405",
        ),
    ] {
        let answer = raw(&fixture, request).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{request}: {answer}"
        );
    }

    fixture.projection.hostname_upstreams[0]
        .backends
        .truncate(1);
    fixture.apply().await;
    let answer = fixture.client().await.get("/").await;
    assert_eq!(answer.status(), StatusCode::BAD_GATEWAY);
    fixture.projection.hostname_upstreams[0].backends.clear();
    fixture.apply().await;
    let answer = fixture.client().await.get("/").await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.headers()["retry-after"], "5");
    assert!(
        body(answer)
            .await
            .contains("No copy of this service is ready")
    );
}

#[tokio::test]
async fn https_waits_only_once_for_a_replica_that_is_silent() {
    let working = replica("working").await;
    let mut fixture = Fixture::new(&[SILENT, working.port]).await;
    fixture.apply().await;
    let ask = async |fixture: &Fixture| {
        for _ in 0..4 {
            let answer = fixture.client().await.get("/").await;
            assert_eq!(answer.headers()["x-replica"], "working");
        }
        fixture.unanswered.load(Ordering::Relaxed)
    };
    assert_eq!(ask(&fixture).await, 1);
    assert_eq!(ask(&fixture).await, 1);
    // A slow replica is not given up for the silent one.
    fixture.slow.store(700, Ordering::Relaxed);
    assert_eq!(ask(&fixture).await, 1);
    fixture.slow.store(0, Ordering::Relaxed);
    // Later it gets another chance, for a machine that is back.
    let later = Duration::from_secs(10).as_nanos() as u64;
    fixture.clock.0.fetch_add(later, Ordering::Relaxed);
    fixture.apply().await;
    assert_eq!(ask(&fixture).await, 2);

    // The only replica is tried every time, however often it was silent.
    fixture.projection.hostname_upstreams[0]
        .backends
        .truncate(1);
    fixture.apply().await;
    assert_eq!(fixture.client().await.get("/").await.status(), 502);
    assert_eq!(fixture.unanswered.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn https_holds_a_request_while_a_refresh_is_late() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    let mut early = fixture.client().await;

    // The replica is ready, but its admission window has passed.
    fixture.lapse().await;
    let late = tokio::time::Instant::now();
    let (answer, ()) = tokio::join!(early.get("/"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        fixture.apply().await;
    });
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(late.elapsed() >= Duration::from_millis(300));
    drop(answer);

    // Without a refresh, nothing is forwarded and the visitor gets a reason.
    fixture.lapse().await;
    let answer = fixture.client().await.get("/").await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn https_carries_large_uploads_and_downloads_beside_a_stalled_client() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    // This client asks for 64 MiB and never reads the answer.
    let mut stalled = fixture.tls().await;
    stalled
        .write_all(b"GET /large HTTP/1.1\r\nhost: app.example.com\r\n\r\n")
        .await
        .unwrap();

    let chunk = Bytes::from(vec![1; 64 * 1024]);
    let count = 64 * MIB / chunk.len();
    let frames = futures_util::stream::iter(
        std::iter::repeat_n(chunk, count).map(|chunk| Ok::<_, Infallible>(Frame::data(chunk))),
    );
    let mut client = fixture.client().await;
    let request = Request::post("/upload")
        .header("host", APP)
        .header("expect", "100-continue")
        .body(BodyExt::boxed(StreamBody::new(frames)))
        .unwrap();
    assert_eq!(
        body(client.send(request).await).await,
        (64 * MIB).to_string()
    );

    let mut large = client.get("/large").await.into_body();
    let mut size = 0;
    while let Some(frame) = large.frame().await {
        size += frame.unwrap().data_ref().map_or(0, Bytes::len);
    }
    assert_eq!(size, 64 * MIB);
    drop(stalled);
}

#[tokio::test]
async fn https_websocket_echoes_and_closes_with_its_replica_or_hostname() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    let mut socket = fixture.socket().await;
    // An ordinary refresh does not disturb it.
    fixture.apply().await;
    socket.send(Message::text("still here")).await.unwrap();
    assert!(socket.next().await.unwrap().is_ok());

    let backends = std::mem::take(&mut fixture.projection.hostname_upstreams[0].backends);
    fixture.apply().await;
    let ended = async |socket: &mut WebSocketStream<Tls>| {
        let next = tokio::time::timeout(LIMIT, socket.next()).await.unwrap();
        assert!(matches!(next, None | Some(Err(_))), "{next:?}");
    };
    ended(&mut socket).await;

    fixture.projection.hostname_upstreams[0].backends = backends;
    fixture.apply().await;
    let mut socket = fixture.socket().await;
    let listener = fixture.projection.hostname_https[0].listener;
    fixture.projection.hostname_https.clear();
    fixture.projection.hostname_upstreams.clear();
    fixture.projection.withdrawals.push(listener);
    let report = fixture.apply().await;
    assert_eq!(report.closed, [listener]);
    ended(&mut socket).await;
    let address = fixture.bound.lock().unwrap().unwrap();
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn https_bounds_slow_headers_and_silence() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    let answer = raw(&fixture, "GET / HTTP/1.1\r\nhost: app").await;
    assert!(!answer.contains("200"), "{answer}");
    let large = format!(
        "GET / HTTP/1.1\r\nhost: app.example.com\r\nx-large: {}\r\n\r\n",
        "a".repeat(2 * MAX_HEADER_BYTES)
    );
    let answer = raw(&fixture, &large).await;
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 431"),
        "{answer}"
    );

    let mut client = fixture.client().await;
    let waiting = client.get("/silent");
    let advance = async {
        while replica.connections.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Past the idle limit, inside every grant.
        let idle =
            Duration::from_secs(u64::from(fixture.projection.limits.connection_idle_seconds));
        fixture.projection.limits.connection_idle_seconds = 1;
        assert!(idle > Duration::from_secs(1));
        fixture.apply().await;
        fixture.clock.0.fetch_add(1_500_000_000, Ordering::Relaxed);
    };
    let (answer, ()) = tokio::join!(waiting, advance);
    assert_eq!(answer.status(), StatusCode::GATEWAY_TIMEOUT);
}

#[tokio::test]
async fn https_renews_without_an_interruption_and_refuses_a_wrong_delivery() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    let leaf = |tls: &Tls| tls.get_ref().1.peer_certificates().unwrap()[0].clone();
    let old = leaf(&fixture.tls().await);
    let mut open = fixture.client().await;
    open.get("/").await;

    let wrong_name = fixture.issue("other.example.com");
    let renewed = fixture.issue(APP);
    let foreign_key = Issued {
        chain: renewed.chain.clone(),
        key: wrong_name.key.clone(),
    };
    fixture.projection.hostname_https[0].certificate.attempt_id = Uuid::from_u128(60);
    let grant = fixture.projection.hostname_https[0].clone();
    for bad in [&wrong_name, &foreign_key] {
        assert!(
            fixture
                .certificates
                .deliver(&grant, &bad.chain, &bad.key)
                .is_err()
        );
    }
    // Until the new certificate arrives, the old one serves.
    assert!(!fixture.certificates.holds(&grant));
    fixture.apply().await;
    assert_eq!(leaf(&fixture.tls().await), old);

    fixture.deliver(&renewed);
    fixture.apply().await;
    assert_ne!(leaf(&fixture.tls().await), old);
    assert_eq!(open.get("/").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn https_serves_up_to_its_connection_limit_at_once() {
    let replica = replica("only").await;
    let mut fixture = Fixture::new(&[replica.port]).await;
    fixture.apply().await;
    // An unused connection would close while the others still open.
    let mut sockets = Vec::new();
    for _ in 0..40 {
        sockets.push(fixture.socket().await);
    }
    let address = fixture.bound.lock().unwrap().unwrap();
    let refused = fixture
        .connector(&[])
        .connect(
            ServerName::try_from(APP).unwrap(),
            TcpStream::connect(address).await.unwrap(),
        )
        .await;
    assert!(refused.is_err());
    let report = fixture.apply().await;
    assert_eq!(
        report.hostnames[0].1,
        canaveral_domain::IngressRuntimeState::ProjectConnectionShareExhausted
    );
    sockets.pop();
    tokio::time::timeout(LIMIT, async {
        while fixture.engine.https_status().await.unwrap().hostnames[APP].admitted == 40 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fixture.client().await.get("/").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn direct_https_and_tunnel_hostnames_share_the_project_connection_limit() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(
        dir.path(),
        fs::Permissions::from_mode(crate::ingress::tunnel::DIRECTORY_MODE),
    )
    .unwrap();
    let gid = fs::metadata(dir.path()).unwrap().gid();
    let uid = rustix::process::geteuid().as_raw();
    let directory = TunnelDirectory::open_at(dir.path().to_owned(), uid, gid).unwrap();
    let replica = replica("shared").await;
    let mut fixture = Fixture::with_origin(&[replica.port], Some(directory)).await;
    fixture.projection.hostname_https[0].project_connections = 1;
    fixture.projection.hostname_upstreams[0].project_connections = 1;
    let (horizon, projection) = fixture.next();
    let direct = &projection.hostname_upstreams[0];
    let mut upstream = direct.clone();
    upstream.route.id = Uuid::new_v4();
    let gates = [direct.route, upstream.route]
        .map(|route| {
            (
                (route, 1),
                GateWindow {
                    accept_until: u64::MAX,
                    flow_until: u64::MAX,
                },
            )
        })
        .into();
    let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
    let path = dir.path().join(origin.filename());
    let report = fixture
        .engine
        .reconcile_with_tunnels(
            horizon,
            projection,
            PreparedPorts {
                ports: Vec::new(),
                address_in_use: BTreeSet::new(),
                gates,
            },
            vec![TunnelGrant {
                hostname: "second.example.com".into(),
                origin,
                upstream,
                hostname_connections: 1,
            }],
        )
        .await
        .unwrap();
    assert_eq!(report.hostnames.len(), 2);

    let mut direct = fixture.socket().await;
    let mut excess = tokio::net::UnixStream::connect(&path).await.unwrap();
    assert!(
        tokio::time::timeout(LIMIT, excess.read_u8())
            .await
            .unwrap()
            .is_err()
    );
    direct.send(Message::text("still open")).await.unwrap();
    assert_eq!(
        direct.next().await.unwrap().unwrap(),
        Message::text("still open")
    );
}
