//! `canaveral connect` as a person runs it: the real program, a local
//! connection through it, and an API that accepts or refuses.

use axum::{
    Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use canaveral_sdk::{ApiOrigin, CredentialKind, generate_credential, stored::SessionStore};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(20);
const ORGANISATION: &str = "00000000-0000-0000-0000-000000000001";
const PROJECT: &str = "00000000-0000-0000-0000-000000000002";
const SERVICE: &str = "00000000-0000-0000-0000-000000000003";

#[derive(Clone, Default)]
struct Api {
    /// What the person may look up. Nothing for a member, who is only shown
    /// apps.
    services: Arc<Mutex<Option<Vec<Value>>>>,
    /// Refuses connections with this status and code.
    refusal: Arc<Mutex<Option<(u16, &'static str)>>>,
    /// The Authorization header and port name of each connection.
    seen: Arc<Mutex<Vec<(String, String)>>>,
    reject_existing_device: Arc<Mutex<bool>>,
    device_limit_reached: Arc<Mutex<bool>>,
    device_binds: Arc<Mutex<Vec<(String, bool)>>>,
}

/// A service with these ports, as the API describes it.
fn service(name: &str, ports: Value) -> Value {
    json!({
        "id": SERVICE, "conditions": [], "drift": null, "generation": 1,
        "managedBy": {"kind": "direct"}, "observed": [], "state": "desired", "version": 1,
        "project": {"organisationId": ORGANISATION, "projectId": PROJECT},
        "spec": {"name": name, "schemaVersion": 1, "workload": {"kind": "service", "config": {
            "architecture": "aarch64", "replicas": 1, "containers": [{
                "name": "web", "image": {"id": "00000000-0000-0000-0000-000000000004"},
                "ports": ports, "healthCheck": null, "restartPolicy": "never",
                "secrets": [], "volumes": [], "resources": {
                    "cpuMillicores": 100, "memoryBytes": 0, "diskBytes": 0, "gpuMemoryBytes": 0,
                },
            }],
        }}},
    })
}

fn problem(status: u16, code: &str) -> Response {
    let title = if code == "client_device_limit" {
        "Remove a device first"
    } else {
        code
    };
    let body = json!({"type": "about:blank", "title": title, "status": status, "code": code});
    let kind = [(header::CONTENT_TYPE, "application/problem+json")];
    (
        StatusCode::from_u16(status).unwrap(),
        kind,
        body.to_string(),
    )
        .into_response()
}

async fn connect(
    State(api): State<Api>,
    axum::extract::Path(path): axum::extract::Path<(String, String, String, String)>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let authorization = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
    let protocol = if authorization.starts_with("Bearer ") {
        assert!(headers.contains_key("canaveral-client-device"));
        "canaveral.connect.device.v1"
    } else {
        assert!(!headers.contains_key("canaveral-client-device"));
        "canaveral.connect.v1"
    };
    api.seen.lock().unwrap().push((authorization, path.3));
    if let Some((status, code)) = *api.refusal.lock().unwrap() {
        return problem(status, code);
    }
    upgrade.protocols([protocol]).on_upgrade(echo)
}

/// The service sends back what it gets.
async fn echo(mut socket: WebSocket) {
    for event in [
        json!({"type": "open"}),
        json!({"type": "credit", "bytes": 1000}),
    ] {
        socket
            .send(Message::Text(event.to_string().into()))
            .await
            .unwrap();
    }
    while let Some(Ok(message)) = socket.recv().await {
        if let Message::Binary(_) = message {
            socket.send(message).await.unwrap();
        }
    }
}

struct Fixture {
    api: Api,
    origin: String,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn start(services: Vec<Value>) -> Self {
        let api = Api::default();
        *api.services.lock().unwrap() = Some(services);
        let base = "/api/v1/organisations/{o}/projects/{p}/services";
        let named = |id: &'static str, name: &'static str| {
            get(move |headers: HeaderMap| async move {
                let authorization = headers[header::AUTHORIZATION].to_str().unwrap();
                if authorization.starts_with("ProjectKey ") {
                    return problem(403, "forbidden");
                }
                let items = json!([{"id": id, "name": name}]);
                axum::Json(json!({"items": items, "nextCursor": null})).into_response()
            })
        };
        let one = |id: &'static str, name: &'static str| {
            get(move || async move { axum::Json(json!({"id": id, "name": name})) })
        };
        let routes = Router::new()
            .route("/api/v1/me", get(|| async { axum::Json(json!({
                "account": {"id": SERVICE, "displayName": "Member", "createdAt": 1, "operator": false, "version": 1},
                "memberships": []
            })) }))
            .route("/api/v1/me/devices/{device}", axum::routing::put(
                |State(api): State<Api>, axum::Json(body): axum::Json<Value>| async move {
                    let name = body["name"].as_str().unwrap().to_owned();
                    let new = body["newRegistration"].as_bool().unwrap();
                    api.device_binds.lock().unwrap().push((name, new));
                    if new && *api.device_limit_reached.lock().unwrap() {
                        return problem(409, "client_device_limit");
                    }
                    if !new && *api.reject_existing_device.lock().unwrap() {
                        return problem(401, "client_device_revoked");
                    }
                    StatusCode::NO_CONTENT.into_response()
                },
            ))
            .route("/api/v1/organisations", named(ORGANISATION, "acme"))
            .route(
                &format!("/api/v1/organisations/{ORGANISATION}/projects"),
                named(PROJECT, "shop"),
            )
            .route(
                &format!("/api/v1/organisations/{ORGANISATION}"),
                one(ORGANISATION, "acme"),
            )
            .route(
                &format!("/api/v1/organisations/{ORGANISATION}/projects/{PROJECT}"),
                one(PROJECT, "shop"),
            )
            .route(
                base,
                get(|State(api): State<Api>, headers: HeaderMap| async move {
                    let authorization = headers[header::AUTHORIZATION].to_str().unwrap();
                    let services = api.services.lock().unwrap().clone();
                    let Some(services) =
                        services.filter(|_| !authorization.starts_with("ProjectKey "))
                    else {
                        return problem(403, "forbidden");
                    };
                    axum::Json(json!({"items": services, "nextCursor": null})).into_response()
                }),
            )
            // A key without project:read, and a member, are told that there is
            // nothing.
            .route(
                &format!("{base}/{{s}}"),
                get(|| async { problem(404, "not_found") }),
            )
            .route(
                &format!("{base}/{{s}}/ports/{{port}}/connect"),
                get(connect),
            )
            .with_state(api.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        SessionStore::new(directory.path().join("session.json"))
            .save(
                &ApiOrigin::new(origin.parse().unwrap()).unwrap(),
                generate_credential(CredentialKind::Session)
                    .unwrap()
                    .expose(),
            )
            .unwrap();
        Self {
            api,
            origin,
            directory,
        }
    }

    fn refuse(&self, refusal: Option<(u16, &'static str)>) {
        *self.api.refusal.lock().unwrap() = refusal;
    }

    fn run(&self, args: &[&str]) -> Child {
        self.run_in([ORGANISATION, PROJECT], args)
    }

    fn run_in(&self, place: [&str; 2], args: &[&str]) -> Child {
        self.run_as("json", place, args)
    }

    fn run_as(&self, output: &str, place: [&str; 2], args: &[&str]) -> Child {
        let [organisation, project] = place;
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .env_clear()
            .args(["--output", output, "--api", &self.origin, "--session-file"])
            .arg(self.directory.path().join("session.json"))
            .args([
                "connect",
                "--organisation",
                organisation,
                "--project",
                project,
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// The exit code and the problem of a command that has to fail.
    async fn failure(&self, args: &[&str]) -> (i32, Value) {
        Self::problem(self.run(args)).await
    }

    async fn problem(child: Child) -> (i32, Value) {
        let output = timeout(LIMIT, child.wait_with_output()).await;
        let output = output.expect("the command ends").unwrap();
        assert!(output.stdout.is_empty());
        let problem = serde_json::from_slice(&output.stderr).unwrap();
        (output.status.code().unwrap(), problem)
    }

    fn key_file(&self) -> (PathBuf, String) {
        let key = generate_credential(CredentialKind::ProjectKey).unwrap();
        let path = self.directory.path().join("key");
        std::fs::write(&path, key.expose()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        (path, format!("ProjectKey {}", key.expose()))
    }
}

/// The address that the command printed.
async fn address(child: &mut Child) -> String {
    let mut line = String::new();
    let mut stdout = BufReader::new(child.stdout.as_mut().unwrap());
    timeout(LIMIT, stdout.read_line(&mut line))
        .await
        .expect("the command prints its address")
        .unwrap();
    let printed: Value = serde_json::from_str(&line).unwrap();
    let address = printed["address"].as_str().unwrap();
    assert_eq!(printed["url"], format!("http://{address}"));
    address.to_owned()
}

async fn echoes(address: &str) {
    let mut local = TcpStream::connect(address).await.unwrap();
    local.write_all(b"hello").await.unwrap();
    let mut answer = [0; 5];
    timeout(LIMIT, local.read_exact(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&answer, b"hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_reaches_the_open_port_until_access_ends() {
    let ports =
        json!([{"name": "admin", "port": 9000}, {"name": "http", "port": 80, "clients": true}]);
    let fixture = Fixture::start(vec![service("web", ports)]).await;
    let mut child = fixture.run(&["web"]);
    let address = address(&mut child).await;
    assert!(address.starts_with("127.0.0.1:"), "{address}");
    echoes(&address).await;
    echoes(&address).await;
    let ports: Vec<_> = {
        let seen = fixture.api.seen.lock().unwrap();
        seen.iter().map(|(_, port)| port.clone()).collect()
    };
    // The check at the start and the two connections.
    assert_eq!(ports, ["http", "http", "http"]);

    fixture.refuse(Some((403, "forbidden")));
    let _refused = TcpStream::connect(&address).await.unwrap();
    let output = timeout(LIMIT, child.wait_with_output()).await;
    let output = output.expect("the command ends").unwrap();
    assert_eq!(output.status.code(), Some(3));
    let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(problem["code"], "forbidden");
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_says_which_service_or_port_it_needs() {
    let open = |name: &str| json!({"name": name, "port": 80, "clients": true});
    let closed = json!([{"name": "http", "port": 80, "clients": false}]);
    let fixture = Fixture::start(vec![
        service("closed", closed),
        service("two", json!([open("http"), open("admin")])),
        service("same", json!([open("http")])),
        service("same", json!([open("http")])),
    ])
    .await;
    for (args, expected) in [
        (&["none"][..], "no service with that name"),
        (&["same"], "several services have that name"),
        (&["closed"], "\"clients\": true"),
        (&["closed"], "under clients in its stack file"),
        (&["two"], "several ports"),
        (&["two", "https"], "no port with that name"),
    ] {
        let (code, problem) = fixture.failure(args).await;
        assert_eq!(code, 2, "{args:?}: {problem}");
        let title = problem["title"].as_str().unwrap();
        assert!(title.contains(expected), "{args:?}: {title}");
    }
    assert!(fixture.api.seen.lock().unwrap().is_empty());

    // The port is there, but the API does not let this person use it.
    fixture.refuse(Some((403, "client_port_closed")));
    let (code, problem) = fixture.failure(&["closed", "http"]).await;
    assert_eq!((code, &problem["code"]), (3, &json!("client_port_closed")));
}

/// A member may use a service that is shown to them and look none up.
#[tokio::test(flavor = "multi_thread")]
async fn connect_reaches_an_app_that_is_shown_to_a_member() {
    let fixture = Fixture::start(Vec::new()).await;
    *fixture.api.services.lock().unwrap() = None;
    for args in [["web", "http"].as_slice(), &["web"], &[SERVICE]] {
        let (code, problem) = fixture.failure(args).await;
        let title = problem["title"].as_str().unwrap();
        assert_eq!(code, 2, "{args:?}: {title}");
        assert!(title.contains("canaveral app list"), "{args:?}: {title}");
    }
    assert!(fixture.api.seen.lock().unwrap().is_empty());
    let mut child = fixture.run(&[SERVICE, "http"]);
    echoes(&address(&mut child).await).await;

    // It is no longer shown to them.
    fixture.refuse(Some((404, "not_found")));
    let (code, problem) = fixture.failure(&[SERVICE, "http"]).await;
    assert_eq!((code, &problem["code"]), (4, &json!("not_found")));
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_works_with_a_key_that_may_only_connect() {
    let fixture = Fixture::start(Vec::new()).await;
    let (file, authorization) = fixture.key_file();
    let file = file.to_str().unwrap();
    // It may not look anything up, so it needs the ID and the port's name.
    for args in [["web", "http"].as_slice(), &[SERVICE]] {
        let (code, problem) = fixture
            .failure(&[args, &["--key-file", file]].concat())
            .await;
        let title = problem["title"].as_str().unwrap();
        assert_eq!(code, 2, "{args:?}: {title}");
        assert!(title.contains("give the service's ID"), "{args:?}: {title}");
    }
    // No copy runs yet, which does not end the command.
    fixture.refuse(Some((503, "client_no_healthy_copy")));
    let mut child = fixture.run(&[SERVICE, "http", "--key-file", file]);
    let address = address(&mut child).await;
    let mut line = String::new();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    timeout(LIMIT, stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let waiting: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(waiting["event"], "waiting");
    assert_eq!(waiting["problem"]["code"], "client_no_healthy_copy");

    fixture.refuse(None);
    echoes(&address).await;
    line.clear();
    timeout(LIMIT, stderr.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"event": "connected"})
    );
    let seen = fixture.api.seen.lock().unwrap();
    assert!(
        seen.iter()
            .all(|(used, port)| *used == authorization && port == "http")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_takes_the_names_of_the_organisation_and_the_project() {
    let open = json!([{"name": "http", "port": 80, "clients": true}]);
    let fixture = Fixture::start(vec![service("web", open)]).await;
    let mut child = fixture.run_in(["acme", "shop"], &["web"]);
    echoes(&address(&mut child).await).await;

    // A person reads which project it is, unless they gave its ID.
    for (place, said) in [
        (
            ["acme", "shop"],
            "of web in project shop of organisation acme. ",
        ),
        ([ORGANISATION, PROJECT], "of web. "),
    ] {
        let mut child = fixture.run_as("text", place, &["web"]);
        let mut line = String::new();
        let mut stdout = BufReader::new(child.stdout.as_mut().unwrap());
        let read = timeout(LIMIT, stdout.read_line(&mut line)).await;
        read.expect("the command says it").unwrap();
        assert!(line.contains(said), "{line}");
    }

    // A key may not look a name up, but the person who has it may.
    let (file, authorization) = fixture.key_file();
    let with_key = [SERVICE, "http", "--key-file", file.to_str().unwrap()];
    let mut child = fixture.run_in(["acme", "shop"], &with_key);
    echoes(&address(&mut child).await).await;
    let last = fixture.api.seen.lock().unwrap().last().cloned();
    assert_eq!(last.unwrap(), (authorization, "http".to_owned()));

    // Without a sign-in only the IDs are left.
    std::fs::remove_file(fixture.directory.path().join("session.json")).unwrap();
    let (code, problem) = Fixture::problem(fixture.run_in(["acme", "shop"], &with_key)).await;
    let title = problem["title"].as_str().unwrap();
    assert_eq!(code, 2, "{title}");
    assert!(title.contains("needs the IDs"), "{title}");
    echoes(&address(&mut fixture.run(&with_key)).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_reenrols_once_when_a_saved_device_was_removed() {
    let ports = json!([{"name": "http", "port": 80, "clients": true}]);
    let fixture = Fixture::start(vec![service("web", ports)]).await;
    let mut first = fixture.run(&["web", "--device-name", "First computer"]);
    let _ = address(&mut first).await;
    first.kill().await.unwrap();

    *fixture.api.reject_existing_device.lock().unwrap() = true;
    let mut second = fixture.run(&["web", "--device-name", "Renamed computer"]);
    let port = address(&mut second).await;
    echoes(&port).await;
    assert_eq!(
        *fixture.api.device_binds.lock().unwrap(),
        [
            ("First computer".into(), true),
            ("Renamed computer".into(), false),
            ("Renamed computer".into(), true),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_explains_the_client_device_limit() {
    let ports = json!([{"name": "http", "port": 80, "clients": true}]);
    let fixture = Fixture::start(vec![service("web", ports)]).await;
    *fixture.api.device_limit_reached.lock().unwrap() = true;
    let (exit, problem) = fixture.failure(&["web"]).await;
    assert_eq!(exit, 5);
    assert_eq!(problem["code"], "client_device_limit");
    assert_eq!(problem["title"], "Remove a device first");
}
