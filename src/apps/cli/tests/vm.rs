//! `canaveral vm` as a person runs it: the real program, a stand-in for ssh
//! and scp that runs the proxy command as they do, and an API that accepts
//! or refuses.
#![cfg(unix)]

use axum::{
    Router,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use canaveral_sdk::{ApiOrigin, CredentialKind, generate_credential, stored::SessionStore};
use serde_json::{Value, json};
use std::{
    os::unix::fs::PermissionsExt,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{io::AsyncWriteExt, net::TcpListener, process::Command, time::timeout};

const LIMIT: Duration = Duration::from_secs(20);
const ORGANISATION: &str = "00000000-0000-0000-0000-000000000001";
const PROJECT: &str = "00000000-0000-0000-0000-000000000002";
const VM: &str = "00000000-0000-0000-0000-000000000003";
/// Prints its arguments, and what the proxy command makes of "hello".
const STAND_IN: &str = r#"#!/bin/sh
printf '%s\n' "$(basename "$0")" "$@"
for argument in "$@"; do
  case $argument in ProxyCommand=*) proxy=${argument#ProxyCommand=} ;; esac
done
printf hello | /bin/sh -c "exec $(printf %s "$proxy" | /usr/bin/sed 's/%%/%/g')" || exit 255
"#;

#[derive(Clone, Default)]
struct Api {
    refusal: Arc<Mutex<Option<(u16, &'static str)>>>,
    /// The virtual machine of each connection.
    seen: Arc<Mutex<Vec<String>>>,
    /// Whether the machine closes the connection first.
    hangs_up: Arc<AtomicBool>,
}

async fn connect(
    State(api): State<Api>,
    Path((_, _, vm)): Path<(String, String, String)>,
    upgrade: WebSocketUpgrade,
) -> Response {
    api.seen.lock().unwrap().push(vm);
    if let Some((status, code)) = *api.refusal.lock().unwrap() {
        let body = json!({"type": "about:blank", "title": code, "status": status, "code": code});
        let kind = [(header::CONTENT_TYPE, "application/problem+json")];
        let status = StatusCode::from_u16(status).unwrap();
        return (status, kind, body.to_string()).into_response();
    }
    let upgrade = upgrade.protocols(["canaveral.connect.v1"]);
    if api.hangs_up.load(Ordering::Relaxed) {
        upgrade.on_upgrade(hang_up)
    } else {
        upgrade.on_upgrade(echo)
    }
}

/// The machine says one thing and closes. The API passes that on, and waits
/// for the other side.
async fn hang_up(mut socket: WebSocket) {
    let event = |kind| Message::Text(json!({ "type": kind }).to_string().into());
    socket.send(event("open")).await.unwrap();
    let last = Message::Binary("goodbye".into());
    socket.send(last).await.unwrap();
    socket.send(event("half_close")).await.unwrap();
    while let Some(Ok(_)) = socket.recv().await {}
}

/// The machine sends back what it gets, and ends when the other side does.
async fn echo(mut socket: WebSocket) {
    let event = |event: Value| Message::Text(event.to_string().into());
    socket.send(event(json!({"type": "open"}))).await.unwrap();
    let credit = json!({"type": "credit", "bytes": 1000});
    socket.send(event(credit)).await.unwrap();
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Message::Binary(_) => socket.send(message).await.unwrap(),
            Message::Text(text) if text.contains("half_close") => {
                for kind in ["half_close", "close"] {
                    socket.send(event(json!({"type": kind}))).await.unwrap();
                }
                return;
            }
            _ => {}
        }
    }
}

/// One case at a time. A program that is being written cannot start, and a
/// child of another case would hold it open for a moment.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    _alone: tokio::sync::MutexGuard<'static, ()>,
    api: Api,
    origin: String,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn start(names: &[&str]) -> Self {
        let alone = ALONE.lock().await;
        let api = Api::default();
        let vms: Vec<_> = names
            .iter()
            .map(|name| json!({"id": VM, "spec": {"name": name}}))
            .collect();
        let base = "/api/v1/organisations/{o}/projects/{p}/vms";
        let routes = Router::new()
            .route(
                base,
                get(move || async move { axum::Json(json!({"items": vms, "nextCursor": null})) }),
            )
            .route(&format!("{base}/{{vm}}/ssh"), get(connect))
            .with_state(api.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        // A place that needs quoting in the options and in the shell.
        let directory = tempfile::Builder::new()
            .prefix("a 100%'s ")
            .tempdir()
            .unwrap();
        SessionStore::new(directory.path().join("session.json"))
            .save(
                &ApiOrigin::new(origin.parse().unwrap()).unwrap(),
                generate_credential(CredentialKind::Session)
                    .unwrap()
                    .expose(),
            )
            .unwrap();
        for name in ["ssh", "scp"] {
            let path = directory.path().join(name);
            std::fs::write(&path, STAND_IN).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let program = directory.path().join("canaveral");
        std::fs::copy(env!("CARGO_BIN_EXE_canaveral"), program).unwrap();
        Self {
            _alone: alone,
            api,
            origin,
            directory,
        }
    }

    /// The exit code, the output and the problem of `vm` with `args`.
    async fn run(&self, path: &str, args: &[&str]) -> (i32, String, String) {
        let mut child = Command::new(self.directory.path().join("canaveral"))
            .env_clear()
            .env("PATH", path)
            .args(["--output", "json", "--api", &self.origin, "--session-file"])
            .arg(self.directory.path().join("session.json"))
            .args(["vm", "--organisation", ORGANISATION, "--project", PROJECT])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Like a terminal, it stays open.
        let mut stdin = child.stdin.take().unwrap();
        stdin.flush().await.unwrap();
        let output = timeout(LIMIT, child.wait_with_output()).await;
        let output = output.expect("the command ends").unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let code = output.status.code().unwrap();
        (code, text(output.stdout), text(output.stderr))
    }

    fn stand_ins(&self) -> String {
        format!("{}:/usr/bin:/bin", self.directory.path().display())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ssh_and_scp_reach_the_machine_through_the_api() {
    let fixture = Fixture::start(&["other", "web"]).await;
    let path = fixture.stand_ins();
    let (code, output, problem) = fixture
        .run(&path, &["ssh", "web", "-u", "me", "ls", "-l", "/srv"])
        .await;
    assert_eq!((code, problem.as_str()), (0, ""));
    let words: Vec<_> = output.lines().collect();
    assert_eq!(words[0], "ssh");
    assert!(words.contains(&"User=me"), "{output}");
    assert!(words.contains(&"StrictHostKeyChecking=accept-new"));
    assert!(
        words
            .iter()
            .any(|word| word.starts_with("UserKnownHostsFile=\"") && word.ends_with("known_vms\""))
    );
    assert_eq!(
        words[words.len() - 6..],
        ["--", VM, "ls", "-l", "/srv", "hello"]
    );

    let copy = ["copy", VM, "-r", "-i", "key", "site", ":/srv/web site"];
    let (code, output, problem) = fixture.run(&path, &copy).await;
    assert_eq!((code, problem.as_str()), (0, ""));
    let words: Vec<_> = output.lines().collect();
    assert_eq!(words[0], "scp");
    assert_eq!(
        words[words.len() - 6..],
        [
            "-i",
            "key",
            "-r",
            "./site",
            &format!("{VM}:/srv/web site"),
            "hello"
        ]
    );
    assert_eq!(*fixture.api.seen.lock().unwrap(), [VM, VM]);
}

/// It restarts, or its SSH server is full. ssh keeps its side open until this
/// program ends.
#[tokio::test(flavor = "multi_thread")]
async fn the_connection_ends_when_the_machine_closes_it() {
    let fixture = Fixture::start(&["web"]).await;
    fixture.api.hangs_up.store(true, Ordering::Relaxed);
    let ended = fixture.run("/nowhere", &["stream", VM]).await;
    assert_eq!(ended, (0, "goodbye".into(), String::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_cannot_be_reached_says_why() {
    let fixture = Fixture::start(&["web", "same", "same"]).await;
    let path = fixture.stand_ins();
    for (path, args, expected) in [
        (path.as_str(), &["ssh", "none"][..], "no virtual machine"),
        (&path, &["ssh", "same"], "several virtual machines"),
        (&path, &["copy", "web", "a", "b"], "with a colon"),
        ("/nowhere", &["ssh", "web"], "OpenSSH"),
    ] {
        let (code, output, problem) = fixture.run(path, args).await;
        assert_eq!((code, output.as_str()), (2, ""), "{args:?}: {problem}");
        assert!(problem.contains(expected), "{args:?}: {problem}");
    }
    assert!(fixture.api.seen.lock().unwrap().is_empty());

    *fixture.api.refusal.lock().unwrap() = Some((403, "forbidden"));
    let (code, _, problem) = fixture.run(&path, &["ssh", "web"]).await;
    // The proxy command says it, and ssh ends with its own code.
    assert_eq!(code, 255, "{problem}");
    assert!(problem.contains("forbidden"), "{problem}");
}
