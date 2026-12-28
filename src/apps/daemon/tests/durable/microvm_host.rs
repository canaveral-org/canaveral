//! An enrolled worker runs microVMs from the queue: real daemons, the real
//! microVM process and real KVM. `tools/ci/microvm-fixture.sh` prepares the
//! inputs and runs these tests as root in a disposable machine.

use super::*;

const IMAGE: &str = "small";

struct Cluster {
    control: WorkingDirectory,
    member: WorkingDirectory,
    daemon: Daemon,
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
        let offer = daemon.cli(&control, &["join-token", "create"]).await;
        let offer_file = member.path().join("offer");
        private_file(
            &offer_file,
            offer["joinString"].as_str().unwrap().as_bytes(),
        );
        let joined = timeout(
            TIMEOUT,
            Command::new(BIN)
                .args(["--output", "json", "join", "--state-dir"])
                .arg(member.path().join("state"))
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
        let joined: Value = serde_json::from_slice(&joined.stdout).unwrap();
        let node = joined["nodeId"].as_str().unwrap().to_owned();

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
        let id = Uuid::new_v4().to_string();
        let spec = self.control.path().join("environment.json");
        std::fs::write(
            &spec,
            json!({
                "kind": "linux_sandbox", "workloadKind": "general",
                "image": IMAGE, "imageSource": "installation",
                "architecture": std::env::consts::ARCH,
                "resources": {"cpuMillicores": 1000, "memoryBytes": 256 << 20,
                    "diskBytes": 128 << 20, "gpuMemoryBytes": 0},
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
    async fn run(&self, options: &[&str], command: &[&str]) -> std::process::Output {
        let (organisation, project) = &self.project;
        timeout(
            Duration::from_secs(120),
            Command::new(common::client_binary())
                .args(["--api", &self.daemon.origin(), "--session-file"])
                .arg(&self.control.session)
                .args(["environment", "--organisation", organisation])
                .args(["--project", project, "run", "--image", IMAGE])
                .args(["--memory-mib", "256", "--disk-mib", "128"])
                .args(options)
                .arg("--")
                .args(command)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap()
    }

    async fn until(&self, id: &str, state: &str) -> Value {
        let mut last = Value::Null;
        let reached = timeout(Duration::from_secs(90), async {
            loop {
                last = self.environment(&["show", id]).await;
                if last["state"] == state {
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
async fn a_person_runs_one_command_in_a_microvm() {
    let cluster = Cluster::new().await;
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
