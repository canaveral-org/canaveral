//! An enrolled worker runs microVMs from the queue: real daemons, the real
//! microVM process and real KVM. `tools/ci/microvm-fixture.sh` prepares the
//! inputs and runs these tests as root in a disposable machine.

use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};

const IMAGE: &str = "small";

struct Cluster {
    control: WorkingDirectory,
    member: WorkingDirectory,
    daemon: Daemon,
    node: String,
    project: (String, String),
    config: PathBuf,
    root: PathBuf,
    cgroup: PathBuf,
}

/// The microVM process of the worker. Dropping it kills only this process.
struct Host(std::process::Child);

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn private_file(path: &Path, content: &[u8]) {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(content)
        .unwrap();
}

/// Enrol a worker in `state`, and return its node ID. As on an installed
/// worker, its files belong to an account other than root.
async fn join(daemon: &Daemon, control: &WorkingDirectory, state: &Path) -> String {
    let offer = daemon.cli(control, &["join-token", "create"]).await;
    let offer_file = control.path().join("offer");
    private_file(
        &offer_file,
        offer["joinString"].as_str().unwrap().as_bytes(),
    );
    let joined = timeout(
        TIMEOUT,
        Command::new(BIN)
            .args(["--output", "json", "join", "--state-dir"])
            .arg(state)
            .arg("--offer-file")
            .arg(&offer_file)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        joined.status.success(),
        "join failed: {}",
        String::from_utf8_lossy(&joined.stderr)
    );
    let owned = std::process::Command::new("chown")
        .args(["-R", "65534:65534"])
        .arg(state)
        .status()
        .unwrap();
    assert!(owned.success());
    let joined: Value = serde_json::from_slice(&joined.stdout).unwrap();
    joined["nodeId"].as_str().unwrap().to_owned()
}

impl Cluster {
    async fn new() -> Self {
        let fixture = PathBuf::from(
            std::env::var_os("CNV_MICROVM_FIXTURE")
                .expect("microVM tests require CNV_MICROVM_FIXTURE from microvm-fixture.sh"),
        );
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
        let node = join(&daemon, &control, &member.path().join("state")).await;

        let shown = daemon.cli(&control, &["node", "show", &node]).await;
        let mut budgets = shown["cluster"]["budgets"].clone();
        budgets["ephemeral"] = json!({"cpuMillicores": 1000, "memoryBytes": 256 << 20,
            "diskBytes": 128 << 20, "gpuMemoryBytes": 0});
        let (roles_file, budgets_file) = (
            control.path().join("roles.json"),
            control.path().join("budgets.json"),
        );
        std::fs::write(&roles_file, r#"{"control":false,"host":["vm"]}"#).unwrap();
        std::fs::write(&budgets_file, budgets.to_string()).unwrap();
        daemon
            .cli(
                &control,
                &[
                    "node",
                    "update",
                    &node,
                    "--version",
                    &shown["version"].to_string(),
                    "--roles-file",
                    roles_file.to_str().unwrap(),
                    "--budgets-file",
                    budgets_file.to_str().unwrap(),
                ],
            )
            .await;
        let organisation = daemon
            .cli(&control, &["org", "create", "Sandboxes", "--self-owner"])
            .await["organisation"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let project = daemon
            .cli(
                &control,
                &[
                    "project",
                    "--organisation",
                    &organisation,
                    "create",
                    "Agents",
                ],
            )
            .await["project"]["projectId"]
            .as_str()
            .unwrap()
            .to_owned();

        // The path of an agent socket, which holds this name, may have at
        // most 108 bytes.
        let name = format!("cnv-microvm-{:08x}", Uuid::new_v4().as_fields().0);
        let root = Path::new("/var/lib").join(&name);
        let cgroup = Path::new("/sys/fs/cgroup").join(name);
        let config = member.path().join("microvm.json");
        private_file(
            &config,
            json!({
                "root": root,
                "cgroup": cgroup,
                "vcpus": 1,
                "memoryMib": 256,
                "engineArchive": fixture.join("engine.tgz"),
                "images": [{
                    "project": {"organisationId": organisation, "projectId": project},
                    "name": IMAGE,
                    "directory": fixture.join("image"),
                }],
            })
            .to_string()
            .as_bytes(),
        );
        Self {
            control,
            member,
            daemon,
            node,
            project: (organisation, project),
            config,
            root,
            cgroup,
        }
    }

    fn host_command(&self, program: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(program[0]);
        command
            .args(&program[1..])
            .args(["microvm-host", "--state-dir"])
            .arg(self.member.path().join("state"))
            .arg("--config")
            .arg(&self.config);
        command
    }

    fn host(&self) -> Host {
        Host(self.host_command(&[BIN]).spawn().unwrap())
    }

    async fn environment(&self, args: &[&str]) -> Value {
        let (organisation, project) = &self.project;
        let mut all = vec![
            "environment",
            "--organisation",
            organisation,
            "--project",
            project,
        ];
        all.extend(args);
        self.daemon.cli(&self.control, &all).await
    }

    async fn request(&self, seconds: u64) -> String {
        self.request_with_disk(seconds, 128).await
    }

    async fn request_with_disk(&self, seconds: u64, disk_mib: u64) -> String {
        let id = Uuid::new_v4().to_string();
        let spec = self.control.path().join("environment.json");
        std::fs::write(
            &spec,
            json!({
                "kind": "linux_sandbox", "workloadKind": "general",
                "image": IMAGE, "imageSource": "installation",
                "architecture": std::env::consts::ARCH,
                "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
                    "diskBytes": disk_mib << 20, "gpuMemoryBytes": 0},
                "durationSeconds": seconds, "access": [], "priority": 1, "preemptible": false,
            })
            .to_string(),
        )
        .unwrap();
        self.environment(&["request", &id, "--spec", spec.to_str().unwrap()])
            .await;
        id
    }

    /// `environment run` as a person starts it, with small limits.
    fn run_command(&self, options: &[&str], command: &[&str]) -> Command {
        let (organisation, project) = &self.project;
        let mut run = Command::new(common::client_binary());
        run.args(["--api", &self.daemon.origin(), "--session-file"])
            .arg(&self.control.session)
            .args(["environment", "--organisation", organisation])
            .args(["--project", project, "run", "--image", IMAGE])
            .args(["--memory-mib", "256", "--disk-mib", "128"])
            .args(options)
            .arg("--")
            .args(command)
            .kill_on_drop(true);
        run
    }

    async fn run(&self, options: &[&str], command: &[&str]) -> std::process::Output {
        let limit = Duration::from_secs(120);
        let mut run = self.run_command(options, command);
        timeout(limit, run.output()).await.unwrap().unwrap()
    }

    async fn until(&self, id: &str, state: &str) -> Value {
        self.until_where(id, state, |_| true).await
    }

    async fn until_where(&self, id: &str, state: &str, matches: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        let reached = timeout(Duration::from_secs(90), async {
            loop {
                last = self.environment(&["show", id]).await;
                if last["state"] == state && matches(&last) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await;
        if reached.is_err() {
            let explained = self.environment(&["explain", id]).await;
            panic!("the environment did not become {state}: {explained} {last}");
        }
        last
    }

    async fn release(&self, shown: &Value) {
        self.environment(&[
            "release",
            shown["id"].as_str().unwrap(),
            "--generation",
            &shown["generation"].to_string(),
        ])
        .await;
    }

    /// Hypervisor processes of this worker.
    fn engines(&self) -> Vec<u32> {
        let mut pids = Vec::new();
        for group in std::fs::read_dir(&self.cgroup)
            .into_iter()
            .flatten()
            .flatten()
        {
            let procs =
                std::fs::read_to_string(group.path().join("cgroup.procs")).unwrap_or_default();
            pids.extend(
                procs
                    .lines()
                    .filter_map(|pid| pid.parse().ok())
                    .filter(|pid: &u32| {
                        std::fs::read_link(format!("/proc/{pid}/exe"))
                            .is_ok_and(|exe| exe.ends_with("firecracker"))
                    }),
            );
        }
        pids
    }

    /// Wait until no process, group, directory or journal of a microVM is
    /// left. The journal goes in the poll after control forgot the lease.
    async fn assert_nothing_left(&self) {
        let left = || {
            let mut left: Vec<_> = ["machines", "leases"]
                .iter()
                .flat_map(|name| std::fs::read_dir(self.root.join(name)).unwrap())
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    !name.starts_with(".lock") && !name.ends_with(".lock")
                })
                .collect();
            left.extend(
                std::fs::read_dir(&self.cgroup)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|path| path.is_dir()),
            );
            left
        };
        let _ = timeout(Duration::from_secs(10), async {
            while !left().is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert_eq!(left(), Vec::<PathBuf>::new());
        assert_eq!(self.engines(), Vec::<u32>::new());
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        let _ = std::fs::write(self.cgroup.join("cgroup.kill"), "1");
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.cgroup.exists() && Instant::now() < deadline {
            for group in std::fs::read_dir(&self.cgroup)
                .into_iter()
                .flatten()
                .flatten()
            {
                let _ = std::fs::remove_dir(group.path());
            }
            let _ = std::fs::remove_dir(&self.cgroup);
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_worker_runs_queued_microvms_and_leaves_nothing_behind() {
    let cluster = Cluster::new().await;
    let host = cluster.host();

    // The node has room for one. The second waits for the first to be gone.
    let first = cluster.request(300).await;
    let ready = cluster.until(&first, "ready").await;
    let engine = cluster.engines();
    assert_eq!(engine.len(), 1);
    let second = cluster.request(5).await;
    assert_eq!(
        cluster.environment(&["show", &second]).await["state"],
        "waiting"
    );
    let explained = cluster.environment(&["explain", &second]).await;
    assert_eq!(explained["fits"], false, "{explained}");
    assert_eq!(explained["reason"], "unavailable", "{explained}");

    // A new microVM process takes over the running guest.
    drop(host);
    let _host = cluster.host();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(cluster.engines(), engine);
    assert_eq!(
        cluster.until(&first, "ready").await["lease"],
        ready["lease"]
    );

    cluster.release(&ready).await;
    cluster.until(&first, "destroyed").await;
    // Nobody gives the second one back. It ends when its time is up.
    cluster.until(&second, "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_worker_reports_the_time_of_each_microvm_start() {
    let cluster = Cluster::new().await;
    let _host = cluster.host();
    let has_measurement = |shown: &Value| shown["lease"]["startupMillis"].is_u64();
    let measured = |shown: &Value| {
        let millis = shown["lease"]["startupMillis"]
            .as_u64()
            .expect("start time");
        assert!(millis < 60_000, "{shown}");
        millis
    };
    let first = cluster.request(300).await;
    let ready = cluster.until_where(&first, "ready", has_measurement).await;
    let first_ms = measured(&ready);
    cluster.release(&ready).await;
    cluster.until(&first, "destroyed").await;

    let second = cluster.request(300).await;
    let ready = cluster.until_where(&second, "ready", has_measurement).await;
    let second_ms = measured(&ready);
    cluster.environment(&["pause", &second]).await;
    cluster.until(&second, "paused").await;
    cluster.environment(&["resume", &second]).await;
    let ready = cluster.until_where(&second, "ready", has_measurement).await;
    let resumed_ms = measured(&ready);
    println!("microvm-start: first={first_ms} second={second_ms} resumed={resumed_ms}");
    cluster.release(&ready).await;
    cluster.until(&second, "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_person_runs_one_command_in_a_microvm() {
    let cluster = Cluster::new().await;
    // The first endpoint accepts TCP but never answers TLS. The live
    // control still supplies leases and connects to the running guest.
    let [slow] = voter_ports::reserve();
    let enrolled = cluster.member.path().join("state/node-enrolment.json");
    let mut state: Value = serde_json::from_slice(&std::fs::read(&enrolled).unwrap()).unwrap();
    state["endpoints"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!(slow.local_addr().unwrap()));
    private_file(&enrolled, &serde_json::to_vec(&state).unwrap());
    let _host = cluster.host();
    let ran = cluster
        .run(
            &[],
            &["sh", "-c", "echo to-output; echo to-errors >&2; exit 7"],
        )
        .await;
    let errors = String::from_utf8_lossy(&ran.stderr);
    assert_eq!(ran.status.code(), Some(7), "{errors}");
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "to-output\n");
    assert!(errors.ends_with("to-errors\n"), "{errors}");
    // The command returned only after the microVM was gone.
    cluster.assert_nothing_left().await;

    // More than one page of output arrives whole.
    let ran = cluster.run(&[], &["sh", "-c", "seq 1 20000"]).await;
    let expected: String = (1..=20_000).map(|line| format!("{line}\n")).collect();
    assert_eq!(ran.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&ran.stdout), expected);

    let started = Instant::now();
    let ran = cluster.run(&["--seconds", "2"], &["sleep", "60"]).await;
    assert_eq!(ran.status.code(), Some(124));
    assert!(started.elapsed() < Duration::from_secs(50));
    cluster.assert_nothing_left().await;

    // Ctrl-C while the program runs.
    let mut run = cluster.run_command(&[], &["sh", "-c", "echo started; sleep 60"]);
    let mut run = run.stdout(Stdio::piped()).spawn().unwrap();
    let mut output = BufReader::new(run.stdout.take().unwrap()).lines();
    let line = timeout(Duration::from_secs(60), output.next_line()).await;
    assert_eq!(line.unwrap().unwrap().as_deref(), Some("started"));
    let process = rustix::process::Pid::from_raw(run.id().unwrap() as i32).unwrap();
    rustix::process::kill_process(process, rustix::process::Signal::INT).unwrap();
    let ended = timeout(Duration::from_secs(40), run.wait()).await;
    assert_eq!(ended.unwrap().unwrap().code(), Some(130));
    cluster.assert_nothing_left().await;
}

/// A coding agent: the real MCP server with a project key of its own.
struct Agent {
    _server: Child,
    input: tokio::process::ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Agent {
    async fn new(cluster: &Cluster, name: &str) -> Self {
        let (organisation, project) = &cluster.project;
        let scope = ["--organisation", organisation, "--project", project];
        let create = [&["key"], &scope[..], &["create", name, "--ephemeral-use"]].concat();
        let key = cluster.daemon.cli(&cluster.control, &create).await;
        let mut server = Command::new(common::client_binary())
            .args(["--api", &cluster.daemon.origin(), "mcp"])
            .args(scope)
            .env("CANAVERAL_MCP_PROJECT_KEY", key["token"].as_str().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            input: server.stdin.take().unwrap(),
            output: BufReader::new(server.stdout.take().unwrap()).lines(),
            _server: server,
        }
    }

    /// The output of the first script since this microVM started.
    async fn shell(&mut self, shown: &Value, script: &str) -> String {
        let mut call = json!({"requestId": shown["id"], "leaseId": shown["lease"]["id"]});
        let found = self.call("capabilities_list", call.clone()).await.unwrap();
        let arguments = json!({
            "channel": found["channel"], "operationId": Uuid::new_v4(), "mutation": 1,
            "program": "/bin/sh", "args": ["-c", script], "env": {}, "cwd": "",
            "stdin": "", "timeout_ms": 60_000, "waitMs": 20_000,
        });
        let Value::Object(arguments) = arguments else {
            unreachable!()
        };
        call.as_object_mut().unwrap().extend(arguments);
        let ran = self.call("commands_run", call).await.unwrap();
        assert_eq!(ran["result"]["code"], 0, "{ran}");
        ran["result"]["stdout"]["data"].as_str().unwrap().into()
    }

    /// The value of a tool, or the code of its problem.
    async fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            }},
        });
        let line = format!("{request}\n");
        tokio::io::AsyncWriteExt::write_all(&mut self.input, line.as_bytes())
            .await
            .unwrap();
        let reply = timeout(Duration::from_secs(60), self.output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut reply: Value = serde_json::from_str(&reply).unwrap();
        let mut answer = reply["result"]["structuredContent"].take();
        assert!(answer.is_object(), "{tool}: {reply}");
        match answer["code"].as_str() {
            Some(code) => Err(code.to_owned()),
            None => Ok(answer["value"].take()),
        }
    }
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn an_agent_is_told_when_its_microvm_worker_stops_polling() {
    let cluster = Cluster::new().await;
    let host = cluster.host();
    let mut agent = Agent::new(&cluster, "Coder").await;
    let id = Uuid::new_v4();
    agent
        .call(
            "environment_request",
            json!({
                "requestId": id, "operationId": Uuid::new_v4(),
                "kind": "linux_sandbox", "workloadKind": "general",
                "image": IMAGE, "imageSource": "installation",
                "architecture": std::env::consts::ARCH,
                "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
                    "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
                "durationSeconds": 300, "access": [], "priority": 1, "preemptible": false,
            }),
        )
        .await
        .unwrap();
    let ready = cluster.until(&id.to_string(), "ready").await;
    let request = json!({"requestId": id});
    let target = json!({"requestId": id, "leaseId": ready["lease"]["id"]});
    agent
        .call("capabilities_list", target.clone())
        .await
        .unwrap();
    assert_eq!(cluster.engines().len(), 1);
    drop(host);
    std::fs::write(cluster.cgroup.join("cgroup.kill"), "1").unwrap();

    let shown = timeout(Duration::from_secs(30), async {
        loop {
            let shown = agent
                .call("environment_status", request.clone())
                .await
                .unwrap();
            assert_eq!(shown["state"], "ready", "{shown}");
            if shown["lease"]["silentSince"].is_u64() {
                break shown;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .expect("control did not notice the silence");
    assert!(
        shown["warning"].as_str().unwrap().contains("may be gone"),
        "{shown}"
    );
    agent.call("capabilities_list", target).await.unwrap_err();

    let _host = cluster.host();
    let gone = cluster.until(&id.to_string(), "destroyed").await;
    assert_eq!(gone["lease"]["endedAs"], "failed", "{gone}");
    assert!(gone["lease"].get("silentSince").is_none(), "{gone}");
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn removing_a_lost_worker_tells_its_agent_and_returns_quota() {
    let cluster = Cluster::new().await;
    let host = cluster.host();
    let mut policy = cluster.environment(&["policy"]).await;
    policy["held"]["count"] = json!(1);
    let path = cluster.control.path().join("ephemeral-policy.json");
    private_file(&path, policy.to_string().as_bytes());
    cluster
        .environment(&["set-policy", "--spec", path.to_str().unwrap()])
        .await;

    let mut agent = Agent::new(&cluster, "Coder").await;
    let id = Uuid::new_v4();
    agent
        .call(
            "environment_request",
            json!({
                "requestId": id, "operationId": Uuid::new_v4(),
                "kind": "linux_sandbox", "workloadKind": "general",
                "image": IMAGE, "imageSource": "installation",
                "architecture": std::env::consts::ARCH,
                "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
                    "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
                "durationSeconds": 300, "access": [], "priority": 1, "preemptible": false,
            }),
        )
        .await
        .unwrap();
    cluster.until(&id.to_string(), "ready").await;
    let waiting = cluster.request(300).await;
    assert_eq!(
        cluster.environment(&["explain", &waiting]).await["reason"],
        "ephemeral_quota"
    );

    drop(host);
    std::fs::write(cluster.cgroup.join("cgroup.kill"), "1").unwrap();
    let node = &cluster.node;
    let version = cluster
        .daemon
        .cli(&cluster.control, &["node", "show", node])
        .await["version"]
        .to_string();
    cluster
        .daemon
        .cli(
            &cluster.control,
            &["node", "remove", node, "--force", "--version", &version],
        )
        .await;

    let shown = agent
        .call("environment_status", json!({"requestId": id}))
        .await
        .unwrap();
    assert_eq!(shown["state"], "destroyed", "{shown}");
    assert_eq!(shown["lease"]["fenced"], true, "{shown}");
    assert!(
        shown["warning"]
            .as_str()
            .unwrap()
            .contains("environment and its files are gone"),
        "{shown}"
    );
    // No machine is left that could ever run the other one.
    let refused = cluster.until(&waiting, "refused").await;
    assert_eq!(refused["refusal"], "ephemeral_unsatisfiable", "{refused}");
    // Nothing is held any more: even a limit of zero is not exceeded.
    policy["held"]["count"] = json!(0);
    private_file(&path, policy.to_string().as_bytes());
    let over = cluster
        .environment(&["set-policy", "--spec", path.to_str().unwrap()])
        .await;
    assert_eq!(over["heldOverLimit"], 0, "{over}");
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn an_agent_edits_files_and_runs_commands_in_its_microvm() {
    let cluster = Cluster::new().await;
    let _host = cluster.host();
    let mut agent = Agent::new(&cluster, "Coder").await;
    let id = Uuid::new_v4();
    agent
        .call(
            "environment_request",
            json!({
                "requestId": id, "operationId": Uuid::new_v4(),
                "kind": "linux_sandbox", "workloadKind": "general",
                "image": IMAGE, "imageSource": "installation",
                "architecture": std::env::consts::ARCH,
                "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
                    "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
                "durationSeconds": 300, "access": [], "priority": 1, "preemptible": false,
            }),
        )
        .await
        .unwrap();
    let ready = cluster.until(&id.to_string(), "ready").await;
    let lease = &ready["lease"]["id"];
    let target = json!({"requestId": id, "leaseId": lease});
    let found = agent.call("capabilities_list", target.clone()).await;
    let channel = found.unwrap()["channel"].take();
    // The arguments of a call on the microVM. Changes carry a number.
    let on_target = |change: Option<u64>, arguments: Value| {
        let mut all = target.clone();
        all["channel"] = channel.clone();
        if let Some(change) = change {
            all["operationId"] = json!(Uuid::new_v4());
            all["mutation"] = json!(change);
        }
        let Value::Object(arguments) = arguments else {
            unreachable!()
        };
        all.as_object_mut().unwrap().extend(arguments);
        all
    };
    let write = |change, text: &str| {
        let data = STANDARD.encode(text);
        on_target(
            Some(change),
            json!({"path": "notes.txt", "data": data, "replace": change > 1, "mode": 0o644}),
        )
    };
    let shell = |change, script: &str| {
        on_target(
            Some(change),
            json!({"program": "/bin/sh", "args": ["-c", script], "env": {}, "cwd": "",
                "stdin": "", "timeout_ms": 60_000}),
        )
    };

    agent
        .call("files_write", write(1, "first draft\n"))
        .await
        .unwrap();
    agent
        .call("files_write", write(2, "second draft\n"))
        .await
        .unwrap();
    let mut run = shell(
        3,
        "sed s/draft/version/ notes.txt > done.txt; cat notes.txt; exit 3",
    );
    run["waitMs"] = json!(20_000);
    let ran = agent.call("commands_run", run).await.unwrap();
    assert_eq!(ran["result"]["code"], 3, "{ran}");
    assert_eq!(ran["result"]["stdout"]["data"], "second draft\n");
    let read = on_target(
        None,
        json!({"path": "done.txt", "offset": 0, "limit": 8192}),
    );
    let read = agent.call("files_read", read).await.unwrap();
    assert_eq!(read["data"], "second version\n");

    // A whole file goes there and comes back.
    let folder = tempfile::tempdir().unwrap();
    let (here, copy) = (folder.path().join("here"), folder.path().join("copy"));
    let data: Vec<u8> = (0..3_000_000_u64).map(|n| (n * n % 251) as u8).collect();
    std::fs::write(&here, &data).unwrap();
    let upload = json!({"file": here, "path": "data.bin", "replace": false, "mode": 0o600});
    let sent = agent.call("files_upload", on_target(Some(4), upload)).await;
    let sent = sent.unwrap();
    assert_eq!(sent["bytes"], data.len());
    let next = sent["nextMutation"].as_u64().unwrap();
    let mut sum = shell(
        next,
        "sha256sum data.bin; cat data.bin data.bin > twice.bin",
    );
    sum["waitMs"] = json!(20_000);
    let sum = agent.call("commands_run", sum).await.unwrap();
    let printed = sum["result"]["stdout"]["data"].as_str().unwrap();
    assert!(
        printed.starts_with(sent["sha256"].as_str().unwrap()),
        "{sum}"
    );
    let download = json!({"path": "twice.bin", "file": copy, "replace": false});
    let download = on_target(Some(next + 1), download);
    let saved = agent.call("files_download", download).await.unwrap();
    assert_eq!(saved["bytes"], 2 * data.len());
    assert_eq!(std::fs::read(&copy).unwrap(), [(&*data), &data].concat());
    let next = saved["nextMutation"].as_u64().unwrap();

    // It opens a port of a program that keeps running.
    let echo = "while :; do nc -l -s 127.0.0.1 -p 8000 -e cat; done";
    let started = agent.call("commands_run", shell(next, echo)).await;
    let command = started.unwrap()["command"].take();
    let open = on_target(None, json!({"port": 8000}));
    let opened = agent.call("ports_open", open).await.unwrap();
    let answer = timeout(Duration::from_secs(30), async {
        let address = opened["address"].as_str().unwrap();
        let mut local = tokio::net::TcpStream::connect(address).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut local, b"hello")
            .await
            .unwrap();
        let mut answer = [0; 5];
        let read = tokio::io::AsyncReadExt::read_exact(&mut local, &mut answer);
        read.await.map(|_| answer)
    })
    .await
    .unwrap();
    assert_eq!(&answer.unwrap(), b"hello", "{opened}");
    let cancel = on_target(Some(next + 1), json!({"command": command}));
    agent.call("commands_cancel", cancel).await.unwrap();
    let inspect = on_target(None, json!({"command": command, "stdout": 0, "stderr": 0}));
    let ended = timeout(Duration::from_secs(20), async {
        loop {
            let command = agent
                .call("commands_inspect", inspect.clone())
                .await
                .unwrap();
            if command["state"] != "running" {
                break command;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(ended["state"], "cancelled");

    // It works in a terminal.
    let open = json!({"program": "/bin/sh", "args": [], "env": {}, "cwd": "",
        "rows": 24, "cols": 80});
    let open = on_target(Some(next + 2), open);
    let opened = agent.call("terminal_open", open).await.unwrap();
    let session = &opened["session"];
    let typed = json!({"session": session, "text": "tty; echo $((6 * 7))\r"});
    let typed = on_target(Some(next + 3), typed);
    agent.call("terminal_write", typed).await.unwrap();
    let mut seen = String::new();
    timeout(Duration::from_secs(20), async {
        let mut cursor = 0;
        while !seen.contains("42") {
            let read = json!({"session": session, "cursor": cursor});
            let read = agent.call("terminal_read", on_target(None, read)).await;
            let read = read.unwrap();
            seen += read["data"].as_str().unwrap();
            cursor = read["offset"].as_u64().unwrap() + read["size"].as_u64().unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no answer in {seen:?}"));
    assert!(seen.contains("/dev/pts/"), "{seen:?}");
    let close = on_target(Some(next + 4), json!({"session": session}));
    agent.call("terminal_close", close).await.unwrap();

    // Another agent of the same project cannot reach into it.
    let mut other = Agent::new(&cluster, "Other").await;
    let refused = other.call("capabilities_list", target.clone()).await;
    assert_eq!(refused.unwrap_err(), "not_found");

    let release = json!({"requestId": id, "operationId": Uuid::new_v4(),
        "generation": ready["generation"]});
    agent.call("environment_release", release).await.unwrap();
    cluster.until(&id.to_string(), "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn an_agent_pauses_its_microvm_and_finds_its_files_after_a_restart() {
    let cluster = Cluster::new().await;
    let host = cluster.host();
    let mut agent = Agent::new(&cluster, "Coder").await;
    let id = Uuid::new_v4();
    let request = json!({
        "requestId": id, "operationId": Uuid::new_v4(),
        "kind": "linux_sandbox", "workloadKind": "general",
        "image": IMAGE, "imageSource": "installation",
        "architecture": std::env::consts::ARCH,
        "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
            "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
        "durationSeconds": 300, "access": [], "priority": 1, "preemptible": false,
    });
    agent.call("environment_request", request).await.unwrap();
    let id = id.to_string();
    let ready = cluster.until(&id, "ready").await;
    // Nothing here writes the disk by itself. One program outlives its command
    // in a session of its own, and saves its work only when it is asked to end.
    let script = "echo kept > notes.txt; \
        setsid sh -c 'trap \"echo saved > work.txt; exit\" TERM; touch listens; \
            while :; do sleep 1; done' < /dev/null > /dev/null 2>&1 & \
        until [ -e listens ]; do sleep 1; done; \
        cat /proc/sys/kernel/random/boot_id";
    let first = agent.shell(&ready, script).await;
    assert_eq!(cluster.engines().len(), 1);
    let change = json!({"requestId": id, "operationId": Uuid::new_v4(),
        "generation": ready["generation"]});
    agent.call("environment_pause", change).await.unwrap();
    let paused = cluster.until(&id, "paused").await;
    assert!(paused["lease"]["keptUntil"].is_u64(), "{paused}");
    assert!(cluster.engines().is_empty(), "a paused microVM still runs");
    let closed = json!({"requestId": id, "leaseId": ready["lease"]["id"]});
    agent.call("capabilities_list", closed).await.unwrap_err();

    // The node process starts anew before anybody comes back.
    drop(host);
    let _host = cluster.host();
    let change = json!({"requestId": id, "operationId": Uuid::new_v4(),
        "generation": ready["generation"]});
    agent.call("environment_resume", change).await.unwrap();
    let resumed = cluster.until(&id, "ready").await;
    assert_eq!(resumed["lease"]["id"], ready["lease"]["id"]);
    let script = "cat notes.txt work.txt /proc/sys/kernel/random/boot_id";
    let second = agent.shell(&resumed, script).await;
    let boot = second.strip_prefix("kept\nsaved\n");
    assert!(boot.is_some_and(|boot| boot != first), "{second}");

    // Its disk is lost in the second round. It says so and waits for a release.
    cluster.environment(&["pause", &id]).await;
    let paused = cluster.until(&id, "paused").await;
    assert!(paused["lease"].get("pauseProblem").is_none(), "{paused}");
    let lease = paused["lease"]["id"].as_str().unwrap();
    let files = cluster.root.join("machines").join(lease);
    std::fs::remove_file(files.join("sandbox-disk")).unwrap();
    let change = json!({"requestId": id, "operationId": Uuid::new_v4(),
        "generation": ready["generation"]});
    agent.call("environment_resume", change).await.unwrap();
    let paused = timeout(Duration::from_secs(30), async {
        loop {
            let shown = cluster.until(&id, "paused").await;
            if shown["lease"].get("pauseProblem").is_some() {
                break shown;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(paused["lease"]["pauseProblem"], "files_missing");
    cluster.release(&paused).await;
    cluster.until(&id, "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_microvm_pauses_by_itself_before_its_time_is_over() {
    let cluster = Cluster::new().await;
    let _host = cluster.host();
    let mut agent = Agent::new(&cluster, "Coder").await;
    let id = Uuid::new_v4();
    let request = json!({
        "requestId": id, "operationId": Uuid::new_v4(),
        "kind": "linux_sandbox", "workloadKind": "general",
        "image": IMAGE, "imageSource": "installation",
        "architecture": std::env::consts::ARCH,
        "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
            "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
        "durationSeconds": 40, "access": [], "priority": 1, "preemptible": false,
        "pauseAtEnd": true,
    });
    agent.call("environment_request", request).await.unwrap();
    let id = id.to_string();
    let ready = cluster.until(&id, "ready").await;
    let first = agent
        .shell(&ready, "echo kept > notes.txt; echo written")
        .await;
    assert_eq!(first, "written\n");
    // Nobody pauses it.
    let paused = cluster.until(&id, "paused").await;
    assert!(paused["lease"]["keptUntil"].is_u64(), "{paused}");
    assert!(paused["lease"].get("pauseProblem").is_none(), "{paused}");
    assert!(cluster.engines().is_empty(), "a paused microVM still runs");

    let change = json!({"requestId": id, "operationId": Uuid::new_v4(),
        "generation": ready["generation"]});
    agent.call("environment_resume", change).await.unwrap();
    let resumed = cluster.until(&id, "ready").await;
    assert_eq!(resumed["lease"]["id"], ready["lease"]["id"]);
    assert_eq!(agent.shell(&resumed, "cat notes.txt").await, "kept\n");
    cluster.release(&resumed).await;
    cluster.until(&id, "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_worker_ends_what_it_can_never_start_and_stops_after_a_new_join() {
    let cluster = Cluster::new().await;
    let mut host = cluster.host();
    // The image is larger than this disk. The request would hold the node's
    // only place for five minutes.
    let small = cluster.request_with_disk(300, 1).await;
    let ended = cluster.until(&small, "destroyed").await;
    assert_eq!(ended["lease"]["endedAs"], "failed", "{ended}");
    let next = cluster.request(300).await;
    let ready = cluster.until(&next, "ready").await;
    cluster.release(&ready).await;
    cluster.until(&next, "destroyed").await;
    cluster.assert_nothing_left().await;

    let state = cluster.member.path().join("state");
    let again = cluster.member.path().join("again");
    join(&cluster.daemon, &cluster.control, &again).await;
    std::fs::rename(&state, cluster.member.path().join("before")).unwrap();
    std::fs::rename(&again, &state).unwrap();
    let ended = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = host.0.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the microVM process still runs for the previous node");
    assert!(!ended.success());
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn a_node_without_kvm_never_gets_a_microvm() {
    let cluster = Cluster::new().await;
    let hidden = Host(
        cluster
            .host_command(&[
                "unshare",
                "--mount",
                "sh",
                "-ec",
                "mount --bind /dev/null /dev/kvm; exec \"$@\"",
                "sh",
                BIN,
            ])
            .spawn()
            .unwrap(),
    );
    let id = cluster.request(300).await;
    // Longer than an offer lives, and many polls and scheduler turns.
    let end = Instant::now() + Duration::from_secs(12);
    while Instant::now() < end {
        let shown = cluster.environment(&["show", &id]).await;
        assert_eq!(shown["state"], "waiting");
        assert!(shown["lease"].is_null());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    drop(hidden);

    // The same node with KVM gets the same request.
    let _host = cluster.host();
    let ready = cluster.until(&id, "ready").await;
    cluster.release(&ready).await;
    cluster.until(&id, "destroyed").await;
    cluster.assert_nothing_left().await;
}

#[tokio::test]
#[ignore = "requires root, KVM and tools/ci/microvm-fixture.sh"]
async fn priority_trial_on_runner_pauses_and_reboots_the_same_lease() {
    let cluster = Cluster::new().await;
    let shown = cluster
        .daemon
        .cli(&cluster.control, &["node", "show", &cluster.node])
        .await;
    let mut budget = shown["cluster"]["budgets"].clone();
    budget["ephemeral"]["diskBytes"] = json!(384 << 20);
    let path = cluster.control.path().join("priority-budgets.json");
    private_file(&path, budget.to_string().as_bytes());
    cluster
        .daemon
        .cli(
            &cluster.control,
            &[
                "node",
                "update",
                &cluster.node,
                "--version",
                &shown["version"].to_string(),
                "--budgets-file",
                path.to_str().unwrap(),
            ],
        )
        .await;
    let _host = cluster.host();
    let mut agent = Agent::new(&cluster, "Priority trial").await;
    let request = |id, level| {
        json!({
            "requestId":id, "operationId":Uuid::new_v4(),
            "kind":"linux_sandbox", "workloadKind":"general", "image":IMAGE,
            "imageSource":"installation", "architecture":std::env::consts::ARCH,
            "resources":{"cpuMillicores":1000,"memoryBytes":256 << 20,
                "diskBytes":128 << 20,"gpuMemoryBytes":0},
            "durationSeconds":300,"queueTtlSeconds":120,"access":[],"level":level,"preemptible":false,
        })
    };
    let change = |row: &Value| {
        json!({
            "requestId":row["id"], "generation":row["generation"], "operationId":Uuid::new_v4(),
        })
    };
    let low = Uuid::new_v4();
    agent
        .call("environment_request", request(low, 3))
        .await
        .unwrap();
    let low = low.to_string();
    let first = cluster.until(&low, "ready").await;
    let boot = agent
        .shell(
            &first,
            "printf 'kept\\n' > priority-trial.txt; sync; cat /proc/sys/kernel/random/boot_id",
        )
        .await;
    let first_boot = Uuid::parse_str(boot.trim()).unwrap();
    let engines = cluster.engines();
    assert_eq!(engines.len(), 1);

    let equal = Uuid::new_v4();
    agent
        .call("environment_request", request(equal, 3))
        .await
        .unwrap();
    let equal = equal.to_string();
    let until = Instant::now() + Duration::from_secs(18);
    while Instant::now() < until {
        assert_eq!(
            cluster.environment(&["show", &equal]).await["state"],
            "waiting"
        );
        assert_eq!(cluster.environment(&["show", &low]).await["state"], "ready");
        assert_eq!(cluster.engines(), engines);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let waiting = cluster.environment(&["show", &equal]).await;
    agent
        .call("environment_cancel", change(&waiting))
        .await
        .unwrap();

    let high = Uuid::new_v4();
    agent
        .call("environment_request", request(high, 2))
        .await
        .unwrap();
    let high = high.to_string();
    cluster.until(&low, "preemption_notice").await;
    let read = json!({"requestId": low});
    let notice = agent
        .call("environment_status", read.clone())
        .await
        .unwrap();
    assert_eq!(notice["state"], "preemption_notice");
    let deadline = notice["lease"]["noticeDeadline"].as_u64().unwrap();
    let noticed_at = notice["logicalTime"].as_u64().unwrap();
    assert!(noticed_at < deadline);
    let capabilities = json!({"requestId": low, "leaseId": first["lease"]["id"]});
    agent.call("capabilities_list", capabilities).await.unwrap();
    assert_eq!(cluster.engines(), engines);

    let paused = cluster.until(&low, "resuming").await;
    assert!(paused["lease"]["keptUntil"].is_u64());
    assert_eq!(paused["lease"]["id"], first["lease"]["id"]);
    let paused = agent
        .call("environment_status", read.clone())
        .await
        .unwrap();
    let paused_at = paused["logicalTime"].as_u64().unwrap();
    assert!(paused_at >= deadline);
    let higher = cluster.until(&high, "ready").await;
    let higher_at = higher["lease"]["admittedAt"].as_u64().unwrap();
    assert!(higher_at >= deadline);
    assert_eq!(cluster.engines().len(), 1);
    assert_ne!(cluster.engines(), engines);
    agent
        .call("environment_release", change(&higher))
        .await
        .unwrap();
    let resumed = cluster.until(&low, "ready").await;
    assert_eq!(resumed["lease"]["id"], first["lease"]["id"]);
    let resumed_at = resumed["lease"]["admittedAt"].as_u64().unwrap();
    assert!(resumed_at >= higher_at);
    let output = agent
        .shell(
            &resumed,
            "cat priority-trial.txt /proc/sys/kernel/random/boot_id",
        )
        .await;
    let second_boot = Uuid::parse_str(output.strip_prefix("kept\n").unwrap().trim()).unwrap();
    assert_ne!(first_boot, second_boot);

    agent
        .call("environment_release", change(&resumed))
        .await
        .unwrap();
    cluster.until(&low, "destroyed").await;
    cluster.assert_nothing_left().await;
    println!(
        "priority-trial-runner {}",
        json!({
            "noticeSeenAt":noticed_at,"noticeDeadline":deadline,"pauseSeenAt":paused_at,
            "higherAdmittedAt":higher_at,"resumedAt":resumed_at,
            "bootBefore":first_boot,"bootAfter":second_boot,
            "sameLease":true,"filesKept":true,"equalInterruptions":0,
        })
    );
}
