//! The daemon that the tests of the feature `daemon-integration` start, and
//! what they put in it.

mod process;

pub use process::*;

use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use canaveral_sdk::{types::Id, CanaveralClient, Secret, Uuid};
use serde_json::Value;

/// A signed-in operator and a separate Console session on a private installation.
pub struct Installation {
    pub client: CanaveralClient,
    pub account: Id,
    pub connection: canaveral_console::api::Connection,
    runtime: tokio::runtime::Runtime,
    _daemon: Daemon,
    _work: tempfile::TempDir,
}

impl Installation {
    pub fn new() -> Self {
        Self::start(&[])
    }

    pub fn with_enrolment() -> Self {
        Self::start(&["--enrolment-bind=127.0.0.1:0"])
    }

    fn start(args: &[&str]) -> Self {
        use canaveral_console::api::{Connection, Settings};
        use canaveral_sdk::{stored::SessionStore, ApiOrigin, ClientOptions, Credentials};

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

    pub fn read<T>(&self, call: impl std::future::IntoFuture<Output = T>) -> T {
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

    pub fn cli(&self) -> Command {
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

    pub fn organisation(&self) -> Id {
        self.read(create_organisation(
            &self.client,
            self.account,
            "Fixture organisation",
        ))
    }

    pub fn project(&self, organisation: Id) -> Id {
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

    pub fn service(&self, organisation: Id, project: Id) -> Id {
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
pub fn next_poll(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(20));
    super::settle(cx);
}

pub fn shows(cx: &mut gpui_kit::TestAppContext, window: gpui_kit::AnyWindowHandle, expected: &str) {
    let tree = super::spoken(cx, window);
    assert!(tree.contains(expected), "missing {expected:?} in {tree}");
}

pub fn service_spec() -> Value {
    serde_json::json!({
        "name": "fixture-web", "schemaVersion": 1,
        "workload": { "kind": "service", "config": {
            "architecture": "aarch64", "replicas": 1,
            "containers": [{
                "name": "web", "image": { "id": "00000000-0000-4000-8000-000000000001" },
                "resources": { "cpuMillicores": 250, "memoryBytes": 268435456, "diskBytes": 0, "gpuMemoryBytes": 0 },
                "ports": [{ "name": "http", "port": 8080 }],
                "restartPolicy": "always", "volumes": [], "secrets": []
            }]
        }}
    })
}

/// Waits until nothing on the screen carries `name` any more, except a message about it.
pub fn leaves(cx: &mut gpui_kit::TestAppContext, window: gpui_kit::AnyWindowHandle, name: &str) {
    wait_for_screen(cx, &format!("that {name} is gone"), |cx| {
        !super::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role != "Status" && node.name.contains(name))
    });
}

/// Lets the screen's polling update a rendered condition without a manual reload.
pub fn wait_for_screen(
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
