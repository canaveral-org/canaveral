//! MicroVMs on real KVM: the engine this version pins, a small Linux image and
//! the lease life cycle a node runs. `tools/ci/microvm-fixture.sh` prepares the
//! inputs and runs these tests as root in a disposable machine.
#![cfg(target_os = "linux")]

use canaveral_agent_protocol::{Binding, Deadlines, Fault, Message, NodeDriver};
use canaveral_capability::{
    Bytes, CommandId, CommandStatus, Inspect, Operation, Process, Reply, Request,
};
use canaveral_domain::{
    EphemeralKind, EphemeralLease, EphemeralRequest, EphemeralSpec, EphemeralState, ImageSource,
    NodeActor, ProjectScope, Resources, WorkloadKind,
};
use canaveral_vm::{
    Architecture, Boot, BootDisk, ContinuousInstant, DriverError, ErrorCode, Limits, firecracker,
};
use canaverald::compute::{
    ResolvedBoot,
    microvm::{InstallationImage, LeaseError, LeaseProgress, LinuxMicroVm},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const MIB: u64 = 1 << 20;
const NOW: u64 = 1_000;
const LEASE: u64 = 120;

fn fixture() -> PathBuf {
    std::env::var_os("CNV_MICROVM_FIXTURE")
        .expect("microVM tests require CNV_MICROVM_FIXTURE from tools/ci/microvm-fixture.sh")
        .into()
}

/// One node: its own engine store, state and cgroup subtree, all removed at
/// the end.
struct Node {
    root: PathBuf,
    cgroup: PathBuf,
    id: Uuid,
}

impl Node {
    fn new() -> Self {
        let id = Uuid::new_v4();
        let node = Self::named(id);
        fs::create_dir(&node.root).unwrap();
        fs::set_permissions(&node.root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(&node.cgroup).unwrap();
        firecracker::install(archive(), &node.store()).unwrap();
        node
    }

    /// The name is short because the path of an agent socket, which holds it,
    /// may have at most 108 bytes.
    fn named(id: Uuid) -> Self {
        let name = format!("cnv-microvm-{:08x}", id.as_fields().0);
        Self {
            root: Path::new("/var/lib").join(&name),
            cgroup: Path::new("/sys/fs/cgroup").join(name),
            id,
        }
    }

    fn store(&self) -> PathBuf {
        self.root.join("engine")
    }

    fn runtime(&self) -> LinuxMicroVm {
        let image = fixture().join("image");
        LinuxMicroVm::firecracker(
            self.root.join("leases"),
            actor(),
            vec![InstallationImage {
                project: project(),
                name: "small".into(),
                architecture: architecture(),
                media: ResolvedBoot {
                    disk: BootDisk {
                        sha256: sha256(&fs::read(image.join("root.ext4")).unwrap()),
                        base: image.join("root.ext4"),
                    },
                    boot: Boot::Kernel {
                        kernel: image.join("kernel"),
                        initrd: None,
                        command_line: String::new(),
                    },
                },
            }],
            firecracker::Config {
                installation: self.id,
                root: self.root.join("machines"),
                engine_store: self.store(),
                helper: env!("CARGO_BIN_EXE_canaverald").into(),
                cgroup_subtree: self.cgroup.clone(),
                limits: Limits {
                    vcpus: 2,
                    memory_mib: 512,
                },
                jail_ids: 70_101..=70_104,
            },
        )
        .unwrap()
    }

    /// Everything a microVM leaves on its node: directories, groups and
    /// processes. Only the closed journal of the lease may stay.
    fn leftovers(&self) -> Vec<String> {
        let names = |path: PathBuf| {
            fs::read_dir(path)
                .into_iter()
                .flatten()
                .map(|entry| entry.unwrap().path().display().to_string())
                .filter(|name| !name.rsplit('/').next().unwrap().starts_with(".lock"))
        };
        let mut found: Vec<_> = names(self.root.join("machines"))
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        found.extend(
            fs::read_dir(&self.cgroup)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_type().unwrap().is_dir())
                .map(|entry| entry.path().display().to_string()),
        );
        found.extend(self.engines().iter().map(|pid| format!("process {pid}")));
        found
    }

    /// Hypervisor processes of this node.
    fn engines(&self) -> Vec<u32> {
        let mut pids = Vec::new();
        for group in fs::read_dir(&self.cgroup).into_iter().flatten().flatten() {
            let procs = fs::read_to_string(group.path().join("cgroup.procs")).unwrap_or_default();
            pids.extend(
                procs
                    .lines()
                    .filter_map(|pid| pid.parse().ok())
                    .filter(|pid: &u32| {
                        fs::read_link(format!("/proc/{pid}/exe"))
                            .is_ok_and(|exe| exe.ends_with("firecracker"))
                    }),
            );
        }
        pids
    }

    fn workload_group(&self) -> PathBuf {
        fs::read_dir(&self.cgroup)
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| {
                entry.file_type().unwrap().is_dir()
                    && !entry.file_name().to_string_lossy().starts_with("watch-")
            })
            .expect("a running microVM has a group")
            .path()
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = fs::write(self.cgroup.join("cgroup.kill"), "1");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for group in fs::read_dir(&self.cgroup).into_iter().flatten().flatten() {
                let _ = fs::remove_dir(group.path());
            }
            if fs::remove_dir(&self.cgroup).is_ok() || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest.as_ref().try_into().unwrap()
}

fn archive() -> File {
    File::open(fixture().join("engine.tgz")).unwrap()
}

fn architecture() -> Architecture {
    match std::env::consts::ARCH {
        "x86_64" => Architecture::X86_64,
        "aarch64" => Architecture::Aarch64,
        other => panic!("unsupported architecture {other}"),
    }
}

fn actor() -> NodeActor {
    NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    }
}

fn project() -> ProjectScope {
    ProjectScope {
        organisation_id: Uuid::from_u128(2),
        project_id: Uuid::from_u128(3),
    }
}

fn request(lease: Uuid, seconds: u64) -> EphemeralRequest {
    EphemeralRequest {
        id: Uuid::new_v4(),
        generation: 1,
        project: project(),
        spec: EphemeralSpec {
            kind: EphemeralKind::LinuxSandbox,
            architecture: std::env::consts::ARCH.into(),
            workload_kind: WorkloadKind::General,
            image: "small".into(),
            image_source: ImageSource::Installation,
            resources: Resources {
                cpu_millicores: 1000,
                memory_bytes: 256 * MIB,
                disk_bytes: 128 * MIB,
                gpu_memory_bytes: 0,
            },
            duration_seconds: seconds as _,
            access: Default::default(),
            priority: 1,
            level: None,
            preemptible: true,
            pause_at_end: false,
            queue_deadline: NOW + 100,
        },
        created_at: NOW,
        sequence: 1,
        submitted_turn: 1,
        version: 1,
        state: EphemeralState::Admitted,
        refusal: None,
        lease: Some(EphemeralLease {
            id: lease,
            node: actor(),
            admitted_at: NOW,
            deadline: NOW + seconds,
            max_deadline: NOW + seconds,
            notice_deadline: None,
            notice_from: None,
            notice_hold: None,
            priority_interrupted: false,
            ended_as: None,
            fenced: false,
            startup_millis: None,
            kept_until: None,
            paused_since: None,
            resumed_until: None,
            pause_problem: None,
        }),
    }
}

/// A lease as its node sees it, with a clock that follows real time.
struct Lease {
    request: EphemeralRequest,
    began: ContinuousInstant,
}

impl Lease {
    fn start(runtime: &LinuxMicroVm, seconds: u64) -> Self {
        let mut lease = Self {
            request: request(Uuid::new_v4(), seconds),
            began: runtime.clock_sample().unwrap(),
        };
        let started = Instant::now();
        loop {
            let progress = match lease.step(runtime) {
                // The hypervisor of a busy host can miss the short time it has to
                // answer. The node then tries again.
                Err(LeaseError::Driver(DriverError::OutcomeUnknown(
                    ErrorCode::CannotObserveHypervisorState,
                ))) => LeaseProgress::Pending,
                step => step.unwrap(),
            };
            match progress {
                LeaseProgress::Ready { startup } => {
                    println!("ready after {} ms", startup.as_millis());
                    break;
                }
                LeaseProgress::Pending if started.elapsed() < Duration::from_secs(60) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                other => panic!("the microVM did not start: {other:?}"),
            }
        }
        lease.request.state = EphemeralState::Ready;
        lease.request.version += 1;
        lease
    }

    fn id(&self) -> Uuid {
        self.request.lease.unwrap().id
    }

    fn step(&self, runtime: &LinuxMicroVm) -> Result<LeaseProgress, LeaseError> {
        let sample = runtime.clock_sample()?;
        let passed = sample.elapsed().saturating_sub(self.began.elapsed());
        runtime.reconcile(&self.request, NOW + passed.as_secs(), sample)
    }

    fn give_back(&mut self, runtime: &LinuxMicroVm) {
        self.request.state = EphemeralState::Released;
        self.request.version += 1;
        assert_eq!(self.step(runtime).unwrap(), LeaseProgress::Removed);
    }
}

struct Finished {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A number for a request that changes the guest. The agent takes each number
/// once and in rising order, also from a node process that started later.
fn change() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64
}

/// Run one shell command in the microVM over the agent's private channel.
fn run(runtime: &LinuxMicroVm, lease: Uuid, script: &str) -> Finished {
    attempt(runtime, lease, script).unwrap()
}

fn attempt(runtime: &LinuxMicroVm, lease: Uuid, script: &str) -> Result<Finished, Fault> {
    let stream = runtime.connect_agent(lease).unwrap();
    stream.set_nonblocking(true).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let stream = tokio::net::UnixStream::from_std(stream).unwrap();
            let (mut reader, writer) = stream.into_split();
            let binding = Binding {
                target: lease,
                generation: reader.read_u64().await.unwrap(),
                session: Uuid::new_v4(),
            };
            let versions = vec![canaveral_capability::VERSION];
            let mut driver =
                NodeDriver::connect(reader, writer, binding, versions, Deadlines::default())
                    .await
                    .unwrap();
            let process = Process {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                env: Default::default(),
                cwd: String::new(),
                stdin: Bytes::new(Vec::new()).unwrap(),
                timeout_ms: 60_000,
            };
            let mut id = 1;
            let command: CommandId = call(
                &mut driver,
                id,
                Operation::CommandsRun,
                Some(change()),
                process,
            )
            .await?;
            let mut cursor = Inspect {
                command: command.command,
                stdout: 0,
                stderr: 0,
            };
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            loop {
                id += 1;
                let status: CommandStatus =
                    call(&mut driver, id, Operation::CommandsInspect, None, &cursor).await?;
                stdout.extend_from_slice(status.stdout.data.as_slice());
                stderr.extend_from_slice(status.stderr.data.as_slice());
                cursor.stdout = stdout.len() as u64;
                cursor.stderr = stderr.len() as u64;
                if status.stdout.eof && status.stderr.eof {
                    return Ok(Finished {
                        code: status.code,
                        stdout: String::from_utf8_lossy(&stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr).into_owned(),
                    });
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
}

async fn call<T: DeserializeOwned>(
    driver: &mut NodeDriver<tokio::net::unix::OwnedReadHalf, tokio::net::unix::OwnedWriteHalf>,
    id: u64,
    operation: Operation,
    mutation: Option<u64>,
    body: impl Serialize,
) -> Result<T, Fault> {
    let request = Request::new(operation, mutation, body).unwrap();
    driver.send(Message::Request { id, request }).await?;
    loop {
        if let Message::Reply {
            id: answered,
            reply,
        } = driver.next().await?
        {
            assert_eq!(answered, id);
            match reply {
                Reply::Ok(value) => return Ok(serde_json::from_value(value).unwrap()),
                refused => panic!("{operation:?} was refused: {refused:?}"),
            }
        }
    }
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn only_the_pinned_engine_is_installed() {
    let node = Node::new();
    let store = node.root.join("other");
    let mut changed = fs::read(fixture().join("engine.tgz")).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    assert!(firecracker::install(&changed[..], &store).is_err());
    assert!(!store.exists(), "a refused archive leaves nothing");
    assert!(firecracker::installed(&store).is_err());

    firecracker::install(archive(), &store).unwrap();
    firecracker::installed(&store).unwrap();
    let directory = firecracker::engine_directory(&store).unwrap();
    for program in ["firecracker", "jailer"] {
        let found = fs::metadata(directory.join(program)).unwrap();
        assert_eq!((found.uid(), found.mode() & 0o7777), (0, 0o555));
    }
    // An installed engine needs no archive. A changed one is replaced.
    firecracker::install(&b""[..], &store).unwrap();
    fs::copy("/bin/true", directory.join("jailer")).unwrap();
    assert!(firecracker::installed(&store).is_err());
    assert!(firecracker::install(&b""[..], &store).is_err());
    firecracker::install(archive(), &store).unwrap();
    firecracker::installed(&store).unwrap();
    assert_eq!(
        fs::read_dir(directory.parent().unwrap()).unwrap().count(),
        1
    );
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn a_command_returns_its_result_and_nothing_stays_behind() {
    let node = Node::new();
    let runtime = node.runtime();
    runtime.probe().unwrap();
    let mut lease = Lease::start(&runtime, LEASE);
    let done = run(
        &runtime,
        lease.id(),
        "echo to-output; echo to-errors >&2; echo kept > note; cat note; id -u; exit 7",
    );
    assert_eq!(done.code, Some(7));
    assert_eq!(done.stdout, "to-output\nkept\n1000\n");
    assert_eq!(done.stderr, "to-errors\n");
    // The next command runs in the same machine.
    assert_eq!(run(&runtime, lease.id(), "cat note").stdout, "kept\n");
    // It has no way out: no network but its own loopback.
    let links = run(&runtime, lease.id(), "ls /sys/class/net").stdout;
    assert_eq!(links, "lo\n");
    lease.give_back(&runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());
    assert!(runtime.connect_agent(lease.id()).is_err());

    // The next lease starts from the image, not from what the last one wrote.
    let mut next = Lease::start(&runtime, LEASE);
    assert_ne!(run(&runtime, next.id(), "cat note").code, Some(0));
    next.give_back(&runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn processor_memory_and_disk_limits_hold() {
    let node = Node::new();
    let runtime = node.runtime();
    let mut lease = Lease::start(&runtime, LEASE);
    let group = node.workload_group();
    let limit = |file: &str| {
        fs::read_to_string(group.join(file))
            .unwrap()
            .trim()
            .to_owned()
    };
    assert_eq!(limit("cpu.max"), "100000 100000");
    assert_eq!(limit("memory.max"), ((256 + 128) * MIB).to_string());
    assert_eq!(limit("pids.max"), "64");

    assert_eq!(run(&runtime, lease.id(), "nproc").stdout, "1\n");
    let used = || {
        let stat = fs::read_to_string(group.join("cpu.stat")).unwrap();
        let line = stat
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec "));
        Duration::from_micros(line.unwrap().parse().unwrap())
    };
    let (before, began) = (used(), Instant::now());
    let busy = "for i in 1 2 3 4; do timeout 3 sh -c 'while :; do :; done' & done; wait";
    run(&runtime, lease.id(), busy);
    let (spent, passed) = (used() - before, began.elapsed());
    assert!(spent > Duration::from_secs(2), "the load ran for {spent:?}");
    assert!(spent <= passed.mul_f64(1.1), "{spent:?} in {passed:?}");

    // The guest runs out of its own memory. The machine survives.
    let greedy = run(
        &runtime,
        lease.id(),
        "head -c 400m /dev/zero | tail | wc -c",
    );
    assert_ne!(greedy.stdout.trim(), (400 * MIB).to_string());
    let total = run(
        &runtime,
        lease.id(),
        "awk '/MemTotal/ {print $2}' /proc/meminfo",
    );
    assert!(total.stdout.trim().parse::<u64>().unwrap() <= 256 * 1024);

    let full = run(
        &runtime,
        lease.id(),
        "dd if=/dev/zero of=big bs=1M count=500; wc -c < big",
    );
    assert!(
        full.stderr.contains("No space left on device"),
        "{}",
        full.stderr
    );
    let written: u64 = full.stdout.trim().parse().unwrap();
    // The disk grew from the image's 64 MiB to the lease's 128 MiB.
    assert!((64 * MIB..128 * MIB).contains(&written), "{written}");
    let disk = node
        .root
        .join("machines")
        .join(lease.id().to_string())
        .join("sandbox-disk");
    assert_eq!(fs::metadata(disk).unwrap().len(), 128 * MIB);
    lease.give_back(&runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn a_microvm_ends_when_its_time_is_up_without_the_node() {
    let node = Node::new();
    let runtime = node.runtime();
    let lease = Lease::start(&runtime, 12);
    drop(runtime);
    assert_eq!(node.engines().len(), 1);
    // Nobody calls the runtime now. The watchdog alone ends the machine.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !node.engines().is_empty() {
        assert!(Instant::now() < deadline, "the microVM outlived its lease");
        std::thread::sleep(Duration::from_millis(100));
    }
    let runtime = node.runtime();
    assert_eq!(lease.step(&runtime).unwrap(), LeaseProgress::Failed);
    assert_eq!(node.leftovers(), Vec::<String>::new());
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn a_killed_node_process_finds_its_microvm_again() {
    let node = Node::new();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "start_and_hang", "--ignored", "--nocapture"])
        .env("CNV_MICROVM_NODE", node.id.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lease = {
        use std::io::BufRead;
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        let line = output
            .lines()
            .map(|line| line.unwrap())
            .find_map(|line| line.strip_prefix("lease ").map(str::to_owned));
        serde_json::from_str::<EphemeralRequest>(&line.unwrap()).unwrap()
    };
    child.kill().unwrap();
    child.wait().unwrap();

    let runtime = node.runtime();
    let engines = node.engines();
    assert_eq!(engines.len(), 1);
    let mut lease = Lease {
        request: lease,
        began: runtime.clock_sample().unwrap(),
    };
    assert!(matches!(
        lease.step(&runtime).unwrap(),
        LeaseProgress::Ready { .. }
    ));
    assert_eq!(node.engines(), engines, "the same machine still runs");
    assert_eq!(run(&runtime, lease.id(), "cat note").stdout, "before\n");
    lease.give_back(&runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());
}

/// The process the test above kills. It does nothing on its own.
#[test]
#[ignore = "started by a_killed_node_process_finds_its_microvm_again"]
fn start_and_hang() {
    let Some(id) = std::env::var_os("CNV_MICROVM_NODE") else {
        return;
    };
    let node = std::mem::ManuallyDrop::new(Node::named(id.to_str().unwrap().parse().unwrap()));
    let runtime = node.runtime();
    let lease = Lease::start(&runtime, LEASE);
    run(&runtime, lease.id(), "echo before > note");
    println!("\nlease {}", serde_json::to_string(&lease.request).unwrap());
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn a_crashed_microvm_is_cleaned_up() {
    let node = Node::new();
    let runtime = node.runtime();
    // The hypervisor dies.
    let lease = Lease::start(&runtime, LEASE);
    let [engine] = node.engines()[..] else {
        panic!("one microVM runs");
    };
    assert!(
        Command::new("kill")
            .args(["-KILL", &engine.to_string()])
            .status()
            .unwrap()
            .success()
    );
    ends_as_failed(&lease, &runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());

    // The agent ends, so nothing in the guest can answer any more.
    let lease = Lease::start(&runtime, LEASE);
    assert!(attempt(&runtime, lease.id(), "kill -KILL $PPID; sleep 5").is_err());
    ends_as_failed(&lease, &runtime);
    assert_eq!(node.leftovers(), Vec::<String>::new());
}

fn ends_as_failed(lease: &Lease, runtime: &LinuxMicroVm) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match lease.step(runtime) {
            Ok(LeaseProgress::Failed) => return,
            result => assert!(Instant::now() < deadline, "still {result:?}"),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires root and KVM through tools/ci/microvm-fixture.sh"]
fn a_node_without_kvm_says_so_and_starts_nothing() {
    if std::env::var_os("CNV_MICROVM_NO_KVM").is_none() {
        let hidden = Command::new("unshare")
            .args([
                "--mount",
                "sh",
                "-ec",
                "mount --bind /dev/null /dev/kvm; exec \"$@\"",
                "sh",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_node_without_kvm_says_so_and_starts_nothing",
                "--ignored",
            ])
            .env("CNV_MICROVM_NO_KVM", "1")
            .status()
            .unwrap();
        assert!(hidden.success());
        return;
    }
    let node = Node::new();
    let runtime = node.runtime();
    assert!(matches!(
        runtime.probe(),
        Err(LeaseError::EngineUnavailable)
    ));
    let lease = Lease {
        request: request(Uuid::new_v4(), LEASE),
        began: runtime.clock_sample().unwrap(),
    };
    assert!(matches!(
        lease.step(&runtime),
        Err(LeaseError::EngineUnavailable)
    ));
    assert_eq!(node.leftovers(), Vec::<String>::new());
}
