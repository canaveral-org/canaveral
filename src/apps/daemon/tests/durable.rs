#![cfg(unix)]

use canaveral_domain::{
    Actor, Applied, Command as StoreCommand, CommandV2, CredentialKind, Mutation, Query, QueryKind,
    SetupGrant, Store, View,
};
use canaveral_store::{OpenOptions, SqliteStore};
use canaverald::control_features::OrdinaryRenewal;
mod common;
#[cfg(target_os = "linux")]
#[path = "durable/microvm_host.rs"]
mod microvm_host;
#[path = "durable/secrets.rs"]
mod secrets;
#[cfg(target_os = "macos")]
#[path = "durable/simulator_host.rs"]
mod simulator_host;
#[path = "durable/state_backup.rs"]
mod state_backup;
#[path = "durable/upgrade.rs"]
mod upgrade;
#[path = "durable/voter_ports.rs"]
mod voter_ports;

use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{
    io::Write,
    net::SocketAddr,
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_canaverald");
const PASSWORD: &str = "local durable fixture password";
const TIMEOUT: Duration = Duration::from_secs(30);

struct WorkingDirectory {
    root: tempfile::TempDir,
    config: PathBuf,
    password: PathBuf,
    session: PathBuf,
}

impl WorkingDirectory {
    /// The names in the runtime directory of a running daemon, once it has
    /// written its status report. A start removes the old report, and each
    /// write goes through an unfinished one, which can be there at any moment.
    async fn settled_runtime_files(&self) -> std::collections::BTreeSet<String> {
        timeout(TIMEOUT, async {
            loop {
                let names: std::collections::BTreeSet<_> =
                    std::fs::read_dir(self.path().join("run"))
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                        .filter(|name| !name.starts_with(".canaveral-report-"))
                        .collect();
                if names.contains("status.json") {
                    return names;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the daemon wrote no status report")
    }

    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.json");
        std::fs::write(&config, b"{}").unwrap();
        let password = root.path().join("password");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&password)
            .unwrap()
            .write_all(PASSWORD.as_bytes())
            .unwrap();
        let session = root.path().join("session.json");
        Self {
            root,
            config,
            password,
            session,
        }
    }

    fn status_command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(["--output", "json", "status", "--local", "--config"])
            .arg(&self.config)
            .arg("--state-dir")
            .arg(self.path().join("state"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn local_status(&self) -> Value {
        self.read_status(
            self.status_command()
                .args(["--system", "--runtime-dir"])
                .arg(self.path().join("run")),
        )
        .await
    }

    async fn read_status(&self, command: &mut Command) -> Value {
        let output = command.output().await.unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn managed_serve(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(["serve", "--system", "--config"])
            .arg(&self.config)
            .arg("--state-dir")
            .arg(self.path().join("state"))
            .arg("--runtime-dir")
            .arg(self.path().join("run"))
            .kill_on_drop(true);
        command
    }

    async fn stage_managed_join(&self) {
        let report = self.path().join("run/status.json");
        let before = std::fs::read(&report).ok();
        let output = timeout(TIMEOUT, self.managed_serve().arg("--stage-join").output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!self.path().join("state/store").exists());
        assert_eq!(std::fs::read(report).ok(), before);
    }

    fn path(&self) -> &Path {
        self.root.path()
    }
}

/// What a command that must succeed printed.
fn cli_value(args: &[&str], output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "CLI command {} failed with {}\nstderr: {}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Daemon {
    process: Child,
    address: SocketAddr,
    enrolment: Option<SocketAddr>,
    stdout: Lines<BufReader<ChildStdout>>,
    /// The daemon's log lines after startup, returned when it exits.
    logs: tokio::task::JoinHandle<Vec<String>>,
}

fn replication_address() -> SocketAddr {
    let [listener] = voter_ports::reserve();
    listener.local_addr().unwrap()
}

impl Daemon {
    fn replicated_command(work: &WorkingDirectory, port: u16) -> Command {
        let mut command = Self::command(work, port);
        command.args(["--replication-bind", &replication_address().to_string()]);
        command
    }
    fn command(work: &WorkingDirectory, port: u16) -> Command {
        let mut command = Self::base_command(work, port);
        command.arg("--runtime-dir").arg(work.path().join("run"));
        command
    }

    fn base_command(work: &WorkingDirectory, port: u16) -> Command {
        Self::base_command_with_host(work, port, "false")
    }

    fn base_command_with_host(work: &WorkingDirectory, port: u16, host: &str) -> Command {
        let mut command = Command::new(BIN);
        command
            .args([
                "--output",
                "json",
                "serve",
                "--bind",
                &format!("127.0.0.1:{port}"),
                "--config",
            ])
            .arg(&work.config)
            .arg("--state-dir")
            .arg(work.path().join("state"))
            .args(["--control", "true", "--host", host])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    async fn start(work: &WorkingDirectory, port: u16) -> Self {
        let process = Self::command(work, port).spawn().unwrap();
        Self::from_child(process).await
    }

    async fn from_child(mut process: Child) -> Self {
        let mut messages = BufReader::new(process.stderr.take().unwrap()).lines();
        let mut enrolment = None;
        let mut failure = String::new();
        let address = timeout(TIMEOUT, async {
            while let Some(line) = messages.next_line().await.unwrap() {
                let Ok(log) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                // Keep the CLI diagnostic only. stdout can contain setup details.
                if log["code"] == "local_error" {
                    if let Some(title) = log["title"].as_str() {
                        failure = title.chars().take(256).collect();
                    }
                }
                if log["fields"]["message"] == "node enrolment listening" {
                    let address: SocketAddr =
                        log["fields"]["address"].as_str().unwrap().parse().unwrap();
                    assert!(address.ip().is_loopback());
                    enrolment = Some(address);
                }
                if log["fields"]["message"] == "control role listening" {
                    let address: SocketAddr =
                        log["fields"]["address"].as_str().unwrap().parse().unwrap();
                    assert!(address.ip().is_loopback());
                    return address;
                }
            }
            let exit = process.wait().await.unwrap();
            panic!("daemon exited before starting its listener ({exit}): {failure}");
        })
        .await
        .unwrap_or_else(|_| panic!("daemon startup timed out: {failure}"));
        let logs = tokio::spawn(async move {
            let mut lines = Vec::new();
            while let Ok(Some(line)) = messages.next_line().await {
                if line.contains(r#""condition":"slow_sqlite_writer""#)
                    || line.contains(r#""condition":"renewal_witness_repair""#)
                    || line.contains(r#""condition":"renewal_control_handoff""#)
                    || line.contains(r#""condition":"slow_renewal_witness""#)
                {
                    eprintln!("daemon {address}: {line}");
                }
                lines.push(line);
            }
            lines
        });
        let stdout = BufReader::new(process.stdout.take().unwrap()).lines();
        Self {
            process,
            address,
            enrolment,
            stdout,
            logs,
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    async fn setup_path(&mut self) -> PathBuf {
        let line = timeout(TIMEOUT, self.stdout.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        let path = PathBuf::from(value["setupCredentialFile"].as_str().unwrap());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        path
    }

    async fn login(&mut self, work: &WorkingDirectory) {
        let setup = self.setup_path().await;
        self.login_with_setup(work, &setup).await;
    }

    async fn login_with_setup(&self, work: &WorkingDirectory, setup: &Path) {
        let redeemed = self
            .cli(
                work,
                &[
                    "setup",
                    "--credential-file",
                    setup.to_str().unwrap(),
                    "--password-file",
                    work.password.to_str().unwrap(),
                    "--display-name",
                    "Local operator",
                ],
            )
            .await;
        self.cli(
            work,
            &[
                "login",
                redeemed["id"].as_str().unwrap(),
                "--password-file",
                work.password.to_str().unwrap(),
            ],
        )
        .await;
    }

    async fn cli(&self, work: &WorkingDirectory, args: &[&str]) -> Value {
        cli_value(args, &self.cli_output(work, args).await)
    }

    /// Changes a machine that runs. Every report of it gives it a new version,
    /// so one that lands after the read refuses the change. Read again then,
    /// as any client has to.
    async fn change_node(
        &self,
        work: &WorkingDirectory,
        action: &str,
        node: &str,
        values: &[&str],
    ) -> Value {
        timeout(TIMEOUT, async {
            loop {
                let shown = self.cli(work, &["node", "show", node]).await;
                let version = shown["version"].to_string();
                let mut args = vec!["node", action, node, "--version", &version];
                args.extend(values);
                let output = self.cli_output(work, &args).await;
                let refused = serde_json::from_slice::<Value>(&output.stderr);
                if !refused.is_ok_and(|problem| problem["code"] == "version_conflict") {
                    break cli_value(&args, &output);
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("node {action} met a new version every time"))
    }

    async fn cli_output(&self, work: &WorkingDirectory, args: &[&str]) -> std::process::Output {
        timeout(TIMEOUT, async {
            loop {
                let output = Command::new(common::client_binary())
                    .args([
                        "--output",
                        "json",
                        "--api",
                        &self.origin(),
                        "--session-file",
                    ])
                    .arg(&work.session)
                    .args(args)
                    // Operator setup writes its recovery key file here.
                    .current_dir(work.root.path())
                    .stdin(Stdio::null())
                    .kill_on_drop(true)
                    .output()
                    .await
                    .unwrap();
                // A concurrent apply between the two control snapshots
                // returns 503. Poll only that read, never a membership write.
                if args == ["node", "control-set"]
                    && output.status.code() == Some(7)
                    && serde_json::from_slice::<Value>(&output.stderr).is_ok_and(|problem| {
                        problem["status"] == 503 && problem["code"] == "unavailable"
                    })
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                break output;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("CLI command {} did not settle", args[0]))
    }

    async fn kill(&mut self) {
        self.process.start_kill().unwrap();
        let status = timeout(TIMEOUT, self.process.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    async fn stop(mut self, signal: &str) -> Vec<String> {
        let pid = self.process.id().unwrap().to_string();
        let status = Command::new("/bin/kill")
            .args([signal, &pid])
            .status()
            .await
            .unwrap();
        assert!(status.success());
        assert!(
            timeout(TIMEOUT, self.process.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        assert!(
            self.stdout.next_line().await.unwrap().is_none(),
            "setup was published on restart"
        );
        self.logs.await.unwrap()
    }
}

#[tokio::test]
async fn acknowledged_cli_writes_survive_sigkill() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    daemon.login(&work).await;
    let first = daemon.cli(&work, &["status"]).await;
    assert!(
        first["diagnostics"]["store"]["schemaVersion"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(first["diagnostics"]["store"]["sizeBytes"].as_u64().unwrap() > 0);
    assert!(first["diagnostics"]["store"]["lastApplied"].is_u64());
    assert_eq!(first["diagnostics"]["roles"], json!(["control"]));
    let marker_path = work.path().join("state/identity.json");
    let marker = std::fs::read(&marker_path).unwrap();
    let identity: Value = serde_json::from_slice(&marker).unwrap();
    assert_eq!(identity["installationId"], first["installation"]["id"]);
    assert_eq!(identity["nodeId"], first["diagnostics"]["nodeId"]);
    assert_eq!(
        std::fs::metadata(marker_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let local = timeout(TIMEOUT, async {
        loop {
            let status = work.local_status().await;
            if status["raftRunning"] == true {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("running daemon did not report store health");
    assert_eq!(local["storePresent"], true);
    assert_eq!(local["formatVersion"], 2);
    assert_eq!(
        local["schemaVersion"],
        canaveral_store::STATE_FORMAT_VERSION
    );
    assert_eq!(local["daemonRunning"], true);
    assert!(local["lastApplied"].is_u64());
    assert!(local["sizeBytes"].as_u64().unwrap() > 0);

    let organisation = daemon
        .cli(
            &work,
            &["org", "create", "Test organisation", "--self-owner"],
        )
        .await;
    let org = organisation["organisation"]["id"].as_str().unwrap();
    let member = organisation["firstOwnerId"].as_str().unwrap();
    let project = daemon
        .cli(
            &work,
            &["project", "--organisation", org, "create", "Test project"],
        )
        .await;
    let project_id = project["project"]["projectId"].as_str().unwrap();
    assert_eq!(project["project"]["organisationId"], org);
    let key = daemon
        .cli(
            &work,
            &[
                "key",
                "--organisation",
                org,
                "--project",
                project_id,
                "create",
                "Test key",
                "--project-read",
            ],
        )
        .await;
    let key_id = key["key"]["id"].as_str().unwrap();
    let port = daemon.address.port();
    let setup_files = work.settled_runtime_files().await;
    daemon.kill().await;
    daemon.logs.await.unwrap();
    let local = work.local_status().await;
    assert_eq!(local["daemonRunning"], false);
    assert!(local["raftRunning"].is_null());

    let daemon = Daemon::start(&work, port).await;
    let status = daemon.cli(&work, &["status"]).await;
    assert_eq!(first["installation"], status["installation"]);
    assert_eq!(
        first["diagnostics"]["nodeId"],
        status["diagnostics"]["nodeId"]
    );
    assert!(
        status["diagnostics"]["store"]["lastApplied"]
            .as_u64()
            .unwrap()
            > first["diagnostics"]["store"]["lastApplied"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(
        daemon.cli(&work, &["org", "list"]).await["items"][0]["id"],
        org
    );
    assert_eq!(
        daemon
            .cli(&work, &["member", "--organisation", org, "list"])
            .await["items"][0]["id"],
        member
    );
    assert_eq!(
        daemon
            .cli(&work, &["project", "--organisation", org, "list"])
            .await["items"][0]["project"]["projectId"],
        project_id
    );
    assert_eq!(
        daemon
            .cli(
                &work,
                &[
                    "key",
                    "--organisation",
                    org,
                    "--project",
                    project_id,
                    "list"
                ]
            )
            .await["items"][0]["id"],
        key_id
    );
    assert_eq!(work.settled_runtime_files().await, setup_files);
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn offline_and_http_discovery_match_on_loopback() {
    let offline = std::process::Command::new(BIN)
        .arg("--openapi")
        .env_clear()
        .output()
        .unwrap();
    assert!(offline.status.success());
    let contract =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/api/openapi.json"))
            .unwrap();
    assert_eq!(offline.stdout, contract);
    let offline: Value = serde_json::from_slice(&offline.stdout).unwrap();

    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    daemon.login(&work).await;
    assert_eq!(daemon.cli(&work, &["openapi"]).await, offline);

    // A caller that never signed in is refused.
    let stranger = WorkingDirectory::new();
    let refused = Command::new(common::client_binary())
        .args([
            "--output",
            "json",
            "--api",
            &daemon.origin(),
            "--session-file",
        ])
        .arg(&stranger.session)
        .arg("openapi")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert_eq!(refused.status.code(), Some(3));
    assert!(refused.stdout.is_empty());
    let problem: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(problem["code"], "unauthenticated");
    let anonymous = Client::new()
        .get(format!("{}/api/v1/openapi.json", daemon.origin()))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);

    // A restart on the same state serves the same contract.
    let port = daemon.address.port();
    daemon.kill().await;
    daemon.logs.await.unwrap();
    let daemon = Daemon::start(&work, port).await;
    assert_eq!(daemon.cli(&work, &["openapi"]).await, offline);
    daemon.stop("-TERM").await;
}

#[tokio::test]
#[ignore = "run in release mode to measure durable loopback request latency"]
async fn durable_request_latency() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    daemon.login(&work).await;
    let session: Value = serde_json::from_slice(&std::fs::read(&work.session).unwrap()).unwrap();
    let token = session["token"].as_str().unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .unwrap();
    let path = format!("{}/api/v1/installation", daemon.origin());
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for version in 1..=35 {
        let read = client.get(&path).bearer_auth(token);
        let write = client
            .request(Method::PATCH, &path)
            .bearer_auth(token)
            .header("Operation-Id", Uuid::new_v4().to_string())
            .header("If-Match", format!("\"{version}\""))
            .json(&json!({"name": "benchmark"}));
        for (request, timings) in [(read, &mut reads), (write, &mut writes)] {
            let at = Instant::now();
            let response = request.send().await.unwrap();
            assert!(response.status().is_success());
            assert!(!response.bytes().await.unwrap().is_empty());
            if version > 5 {
                timings.push(at.elapsed());
            }
        }
    }
    for (operation, timings) in [("read", &mut reads), ("write", &mut writes)] {
        timings.sort_unstable();
        println!(
            "{operation}: median {:?}, p95 {:?} (n={})",
            timings[14],
            timings[28],
            timings.len()
        );
    }
    // This first run printed the path before setup, which the test read.
    daemon.stop("-INT").await;
}

#[tokio::test]
async fn replicated_bootstrap_commits_configured_host_role() {
    for (host, expected_roles) in [(false, json!([])), (true, json!(["vm"]))] {
        let work = WorkingDirectory::new();
        let configure = |host| {
            std::fs::write(
                &work.config,
                json!({"control": true, "host": host}).to_string(),
            )
            .unwrap();
        };
        let replication = replication_address();
        let start = |port| {
            Command::new(BIN)
                .args([
                    "--output",
                    "json",
                    "serve",
                    "--bind",
                    &format!("127.0.0.1:{port}"),
                ])
                .args(["--replication-bind", &replication.to_string()])
                .arg("--config")
                .arg(&work.config)
                .arg("--state-dir")
                .arg(work.path().join("state"))
                .arg("--runtime-dir")
                .arg(work.path().join("run"))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap()
        };
        configure(host);
        let mut daemon = Daemon::from_child(start(0)).await;
        daemon.login(&work).await;
        let marker: Value = serde_json::from_slice(
            &std::fs::read(work.path().join("state/identity.json")).unwrap(),
        )
        .unwrap();
        let node = marker["nodeId"].as_str().unwrap();
        let expected = json!({"control": true, "host": expected_roles});
        let shown = daemon.cli(&work, &["node", "show", node]).await;
        assert_eq!(shown["cluster"]["roles"], expected);
        let port = daemon.address.port();
        daemon.stop("-TERM").await;

        configure(!host);
        let restarted = Daemon::from_child(start(port)).await;
        let shown = restarted.cli(&work, &["node", "show", node]).await;
        assert_eq!(shown["cluster"]["roles"], expected);
        restarted.stop("-TERM").await;
    }
}

#[tokio::test]
async fn daemon_resumes_bootstrap_after_sigkill() {
    let work = WorkingDirectory::new();
    let mut child = Daemon::command(&work, 0)
        .env("CANAVERAL_TEST_PARK_BOOTSTRAP", "1")
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    timeout(TIMEOUT, async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == "test fixture parked after durable store identity" {
                return;
            }
        }
        panic!("daemon exited before the bootstrap crash point");
    })
    .await
    .unwrap();
    assert!(!work.path().join("state/identity.json").exists());
    child.start_kill().unwrap();
    assert_eq!(child.wait().await.unwrap().signal(), Some(9));
    let mut daemon = Daemon::start(&work, 0).await;
    assert!(daemon.setup_path().await.is_file());
    assert!(work.path().join("state/identity.json").is_file());
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn store_identity_is_recovered_and_missing_database_fails_closed() {
    use canaveral_store::{OpenOptions, SqliteStore};

    let work = WorkingDirectory::new();
    let directory = work.path().join("state");
    let store_directory = directory.join("store");
    let database = store_directory.join("state.sqlite3");
    let marker = directory.join("identity.json");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&store_directory)
        .unwrap();
    let store = SqliteStore::create(&database, OpenOptions::default())
        .await
        .unwrap();
    let before = store.identity();
    store.shutdown().await.unwrap();
    assert!(!marker.exists());

    let mut daemon = Daemon::start(&work, 0).await;
    let restored: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(
        restored["installationId"],
        before.installation_id.to_string()
    );
    assert_eq!(restored["nodeId"], before.node_id.to_string());
    let _ = daemon.setup_path().await;
    daemon.stop("-TERM").await;

    std::fs::remove_file(&database).unwrap();
    let fail = |database_condition: &'static str| {
        let mut command = Daemon::command(&work, 0);
        async move {
            let output = timeout(TIMEOUT, command.output()).await.unwrap().unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty(), "failed start published setup");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(database_condition),
                "start did not explain the database error"
            );
        }
    };
    fail("existing store database is missing").await;
    assert!(!database.exists(), "startup recreated a missing store");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&database)
        .unwrap();
    fail("existing store database is empty").await;
    assert_eq!(std::fs::metadata(&database).unwrap().len(), 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&marker).unwrap()).unwrap(),
        restored
    );
    std::fs::remove_dir_all(&store_directory).unwrap();
    fail("existing store database is missing").await;
    assert!(
        !store_directory.exists(),
        "startup recreated a missing store directory"
    );
}

#[tokio::test]
async fn system_install_contract() {
    let work = WorkingDirectory::new();
    let process = Daemon::command(&work, 0)
        .args(["--system", "--installation-name", "Installer fixture"])
        .spawn()
        .unwrap();
    let daemon = Daemon::from_child(process).await;
    let setup = work.path().join("state/operator-setup.token");
    let metadata = std::fs::metadata(&setup).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let status_file = work.path().join("run/status.json");
    let status = timeout(TIMEOUT, async {
        loop {
            let status = work.local_status().await;
            if status["installationName"] == "Installer fixture" {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("system daemon did not publish local installation diagnostics");
    let fields = status
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        fields,
        [
            "containerPlacement",
            "daemonRunning",
            "formatVersion",
            "installationName",
            "lastApplied",
            "mesh",
            "observedAt",
            "raftLeader",
            "raftRunning",
            "renewalRosterPin",
            "schemaVersion",
            "sizeBytes",
            "snapshotBuildFailures",
            "snapshotLastIndex",
            "storePresent",
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        status["containerPlacement"]["reason"],
        "ordinary_renewal_requires_replication"
    );
    assert_eq!(status["daemonRunning"], true);
    assert_eq!(status["mesh"]["condition"], "mesh_unavailable");
    assert_eq!(status["raftRunning"], true);
    assert_eq!(status["snapshotBuildFailures"], 0);
    assert!(status["snapshotLastIndex"].is_null());
    assert_eq!(
        std::fs::metadata(status_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let response = Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .unwrap()
        .get(format!("{}/api/v1/installation", daemon.origin()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);

    daemon
        .cli(
            &work,
            &[
                "setup",
                "--credential-file",
                setup.to_str().unwrap(),
                "--password-file",
                work.password.to_str().unwrap(),
                "--display-name",
                "Local operator",
            ],
        )
        .await;
    timeout(TIMEOUT, async {
        while setup.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("redeemed system setup file was not removed");
    daemon.stop("-TERM").await;
    let offline = work.local_status().await;
    assert_eq!(offline["daemonRunning"], false);
    assert!(offline["raftRunning"].is_null());
    assert!(offline.get("installationName").is_none());
    let process = Daemon::command(&work, 0).arg("--system").spawn().unwrap();
    let daemon = Daemon::from_child(process).await;
    timeout(TIMEOUT, async {
        loop {
            let status = work.local_status().await;
            if status["raftRunning"] == true {
                assert_eq!(status["installationName"], "Installer fixture");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("system daemon did not reopen its store");
    assert!(!setup.exists());
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn nested_runtime_first_boot_and_restart() {
    let work = WorkingDirectory::new();
    let state = work.path().join("state");
    let runtime = state.join("runtime");
    let store = state.join("store");
    // macOS keeps its normal sibling runtime default. Use configuration to
    // exercise the same nested layout when running this test there.
    if cfg!(target_os = "macos") {
        std::fs::write(
            &work.config,
            serde_json::to_vec(&json!({"runtime_dir": runtime})).unwrap(),
        )
        .unwrap();
    }
    let start = || {
        Daemon::base_command(&work, 0)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("CANAVERAL_CORE_RUNTIME_DIR")
            .spawn()
            .unwrap()
    };
    let mut daemon = Daemon::from_child(start()).await;
    let setup = daemon.setup_path().await;
    assert_eq!(setup, state.join("operator-setup.token"));
    let token = std::fs::read_to_string(&setup).unwrap();
    assert!(runtime.join("status.lock").is_file());
    assert!(store.join("state.sqlite3").is_file());
    assert_eq!(
        std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(state.join("identity.json").is_file());
    assert!(!store.join("status.lock").exists());
    let marker = std::fs::read(state.join("identity.json")).unwrap();
    daemon.stop("-TERM").await;

    let daemon = Daemon::from_child(start()).await;
    timeout(TIMEOUT, async {
        loop {
            let status = work
                .read_status(
                    work.status_command()
                        .env_remove("XDG_RUNTIME_DIR")
                        .env_remove("CANAVERAL_CORE_RUNTIME_DIR"),
                )
                .await;
            if status["raftRunning"] == true {
                assert_eq!(status["storePresent"], true);
                assert!(status["sizeBytes"].as_u64().unwrap() > 0);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("restarted daemon did not report nested store health");
    let recovered = work
        .read_status(
            Command::new(BIN)
                .args(["--output", "json", "setup-credential", "--state-dir"])
                .arg(&state),
        )
        .await;
    assert!(
        recovered["setupCredential"].as_str() == Some(&token),
        "setup credential changed"
    );
    assert_eq!(std::fs::read(state.join("identity.json")).unwrap(), marker);
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn managed_bootstrap_reports_committed_loss_policy_after_restart() {
    let work = WorkingDirectory::new();
    let settings = json!({
        "ordinary_renewal": true,
        "protected_host_failover": true,
        "loss_timing_lab": cfg!(feature = "lab-raft-faults"),
        "enrolment_bind": "127.0.0.1:0",
    });
    let raft = replication_address().to_string();
    for restart in [false, true] {
        let mut settings = settings.clone();
        if restart {
            settings["protected_host_failover"] = json!(false);
            settings["loss_timing_lab"] = json!(false);
        }
        std::fs::write(&work.config, serde_json::to_vec(&settings).unwrap()).unwrap();
        let process = Daemon::command(&work, 0)
            .args(["--system", "--replication-bind", &raft])
            .spawn()
            .unwrap();
        let daemon = Daemon::from_child(process).await;
        let options = timeout(TIMEOUT, async {
            loop {
                let status = work.local_status().await;
                if !status["bootstrapOptions"].is_null() {
                    break status["bootstrapOptions"].clone();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            options,
            json!({
                "ordinaryRenewal": true,
                "protectedHostFailover": true,
                "labLossTiming": cfg!(feature = "lab-raft-faults"),
            })
        );
        daemon.stop("-TERM").await;
    }
}

#[tokio::test]
async fn local_status_reports_the_applied_loss_timing_profile() {
    let work = WorkingDirectory::new();
    let profile = work.path().join("loss-timing.json");
    // The digest covers the committed profile's canonical serialization, not
    // the submitted file's layout or key order.
    std::fs::write(
        &profile,
        r#"{
  "meshDrain": {"observerErrorNs": 7, "survivorClockLossNs": 6,
                "fastObserverPpm": 1000002, "slowSurvivorPpm": 999998},
  "executions": {},
  "evidence": "durable local status fixture",
  "provenance": "unqualified",
  "version": 12
}"#,
    )
    .unwrap();
    // printf '%s' '{"version":12,"provenance":"unqualified","evidence":"durable local status fixture","executions":{},"meshDrain":{"slowSurvivorPpm":999998,"fastObserverPpm":1000002,"survivorClockLossNs":6,"observerErrorNs":7}}' | shasum -a 256
    let applied = json!({
        "status": "applied",
        "version": "12",
        "provenance": "unqualified",
        "sha256": "adf9223c5f7962900c3253f54c7441686fe0cbdb2c14b2f3c012b1c8eda062b9",
        "meshDrain": true,
    });
    let raft = replication_address().to_string();
    for (submitted, expected) in [
        (None, json!({"status": "absent"})),
        (Some(&profile), applied),
    ] {
        let mut settings = json!({"enrolment_bind": "127.0.0.1:0"});
        if let Some(path) = submitted {
            settings["loss_timing_profile"] = json!(path);
        }
        std::fs::write(&work.config, serde_json::to_vec(&settings).unwrap()).unwrap();
        let process = Daemon::command(&work, 0)
            .args(["--system", "--replication-bind", &raft])
            .spawn()
            .unwrap();
        let daemon = Daemon::from_child(process).await;
        let reported = timeout(TIMEOUT, async {
            loop {
                let status = work.local_status().await;
                if status["lossTiming"] == expected {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("local status did not report the loss timing profile");
        let text = reported.to_string();
        assert!(!text.contains("durable local status fixture"));
        assert!(!text.contains("slowSurvivorPpm"));
        daemon.stop("-TERM").await;
    }
}

#[tokio::test]
async fn restarted_daemon_warns_about_a_conflicting_failover_setting() {
    let work = WorkingDirectory::new();
    let mut initial = Daemon::start(&work, 0).await;
    assert!(
        timeout(TIMEOUT, initial.stdout.next_line())
            .await
            .unwrap()
            .unwrap()
            .is_some()
    );
    initial.stop("-TERM").await;
    let mut child = Daemon::command(&work, 0)
        .args(["--protected-host-failover", "true"])
        .spawn()
        .unwrap();
    let mut logs = BufReader::new(child.stderr.take().unwrap()).lines();
    timeout(TIMEOUT, async {
        let mut warned = false;
        let mut listening = false;
        while !(warned && listening) {
            let line = logs
                .next_line()
                .await
                .unwrap()
                .expect("daemon stays running");
            let Ok(log) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let fields = &log["fields"];
            if fields["condition"] == "protected_host_failover_setting_ignored" {
                assert_eq!(fields["requested"], true);
                assert_eq!(fields["committed"], false);
                warned = true;
            }
            listening |= fields["message"] == "control role listening";
        }
    })
    .await
    .unwrap();
    let pid = child.id().unwrap().to_string();
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &pid])
            .status()
            .await
            .unwrap()
            .success()
    );
    assert!(
        timeout(TIMEOUT, child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn serve_explicitly_enables_ordinary_renewal_on_the_committed_sole_voter() {
    let work = WorkingDirectory::new();
    let process = Daemon::replicated_command(&work, 0)
        .args([
            "--enrolment-bind",
            "127.0.0.1:0",
            "--ordinary-renewal",
            "true",
        ])
        .spawn()
        .unwrap();
    let mut daemon = Daemon::from_child(process).await;
    assert!(daemon.enrolment.is_some());
    daemon.login(&work).await;
    let host = WorkingDirectory::new();
    let node = join_replication_fixture(&daemon, &work, &host).await;
    let enrolment: Value = serde_json::from_slice(
        &std::fs::read(host.path().join("state/node-enrolment.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        enrolment["checkpoint"]["voterSets"][0]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let organisation = Uuid::new_v4().to_string();
    daemon
        .cli(
            &work,
            &[
                "org",
                "create",
                "executor",
                "--self-owner",
                "--id",
                &organisation,
            ],
        )
        .await;
    let tenancy = json!({"kind":"dedicated","organisationId":organisation});
    let file = work.path().join("tenancy.json");
    std::fs::write(&file, tenancy.to_string()).unwrap();
    let version = daemon.cli(&work, &["node", "show", &node]).await["version"]
        .as_u64()
        .unwrap()
        .to_string();
    let updated = daemon
        .cli(
            &work,
            &[
                "node",
                "update",
                &node,
                "--version",
                &version,
                "--tenancy-file",
                file.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(updated["cluster"]["tenancy"], tenancy);
    daemon.stop("-TERM").await;

    let process = Daemon::command(&work, 0)
        .env("CANAVERAL_CORE_ORDINARY_RENEWAL", "true")
        .spawn()
        .unwrap();
    let restarted = Daemon::from_child(process).await;
    assert!(restarted.enrolment.is_some());
    restarted.stop("-TERM").await;
}

#[tokio::test]
async fn first_voter_enrols_as_host_and_reopens_with_ordinary_renewal() {
    let work = WorkingDirectory::new();
    let state = work.path().join("state");
    let enrolment = state.join("node-enrolment.json");
    let bind = replication_address().to_string();
    let start = |port| {
        let mut command = Daemon::base_command_with_host(&work, port, "true");
        command.args(["--replication-bind", &bind]);
        command
            .arg("--runtime-dir")
            .arg(work.path().join("run"))
            .env("CANAVERAL_HOST_EXECUTOR_QUEUE", work.path().join("queue"))
            .args([
                "--ordinary-renewal",
                "true",
                "--enrolment-bind",
                "127.0.0.1:0",
            ]);
        command
    };
    let mut daemon = Daemon::from_child(start(0).spawn().unwrap()).await;
    // Both restarts reopen the same API origin used by the operator session.
    let api_port = daemon.address.port();
    let first = timeout(TIMEOUT, async {
        loop {
            match std::fs::read(&enrolment) {
                Ok(bytes) => break serde_json::from_slice::<Value>(&bytes).unwrap(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("could not read bootstrap member identity: {error}"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("first voter did not persist its member identity");
    let marker: Value =
        serde_json::from_slice(&std::fs::read(state.join("identity.json")).unwrap()).unwrap();
    assert_eq!(first["node_id"], marker["nodeId"]);
    assert_eq!(first["installation_id"], marker["installationId"]);
    assert_eq!(first["phase"]["certificate"]["subject"]["incarnation"], 1);
    assert_eq!(
        first["checkpoint"]["voterSets"],
        json!([[marker["nodeId"]]])
    );
    assert_eq!(
        std::fs::metadata(&enrolment).unwrap().permissions().mode() & 0o777,
        0o600
    );
    daemon.login(&work).await;

    let joined = WorkingDirectory::new();
    join_replication_fixture(&daemon, &work, &joined).await;
    let rejected = timeout(
        TIMEOUT,
        Daemon::command(&joined, 0)
            .args([
                "--ordinary-renewal",
                "true",
                "--replication-bind",
                "127.0.0.1:0",
            ])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&rejected.stderr)
            .contains("ordinary_renewal_requires_stable_voter")
    );
    daemon.kill().await;

    let restarted = Daemon::from_child(
        start(api_port)
            .args(["--node-renew-before-seconds", "86400"])
            .spawn()
            .unwrap(),
    )
    .await;
    assert_eq!(restarted.enrolment, daemon.enrolment);
    let renewed = timeout(TIMEOUT, async {
        loop {
            let state: Value = serde_json::from_slice(&std::fs::read(&enrolment).unwrap()).unwrap();
            if state["phase"]["certificate"]["certificate"]
                != first["phase"]["certificate"]["certificate"]
            {
                break state;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("restarted control daemon did not renew its member certificate");
    assert_eq!(
        renewed["phase"]["certificate"]["subject"],
        first["phase"]["certificate"]["subject"]
    );
    assert_eq!(renewed["checkpoint"], first["checkpoint"]);
    assert!(renewed["private_key"].is_string() && renewed["private_key"] == first["private_key"]);
    restarted.stop("-TERM").await;

    std::fs::write(&enrolment, b"{").unwrap();
    let control_only = Daemon::from_child(start(api_port).spawn().unwrap()).await;
    let node = marker["nodeId"].as_str().unwrap();
    let shown = control_only.cli(&work, &["node", "show", node]).await;
    assert_eq!(shown["id"], node);
    assert_eq!(shown["cluster"]["roles"]["control"], true);
    assert_eq!(std::fs::read(&enrolment).unwrap(), b"{");
    control_only.stop("-TERM").await;
}

#[tokio::test]
async fn serve_refuses_ordinary_renewal_without_the_control_store_and_listener() {
    let bind = replication_address().to_string();
    for (name, args) in [
        ("ordinary_renewal_requires_control", &[][..]),
        ("ordinary_renewal_requires_replicated_store", &[][..]),
        (
            "ordinary_renewal_requires_enrolment_listener",
            &["--replication-bind", bind.as_str()][..],
        ),
    ] {
        let work = WorkingDirectory::new();
        let mut command = Daemon::command(&work, 0);
        if name == "ordinary_renewal_requires_control" {
            std::fs::write(
                &work.config,
                br#"{"ordinary_renewal":true,"control":false}"#,
            )
            .unwrap();
            // Base command explicitly enables control. Start a host-role
            // command without that override so the file can select the role.
            command = Command::new(BIN);
            command.args(["serve", "--config"]).arg(&work.config);
        } else {
            if name == "ordinary_renewal_requires_replicated_store" {
                let state = work.path().join("state");
                std::fs::create_dir(&state).unwrap();
                std::fs::set_permissions(&state, PermissionsExt::from_mode(0o700)).unwrap();
                std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(state.join("identity.json"))
                    .unwrap()
                    .write_all(br#"{"replicated":false}"#)
                    .unwrap();
            }
            command
                .env("CANAVERAL_CORE_ORDINARY_RENEWAL", "true")
                .args(args);
        }
        let output = timeout(TIMEOUT, command.kill_on_drop(true).output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(name),
            "{output:?}"
        );
    }
}

#[tokio::test]
async fn implicit_renewal_allows_startup_without_a_bound_enrolment_listener() {
    let standalone_work = WorkingDirectory::new();
    let mut standalone = Daemon::from_child(
        Daemon::command(&standalone_work, 0)
            .env_remove("CANAVERAL_CORE_ORDINARY_RENEWAL")
            .spawn()
            .unwrap(),
    )
    .await;
    assert!(standalone.enrolment.is_none());
    standalone.setup_path().await;
    standalone.stop("-TERM").await;

    let work = WorkingDirectory::new();
    let busy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let enrolment = busy.local_addr().unwrap();
    let replicated = replication_address();
    let start = || {
        Daemon::command(&work, 0)
            .env_remove("CANAVERAL_CORE_ORDINARY_RENEWAL")
            .args([
                "--replication-bind",
                &replicated.to_string(),
                "--enrolment-bind",
                &enrolment.to_string(),
            ])
            .spawn()
            .unwrap()
    };
    let mut daemon = Daemon::from_child(start()).await;
    assert!(daemon.enrolment.is_none());
    daemon.setup_path().await;
    assert_eq!(
        wait_for_raft_leader(&work, |leader| leader["status"] == "known").await["status"],
        "known"
    );
    drop(busy);
    timeout(TIMEOUT, async {
        loop {
            if tokio::net::TcpStream::connect(enrolment).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the enrolment listener did not retry its configured bind");
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn flat_store_is_refused_without_provisioning() {
    let work = WorkingDirectory::new();
    let state = work.path().join("state");
    std::fs::create_dir(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let database = state.join("state.sqlite3");
    for flat_file in [&database, &state.join("state.sqlite3-wal")] {
        std::fs::write(flat_file, b"old development store").unwrap();
        let output = Daemon::command(&work, 0).output().await.unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("old flat-layout store"));
        assert!(error.contains("--state-dir"));
        assert_eq!(std::fs::read(flat_file).unwrap(), b"old development store");
        for path in ["store", "identity.json", "operator-setup.token"] {
            assert!(!state.join(path).exists());
        }
        std::fs::remove_file(flat_file).unwrap();
    }
}

#[tokio::test]
async fn pending_foreground_setup_survives_loss_of_runtime_files() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    let path = daemon.setup_path().await;
    assert_eq!(path, work.path().join("state/operator-setup.token"));
    let original = std::fs::read_to_string(&path).unwrap();
    daemon.stop("-TERM").await;
    std::fs::remove_dir_all(work.path().join("run")).unwrap();
    let daemon = Daemon::start(&work, 0).await;
    let state = work.path().join("state");
    let state = state.to_str().unwrap();
    let args = ["--output", "json", "setup-credential", "--state-dir", state];
    let recovered = work.read_status(Command::new(BIN).args(args)).await;
    assert!(
        recovered["setupCredential"].as_str() == Some(&original),
        "installed setup credential changed"
    );

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let weak_mode = Command::new(BIN).args(args).output().await.unwrap();
    assert!(!weak_mode.status.success() && weak_mode.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&weak_mode.stderr).contains(&original));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let body = json!({"token": original, "displayName": "Operator", "password": PASSWORD});
    let client = Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .unwrap();
    let request = || {
        client
            .put(format!("{}/api/v1/auth/setup", daemon.origin()))
            .header("Operation-Id", Uuid::new_v4().to_string())
            .json(&body)
    };
    assert_eq!(request().send().await.unwrap().status(), 201);
    assert_eq!(request().send().await.unwrap().status(), 401);
    timeout(TIMEOUT, async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("redeemed foreground setup file was not removed");
    daemon.stop("-TERM").await;
}

#[test]
fn state_format_version_is_a_standalone_probe() {
    let work = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(BIN)
        .arg("--state-format-version")
        .env_clear()
        .env("CANAVERAL_CORE_API", "invalid URL: should never be parsed")
        .current_dir(work.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let (schema, raft) = (
        canaveral_store::STATE_FORMAT_VERSION,
        canaveral_store::RAFT_FORMAT_VERSION,
    );
    assert_eq!((schema, raft), (103, 47));
    let snapshot = canaveral_store::SNAPSHOT_FORMAT;
    assert_eq!(snapshot, "CNVSNP91");
    assert_eq!(
        output.stdout,
        format!("schema={schema} raft={raft} snapshot={snapshot}\n").as_bytes()
    );
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[test]
fn only_a_mac_that_joined_as_a_worker_lends_simulators() {
    let state = tempfile::tempdir().unwrap();
    let run = |action: &[&str]| {
        std::process::Command::new(BIN)
            .args(["--output", "json", "simulators", "--state-dir"])
            .arg(state.path())
            .args(action)
            .output()
            .unwrap()
    };
    let refusal = if cfg!(target_os = "macos") {
        "has to join a cluster as a worker first"
    } else {
        "simulators need a Mac with Xcode"
    };
    // Accepting the risk does not replace the enrolment.
    for action in [&["enable", "--accept-risk"][..], &["status"]] {
        let output = run(action);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{action:?}");
        assert!(said.contains(refusal), "{action:?}: {said}");
    }
    // The owner may always turn them off, also without a cluster.
    let output = run(&["disable"]);
    assert_eq!(output.status.success(), cfg!(target_os = "macos"));
    assert_eq!(std::fs::read_dir(state.path()).unwrap().count(), 0);
}

#[test]
fn version_is_a_standalone_probe() {
    let output = std::process::Command::new(BIN)
        .arg("--version")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        format!("canaverald {}\n", env!("CARGO_PKG_VERSION")).as_bytes(),
    );
}

#[tokio::test]
async fn provisioned_replica_refuses_to_bootstrap_after_database_loss() {
    let work = WorkingDirectory::new();
    let state = work.path().join("state");
    let provision_file = state.join("replica-bootstrap.json");
    for bind in ["0.0.0.0:47123", "[::]:47123", "127.0.0.1:0"] {
        assert_startup_refused(
            Daemon::command(&work, 0).args(["--replication-bind", bind]),
            "replication bind requires a specific IP address and a nonzero port",
        )
        .await;
        assert!(!provision_file.exists());
        assert!(!state.join("control-ca.json").exists());
        assert!(!state.join("store/state.sqlite3").exists());
    }
    let bind = replication_address();
    let process = Daemon::command(&work, 0)
        .args(["--replication-bind", &bind.to_string()])
        .spawn()
        .unwrap();
    let mut daemon = Daemon::from_child(process).await;
    let marker = state.join("identity.json");
    let original = std::fs::read(&marker).unwrap();
    let provision: Value =
        serde_json::from_slice(&std::fs::read(&provision_file).unwrap()).unwrap();
    assert_eq!(provision["ready"], true);
    assert_eq!(provision["bind"], bind.to_string());
    assert_eq!(
        serde_json::from_slice::<Value>(&original).unwrap()["replicated"],
        true
    );
    assert!(daemon.setup_path().await.is_file());
    daemon.stop("-TERM").await;

    assert_startup_refused(
        Daemon::command(&work, 0).args(["--replication-bind", "127.0.0.1:0"]),
        "replication bind is fixed at creation",
    )
    .await;
    Daemon::start(&work, 0).await.stop("-TERM").await;

    let held = work.path().join("held-provision");
    std::fs::rename(&provision_file, &held).unwrap();
    let missing_provision = timeout(TIMEOUT, Daemon::command(&work, 0).output())
        .await
        .unwrap()
        .unwrap();
    assert!(!missing_provision.status.success());
    assert!(
        String::from_utf8_lossy(&missing_provision.stderr)
            .contains("replicated store provisioning is missing")
    );
    let ca = state.join("control-ca.json");
    let held_ca = work.path().join("held-ca");
    std::fs::rename(&ca, &held_ca).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let missing_all_provisioning = timeout(TIMEOUT, Daemon::command(&work, 0).output())
        .await
        .unwrap()
        .unwrap();
    assert!(!missing_all_provisioning.status.success());
    assert!(
        String::from_utf8_lossy(&missing_all_provisioning.stderr)
            .contains("store replication mode does not match local provisioning")
    );
    assert!(!marker.exists());
    std::fs::rename(&held_ca, &ca).unwrap();
    std::fs::rename(&held, &provision_file).unwrap();
    std::fs::write(&marker, &original).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();

    let database = state.join("store/state.sqlite3");
    std::fs::remove_file(&database).unwrap();
    let result = timeout(TIMEOUT, Daemon::command(&work, 0).output())
        .await
        .unwrap()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("missing"));
    assert!(!database.exists());
    assert_eq!(std::fs::read(marker).unwrap(), original);
}

async fn assert_startup_refused(command: &mut Command, diagnostic: &str) {
    let result = timeout(TIMEOUT, command.output()).await.unwrap().unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success());
    assert!(stderr.contains(diagnostic), "{stderr}");
}

/// A log collector can stop at any time. The daemon loses its log then, not
/// its life: it serves and stops as usual.
#[tokio::test]
async fn a_daemon_outlives_the_readers_of_its_output() {
    let work = WorkingDirectory::new();
    let address = replication_address();
    let mut process = Daemon::command(&work, address.port()).spawn().unwrap();
    drop(process.stdout.take());
    drop(process.stderr.take());
    let client = Client::new();
    timeout(TIMEOUT, async {
        loop {
            if let Some(ended) = process.try_wait().unwrap() {
                panic!("the daemon ended without its log: {ended}");
            }
            // Any answer will do: the listener opens last.
            if client
                .get(format!("http://{address}/"))
                .send()
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon did not serve");
    let pid = process.id().unwrap().to_string();
    let signalled = Command::new("/bin/kill")
        .args(["-TERM", &pid])
        .status()
        .await
        .unwrap();
    assert!(signalled.success());
    let ended = timeout(TIMEOUT, process.wait()).await.unwrap().unwrap();
    assert!(ended.success(), "{ended}");
}

/// Raft never goes on after a failed write, and every request fails then. The
/// daemon ends itself, so that its service manager starts it again.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn control_ends_after_a_failed_write_and_starts_again() {
    use rustix::process::{Pid, Resource, Rlimit, prlimit};
    for command in [Daemon::command, Daemon::replicated_command] {
        let work = &WorkingDirectory::new();
        // An operator session belongs to one address, so both starts share it.
        let command = command(work, replication_address().port());
        // A write past the limit then fails, instead of ending the process.
        let mut limited = Command::new("/bin/sh");
        limited
            .args(["-c", "trap '' XFSZ; exec \"$@\"", "sh", BIN])
            .args(command.as_std().get_args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut daemon = Daemon::from_child(limited.spawn().unwrap()).await;
        daemon.login(work).await;
        let created = daemon
            .cli(work, &["org", "create", "Kept", "--self-owner"])
            .await;

        prlimit(
            Pid::from_raw(daemon.process.id().unwrap() as i32),
            Resource::Fsize,
            Rlimit {
                current: Some(1),
                maximum: Some(1),
            },
        )
        .unwrap();
        // Control writes its clock every second.
        let ended = timeout(TIMEOUT, daemon.process.wait())
            .await
            .expect("control kept running on a store that can't go on")
            .unwrap();
        assert_eq!(ended.code(), Some(2));
        let logs = daemon.logs.await.unwrap().join("\n");
        assert!(logs.contains("control_store_stopped"), "{logs}");
        assert!(
            logs.contains("control ended because its store could not read or save its data"),
            "{logs}"
        );

        let mut again = Command::new(BIN);
        again
            .args(command.as_std().get_args())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let daemon = Daemon::from_child(again.spawn().unwrap()).await;
        let kept = daemon.cli(work, &["org", "list"]).await;
        assert_eq!(kept["items"][0]["id"], created["organisation"]["id"]);
        daemon.stop("-TERM").await;
    }
}

#[tokio::test]
async fn fresh_daemon_is_standalone_and_expires_setup_credentials() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    let setup_path = daemon.setup_path().await;
    let state = work.path().join("state");
    assert!(!state.join("replica-bootstrap.json").exists());
    daemon.stop("-TERM").await;

    assert_startup_refused(
        Daemon::command(&work, 0).args(["--replication-bind", "127.0.0.1:47123"]),
        "a standalone store cannot set a replication address",
    )
    .await;
    assert!(!state.join("replica-bootstrap.json").exists());

    // Install a short-lived setup grant so the running daemon can expire it.
    let store = SqliteStore::open(&state.join("store/state.sqlite3"), OpenOptions::default())
        .await
        .unwrap();
    assert!(store.ephemeral_clock_available().await.unwrap());
    let clock = || Query {
        actor: Actor::Internal,
        at: 0,
        kind: QueryKind::Clock,
    };
    let View::Clock(at) = store.read(clock()).await.unwrap().unwrap().value else {
        panic!("clock view expected");
    };
    let kind = CredentialKind::Setup;
    let token = format!(
        "{}AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
        kind.prefix()
    );
    let verifier = kind.verifier(&token).unwrap();
    let expires_at = at + 2;
    let result = store
        .propose(StoreCommand::V2(CommandV2 {
            actor: Actor::Internal,
            at,
            if_match: None,
            operation: None,
            mutation: Mutation::RefreshOperatorSetup {
                setup: SetupGrant {
                    id: Uuid::new_v4(),
                    verifier,
                    expires_at,
                },
            },
        }))
        .await
        .unwrap();
    assert_eq!(result, Applied::Empty.into());
    store.shutdown().await.unwrap();
    std::fs::write(&setup_path, token).unwrap();

    let daemon = Daemon::start(&work, 0).await;
    timeout(TIMEOUT, async {
        while setup_path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("expired setup credential file was not removed");
    daemon.stop("-TERM").await;

    let store = SqliteStore::open(&state.join("store/state.sqlite3"), OpenOptions::default())
        .await
        .unwrap();
    let View::Clock(at) = store.read(clock()).await.unwrap().unwrap().value else {
        panic!("clock view expected");
    };
    assert!(at >= expires_at);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn unenrolled_host_only_startup_requires_enrolment() {
    let work = WorkingDirectory::new();
    assert_startup_refused(
        Command::new(BIN)
            .args(["serve", "--control", "false", "--host", "true", "--config"])
            .arg(&work.config)
            .arg("--state-dir")
            .arg(work.path().join("state"))
            .kill_on_drop(true),
        "a host-only daemon must enrol before starting",
    )
    .await;
    assert!(!work.path().join("state/store").exists());
}

#[tokio::test]
async fn join_material_requires_an_advertised_endpoint() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    daemon.login(&work).await;
    let session: Value = serde_json::from_slice(&std::fs::read(&work.session).unwrap()).unwrap();
    let response = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/installation/join-material",
            daemon.origin()
        ))
        .bearer_auth(session["token"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "enrolment_unavailable");
    daemon.stop("-TERM").await;

    let work = WorkingDirectory::new();
    let mut daemon = Daemon::from_child(
        Daemon::command(&work, 0)
            .args(["--enrolment-bind", "127.0.0.1:0"])
            .spawn()
            .unwrap(),
    )
    .await;
    daemon.login(&work).await;
    let session: Value = serde_json::from_slice(&std::fs::read(&work.session).unwrap()).unwrap();
    let client = reqwest::Client::new();
    let material = timeout(TIMEOUT, async {
        loop {
            let response = client
                .get(format!(
                    "{}/api/v1/installation/join-material",
                    daemon.origin()
                ))
                .bearer_auth(session["token"].as_str().unwrap())
                .send()
                .await
                .unwrap();
            if response.status().is_success() {
                break response.json::<Value>().await.unwrap();
            }
            assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(material["endpoints"], json!([daemon.enrolment.unwrap()]));
    assert!(!material["authorities"].as_array().unwrap().is_empty());
    let offer = daemon.cli(&work, &["join-token", "create"]).await;
    assert!(offer["joinString"].as_str().unwrap().starts_with("cnv1."));
    let marker: Value =
        serde_json::from_slice(&std::fs::read(work.path().join("state/identity.json")).unwrap())
            .unwrap();
    assert_ne!(marker["replicated"], true);
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn addressless_leader_can_commit_its_api_address() {
    use canaveral_store::replication::{
        ControlEndpoints, MembershipChange, MembershipIntent, PeerIdentity,
    };

    let work = WorkingDirectory::new();
    let mut daemon =
        Daemon::from_child(Daemon::replicated_command(&work, 0).spawn().unwrap()).await;
    let setup = daemon.setup_path().await;
    daemon.stop("-TERM").await;
    let store = open_fixture_replica(&work, OrdinaryRenewal::Disabled).await;
    let identity = PeerIdentity::from_marker(store.marker(), 1);
    let revision = store.view().await.unwrap().committed.revision.unwrap();
    let operation_id = Uuid::new_v4();
    store
        .prepare_membership(MembershipIntent {
            operation_id,
            expected_revision: revision,
            change: MembershipChange::UpdateEndpoints {
                identity,
                endpoints: ControlEndpoints::default(),
                leaf_spki: None,
            },
        })
        .await
        .unwrap();
    store
        .apply_membership(operation_id, revision)
        .await
        .unwrap();
    assert_eq!(store.leader_barrier().await.unwrap().api_address, None);
    store.shutdown().await.unwrap();

    // The old API port can be taken while the offline store is open.
    // Authenticate on the restarted listener because sessions bind to an origin.
    let daemon = Daemon::start(&work, 0).await;
    let address = daemon.address;
    daemon.login_with_setup(&work, &setup).await;
    let status = daemon.cli(&work, &["node", "control-set"]).await;
    let current = &status["current"];
    let expected =
        json!({"term":current["term"],"index":current["index"],"leader":current["leader"]});
    let request = work.path().join("restore-address.json");
    let operation = Uuid::new_v4().to_string();
    let args = [
        "node",
        "membership",
        request.to_str().unwrap(),
        "--operation-id",
        &operation,
    ];
    std::fs::write(&request, json!({"action":"prepare","expectedRevision":expected,"change":
        {"UpdateEndpoints":{"identity":identity,"endpoints":{"replication":[],"enrolment":[],"api":address},"leaf_spki":null}}}).to_string()).unwrap();
    daemon.cli(&work, &args).await;
    std::fs::write(
        &request,
        json!({"action":"apply","expectedRevision":expected}).to_string(),
    )
    .unwrap();
    daemon.cli(&work, &args).await;
    daemon.stop("-TERM").await;
    let store = open_fixture_replica(&work, OrdinaryRenewal::Disabled).await;
    assert_eq!(
        store.leader_barrier().await.unwrap().api_address,
        Some(address)
    );
    store.shutdown().await.unwrap();
}

async fn join_replication_fixture(
    leader: &Daemon,
    control: &WorkingDirectory,
    host: &WorkingDirectory,
) -> String {
    let offer = leader.cli(control, &["join-token", "create"]).await;
    let file = host.path().join("offer");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&file)
        .unwrap()
        .write_all(offer["joinString"].as_str().unwrap().as_bytes())
        .unwrap();
    let joined = Command::new(BIN)
        .args(["--output", "json", "join", "--state-dir"])
        .arg(host.path().join("state"))
        .arg("--offer-file")
        .arg(&file)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        joined.status.success(),
        "join failed: {}",
        String::from_utf8_lossy(&joined.stderr)
    );
    let joined: Value = serde_json::from_slice(&joined.stdout).unwrap();
    joined["nodeId"].as_str().unwrap().to_owned()
}

async fn learner_request(host: &WorkingDirectory, address: SocketAddr) -> Value {
    let request = Command::new(BIN)
        .args(["--output", "json", "control-request", "--state-dir"])
        .arg(host.path().join("state"))
        .args(["--replication-address", &address.to_string()])
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        request.status.success(),
        "control request failed: {}",
        String::from_utf8_lossy(&request.stderr)
    );
    serde_json::from_slice(&request.stdout).unwrap()
}

async fn start_reporting_host(host: &WorkingDirectory) -> Child {
    let mut child = Daemon::command(host, 0).spawn().unwrap();
    let mut logs = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut observed = Vec::new();
    timeout(TIMEOUT, async {
        while let Some(line) = logs.next_line().await.unwrap() {
            observed.push(line.clone());
            if observed.len() > 32 {
                observed.remove(0);
            }
            let Ok(log) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if log["fields"]["message"] == "node inventory contact established" {
                return;
            }
        }
        panic!("the returning host exited before reporting inventory");
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "the returning host did not report inventory: {error}; logs: {}",
            observed.join("\n")
        )
    });
    child
}

/// Only a service on a machine with earlier software holds another control
/// node back, and this one has no machine yet. A change that keeps none of the
/// current voters stays refused.
#[tokio::test]
async fn a_waiting_service_does_not_hold_back_another_control_node() {
    let control = WorkingDirectory::new();
    let host = WorkingDirectory::new();
    let mut daemon = Daemon::from_child(
        Daemon::replicated_command(&control, 0)
            .args(["--enrolment-bind", "127.0.0.1:0"])
            .spawn()
            .unwrap(),
    )
    .await;
    daemon.login(&control).await;
    let candidate = join_replication_fixture(&daemon, &control, &host).await;
    let shown = daemon.cli(&control, &["node", "show", &candidate]).await;
    let version = shown["version"].as_u64().unwrap().to_string();
    let roles = control.path().join("roles.json");
    std::fs::write(&roles, br#"{"control":true,"host":[]}"#).unwrap();
    let roles = roles.to_str().unwrap();
    #[rustfmt::skip]
    let grant = ["node", "update", &candidate, "--version", &version, "--roles-file", roles];
    daemon.cli(&control, &grant).await;
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let learner = learner_request(&host, reserved.local_addr().unwrap()).await;
    let identity = learner["AddLearner"]["peer"]["identity"].clone();

    let session: Value = serde_json::from_slice(&std::fs::read(&control.session).unwrap()).unwrap();
    let token = session["token"].as_str().unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let send =
        |method: reqwest::Method, path: String, version: Option<u64>, op: Uuid, body: Value| {
            let mut request = client
                .request(method, format!("{}/api/v1{path}", daemon.origin()))
                .bearer_auth(token)
                .header("Operation-Id", op.to_string());
            if let Some(version) = version {
                request = request.header("If-Match", format!("\"{version}\""));
            }
            if !body.is_null() {
                request = request.json(&body);
            }
            async move {
                let response = request.send().await.unwrap();
                let status = response.status().as_u16();
                let body = response.bytes().await.unwrap();
                (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
            }
        };
    let submit = |op, body| {
        let path = "/installation/control-membership".to_owned();
        send(reqwest::Method::PUT, path, None, op, body)
    };
    let current = async || {
        let status = daemon.cli(&control, &["node", "control-set"]).await;
        let current = &status["current"];
        json!({"term":current["term"],"index":current["index"],"leader":current["leader"]})
    };
    let prepare = async |op, change: &Value| {
        let revision = current().await;
        submit(
            op,
            json!({"action":"prepare","expectedRevision":revision,"change":change}),
        )
        .await
    };
    let apply = async |op| {
        let revision = current().await;
        submit(op, json!({"action":"apply","expectedRevision":revision})).await
    };
    let withdraw = async |op, prepared: &Value| {
        let position = &prepared["position"];
        submit(op, json!({"action":"withdraw","intentPosition":position})).await
    };
    let organisation = Uuid::new_v4();
    let owner = json!({"name":"Example","firstOwnerId":Uuid::new_v4(),"setup":null});
    let path = format!("/organisations/{organisation}");
    let (status, body) = send(reqwest::Method::PUT, path, None, Uuid::new_v4(), owner).await;
    assert_eq!(status, 201, "{body}");
    let project = format!("/organisations/{organisation}/projects/{}", Uuid::new_v4());
    let owner = json!({"name":"Web","firstOwnerId":Uuid::new_v4()});
    let (status, body) = send(
        reqwest::Method::PUT,
        project.clone(),
        None,
        Uuid::new_v4(),
        owner,
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let create_service = async || {
        let service = format!("{project}/services/{}", Uuid::new_v4());
        let spec = json!({"spec": common::exchanges::service_spec()});
        let (status, body) = send(
            reqwest::Method::PUT,
            service.clone(),
            None,
            Uuid::new_v4(),
            spec,
        )
        .await;
        assert_eq!(status, 201, "{body}");
        service
    };

    // A repeated operation gets its stored answer, also beside a new service.
    let held = Uuid::new_v4();
    let (status, prepared) = prepare(held, &learner).await;
    assert_eq!(status, 200, "{prepared}");
    create_service().await;
    assert_eq!(prepare(held, &learner).await, (200, prepared.clone()));
    let (status, withdrawn) = withdraw(held, &prepared).await;
    assert_eq!((status, &withdrawn["withdrawn"]), (200, &json!(true)));

    // The control node's own addresses can still change.
    let mut own = identity.clone();
    own["node_id"] = current().await["leader"].clone();
    let endpoints = json!({"UpdateEndpoints":{"identity":own,"leaf_spki":null,
        "endpoints":{"replication":[],"enrolment":[],"api":daemon.address}}});
    let moved = Uuid::new_v4();
    let (status, body) = prepare(moved, &endpoints).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = apply(moved).await;
    assert_eq!(status, 200, "{body}");

    // Another control node can join beside the service.
    let added = Uuid::new_v4();
    let (status, body) = prepare(added, &learner).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = apply(added).await;
    assert_eq!(status, 200, "{body}");

    // The command line passes the explanation of a refusal on.
    let shown = daemon.cli(&control, &["node", "show", &candidate]).await;
    let version = shown["version"].as_u64().unwrap().to_string();
    let output = Command::new(common::client_binary())
        .args(["--api", &daemon.origin(), "--session-file"])
        .arg(&control.session)
        .args(["node", "remove", &candidate, "--version", &version])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    let explained = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{explained}");
    assert!(explained.contains("Remove the learner"), "{explained}");

    // Nobody could finish a change that keeps none of the current voters.
    let (sole, other) = (own["node_id"].as_str().unwrap(), &identity["node_id"]);
    let replace = json!({"Transition":{"voters":[other],
        "departing":{(sole):{"RetainLearner":{"keep_ca":false}}}}});
    let (status, body) = prepare(Uuid::new_v4(), &replace).await;
    assert_eq!((status, &body["code"]), (400, &json!("invalid_request")));

    // The unreachable learner cannot be verified for promotion. Its mode
    // matters to the voter change, but does not stop ordinary service writes.
    let promote = json!({"Transition":{"voters":[sole, other],"departing":{}}});
    let (status, problem) = prepare(Uuid::new_v4(), &promote).await;
    assert_eq!(
        (status, &problem["code"]),
        (503, &json!("renewal_voter_mode_unknown"))
    );
    let detail = problem["detail"].as_str().unwrap();
    assert!(detail.contains(other.as_str().unwrap()), "{detail}");
    assert!(
        detail.contains("Upgrade it") && detail.contains("Start it") && detail.contains("retry"),
        "{detail}"
    );
    create_service().await;

    let left = Uuid::new_v4();
    let (status, body) = prepare(left, &json!({"RemoveLearner":{"identity":identity}})).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = apply(left).await;
    assert_eq!(status, 200, "{body}");
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn store_rolls_back_control_authority_removal() {
    use canaveral_domain::{
        Actor, Applied, Command, CommandV2, CredentialKind, ErrorCode, Fingerprint, Mutation,
        NodeActor, NodeRoles, Operation, Outcome, Store,
    };
    use canaveral_store::replication::{
        MembershipChange, MembershipDomainEffect, MembershipIntent,
    };

    let control = WorkingDirectory::new();
    let host = WorkingDirectory::new();
    let mut daemon = Daemon::from_child(
        Daemon::replicated_command(&control, 0)
            .args(["--enrolment-bind", "127.0.0.1:0"])
            .spawn()
            .unwrap(),
    )
    .await;
    daemon.login(&control).await;
    let candidate = join_replication_fixture(&daemon, &control, &host).await;
    let shown = daemon.cli(&control, &["node", "show", &candidate]).await;
    let version = shown["version"].as_u64().unwrap().to_string();
    let roles = control.path().join("roles.json");
    std::fs::write(&roles, br#"{"control":true,"host":[]}"#).unwrap();
    daemon
        .cli(
            &control,
            &[
                "node",
                "update",
                &candidate,
                "--version",
                &version,
                "--roles-file",
                roles.to_str().unwrap(),
            ],
        )
        .await;
    let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let change = learner_request(&host, reserved.local_addr().unwrap()).await;
    daemon.stop("-TERM").await;

    let session: Value = serde_json::from_slice(&std::fs::read(&control.session).unwrap()).unwrap();
    let actor = Actor::Session(
        CredentialKind::Session
            .verifier(session["token"].as_str().unwrap())
            .unwrap(),
    );
    let store = open_fixture_replica(&control, OrdinaryRenewal::LeaseAware).await;
    let revision = store.view().await.unwrap().committed.revision.unwrap();
    let operation = Uuid::new_v4();
    let change: MembershipChange = serde_json::from_value(change).unwrap();
    let MembershipChange::AddLearner {
        peer,
        ca,
        leaf_spki,
        ..
    } = &change
    else {
        panic!("expected a learner request");
    };
    let snapshot = store.read_control_snapshot().await.unwrap().unwrap();
    let current_ca = snapshot
        .nodes
        .iter()
        .find(|row| row.id == store.identity().node_id)
        .and_then(|row| row.cluster.control_ca.clone())
        .unwrap();
    let mut enrolled = snapshot
        .nodes
        .into_iter()
        .find(|row| row.id == peer.identity.node_id)
        .unwrap();
    let effect = canaverald::ControlDomainEffect;
    let eligible = |node: &canaveral_domain::Node| {
        effect.eligible_learner(Some(node), peer, ca, leaf_spki.as_deref())
    };
    assert!(eligible(&enrolled));
    let mut stale = enrolled.clone();
    stale.cluster.state = canaveral_domain::NodeState::Removed;
    assert!(!eligible(&stale));
    stale = enrolled.clone();
    stale.cluster.incarnation += 1;
    assert!(!eligible(&stale));
    enrolled.cluster.control_ca = Some(current_ca);
    assert!(!canaverald::ControlDomainEffect.eligible_learner(
        Some(&enrolled),
        peer,
        ca,
        leaf_spki.as_deref()
    ));
    store
        .prepare_membership(MembershipIntent {
            operation_id: operation,
            expected_revision: revision,
            change,
        })
        .await
        .unwrap();
    store.apply_membership(operation, revision).await.unwrap();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for node_id in [store.identity().node_id, candidate.parse().unwrap()] {
        let node = NodeActor {
            node_id,
            incarnation: 1,
        };
        for (attempt, mutation) in [
            Mutation::ConfigureNode {
                node,
                name: None,
                roles: Some(NodeRoles::default()),
                budgets: None,
                tenancy: None,
            },
            Mutation::RemoveNode { node, force: false },
        ]
        .into_iter()
        .enumerate()
        {
            let before = store.read_control_snapshot().await.unwrap().unwrap();
            let version = before
                .nodes
                .iter()
                .find(|row| row.id == node_id)
                .unwrap()
                .version;
            let id = Uuid::new_v4();
            let command = Command::V2(CommandV2 {
                actor,
                at,
                operation: Some(Operation {
                    id,
                    fingerprint: Fingerprint::of(b"withdraw control"),
                }),
                if_match: Some(version),
                mutation,
            });
            assert!(matches!(
                store.propose(command).await.unwrap(),
                Outcome::V1(Applied::Rejected(ErrorCode::ControlMembershipRequired))
            ));
            let after = store.read_control_snapshot().await.unwrap().unwrap();
            assert_eq!(before.nodes, after.nodes);
            assert_eq!(before.cursor, after.cursor);
            let renamed = store
                .propose(Command::V2(CommandV2 {
                    actor,
                    at,
                    operation: Some(Operation {
                        id,
                        fingerprint: Fingerprint::of(b"keep control"),
                    }),
                    if_match: Some(version),
                    mutation: Mutation::ConfigureNode {
                        node,
                        name: Some(format!("Control fixture {attempt}")),
                        roles: None,
                        budgets: None,
                        tenancy: None,
                    },
                }))
                .await
                .unwrap();
            assert!(matches!(renamed, Outcome::V1(Applied::Resource(_))));
        }
    }
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn three_daemons_grow_and_fence_lost_quorum() {
    grow_three_daemons(None).await;
}

macro_rules! renewal_update_orders {
    ($($name:ident => $order:expr),+ $(,)?) => {$(
        #[tokio::test]
        async fn $name() {
            grow_three_daemons(Some($order)).await;
        }
    )+};
}

renewal_update_orders! {
    mixed_renewal_modes_order_012 => [0, 1, 2],
    mixed_renewal_modes_order_021 => [0, 2, 1],
    mixed_renewal_modes_order_102 => [1, 0, 2],
    mixed_renewal_modes_order_120 => [1, 2, 0],
    mixed_renewal_modes_order_201 => [2, 0, 1],
    mixed_renewal_modes_order_210 => [2, 1, 0],
}

const MAX_ROLLOUT_WRITE_PAUSE: Duration = Duration::from_secs(1);

fn slow_voter_prepare_refusal(status: u16, body: &str) -> Option<(u64, String)> {
    let problem: Value = serde_json::from_str(body).ok()?;
    if status != 409 || problem["code"] != "operation_conflict" {
        return None;
    }
    let detail = problem["detail"].as_str()?;
    let (_, timing) = detail.rsplit_once(" takes ")?;
    let (observed, limit) = timing.split_once(" ms to store a change, and with ")?;
    let (limit, _) = limit.split_once(" ms or more it cannot vote.")?;
    let observed: u64 = observed.parse().ok()?;
    let limit: u64 = limit.parse().ok()?;
    (observed >= limit).then(|| (observed, detail.to_owned()))
}

#[test]
fn rollout_retries_only_the_slow_voter_prepare_refusal() {
    let detail = "Joined node (id) takes 195 ms to store a change, and with 150 ms or more it cannot vote. If it was unreachable a moment ago, try again in two minutes.";
    let slow = json!({"code":"operation_conflict","detail":detail}).to_string();
    assert_eq!(
        slow_voter_prepare_refusal(409, &slow),
        Some((195, detail.to_owned()))
    );
    assert_eq!(slow_voter_prepare_refusal(503, &slow), None);
    assert_eq!(
        slow_voter_prepare_refusal(
            409,
            r#"{"code":"operation_conflict","detail":"Operation ID already used for different intent"}"#
        ),
        None
    );
}

async fn check_rollout_accepted_write(elapsed: Duration, describe: impl AsyncFnOnce() -> String) {
    if elapsed <= MAX_ROLLOUT_WRITE_PAUSE {
        return;
    }
    panic!("{}", describe().await);
}

#[tokio::test]
#[should_panic(expected = "ordinary write stalled")]
async fn an_ordinary_rollout_write_has_the_same_limit_without_a_probe() {
    check_rollout_accepted_write(Duration::from_secs(3), async || {
        "ordinary write stalled".into()
    })
    .await;
}

/// Sample real operator-style writes without using the membership operator's
/// receipt budget. One ordinary account covers one timed voter change.
async fn rollout_probe_account(
    client: &Client,
    address: SocketAddr,
    operator: &str,
) -> (String, Uuid) {
    let organisation = Uuid::new_v4();
    let setup = canaveral_domain::CredentialKind::Setup.generate().unwrap();
    let put = |path: String, body: Value| {
        client
            .put(format!("http://{address}/api/v1{path}"))
            .header("Operation-Id", Uuid::new_v4().to_string())
            .json(&body)
    };
    let created = put(
        format!("/organisations/{organisation}"),
        json!({
            "name": "Renewal rollout",
            "firstOwnerId": Uuid::new_v4(),
            "setup": {"id": Uuid::new_v4(), "token": setup}
        }),
    )
    .bearer_auth(operator)
    .send()
    .await
    .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    let redeemed = put(
        "/auth/setup".into(),
        json!({"token": setup, "displayName": "Renewal probe", "password": PASSWORD}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(redeemed.status(), 201, "{}", redeemed.text().await.unwrap());
    let account: Value = redeemed.json().await.unwrap();
    let signed_in = put(
        format!("/auth/sessions/{}", Uuid::new_v4()),
        json!({"accountId": account["id"], "password": PASSWORD, "delivery": "bearer"}),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(
        signed_in.status(),
        201,
        "{}",
        signed_in.text().await.unwrap()
    );
    let session: Value = signed_in.json().await.unwrap();
    (session["token"].as_str().unwrap().to_owned(), organisation)
}

/// Wait for a sampled controller to see the same leader and ordered roster.
async fn wait_for_rollout_frontier(work: &WorkingDirectory, leader: &Value, index: u64) {
    timeout(TIMEOUT, async {
        loop {
            let status = work.local_status().await;
            if status["raftLeader"]["nodeId"] == leader["nodeId"]
                && status["raftLeader"]["term"] == leader["term"]
                && status["lastApplied"]
                    .as_u64()
                    .is_some_and(|applied| applied >= index)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("control did not apply through {index} under {leader}"));
}

async fn grow_three_daemons(order: Option<[usize; 3]>) {
    let mixed = order.is_some();
    let started = Instant::now();
    let seed: u64 = std::env::var("CANAVERAL_TEST_SEED")
        .map_or(Ok(1729), |value| value.parse())
        .unwrap();
    eprintln!("three-daemon scenario seed {seed}, renewal order {order:?}");
    let control = WorkingDirectory::new();
    let hosts = [WorkingDirectory::new(), WorkingDirectory::new()];
    let modes = std::cell::Cell::new([mixed.then_some(false), None, None]);
    let legacy_probe = std::cell::Cell::new(mixed);
    let start = |phase: &str, work: &WorkingDirectory, api: u16, raft: u16, join: u16| {
        eprintln!("{phase}: API {api}, Raft {raft}, enrolment {join}");
        let mut command = Daemon::command(work, api);
        let index = if work.path() == control.path() {
            0
        } else if work.path() == hosts[0].path() {
            1
        } else {
            2
        };
        if index == 0 && legacy_probe.get() {
            command.env("CANAVERAL_TEST_LEGACY_RENEWAL_PROBE", "1");
        } else {
            command.env_remove("CANAVERAL_TEST_LEGACY_RENEWAL_PROBE");
        }
        match modes.get()[index] {
            Some(mode) => {
                command.env("CANAVERAL_CORE_ORDINARY_RENEWAL", mode.to_string());
            }
            None => {
                command.env_remove("CANAVERAL_CORE_ORDINARY_RENEWAL");
            }
        }
        command
            .args([
                "--replication-bind",
                &format!("127.0.0.1:{raft}"),
                "--enrolment-bind",
                &format!("127.0.0.1:{join}"),
            ])
            .spawn()
            .unwrap()
    };
    let reserved = voter_ports::reserve();
    let [api, raft, join] = reserved
        .each_ref()
        .map(|socket| socket.local_addr().unwrap().port());
    drop(reserved);
    let mut leader = Daemon::from_child(start("bootstrap", &control, api, raft, join)).await;
    let provision: Value = serde_json::from_slice(
        &std::fs::read(control.path().join("state/replica-bootstrap.json")).unwrap(),
    )
    .unwrap();
    let bound: SocketAddr = provision["bind"].as_str().unwrap().parse().unwrap();
    assert!(bound.ip().is_loopback());
    assert_eq!(bound.port(), raft);
    leader.login(&control).await;
    let offline_host = WorkingDirectory::new();
    let offline_id = join_replication_fixture(&leader, &control, &offline_host).await;
    let session: Value = serde_json::from_slice(&std::fs::read(&control.session).unwrap()).unwrap();
    let token = session["token"].as_str().unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let submit = |addr: SocketAddr, op: Uuid, body: Value| {
        client
            .put(format!(
                "http://{addr}/api/v1/installation/control-membership"
            ))
            .bearer_auth(token)
            .header("Operation-Id", op.to_string())
            .json(&body)
            .send()
    };
    let revision = |status: Value| {
        let current = &status["current"];
        json!({"term":current["term"],"index":current["index"],"leader":current["leader"]})
    };
    let control_set = |addr| {
        let client = &client;
        async move {
            timeout(TIMEOUT, async {
                loop {
                    let response = client
                        .get(format!("http://{addr}/api/v1/installation/control-set"))
                        .bearer_auth(token)
                        .send()
                        .await
                        .unwrap();
                    if response.status() == 200 {
                        return response.json::<Value>().await.unwrap();
                    }
                    assert_eq!(response.status(), 503, "{}", response.text().await.unwrap());
                    tokio::time::sleep(Duration::from_millis(70 + seed % 61)).await;
                }
            })
            .await
            .expect("control set did not reach a verified quorum")
        }
    };
    let status = control_set(leader.address).await;
    let leader_id = status["current"]["voterSets"][0][0].clone();
    let expected = revision(status);
    let request = control.path().join("membership.json");
    let change = json!({"UpdateEndpoints": {
        "identity": {"installation_id": leader.cli(&control, &["join-token","material"]).await["installationId"],
            "node_id": leader_id, "incarnation": 1, "epoch": 1},
        "endpoints": {"replication": [format!("127.0.0.1:{raft}")],
            "enrolment": [leader.enrolment.unwrap().to_string()], "api": leader.address.to_string()},
        "leaf_spki": null
    }});
    let operation = Uuid::new_v4().to_string();
    std::fs::write(
        &request,
        json!({"action":"prepare","expectedRevision":expected,"change":change}).to_string(),
    )
    .unwrap();
    let args = [
        "node",
        "membership",
        request.to_str().unwrap(),
        "--operation-id",
        &operation,
    ];
    let pending = leader.cli(&control, &args).await;
    std::fs::write(
        &request,
        json!({"action":"withdraw","intentPosition":pending["position"]}).to_string(),
    )
    .unwrap();
    let withdrawn = leader.cli(&control, &args).await;
    assert_eq!(withdrawn["withdrawn"], true);
    assert_eq!(leader.cli(&control, &args).await, withdrawn);
    let mut voters = vec![leader_id];
    let roles = control.path().join("roles.json");
    std::fs::write(&roles, br#"{"control":true,"host":[]}"#).unwrap();
    let mut replicas = Vec::new();
    for host in &hosts {
        let id = join_replication_fixture(&leader, &control, host).await;
        let id = id.as_str();
        voters.push(json!(id));
        let shown = leader.cli(&control, &["node", "show", id]).await;
        let version = shown["version"].as_u64().unwrap().to_string();
        leader
            .cli(
                &control,
                &[
                    "node",
                    "update",
                    id,
                    "--version",
                    &version,
                    "--roles-file",
                    roles.to_str().unwrap(),
                ],
            )
            .await;
        if replicas.is_empty() {
            let voter = voters[0].as_str().unwrap();
            let endpoint = format!("{}/api/v1/nodes/{voter}", leader.origin());
            for request in [
                client
                    .patch(&endpoint)
                    .json(&json!({"roles":{"control":false,"host":[]}})),
                client.delete(&endpoint),
            ] {
                // The leader reports as well, and each report gives it a new
                // version.
                let response = timeout(TIMEOUT, async {
                    loop {
                        let shown = leader.cli(&control, &["node", "show", voter]).await;
                        let response = request
                            .try_clone()
                            .unwrap()
                            .bearer_auth(token)
                            .header("If-Match", format!("\"{}\"", shown["version"]))
                            .header("Operation-Id", Uuid::new_v4().to_string())
                            .send()
                            .await
                            .unwrap();
                        if response.status() != 412 {
                            break response;
                        }
                    }
                })
                .await
                .unwrap();
                assert_eq!(response.status(), 409);
                assert_eq!(
                    response.json::<Value>().await.unwrap()["code"],
                    "control_membership_required"
                );
            }
        }
        // Reserve all three endpoints while the leader still owns its ports.
        // A port-zero bind after its SIGKILL could steal a committed address.
        let reserved = voter_ports::reserve();
        let [api, address, join] = reserved
            .each_ref()
            .map(|socket| socket.local_addr().unwrap());
        let raft = address.port();
        let change = learner_request(host, address).await;
        let expected = revision(control_set(leader.address).await);
        if replicas.is_empty() {
            let mut foreign_pin = change.clone();
            foreign_pin["AddLearner"]["leaf_spki"] = json!([0]);
            let refused = submit(
                leader.address,
                Uuid::new_v4(),
                json!({"action":"prepare","expectedRevision":expected,"change":foreign_pin}),
            )
            .await
            .unwrap();
            assert_eq!(refused.status(), 404);
            let probe = Uuid::new_v4();
            let prepared = submit(
                leader.address,
                probe,
                json!({"action":"prepare","expectedRevision":expected,"change":change}),
            )
            .await
            .unwrap();
            assert_eq!(prepared.status(), 200);
            let prepared: Value = prepared.json().await.unwrap();
            let shown = leader.cli(&control, &["node", "show", id]).await;
            let refused = client
                .patch(format!("{}/api/v1/nodes/{id}", leader.origin()))
                .bearer_auth(token)
                .header("If-Match", format!("\"{}\"", shown["version"]))
                .header("Operation-Id", Uuid::new_v4().to_string())
                .json(&json!({"roles":{"control":false,"host":[]}}))
                .send()
                .await
                .unwrap();
            assert_eq!(refused.status(), 403, "{}", refused.text().await.unwrap());
            assert_eq!(refused.json::<Value>().await.unwrap()["code"], "forbidden");
            let refused = client
                .delete(format!("{}/api/v1/nodes/{id}", leader.origin()))
                .bearer_auth(token)
                .header("If-Match", format!("\"{}\"", shown["version"]))
                .header("Operation-Id", Uuid::new_v4().to_string())
                .send()
                .await
                .unwrap();
            assert_eq!(refused.status(), 403, "{}", refused.text().await.unwrap());
            assert_eq!(refused.json::<Value>().await.unwrap()["code"], "forbidden");
            assert_eq!(leader.cli(&control, &["node", "show", id]).await, shown);
            let cancelled = submit(
                leader.address,
                probe,
                json!({"action":"withdraw","intentPosition":prepared["position"]}),
            )
            .await
            .unwrap();
            assert_eq!(cancelled.status(), 200);
        }
        let op = Uuid::new_v4();
        let prepared = submit(
            leader.address,
            op,
            json!({"action":"prepare","expectedRevision":expected,"change":change}),
        )
        .await
        .unwrap();
        assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
        let applied = submit(
            leader.address,
            op,
            json!({"action":"apply","expectedRevision":expected}),
        )
        .await
        .unwrap();
        assert_eq!(applied.status(), 200, "{}", applied.text().await.unwrap());
        let admission: Value = applied.json().await.unwrap();
        let restart_before_catch_up = replicas.is_empty();
        let leader_api = leader.address.port();
        let leader_enrolment = leader.enrolment.unwrap().port();
        if restart_before_catch_up {
            // Persist the verified admission over enrolment TLS before
            // bringing up any Raft listener for the learner.
            let mut member = start_reporting_host(host).await;
            member.kill().await.unwrap();
            let record: Value = serde_json::from_slice(
                &std::fs::read(host.path().join("state/node-enrolment.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(record["checkpoint"]["position"], admission["position"]);
            leader.kill().await;
        }
        drop(reserved);
        std::fs::write(
            &host.config,
            json!({"installed_join":true,"control":true,"host":false,"replication_bind":address})
                .to_string(),
        )
        .unwrap();
        host.stage_managed_join().await;
        let mut daemon =
            Daemon::from_child(start("add learner", host, api.port(), raft, join.port())).await;
        assert_eq!(daemon.address, api);
        assert_eq!(daemon.enrolment, Some(join));
        let join = join.port();
        if restart_before_catch_up {
            let learner_api = daemon.address.port();
            timeout(TIMEOUT, async {
                loop {
                    let status = host.local_status().await;
                    if status["raftRunning"] == true {
                        assert!(status["lastApplied"].is_null());
                        assert_eq!(status["controlJoinRole"], "unverified");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("the empty learner did not publish local status");
            daemon.kill().await;
            daemon =
                Daemon::from_child(start("restart learner", host, learner_api, raft, join)).await;
            assert!(host.local_status().await["lastApplied"].is_null());
            leader = Daemon::from_child(start(
                "restart before catch-up",
                &control,
                leader_api,
                bound.port(),
                leader_enrolment,
            ))
            .await;
            timeout(TIMEOUT, async {
                loop {
                    let status = host.local_status().await;
                    if status["controlJoinRole"] == "learner" {
                        assert_eq!(status["raftRunning"], true);
                        assert!(
                            status["lastApplied"].as_u64().unwrap()
                                >= admission["position"]["index"].as_u64().unwrap()
                        );
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .expect("restarted learner did not catch up");
        }
        let expected = revision(control_set(leader.address).await);
        let change = json!({"UpdateEndpoints": {
            "identity": change["AddLearner"]["peer"]["identity"],
            "endpoints": {
                "replication": [format!("127.0.0.1:{raft}")],
                "enrolment": [format!("127.0.0.1:{join}")],
                "api": daemon.address.to_string()
            },
            "leaf_spki": null
        }});
        let op = Uuid::new_v4();
        let staged = submit(
            leader.address,
            op,
            json!({"action":"prepare","expectedRevision":expected,"change":change}),
        )
        .await
        .unwrap();
        assert_eq!(staged.status(), 200, "{}", staged.text().await.unwrap());
        let applied = submit(
            leader.address,
            op,
            json!({"action":"apply","expectedRevision":expected}),
        )
        .await
        .unwrap();
        assert_eq!(applied.status(), 200, "{}", applied.text().await.unwrap());
        replicas.push((daemon, raft, join));
    }

    let refusal = std::cell::RefCell::new(String::new());
    let follow = |live: Vec<SocketAddr>, op, body: Value| {
        let (submit, refusal) = (&submit, &refusal);
        async move {
            let mut candidates = live.iter().copied().cycle();
            let mut target = candidates.next().unwrap();
            timeout(TIMEOUT, async {
                loop {
                    match submit(target, op, body.clone()).await {
                        Ok(response) if response.status() != 503 => return response,
                        Ok(response) => {
                            let hint = response
                                .headers()
                                .get("canaveral-leader")
                                .and_then(|value| value.to_str().ok())
                                .and_then(|value| value.parse::<SocketAddr>().ok());
                            target = hint
                                .filter(|address| live.contains(address))
                                .unwrap_or_else(|| candidates.next().unwrap());
                            let problem = response.text().await.unwrap_or_default();
                            refusal.replace(format!("{body}: {problem}"));
                        }
                        Err(error) if error.is_connect() || error.is_timeout() => {
                            target = candidates.next().unwrap();
                        }
                        Err(error) => panic!("membership request failed: {error}"),
                    }
                    tokio::time::sleep(Duration::from_millis(70 + seed % 61)).await;
                }
            })
            .await
            .expect("membership request could not reach a verified leader")
        }
    };
    let ca_files: std::collections::BTreeMap<_, _> = std::iter::once((&leader, &control))
        .chain(
            replicas
                .iter()
                .zip(&hosts)
                .map(|((daemon, _, _), work)| (daemon, work)),
        )
        .map(|(daemon, work)| (daemon.address, work.path().join("state/control-ca.json")))
        .collect();
    let finalize = |live: Vec<SocketAddr>, op, expected: Value, mut probe_failure| {
        let control_set = &control_set;
        let follow = &follow;
        let submit = &submit;
        let ca_files = &ca_files;
        let refusal = &refusal;
        async move {
            let mut committed_archive = false;
            timeout(TIMEOUT, async {
                loop {
                    let current = control_set(live[0]).await;
                    let retry = current["pending"]["jointRevision"]
                        .as_object()
                        .map_or_else(|| expected.clone(), |value| json!(value));
                    let applied = follow(
                        live.clone(),
                        op,
                        json!({"action":"apply","expectedRevision":retry}),
                    )
                    .await;
                    if applied.status() == 200 {
                        assert!(committed_archive, "finalized without a committed archive");
                        break;
                    }
                    let answering: SocketAddr = format!(
                        "{}:{}",
                        applied.url().host_str().unwrap(),
                        applied.url().port().unwrap()
                    )
                    .parse()
                    .unwrap();
                    assert_eq!(applied.status(), 409, "{}", applied.text().await.unwrap());
                    let problem: Value = applied.json().await.unwrap();
                    if problem["code"] == "control_checkpoint_required" {
                        let current = control_set(live[0]).await;
                        let position = &current["pending"]["checkpointRequired"];
                        assert!(position.is_object());
                        let archive = json!({"action":"archive","position":position});
                        if probe_failure {
                            let ca = &ca_files[&answering];
                            let held = ca.with_extension("held");
                            std::fs::rename(ca, &held).unwrap();
                            let refused = submit(answering, op, archive.clone()).await;
                            std::fs::rename(&held, ca).unwrap();
                            let refused = refused.unwrap();
                            assert_eq!(refused.status(), 503);
                            let problem: Value = refused.json().await.unwrap();
                            assert_eq!(problem["code"], "unavailable");
                            assert!(
                                problem["detail"]
                                    .as_str()
                                    .unwrap()
                                    .contains("local_ca_unavailable")
                            );
                            let report = control_set(answering).await;
                            let failure = &report["pending"]["archiveFailure"];
                            assert_eq!(&failure["position"], position);
                            assert_eq!(failure["reason"], "local_ca_unavailable");
                            assert!(!failure["missingSigners"].as_object().unwrap().is_empty());
                            probe_failure = false;
                        }
                        let archived = follow(live.clone(), op, archive.clone()).await;
                        if archived.status() == 200 {
                            let receipt: Value = archived.json().await.unwrap();
                            assert_eq!(&receipt["position"], position);
                            let replay = follow(live.clone(), op, archive).await;
                            assert_eq!(replay.status(), 200, "{}", replay.text().await.unwrap());
                            assert_eq!(replay.json::<Value>().await.unwrap(), receipt);
                            committed_archive = true;
                        } else {
                            assert_eq!(
                                archived.status(),
                                409,
                                "{}",
                                archived.text().await.unwrap()
                            );
                            let problem = archived.json::<Value>().await.unwrap();
                            assert_eq!(problem["code"], "control_checkpoint_required");
                        }
                    } else {
                        assert_eq!(problem["code"], "operation_conflict");
                        refusal.replace(format!("{problem}: {}", control_set(live[0]).await));
                    }
                    tokio::time::sleep(Duration::from_millis(70 + seed % 61)).await;
                }
            })
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "voter transition {op} did not finish; last refusal {}",
                    refusal.borrow()
                )
            });
        }
    };
    let mut live = vec![leader.address];
    live.extend(replicas.iter().map(|(daemon, _, _)| daemon.address));
    let expected = revision(control_set(leader.address).await);
    let op = Uuid::new_v4();
    let prepare = json!({"action":"prepare","expectedRevision":expected,
        "change":{"Transition":{"voters":voters,"departing":{}}}});
    for attempt in 1..=4 {
        let response = follow(live.clone(), op, prepare.clone()).await;
        let status = response.status();
        if status == 200 {
            break;
        }
        let body = response.text().await.unwrap();
        if let Some((millis, detail)) = slow_voter_prepare_refusal(status.as_u16(), &body) {
            eprintln!(
                "prepare {op} attempt {attempt}/4 refused a slow voter ({millis} ms): {detail}"
            );
            if attempt < 4 {
                tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                continue;
            }
        }
        panic!("prepare {op} attempt {attempt}/4 returned {status}: {body}");
    }
    finalize(live.clone(), op, expected.clone(), !mixed).await;
    if mixed {
        use std::{cell::Cell, rc::Rc};

        // Each successful sample consumes an operation receipt. Sample new writes
        // more slowly than attempts on the same operation during a refusal.
        const WRITE_INTERVAL: Duration = Duration::from_millis(300);
        const RETRY_INTERVAL: Duration = Duration::from_millis(100);
        // The opted-out leader checks for a successor every two seconds.
        // Allow several checks and time for a Raft election to settle.
        const RESTART_CONVERGENCE: Duration = Duration::from_secs(8);
        let write = |address: SocketAddr,
                     settled: Rc<Cell<bool>>,
                     probe: Option<(String, Uuid)>,
                     label: String,
                     stage: Rc<Cell<&'static str>>,
                     leader: Value| {
            let (client, control) = (&client, &control);
            async move {
                let mut longest = Duration::ZERO;
                let mut refusals = Vec::new();
                loop {
                    let id = Uuid::new_v4();
                    let member = Uuid::new_v4();
                    let (token, path, body) = match &probe {
                        Some((token, organisation)) => (
                            token.as_str(),
                            format!("/organisations/{organisation}/projects/{id}"),
                            json!({"name":"During a renewal rollout","firstOwnerId":member}),
                        ),
                        None => (
                            token,
                            format!("/organisations/{id}"),
                            json!({"name":"During a renewal rollout","firstOwnerId":member,"setup":null}),
                        ),
                    };
                    let operation = Uuid::new_v4().to_string();
                    let from = stage.get();
                    let started = Instant::now();
                    let mut refused = false;
                    let finished = timeout(TIMEOUT, async {
                        loop {
                            let after_final = settled.get();
                            let response = client
                                .put(format!("http://{address}/api/v1{path}"))
                                .bearer_auth(token)
                                .header("Operation-Id", &operation)
                                .json(&body)
                                .send()
                                .await
                                .unwrap();
                            let status = response.status();
                            if status == 201 {
                                break after_final;
                            }
                            let hint = response
                                .headers()
                                .get("canaveral-leader")
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_owned);
                            let problem = response.text().await.unwrap();
                            let refusal_time = started.elapsed();
                            eprintln!(
                                "{label} write at {address} refused after {refusal_time:?}, \
                                 after finalization={after_final}, leader hint={hint:?}: {problem}"
                            );
                            assert_eq!(status, 503, "{problem}");
                            assert!(
                                !after_final,
                                "write refused after the voter change: {problem}"
                            );
                            let error: Value = serde_json::from_str(&problem).unwrap();
                            assert_eq!(error["code"], "unavailable", "{problem}");
                            refused = true;
                            refusals.push((refusal_time, after_final, hint, problem));
                            tokio::time::sleep(RETRY_INTERVAL).await;
                        }
                    })
                    .await
                    .expect("control did not accept a write during the renewal rollout");
                    let elapsed = started.elapsed();
                    if refused {
                        longest = longest.max(elapsed);
                    } else {
                        check_rollout_accepted_write(elapsed, async || {
                            let after = &control.local_status().await["raftLeader"];
                            let to = stage.get();
                            format!(
                                "{label} write at {address} stalled for {elapsed:?} from {from} to {to}; Raft leader before {leader}, after {after}",
                            )
                        }).await;
                    }
                    if finished {
                        return (longest, refusals);
                    }
                    tokio::time::sleep(WRITE_INTERVAL).await;
                }
            }
        };
        let initial_leader = wait_for_raft_leader(&control, |leader| leader["term"].is_u64()).await;
        write(
            leader.address,
            Rc::new(Cell::new(true)),
            None,
            "legacy mode".into(),
            Rc::new(Cell::new("established roster")),
            initial_leader,
        )
        .await;
        timeout(TIMEOUT, async {
            loop {
                if control.local_status().await["containerPlacement"]["reason"]
                    == "ordinary_renewal_disabled"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the disabled leader did not report its mode");

        timeout(TIMEOUT, async {
            loop {
                if hosts[0].local_status().await["containerPlacement"]["reason"]
                    == "ordinary_renewal_waiting_for_voters"
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("an automatic follower must remain passive under the legacy leader");

        // Install the current probe before the configuration-only matrix.
        legacy_probe.set(false);
        let first = (
            leader.address.port(),
            raft,
            leader.enrolment.unwrap().port(),
        );
        leader.kill().await;
        leader = Daemon::from_child(start(
            "upgrade the legacy control probe",
            &control,
            first.0,
            first.1,
            first.2,
        ))
        .await;
        // Leave the same three daemons and their databases in place throughout.
        let order = order.expect("an update order for mixed modes");
        let next = replicas
            .iter()
            .map(|(daemon, raft, join)| (daemon.address.port(), *raft, *join))
            .collect::<Vec<_>>();
        let ports = [first, next[0], next[1]];
        let works = [&control, &hosts[0], &hosts[1]];
        let exercise_voter_changes = |phase: &'static str| {
            let client = &client;
            let (live, voters, control, control_set, follow, finalize, write) = (
                &live,
                &voters,
                &control,
                &control_set,
                &follow,
                &finalize,
                &write,
            );
            async move {
                // Keep the first daemon a voter so all probes enter at the same endpoint.
                // Keep the demoted voter's CA so it can return as a learner.
                let current_leader =
                    wait_for_raft_leader(control, |leader| leader["nodeId"].is_string()).await;
                let departing = voters[1..]
                    .iter()
                    .find(|voter| **voter != current_leader["nodeId"])
                    .unwrap();
                let without: Vec<_> = voters
                    .iter()
                    .filter(|voter| *voter != departing)
                    .cloned()
                    .collect();
                let changes = [
                    (
                        "demote",
                        json!({"Transition":{"voters":without,
                        "departing":{(departing.as_str().unwrap()):{"RetainLearner":{"keep_ca":true}}}}}),
                    ),
                    (
                        "promote",
                        json!({"Transition":{"voters":voters,"departing":{}}}),
                    ),
                ];
                let mut windows = [Duration::ZERO; 2];
                for ((action, change), longest) in changes.into_iter().zip(&mut windows) {
                    let before =
                        wait_for_raft_leader(control, |leader| leader["term"].is_u64()).await;
                    let expected = revision(control_set(live[0]).await);
                    let op = Uuid::new_v4();
                    let leader = voters
                        .iter()
                        .position(|voter| voter == &before["nodeId"])
                        .unwrap();
                    let follower = voters
                        .iter()
                        .position(|voter| voter != &before["nodeId"] && voter != departing)
                        .unwrap();
                    let follower_probe = rollout_probe_account(client, live[leader], token).await;
                    let leader_probe = rollout_probe_account(client, live[leader], token).await;
                    let settled = Rc::new(Cell::new(false));
                    let stage = Rc::new(Cell::new("prepare"));
                    let transition = async {
                        let prepared = follow(
                            live.clone(),
                            op,
                            json!({"action":"prepare","expectedRevision":expected,"change":change}),
                        )
                        .await;
                        assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
                        stage.set("apply and finalize");
                        finalize(live.clone(), op, expected, false).await;
                        stage.set("apply final roster on the follower");
                        let final_index = control_set(live[leader]).await["current"]["index"]
                            .as_u64()
                            .unwrap();
                        // The activation window lasts until the forwarding
                        // voter has applied the committed final roster.
                        wait_for_rollout_frontier(works[follower], &before, final_index).await;
                        stage.set("final roster applied");
                        settled.set(true);
                    };
                    // Both writers start before prepare. Use separate receipt budgets.
                    let ((forwarded, follower_refusals), (direct, leader_refusals), ()) = tokio::join!(
                        biased;
                        write(
                            live[follower], settled.clone(), Some(follower_probe),
                            format!("{phase} {action} forwarded"), stage.clone(), before.clone(),
                        ),
                        write(
                            live[leader], settled.clone(), Some(leader_probe),
                            format!("{phase} {action} direct"), stage.clone(), before.clone(),
                        ),
                        transition
                    );
                    let after = control_set(live[0]).await;
                    assert_eq!(
                        after["current"]["leader"], before["nodeId"],
                        "{phase} {action}"
                    );
                    assert_eq!(after["current"]["term"], before["term"], "{phase} {action}");
                    let current =
                        wait_for_raft_leader(control, |leader| leader["term"].is_u64()).await;
                    assert_eq!(current["nodeId"], before["nodeId"], "{phase} {action}");
                    assert_eq!(current["term"], before["term"], "{phase} {action}");
                    assert!(after["pending"].is_null(), "{after}");
                    eprintln!(
                        "seed {seed} {phase} {action}: forwarded write refusal {forwarded:?}, \
                         direct leader refusal {direct:?}, follower {}, Raft leader {} term {} \
                         before, final entry leader {} term {}, refusals \
                         (elapsed, after finalization, leader hint, problem): follower {follower_refusals:?}, \
                         leader {leader_refusals:?}",
                        voters[follower],
                        before["nodeId"],
                        before["term"],
                        after["current"]["leader"],
                        after["current"]["term"]
                    );
                    *longest = forwarded.max(direct);
                    assert!(
                        *longest <= MAX_ROLLOUT_WRITE_PAUSE,
                        "{phase} {action} refused writes for {forwarded:?} on the follower \
                         and {direct:?} on the leader"
                    );
                }
                windows
            }
        };
        let mut baseline: Option<[Duration; 2]> = None;
        let mut longest = Duration::ZERO;
        for (phase, target, indices) in [
            ("set up explicit off", Some(false), [1, 2, 0]),
            ("roll on", None, order),
            ("roll off", Some(false), order),
            ("roll back on", None, order),
        ] {
            for (step, index) in indices.into_iter().enumerate() {
                let mut configured = modes.get();
                if configured[index] == target {
                    continue;
                }
                configured[index] = target;
                modes.set(configured);
                let before_restart =
                    wait_for_raft_leader(&control, |leader| leader["term"].is_u64()).await;
                let daemon = if index == 0 {
                    &mut leader
                } else {
                    &mut replicas[index - 1].0
                };
                daemon.kill().await;
                if before_restart["nodeId"] == voters[index] {
                    let term = before_restart["term"].as_u64().unwrap();
                    wait_for_raft_leader(works[(index + 1) % 3], |leader| {
                        leader["nodeId"] != voters[index]
                            && leader["term"].as_u64().is_some_and(|next| next > term)
                    })
                    .await;
                }
                let (api, raft, join) = ports[index];
                *daemon = Daemon::from_child(start(
                    "roll renewal configuration",
                    works[index],
                    api,
                    raft,
                    join,
                ))
                .await;
                let convergence = Instant::now();
                timeout(TIMEOUT, async {
                    loop {
                        let current = control.local_status().await;
                        let current = &current["raftLeader"]["nodeId"];
                        if let Some(selected) = voters.iter().position(|voter| voter == current) {
                            let enabled = configured.iter().filter(|mode| mode.is_none()).count();
                            let acceptable: &[&str] = if configured[selected] == Some(false) {
                                if enabled >= 2 {
                                    // The off leader can hand over to a caught-up enabled majority.
                                    &[]
                                } else {
                                    &["disabled"]
                                }
                            } else if enabled == 3 {
                                &["enabled"]
                            } else if enabled == 2 {
                                // Whether this roster has already activated depends on its history.
                                &["waiting_for_voters", "enabled"]
                            } else {
                                &["waiting_for_voters"]
                            };
                            let report =
                                std::fs::read(works[selected].path().join("run/status.json"))
                                    .ok()
                                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                            if let Some(report) = report {
                                if report["leaderRenewal"]
                                    .as_str()
                                    .is_some_and(|mode| acceptable.contains(&mode))
                                {
                                    assert!(report["renewalRosterPin"].is_null());
                                    break;
                                }
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                })
                .await
                .expect("the leader did not report its renewal readiness");
                // Follow a possible hand-over to the newest term before
                // measuring a voter change in a single term.
                let frontier = control_set(live[0]).await["current"]["index"]
                    .as_u64()
                    .unwrap();
                let elected = timeout(RESTART_CONVERGENCE, async {
                    loop {
                        let elected =
                            wait_for_raft_leader(&control, |leader| leader["term"].is_u64()).await;
                        let mut ready = true;
                        for work in works {
                            let status = work.local_status().await;
                            ready &= status["raftLeader"] == elected
                                && status["lastApplied"].as_u64().is_some_and(|index| index >= frontier);
                        }
                        if ready && control.local_status().await["raftLeader"] == elected {
                            break elected;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!(
                    "{phase} restart of voter {} did not settle through {frontier}; leader before restart {before_restart}",
                    voters[index]
                ));
                eprintln!(
                    "seed {seed} {phase} restart of voter {}: settled in {:?} at roster frontier {frontier}; Raft leader before restart {before_restart}, after {elected}",
                    voters[index],
                    convergence.elapsed(),
                );
                for &address in &live {
                    let (refused, problems) = write(
                        address,
                        Rc::new(Cell::new(true)),
                        None,
                        format!("{phase} after restarting {}", voters[index]),
                        Rc::new(Cell::new("established roster")),
                        elected.clone(),
                    )
                    .await;
                    assert_eq!(
                        refused,
                        Duration::ZERO,
                        "steady write at {address}: {problems:?}"
                    );
                }

                if phase != "set up explicit off"
                    && ((target.is_none() && step == 1) || target == Some(false))
                {
                    let windows = exercise_voter_changes(phase).await;
                    let baseline = baseline.expect("all-off baseline was measured first");
                    for (step, (trial, reference)) in windows.into_iter().zip(baseline).enumerate()
                    {
                        assert!(
                            trial <= reference + MAX_ROLLOUT_WRITE_PAUSE,
                            "{phase} voter change {step} refused writes for {trial:?}; \
                             the all-off control was {reference:?}"
                        );
                        longest = longest.max(trial);
                    }
                }
            }
            if phase == "set up explicit off" {
                assert!(modes.get().iter().all(|mode| *mode == Some(false)));
                baseline = Some(exercise_voter_changes("all-off baseline").await);
            }
        }
        eprintln!(
            "renewal order {order:?} seed {seed}: longest mixed-mode write refusal {longest:?}, \
             all-off baseline {:?}",
            baseline.unwrap()
        );
        let current_leader = wait_for_raft_leader(&control, |leader| leader["term"].is_u64()).await;
        if current_leader["nodeId"] == voters[0] {
            leader.kill().await;
            wait_for_raft_leader(&hosts[0], |leader| voters[1..].contains(&leader["nodeId"])).await;
            let (api, raft, join) = ports[0];
            leader = Daemon::from_child(start(
                "follow first voter demotion",
                &control,
                api,
                raft,
                join,
            ))
            .await;
        }
        let survivors = [replicas[0].0.address, replicas[1].0.address];
        let before = revision(control_set(survivors[0]).await);
        let retire = Uuid::new_v4();
        let departed = voters[0].as_str().unwrap();
        // Keep the CA because a demoted first voter with a revoked CA
        // cannot reopen its original provisioning as a learner.
        let change = json!({"Transition":{"voters":&voters[1..],
            "departing":{(departed):{"RetainLearner":{"keep_ca":true}}}}});
        let prepared = follow(
            survivors.to_vec(),
            retire,
            json!({
                "action":"prepare","expectedRevision":before,"change":change
            }),
        )
        .await;
        assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
        finalize(survivors.to_vec(), retire, before, false).await;
        let final_config = control_set(survivors[0]).await;
        let remaining = final_config["current"]["voterSets"][0].as_array().unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(voters[1..].iter().all(|voter| remaining.contains(voter)));
        let final_index = final_config["current"]["index"].as_u64().unwrap();
        let wait_for_demotion = || async {
            timeout(TIMEOUT, async {
                loop {
                    let status = control.local_status().await;
                    // The initial bootstrap node has no installed-join role report.
                    if status["raftRunning"] == true
                        && status["lastApplied"]
                            .as_u64()
                            .is_some_and(|index| index >= final_index)
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("the retained bootstrap node did not report its applied demotion");
        };
        wait_for_demotion().await;
        leader.kill().await;
        let (api, raft, join) = ports[0];
        let demoted =
            Daemon::from_child(start("restart retained learner", &control, api, raft, join)).await;
        wait_for_demotion().await;
        demoted.stop("-TERM").await;
        for (daemon, _, _) in replicas {
            daemon.stop("-TERM").await;
        }
        return;
    }
    timeout(TIMEOUT, async {
        loop {
            if hosts[0].local_status().await["controlJoinRole"] == "voter" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the promoted learner did not report voter status");
    let before = control_set(leader.address).await;
    let leader_before = wait_for_raft_leader(&control, |leader| {
        leader["nodeId"] == voters[0] && leader["term"].is_u64()
    })
    .await;
    let term_before = leader_before["term"].as_u64().unwrap();
    let revision_before = revision(before.clone());
    assert!(
        before["awaitingConfirmation"]
            .as_array()
            .unwrap()
            .iter()
            .any(|host| host["nodeId"] == offline_id)
    );
    let mut returning = start_reporting_host(&offline_host).await;
    let checkpoint_file = offline_host.path().join("state/node-enrolment.json");
    let mut verified: Value =
        serde_json::from_slice(&std::fs::read(&checkpoint_file).unwrap()).unwrap();
    assert_eq!(
        verified["checkpoint"]["voterSets"],
        before["current"]["voterSets"]
    );
    returning.kill().await.unwrap();
    let mut relay_endpoint = None;
    let mut secrets_project = String::new();
    for (follower, _, _) in &replicas {
        timeout(TIMEOUT, async {
            loop {
                let response = submit(
                    follower.address,
                    op,
                    json!({"action":"apply","expectedRevision":expected}),
                )
                .await
                .unwrap();
                let status = response.status();
                let address = response.headers().get("canaveral-leader").cloned();
                if status == 200 {
                    break;
                }
                let problem: Value = response.json().await.unwrap();
                assert_eq!(status, 503, "{problem}");
                match problem["code"].as_str().unwrap() {
                    "control_leader_required" => {
                        let address = address.unwrap().to_str().unwrap().parse().unwrap();
                        assert_ne!(address, follower.address);
                        assert!(live.contains(&address));
                        relay_endpoint = follower.enrolment;
                        break;
                    }
                    "control_quorum_unavailable" => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    _ => panic!("unexpected follower response {problem}"),
                }
            }
        })
        .await
        .expect("follower did not verify the leader");
        let organisation = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let member = Uuid::new_v4();
        let create = |addr| {
            client
                .put(format!("http://{addr}/api/v1/organisations/{organisation}"))
                .bearer_auth(token)
                .header("Operation-Id", operation.to_string())
                .json(
                    &json!({"name":"A forwarded organisation","firstOwnerId":member,"setup":null}),
                )
                .send()
        };
        let applied = create(follower.address).await.unwrap();
        assert_eq!(applied.status(), 201, "{}", applied.text().await.unwrap());
        let body = applied.json::<Value>().await.unwrap();
        let replay = create(leader.address).await.unwrap();
        assert_eq!(replay.status(), 201, "{}", replay.text().await.unwrap());
        assert_eq!(replay.json::<Value>().await.unwrap(), body);
        // The very first one goes to a control node that does not lead.
        let project = secrets::project(&client, token, organisation, leader.address).await;
        secrets::store(&client, token, &project, [follower.address, leader.address]).await;
        secrets_project = project;
    }
    secrets::assert_same_key([&control, &hosts[0], &hosts[1]]);
    let relay_endpoint = relay_endpoint.expect("no committed follower offered enrolment");
    // Keep the verified trust set and force this report through the follower.
    verified["endpoints"] = json!([relay_endpoint]);
    std::fs::write(&checkpoint_file, serde_json::to_vec(&verified).unwrap()).unwrap();
    let mut reporting_via_follower = start_reporting_host(&offline_host).await;
    reporting_via_follower.kill().await.unwrap();
    if seed & 2 != 0 {
        replicas.swap(0, 1);
    }
    let (mut second, second_raft, second_enrolment) = replicas.pop().unwrap();
    let (survivor, survivor_raft, survivor_enrolment) = replicas.pop().unwrap();
    let (surviving_work, host) = if seed & 2 != 0 {
        (&hosts[1], &hosts[0])
    } else {
        (&hosts[0], &hosts[1])
    };
    assert_eq!(
        wait_for_raft_leader(surviving_work, |leader| *leader == leader_before).await,
        leader_before
    );
    leader.kill().await;
    second.kill().await;
    let unavailable = submit(
        survivor.address,
        op,
        json!({"action":"apply","expectedRevision":expected}),
    )
    .await
    .unwrap();
    assert_eq!(unavailable.status(), 503);
    assert_eq!(
        unavailable.json::<Value>().await.unwrap()["code"],
        "control_quorum_unavailable"
    );
    wait_for_raft_leader(surviving_work, |leader| {
        *leader == json!({"status":"unknown","reason":"quorum_unavailable"})
    })
    .await;
    // Without a quorum the survivor still reads its own pins. No loss was
    // stored here, so a successful read reports none.
    let pins = timeout(TIMEOUT, async {
        loop {
            let status = surviving_work.local_status().await;
            if status["raftLeader"]["reason"] == "quorum_unavailable"
                && !status["lossPins"].is_null()
            {
                break status["lossPins"].clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("local status did not report loss pins without a quorum");
    assert_eq!(pins, json!({"status": "none"}));
    second = Daemon::from_child(start(
        "restore quorum",
        host,
        second.address.port(),
        second_raft,
        second_enrolment,
    ))
    .await;
    timeout(TIMEOUT, async {
        loop {
            let response = client
                .get(format!("{}/api/v1/installation", survivor.origin()))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            if response.status() == 200 {
                break;
            }
            assert_eq!(response.status(), 503, "{}", response.text().await.unwrap());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("restarting the second voter did not restore quorum");
    let elected = wait_for_raft_leader(surviving_work, |leader| {
        voters[1..].contains(&leader["nodeId"])
            && leader["term"]
                .as_u64()
                .is_some_and(|term| term > term_before)
    })
    .await;
    assert_eq!(
        revision(control_set(survivor.address).await),
        revision_before
    );
    leader = Daemon::from_child(start(
        "rejoin original leader",
        &control,
        leader.address.port(),
        raft,
        leader.enrolment.unwrap().port(),
    ))
    .await;
    timeout(TIMEOUT, async {
        loop {
            let response = client
                .get(format!("{}/api/v1/installation", leader.origin()))
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            if response.status() == 200 {
                break;
            }
            assert_eq!(response.status(), 503, "{}", response.text().await.unwrap());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the original leader could not reopen the committed replica");
    wait_for_raft_leader(&control, |leader| *leader == elected).await;
    leader.kill().await;
    let active = timeout(TIMEOUT, async {
        loop {
            let response = submit(
                survivor.address,
                op,
                json!({"action":"apply","expectedRevision":expected}),
            )
            .await
            .unwrap();
            if response.status() == 200 {
                break survivor.address;
            }
            if let Some(address) = response.headers().get("canaveral-leader") {
                let address: SocketAddr = address.to_str().unwrap().parse().unwrap();
                if address == second.address {
                    break address;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("no live control leader");
    // The machine that made the key is gone, and the others go on without it.
    let survivors = [survivor.address, second.address];
    secrets::store(&client, token, &secrets_project, survivors).await;
    let get = |relative: &str| {
        client
            .get(format!("http://{active}/api/v1{relative}"))
            .bearer_auth(token)
            .send()
    };
    let retired = voters[0].as_str().unwrap();
    let before = revision(control_set(active).await);
    let live = vec![active, survivor.address, second.address];
    let demotion = Uuid::new_v4();
    let departure = json!({"Transition":{"voters":&voters[1..],
        "departing":{(retired):{"RetainLearner":{"keep_ca":false}}}}});
    let prepared = follow(
        live.clone(),
        demotion,
        json!({"action":"prepare","expectedRevision":before,"change":departure}),
    )
    .await;
    assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
    finalize(live, demotion, before, false).await;
    let node: Value = get(&format!("/nodes/{retired}"))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(node["cluster"]["roles"]["control"], false);
    assert_eq!(node["cluster"]["controlCa"], Value::Null);
    let material: Value = get("/installation/join-material")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let status: Value = get("/installation/control-set")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        status["progress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|peer| peer["nodeId"] == retired)
    );
    let delete_retired = || {
        client
            .delete(format!("http://{active}/api/v1/nodes/{retired}"))
            .bearer_auth(token)
            .header("If-Match", format!("\"{}\"", node["version"]))
            .header("Operation-Id", Uuid::new_v4().to_string())
            .send()
    };
    let refused = delete_retired().await.unwrap();
    assert_eq!(refused.status(), 409);
    let problem: Value = refused.json().await.unwrap();
    assert_eq!(problem["code"], "control_membership_required");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap()
            .contains("Remove the learner")
    );
    let active_daemon = if active == survivor.address {
        &survivor
    } else {
        &second
    };
    let replacement = WorkingDirectory::new();
    let mut local_session = session.clone();
    local_session["origin"] = json!(active_daemon.origin());
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&replacement.session)
        .unwrap()
        .write_all(&serde_json::to_vec(&local_session).unwrap())
        .unwrap();
    let offer = active_daemon
        .cli(&replacement, &["join-token", "create"])
        .await;
    let offer_file = replacement.path().join("offer");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&offer_file)
        .unwrap()
        .write_all(offer["joinString"].as_str().unwrap().as_bytes())
        .unwrap();
    let join_replacement = || {
        let mut command = Command::new(BIN);
        command
            .args(["--output", "json", "join", "--state-dir"])
            .arg(replacement.path().join("state"))
            .arg("--offer-file")
            .arg(&offer_file)
            .args(["--node-id", retired, "--previous-incarnation", "1"])
            .kill_on_drop(true);
        command
    };
    let refused = timeout(TIMEOUT, join_replacement().output())
        .await
        .unwrap()
        .unwrap();
    assert!(!refused.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stderr).unwrap()["code"],
        "invalid_credentials"
    );
    let expected = revision(status);
    let remove = Uuid::new_v4();
    let change = json!({"RemoveLearner":{"identity":{"installation_id":material["installationId"],
        "node_id":retired,"incarnation":1,"epoch":1}}});
    let prepared = submit(
        active,
        remove,
        json!({"action":"prepare","expectedRevision":expected,"change":change}),
    )
    .await
    .unwrap();
    assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
    let applied = submit(
        active,
        remove,
        json!({"action":"apply","expectedRevision":expected}),
    )
    .await
    .unwrap();
    assert_eq!(applied.status(), 200, "{}", applied.text().await.unwrap());
    let status: Value = get("/installation/control-set")
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        status["progress"]
            .as_array()
            .unwrap()
            .iter()
            .all(|peer| peer["nodeId"] != retired)
    );
    assert_eq!(delete_retired().await.unwrap().status(), 204);
    let joined = timeout(TIMEOUT, join_replacement().output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        joined.status.success(),
        "replacement enrolment failed: {}",
        String::from_utf8_lossy(&joined.stderr)
    );
    let replacement: Value = serde_json::from_slice(&joined.stdout).unwrap();
    assert_eq!(replacement["nodeId"], retired);
    assert_eq!(replacement["incarnation"], 2);
    let fixed = revision(status);
    let second_api = second.address.port();
    let survivor_api = survivor.address.port();
    second.stop("-TERM").await;
    survivor.stop("-TERM").await;
    let enable = |work: &WorkingDirectory, api, raft, join| {
        Daemon::command(work, api)
            .args([
                "--replication-bind",
                &format!("127.0.0.1:{raft}"),
                "--enrolment-bind",
                &format!("127.0.0.1:{join}"),
                "--ordinary-renewal",
                "true",
                "--renewal-freshness-seconds",
                "3",
            ])
            .spawn()
            .unwrap()
    };
    // Both promoted replicas can pin from durable state on a cold start.
    let (second, survivor) = tokio::join!(
        Daemon::from_child(enable(host, second_api, second_raft, second_enrolment)),
        Daemon::from_child(enable(
            surviving_work,
            survivor_api,
            survivor_raft,
            survivor_enrolment
        )),
    );
    for work in [host, surviving_work] {
        timeout(TIMEOUT, async {
            loop {
                let status = work.local_status().await;
                let pin = &status["renewalRosterPin"];
                if !pin.is_null() {
                    // A voter that ran renewal already keeps its original pin.
                    assert!(
                        pin["revision"]["index"].as_u64().unwrap()
                            <= fixed["index"].as_u64().unwrap()
                    );
                    assert_eq!(pin["membershipChanged"], false);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("fixed roster pin missing from local status");
    }
    let refused = follow(
        vec![second.address, survivor.address],
        Uuid::new_v4(),
        json!({"action":"prepare","expectedRevision":fixed,"change":change}),
    )
    .await;
    // Lease-aware mode reaches membership validation. The change still names
    // the retired incarnation, which no longer belongs to the applied view.
    assert_eq!(refused.status(), 400, "{}", refused.text().await.unwrap());
    let problem: Value = refused.json().await.unwrap();
    assert_eq!(problem["code"], "invalid_request");

    // Two voters become one. The old pair must sign the configuration it
    // leaves, so the departing voter signs too.
    let elected = wait_for_raft_leader(surviving_work, |leader| leader["status"] == "known").await;
    let (surviving, other) = if seed & 2 != 0 {
        (&voters[2], &voters[1])
    } else {
        (&voters[1], &voters[2])
    };
    // A departing voter soon refuses reads, so the one that stays goes first.
    let (last, departing, live) = if elected["nodeId"] == *surviving {
        (surviving, other, vec![survivor.address, second.address])
    } else {
        (other, surviving, vec![second.address, survivor.address])
    };
    let shrink = Uuid::new_v4();
    let change = json!({"Transition":{"voters":[last],
        "departing":{(departing.as_str().unwrap()):"Remove"}}});
    let prepared = follow(
        live.clone(),
        shrink,
        json!({"action":"prepare","expectedRevision":fixed,"change":change}),
    )
    .await;
    assert_eq!(prepared.status(), 200, "{}", prepared.text().await.unwrap());
    finalize(live.clone(), shrink, fixed, false).await;
    assert_eq!(
        control_set(live[0]).await["current"]["voterSets"],
        json!([[last]])
    );
    second.stop("-TERM").await;
    survivor.stop("-TERM").await;
    eprintln!(
        "three-daemon growth and quorum fencing: {:?}",
        started.elapsed()
    );
}

async fn wait_for_raft_leader(work: &WorkingDirectory, matches: impl Fn(&Value) -> bool) -> Value {
    let mut seen = Vec::new();
    timeout(TIMEOUT, async {
        loop {
            let status = work.local_status().await;
            let leader = &status["raftLeader"];
            if seen.last() != Some(leader) {
                seen.push(leader.clone());
            }
            if status["raftRunning"] == true && matches(leader) {
                return leader.clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("local status did not report the expected Raft leadership: {seen:?}")
    })
}

// Runs only while the control daemon is stopped.
async fn open_fixture_replica(
    control: &WorkingDirectory,
    renewal: OrdinaryRenewal,
) -> canaveral_store::SqliteStore {
    use canaveral_store::{
        SqliteStore, StoreMarker,
        replication::{MemoryNetwork, PeerIdentity, ReplicationOptions, TokioClock},
    };
    let path = control.path().join("state");
    let marker: Value =
        serde_json::from_slice(&std::fs::read(path.join("identity.json")).unwrap()).unwrap();
    let id = |key| marker[key].as_str().unwrap().parse().unwrap();
    let local = StoreMarker {
        installation_id: id("installationId"),
        node_id: id("nodeId"),
        epoch: marker["epoch"].as_u64().unwrap(),
    };
    let transport = MemoryNetwork::new(0, std::sync::Arc::new(TokioClock))
        .attach(PeerIdentity::from_marker(local, 1))
        .unwrap();
    let mut options = ReplicationOptions::new(transport);
    // Replay the log under the gate the fixture daemons wrote it with. A
    // stop can leave the daemon's last leader command committed but not yet
    // applied, and only the durable-admission gate can apply it on reopen.
    options.gate = std::sync::Arc::new(canaverald::control_renewal::ControlRenewalGate::new(
        renewal,
        canaverald::control_renewal::AuthorityEpoch::BOOTSTRAP,
    ));
    options.membership_domain_effect = Some(std::sync::Arc::new(canaverald::ControlDomainEffect));
    let store = SqliteStore::open_replicated(path.join("store/state.sqlite3"), local, options)
        .await
        .unwrap();
    timeout(TIMEOUT, async {
        loop {
            if store
                .read_control_snapshot()
                .await
                .is_ok_and(|state| state.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("fixture voter failed to recover quorum");
    store
}

// Stage a real intent without changing the voter set.
async fn prepare_fixture_learner(
    control: &WorkingDirectory,
    change: Value,
) -> canaveral_store::replication::MembershipIntent {
    use canaveral_store::replication::MembershipIntent;
    let store = open_fixture_replica(control, OrdinaryRenewal::LeaseAware).await;
    let revision = store
        .read_control_snapshot()
        .await
        .unwrap()
        .unwrap()
        .membership;
    let intent = MembershipIntent {
        operation_id: Uuid::new_v4(),
        expected_revision: revision,
        change: serde_json::from_value(change).unwrap(),
    };
    store.prepare_membership(intent.clone()).await.unwrap();
    store.shutdown().await.unwrap();
    intent
}

#[tokio::test]
async fn joined_daemon_reports_over_mtls_and_survives_restart() {
    let control = WorkingDirectory::new();
    let member = WorkingDirectory::new();
    let replication = replication_address();
    let start_control = |port: u16, enrolment: u16| {
        Daemon::command(&control, port)
            .args([
                "--replication-bind",
                &replication.to_string(),
                "--enrolment-bind",
                &format!("127.0.0.1:{enrolment}"),
                "--node-certificate-seconds",
                "600",
            ])
            .spawn()
            .unwrap()
    };
    let mut daemon = Daemon::from_child(start_control(0, 0)).await;
    daemon.login(&control).await;
    let endpoint = daemon.enrolment.unwrap().to_string();
    let advertised = daemon.cli(&control, &["join-token", "material"]).await;
    assert_eq!(advertised["endpoints"], json!([endpoint]));
    let nodes = daemon.cli(&control, &["node", "list"]).await;
    let local = &nodes["items"][0];
    assert!(local["cluster"]["identity"]["enrolmentPublicKey"].is_string());
    let local_id = local["id"].as_str().unwrap();
    let renamed = daemon
        .change_node(&control, "update", local_id, &["--name", "Control fixture"])
        .await;
    assert_eq!(renamed["name"], "Control fixture");
    let identity = daemon
        .change_node(
            &control,
            "identity",
            local_id,
            &[
                "--mesh-public-key",
                "control-fixture-mesh",
                "--endpoint",
                &endpoint,
            ],
        )
        .await;
    assert_eq!(
        identity["cluster"]["identity"]["endpoints"],
        json!([endpoint])
    );
    // A background inventory report can change the ledger between reads.
    let usage = timeout(TIMEOUT, async {
        let show = async || daemon.cli(&control, &["node", "show", local_id]).await;
        loop {
            let before = show().await["cluster"]["ledgerRevision"].as_u64().unwrap();
            let usage = daemon.cli(&control, &["node", "usage", local_id]).await;
            let after = show().await["cluster"]["ledgerRevision"].as_u64().unwrap();
            if before == after {
                assert_eq!(usage["ledgerRevision"], before);
                break usage;
            }
        }
    })
    .await
    .expect("node usage read never had a stable ledger revision");
    assert_eq!(usage["permanent"]["free"], usage["permanent"]["configured"]);
    let material = daemon.cli(&control, &["join-token", "material"]).await;
    assert_eq!(material["endpoints"], json!([endpoint]));
    assert_eq!(
        material["authorities"],
        json!([identity["cluster"]["controlCa"]])
    );

    let defaults = daemon.cli(&control, &["node-defaults", "show"]).await;
    let roles = control.path().join("roles.json");
    let budgets = control.path().join("budgets.json");
    std::fs::write(&roles, defaults["roles"].to_string()).unwrap();
    std::fs::write(&budgets, defaults["budgets"].to_string()).unwrap();
    let version = defaults["version"].as_u64().unwrap().to_string();
    let updated = daemon
        .cli(
            &control,
            &[
                "node-defaults",
                "update",
                "--version",
                &version,
                "--roles-file",
                roles.to_str().unwrap(),
                "--budgets-file",
                budgets.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(updated["roles"], defaults["roles"]);
    assert_eq!(updated["budgets"], defaults["budgets"]);

    let revoked = daemon
        .cli(&control, &["join-token", "create", "--endpoint", &endpoint])
        .await;
    let token_id = revoked["joinToken"]["id"].as_str().unwrap();
    let version = revoked["joinToken"]["version"]
        .as_u64()
        .unwrap()
        .to_string();
    daemon
        .cli(
            &control,
            &["join-token", "revoke", token_id, "--version", &version],
        )
        .await;
    let revoked_list = daemon.cli(&control, &["join-token", "list"]).await;
    assert_eq!(revoked_list["items"][0]["state"], "revoked");
    let offer = daemon.cli(&control, &["join-token", "create"]).await;
    let state = member.path().join("state");
    let offer_path = member.path().join("offer");
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    let text = offer["joinString"].as_str().unwrap();
    let mut wrong_bundle: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(text.strip_prefix("cnv1.").unwrap())
            .unwrap(),
    )
    .unwrap();
    let secret = wrong_bundle["token"].as_str().unwrap().to_owned();
    let key = rcgen::KeyPair::generate().unwrap();
    let mut ca = rcgen::CertificateParams::default();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
    let bogus = ca.self_signed(&key).unwrap();
    let bogus =
        canaveral_domain::PublicControlCa::from_base64(&STANDARD.encode(bogus.der())).unwrap();
    wrong_bundle["authorities"] = json!([bogus]);
    let wrong = format!(
        "cnv1.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&wrong_bundle).unwrap())
    );
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&offer_path)
        .unwrap()
        .write_all(wrong.as_bytes())
        .unwrap();
    let join = || {
        let mut command = Command::new(BIN);
        command
            .args(["join", "--output", "json", "--state-dir"])
            .arg(&state)
            .arg("--offer-file")
            .arg(&offer_path)
            .kill_on_drop(true);
        command
    };
    let refused = timeout(TIMEOUT, join().output()).await.unwrap().unwrap();
    assert!(!refused.status.success() && refused.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&refused.stderr).contains(&secret));
    let identity_path = state.join("node-enrolment.json");
    let pending_file = std::fs::read_to_string(&identity_path).unwrap();
    assert!(!pending_file.contains(&secret));
    let pending: Value = serde_json::from_str(&pending_file).unwrap();
    assert_eq!(pending["phase"]["state"], "pending");
    let list = daemon.cli(&control, &["join-token", "list"]).await;
    assert!(
        list["items"].as_array().unwrap().iter().any(|entry| {
            entry["id"] == offer["joinToken"]["id"] && entry["state"] == "available"
        })
    );
    std::fs::write(&offer_path, text).unwrap();
    let joined = timeout(TIMEOUT, join().output()).await.unwrap().unwrap();
    assert!(
        joined.status.success(),
        "join failed: {}",
        String::from_utf8_lossy(&joined.stderr)
    );
    assert!(!String::from_utf8_lossy(&joined.stdout).contains(&secret));
    assert!(!String::from_utf8_lossy(&joined.stderr).contains(&secret));
    let identity: Value = serde_json::from_slice(&joined.stdout).unwrap();
    assert_eq!(identity["nodeId"], pending["node_id"]);
    assert!(!state.join("store").exists());
    assert_eq!(
        std::fs::metadata(state.join("node-enrolment.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let node_id = identity["nodeId"].as_str().unwrap();
    let record = daemon.cli(&control, &["node", "show", node_id]).await;
    assert_eq!(record["cluster"]["state"], "active");
    assert_eq!(record["cluster"]["incarnation"], 1);
    assert_eq!(record["cluster"]["roles"]["control"], false);
    assert!(record["cluster"]["identity"]["enrolmentPublicKey"].is_string());
    let control_set = daemon.cli(&control, &["node", "control-set"]).await;
    assert_eq!(
        control_set["awaitingConfirmation"],
        json!([{"nodeId": node_id, "lastConfirmed": null}]),
    );

    // Reconstruct the joining machine's durable state just before it receives
    // the certificate. The control process has committed activation already.
    let api_port = daemon.address.port();
    let enrolment_port = daemon.enrolment.unwrap().port();
    daemon.kill().await;
    std::fs::write(&identity_path, pending_file).unwrap();
    daemon = Daemon::from_child(start_control(api_port, enrolment_port)).await;
    let recovered = timeout(TIMEOUT, join().output()).await.unwrap().unwrap();
    assert!(recovered.status.success(), "join recovery failed");
    assert!(!String::from_utf8_lossy(&recovered.stdout).contains(&secret));
    assert!(!String::from_utf8_lossy(&recovered.stderr).contains(&secret));
    let recovered: Value = serde_json::from_slice(&recovered.stdout).unwrap();
    assert_eq!(recovered["nodeId"], node_id);
    let after_recovery = daemon.cli(&control, &["node", "show", node_id]).await;
    assert_eq!(after_recovery["version"], record["version"]);
    assert_eq!(
        after_recovery["cluster"]["identity"],
        record["cluster"]["identity"]
    );

    let mut staged_position = None;
    std::fs::write(
        &member.config,
        br#"{"installed_join":true,"control":false}"#,
    )
    .unwrap();
    member.stage_managed_join().await;
    let learner = WorkingDirectory::new();
    let learner_address = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    for round in 0..3 {
        if round == 1 {
            let learner_id = join_replication_fixture(&daemon, &control, &learner).await;
            let shown = daemon.cli(&control, &["node", "show", &learner_id]).await;
            let version = shown["version"].as_u64().unwrap().to_string();
            std::fs::write(&roles, br#"{"control":true,"host":[]}"#).unwrap();
            daemon
                .cli(
                    &control,
                    &[
                        "node",
                        "update",
                        &learner_id,
                        "--version",
                        &version,
                        "--roles-file",
                        roles.to_str().unwrap(),
                    ],
                )
                .await;
            let change = learner_request(&learner, learner_address.local_addr().unwrap()).await;
            let api_port = daemon.address.port();
            let enrolment_port = daemon.enrolment.unwrap().port();
            daemon.stop("-TERM").await;
            let intent = prepare_fixture_learner(&control, change).await;
            daemon = Daemon::from_child(start_control(api_port, enrolment_port)).await;
            let status = daemon.cli(&control, &["node", "control-set"]).await;
            assert_eq!(
                status["pending"]["operationId"],
                intent.operation_id.to_string()
            );
            assert_eq!(status["pending"]["kind"], "add_learner");
            assert!(status["pending"]["jointRevision"].is_null());
            daemon.kill().await;
            let store = open_fixture_replica(&control, OrdinaryRenewal::LeaseAware).await;
            let receipt = store
                .apply_membership(intent.operation_id, intent.expected_revision)
                .await
                .unwrap();
            staged_position = Some(receipt.position.index);
            store.shutdown().await.unwrap();
            daemon = Daemon::from_child(start_control(api_port, enrolment_port)).await;
        }
        let mut child = member
            .managed_serve()
            .args(["--output", "json"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        timeout(TIMEOUT, async {
            let mut messages = BufReader::new(stderr).lines();
            while let Some(line) = messages.next_line().await.unwrap() {
                let log: Value = serde_json::from_str(&line).unwrap();
                if log["fields"]["message"] == "node inventory contact established" {
                    return;
                }
            }
            panic!("joined daemon did not report inventory");
        })
        .await
        .expect("joined daemon did not establish authenticated contact");
        timeout(TIMEOUT, async {
            loop {
                let status = member.local_status().await;
                if status["memberRunning"] == true {
                    assert_eq!(status["storePresent"], false);
                    assert!(status["raftRunning"].is_null());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let control_set = daemon.cli(&control, &["node", "control-set"]).await;
        if round == 1 {
            let awaiting = control_set["awaitingConfirmation"].as_array().unwrap();
            assert_eq!(awaiting.len(), 1);
            assert_eq!(awaiting[0]["nodeId"], node_id);
            assert!(
                awaiting[0]["lastConfirmed"]["index"].as_u64().unwrap() < staged_position.unwrap()
            );
            let member: Value =
                serde_json::from_slice(&std::fs::read(&identity_path).unwrap()).unwrap();
            assert_eq!(
                member["checkpoint"]["position"]["index"],
                staged_position.unwrap()
            );
        } else {
            assert_eq!(control_set["awaitingConfirmation"], json!([]));
        }
        let confirmed = daemon.cli(&control, &["node", "show", node_id]).await;
        if round != 1 {
            assert_eq!(
                confirmed["cluster"]["controlSetConfirmation"],
                control_set["current"]
            );
        }
        // Both machines say what they run, and the member is not taken for back
        // before older reports about its apps have lapsed.
        let machines = daemon.cli(&control, &["node", "maintenance"]).await;
        let machines = [local_id, node_id].map(|id| {
            let mut items = machines["items"].as_array().unwrap().iter();
            items.find(|machine| machine["nodeId"] == id).unwrap()
        });
        for machine in machines {
            let program = &machine["software"]["daemon"];
            assert_eq!(program["version"], env!("CARGO_PKG_VERSION"));
            assert_eq!(
                program["stateFormat"],
                canaveral_store::STATE_FORMAT_VERSION
            );
            assert_eq!(program["build"], machines[0]["software"]["daemon"]["build"]);
            assert_eq!(program["build"].as_str().unwrap().len(), 16);
        }
        assert_eq!(machines[1]["notBack"], json!(["just_started"]));
        let pid = child.id().unwrap().to_string();
        assert!(
            Command::new("/bin/kill")
                .args(["-TERM", &pid])
                .status()
                .await
                .unwrap()
                .success()
        );
        assert!(
            timeout(TIMEOUT, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
    let final_record = daemon.cli(&control, &["node", "show", node_id]).await;
    let version = final_record["version"].as_u64().unwrap().to_string();
    daemon
        .cli(
            &control,
            &["node", "remove", node_id, "--version", &version],
        )
        .await;
    let removed = daemon.cli(&control, &["node", "show", node_id]).await;
    assert_eq!(removed["cluster"]["state"], "removed");
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn daemon_configuration_applies_transport_limits() {
    let work = WorkingDirectory::new();
    for (name, value) in [
        ("max_connections", 0),
        ("max_connections_per_prefix", 0),
        ("max_watch_streams", 0),
        ("max_watches_per_principal", 0),
        ("watch_ping_seconds", 0),
        ("watch_missed_pongs", 0),
    ] {
        for from_file in [true, false] {
            let config = if from_file {
                json!({name: value})
            } else {
                json!({})
            };
            std::fs::write(&work.config, config.to_string()).unwrap();
            let mut command = Daemon::command(&work, 0);
            if !from_file {
                command.args([format!("--{}", name.replace('_', "-")), value.to_string()]);
            }
            let output = timeout(TIMEOUT, command.output()).await.unwrap().unwrap();
            assert!(!output.status.success(), "{name} from_file={from_file}");
            let diagnostic: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert!(
                diagnostic
                    .to_string()
                    .contains("invalid connection, stream or request limits"),
                "{name} from_file={from_file}"
            );
        }
    }
}

#[tokio::test]
async fn enrolment_configuration_rejects_bad_intervals() {
    let work = WorkingDirectory::new();
    for (name, diagnostic) in [
        (
            "node_certificate_seconds",
            "invalid node certificate lifetime",
        ),
        (
            "node_renew_before_seconds",
            "invalid node certificate renewal interval",
        ),
    ] {
        for from_file in [true, false] {
            std::fs::write(
                &work.config,
                if from_file {
                    json!({name: 0})
                } else {
                    json!({})
                }
                .to_string(),
            )
            .unwrap();
            let mut command = Daemon::command(&work, 0);
            if !from_file {
                command.args([format!("--{}", name.replace('_', "-")), "0".into()]);
            }
            let output = timeout(TIMEOUT, command.output()).await.unwrap().unwrap();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
        }
    }
}

#[tokio::test]
async fn enrolment_advertisement_requires_a_concrete_address() {
    let work = WorkingDirectory::new();
    let result = timeout(
        TIMEOUT,
        Daemon::command(&work, 0)
            .args(["--api-advertise", "127.0.0.1:0"])
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains(
        "advertised API address requires a control listener and a concrete address and port"
    ));
    for (advertise, bind) in [
        ("127.0.0.1:1000", None),
        ("127.0.0.1:0", Some("127.0.0.1:0")),
    ] {
        let mut command = Daemon::command(&work, 0);
        command.args(["--enrolment-advertise", advertise]);
        if let Some(bind) = bind {
            command.args(["--enrolment-bind", bind]);
        }
        let output = timeout(TIMEOUT, command.output()).await.unwrap().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(
                "advertised enrolment requires a listener and a concrete address and port"
            )
        );
    }
}

#[tokio::test]
async fn enrolment_bind_failure_keeps_control_plane_ready() {
    let work = WorkingDirectory::new();
    let taken = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = taken.local_addr().unwrap();
    let child = Daemon::command(&work, 0)
        .args(["--enrolment-bind", &address.to_string()])
        .spawn()
        .unwrap();
    let mut daemon = Daemon::from_child(child).await;
    daemon.login(&work).await;
    assert!(daemon.cli(&work, &["node", "list"]).await["items"][0]["id"].is_string());
    drop(taken);
    timeout(TIMEOUT, async {
        loop {
            if tokio::net::TcpStream::connect(address).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("enrolment never rebound its listener");
    daemon.stop("-TERM").await;
}

#[tokio::test]
async fn first_release_exchanges_survive_sigkill_and_restart() {
    use common::exchanges::{self as corpus, Driver};
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    let setup = std::fs::read_to_string(daemon.setup_path().await).unwrap();
    let mut driver = Driver::new(&daemon.origin());
    let actors = corpus::accounts_and_tenancy(&mut driver, setup.trim()).await;
    let query = corpus::project_query();
    let (mut watch, status, _) =
        corpus::open_watch(&daemon.origin(), &query, &actors.operator).await;
    assert_eq!(status, 101);
    let checkpoint = corpus::next_frame(&mut watch).await;
    assert_eq!(checkpoint["type"], "checkpoint");
    corpus::permanent_and_housekeeping(&mut driver, &actors).await;
    let mut seen =
        corpus::frames_until(&mut watch, corpus::change("upsert", corpus::SERVICE, 2)).await;
    seen.insert(0, checkpoint);
    let cursor = seen.last().unwrap()["cursor"].as_str().unwrap().to_owned();
    drop(watch);

    let port = daemon.address.port();
    daemon.kill().await;
    daemon.logs.await.unwrap();
    let daemon = Daemon::start(&work, port).await;
    driver.set_origin(&daemon.origin());

    // Every committed change replays its receipt, byte for byte.
    let replayable: Vec<_> = driver.raw.iter().filter(|raw| raw.replayable()).collect();
    assert!(replayable.len() >= 10);
    for raw in replayable {
        let again = driver.resend(raw).await;
        assert_eq!(again.status, raw.status, "{} after restart", raw.name);
        assert_eq!(
            again.header("etag"),
            raw.header("etag"),
            "{} after restart",
            raw.name
        );
        assert!(
            again.response_body == raw.response_body,
            "{} answered another body after restart",
            raw.name
        );
    }

    // Cursors are sealed with a key that lives as long as the process, so
    // the cursor the watch reached expires with the daemon. The client is
    // told so exactly once, relists, and resumes from the list's cursor
    // without receiving any message again.
    let (mut watch, status, _) = corpus::open_watch(
        &daemon.origin(),
        &format!("{query}&cursor={cursor}"),
        &actors.operator,
    )
    .await;
    assert_eq!(status, 101);
    let expired = corpus::frames_until(&mut watch, |_| false).await;
    assert_eq!(expired[0]["problem"]["code"], "cursor_expired");
    assert_eq!(expired[1], json!({"close": 4409}));
    assert_eq!(expired.len(), 2);
    drop(watch);
    let listed = driver
        .send(
            corpus::step(
                "listServices",
                "listServices",
                Method::GET,
                format!("{}/services", corpus::project_path()),
            )
            .auth(&actors.operator),
        )
        .await;
    assert_eq!(listed.status, 200);
    let listed = listed.json();
    let relisted = listed["watchCursor"].as_str().unwrap();
    let (mut watch, status, _) = corpus::open_watch(
        &daemon.origin(),
        &format!("{query}&cursor={relisted}"),
        &actors.operator,
    )
    .await;
    assert_eq!(status, 101);
    let renamed = driver
        .send(
            corpus::step(
                "editProjectAgain",
                "editProject",
                Method::PATCH,
                corpus::project_path(),
            )
            .auth(&actors.operator)
            .if_match(2)
            .body(json!({"name": "Web front end"})),
        )
        .await;
    assert_eq!(renamed.status, 200);
    let resumed =
        corpus::frames_until(&mut watch, corpus::change("upsert", corpus::PROJECT, 3)).await;
    assert!(
        resumed.iter().all(|frame| frame.get("close").is_none()),
        "the resumed watch closed: {resumed:?}"
    );
    for frame in &resumed {
        assert!(
            !seen.iter().any(|old| old["cursor"] == frame["cursor"]
                || (old.get("subject").is_some()
                    && old["subject"] == frame["subject"]
                    && old["resourceVersion"] == frame["resourceVersion"])),
            "the resumed watch repeated a message"
        );
    }
    drop(watch);
    daemon.stop("-TERM").await;
}

/// The private key line of a recovery key file the CLI wrote.
fn recovery_private_key(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("private-key: "))
        .unwrap()
        .to_owned()
}

/// Every encoding of a private key the CLI could have leaked: the file's
/// base64url line, standard base64, hex and the raw bytes.
fn private_encodings(encoded: &str) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .unwrap();
    assert_eq!(raw.len(), 32);
    let hex: String = raw.iter().map(|byte| format!("{byte:02x}")).collect();
    vec![
        encoded.as_bytes().to_vec(),
        base64::engine::general_purpose::STANDARD
            .encode(&raw)
            .into_bytes(),
        hex.into_bytes(),
        serde_json::to_vec(&raw).unwrap(),
        raw,
    ]
}

fn assert_absent(name: &str, bytes: &[u8], needles: &[Vec<u8>]) {
    for needle in needles {
        assert!(
            !bytes
                .windows(needle.len())
                .any(|window| window == needle.as_slice()),
            "{name} holds secret material"
        );
    }
}

#[tokio::test]
async fn recovery_key_lifecycle_keeps_private_keys_on_the_operator_machine() {
    let work = WorkingDirectory::new();
    let mut daemon = Daemon::start(&work, 0).await;
    // Operator setup generates the key in the CLI's working directory.
    daemon.login(&work).await;
    let created: Vec<PathBuf> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("canaveral-recovery-key-")
        })
        .collect();
    let [first_file] = created.as_slice() else {
        panic!("setup wrote {created:?}");
    };
    assert_eq!(
        std::fs::metadata(first_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let first_line = |path: &Path, prefix: &str| {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix(prefix).map(str::to_owned))
            .unwrap()
    };
    let shown = daemon.cli(&work, &["recovery-key", "show"]).await;
    assert_eq!(
        shown,
        json!({"fingerprint": first_line(first_file, "fingerprint: ")})
    );

    // A second key is refused. The CLI keeps the file it wrote and reports
    // its path, so the operator decides what to do with it.
    let refused_file = work.path().join("refused.txt");
    let refused = Command::new(common::client_binary())
        .args([
            "--output",
            "json",
            "--api",
            &daemon.origin(),
            "--session-file",
        ])
        .arg(&work.session)
        .args(["recovery-key", "create", "--key-file"])
        .arg(&refused_file)
        .current_dir(work.path())
        .output()
        .await
        .unwrap();
    assert_eq!(refused.status.code(), Some(5));
    let stderr = String::from_utf8(refused.stderr).unwrap();
    let (notice, problem) = stderr.trim_end().rsplit_once('\n').unwrap();
    let problem: Value = serde_json::from_str(problem).unwrap();
    assert_eq!(problem["code"], "already_exists");
    assert!(notice.contains(refused_file.to_str().unwrap()), "{notice}");
    assert!(first_line(&refused_file, "private-key: ").len() > 40);

    // A given public key is refused the same way, and nothing is written.
    let before = std::fs::read_dir(work.path()).unwrap().count();
    let refused = Command::new(common::client_binary())
        .args([
            "--output",
            "json",
            "--api",
            &daemon.origin(),
            "--session-file",
        ])
        .arg(&work.session)
        .args(["recovery-key", "create", "--public-key"])
        .arg({
            use base64::Engine as _;
            let seed = [3; 32];
            let public_key = ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key();
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(public_key.to_bytes())
        })
        .current_dir(work.path())
        .output()
        .await
        .unwrap();
    assert_eq!(refused.status.code(), Some(5), "{refused:?}");
    let problem: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(problem["code"], "already_exists");
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), before);

    // Rotation signs with the current key and never replaces a file.
    let second_file = work.path().join("second.txt");
    let rotated = daemon
        .cli(
            &work,
            &[
                "recovery-key",
                "rotate",
                "--key-file",
                first_file.to_str().unwrap(),
                "--new-key-file",
                second_file.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(
        rotated["fingerprint"],
        first_line(&second_file, "fingerprint: ")
    );
    assert_eq!(
        daemon.cli(&work, &["recovery-key", "show"]).await["fingerprint"],
        rotated["fingerprint"]
    );
    let stale = Command::new(common::client_binary())
        .args([
            "--output",
            "json",
            "--api",
            &daemon.origin(),
            "--session-file",
        ])
        .arg(&work.session)
        .args(["recovery-key", "rotate", "--key-file"])
        .arg(first_file)
        .args(["--new-key-file"])
        .arg(&second_file)
        .current_dir(work.path())
        .output()
        .await
        .unwrap();
    assert_eq!(stale.status.code(), Some(2));

    let needles: Vec<Vec<u8>> = [first_file.as_path(), &second_file]
        .into_iter()
        .flat_map(|path| private_encodings(&recovery_private_key(path)))
        .collect();
    let logs = daemon.stop("-TERM").await;
    assert!(!logs.is_empty());
    assert_absent("the daemon log", logs.join("\n").as_bytes(), &needles);
    let mut scanned = 0;
    let mut stack = vec![work.path().join("state"), work.path().join("run")];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.is_file() {
            assert_absent(
                &path.display().to_string(),
                &std::fs::read(&path).unwrap(),
                &needles,
            );
            scanned += 1;
        }
    }
    assert!(scanned > 0);
}

/// The list of allowed hosts names none that exists, so no request leaves this
/// machine, and the refusal is what comes back.
#[tokio::test]
async fn a_joined_machine_reports_and_removes_its_models() {
    let (control, member) = (WorkingDirectory::new(), WorkingDirectory::new());
    let mut daemon = Daemon::from_child(
        Daemon::command(&control, 0)
            .args(["--enrolment-bind", "127.0.0.1:0"])
            .spawn()
            .unwrap(),
    )
    .await;
    daemon.login(&control).await;
    let node = join_replication_fixture(&daemon, &control, &member).await;
    std::fs::write(
        &member.config,
        br#"{"installed_join":true,"control":false,"model_download_hosts":["files.example.invalid"]}"#,
    )
    .unwrap();
    member.stage_managed_join().await;

    let session: Value = serde_json::from_slice(&std::fs::read(&control.session).unwrap()).unwrap();
    let token = session["token"].as_str().unwrap();
    let client = Client::new();
    let model = format!("{}/api/v1/models/{}", daemon.origin(), Uuid::new_v4());
    let call = |method: Method| {
        client
            .request(method, &model)
            .bearer_auth(token)
            .header("Operation-Id", Uuid::new_v4().to_string())
    };
    let added = call(Method::PUT)
        .json(&json!({
            "repository": "example/tiny",
            "revision": "0".repeat(40),
            "license": null,
            "files": [{"path": "tiny.gguf", "sizeBytes": 5, "sha256": "a".repeat(64)}],
            "nodes": [node],
        }))
        .send()
        .await
        .unwrap();
    assert!(
        added.status().is_success(),
        "{}",
        added.text().await.unwrap()
    );

    let mut child = member.managed_serve().spawn().unwrap();
    let shown = timeout(TIMEOUT, async {
        loop {
            let shown: Value = call(Method::GET)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if shown["copies"][0]["progress"]["status"] == "refused" {
                return shown;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the machine did not report its copy");
    assert_eq!(shown["copies"][0]["nodeId"], node.as_str());
    assert_eq!(shown["copies"][0]["progress"]["reason"], "host_not_allowed");

    let version = shown["version"].as_u64().unwrap();
    let removed = call(Method::DELETE)
        .header("If-Match", format!("\"{version}\""))
        .send()
        .await
        .unwrap();
    assert!(
        removed.status().is_success(),
        "{}",
        removed.text().await.unwrap()
    );
    // A machine asks again when it starts.
    child.kill().await.unwrap();
    let mut child = member.managed_serve().spawn().unwrap();
    timeout(TIMEOUT, async {
        while call(Method::GET).send().await.unwrap().status() != reqwest::StatusCode::NOT_FOUND {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the machine did not remove its copy");
    child.kill().await.unwrap();
    daemon.stop("-TERM").await;
}
