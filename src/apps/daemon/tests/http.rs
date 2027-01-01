#![cfg(unix)]
mod common;

use canaveral_domain::*;
use canaveral_store::{
    OpenOptions, SqliteStore, StoreHealth, StoreMarker,
    replication::{
        ConsensusGate, FaultAction, MemoryNetwork, Peer, PeerIdentity, ReplicationOptions,
        TokioClock,
    },
};
use canaverald::{
    ApiPorts, BoundListener, CapabilityPorts, ControlSetReport, Diagnostics, Limits, ListenConfig,
    initialise, serve_ports,
};
use futures_util::StreamExt;
use reqwest::{Client, Method, header::HeaderMap};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpStream, sync::oneshot, task::JoinHandle};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use uuid::Uuid;

/// The API ports most tests serve: the store, the local diagnostics if any,
/// and no capability connector.
fn refusing_ports<S: Store>(store: Arc<S>, diagnostics: Option<Diagnostics<S>>) -> ApiPorts<S> {
    ApiPorts {
        store,
        diagnostics,
        capabilities: CapabilityPorts::Refusing,
    }
}

/// Serve the API and run `reconciler` against the same store in one task, as
/// a standalone node runs them. Like the daemon's composition, it starts no
/// local reconciler without the store's clock authority, and refuses with
/// `service_clock_unavailable` instead.
async fn serve_with_reconciler<S, D>(
    listener: BoundListener,
    store: Arc<S>,
    shutdown: impl std::future::Future<Output = ()>,
    mut reconciler: canaverald::reconcile::Reconciler<D>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
where
    S: Store + 'static,
    D: canaverald::workload_host::WorkloadDriver,
{
    if !store.ephemeral_clock_available().await.map_err(|error| {
        std::io::Error::other(format!("read workload clock authority: {error:?}"))
    })? {
        return Err(ErrorCode::ServiceClockUnavailable.code().into());
    }
    let signal = listener.change_signal();
    tokio::select! {
        result = serve_ports(listener, refusing_ports(Arc::clone(&store), None), shutdown) => result,
        () = reconciler.run(&*store, &signal) => unreachable!("reconciliation runs until cancellation"),
    }
}

#[path = "http/access_table.rs"]
mod access_table;
#[path = "http/apps.rs"]
mod apps;
#[path = "http/capability_routes.rs"]
mod capability_routes;
#[path = "http/ephemeral.rs"]
mod ephemeral;
#[path = "http/exchanges.rs"]
mod exchanges;
#[path = "http/hostname.rs"]
mod hostname_cases;
#[path = "http/ingress.rs"]
mod ingress_cases;
#[path = "http/operators.rs"]
mod operators;
#[path = "http/project_permissions.rs"]
mod project_permissions;
#[path = "http/recovery_key.rs"]
mod recovery_key_routes;
#[path = "http/refused_changes.rs"]
mod refused_changes;
#[path = "http/restart.rs"]
mod restart;
#[path = "http/secrets.rs"]
mod secret_cases;
#[path = "http/settings.rs"]
mod settings_routes;
#[path = "http/stack.rs"]
mod stack_cases;
#[path = "http/unknown_callers.rs"]
mod unknown_callers;
#[path = "http/volume_move.rs"]
mod volume_move;

const PASSWORD: &str = "canaveral test credential password sentinel";
const PROTOCOL: &str = "canaveral.watch.v1";
const METHODS: &[&str] = &["get", "put", "post", "patch", "delete"];

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}
fn time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn credential(kind: CredentialKind) -> String {
    kind.generate().unwrap()
}

fn contract() -> &'static Value {
    static SPEC: OnceLock<Value> = OnceLock::new();
    SPEC.get_or_init(|| {
        serde_yaml_ng::from_str(include_str!("../../../core/api/openapi.yaml")).unwrap()
    })
}

fn schema(schema: &Value) -> jsonschema::Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&json!({"components": contract()["components"], "allOf": [schema]}))
        .unwrap()
}

fn deref(schema: &Value) -> &Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => contract()
            .pointer(reference.strip_prefix('#').unwrap())
            .unwrap(),
        None => schema,
    }
}

fn uncovered_operations() -> &'static BTreeSet<String> {
    static OPERATIONS: OnceLock<BTreeSet<String>> = OnceLock::new();
    OPERATIONS.get_or_init(|| {
        let map: Value =
            serde_yaml_ng::from_str(include_str!("../../../../tools/ci/coverage.yaml")).unwrap();
        map.get("uncovered")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                entry["capability"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("api:")
                    .map(str::to_owned)
            })
            .collect()
    })
}

fn operations() -> impl Iterator<Item = (&'static str, &'static str, &'static Value)> {
    contract()["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, methods)| {
            METHODS.iter().filter_map(move |method| {
                methods.get(method).map(|op| (*method, path.as_str(), op))
            })
        })
}

fn check_schema(key: String, schema_value: &Value, value: &Value) {
    type Validators = Mutex<HashMap<String, Arc<jsonschema::Validator>>>;
    static SCHEMAS: OnceLock<Validators> = OnceLock::new();
    let validator = SCHEMAS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap()
        .entry(key.clone())
        .or_insert_with(|| Arc::new(schema(schema_value)))
        .clone();
    // Validation errors can contain credential material. Keep output generic.
    assert!(validator.is_valid(value), "response violated schema {key}");
}

struct Reply {
    status: u16,
    headers: HeaderMap,
    bytes: Vec<u8>,
}
impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| panic!("expected JSON, status {}", self.status))
    }

    fn assert_status(&self, status: u16) {
        assert_eq!(
            self.status,
            status,
            "{}",
            String::from_utf8_lossy(&self.bytes)
        );
    }

    fn code(&self, code: ErrorCode) {
        self.assert_status(code.status());
        assert_eq!(self.json()["code"], code.code());
    }

    fn validate(&self, method: &Method, url: &str) {
        let path = url.split('?').next().unwrap();
        let (_, template, op) = operations()
            .find(|(m, template, _)| {
                method.as_str().eq_ignore_ascii_case(m) && path_matches(path, template)
            })
            .unwrap_or_else(|| panic!("no OpenAPI operation for {method} {path}"));
        let status = self.status.to_string();
        let response =
            deref(op["responses"].get(&status).unwrap_or_else(|| {
                panic!("{} does not describe status {status}", op["operationId"])
            }));
        if let Some(content) = response.get("content") {
            let mime = self.headers["content-type"].to_str().unwrap();
            let body = &content[mime]["schema"];
            assert!(!body.is_null(), "unexpected content type");
            let value = self.json();
            check_schema(format!("{method} {template} {status}"), body, &value);
            if self.status >= 400 {
                let code = ErrorCode::ALL
                    .iter()
                    .find(|code| value["code"] == code.code())
                    .unwrap();
                let mut expected = json!(Problem::from(*code));
                if op["operationId"] == "installStackRelease"
                    && matches!(
                        code,
                        ErrorCode::ServiceVersionVolumeMissing
                            | ErrorCode::SecretUnresolved
                            | ErrorCode::ModelUnresolved
                            | ErrorCode::ModelNotFound
                            | ErrorCode::ModelRemoving
                    )
                    && value.get("detail").is_some()
                {
                    expected["detail"] = value["detail"].clone();
                }
                assert_eq!(value, expected, "problem response contains unexpected data");
            }
        } else {
            assert!(self.bytes.is_empty());
        }
        if let Some(headers) = response.get("headers").and_then(Value::as_object) {
            for (name, spec) in headers {
                let spec = deref(spec);
                if let Some(value) = self.headers.get(name) {
                    let value = value.to_str().unwrap();
                    let value = if spec["schema"]["type"] == "integer" {
                        json!(value.parse::<u64>().unwrap())
                    } else {
                        json!(value)
                    };
                    check_schema(
                        format!("{method} {template} {status} {name}"),
                        &spec["schema"],
                        &value,
                    );
                } else {
                    let optional = spec["required"] == false
                        || (self.status == 412 && name == "ETag")
                        || name == "Set-Cookie"
                        || (method == Method::PUT
                            && template == "/organisations/{organisationId}"
                            && name.starts_with("Canaveral-"))
                        || (name == "Canaveral-Leader"
                            && self.json()["code"] != "control_leader_required")
                        || (name == "Retry-After"
                            && (self.json()["code"] == "receipt_quota_exceeded"
                                || (self.status == 503
                                    && self.json()["code"] != "loss_retention_full")));
                    assert!(optional, "required response header {name} absent");
                }
            }
        }
    }

    fn identical_missing(&self, other: &Self) {
        self.code(ErrorCode::NotFound);
        other.code(ErrorCode::NotFound);
        self.identical_problem(other);
    }

    fn identical_problem(&self, other: &Self) {
        assert_eq!(self.status, other.status);
        for name in [
            "content-type",
            "cache-control",
            "etag",
            "content-length",
            "vary",
            "www-authenticate",
        ] {
            assert_eq!(
                self.headers.get(name),
                other.headers.get(name),
                "header {name} differs"
            );
        }
        assert_eq!(self.bytes, other.bytes);
    }
}

fn path_matches(path: &str, template: &str) -> bool {
    let a: Vec<_> = path.split('/').collect();
    let b: Vec<_> = template.split('/').collect();
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| *a == b || b.starts_with('{'))
}

#[derive(Clone, Default)]
struct Auth(Option<String>);
impl Auth {
    fn bearer(token: &str) -> Self {
        Self(Some(format!("Bearer {token}")))
    }
    fn setup(token: &str) -> Self {
        Self(Some(format!("Setup {token}")))
    }
    fn key(token: &str) -> Self {
        Self(Some(format!("ProjectKey {token}")))
    }
}

struct Server {
    base: String,
    client: Client,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}
impl Server {
    async fn start(store: Arc<MemoryStore>) -> Self {
        Self::start_at(store, ([127, 0, 0, 1], 0).into()).await
    }

    async fn start_at(store: Arc<MemoryStore>, addr: std::net::SocketAddr) -> Self {
        Self::start_with(
            store,
            ListenConfig {
                bind: addr,
                ..ListenConfig::default()
            },
        )
        .await
    }

    async fn start_with<S: Store + 'static>(store: Arc<S>, config: ListenConfig) -> Self {
        Self::start_with_health::<S, false>(store, config).await
    }

    async fn start_with_health<S: Store + 'static, const HELD: bool>(
        store: Arc<S>,
        config: ListenConfig,
    ) -> Self {
        let listener = BoundListener::bind(config).await.unwrap();
        let diagnostics = Self::fixture_diagnostics::<S, HELD>(
            store.as_ref(),
            Arc::new(hostname_cases::TxtFixture::default()),
        )
        .await;
        Self::launch(listener, store, Some(diagnostics))
    }

    async fn fixture_diagnostics<S: Store, const HELD: bool>(
        store: &S,
        hostname_resolver: Arc<dyn canaverald::HostnameTxtResolver>,
    ) -> Diagnostics<S> {
        let node = store
            .read(Query {
                actor: Actor::Internal,
                at: time(),
                kind: QueryKind::LocalNode {
                    node_id: canaverald::NodeIdentity::TRANSIENT_NODE_ID,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value;
        let View::Resource(Resource::Node(node)) = node else {
            panic!("no local fixture node")
        };
        Diagnostics {
            container_renewal: None,
            node_id: node.id,
            incarnation: node.cluster.incarnation,
            acme_directory: canaverald::acme::Directory::default(),
            hostname_resolver,
            tunnel_credentials: None,
            started: Instant::now(),
            host_enabled: node.inventory.health.is_some(),
            join_material: None,
            enrolment_address: None,
            output: None,
            clients: None,
            client_history: None,
            secrets: Some(Arc::new(secret_cases::FixtureCustody::default())),
            metrics: Arc::default(),
            systems: Arc::default(),
            offers: Arc::default(),
            images: Some(Arc::new(FixtureImages::default())),
            models: Some(model_publisher().await),
            membership: Some(Arc::new(|_, operation, _| {
                Box::pin(async move {
                    if let Some(refusal) = refused_changes::held_back(operation) {
                        return Err(refusal);
                    }
                    Ok(
                        json!({"operationId": operation, "position": {"term":1,"index":0,"leader":id(1)}}),
                    )
                })
            })),
            control_set: Some(|_| {
                Box::pin(async {
                    Ok(ControlSetReport {
                        current: ControlSetConfirmation {
                            epoch: 1,
                            term: 1,
                            index: 0,
                            leader: id(1),
                            voter_sets: vec![[id(1)].into_iter().collect()],
                        },
                        awaiting_confirmation: Vec::new(),
                        pending: None,
                        progress: Vec::new(),
                    })
                })
            }),
            health: |_| {
                Box::pin(async {
                    Ok(StoreHealth {
                        loss_retention: HELD.then(|| {
                            use canaveral_store::replication::{
                                LossRetentionHealth, LossRetentionLimits,
                            };
                            let limits = LossRetentionLimits::default();
                            LossRetentionHealth {
                                oldest_retained_slot: 12,
                                resolving_slot: 15,
                                entries: 4_096,
                                bytes: limits.max_bytes,
                                limits,
                                warning: true,
                                voters_without_proof: [id(6)].into_iter().collect(),
                            }
                        }),
                        peer_progress: Default::default(),
                        schema_version: 0,
                        raft_running: true,
                        size_bytes: 0,
                        last_applied: None,
                        snapshot_build_failures: 0,
                        snapshot_last_index: None,
                        snapshot_size_bytes: None,
                        snapshot_install_limit_bytes: 0,
                        snapshot_approaching_limit: false,
                        pending_transition: None,
                    })
                })
            },
        }
    }

    fn launch<S: Store + 'static>(
        listener: BoundListener,
        store: Arc<S>,
        mut diagnostics: Option<Diagnostics<S>>,
    ) -> Self {
        let journal = diagnostics.as_mut().map(|local| {
            let directory = tempfile::tempdir().unwrap();
            local.client_history = Some(
                canaverald::client_history::Journal::open(directory.path().join("client-history"))
                    .unwrap(),
            );
            directory
        });
        let address = listener.local_addr().unwrap();
        let (shutdown, stop) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _journal = journal;
            serve_ports(listener, refusing_ports(store, diagnostics), async {
                let _ = stop.await;
            })
            .await
            .unwrap();
        });
        Self {
            base: format!("http://{address}"),
            client: Client::builder()
                .no_proxy()
                // Only ends a request that is never answered.
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap(),
            shutdown: Some(shutdown),
            task,
        }
    }

    async fn stop(mut self) {
        let _ = self.shutdown.take().unwrap().send(());
        (&mut self.task).await.unwrap();
    }

    fn request(&self, method: Method, path: &str, auth: &Auth) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .request(method, format!("{}/api/v1{path}", self.base));
        if let Some(auth) = &auth.0 {
            req = req.header("Authorization", auth);
        }
        req
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        auth: &Auth,
        body: Option<Value>,
        version: Option<u64>,
    ) -> Reply {
        self.send_id(method, path, auth, body, version, Uuid::new_v4())
            .await
    }

    async fn send_id(
        &self,
        method: Method,
        path: &str,
        auth: &Auth,
        body: Option<Value>,
        version: Option<u64>,
        op: Uuid,
    ) -> Reply {
        let request = self
            .request(method.clone(), path, auth)
            .header("Operation-Id", op.to_string());
        let request = if let Some(version) = version {
            request.header("If-Match", format!("\"{version}\""))
        } else {
            request
        };
        let request = if let Some(body) = body {
            request.json(&body)
        } else {
            request
        };
        self.checked(request, method, path).await
    }

    async fn checked(&self, request: reqwest::RequestBuilder, method: Method, path: &str) -> Reply {
        let reply = collect(request.send().await.unwrap()).await;
        reply.validate(&method, path);
        reply
    }

    async fn watch_request(&self, path: &str, auth: &Auth, origin: Option<&str>) -> Reply {
        let mut request = self
            .request(Method::GET, path, auth)
            .header("Connection", "upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("Sec-WebSocket-Protocol", PROTOCOL);
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        self.checked(request, Method::GET, path).await
    }

    async fn enrol_device(&self, auth: &Auth, id: Uuid) -> String {
        let token = credential(CredentialKind::ClientDevice);
        self.send(
            Method::PUT,
            &format!("/me/devices/{id}"),
            auth,
            Some(json!({
                "name": "Fixture device", "platform": "linux",
                "token": token, "newRegistration": true,
            })),
            None,
        )
        .await
        .assert_status(204);
        format!("{id} {token}")
    }

    /// Asks for a connection to a service port that the API will refuse.
    async fn connect_request(&self, path: &str, auth: &Auth) -> Reply {
        self.connect_with_device(path, auth, None).await
    }

    async fn connect_with_device(&self, path: &str, auth: &Auth, device: Option<&str>) -> Reply {
        let mut request = self
            .request(Method::GET, path, auth)
            .header("Connection", "upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(device) = device {
            request = request
                .header("Sec-WebSocket-Protocol", "canaveral.connect.device.v1")
                .header("Canaveral-Client-Device", device);
        } else {
            request = request.header("Sec-WebSocket-Protocol", "canaveral.connect.v1");
        }
        self.checked(request, Method::GET, path).await
    }

    async fn watch(&self, path: &str, auth: &Auth) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
        self.try_watch(path, auth)
            .await
            .unwrap_or_else(|| panic!("watch handshake failed"))
    }

    async fn try_watch(
        &self,
        path: &str,
        auth: &Auth,
    ) -> Option<WebSocketStream<MaybeTlsStream<TcpStream>>> {
        let mut request = format!("ws{}/api/v1{path}", &self.base[4..])
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("sec-websocket-protocol", PROTOCOL.parse().unwrap());
        if let Some(auth) = &auth.0 {
            request
                .headers_mut()
                .insert("authorization", auth.parse().unwrap());
        }
        let (ws, response) = connect_async(request).await.ok()?;
        Reply {
            status: 101,
            headers: response.headers().clone(),
            bytes: Vec::new(),
        }
        .validate(&Method::GET, path);
        Some(ws)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

async fn collect(response: reqwest::Response) -> Reply {
    Reply {
        status: response.status().as_u16(),
        headers: response.headers().clone(),
        bytes: response.bytes().await.unwrap().to_vec(),
    }
}

async fn replicated_leader(
    gate: Arc<dyn ConsensusGate>,
) -> (tempfile::TempDir, MemoryNetwork, SqliteStore) {
    let path = tempfile::tempdir().unwrap();
    let network = MemoryNetwork::new(1729, Arc::new(TokioClock));
    let identity = PeerIdentity::from_marker(
        StoreMarker {
            installation_id: id(1),
            node_id: id(2),
            epoch: 1,
        },
        1,
    );
    let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
    options.gate = gate;
    let leader = SqliteStore::create_replicated(
        path.path().join("leader.db"),
        OpenOptions::default(),
        options,
    )
    .await
    .unwrap();
    (path, network, leader)
}

async fn start_replicated_http(store: Arc<SqliteStore>) -> Server {
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    Server::launch(listener, store, None)
}

async fn replicated_operator(server: &Server, setup: &str) -> (Uuid, Auth) {
    let account = server
        .send(
            Method::PUT,
            "/auth/setup",
            &Auth::default(),
            Some(setup_body(setup)),
            None,
        )
        .await;
    account.assert_status(201);
    let account = account.json()["id"].as_str().unwrap().parse().unwrap();
    let session = server
        .send(
            Method::PUT,
            &format!("/auth/sessions/{}", Uuid::new_v4()),
            &Auth::default(),
            Some(login_body(account, PASSWORD)),
            None,
        )
        .await;
    session.assert_status(201);
    (
        account,
        Auth::bearer(session.json()["token"].as_str().unwrap()),
    )
}

#[tokio::test]
async fn forwarded_write_replays_after_lost_raft_reply() {
    use canaverald::control_membership::ControlRelayGate;
    let (path, network, leader) = replicated_leader(Arc::new(ControlRelayGate)).await;
    let bootstrap =
        canaverald::initialise_durable(&leader, path.path(), "Fixture", "First", false, |_| Ok(()))
            .await
            .unwrap();
    let leader = Arc::new(leader);
    let root = start_replicated_http(Arc::clone(&leader)).await;
    let (_, operator) = replicated_operator(&root, &bootstrap.setup_credential.unwrap()).await;

    let leader_identity = PeerIdentity::from_marker(leader.marker(), 1);
    let marker = StoreMarker {
        node_id: id(3),
        ..leader.marker()
    };
    let identity = PeerIdentity::from_marker(marker, 1);
    let mut options = ReplicationOptions::new(network.attach(identity).unwrap());
    options.gate = Arc::new(ControlRelayGate);
    options.seed_peers = vec![Peer {
        identity: leader_identity,
        addresses: Vec::new(),
    }];
    let follower_directory = path.path().join("follower");
    std::fs::create_dir(&follower_directory).unwrap();
    let follower = SqliteStore::create_replicated_learner(
        follower_directory.join("store.db"),
        marker,
        options,
    )
    .await
    .unwrap();
    let revision = leader.view().await.unwrap().committed.revision.unwrap();
    let added = leader
        .add_learner(
            Peer {
                identity,
                addresses: Vec::new(),
            },
            revision,
        )
        .await
        .unwrap();
    let caught_up = async {
        while follower.health().await.unwrap().last_applied.unwrap_or(0) < added.index {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), caught_up)
        .await
        .unwrap();
    leader
        .transition(
            vec![
                [leader_identity.node_id, identity.node_id]
                    .into_iter()
                    .collect(),
            ],
            added,
        )
        .await
        .unwrap();
    let snapshot = leader.read_control_snapshot().await.unwrap().unwrap();
    let node = snapshot
        .nodes
        .iter()
        .find(|node| node.id == leader_identity.node_id)
        .unwrap();
    let actor = NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    };
    let mut public = node.cluster.identity.clone();
    public.mesh_public_key = "fixture-authorized-key".into();
    let command = Command::V2(CommandV2 {
        actor: Actor::Node(actor),
        at: time(),
        operation: Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(b"fixture local node edit"),
        }),
        if_match: Some(node.version),
        mutation: Mutation::RotateNodeIdentity {
            node: actor,
            identity: public,
        },
    });
    // The owning node can submit this command directly. A different
    // authenticated voter has no authority to relay it.
    assert!(matches!(
        follower.propose(command.clone()).await,
        Err(StoreError::Unavailable)
    ));
    let Outcome::V1(Applied::Resource(Resource::Node(rotated))) =
        leader.propose(command).await.unwrap()
    else {
        panic!("owning node could not edit its identity");
    };
    let publish_mesh = |change_control_address: bool| {
        let mut public = rotated.cluster.identity.clone();
        public.mesh_public_key =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7; 32]);
        public.endpoints.push("wg://192.0.2.7:51820".into());
        if change_control_address {
            public.endpoints.push("192.0.2.7:443".into());
        }
        Command::V2(CommandV2 {
            actor: Actor::Node(actor),
            at: time(),
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"fixture scoped mesh publication"),
            }),
            if_match: Some(rotated.version),
            mutation: Mutation::RotateNodeIdentity {
                node: actor,
                identity: public,
            },
        })
    };
    assert!(matches!(
        follower.propose(publish_mesh(false)).await,
        Err(StoreError::Unavailable)
    ));
    // This identity is a voting member. Only its owner can publish the mesh endpoint.
    assert!(matches!(
        leader.propose(publish_mesh(true)).await.unwrap(),
        Outcome::V1(Applied::Rejected(ErrorCode::Forbidden))
    ));
    assert!(matches!(
        leader.propose(publish_mesh(false)).await.unwrap(),
        Outcome::V1(Applied::Resource(Resource::Node(_)))
    ));
    let follower = Arc::new(follower);
    let remote = start_replicated_http(Arc::clone(&follower)).await;

    let path = format!("/organisations/{}", Uuid::new_v4());
    let body =
        Some(json!({"name":"Ack lost in transit","firstOwnerId":Uuid::new_v4(),"setup":null}));
    let operation = Uuid::new_v4();
    network
        .fault_next(
            leader_identity.node_id,
            identity.node_id,
            FaultAction::DropProposalReply,
        )
        .unwrap();
    let lost = remote
        .send_id(Method::PUT, &path, &operator, body.clone(), None, operation)
        .await;
    lost.code(ErrorCode::Unavailable);
    let committed = root.send(Method::GET, &path, &operator, None, None).await;
    committed.assert_status(200);
    let replay = remote
        .send_id(Method::PUT, &path, &operator, body, None, operation)
        .await;
    replay.assert_status(201);
    assert_eq!(committed.bytes, replay.bytes);
    assert_eq!(committed.headers["etag"], replay.headers["etag"]);

    remote.stop().await;
    root.stop().await;
    Arc::into_inner(follower).unwrap().shutdown().await.unwrap();
    Arc::into_inner(leader).unwrap().shutdown().await.unwrap();
}

#[tokio::test]
async fn production_relay_gate_refuses_ephemeral_submission() {
    use canaverald::control_features::{ControlFeatureRefusal, require_ephemeral_clock};
    use canaverald::control_membership::ControlRelayGate;

    let (path, _, store) = replicated_leader(Arc::new(ControlRelayGate)).await;
    canaverald::initialise_durable(&store, path.path(), "Fixture", "First", false, |_| Ok(()))
        .await
        .unwrap();
    let permit = require_ephemeral_clock(&store).await.unwrap();
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: time(),
        operation: None,
        if_match: None,
        mutation: Mutation::EditInstallation {
            name: "Fixture must remain unchanged".into(),
        },
    });
    let before = store.health().await.unwrap().last_applied;
    assert!(matches!(
        permit.propose(&store, command).await,
        Err(ControlFeatureRefusal::ControlStateUnavailable)
    ));
    assert_eq!(store.health().await.unwrap().last_applied, before);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn ephemeral_permit_requires_the_same_membership_at_submission() {
    use canaverald::control_features::{ControlFeatureRefusal, require_ephemeral_clock};

    struct ClockBoundSignIn;
    impl ConsensusGate for ClockBoundSignIn {
        fn clock_bound(&self, command: &Command) -> bool {
            matches!(
                command,
                Command::V2(CommandV2 {
                    mutation: Mutation::SignIn { .. },
                    ..
                })
            )
        }
    }

    let (path, _, store) = replicated_leader(Arc::new(ClockBoundSignIn)).await;
    let bootstrap =
        canaverald::initialise_durable(&store, path.path(), "Fixture", "First", false, |_| Ok(()))
            .await
            .unwrap();
    let setup = bootstrap.setup_credential.unwrap();
    let setup = verifier(CredentialKind::Setup, &setup);
    let account_id = setup.setup_account_id();
    let at = time();
    let command = |actor, mutation| {
        Command::V2(CommandV2 {
            actor,
            mutation,
            at,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"clock permit fixture"),
            }),
            if_match: None,
        })
    };
    let redeemed = store
        .propose(command(
            Actor::Setup(setup),
            Mutation::RedeemSetup {
                account_id,
                display_name: "Fixture".into(),
                password: PasswordHash::prepare(PASSWORD).unwrap(),
            },
        ))
        .await
        .unwrap();
    assert!(matches!(redeemed, Outcome::V1(Applied::Resource(_))));
    let sign_in = command(
        Actor::Internal,
        Mutation::SignIn {
            account_id,
            checked_version: 1,
            session_id: id(6201),
            verifier: verifier(
                CredentialKind::Session,
                &credential(CredentialKind::Session),
            ),
            expires_at: at + 1800,
        },
    );

    let stale = require_ephemeral_clock(&store).await.unwrap();
    let identity = PeerIdentity::from_marker(
        StoreMarker {
            node_id: id(3),
            ..store.marker()
        },
        1,
    );
    let revision = store
        .add_learner(
            Peer {
                identity,
                addresses: Vec::new(),
            },
            stale.revision(),
        )
        .await
        .unwrap();
    assert!(matches!(
        stale.propose(&store, sign_in.clone()).await,
        Err(ControlFeatureRefusal::ControlStateUnavailable)
    ));
    let valid = require_ephemeral_clock(&store).await.unwrap();
    assert_eq!(valid.revision(), revision);
    let receipt = valid.propose(&store, sign_in).await.unwrap();
    assert!(matches!(receipt.outcome, Outcome::V1(Applied::Session(_))));
    store.shutdown().await.unwrap();
}

async fn frame(ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) -> Value {
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let Message::Text(json) = msg else {
        panic!("expected watch text frame")
    };
    let value = serde_json::from_str(&json).unwrap();
    check_schema(
        "watch".into(),
        &json!({"$ref": "#/components/schemas/WatchMessage"}),
        &value,
    );
    value
}

async fn watch_refusal(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    reason: WatchRefusal,
) -> Vec<u8> {
    // Includes both required frames. Any upsert, checkpoint or extra frame fails.
    tokio::time::timeout(Duration::from_secs(2), async {
        let msg = ws.next().await.unwrap().unwrap();
        let Message::Text(body) = msg else { panic!("expected exactly one refusal problem") };
        let value: Value = serde_json::from_str(&body).unwrap();
        check_schema("watch".into(), &json!({"$ref": "#/components/schemas/WatchMessage"}), &value);
        assert_eq!(body.as_bytes(), serde_json::to_vec(&WatchMessage::problem(reason)).unwrap());
        let next = ws.next().await.unwrap().unwrap();
        assert!(matches!(next, Message::Close(Some(frame)) if u16::from(frame.code) == reason.close_code()));
        assert!(ws.next().await.is_none(), "traffic followed the watch close");
        body.as_bytes().to_vec()
    }).await.expect("watch refusal did not close within two seconds")
}

async fn revoked(ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) {
    watch_refusal(ws, WatchRefusal::NoAccess).await;
}

struct Fixture {
    s: Arc<MemoryStore>,
    org: Uuid,
    foreign_org: Uuid,
    project: ProjectScope,
    empty_project: ProjectScope,
    node: Uuid,
    auth: HashMap<&'static str, Auth>,
    operator_account: Uuid,
    operator: Actor,
    expired_setup: String,
    used_setup: String,
    valid_setup: String,
    key: String,
}

struct Person {
    actor: Actor,
    auth: Auth,
    account: Uuid,
}

fn verifier(kind: CredentialKind, token: &str) -> Verifier {
    kind.verifier(token).unwrap()
}

fn grant(i: u128, token: &str, expires_at: u64) -> SetupGrant {
    SetupGrant {
        id: id(i),
        verifier: verifier(CredentialKind::Setup, token),
        expires_at,
    }
}

async fn proposal(
    s: &MemoryStore,
    actor: Actor,
    mutation: Mutation,
    if_match: Option<u64>,
    at: u64,
) -> Applied {
    let Outcome::V1(applied) = s
        .propose(Command::V2(CommandV2 {
            actor,
            at,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"isolated test fixture"),
            }),
            if_match,
            mutation,
        }))
        .await
        .unwrap();
    if let Applied::Rejected(code) = applied {
        panic!("fixture rejected: {}", code.code());
    }
    applied
}

async fn person(s: &MemoryStore, setup: &str) -> Person {
    static HASH: OnceLock<PasswordHash> = OnceLock::new();
    let password = HASH
        .get_or_init(|| PasswordHash::prepare(PASSWORD).unwrap())
        .clone();
    let setup = verifier(CredentialKind::Setup, setup);
    let account = setup.setup_account_id();
    proposal(
        s,
        Actor::Setup(setup),
        Mutation::RedeemSetup {
            account_id: account,
            display_name: "Test account".into(),
            password,
        },
        None,
        time(),
    )
    .await;
    session(s, account).await
}

async fn session(s: &MemoryStore, account: Uuid) -> Person {
    let token = credential(CredentialKind::Session);
    let verifier = verifier(CredentialKind::Session, &token);
    proposal(
        s,
        Actor::Internal,
        Mutation::SignIn {
            account_id: account,
            checked_version: 1,
            session_id: Uuid::new_v4(),
            verifier,
            expires_at: time() + 1800,
        },
        None,
        time(),
    )
    .await;
    Person {
        actor: Actor::Session(verifier),
        auth: Auth::bearer(&token),
        account,
    }
}

async fn organisation(s: &MemoryStore, operator: Actor, org: Uuid, first_owner: Uuid) -> Person {
    let setup = credential(CredentialKind::Setup);
    proposal(
        s,
        operator,
        Mutation::CreateOrganisation {
            organisation_id: org,
            name: "Test organisation".into(),
            first_owner_id: first_owner,
            setup: Some(grant(200, &setup, time() + 1800)),
        },
        None,
        time(),
    )
    .await;
    person(s, &setup).await
}

async fn seat(
    s: &MemoryStore,
    owner: Actor,
    org: Uuid,
    number: u128,
    expires_at: u64,
    at: u64,
) -> String {
    let token = credential(CredentialKind::Setup);
    proposal(
        s,
        owner,
        Mutation::CreateOrganisationMember {
            organisation_id: org,
            member_id: id(number),
            role: OrganisationRole::Member,
            setup: grant(number, &token, expires_at),
        },
        None,
        at,
    )
    .await;
    token
}

async fn project(s: &MemoryStore, owner: Actor, org: Uuid, n: u128) -> ProjectScope {
    let project = ProjectScope {
        organisation_id: org,
        project_id: id(n),
    };
    proposal(
        s,
        owner,
        Mutation::CreateProject {
            project,
            name: "Test project".into(),
            first_owner_id: id(50),
        },
        None,
        time(),
    )
    .await;
    project
}

async fn project_member(
    s: &MemoryStore,
    owner: Actor,
    project: ProjectScope,
    n: u128,
    role: ProjectRole,
) {
    proposal(
        s,
        owner,
        Mutation::CreateProjectMember {
            project,
            member_id: id(n + 50),
            organisation_member_id: id(n),
            role,
        },
        None,
        time(),
    )
    .await;
}

async fn key(
    s: &MemoryStore,
    owner: Actor,
    project: ProjectScope,
    n: u128,
    actions: Vec<KeyAction>,
) -> String {
    let token = credential(CredentialKind::ProjectKey);
    proposal(
        s,
        owner,
        Mutation::CreateProjectKey {
            project,
            key_id: id(n),
            name: "Test key".into(),
            actions,
            verifier: verifier(CredentialKind::ProjectKey, &token),
        },
        None,
        time(),
    )
    .await;
    token
}

impl Fixture {
    async fn build() -> Self {
        Self::build_with_ingress(false).await
    }

    async fn build_with_ingress(ingress: bool) -> Self {
        let s = Arc::new(MemoryStore::default());
        let used_setup = if ingress {
            ingress_cases::initialise_linux(&s).await
        } else {
            let work = tempfile::tempdir().unwrap();
            initialise(&*s, work.path(), "Canaveral", "Node", false)
                .await
                .unwrap()
                .setup_credential
                .unwrap()
        };
        let operator = person(&s, &used_setup).await;
        let node = s
            .read(Query {
                actor: Actor::Internal,
                at: time(),
                kind: QueryKind::LocalNode {
                    node_id: canaverald::NodeIdentity::TRANSIENT_NODE_ID,
                },
            })
            .await
            .unwrap()
            .unwrap()
            .value;
        let View::Resource(Resource::Node(mut node)) = node else {
            panic!("initial node missing")
        };
        let node_actor = NodeActor {
            node_id: node.id,
            incarnation: node.cluster.incarnation,
        };
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        let ca = ca_params
            .self_signed(&rcgen::KeyPair::generate().unwrap())
            .unwrap();
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, ca.der());
        let Applied::Resource(Resource::Node(published)) = proposal(
            &s,
            Actor::Node(node_actor),
            Mutation::PublishControlCa {
                node: node_actor,
                ca: PublicControlCa::from_base64(&encoded).unwrap(),
                enrolment_public_key: None,
            },
            None,
            time(),
        )
        .await
        else {
            panic!("could not publish fixture CA")
        };
        let mut identity = published.cluster.identity;
        identity.mesh_public_key = "control-fixture-mesh".into();
        identity.endpoints = vec!["127.0.0.1:8000".into()];
        let outcome = proposal(
            &s,
            operator.actor,
            Mutation::RotateNodeIdentity {
                node: node_actor,
                identity,
            },
            Some(published.version),
            time(),
        )
        .await;
        if let Applied::Resource(Resource::Node(updated)) = outcome {
            node = updated;
        }
        let org = id(10);
        let foreign_org = id(20);
        let owner = organisation(&s, operator.actor, org, id(1)).await;
        let foreign = organisation(&s, operator.actor, foreign_org, id(1)).await;
        let primary = project(&s, owner.actor, org, 30).await;
        let empty_project = project(&s, owner.actor, org, 31).await;
        let other = project(&s, foreign.actor, foreign_org, 30).await;
        let mut auth = HashMap::from([
            ("operator", operator.auth),
            ("organisation_owner", owner.auth),
            ("foreign_organisation_owner", foreign.auth),
            ("unauthenticated", Auth::default()),
            ("expired_setup", Auth::default()),
            ("used_setup", Auth::default()),
            ("usable_setup", Auth::default()),
        ]);
        let mut actors = Vec::new();
        for (i, label, role) in [
            (2, "project_admin", ProjectRole::Admin),
            (3, "member", ProjectRole::Member),
            (4, "viewer", ProjectRole::Viewer),
            (5, "multi_org_member", ProjectRole::Member),
        ] {
            let setup = seat(&s, owner.actor, org, i, time() + 1800, time()).await;
            let person = person(&s, &setup).await;
            if role == ProjectRole::Viewer {
                let added = s
                    .propose_fixture_entry(
                        Command::V2(CommandV2 {
                            actor: owner.actor,
                            at: time(),
                            operation: Some(Operation {
                                id: Uuid::new_v4(),
                                fingerprint: Fingerprint::of(b"legacy viewer fixture"),
                            }),
                            if_match: None,
                            mutation: Mutation::CreateProjectMember {
                                project: primary,
                                member_id: id(i + 50),
                                organisation_member_id: id(i),
                                role,
                            },
                        }),
                        CommandRules::OwnersBuild,
                    )
                    .unwrap();
                assert!(matches!(
                    added,
                    Outcome::V1(Applied::Resource(Resource::ProjectMember(_)))
                ));
            } else {
                project_member(&s, owner.actor, primary, i, role).await;
            }
            auth.insert(label, person.auth);
            actors.push(person.actor);
        }
        let foreign_membership =
            seat(&s, foreign.actor, foreign_org, 22, time() + 1800, time()).await;
        let operator_membership =
            seat(&s, foreign.actor, foreign_org, 23, time() + 1800, time()).await;
        for (actor, token) in [
            (actors[3], foreign_membership),
            (operator.actor, operator_membership),
        ] {
            proposal(
                &s,
                actor,
                Mutation::AcceptSetup {
                    verifier: verifier(CredentialKind::Setup, &token),
                },
                None,
                time(),
            )
            .await;
        }
        auth.insert("operator_member", session(&s, operator.account).await.auth);
        let active = seat(&s, owner.actor, org, 6, time() + 1800, time()).await;
        let revoked = person(&s, &active).await;
        proposal(&s, revoked.actor, Mutation::SignOut, None, time()).await;
        auth.insert("revoked_session", revoked.auth);
        let clock = time();
        let expired_setup = seat(&s, owner.actor, org, 7, clock + 1, clock).await;
        testing::tick_to(&*s, clock + 2).await;
        proposal(
            &s,
            Actor::Node(canaveral_domain::NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            }),
            Mutation::ReportInventory {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
                inventory: node.inventory,
            },
            None,
            clock + 2,
        )
        .await;
        let valid_setup = seat(&s, owner.actor, org, 8, time() + 1800, time()).await;
        let spare = seat(&s, owner.actor, org, 9, time() + 1800, time()).await;
        person(&s, &spare).await;
        let pending = credential(CredentialKind::Setup);
        proposal(
            &s,
            operator.actor,
            Mutation::CreateOrganisation {
                organisation_id: id(11),
                name: "Pending organisation".into(),
                first_owner_id: id(1),
                setup: Some(grant(200, &pending, time() + 1800)),
            },
            None,
            time(),
        )
        .await;
        proposal(
            &s,
            actors[0],
            Mutation::Delete {
                object: Object {
                    collection: Collection::ProjectMembers { project: primary },
                    id: id(50),
                },
            },
            Some(1),
            time(),
        )
        .await;
        let key = key(
            &s,
            actors[0],
            primary,
            70,
            vec![KeyAction::ProjectRead, KeyAction::EphemeralUse],
        )
        .await;
        let lacking = self::key(&s, actors[0], primary, 71, vec![]).await;
        let other_key = self::key(&s, foreign.actor, other, 70, vec![KeyAction::ProjectRead]).await;
        auth.insert("expired_setup", Auth::setup(&expired_setup));
        auth.insert("used_setup", Auth::setup(&used_setup));
        auth.insert("usable_setup", Auth::setup(&valid_setup));
        auth.insert("project_key", Auth::key(&key));
        auth.insert("key_lacking_action", Auth::key(&lacking));
        auth.insert("foreign_project_key", Auth::key(&other_key));
        Self {
            s,
            org,
            foreign_org,
            project: primary,
            empty_project,
            node: node.id,
            auth,
            operator_account: operator.account,
            operator: operator.actor,
            expired_setup,
            used_setup,
            valid_setup,
            key,
        }
    }

    async fn serve(&self) -> Server {
        Server::start(Arc::clone(&self.s)).await
    }
    fn auth(&self, actor: &str) -> &Auth {
        &self.auth[actor]
    }
    fn project_path(&self) -> String {
        format!(
            "/organisations/{}/projects/{}",
            self.org, self.project.project_id
        )
    }
}

fn watch_path(scope: &str, f: &Fixture) -> String {
    let path = format!("/watch?scope={scope}");
    match scope {
        "organisation" => format!("{path}&organisationId={}", f.org),
        "project" => format!(
            "{path}&organisationId={}&projectId={}",
            f.org, f.project.project_id
        ),
        _ => path,
    }
}

fn setup_body(token: &str) -> Value {
    json!({"token": token, "displayName": "Test person", "password": PASSWORD})
}

fn login_body(account: Uuid, password: &str) -> Value {
    json!({"accountId": account, "password": password, "delivery": "bearer"})
}

struct Case {
    path: String,
    body: Option<Value>,
    version: Option<u64>,
}

fn ephemeral_spec() -> EphemeralSpec {
    EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: "fixture:1".into(),
        image_source: ImageSource::Installation,
        architecture: std::env::consts::ARCH.into(),
        workload_kind: WorkloadKind::General,
        resources: Resources {
            cpu_millicores: 1,
            ..Default::default()
        },
        duration_seconds: 600,
        access: BTreeSet::new(),
        priority: 1,
        level: None,
        preemptible: true,
        pause_at_end: false,
        queue_deadline: time() + 1800,
    }
}

fn ephemeral_request_id(actor: &str) -> Uuid {
    id(match actor {
        "member" => 931,
        "project_key" => 932,
        "multi_org_member" => 933,
        "ephemeral_key" => 934,
        _ => 930,
    })
}

/// The seed submits one request per role in this order, so each role's
/// request has the project's generation at its position, counting from 1.
fn ephemeral_generation(actor: &str) -> u64 {
    match actor {
        "member" => 2,
        "project_key" => 3,
        "multi_org_member" => 4,
        "ephemeral_key" => 5,
        _ => 1,
    }
}

async fn seed_ephemeral_matrix(f: &Fixture, operation: &str) {
    seed_ephemeral_matrix_with_cpu_budget(f, operation, 10).await;
}

async fn seed_ephemeral_matrix_with_cpu_budget(f: &Fixture, operation: &str, cpu_millicores: u64) {
    if !matches!(
        operation,
        "submitEphemeral"
            | "getEphemeral"
            | "explainEphemeral"
            | "cancelEphemeral"
            | "renewEphemeral"
            | "releaseEphemeral"
            | "pauseEphemeral"
            | "resumeEphemeral"
    ) {
        return;
    }
    let View::Resource(Resource::Node(local)) =
        f.s.read(Query {
            actor: Actor::Internal,
            at: time(),
            kind: QueryKind::LocalNode { node_id: f.node },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing local node")
    };
    let node = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node,
            name: None,
            tenancy: None,
            roles: Some(NodeRoles {
                control: true,
                host: BTreeSet::from([HostRole::Vm]),
            }),
            budgets: Some(NodeBudgets {
                ephemeral: Resources {
                    cpu_millicores,
                    ..Default::default()
                },
                ..Default::default()
            }),
        },
        Some(local.version),
        time(),
    )
    .await;
    if operation == "submitEphemeral" {
        return;
    }
    for role in [
        "project_admin",
        "member",
        "project_key",
        "multi_org_member",
        "ephemeral_key",
    ] {
        // Only who submitted a request may resume it.
        let submitter = if operation == "resumeEphemeral" {
            role
        } else {
            "project_admin"
        };
        let token = f.auth(submitter).0.as_deref().unwrap();
        let (_, token) = token.split_once(' ').unwrap();
        let owner = if submitter.ends_with("_key") {
            Actor::ProjectKey(verifier(CredentialKind::ProjectKey, token))
        } else {
            Actor::Session(verifier(CredentialKind::Session, token))
        };
        proposal(
            &f.s,
            owner,
            Mutation::SubmitEphemeral {
                project: f.project,
                request_id: ephemeral_request_id(role),
                spec: ephemeral_spec(),
            },
            None,
            time(),
        )
        .await;
        let pauses = matches!(operation, "pauseEphemeral" | "resumeEphemeral");
        if pauses || matches!(operation, "renewEphemeral" | "releaseEphemeral") {
            let View::EphemeralAdmission(Some(expected)) =
                f.s.read(Query {
                    actor: Actor::Node(node),
                    at: time(),
                    kind: QueryKind::PlanEphemeralAdmission,
                })
                .await
                .unwrap()
                .unwrap()
                .value
            else {
                panic!("fixture could not place ephemeral")
            };
            let lease_id = Uuid::new_v4();
            let (project, request_id) = (f.project, ephemeral_request_id(role));
            let generation = ephemeral_generation(role);
            let admit = Mutation::AdmitEphemeral { expected, lease_id };
            proposal(&f.s, Actor::Node(node), admit, None, time()).await;
            let ready = Mutation::ReadyEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                startup_millis: None,
                admitted_at: None,
            };
            let pause = Mutation::PauseEphemeral {
                project,
                request_id,
                generation,
            };
            let paused = Mutation::PausedEphemeral {
                project,
                request_id,
                generation,
                lease_id,
                files_missing: false,
            };
            let steps = [
                (Actor::Node(node), ready),
                (owner, pause),
                (Actor::Node(node), paused),
            ];
            let taken = match operation {
                "pauseEphemeral" => 1,
                "resumeEphemeral" => 3,
                _ => 0,
            };
            for (actor, step) in steps.into_iter().take(taken) {
                proposal(&f.s, actor, step, None, time()).await;
            }
        }
    }
}

fn permanent_kind(path: &str) -> Option<PermanentKind> {
    [
        PermanentKind::Vm,
        PermanentKind::Service,
        PermanentKind::Route,
    ]
    .into_iter()
    .find(|kind| path.split('/').any(|segment| segment == kind.path()))
}

fn permanent_spec(kind: PermanentKind) -> PermanentSpec {
    let image = ImageRef { id: id(990) };
    let resources = Resources {
        cpu_millicores: 100,
        ..Default::default()
    };
    let workload = match kind {
        PermanentKind::Vm => PermanentConfig::Vm(VmSpec {
            architecture: "aarch64".into(),
            resources,
            boot: VmBoot::Linux { image },
            volumes: vec![],
            secrets: vec![],
            stopped: false,
            ssh_keys: Vec::new(),
        }),
        PermanentKind::Service => PermanentConfig::Service(ServiceSpec {
            architecture: "aarch64".into(),
            replicas: 1,
            containers: vec![ServiceContainer {
                name: "web".into(),
                image: image.into(),
                resources,
                ports: vec![ServicePort {
                    name: "http".into(),
                    port: 8080,
                    clients: None,
                }],
                health_check: None,
                restart_policy: RestartPolicy::Never,
                volumes: vec![],
                secrets: vec![],
                command: None,
                args: None,
                environment: None,
                model: None,
                temporary_folders: None,
            }],
            engine: None,
            stopped: false,
            internet_access: false,
        }),
        PermanentKind::Route => PermanentConfig::Route(RouteSpec {
            listener: RouteListener::Https {
                hostname: "app.example.com".into(),
                redirect_http: None,
            },
            backend: RouteBackend::Service {
                service_id: id(991),
                port: "http".into(),
            },
            audience: RouteAudience::ProjectMembers,
        }),
    };
    PermanentSpec {
        schema_version: 1,
        name: "fixture".into(),
        workload,
    }
}

fn session_actor(auth: &Auth) -> Actor {
    let token = auth.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    Actor::Session(verifier(CredentialKind::Session, token))
}

async fn seed_permanent_matrix(f: &mut Fixture, kind: PermanentKind) {
    let owner = session_actor(f.auth("project_admin"));
    let project_token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
    f.auth.insert("permanent_key", Auth::key(&project_token));
    let mut spec = permanent_spec(kind);
    if let PermanentConfig::Service(service) = &mut spec.workload {
        service.containers[0].ports[0].clients = Some(true);
    }
    proposal(
        &f.s,
        owner,
        Mutation::CreatePermanent {
            object: Object {
                collection: Collection::Permanent {
                    project: f.project,
                    resource_kind: kind,
                },
                id: id(995),
            },
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        },
        None,
        time(),
    )
    .await;
}

/// An edited service for each actor that may go back.
async fn seed_service_versions(f: &Fixture) {
    let owner = session_actor(f.auth("project_admin"));
    for actor in ["project_admin", "permanent_key"] {
        let object = Object {
            collection: Collection::Permanent {
                project: f.project,
                resource_kind: PermanentKind::Service,
            },
            id: volume_actor_id(actor),
        };
        if actor != "project_admin" {
            let create = Mutation::CreatePermanent {
                object,
                spec: Box::new(permanent_spec(PermanentKind::Service)),
                manager: PermanentManager::Direct,
            };
            proposal(&f.s, owner, create, None, time()).await;
        }
        let edit = Mutation::EditPermanent {
            object,
            patch: json!({"name": "later"}),
            manager: PermanentManager::Direct,
        };
        proposal(&f.s, owner, edit, Some(1), time()).await;
    }
}

fn own_image_spec() -> OwnImageSpec {
    OwnImageSpec {
        name: "Our base".into(),
        architecture: "aarch64".into(),
        source: "https://images.example.com/base.qcow2".into(),
        checksum: format!("sha256:{}", "ab".repeat(32)),
        download_bytes: Some(4096),
        format: OwnImageFormat::Qcow2,
    }
}

fn volume_actor_id(actor: &str) -> Uuid {
    id(match actor {
        "member" => 996,
        "permanent_key" | "secret_key" => 997,
        "multi_org_member" => 998,
        _ => 995,
    })
}

fn app_tile() -> Value {
    json!({
        "name": "Chat", "icon": "chat", "description": "Talk to each other.",
        "opens": {"kind": "port", "port": "http"},
    })
}

fn route_case(template: &str, operation: &str, actor: &str, f: &Fixture) -> Case {
    let mut ids = HashMap::from([
        ("nodeId", f.node),
        ("organisationId", f.org),
        ("organisationMemberId", id(7)),
        ("setupId", id(7)),
        ("projectId", f.project.project_id),
        ("projectMemberId", id(53)),
        ("keyId", id(70)),
        ("sessionId", Uuid::new_v4()),
        ("deviceId", Uuid::new_v4()),
        ("accountId", f.operator_account),
        ("requestId", ephemeral_request_id(actor)),
        ("resourceId", id(995)),
        ("leaseId", id(2)),
        ("moveId", id(2)),
        (
            "joinTokenId",
            id(if actor == "operator_member" { 920 } else { 921 }),
        ),
        (
            "operatorId",
            if operation == "getOperator" {
                f.operator_account
            } else {
                id(if actor == "operator_member" { 912 } else { 913 })
            },
        ),
    ]);
    let setup = || {
        json!({
            "id": id(901), "token": credential(CredentialKind::Setup), "ttlSeconds": 1800,
        })
    };
    let name = || json!({"name": "Changed"});
    let body = match operation {
        "configureTunnel" => Some(ingress_cases::tunnel_config(0)),
        "setTunnelDelegation" => Some(ingress_cases::tunnel_delegation(f)),
        "publishTunneledHostname" => {
            ids.insert("resourceId", ingress_cases::actor_route(actor));
            Some(json!({"routeGeneration": 1}))
        }
        "setHostnameLimits" => Some(json!(HostnameLimits::default())),
        "setSharedWebListeners" => {
            Some(json!({"addresses": [ingress_cases::ADDRESS], "ports": [80, 443]}))
        }
        "moveHostnameAddress" => {
            ids.insert("resourceId", id(995));
            Some(
                json!({"sourceNodeId": f.node, "targetNodeId": id(998), "address": ingress_cases::ADDRESS}),
            )
        }
        "claimHostname" => {
            ids.insert("resourceId", ingress_cases::actor_route(actor));
            Some(json!({"routeGeneration":1, "nodes":[f.node]}))
        }
        "verifyHostname" => {
            ids.insert("resourceId", ingress_cases::actor_route(actor));
            None
        }
        "setIngressLimits" => Some(json!(IngressLimits::default())),
        "setIngressAddresses" => Some(json!({"addresses": [ingress_cases::ADDRESS]})),
        "setIngressDelegation" => Some(json!({"ranges": [{"first":9000,"last":9100}]})),
        "setIngressPermission" => {
            // Only an owner can hold the permission.
            ids.insert("projectMemberId", id(52));
            Some(json!({"allowed":true}))
        }
        "publishIngress" => {
            ids.insert("resourceId", ingress_cases::actor_route(actor));
            Some(ingress_cases::publish_body(f.node))
        }
        "manageControlMembership" => {
            Some(json!({"action":"withdraw","intentPosition":{"term":1,"index":0,"leader":id(1)}}))
        }
        "restartNode" | "shutDownNode" | "updateNodeSystem" => Some(json!({"bootId": id(1)})),
        "restartNodeService" => Some(json!({"service": "canaveral-core.service", "startId": "aa"})),
        "setNodeUpdateSettings" => Some(json!({
            "bootId": id(1), "track": "stable", "install": "night",
            "nightHours": {"from": 22, "to": 4}, "takeOlder": true,
        })),
        "setNodeRuntimes" => {
            Some(json!({"bootId": id(1), "replaces": [], "runtimes": ["containers"]}))
        }
        "goBackNodeSystem" => Some(json!({"bootId": id(1), "version": "6"})),
        "setNodeNetwork" => Some(json!({
            "bootId": id(1), "settings": {"port": "52:54:00:12:34:56"},
        })),
        "keepNodeNetwork" => Some(json!({"changeId": id(1)})),
        "addModel" => {
            ids.insert("modelId", model_actor_id(actor));
            Some(model_body(f.node))
        }
        "setModelNodes" => {
            ids.insert("modelId", model_actor_id(actor));
            Some(json!({"nodes": [f.node]}))
        }
        "getModel" | "removeModel" => {
            ids.insert("modelId", model_actor_id(actor));
            None
        }
        "createDatabase" => {
            let resource = volume_actor_id(actor);
            ids.insert("resourceId", resource);
            Some(json!({"name":format!("db-{resource}"),"engine":"sqlite"}))
        }
        "setDatabaseRunning" => {
            ids.insert("resourceId", volume_actor_id(actor));
            Some(json!({"running":false}))
        }
        "deleteDatabase" => {
            ids.insert("resourceId", volume_actor_id(actor));
            None
        }
        "bindDatabase" => {
            ids.insert("resourceId", volume_actor_id(actor));
            Some(json!({"serviceId":id(995)}))
        }
        "createSecret" => {
            let resource = volume_actor_id(actor);
            ids.insert("resourceId", resource);
            Some(secret_cases::body(&format!("secret-{resource}")))
        }
        "replaceSecret" => {
            ids.insert("resourceId", volume_actor_id(actor));
            Some(json!({"valueBase64": "YW5vdGhlcg=="}))
        }
        "deleteSecret" => {
            ids.insert("resourceId", volume_actor_id(actor));
            None
        }
        "addSystemImage" => {
            ids.insert("resourceId", volume_actor_id(actor));
            Some(serde_json::to_value(own_image_spec()).unwrap())
        }
        "removeSystemImage" => {
            ids.insert("resourceId", volume_actor_id(actor));
            None
        }
        "createVolume" => {
            ids.insert("resourceId", volume_actor_id(actor));
            Some(json!({"sizeBytes": 4096, "placement": {"kind":"scheduled"}}))
        }
        "startVolumeMove" => Some(json!({"nodeId": f.node})),
        "createVolumeSnapshot" => {
            // One volume for each caller: it takes one snapshot at a time.
            let volume = volume_actor_id(actor);
            ids.insert("resourceId", volume);
            Some(json!({"volumeId": volume}))
        }
        "editVolume" => Some(json!({"sizeBytes":8192})),
        "manageVolume" => Some(json!({"manager":{"kind":"direct"}})),
        "setVolumeSnapshotSchedule" => Some(json!({"keep": 3})),
        "showApp" => Some(app_tile()),
        "setAppFavourite" => Some(json!({"favourite": true})),
        "clearVolumeHold" | "discardVolumeCopy" => {
            let resource = if actor == "operator_member" { 996 } else { 995 };
            ids.insert("resourceId", id(resource));
            Some(json!({"copyId":id(resource + 10_000),"epoch":1}))
        }
        "deleteVolume" | "deleteVolumeSnapshot" => {
            ids.insert("resourceId", volume_actor_id(actor));
            None
        }
        "createVm" | "createService" | "createRoute" => {
            ids.insert(
                "resourceId",
                id(match actor {
                    "member" => 996,
                    "permanent_key" => 997,
                    "multi_org_member" => 998,
                    _ => 999,
                }),
            );
            Some(json!({"spec": permanent_spec(permanent_kind(template).unwrap())}))
        }
        "editVm" | "editService" | "editRoute" => {
            let mut spec = permanent_spec(permanent_kind(template).unwrap());
            spec.name = "updated".into();
            Some(json!({"spec": spec}))
        }
        "rollBackService" => {
            // The key goes back too, so it needs a service of its own. All
            // others ask for one that exists.
            if actor == "permanent_key" {
                ids.insert("resourceId", volume_actor_id(actor));
            }
            Some(json!({"generation": 1}))
        }
        "installStackRelease" => Some(json!({
            "name": "shop", "action": {"kind": "apply", "intent": id(1210), "services": [], "removals": []},
        })),
        "manageVm" | "manageService" | "manageRoute" => {
            Some(json!({"manager": {"kind": "stack", "id": id(996)}}))
        }
        "editInstallation" | "editProject" => Some(name()),
        "editNode" => Some(json!({
            "name": "Changed", "roles": {"control": true, "host": ["vm"]},
            "budgets": NodeBudgets::default(),
        })),
        "setNodeDefaults" => Some(json!({
            "roles": NodeRoles::default(), "budgets": NodeBudgets::default(),
        })),
        "setPriorityLevels" => {
            let levels = serde_json::to_value(PriorityLevels::default()).unwrap();
            Some(json!({
                "levels": levels["levels"], "defaults": levels["defaults"],
                "projectMaximum": levels["projectMaximum"],
            }))
        }
        "setProjectPriorityMaximum" => Some(json!({"level": 3})),
        "setWorkPriority" => Some(json!({"kind": "app", "id": id(995), "level": 4})),
        "changeSetting" | "changeProjectSetting" => {
            Some(json!({"key": "paused_microvm.retention", "value": 30}))
        }
        "changeNodeSetting" => Some(json!({"key": "paused_microvm.disk_budget", "value": 30})),
        "rotateNodeIdentity" => Some(json!({"meshPublicKey": "fixture-key", "endpoints": []})),
        "setNodePlacement" => {
            ids.insert("nodeId", vm_host_id(actor));
            Some(json!({"draining": true}))
        }
        "createJoinToken" => Some(json!({"token": credential(CredentialKind::Join)})),
        "removeNode" => {
            ids.insert(
                "nodeId",
                id(if actor == "operator_member" { 922 } else { 923 }),
            );
            None
        }
        "createOrganisation" => {
            ids.insert(
                "organisationId",
                id(if actor == "operator_member" { 812 } else { 902 }),
            );
            Some(json!({"name": "New organisation", "firstOwnerId": id(903), "setup": setup()}))
        }
        "editOrganisation" => Some(json!({"state": "disabled"})),
        "createOrganisationMember" => {
            ids.insert("organisationMemberId", id(901));
            Some(json!({"role": "member", "setup": setup()}))
        }
        "getOrganisationMember" | "editOrganisationMember" => {
            ids.insert("organisationMemberId", id(6));
            (operation == "editOrganisationMember").then(|| json!({"role": "member"}))
        }
        "issueSetupCredential" => {
            ids.insert("setupId", id(904));
            Some(
                json!({"memberId": id(8), "token": credential(CredentialKind::Setup), "ttlSeconds": 1800}),
            )
        }
        "issueFirstOwnerSetup" => {
            if matches!(actor, "operator" | "operator_member") {
                ids.insert("organisationId", id(11));
            }
            Some(json!({
                "id": if actor == "operator_member" { id(905) } else { id(906) },
                "token": credential(CredentialKind::Setup),
                "ttlSeconds": 1800
            }))
        }
        "createProject" => {
            ids.insert("projectId", id(906));
            Some(json!({"name": "New project", "firstOwnerId": id(907)}))
        }
        "deleteProject" => {
            ids.insert("projectId", f.empty_project.project_id);
            None
        }
        "createProjectMember" => {
            ids.insert("projectMemberId", id(908));
            Some(json!({"role": "admin", "organisationMemberId": id(9)}))
        }
        "editProjectMember" => Some(json!({"role": "admin"})),
        "createProjectKey" => {
            ids.insert("keyId", id(909));
            Some(
                json!({"name": "New key", "actions": ["project:read"], "token": credential(CredentialKind::ProjectKey)}),
            )
        }
        "submitEphemeral" => {
            let mut spec = json!(ephemeral_spec());
            spec.as_object_mut().unwrap().remove("queueDeadline");
            spec["queueTtlSeconds"] = json!(1800);
            Some(spec)
        }
        "renewEphemeral" => {
            Some(json!({"ttlSeconds": 4000, "generation": ephemeral_generation(actor)}))
        }
        "cancelEphemeral" | "releaseEphemeral" | "pauseEphemeral" | "resumeEphemeral" => {
            Some(json!({"generation": ephemeral_generation(actor)}))
        }
        "placeCanvasBlocks" => Some(json!({
            "places": [{"kind": "service", "id": id(990), "x": 340, "y": -120}]
        })),
        "setOrganisationEphemeralPolicy"
        | "setProjectEphemeralPolicy"
        | "setOrganisationEphemeralCeiling" => Some(json!(EphemeralPolicy::default())),
        "inviteOperator" => {
            Some(json!({"token": credential(CredentialKind::Setup), "ttlSeconds": 1800}))
        }
        "changePassword" => {
            Some(json!({"currentPassword": PASSWORD, "newPassword": "another long password"}))
        }
        "editMe" => Some(json!({"displayName": "New name"})),
        "bindClientDevice" => Some(json!({
            "name": "Fixture device", "platform": "linux",
            "token": credential(CredentialKind::ClientDevice), "newRegistration": true,
        })),
        "redeemSetup" => {
            let unknown;
            let token = match actor {
                "expired_setup" => &f.expired_setup,
                "used_setup" => &f.used_setup,
                "usable_setup" => &f.valid_setup,
                _ => {
                    unknown = credential(CredentialKind::Setup);
                    &unknown
                }
            };
            Some(setup_body(token))
        }
        "signIn" => Some(login_body(f.operator_account, PASSWORD)),
        _ => None,
    };
    let mut path = template
        .split('/')
        .map(|segment| {
            segment
                .strip_prefix('{')
                .and_then(|s| s.strip_suffix('}'))
                .map_or_else(
                    || segment.to_owned(),
                    |id| match id {
                        "portName" => "http".into(),
                        _ => ids[id].to_string(),
                    },
                )
        })
        .collect::<Vec<_>>()
        .join("/");
    if operation == "listStackReleases" {
        path.push_str("?name=shop");
    }
    Case {
        path,
        body,
        version: match operation {
            // The service was edited once, so it has a version to go back to.
            "rollBackService" => Some(2),
            _ => operation.starts_with("manage").then_some(1),
        },
    }
}

#[tokio::test]
async fn openapi_conformance() {
    let openapi: BTreeSet<_> = operations()
        .map(|(method, path, _)| (method.to_ascii_uppercase(), path))
        .collect();
    let router: BTreeSet<_> = canaveral_api::OPERATIONS
        .iter()
        .map(|operation| (operation.method.as_str().to_owned(), operation.path))
        .collect();
    let pending: BTreeSet<_> = operations()
        .filter(|(_, _, operation)| {
            uncovered_operations().contains(operation["operationId"].as_str().unwrap())
        })
        .map(|(method, path, _)| (method.to_ascii_uppercase(), path))
        .collect();
    assert_eq!(pending.len(), uncovered_operations().len());
    assert!(router.is_disjoint(&pending));
    assert_eq!(openapi, router.union(&pending).cloned().collect());
    let f = Fixture::build().await;
    let server = f.serve().await;
    let op = f.auth("operator");
    let path = "/installation";
    let initial = server.send(Method::GET, path, op, None, None).await;
    initial.assert_status(200);
    let edit = Some(json!({"name": "Renamed"}));
    server
        .send(Method::PATCH, path, op, edit.clone(), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(Method::PATCH, path, op, edit.clone(), Some(2))
        .await
        .code(ErrorCode::VersionConflict);
    let operation = Uuid::new_v4();
    let accepted = server
        .send_id(Method::PATCH, path, op, edit.clone(), Some(1), operation)
        .await;
    accepted.assert_status(200);
    let replayed = server
        .send_id(Method::PATCH, path, op, edit, Some(1), operation)
        .await;
    assert_eq!(replayed.bytes, accepted.bytes);
    assert_eq!(replayed.headers["etag"], accepted.headers["etag"]);
    server
        .send_id(
            Method::PATCH,
            path,
            op,
            Some(json!({"name": "Changed"})),
            Some(1),
            operation,
        )
        .await
        .code(ErrorCode::OperationConflict);
    server.stop().await;
}

/// `GET /openapi.json` answers a signed-in caller with the contract of this
/// build, byte for byte as generated, and refuses every other caller.
#[tokio::test]
async fn discovery_serves_the_contract_to_signed_in_callers() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let generated = include_str!("../../../core/api/openapi.json");
    assert_eq!(canaverald::openapi::OPENAPI_JSON, generated);
    for actor in [
        "operator",
        "organisation_owner",
        "viewer",
        "foreign_organisation_owner",
    ] {
        let reply = server
            .send(Method::GET, "/openapi.json", f.auth(actor), None, None)
            .await;
        reply.assert_status(200);
        assert_eq!(reply.headers["content-type"], "application/json", "{actor}");
        assert_eq!(reply.bytes, generated.as_bytes(), "{actor}");
    }
    let operation = contract()["paths"]["/openapi.json"]["get"].clone();
    assert_eq!(operation["operationId"], "getOpenApi");
    assert!(operation.get("security").is_some_and(|security| {
        security
            .as_array()
            .unwrap()
            .iter()
            .all(|scheme| scheme.as_object().is_some_and(|scheme| !scheme.is_empty()))
    }));
    for (actor, code) in [
        ("unauthenticated", ErrorCode::Unauthenticated),
        ("revoked_session", ErrorCode::Unauthenticated),
        ("project_key", ErrorCode::Forbidden),
    ] {
        server
            .send(Method::GET, "/openapi.json", f.auth(actor), None, None)
            .await
            .code(code);
    }
    server.stop().await;
}

/// Every bound operation reaches its handler: its path is routed, as a method
/// that no operation uses gets the router's 405 there instead of the
/// unmatched-path 404, and its own method is bound on that path, as it never
/// gets the router's 405.
#[tokio::test]
async fn every_bound_route_reaches_its_handler() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let anonymous = f.auth("unauthenticated");
    let unused = |path: String| {
        let request = server.request(Method::TRACE, &path, anonymous);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(unused("/no-such-path".into()).await, 404);
    let routes = canaveral_api::OPERATIONS;
    assert_eq!(routes.len(), operations().count());
    for operation in routes {
        let (method, template) = (operation.method.as_str(), operation.path);
        let path = template
            .split('/')
            .enumerate()
            .map(|(n, segment)| {
                if segment.starts_with('{') {
                    id(n as u128 + 1).to_string()
                } else {
                    segment.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        assert_eq!(unused(path.clone()).await, 405, "{template}");
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        let request = server.request(method.clone(), &path, anonymous);
        let status = request.send().await.unwrap().status().as_u16();
        assert_ne!(status, 405, "{method} {template}");
    }
    server.stop().await;
}

#[tokio::test]
async fn adapter_rejections_match_openapi() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let op = f.auth("operator");
    let path = "/installation";

    let unsupported = collect(server.request(Method::POST, path, op).send().await.unwrap()).await;
    unsupported.code(ErrorCode::MethodNotAllowed);
    assert_eq!(
        unsupported.headers["content-type"],
        "application/problem+json"
    );
    check_schema(
        "unsupported method".to_owned(),
        &contract()["components"]["responses"]["Problem405"]["content"]["application/problem+json"]
            ["schema"],
        &unsupported.json(),
    );

    for (content_type, body, code) in [
        (
            "text/plain",
            "{}".to_owned(),
            ErrorCode::UnsupportedMediaType,
        ),
        (
            "application/json",
            "{".repeat(17 * 1024),
            ErrorCode::PayloadTooLarge,
        ),
        (
            "application/json",
            "{".to_owned(),
            ErrorCode::InvalidRequest,
        ),
    ] {
        let method = Method::PATCH;
        let request = server
            .request(method.clone(), path, op)
            .header("Operation-Id", Uuid::new_v4().to_string())
            .header("If-Match", "\"1\"")
            .header("Content-Type", content_type)
            .body(body);
        server.checked(request, method, path).await.code(code);
    }
    server
        .send(Method::GET, "/watch?scope=installation", op, None, None)
        .await
        .code(ErrorCode::UpgradeRequired);
    server.stop().await;
}

#[tokio::test]
async fn loss_retention_condition_is_operator_only() {
    let fixture = Fixture::build().await;
    let path = "/installation/diagnostics";
    let ordinary = fixture.serve().await;
    let clear = ordinary
        .send(Method::GET, path, fixture.auth("operator"), None, None)
        .await;
    clear.assert_status(200);
    assert!(clear.json().get("lossRetention").is_none());
    ordinary.stop().await;

    let held = Server::start_with_health::<_, true>(
        Arc::clone(&fixture.s),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let operator = held
        .send(Method::GET, path, fixture.auth("operator"), None, None)
        .await;
    operator.assert_status(200);
    assert_eq!(
        operator.json()["lossRetention"],
        json!({
            "condition": "loss_retention_held",
            "oldestRetainedSlot": 12,
            "resolvingSlot": 15,
            "entries": 4_096,
            "bytes": 256 * 1024 * 1024,
            "warningBytes": 192 * 1024 * 1024,
            "maxBytes": 256 * 1024 * 1024,
            "warning": true,
            "votersWithoutProof": [id(6)]
        })
    );
    held.send(
        Method::GET,
        path,
        fixture.auth("organisation_owner"),
        None,
        None,
    )
    .await
    .code(ErrorCode::NotFound);
    held.stop().await;
}

#[tokio::test]
async fn store_failures_match_openapi() {
    let f = Fixture::build().await;
    for (failure, code) in [
        (StoreError::Corrupt, ErrorCode::Internal),
        (StoreError::Unavailable, ErrorCode::Unavailable),
        (StoreError::LossRetentionFull, ErrorCode::LossRetentionFull),
    ] {
        let server = Server::start_with(
            Arc::new(ObservedStore {
                installation_error: Some(failure),
                ..ObservedStore::new(&f)
            }),
            ListenConfig {
                bind: ([127, 0, 0, 1], 0).into(),
                ..ListenConfig::default()
            },
        )
        .await;
        let response = server
            .send(Method::GET, "/installation", f.auth("operator"), None, None)
            .await;
        response.code(code);
        if code == ErrorCode::LossRetentionFull {
            assert_eq!(response.headers["retry-after"], "60");
        }
        server.stop().await;
    }
}

#[tokio::test]
async fn nonempty_parent_and_last_owner_conflicts_match_openapi() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("organisation_owner");
    for (path, code) in [
        (f.project_path(), ErrorCode::ParentNotEmpty),
        (
            format!("/organisations/{}/members/{}", f.org, id(1)),
            ErrorCode::LastOwner,
        ),
    ] {
        let current = server.send(Method::GET, &path, owner, None, None).await;
        current.assert_status(200);
        let version = current.headers["etag"]
            .to_str()
            .unwrap()
            .trim_matches('"')
            .parse()
            .unwrap();
        server
            .send(Method::DELETE, &path, owner, None, Some(version))
            .await
            .code(code);
    }
    server.stop().await;
}

#[tokio::test]
async fn membership_fanout_boundary_rejects_without_partial_rename() {
    let f = Fixture::build().await;
    let org = id(19);
    let owner = organisation(&f.s, f.operator, org, id(1)).await;
    let mut at = time();
    let mut auth = owner.auth;
    let mut actor = owner.actor;
    let mut account_version = 1;
    let server = f.serve().await;
    for count in 1..=PHASE_ZERO_CHANGE_RETENTION {
        // Advance the committed clock and refresh the session before the
        // receipt quota fills. No real-time wait is needed for either expiry.
        if count % 200 == 0 {
            at += 2 * RECEIPT_REPLAY_WINDOW;
            for _ in 0..16 {
                testing::advance_memory_fixture_clock(&f.s, at);
            }
            let token = credential(CredentialKind::Session);
            let session = verifier(CredentialKind::Session, &token);
            proposal(
                &f.s,
                Actor::Internal,
                Mutation::SignIn {
                    account_id: owner.account,
                    checked_version: account_version,
                    session_id: id(10_000 + count as u128),
                    verifier: session,
                    expires_at: at + 1800,
                },
                None,
                at,
            )
            .await;
            auth = Auth::bearer(&token);
            actor = Actor::Session(session);
        }
        let project = ProjectScope {
            organisation_id: org,
            project_id: id(count as u128),
        };
        proposal(
            &f.s,
            actor,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: id(50),
            },
            None,
            at,
        )
        .await;
        // The organisation membership itself also counts toward the limit.
        if count >= PHASE_ZERO_CHANGE_RETENTION - 1 {
            let at_limit = count == PHASE_ZERO_CHANGE_RETENTION - 1;
            let name = if at_limit {
                "Accepted name"
            } else {
                "Rejected name"
            };
            let reply = server
                .send(
                    Method::PATCH,
                    "/me",
                    &auth,
                    Some(json!({"displayName": name})),
                    Some(account_version),
                )
                .await;
            if at_limit {
                reply.assert_status(200);
                account_version = reply.json()["version"].as_u64().unwrap();
            } else {
                reply.code(ErrorCode::MembershipFanoutExceeded);
            }
        }
    }
    let unchanged = server
        .send(Method::GET, "/me", &auth, None, None)
        .await
        .json();
    assert_eq!(unchanged["account"]["displayName"], "Accepted name");
    assert_eq!(unchanged["account"]["version"], account_version);
    for project in [1, PHASE_ZERO_CHANGE_RETENTION] {
        let path = format!(
            "/organisations/{org}/projects/{}/members/{}",
            id(project as u128),
            id(50)
        );
        let member = server
            .send(Method::GET, &path, &auth, None, None)
            .await
            .json();
        assert_eq!(member["displayName"], "Accepted name");
        assert_eq!(member["version"], if project == 1 { 2 } else { 1 });
    }
    server.stop().await;
}

#[tokio::test]
async fn first_owner_setup_receipt_replays_after_redemption() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let org = id(11);
    let path = format!("/organisations/{org}/first-owner-setup");
    let operator = f.auth("operator");
    let token = credential(CredentialKind::Setup);
    let body = json!({
        "id": id(905), "token": token, "ttlSeconds": 1800, "note": "Replacement",
    });
    let operation = Uuid::new_v4();

    server
        .send_id(
            Method::PUT,
            &path,
            operator,
            Some(body.clone()),
            None,
            operation,
        )
        .await
        .assert_status(204);
    server
        .send(
            Method::PUT,
            "/auth/setup",
            &Auth::default(),
            Some(setup_body(&token)),
            None,
        )
        .await
        .assert_status(201);
    server
        .send_id(
            Method::PUT,
            &path,
            operator,
            Some(body.clone()),
            None,
            operation,
        )
        .await
        .assert_status(204);
    server
        .send(Method::PUT, &path, operator, Some(body.clone()), None)
        .await
        .code(ErrorCode::FirstOwnerSetupComplete);
    let mut changed = body;
    changed["note"] = json!("Another note");
    server
        .send_id(Method::PUT, &path, operator, Some(changed), None, operation)
        .await
        .code(ErrorCode::OperationConflict);
    server.stop().await;
}

#[tokio::test]
async fn tenant_matrix() {
    check_tenant_matrix(|_| true).await;
}

#[tokio::test]
async fn stack_release_access_matrix() {
    check_tenant_matrix(|name| matches!(name, "listStackReleases" | "installStackRelease")).await;
}

#[tokio::test]
async fn tunnel_tenant_matrix() {
    check_tenant_matrix(|name| {
        matches!(
            name,
            "configureTunnel"
                | "getTunnel"
                | "removeTunnelProvider"
                | "setTunnelDelegation"
                | "publishTunneledHostname"
                | "getTunneledHostname"
                | "withdrawTunneledHostname"
        )
    })
    .await;
}

async fn check_tenant_matrix(select: impl Fn(&str) -> bool) {
    let mut answers = access_table::Answers::new();
    for (method, template, operation) in operations() {
        let name = operation["operationId"].as_str().unwrap();
        // These use a lease-key fixture and the live agent in capability_routes.
        // A recovery key registers once and rotates only with a signature from
        // the current key, so recovery_key_routes checks those operations.
        // The access table checks who may use either. A volume moves between two
        // nodes, which volume_move sets up and checks against the table.
        if !select(name)
            || access_table::SEPARATE.contains(&name)
            || volume_move::OPERATIONS.contains(&name)
            || uncovered_operations().contains(name)
        {
            continue;
        }
        let name = operation["operationId"].as_str().unwrap();
        let ingress = matches!(name, "publishIngress" | "withdrawIngress");
        let hostname = matches!(
            name,
            "setSharedWebListeners"
                | "moveHostnameAddress"
                | "claimHostname"
                | "getHostname"
                | "verifyHostname"
                | "withdrawHostname"
        );
        let tunnel = matches!(
            name,
            "getTunneledHostname" | "publishTunneledHostname" | "withdrawTunneledHostname"
        );
        let mut f = Fixture::build_with_ingress(ingress || hostname || tunnel).await;
        let kind = permanent_kind(template);
        if ingress {
            ingress_cases::seed(&f, name == "withdrawIngress").await;
        } else if hostname {
            ingress_cases::seed_hostnames(
                &f,
                matches!(
                    name,
                    "getHostname" | "verifyHostname" | "withdrawHostname" | "moveHostnameAddress"
                ),
            )
            .await;
        } else if tunnel {
            ingress_cases::seed_hostnames(&f, false).await;
            ingress_cases::seed_tunnel(&f, name != "publishTunneledHostname").await;
        } else if let Some(kind) = kind {
            seed_permanent_matrix(&mut f, kind).await;
        }
        if name == "setTunnelDelegation" {
            ingress_cases::seed_tunnel_provider(&f).await;
        }
        if name == "rollBackService" {
            seed_service_versions(&f).await;
        }
        let shown = template.contains("/apps");
        if shown || name == "setWorkPriority" {
            seed_permanent_matrix(&mut f, PermanentKind::Service).await;
        }
        // A member connects only to a service that they are shown.
        if (shown || name == "connectService") && name != "showApp" {
            proposal(
                &f.s,
                session_actor(f.auth("project_admin")),
                Mutation::ShowApp {
                    project: f.project,
                    service_id: id(995),
                    tile: serde_json::from_value(app_tile()).unwrap(),
                },
                None,
                time(),
            )
            .await;
        }
        if template.starts_with("/models/") && name != "addModel" {
            for actor in ["operator", "operator_member"] {
                proposal(
                    &f.s,
                    f.operator,
                    Mutation::AddModel {
                        id: model_actor_id(actor),
                        spec: Box::new(model_spec()),
                        nodes: vec![f.node],
                    },
                    None,
                    time(),
                )
                .await;
            }
        }
        if name == "connectService" {
            let owner = session_actor(f.auth("project_admin"));
            let token = key(&f.s, owner, f.project, 996, vec![KeyAction::ClientConnect]).await;
            f.auth.insert("client_key", Auth::key(&token));
        }
        let databases = template.contains("/databases");
        if databases {
            seed_permanent_matrix(&mut f, PermanentKind::Service).await;
            if name != "createDatabase" {
                for number in 995..=998 {
                    proposal(
                        &f.s,
                        session_actor(f.auth("project_admin")),
                        Mutation::CreateDatabase {
                            object: database_object(f.project, id(number)),
                            spec: DatabaseSpec {
                                name: format!("database-{number}"),
                                engine: PluginName::new("sqlite").unwrap(),
                                server: None,
                            },
                            launch: None,
                        },
                        None,
                        time(),
                    )
                    .await;
                }
            }
        }
        let snapshots = template.contains("/volume-snapshots") || name == "previewVolumeSnapshot";
        if snapshots {
            let owner = session_actor(f.auth("project_admin"));
            let token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
            f.auth.insert("permanent_key", Auth::key(&token));
            let numbers = [995, 996, 997, 998];
            let host = seed_used_volumes(&f, &numbers).await;
            if template.contains("/volume-snapshots") && name != "createVolumeSnapshot" {
                for number in numbers {
                    let object = volume_snapshot_object(f.project, id(number));
                    let volume_id = id(number);
                    let take = Mutation::CreateVolumeSnapshot { object, volume_id };
                    proposal(&f.s, owner, take, None, time()).await;
                    finish_snapshot(&f, host, number).await;
                }
            }
        }
        let secrets = template.contains("/secrets");
        if secrets {
            secret_cases::seed_matrix(&mut f, name == "createSecret").await;
        }
        if template.contains("/system-images/") {
            let owner = session_actor(f.auth("project_admin"));
            let token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
            f.auth.insert("permanent_key", Auth::key(&token));
            if name == "removeSystemImage" {
                for number in 995..=998 {
                    let add = Mutation::AddOwnImage {
                        object: own_image_object(f.project, id(number)),
                        spec: Box::new(own_image_spec()),
                    };
                    proposal(&f.s, owner, add, None, time()).await;
                }
            }
        }
        let volumes = template.contains("/volumes") && !snapshots;
        if volumes {
            let owner = session_actor(f.auth("project_admin"));
            let token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
            f.auth.insert("permanent_key", Auth::key(&token));
            if name != "createVolume" {
                for number in 995..=998 {
                    proposal(
                        &f.s,
                        owner,
                        Mutation::CreateVolume {
                            snapshot_id: None,
                            manager: Default::default(),
                            object: volume_object(f.project, id(number)),
                            spec: VolumeSpec {
                                name: String::new(),
                                size_bytes: 4096,
                                placement: VolumePlacement::Scheduled,
                            },
                        },
                        None,
                        time(),
                    )
                    .await;
                }
            }
        }
        if matches!(
            name,
            "getVolumeRecovery" | "clearVolumeHold" | "discardVolumeCopy"
        ) {
            let host = seed_volume_recovery(&f, &[995, 996]).await;
            if name == "discardVolumeCopy" {
                remove_volume_host(&f, host).await;
            }
        }
        if name == "setNodePlacement" {
            for actor in ["operator", "operator_member"] {
                seed_vm_host(&f, vm_host_id(actor)).await;
            }
        }
        if matches!(name, "removeNode" | "revokeJoinToken") {
            let View::Resource(Resource::Node(local)) =
                f.s.read(Query {
                    actor: Actor::Internal,
                    at: time(),
                    kind: QueryKind::LocalNode { node_id: f.node },
                })
                .await
                .unwrap()
                .unwrap()
                .value
            else {
                panic!("missing local node")
            };
            for (token_id, node_id) in [(id(920), id(922)), (id(921), id(923))] {
                let token = verifier(CredentialKind::Join, &credential(CredentialKind::Join));
                proposal(
                    &f.s,
                    f.operator,
                    Mutation::CreateJoinToken {
                        id: token_id,
                        verifier: token,
                        ttl_seconds: None,
                        name: None,
                        roles: None,
                    },
                    None,
                    time(),
                )
                .await;
                if name == "removeNode" {
                    proposal(
                        &f.s,
                        Actor::Join(token),
                        Mutation::EnrolNode {
                            node_id,
                            previous_incarnation: None,
                            name: "Joining node".into(),
                            inventory: local.inventory.clone(),
                            mesh_public_key: format!("fixture-{node_id}"),
                            enrolment_public_key: None,
                            endpoints: vec![],
                        },
                        None,
                        time(),
                    )
                    .await;
                }
            }
        }
        if name == "removeOperator" {
            for number in [912, 913] {
                let token = credential(CredentialKind::Setup);
                proposal(
                    &f.s,
                    f.operator,
                    Mutation::InviteOperator {
                        operator_id: id(number),
                        setup: grant(number, &token, time() + 1800),
                        note: None,
                    },
                    None,
                    time(),
                )
                .await;
            }
        }
        if name == "resumeEphemeral" {
            // This key resumes the request that it submitted itself.
            let owner = session_actor(f.auth("project_admin"));
            let token = key(&f.s, owner, f.project, 1471, vec![KeyAction::EphemeralUse]).await;
            f.auth.insert("ephemeral_key", Auth::key(&token));
        }
        seed_ephemeral_matrix(&f, name).await;
        access_table::add_callers(&mut f).await;
        let server = if name == "configureTunnel" {
            let listener = BoundListener::bind(ListenConfig {
                bind: ([127, 0, 0, 1], 0).into(),
                ..ListenConfig::default()
            })
            .await
            .unwrap();
            let mut diagnostics = Server::fixture_diagnostics::<_, false>(
                f.s.as_ref(),
                Arc::new(hostname_cases::TxtFixture::default()),
            )
            .await;
            diagnostics.tunnel_credentials = Some(Arc::new(ingress_cases::FixtureTunnelCustody));
            Server::launch(listener, Arc::clone(&f.s), Some(diagnostics))
        } else {
            f.serve().await
        };
        let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap();
        let signup = if name == "redeemSetup" {
            let org = id(12);
            Some((org, organisation(&f.s, f.operator, org, id(1)).await))
        } else {
            None
        };
        for policy in operation["x-authorization"].as_array().unwrap() {
            let produces_watch = name == "watchResources";
            let accepted = policy["actors"].as_array().unwrap();
            let table: HashMap<_, _> = f
                .auth
                .keys()
                .filter_map(|actor| Some((*actor, answers.accepts(operation, policy, actor)?)))
                .collect();
            let is_allowed = |actor| {
                if let Some(accepted) = table.get(actor) {
                    return *accepted;
                }
                let role = match actor {
                    "operator_member" => "operator",
                    "multi_org_member" => "member",
                    _ => actor,
                };
                accepted.iter().any(|entry| entry.as_str() == Some(role))
            };
            let mut actors = f.auth.keys().copied().collect::<Vec<_>>();
            // Failures must see the state before any allowed edit or deletion.
            actors.retain(|actor| *actor != "viewer");
            if name == "changePassword" {
                // The operator's change ends this session of the same account.
                actors.retain(|actor| *actor != "operator_member");
            }
            actors.sort_by_key(|actor| {
                let allowed = is_allowed(*actor);
                (allowed, allowed && access_table::added(actor), *actor)
            });
            for (index, actor) in actors.into_iter().enumerate() {
                let mut case = route_case(template, name, actor, &f);
                if name == "explainPlacement" {
                    case.path.push_str("?architecture=aarch64&role=vm&bucket=permanent&cpuMillicores=1&memoryBytes=0&diskBytes=0&gpuMemoryBytes=0");
                }
                if name == "lookupImage" {
                    case.path.push_str("?image=app:1");
                }
                if name == "lookUpModel" {
                    case.path
                        .push_str(&format!("?repository=example/tiny&revision={MODEL_COMMIT}"));
                }
                if policy["action"] == "read_service_output" {
                    case.path.push_str("?output=running");
                }
                for param in operation["parameters"].as_array().into_iter().flatten() {
                    if param["in"] == "query"
                        && param["required"] == true
                        && param["name"] == "organisationId"
                    {
                        case.path.push_str(&format!("?organisationId={}", f.org));
                    }
                }
                if produces_watch {
                    let path = watch_path(policy["scope"].as_str().unwrap(), &f);
                    let mut stream = server.watch(&path, f.auth(actor)).await;
                    if is_allowed(actor) {
                        assert_eq!(
                            frame(&mut stream).await["type"],
                            "checkpoint",
                            "watch denied for {actor}"
                        );
                    } else {
                        let refusal = match actor {
                            "unauthenticated" | "revoked_session" | "removed_key"
                            | "expired_setup" | "used_setup" | "usable_setup" => {
                                WatchRefusal::Unauthenticated
                            }
                            _ => WatchRefusal::NoAccess,
                        };
                        watch_refusal(&mut stream, refusal).await;
                    }
                    let status = match (is_allowed(actor), actor) {
                        (true, _) => 200,
                        (_, "unauthenticated" | "revoked_session" | "removed_key") => 401,
                        _ => 404,
                    };
                    answers.check(operation, policy, actor, status);
                    continue;
                }
                if ["connectService", "openVmScreen", "openVmSsh"].contains(&name) {
                    let auth = f.auth(actor);
                    let device = if name == "connectService"
                        && is_allowed(actor)
                        && auth
                            .0
                            .as_deref()
                            .is_some_and(|header| header.starts_with("Bearer "))
                    {
                        Some(server.enrol_device(auth, Uuid::new_v4()).await)
                    } else {
                        None
                    };
                    let reply = server
                        .connect_with_device(&case.path, auth, device.as_deref())
                        .await;
                    if is_allowed(actor) {
                        // The caller may have it and no copy runs.
                        reply.code(ErrorCode::ClientNoHealthyCopy);
                        answers.check(operation, policy, actor, 200);
                    } else {
                        answers.check(operation, policy, actor, reply.status);
                        assert!(
                            matches!(reply.status, 401 | 403 | 404),
                            "{actor}: {}",
                            reply.status
                        );
                        assert_ne!(reply.json()["code"], "client_port_closed", "{actor}");
                    }
                    continue;
                }
                if name == "configureTunnel" && is_allowed(actor) {
                    let current = server
                        .send(Method::GET, &case.path, f.auth(actor), None, None)
                        .await;
                    case.body = Some(ingress_cases::tunnel_config(
                        current.json()["keyRevision"].as_u64().unwrap(),
                    ));
                }
                if name == "removeTunnelProvider" {
                    if is_allowed(actor) {
                        // Each authorized session removes its own fresh setup.
                        ingress_cases::seed_tunnel_provider(&f).await;
                    }
                    case.version = Some(1);
                }
                if name == "verifyHostname" {
                    case.version = Some(1);
                    if is_allowed(actor) {
                        let current = server
                            .send(
                                Method::GET,
                                case.path.strip_suffix("/verification").unwrap(),
                                f.auth("project_admin"),
                                None,
                                None,
                            )
                            .await;
                        current.assert_status(200);
                        case.version = current.json()["generation"].as_u64();
                    }
                }
                if name == "moveHostnameAddress" {
                    case.version = Some(1);
                    let reply = server
                        .send(
                            method.clone(),
                            &case.path,
                            f.auth(actor),
                            case.body,
                            case.version,
                        )
                        .await;
                    if is_allowed(actor) {
                        // The caller can ask, but the live source cannot yield its address.
                        reply.code(ErrorCode::HostnameAddressSourceUnconfirmed);
                        answers.check(operation, policy, actor, 200);
                    } else {
                        answers.check(operation, policy, actor, reply.status);
                        assert!(matches!(reply.status, 401 | 403 | 404));
                    }
                    continue;
                }
                if (matches!(method, Method::PATCH | Method::DELETE)
                    && !matches!(
                        name,
                        "signOut"
                            | "removeClientDevice"
                            | "removeAccountClientDevice"
                            | "removeTunnelProvider"
                    )
                    && !shown)
                    || matches!(
                        name,
                        "setDatabaseRunning"
                            | "setNodePlacement"
                            | "setPriorityLevels"
                            | "setVolumeSnapshotSchedule"
                    )
                {
                    // Confirm the current version independently using the correct
                    // actor to avoid baking state changes into the matrix.
                    let reader = match name {
                        "editInstallation" | "editNode" | "editOrganisation" | "removeNode"
                        | "removeOperator" | "rotateNodeIdentity" | "setNodePlacement"
                        | "setNodeDefaults" | "setPriorityLevels" | "changeSetting"
                        | "changeNodeSetting" | "setModelNodes" | "removeModel" => {
                            f.auth("operator")
                        }
                        "editProjectMember"
                        | "deleteProjectMember"
                        | "deleteProjectKey"
                        | "changeProjectSetting" => f.auth("project_admin"),
                        "editMe" => f.auth(actor),
                        _ if kind.is_some() || volumes || snapshots || databases || secrets => {
                            f.auth("project_admin")
                        }
                        _ => f.auth("organisation_owner"),
                    };
                    if matches!(name, "revokeJoinToken" | "removeSystemImage") {
                        case.version = Some(1);
                    } else if is_allowed(actor) {
                        let current_path = case
                            .path
                            .strip_suffix("/identity")
                            .or_else(|| case.path.strip_suffix("/placement"))
                            .or_else(|| case.path.strip_suffix("/running"))
                            .or_else(|| case.path.strip_suffix("/snapshot-schedule"))
                            .unwrap_or(&case.path);
                        let current = server
                            .send(Method::GET, current_path, reader, None, None)
                            .await;
                        current.assert_status(200);
                        case.version = Some(if name == "editMe" {
                            assert!(!current.headers.contains_key("etag"));
                            current.json()["account"]["version"].as_u64().unwrap()
                        } else {
                            current.headers["etag"]
                                .to_str()
                                .unwrap()
                                .trim_matches('"')
                                .parse()
                                .unwrap()
                        });
                    } else {
                        case.version = Some(1);
                    }
                }
                if matches!(name, "removeClientDevice" | "removeAccountClientDevice")
                    && is_allowed(actor)
                {
                    let device = Uuid::parse_str(case.path.rsplit('/').next().unwrap()).unwrap();
                    let auth = f.auth(actor);
                    if name == "removeAccountClientDevice" {
                        server.enrol_device(auth, device).await;
                        let account = server.send(Method::GET, "/me", auth, None, None).await;
                        case.path = format!(
                            "/accounts/{}/devices/{device}",
                            account.json()["account"]["id"].as_str().unwrap()
                        );
                    } else {
                        server.enrol_device(auth, device).await;
                    }
                }
                let reply = {
                    let anonymous = Auth::default();
                    let mut auth = f.auth(actor);
                    if let Some((org, issuer)) = &signup {
                        if is_allowed(actor) && actor != "usable_setup" {
                            // Two sessions of the operator share an account, so
                            // put the second session's invitation in another org.
                            let org = if actor == "operator_member" {
                                f.org
                            } else {
                                *org
                            };
                            let owner = if actor == "operator_member" {
                                let token = f
                                    .auth("organisation_owner")
                                    .0
                                    .as_deref()
                                    .unwrap()
                                    .strip_prefix("Bearer ")
                                    .unwrap();
                                Actor::Session(verifier(CredentialKind::Session, token))
                            } else {
                                issuer.actor
                            };
                            let token =
                                seat(&f.s, owner, org, 300 + index as u128, time() + 1800, time())
                                    .await;
                            case.body = Some(json!({"token": token}));
                        } else {
                            auth = &anonymous;
                        }
                    }
                    server
                        .send(
                            method.clone(),
                            &case.path,
                            auth,
                            case.body.clone(),
                            case.version,
                        )
                        .await
                };
                answers.check(operation, policy, actor, reply.status);
                assert_eq!(
                    reply.status < 300,
                    is_allowed(actor),
                    "{name} {} for {actor}, status {}",
                    policy["scope"],
                    reply.status,
                );
                if matches!(
                    name,
                    "getInstallationDiagnostics"
                        | "lookUpModel"
                        | "getNodeUsage"
                        | "listNodeMetrics"
                        | "getNodeMetrics"
                        | "getNodeSystem"
                        | "restartNode"
                        | "updateNodeSystem"
                        | "setNodeUpdateSettings"
                        | "setNodeRuntimes"
                        | "goBackNodeSystem"
                        | "shutDownNode"
                        | "listNodeServices"
                        | "restartNodeService"
                        | "readNodeLog"
                        | "getNodeHardware"
                        | "getNodeNetwork"
                        | "setNodeNetwork"
                        | "keepNodeNetwork"
                        | "getControlSet"
                        | "manageControlMembership"
                        | "getJoinMaterial"
                        | "listGrantCandidates"
                        | "removeNode"
                        | "rotateNodeIdentity"
                        | "setNodePlacement"
                        | "getNodeDefaults"
                        | "setNodeDefaults"
                        | "listSettings"
                        | "changeSetting"
                        | "listNodeSettings"
                        | "changeNodeSetting"
                        | "listSettingChanges"
                        | "listJoinTokens"
                        | "createJoinToken"
                        | "revokeJoinToken"
                ) && !is_allowed(actor)
                {
                    reply.code(ErrorCode::NotFound);
                }
                if !is_allowed(actor)
                    && matches!(
                        name,
                        "getNodeDefaults"
                            | "listSettings"
                            | "listSettingChanges"
                            | "listJoinTokens"
                            | "getJoinMaterial"
                            | "getControlSet"
                            | "manageControlMembership"
                    )
                {
                    // These routes have no addressable resource ID. Compare
                    // their denial to an actual missing node on the same API.
                    let missing = server
                        .send(
                            Method::GET,
                            &format!("/nodes/{}", id(9999)),
                            f.auth("operator"),
                            None,
                            None,
                        )
                        .await;
                    reply.identical_missing(&missing);
                }
                if !is_allowed(actor)
                    && matches!(
                        name,
                        "listNodes"
                            | "getNodeUsage"
                            | "listNodeMetrics"
                            | "getNodeMetrics"
                            | "getNodeSystem"
                            | "restartNode"
                            | "updateNodeSystem"
                            | "setNodeUpdateSettings"
                            | "setNodeRuntimes"
                            | "goBackNodeSystem"
                            | "shutDownNode"
                            | "listNodeServices"
                            | "restartNodeService"
                            | "readNodeLog"
                            | "getNodeHardware"
                            | "getNodeNetwork"
                            | "setNodeNetwork"
                            | "keepNodeNetwork"
                            | "getNode"
                            | "editNode"
                            | "removeNode"
                            | "rotateNodeIdentity"
                            | "setNodePlacement"
                            | "setNodeDefaults"
                            | "changeSetting"
                            | "listNodeSettings"
                            | "changeNodeSetting"
                            | "createJoinToken"
                            | "revokeJoinToken"
                    )
                {
                    let missing = match name {
                        "getNodeUsage" => format!("/nodes/{}/usage", id(9999)),
                        "listNodeMetrics" | "getNodeMetrics" => {
                            format!("/nodes/{}/metrics", id(9999))
                        }
                        "listNodeSettings" | "changeNodeSetting" => {
                            format!("/nodes/{}/settings", id(9999))
                        }
                        "getNodeSystem" => format!("/nodes/{}/system", id(9999)),
                        "restartNode" => format!("/nodes/{}/system/restart", id(9999)),
                        "updateNodeSystem" => format!("/nodes/{}/system/update", id(9999)),
                        "setNodeUpdateSettings" => {
                            format!("/nodes/{}/system/update-settings", id(9999))
                        }
                        "setNodeRuntimes" => format!("/nodes/{}/system/runtimes", id(9999)),
                        "goBackNodeSystem" => format!("/nodes/{}/system/go-back", id(9999)),
                        "shutDownNode" => format!("/nodes/{}/system/shut-down", id(9999)),
                        "listNodeServices" => format!("/nodes/{}/system/services", id(9999)),
                        "restartNodeService" => {
                            format!("/nodes/{}/system/restart-service", id(9999))
                        }
                        "readNodeLog" => format!("/nodes/{}/system/log", id(9999)),
                        "getNodeHardware" => format!("/nodes/{}/system/hardware", id(9999)),
                        "getNodeNetwork" | "setNodeNetwork" => {
                            format!("/nodes/{}/system/network", id(9999))
                        }
                        "keepNodeNetwork" => format!("/nodes/{}/system/network/keep", id(9999)),
                        "rotateNodeIdentity" | "setNodeDefaults" | "changeSetting" => {
                            format!("/nodes/{}/identity", id(9999))
                        }
                        "setNodePlacement" => format!("/nodes/{}/placement", id(9999)),
                        "listNodes" | "getNode" | "editNode" | "removeNode" => {
                            format!("/nodes/{}", id(9999))
                        }
                        "createJoinToken" | "revokeJoinToken" => {
                            format!("/join-tokens/{}", id(9999))
                        }
                        _ => unreachable!(),
                    };
                    let operation_id = Uuid::new_v4();
                    let mut request = server
                        .request(method.clone(), &missing, f.auth(actor))
                        .header("Operation-Id", operation_id.to_string());
                    if let Some(version) = case.version {
                        request = request.header("If-Match", format!("\"{version}\""));
                    }
                    if matches!(name, "setNodeDefaults" | "changeSetting") {
                        // The singleton has no missing ID. Exercise the
                        // operator-only identity PATCH against a missing node.
                        request =
                            request.json(&json!({"meshPublicKey": "fixture-key", "endpoints": []}));
                    } else if let Some(body) = &case.body {
                        request = request.json(body);
                    }
                    let missing = collect(request.send().await.unwrap()).await;
                    if matches!(name, "listNodes" | "getNode" | "editNode") {
                        reply.identical_problem(&missing);
                    } else {
                        reply.identical_missing(&missing);
                    }
                }
                if matches!(
                    name,
                    "issueFirstOwnerSetup"
                        | "listOperators"
                        | "getOperator"
                        | "inviteOperator"
                        | "removeOperator"
                ) {
                    if is_allowed(actor) {
                        reply.assert_status(match name {
                            "listOperators" | "getOperator" => 200,
                            "inviteOperator" => 201,
                            _ => 204,
                        });
                    } else if matches!(
                        actor,
                        "unauthenticated"
                            | "revoked_session"
                            | "removed_key"
                            | "expired_setup"
                            | "used_setup"
                            | "usable_setup"
                    ) {
                        reply.code(ErrorCode::Unauthenticated);
                    } else {
                        reply.code(ErrorCode::NotFound);
                    }
                }
                if is_allowed(actor) {
                    match name {
                        "getOrganisationMember"
                        | "editOrganisationMember"
                        | "getProjectMember"
                        | "createProjectMember"
                        | "editProjectMember" => {
                            assert_eq!(reply.json()["displayName"], "Test account");
                        }
                        "createOrganisationMember" => {
                            assert_eq!(reply.json()["displayName"], Value::Null);
                        }
                        "listOrganisationMembers" | "listProjectMembers" => {
                            let body = reply.json();
                            let items = body["items"].as_array().unwrap();
                            assert!(!items.is_empty());
                            for item in items {
                                if name == "listOrganisationMembers" && item["accountId"].is_null()
                                {
                                    assert_eq!(item["displayName"], Value::Null);
                                } else {
                                    assert_eq!(item["displayName"], "Test account");
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    assert!(
                        matches!(reply.status, 401 | 403 | 404),
                        "{name} {} for {actor} failed outside authorization: {}",
                        policy["scope"],
                        reply.status
                    );
                }
                if reply.status == 404 && case.path.contains(&format!("/organisations/{}", f.org)) {
                    let missing = case.path.replace(
                        &format!("/organisations/{}", f.org),
                        &format!("/organisations/{}", id(99)),
                    );
                    let missing = server
                        .send(
                            method.clone(),
                            &missing,
                            f.auth(actor),
                            case.body,
                            case.version,
                        )
                        .await;
                    reply.identical_missing(&missing);
                }
            }
        }
        server.stop().await;
    }
    answers.finish();
    let f = Fixture::build().await;
    let server = f.serve().await;
    let auth = f.auth("organisation_owner");
    let foreign = format!("/organisations/{}", f.foreign_org);
    let missing = format!("/organisations/{}", id(999));
    server
        .send(Method::GET, &foreign, auth, None, None)
        .await
        .identical_missing(&server.send(Method::GET, &missing, auth, None, None).await);
    server.stop().await;
}

#[tokio::test]
async fn member_rename_and_invitation_note_follow_watch_visibility() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let org_owner = f.auth("organisation_owner");
    let project_admin = f.auth("project_admin");
    let mut org_watch = server
        .watch(&watch_path("organisation", &f), org_owner)
        .await;
    let mut project_watch = server
        .watch(&watch_path("project", &f), project_admin)
        .await;
    let mut viewer_watch = server
        .watch(&watch_path("project", &f), f.auth("viewer"))
        .await;
    for watch in [&mut org_watch, &mut project_watch, &mut viewer_watch] {
        assert_eq!(frame(watch).await["type"], "checkpoint");
    }

    let name = "Renamed member";
    server
        .send(
            Method::PATCH,
            "/me",
            f.auth("member"),
            Some(json!({"displayName": name})),
            Some(1),
        )
        .await
        .assert_status(200);
    for (watch, kind, member, version) in [
        (&mut org_watch, "organisation_member", id(3), 3),
        (&mut project_watch, "project_member", id(53), 2),
    ] {
        let event = frame(watch).await;
        assert_eq!(event["type"], "upsert");
        assert_eq!(event["subject"]["kind"], kind);
        assert_eq!(event["subject"]["id"], member.to_string());
        assert_eq!(event["resource"]["displayName"], name);
        assert_eq!(event["resourceVersion"], version);
    }
    // A public-to-the-project update provides a barrier for the viewer stream.
    server
        .send(
            Method::PATCH,
            &f.project_path(),
            org_owner,
            Some(json!({"name": "Project update"})),
            Some(1),
        )
        .await
        .assert_status(200);
    assert_eq!(frame(&mut viewer_watch).await["subject"]["kind"], "project");
    assert_eq!(frame(&mut org_watch).await["subject"]["kind"], "project");
    let grant = format!("{}/members/{}", f.project_path(), id(53));
    server
        .send(
            Method::PATCH,
            &grant,
            project_admin,
            Some(json!({"role": "member"})),
            Some(1),
        )
        .await
        .code(ErrorCode::VersionConflict);
    assert_eq!(
        server
            .send(
                Method::PATCH,
                &grant,
                project_admin,
                Some(json!({"role": "member"})),
                Some(2)
            )
            .await
            .json()["displayName"],
        name
    );
    server
        .send(
            Method::PATCH,
            &grant,
            project_admin,
            Some(json!({"role": "member", "displayName": name})),
            Some(3),
        )
        .await
        .code(ErrorCode::InvalidRequest);

    let audit = format!("/organisations/{}/setup-credentials", f.org);
    let invitation = format!("{audit}/{}", id(904));
    let mut input = json!({
        "memberId": id(8), "token": credential(CredentialKind::Setup), "ttlSeconds": 1800,
    });
    for bad_note in [
        " ",
        CredentialKind::Session.prefix(),
        CredentialKind::LeaseKey.prefix(),
    ] {
        input["note"] = json!(bad_note);
        server
            .send(
                Method::PUT,
                &invitation,
                org_owner,
                Some(input.clone()),
                None,
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }
    input["note"] = json!("For a new member");
    let operation = Uuid::new_v4();
    server
        .send_id(
            Method::PUT,
            &invitation,
            org_owner,
            Some(input.clone()),
            None,
            operation,
        )
        .await
        .assert_status(204);
    input["note"] = json!("Different label");
    server
        .send_id(
            Method::PUT,
            &invitation,
            org_owner,
            Some(input),
            None,
            operation,
        )
        .await
        .code(ErrorCode::OperationConflict);
    let event = frame(&mut org_watch).await;
    assert_eq!(event["subject"]["kind"], "setup_audit");
    assert_eq!(event["resource"]["note"], "For a new member");
    let page = server
        .send(Method::GET, &audit, org_owner, None, None)
        .await
        .json();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.last().unwrap()["note"], "For a new member");
    assert!(items.first().unwrap().get("note").is_none());
    for actor in ["operator", "project_admin", "foreign_organisation_owner"] {
        let response = server
            .send(Method::GET, &audit, f.auth(actor), None, None)
            .await;
        assert!(matches!(response.status, 403 | 404));
    }
    server.stop().await;
}

#[tokio::test]
async fn receipt_isolation() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let operation = Uuid::new_v4();
    let path = format!("{}/keys/{}", f.project_path(), id(120));
    let body = Some(
        json!({"name": "New key", "actions": [], "token": credential(CredentialKind::ProjectKey)}),
    );
    server
        .send_id(
            Method::PUT,
            &path,
            f.auth("project_admin"),
            body.clone(),
            None,
            operation,
        )
        .await
        .assert_status(201);
    let foreign = f.auth("foreign_organisation_owner");
    let reply = server
        .send_id(Method::PUT, &path, foreign, body.clone(), None, operation)
        .await;
    let missing = path.replace(&f.org.to_string(), &id(99).to_string());
    reply.identical_missing(
        &server
            .send_id(Method::PUT, &missing, foreign, body, None, operation)
            .await,
    );
    let body = Some(json!({"displayName": "Identical request"}));
    let a = server
        .send_id(
            Method::PATCH,
            "/me",
            f.auth("organisation_owner"),
            body.clone(),
            Some(1),
            operation,
        )
        .await;
    let b = server
        .send_id(
            Method::PATCH,
            "/me",
            f.auth("project_admin"),
            body,
            Some(1),
            operation,
        )
        .await;
    a.assert_status(200);
    b.assert_status(200);
    assert_ne!(a.json()["id"], b.json()["id"]);

    server.stop().await;
}

#[tokio::test]
async fn revoke_during_watch() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let project_admin = f.auth("project_admin");
    let member = f.auth("member");
    let path = watch_path("project", &f);
    let mut session_watch = server.watch(&path, member).await;
    assert_eq!(frame(&mut session_watch).await["type"], "checkpoint");
    server
        .send(Method::DELETE, "/auth/sessions/current", member, None, None)
        .await
        .assert_status(204);
    revoked(&mut session_watch).await;

    let mut grant_watch = server.watch(&path, f.auth("viewer")).await;
    assert_eq!(frame(&mut grant_watch).await["type"], "checkpoint");
    let member_path = format!("{}/members/{}", f.project_path(), id(54));
    server
        .send(Method::DELETE, &member_path, project_admin, None, Some(1))
        .await
        .assert_status(204);
    revoked(&mut grant_watch).await;

    let mut key_watch = server.watch(&path, f.auth("project_key")).await;
    assert_eq!(frame(&mut key_watch).await["type"], "checkpoint");
    server
        .send(
            Method::DELETE,
            &format!("{}/keys/{}", f.project_path(), id(70)),
            project_admin,
            None,
            Some(1),
        )
        .await
        .assert_status(204);
    revoked(&mut key_watch).await;

    let mut role_watch = server.watch(&path, f.auth("multi_org_member")).await;
    assert_eq!(frame(&mut role_watch).await["type"], "checkpoint");
    server
        .send(
            Method::PATCH,
            &format!("{}/members/{}", f.project_path(), id(55)),
            project_admin,
            Some(json!({"role": "admin"})),
            Some(1),
        )
        .await
        .assert_status(200);
    revoked(&mut role_watch).await;
    server.stop().await;
}

#[tokio::test]
async fn origin_checks() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let foreign = "https://foreign.invalid";
    let op = f.auth("operator");
    let path = "/installation";
    let request = server
        .request(Method::PATCH, path, op)
        .header("Origin", foreign)
        .header("Operation-Id", Uuid::new_v4().to_string())
        .header("If-Match", "\"1\"")
        .json(&json!({"name": "Changed"}));
    server
        .checked(request, Method::PATCH, path)
        .await
        .code(ErrorCode::OriginRejected);
    server
        .watch_request("/watch?scope=installation", op, Some(foreign))
        .await
        .code(ErrorCode::OriginRejected);
    let watch = "/watch?scope=installation";
    let host = server
        .request(Method::GET, watch, op)
        .header("Host", "foreign.invalid")
        .header("Connection", "upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Sec-WebSocket-Protocol", PROTOCOL);
    server
        .checked(host, Method::GET, watch)
        .await
        .code(ErrorCode::OriginRejected);

    let path = format!("/auth/sessions/{}", Uuid::new_v4());
    let login = || {
        server.request(Method::PUT, &path, &Auth::default())
        .header("Operation-Id", Uuid::new_v4().to_string())
        .json(&json!({"accountId": f.operator_account, "password": PASSWORD, "delivery": "cookie"}))
    };
    server
        .checked(login(), Method::PUT, &path)
        .await
        .code(ErrorCode::OriginRejected);
    let result = server
        .checked(login().header("Origin", &server.base), Method::PUT, &path)
        .await;
    result.assert_status(201);
    let cookie = result.headers["set-cookie"].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains("Path=/api/v1")
    );
    assert!(!cookie.contains("Secure"));
    let cookie = cookie.split(';').next().unwrap();
    let path = "/auth/sessions/current";
    let logout = || {
        server
            .request(Method::DELETE, path, &Auth::default())
            .header("Cookie", cookie)
            .header("Operation-Id", Uuid::new_v4().to_string())
    };
    server
        .checked(logout(), Method::DELETE, path)
        .await
        .code(ErrorCode::OriginRejected);
    server
        .checked(logout().header("Origin", foreign), Method::DELETE, path)
        .await
        .code(ErrorCode::OriginRejected);
    let watch = "/watch?scope=installation";
    let request = server
        .request(Method::GET, watch, &Auth::default())
        .header("Cookie", cookie)
        .header("Connection", "upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Sec-WebSocket-Protocol", PROTOCOL);
    server
        .checked(request, Method::GET, watch)
        .await
        .code(ErrorCode::OriginRejected);
    let logged_out = server
        .checked(
            logout().header("Origin", &server.base),
            Method::DELETE,
            path,
        )
        .await;
    logged_out.assert_status(204);
    assert!(
        logged_out.headers["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    server.stop().await;
}

#[tokio::test]
async fn a_request_that_names_an_account_is_only_for_its_session() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let path = format!("/auth/sessions/{}", Uuid::new_v4());
    let login = server
        .request(Method::PUT, &path, &Auth::default())
        .header("Operation-Id", Uuid::new_v4().to_string())
        .header("Origin", &server.base)
        .json(&json!({
            "accountId": f.operator_account, "password": PASSWORD, "delivery": "cookie",
        }));
    let login = server.checked(login, Method::PUT, &path).await;
    login.assert_status(201);
    let cookie = login.headers["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap();
    let own = f.operator_account.to_string();
    let other = Uuid::new_v4().to_string();
    let named = |method: Method, path: &str, account: &str| {
        server
            .request(method, path, &Auth::default())
            .header("Cookie", cookie)
            .header("Origin", &server.base)
            .header("Canaveral-Account", account)
    };

    let me = "/me";
    let read = |account: &str| server.checked(named(Method::GET, me, account), Method::GET, me);
    read(&own).await.assert_status(200);
    read(&other).await.code(ErrorCode::Unauthenticated);
    read("someone").await.code(ErrorCode::InvalidRequest);

    // The cookie is of someone else by now: nothing changes in their name.
    let installation = "/installation";
    let rename = |account: &str| {
        let request = named(Method::PATCH, installation, account)
            .header("Operation-Id", Uuid::new_v4().to_string())
            .header("If-Match", "\"1\"")
            .json(&json!({"name": "Changed"}));
        server.checked(request, Method::PATCH, installation)
    };
    rename(&other).await.code(ErrorCode::Unauthenticated);
    rename(&own).await.assert_status(200);

    // Nor does a page that is out of date sign them out.
    let current = "/auth/sessions/current";
    let logout = |account: &str| {
        let request = named(Method::DELETE, current, account)
            .header("Operation-Id", Uuid::new_v4().to_string());
        server.checked(request, Method::DELETE, current)
    };
    let refused = logout(&other).await;
    assert!(!refused.headers.contains_key("set-cookie"));
    refused.code(ErrorCode::Unauthenticated);
    read(&own).await.assert_status(200);

    // A browser gives a WebSocket no headers of its own, only subprotocols.
    let watch = |account: &str| {
        let mut request = format!("ws{}/api/v1/watch?scope=installation", &server.base[4..])
            .into_client_request()
            .unwrap();
        let protocols = format!("{PROTOCOL}, canaveral.account.{account}");
        for (name, value) in [
            ("sec-websocket-protocol", protocols.as_str()),
            ("cookie", cookie),
            ("origin", server.base.as_str()),
        ] {
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        connect_async(request)
    };
    let (mut own_watch, response) = watch(&own).await.unwrap();
    assert_eq!(response.headers()["sec-websocket-protocol"], PROTOCOL);
    assert_eq!(frame(&mut own_watch).await["type"], "checkpoint");
    let (mut other_watch, _) = watch(&other).await.unwrap();
    let refused = frame(&mut other_watch).await;
    assert_eq!(refused["problem"]["code"], "unauthenticated");
    assert!(watch("someone").await.is_err());

    // Another site is refused as such, before its session is looked at.
    let foreign = server
        .request(Method::GET, me, &Auth::default())
        .header("Cookie", cookie)
        .header("Origin", "https://foreign.invalid")
        .header("Canaveral-Account", &own);
    server
        .checked(foreign, Method::GET, me)
        .await
        .code(ErrorCode::OriginRejected);

    // A project key belongs to no account.
    let project = f.project_path();
    let request = server
        .request(Method::GET, &project, f.auth("project_key"))
        .header("Canaveral-Account", &own);
    server
        .checked(request, Method::GET, &project)
        .await
        .code(ErrorCode::Unauthenticated);

    logout(&own).await.assert_status(204);
    read(&own).await.code(ErrorCode::Unauthenticated);
    server.stop().await;
}

#[tokio::test]
async fn setup_credential_once() {
    let f = Fixture::build().await;
    let work = tempfile::tempdir().unwrap();
    assert!(
        initialise(&*f.s, work.path(), "Again", "Again", false)
            .await
            .unwrap()
            .setup_credential
            .is_none()
    );
    let server = f.serve().await;
    let path = "/auth/setup";
    let operation = Uuid::new_v4();
    let body = Some(setup_body(&f.valid_setup));
    let auth = Auth::default();
    let first = server
        .send_id(Method::PUT, path, &auth, body.clone(), None, operation)
        .await;
    first.assert_status(201);
    assert_eq!(
        first.json()["id"],
        verifier(CredentialKind::Setup, &f.valid_setup)
            .setup_account_id()
            .to_string()
    );
    let used = server
        .send_id(Method::PUT, path, &auth, body, None, operation)
        .await;
    used.code(ErrorCode::InvalidCredentials);
    for token in [&f.expired_setup, &credential(CredentialKind::Setup)] {
        let result = server
            .send(Method::PUT, path, &auth, Some(setup_body(token)), None)
            .await;
        assert_eq!(result.bytes, used.bytes);
    }
    server.stop().await;
}

#[tokio::test]
async fn signin_rate_limit() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let auth = Auth::default();
    let path = format!("/auth/sessions/{}", Uuid::new_v4());
    let operation = Uuid::new_v4();
    let body = Some(login_body(f.operator_account, PASSWORD));
    server
        .send_id(Method::PUT, &path, &auth, body.clone(), None, operation)
        .await
        .assert_status(201);
    let replay = server
        .send_id(Method::PUT, &path, &auth, body, None, operation)
        .await;
    replay.code(ErrorCode::AlreadyExists);
    for _ in 0..5 {
        server
            .send(
                Method::PUT,
                &path,
                &auth,
                Some(login_body(f.operator_account, "wrong")),
                None,
            )
            .await
            .code(ErrorCode::InvalidCredentials);
    }
    let result = server
        .send(
            Method::PUT,
            &path,
            &auth,
            Some(login_body(f.operator_account, PASSWORD)),
            None,
        )
        .await;
    result.code(ErrorCode::RateLimited);
    assert_eq!(result.headers["retry-after"], "60");
    for _ in 8..30 {
        server
            .send(
                Method::PUT,
                &path,
                &auth,
                Some(login_body(Uuid::new_v4(), "wrong")),
                None,
            )
            .await
            .code(ErrorCode::InvalidCredentials);
    }
    server
        .send(
            Method::PUT,
            &path,
            &auth,
            Some(login_body(Uuid::new_v4(), "wrong")),
            None,
        )
        .await
        .code(ErrorCode::RateLimited);
    server.stop().await;
}

#[tokio::test]
async fn no_secret_in_output() {
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let writer = Arc::clone(&bytes);
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .json()
            .with_writer(move || Capture(Arc::clone(&writer)))
            .finish(),
    )
    .unwrap();

    let f = Fixture::build().await;
    let server = f.serve().await;
    let mut operator_stream = server
        .watch("/watch?scope=installation", f.auth("operator"))
        .await;
    let mut project_stream = server
        .watch(&watch_path("project", &f), f.auth("project_admin"))
        .await;
    let mut output = vec![
        frame(&mut operator_stream).await.to_string(),
        frame(&mut project_stream).await.to_string(),
    ];

    let new_key = credential(CredentialKind::ProjectKey);
    let path = format!("{}/keys/{}", f.project_path(), id(95));
    let body = json!({"name": "Fixture key", "actions": [], "token": new_key});
    server
        .send(
            Method::PUT,
            &path,
            f.auth("project_admin"),
            Some(body.clone()),
            None,
        )
        .await
        .assert_status(201);
    output.push(frame(&mut project_stream).await.to_string());
    output.push(
        server
            .send(
                Method::PUT,
                &path,
                f.auth("foreign_organisation_owner"),
                Some(body),
                None,
            )
            .await
            .json()
            .to_string(),
    );
    output.push(
        server
            .send(
                Method::PUT,
                "/auth/setup",
                &Auth::default(),
                Some(setup_body(&f.used_setup)),
                None,
            )
            .await
            .json()
            .to_string(),
    );
    let session = format!("/auth/sessions/{}", Uuid::new_v4());
    output.push(
        server
            .send(
                Method::PUT,
                &session,
                &Auth::default(),
                Some(login_body(Uuid::new_v4(), PASSWORD)),
                None,
            )
            .await
            .json()
            .to_string(),
    );
    server
        .send(
            Method::PATCH,
            "/installation",
            f.auth("operator"),
            Some(json!({"name": "Changed"})),
            Some(1),
        )
        .await
        .assert_status(200);
    output.push(frame(&mut operator_stream).await.to_string());
    drop(operator_stream);
    drop(project_stream);
    server.stop().await;

    let logs = String::from_utf8_lossy(&bytes.lock().unwrap()).into_owned();
    assert!(logs.contains("request_id"));
    output.push(logs);
    let auth = f
        .auth("operator")
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    for response in output {
        for forbidden in [
            PASSWORD,
            &f.used_setup,
            &f.valid_setup,
            &f.key,
            &new_key,
            auth,
        ] {
            assert!(!response.contains(forbidden), "credential material leaked");
        }
    }
}

#[tokio::test]
async fn non_loopback_requires_tls() {
    let result = BoundListener::bind(ListenConfig {
        bind: ([0, 0, 0, 0], 0).into(),
        ..ListenConfig::default()
    })
    .await;
    let Err(error) = result else {
        panic!("non-loopback plaintext listener was allowed")
    };
    assert!(
        error
            .to_string()
            .contains("non-loopback listener requires TLS")
    );
}

#[tokio::test]
async fn api_does_not_serve_dashboard_assets() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use hyper::service::Service;
    use hyper_util::service::TowerToHyperService;

    let router = canaverald::build(
        refusing_ports(Arc::new(MemoryStore::default()), None),
        canaverald::ApiConfig {
            origin: "http://127.0.0.1".into(),
            secure: false,
            limits: Limits::default(),
            change_signal: Default::default(),
        },
        None,
    )
    .await
    .unwrap();
    let service = TowerToHyperService::new(router);
    for path in [
        "/",
        "/projects/local",
        "/app.js",
        "/api/v1/missing",
        "/api/v2/missing",
        "/api/v1",
        "/api",
    ] {
        let request = Request::builder()
            .uri(path)
            .header("Accept", "text/html")
            .body(Body::empty())
            .unwrap();
        let (parts, body) = service.call(request).await.unwrap().into_parts();
        let reply = Reply {
            status: parts.status.as_u16(),
            headers: parts.headers,
            bytes: to_bytes(body, 16 * 1024).await.unwrap().to_vec(),
        };
        reply.assert_status(404);
        if path.starts_with("/api") {
            assert_eq!(reply.headers["cache-control"], "no-store");
            reply.code(ErrorCode::NotFound);
            check_schema(
                "api fallback".into(),
                &json!({"$ref": "#/components/schemas/Problem"}),
                &reply.json(),
            );
        }
    }
}

#[tokio::test]
async fn cursor_isolation() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let op = f.auth("operator");
    let page = server
        .send(Method::GET, "/organisations?limit=1", op, None, None)
        .await
        .json();
    let next = page["nextCursor"].as_str().unwrap();
    let cursor = page["watchCursor"].as_str().unwrap();
    let next_path = format!("/organisations?limit=1&cursor={next}");
    let later = server
        .send(Method::GET, &next_path, op, None, None)
        .await
        .json();
    assert_ne!(page["items"][0]["id"], later["items"][0]["id"]);
    server
        .send(
            Method::GET,
            &next_path,
            f.auth("organisation_owner"),
            None,
            None,
        )
        .await
        .code(ErrorCode::CursorExpired);
    server
        .send(
            Method::GET,
            &format!("/nodes?cursor={next}"),
            op,
            None,
            None,
        )
        .await
        .code(ErrorCode::CursorExpired);
    let mut invalid_watch = server
        .watch(&format!("/watch?scope=installation&cursor={next}"), op)
        .await;
    watch_refusal(&mut invalid_watch, WatchRefusal::CursorExpired).await;
    server
        .watch_request(
            &format!("/watch?scope=installation&cursor={cursor}"),
            op,
            None,
        )
        .await
        .assert_status(101);
    server.stop().await;
    let server = f.serve().await;
    let mut expired_watch = server
        .watch(&format!("/watch?scope=installation&cursor={cursor}"), op)
        .await;
    watch_refusal(&mut expired_watch, WatchRefusal::CursorExpired).await;
    server.stop().await;
}

async fn cli(server: &Server, session: &std::path::Path, args: &[&str]) -> Value {
    let output = cli_output(server, session, args).await;
    assert!(
        output.status.success(),
        "CLI command {} failed, {}\n{}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

async fn cli_output(
    server: &Server,
    session: &std::path::Path,
    args: &[&str],
) -> std::process::Output {
    cli_output_as(server, session, args, "json").await
}

async fn cli_output_as(
    server: &Server,
    session: &std::path::Path,
    args: &[&str],
    format: &'static str,
) -> std::process::Output {
    let bin = common::client_binary();
    let base = server.base.clone();
    let session = session.to_owned();
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    tokio::task::spawn_blocking(move || {
        std::process::Command::new(bin)
            .args(["--output", format, "--api", &base])
            .arg("--session-file")
            .arg(&session)
            .args(&args)
            // Operator setup writes its recovery key file beside the session.
            .current_dir(session.parent().unwrap())
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn private_test_file(path: &std::path::Path, value: &str) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(value.as_bytes())
        .unwrap();
}

/// An operator who generated the recovery key on another machine passes its
/// public key to setup: the installation registers it, and setup writes no
/// private key file on this one.
#[tokio::test]
async fn cli_setup_registers_a_given_recovery_public_key() {
    let store = Arc::new(MemoryStore::default());
    let work = tempfile::tempdir().unwrap();
    let setup = initialise(&*store, work.path(), "Canaveral", "Node", true)
        .await
        .unwrap()
        .setup_credential
        .unwrap();
    let server = Server::start(Arc::clone(&store)).await;
    // The CLI runs in its own directory, so any file it writes shows there.
    let operator = tempfile::tempdir().unwrap();
    let session = operator.path().join("operator.json");
    let setup_path = work.path().join("setup");
    let password_path = work.path().join("password");
    private_test_file(&setup_path, &setup);
    private_test_file(&password_path, PASSWORD);
    let public_key = ed25519_dalek::SigningKey::from_bytes(&[11; 32])
        .verifying_key()
        .to_bytes();
    let encoded = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        public_key,
    );
    let fingerprint = recovery_key_fingerprint(&public_key);
    let created = cli(
        &server,
        &session,
        &[
            "setup",
            "--credential-file",
            setup_path.to_str().unwrap(),
            "--password-file",
            password_path.to_str().unwrap(),
            "--display-name",
            "Remote operator",
            "--recovery-public-key",
            &encoded,
        ],
    )
    .await;
    assert_eq!(
        created["recoveryKey"],
        json!({ "fingerprint": fingerprint })
    );
    let written: Vec<_> = std::fs::read_dir(operator.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        written.iter().all(|name| name == "operator.json"),
        "setup wrote {written:?}"
    );
    cli(
        &server,
        &session,
        &[
            "login",
            created["id"].as_str().unwrap(),
            "--password-file",
            password_path.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(
        cli(&server, &session, &["recovery-key", "show"]).await,
        json!({ "fingerprint": fingerprint })
    );
    server.stop().await;
}

#[tokio::test]
async fn cli_end_to_end() {
    use std::os::unix::fs::PermissionsExt;
    let store = Arc::new(MemoryStore::default());
    let work = tempfile::tempdir().unwrap();
    let setup = initialise(&*store, work.path(), "Canaveral", "Node", true)
        .await
        .unwrap()
        .setup_credential
        .unwrap();
    let server = Server::start(Arc::clone(&store)).await;
    let origin: reqwest::Url = server.base.parse().unwrap();
    let address = ([127, 0, 0, 1], origin.port().unwrap()).into();
    let operator_session = work.path().join("operator.json");
    let owner_session = work.path().join("owner.json");
    let setup_path = work.path().join("setup");
    let owner_setup_path = work.path().join("owner-setup");
    let password_path = work.path().join("password");
    private_test_file(&setup_path, &setup);
    private_test_file(&password_path, PASSWORD);
    let file = |path| {
        [
            "--credential-file",
            path,
            "--password-file",
            password_path.to_str().unwrap(),
            "--display-name",
            "Local person",
        ]
    };
    // Setup refuses an existing recovery key file before it redeems anything.
    let existing = work.path().join("existing-recovery-key");
    private_test_file(&existing, "keep me");
    let mut args = vec!["setup"];
    args.extend(file(setup_path.to_str().unwrap()));
    args.extend(["--recovery-key-file", existing.to_str().unwrap()]);
    let refused = std::process::Command::new(common::client_binary())
        .args(["--output", "json", "--api", &server.base, "--session-file"])
        .arg(&operator_session)
        .args(&args)
        .current_dir(work.path())
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep me");
    // So does a recovery public key that is not an Ed25519 key: the real
    // setup below still redeems the same credential.
    let mut args = vec!["setup"];
    args.extend(file(setup_path.to_str().unwrap()));
    args.extend(["--recovery-public-key", "not-a-key"]);
    let refused = std::process::Command::new(common::client_binary())
        .args(["--output", "json", "--api", &server.base, "--session-file"])
        .arg(&operator_session)
        .args(&args)
        .current_dir(work.path())
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let mut args = vec!["setup"];
    args.extend(file(setup_path.to_str().unwrap()));
    let operator = cli(&server, &operator_session, &args).await;
    // The operator's setup wrote a user-only recovery key beside the session.
    let recovery_file = work
        .path()
        .join(operator["recoveryKey"]["file"].as_str().unwrap());
    assert_eq!(
        std::fs::metadata(&recovery_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    cli(
        &server,
        &operator_session,
        &[
            "login",
            operator["id"].as_str().unwrap(),
            "--password-file",
            password_path.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(
        std::fs::metadata(&operator_session)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let status = cli(&server, &operator_session, &["status"]).await;
    assert_eq!(status["nodes"][0]["name"], "Node");
    assert_eq!(
        cli(&server, &operator_session, &["recovery-key", "show"]).await,
        json!({"fingerprint": operator["recoveryKey"]["fingerprint"]})
    );

    let organisation = cli(
        &server,
        &operator_session,
        &["org", "create", "Test organisation"],
    )
    .await;
    let org = organisation["organisation"]["id"].as_str().unwrap();
    assert_eq!(organisation["organisation"]["ownerSetup"], "pending");
    let replaced = cli(&server, &operator_session, &["org", "replace-setup", org]).await;
    private_test_file(
        &owner_setup_path,
        replaced["setupCredential"].as_str().unwrap(),
    );
    let mut args = vec!["setup"];
    args.extend(file(owner_setup_path.to_str().unwrap()));
    let owner = cli(&server, &owner_session, &args).await;
    // Only an operator's setup creates the installation recovery key.
    assert!(owner.get("recoveryKey").is_none());
    assert_eq!(
        cli(&server, &operator_session, &["org", "show", org]).await["ownerSetup"],
        "complete"
    );
    cli(
        &server,
        &owner_session,
        &[
            "login",
            owner["id"].as_str().unwrap(),
            "--password-file",
            password_path.to_str().unwrap(),
        ],
    )
    .await;
    let project = cli(
        &server,
        &owner_session,
        &["project", "--organisation", org, "create", "Test project"],
    )
    .await;
    let project = project["id"].as_str().unwrap();
    let key = cli(
        &server,
        &owner_session,
        &[
            "key",
            "--organisation",
            org,
            "--project",
            project,
            "create",
            "Test key",
            "--project-read",
        ],
    )
    .await;
    assert!(key.get("token").is_some());
    let lists: &[(&std::path::Path, &[&str], &Value)] = &[
        (
            &operator_session,
            &["org", "list"],
            &organisation["organisation"]["id"],
        ),
        (
            &owner_session,
            &["project", "--organisation", org, "list"],
            &json!(project),
        ),
        (
            &owner_session,
            &["key", "--organisation", org, "--project", project, "list"],
            &key["key"]["id"],
        ),
    ];
    for (session, args, expected) in lists {
        assert_eq!(
            &cli(&server, session, args).await["items"][0]["id"],
            *expected
        );
    }
    server.stop().await;
    let server = Server::start_at(store, address).await;
    for (session, args, expected) in lists {
        assert_eq!(
            &cli(&server, session, args).await["items"][0]["id"],
            *expected
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn cli_edits_and_reads_resources() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let work = tempfile::tempdir().unwrap();
    let org = f.org.to_string();
    let initial_project = f.project.project_id.to_string();
    let mut sessions = HashMap::new();
    for actor in ["operator", "organisation_owner", "project_admin"] {
        let session = work.path().join(actor);
        let token = f
            .auth(actor)
            .0
            .as_deref()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        private_test_file(
            &session,
            &json!({"token": token, "origin": server.base}).to_string(),
        );
        sessions.insert(actor, session);
    }
    let operator = &sessions["operator"];
    let owner = &sessions["organisation_owner"];
    let project_admin = &sessions["project_admin"];

    let self_view = cli(&server, operator, &["whoami"]).await;
    assert_eq!(self_view["account"]["id"], json!(f.operator_account));

    let member_args = vec!["member", "--organisation", &org];
    let project_args = vec!["project", "--organisation", &org];
    let key_args = vec!["key", "--organisation", &org, "--project", &initial_project];
    async fn call(
        server: &Server,
        session: &std::path::Path,
        base: &[&str],
        tail: &[&str],
    ) -> Value {
        let args = base
            .iter()
            .copied()
            .chain(tail.iter().copied())
            .collect::<Vec<_>>();
        cli(server, session, &args).await
    }

    let member = call(&server, owner, &member_args, &["create", "member"]).await;
    let member = member["member"]["id"].as_str().unwrap();
    assert_eq!(
        call(&server, owner, &member_args, &["show", member]).await["role"],
        "member"
    );
    assert!(
        call(&server, owner, &member_args, &["list"]).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == member)
    );
    assert!(
        call(&server, owner, &member_args, &["audit"]).await["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["memberId"] == member)
    );
    let edited = call(
        &server,
        owner,
        &member_args,
        &["update", member, "--version", "1", "owner"],
    )
    .await;
    assert_eq!(edited["role"], "owner");
    let version = edited["version"].as_u64().unwrap().to_string();
    assert_eq!(
        call(
            &server,
            owner,
            &member_args,
            &["delete", member, "--version", &version]
        )
        .await,
        json!({})
    );

    let project = f.empty_project.project_id.to_string();
    assert_eq!(
        call(&server, owner, &project_args, &["show", &project]).await["id"],
        project
    );
    let edited = call(
        &server,
        owner,
        &project_args,
        &["update", &project, "--version", "1", "Renamed project"],
    )
    .await;
    assert_eq!(edited["name"], "Renamed project");
    let version = edited["version"].as_u64().unwrap().to_string();
    assert_eq!(
        call(
            &server,
            owner,
            &project_args,
            &["delete", &project, "--version", &version]
        )
        .await,
        json!({})
    );

    let key = id(70).to_string();
    assert_eq!(
        call(&server, project_admin, &key_args, &["show", &key]).await["id"],
        key
    );
    assert_eq!(
        call(
            &server,
            project_admin,
            &key_args,
            &["delete", &key, "--version", "1"]
        )
        .await,
        json!({})
    );

    let current = cli(&server, operator, &["org", "show", &org]).await;
    let version = current["version"].as_u64().unwrap().to_string();
    assert_eq!(
        cli(
            &server,
            operator,
            &["org", "update", &org, "--version", &version, "disabled"]
        )
        .await["state"],
        "disabled"
    );
    cli(&server, operator, &["logout"]).await;
    assert!(!operator.exists());
    server.stop().await;
}

#[tokio::test]
#[ignore = "run in release mode to measure loopback request latency"]
async fn request_latency() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let auth = f.auth("operator");
    let path = "/installation";
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for version in 1..=250 {
        let read = server.request(Method::GET, path, auth);
        let write = server
            .request(Method::PATCH, path, auth)
            .header("If-Match", format!("\"{version}\""))
            .header("Operation-Id", Uuid::new_v4().to_string())
            .json(&json!({"name": "Benchmark"}));
        for (request, timings, method) in [
            (read, &mut reads, Method::GET),
            (write, &mut writes, Method::PATCH),
        ] {
            let at = Instant::now();
            let reply = collect(request.send().await.unwrap()).await;
            let latency = at.elapsed();
            reply.validate(&method, path);
            reply.assert_status(200);
            if version > 50 {
                timings.push(latency);
            }
        }
    }
    for (operation, timings) in [("read", &mut reads), ("write", &mut writes)] {
        timings.sort_unstable();
        println!(
            "{operation}: median {:?}, p95 {:?} (n={})",
            timings[99],
            timings[189],
            timings.len()
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn tls_sets_secure_cookie() {
    let f = Fixture::build().await;
    let work = tempfile::tempdir().unwrap();
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let certificate = work.path().join("cert.pem");
    let private_key = work.path().join("key.pem");
    std::fs::write(&certificate, cert.pem()).unwrap();
    private_test_file(&private_key, &signing_key.serialize_pem());

    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        certificate: Some(certificate),
        private_key: Some(private_key),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let root = reqwest::Certificate::from_pem(cert.pem().as_bytes()).unwrap();
    let client = Client::builder()
        .no_proxy()
        .add_root_certificate(root)
        .build()
        .unwrap();
    let (shutdown, stop) = oneshot::channel();
    let task = tokio::spawn(async move {
        serve_ports(listener, refusing_ports(f.s, None), async {
            let _ = stop.await;
        })
        .await
        .unwrap();
    });
    let server = Server {
        base,
        client,
        shutdown: Some(shutdown),
        task,
    };
    let path = format!("/auth/sessions/{}", Uuid::new_v4());
    let request = server
        .request(Method::PUT, &path, &Auth::default())
        .header("Operation-Id", Uuid::new_v4().to_string())
        .header("Origin", &server.base)
        .json(
            &json!({"accountId": f.operator_account, "password": PASSWORD, "delivery": "cookie"}),
        );
    let login = server.checked(request, Method::PUT, &path).await;
    login.assert_status(201);
    assert!(
        login.headers["set-cookie"]
            .to_str()
            .unwrap()
            .ends_with("; Secure")
    );
    server.stop().await;
}

#[tokio::test]
async fn existing_account_accepts_invitation() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let member = f.auth("member");
    let before = server.send(Method::GET, "/me", member, None, None).await;
    before.assert_status(200);
    assert!(!before.headers.contains_key("etag"));
    let before = before.json();
    assert_eq!(before["memberships"].as_array().unwrap().len(), 1);
    let owner = f.auth("foreign_organisation_owner");
    let token = credential(CredentialKind::Setup);
    let member_path = format!("/organisations/{}/members/{}", f.foreign_org, id(101));
    server
        .send(
            Method::PUT,
            &member_path,
            owner,
            Some(json!({
                "role": "member",
                "setup": {"id": id(101), "token": token, "ttlSeconds": 1800}
            })),
            None,
        )
        .await
        .assert_status(201);
    let body = Some(json!({ "token": token }));
    let accepted = server
        .send(Method::PUT, "/auth/setup", member, body.clone(), None)
        .await;
    accepted.assert_status(201);
    assert_eq!(accepted.json(), before["account"]);
    server
        .send(Method::PUT, "/auth/setup", member, body, None)
        .await
        .code(ErrorCode::InvalidCredentials);
    let after = server
        .send(Method::GET, "/me", member, None, None)
        .await
        .json();
    let orgs: BTreeSet<_> = after["memberships"]
        .as_array()
        .unwrap()
        .iter()
        .map(|membership| membership["organisationId"].as_str().unwrap())
        .collect();
    assert_eq!(
        orgs,
        BTreeSet::from([
            f.org.to_string().as_str(),
            f.foreign_org.to_string().as_str()
        ])
    );
    assert_eq!(after["account"], before["account"]);

    let op = f.auth("operator_member");
    let response = server
        .send(
            Method::GET,
            &format!("/organisations/{}", f.org),
            op,
            None,
            None,
        )
        .await;
    response.assert_status(200);
    let organisation = response.json();
    assert_eq!(organisation.as_object().unwrap().len(), 7);
    assert_eq!(organisation["ownerSetup"], "complete");
    server
        .send(
            Method::GET,
            &format!("/organisations/{}/projects", f.org),
            op,
            None,
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    let missing_project = format!("/organisations/{}/projects/{}", f.org, id(999));
    let hidden = server
        .send(Method::GET, &f.project_path(), op, None, None)
        .await;
    hidden.identical_missing(
        &server
            .send(Method::GET, &missing_project, op, None, None)
            .await,
    );
    let foreign_projects = format!("/organisations/{}/projects", f.foreign_org);
    let visible = server
        .send(Method::GET, &foreign_projects, op, None, None)
        .await;
    visible.assert_status(200);
    assert_eq!(visible.json()["items"], json!([]));
    let summary = server.send(Method::GET, "/me", op, None, None).await.json();
    assert_eq!(summary["account"]["operator"], true);
    assert_eq!(
        summary["memberships"][0]["organisationId"],
        f.foreign_org.to_string()
    );
    server.stop().await;
}

#[tokio::test]
async fn receipt_quota_still_replays() {
    let f = Fixture::build().await;
    let store = refused_changes::Counted::new(&f.s);
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let viewer = f.auth("viewer");
    let operation = Uuid::new_v4();
    let body = Some(json!({"displayName": "Test name at capacity"}));
    let first = server
        .send_id(
            Method::PATCH,
            "/me",
            viewer,
            body.clone(),
            Some(1),
            operation,
        )
        .await;
    first.assert_status(200);
    for version in 2..=u64::from(RECEIPT_QUOTA) {
        server
            .send(Method::PATCH, "/me", viewer, body.clone(), Some(version))
            .await
            .assert_status(200);
    }
    assert_eq!(store.take(), usize::from(RECEIPT_QUOTA));
    let version = u64::from(RECEIPT_QUOTA) + 1;
    server
        .send(Method::PATCH, "/me", viewer, body.clone(), Some(version))
        .await
        .code(ErrorCode::ReceiptQuotaExceeded);
    // Every proposal is written to the log, also a refused one.
    assert_eq!(store.take(), 0, "the refused change was proposed");
    let replay = server
        .send_id(Method::PATCH, "/me", viewer, body, Some(1), operation)
        .await;
    replay.assert_status(200);
    assert_eq!(replay.bytes, first.bytes);
    assert_eq!(replay.headers["etag"], first.headers["etag"]);
    server.stop().await;
}

#[tokio::test]
async fn watch_survives_project_creation_and_unrelated_membership_removal() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("organisation_owner");
    let mut creator_watch = server.watch(&watch_path("organisation", &f), owner).await;
    assert_eq!(frame(&mut creator_watch).await["type"], "checkpoint");
    let project = id(1234);
    let path = format!("/organisations/{}/projects/{project}", f.org);
    server
        .send(
            Method::PUT,
            &path,
            owner,
            Some(json!({
                "name": "New project", "firstOwnerId": id(1234),
            })),
            None,
        )
        .await
        .assert_status(201);
    let created = frame(&mut creator_watch).await;
    assert_eq!(created["subject"]["id"], project.to_string());

    let member = f.auth("multi_org_member");
    let mut other = server
        .watch(
            &format!("/watch?scope=organisation&organisationId={}", f.foreign_org),
            member,
        )
        .await;
    let mut primary = server.watch(&watch_path("project", &f), member).await;
    assert_eq!(frame(&mut other).await["type"], "checkpoint");
    assert_eq!(frame(&mut primary).await["type"], "checkpoint");
    let membership = format!("/organisations/{}/members/{}", f.foreign_org, id(22));
    server
        .send(
            Method::DELETE,
            &membership,
            f.auth("foreign_organisation_owner"),
            None,
            Some(2),
        )
        .await
        .assert_status(204);
    revoked(&mut other).await;
    server
        .send(
            Method::PATCH,
            &f.project_path(),
            owner,
            Some(json!({"name": "Still visible"})),
            Some(1),
        )
        .await
        .assert_status(200);
    assert_eq!(
        frame(&mut primary).await["resource"]["name"],
        "Still visible"
    );
    // Open watches must not keep the transport or store alive at shutdown.
    server.stop().await;
}

struct ObservedStore {
    inner: Arc<MemoryStore>,
    polls: std::sync::atomic::AtomicUsize,
    refuse_watch: bool,
    delay_installation: bool,
    installation_error: Option<StoreError>,
    /// Whether the store can advance the ephemeral clock. Off by default, as
    /// for a member of a multi-voter installation.
    clock: std::sync::atomic::AtomicBool,
}

impl ObservedStore {
    fn new(f: &Fixture) -> Self {
        Self {
            inner: Arc::clone(&f.s),
            polls: std::sync::atomic::AtomicUsize::new(0),
            refuse_watch: false,
            delay_installation: false,
            installation_error: None,
            clock: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl Store for ObservedStore {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        Ok(self.clock.load(std::sync::atomic::Ordering::SeqCst))
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        if self.refuse_watch && matches!(query.kind, QueryKind::WatchCheckpoint(_)) {
            return Err(StoreError::Unavailable);
        }
        if query.kind == QueryKind::Get(Subject::Installation) {
            if let Some(error) = self.installation_error {
                return Err(error);
            }
            if self.delay_installation {
                std::future::pending::<()>().await;
            }
        }
        self.inner.read(query).await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.inner.propose(command).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.polls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.changes(scope, cursor).await
    }
}

fn observed(f: &Fixture, refuse_watch: bool, delay_installation: bool) -> Arc<ObservedStore> {
    Arc::new(ObservedStore {
        refuse_watch,
        delay_installation,
        ..ObservedStore::new(f)
    })
}

#[tokio::test]
async fn watch_refusals_are_bounded_and_identical() {
    let f = Fixture::build().await;
    let store = observed(&f, false, false);
    let server = Server::start_with(
        store,
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            limits: Limits {
                watch_streams: 1,
                watches_per_principal: 1,
                ..Limits::default()
            },
            ..ListenConfig::default()
        },
    )
    .await;
    let missing = format!(
        "/watch?scope=project&organisationId={}&projectId={}",
        f.foreign_org,
        id(99)
    );
    let foreign = format!(
        "/watch?scope=project&organisationId={}&projectId={}",
        f.foreign_org,
        id(30)
    );
    let actor = f.auth("member");
    let mut ws = server.watch(&foreign, actor).await;
    let foreign_body = watch_refusal(&mut ws, WatchRefusal::NoAccess).await;
    let mut ws = server.watch(&missing, actor).await;
    let missing_body = watch_refusal(&mut ws, WatchRefusal::NoAccess).await;
    assert_eq!(foreign_body, missing_body);

    let mut ws = server
        .watch("/watch?scope=installation", &Auth::default())
        .await;
    watch_refusal(&mut ws, WatchRefusal::Unauthenticated).await;
    let bad_key = Auth::key(&credential(CredentialKind::ProjectKey));
    let mut ws = server.watch(&watch_path("project", &f), &bad_key).await;
    watch_refusal(&mut ws, WatchRefusal::Unauthenticated).await;
    let mut ws = server
        .watch("/watch?scope=installation", f.auth("operator"))
        .await;
    assert_eq!(frame(&mut ws).await["type"], "checkpoint");
    // A full authenticated stream budget still allows a well-formed
    // anonymous upgrade to receive the required application refusal.
    server
        .watch_request("/watch?scope=installation", f.auth("operator"), None)
        .await
        .code(ErrorCode::RateLimited);
    let mut anonymous = server
        .watch("/watch?scope=installation", &Auth::default())
        .await;
    watch_refusal(&mut anonymous, WatchRefusal::Unauthenticated).await;
    drop(ws);
    server.stop().await;

    let server = Server::start_with(
        observed(&f, true, false),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let mut ws = server
        .watch("/watch?scope=installation", f.auth("operator"))
        .await;
    watch_refusal(&mut ws, WatchRefusal::StoreUnavailable).await;
    server.stop().await;
}

#[tokio::test]
async fn unanswered_watch_pings_release_the_stream_without_store_reads() {
    use std::sync::atomic::Ordering;
    let f = Fixture::build().await;
    let store = observed(&f, false, false);
    let interval = Duration::from_millis(100);
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            limits: Limits {
                watch_streams: 1,
                watches_per_principal: 1,
                watch_ping_interval: interval,
                ..Limits::default()
            },
            ..ListenConfig::default()
        },
    )
    .await;
    let path = "/watch?scope=installation";
    let actor = f.auth("operator");
    let mut idle = server.watch(path, actor).await;
    assert_eq!(frame(&mut idle).await["type"], "checkpoint");
    let polls = store.polls.load(Ordering::Relaxed);
    server
        .watch_request(path, actor, None)
        .await
        .code(ErrorCode::RateLimited);
    // Keep the original socket open but do not read it, so it cannot pong.
    // Wait for the daemon to release its slot instead of sleeping a fixed
    // time, so a slow machine cannot fail the test.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut replacement = loop {
        assert_eq!(store.polls.load(Ordering::Relaxed), polls);
        if let Some(replacement) = server.try_watch(path, actor).await {
            break replacement;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the idle watch kept its slot"
        );
        tokio::time::sleep(interval / 2).await;
    };
    assert_eq!(frame(&mut replacement).await["type"], "checkpoint");
    for sequence in [1_u64, 2] {
        let next = tokio::time::timeout(interval * 5, idle.next())
            .await
            .unwrap();
        assert!(
            matches!(next, Some(Ok(Message::Ping(bytes))) if bytes.as_ref() == sequence.to_be_bytes())
        );
    }
    let next = tokio::time::timeout(interval * 5, idle.next())
        .await
        .unwrap();
    assert!(matches!(next, Some(Ok(Message::Close(Some(frame)))) if u16::from(frame.code) == 1001));
    server.stop().await;
}

#[tokio::test]
async fn four_hundred_watches_are_bounded_and_idle_watches_do_not_poll() {
    use std::sync::atomic::Ordering;
    let f = Fixture::build().await;
    let store = observed(&f, false, false);
    let limits = Limits {
        watch_streams: 9,
        watches_per_principal: 8,
        ..Limits::default()
    };
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            limits,
            ..ListenConfig::default()
        },
    )
    .await;
    let path = "/watch?scope=installation";
    let op = f.auth("operator");
    let same_account = f.auth("operator_member");
    let mut idle = Vec::new();
    for _ in 0..limits.watches_per_principal {
        let mut stream = server.watch(path, op).await;
        assert_eq!(frame(&mut stream).await["type"], "checkpoint");
        idle.push(stream);
    }
    for _ in limits.watches_per_principal..400 {
        let refused = server.watch_request(path, same_account, None).await;
        refused.code(ErrorCode::RateLimited);
        assert_eq!(refused.headers["retry-after"], "60");
    }
    let project = watch_path("project", &f);
    let mut ninth = server.watch(&project, f.auth("member")).await;
    assert_eq!(frame(&mut ninth).await["type"], "checkpoint");
    server
        .watch_request(&project, f.auth("viewer"), None)
        .await
        .code(ErrorCode::RateLimited);
    let cpu_time = || {
        let output = std::process::Command::new("/bin/ps")
            .args(["-p", &std::process::id().to_string(), "-o", "time="])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let before = store.polls.load(Ordering::Relaxed);
    let cpu_before = cpu_time();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let cpu_after = cpu_time();
    println!("Idle test process CPU time: {cpu_before:?} -> {cpu_after:?}");
    assert_eq!(store.polls.load(Ordering::Relaxed), before);
    println!(
        "400 attempts: 8 admitted, 392 refused; 0 idle change reads across 9 streams in 400ms"
    );
    drop(idle);
    drop(ninth);
    server.stop().await;
}

#[tokio::test]
async fn request_deadlines_and_header_limits() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = Fixture::build().await;
    let limits = Limits {
        connections: 2,
        watch_streams: 2,
        watches_per_principal: 2,
        body_timeout: Duration::from_millis(300),
        request_timeout: Duration::from_millis(700),
        header_timeout: Duration::from_millis(500),
        ..Limits::default()
    };
    let server = Server::start_with(
        observed(&f, false, true),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            limits,
            ..ListenConfig::default()
        },
    )
    .await;
    let address = &server.base[7..];
    // The socket accepts connections before the server is ready, which takes
    // seconds on a busy machine. The deadlines count from the first answer.
    let mut ready = TcpStream::connect(address).await.unwrap();
    let request =
        format!("GET /api/v1/me HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    ready.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    ready.read_to_end(&mut reply).await.unwrap();
    assert!(reply.starts_with(b"HTTP/1.1 401"));

    let mut stream = TcpStream::connect(address).await.unwrap();
    let headers = format!(
        "PUT /api/v1/auth/sessions/{} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: 100\r\nOperation-Id: {}\r\n\r\n{{",
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    stream.write_all(headers.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut reply))
        .await
        .unwrap()
        .unwrap();
    let reply = String::from_utf8(reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 408"));
    assert!(reply.contains("connection: close"));
    assert!(reply.contains("request_timeout"));

    let mut incomplete = TcpStream::connect(address).await.unwrap();
    incomplete
        .write_all(b"GET /api/v1/me HTTP/1.1\r\nHost: ")
        .await
        .unwrap();
    let mut late = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(2), incomplete.read_to_end(&mut late))
        .await
        .unwrap();
    assert!(closed.is_ok() || closed.unwrap_err().kind() == std::io::ErrorKind::ConnectionReset);
    assert!(late.is_empty());

    for headers in [
        "X-Filler: foo\r\n".repeat(65),
        format!("X-Filler: {}\r\n", "a".repeat(20 * 1024)),
    ] {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let request = format!("GET /api/v1/me HTTP/1.1\r\nHost: {address}\r\n{headers}\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut output = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut output))
            .await
            .unwrap();
        assert!(
            closed.is_ok() || closed.unwrap_err().kind() == std::io::ErrorKind::ConnectionReset
        );
        assert!(output.starts_with(b"HTTP/1.1 431"));
    }

    server
        .send(Method::GET, "/installation", f.auth("operator"), None, None)
        .await
        .code(ErrorCode::RequestTimeout);
    server
        .send(Method::GET, "/me", f.auth("operator"), None, None)
        .await
        .assert_status(200);
    server.stop().await;
}

#[tokio::test]
async fn connection_limit_refuses_excess_socket() {
    use tokio::io::AsyncReadExt;
    let f = Fixture::build().await;
    let server = Server::start_with(
        Arc::clone(&f.s),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            limits: Limits {
                connections: 2,
                watch_streams: 2,
                watches_per_principal: 2,
                ..Limits::default()
            },
            ..ListenConfig::default()
        },
    )
    .await;
    let path = "/watch?scope=installation";
    let mut first = server.watch(path, f.auth("operator")).await;
    let mut second = server.watch(path, f.auth("operator")).await;
    // The checkpoints prove both sockets are admitted and hold their permits.
    assert_eq!(frame(&mut first).await["type"], "checkpoint");
    assert_eq!(frame(&mut second).await["type"], "checkpoint");
    let address = &server.base[7..];
    let mut denied = TcpStream::connect(address).await.unwrap();
    let mut refused = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), denied.read_to_end(&mut refused))
        .await
        .unwrap()
        .unwrap();
    let (headers, body) = std::str::from_utf8(&refused)
        .unwrap()
        .split_once("\r\n\r\n")
        .unwrap();
    assert!(headers.starts_with("HTTP/1.1 429"));
    assert!(headers.contains("Retry-After: 1"));
    assert!(headers.contains("Connection: close"));
    assert!(headers.contains("Content-Type: application/problem+json"));
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap()["code"],
        "rate_limited"
    );
    drop((first, second, denied));
    server.stop().await;
}

#[tokio::test]
async fn setup_source_budget_is_independent_of_sign_in() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let body = Some(setup_body(&credential(CredentialKind::Setup)));
    for _ in 0..30 {
        server
            .send(
                Method::PUT,
                "/auth/setup",
                &Auth::default(),
                body.clone(),
                None,
            )
            .await
            .code(ErrorCode::InvalidCredentials);
    }
    let limited = server
        .send(Method::PUT, "/auth/setup", &Auth::default(), body, None)
        .await;
    limited.code(ErrorCode::RateLimited);
    assert_eq!(limited.headers["retry-after"], "60");
    let path = format!("/auth/sessions/{}", Uuid::new_v4());
    server
        .send(
            Method::PUT,
            &path,
            &Auth::default(),
            Some(login_body(f.operator_account, PASSWORD)),
            None,
        )
        .await
        .assert_status(201);
    server.stop().await;
}

#[tokio::test]
async fn hidden_nested_objects_are_indistinguishable_from_missing() {
    let f = Fixture::build().await;
    let owner = f
        .auth("organisation_owner")
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let owner = Actor::Session(verifier(CredentialKind::Session, owner));
    key(
        &f.s,
        owner,
        f.empty_project,
        72,
        vec![KeyAction::ProjectRead],
    )
    .await;
    let member = f.auth("member");
    let server = f.serve().await;
    let org = format!("/organisations/{}", f.org);
    let hidden = format!("{org}/projects/{}", f.empty_project.project_id);
    let missing = format!("{org}/projects/{}", id(99));
    server
        .send(Method::GET, &org, member, None, None)
        .await
        .assert_status(200);
    for suffix in [
        String::new(),
        format!("/members/{}", id(50)),
        format!("/keys/{}", id(72)),
    ] {
        let hidden = server
            .send(
                Method::GET,
                &format!("{hidden}{suffix}"),
                member,
                None,
                None,
            )
            .await;
        let missing = server
            .send(
                Method::GET,
                &format!("{missing}{suffix}"),
                member,
                None,
                None,
            )
            .await;
        hidden.identical_missing(&missing);
    }
    let visible = f.project_path();
    for (project, collection, existing) in [
        (hidden.as_str(), "members", id(50)),
        (hidden.as_str(), "keys", id(72)),
        (visible.as_str(), "members", id(53)),
        (visible.as_str(), "keys", id(70)),
    ] {
        let foreign = server
            .send(
                Method::GET,
                &format!("{project}/{collection}/{existing}"),
                member,
                None,
                None,
            )
            .await;
        let absent = server
            .send(
                Method::GET,
                &format!("{project}/{collection}/{}", id(99)),
                member,
                None,
                None,
            )
            .await;
        foreign.identical_missing(&absent);
    }
    let candidates = |project| {
        format!(
            "/projects/{project}/grant-candidates?organisationId={}",
            f.org
        )
    };
    let hidden = server
        .send(
            Method::GET,
            &candidates(f.empty_project.project_id),
            member,
            None,
            None,
        )
        .await;
    let missing = server
        .send(Method::GET, &candidates(id(99)), member, None, None)
        .await;
    hidden.identical_missing(&missing);
    let allowed = candidates(f.project.project_id);
    let page = server
        .send(
            Method::GET,
            &format!("{allowed}&limit=1"),
            f.auth("project_admin"),
            None,
            None,
        )
        .await;
    page.assert_status(200);
    let page = page.json();
    let next = page["nextCursor"].as_str().unwrap();
    let page_two = server
        .send(
            Method::GET,
            &format!("{allowed}&limit=1&cursor={next}"),
            f.auth("project_admin"),
            None,
            None,
        )
        .await;
    page_two.assert_status(200);
    assert_ne!(
        page["items"][0]["membershipId"],
        page_two.json()["items"][0]["membershipId"]
    );
    server
        .send(
            Method::GET,
            &format!("{allowed}&cursor={next}"),
            f.auth("organisation_owner"),
            None,
            None,
        )
        .await
        .code(ErrorCode::CursorExpired);

    let list = server
        .send(Method::GET, "/organisations", member, None, None)
        .await
        .json();
    assert!(list["items"][0]["version"].as_u64().unwrap() > 0);
    server.stop().await;
}

#[tokio::test]
async fn edit_node_budget_refusal_matches_contract() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let path = format!("/nodes/{}", f.node);
    let operator = f.auth("operator");
    let before = server.send(Method::GET, &path, operator, None, None).await;
    before.assert_status(200);
    assert_eq!(
        before.json()["cluster"]["reservationLimit"],
        MAX_NODE_RESERVATIONS
    );
    assert!(
        before.json()["cluster"]
            .get("failoverReservationSlots")
            .is_none()
    );
    let version = before.json()["version"].as_u64().unwrap();
    let zero = Resources::default();
    let cases = [
        (
            Resources {
                cpu_millicores: MAX_API_INTEGER,
                ..zero
            },
            None,
            ErrorCode::BudgetCpuExceeded,
        ),
        (
            Resources {
                memory_bytes: MAX_API_INTEGER,
                ..zero
            },
            None,
            ErrorCode::BudgetMemoryExceeded,
        ),
        (
            Resources {
                disk_bytes: MAX_API_INTEGER,
                ..zero
            },
            None,
            ErrorCode::BudgetDiskExceeded,
        ),
        (
            Resources {
                gpu_memory_bytes: MAX_API_INTEGER,
                ..zero
            },
            None,
            ErrorCode::BudgetGpuMemoryExceeded,
        ),
        (
            zero,
            Some(Resources {
                cpu_millicores: 1,
                ..zero
            }),
            ErrorCode::InvalidFailoverReserve,
        ),
    ];
    let problem = &contract()["components"]["responses"]["Problem422"]["content"]["application/problem+json"]
        ["schema"];
    for (permanent, failover_reserve, reason) in cases {
        let budgets = NodeBudgets {
            permanent,
            failover_reserve,
            ..NodeBudgets::default()
        };
        let rejected = server
            .send(
                Method::PATCH,
                &path,
                operator,
                Some(json!({"budgets": budgets})),
                Some(version),
            )
            .await;
        rejected.code(reason);
        check_schema("editNode/422".to_owned(), problem, &rejected.json());
        assert_eq!(
            rejected.json(),
            serde_json::to_value(Problem::from(reason)).unwrap()
        );
    }
    let unchanged = server.send(Method::GET, &path, operator, None, None).await;
    assert_eq!(unchanged.bytes, before.bytes);
    assert_eq!(unchanged.headers["etag"], before.headers["etag"]);

    let updated = server
        .send(
            Method::PATCH,
            &path,
            operator,
            Some(json!({
                "budgets": NodeBudgets::default(),
                "roles": {"control": true, "host": ["vm"]},
                "tenancy": {"kind": "dedicated", "organisationId": f.org}
            })),
            Some(version),
        )
        .await;
    updated.assert_status(200);
    assert_eq!(
        updated.json()["cluster"]["roles"],
        json!({"control": true, "host": ["vm"]})
    );
    assert_eq!(
        updated.json()["cluster"]["budgets"],
        serde_json::to_value(NodeBudgets::default()).unwrap()
    );
    let body = updated.json();
    assert_eq!(
        body["cluster"]["tenancy"],
        json!({"kind": "dedicated", "organisationId": f.org})
    );
    let architecture = body["inventory"]["architecture"].as_str().unwrap();
    let preview = format!(
        "/placement?architecture={architecture}&role=vm&bucket=permanent&cpuMillicores=1&memoryBytes=0&diskBytes=0&gpuMemoryBytes=0&organisationId={}",
        f.foreign_org
    );
    let blocked = server
        .send(Method::GET, &preview, operator, None, None)
        .await;
    blocked.assert_status(200);
    check_schema(
        "explainPlacement/200".to_owned(),
        &contract()["components"]["schemas"]["PlacementExplanation"],
        &blocked.json(),
    );
    assert_eq!(
        blocked.json()["decision"]["reason"],
        "node_tenancy_mismatch"
    );
    server.stop().await;
}

#[tokio::test]
async fn ephemeral_silence_is_only_on_reads_of_held_leases() {
    let f = Fixture::build().await;
    seed_ephemeral_matrix(&f, "releaseEphemeral").await;
    let diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    let offers = Arc::clone(&diagnostics.offers);
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let server = Server::launch(listener, Arc::clone(&f.s), Some(diagnostics));
    let auth = f.auth("project_admin");
    let list = format!("{}/ephemeral-requests", f.project_path());
    let id = ephemeral_request_id("project_admin");
    let path = format!("{list}/{id}");
    let (_, token) = auth.0.as_deref().unwrap().split_once(' ').unwrap();
    let query = Query {
        actor: Actor::Session(verifier(CredentialKind::Session, token)),
        at: time(),
        kind: QueryKind::Get(Subject::Object(Object {
            collection: Collection::Ephemeral { project: f.project },
            id,
        })),
    };
    let stored = async || {
        let value = f.s.read(query.clone()).await.unwrap().unwrap().value;
        let View::Resource(resource) = value else {
            panic!("no request")
        };
        serde_json::to_vec(&resource).unwrap()
    };
    let before = stored().await;
    let get = || server.send(Method::GET, &path, auth, None, None);
    assert!(get().await.json()["lease"].get("silentSince").is_none());

    for ago in [21, 12, 3] {
        offers.attend(true, Instant::now() - Duration::from_secs(ago));
    }
    let clock = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let reply = get().await;
    reply.assert_status(200);
    let since = reply.json()["lease"]["silentSince"].as_u64().unwrap();
    assert!((20..=22).contains(&(clock - since)), "{clock} {since}");
    assert_eq!(reply.json()["state"], "admitted");
    let replies = server
        .send(Method::GET, &list, auth, None, None)
        .await
        .json();
    let item = replies["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id.to_string())
        .unwrap();
    assert!(item["lease"]["silentSince"].is_u64(), "{item}");
    assert!(replies["watchCursor"].is_null());
    assert_eq!(stored().await, before);

    let released = server
        .send(
            Method::PUT,
            &format!("{path}/release"),
            auth,
            Some(json!({"generation": ephemeral_generation("project_admin")})),
            None,
        )
        .await;
    released.assert_status(200);
    assert!(released.json()["lease"].get("silentSince").is_none());
    let ended = get().await.json();
    assert_eq!(ended["state"], "released");
    assert!(ended["lease"].get("silentSince").is_none());
    let local =
        f.s.read(Query {
            actor: Actor::Internal,
            at: time(),
            kind: QueryKind::LocalNode { node_id: f.node },
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    let View::Resource(Resource::Node(local)) = local else {
        panic!("no local node")
    };
    let node = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    let revision = local.cluster.ledger_revision;
    let fenced = proposal(
        &f.s,
        Actor::Node(node),
        Mutation::SetPlacementHold {
            node,
            expected_revision: revision,
            hold: PlacementHold {
                fenced: true,
                draining: false,
            },
        },
        Some(revision),
        time(),
    )
    .await;
    assert!(!matches!(fenced, Applied::Rejected(_)), "{fenced:?}");
    let destroyed = get().await.json();
    assert_eq!(destroyed["state"], "destroyed", "{destroyed}");
    assert_eq!(destroyed["lease"]["fenced"], true);
    assert!(destroyed["lease"].get("silentSince").is_none());
    server.stop().await;
}

#[tokio::test]
async fn ephemeral_explanations_use_offers_once_control_has_listened() {
    let f = Fixture::build().await;
    let mut inventory = volume_matrix_node(&f, f.node).await.inventory;
    inventory.platform = HostPlatform::Linux;
    inventory.logical_cpus = 2;
    inventory.memory_bytes = 1 << 30;
    inventory.virtualisation = None;
    inventory.disk = Some(DiskInventory {
        total_bytes: 1 << 30,
        available_bytes: 1 << 30,
    });
    let host = seed_host(&f, id(932), HostRole::Vm, inventory).await;
    let node = NodeActor {
        node_id: host.id,
        incarnation: host.cluster.incarnation,
    };
    let spec = EphemeralSpec {
        resources: Resources {
            cpu_millicores: 1000,
            memory_bytes: 1 << 20,
            disk_bytes: 512,
            gpu_memory_bytes: 0,
        },
        ..ephemeral_spec()
    };
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node,
            name: None,
            tenancy: None,
            roles: None,
            budgets: Some(NodeBudgets {
                ephemeral: spec.resources,
                ..Default::default()
            }),
        },
        Some(host.version),
        time(),
    )
    .await;
    let request_id = ephemeral_request_id("project_admin");
    let auth = f.auth("project_admin");
    let (_, token) = auth.0.as_deref().unwrap().split_once(' ').unwrap();
    proposal(
        &f.s,
        Actor::Session(verifier(CredentialKind::Session, token)),
        Mutation::SubmitEphemeral {
            project: f.project,
            request_id,
            spec: spec.clone(),
        },
        None,
        time(),
    )
    .await;
    let diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    let offers = Arc::clone(&diagnostics.offers);
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let server = Server::launch(listener, Arc::clone(&f.s), Some(diagnostics));
    let path = format!(
        "{}/ephemeral-requests/{}/placement",
        f.project_path(),
        request_id
    );
    let explain = async || {
        let reply = server.send(Method::GET, &path, auth, None, None).await;
        reply.assert_status(200);
        reply.json()
    };
    let now = Instant::now();
    offers.attend(true, now);
    let fits = json!({"fits": true, "reason": null});
    assert_eq!(explain().await, fits);
    offers.attend(false, now);
    for ago in [21, 12, 3] {
        offers.attend(true, now - Duration::from_secs(ago));
    }
    assert_eq!(
        explain().await,
        json!({"fits": false, "reason": "unavailable"})
    );
    offers.record(EphemeralOffer {
        node,
        kind: spec.kind,
        workload_kind: spec.workload_kind,
        access: spec.access,
        largest: spec.resources,
        images: [EphemeralImage {
            project: Some(f.project),
            name: spec.image,
            architecture: spec.architecture,
        }]
        .into(),
    });
    assert_eq!(explain().await, fits);
    server.stop().await;
}

#[tokio::test]
async fn forcing_a_node_removal_fences_its_ephemeral_lease_over_http() {
    let f = Fixture::build().await;
    let host = seed_vm_host(&f, id(926)).await;
    let node = NodeActor {
        node_id: host.id,
        incarnation: host.cluster.incarnation,
    };
    let spec = ephemeral_spec();
    let configured = proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node,
            name: None,
            tenancy: None,
            roles: None,
            budgets: Some(NodeBudgets {
                ephemeral: spec.resources,
                ..Default::default()
            }),
        },
        Some(host.version),
        time(),
    )
    .await;
    let Applied::Resource(Resource::Node(_)) = configured else {
        panic!("no configured node")
    };
    let auth = f.auth("project_admin");
    let (_, token) = auth.0.as_deref().unwrap().split_once(' ').unwrap();
    let owner = Actor::Session(verifier(CredentialKind::Session, token));
    let request_id = id(930);
    proposal(
        &f.s,
        owner,
        Mutation::SubmitEphemeral {
            project: f.project,
            request_id,
            spec,
        },
        None,
        time(),
    )
    .await;
    let local = volume_matrix_node(&f, f.node).await;
    let controller = NodeActor {
        node_id: local.id,
        incarnation: local.cluster.incarnation,
    };
    let planned =
        f.s.read(Query {
            actor: Actor::Node(controller),
            at: time(),
            kind: QueryKind::PlanEphemeralAdmission,
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    let View::EphemeralAdmission(Some(expected)) = planned else {
        panic!("no admission")
    };
    assert_eq!(expected.node, node);
    proposal(
        &f.s,
        Actor::Node(controller),
        Mutation::AdmitEphemeral {
            expected,
            lease_id: id(931),
        },
        None,
        time(),
    )
    .await;
    let version = volume_matrix_node(&f, host.id).await.version;
    let server = f.serve().await;
    let remove = format!("/nodes/{}", host.id);
    let operator = f.auth("operator");
    server
        .send(Method::DELETE, &remove, operator, None, Some(version))
        .await
        .code(ErrorCode::NodeHasReservations);
    server
        .send(
            Method::DELETE,
            &format!("{remove}?force=true"),
            operator,
            None,
            Some(version),
        )
        .await
        .assert_status(204);
    let path = format!("{}/ephemeral-requests/{request_id}", f.project_path());
    let shown = server
        .send(Method::GET, &path, auth, None, None)
        .await
        .json();
    assert_eq!(shown["state"], "destroyed", "{shown}");
    assert_eq!(shown["lease"]["fenced"], true);
    server.stop().await;
}

#[tokio::test]
async fn ephemeral_http_hides_foreign_requests_and_reservations() {
    let f = Fixture::build().await;
    seed_ephemeral_matrix(&f, "releaseEphemeral").await;
    let read_only_key = key(
        &f.s,
        Actor::Session(verifier(
            CredentialKind::Session,
            f.auth("project_admin")
                .0
                .as_deref()
                .unwrap()
                .strip_prefix("Bearer ")
                .unwrap(),
        )),
        f.project,
        934,
        vec![KeyAction::ProjectRead],
    )
    .await;
    let server = f.serve().await;
    let list = format!("{}/ephemeral-requests", f.project_path());
    let present = format!("{list}/{}", ephemeral_request_id("project_admin"));
    let absent = format!("{list}/{}", id(999));
    for auth in [
        f.auth("foreign_organisation_owner"),
        f.auth("foreign_project_key"),
        &Auth::key(&read_only_key),
    ] {
        for suffix in ["", "/placement"] {
            let denied = server
                .send(Method::GET, &format!("{present}{suffix}"), auth, None, None)
                .await;
            let missing = server
                .send(Method::GET, &format!("{absent}{suffix}"), auth, None, None)
                .await;
            denied.identical_missing(&missing);
        }
    }
    let allowed = server
        .send(Method::GET, &present, f.auth("project_key"), None, None)
        .await;
    allowed.assert_status(200);
    let value = allowed.json();
    assert_eq!(value["state"], "admitted");
    assert!(value["lease"].get("node").is_none());
    assert!(value.get("sequence").is_none());
    assert!(value.get("submittedTurn").is_none());
    let queue = server
        .send(
            Method::GET,
            "/ephemeral-queue",
            f.auth("operator"),
            None,
            None,
        )
        .await;
    queue.assert_status(200);
    assert_eq!(queue.json(), json!({"waiting": 0}));

    // A key that may read apps but not environments is not told that
    // environments run.
    let path = format!("{}/work-queue", f.project_path());
    let read = |path: String, auth: Auth| {
        let server = &server;
        async move {
            let reply = server.send(Method::GET, &path, &auth, None, None).await;
            reply.assert_status(200);
            let value = reply.json();
            check_schema(
                "getWorkQueue/200".to_owned(),
                &contract()["components"]["schemas"]["WorkQueue"],
                &value,
            );
            value["running"].as_array().unwrap().clone()
        }
    };
    let own = read(path.clone(), f.auth("project_key").clone()).await;
    assert_eq!(own.len(), 5);
    assert!(
        own.iter()
            .all(|item| item["work"]["id"].is_string() && item.get("nodeId").is_none())
    );
    assert!(read(path, Auth::key(&read_only_key)).await.is_empty());
    // What stops a machine from going down is for operators only.
    let maintenance = |auth: Auth| {
        let server = &server;
        async move {
            server
                .send(Method::GET, "/node-maintenance", &auth, None, None)
                .await
        }
    };
    let report = maintenance(f.auth("operator").clone()).await;
    report.assert_status(200);
    check_schema(
        "getNodeMaintenance/200".to_owned(),
        &contract()["components"]["schemas"]["NodeMaintenanceReport"],
        &report.json(),
    );
    let node = &report.json()["items"][0];
    assert_eq!(node["nodeId"], f.node.to_string());
    let leaving = node["leaving"].as_array().unwrap();
    assert_eq!(leaving.len(), 5);
    assert!(
        leaving
            .iter()
            .all(|item| item["how"] == "ends" && item["work"].get("id").is_none())
    );
    maintenance(f.auth("project_key").clone())
        .await
        .assert_status(404);
    let seen = read("/work-queue".to_owned(), f.auth("operator").clone()).await;
    assert_eq!(seen.len(), 5);
    for item in seen {
        assert_eq!(item["nodeId"], f.node.to_string());
        assert_eq!(item["work"]["organisationId"], f.org.to_string());
        for hidden in ["id", "projectId", "name"] {
            assert!(item["work"].get(hidden).is_none(), "{hidden}");
        }
    }
    server.stop().await;
}

#[tokio::test]
async fn relative_lifetimes_after_downtime() {
    let store = Arc::new(MemoryStore::default());
    let at = time() - 7_200;
    let node_id = canaverald::NodeIdentity::TRANSIENT_NODE_ID;
    let node = NodeActor {
        node_id,
        incarnation: 1,
    };
    let bootstrap = credential(CredentialKind::Setup);
    proposal(
        &store,
        Actor::Internal,
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: id(1001),
            node_id,
            installation_name: "Clock fixture".into(),
            node_name: "Clock fixture".into(),
            inventory: NodeInventory {
                features: Default::default(),
                platform: HostPlatform::Linux,
                architecture: std::env::consts::ARCH.into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                gpu_memory_bytes: None,
                reported_at: at,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
            },
            operator_setup: grant(1002, &bootstrap, at + MAX_SETUP_LIFETIME),
        },
        None,
        at,
    )
    .await;
    let server = Server::start(Arc::clone(&store)).await;
    macro_rules! put {
        ($path:expr, $auth:expr, $json:expr $(,)?) => {
            server.send(Method::PUT, $path, $auth, Some($json), None)
        };
    }
    let assert_timing = |reply: &Reply, issued: u64, lifetime: u64| {
        // Two capped ticks may have accrued before issuance. The exact
        // upper bound also covers the case where neither was outstanding.
        let lifetime = lifetime + 10;
        assert_eq!(reply.headers["canaveral-logical-time"], issued.to_string());
        assert_eq!(
            reply.headers["canaveral-expires-at"],
            (issued + lifetime).to_string()
        );
        assert_eq!(
            reply.headers["canaveral-remaining-seconds"],
            lifetime.to_string()
        );
    };
    let operator = person(&store, &bootstrap).await;
    let session = put!(
        &format!("/auth/sessions/{}", id(1000)),
        &Auth::default(),
        login_body(operator.account, PASSWORD),
    )
    .await;
    assert_timing(&session, at, MAX_SESSION_LIFETIME);
    let issued_session = Auth::bearer(session.json()["token"].as_str().unwrap());

    let work = tempfile::tempdir().unwrap();
    let session_path = work.path().join("operator");
    let operator_token = operator
        .auth
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    private_test_file(
        &session_path,
        &json!({"token": operator_token, "origin": server.base}).to_string(),
    );
    let created = cli(&server, &session_path, &["org", "create", "Clock fixture"]).await;
    let org = created["organisation"]["id"].as_str().unwrap();
    let organisation_path = format!("/organisations/{org}");
    let setup_path = format!("{organisation_path}/first-owner-setup");
    let replacement = credential(CredentialKind::Setup);
    let replaced = put!(
        &setup_path,
        &operator.auth,
        json!({"id": id(1003), "token": replacement, "ttlSeconds": 110}),
    )
    .await;
    assert_eq!(replaced.status, 204);
    assert_timing(&replaced, at, 110);
    let owner = person(&store, &replacement).await;
    let org_id = Uuid::parse_str(org).unwrap();
    let member_path = format!("{organisation_path}/members/{}", id(1004));
    let invitation = credential(CredentialKind::Setup);
    let setup = json!({"id": id(1005), "token": invitation, "ttlSeconds": 120});
    let member = put!(
        &member_path,
        &owner.auth,
        json!({"role": "member", "setup": setup}),
    )
    .await;
    assert_eq!(member.status, 201);
    assert_timing(&member, at, 120);
    let issue_path = format!("{organisation_path}/setup-credentials/{}", id(1006));
    let new_token = credential(CredentialKind::Setup);
    let old = put!(
        &issue_path,
        &owner.auth,
        json!({"memberId": id(1004), "token": new_token, "expiresAt": time() + 120}),
    )
    .await;
    old.code(ErrorCode::InvalidRequest);
    let issued = put!(
        &issue_path,
        &owner.auth,
        json!({"memberId": id(1004), "token": new_token}),
    )
    .await;
    assert_eq!(issued.status, 204);
    assert_timing(&issued, at, MAX_SETUP_LIFETIME);
    let join_path = format!("/join-tokens/{}", id(1007));
    let join = put!(
        &join_path,
        &operator.auth,
        json!({"token": credential(CredentialKind::Join), "ttlSeconds": 90}),
    )
    .await;
    assert_eq!(join.status, 201);
    assert_timing(&join, at, 90);

    proposal(
        &store,
        operator.actor,
        Mutation::ConfigureNode {
            node,
            name: None,
            tenancy: None,
            roles: Some(NodeRoles {
                control: true,
                host: BTreeSet::from([HostRole::Vm]),
            }),
            budgets: Some(NodeBudgets {
                ephemeral: Resources {
                    cpu_millicores: 100,
                    ..Default::default()
                },
                ..Default::default()
            }),
        },
        Some(1),
        time(),
    )
    .await;
    let scope = project(&store, owner.actor, org_id, 1008).await;
    let project_token = credential(CredentialKind::ProjectKey);
    let key_path = format!(
        "{organisation_path}/projects/{}/keys/{}",
        scope.project_id,
        id(1009)
    );
    let created_key = put!(
        &key_path,
        &owner.auth,
        json!({"name": "Clock fixture", "token": project_token, "actions": ["ephemeral:use"]})
    )
    .await;
    assert_eq!(created_key.status, 201);
    assert!(!created_key.headers.contains_key("canaveral-expires-at"));
    let key_auth = Auth::key(&project_token);
    let path = format!(
        "{organisation_path}/projects/{}/ephemeral-requests/{}",
        scope.project_id,
        id(1010)
    );
    let mut request = json!(ephemeral_spec());
    request.as_object_mut().unwrap().remove("queueDeadline");
    request["queueTtlSeconds"] = json!(720);
    let mut absolute_request = request.clone();
    absolute_request["queueDeadline"] = json!(time() + 720);
    put!(&path, &key_auth, absolute_request)
        .await
        .code(ErrorCode::InvalidRequest);
    let waiting = put!(&path, &key_auth, request).await;
    assert_eq!(waiting.json()["state"], "waiting");
    assert_eq!(waiting.json()["spec"]["queueDeadline"], at + 730);
    assert_timing(&waiting, at, 720);

    let View::EphemeralAdmission(Some(expected)) = store
        .read(Query {
            actor: Actor::Node(node),
            at: time(),
            kind: QueryKind::PlanEphemeralAdmission,
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("request could not be admitted");
    };
    proposal(
        &store,
        Actor::Node(node),
        Mutation::AdmitEphemeral {
            expected,
            lease_id: id(1011),
        },
        None,
        time(),
    )
    .await;
    testing::tick_to(&*store, at + 5).await;
    let renew_path = format!("{path}/renew");
    put!(&renew_path, &key_auth, json!({"deadline": time() + 300}))
        .await
        .code(ErrorCode::InvalidRequest);
    let generation = waiting.json()["generation"].clone();
    assert_eq!(generation, 1);
    put!(&renew_path, &key_auth, json!({"ttlSeconds": 900}))
        .await
        .code(ErrorCode::InvalidRequest);
    put!(
        &renew_path,
        &key_auth,
        json!({"ttlSeconds": 900, "generation": 2})
    )
    .await
    .code(ErrorCode::EphemeralTransition);
    let renewed = put!(
        &renew_path,
        &key_auth,
        json!({"ttlSeconds": 900, "generation": generation})
    )
    .await;
    assert_eq!(renewed.status, 200);
    assert_timing(&renewed, at + 5, 900);
    assert_eq!(renewed.json()["lease"]["deadline"], at + 915);

    for (elapsed, expected) in [(99, "available"), (100, "expired")] {
        testing::tick_to(&*store, at + elapsed).await;
        let list = server
            .send(Method::GET, "/join-tokens", &operator.auth, None, None)
            .await;
        assert_eq!(list.json()["items"][0]["state"], expected);
    }
    for (elapsed, status) in [(43_209, 200), (43_210, 401)] {
        testing::advance_memory_fixture_clock(&store, at + elapsed);
        assert_eq!(
            server
                .send(Method::GET, "/me", &issued_session, None, None)
                .await
                .status,
            status
        );
    }
    let verifier = CredentialKind::Setup.verifier(&new_token).unwrap();
    let check_setup = || {
        store.read(Query {
            actor: Actor::Setup(verifier),
            at: time(),
            kind: QueryKind::CheckSetup,
        })
    };
    testing::advance_memory_fixture_clock(&store, at + 86_409);
    assert_eq!(
        check_setup().await.unwrap().unwrap().value,
        View::SetupUsable
    );
    testing::tick_to(&*store, at + 86_410).await;
    assert!(matches!(
        check_setup().await,
        Ok(Err(ErrorCode::InvalidCredentials))
    ));
    server.stop().await;
}

fn relative_submission() -> Value {
    let mut request = json!(ephemeral_spec());
    request.as_object_mut().unwrap().remove("queueDeadline");
    request["queueTtlSeconds"] = json!(720);
    request
}

#[tokio::test]
async fn ephemeral_api_refuses_new_work_without_a_clock_driver() {
    let fixture = Fixture::build().await;
    seed_ephemeral_matrix(&fixture, "renewEphemeral").await;
    let server = Server::start_with(
        Arc::new(ObservedStore::new(&fixture)),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let path = format!("{}/ephemeral-requests/{}", fixture.project_path(), id(1012));
    server
        .send(
            Method::PUT,
            &path,
            fixture.auth("project_admin"),
            Some(relative_submission()),
            None,
        )
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    let held = format!(
        "{}/ephemeral-requests/{}",
        fixture.project_path(),
        ephemeral_request_id("project_admin")
    );
    server
        .send(
            Method::PUT,
            &format!("{held}/renew"),
            fixture.auth("project_admin"),
            Some(json!({
                "ttlSeconds": 900,
                "generation": ephemeral_generation("project_admin"),
            })),
            None,
        )
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    server
        .send(
            Method::GET,
            &format!("{held}/placement"),
            fixture.auth("project_admin"),
            None,
            None,
        )
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    server.stop().await;
}

#[tokio::test]
async fn permanent_cli_and_project_watch_use_the_same_resource_versions() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let owner = f.auth("project_admin");
    let token = owner.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    private_test_file(
        &session,
        &json!({"token": token, "origin": server.base}).to_string(),
    );
    let filename = directory.path().join("spec.json");
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    for kind in [
        PermanentKind::Vm,
        PermanentKind::Service,
        PermanentKind::Route,
    ] {
        let noun = kind.path().trim_end_matches('s');
        let mut spec = permanent_spec(kind);
        std::fs::write(&filename, json!(spec).to_string()).unwrap();
        let base = [
            "permanent",
            "--organisation",
            &org,
            "--project",
            &project,
            noun,
        ];
        let operation = Uuid::new_v4().to_string();
        let call = |tail: &[&str]| {
            base.iter()
                .copied()
                .chain(tail.iter().copied())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let chosen = Uuid::new_v4().to_string();
        let mut output = call(&["create", &chosen, "--spec", filename.to_str().unwrap()]);
        output.splice(0..0, ["--operation-id".into(), operation]);
        let created = cli(
            &server,
            &session,
            &output.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        let replay = cli(
            &server,
            &session,
            &output.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(created, replay);
        assert_eq!(created["id"], chosen);
        let object = created["id"].as_str().unwrap();
        let list = call(&["list"]);
        let list = cli(
            &server,
            &session,
            &list.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(list["items"][0], created);
        let cursor = list["watchCursor"].as_str().unwrap();
        let show = call(&["show", object]);
        let mut shown = cli(
            &server,
            &session,
            &show.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        if kind == PermanentKind::Service {
            let plain = server
                .send(
                    Method::GET,
                    &format!("{}/{}/{object}", f.project_path(), kind.path()),
                    f.auth("project_admin"),
                    None,
                    None,
                )
                .await;
            plain.assert_status(200);
            let tails = shown
                .as_object_mut()
                .unwrap()
                .remove("replicaOutput")
                .unwrap();
            let expected: Vec<_> = (0..spec.replica_count())
                .map(|replica| json!({"replica": replica, "state": "tail_gone"}))
                .collect();
            assert_eq!(tails, json!(expected));
            assert_eq!(shown, plain.json());

            // Placement is pending until control commits an image resolution outcome.
            let steps = shown
                .as_object_mut()
                .unwrap()
                .remove("replicaSteps")
                .unwrap();
            let steps = steps.as_array().unwrap();
            assert_eq!(steps.len(), usize::from(spec.replica_count()));
            for (replica, step) in steps.iter().enumerate() {
                assert_eq!(
                    step,
                    &json!({"replica":replica,"remotePlacement":{"state":"pending"}})
                );
            }
        }
        if kind == PermanentKind::Vm {
            // A VM waits for a host at once: there is no image to resolve first.
            let steps = shown.as_object_mut().unwrap().remove("replicaSteps");
            assert_eq!(
                steps,
                Some(json!([{"replica":0,"remotePlacement":
                    {"state":"blocked","reason":"no_eligible_host"}}]))
            );
            let waits = shown["conditions"].as_array_mut().unwrap().pop();
            assert_eq!(
                waits,
                Some(
                    json!({"type":"placement_blocked","reason":"no_eligible_host",
                    "message":"Replica 0"})
                )
            );
        }
        assert_eq!(shown, created);
        let stack = id(999).to_string();
        let adopt = call(&["adopt", object, "--version", "1", "--stack", &stack]);
        let managed = cli(
            &server,
            &session,
            &adopt.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(managed["managedBy"]["id"], stack);
        spec.name = "edited-fixture".into();
        std::fs::write(&filename, json!({"name": spec.name}).to_string()).unwrap();
        let edit = call(&[
            "edit",
            object,
            "--version",
            "2",
            "--spec",
            filename.to_str().unwrap(),
        ]);
        let edited = cli(
            &server,
            &session,
            &edit.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(edited["generation"], 2);
        assert_eq!(edited["drift"]["kind"], "direct");
        let watch = call(&["watch", "--cursor", cursor]);
        let event = cli(
            &server,
            &session,
            &watch.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(event["subject"]["id"], object);
        assert_eq!(event["resourceVersion"], 2);
        if kind == PermanentKind::Service {
            assert!(event["resource"].is_object());
            assert!(event["resource"].get("replicaOutput").is_none());
        }
        let release = call(&["release", object, "--version", "3"]);
        let direct = cli(
            &server,
            &session,
            &release.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert!(direct["drift"].is_null());
        let version = if kind == PermanentKind::Service {
            let mut version = direct["version"].as_u64().unwrap();
            for replicas in [3, 1] {
                std::fs::write(
                    &filename,
                    json!({"workload":{"config":{"replicas":replicas}}}).to_string(),
                )
                .unwrap();
                let args = call(&[
                    "edit",
                    object,
                    "--version",
                    &version.to_string(),
                    "--spec",
                    filename.to_str().unwrap(),
                ]);
                let scaled = cli(
                    &server,
                    &session,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                )
                .await;
                assert_eq!(scaled["spec"]["workload"]["config"]["replicas"], replicas);
                assert_eq!(scaled["generation"], 2);
                assert_eq!(
                    scaled["conditions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| {
                            entry["type"] == "scaling_down"
                                && entry["reason"] == "replica_retirement_pending"
                        }),
                    replicas == 1
                );
                version = scaled["version"].as_u64().unwrap();
            }
            for verb in ["stop", "start"] {
                let args = call(&[verb, object]);
                let changed = cli(
                    &server,
                    &session,
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                )
                .await;
                let config = &changed["spec"]["workload"]["config"];
                assert_eq!(config["replicas"], 1);
                assert_eq!(
                    config.get("stopped"),
                    (verb == "stop").then_some(&json!(true))
                );
                assert_eq!(
                    changed["conditions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|entry| {
                            // The span of the scale-down above is still open.
                            entry["type"] == "stopping"
                                && entry["reason"] == "replicas_stopping"
                                && entry["since"].is_u64()
                        }),
                    verb == "stop"
                );
                version = changed["version"].as_u64().unwrap();
                if verb == "stop" {
                    let args = call(&["versions", object]);
                    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                    let kept = cli(&server, &session, &args).await;
                    assert_eq!(kept["versions"].as_array().unwrap().len(), 1);
                    assert_eq!(kept["versions"][0]["generation"], 1);
                    assert_eq!(kept["versions"][0]["wasReady"], false);
                    assert_eq!(kept["versions"][0]["changedBy"]["kind"], "person");
                    assert!(kept["versions"][0]["changedAt"].is_u64());
                    let earlier = kept["versions"][0]["spec"]["name"].clone();
                    assert_ne!(earlier, "edited-fixture");
                    let args = call(&["rollback", object, "--to", "1", "--data-stays"]);
                    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
                    let back = cli(&server, &session, &args).await;
                    assert_eq!(back["spec"]["name"], earlier);
                    let config = &back["spec"]["workload"]["config"];
                    assert_eq!(
                        (&config["replicas"], &config["stopped"]),
                        (&json!(1), &json!(true))
                    );
                }
            }
            version
        } else {
            4
        };
        let delete = call(&["delete", object, "--version", &version.to_string()]);
        let deleted = cli(
            &server,
            &session,
            &delete.iter().map(String::as_str).collect::<Vec<_>>(),
        )
        .await;
        assert_eq!(deleted["state"], "deleting");

        let path = format!("{}/{}/{object}", f.project_path(), kind.path());
        let foreign = f.auth("foreign_organisation_owner");
        let hidden = server.send(Method::GET, &path, foreign, None, None).await;
        let absent = server
            .send(
                Method::GET,
                &format!("{}/{}/{}", f.project_path(), kind.path(), id(444)),
                foreign,
                None,
                None,
            )
            .await;
        hidden.identical_missing(&absent);
    }
    server.stop().await;
}

#[tokio::test]
async fn the_cli_gives_a_service_internet_access_and_takes_it_away() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let auth = f.auth("project_admin");
    let token = auth.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    private_test_file(
        &session,
        &json!({"token": token, "origin": server.base}).to_string(),
    );
    let filename = directory.path().join("spec.json");
    let spec = permanent_spec(PermanentKind::Service);
    std::fs::write(&filename, json!(spec).to_string()).unwrap();
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let object = Uuid::new_v4().to_string();
    let file = filename.to_str().unwrap();
    for (tail, access) in [
        (vec!["create", &object, "--spec", file], None),
        (
            vec!["internet-access", &object, "on", "--version=1"],
            Some(true),
        ),
        // A read omits the setting while it is off.
        (vec!["internet-access", &object, "off", "--version=2"], None),
    ] {
        let scope = ["--organisation", &org, "--project", &project, "service"];
        let args = [&["permanent"], &scope[..], (&*tail)].concat();
        let service = cli(&server, &session, &args).await;
        assert_eq!(
            service["spec"]["workload"]["config"].get("internetAccess"),
            access.map(Value::from).as_ref()
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn permanent_partial_writes_require_versions_and_redact_write_only_receipts() {
    let mut f = Fixture::build().await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    let server = f.serve().await;
    let path = format!("{}/services/{}", f.project_path(), id(995));
    let manage = format!("{path}/management");
    let owner = f.auth("project_admin");
    let key = f.auth("permanent_key");
    server
        .send(Method::GET, &path, key, None, None)
        .await
        .code(ErrorCode::NotFound);
    server
        .send(Method::DELETE, &path, owner, None, None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(
            Method::PUT,
            &manage,
            owner,
            Some(json!({"manager":{"kind":"direct"}})),
            None,
        )
        .await
        .code(ErrorCode::PreconditionRequired);
    let operation = id(4_000);
    let patch = Some(json!({"spec":{"workload":{"config":{"replicas":2}}}}));
    let edited = server
        .send_id(Method::PATCH, &path, key, patch.clone(), Some(1), operation)
        .await;
    edited.assert_status(200);
    assert_eq!(edited.json(), json!({"version":2}));
    assert_eq!(edited.headers["etag"], "\"2\"");
    let replay = server
        .send_id(Method::PATCH, &path, key, patch, Some(1), operation)
        .await;
    assert_eq!(replay.bytes, edited.bytes);
    let current = server
        .send(Method::GET, &path, owner, None, None)
        .await
        .json();
    assert_eq!(current["spec"]["name"], "fixture");
    assert_eq!(current["spec"]["workload"]["config"]["replicas"], 2);
    assert_eq!(
        current["spec"]["workload"]["config"]["containers"][0]["name"],
        "web"
    );
    let conditions = current["conditions"].as_array().unwrap();
    assert!(
        !conditions
            .iter()
            .any(|condition| condition["type"] == "reference_unresolved")
    );
    assert!(
        !conditions
            .iter()
            .any(|condition| condition["type"] == "placement_blocked")
    );
    assert_eq!(
        current["replicaSteps"],
        json!([
            {"replica":0,"remotePlacement":{"state":"pending"}},
            {"replica":1,"remotePlacement":{"state":"pending"}}
        ])
    );
    let conflict = server.send(Method::DELETE, &path, key, None, Some(1)).await;
    conflict.code(ErrorCode::VersionConflict);
    assert_eq!(conflict.headers["etag"], "\"2\"");
    let removing = server.send(Method::DELETE, &path, key, None, Some(2)).await;
    assert_eq!(removing.json(), json!({"version":3}));

    let vm_path = format!("{}/vms/{}", f.project_path(), id(496));
    let vm = permanent_spec(PermanentKind::Vm);
    let created = server
        .send(Method::PUT, &vm_path, key, Some(json!({"spec":vm})), None)
        .await;
    assert_eq!(created.json(), json!({"version":1}));
    let win = server.send(Method::PATCH, &vm_path, owner, Some(json!({
        "spec":{"workload":{"config":{"architecture":"x86_64","boot":{
            "platform":"windows","image":null,"installMedia":{"id":id(496)},"uefi":true,"vtpm":true
        }}}}
    })), Some(1)).await;
    win.assert_status(200);
    let intent = win.json();
    assert!(
        intent["spec"]["workload"]["config"]["boot"]
            .get("image")
            .is_none()
    );
    assert_eq!(
        intent["spec"]["workload"]["config"]["resources"]["cpuMillicores"],
        100
    );
    server
        .send(
            Method::PATCH,
            &vm_path,
            owner,
            Some(json!({"spec":{"name":null}})),
            Some(2),
        )
        .await
        .code(ErrorCode::InvalidRequest);

    server.stop().await;
}

/// A submission or renewal that committed before the clock froze replays its
/// receipt under the same operation ID. Only new work waits for the clock.
#[tokio::test]
async fn ephemeral_api_replays_committed_work_while_the_clock_is_frozen() {
    let fixture = Fixture::build().await;
    seed_ephemeral_matrix(&fixture, "renewEphemeral").await;
    let store = Arc::new(ObservedStore::new(&fixture));
    store.clock.store(true, std::sync::atomic::Ordering::SeqCst);
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let auth = fixture.auth("project_admin");
    let held = format!(
        "{}/ephemeral-requests/{}",
        fixture.project_path(),
        ephemeral_request_id("project_admin")
    );
    let renew = format!("{held}/renew");
    let renewal = json!({
        "ttlSeconds": 900,
        "generation": ephemeral_generation("project_admin"),
    });
    let submit = format!("{}/ephemeral-requests/{}", fixture.project_path(), id(1013));
    let (renew_op, submit_op) = (id(1014), id(1015));

    // Both commit, and their responses are lost.
    let renewed = server
        .send_id(
            Method::PUT,
            &renew,
            auth,
            Some(renewal.clone()),
            None,
            renew_op,
        )
        .await;
    renewed.assert_status(200);
    let submitted = server
        .send_id(
            Method::PUT,
            &submit,
            auth,
            Some(relative_submission()),
            None,
            submit_op,
        )
        .await;
    submitted.assert_status(201);

    // The installation enters the clock freeze, and the client retries.
    store
        .clock
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let replayed = server
        .send_id(
            Method::PUT,
            &renew,
            auth,
            Some(renewal.clone()),
            None,
            renew_op,
        )
        .await;
    replayed.assert_status(200);
    assert_eq!(replayed.json(), renewed.json());
    let replayed = server
        .send_id(
            Method::PUT,
            &submit,
            auth,
            Some(relative_submission()),
            None,
            submit_op,
        )
        .await;
    replayed.assert_status(201);
    assert_eq!(replayed.json(), submitted.json());

    // The receipt also decides a conflicting reuse of the operation ID.
    let mut longer = renewal.clone();
    longer["ttlSeconds"] = json!(1_200);
    server
        .send_id(Method::PUT, &renew, auth, Some(longer), None, renew_op)
        .await
        .code(ErrorCode::OperationConflict);
    // New work under a new operation ID is refused until the clock returns.
    server
        .send(Method::PUT, &renew, auth, Some(renewal), None)
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    server
        .send(
            Method::PUT,
            &format!("{}/ephemeral-requests/{}", fixture.project_path(), id(1016)),
            auth,
            Some(relative_submission()),
            None,
        )
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    // A caller cannot read another principal's receipt.
    server
        .send_id(
            Method::PUT,
            &renew,
            fixture.auth("member"),
            Some(json!({
                "ttlSeconds": 900,
                "generation": ephemeral_generation("project_admin"),
            })),
            None,
            renew_op,
        )
        .await
        .code(ErrorCode::EphemeralClockUnavailable);
    server.stop().await;
}

#[tokio::test]
async fn service_read_shows_derived_placement_steps_to_project_readers() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let object_id = id(498);
    let path = format!("{}/services/{object_id}", f.project_path());
    let spec = permanent_spec(PermanentKind::Service);
    let replicas = spec.replica_count();
    server
        .send(Method::PUT, &path, owner, Some(json!({"spec":spec})), None)
        .await
        .assert_status(201);
    let blocked_condition = json!({
        "type":"placement_blocked","reason":"images_unresolved","message":"Replica 0"
    });
    let pending = json!({"state":"pending"});
    let blocked = json!({"state":"blocked","reason":"images_unresolved"});
    for step in [&pending, &blocked] {
        if step == &blocked {
            // Commit the resolver's failure through the same command used
            // by the reconciler, then check the read projection.
            assert!(matches!(
                proposal(
                    &f.s,
                    Actor::Internal,
                    Mutation::RemotePlacement {
                        controller: NodeActor {
                            node_id: f.node,
                            incarnation: 1
                        },
                        time: PlacementTime {
                            boot: id(499),
                            elapsed_nanos: 1
                        },
                        action: Box::new(RemotePlacement::ResolveImages {
                            failure: None,
                            object: Object {
                                collection: Collection::Permanent {
                                    project: f.project,
                                    resource_kind: PermanentKind::Service,
                                },
                                id: object_id,
                            },
                            generation: 1,
                            images: None,
                        }),
                        secret_files: true,
                        service_steps: true,
                    },
                    None,
                    time(),
                )
                .await,
                Applied::Resource(Resource::Permanent(_))
            ));
        }
        let expected: Vec<_> = (0..replicas)
            .map(|replica| json!({"replica":replica,"remotePlacement":step}))
            .collect();
        for actor in ["project_admin", "project_key"] {
            let shown = server
                .send(Method::GET, &path, f.auth(actor), None, None)
                .await
                .json();
            assert_eq!(shown["replicaSteps"], json!(expected), "{actor}");
            let conditions = shown["conditions"].as_array().unwrap();
            assert_eq!(conditions.contains(&blocked_condition), step == &blocked);
            assert!(
                !conditions
                    .iter()
                    .any(|condition| condition["reason"] == "resolver_pending")
            );
        }
    }
    // Pages carry the stored record, without the derived steps.
    let page = server
        .send(
            Method::GET,
            &format!("{}/services", f.project_path()),
            owner,
            None,
            None,
        )
        .await
        .json();
    assert!(page["items"][0].get("replicaSteps").is_none());
    assert!(
        !page["items"][0]["conditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|condition| condition["type"] == "placement_blocked")
    );
    server
        .send(
            Method::GET,
            &path,
            f.auth("foreign_organisation_owner"),
            None,
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

/// CVRL-308 over the API: the project admin role alone builds and reads
/// output, a change of role counts from the next request, and a person can
/// own one project while being a member of another.
#[tokio::test]
async fn members_use_a_project_and_only_its_admins_build() {
    let f = Fixture::build().await;
    let organisation_owner = session_actor(f.auth("organisation_owner"));
    project_member(
        &f.s,
        organisation_owner,
        f.empty_project,
        3,
        ProjectRole::Admin,
    )
    .await;
    let server = f.serve().await;
    let (owner, member) = (f.auth("project_admin"), f.auth("member"));
    let base = f.project_path();
    let service = |base: &str, n| format!("{base}/services/{}", id(n));
    let body = || Some(json!({"spec": permanent_spec(PermanentKind::Service)}));
    let set_role = |role: &'static str, version| {
        let path = format!("{base}/members/{}", id(53));
        let server = &server;
        async move {
            server
                .send(
                    Method::PATCH,
                    &path,
                    owner,
                    Some(json!({"role": role})),
                    Some(version),
                )
                .await
                .assert_status(200);
        }
    };

    // The same session builds in the project it owns and not in the other.
    let elsewhere = format!(
        "/organisations/{}/projects/{}",
        f.org, f.empty_project.project_id
    );
    server
        .send(Method::PUT, &service(&elsewhere, 498), member, body(), None)
        .await
        .assert_status(201);
    let path = service(&base, 498);
    server
        .send(Method::PUT, &path, member, body(), None)
        .await
        .code(ErrorCode::Forbidden);

    set_role("admin", 1).await;
    server
        .send(Method::PUT, &path, member, body(), None)
        .await
        .assert_status(201);
    let output = format!("{path}?output=running");
    server
        .send(Method::GET, &output, member, None, None)
        .await
        .assert_status(200);

    set_role("member", 2).await;
    // A member no longer sees what they built, and still may not build.
    let services = format!("{base}/services");
    for (method, path, body, version, code) in [
        (Method::GET, &output, None, None, ErrorCode::NotFound),
        (Method::GET, &path, None, None, ErrorCode::NotFound),
        (Method::DELETE, &path, None, Some(1), ErrorCode::NotFound),
        (Method::GET, &services, None, None, ErrorCode::Forbidden),
        (
            Method::PUT,
            &service(&base, 499),
            body(),
            None,
            ErrorCode::Forbidden,
        ),
    ] {
        server
            .send(method, path, member, body, version)
            .await
            .code(code);
    }
    // What a member keeps: the apps shown to them and borrowed environments.
    server
        .send(Method::GET, &format!("{base}/apps"), member, None, None)
        .await
        .assert_status(200);
    server
        .send(
            Method::PUT,
            &format!("{base}/ephemeral-requests/{}", id(1016)),
            member,
            Some(relative_submission()),
            None,
        )
        .await
        .assert_status(201);
    server.stop().await;
}

#[tokio::test]
async fn service_output_queries_share_project_scope_and_use_named_missing_state() {
    let fixture = Fixture::build().await;
    let server = fixture.serve().await;
    let path = format!("{}/services/{}", fixture.project_path(), id(498));
    let missing = format!("{}/services/{}", fixture.project_path(), id(499));
    let owner = fixture.auth("project_admin");
    let spec = serde_json::to_value(permanent_spec(PermanentKind::Service)).unwrap();
    let replicas = spec["workload"]["config"]["replicas"].as_u64().unwrap();
    let expected: Vec<_> = (0..replicas)
        .map(|replica| json!({"replica": replica, "state":"tail_gone"}))
        .collect();
    let created = server
        .send(Method::PUT, &path, owner, Some(json!({"spec": spec})), None)
        .await
        .json();
    assert!(created.get("replicaOutput").is_none());
    for query in ["", "?output=last_exit", "?output=running"] {
        for name in ["project_admin", "member", "viewer", "project_key"] {
            let reply = server
                .send(
                    Method::GET,
                    &format!("{path}{query}"),
                    fixture.auth(name),
                    None,
                    None,
                )
                .await;
            if matches!(name, "member" | "viewer") {
                reply.code(ErrorCode::NotFound);
                continue;
            }
            let resource = reply.json();
            if query.is_empty() {
                assert!(resource.get("replicaOutput").is_none(), "{name}");
            } else {
                assert_eq!(resource["replicaOutput"], json!(expected), "{name}");
            }
        }
        for name in [
            "foreign_organisation_owner",
            "foreign_project_key",
            "key_lacking_action",
        ] {
            let auth = fixture.auth(name);
            let existing = server
                .send(Method::GET, &format!("{path}{query}"), auth, None, None)
                .await;
            let missing = server
                .send(Method::GET, &format!("{missing}{query}"), auth, None, None)
                .await;
            existing.identical_problem(&missing);
            assert_ne!(existing.status, 200);
        }
    }
    let logs = format!("{path}/logs");
    for name in ["project_admin", "project_key"] {
        let reply = server
            .send(Method::GET, &logs, fixture.auth(name), None, None)
            .await
            .json();
        let silent: Vec<_> = (0..replicas)
            .map(|replica| {
                json!({"replica": replica, "state": "no_output", "dropped": false, "runs": []})
            })
            .collect();
        assert_eq!(reply["replicas"], json!(silent), "{name}");
        assert_eq!(reply["more"], false);
    }
    for name in ["member", "viewer"] {
        server
            .send(Method::GET, &logs, fixture.auth(name), None, None)
            .await
            .code(ErrorCode::NotFound);
    }
    for name in ["foreign_organisation_owner", "foreign_project_key"] {
        let auth = fixture.auth(name);
        let missing = format!("{missing}/logs");
        let existing = server.send(Method::GET, &logs, auth, None, None).await;
        let missing = server.send(Method::GET, &missing, auth, None, None).await;
        existing.identical_problem(&missing);
        assert_ne!(existing.status, 200);
    }
    let page = server
        .send(
            Method::GET,
            &format!("{}/services", fixture.project_path()),
            owner,
            None,
            None,
        )
        .await
        .json();
    assert!(page["items"][0].get("replicaOutput").is_none());
    server.stop().await;
}

/// Operators read the use of machines, and those who may read the output of a
/// service read its use. Nobody learns more than from the resource itself.
#[tokio::test]
async fn metrics_keep_machines_for_operators_and_services_for_their_admins() {
    let fixture = Fixture::build().await;
    let server = fixture.serve().await;
    let get = async |path: &str, name: &str| {
        server
            .send(Method::GET, path, fixture.auth(name), None, None)
            .await
    };
    let machine = format!("/nodes/{}/metrics", fixture.node);
    let one = get(&machine, "operator").await;
    one.assert_status(200);
    let one = one.json();
    assert_eq!(one["nodeId"], json!(fixture.node));
    assert_eq!(one["state"], "none");
    assert!(one["message"].is_string() && one.get("latest").is_none());
    let all = get("/node-metrics?step=60", "operator").await.json();
    let machines = all["nodes"].as_array().unwrap();
    assert!(machines.iter().any(|node| node["nodeId"] == one["nodeId"]));
    for path in ["/node-metrics?step=7", "/node-metrics?since=1"] {
        get(path, "operator").await.code(ErrorCode::InvalidRequest);
    }
    get(&format!("/nodes/{}/metrics", id(9999)), "operator")
        .await
        .code(ErrorCode::NotFound);

    let path = format!("{}/services/{}", fixture.project_path(), id(496));
    let missing = format!("{}/services/{}/metrics", fixture.project_path(), id(495));
    let mut spec = serde_json::to_value(permanent_spec(PermanentKind::Service)).unwrap();
    spec["workload"]["config"]["replicas"] = json!(2);
    server
        .send(
            Method::PUT,
            &path,
            fixture.auth("project_admin"),
            Some(json!({"spec": spec})),
            None,
        )
        .await
        .assert_status(201);
    let path = format!("{path}/metrics");
    for name in ["project_admin", "project_key"] {
        let reply = get(&path, name).await;
        reply.assert_status(200);
        let copies = reply.json()["copies"].clone();
        assert_eq!(copies.as_array().unwrap().len(), 2, "{name}");
        assert_eq!(copies[1]["replica"], 1);
        assert_eq!(copies[1]["reason"], "not_placed");
    }
    for name in [
        "member",
        "viewer",
        "foreign_organisation_owner",
        "foreign_project_key",
    ] {
        let reply = get(&path, name).await;
        assert_ne!(reply.status, 200, "{name}");
        reply.identical_problem(&get(&missing, name).await);
    }
    server.stop().await;
}

#[tokio::test]
async fn service_command_and_arguments_are_bounded_and_merge_patched() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let path = format!("{}/services/{}", f.project_path(), id(497));
    let mut spec = serde_json::to_value(permanent_spec(PermanentKind::Service)).unwrap();
    let container = "/workload/config/containers/0";
    for (command, args) in [
        (json!(["../wget"]), json!([])),
        (json!([""]), json!([])),
        (json!([]), json!(["/bin/wget"])),
        (json!(["/bin/../wget"]), json!([])),
        (json!(["/bin/wget"]), json!(["nul\u{0}"])),
        (json!(["/bin/wget"]), json!(vec!["a"; 64])),
        (json!(["/bin/wget"]), json!(["x".repeat(4097)])),
        (json!(null), json!([])),
    ] {
        let mut refused = spec.clone();
        let target = refused.pointer_mut(container).unwrap();
        target["command"] = command;
        target["args"] = args;
        server
            .send(
                Method::PUT,
                &path,
                owner,
                Some(json!({"spec":refused})),
                None,
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }
    let target = spec.pointer_mut(container).unwrap();
    target["command"] = json!(["wget"]);
    target["args"] = json!(["-q", "-O-", "http://svc.cvl:8080/"]);
    let created = server
        .send(Method::PUT, &path, owner, Some(json!({"spec":spec})), None)
        .await;
    created.assert_status(201);
    let shown = server
        .send(Method::GET, &path, owner, None, None)
        .await
        .json();
    let shown_container = shown["spec"].pointer(container).unwrap().clone();
    assert_eq!(shown_container["command"], json!(["wget"]));
    assert_eq!(shown["generation"], 1);
    // Containers is an array, so a merge patch replaces it whole and a null
    // inside it is not a removal.
    let patch = |container| json!({"spec":{"workload":{"config":{"containers":[container]}}}});
    let mut without = shown_container;
    without["command"] = json!(null);
    without["args"] = json!([]);
    server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(patch(without.clone())),
            Some(1),
        )
        .await
        .code(ErrorCode::InvalidRequest);
    without.as_object_mut().unwrap().remove("command");
    let edited = server
        .send(Method::PATCH, &path, owner, Some(patch(without)), Some(1))
        .await;
    edited.assert_status(200);
    let current = server
        .send(Method::GET, &path, owner, None, None)
        .await
        .json();
    let current_container = current["spec"].pointer(container).unwrap();
    assert!(current_container.get("command").is_none());
    assert_eq!(current_container["args"], json!([]));
    assert_eq!(current["generation"], 2);
    server.stop().await;
}

/// Knows a few images and counts what is asked of it.
#[derive(Default)]
struct FixtureImages(std::sync::atomic::AtomicUsize);

impl canaverald::ImageRegistry for FixtureImages {
    fn inspect<'a>(
        &'a self,
        _: ProjectScope,
        image: &'a canaveral_domain::ImageName,
    ) -> canaverald::ImageInspection<'a> {
        use canaveral_container::registry::{
            ImageProblem, ImageSummary, ImageVolumes, PlatformSummary, PullError,
        };
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let platform = |architecture, problems| PlatformSummary {
            architecture,
            download_bytes: 2_048,
            entrypoint: vec!["/entrypoint".into()],
            cmd: vec!["serve".into()],
            ports: vec![8080],
            problems,
        };
        let problems = match image.repository.as_str() {
            "library/private" => return Box::pin(async { Err(PullError::Authentication) }),
            "library/missing" => return Box::pin(async { Err(PullError::NotFound) }),
            "library/windows" => return Box::pin(async { Err(PullError::Platform) }),
            "library/offline" => return Box::pin(async { Err(PullError::Transport) }),
            "library/stateful" => vec![ImageProblem::ImageVolumes(ImageVolumes::new([
                "/data".into()
            ]))],
            _ => vec![ImageProblem::RunsAsRoot],
        };
        Box::pin(async move {
            Ok(ImageSummary {
                digest: format!("sha256:{}", "a".repeat(64)),
                platforms: vec![
                    platform("x86_64", problems.clone()),
                    platform("aarch64", problems),
                ],
            })
        })
    }
}

async fn serve_with_images(
    f: &Fixture,
    images: Option<Arc<dyn canaverald::ImageRegistry>>,
) -> Server {
    let listener = BoundListener::bind(ListenConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let mut diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    diagnostics.images = images;
    Server::launch(listener, Arc::clone(&f.s), Some(diagnostics))
}

#[tokio::test]
async fn image_lookup_names_the_digest_only_to_who_may_create_a_service() {
    let f = Fixture::build().await;
    let images = Arc::new(FixtureImages::default());
    let server = serve_with_images(&f, Some(Arc::clone(&images) as _)).await;
    let path = |image: &str| format!("{}/image-lookup?image={image}", f.project_path());
    let get = async |auth: &str, image: &str| {
        server
            .send(Method::GET, &path(image), f.auth(auth), None, None)
            .await
    };
    get("viewer", "app:1").await.code(ErrorCode::Forbidden);
    for name in ["", "App", "127.0.0.1/app", "localhost/app", "app:1/../x"] {
        get("project_admin", name)
            .await
            .code(ErrorCode::ImageNameInvalid);
    }
    let asked = || images.0.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(asked(), 0, "a refused caller or name reaches no registry");
    let found = get("project_admin", "app:1").await.json();
    assert_eq!(
        found["image"],
        json!({"registry": "docker.io", "repository": "library/app", "tag": "1",
            "digest": format!("sha256:{}", "a".repeat(64))})
    );
    let platforms = found["platforms"].as_array().unwrap();
    assert_eq!(platforms.len(), 2);
    for platform in platforms {
        // This installation has no machine that takes services.
        assert_eq!(platform["available"], false);
        assert_eq!(platform["problems"][0]["code"], "runs_as_root");
        assert_eq!(platform["problems"][0]["blocking"], false);
    }
    for (image, code) in [
        ("private", ErrorCode::ImageAccessDenied),
        ("missing", ErrorCode::ImageNotFound),
        ("windows", ErrorCode::ImageUnsupported),
        ("offline", ErrorCode::ImageRegistryUnavailable),
    ] {
        get("project_admin", image).await.code(code);
    }
    // Without a registry client, as on a node that serves no workloads.
    let plain = serve_with_images(&f, None).await;
    plain
        .send(
            Method::GET,
            &path("app:1"),
            f.auth("project_admin"),
            None,
            None,
        )
        .await
        .code(ErrorCode::ImageRegistryUnavailable);
}

#[tokio::test]
async fn service_cli_creates_a_service_from_an_image_name() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let owner = f.auth("project_admin");
    let token = owner.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    private_test_file(
        &session,
        &json!({"token":token, "origin":server.base}).to_string(),
    );
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let run = async |service: Uuid, tail: &[&str]| {
        let service = service.to_string();
        let mut args = vec!["permanent", "--organisation", &org, "--project", &project];
        args.extend(["service", "create", &service]);
        args.extend_from_slice(tail);
        cli_output(&server, &session, &args).await
    };
    let created = run(
        id(6031),
        &[
            "--image",
            "app:1",
            "--arch",
            "aarch64",
            "--port",
            "8080",
            "--env",
            "GREETING=hi",
        ],
    )
    .await;
    let notes = String::from_utf8(created.stderr).unwrap();
    assert!(created.status.success(), "{notes}");
    let digest = format!("sha256:{}", "a".repeat(64));
    assert!(notes.contains(&digest) && notes.contains("root"), "{notes}");
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    let config = &created["spec"]["workload"]["config"];
    assert_eq!(config["architecture"], "aarch64");
    assert_eq!(config["containers"][0]["image"]["digest"], digest);
    assert_eq!(config["containers"][0]["environment"][0]["value"], "hi");
    for (service, image, reason) in [
        (id(6032), "app:1", "None of your machines"),
        (id(6032), "stateful", "/data"),
        (id(6032), "missing", "image_not_found"),
        (id(6032), "App", "image_name_invalid"),
    ] {
        let mut args = vec!["--image", image];
        if image != "app:1" {
            args.extend(["--arch", "aarch64"]);
        }
        let refused = run(service, &args).await;
        let reply = String::from_utf8(refused.stderr).unwrap();
        assert!(
            !refused.status.success() && reply.contains(reason),
            "{reply}"
        );
    }
    server
        .send(
            Method::GET,
            &format!("{}/services/{}", f.project_path(), id(6032)),
            owner,
            None,
            None,
        )
        .await
        .code(ErrorCode::NotFound);
}

#[tokio::test]
async fn service_image_and_environment_are_checked_shown_and_edited() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let path = format!("{}/services/{}", f.project_path(), id(496));
    let mut spec = serde_json::to_value(permanent_spec(PermanentKind::Service)).unwrap();
    let container = "/workload/config/containers/0";
    let digest = format!("sha256:{}", "a".repeat(64));
    let image = json!({
        "registry": "docker.io", "repository": "library/nginx", "digest": digest, "tag": "1.29",
    });
    let greeting = json!([{"name": "GREETING", "value": "hello"}]);
    for (image, environment) in [
        // A tag is never enough, and an address is never a registry.
        (
            json!({"registry": "docker.io", "repository": "library/nginx", "tag": "1.29"}),
            json!([]),
        ),
        (
            json!({"registry": "127.0.0.1:5000", "repository": "library/nginx", "digest": digest}),
            json!([]),
        ),
        (
            json!({"id": id(990), "registry": "docker.io", "repository": "library/nginx", "digest": digest}),
            json!([]),
        ),
        (image.clone(), json!([{"name": "1ST", "value": "x"}])),
        (
            image.clone(),
            json!([{"name": "A", "value": "1"}, {"name": "A", "value": "2"}]),
        ),
        (
            image.clone(),
            json!([{"name": "A", "value": "x".repeat(4097)}]),
        ),
        (image.clone(), json!({"GREETING": "hello"})),
    ] {
        let mut refused = spec.clone();
        let target = refused.pointer_mut(container).unwrap();
        target["image"] = image;
        target["environment"] = environment;
        server
            .send(
                Method::PUT,
                &path,
                owner,
                Some(json!({"spec":refused})),
                None,
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }
    let target = spec.pointer_mut(container).unwrap();
    target["image"] = image.clone();
    target["environment"] = greeting.clone();
    server
        .send(Method::PUT, &path, owner, Some(json!({"spec":spec})), None)
        .await
        .assert_status(201);
    // Whoever may read the service reads the values too, and members may not.
    let shown = server
        .send(Method::GET, &path, owner, None, None)
        .await
        .json();
    let shown = shown["spec"].pointer(container).unwrap().clone();
    assert_eq!(
        (&shown["image"], &shown["environment"]),
        (&image, &greeting)
    );
    server
        .send(Method::GET, &path, f.auth("viewer"), None, None)
        .await
        .code(ErrorCode::NotFound);
    let mut edited = spec.pointer(container).unwrap().clone();
    edited["image"] = json!({"id": id(990)});
    edited.as_object_mut().unwrap().remove("environment");
    server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(json!({"spec":{"workload":{"config":{"containers":[edited]}}}})),
            Some(1),
        )
        .await
        .assert_status(200);
    let current = server
        .send(Method::GET, &path, owner, None, None)
        .await
        .json();
    let shown = current["spec"].pointer(container).unwrap();
    assert_eq!(shown["image"], json!({"id": id(990)}));
    assert!(shown.get("environment").is_none());
    assert_eq!(current["generation"], 2);
    server.stop().await;
}

#[path = "http/compute_vm.rs"]
mod compute_vm_cases;
#[path = "http/reconcile.rs"]
mod reconcile_cases;
#[path = "http/reconcile_dispatch.rs"]
mod reconcile_dispatch;

#[tokio::test]
async fn a_canvas_takes_the_places_of_a_thousand_blocks_at_once() {
    let mut f = Fixture::build().await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let path = format!("{}/canvas", f.project_path());
    let place = |id: Uuid| json!({"kind": "service", "id": id, "x": -999_999, "y": -999_999});
    let mut places: Vec<_> = (1..1_000)
        .map(|number| place(id(700_000 + number)))
        .collect();
    places.push(place(id(995)));
    let put = |places: &[Value]| {
        server.send(
            Method::PUT,
            &path,
            owner,
            Some(json!({ "places": places })),
            None,
        )
    };
    put(&places).await.assert_status(204);
    let kept = server.send(Method::GET, &path, owner, None, None).await;
    assert_eq!(kept.json(), json!({"places": [place(id(995))]}));
    places.push(place(id(996)));
    put(&places).await.code(ErrorCode::InvalidRequest);
    server.stop().await;
}

#[tokio::test]
async fn database_http_replay_scope_and_binding_versions() {
    let mut f = Fixture::build().await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let base = format!("{}/databases", f.project_path());
    let path = format!("{base}/{}", id(6060));
    let create = || {
        server.send_id(
            Method::PUT,
            &path,
            owner,
            Some(json!({"name":"library","engine":"sqlite"})),
            None,
            id(6061),
        )
    };
    let result = create().await;
    result.assert_status(201);
    assert_eq!(result.bytes, create().await.bytes);
    assert_eq!(result.headers["etag"], "\"1\"");
    assert_eq!(result.json()["serviceId"], Value::Null);
    let list = server
        .send(Method::GET, &base, owner, None, None)
        .await
        .json();
    let mut read = result.json();
    read["status"] = json!({"phase":"declared"});
    assert_eq!(list["items"][0], read);
    server
        .send(Method::GET, &base, f.auth("viewer"), None, None)
        .await
        .code(ErrorCode::Forbidden);
    for candidate in [&path, &format!("{base}/{}", id(6062))] {
        server
            .send(
                Method::GET,
                candidate,
                f.auth("foreign_organisation_owner"),
                None,
                None,
            )
            .await
            .code(ErrorCode::NotFound);
    }
    let mut watch = server.watch(&watch_path("project", &f), owner).await;
    assert_eq!(frame(&mut watch).await["type"], "checkpoint");
    let bind = json!({"serviceId":id(995)});
    server
        .send(Method::PATCH, &path, owner, Some(bind.clone()), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    let patch = |body, version| server.send(Method::PATCH, &path, owner, Some(body), Some(version));
    for malformed in [json!({}), json!({"serviceId":null,"password":"invalid"})] {
        patch(malformed, 1).await.code(ErrorCode::InvalidRequest);
    }
    let updated = patch(bind, 1).await;
    updated.assert_status(200);
    assert_eq!(updated.headers["etag"], "\"2\"");
    assert_eq!(updated.json()["serviceId"], json!(id(995)));
    let event = frame(&mut watch).await;
    assert_eq!(event["subject"]["kind"], "database");
    assert_eq!(event["resource"], updated.json());
    let disconnect = json!({"serviceId":null});
    patch(disconnect.clone(), 1)
        .await
        .code(ErrorCode::VersionConflict);
    let changed = patch(disconnect, 2).await;
    changed.assert_status(200);
    assert_eq!(changed.json()["serviceId"], Value::Null);
    assert_eq!(changed.json()["version"], 3);
    drop(watch);
    server.stop().await;
}

const MODEL_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn model_actor_id(actor: &str) -> Uuid {
    id(if actor == "operator_member" { 941 } else { 940 })
}

fn model_spec() -> ModelSpec {
    ModelSpec {
        repository: "example/tiny".into(),
        revision: MODEL_COMMIT.into(),
        license: Some("apache-2.0".into()),
        files: vec![ModelFile {
            path: "tiny-q4.gguf".into(),
            size_bytes: 4096,
            sha256: "ab".repeat(32),
        }],
    }
}

fn model_body(node: Uuid) -> Value {
    let mut body = json!(model_spec());
    body["nodes"] = json!([node]);
    body
}

/// The whole life of a model as an operator sees it, with the node's reports
/// in between.
#[tokio::test]
async fn model_cli_adds_follows_and_removes_a_model() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f.auth("operator").0.as_deref().unwrap();
    private_test_file(
        &session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": server.base})
            .to_string(),
    );
    let model = id(940).to_string();
    let node = f.node.to_string();
    let added = cli(
        &server,
        &session,
        &[
            "model",
            "add",
            &model,
            "example/tiny",
            "--revision",
            MODEL_COMMIT,
            "--license",
            "apache-2.0",
            "--file",
            "tiny-q4.gguf",
            "--node",
            &node,
        ],
    )
    .await;
    assert_eq!(added["spec"], json!(model_spec()));
    assert_eq!(
        added["copies"],
        json!([{
            "nodeId": f.node, "progress": {"status": "waiting"}, "inUse": false, "removing": false,
        }])
    );
    assert_eq!(
        cli(&server, &session, &["model", "show", &model]).await,
        added
    );

    let report = async |report| {
        let node = NodeActor {
            node_id: f.node,
            incarnation: 1,
        };
        let command = Command::V2(CommandV2 {
            actor: Actor::Node(node),
            at: time(),
            operation: None,
            if_match: None,
            mutation: Mutation::ReportModel {
                node,
                id: id(940),
                report,
            },
        });
        assert_eq!(f.s.propose(command).await.unwrap(), Applied::Empty.into());
    };
    report(ModelReport::Held {
        progress: ModelProgress::Ready,
        in_use: true,
    })
    .await;
    let listed = cli(&server, &session, &["model", "list"]).await;
    assert_eq!(
        listed["items"][0]["copies"][0]["progress"]["status"],
        "ready"
    );
    let path = format!("/models/{model}");
    server
        .send(Method::DELETE, &path, f.auth("operator"), None, Some(2))
        .await
        .code(ErrorCode::ModelInUse);

    report(ModelReport::Held {
        progress: ModelProgress::Ready,
        in_use: false,
    })
    .await;
    let kept = cli(
        &server,
        &session,
        &[
            "model",
            "set-nodes",
            &model,
            "--version",
            "3",
            "--node",
            &node,
        ],
    )
    .await;
    assert_eq!(kept["version"], 4);
    cli(
        &server,
        &session,
        &["model", "remove", &model, "--version", "4"],
    )
    .await;
    let removing = cli(&server, &session, &["model", "show", &model]).await;
    assert_eq!(removing["removing"], true);
    report(ModelReport::Gone).await;
    server
        .send(Method::GET, &path, f.auth("operator"), None, None)
        .await
        .code(ErrorCode::NotFound);

    let mut unstated = model_body(f.node);
    unstated.as_object_mut().unwrap().remove("license");
    let mut runs_code = model_body(f.node);
    runs_code["files"][0]["path"] = json!("tiny.gguf.bin");
    for body in [unstated, runs_code] {
        server
            .send(
                Method::PUT,
                &format!("/models/{}", id(942)),
                f.auth("operator"),
                Some(body),
                None,
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }
    server.stop().await;
}

/// An operator gives one project a model with `model serve`. The API accepts
/// the service that the client writes.
#[tokio::test]
async fn model_cli_serves_a_model_to_a_project() {
    let f = Fixture::build().await;
    secret_cases::register_key(&f).await;
    // The operator is a member of this organisation.
    let project = ProjectScope {
        organisation_id: f.foreign_org,
        project_id: id(30),
    };
    let owner = session_actor(f.auth("foreign_organisation_owner"));
    project_member(&f.s, owner, project, 23, ProjectRole::Admin).await;
    let server = f.serve().await;
    let model = id(940).to_string();
    server
        .send(
            Method::PUT,
            &format!("/models/{model}"),
            f.auth("operator"),
            Some(model_body(f.node)),
            None,
        )
        .await
        .assert_status(201);

    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f.auth("operator").0.as_deref().unwrap();
    private_test_file(
        &session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": server.base})
            .to_string(),
    );
    let value = directory.path().join("value");
    private_test_file(&value, "synthetic-value");
    let (organisation, scope) = (
        project.organisation_id.to_string(),
        project.project_id.to_string(),
    );
    let of_project = ["--organisation", &organisation, "--project", &scope];
    let (key, service) = (id(941).to_string(), id(942).to_string());
    let create = ["create", "chat-key", "--id", &key, "--file"];
    let secret = [
        &["secret"],
        &of_project[..],
        &create,
        &[value.to_str().unwrap()],
    ]
    .concat();
    cli(&server, &session, &secret).await;

    let serve = |model: &str, key: &str| {
        let words = ["model", "serve", model, "--name", "chat", "--key", key];
        [&words[..], &of_project, &["--id", &service]]
            .concat()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let missing = id(999).to_string();
    for (model, key) in [(&model, &missing), (&missing, &key)] {
        let words = serve(model, key);
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        let refused = cli_output(&server, &session, &words).await;
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("not_found"));
    }
    let words = serve(&model, &key);
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let served = cli(&server, &session, &words).await;
    assert_eq!(served["id"], service);
    let config = &served["spec"]["workload"]["config"];
    // As the machine that keeps the model reported it.
    assert_eq!(config["architecture"], std::env::consts::ARCH);
    let engine = &config["containers"][0];
    assert_eq!(engine["model"], json!({"id": model}));
    assert_eq!(engine["secrets"], json!([{"id": key}]));
    assert_eq!(engine["healthCheck"]["path"], "/health");

    let path = format!("/organisations/{organisation}/projects/{scope}/secrets/{key}");
    server
        .send(Method::DELETE, &path, f.auth("operator"), None, Some(1))
        .await
        .code(ErrorCode::SecretInUse);
    server.stop().await;
}

/// A publisher on this machine that offers one model without any file bytes.
async fn model_publisher() -> canaveral_image_cache::models::hub::Hub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
        let models = "/api/models/example";
        if uri.path() == format!("{models}/tiny/revision/{MODEL_COMMIT}") {
            Ok(axum::Json(json!({
                "sha": MODEL_COMMIT,
                "gated": "auto",
                "cardData": {"license": "apache-2.0"},
                "siblings": [
                    {"rfilename": "README.md", "size": 10},
                    {"rfilename": "tiny-q4.gguf", "size": 4096,
                     "lfs": {"sha256": "ab".repeat(32), "size": 4096}},
                ],
            })))
        } else if uri.path().starts_with(&format!("{models}/busy/")) {
            Err(axum::http::StatusCode::TOO_MANY_REQUESTS)
        } else {
            Err(axum::http::StatusCode::UNAUTHORIZED)
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    canaveral_image_cache::models::hub::Hub::loopback(address)
}

#[tokio::test]
async fn system_images_show_which_vms_of_the_project_use_them() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f.auth("project_admin").0.as_deref().unwrap();
    private_test_file(
        &session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": server.base})
            .to_string(),
    );
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let list = [
        "image",
        "--organisation",
        &org,
        "--project",
        &project,
        "list",
    ];
    let before = cli(&server, &session, &list).await;
    let images = before["images"].as_array().unwrap();
    for system in ["ubuntu", "debian", "fedora"] {
        for architecture in ["aarch64", "x86_64"] {
            assert!(images.iter().any(|image| {
                image["system"] == system
                    && image["architecture"] == architecture
                    && image["superseded"] == false
            }));
        }
    }
    assert!(images.iter().all(|image| image["usedBy"] == json!([])));

    // More Linux machines than one page of the store, then the other platforms.
    let image = |index: usize| ImageRef {
        id: images[index]["id"].as_str().unwrap().parse().unwrap(),
    };
    let linux = 0..u128::from(canaveral_domain::MAX_PAGE_SIZE) + 1;
    let mut machines: Vec<_> = linux
        .map(|index| (10_000 + index, VmBoot::Linux { image: image(0) }))
        .collect();
    machines.push((20_001, VmBoot::Macos { image: image(1) }));
    machines.push((
        20_002,
        VmBoot::Windows {
            install_media: image(2),
            uefi: true,
            vtpm: true,
        },
    ));
    let unlisted = ImageRef { id: id(990) };
    machines.push((20_003, VmBoot::Linux { image: unlisted }));
    let mut expected = vec![BTreeSet::new(); images.len()];
    for (index, boot) in machines {
        let used = match &boot {
            VmBoot::Linux { image } if *image == unlisted => None,
            VmBoot::Linux { .. } => Some(0),
            VmBoot::Macos { .. } => Some(1),
            VmBoot::Windows { .. } => Some(2),
        };
        if let Some(used) = used {
            expected[used].insert(id(index));
        }
        let mut spec = permanent_spec(PermanentKind::Vm);
        let PermanentConfig::Vm(vm) = &mut spec.workload else {
            unreachable!()
        };
        if matches!(boot, VmBoot::Windows { .. }) {
            vm.architecture = "x86_64".into();
        }
        vm.boot = boot;
        proposal(
            &f.s,
            session_actor(f.auth("project_admin")),
            Mutation::CreatePermanent {
                object: Object {
                    collection: Collection::Permanent {
                        project: f.project,
                        resource_kind: PermanentKind::Vm,
                    },
                    id: id(index),
                },
                spec: Box::new(spec),
                manager: PermanentManager::Direct,
            },
            None,
            time(),
        )
        .await;
    }
    let after = cli(&server, &session, &list).await;
    // The answer is also what the contract's own types accept.
    let typed: canaveral_api::SystemImageList = serde_json::from_value(after.clone()).unwrap();
    canaveral_api::Validate::validate(&typed).unwrap();
    let used: Vec<BTreeSet<Uuid>> = after["images"]
        .as_array()
        .unwrap()
        .iter()
        .map(|image| serde_json::from_value(image["usedBy"].clone()).unwrap())
        .collect();
    assert_eq!(used, expected);
    server.stop().await;
}

#[tokio::test]
async fn a_project_adds_its_own_image_by_address_and_removes_it() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f.auth("project_admin").0.as_deref().unwrap();
    private_test_file(
        &session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": server.base})
            .to_string(),
    );
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let image = |rest: &[&str]| -> Vec<String> {
        ["image", "--organisation", &org, "--project", &project]
            .iter()
            .chain(rest)
            .map(|word| (*word).to_owned())
            .collect()
    };
    let run = async |rest: &[&str]| {
        let words = image(rest);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        cli(&server, &session, &words).await
    };
    let checksum = format!("sha512:{}", "cd".repeat(64));
    let own = id(800).to_string();
    let address = "https://images.example.com/base.raw";
    let added = run(&[
        "add",
        "Our base",
        "--from",
        address,
        "--checksum",
        &checksum,
        "--architecture",
        "amd64",
        "--format",
        "raw",
        "--id",
        &own,
    ])
    .await;
    assert_eq!(added["version"], 1);
    assert_eq!(added["spec"]["format"], "raw");

    let list = run(&["list"]).await;
    let typed: canaveral_api::SystemImageList = serde_json::from_value(list.clone()).unwrap();
    canaveral_api::Validate::validate(&typed).unwrap();
    assert_eq!(
        list["images"][0],
        json!({
            "id": own, "own": true, "system": "other", "version": null,
            "name": "Our base", "build": null, "architecture": "x86_64",
            "downloadBytes": null, "source": address, "checksum": checksum,
            "superseded": false, "usedBy": [],
        })
    );
    assert_eq!(list["images"][1]["own"], false);

    // An address without a checksum, and the ID of a listed image.
    let admin = || f.auth("project_admin");
    let base = format!("/organisations/{org}/projects/{project}/system-images");
    let spec = serde_json::to_value(own_image_spec()).unwrap();
    let mut moving = spec.clone();
    moving.as_object_mut().unwrap().remove("checksum");
    let listed = list["images"][1]["id"].as_str().unwrap().to_owned();
    for (target, body, code) in [
        (id(801).to_string(), moving, ErrorCode::InvalidRequest),
        (listed, spec, ErrorCode::AlreadyExists),
    ] {
        server
            .send(
                Method::PUT,
                &format!("{base}/{target}"),
                admin(),
                Some(body),
                None,
            )
            .await
            .code(code);
    }

    let mut vm = permanent_spec(PermanentKind::Vm);
    let PermanentConfig::Vm(config) = &mut vm.workload else {
        unreachable!()
    };
    config.boot = VmBoot::Linux {
        image: ImageRef { id: id(800) },
    };
    let create = Mutation::CreatePermanent {
        object: Object {
            collection: Collection::Permanent {
                project: f.project,
                resource_kind: PermanentKind::Vm,
            },
            id: id(10_000),
        },
        spec: Box::new(vm),
        manager: PermanentManager::Direct,
    };
    proposal(&f.s, session_actor(admin()), create, None, time()).await;
    let list = run(&["list"]).await;
    assert_eq!(list["images"][0]["usedBy"], json!([id(10_000)]));
    server
        .send(
            Method::DELETE,
            &format!("{base}/{own}"),
            admin(),
            None,
            Some(1),
        )
        .await
        .code(ErrorCode::SystemImageInUse);

    let unused = Mutation::AddOwnImage {
        object: own_image_object(f.project, id(801)),
        spec: Box::new(own_image_spec()),
    };
    proposal(&f.s, session_actor(admin()), unused, None, time()).await;
    let own_images = async || {
        let list = run(&["list"]).await;
        let images = list["images"].as_array().unwrap().clone();
        let own = images.into_iter().filter(|image| image["own"] == true);
        own.map(|image| image["id"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(own_images().await, [json!(id(800)), json!(id(801))]);
    run(&["remove", &id(801).to_string()]).await;
    assert_eq!(own_images().await, [json!(id(800))]);
    server.stop().await;
}

#[tokio::test]
async fn a_model_is_looked_up_before_anything_is_downloaded() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f.auth("operator").0.as_deref().unwrap();
    private_test_file(
        &session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": server.base})
            .to_string(),
    );
    let shown = cli(
        &server,
        &session,
        &[
            "model",
            "look-up",
            "example/tiny",
            "--revision",
            MODEL_COMMIT,
        ],
    )
    .await;
    assert_eq!(
        shown,
        json!({
            "repository": "example/tiny",
            "revision": MODEL_COMMIT,
            "license": "apache-2.0",
            "needsAccount": true,
            "files": [
                {"path": "tiny-q4.gguf", "sizeBytes": 4096, "sha256": "ab".repeat(32)},
            ],
            "omittedFiles": 0,
        })
    );
    for (query, code) in [
        (
            format!("repository=example/other&revision={MODEL_COMMIT}"),
            ErrorCode::ModelNotFound,
        ),
        (
            format!("repository=example/busy&revision={MODEL_COMMIT}"),
            ErrorCode::ModelPublisherUnavailable,
        ),
        (
            "repository=example/tiny&revision=main".into(),
            ErrorCode::InvalidRequest,
        ),
        (
            format!("repository=../tiny&revision={MODEL_COMMIT}"),
            ErrorCode::InvalidRequest,
        ),
        ("repository=example/tiny".into(), ErrorCode::InvalidRequest),
    ] {
        server
            .send(
                Method::GET,
                &format!("/model-lookup?{query}"),
                f.auth("operator"),
                None,
                None,
            )
            .await
            .code(code);
    }
    // Someone else learns nothing, not even that the question was malformed.
    server
        .send(
            Method::GET,
            "/model-lookup?revision=main",
            f.auth("organisation_owner"),
            None,
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

#[tokio::test]
async fn database_cli_connects_and_disconnects_the_project_service() {
    let mut f = Fixture::build().await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f
        .auth("project_admin")
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    private_test_file(
        &session,
        &json!({"token":token, "origin":server.base}).to_string(),
    );
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    let object = id(6020).to_string();
    let base = ["database", "--organisation", &org, "--project", &project];
    let call = |tail: &[&str]| {
        base.iter()
            .copied()
            .chain(tail.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let invoke = |args: Vec<String>| {
        let session = &session;
        let server = &server;
        async move {
            cli(
                server,
                session,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await
        }
    };
    let created = invoke(call(&[
        "create", &object, "--name", "queue", "--engine", "sqlite",
    ]))
    .await;
    assert_eq!(created["spec"]["engine"], "sqlite");
    let mut read = created.clone();
    read["status"] = json!({"phase":"declared"});
    assert_eq!(invoke(call(&["show", &object])).await, read);
    assert_eq!(invoke(call(&["list"])).await["items"][0], read);
    let service = id(995).to_string();
    let connected = invoke(call(&[
        "connect",
        &object,
        "--version",
        "1",
        "--service",
        &service,
    ]))
    .await;
    assert_eq!(connected["serviceId"], service);
    let disconnected = invoke(call(&["disconnect", &object, "--version", "2"])).await;
    assert_eq!(disconnected["version"], 3);
    assert_eq!(disconnected["serviceId"], Value::Null);
    let plugins = invoke(vec!["plugins".into()]).await;
    assert_eq!(plugins["items"][0]["group"], "database");

    // A PostgreSQL database gets a server on a node that can hold it.
    let host = seed_database_host(&f).await.node_id.to_string();
    let object = id(6021).to_string();
    let created = invoke(call(&[
        "create",
        &object,
        "--name",
        "orders",
        "--engine",
        "postgresql",
        "--disk-mib",
        "1024",
        "--memory-mib",
        "256",
        "--node",
        &host,
    ]))
    .await;
    assert_eq!(
        created["spec"]["server"],
        json!({"sizeBytes":1_073_741_824_u64,"memoryBytes":268_435_456,"cpuMillicores":500,"nodeId":host})
    );
    assert_eq!(created["runtime"]["nodeId"], json!(host));
    let stopped = invoke(call(&["stop", &object, "--version", "1"])).await;
    assert_eq!(stopped["runtime"]["state"], "stopped");
    let deleting = invoke(call(&["delete", &object, "--version", "2"])).await;
    assert_eq!(deleting["runtime"]["state"], "deleting");
    server.stop().await;
}

/// A host whose offered memory and disk hold a small database.
async fn seed_database_host(f: &Fixture) -> NodeActor {
    let local = volume_matrix_node(f, f.node).await;
    let control = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    let ca = local.cluster.control_ca.expect("fixture control CA");
    let token = verifier(CredentialKind::Join, &credential(CredentialKind::Join));
    proposal(
        &f.s,
        f.operator,
        Mutation::CreateJoinToken {
            id: id(9050),
            verifier: token,
            ttl_seconds: None,
            name: None,
            roles: Some(NodeRoles {
                control: false,
                host: [HostRole::Container, HostRole::Volume]
                    .into_iter()
                    .collect(),
            }),
        },
        None,
        time(),
    )
    .await;
    let host = NodeActor {
        node_id: id(9051),
        incarnation: 1,
    };
    proposal(
        &f.s,
        Actor::Join(token),
        Mutation::EnrolNode {
            node_id: host.node_id,
            previous_incarnation: None,
            name: "Fixture database host".into(),
            inventory: NodeInventory {
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 8,
                memory_bytes: 8 << 30,
                disk: Some(DiskInventory {
                    total_bytes: 64 << 30,
                    available_bytes: 64 << 30,
                }),
                features: SERVICE_FEATURES
                    .into_iter()
                    .chain(["postgresql"])
                    .map(String::from)
                    .collect(),
                ..local.inventory
            },
            mesh_public_key: "database-fixture-key".into(),
            enrolment_public_key: Some("database-fixture-host".into()),
            endpoints: vec![],
        },
        None,
        time(),
    )
    .await;
    let Applied::Resource(Resource::Node(active)) = proposal(
        &f.s,
        Actor::Node(control),
        Mutation::ActivateNode {
            node: host,
            certificate_fingerprint: "database-fixture-cert".into(),
            certificate_issuer: ControlCaIssuer {
                node_id: f.node,
                ca_fingerprint: ca.fingerprint().to_owned(),
            },
            control_ca: None,
        },
        None,
        time(),
    )
    .await
    else {
        panic!("host did not activate")
    };
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node: host,
            name: None,
            roles: None,
            budgets: Some(NodeBudgets {
                permanent: Resources {
                    cpu_millicores: 4_000,
                    memory_bytes: 4 << 30,
                    ..Resources::default()
                },
                volume_bytes: 32 << 30,
                ..NodeBudgets::default()
            }),
            tenancy: Some(NodeTenancy::Dedicated {
                organisation_id: f.org,
            }),
        },
        Some(active.version),
        time(),
    )
    .await;
    host
}

#[tokio::test]
async fn plugins_are_listed_and_only_a_listed_engine_makes_a_database() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let reply = server
        .send(Method::GET, "/plugins", owner, None, None)
        .await;
    reply.assert_status(200);
    let list = reply.json();
    let listed: Vec<_> = list["items"].as_array().unwrap().iter().collect();
    let built: Vec<_> = canaveral_plugins::registry().iter().collect();
    assert_eq!(listed.len(), built.len());
    for (index, (item, plugin)) in listed.iter().zip(built).enumerate() {
        assert_eq!(item["name"], plugin.name);
        assert_eq!(item["title"], plugin.title);
        let served = item["capacity"].is_object();
        assert_eq!(served, plugin.server.is_some());
        // Without a machine, only one that needs a server is refused.
        let path = format!(
            "{}/databases/{}",
            f.project_path(),
            id(6090 + index as u128)
        );
        let body = json!({"name": format!("db-{index}"), "engine": plugin.name});
        let made = server
            .send(Method::PUT, &path, owner, Some(body), None)
            .await;
        if served {
            made.code(ErrorCode::NoEligibleNode);
        } else {
            made.assert_status(201);
        }
    }
    let path = format!("{}/databases/{}", f.project_path(), id(6099));
    let unknown = json!({"name": "other", "engine": "not_plugged_in"});
    server
        .send(Method::PUT, &path, owner, Some(unknown), None)
        .await
        .code(ErrorCode::InvalidRequest);
    server.stop().await;
}

#[tokio::test]
async fn database_http_creates_starts_stops_and_deletes_a_server() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let path = format!("{}/databases/{}", f.project_path(), id(6070));
    let running = format!("{path}/running");
    let create = json!({"name":"orders","engine":"postgresql"});
    let put = |body: &Value| server.send(Method::PUT, &path, owner, Some(body.clone()), None);
    put(&create).await.code(ErrorCode::NoEligibleNode);
    server
        .send(Method::GET, &path, owner, None, None)
        .await
        .code(ErrorCode::NotFound);

    let host = seed_database_host(&f).await;
    for server in [
        json!({"sizeBytes":4096,"cpuMillicores":500,"memoryBytes":536_870_912}),
        json!({"sizeBytes":1_073_741_824,"cpuMillicores":500,"memoryBytes":4096}),
        json!({"sizeBytes":1_073_741_824}),
    ] {
        let mut bad = create.clone();
        bad["server"] = server;
        put(&bad).await.code(ErrorCode::InvalidRequest);
    }
    let mut sqlite = create.clone();
    sqlite["engine"] = json!("sqlite");
    sqlite["server"] =
        json!({"sizeBytes":1_073_741_824,"cpuMillicores":500,"memoryBytes":536_870_912});
    put(&sqlite).await.code(ErrorCode::InvalidRequest);

    // Absent settings become the ordinary size, and the reply shows them.
    let created = put(&create).await;
    created.assert_status(201);
    let created = created.json();
    assert_eq!(
        created["spec"]["server"],
        json!({"sizeBytes":10_737_418_240_u64,"cpuMillicores":500,"memoryBytes":536_870_912})
    );
    assert_eq!(created["runtime"]["nodeId"], json!(host.node_id));
    let read = || async {
        let reply = server.send(Method::GET, &path, owner, None, None).await;
        reply.assert_status(200);
        reply.json()
    };
    let now = read().await;
    assert_eq!(now["status"]["phase"], "starting");
    assert_eq!(now["status"]["address"], "orders-db.cvl");
    let service = |database: &Value| {
        let id = database["runtime"]["serviceId"].as_str().unwrap();
        format!("{}/services/{id}", f.project_path())
    };
    let shown = server
        .send(Method::GET, &service(&created), owner, None, None)
        .await;
    let config = &shown.json()["spec"]["workload"]["config"];
    assert_eq!(config["engine"], "postgresql");
    server
        .send(Method::DELETE, &service(&created), owner, None, Some(1))
        .await
        .code(ErrorCode::PermanentManagementConflict);

    let set = |on: bool, version| {
        let body = json!({"running": on});
        server.send(Method::PUT, &running, owner, Some(body), version)
    };
    set(false, None).await.code(ErrorCode::PreconditionRequired);
    set(false, Some(9)).await.code(ErrorCode::VersionConflict);
    let stopped = set(false, Some(1)).await;
    stopped.assert_status(200);
    assert_eq!(stopped.json()["runtime"]["state"], "stopped");
    assert_eq!(read().await["status"]["phase"], "stopping");
    let start = || {
        let body = json!({"running": true});
        server.send_id(Method::PUT, &running, owner, Some(body), Some(2), id(6071))
    };
    let started = start().await;
    started.assert_status(200);
    let started = started.json();
    assert_eq!(started["runtime"], created["runtime"]);
    let deleting = server
        .send(Method::DELETE, &path, owner, None, Some(3))
        .await;
    deleting.assert_status(200);
    assert_eq!(deleting.json()["runtime"]["state"], "deleting");
    assert_eq!(read().await["status"]["phase"], "deleting");
    // The same start again is a receipt, whatever became of the database.
    let again = start().await;
    again.assert_status(200);
    assert_eq!(again.json(), started);
    server.stop().await;
}

/// An operator changes the levels, a project owner chooses among them, and
/// the queue shows what each choice did.
#[tokio::test]
async fn priority_levels_are_set_and_followed_over_http() {
    let mut f = Fixture::build().await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    // No room for environments, so what is asked for keeps waiting.
    seed_ephemeral_matrix(&f, "submitEphemeral").await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = |actor: &str| {
        let path = directory.path().join(actor);
        let token = f.auth(actor).0.as_deref().unwrap();
        let token = token.strip_prefix("Bearer ").unwrap();
        private_test_file(
            &path,
            &json!({"token": token, "origin": server.base}).to_string(),
        );
        path
    };
    let (owner, operator) = (session("project_admin"), session("operator"));
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let app = id(995).to_string();
    let scope = ["--organisation", &org, "--project", &project];

    let mut levels = cli(&server, &operator, &["priority", "show"]).await;
    let names = |levels: &Value| -> Vec<String> {
        let levels = levels["levels"].as_array().unwrap().iter();
        levels
            .map(|level| level["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&levels), ["Critical", "High", "Normal", "Low"]);
    assert_eq!(levels["version"], 1);
    levels.as_object_mut().unwrap().remove("version");
    levels["levels"][3]["name"] = json!("Leftovers");
    let file = directory.path().join("levels.json");
    std::fs::write(&file, levels.to_string()).unwrap();
    let file = file.to_str().unwrap();
    let update = [
        "priority",
        "update",
        "--version",
        "1",
        "--levels-file",
        file,
    ];
    assert_eq!(cli(&server, &operator, &update).await["version"], 2);
    let stale = server
        .send(
            Method::PUT,
            "/priority-levels",
            f.auth("operator"),
            Some(levels),
            Some(1),
        )
        .await;
    stale.code(ErrorCode::VersionConflict);

    let choose = |level: &'static str| {
        let mut args = vec!["priority", "set"];
        args.extend(scope);
        args.extend(["--app", &app, "--level", level]);
        args
    };
    cli(&server, &owner, &choose("leftovers")).await;
    let mut shown = vec!["priority", "project"];
    shown.extend(scope);
    let shown = cli(&server, &owner, &shown).await;
    assert_eq!(
        shown["work"],
        json!([{"kind": "app", "id": app, "level": 4}])
    );
    check_schema(
        "getProjectPriority/200".to_owned(),
        &contract()["components"]["schemas"]["ProjectPriority"],
        &shown,
    );
    let work = format!("{}/priority/work", f.project_path());
    let put = |body: Value| {
        let (server, work, auth) = (&server, &work, f.auth("project_admin"));
        async move { server.send(Method::PUT, work, auth, Some(body), None).await }
    };
    put(json!({"kind": "app", "id": app, "level": 1}))
        .await
        .code(ErrorCode::PriorityLevelNotAllowed);
    // Leaving the level out is not the same as choosing the default.
    put(json!({"kind": "app", "id": app}))
        .await
        .assert_status(400);

    let mut maximum = vec!["priority", "maximum"];
    maximum.extend(scope);
    maximum.extend(["--level", "critical"]);
    cli(&server, &operator, &maximum).await;
    put(json!({"kind": "app", "id": app, "level": 1}))
        .await
        .assert_status(204);

    // A request may name a level or an earlier number, not both.
    let ask = |number: u128, level: Value| {
        let mut body = json!(ephemeral_spec());
        let fields = body.as_object_mut().unwrap();
        fields.remove("queueDeadline");
        fields.remove("priority");
        fields.extend(level.as_object().unwrap().clone());
        let path = format!("{}/ephemeral-requests/{}", f.project_path(), id(number));
        let (server, auth) = (&server, f.auth("project_admin"));
        async move {
            server
                .send(Method::PUT, &path, auth, Some(body), None)
                .await
        }
    };
    for refused in [
        json!({"level": 2, "priority": 6}),
        json!({"level": 0}),
        json!({"level": 99}),
    ] {
        ask(7_100, refused).await.assert_status(400);
    }
    for (number, level) in [
        (7_101, json!({"priority": 0})),
        (7_102, json!({})),
        (7_103, json!({"level": 2})),
    ] {
        ask(number, level).await.assert_status(201);
    }
    let queue = server
        .send(
            Method::GET,
            &format!("{}/work-queue", f.project_path()),
            f.auth("project_admin"),
            None,
            None,
        )
        .await;
    queue.assert_status(200);
    let queue = queue.json();
    check_schema(
        "getProjectWorkQueue/200".to_owned(),
        &contract()["components"]["schemas"]["WorkQueue"],
        &queue,
    );
    let waiting = |kind: &str| -> Vec<(Value, Value)> {
        let waiting = queue["waiting"].as_array().unwrap().iter();
        waiting
            .map(|item| &item["work"])
            .filter(|work| work["kind"] == kind)
            .map(|work| (work["id"].clone(), work["level"]["name"].clone()))
            .collect()
    };
    assert_eq!(waiting("app"), [(json!(app), json!("Critical"))]);
    assert_eq!(
        waiting("sandbox"),
        [
            (json!(id(7_103)), json!("High")),
            (json!(id(7_102)), json!("Normal")),
            (json!(id(7_101)), json!("Leftovers")),
        ]
    );
    server.stop().await;
}

#[tokio::test]
async fn environment_cli_requests_reads_and_bounds_environments() {
    let f = Fixture::build().await;
    seed_ephemeral_matrix(&f, "renewEphemeral").await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = |actor: &str| {
        let path = directory.path().join(actor);
        let token = f.auth(actor).0.as_deref().unwrap();
        let token = token.strip_prefix("Bearer ").unwrap();
        private_test_file(
            &path,
            &json!({"token": token, "origin": server.base}).to_string(),
        );
        path
    };
    let owner = session("project_admin");
    let org_owner = session("organisation_owner");
    let operator = session("operator");
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    let file = |name: &str, value: Value| {
        let path = directory.path().join(name);
        std::fs::write(&path, value.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let mut submit = json!(ephemeral_spec());
    submit.as_object_mut().unwrap().remove("queueDeadline");
    submit["queueTtlSeconds"] = json!(1800);
    let spec = file("request.json", submit);
    let request = id(6100).to_string();
    let env = |tail: &[&str]| {
        let mut args = vec!["environment", "--organisation", &org, "--project", &project];
        args.extend_from_slice(tail);
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let run = |session: &std::path::Path, args: Vec<String>| {
        let session = session.to_owned();
        let server = &server;
        async move {
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            cli(server, &session, &args).await
        }
    };
    let words = |args: &[&str]| args.iter().copied().map(str::to_owned).collect::<Vec<_>>();

    let submitted = run(&owner, env(&["request", &request, "--spec", &spec])).await;
    assert_eq!(submitted["id"], request);
    let generation = submitted["generation"].as_u64().unwrap().to_string();
    assert_eq!(run(&owner, env(&["show", &request])).await["id"], request);
    let listed = run(&owner, env(&["list"])).await;
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == request)
    );
    assert!(run(&owner, env(&["explain", &request])).await.is_object());
    assert!(run(&operator, words(&["queue"])).await["waiting"].is_u64());
    let mut own = words(&["work", "--organisation", &org, "--project", &project]);
    let work = run(&owner, own.clone()).await;
    assert_eq!(work["waiting"][0]["work"]["id"], request);
    assert_eq!(work["waiting"][0]["position"], 1);
    assert_eq!(work["waiting"][0]["reason"], "turn");
    let everything = run(&operator, words(&["work"])).await;
    assert_eq!(everything["waiting"].as_array().unwrap().len(), 1);
    assert_eq!(everything["waiting"][0]["work"].get("id"), None);
    let cancelled = run(
        &owner,
        env(&["cancel", &request, "--generation", &generation]),
    )
    .await;
    assert_eq!(cancelled["id"], request);
    assert_ne!(cancelled["state"], submitted["state"]);
    let leased = ephemeral_request_id("project_admin").to_string();
    let first = ephemeral_generation("project_admin").to_string();
    let renewed = run(
        &owner,
        env(&[
            "renew",
            &leased,
            "--generation",
            &first,
            "--ttl-seconds",
            "4000",
        ]),
    )
    .await;
    assert_eq!(renewed["id"], leased);
    let generation = renewed["generation"].as_u64().unwrap().to_string();
    let released = run(
        &owner,
        env(&["release", &leased, "--generation", &generation]),
    )
    .await;
    assert_ne!(released["state"], renewed["state"]);

    let impact = |value: &Value| {
        assert!(value["waitingOverLimit"].is_u64(), "{value}");
    };
    // A distinct lifetime per scope proves that each command reads and
    // writes its own scope.
    let policy = |name: &str, lifetime: u64| {
        let mut value = json!(EphemeralPolicy::default());
        value["maxLifetimeSeconds"] = json!(lifetime);
        file(name, value)
    };
    let lifetime = |value: Value| value["maxLifetimeSeconds"].as_u64().unwrap();
    let ceiling = policy("ceiling.json", 80_000);
    let org_policy = policy("org-policy.json", 70_000);
    let project_policy = policy("project-policy.json", 60_000);
    let set_ceiling = words(&["org", "set-ceiling", &org, "--spec", &ceiling]);
    impact(&run(&operator, set_ceiling).await);
    let read = run(&operator, words(&["org", "ceiling", &org])).await;
    assert_eq!(lifetime(read), 80_000);
    let set_policy = words(&["org", "set-policy", &org, "--spec", &org_policy]);
    impact(&run(&org_owner, set_policy).await);
    let read = run(&org_owner, words(&["org", "policy", &org])).await;
    assert_eq!(lifetime(read), 70_000);
    impact(&run(&owner, env(&["set-policy", "--spec", &project_policy])).await);
    assert_eq!(lifetime(run(&owner, env(&["policy"])).await), 60_000);

    // Specs that do not fit the contract and a missing project are refused
    // before anything is sent. Nothing listens on the API given here, so a
    // command that sent its request would fail with another exit code.
    let offline_session = directory.path().join("offline");
    let token = f.auth("project_admin").0.as_deref().unwrap();
    private_test_file(
        &offline_session,
        &json!({"token": token.strip_prefix("Bearer ").unwrap(), "origin": "http://127.0.0.1:9"})
            .to_string(),
    );
    let offline = |session: &std::path::Path, args: &[String]| {
        std::process::Command::new(common::client_binary())
            .args(["--output", "json", "--api", "http://127.0.0.1:9"])
            .arg("--session-file")
            .arg(session)
            .args(args)
            .output()
            .unwrap()
            .status
            .code()
    };
    let refused = |session: &std::path::Path, args: Vec<String>| {
        assert_eq!(offline(session, &args), Some(2), "{args:?}");
    };
    // A project is named with its organisation, never alone.
    own.truncate(3);
    refused(&offline_session, own);
    // A valid spec does reach the transport and fails there.
    let sent = offline(
        &offline_session,
        &env(&["request", &id(6102).to_string(), "--spec", &spec]),
    );
    assert_ne!(sent, Some(2));
    let with_unknown_field = |name: &str, mut value: Value| {
        value["unknownField"] = json!(true);
        file(name, value)
    };
    let policy_spec = with_unknown_field("unknown-policy.json", json!(EphemeralPolicy::default()));
    refused(
        &offline_session,
        env(&["set-policy", "--spec", &policy_spec]),
    );
    let submit: Value = serde_json::from_slice(&std::fs::read(&spec).unwrap()).unwrap();
    let request_spec = with_unknown_field("unknown-request.json", submit);
    refused(
        &offline_session,
        env(&["request", &id(6101).to_string(), "--spec", &request_spec]),
    );

    let installation = run(&operator, words(&["installation", "show"])).await;
    let version = installation["version"].as_u64().unwrap().to_string();
    let renamed = run(
        &operator,
        words(&["installation", "rename", "Renamed", "--version", &version]),
    )
    .await;
    assert_eq!(renamed["name"], "Renamed");
    let me = run(&owner, words(&["whoami"])).await;
    let version = me["account"]["version"].as_u64().unwrap().to_string();
    let account = run(
        &owner,
        words(&["account", "rename", "New name", "--version", &version]),
    )
    .await;
    assert_eq!(account["displayName"], "New name");
    let placement = run(
        &operator,
        words(&[
            "placement",
            "--architecture",
            "aarch64",
            "--role",
            "vm",
            "--bucket",
            "permanent",
            "--cpu-millicores",
            "1",
            "--memory-bytes",
            "0",
        ]),
    )
    .await;
    assert!(placement.get("decision").is_some());

    let member = |tail: &[&str]| {
        let mut args = vec!["member", "--organisation", &org];
        args.extend_from_slice(tail);
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let candidates = run(&org_owner, member(&["--project", &project, "candidates"])).await;
    assert!(candidates["items"].is_array());
    refused(&offline_session, member(&["candidates"]));
    let audit = run(&org_owner, member(&["audit"])).await;
    let setup = audit["items"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        run(&org_owner, member(&["audit-show", &setup])).await["id"],
        setup
    );
    server.stop().await;
}

#[tokio::test]
async fn volume_http_replay_watch_and_missing_foreign_match() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let base = format!("{}/volumes", f.project_path());
    let path = format!("{base}/{}", id(6000));
    let operation = id(6001);
    let spec = json!({"sizeBytes":4096,"placement":{"kind":"scheduled"}});
    let created = server
        .send_id(
            Method::PUT,
            &path,
            owner,
            Some(spec.clone()),
            None,
            operation,
        )
        .await;
    created.assert_status(201);
    assert_eq!(created.headers["etag"], "\"1\"");
    let replay = server
        .send_id(Method::PUT, &path, owner, Some(spec), None, operation)
        .await;
    assert_eq!(created.bytes, replay.bytes);
    let page = server
        .send(Method::GET, &base, owner, None, None)
        .await
        .json();
    assert_eq!(page["items"][0], created.json());
    let mut watch = server.watch(&watch_path("project", &f), owner).await;
    assert_eq!(frame(&mut watch).await["type"], "checkpoint");

    let grow_id = id(6002);
    let grow = json!({"sizeBytes":8192});
    server
        .send(Method::PATCH, &path, owner, Some(grow.clone()), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(json!({"sizeBytes":1})),
            Some(1),
        )
        .await
        .code(ErrorCode::VolumeSizeInvalid);
    let grown = server
        .send_id(
            Method::PATCH,
            &path,
            owner,
            Some(grow.clone()),
            Some(1),
            grow_id,
        )
        .await;
    grown.assert_status(200);
    assert_eq!(grown.headers["etag"], "\"2\"");
    assert_eq!(grown.json()["generation"], 2);
    let viewer = f.auth("viewer");
    server
        .send(
            Method::PATCH,
            &path,
            viewer,
            Some(json!({"sizeBytes":12288})),
            Some(2),
        )
        .await
        .code(ErrorCode::NotFound);
    server
        .send(Method::DELETE, &path, viewer, None, Some(2))
        .await
        .code(ErrorCode::NotFound);
    let replay = server
        .send_id(Method::PATCH, &path, owner, Some(grow), Some(1), grow_id)
        .await;
    assert_eq!(grown.bytes, replay.bytes);
    server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(json!({"sizeBytes":4096})),
            Some(2),
        )
        .await
        .code(ErrorCode::VolumeShrink);
    let conflict = server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(json!({"sizeBytes":12288})),
            Some(1),
        )
        .await;
    conflict.code(ErrorCode::VersionConflict);
    assert_eq!(conflict.headers["etag"], "\"2\"");
    let event = frame(&mut watch).await;
    assert_eq!(event["subject"]["kind"], "volume");
    assert_eq!(event["resource"], grown.json());
    for name in [
        "copy",
        "dispatch",
        "node",
        "engineConsumer",
        "attachmentEpoch",
    ] {
        assert!(event["resource"].get(name).is_none());
    }
    let missing = format!("{base}/{}", id(6999));
    let foreign = f.auth("foreign_organisation_owner");
    for method in [Method::GET, Method::PATCH, Method::DELETE] {
        let body = (method == Method::PATCH).then(|| json!({"sizeBytes":8192}));
        let existing = server
            .send(method.clone(), &path, foreign, body.clone(), Some(2))
            .await;
        let absent = server.send(method, &missing, foreign, body, Some(2)).await;
        existing.code(ErrorCode::NotFound);
        assert_eq!(existing.bytes, absent.bytes);
    }
    let del = id(6003);
    for _ in 0..2 {
        server
            .send_id(Method::DELETE, &path, owner, None, Some(2), del)
            .await
            .assert_status(204);
    }
    assert_eq!(frame(&mut watch).await["type"], "delete");
    server
        .send(Method::GET, &path, owner, None, None)
        .await
        .code(ErrorCode::NotFound);
    let replicated = json!({"sizeBytes":4096,"placement":{"kind":"replicated","copies":2}});
    server
        .send(Method::PUT, &missing, owner, Some(replicated), None)
        .await
        .code(ErrorCode::VolumeTopologyUnsupported);
    drop(watch);
    server.stop().await;
}

#[tokio::test]
async fn volume_http_names_and_managers() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let path = |number| format!("{}/volumes/{}", f.project_path(), id(number));
    let send = |method, path: String, body: Option<Value>, version| {
        let server = &server;
        async move { server.send(method, &path, owner, body, version).await }
    };
    let spec = |extra: Value| {
        let mut spec = json!({"sizeBytes":4096,"placement":{"kind":"scheduled"}});
        spec.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        Some(spec)
    };
    // A client that does not know names still gets a readable one.
    let unnamed = send(Method::PUT, path(6040), spec(json!({})), None).await;
    unnamed.assert_status(201);
    let unnamed = unnamed.json();
    assert_eq!(
        unnamed["spec"]["name"],
        format!("volume-{}", id(6040).simple())
    );
    assert_eq!(unnamed["managedBy"], json!({"kind":"direct"}));
    assert_eq!(unnamed["drift"], Value::Null);
    assert_eq!(unnamed["usage"], Value::Null);

    let stack = json!({"kind":"stack","id":id(6050)});
    let managed = json!({"name":"orders","manager":stack});
    let created = send(Method::PUT, path(6041), spec(managed), None).await;
    created.assert_status(201);
    assert_eq!(created.json()["managedBy"], stack);
    for name in ["", "Orders"] {
        send(Method::PUT, path(6042), spec(json!({"name":name})), None)
            .await
            .code(ErrorCode::InvalidRequest);
    }
    send(
        Method::PUT,
        path(6042),
        spec(json!({"name":"orders"})),
        None,
    )
    .await
    .code(ErrorCode::VolumeNameTaken);
    send(
        Method::PATCH,
        path(6040),
        Some(json!({"name":"orders"})),
        Some(1),
    )
    .await
    .code(ErrorCode::VolumeNameTaken);
    send(Method::PATCH, path(6040), Some(json!({})), Some(1))
        .await
        .code(ErrorCode::InvalidRequest);

    // Changing a managed volume by hand is allowed, and shows.
    let edit = json!({"name":"archive","sizeBytes":8192});
    let edited = send(Method::PATCH, path(6041), Some(edit), Some(1)).await;
    edited.assert_status(200);
    let edited = edited.json();
    assert_eq!(edited["spec"]["name"], "archive");
    assert_eq!(edited["spec"]["sizeBytes"], 8192);
    assert_eq!(edited["managedBy"], stack);
    assert_eq!(edited["drift"], json!({"kind":"direct"}));
    send(Method::DELETE, path(6041), None, Some(2))
        .await
        .code(ErrorCode::PermanentManagementConflict);
    let management = format!("{}/management", path(6041));
    let direct = Some(json!({"manager":{"kind":"direct"}}));
    let released = send(Method::PUT, management, direct, Some(2)).await;
    released.assert_status(200);
    assert_eq!(released.json()["drift"], Value::Null);
    send(Method::DELETE, path(6041), None, Some(3))
        .await
        .assert_status(204);
    server.stop().await;
}

#[tokio::test]
async fn volume_cli_uses_project_versions_and_watch() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f
        .auth("project_admin")
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    private_test_file(
        &session,
        &json!({"token":token, "origin":server.base}).to_string(),
    );
    let filename = directory.path().join("volume.json");
    std::fs::write(
        &filename,
        json!({"sizeBytes":4096,"placement":{"kind":"scheduled"}}).to_string(),
    )
    .unwrap();
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    let object = id(6020).to_string();
    let base = ["volume", "--organisation", &org, "--project", &project];
    let call = |tail: &[&str]| {
        base.iter()
            .copied()
            .chain(tail.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let invoke = |args: Vec<String>| {
        let session = &session;
        let server = &server;
        async move {
            cli(
                server,
                session,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await
        }
    };
    let created = invoke(call(&[
        "create",
        &object,
        "--spec",
        filename.to_str().unwrap(),
        "--name",
        "invoices",
    ]))
    .await;
    assert_eq!(created["id"], object);
    assert_eq!(created["spec"]["name"], "invoices");
    assert_eq!(invoke(call(&["show", &object])).await, created);
    let list = invoke(call(&["list"])).await;
    assert_eq!(list["items"][0], created);
    let grown = invoke(call(&[
        "grow",
        &object,
        "--version",
        "1",
        "--size-bytes",
        "8192",
    ]))
    .await;
    assert_eq!(grown["version"], 2);
    let event = invoke(call(&[
        "watch",
        "--cursor",
        list["watchCursor"].as_str().unwrap(),
    ]))
    .await;
    assert_eq!(event["resource"], grown);
    let renamed = invoke(call(&[
        "rename",
        &object,
        "--version",
        "2",
        "--name",
        "orders",
    ]))
    .await;
    assert_eq!(renamed["spec"]["name"], "orders");
    assert_eq!(renamed["spec"]["sizeBytes"], 8192);
    let stack = id(6021).to_string();
    let adopted = invoke(call(&[
        "adopt",
        &object,
        "--version",
        "3",
        "--stack",
        &stack,
    ]))
    .await;
    assert_eq!(adopted["managedBy"], json!({"kind":"stack","id":stack}));
    let released = invoke(call(&["release", &object, "--version", "4"])).await;
    assert_eq!(released["managedBy"], json!({"kind":"direct"}));
    let _ = invoke(call(&["delete", &object, "--version", "5"])).await;
    assert_eq!(invoke(call(&["list"])).await["items"], json!([]));
    server.stop().await;
}

#[tokio::test]
async fn service_cli_keeps_the_local_volume_reference_across_edits() {
    check_service_cli_volume(None).await;
}

#[tokio::test]
async fn service_cli_preserves_an_explicit_volume_destination_across_edits() {
    check_service_cli_volume(Some("/data")).await;
}

async fn check_service_cli_volume(destination: Option<&str>) {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let owner = f.auth("project_admin");
    let token = owner.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    private_test_file(
        &session,
        &json!({"token":token, "origin":server.base}).to_string(),
    );
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    let run = async |command: &str, tail: &[&str]| {
        let mut args = vec![command, "--organisation", &org, "--project", &project];
        args.extend_from_slice(tail);
        cli(&server, &session, &args).await
    };

    let volume = id(6021).to_string();
    let service = id(6022).to_string();
    let filename = directory.path().join("spec.json");
    let file = filename.to_str().unwrap();
    // Pin to a node that has not joined yet. The fixture's transient ID is nil.
    let placement = json!({"kind":"local","nodeId":id(6023)});
    let spec = json!({"name":"pages","sizeBytes":4096,"placement":placement});
    std::fs::write(file, spec.to_string()).unwrap();
    let created = run("volume", &["create", &volume, "--spec", file]).await;
    assert_eq!(created["spec"], spec);

    let mut service_spec = json!(permanent_spec(PermanentKind::Service));
    let mut references = json!([{"id":volume}]);
    if let Some(path) = destination {
        references[0]["destination"] = json!(path);
    }
    let container = &mut service_spec["workload"]["config"]["containers"][0];
    container["volumes"] = references.clone();
    std::fs::write(file, service_spec.to_string()).unwrap();
    let path = "/spec/workload/config/containers/0/volumes";
    let bound = run(
        "permanent",
        &["service", "create", &service, "--spec", file],
    )
    .await;
    assert_eq!(bound.pointer(path), Some(&references));

    let service_path = format!("{}/services/{service}", f.project_path());
    for bad in [
        json!("/proc"),
        json!("/var"),
        json!("/tmp/data"),
        json!(null),
    ] {
        let mut containers = service_spec["workload"]["config"]["containers"].clone();
        containers[0]["volumes"][0]["destination"] = bad;
        server
            .send(
                Method::PATCH,
                &service_path,
                owner,
                Some(json!({"spec":{"workload":{"config":{"containers":containers}}}})),
                Some(1),
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }

    // A replacement generation must retain the reference and the deletion
    // guard even before a worker has picked up the service.
    std::fs::write(file, json!({"name":"replacement"}).to_string()).unwrap();
    let edit = [
        "service",
        "edit",
        &service,
        "--version",
        "1",
        "--spec",
        file,
    ];
    let updated = run("permanent", &edit).await;
    assert_eq!(updated["generation"], 2);
    let shown = run("permanent", &["service", "show", &service]).await;
    assert_eq!(shown.pointer(path), Some(&references));
    let url = format!("{}/volumes/{volume}", f.project_path());
    server
        .send(Method::DELETE, &url, owner, None, Some(1))
        .await
        .code(ErrorCode::VolumeReferenced);
    assert_eq!(run("volume", &["show", &volume]).await, created);

    let mut containers = service_spec["workload"]["config"]["containers"].clone();
    containers[0]["volumes"][0]["destination"] = json!("/data-2");
    let update = json!({"spec":{"workload":{"config":{"containers":containers}}}});
    let op = Uuid::new_v4();
    let change_path = || {
        server.send_id(
            Method::PATCH,
            &service_path,
            owner,
            Some(update.clone()),
            Some(2),
            op,
        )
    };
    let accepted = change_path().await;
    accepted.assert_status(200);
    let replayed = change_path().await;
    assert_eq!(replayed.bytes, accepted.bytes);
    assert_eq!(replayed.headers["etag"], accepted.headers["etag"]);
    let moved = accepted.json();
    assert_eq!(moved["generation"], 3);
    let expected = json!([{"id":volume, "destination":"/data-2"}]);
    assert_eq!(moved.pointer(path), Some(&expected));
    let shown = run("permanent", &["service", "show", &service]).await;
    assert_eq!(shown.pointer(path), Some(&expected));

    containers[0]["volumes"] = json!([]);
    let patch = json!({"workload":{"config":{"containers":containers}}});
    std::fs::write(file, patch.to_string()).unwrap();
    let edit = [
        "service",
        "edit",
        &service,
        "--version",
        "3",
        "--spec",
        file,
    ];
    let released = run("permanent", &edit).await;
    assert_eq!(released.pointer(path), Some(&json!([])));
    assert_eq!(run("volume", &["show", &volume]).await, created);
    run("volume", &["delete", &volume, "--version", "1"]).await;
    server
        .send(Method::GET, &url, owner, None, None)
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

async fn volume_matrix_node(f: &Fixture, node_id: Uuid) -> Node {
    let View::Resource(Resource::Node(node)) =
        f.s.read(Query {
            actor: Actor::Internal,
            at: time(),
            kind: QueryKind::LocalNode { node_id },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing volume fixture node");
    };
    node
}

/// The VM host that `actor` drains in the tenant matrix: one each, so both
/// operator sessions drain a node at its current version.
fn vm_host_id(actor: &str) -> Uuid {
    id(if actor == "operator_member" { 924 } else { 925 })
}

/// Enrols and activates a host whose only role is the VM host role, through
/// real commands, as the phase 1 drain target.
async fn seed_vm_host(f: &Fixture, node_id: Uuid) -> Node {
    let inventory = volume_matrix_node(f, f.node).await.inventory;
    seed_host(f, node_id, HostRole::Vm, inventory).await
}

/// Enrols and activates a host with this one role, through real commands.
async fn seed_host(f: &Fixture, node_id: Uuid, role: HostRole, inventory: NodeInventory) -> Node {
    let local = volume_matrix_node(f, f.node).await;
    let control = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    let ca = local.cluster.control_ca.expect("fixture control CA");
    let issuer = ControlCaIssuer {
        node_id: f.node,
        ca_fingerprint: ca.fingerprint().to_owned(),
    };
    let token = verifier(CredentialKind::Join, &credential(CredentialKind::Join));
    proposal(
        &f.s,
        f.operator,
        Mutation::CreateJoinToken {
            id: Uuid::from_u128(node_id.as_u128() + 1_000),
            verifier: token,
            ttl_seconds: None,
            name: None,
            roles: Some(NodeRoles {
                control: false,
                host: [role].into(),
            }),
        },
        None,
        time(),
    )
    .await;
    let host = NodeActor {
        node_id,
        incarnation: 1,
    };
    proposal(
        &f.s,
        Actor::Join(token),
        Mutation::EnrolNode {
            node_id,
            previous_incarnation: None,
            name: "Fixture host".into(),
            inventory,
            mesh_public_key: format!("host-{node_id}"),
            enrolment_public_key: None,
            endpoints: vec![],
        },
        None,
        time(),
    )
    .await;
    let Applied::Resource(Resource::Node(active)) = proposal(
        &f.s,
        Actor::Node(control),
        Mutation::ActivateNode {
            node: host,
            certificate_fingerprint: format!("host-cert-{node_id}"),
            certificate_issuer: issuer,
            control_ca: None,
        },
        None,
        time(),
    )
    .await
    else {
        panic!("the host did not activate")
    };
    active
}

/// `PUT /nodes/{nodeId}/placement` drains and undrains a VM host through the
/// committed placement hold: the If-Match version and Operation-Id are
/// required, a retry replays, the fence and a node with no host role are
/// refused, and the reply is the current node.
#[tokio::test]
async fn node_placement_drains_a_vm_host_through_the_committed_hold() {
    let f = Fixture::build().await;
    let host = seed_vm_host(&f, id(926)).await;
    let server = f.serve().await;
    let path = format!("/nodes/{}/placement", host.id);
    let operator = f.auth("operator");
    let drain = Some(json!({"draining": true}));

    server
        .send(Method::PUT, &path, operator, drain.clone(), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(
            Method::PUT,
            &path,
            operator,
            drain.clone(),
            Some(host.version + 1),
        )
        .await
        .code(ErrorCode::VersionConflict);
    let missing_operation = server
        .request(Method::PUT, &path, operator)
        .header("If-Match", format!("\"{}\"", host.version))
        .json(&json!({"draining": true}));
    let missing_operation = server.checked(missing_operation, Method::PUT, &path).await;
    missing_operation.code(ErrorCode::InvalidRequest);
    for body in [json!({}), json!({"draining": true, "fenced": false})] {
        server
            .send(Method::PUT, &path, operator, Some(body), Some(host.version))
            .await
            .code(ErrorCode::InvalidRequest);
    }
    for actor in ["organisation_owner", "unauthenticated", "project_key"] {
        server
            .send(
                Method::PUT,
                &path,
                f.auth(actor),
                drain.clone(),
                Some(host.version),
            )
            .await
            .code(ErrorCode::NotFound);
    }
    server
        .send(
            Method::PUT,
            &format!("/nodes/{}/placement", f.node),
            operator,
            drain.clone(),
            Some(volume_matrix_node(&f, f.node).await.version),
        )
        .await
        .code(ErrorCode::NoRole);

    let operation = Uuid::new_v4();
    let accepted = server
        .send_id(
            Method::PUT,
            &path,
            operator,
            drain.clone(),
            Some(host.version),
            operation,
        )
        .await;
    accepted.assert_status(200);
    let node = accepted.json();
    assert_eq!(node["id"], json!(host.id));
    assert_eq!(
        node["cluster"]["placement"],
        json!({"fenced": false, "draining": true})
    );
    assert_eq!(node["version"], json!(host.version + 1));
    assert_eq!(
        accepted.headers["etag"],
        format!("\"{}\"", host.version + 1).as_str()
    );
    let shown = server
        .send(
            Method::GET,
            &format!("/nodes/{}", host.id),
            operator,
            None,
            None,
        )
        .await;
    assert_eq!(shown.json(), node);
    let replayed = server
        .send_id(
            Method::PUT,
            &path,
            operator,
            drain.clone(),
            Some(host.version),
            operation,
        )
        .await;
    assert_eq!(replayed.status, 200);
    assert_eq!(replayed.bytes, accepted.bytes);
    server
        .send_id(
            Method::PUT,
            &path,
            operator,
            Some(json!({"draining": false})),
            Some(host.version),
            operation,
        )
        .await
        .code(ErrorCode::OperationConflict);

    let undrained = server
        .send(
            Method::PUT,
            &path,
            operator,
            Some(json!({"draining": false})),
            Some(host.version + 1),
        )
        .await;
    undrained.assert_status(200);
    assert_eq!(
        undrained.json()["cluster"]["placement"],
        json!({"fenced": false, "draining": false})
    );
    assert_eq!(undrained.json()["version"], json!(host.version + 2));
    server.stop().await;
}

/// A host that runs services drains and undrains the same way.
#[tokio::test]
async fn node_placement_drains_a_container_host() {
    let f = Fixture::build().await;
    let inventory = volume_matrix_node(&f, f.node).await.inventory;
    let host = seed_host(&f, id(927), HostRole::Container, inventory).await;
    let server = f.serve().await;
    for (offset, draining) in [(0, true), (1, false)] {
        let changed = server
            .send(
                Method::PUT,
                &format!("/nodes/{}/placement", host.id),
                f.auth("operator"),
                Some(json!({"draining": draining})),
                Some(host.version + offset),
            )
            .await;
        changed.assert_status(200);
        assert_eq!(
            changed.json()["cluster"]["placement"],
            json!({"fenced": false, "draining": draining})
        );
    }
    server.stop().await;
}

async fn seed_volume_recovery(f: &Fixture, volumes: &[u128]) -> NodeActor {
    let local = volume_matrix_node(f, f.node).await;
    let control = NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    };
    let ca = local.cluster.control_ca.expect("fixture control CA");
    let issuer = ControlCaIssuer {
        node_id: f.node,
        ca_fingerprint: ca.fingerprint().to_owned(),
    };
    let token = verifier(CredentialKind::Join, &credential(CredentialKind::Join));
    let roles = NodeRoles {
        control: false,
        host: [HostRole::Volume, HostRole::Container].into(),
    };
    proposal(
        &f.s,
        f.operator,
        Mutation::CreateJoinToken {
            id: id(9040),
            verifier: token,
            ttl_seconds: None,
            name: None,
            roles: Some(roles),
        },
        None,
        time(),
    )
    .await;
    let host = NodeActor {
        node_id: id(9041),
        incarnation: 1,
    };
    proposal(
        &f.s,
        Actor::Join(token),
        Mutation::EnrolNode {
            node_id: host.node_id,
            previous_incarnation: None,
            name: "Fixture volume host".into(),
            inventory: NodeInventory {
                // The services of the fixture ask for both.
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                disk: Some(DiskInventory {
                    total_bytes: 65536,
                    available_bytes: 65536,
                }),
                features: [VOLUME_SNAPSHOT_FEATURE.to_owned()].into(),
                ..local.inventory
            },
            mesh_public_key: "volume-fixture-key".into(),
            enrolment_public_key: None,
            endpoints: vec![],
        },
        None,
        time(),
    )
    .await;
    let Applied::Resource(Resource::Node(active)) = proposal(
        &f.s,
        Actor::Node(control),
        Mutation::ActivateNode {
            node: host,
            certificate_fingerprint: "volume-fixture-cert".into(),
            certificate_issuer: issuer,
            control_ca: None,
        },
        None,
        time(),
    )
    .await
    else {
        panic!("host did not activate")
    };
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node: host,
            name: None,
            roles: None,
            budgets: Some(NodeBudgets {
                volume_bytes: 65536,
                permanent: Resources {
                    cpu_millicores: 1000,
                    ..Default::default()
                },
                ..Default::default()
            }),
            tenancy: Some(NodeTenancy::Dedicated {
                organisation_id: f.org,
            }),
        },
        Some(active.version),
        time(),
    )
    .await;
    for &volume in volumes {
        let version = volume_matrix_node(f, host.node_id)
            .await
            .cluster
            .ledger_revision;
        proposal(
            &f.s,
            Actor::Node(control),
            Mutation::AllocateVolume {
                object: volume_object(f.project, id(volume)),
                copy_id: id(volume + 10_000),
                node: host,
                expected_ledger: version,
            },
            Some(1),
            time(),
        )
        .await;
    }
    host
}

/// Volumes of 4096 bytes on a host that can make snapshots, each with a
/// service that starts to use it.
async fn seed_used_volumes(f: &Fixture, numbers: &[u128]) -> NodeActor {
    let owner = session_actor(f.auth("project_admin"));
    for &number in numbers {
        let create = Mutation::CreateVolume {
            snapshot_id: None,
            manager: Default::default(),
            object: volume_object(f.project, id(number)),
            spec: VolumeSpec {
                name: format!("orders-{number}"),
                size_bytes: 4096,
                placement: VolumePlacement::Scheduled,
            },
        };
        proposal(&f.s, owner, create, None, time()).await;
    }
    let host = seed_volume_recovery(f, numbers).await;
    for &number in numbers {
        use_volume(f, host, number).await;
    }
    host
}

async fn use_volume(f: &Fixture, host: NodeActor, number: u128) {
    let owner = session_actor(f.auth("project_admin"));
    let object = volume_object(f.project, id(number));
    let copy_id = id(number + 10_000);
    let provision = Mutation::BeginVolumeOperation {
        object,
        copy_id,
        generation: 1,
        epoch: 1,
        operation: VolumeOperation::Provision,
    };
    let Applied::VolumeDispatch(dispatch) =
        proposal(&f.s, Actor::Node(host), provision, None, time()).await
    else {
        panic!("no provision")
    };
    let report = VolumeReport {
        operation_id: dispatch.operation_id,
        copy_id,
        generation: 1,
        epoch: 1,
        consumer: None,
        sequence: 1,
        event: VolumeEvent::Provisioned { size_bytes: 4096 },
    };
    let report = Mutation::ReportVolume { object, report };
    proposal(&f.s, Actor::Node(host), report, None, time()).await;

    let service = Object {
        collection: Collection::Permanent {
            project: f.project,
            resource_kind: PermanentKind::Service,
        },
        id: id(number + 20_000),
    };
    let mut spec = permanent_spec(PermanentKind::Service);
    let PermanentConfig::Service(config) = &mut spec.workload else {
        unreachable!()
    };
    config.containers[0].volumes = serde_json::from_value(json!([{"id": object.id}])).unwrap();
    let create = Mutation::CreatePermanent {
        object: service,
        spec: Box::new(spec),
        manager: PermanentManager::Direct,
    };
    proposal(&f.s, owner, create, None, time()).await;
    let ledger = volume_matrix_node(f, host.node_id).await.cluster;
    let local = volume_matrix_node(f, f.node).await;
    let control = Actor::Node(NodeActor {
        node_id: f.node,
        incarnation: local.cluster.incarnation,
    });
    let assign = Mutation::AssignPermanent {
        object: service,
        replica: 0,
        generation: 1,
        node: host,
        expected_revision: ledger.ledger_revision,
    };
    proposal(&f.s, control, assign, None, time()).await;
    let permit = Mutation::PermitPermanentReport {
        object: service,
        replica: 0,
        generation: 1,
        node: host,
    };
    let Applied::PermanentPermit(permit) = proposal(&f.s, control, permit, None, time()).await
    else {
        panic!("no permit")
    };
    let work = PermanentWork {
        object: service,
        replica: 0,
        permit,
    };
    let grant = Mutation::GrantVolumeAttachments { work };
    proposal(&f.s, Actor::Node(host), grant, None, time()).await;
}

async fn finish_snapshot(f: &Fixture, host: NodeActor, number: u128) {
    let object = volume_snapshot_object(f.project, id(number));
    let result = VolumeSnapshotResult {
        taken_at: time(),
        stored_bytes: 1024,
        shares_data: false,
        paused_milliseconds: Some(40),
        took_seconds: 2,
    };
    let report = VolumeSnapshotReport::Created { result };
    let report = Mutation::ReportVolumeSnapshot { object, report };
    proposal(&f.s, Actor::Node(host), report, None, time()).await;
}

#[tokio::test]
async fn volume_snapshots_are_made_by_a_key_and_deleted_by_an_owner() {
    let f = Fixture::build().await;
    let host = seed_used_volumes(&f, &[6060]).await;
    let owner = session_actor(f.auth("project_admin"));
    let token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
    let (deploy, owner) = (Auth::key(&token), f.auth("project_admin"));
    let server = f.serve().await;
    let (project, volume) = (f.project_path(), id(6060));
    let path = format!("{project}/volume-snapshots/{}", id(6061));
    let preview = format!("{project}/volumes/{volume}/snapshot-preview");
    let cost = server
        .send(Method::GET, &preview, &deploy, None, None)
        .await;
    cost.assert_status(200);
    assert_eq!(cost.json()["block"], Value::Null);
    assert_eq!(cost.json()["neededBytes"], 4096);

    let body = Some(json!({"volumeId": volume}));
    let made = server
        .send(Method::PUT, &path, &deploy, body.clone(), None)
        .await;
    made.assert_status(201);
    // This key cannot read, so it does not learn the volume's name or node.
    assert_eq!(made.json(), json!({"version": 1}));
    let made = server.send(Method::GET, &path, owner, None, None).await;
    let made = made.json();
    assert_eq!(made["state"], "creating");
    let source = json!({"id": volume, "name": "orders-6060", "database": false});
    assert_eq!(made["volume"], source);
    assert_eq!(made["result"], Value::Null);
    let second = format!("{project}/volume-snapshots/{}", id(6062));
    server
        .send(Method::PUT, &second, owner, body, None)
        .await
        .code(ErrorCode::VolumeSnapshotInProgress);
    let source = format!("{project}/volumes/{volume}");
    let current = server.send(Method::GET, &source, owner, None, None).await;
    let version = current.json()["version"].as_u64();
    server
        .send(Method::DELETE, &source, owner, None, version)
        .await
        .code(ErrorCode::VolumeSnapshotInProgress);
    finish_snapshot(&f, host, 6061).await;
    let list = format!("{project}/volume-snapshots");
    let list = server.send(Method::GET, &list, owner, None, None).await;
    let ready = &list.json()["items"][0];
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["result"]["storedBytes"], 1024);

    // Whoever gets hold of a deploy key cannot remove what protects the data.
    server
        .send(Method::DELETE, &path, &deploy, None, Some(2))
        .await
        .code(ErrorCode::NotFound);
    let gone = server
        .send(Method::DELETE, &path, owner, None, Some(2))
        .await;
    gone.assert_status(200);
    assert_eq!(gone.json()["state"], "deleting");
    server.stop().await;
}

#[tokio::test]
async fn volume_snapshot_cli_says_the_cost_and_restores() {
    let f = Fixture::build().await;
    let host = seed_used_volumes(&f, &[6070]).await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let owner = f.auth("project_admin");
    let token = owner.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    let saved = json!({"token":token, "origin":server.base}).to_string();
    private_test_file(&session, &saved);
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let run = async |tail: &[&str]| {
        let mut args = vec!["volume", "--organisation", &org, "--project", &project];
        args.extend_from_slice(tail);
        cli(&server, &session, &args).await
    };
    let [volume, snapshot, restored] = [6070, 6071, 6072].map(|number| id(number).to_string());
    let preview = run(&["snapshot", "preview", &volume]).await;
    assert_eq!(preview["neededBytes"], 4096);
    assert_eq!(preview["maxPauseSeconds"], 30);
    let made = run(&["snapshot", "create", &snapshot, "--volume", &volume]).await;
    assert_eq!(made["state"], "creating");
    finish_snapshot(&f, host, 6071).await;
    let ready = run(&["snapshot", "show", &snapshot]).await;
    assert_eq!(ready["state"], "ready");
    assert_eq!(run(&["snapshot", "list"]).await["items"][0], ready);
    let created = run(&[
        "restore",
        &restored,
        "--snapshot",
        &snapshot,
        "--name",
        "orders-restored",
    ])
    .await;
    assert_eq!(created["restoredFrom"], snapshot);
    assert_eq!(created["spec"]["sizeBytes"], 4096);
    assert_eq!(created["spec"]["name"], "orders-restored");
    let version = async || run(&["show", &volume]).await["version"].to_string();
    let now = version().await;
    let set = [
        "snapshot",
        "schedule",
        &volume,
        "--keep",
        "3",
        "--version",
        &now,
    ];
    let set = run(&set).await;
    assert_eq!(set["snapshotSchedule"]["everyHours"], 24);
    assert_eq!(set["snapshotSchedule"]["keep"], 3);
    let now = version().await;
    let ended = run(&["snapshot", "unschedule", &volume, "--version", &now]).await;
    assert_eq!(ended["snapshotSchedule"], Value::Null);
    let _ = run(&["delete", &restored, "--version", "1"]).await;
    let gone = run(&["snapshot", "delete", &snapshot, "--version", "2"]).await;
    assert_eq!(gone["state"], "deleting");
    server.stop().await;
}

#[tokio::test]
async fn volume_snapshot_schedule_is_set_by_an_owner_and_shows_how_it_goes() {
    let f = Fixture::build().await;
    let host = seed_used_volumes(&f, &[6080]).await;
    let owner = session_actor(f.auth("project_admin"));
    let token = key(&f.s, owner, f.project, 995, vec![KeyAction::PermanentWrite]).await;
    let (deploy, owner) = (Auth::key(&token), f.auth("project_admin"));
    let server = f.serve().await;
    let volume = format!("{}/volumes/{}", f.project_path(), id(6080));
    let path = format!("{volume}/snapshot-schedule");
    let shown = async || {
        server
            .send(Method::GET, &volume, owner, None, None)
            .await
            .json()
    };
    let before = shown().await;
    assert_eq!(before["snapshotSchedule"], Value::Null);
    let version = before["version"].as_u64();

    // One that keeps less removes snapshots, so a deploy key cannot set it.
    server
        .send(Method::PUT, &path, &deploy, Some(json!({})), version)
        .await
        .code(ErrorCode::NotFound);
    for body in [json!({"everyHours": 0}), json!({"keep": 91})] {
        server
            .send(Method::PUT, &path, owner, Some(body), version)
            .await
            .code(ErrorCode::InvalidRequest);
    }
    let set = server
        .send(Method::PUT, &path, owner, Some(json!({})), version)
        .await;
    set.assert_status(200);
    let set = set.json()["snapshotSchedule"].clone();
    assert_eq!((&set["everyHours"], &set["keep"]), (&json!(24), &json!(7)));
    assert_eq!(set["lastReadyAt"], Value::Null);

    // The node asks for its work, and the snapshot is one of the usual ones.
    let run = Mutation::RunVolumeSnapshotSchedule {
        object: volume_object(f.project, id(6080)),
        snapshot_id: id(6081),
    };
    let ran = proposal(&f.s, Actor::Node(host), run, None, time()).await;
    assert_eq!(ran, Applied::Empty);
    finish_snapshot(&f, host, 6081).await;
    let list = format!("{}/volume-snapshots", f.project_path());
    let list = server.send(Method::GET, &list, owner, None, None).await;
    let made = &list.json()["items"][0];
    assert_eq!(
        (&made["scheduled"], &made["state"]),
        (&json!(true), &json!("ready"))
    );
    let after = shown().await;
    let schedule = &after["snapshotSchedule"];
    assert_eq!(schedule["lastReadyAt"], made["createdAt"]);
    let next = set["nextAt"].as_u64().unwrap() + 24 * 3600;
    assert_eq!(schedule["nextAt"], next);
    assert_eq!(schedule["problem"], Value::Null);

    let ended = server
        .send(
            Method::DELETE,
            &path,
            owner,
            None,
            after["version"].as_u64(),
        )
        .await;
    ended.assert_status(200);
    assert_eq!(ended.json()["snapshotSchedule"], Value::Null);
    server.stop().await;
}

async fn remove_volume_host(f: &Fixture, host: NodeActor) {
    let version = volume_matrix_node(f, host.node_id).await.version;
    assert_eq!(
        proposal(
            &f.s,
            f.operator,
            Mutation::RemoveNode {
                node: host,
                force: true
            },
            Some(version),
            time()
        )
        .await,
        Applied::Empty
    );
}

#[tokio::test]
async fn volume_operator_cli_recovers_and_discards_an_exact_copy() {
    let f = Fixture::build().await;
    let number = 9042;
    let object = volume_object(f.project, id(number));
    proposal(
        &f.s,
        session_actor(f.auth("project_admin")),
        Mutation::CreateVolume {
            snapshot_id: None,
            manager: Default::default(),
            object,
            spec: VolumeSpec {
                name: String::new(),
                size_bytes: 4096,
                placement: VolumePlacement::Scheduled,
            },
        },
        None,
        time(),
    )
    .await;
    let host = seed_volume_recovery(&f, &[number]).await;
    let server = f.serve().await;
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let token = f
        .auth("operator")
        .0
        .as_deref()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    private_test_file(
        &session,
        &json!({"token":token, "origin":server.base}).to_string(),
    );
    let org = f.org.to_string();
    let project = f.project.project_id.to_string();
    let volume_id = object.id.to_string();
    let copy_id = id(number + 10_000).to_string();
    let invoke = |tail: &[&str]| {
        let args = ["volume", "--organisation", &org, "--project", &project]
            .into_iter()
            .chain(tail.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let session = &session;
        let server = &server;
        async move {
            cli(
                server,
                session,
                &args.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .await
        }
    };
    let recovery = invoke(&["recovery", &volume_id]).await;
    assert_eq!(
        recovery,
        json!({"copyId":copy_id,"epoch":1,"stale":false,"held":false})
    );
    invoke(&[
        "clear-hold",
        &volume_id,
        "--copy-id",
        &copy_id,
        "--epoch",
        "1",
    ])
    .await;
    remove_volume_host(&f, host).await;
    assert_eq!(invoke(&["recovery", &volume_id]).await["stale"], true);
    invoke(&[
        "discard-copy",
        &volume_id,
        "--copy-id",
        &copy_id,
        "--epoch",
        "1",
    ])
    .await;
    let reply = server
        .send(
            Method::GET,
            &format!("{}/volumes/{volume_id}/recovery", f.project_path()),
            f.auth("operator"),
            None,
            None,
        )
        .await;
    reply.code(ErrorCode::NotFound);
    server.stop().await;
}

#[tokio::test]
async fn an_operator_sees_restarts_and_updates_the_system_of_a_machine() {
    use canaverald::node_system::{
        Answer, Health, HealthState, Hours, Hub, Install, Request, System, Track,
    };
    let f = Fixture::build().await;
    let listener = BoundListener::bind(ListenConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let mut diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    let hub = Arc::new(Hub::default());
    diagnostics.systems = Arc::clone(&hub);
    let node = NodeActor {
        node_id: diagnostics.node_id,
        incarnation: diagnostics.incarnation,
    };
    let server = Server::launch(listener, Arc::clone(&f.s), Some(diagnostics));
    let path = format!("/nodes/{}/system", node.node_id);
    let operator = f.auth("operator");

    // Nothing is known yet, so nothing can be asked.
    let read = || server.send(Method::GET, &path, operator, None, None);
    let none = read().await;
    none.assert_status(200);
    assert_eq!(none.json()["state"], "none");
    assert!(none.json()["system"].is_null());
    let boot = json!({"bootId": id(77)});
    let ask = |what: &str, body: Value| {
        let path = format!("{path}/{what}");
        let server = &server;
        async move {
            let reply = server
                .send(Method::POST, &path, operator, Some(body), None)
                .await;
            reply.assert_status(200);
            reply.json()["outcome"].as_str().unwrap().to_owned()
        }
    };
    assert_eq!(ask("restart", boot.clone()).await, "undelivered");
    for wrong in [json!({}), json!({"bootId": id(77), "force": true})] {
        server
            .send(
                Method::POST,
                &format!("{path}/restart"),
                operator,
                Some(wrong),
                None,
            )
            .await
            .code(ErrorCode::InvalidRequest);
    }

    let system = System {
        name: "Canaveral OS".into(),
        version: "7".into(),
        boot_id: id(77),
        health: Health {
            state: HealthState::Healthy,
            message: None,
        },
        restarting: false,
        actions: vec!["restart".into(), "update".into()],
        updates: Some(serde_json::from_value(json!({"track": "dev", "state": "idle"})).unwrap()),
        runtimes: None,
    };
    hub.record(node, system.clone(), time());
    let current = read().await.json();
    assert_eq!(current["state"], "current");
    assert_eq!(current["system"]["version"], "7");
    assert_eq!(current["system"]["bootId"], json!(id(77)));
    assert_eq!(current["system"]["updates"]["track"], "dev");

    // Each request reaches the machine once, with the start it names.
    for (what, answer, outcome) in [
        ("restart", Some(Answer::Accepted), "accepted"),
        ("update", Some(Answer::Changed), "changed"),
        ("update", Some(Answer::Busy), "busy"),
        ("update", Some(Answer::Unsupported), "unsupported"),
        ("restart", Some(Answer::Refused), "refused"),
        ("restart", None, "unknown"),
    ] {
        let (heard, ()) = tokio::join!(ask(what, boot.clone()), async {
            let job = hub.collect(node).await.unwrap();
            let (Request::Restart(order) | Request::Update(order)) = job.request else {
                panic!("a status was asked");
            };
            assert_eq!(
                matches!(job.request, Request::Restart(_)),
                what == "restart"
            );
            assert_eq!(order.boot_id, id(77));
            if let Some(answer) = answer {
                job.answer.send(answer).unwrap();
            }
        });
        assert_eq!(heard, outcome);
    }

    // Settings and the way back are checked before they reach the machine, and
    // only a machine that knows them gets them.
    let send = |method: Method, what: &str, body: Value| {
        let path = format!("{path}/{what}");
        let server = &server;
        async move { server.send(method, &path, operator, Some(body), None).await }
    };
    let night = json!({
        "bootId": id(77), "track": "stable", "install": "night",
        "nightHours": {"from": 22, "to": 4}, "takeOlder": true,
    });
    let previous = json!({"bootId": id(77), "version": "6"});
    let unknown = send(Method::PUT, "update-settings", night.clone()).await;
    assert_eq!(unknown.json()["outcome"], "unsupported");
    let mut newer = system.clone();
    newer
        .actions
        .extend(["update-settings".into(), "go-back".into()]);
    hub.record(node, newer, time());
    for wrong in [
        json!({"bootId": id(77)}),
        json!({"bootId": id(77), "track": "weekly"}),
        json!({"bootId": id(77), "track": "none", "install": "at-once"}),
        json!({"bootId": id(77), "track": "dev", "nightHours": {"from": 1, "to": 2}}),
        json!({"bootId": id(77), "track": "dev", "install": "night", "nightHours": {"from": 1, "to": 1}}),
    ] {
        let reply = send(Method::PUT, "update-settings", wrong).await;
        reply.code(ErrorCode::InvalidRequest);
    }
    for version in ["", "6\u{1b}[0m"] {
        let wrong = json!({"bootId": id(77), "version": version});
        let reply = send(Method::POST, "go-back", wrong).await;
        reply.code(ErrorCode::InvalidRequest);
    }
    let (reply, ()) = tokio::join!(send(Method::PUT, "update-settings", night), async {
        let job = hub.collect(node).await.unwrap();
        let Request::UpdateSettings(settings) = job.request else {
            panic!("other than settings were asked");
        };
        assert_eq!(settings.boot_id, id(77));
        assert_eq!(settings.track, Track::Stable);
        assert_eq!(settings.install, Some(Install::Night));
        assert_eq!(settings.night_hours, Some(Hours { from: 22, to: 4 }));
        assert!(settings.take_older);
        job.answer.send(Answer::Accepted).unwrap();
    });
    reply.assert_status(200);
    assert_eq!(reply.json()["outcome"], "accepted");
    let (reply, ()) = tokio::join!(send(Method::POST, "go-back", previous), async {
        let job = hub.collect(node).await.unwrap();
        let Request::GoBack(order) = job.request else {
            panic!("other than the way back was asked");
        };
        assert_eq!((order.boot_id, order.version.as_str()), (id(77), "6"));
        job.answer.send(Answer::Changed).unwrap();
    });
    assert_eq!(reply.json()["outcome"], "changed");

    // A machine keeps a runtime while it still takes work.
    let mut choosing = system.clone();
    choosing.actions.push("runtimes".into());
    choosing.runtimes = Some(
        serde_json::from_value(json!([
            {"id": "containers", "title": "Containers", "state": "active", "chosen": true},
            {"id": "marker", "state": "active", "chosen": true},
            {"id": "vms", "state": "available", "chosen": false, "unavailable": "It needs more."},
        ]))
        .unwrap(),
    );
    hub.record(node, choosing, time());
    let seen = read().await.json();
    assert_eq!(
        seen["system"]["runtimes"][2]["unavailable"],
        "It needs more."
    );
    for wrong in [
        json!({"bootId": id(77)}),
        json!({"bootId": id(77), "runtimes": ["a"]}),
        json!({"bootId": id(77), "replaces": [], "runtimes": ["a", "a"]}),
        json!({"bootId": id(77), "replaces": ["a\nb"], "runtimes": []}),
    ] {
        let reply = send(Method::PUT, "runtimes", wrong).await;
        reply.code(ErrorCode::InvalidRequest);
    }
    let none = json!({"bootId": id(77), "replaces": ["containers", "marker"], "runtimes": []});
    let kept = send(Method::PUT, "runtimes", none).await;
    kept.assert_status(200);
    assert_eq!(kept.json()["outcome"], "in_use");
    let message = kept.json()["message"].as_str().unwrap().to_owned();
    assert!(message.starts_with("Containers: "), "{message}");
    // The machine can have a newer choice than its last report.
    let newer = json!({
        "bootId": id(77), "replaces": ["containers", "marker", "vms"],
        "runtimes": ["containers", "marker"],
    });
    let kept = send(Method::PUT, "runtimes", newer).await.json();
    assert_eq!(kept["outcome"], "in_use");
    assert!(kept["message"].as_str().unwrap().starts_with("vms: "));
    for (answer, outcome, message) in [
        (Answer::Accepted, "accepted", "The machine does it now."),
        (
            Answer::Unsuitable("Too small.".into()),
            "unsuitable",
            "Too small.",
        ),
        (Answer::InUse("It runs.".into()), "in_use", "It runs."),
    ] {
        // No work of the cluster needs the other one, so only the machine says.
        let keep = json!({"bootId": id(77), "replaces": ["containers", "marker"], "runtimes": ["containers"]});
        let (reply, ()) = tokio::join!(send(Method::PUT, "runtimes", keep), async {
            let job = hub.collect(node).await.unwrap();
            let Request::ChooseRuntimes(choice) = job.request else {
                panic!("other than runtimes were chosen");
            };
            assert_eq!(
                (choice.boot_id, choice.runtimes),
                (id(77), vec!["containers".into()])
            );
            job.answer.send(answer).unwrap();
        });
        assert_eq!(reply.json()["outcome"], outcome);
        assert_eq!(reply.json()["message"], message);
    }

    // A look at the machine comes from the machine itself, and only the kind
    // that was asked.
    let look = |what: &str| {
        let path = format!("{path}/{what}");
        let server = &server;
        async move { server.send(Method::GET, &path, operator, None, None).await }
    };
    let none = look("services").await;
    none.assert_status(200);
    assert_eq!(none.json()["outcome"], "unsupported");
    let mut open = system.clone();
    open.actions = [
        "services",
        "log",
        "hardware",
        "network",
        "restart-service",
        "shut-down",
    ]
    .map(Into::into)
    .into();
    hub.record(node, open, time());
    for wrong in [
        "log?lines=0",
        "log?lines=501",
        "log?service=*.service",
        "log?boot=1",
    ] {
        look(wrong).await.code(ErrorCode::InvalidRequest);
    }
    let service = json!({
        "name": "canaveral-core.service", "description": "Canaveral", "state": "active",
        "startedAt": 5, "startId": "aa", "restartable": true,
    });
    let line = json!({"at": 5, "from": "canaveral-core.service", "level": 6, "text": "ready"});
    let hardware = json!({
        "model": "Example", "threads": 2, "memoryBytes": 1024, "spaceBytes": 100, "freeBytes": 40,
        "disks": [{"name": "sda", "bytes": 4096, "removable": false}],
        "networks": [{
            "name": "end0", "kind": "ether", "state": "routable", "addresses": ["192.0.2.7/24"],
            "gateways": [], "nameServers": [],
        }],
    });
    let network = json!({
        "settings": {
            "port": "52:54:00:12:34:56", "address": "192.0.2.7/24", "nameServers": ["192.0.2.1"],
        },
        "change": {"id": id(5), "state": "undone", "message": "It did not work."},
    });
    for (what, asked, answer, field, value) in [
        (
            "services",
            json!({"request": "services"}),
            json!({"answer": "services", "with": [service]}),
            "services",
            json!([service]),
        ),
        (
            "log?lines=7&service=canaveral-core.service",
            json!({"request": "log", "lines": 7, "service": "canaveral-core.service"}),
            json!({"answer": "log", "with": {"lines": [line]}}),
            "lines",
            json!([line]),
        ),
        (
            "hardware",
            json!({"request": "hardware"}),
            json!({"answer": "hardware", "with": hardware}),
            "hardware",
            hardware,
        ),
        (
            "network",
            json!({"request": "network"}),
            json!({"answer": "network", "with": network}),
            "network",
            network,
        ),
    ] {
        let (reply, ()) = tokio::join!(look(what), async {
            let job = hub.collect(node).await.unwrap();
            assert_eq!(serde_json::to_value(&job.request).unwrap(), asked);
            let answer: Answer = serde_json::from_value(answer).unwrap();
            assert!(answer.valid(&job.request));
            assert!(!answer.valid(&Request::Status {}));
            job.answer.send(answer).unwrap();
        });
        reply.assert_status(200);
        assert_eq!(reply.json()["outcome"], "answered");
        assert_eq!(reply.json()[field], value);
    }
    for (method, what, body, asked) in [
        (
            Method::PUT,
            "network",
            json!({"bootId": id(77), "settings": {
                "port": "52:54:00:12:34:56", "address": "192.0.2.8/24", "router": "192.0.2.1",
                "nameServers": ["192.0.2.1"],
            }}),
            "try_network",
        ),
        (
            Method::PUT,
            "network",
            json!({"bootId": id(77)}),
            "try_network",
        ),
        (
            Method::POST,
            "network/keep",
            json!({"changeId": id(5)}),
            "keep_network",
        ),
        (
            Method::POST,
            "restart-service",
            json!({"service": "canaveral-core.service", "startId": "aa"}),
            "restart_service",
        ),
        (Method::POST, "shut-down", boot.clone(), "shut_down"),
    ] {
        let (reply, ()) = tokio::join!(send(method, what, body.clone()), async {
            let job = hub.collect(node).await.unwrap();
            let mut heard = serde_json::to_value(&job.request).unwrap();
            assert_eq!(heard["request"], asked);
            heard
                .as_object_mut()
                .unwrap()
                .retain(|name, _| body.get(name).is_some());
            assert_eq!(heard, body);
            job.answer.send(Answer::Accepted).unwrap();
        });
        assert_eq!(reply.json()["outcome"], "accepted");
    }
    for settings in [
        json!({"port": "end0"}),
        json!({"port": "52:54:00:12:34:56", "router": "192.0.2.1"}),
        json!({"port": "52:54:00:12:34:56", "password": "example"}),
    ] {
        let wrong = json!({"bootId": id(77), "settings": settings});
        let reply = send(Method::PUT, "network", wrong).await;
        reply.code(ErrorCode::InvalidRequest);
    }
    let wrong = json!({"service": "canaveral-core.service; reboot"});
    send(Method::POST, "restart-service", wrong)
        .await
        .code(ErrorCode::InvalidRequest);

    // A silent machine keeps its last report, and is not asked.
    hub.record(node, system, time() - 120);
    let outdated = read().await.json();
    assert_eq!(outdated["state"], "outdated");
    assert_eq!(outdated["system"]["version"], "7");
    assert_eq!(ask("update", boot).await, "undelivered");
    server.stop().await;
}
