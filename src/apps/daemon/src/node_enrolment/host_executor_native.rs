use super::*;
use crate::{
    node_enrolment::{executor, member::contact_placement, placement::Executor},
    registry_fixture::{reply, request, Registry},
};
use canaveral_domain::container_output::{LogPage, LogPosition, LogStream, LOG_PAGE_BYTES};
use std::{collections::BTreeMap, os::fd::AsFd, os::unix::fs::MetadataExt, path::PathBuf};

#[path = "host_executor_native/machine.rs"]
mod machine;

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const LAYER: &str = "application/vnd.oci.image.layer.v1.tar";
/// How long the client resolves the ready server every 250 ms from its own
/// namespace before its one request. Longer than every cadence and lifetime
/// that keeps the answer current: the 2 to 7 s report cadence, the 15 s
/// observation grant plus two 5 s clock ticks, the 11 s consumer margin, the
/// 3 s read cache and the 3 s started receipt. A single well-timed lookup
/// cannot pass it.
const STEADY_SECONDS: u64 = 45;

// The observer in host_http.c sleeps for this period after each DNS reply.
const DNS_WATCH_PERIOD: Duration = Duration::from_millis(250);
const POST_PRUNE_DNS_WINDOW: Duration = Duration::from_secs(2);
// Allow a period for the sleep and one for the reply and scheduling.
const DNS_WATCH_MAX_GAP: Duration = DNS_WATCH_PERIOD.saturating_mul(2);

/// A resolver of one name, run from a member's network namespace with
/// nsenter, that prints every lookup with its time, outcome and response
/// code, to the log or to `output`. The time series records when and how
/// project DNS stopped answering. The watcher is killed on drop, before
/// the namespace has to go.
struct DnsWatch(std::process::Child);

impl DnsWatch {
    fn start(
        root: &Path,
        private: &Path,
        name: &str,
        label: &str,
        command: &str,
        seconds: u64,
        output: Option<&Path>,
    ) -> Option<Self> {
        let (namespace, resolver) = (private.join("netns"), private.join("resolv.conf"));
        if !namespace.exists() || !resolver.exists() {
            return None;
        }
        let child = std::process::Command::new("nsenter")
            .arg(format!("--net={}", namespace.display()))
            .arg(root.join("host-http"))
            .args([command, name, &seconds.to_string()])
            .arg(resolver)
            .arg(label)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(output.map_or_else(std::process::Stdio::inherit, |path| {
                std::fs::File::create(path).unwrap().into()
            }))
            .spawn()
            .unwrap();
        Some(Self(child))
    }
}

impl Drop for DnsWatch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The server's own name, looked up from its namespace through the client's
/// life and cleanup. The resolver answered every lookup, never with
/// NXDOMAIN, always with one address when it named one, and the lookups
/// went on past the client's cleanup. SERVFAIL is allowed: the server is
/// deliberately unready for a while after it serves its one GET. Before
/// member-level fences, the client's cleanup fence silenced the whole
/// project for 0.85 to 2 s.
fn check_server_dns(log: &str, client_ended: std::time::SystemTime, pruned: std::time::SystemTime) {
    let seconds = |at: std::time::SystemTime| {
        at.duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    };
    let mut addresses = std::collections::BTreeSet::new();
    let mut last_after_exit = seconds(client_ended);
    for line in log
        .split_inclusive('\n')
        .take_while(|line| line.ends_with('\n'))
    {
        let line = line.trim_end();
        println!("{line}");
        // server-dns <seconds> #<n> <outcome> rcode=<r> address=<a> took_ms=<t>
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert!(fields.len() == 7 && fields[0] == "server-dns", "{line}");
        let at: f64 = fields[1].parse().unwrap();
        assert_ne!(
            fields[3], "silent",
            "project DNS went silent for the server during the client's life or cleanup: {line}"
        );
        assert!(
            matches!(
                (fields[3], fields[4]),
                ("ok", "rcode=0") | ("no-address", "rcode=2")
            ),
            "unexpected project DNS reply for the server's name: {line}"
        );
        if fields[3] == "ok" {
            addresses.insert(fields[5].to_owned());
        }
        if at >= seconds(client_ended) {
            assert!(
                at - last_after_exit <= DNS_WATCH_MAX_GAP.as_secs_f64(),
                "no DNS observation for {:.3}s after the client ended: {line}",
                at - last_after_exit
            );
            last_after_exit = at;
        }
    }
    assert_eq!(addresses.len(), 1, "the server resolved to {addresses:?}");
    assert!(
        last_after_exit >= seconds(pruned + POST_PRUNE_DNS_WINDOW),
        "the last DNS observation was {:.3}s after pruning, expected at least {POST_PRUNE_DNS_WINDOW:?}",
        last_after_exit - seconds(pruned)
    );
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(bytes))
}

fn hex(bytes: &[u8]) -> String {
    Fingerprint::of(bytes)
        .bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The server and client images of the HTTP program, and the image of the
/// program that keeps its rows in SQLite.
fn fixture_registry(root: &Path) -> (Registry, [String; 3]) {
    use serde_json::json;
    let layer = |program: &str| {
        let layer = std::process::Command::new(root.join("tar-header"))
            .arg("write-pax")
            .stdin(std::fs::File::open(root.join(program)).unwrap())
            .output()
            .unwrap();
        assert!(layer.status.success());
        layer.stdout
    };
    let architecture = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => panic!("unsupported {other}"),
    };
    let mut routes = BTreeMap::new();
    let descriptor =
        |kind, bytes: &[u8]| json!({"digest":digest(bytes),"size":bytes.len(),"mediaType":kind});
    // The client image defaults to serving, with a config distinct from the
    // server's. Only the service spec's declared command and arguments make
    // it fetch, so a dropped override times out.
    let digests = [
        ("host-http", json!({"Entrypoint": ["/hello", "serve"]})),
        (
            "host-http",
            json!({"Entrypoint": ["/hello"], "Cmd": ["serve"]}),
        ),
        ("sqlite-app", json!({"Entrypoint": ["/hello"]})),
    ]
    .map(|(program, process)| {
        let layer = layer(program);
        let config = serde_json::to_vec(&json!({
            "architecture": architecture, "os": "linux",
            "rootfs": {"type":"layers","diff_ids":[digest(&layer)]},
            "config": process,
        }))
        .unwrap();
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion": 2, "mediaType": MANIFEST,
            "config": descriptor(CONFIG, &config), "layers":[descriptor(LAYER, &layer)]
        }))
        .unwrap();
        let manifest_digest = digest(&manifest);
        routes.insert(
            format!("/v2/host/fixture/manifests/{manifest_digest}"),
            (MANIFEST, manifest),
        );
        routes.insert(
            format!("/v2/host/fixture/blobs/{}", digest(&config)),
            ("application/octet-stream", config),
        );
        routes.insert(
            format!("/v2/host/fixture/blobs/{}", digest(&layer)),
            ("application/octet-stream", layer),
        );
        manifest_digest
    });
    // The database case serves the pinned image that the script downloaded.
    if let Ok(files) = std::fs::read_dir(root.join("postgresql")) {
        for file in files {
            let path = file.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let (kind, digest) = name.split_once('-').unwrap();
            let media_type = match kind {
                "index" => INDEX,
                "manifest" => MANIFEST,
                _ => "application/octet-stream",
            };
            let folder = if kind == "blob" { "blobs" } else { "manifests" };
            routes.insert(
                format!("/v2/library/postgres/{folder}/sha256:{digest}"),
                (media_type, std::fs::read(&path).unwrap()),
            );
        }
    }
    let cert = CertificateDer::from(std::fs::read(root.join("registry-cert.der")).unwrap());
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(
        std::fs::read(root.join("registry-key.der")).unwrap(),
    ));
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    );
    let registry = Registry::spawn(move |socket| {
        let server = rustls::ServerConnection::new(config.clone()).unwrap();
        let mut stream = rustls::StreamOwned::new(server, socket);
        let Some(request) = request(&mut stream) else {
            return;
        };
        assert!(request.authorization.is_none());
        if let Some((kind, body)) = routes.get(&request.path) {
            reply(&mut stream, 200, &[("Content-Type", kind)], body).unwrap();
        } else {
            reply(&mut stream, 404, &[], &[]).unwrap();
        }
        stream.conn.send_close_notify();
        let _ = stream.conn.write_tls(&mut stream.sock);
    });
    (registry, digests)
}

async fn read_lines(
    relay: &canaverald::container_output::Relay,
    node: NodeActor,
    slot: canaverald::container_output::Slot,
    from: Option<LogPosition>,
) -> LogPage {
    use canaverald::container_output::{LogRead, Read, Tail};
    let read = Read {
        slot,
        prefer_exit: false,
        log: Some(LogRead {
            from,
            bytes: LOG_PAGE_BYTES,
        }),
    };
    match relay.read(node, vec![read]).await.unwrap().pop() {
        Some(Tail::Log { page }) => page,
        _ => panic!("the host sent no lines"),
    }
}

fn tool(path: PathBuf) -> serde_json::Value {
    let path = path.canonicalize().unwrap();
    serde_json::json!({"path": path, "sha256":hex(&std::fs::read(path).unwrap())})
}

fn setup_worker(root: &Path, private: &Path, project: ProjectScope) -> PathBuf {
    configure_worker(root, private, project, Case::Renewal)
}

fn configure_worker(root: &Path, private: &Path, project: ProjectScope, case: Case) -> PathBuf {
    let path = private.join("host-worker.json");
    let bin = |name| tool(root.join("bin").join(name));
    let system = |name: &str| {
        let output = std::process::Command::new("sh")
            .args(["-c", "command -v \"$1\"", "fixture", name])
            .output()
            .unwrap();
        assert!(output.status.success(), "native fixture tool {name}");
        tool(PathBuf::from(
            String::from_utf8(output.stdout).unwrap().trim(),
        ))
    };
    let mut config = serde_json::json!({
        "organisation": project.organisation_id,
        "runtimeRoot": private.join("runtime"),
        "networkRoot": private.join("network"),
        "registryStaging": private.join("staging"),
        "containerdSocket": root.join("run/containerd.sock"),
        "containerdVersion": std::fs::read_to_string(root.join("version")).unwrap().trim(),
        "cgroupParent": std::fs::read_to_string(root.join("cgroup")).unwrap().trim(),
        "cpuMillis": 1000, "memoryBytes": 268_435_456u64, "processLimit": 64,
        "imageRoot": root.join("root"), "imageCacheBytes": 2_147_483_648u64, "imageBytes": 33_554_432u64,
        "range": { "base": "10.80.0.0", "prefix": 24, "project_prefix": 28 },
        "ctr": bin("ctr"), "shim": bin("containerd-shim-runc-v2"), "runc": bin("runc"),
        "ip": system("ip"), "nsenter": system("nsenter"), "nft": system("nft"),
        "conntrack": system("conntrack"),
    });
    if case == Case::Database {
        config["memoryBytes"] = serde_json::json!(1_u64 << 30);
        config["imageBytes"] = serde_json::json!(1_u64 << 30);
    }
    if case != Case::Renewal {
        // The machine of a test ends without a keeper.
        if case != Case::Machine {
            config["keeperSocket"] = serde_json::json!(keeper_socket(private));
        }
        let disks = private.join("disks");
        private_file::private_state_dir(&disks).unwrap();
        config["volumeRoot"] = serde_json::json!(disks);
        config["volumeMount"] = serde_json::json!({
            "root": root.join("service-mounts"), "mkfs": system("mke2fs"),
        });
    }
    if case == Case::Renewal {
        // This one cannot start, which must not keep containers from running.
        let no_folder = path.join("vm-engine");
        config["virtualMachines"] = serde_json::json!({
            "root": private.join("machines"), "imageRoot": private.join("machine-images"),
            "imageCacheBytes": 1 << 30, "engineRoot": no_folder,
        });
    }
    if case == Case::Machine {
        config["virtualMachines"] = machine::settings(private);
        config["cpuMillis"] = machine::BUDGET.cpu_millicores.into();
        config["memoryBytes"] = machine::BUDGET.memory_bytes.into();
        config["processLimit"] = 512.into();
    }
    save(&path, &config, false).unwrap();
    path
}

fn keeper_socket(private: &Path) -> PathBuf {
    private.join("keeper/keeper.sock")
}

const RESTART_CHILD: &str = "CNV_HOST_EXECUTOR_RESTART_CHILD";
const RESTART_SOCKET: &str = "CNV_HOST_EXECUTOR_RESTART_SOCKET";

struct FixtureProcess(std::process::Child);

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Whether the executor has told this daemon what it can run. It then says
/// all of it, and what it runs itself.
fn reports_executor(inventory: &NodeInventory) -> bool {
    let software = NodeSoftware::from_features(&inventory.features);
    assert!(software.daemon.is_some());
    let reported = software.executor.is_some();
    let others = [
        canaverald::CONTROL_CHANGE_FEATURE,
        VOLUME_SNAPSHOT_FEATURE,
        VOLUME_SNAPSHOT_FOLLOW_FEATURE,
    ];
    for feature in SERVICE_FEATURES.into_iter().chain(others) {
        assert_eq!(inventory.features.contains(feature), reported, "{feature}");
    }
    reported
}

fn restart_child(root: &Path, local: &Path) {
    use std::sync::atomic::Ordering;
    let control = Arc::new(executor::FixtureControl::default());
    let observer = control.clone();
    let marker = local.join("restart-worker-opened");
    std::thread::spawn(move || {
        while !observer.opened.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The case that starts more than one finds the marker of the first.
        private_file::write_durable(&marker, b"", true).unwrap();
    });
    executor::Worker::run_fixture(
        local.join("daemon"),
        local.join("queue"),
        local.join("host-worker.json"),
        std::env::var_os(RESTART_SOCKET).map(Into::into),
        std::fs::read(root.join("registry-ca.pem")).unwrap(),
        control,
    )
    .unwrap();
}

/// Run the executor of `local` in a process of its own, on `socket` or
/// with the shared queue directory.
fn executor_process(local: &Path, socket: Option<&Path>) -> FixtureProcess {
    let module = module_path!().split_once("::").unwrap().1;
    let case = format!("{module}::enrolled_container_stops_when_its_control_grants_end");
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &case, "--ignored", "--nocapture"])
        .env(RESTART_CHILD, local);
    if let Some(socket) = socket {
        command.env(RESTART_SOCKET, socket);
    }
    FixtureProcess(command.spawn().unwrap())
}

fn assert_restart_contains_before_opening_containerd(
    root: &Path,
    daemon: &Path,
    queue: &Path,
    config: &Path,
    ca: Vec<u8>,
) {
    let local = config.parent().unwrap();
    // Unlike a process exit, stopping the in-process worker can leave an
    // endpoint reader holding the runtime until its next publication check.
    // Prove the journal is free before starting the separate crash fixture.
    {
        let journal = std::fs::File::open(local.join("runtime/.lock")).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(8);
        loop {
            match journal.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("previous worker did not release its journal: {error}"),
            }
        }
    }
    let mut exited_worker = executor_process(local, None);
    let opened = local.join("restart-worker-opened");
    let until = std::time::Instant::now() + Duration::from_secs(8);
    while !opened.exists() {
        assert!(
            exited_worker.0.try_wait().unwrap().is_none(),
            "executor child exited before opening"
        );
        assert!(
            std::time::Instant::now() < until,
            "executor child did not open"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let parent = std::fs::read_to_string(root.join("cgroup")).unwrap();
    let group = Path::new(parent.trim()).join(format!("r-{:064x}", 1));
    std::fs::create_dir(&group).unwrap();
    let mut survivor = FixtureProcess(
        std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
    );
    std::fs::write(group.join("cgroup.procs"), survivor.0.id().to_string()).unwrap();
    exited_worker.0.kill().unwrap();
    assert!(!exited_worker.0.wait().unwrap().success());
    assert!(std::fs::read_to_string(group.join("cgroup.events"))
        .unwrap()
        .lines()
        .any(|line| line == "populated 1"));
    let mut wrong_version: serde_json::Value = load(config).unwrap().unwrap();
    wrong_version["containerdVersion"] = "0.0.0-restart-fixture".into();
    let wrong_config = config.with_file_name("restart-worker.json");
    save(&wrong_config, &wrong_version, false).unwrap();
    let result = executor::Worker::run_fixture(
        daemon.to_owned(),
        queue.to_owned(),
        wrong_config,
        None,
        ca,
        Arc::new(executor::FixtureControl::default()),
    );
    let events = std::fs::read_to_string(group.join("cgroup.events")).unwrap();
    let already_exited = survivor.0.try_wait().unwrap().is_some();
    if !already_exited {
        let _ = survivor.0.kill();
        survivor.0.wait().unwrap();
    }
    std::fs::remove_dir(&group).unwrap();
    assert!(matches!(
        result,
        Err(Failure::Local("host_executor_containerd_unavailable"))
    ));
    assert!(
        events.lines().any(|line| line == "frozen 1")
            && events.lines().any(|line| line == "populated 0"),
        "restart reached the engine before containing the surviving cgroup: {events}"
    );
    println!("restart contained the surviving cgroup before containerd version validation");
}

struct FinishWorker(Arc<executor::FixtureControl>);

impl Drop for FinishWorker {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        self.0.stop.store(true, Ordering::Release);
        self.0.park.store(false, Ordering::Release);
    }
}

/// The names of what this fixture's organisation has in containerd.
fn owned(root: &Path, project: ProjectScope, kind: &str) -> String {
    let output = std::process::Command::new(root.join("bin/ctr"))
        .arg("--address")
        .arg(root.join("run/containerd.sock"))
        .args(["--timeout", "5s", "--namespace"])
        .arg(format!("org-{}", project.organisation_id.simple()))
        .args([kind, "list", "--quiet"])
        .output()
        .unwrap();
    assert!(output.status.success(), "fixture {kind} inventory");
    String::from_utf8(output.stdout).unwrap()
}

fn owned_tasks(root: &Path, project: ProjectScope) -> String {
    let output = std::process::Command::new(root.join("bin/ctr"))
        .arg("--address")
        .arg(root.join("run/containerd.sock"))
        .args([
            "--timeout",
            "5s",
            "--namespace",
            &format!("org-{}", project.organisation_id.simple()),
            "tasks",
            "list",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

fn server_pid(root: &Path, project: ProjectScope) -> u32 {
    let tasks = owned_tasks(root, project);
    let mut tasks = tasks.lines().skip(1);
    let server = tasks.next().expect("server task");
    assert!(tasks.next().is_none(), "client task still present");
    server.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Wait until the kernel holds the process in a write. No signal ends that.
async fn wait_until_stuck(pid: u32) {
    let until = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        if stat.rsplit(')').next().unwrap().starts_with(" D ") {
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "the service does not wait: {stat}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn server_cgroup(root: &Path, project: ProjectScope) -> PathBuf {
    let pid = server_pid(root, project);
    let membership = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let group = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .unwrap();
    let replica = Path::new("/sys/fs/cgroup")
        .join(group)
        .parent()
        .unwrap()
        .to_path_buf();
    let parent = std::fs::read_to_string(root.join("cgroup")).unwrap();
    assert_eq!(replica.parent().unwrap(), Path::new(parent.trim()));
    replica
}

/// The last deadline of the only service, once the executor has renewed it.
fn renewed_deadline(queue: &Path) -> Option<u64> {
    let armed = std::fs::read_dir(queue.with_extension("live"))
        .ok()?
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_str().unwrap().ends_with("-armed.json"))?;
    let armed: serde_json::Value = load(&armed).unwrap()?;
    armed["armed"]["due"].as_u64()
}

/// A keeper that answers nothing for a while.
#[derive(Default)]
enum Silence {
    #[default]
    Before,
    Since(std::time::Instant, u64),
    /// The last deadline seen, and how many came since the keeper goes on.
    After(u64, u8),
}

impl Silence {
    /// Whether it is over, and the keeper has confirmed `due` since.
    fn over(&mut self, keeper: &crate::host_keeper::native::Process, due: u64) -> bool {
        match self {
            Self::Before => {
                keeper.pause();
                *self = Self::Since(std::time::Instant::now(), due);
            }
            Self::Since(since, first) if since.elapsed() > Duration::from_secs(10) => {
                assert!(due > *first, "the executor renewed nothing meanwhile");
                keeper.resume();
                *self = Self::After(due, 0);
            }
            Self::Since(..) => {}
            // The first one can still be from before the keeper went on.
            Self::After(last, renewals) if due > *last => {
                *last = due;
                *renewals += 1;
            }
            Self::After(..) => {}
        }
        matches!(self, Self::After(_, 2))
    }
}

/// Watch the only service of a host without an executor until it has ended.
async fn ends_at_its_deadline(root: &Path, project: ProjectScope, queue: &Path) {
    let events = server_cgroup(root, project).join("cgroup.events");
    let due = renewed_deadline(queue).unwrap();
    let clock = canaveral_supervisor::BootClock::open().unwrap();
    let now = || clock.sample_non_decreasing().unwrap().1 .0;
    assert!(now() < due, "the running service had no live lease");
    while !std::fs::read_to_string(&events)
        .unwrap()
        .lines()
        .any(|line| line == "populated 0")
    {
        assert!(
            now() <= due + 3_000_000_000,
            "the service outlived its lease on a host without an executor"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(now() >= due, "the service ended before its deadline");
    println!("the service ended at its deadline on a host without an executor");
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture"]
async fn enrolled_container_stops_when_its_control_grants_end() {
    run(Case::Renewal).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_reopens_its_managed_volume_after_exit() {
    run(Case::VolumeAfterExit).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_reopens_its_managed_volume_after_an_executor_restart() {
    run(Case::VolumeAfterRestart).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the prepared Linux host executor fixture, KVM and a system image"]
async fn enrolled_vm_keeps_its_disk_and_reaches_its_project() {
    run(Case::Machine).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture with the PostgreSQL image"]
async fn enrolled_host_runs_a_postgresql_database_and_keeps_its_data() {
    run(Case::Database).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_host_keeps_a_sqlite_database_through_crashes_and_a_new_version() {
    run(Case::Sqlite).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_ends_by_itself_when_its_service_is_stopped() {
    run(Case::VolumeAfterStop).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_ends_at_its_deadline_without_an_executor() {
    run(Case::VolumeAfterLoss).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_that_its_keeper_ended_reports_no_exit() {
    run(Case::VolumeAfterKeeperLoss).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_goes_on_when_its_executor_restarts() {
    run(Case::Restart).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_sees_its_managed_volume_grow() {
    run(Case::VolumeGrowth).await;
}

#[tokio::test]
#[ignore = "requires the prepared Linux host executor fixture and a private mount root"]
async fn enrolled_container_fills_its_managed_volume_and_goes_on() {
    run(Case::VolumeFull).await;
}

/// What a run of the enrolled host proves.
#[derive(Clone, Copy, PartialEq)]
enum Case {
    Renewal,
    VolumeAfterExit,
    VolumeAfterRestart,
    /// Stops while its volume is paused, then starts again.
    VolumeAfterStop,
    /// The executor is killed and none is started until the lease is over.
    VolumeAfterLoss,
    /// The keeper is killed and its stop step ends the service.
    VolumeAfterKeeperLoss,
    /// A virtual machine beside the service.
    Machine,
    /// A service without a volume or a secret, whose executor is killed and
    /// started.
    Restart,
    /// Grows once under the running service, and once while its executor is
    /// dead.
    VolumeGrowth,
    /// Fills its volume and goes on once there is room again.
    VolumeFull,
    Database,
    Sqlite,
}

impl Case {
    /// The file in the volume after which the running executor is killed.
    fn kill_after(self) -> Option<&'static str> {
        match self {
            Self::VolumeAfterRestart | Self::VolumeAfterLoss => Some("marker"),
            Self::VolumeGrowth => Some("grown"),
            _ => None,
        }
    }
}

/// A host whose executor is killed and started while its service runs.
struct RestartedHost<'a> {
    root: &'a Path,
    local: &'a Path,
    socket: &'a Path,
    project: ProjectScope,
    queue: &'a Path,
    last: Option<RemoteProgress>,
    permits: Vec<u64>,
}

impl RestartedHost<'_> {
    fn saw(&mut self, progress: RemoteProgress) {
        let permit = progress.work.permit.id;
        if self.permits.last() != Some(&permit) {
            self.permits.push(permit);
        }
        if self.last.map(|last| last.result) != Some(progress.result) {
            println!("permit {permit}: {:?}", progress.result);
        }
        self.last = Some(progress);
    }

    fn start(&self) -> (FixtureProcess, std::time::Instant) {
        let process = executor_process(self.local, Some(self.socket));
        (process, std::time::Instant::now())
    }

    async fn until(
        &mut self,
        what: &str,
        pass: &mut impl AsyncFnMut(&mut Self),
        done: impl Fn(&Self) -> bool,
    ) {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !done(self) {
                pass(self).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{what}: {:?}", self.last.map(|last| last.result)));
    }

    /// Replaces the executor while its records no longer say of the container
    /// that runs that it did start.
    fn start_unaccounted(&self, mut executor: FixtureProcess) -> FixtureProcess {
        let pid = server_pid(self.root, self.project);
        executor.0.kill().unwrap();
        executor.0.wait().unwrap();
        let mut changed = 0;
        for path in std::fs::read_dir(self.queue).unwrap() {
            let path = path.unwrap().path();
            if !path.to_str().unwrap().ends_with("-execution.json") {
                continue;
            }
            let mut row: serde_json::Value = load(&path).unwrap().unwrap();
            if row["done"] == false {
                row["start_confirmed"] = false.into();
                save(&path, &row, true).unwrap();
                changed += 1;
            }
        }
        assert_eq!(changed, 1);
        assert_eq!(server_pid(self.root, self.project), pid);
        self.start().0
    }

    /// The fixture's script owns containerd, and restarts it when asked.
    async fn restart_engine(&self) {
        let asked = self.root.join("restart-engine");
        std::fs::write(&asked, b"").unwrap();
        tokio::time::timeout(Duration::from_secs(40), async {
            while asked.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("containerd did not start again");
    }

    /// The service answers its health check, by a result later than `than`.
    fn healthy(&self, than: u64) -> bool {
        self.last.is_some_and(|last| {
            matches!(last.result, RemoteResult::Probe { sample }
                if sample.passed && sample.sequence > than)
        })
    }

    fn sample(&self) -> u64 {
        match self.last.unwrap().result {
            RemoteResult::Probe { sample } => sample.sequence,
            other => panic!("no health check result: {other:?}"),
        }
    }

    async fn run(
        &mut self,
        config: &Path,
        relay: &canaverald::container_output::Relay,
        node: NodeActor,
        object: Object,
        pass: &mut impl AsyncFnMut(&mut Self),
    ) {
        let slot = |last: RemoteProgress| canaverald::container_output::Slot {
            object,
            generation: last.work.generation(),
            replica: 0,
            reservation_revision: last.work.permit.reservation_revision.unwrap(),
        };
        let (mut executor, _) = self.start();
        self.until("the service did not start", pass, |host| {
            host.healthy(1) && renewed_deadline(host.queue).is_some()
        })
        .await;
        let pid = server_pid(self.root, self.project);
        let started = process_start(pid);
        let before = read_lines(relay, node, slot(self.last.unwrap()), None).await;
        assert!(before.runs[0].lines[0].text.starts_with("count "));

        // Twice, so that a container taken over is one that can be.
        // An upgrade also stops and starts containerd in between.
        for upgrade in [false, true] {
            let (due, sample) = (renewed_deadline(self.queue).unwrap(), self.sample());
            executor.0.kill().unwrap();
            executor.0.wait().unwrap();
            let gone = std::time::Instant::now();
            if upgrade {
                self.restart_engine().await;
            }
            let begun;
            (executor, begun) = self.start();
            self.until("the lease was not renewed", pass, |host| {
                renewed_deadline(host.queue).is_some_and(|next| next > due)
            })
            .await;
            println!(
                "the next executor renewed the lease after {} ms, {} ms from its start",
                gone.elapsed().as_millis(),
                begun.elapsed().as_millis()
            );
            self.until("no new health check", pass, |host| host.healthy(sample))
                .await;
            assert_eq!(server_pid(self.root, self.project), pid);
            assert_eq!(process_start(pid), started);
            assert_eq!(self.permits.len(), 1, "a second copy was asked for");
        }

        // Nothing the service wrote meanwhile is lost, and it is not stuck.
        let after = read_lines(relay, node, slot(self.last.unwrap()), None).await;
        let numbers: Vec<u64> = after
            .runs
            .iter()
            .flat_map(|run| &run.lines)
            .map(|line| line.text.strip_prefix("count ").unwrap().parse().unwrap())
            .collect();
        assert!(after.dropped, "the lines of the earlier executor are gone");
        assert!(numbers.len() > 10, "{numbers:?}");
        assert!(
            numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{numbers:?}"
        );

        // What the host cannot account for ends, and a new copy follows.
        let executor = self.start_unaccounted(executor);
        self.until("the service did not start again", pass, |host| {
            host.permits.len() == 2 && host.healthy(0)
        })
        .await;
        assert_ne!(server_pid(self.root, self.project), pid);
        assert!(config.exists());

        // Nobody asks for a third copy, so the host ends with none.
        let last = self.start_unaccounted(executor);
        tokio::time::timeout(Duration::from_secs(60), async {
            while !owned(self.root, self.project, "containers").is_empty() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .expect("the last container did not end");
        assert_eq!(owned(self.root, self.project, "tasks"), "");
        drop(last);
    }
}

/// When the kernel started a process, so that a number used twice shows.
fn process_start(pid: u32) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields = stat.rsplit(')').next().unwrap();
    fields.split_whitespace().nth(19).unwrap().to_owned()
}

/// Stops or starts a service, as an edit of that one setting.
async fn set_stopped(store: &impl Store, operator: Actor, object: Object, stopped: bool) {
    let read = Query {
        actor: operator,
        at: now(),
        kind: QueryKind::Get(Subject::Object(object)),
    };
    let View::Resource(Resource::Permanent(row)) = store.read(read).await.unwrap().unwrap().value
    else {
        panic!("the service is gone")
    };
    let command = CommandV2 {
        actor: operator,
        at: now(),
        operation: Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(format!("stopped {stopped}").as_bytes()),
        }),
        if_match: Some(row.version),
        mutation: Mutation::EditPermanent {
            object,
            patch: serde_json::json!({"workload":{"config":{"stopped":stopped}}}),
            manager: PermanentManager::Direct,
        },
    };
    let result = store.propose(Command::V2(command)).await.unwrap();
    assert!(
        matches!(result, Outcome::V1(Applied::Resource(_))),
        "{result:?}"
    );
}

/// The model that the managed service reads at `/run/model`.
const MODEL: Uuid = Uuid::from_u128(940);
const MODEL_FILE: (&str, &[u8]) = ("tiny.gguf", b"fixture-model-marker\n");

/// Puts the model on this host as a finished download leaves it.
fn stock_model(daemon: &Path) -> canaveral_image_cache::models::shelf::Shelf {
    use std::os::unix::fs::PermissionsExt;
    let root = daemon.join(crate::node_enrolment::models::FOLDER);
    let shelf = canaveral_image_cache::models::shelf::Shelf::open(&root).unwrap();
    let folder = root.join("models").join(MODEL.to_string());
    std::fs::create_dir(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    let file = folder.join(MODEL_FILE.0);
    std::fs::write(&file, MODEL_FILE.1).unwrap();
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o444)).unwrap();
    // A download makes this too, before the model appears.
    std::fs::create_dir(root.join("holds").join(MODEL.to_string())).unwrap();
    assert_eq!(shelf.list().unwrap(), [MODEL]);
    shelf
}

/// The one volume the fixture's executor has mounted.
fn mounted_volume(root: &Path) -> Option<PathBuf> {
    // A flush in progress has a file here too.
    let mut mounts = std::fs::read_dir(root.join("service-mounts"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir());
    let mount = mounts.next()?;
    assert!(mounts.next().is_none(), "one volume has two mounts");
    Some(mount)
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk(&path));
        }
        found.push(path);
    }
    found
}

/// The executor of the host, in this process or in one that can be killed.
enum HostWorker {
    Thread(tokio::task::JoinHandle<Result<(), Failure>>),
    Process(FixtureProcess),
}

impl HostWorker {
    fn stopped(&mut self) -> bool {
        match self {
            Self::Thread(worker) => worker.is_finished(),
            Self::Process(process) => process.0.try_wait().unwrap().is_some(),
        }
    }
}

/// One enrolled host and its controller, driven until the database of an
/// owner reaches what the owner asked for.
struct DatabaseHost<'a> {
    store: &'a SqliteStore,
    output: &'a canaverald::container_output::Relay,
    owner: Actor,
    probe: &'a mesh::Probe,
    identity: (&'a MemberState, &'a KeyPair),
    member: placement::Member,
    queue: executor::Queue,
    subject: NodeActor,
    planner: crate::remote_placement::PlacementReconciler,
    root: &'a Path,
    object: Object,
    imports: crate::remote_placement::ImageResolver,
    worker: HostWorker,
}

impl DatabaseHost<'_> {
    async fn read(&self) -> Option<Database> {
        let reply = self
            .store
            .read(Query {
                actor: self.owner,
                at: 0,
                kind: QueryKind::Get(Subject::Object(self.object)),
            })
            .await
            .unwrap();
        match reply {
            Ok(view) => match view.value {
                View::Resource(Resource::Database(database)) => Some(*database),
                other => panic!("not a database: {other:?}"),
            },
            Err(ErrorCode::NotFound) => None,
            Err(error) => panic!("database read failed: {error:?}"),
        }
    }

    async fn ask(&self, mutation: Mutation) {
        let version = self.read().await.map(|database| database.version);
        let operation = Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
        };
        let command = Command::V2(CommandV2 {
            actor: self.owner,
            at: 0,
            operation: Some(operation),
            if_match: version,
            mutation,
        });
        let reply = self.store.propose(command).await.unwrap();
        assert!(
            matches!(
                reply,
                Outcome::V1(Applied::Resource(Resource::Database(_)) | Applied::Empty)
            ),
            "{reply:?}"
        );
    }

    /// Runs the host and the controller until the database is in `phase`, or
    /// gone for `None`, and its server is no longer the process `not`.
    async fn until(&mut self, phase: Option<DatabasePhase>, not: Option<u32>) {
        let began = std::time::Instant::now();
        let mut last = None;
        loop {
            let passed = self.turn().await;
            let status = self
                .read()
                .await
                .map(|database| database.status.expect("a read has a status"));
            if last != Some(status.clone()) {
                println!("database after {:?}: {status:?}", began.elapsed());
                last = Some(status.clone());
            }
            if status.map(|status| status.phase) == phase
                && (not.is_none() || self.pid().is_some_and(|pid| Some(pid) != not))
            {
                return;
            }
            assert!(
                began.elapsed() < Duration::from_secs(180),
                "the database did not become {phase:?}"
            );
            tokio::time::sleep(self.member.next_pause(passed)).await;
        }
    }

    /// One round of the host and the controller. Says whether the host got
    /// its answers.
    async fn turn(&mut self) -> bool {
        assert!(!self.worker.stopped(), "the database worker stopped");
        let (state, key) = self.identity;
        let passed = self
            .member
            .pass(self.probe, Some(&self.queue), &mut |request, probe| {
                contact_placement(state, key, request, probe)
            })
            .await
            .is_ok();
        // A server carries the pins of its own image.
        self.planner
            .step(self.store, true, Some(&self.imports), None)
            .await
            .unwrap();
        passed
    }

    /// The server's process on the host, from containerd.
    fn pid(&self) -> Option<u32> {
        let tasks = owned_tasks(self.root, self.object.collection.project().unwrap());
        let mut tasks = tasks.lines().skip(1);
        let task = tasks.next()?;
        assert!(tasks.next().is_none(), "a database has one server");
        Some(task.split_whitespace().nth(1).unwrap().parse().unwrap())
    }

    /// What the running server printed since it started.
    async fn log(&self) -> String {
        self.output()
            .await
            .expect("no output of the running server")
    }

    /// What the running copy of the server or the connected service printed.
    async fn output(&self) -> Option<String> {
        use canaverald::container_output::{Read, Slot, Tail};
        let database = self.read().await.unwrap();
        let object = Object {
            collection: Collection::Permanent {
                project: self.object.collection.project().unwrap(),
                resource_kind: PermanentKind::Service,
            },
            id: match database.runtime {
                Some(runtime) => runtime.service_id,
                None => database.service_id.unwrap(),
            },
        };
        let subject = self.subject;
        let reply = self
            .store
            .read(Query {
                actor: Actor::Node(subject),
                at: 0,
                kind: QueryKind::PermanentExecution { object, replica: 0 },
            })
            .await
            .unwrap()
            .unwrap();
        let View::PermanentExecution(view) = reply.value else {
            panic!("no execution of the server");
        };
        let permit = view.permit?;
        let slot = Slot {
            object,
            generation: permit.generation,
            replica: 0,
            reservation_revision: permit.reservation_revision?,
        };
        let read = Read {
            slot,
            prefer_exit: false,
            log: None,
        };
        match self.output.read(subject, vec![read]).await.unwrap().pop() {
            Some(Tail::Running { members }) => Some(members[0].stderr.text.clone()),
            _ => None,
        }
    }

    /// Runs one of PostgreSQL's own tools inside the container, as its user.
    fn tool(&self, args: &[&str]) -> (bool, String) {
        let output = std::process::Command::new("nsenter")
            .arg(format!("--target={}", self.pid().expect("server task")))
            .args(["--mount", "--net", "--ipc", "--pid"])
            .args(["--setuid=65534", "--setgid=65534", "--"])
            .arg(format!("/usr/lib/postgresql/18/bin/{}", args[0]))
            .args(&args[1..])
            .env_clear()
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8(text).unwrap().trim().to_owned(),
        )
    }

    fn sql(&self, query: &str) -> String {
        let base = ["psql", "-h", "/tmp", "-U", "canaveral", "-d", "postgres"];
        let (passed, text) = self.tool(&[&base[..], &["-XAt", "-c", query]].concat());
        assert!(passed, "{query}: {text}");
        text
    }

    /// Tells control what this host's executor can run, once it says so.
    /// Control ignores a report from the same second as the one before, and
    /// this host may have enrolled in this very second.
    async fn report_features(&mut self, daemon: &Path) {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            assert!(!self.worker.stopped(), "the database worker stopped");
            let inventory = canaverald::inventory(daemon, true).await.unwrap();
            if reports_executor(&inventory) {
                let report = Mutation::ReportInventory {
                    node_id: self.subject.node_id,
                    incarnation: self.subject.incarnation,
                    inventory,
                };
                let actor = Actor::Node(self.subject);
                match propose(self.store, None, actor, report, None)
                    .await
                    .unwrap()
                {
                    Applied::Resource(_) => return,
                    Applied::Empty => {}
                    other => panic!("control refused the report: {other:?}"),
                }
            }
            assert!(std::time::Instant::now() < until, "no executor features");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn check(mut self, daemon: &Path, registry: String) -> HostWorker {
        self.report_features(daemon).await;
        let mut launch = postgresql_launch();
        for image in &mut launch.images {
            image.name.registry.clone_from(&registry);
        }
        let ServiceImage::Registry(image) = &mut launch.image else {
            panic!("the database image has no name");
        };
        image.registry = registry;
        let server = DatabaseServer {
            size_bytes: MIN_DATABASE_BYTES,
            memory_bytes: 256 << 20,
            cpu_millicores: 500,
            node_id: None,
        };
        let start = || {
            Some(Box::new(DatabaseStart {
                server,
                launch: launch.clone(),
            }))
        };
        let object = self.object;
        self.ask(Mutation::CreateDatabase {
            object,
            spec: DatabaseSpec {
                name: "orders".into(),
                engine: DatabaseEngine::Postgresql,
                server: Some(server),
                file: None,
            },
            launch: Some(Box::new(launch.clone())),
        })
        .await;
        self.until(Some(DatabasePhase::Running), None).await;
        assert!(self
            .sql("select version()")
            .contains(&format!("PostgreSQL {}", launch.engine_version)));
        self.sql("create table kept (value text)");
        self.sql("insert into kept values ('before the crash')");
        // Nobody can log in over the network without a password, not even
        // with the name of the owner.
        for user in ["canaveral", "someone"] {
            let (passed, text) = self.tool(&[
                "psql",
                "-h",
                "127.0.0.1",
                "-w",
                "-U",
                user,
                "-d",
                "postgres",
                "-c",
                "select 1",
            ]);
            assert!(!passed, "{user} logged in over the network: {text}");
        }

        // A crash: the same data comes back in a new container.
        let crashed = self.pid().unwrap();
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(crashed).unwrap()).unwrap(),
            rustix::process::Signal::KILL,
        )
        .unwrap();
        let service = self.read().await.unwrap().runtime.unwrap().service_id;
        self.until(Some(DatabasePhase::Running), Some(crashed))
            .await;
        assert!(self.log().await.contains("not properly shut down"));
        assert_eq!(
            self.read().await.unwrap().runtime.unwrap().service_id,
            service
        );
        assert_eq!(self.sql("select value from kept"), "before the crash");
        self.sql("insert into kept values ('before the stop')");

        self.ask(Mutation::SetDatabaseRunning {
            object,
            start: None,
        })
        .await;
        self.until(Some(DatabasePhase::Stopped), None).await;
        self.ask(Mutation::SetDatabaseRunning {
            object,
            start: start(),
        })
        .await;
        self.until(Some(DatabasePhase::Running), None).await;
        // The stop let the server write everything, so nothing is recovered.
        let log = self.log().await;
        assert!(log.contains("database system was shut down at"), "{log}");
        assert_eq!(
            self.sql("select value from kept order by value"),
            "before the crash\nbefore the stop"
        );

        // Asked back while it stops: the old server still ends first, and
        // cleanly, before a new one opens the data.
        let stopping = self.pid();
        for start in [None, start()] {
            self.ask(Mutation::SetDatabaseRunning { object, start })
                .await;
        }
        self.until(Some(DatabasePhase::Running), stopping).await;
        let log = self.log().await;
        assert!(log.contains("database system was shut down at"), "{log}");
        assert_eq!(self.sql("select count(*) from kept"), "2");

        self.ask(Mutation::DeleteDatabase { object }).await;
        self.until(None, None).await;
        self.worker
    }

    /// Sends a change of `object` on its present version.
    async fn change(&self, object: Object, mutation: Mutation) -> Applied {
        let version = self
            .store
            .read(Query {
                actor: self.owner,
                at: 0,
                kind: QueryKind::Get(Subject::Object(object)),
            })
            .await
            .unwrap()
            .ok()
            .map(|view| match view.value {
                View::Resource(found) => found.version(),
                other => panic!("not a resource: {other:?}"),
            });
        let command = Command::V2(CommandV2 {
            actor: self.owner,
            at: 0,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
            }),
            if_match: version,
            mutation,
        });
        let Outcome::V1(applied) = self.store.propose(command).await.unwrap();
        applied
    }

    /// Runs the host until `version` of the application, in another process
    /// than `not`, has opened its database and committed 20 more rows. Says
    /// how many rows were there when it opened, and how many there are now.
    async fn opened(&mut self, version: &str, not: Option<u32>) -> (u64, u64) {
        let began = std::time::Instant::now();
        loop {
            let passed = self.turn().await;
            let output = match self.pid() {
                Some(pid) if Some(pid) != not => self.output().await,
                _ => None,
            };
            let output = output.unwrap_or_default();
            assert!(!output.contains("failed:"), "{output}");
            let first = output.lines().find(|line| line.starts_with("opened "));
            let kept = output
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("kept ")?.parse().ok());
            if let (Some(first), Some(kept)) = (first, kept) {
                let found: BTreeMap<_, _> = first
                    .split_whitespace()
                    .filter_map(|part| part.split_once('='))
                    .collect();
                assert_eq!(found["check"], "ok", "{first}");
                // Rows are numbered without a gap, so none was lost between.
                assert_eq!(found["rows"], found["last"], "{first}");
                let rows = found["rows"].parse().unwrap();
                if found["version"] == version && kept >= rows + 20 {
                    println!("after {:?}: {first}, now {kept}", began.elapsed());
                    return (rows, kept);
                }
            }
            assert!(
                began.elapsed() < Duration::from_secs(180),
                "version {version} did not open its database: {output}"
            );
            tokio::time::sleep(self.member.next_pause(passed)).await;
        }
    }

    /// An application with its rows in SQLite, on an executor that runs as a
    /// process of its own in `local`.
    async fn check_sqlite(
        mut self,
        daemon: &Path,
        local: &Path,
        image: RegistryImageRef,
    ) -> HostWorker {
        self.report_features(daemon).await;
        let object = self.object;
        let app = Object {
            collection: Collection::Permanent {
                project: object.collection.project().unwrap(),
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::new_v4(),
        };
        let container = |version: &str, volumes: Vec<ServiceVolumeRef>| ServiceContainer {
            name: "app".into(),
            image: ServiceImage::Registry(image.clone()),
            resources: Resources {
                cpu_millicores: 100,
                memory_bytes: 32 << 20,
                disk_bytes: 8 << 20,
                gpu_memory_bytes: 0,
            },
            ports: vec![],
            health_check: None,
            restart_policy: RestartPolicy::Always,
            volumes,
            secrets: vec![],
            command: Some(vec!["/hello".into()]),
            args: Some(vec!["/files/app.db".into(), version.into()]),
            environment: None,
        };
        let created = Mutation::CreatePermanent {
            object: app,
            manager: PermanentManager::Direct,
            spec: Box::new(PermanentSpec {
                schema_version: 1,
                name: "notes".into(),
                workload: PermanentConfig::Service(ServiceSpec {
                    architecture: std::env::consts::ARCH.into(),
                    replicas: 1,
                    containers: vec![container("1", vec![])],
                    engine: None,
                    stopped: true,
                }),
            }),
        };
        let reply = self.change(app, created).await;
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
        self.ask(Mutation::CreateDatabase {
            object,
            spec: DatabaseSpec {
                name: "notes".into(),
                engine: DatabaseEngine::Sqlite,
                server: None,
                file: Some(DatabaseFile {
                    size_bytes: MIN_DATABASE_FILE_BYTES,
                }),
            },
            launch: None,
        })
        .await;
        let connect = |service_id| Mutation::BindDatabase {
            object,
            service_id,
            mount: Some(DatabaseMount {
                path: Some("/files".into()),
                container: None,
                file: DatabaseFile::default(),
            }),
        };
        self.ask(connect(Some(app.id))).await;
        let edit = |config: serde_json::Value| Mutation::EditPermanent {
            object: app,
            manager: PermanentManager::Direct,
            patch: serde_json::json!({"workload": {"config": config}}),
        };
        let reply = self
            .change(app, edit(serde_json::json!({"stopped": false})))
            .await;
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
        let (rows, kept) = self.opened("1", None).await;
        assert_eq!(rows, 0);
        let status = self.read().await.unwrap().status.unwrap();
        assert_eq!(status.phase, DatabasePhase::Ready);
        assert_eq!(status.path.as_deref(), Some("/files"));

        // A second copy, and a deletion while the service has it.
        for (target, refused, reason) in [
            (
                app,
                edit(serde_json::json!({"replicas": 2})),
                ErrorCode::VolumeWriterBusy,
            ),
            (
                object,
                Mutation::DeleteDatabase { object },
                ErrorCode::ParentNotEmpty,
            ),
        ] {
            assert_eq!(
                self.change(target, refused).await,
                Applied::Rejected(reason)
            );
        }

        // The application crashes between two writes.
        let crashed = self.pid().unwrap();
        rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(crashed).unwrap()).unwrap(),
            rustix::process::Signal::KILL,
        )
        .unwrap();
        let (rows, kept) = {
            let (rows, now) = self.opened("1", Some(crashed)).await;
            assert!(rows >= kept, "{rows} of {kept} rows were left");
            (rows, now)
        };
        println!("the crash kept all {rows} rows");

        // A new version of the application.
        let volumes = vec![ServiceVolumeRef {
            id: object.id,
            destination: Some("/files".into()),
        }];
        let newer = edit(serde_json::json!({"containers": [container("2", volumes)]}));
        let old = self.pid();
        let reply = self.change(app, newer).await;
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
        let (rows, now) = self.opened("2", old).await;
        assert!(rows >= kept, "{rows} of {kept} rows were left");
        let kept = now;

        // The node's software dies while the application writes. The next
        // one ends the copy it finds before it starts another.
        let old = self.pid();
        let HostWorker::Process(process) = &mut self.worker else {
            panic!("the executor is not a process of its own");
        };
        process.0.kill().unwrap();
        process.0.wait().unwrap();
        self.worker = HostWorker::Process(executor_process(local, None));
        let (rows, _) = self.opened("2", old).await;
        assert!(rows >= kept, "{rows} of {kept} rows were left");

        // Disconnected, the data stays until it is deleted.
        self.ask(Mutation::BindDatabase {
            object,
            service_id: None,
            mount: None,
        })
        .await;
        let reply = self
            .change(app, Mutation::DeletePermanent { object: app })
            .await;
        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
        let began = std::time::Instant::now();
        loop {
            let passed = self.turn().await;
            let reply = self
                .change(object, Mutation::DeleteDatabase { object })
                .await;
            match reply {
                Applied::Rejected(ErrorCode::VolumeWriterBusy) => {}
                Applied::Resource(_) => break,
                other => panic!("the database was not deleted: {other:?}"),
            }
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "the last copy did not let go of the database"
            );
            assert!(disk_blocks(local) > 0);
            tokio::time::sleep(self.member.next_pause(passed)).await;
        }
        self.until(None, None).await;
        assert_eq!(disk_blocks(local), 0);
        self.worker
    }
}

/// What the managed service reads at `/run/secrets/fixture-token`.
const SECRET: &[u8] = b"synthetic fixture secret";

/// Fail when a file on the disk holds the secret. Returns how many
/// directories in memory it left out.
fn search_for_the_secret(directory: &Path) -> usize {
    use rustix::fs::{fstatfs, open, Mode, OFlags};
    let Ok(handle) = open(
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    ) else {
        return 0;
    };
    if fstatfs(&handle).unwrap().f_type == canaveral_container::RAMFS_MAGIC {
        return 1;
    }
    let mut in_memory = 0;
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            in_memory += search_for_the_secret(&entry.path());
        } else if kind.is_file() {
            let bytes = std::fs::read(entry.path()).unwrap_or_default();
            assert!(
                !bytes.windows(SECRET.len()).any(|part| part == SECRET),
                "the secret is on the disk in {}",
                entry.path().display()
            );
        }
    }
    in_memory
}

/// The space that the data files of all volumes take on the node's disk.
fn disk_blocks(local: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::read_dir(local.join("disks"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("volume-"))
        .map(|entry| entry.metadata().unwrap().blocks())
        .sum()
}

async fn run(case: Case) {
    let managed = case != Case::Renewal;
    // The service with the volume. Next to a VM it is a plain server.
    let keeps = managed && case != Case::Machine;
    use tracing_subscriber::{filter::LevelFilter, layer::SubscriberExt, util::SubscriberInitExt};
    let targets = tracing_subscriber::filter::Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("canaverald::node_enrolment", LevelFilter::DEBUG);
    let _ = tracing_subscriber::registry()
        .with(targets)
        .with(tracing_subscriber::fmt::layer().with_test_writer())
        .try_init();
    let root = PathBuf::from(
        std::env::var_os("CNV_CONTAINER_FIXTURE")
            .expect("native host executor fixture requires CNV_CONTAINER_FIXTURE"),
    );
    if let Some(local) = std::env::var_os(RESTART_CHILD) {
        tokio::task::spawn_blocking(move || restart_child(&root, Path::new(&local)))
            .await
            .unwrap();
        return;
    }
    // Both cases start with a private controller and no protected VM.
    // Volume work needs a distinct, host-only enrolled peer.
    let fixture = RenewalFixture::start_without_vm().await;
    let endpoint = fixture.listener.local_addr().unwrap();
    let controller = fixture.subject.actor();
    // The host fixture exercises real cgroups and containerd. The dedicated
    // mesh wire fixture qualifies the worker that supplies this evidence.
    let (probe, mut probes) = mesh::probe_channel();
    let _admission = tokio::spawn(async move {
        while let Some((node, reply)) = probes.recv().await {
            assert_eq!(node, controller.node_id);
            let _ = reply.send(Some(mesh::placement_test_grant(15_000)));
        }
    });
    let output_relay = Arc::new(canaverald::container_output::Relay::default());
    let client_relay = Arc::new(canaverald::client_stream::Relay::default());
    let metrics_hub = Arc::new(canaverald::metrics::Hub::default());
    let custody = Arc::new(crate::service_secrets::Custody::new(
        fixture.store.clone(),
        fixture.directory.path().join("service-secrets-key"),
    ));
    let changes = ChangeSignal::default();
    let serve = |socket| {
        let custody = Arc::clone(&custody);
        let changes = changes.clone();
        let metrics = Arc::clone(&metrics_hub);
        let output = Arc::clone(&output_relay);
        let clients = Arc::clone(&client_relay);
        let control_store = fixture.store.clone();
        let control_state = fixture.directory.path().to_owned();
        let local_probe = probe.clone();
        async move {
            let mut listener = Listener {
                output,
                clients,
                metrics,
                socket: Some(socket),
                ..Listener::new(None)
            };
            listener.set_replicated();
            listener.set_secrets(custody);
            listener
                .enable_ordinary_renewal(&control_store, OrdinaryRenewal::FixedEpoch)
                .await
                .unwrap();
            listener.set_local_placement_probe(local_probe);
            let (stop, receiver) = tokio::sync::watch::channel(());
            let server = tokio::spawn(async move {
                listen(
                    listener,
                    control_store,
                    &control_state,
                    true,
                    600,
                    Some(changes),
                    receiver,
                )
                .await;
            });
            (stop, server)
        }
    };
    let (stop, server) = serve(fixture.listener).await;
    let executor_root = root.join("host-executor");
    private_file::private_state_dir(&executor_root).unwrap();
    let local = tempfile::Builder::new()
        .prefix("run-")
        .tempdir_in(&executor_root)
        .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(local.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    private_file::private_state_dir(local.path()).unwrap();
    let queue_path = local.path().join("queue");
    let daemon = local.path().join("daemon");
    private_file::private_state_dir(&daemon).unwrap();
    // The settings of this case's daemon. The script runs one case at a time.
    let socket = local.path().join("executor.sock");
    let database = matches!(case, Case::Database | Case::Sqlite);
    if managed && !database {
        std::env::set_var("CANAVERAL_HOST_EXECUTOR_SOCKET", &socket);
    } else {
        std::env::set_var("CANAVERAL_HOST_EXECUTOR_QUEUE", &queue_path);
    }
    let mesh_key = mesh::LocalKey::generate().unwrap();
    let mesh_public_key = STANDARD
        .decode(mesh_key.public_string())
        .unwrap()
        .try_into()
        .unwrap();
    let state = if managed {
        let inventory = canaverald::inventory(&daemon, true).await.unwrap();
        let (key, issued) = tests::enrol_host(
            &fixture.store,
            fixture.operator,
            &inventory,
            endpoint,
            std::slice::from_ref(&fixture.authority.certificate),
            mesh_public_key,
            (HostRole::Container, None),
        )
        .await;
        assert_ne!(issued.subject.node_id, controller.node_id);
        mesh::IdentityFile::open_or_create(&daemon, issued.subject, Some(mesh_key)).unwrap();
        MemberState::enrolled_fixture(&daemon, &key, issued, &fixture.checkpoint, vec![endpoint])
    } else {
        mesh::IdentityFile::open_or_create(&daemon, fixture.subject, Some(mesh_key)).unwrap();
        MemberState::bootstrap(
            &daemon,
            fixture.subject,
            &STANDARD.encode(fixture.key.serialize_der()),
            fixture.checkpoint.clone(),
        )
        .await
        .unwrap()
    };
    let (subject, key) = state.local_identity().unwrap();
    assert_eq!(state.verified_checkpoint().unwrap(), &fixture.checkpoint);
    if !managed {
        assert_eq!(subject, fixture.subject);
        propose(
            fixture.store.as_ref(),
            None,
            Actor::Node(controller),
            Mutation::ReportInventory {
                node_id: subject.node_id,
                incarnation: subject.incarnation,
                inventory: canaverald::inventory(&daemon, true).await.unwrap(),
            },
            None,
        )
        .await
        .unwrap();
    }
    let project = ProjectScope {
        // Each fixture enrolls a different host. A containerd namespace
        // retains its owner even after all of its tasks are gone.
        organisation_id: Uuid::from_u128(case as u128 + 1),
        project_id: Uuid::new_v4(),
    };
    let object = Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::new_v4(),
    };
    let client = Object {
        id: Uuid::new_v4(),
        ..object
    };
    let (registry, [server_digest, client_digest, sqlite_digest]) = fixture_registry(&root);
    let registry_address = registry.address;
    let mut registry = Some(registry);
    let clock_store = fixture.store.clone();
    let clock_worker = tokio::spawn(async move {
        crate::config::drive_clock(&clock_store, true, None).await;
    });
    let resources = Resources {
        cpu_millicores: 100,
        memory_bytes: 32 << 20,
        disk_bytes: 8 << 20,
        gpu_memory_bytes: 0,
    };
    let current = cluster_for(&fixture.store, true).await.unwrap();
    let version = current
        .nodes
        .iter()
        .find(|node| node.id == subject.node_id)
        .unwrap()
        .version;
    let image_id = Uuid::new_v4();
    let client_image = Uuid::new_v4();
    const VOLUME_BYTES: u64 = 16 << 20;
    let final_bytes = match case {
        Case::VolumeGrowth => VOLUME_BYTES * 3,
        Case::Database => MIN_DATABASE_BYTES,
        Case::Sqlite => MIN_DATABASE_FILE_BYTES,
        _ => VOLUME_BYTES,
    };
    let volume_bytes = match case {
        Case::Renewal => 0,
        Case::Machine => machine::DISK_BYTES,
        // The volume, the one made from its snapshot, and one more
        // snapshot, which counts in full until it is ready.
        Case::VolumeAfterRestart => VOLUME_BYTES * 4,
        _ => final_bytes,
    };
    // A database gets the smallest server.
    let scale = if case == Case::Database { 8 } else { 1 };
    let budget = if case == Case::Machine {
        machine::BUDGET
    } else {
        Resources {
            cpu_millicores: resources.cpu_millicores * 4 * scale,
            memory_bytes: resources.memory_bytes * 4 * scale,
            disk_bytes: resources.disk_bytes * 4,
            gpu_memory_bytes: 0,
        }
    };
    let own = keeps && !database && case != Case::Restart;
    let volume = own.then(|| volume_object(project, Uuid::new_v4()));
    let secret = own.then(|| secret_object(project, Uuid::new_v4()));
    let shelf = volume.map(|_| stock_model(&daemon));
    for (mutation, if_match) in [
        (
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Executor fixture".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
            None,
        ),
        (
            Mutation::ConfigureNode {
                node: subject.actor(),
                name: None,
                roles: Some(NodeRoles {
                    control: !managed,
                    host: match case {
                        Case::Renewal => [HostRole::Container].into(),
                        Case::Machine => {
                            [HostRole::Container, HostRole::Volume, HostRole::Vm].into()
                        }
                        _ => [HostRole::Container, HostRole::Volume].into(),
                    },
                }),
                budgets: Some(NodeBudgets {
                    volume_bytes,
                    permanent: budget,
                    ..NodeBudgets::default()
                }),
                tenancy: Some(NodeTenancy::Dedicated {
                    organisation_id: project.organisation_id,
                }),
            },
            Some(version),
        ),
        (
            Mutation::CreateProject {
                project,
                name: "Executor".into(),
                first_owner_id: Uuid::new_v4(),
            },
            None,
        ),
        (
            Mutation::CreatePermanent {
                object,
                manager: PermanentManager::Direct,
                spec: Box::new(PermanentSpec {
                    schema_version: 1,
                    name: "hello".into(),
                    workload: PermanentConfig::Service(ServiceSpec {
                        architecture: std::env::consts::ARCH.into(),
                        replicas: 1,
                        containers: vec![ServiceContainer {
                            name: "hello".into(),
                            // The managed service names its image itself, so no
                            // import file is involved.
                            image: if managed {
                                ServiceImage::Registry(RegistryImageRef {
                                    registry: format!(
                                        "registry.canaveral.test:{}",
                                        registry_address.port()
                                    ),
                                    repository: "host/fixture".into(),
                                    digest: server_digest.clone(),
                                    tag: None,
                                })
                            } else {
                                ImageRef { id: image_id }.into()
                            },
                            resources,
                            ports: vec![ServicePort {
                                name: "http".into(),
                                port: 80,
                                clients: None,
                            }],
                            health_check: volume.is_none().then_some(HealthCheck {
                                port: "http".into(),
                                interval_seconds: 5,
                                timeout_seconds: 1,
                                success_threshold: 2,
                                path: None,
                                failure_threshold: 1,
                            }),
                            restart_policy: if managed {
                                RestartPolicy::OnFailure
                            } else {
                                RestartPolicy::Never
                            },
                            volumes: volume
                                .into_iter()
                                .map(|pin| ServiceVolumeRef {
                                    id: pin.id,
                                    destination: Some("/var/lib/data".into()),
                                })
                                .collect(),
                            temporary_folders: None,
                            secrets: secret
                                .into_iter()
                                .map(|secret| ServiceSecretRef {
                                    id: secret.id,
                                    environment_variable: Some("FIXTURE_SECRET".into()),
                                })
                                .collect(),
                            command: keeps.then(|| vec!["/hello".into()]),
                            args: keeps.then(|| {
                                vec![match case {
                                    Case::VolumeAfterRestart
                                    | Case::VolumeAfterLoss
                                    | Case::VolumeAfterKeeperLoss => "persist-hold",
                                    Case::VolumeAfterStop => "persist-term",
                                    Case::Restart => "count",
                                    Case::VolumeGrowth => "persist-grow",
                                    Case::VolumeFull => "persist-full",
                                    _ => "persist",
                                }
                                .into()]
                            }),
                            environment: managed.then(|| {
                                vec![EnvironmentVariable {
                                    name: "FIXTURE_GREETING".into(),
                                    value: "hello from the service".into(),
                                }]
                            }),
                            model: volume.map(|_| canaveral_domain::ServiceModelRef { id: MODEL }),
                        }],
                        engine: None,
                        stopped: false,
                        internet_access: false,
                    }),
                }),
            },
            None,
        ),
    ] {
        // A database brings its own service, or comes with another one.
        if database && matches!(mutation, Mutation::CreatePermanent { .. }) {
            continue;
        }
        if let (Some(object), Mutation::CreatePermanent { .. }) = (secret, &mutation) {
            use canaverald::SecretCustody as _;
            let operation_id = Uuid::new_v4();
            let name = "fixture-token";
            let (sealed, fingerprint) = custody
                .seal(canaverald::SecretIntent {
                    project,
                    secret_id: object.id,
                    operation_id,
                    revision: 1,
                    name: Some(name),
                    value: SECRET,
                })
                .await
                .unwrap();
            propose(
                fixture.store.as_ref(),
                None,
                fixture.operator,
                Mutation::CreateSecret {
                    object,
                    name: name.into(),
                    sealed,
                },
                Some(Operation {
                    id: operation_id,
                    fingerprint,
                }),
            )
            .await
            .unwrap();
        }
        if let (Some(pin), Mutation::CreatePermanent { .. }) = (volume, &mutation) {
            let add = Mutation::AddModel {
                id: MODEL,
                spec: Box::new(ModelSpec {
                    repository: "example/tiny".into(),
                    revision: "0".repeat(40),
                    license: None,
                    files: vec![ModelFile {
                        path: MODEL_FILE.0.into(),
                        size_bytes: MODEL_FILE.1.len() as u64,
                        sha256: hex(MODEL_FILE.1),
                    }],
                }),
                nodes: vec![subject.node_id],
            };
            let operation = Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"fixture model"),
            };
            let store = fixture.store.as_ref();
            propose(store, None, fixture.operator, add, Some(operation))
                .await
                .unwrap();
            let ready = Mutation::ReportModel {
                node: subject.actor(),
                id: MODEL,
                report: ModelReport::Held {
                    progress: ModelProgress::Ready,
                    in_use: false,
                },
            };
            propose(store, None, Actor::Node(subject.actor()), ready, None)
                .await
                .unwrap();
            propose(
                fixture.store.as_ref(),
                None,
                fixture.operator,
                Mutation::CreateVolume {
                    snapshot_id: None,
                    manager: Default::default(),
                    object: pin,
                    spec: VolumeSpec {
                        name: String::new(),
                        size_bytes: VOLUME_BYTES,
                        placement: VolumePlacement::Local {
                            node_id: subject.node_id,
                        },
                    },
                },
                Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(b"fixture volume"),
                }),
            )
            .await
            .unwrap();
        }
        let operation = Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
        });
        let result = fixture
            .store
            .propose(Command::V2(CommandV2 {
                actor: fixture.operator,
                at: 0,
                operation,
                if_match,
                mutation,
            }))
            .await
            .unwrap();
        assert!(
            matches!(result, Outcome::V1(Applied::Resource(_))),
            "{result:?}"
        );
    }
    // The listener refreshes its TLS view after the host joins. Retry
    // transport setup only, never a control rejection.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let request = mesh::Request {
                nonce: Uuid::new_v4(),
                public_key: mesh_public_key,
                endpoint: "192.0.2.33:51820".parse().unwrap(),
                publish_new_key: true,
                previous_public: None,
                floor: None,
                applied: None,
            };
            match member::contact_mesh(&state, &key, request).await {
                Ok(_) => break,
                Err(Failure::Network) if managed => {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                Err(err) => panic!("test member mesh publication failed: {err:?}"),
            }
        }
    })
    .await
    .expect("TLS snapshot did not observe the enrolled host");

    let ca = std::fs::read(root.join("registry-ca.pem")).unwrap();
    let catalogue = local.path().join("imports.json");
    save(
        &catalogue,
        &serde_json::json!([
            {
                "project": project,
                "imageId": image_id,
                "reference": format!("{registry_address}/host/fixture@{server_digest}"),
            },
            {
                "project": project,
                "imageId": client_image,
                "reference": format!("{registry_address}/host/fixture@{client_digest}"),
            },
        ]),
        false,
    )
    .unwrap();
    let resolver = || {
        let mut images = crate::remote_placement::ImageResolver::open(
            (!managed).then_some(catalogue.as_path()),
            local.path(),
        )
        .unwrap();
        images.fixture_ca = Some(ca.clone());
        images
    };
    let imports = resolver();
    let poll = || placement::Request::Poll {
        nonce: Uuid::new_v4(),
        after: None,
    };
    let mut planner = crate::remote_placement::PlacementReconciler::new(controller);
    if database {
        let config = configure_worker(&root, local.path(), project, case);
        let parent = std::fs::read_to_string(root.join("cgroup")).unwrap();
        let _keeper = crate::host_keeper::native::keeper(
            Path::new(parent.trim()),
            &keeper_socket(local.path()),
        );
        let control = Arc::new(executor::FixtureControl::default());
        let finish = FinishWorker(control.clone());
        let host = DatabaseHost {
            store: &fixture.store,
            output: &output_relay,
            owner: fixture.operator,
            probe: &probe,
            identity: (&state, &key),
            member: placement::Member::open(&daemon, subject).unwrap(),
            queue: executor::Queue::open(queue_path.clone(), subject).unwrap(),
            subject: subject.actor(),
            planner,
            root: &root,
            object: database_object(project, Uuid::new_v4()),
            imports,
            worker: if case == Case::Sqlite {
                HostWorker::Process(executor_process(local.path(), None))
            } else {
                let daemon = daemon.clone();
                HostWorker::Thread(tokio::task::spawn_blocking(move || {
                    executor::Worker::run_fixture(daemon, queue_path, config, None, ca, control)
                }))
            },
        };
        let name = format!("registry.canaveral.test:{}", registry_address.port());
        let worker = if case == Case::Sqlite {
            let image = RegistryImageRef {
                registry: name,
                repository: "host/fixture".into(),
                digest: sqlite_digest,
                tag: None,
            };
            host.check_sqlite(&daemon, local.path(), image).await
        } else {
            host.check(&daemon, name).await
        };
        drop(finish);
        if let HostWorker::Thread(worker) = worker {
            tokio::time::timeout(Duration::from_secs(15), worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        assert_eq!(owned_tasks(&root, project).lines().skip(1).count(), 0);
        for left in [root.join("service-mounts"), local.path().join("disks")] {
            let left: Vec<_> = walk(&left);
            assert!(
                !left.iter().any(|path| path.ends_with("PG_VERSION")
                    || path.extension().is_some_and(|kind| kind == "ext4")),
                "the deleted database left {left:?}"
            );
        }
        drop(stop);
        server.await.unwrap();
        clock_worker.abort();
        return;
    }
    if case == Case::Machine {
        configure_worker(&root, local.path(), project, case);
        machine::Case {
            store: fixture.store.clone(),
            operator: fixture.operator,
            controller,
            root: &root,
            local: local.path(),
            daemon: &daemon,
            socket: &socket,
            project,
            server: object,
            subject,
            state: &state,
            key: &key,
            probe,
            planner: &mut planner,
            imports: &imports,
            ca,
            member: placement::Member::open(&daemon, subject).unwrap(),
            relay: client_relay,
            reported: false,
        }
        .run()
        .await;
        drop(stop);
        server.await.unwrap();
        clock_worker.abort();
        return;
    }
    if case == Case::Restart {
        let config = configure_worker(&root, local.path(), project, case);
        let parent = std::fs::read_to_string(root.join("cgroup")).unwrap();
        let keeper = crate::host_keeper::native::keeper(
            Path::new(parent.trim()),
            &keeper_socket(local.path()),
        );
        let mut member = placement::Member::open(&daemon, subject).unwrap();
        let executor = executor::socket_fixture(socket.clone());
        let mut host = RestartedHost {
            root: &root,
            local: local.path(),
            socket: &socket,
            project,
            queue: &queue_path,
            last: None,
            permits: Vec::new(),
        };
        let mut unreported = true;
        let mut pass = async |host: &mut RestartedHost<'_>| {
            let inventory = canaverald::inventory(&daemon, true).await.unwrap();
            if unreported && reports_executor(&inventory) {
                unreported = false;
                let report = Mutation::ReportInventory {
                    node_id: subject.node_id,
                    incarnation: subject.incarnation,
                    inventory,
                };
                propose(
                    fixture.store.as_ref(),
                    None,
                    Actor::Node(subject.actor()),
                    report,
                    None,
                )
                .await
                .unwrap();
            }
            let seen = std::cell::Cell::new(None);
            let passed = member
                .pass(&probe, Some(executor.as_ref()), &mut |request, probe| {
                    let (state, key, seen) = (&state, &key, &seen);
                    async move {
                        let reply = contact_placement(state, key, request, probe).await?;
                        if let placement::Reply::Reported { progress, .. } = &reply {
                            seen.set(Some(*progress));
                        }
                        Ok(reply)
                    }
                })
                .await
                .is_ok();
            if let Some(progress) = seen.take() {
                host.saw(progress);
            }
            planner
                .step(&fixture.store, true, Some(&imports), None)
                .await
                .unwrap();
            tokio::time::sleep(member.next_pause(passed)).await;
        };
        let run = host.run(&config, &output_relay, subject.actor(), object, &mut pass);
        run.await;
        drop(keeper);
        drop(stop);
        server.await.unwrap();
        clock_worker.abort();
        return;
    }
    if let Some(pin) = volume {
        use canaverald::container_output::{Read, Slot, Tail};
        let config = configure_worker(&root, local.path(), project, case);
        let parent = std::fs::read_to_string(root.join("cgroup")).unwrap();
        let parent = Path::new(parent.trim());
        let start_keeper =
            || crate::host_keeper::native::keeper(parent, &keeper_socket(local.path()));
        let mut keeper = Some(start_keeper());
        let mut keeper_lost = false;
        let mut host_member = placement::Member::open(&daemon, subject).unwrap();
        // This service goes through the executor's socket and pinned trust.
        // The other case shares the queue directory.
        let executor = executor::socket_fixture(socket.clone());
        let mut unreported = true;
        let start = || {
            let control = Arc::new(executor::FixtureControl::default());
            let finish = FinishWorker(control.clone());
            let (daemon, queue_path) = (daemon.clone(), queue_path.clone());
            let (config, socket, ca) = (config.clone(), socket.clone(), ca.clone());
            let worker = tokio::task::spawn_blocking(move || {
                executor::Worker::run_fixture(daemon, queue_path, config, Some(socket), ca, control)
            });
            (worker, finish)
        };
        let mut silence = Silence::default();
        // To kill the executor, it first runs as a process of its own.
        let kill_after = case.kill_after();
        let (mut worker, mut crashing) = if kill_after.is_some() {
            (None, Some(executor_process(local.path(), Some(&socket))))
        } else {
            (Some(start()), None)
        };
        // A restart or a lost keeper kills the first run, and a stopped service
        // asks it to end, so no exit of its own is reported.
        let exits: &[u32] = if case == Case::VolumeAfterExit {
            &[42, 0]
        } else {
            &[0]
        };
        // The stop, then the start, of the one case that has them.
        let mut asks = vec![false, true];
        if case != Case::VolumeAfterStop {
            asks.clear();
        }
        let let_go = Arc::<std::sync::atomic::AtomicBool>::default();
        let (mut paused, mut was_paused) = (None, false);
        let mut told_full = false;
        let mut exited = Vec::new();
        let mut writers = std::collections::BTreeSet::new();
        let mut copy_id = None;
        let mut last = None;
        let mut confirmed_bytes = None;
        let mut asked_bytes = VOLUME_BYTES;
        let version = async |object| {
            let kind = QueryKind::Get(Subject::Object(object));
            let actor = fixture.operator;
            let query = Query { actor, at: 0, kind };
            match fixture.store.read(query).await.unwrap() {
                Ok(found) => match found.value {
                    View::Resource(found) => Some(found.version()),
                    _ => panic!("expected one resource"),
                },
                Err(ErrorCode::NotFound) => None,
                Err(error) => panic!("read failed: {error:?}"),
            }
        };
        let change = async |object, mutation: Mutation| {
            let command = Command::V2(CommandV2 {
                actor: fixture.operator,
                at: 0,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
                }),
                if_match: version(object).await,
                mutation,
            });
            let Outcome::V1(applied) = fixture.store.propose(command).await.unwrap();
            applied
        };
        let grow = async |bytes: u64| {
            let edit = Mutation::EditVolume {
                object: pin,
                name: None,
                size_bytes: Some(bytes),
                manager: PermanentManager::Direct,
            };
            change(pin, edit).await
        };
        let project_object = |collection| Object {
            collection,
            id: Uuid::new_v4(),
        };
        let snapshot = project_object(Collection::VolumeSnapshots { project });
        let restored = project_object(pin.collection);
        let ask = async |if_match, mutation: Mutation| {
            let operation = Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
            });
            let command = Command::V2(CommandV2 {
                actor: fixture.operator,
                at: 0,
                operation,
                if_match,
                mutation,
            });
            let Outcome::V1(applied) = fixture.store.propose(command).await.unwrap();
            applied
        };
        let look = async |object| {
            let query = Query {
                actor: fixture.operator,
                at: 0,
                kind: QueryKind::Get(Subject::Object(object)),
            };
            match fixture.store.read(query).await.unwrap() {
                Ok(versioned) => match versioned.value {
                    View::Resource(resource) => Some(resource),
                    other => panic!("unexpected {other:?}"),
                },
                Err(ErrorCode::NotFound) => None,
                Err(code) => panic!("could not read: {code:?}"),
            }
        };
        // Only the restart case takes one, while the service writes.
        let mut filled = case != Case::VolumeAfterRestart;
        let delete_volume = || change(pin, Mutation::DeleteVolume { object: pin });
        let volume_state = async || {
            let kind = QueryKind::Get(Subject::Object(pin));
            let actor = fixture.operator;
            let query = Query { actor, at: 0, kind };
            match fixture.store.read(query).await.unwrap().unwrap().value {
                View::Resource(Resource::Volume(volume)) => volume.state,
                _ => panic!("expected a volume"),
            }
        };
        let mut refused_in_use = false;
        let observed = std::cell::Cell::new(None);
        let mut exchange = |request, probe| {
            let (state, key, observed) = (&state, &key, &observed);
            async move {
                let reply = contact_placement(state, key, request, probe).await?;
                if let placement::Reply::Reported { progress, .. } = &reply {
                    observed.set(Some(*progress));
                }
                Ok(reply)
            }
        };
        // A lease that nobody renews takes 90 seconds to end.
        let bound = Duration::from_secs(if case == Case::VolumeAfterLoss {
            240
        } else {
            120
        });
        let passes = async {
            loop {
                assert!(
                    worker
                        .as_ref()
                        .is_none_or(|(worker, _)| !worker.is_finished()),
                    "managed volume worker stopped"
                );
                // The service is not placed before the executor says that it
                // passes variables and pulls an image named by digest.
                let inventory = canaverald::inventory(&daemon, true).await.unwrap();
                if unreported && reports_executor(&inventory) {
                    unreported = false;
                    let service = fixture
                        .store
                        .read(Query {
                            actor: Actor::Node(controller),
                            at: 0,
                            kind: QueryKind::PermanentExecution { object, replica: 0 },
                        })
                        .await
                        .unwrap()
                        .unwrap()
                        .value;
                    assert!(matches!(service,
                        View::PermanentExecution(view) if view.reservation.is_none()));
                    propose(
                        fixture.store.as_ref(),
                        None,
                        Actor::Node(subject.actor()),
                        Mutation::ReportInventory {
                            node_id: subject.node_id,
                            incarnation: subject.incarnation,
                            inventory,
                        },
                        None,
                    )
                    .await
                    .unwrap();
                }
                let holds = |name: &str| {
                    mounted_volume(&root).is_some_and(|mount| mount.join(name).exists())
                };
                if !refused_in_use && holds("marker") {
                    let reply = delete_volume().await;
                    assert!(
                        matches!(reply, Applied::Rejected(ErrorCode::VolumeReferenced)),
                        "{reply:?}"
                    );
                    refused_in_use = true;
                }
                // Refused only until the attachment is confirmed.
                if case == Case::VolumeGrowth
                    && asked_bytes == VOLUME_BYTES
                    && holds("marker")
                    && matches!(grow(VOLUME_BYTES * 2).await, Applied::Resource(_))
                {
                    asked_bytes = VOLUME_BYTES * 2;
                    println!("asked for more space under the running service");
                }
                if !filled && holds("busy") && confirmed_bytes == Some(asked_bytes) {
                    match look(snapshot).await {
                        None => {
                            let take = Mutation::CreateVolumeSnapshot {
                                object: snapshot,
                                volume_id: pin.id,
                            };
                            let taken = ask(None, take).await;
                            assert!(
                                matches!(
                                    taken,
                                    Applied::Resource(_)
                                        | Applied::Rejected(ErrorCode::VolumeNotReady)
                                ),
                                "{taken:?}"
                            );
                        }
                        Some(Resource::VolumeSnapshot(value))
                            if value.state == VolumeSnapshotState::Creating => {}
                        Some(Resource::VolumeSnapshot(value)) => {
                            let result = value.result.expect("a finished snapshot");
                            assert!(result.paused_milliseconds.is_some(), "it was in use");
                            match look(restored).await {
                                None => {
                                    println!("snapshot of a volume in use: {result:?}");
                                    let make = Mutation::CreateVolume {
                                        object: restored,
                                        spec: VolumeSpec {
                                            name: "restored".into(),
                                            size_bytes: VOLUME_BYTES,
                                            placement: VolumePlacement::Scheduled,
                                        },
                                        manager: PermanentManager::Direct,
                                        snapshot_id: Some(snapshot.id),
                                    };
                                    let made = ask(None, make).await;
                                    assert!(matches!(made, Applied::Resource(_)), "{made:?}");
                                }
                                Some(Resource::Volume(value)) => {
                                    let ready = value.observed.is_some_and(|observed| {
                                        observed.size_bytes == Some(VOLUME_BYTES)
                                    });
                                    let Some(Resource::Volume(source)) = look(pin).await else {
                                        panic!("no volume")
                                    };
                                    // The machine also makes one by itself.
                                    match source.snapshot_schedule {
                                        None if ready => {
                                            let set = Mutation::SetVolumeSnapshotSchedule {
                                                object: pin,
                                                times: Some(VolumeSnapshotTimes::default()),
                                            };
                                            ask(Some(source.version), set).await;
                                        }
                                        None => {}
                                        Some(schedule) => {
                                            assert_eq!(schedule.problem, None);
                                            filled = schedule.last_ready_at.is_some();
                                            if filled {
                                                println!("a scheduled snapshot: {schedule:?}");
                                            }
                                        }
                                    }
                                }
                                other => panic!("unexpected {other:?}"),
                            }
                        }
                        other => panic!("unexpected {other:?}"),
                    }
                }
                if case == Case::VolumeAfterKeeperLoss && !keeper_lost && holds("marker") {
                    drop(keeper.take());
                    crate::host_keeper::native::end(parent);
                    keeper = Some(start_keeper());
                    keeper_lost = true;
                    println!("the keeper was lost and its stop step ended the service");
                }
                // The service runs on through a short silence of the keeper.
                let mut ready = || {
                    case != Case::VolumeAfterLoss
                        || renewed_deadline(&queue_path)
                            .is_some_and(|due| silence.over(keeper.as_ref().unwrap(), due))
                };
                if crashing.is_some()
                    && filled
                    && confirmed_bytes == Some(asked_bytes)
                    && kill_after.is_some_and(holds)
                    && ready()
                {
                    // As an executor that ends in the middle of a snapshot.
                    let paused = case == Case::VolumeAfterRestart;
                    if paused {
                        let volume = std::fs::File::open(mounted_volume(&root).unwrap()).unwrap();
                        canaveral_volume::linux::freeze(volume.as_fd()).unwrap();
                    }
                    let mut process = crashing.take().unwrap();
                    process.0.kill().unwrap();
                    process.0.wait().unwrap();
                    if paused {
                        wait_until_stuck(server_pid(&root, project)).await;
                    }
                    assert!(
                        mounted_volume(&root).unwrap().join("marker").exists(),
                        "the volume must outlive its executor"
                    );
                    assert_eq!(owned_tasks(&root, project).lines().skip(1).count(), 1);
                    // While it runs, the value is in one directory in memory
                    // and in no file of the executor or of containerd.
                    assert_eq!(search_for_the_secret(&root), 1);
                    let shelf = shelf.as_ref().unwrap();
                    assert!(shelf.held(MODEL).unwrap(), "the model must stay in use");
                    if case == Case::VolumeAfterRestart {
                        println!(
                            "killed the executor of a service that waits to write to its paused volume"
                        );
                        // The next run has only the image this host kept.
                        drop(registry.take());
                    } else if case == Case::VolumeGrowth {
                        println!("killed the executor of a service whose volume grew");
                        let reply = grow(final_bytes).await;
                        assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
                    } else {
                        ends_at_its_deadline(&root, project, &queue_path).await;
                    }
                    worker = Some(start());
                }
                let passed = host_member
                    .pass(&probe, Some(executor.as_ref()), &mut exchange)
                    .await
                    .is_ok();
                let due = match asks.as_slice() {
                    [_, _] => {
                        mounted_volume(&root).is_some_and(|mount| mount.join("marker").exists())
                    }
                    [_] => mounted_volume(&root).is_none(),
                    _ => false,
                };
                if due {
                    let stopped = asks.pop().unwrap();
                    println!("asking for a service with stopped = {stopped}");
                    if stopped {
                        // As if a snapshot of the volume began just now.
                        let volume_id = volume_engine_id(pin);
                        let query = Query {
                            actor: Actor::Node(subject.actor()),
                            at: 0,
                            kind: QueryKind::VolumeEngineFloor { volume_id },
                        };
                        let found = fixture.store.read(query).await.unwrap().unwrap().value;
                        let View::VolumeEngineFloor(Some(floor)) = found else {
                            panic!("no floor of a mounted volume")
                        };
                        let (_, finish) = worker.as_ref().unwrap();
                        let writers = finish.0.writers.get().expect("the executor's writers");
                        paused = Some(writers.pause_for_fixture(&floor, &let_go).unwrap());
                    }
                    set_stopped(&*fixture.store, fixture.operator, object, stopped).await;
                }
                if paused.is_some() && let_go.load(Ordering::Acquire) {
                    // Not only once its time to end by itself is over.
                    assert_eq!(owned_tasks(&root, project).lines().skip(1).count(), 1);
                    println!("the service may write while it ends");
                    paused = None;
                    was_paused = true;
                }
                // Before allocation only control can observe the empty slot.
                let view = fixture
                    .store
                    .read(Query {
                        actor: Actor::Node(controller),
                        at: 0,
                        kind: QueryKind::VolumeCopy { object: pin },
                    })
                    .await
                    .unwrap()
                    .unwrap()
                    .value;
                if let View::VolumeCopy {
                    copy: Some(copy),
                    volume,
                } = view
                {
                    if holds("full") && volume.conditions.contains(&VolumeCondition::NearlyFull) {
                        let bulk = mounted_volume(&root).unwrap().join("bulk");
                        told_full |= std::fs::remove_file(bulk).is_ok();
                    }
                    assert_eq!(*copy_id.get_or_insert(copy.id), copy.id);
                    assert_eq!(copy.node, subject.actor());
                    confirmed_bytes = copy.observed_bytes;
                    let phase = (
                        copy.provisioned,
                        copy.epoch,
                        copy.attachment.map(|a| (a.work.permit.id, a.attached)),
                        copy.dispatch.map(|d| d.operation),
                    );
                    writers.extend(copy.attachment.map(|a| a.work.permit.id));
                    if last != Some(phase) {
                        println!("managed volume phase {phase:?}");
                        last = Some(phase);
                    }
                    if let Some(progress) = observed.take() {
                        let work = progress.work;
                        assert_eq!(work.object, object);
                        assert_eq!(work.node(), subject.actor());
                        match progress.result {
                            RemoteResult::Accepted | RemoteResult::Started => {
                                assert!(copy
                                    .attachment
                                    .is_some_and(|a| a.attached && a.work == work));
                            }
                            RemoteResult::Exited {
                                container: 0,
                                exit_status,
                            } if !exited.contains(&work) => {
                                assert_eq!(Some(&exit_status), exits.get(exited.len()));
                                exited.push(work);
                                // So has the next copy after an exit.
                                drop(registry.take());
                                println!(
                                    "managed volume exit {exit_status} on permit {}",
                                    work.permit.id
                                );
                            }
                            RemoteResult::Refused { reason } => {
                                panic!("worker refused the mounted service: {reason:?}")
                            }
                            _ => {}
                        }
                    }
                    if exited.len() == exits.len()
                        && copy.attachment.is_none()
                        && copy.dispatch.is_none()
                    {
                        assert_eq!(copy.observed_bytes, Some(final_bytes));
                        break;
                    }
                }
                tokio::time::sleep(host_member.next_pause(passed)).await;
            }
        };
        // Control keeps its own pace, as it does in the daemon.
        let images = resolver();
        let control =
            crate::remote_placement::run(&fixture.store, controller, true, images, Some(&changes));
        tokio::time::timeout(bound, async {
            tokio::select! {
                () = passes => {}
                () = control => unreachable!("control stopped placing"),
            }
        })
        .await
        .expect("service did not restart, reread the marker and release its writer");
        assert_eq!(told_full, case == Case::VolumeFull);
        let runs = if case == Case::VolumeFull { 1 } else { 2 };
        assert_eq!(writers.len(), runs, "each run needs a writer of its own");
        let reader = exited.last().unwrap();
        let slot = Slot {
            object,
            generation: reader.generation(),
            replica: 0,
            reservation_revision: reader.permit.reservation_revision.unwrap(),
        };
        let mut tails = output_relay
            .read(
                subject.actor(),
                vec![Read {
                    slot,
                    prefer_exit: true,
                    log: None,
                }],
            )
            .await
            .unwrap();
        let Some(Tail::Exited { members }) = tails.pop() else {
            panic!("missing managed volume exit log")
        };
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].stdout.text, "fixture-volume-marker\n");
        assert_eq!(mounted_volume(&root), None);
        assert_eq!(search_for_the_secret(&root), 0, "a directory stayed behind");
        assert_eq!(search_for_the_secret(fixture.directory.path()), 0);
        // Nothing uses the model now, and its file is as it was.
        let shelf = shelf.unwrap();
        assert!(!shelf.held(MODEL).unwrap());
        let file = shelf.path(MODEL).unwrap().join(MODEL_FILE.0);
        assert_eq!(std::fs::read(file).unwrap(), MODEL_FILE.1);
        assert!(shelf.remove(MODEL).unwrap());
        if case == Case::VolumeAfterRestart {
            let name = format!("volume-{}-", volume_engine_id(restored));
            let disk = std::fs::read_dir(local.path().join("disks"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(&name)
                })
                .expect("the restored disk");
            let marker = std::process::Command::new("/usr/sbin/debugfs")
                .args(["-R", "cat /marker"])
                .arg(&disk)
                .output()
                .unwrap();
            assert_eq!(marker.stdout, b"fixture-volume-marker\n", "{marker:?}");
            println!("the snapshot filled a new volume with the service's data");
        }
        assert!(refused_in_use);
        assert_eq!(was_paused, case == Case::VolumeAfterStop);
        let stopped = async |(worker, finish): (tokio::task::JoinHandle<_>, FinishWorker)| {
            drop(finish);
            let result: Result<(), _> = tokio::time::timeout(Duration::from_secs(15), worker)
                .await
                .unwrap()
                .unwrap();
            result.unwrap();
        };
        if case == Case::VolumeAfterExit {
            let mut gone = async |object, what: &str| {
                tokio::time::timeout(Duration::from_secs(30), async {
                    while version(object).await.is_some() {
                        let passed = host_member
                            .pass(&probe, Some(executor.as_ref()), &mut exchange)
                            .await
                            .is_ok();
                        planner
                            .step(&fixture.store, true, Some(&imports), None)
                            .await
                            .unwrap();
                        tokio::time::sleep(host_member.next_pause(passed)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| panic!("{what} was not removed"));
            };
            let reply = change(object, Mutation::DeletePermanent { object }).await;
            assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
            gone(object, "the service").await;
            // Only a delete of its own removes the data.
            stopped(worker.take().unwrap()).await;
            let kept = disk_blocks(local.path());
            assert!(kept > 0, "the volume went with its service");
            assert_eq!(volume_state().await, VolumeState::Desired);
            let reply = delete_volume().await;
            assert!(matches!(reply, Applied::Resource(_)), "{reply:?}");
            assert_eq!(disk_blocks(local.path()), kept);
            worker = Some(start());
            gone(pin, "the volume deleted while its node was off").await;
            assert_eq!(disk_blocks(local.path()), 0);
            println!("deleting the volume returned {kept} blocks to the node");
        }
        stopped(worker.unwrap()).await;
        assert_eq!(owned_tasks(&root, project).lines().skip(1).count(), 0);
        drop(stop);
        server.await.unwrap();
        clock_worker.abort();
        println!("enrolled host kept the marker on one managed copy with {runs} permits");
        return;
    }

    let dispatch = tokio::time::timeout(DEADLINE, async {
        loop {
            let response = contact_placement(&state, &key, poll(), probe.clone()).await;
            if let Ok(placement::Reply::Dispatch {
                dispatch: Some(dispatch),
                ..
            }) = response
            {
                break dispatch;
            }
            planner
                .step(&fixture.store, true, Some(&imports), None)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("committed container dispatch did not arrive");
    let running_slot = canaverald::container_output::Slot {
        object,
        generation: dispatch.work.generation(),
        reservation_revision: dispatch.work.permit.reservation_revision.unwrap(),
        replica: 0,
    };
    // Two queued reads differ only in the intended certificate incarnation.
    // The real TLS connection may only claim the matching job.
    {
        use canaverald::container_output::{Read, Tail};
        let stale = NodeActor {
            incarnation: subject.incarnation + 1,
            ..subject.actor()
        };
        let request = Read {
            slot: running_slot,
            prefer_exit: false,
            log: None,
        };
        let mut other = Box::pin(output_relay.read(stale, vec![request]));
        assert!(futures_util::poll!(other.as_mut()).is_pending());
        let old_reservation = canaverald::container_output::Slot {
            reservation_revision: running_slot.reservation_revision + 1,
            ..running_slot
        };
        let polled = Default::default();
        let (current, fetched) = tokio::join!(
            output_relay.read(subject.actor(), vec![request]),
            member::poll_output(
                &state,
                subject,
                member::OutputPoll {
                    endpoint: 0,
                    session: false,
                    polled: &polled,
                },
                vec![running_slot, old_reservation],
                |read| {
                    assert_eq!(read.slot, running_slot);
                    Tail::TailGone
                },
                |expired| assert_eq!(expired, vec![old_reservation]),
            ),
        );
        assert_eq!(fetched.unwrap(), member::OutputPolled::Served);
        assert!(matches!(current.unwrap().as_slice(), [Tail::TailGone]));
        assert!(futures_util::poll!(other.as_mut()).is_pending());
    }
    let epoch = canaverald::control_renewal::AuthorityEpoch::new(fixture.store.marker().epoch)
        .expect("fixture control epoch");
    let roster =
        roster_from_verified_checkpoint(state.verified_checkpoint().unwrap(), epoch).unwrap();
    let premature = crate::node_enrolment::first_placement::Claim {
        nonce: Uuid::new_v4(),
        work: dispatch.work,
        launch: container_launch_digest(&dispatch.spec, &dispatch.images),
        heartbeat: Heartbeat {
            execution: Execution {
                target: LeaseTarget {
                    installation: subject.installation_id,
                    host: subject.node_id,
                    workload: dispatch.assignment_id,
                },
                placement: Placement {
                    epoch: EPOCH,
                    incarnation: subject.incarnation,
                    generation: dispatch.work.generation(),
                },
                generation: Uuid::new_v4(),
            },
            request: LeaseRequest {
                origin: ClockOrigin {
                    boot: Uuid::new_v4(),
                    supervisor: 1,
                },
                challenge: 1,
                sent: LeaseInstant(1),
            },
            policy: roster.policy(LeaseDuration(LEASE_DURATION_NS)),
            term_floor: roster.id.term,
        },
        retry: false,
    };
    assert!(matches!(
        contact_placement(
            &state,
            &key,
            placement::Request::Authorize {
                claim: Box::new(premature)
            },
            probe.clone()
        )
        .await,
        Err(Failure::Api(ErrorCode::InvalidRequest))
    ));
    // Exercise the real worker's no-authority refusal. The disposable queue
    // receives the still-unaccepted offer without going through the member.
    // Its separate journal never launches the permit into the real queue.
    let unaccepted = local.path().join("unaccepted");
    private_file::private_state_dir(&unaccepted).unwrap();
    let rejected_path = unaccepted.join("queue");
    let refused_queue = executor::Queue::open(rejected_path.clone(), subject).unwrap();
    let _ = refused_queue.start(&dispatch).await;
    // The same launch for a project this work does not belong to.
    let mut other_project = (*dispatch).clone();
    let Collection::Permanent {
        project: claimed, ..
    } = &mut other_project.work.object.collection
    else {
        unreachable!()
    };
    claimed.project_id = Uuid::new_v4();
    // A hostile daemon also derives the matching assignment.
    other_project.assignment_id =
        permanent_assignment(other_project.work.object, other_project.work.replica);
    other_project.work.permit.id += 1;
    let _ = refused_queue.start(&other_project).await;
    let rejected_config = setup_worker(&root, &unaccepted, project);
    let rejected_control = Arc::new(executor::FixtureControl::default());
    let refused_worker = {
        let control = rejected_control.clone();
        let daemon = daemon.clone();
        let ca = ca.clone();
        tokio::task::spawn_blocking(move || {
            executor::Worker::run_fixture(daemon, rejected_path, rejected_config, None, ca, control)
        })
    };
    let finish_rejected = FinishWorker(rejected_control);
    tokio::time::timeout(Duration::from_secs(12), async {
        while !matches!(
            (
                refused_queue.observe(&dispatch).await,
                refused_queue.observe(&other_project).await
            ),
            (RemoteResult::Refused { .. }, RemoteResult::Refused { .. })
        ) {
            assert!(
                !refused_worker.is_finished(),
                "unaccepted worker stopped before publishing refusal"
            );
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .expect("unaccepted dispatch did not receive a definitive refusal");
    assert_eq!(owned_tasks(&root, project).lines().skip(1).count(), 0);
    drop(finish_rejected);
    tokio::time::timeout(Duration::from_secs(8), refused_worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let mut host_member = placement::Member::open(&daemon, subject).unwrap();
    let queue = executor::Queue::open(queue_path.clone(), subject).unwrap();
    host_member
        .pass(&probe, Some(&queue), &mut |request, probe| {
            contact_placement(&state, &key, request, probe)
        })
        .await
        .unwrap();
    let config = setup_worker(&root, local.path(), project);
    let control = Arc::new(executor::FixtureControl::default());
    let _finish_worker = FinishWorker(control.clone());
    let finished_worker = control.clone();
    let worker = {
        let (daemon, queue_path, config, ca) = (
            daemon.clone(),
            queue_path.clone(),
            config.clone(),
            ca.clone(),
        );
        tokio::task::spawn_blocking(move || {
            executor::Worker::run_fixture(daemon, queue_path, config, None, ca, finished_worker)
        })
    };
    let client_terminal = std::cell::Cell::new(None);
    let mut exchange = |request, probe| {
        let (state, key, client_terminal) = (&state, &key, &client_terminal);
        async move {
            let reply = contact_placement(state, key, request, probe).await?;
            if let placement::Reply::Reported { progress, .. } = &reply {
                if progress.work.object == client
                    && matches!(
                        progress.result,
                        RemoteResult::Exited { .. }
                            | RemoteResult::Absent
                            | RemoteResult::Refused { .. }
                    )
                {
                    client_terminal.set(Some(*progress));
                }
            }
            Ok(reply)
        }
    };
    let endpoint_page = |object, consumer| placement::Request::ServiceEndpoints {
        nonce: Uuid::new_v4(),
        consumer,
        object,
        after: None,
    };
    eprintln!("Premature authorization refused. Starting the server readiness check.");
    let ready = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            assert!(
                !worker.is_finished(),
                "host executor stopped during readiness"
            );
            let _ = host_member.pass(&probe, Some(&queue), &mut exchange).await;
            if let Ok(placement::Reply::Endpoints { page, .. }) = contact_placement(
                &state,
                &key,
                endpoint_page(object, dispatch.work),
                probe.clone(),
            )
            .await
            {
                if page
                    .items
                    .iter()
                    .any(|row| row.execution == dispatch.work && row.port == 80)
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    })
    .await;
    ready.expect("the server never reported its actual probe into committed readiness");
    // Readiness and the shim's stdout drain progress independently.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let capture = output_relay
                .read(
                    subject.actor(),
                    vec![canaverald::container_output::Read {
                        slot: running_slot,
                        prefer_exit: false,
                        log: None,
                    }],
                )
                .await
                .unwrap();
            if let [canaverald::container_output::Tail::Running { members }] = capture.as_slice() {
                if members
                    .first()
                    .is_some_and(|member| member.stdout.text == "fixture: running output\n")
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    })
    .await
    .expect("running output did not arrive through the authenticated host");
    let page = read_lines(&output_relay, subject.actor(), running_slot, None).await;
    assert!(!page.runs[0].exited);
    assert_eq!(page.runs[0].lines[0].text, "fixture: running output");
    // What the server really uses arrives on the same connection. Its rates
    // need two rounds.
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let _ = host_member.pass(&probe, Some(&queue), &mut exchange).await;
            let (measured, _) = metrics_hub.copy(subject.actor(), running_slot);
            if measured.latest().is_some_and(|sample| {
                sample.memory_bytes.is_some_and(|bytes| bytes > 0)
                    && sample.cpu_millicores.is_some()
                    && sample.receive_rate.is_some()
                    && sample.disk_bytes.is_none()
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    })
    .await
    .expect("the server's measured use did not reach control");

    // A client's bytes reach exactly this copy, on a port that it declares.
    // The fixture stays ready after a HEAD.
    {
        use canaverald::client_stream::{Offer, OpenFailure};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let offer = Offer {
            work: dispatch.work,
            door: ClientDoor::Port(80),
        };
        let mut tunnel = client_relay
            .open(offer)
            .await
            .expect("the host did not connect to its ready copy");
        tunnel
            .write_all(b"HEAD / HTTP/1.1\r\nHost: fixture\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        tunnel.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer:?}");
        for door in [ClientDoor::Port(8081), ClientDoor::Screen {}] {
            assert_eq!(
                client_relay.open(Offer { door, ..offer }).await.err(),
                Some(OpenFailure::Gone)
            );
        }
        let mut replaced = offer;
        replaced.work.permit.id += 1;
        assert_eq!(
            client_relay.open(replaced).await.err(),
            Some(OpenFailure::Gone)
        );
        println!("a client connection reached the running copy through the authenticated host");
    }

    let shared = canaverald::inventory(&daemon, true).await.unwrap();
    assert!(reports_executor(&shared));
    let intent = queue.intent(&dispatch).unwrap().unwrap();
    let namespace_pin = local
        .path()
        .join("queue")
        .join(intent.generation.to_string())
        .join("netns");
    assert!(namespace_pin.exists());
    let other_project = Object {
        collection: Collection::Permanent {
            project: ProjectScope {
                project_id: Uuid::new_v4(),
                ..project
            },
            resource_kind: PermanentKind::Service,
        },
        ..object
    };
    assert!(matches!(
        contact_placement(
            &state,
            &key,
            endpoint_page(other_project, dispatch.work),
            probe.clone()
        )
        .await,
        Err(Failure::Api(ErrorCode::PermanentReportAuthority))
    ));
    let mutation = Mutation::CreatePermanent {
        object: client,
        manager: PermanentManager::Direct,
        spec: Box::new(PermanentSpec {
            schema_version: 1,
            name: "http-client".into(),
            workload: PermanentConfig::Service(ServiceSpec {
                architecture: std::env::consts::ARCH.into(),
                replicas: 1,
                containers: vec![ServiceContainer {
                    name: "client".into(),
                    image: ImageRef { id: client_image }.into(),
                    resources,
                    ports: Vec::new(),
                    health_check: None,
                    restart_policy: RestartPolicy::Never,
                    volumes: Vec::new(),
                    secrets: Vec::new(),
                    command: Some(vec!["/hello".into()]),
                    args: Some(vec![
                        "steady".into(),
                        format!("hello.{}", canaveral_network::PROJECT_ZONE),
                        STEADY_SECONDS.to_string(),
                    ]),
                    environment: None,
                    model: None,
                    temporary_folders: None,
                }],
                engine: None,
                stopped: false,
                internet_access: false,
            }),
        }),
    };
    let result = fixture
        .store
        .propose(Command::V2(CommandV2 {
            actor: fixture.operator,
            at: 0,
            if_match: None,
            operation: Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
            }),
            mutation,
        }))
        .await
        .unwrap();
    assert!(
        matches!(result, Outcome::V1(Applied::Resource(_))),
        "{result:?}"
    );

    let mut client_dispatch = None;
    let mut client_generation = None;
    let server_permit = dispatch.work.permit.id;
    let mut server_renewals_at_client_start = 0;
    let mut dns_watch = None;
    // A second watcher resolves the server's own name from the server's
    // namespace through the client's whole life and cleanup. An operation
    // or a fence for the client takes only the client out of project DNS,
    // so the resolver must never go silent for the server. It asks in the
    // previous release's `cnv` zone, which the resolver still answers, and by
    // the technical name, while the client uses the `cvl` project zone and
    // the readable name with and without its project.
    let server_dns = local.path().join("server-dns.log");
    let server_watch = DnsWatch::start(
        &root,
        namespace_pin.parent().unwrap(),
        &format!(
            "svc-{}.{}",
            object.id,
            canaveral_network::LEGACY_PROJECT_ZONE
        ),
        "server-dns",
        "watch",
        STEADY_SECONDS + 300,
        Some(&server_dns),
    )
    .expect("the server's namespace and resolver are pinned");
    // Control, its clock and the member loop share this test's one runtime
    // thread. Record when that thread stalls, since every endpoint read and
    // renewal waits on it.
    let stall_watch = tokio::spawn(async {
        loop {
            let before = std::time::Instant::now();
            tokio::time::sleep(Duration::from_millis(250)).await;
            let late = before.elapsed().saturating_sub(Duration::from_millis(250));
            if late > Duration::from_millis(300) {
                tracing::info!(late_ms = late.as_millis() as u64, "fixture runtime stalled");
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(90 + STEADY_SECONDS), async {
        loop {
            // Qualify one client permit. A second attempt would run during
            // the deliberately unready window caused by the first GET.
            if client_dispatch.is_none() {
                planner
                    .step(&fixture.store, true, Some(&imports), None)
                    .await
                    .unwrap();
            }
            // The member loop runs at its production pacing, so the client's
            // sustained lookups see the real report cadence.
            let passed = host_member
                .pass(&probe, Some(&queue), &mut exchange)
                .await
                .is_ok();
            if client_dispatch.is_none() {
                if let Ok(placement::Reply::Dispatch {
                    dispatch: Some(first),
                    next_after,
                    ..
                }) = contact_placement(&state, &key, poll(), probe.clone()).await
                {
                    if first.work.object == client {
                        client_dispatch = Some(first);
                    } else if let Some(after) = next_after {
                        let request = placement::Request::Poll {
                            nonce: Uuid::new_v4(),
                            after: Some(after),
                        };
                        if let Ok(placement::Reply::Dispatch {
                            dispatch: Some(second),
                            ..
                        }) = contact_placement(&state, &key, request, probe.clone()).await
                        {
                            if second.work.object == client {
                                client_dispatch = Some(second);
                            }
                        }
                    }
                }
            }
            if let Some(dispatch) = client_dispatch.as_ref() {
                if client_generation.is_none() {
                    client_generation = queue
                        .intent(dispatch)
                        .unwrap()
                        .map(|intent| intent.generation);
                    server_renewals_at_client_start = control
                        .extended_leases
                        .lock()
                        .unwrap()
                        .get(&server_permit)
                        .copied()
                        .unwrap_or(0);
                }
            }
            if let (None, Some(generation), Some(dispatch)) = (
                dns_watch.as_ref(),
                client_generation,
                client_dispatch.as_ref(),
            ) {
                if queue
                    .fixture_attachment_committed(dispatch.work, generation)
                    .unwrap()
                {
                    dns_watch = Some(
                        DnsWatch::start(
                            &root,
                            &local.path().join("queue").join(generation.to_string()),
                            &format!("hello.executor.{}", canaveral_network::PROJECT_ZONE),
                            "client-dns",
                            "watch-attached",
                            STEADY_SECONDS + 30,
                            None,
                        )
                        .expect(
                            "committed client attachment must retain its namespace and resolver",
                        ),
                    );
                }
            }
            if let Some(watch) = &mut dns_watch {
                if let Some(status) = watch.0.try_wait().unwrap() {
                    assert!(
                        status.success(),
                        "first DNS query after attachment failed or exceeded 250 ms: {status}"
                    );
                }
            }
            if let Some(progress) = client_terminal.get() {
                assert_eq!(
                    Some(progress.work),
                    client_dispatch.as_ref().map(|dispatch| dispatch.work),
                    "terminal report belongs to an unexpected client permit"
                );
                match progress.result {
                    RemoteResult::Exited {
                        container: 0,
                        exit_status: 0,
                    } => break,
                    RemoteResult::Absent => {
                        panic!("attached HTTP client disappeared without a committed exit code")
                    }
                    RemoteResult::Exited { exit_status: 6, .. } => {
                        panic!("attached HTTP client never got a usable DNS answer")
                    }
                    RemoteResult::Exited { exit_status: 7, .. } => {
                        panic!("attached HTTP client resolved DNS but could not connect")
                    }
                    RemoteResult::Exited { exit_status: 8, .. } => {
                        panic!("attached HTTP client connected but never verified the response")
                    }
                    RemoteResult::Exited { exit_status: 9, .. } => panic!(
                        "project DNS answered the ready server's name without its \
                         address during the client's {STEADY_SECONDS} s of lookups"
                    ),
                    RemoteResult::Exited {
                        exit_status: 10, ..
                    } => {
                        panic!("project DNS changed the ready server's address mid-run")
                    }
                    RemoteResult::Exited {
                        exit_status: 11, ..
                    } => panic!(
                        "project DNS did not reply within 1 s during the client's \
                         {STEADY_SECONDS} s of lookups"
                    ),
                    other => panic!("attached HTTP client outcome {other:?}"),
                }
            }
            tokio::time::sleep(host_member.next_pause(passed)).await;
        }
    })
    .await
    .expect("second attached workload did not commit an exit after verifying HTTP 200");
    let client_ended = std::time::SystemTime::now();
    assert!(
        dns_watch.is_some(),
        "no DNS observation after the client attachment committed"
    );
    drop(dns_watch);
    stall_watch.abort();
    println!("attached client received HTTP 200 and verified hello-canaveral");
    let progress = client_terminal.get().unwrap();
    {
        let renewals = control.extended_leases.lock().unwrap();
        assert!(
            renewals.get(&server_permit).copied().unwrap_or(0) > server_renewals_at_client_start,
            "server lease did not extend while the same host ran the client"
        );
        assert!(
            renewals.get(&progress.work.permit.id).copied().unwrap_or(0) >= 2,
            "client lease did not extend independently of the server: {renewals:?}"
        );
    }
    let View::PermanentExecution(client_view) = fixture
        .store
        .read(Query {
            actor: Actor::Node(controller),
            at: 0,
            kind: QueryKind::PermanentExecution {
                object: client,
                replica: 0,
            },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("expected client execution after its committed exit");
    };
    assert!(!client_view
        .resource
        .conditions
        .iter()
        .any(|entry| PermanentHold::is_start_reason(&entry.reason)));
    let queue_path = local.path().join("queue");
    let permit = progress.work.permit.id;
    tokio::time::timeout(DEADLINE, async {
        while ["intent", "execution", "receipt", "terminal-ack"]
            .iter()
            .any(|suffix| queue_path.join(format!("{permit}-{suffix}.json")).exists())
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("committed terminal report did not prune the client execution");
    if let Some(generation) = client_generation {
        assert!(!queue_path.join(generation.to_string()).exists());
    }
    let pruned = std::time::SystemTime::now();
    // Leave room for the first completed lookup sent past the window's end.
    tokio::time::sleep(POST_PRUNE_DNS_WINDOW + DNS_WATCH_MAX_GAP).await;
    drop(server_watch);
    check_server_dns(
        &std::fs::read_to_string(&server_dns).unwrap(),
        client_ended,
        pruned,
    );
    println!("project DNS answered the server throughout the client's life and cleanup");
    tokio::time::timeout(Duration::from_secs(45), async {
        let mut withdrew = false;
        loop {
            let _ = host_member.pass(&probe, Some(&queue), &mut exchange).await;
            assert!(
                namespace_pin.exists(),
                "health failure stopped or replaced the server"
            );
            if let Ok(placement::Reply::Endpoints { page, .. }) = contact_placement(
                &state,
                &key,
                endpoint_page(object, dispatch.work),
                probe.clone(),
            )
            .await
            {
                if page.items.is_empty() {
                    withdrew = true;
                } else if withdrew && page.items.iter().any(|row| row.execution == dispatch.work) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    })
    .await
    .expect("failed probes did not withdraw and restore the same committed endpoint");
    use std::sync::atomic::Ordering;
    let initial_cutoff = control.first_cutoff_ms.load(Ordering::Acquire);
    assert!(initial_cutoff > 0);
    tokio::time::timeout(Duration::from_secs(100), async {
        while queue.sample().unwrap().1 .0 / 1_000_000 <= initial_cutoff {
            let _ = host_member.pass(&probe, Some(&queue), &mut exchange).await;
            assert!(namespace_pin.exists(), "server lost its project attachment");
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    })
    .await
    .expect("boot clock did not pass the first installed attachment cutoff");
    let now = queue.sample().unwrap().1;
    let observed = queue.observe(&dispatch).await;
    println!(
        "server observe past first attachment cutoff: now_ns={} first_cutoff_ms={initial_cutoff} result={observed:?}",
        now.0
    );
    assert!(
        matches!(observed, RemoteResult::Started | RemoteResult::Probe { .. }),
        "expected the same server to be running past its first attachment cutoff"
    );
    println!("server remained attached beyond its first certified horizon");

    let cgroup = server_cgroup(&root, project);
    let populated = || {
        std::fs::read_to_string(cgroup.join("cgroup.events"))
            .unwrap()
            .lines()
            .any(|line| line == "populated 1")
    };
    let renewals = || control.extended_leases.lock().unwrap()[&server_permit];
    let before_restart = renewals();
    drop(stop);
    server.await.unwrap();
    assert!(
        populated(),
        "stopping the control listener killed the workload"
    );
    let (stop, server) = serve(TcpListener::bind(endpoint).await.unwrap()).await;
    let reopened = MemberState::read(&daemon)
        .unwrap()
        .unwrap()
        .local_identity()
        .unwrap();
    assert_eq!(reopened.0, subject);
    assert_eq!(public_key(&reopened.1), public_key(&key));
    tokio::time::timeout(Duration::from_secs(30), async {
        while renewals() == before_restart {
            assert!(
                populated(),
                "the original cgroup emptied during control restart"
            );
            let _ = host_member.pass(&probe, Some(&queue), &mut exchange).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .expect("running container did not renew after the control listener restarted");
    assert!(populated());

    // Qualify live deletion separately so the first server can still prove
    // watchdog containment after control is disconnected.
    let deleting_object = Object {
        id: Uuid::new_v4(),
        ..object
    };
    let mut spec = dispatch.spec.clone();
    spec.name = "delete-while-running".into();
    let create = Mutation::CreatePermanent {
        object: deleting_object,
        manager: PermanentManager::Direct,
        spec: Box::new(spec),
    };
    let mutate = |mutation, if_match| {
        let operation = Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
        });
        fixture.store.propose(Command::V2(CommandV2 {
            actor: fixture.operator,
            at: 0,
            if_match,
            operation,
            mutation,
        }))
    };
    let read_delete_target = || {
        fixture.store.read(Query {
            actor: fixture.operator,
            at: 0,
            kind: QueryKind::Get(Subject::Object(deleting_object)),
        })
    };
    let created = mutate(create, None).await.unwrap();
    assert!(
        matches!(created, Outcome::V1(Applied::Resource(_))),
        "{created:?}"
    );
    let version = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            let passed = host_member
                .pass(&probe, Some(&queue), &mut exchange)
                .await
                .is_ok();
            planner
                .step(&fixture.store, true, Some(&imports), None)
                .await
                .unwrap();
            let View::Resource(Resource::Permanent(value)) =
                read_delete_target().await.unwrap().unwrap().value
            else {
                panic!("expected deletion target");
            };
            let ready_and_renewed = value.observed.iter().any(|row| {
                row.state == ReplicaState::Ready
                    && control
                        .extended_leases
                        .lock()
                        .unwrap()
                        .contains_key(&row.permit_id)
            });
            if ready_and_renewed {
                break value.version;
            }
            tokio::time::sleep(host_member.next_pause(passed)).await;
        }
    })
    .await
    .expect("deletion target did not become ready with a renewed lease");
    let delete_started = std::time::Instant::now();
    // Allow several floor-read and member passes plus cleanup, but require
    // removal far sooner than a newly issued 90-second lease could expire.
    tokio::time::timeout(Duration::from_secs(25), async {
        let deleting = mutate(
            Mutation::DeletePermanent {
                object: deleting_object,
            },
            Some(version),
        )
        .await
        .unwrap();
        assert!(
            matches!(deleting, Outcome::V1(Applied::Resource(_))),
            "{deleting:?}"
        );
        loop {
            let passed = host_member
                .pass(&probe, Some(&queue), &mut exchange)
                .await
                .is_ok();
            planner
                .step(&fixture.store, true, Some(&imports), None)
                .await
                .unwrap();
            match read_delete_target().await.unwrap() {
                Err(ErrorCode::NotFound) => break,
                Ok(_) => {}
                Err(error) => panic!("read of deleting service failed: {error:?}"),
            }
            tokio::time::sleep(host_member.next_pause(passed)).await;
        }
    })
    .await
    .expect("deleting a running service did not finish in 25 seconds with reachable control");
    println!("removed running service in {:?}", delete_started.elapsed());
    assert!(
        namespace_pin.exists(),
        "deletion stopped the unrelated server"
    );

    // Qualify a natural nonzero exit and the separate node-local output read.
    {
        use crate::node_enrolment::output::confirmed_natural_exit_slot;
        use canaverald::container_output::{Read, Tail};
        let failed_object = Object {
            id: Uuid::new_v4(),
            ..object
        };
        let mut spec = dispatch.spec.clone();
        spec.name = "stderr-exit".into();
        let PermanentConfig::Service(service) = &mut spec.workload else {
            panic!("expected server spec");
        };
        service.containers[0].command = Some(vec!["/hello".into()]);
        service.containers[0].args = Some(vec!["fail-with-output".into()]);
        service.containers[0].health_check = None;
        // Last-exit output belongs to the reserved slot. Never releases it
        // during cleanup, while OnFailure keeps it through restart backoff.
        service.containers[0].restart_policy = RestartPolicy::OnFailure;
        let created = mutate(
            Mutation::CreatePermanent {
                object: failed_object,
                manager: PermanentManager::Direct,
                spec: Box::new(spec),
            },
            None,
        )
        .await
        .unwrap();
        assert!(matches!(created, Outcome::V1(Applied::Resource(_))));
        let committed = std::cell::Cell::new(None);
        let mut exit_exchange = |request, probe| {
            let (state, key, committed) = (&state, &key, &committed);
            async move {
                let reply = contact_placement(state, key, request, probe).await?;
                if let placement::Reply::Reported { progress, .. } = &reply {
                    if progress.work.object == failed_object
                        && matches!(
                            progress.result,
                            RemoteResult::Exited { .. }
                                | RemoteResult::Absent
                                | RemoteResult::Refused { .. }
                        )
                    {
                        committed.set(Some(*progress));
                    }
                }
                Ok(reply)
            }
        };
        let slot = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                planner
                    .step(&fixture.store, true, Some(&imports), None)
                    .await
                    .unwrap();
                let passed = host_member
                    .pass(&probe, Some(&queue), &mut exit_exchange)
                    .await
                    .is_ok();
                if let Some(progress) = committed.get() {
                    let work = progress.work;
                    assert_eq!(work.node(), subject.actor());
                    assert_eq!(work.replica, 0);
                    assert_eq!(
                        progress.result,
                        RemoteResult::Exited {
                            container: 0,
                            exit_status: 42
                        }
                    );
                    let view = fixture
                        .store
                        .read(Query {
                            actor: Actor::Node(controller),
                            at: 0,
                            kind: QueryKind::PermanentExecution {
                                object: failed_object,
                                replica: work.replica,
                            },
                        })
                        .await
                        .unwrap()
                        .unwrap();
                    let View::PermanentExecution(execution) = view.value else {
                        panic!("expected failure execution");
                    };
                    // The exit code is in the accepted reply. Reconciliation
                    // projects the corresponding cleaned execution as absent.
                    if let Some(slot) =
                        confirmed_natural_exit_slot(work, &execution.resource.observed)
                            .filter(|_| execution.permit.is_none())
                    {
                        assert!(
                            execution.restart_blocked && execution.restart_reserved,
                            "restart backoff must retain the failed replica's slot"
                        );
                        assert_eq!(
                            execution.reservation,
                            Some(PermanentReservation {
                                object: work.object,
                                replica: work.replica,
                                generation: work.generation(),
                                node: work.node(),
                            })
                        );
                        assert_eq!(
                            execution.reservation_revision,
                            work.permit.reservation_revision
                        );
                        assert!(!serde_json::to_string(&execution.resource)
                            .unwrap()
                            .contains("fixture: known container stderr"));
                        break slot;
                    }
                }
                tokio::time::sleep(host_member.next_pause(passed)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "fixture did not reconcile the confirmed failure exit; last terminal reply: {:?}",
                committed.get()
            )
        });
        let mut tails = output_relay
            .read(
                subject.actor(),
                vec![Read {
                    slot,
                    prefer_exit: true,
                    log: None,
                }],
            )
            .await
            .expect("host did not answer the output read");
        let Some(Tail::Exited { members }) = tails.pop() else {
            panic!("expected a retained exit tail");
        };
        assert_eq!(members.len(), 1);
        assert!(members[0].stdout.text.is_empty());
        assert_eq!(members[0].stderr.text, "fixture: known container stderr\n");
        let page = read_lines(&output_relay, subject.actor(), slot, None).await;
        let [run] = page.runs.as_slice() else {
            panic!("expected the lines of one ended run");
        };
        assert!(run.exited && !page.more && !page.dropped);
        assert_eq!(run.lines.len(), 1);
        assert_eq!(run.lines[0].text, "fixture: known container stderr");
        assert!(run.lines[0].stream == LogStream::Stderr && run.lines[0].at != 0);
        let next = read_lines(&output_relay, subject.actor(), slot, Some(page.next)).await;
        assert!(next.runs[0].lines.is_empty() && !next.dropped);

        // The worker asks control what it may forget. The records of the
        // finished container go, those of the older running server stay.
        let finished = committed.get().unwrap().work.permit.id;
        assert!(server_permit < finished);
        let runtime_journal = local.path().join("runtime/.replicas");
        let records = |permit: u64| {
            let journal = std::fs::read(&runtime_journal).unwrap();
            let state: serde_json::Value = serde_json::from_slice(&journal[8 + 32..]).unwrap();
            let permit = serde_json::json!(Uuid::from_u128(permit.into()));
            let receipts = state["receipts"].as_object().unwrap().values();
            receipts
                .chain(state["replicas"].as_array().unwrap())
                .filter(|record| record["execution"]["permit"] == permit)
                .count()
        };
        tokio::time::timeout(Duration::from_secs(60), async {
            while records(finished) > 0 {
                planner
                    .step(&fixture.store, true, Some(&imports), None)
                    .await
                    .unwrap();
                let passed = host_member
                    .pass(&probe, Some(&queue), &mut exit_exchange)
                    .await
                    .is_ok();
                tokio::time::sleep(host_member.next_pause(passed)).await;
            }
        })
        .await
        .expect("the worker kept the records of a settled container");
        assert!(
            records(server_permit) >= 3,
            "the running server lost its records"
        );
        println!("worker forgot the finished container and kept the running server");
    }

    // The real worker renews the lease of a running workload and replaces no
    // file on the disk for it. Cleanup of the runs above may still finish.
    let armed = queue_path
        .with_extension("live")
        .join(format!("{server_permit}-armed.json"));
    let on_disk = || {
        let mut files = BTreeMap::new();
        let mut directories = vec![queue_path.clone()];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                // A file can go between the listing and this look.
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_dir() {
                    directories.push(entry.path());
                } else {
                    let changed = (metadata.ctime(), metadata.ctime_nsec());
                    files.insert(entry.path(), (metadata.ino(), changed));
                }
            }
        }
        files
    };
    let mut quiet = false;
    for _ in 0..5 {
        let before = (on_disk(), std::fs::read(&armed).unwrap());
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_ne!(std::fs::read(&armed).unwrap(), before.1, "no renewal");
        quiet = on_disk() == before.0;
        if quiet {
            break;
        }
    }
    assert!(quiet, "an unchanged workload keeps writing to the disk");

    let cgroup = server_cgroup(&root, project);
    control.park.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(8), async {
        while !control.parked.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("server worker did not park");
    assert!(populated(), "workload was absent before control loss");
    let renewed: serde_json::Value = load(&armed).unwrap().unwrap();
    let due = renewed["armed"]["due"].as_u64().unwrap();
    let (boot, observed) = queue.sample().unwrap();
    assert_eq!(renewed["armed"]["boot"], serde_json::json!(boot));
    assert!(observed.0 < due, "the running workload had no live lease");
    drop(stop);
    server.await.unwrap();
    clock_worker.abort();
    tokio::time::timeout(Duration::from_secs(100), async {
        loop {
            let events = std::fs::read_to_string(cgroup.join("cgroup.events")).unwrap();
            assert!(
                queue.sample().unwrap().1 .0 <= due + 3_000_000_000,
                "watchdog did not complete containment by the lease deadline plus observation margin"
            );
            if events.lines().any(|line| line == "frozen 1")
                && events.lines().any(|line| line == "populated 0")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("watchdog never finished containment while the worker was idle");
    assert!(
        namespace_pin.exists(),
        "cleanup ran before independent containment was observed"
    );
    println!("watchdog froze and emptied the live cgroup with the executor parked");
    control.stop.store(true, Ordering::Release);
    control.park.store(false, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(15), worker)
        .await
        .expect("host did not contain workload after control stopped")
        .unwrap()
        .unwrap();
    // Stop, destroy, detach and namespace removal were each proven.
    assert_eq!(queue.observe(&dispatch).await, RemoteResult::Absent);
    assert!(!namespace_pin.exists());
    for kind in ["tasks", "containers"] {
        assert_eq!(owned(&root, project, kind), "", "fixture left owned {kind}");
    }
    let links = std::process::Command::new("ip")
        .args(["-j", "link", "show", "type", "veth"])
        .output()
        .unwrap();
    assert!(links.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&links.stdout).unwrap(),
        serde_json::json!([])
    );
    let rules = std::process::Command::new("nft")
        .args(["list", "ruleset"])
        .output()
        .unwrap();
    assert!(rules.status.success());
    let rules = String::from_utf8(rules.stdout).unwrap();
    assert!(
        !rules.contains("iifname @live") && !rules.contains("oifname @live"),
        "workload rules survived detach"
    );
    tokio::task::spawn_blocking(move || {
        assert_restart_contains_before_opening_containerd(&root, &daemon, &queue_path, &config, ca);
    })
    .await
    .unwrap();
    println!("enrolled dedicated host verified authority, pulled, attached, started, fenced and detached");
}
