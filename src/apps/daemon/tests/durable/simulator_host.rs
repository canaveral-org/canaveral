//! A Mac that joined as a worker lends a real simulator: real daemons, the
//! real client, Xcode and idb. It uses one simulator at a time, in a device
//! set of its own, and leaves nothing behind. Run it by hand, with memory to
//! spare and in the account that uses Xcode:
//!
//! `cargo test -p canaverald --test durable simulator_host -- --ignored --nocapture`

use super::*;

/// As `canaverald simulators status` names it.
fn device() -> String {
    std::env::var("CANAVERAL_TEST_SIMULATOR").unwrap_or_else(|_| "iPhone-17e@iOS-27-3".into())
}

struct Cluster {
    control: WorkingDirectory,
    member: WorkingDirectory,
    /// Short, because it holds the simulators' sockets.
    storage: PathBuf,
    daemon: Daemon,
    project: (String, String),
}

/// The worker daemon. Dropping it kills only this process.
struct Worker(std::process::Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

impl Cluster {
    async fn new() -> Self {
        let control = WorkingDirectory::new();
        let member = WorkingDirectory::new();
        let mut daemon = Daemon::from_child(
            Daemon::replicated_command(&control, 0)
                .args(["--enrolment-bind", "127.0.0.1:0"])
                .spawn()
                .unwrap(),
        )
        .await;
        daemon.login(&control).await;
        let offer = daemon.cli(&control, &["join-token", "create"]).await;
        let offer_file = member.path().join("offer");
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&offer_file)
            .unwrap()
            .write_all(text(&offer["joinString"]).as_bytes())
            .unwrap();
        let name = format!("cvs-{:08x}", Uuid::new_v4().as_fields().0);
        let mut cluster = Self {
            control,
            member,
            storage: std::fs::canonicalize("/tmp").unwrap().join(name),
            daemon,
            project: Default::default(),
        };
        let offer_file = offer_file.to_str().unwrap();
        let joined = cluster
            .local(&["join", "--offer-file", offer_file])
            .await
            .unwrap();
        let node = text(&joined["nodeId"]);

        let organisation = cluster
            .cli(&["org", "create", "Phones", "--self-owner"])
            .await;
        let organisation = text(&organisation["organisation"]["id"]);
        let project = cluster
            .cli(&[
                "project",
                "--organisation",
                &organisation,
                "create",
                "Agents",
            ])
            .await;
        let shown = cluster.cli(&["node", "show", &node]).await;
        let mut budgets = shown["cluster"]["budgets"].clone();
        budgets["ephemeral"] = json!({"cpuMillicores": 4000, "memoryBytes": 8_u64 << 30,
            "diskBytes": 16_u64 << 30, "gpuMemoryBytes": 0});
        let mut update = vec![
            "node".to_owned(),
            "update".into(),
            node,
            "--version".into(),
            shown["version"].to_string(),
        ];
        for (name, content) in [
            (
                "roles",
                json!({"control": false, "host": ["mobile-device"]}),
            ),
            ("budgets", budgets),
            (
                "tenancy",
                json!({"kind": "dedicated", "organisationId": organisation}),
            ),
        ] {
            let path = cluster.control.path().join(name);
            std::fs::write(&path, content.to_string()).unwrap();
            update.extend([format!("--{name}-file"), path.to_str().unwrap().into()]);
        }
        cluster
            .cli(&update.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
        cluster.project = (organisation, text(&project["project"]["projectId"]));
        cluster
    }

    async fn cli(&self, args: &[&str]) -> Value {
        self.daemon.cli(&self.control, args).await
    }

    /// A command of the worker's own daemon program, as the Mac's owner runs it.
    async fn local(&self, args: &[&str]) -> Result<Value, String> {
        let output = timeout(
            Duration::from_secs(120),
            Command::new(BIN)
                .args(["--output", "json"])
                .args(args)
                .arg("--state-dir")
                .arg(self.member.path().join("state"))
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        if output.status.success() {
            Ok(serde_json::from_slice(&output.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn worker(&self) -> Worker {
        let mut command = std::process::Command::new(BIN);
        command
            .args(["serve", "--config"])
            .arg(&self.member.config)
            .arg("--state-dir")
            .arg(self.member.path().join("state"))
            .arg("--runtime-dir")
            .arg(self.member.path().join("run"))
            .stdin(Stdio::null());
        Worker(command.spawn().unwrap())
    }

    /// The client command of a borrower.
    async fn simulator(&self, args: &[&str]) -> Value {
        let (organisation, project) = &self.project;
        let mut all = vec![
            "simulator",
            "--organisation",
            organisation,
            "--project",
            project,
        ];
        all.extend(args);
        self.cli(&all).await
    }

    async fn borrow(&self, minutes: &str) -> String {
        let device = device();
        let (name, ios) = device.split_once("@iOS-").unwrap();
        let ios = ios.replace('-', ".");
        let options = ["--ios", &ios, "--minutes", minutes, "--wait", "0"];
        let mut args = vec!["borrow", name];
        args.extend(options);
        text(&self.simulator(&args).await["id"])
    }

    /// The answer of one tool of the agent server to an agent of the project.
    async fn agent(&self, tool: &str, arguments: Value) -> Value {
        let (organisation, project) = &self.project;
        let scope = ["--organisation", organisation, "--project", project];
        let key = [
            &["key"],
            &scope[..],
            &["create", "Agent", "--ephemeral-use"],
        ]
        .concat();
        let key = self.cli(&key).await;
        let mut server = Command::new(common::client_binary())
            .args(["--api", &self.daemon.origin(), "mcp"])
            .args(scope)
            .env("CANAVERAL_MCP_PROJECT_KEY", key["token"].as_str().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": tool, "arguments": arguments, "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }}});
        let mut input = server.stdin.take().unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut input, format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let mut answers = BufReader::new(server.stdout.take().unwrap()).lines();
        let answer = timeout(TIMEOUT, answers.next_line()).await.unwrap();
        let answer: Value = serde_json::from_str(&answer.unwrap().unwrap()).unwrap();
        answer["result"]["structuredContent"]["value"].clone()
    }

    async fn show(&self, id: &str) -> Value {
        let (organisation, project) = &self.project;
        let scope = ["--organisation", organisation, "--project", project];
        let mut args = vec!["environment"];
        args.extend(scope);
        args.extend(["show", id]);
        self.cli(&args).await
    }

    async fn until(&self, id: &str, state: &str, limit: Duration) -> Value {
        let began = Instant::now();
        loop {
            let shown = self.show(id).await;
            if shown["state"] == state {
                println!("{state} after {:.1?}", began.elapsed());
                return shown;
            }
            assert!(began.elapsed() < limit, "not {state}: {shown}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Every simulator in the sets that Canaveral made here, as its name,
    /// state and device type.
    async fn simulators(&self) -> Vec<(String, String, String)> {
        let sets = std::fs::read_dir(self.storage.join("devices"));
        let mut found = Vec::new();
        for set in sets.into_iter().flatten().flatten() {
            let set = set.path().join("device-set");
            if !set.is_dir() {
                continue;
            }
            let listed = Command::new("/usr/bin/xcrun")
                .args(["simctl", "--set"])
                .arg(set)
                .args(["list", "devices", "--json"])
                .output()
                .await
                .unwrap();
            let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
            for (runtime, devices) in listed["devices"].as_object().unwrap() {
                for one in devices.as_array().unwrap() {
                    let kind = text(&one["deviceTypeIdentifier"]);
                    let kind = kind.rsplit('.').next().unwrap();
                    let runtime = runtime.rsplit('.').next().unwrap();
                    found.push((
                        text(&one["udid"]),
                        text(&one["state"]),
                        format!("{kind}@{runtime}"),
                    ));
                }
            }
        }
        found
    }

    /// Neither the simulator, a process, a record nor what macOS kept is left.
    async fn assert_nothing_left(&self, udid: &str) {
        let records = self.member.path().join("state/simulators");
        let began = Instant::now();
        while std::fs::read_dir(&records).unwrap().next().is_some() {
            assert!(began.elapsed() < Duration::from_secs(20), "a record stays");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(self.simulators().await, []);
        let processes = Command::new("/bin/ps")
            .args(["-axww", "-o", "command="])
            .output()
            .await
            .unwrap();
        let processes = String::from_utf8_lossy(&processes.stdout).into_owned();
        assert!(!processes.contains(&*self.storage.to_string_lossy()));
        assert!(!logs(udid).exists());
        let reports = std::fs::read_dir(library("DiagnosticReports"));
        for report in reports.into_iter().flatten().flatten() {
            let report = std::fs::read(report.path()).unwrap_or_default();
            let about = format!("SimDevice.{udid}");
            assert!(!String::from_utf8_lossy(&report).contains(&about));
        }
    }
}

fn library(folder: &str) -> PathBuf {
    let home = std::env::var_os("HOME").unwrap();
    Path::new(&home).join("Library/Logs").join(folder)
}

fn logs(udid: &str) -> PathBuf {
    library("CoreSimulator").join(udid)
}

async fn lends_a_simulator(cluster: &Cluster) {
    let device = device();
    let own = || async {
        let listed = Command::new("/usr/bin/xcrun")
            .args(["simctl", "list", "devices"])
            .output()
            .await
            .unwrap();
        String::from_utf8(listed.stdout).unwrap()
    };
    let before = own().await;
    let mut worker = cluster.worker();

    // Off by default, and the owner reads what it means before it is on.
    let status = cluster.local(&["simulators", "status"]).await.unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(cluster.simulator(&["list"]).await["items"], json!([]));
    let storage = cluster.storage.to_str().unwrap();
    let enable = [
        "simulators",
        "enable",
        "--only",
        &device,
        "--storage",
        storage,
    ];
    let warning = cluster.local(&enable).await.unwrap_err();
    assert!(warning.contains("your files"), "{warning}");
    let status = cluster.local(&["simulators", "status"]).await.unwrap();
    assert_eq!(status["enabled"], false);
    let accepted: Vec<_> = enable.into_iter().chain(["--accept-risk"]).collect();
    let enabled = cluster.local(&accepted).await.unwrap();
    assert_eq!(enabled["devices"], json!([device]));
    let began = Instant::now();
    while cluster.simulator(&["list"]).await["items"] == json!([]) {
        assert!(began.elapsed() < Duration::from_secs(60), "nothing is lent");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let first = cluster.borrow("30").await;
    let ready = cluster.until(&first, "ready", START).await;
    let running = cluster.simulators().await;
    let [(udid, state, kind)] = &running[..] else {
        panic!("one simulator expected: {running:?}");
    };
    assert_eq!((state.as_str(), kind), ("Booted", &device));
    assert!(logs(udid).exists());

    // A killed worker finds its simulator again and starts no other.
    drop(worker);
    assert_eq!(cluster.simulators().await, running);
    worker = cluster.worker();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(cluster.simulators().await, running);
    let still = cluster.show(&first).await;
    assert_eq!(still["state"], "ready");
    assert_eq!(still["lease"], ready["lease"]);

    cluster.simulator(&["return", &first]).await;
    cluster.until(&first, "destroyed", END).await;
    cluster.assert_nothing_left(udid).await;

    // An agent borrows the next one. Nobody gives it back, and the worker is
    // down when its time is up.
    let (name, ios) = device.split_once("@iOS-").unwrap();
    let ask = json!({"requestId": Uuid::new_v4(), "operationId": Uuid::new_v4(),
        "device": name, "ios": ios.replace('-', "."), "minutes": 2});
    let second = text(&cluster.agent("simulator_borrow", ask).await["id"]);
    cluster.until(&second, "ready", START).await;
    let udid = cluster.simulators().await.remove(0).0;
    drop(worker);
    let began = Instant::now();
    while cluster
        .simulators()
        .await
        .iter()
        .any(|(_, state, _)| state == "Booted")
    {
        assert!(began.elapsed() < Duration::from_secs(150), "it runs on");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    worker = cluster.worker();
    cluster.until(&second, "destroyed", END).await;
    cluster.assert_nothing_left(&udid).await;

    // The owner withdraws while the worker is down, so only the command ends it.
    let third = cluster.borrow("30").await;
    cluster.until(&third, "ready", START).await;
    let udid = cluster.simulators().await.remove(0).0;
    drop(worker);
    let began = Instant::now();
    cluster.local(&["simulators", "disable"]).await.unwrap();
    println!("withdrawn after {:.1?}", began.elapsed());
    assert_eq!(cluster.simulators().await, []);
    assert!(!logs(&udid).exists());
    let _worker = cluster.worker();
    cluster.until(&third, "destroyed", END).await;
    cluster.assert_nothing_left(&udid).await;
    assert_eq!(own().await, before, "another simulator changed");
}

const START: Duration = Duration::from_secs(360);
const END: Duration = Duration::from_secs(90);

#[tokio::test]
#[ignore = "boots a real simulator"]
async fn a_worker_lends_a_simulator_and_leaves_nothing_behind() {
    let cluster = Cluster::new().await;
    // A panic is kept until the simulators are gone.
    let outcome = {
        use futures_util::FutureExt;
        std::panic::AssertUnwindSafe(lends_a_simulator(&cluster))
            .catch_unwind()
            .await
    };
    if outcome.is_err() {
        cluster.local(&["simulators", "disable"]).await.unwrap();
    }
    let _ = std::fs::remove_dir_all(&cluster.storage);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
