//! The daemon that the tests of the feature `daemon-integration` start, and
//! what they put in it. `CANAVERAL_CONSOLE_TEST_DAEMON` is its binary.

use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use canaveral_sdk::{
    CanaveralClient, Secret, Uuid,
    types::{
        Account, Id, OrganisationPut, SessionCreated, SessionPut, SessionPutDelivery, SetupRedeem,
        SetupRedeemNewAccount,
    },
};
use serde_json::Value;

const PASSWORD: &str = "Local Console integration fixture password";

/// A disposable control node on a loopback address, with its state in `work`.
/// Dropping it stops it.
pub(crate) struct Daemon {
    child: Child,
    output: Option<JoinHandle<()>>,
    recent: Arc<Mutex<VecDeque<String>>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(output) = self.output.take() {
            let _ = output.join();
        }
        if thread::panicking() {
            eprintln!("Recent daemon output:\n{}", self.diagnostics());
        }
    }
}

impl Daemon {
    pub(crate) fn start(work: &Path) -> (Self, SocketAddr) {
        Self::start_with(work, &[])
    }

    fn start_with(work: &Path, args: &[&str]) -> (Self, SocketAddr) {
        let binary = PathBuf::from(
            std::env::var_os("CANAVERAL_CONSOLE_TEST_DAEMON")
                .expect("daemon-integration requires CANAVERAL_CONSOLE_TEST_DAEMON"),
        );
        assert!(
            binary.is_absolute() && binary.is_file(),
            "expected an absolute path to the built canaverald"
        );
        fs::write(work.join("config.json"), "{}").unwrap();
        let child = Command::new(binary)
            .current_dir(work)
            .env_clear()
            // User-mode paths are computed before the explicit paths are applied.
            .env(
                "HOME",
                std::env::var_os("HOME").expect("the daemon requires HOME"),
            )
            .args([
                "--output=json",
                "serve",
                "--bind=127.0.0.1:0",
                "--config=config.json",
                "--state-dir=state",
                "--runtime-dir=run",
                "--control=true",
                "--host=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the test daemon");
        let mut daemon = Self {
            child,
            output: None,
            recent: Arc::default(),
        };
        let output = BufReader::new(daemon.child.stderr.take().unwrap());
        let recent = Arc::clone(&daemon.recent);
        let (ready, listener) = mpsc::channel();
        daemon.output = Some(thread::spawn(move || {
            let mut ready = Some(ready);
            for line in output.lines().map_while(Result::ok) {
                let mut recent = recent.lock().unwrap();
                if recent.len() == 12 {
                    recent.pop_front();
                }
                let record = serde_json::from_str::<Value>(&line).unwrap_or_default();
                recent.push_back(diagnostic(&record));
                let fields = &record["fields"];
                if fields["message"] == "control role listening" {
                    if let (Some(ready), Some(address)) = (
                        ready.take(),
                        fields["address"]
                            .as_str()
                            .and_then(|address| address.parse::<SocketAddr>().ok()),
                    ) {
                        let _ = ready.send(address);
                    }
                }
            }
        }));
        let address = listener
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|error| {
                panic!(
                    "test daemon did not report its listener ({error})\n{}",
                    daemon.diagnostics()
                );
            });
        assert!(address.ip().is_loopback());
        (daemon, address)
    }

    fn diagnostics(&self) -> String {
        self.recent
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// Only fixed messages and log levels can leave the pipe. Other messages
// and structured fields may contain credentials, including future fields.
fn diagnostic(record: &Value) -> String {
    if let Some(code) = record["code"].as_str() {
        let code = canaveral_sdk::ErrorCode::from(code);
        let code = match &code {
            canaveral_sdk::ErrorCode::Unknown(other) if other == "local_error" => "local_error",
            canaveral_sdk::ErrorCode::Unknown(other) if other == "network_error" => "network_error",
            canaveral_sdk::ErrorCode::Unknown(_) => "[unknown code]",
            known => known.as_str(),
        };
        return format!("EXIT {code}");
    }
    let level = match record["level"].as_str() {
        Some("ERROR") => "ERROR",
        Some("WARN") => "WARN",
        Some("INFO") => "INFO",
        Some("DEBUG") => "DEBUG",
        Some("TRACE") => "TRACE",
        _ => "OUTPUT",
    };
    let message = match record["fields"]["message"].as_str() {
        Some("control role listening") => "control role listening",
        Some("node enrolment listening") => "node enrolment listening",
        Some("could not write the operator setup credential file") => {
            "could not write the operator setup credential file"
        }
        Some("local mesh supervision stopped") => "local mesh supervision stopped",
        _ => "[message omitted]",
    };
    format!("{level} {message}")
}

/// Sets up an account with a one-time credential, and signs it in.
pub(crate) async fn set_up_account(
    client: &CanaveralClient,
    setup: &str,
    name: &str,
) -> (Id, Secret) {
    let account: Account = client
        .redeem_setup(SetupRedeem::SetupRedeemNewAccount(SetupRedeemNewAccount {
            token: setup.to_owned(),
            password: PASSWORD.into(),
            display_name: name.into(),
        }))
        .await
        .unwrap_or_else(|_| panic!("set up the fixture account"))
        .decode()
        .unwrap();
    let response: SessionCreated = client
        .sign_in(
            Uuid::new_v4(),
            SessionPut {
                account_id: account.id,
                password: PASSWORD.into(),
                delivery: SessionPutDelivery::Bearer,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("sign in the fixture account"))
        .decode()
        .unwrap();
    let SessionCreated::BearerSession(session) = response else {
        panic!("expected a bearer session for the fixture account");
    };
    (account.id, Secret::new(session.token))
}

pub(crate) async fn create_organisation(operator: &CanaveralClient, owner: Id, name: &str) -> Id {
    let id = Uuid::new_v4();
    operator
        .create_organisation(
            id,
            OrganisationPut {
                first_owner_id: owner,
                name: name.into(),
                setup: None,
            },
        )
        .await
        .expect("create the fixture organisation");
    id
}

/// A signed-in operator and a separate Console session on a private installation.
pub(crate) struct Installation {
    pub client: CanaveralClient,
    pub account: Id,
    pub connection: canaveral_console::api::Connection,
    runtime: tokio::runtime::Runtime,
    _daemon: Daemon,
    _work: tempfile::TempDir,
}

impl Installation {
    pub(crate) fn new() -> Self {
        Self::start(&[])
    }

    pub(crate) fn with_enrolment() -> Self {
        Self::start(&["--enrolment-bind=127.0.0.1:0"])
    }

    fn start(args: &[&str]) -> Self {
        use canaveral_console::api::{Connection, Settings};
        use canaveral_sdk::{ApiOrigin, ClientOptions, Credentials, stored::SessionStore};

        let work = super::private_folder();
        let (daemon, address) = Daemon::start_with(work.path(), args);
        let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
        let anonymous =
            CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous()))
                .unwrap();
        // Keep the HTTP connection tasks running while the UI test is idle.
        // The daemon can then close an idle socket before the next fixture call.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let setup = Secret::new(
            fs::read_to_string(work.path().join("state/operator-setup.token")).unwrap(),
        );
        let (account, token) = runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(30),
                set_up_account(&anonymous, setup.expose(), "Fixture operator"),
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "bootstrap the test installation ({error})\n{}",
                    daemon.diagnostics()
                )
            })
        });
        let session_file = work.path().join("session.json");
        SessionStore::new(session_file.clone())
            .save(&origin, token.expose())
            .unwrap();
        let client =
            anonymous.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());
        let connection = Connection::from_settings(Settings {
            api: Some(origin.to_string().into()),
            session_file: Some(session_file),
            ..Settings::default()
        });
        Self {
            client,
            account,
            connection,
            runtime,
            _daemon: daemon,
            _work: work,
        }
    }

    pub(crate) fn read<T>(&self, call: impl std::future::IntoFuture<Output = T>) -> T {
        self.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(30), call.into_future())
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the fixture SDK call timed out\n{}",
                        self._daemon.diagnostics()
                    )
                })
        })
    }

    pub(crate) fn cli(&self) -> Command {
        let daemon = PathBuf::from(
            std::env::var_os("CANAVERAL_CONSOLE_TEST_DAEMON")
                .expect("daemon-integration requires CANAVERAL_CONSOLE_TEST_DAEMON"),
        );
        let mut cli = Command::new(daemon.with_file_name("canaveral"));
        cli.args(["--output", "json", "--api"])
            .arg(self.client.origin().to_string())
            .arg("--session-file")
            .arg(self._work.path().join("session.json"));
        cli
    }

    pub(crate) fn organisation(&self) -> Id {
        self.read(create_organisation(
            &self.client,
            self.account,
            "Fixture organisation",
        ))
    }

    pub(crate) fn project(&self, organisation: Id) -> Id {
        let project = Uuid::new_v4();
        self.read(self.client.create_project(
            organisation,
            project,
            canaveral_sdk::types::ProjectPut {
                first_owner_id: Uuid::new_v4(),
                name: "Fixture project".into(),
            },
        ))
        .expect("create the fixture project");
        project
    }

    pub(crate) fn service(&self, organisation: Id, project: Id) -> Id {
        let id = Uuid::new_v4();
        self.read(self.client.create_service(
            organisation,
            project,
            id,
            canaveral_sdk::types::ServiceWrite {
                manager: None,
                spec: serde_json::from_value(service_spec()).unwrap(),
            },
        ))
        .expect("create the fixture service");
        id
    }
}

/// Advances polling timers without making the daemon wait for a polling interval.
pub(crate) fn next_poll(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(20));
    super::settle(cx);
}

pub(crate) fn shows(
    cx: &mut gpui_kit::TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    expected: &str,
) {
    let tree = super::spoken(cx, window);
    assert!(tree.contains(expected), "missing {expected:?} in {tree}");
}

pub(crate) fn service_spec() -> Value {
    serde_json::json!({
        "name": "fixture-web", "schemaVersion": 1,
        "workload": { "kind": "service", "config": {
            "architecture": "aarch64", "replicas": 1,
            "containers": [{
                "name": "web", "image": { "id": "00000000-0000-4000-8000-000000000001" },
                "resources": { "cpuMillicores": 250, "memoryBytes": 268_435_456, "diskBytes": 0, "gpuMemoryBytes": 0 },
                "ports": [{ "name": "http", "port": 8080 }],
                "restartPolicy": "always", "volumes": [], "secrets": []
            }]
        }}
    })
}

/// Waits until nothing on the screen carries `name` any more, except a message about it.
pub(crate) fn leaves(
    cx: &mut gpui_kit::TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    name: &str,
) {
    wait_for_screen(cx, &format!("that {name} is gone"), |cx| {
        !super::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role != "Status" && node.name.contains(name))
    });
}

/// Lets the screen's polling update a rendered condition without a manual reload.
pub(crate) fn wait_for_screen(
    cx: &mut gpui_kit::TestAppContext,
    expected: &str,
    mut ready: impl FnMut(&mut gpui_kit::TestAppContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready(cx) {
        assert!(Instant::now() < deadline, "screen did not show {expected}");
        next_poll(cx);
    }
}
