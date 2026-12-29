//! A Linux VM in the real executor: its disk, its network and its way back
//! after the executor is gone.
use super::*;
use canaveral_domain::VolumeCopy;
use canaveral_image_cache::{
    system::{
        listed::{listed, Listed},
        node::{NodeImages, Source, Sources},
        ImageFiles, ImageState,
    },
    Limits, MediaKind,
};
use canaverald::compute::engine::{self, Engine};
use std::process::Command as Tool;

pub(super) const DISK_BYTES: u64 = 5 << 30;
const CACHE_BYTES: u64 = 8 << 30;
const MEMORY: u64 = 1 << 30;
/// Room for the machine, also after it gets more memory, and the server.
pub(super) const BUDGET: Resources = Resources {
    cpu_millicores: 4000,
    memory_bytes: 4 << 30,
    disk_bytes: 1 << 30,
    gpu_memory_bytes: 0,
};

/// Kept between runs, because the test itself has no way out.
fn image_root() -> PathBuf {
    std::env::var_os("CNV_VM_IMAGES")
        .expect("the VM case requires CNV_VM_IMAGES")
        .into()
}

fn system() -> &'static Listed {
    listed()
        .iter()
        .find(|image| {
            image.version == "24.04"
                && image.architecture == std::env::consts::ARCH
                && !image.superseded
        })
        .unwrap()
}

struct Only;

impl Sources for Only {
    fn find(&self, _: Uuid, image: Uuid) -> Option<Source> {
        (image == system().id).then(|| system().source())
    }
}

/// Kept between runs as well. Only the first run downloads it.
fn engine() -> Engine {
    let root = std::env::var_os("CNV_VM_ENGINE").expect("the VM case requires CNV_VM_ENGINE");
    engine::install(Path::new(&root)).unwrap()
}

/// Run this first, in a network namespace that reaches the publishers.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads QEMU to CNV_VM_ENGINE and the listed Ubuntu image to CNV_VM_IMAGES"]
async fn the_engine_and_the_system_image_are_on_this_host() {
    let engine = tokio::task::spawn_blocking(engine).await.unwrap();
    println!("the engine is {}", engine.directory.display());
    let images = NodeImages::open(
        &image_root(),
        Limits {
            total_bytes: CACHE_BYTES,
            ..Limits::default()
        },
        2 << 30,
        Only,
        tokio::runtime::Handle::current(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(1800), async {
        loop {
            match images.prepare(Uuid::new_v4(), system().id, MediaKind::RawDisk) {
                ImageState::Ready => break,
                ImageState::Failed(problem) => panic!("{problem}"),
                _ => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    })
    .await
    .expect("the image did not arrive");
}

/// What the driver keeps of the machines of the case in `local`. The path of
/// a socket may have 107 characters, and the case's own folder is deep.
fn machines(local: &Path) -> PathBuf {
    let case = local.file_name().unwrap().to_str().unwrap();
    Path::new("/var/lib").join(case.replace("run-", "cnv-vm-"))
}

/// Gone with the case, also after a failure.
struct Machines(PathBuf);

impl Drop for Machines {
    fn drop(&mut self) {
        // A guest that runs on holds the mounts of the case for 90 seconds.
        let _ = Tool::new("pkill")
            .args(["-KILL", "-f", "--"])
            .arg(&self.0)
            .status();
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The part of the executor's settings that makes it a host for VMs. It
/// cannot be one before the case takes a file away.
pub(super) fn settings(private: &Path) -> serde_json::Value {
    std::fs::write(machines(private), "in the way").unwrap();
    let engine = engine();
    serde_json::json!({
        "root": machines(private),
        "imageRoot": image_root(),
        "imageCacheBytes": CACHE_BYTES,
        "qemu": tool(engine.program().0),
        "bundle": engine.directory,
        "firmwareCode": engine.firmware_code(),
        "firmwareVariables": engine.firmware_variables(),
    })
}

pub(super) struct Case<'a> {
    pub store: Arc<SqliteStore>,
    pub operator: Actor,
    pub controller: NodeActor,
    pub root: &'a Path,
    pub local: &'a Path,
    pub daemon: &'a Path,
    pub socket: &'a Path,
    pub project: ProjectScope,
    pub server: Object,
    pub subject: SubjectId,
    pub state: &'a MemberState,
    pub key: &'a KeyPair,
    pub probe: mesh::Probe,
    pub planner: &'a mut crate::remote_placement::PlacementReconciler,
    pub imports: &'a crate::remote_placement::ImageResolver,
    pub ca: Vec<u8>,
    pub member: placement::Member,
    pub relay: Arc<canaverald::client_stream::Relay>,
    pub reported: bool,
}

/// The guest, seen from the namespace of the server in the same project.
struct Guest {
    peer: PathBuf,
    address: String,
    key: PathBuf,
}

fn output(command: &mut Tool) -> Option<String> {
    let output = command.stdin(std::process::Stdio::null()).output().unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
}

impl Guest {
    /// A guest that ends during the call never closes the connection, so a
    /// silent one is given up: the daemon of the test waits for this call.
    fn ssh(&self, command: &str) -> Option<String> {
        output(
            Tool::new("nsenter")
                .arg(format!("--net={}", self.peer.display()))
                .args([
                    "timeout",
                    "120",
                    "ssh",
                    "-q",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=10",
                ])
                .args(["-o", "ServerAliveInterval=3", "-o", "ServerAliveCountMax=3"])
                .args(["-o", "StrictHostKeyChecking=no"])
                .args(["-o", "UserKnownHostsFile=/dev/null", "-i"])
                .arg(&self.key)
                .args([&format!("ubuntu@{}", self.address), command]),
        )
    }

    fn say(&self, command: &str) -> String {
        self.ssh(command)
            .unwrap_or_else(|| panic!("the guest refused {command}"))
    }

    /// What the server gets for a name, with the settings of its container.
    fn peer_finds(&self, name: &str) -> Option<String> {
        output(
            Tool::new("nsenter")
                .arg(format!("--net={}", self.peer.display()))
                .args(["unshare", "--mount", "sh", "-c"])
                .arg("mount --bind \"$1\" /etc/resolv.conf && getent hosts \"$2\"")
                .arg("look-up")
                .args([self.peer.with_file_name("resolv.conf").as_os_str()])
                .arg(name),
        )
    }
}

/// What the host's own files and processes show.
#[derive(Clone)]
struct Seen(PathBuf);

impl Seen {
    /// The guest that answers over the project's network.
    fn guest(&self) -> Option<Guest> {
        let mut found = (None, None);
        for entry in std::fs::read_dir(self.0.join("queue")).ok()?.flatten() {
            let namespace = entry.path().join("netns");
            if !namespace.exists() {
                continue;
            }
            let link = output(
                Tool::new("nsenter")
                    .arg(format!("--net={}", namespace.display()))
                    .args(["nft", "list", "table", "netdev", "guest"])
                    .stderr(std::process::Stdio::null()),
            );
            match link {
                Some(rules) => {
                    found.1 = rules
                        .split_once("ip saddr ")
                        .and_then(|(_, rest)| rest.split_whitespace().next())
                        .map(str::to_owned);
                }
                None => found.0 = Some(namespace),
            }
        }
        let guest = Guest {
            peer: found.0?,
            address: found.1?,
            key: self.0.join("key"),
        };
        guest.ssh("true").map(|_| guest)
    }

    /// Why a wait took too long, for the log of the failed test.
    fn explain(&self) {
        let look = "df -h .; ls -ln queue/* $MACHINES; pgrep -fa -- $MACHINES | cut -c1-300; \
             for link in queue/*/netns; do nsenter --net=$link ip -br address; done; \
             find $MACHINES -type f -name '*.log' -exec tail -c 3000 {} +";
        let _ = Tool::new("sh")
            .args(["-c", look])
            .env("MACHINES", machines(&self.0))
            .current_dir(&self.0)
            .status();
    }

    fn machines(&self) -> usize {
        Tool::new("pgrep")
            .args(["-fc", "--"])
            .arg(machines(&self.0))
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok()?.trim().parse().ok())
            .unwrap()
    }
}

impl Case<'_> {
    async fn propose(&self, mutation: Mutation) {
        let result = self.try_propose(mutation).await;
        assert!(
            matches!(result, Outcome::V1(Applied::Resource(_))),
            "{result:?}"
        );
    }

    async fn try_propose(&self, mutation: Mutation) -> Outcome {
        let operation = Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
        };
        let if_match = match &mutation {
            Mutation::EditPermanent { object, .. } | Mutation::DeletePermanent { object } => {
                Some(self.version(*object).await)
            }
            _ => None,
        };
        self.store
            .propose(Command::V2(CommandV2 {
                actor: self.operator,
                at: now(),
                operation: Some(operation),
                if_match,
                mutation,
            }))
            .await
            .unwrap()
    }

    async fn read(&self, actor: Actor, kind: QueryKind) -> View {
        let query = Query {
            actor,
            at: now(),
            kind,
        };
        self.store.read(query).await.unwrap().unwrap().value
    }

    async fn version(&self, object: Object) -> Version {
        match self
            .read(self.operator, QueryKind::Get(Subject::Object(object)))
            .await
        {
            View::Resource(resource) => resource.version(),
            other => panic!("{other:?}"),
        }
    }

    fn change(vm: Object, change: serde_json::Value) -> Mutation {
        Mutation::EditPermanent {
            object: vm,
            patch: serde_json::json!({"workload": {"config": change}}),
            manager: PermanentManager::Direct,
        }
    }

    /// Lets the host and control work until `done` has an answer.
    async fn until<T>(
        &mut self,
        what: &str,
        seconds: u64,
        mut done: impl FnMut() -> Option<T>,
    ) -> T {
        let client = executor::socket_fixture(self.socket.to_owned());
        let started = std::time::Instant::now();
        let mut seen = String::new();
        loop {
            if !self.reported {
                let inventory = canaverald::inventory(self.daemon, true).await.unwrap();
                let mut expected = all_features();
                let in_the_way = machines(self.local);
                if in_the_way.is_file() {
                    // The executor is there, and says it runs no machines.
                    if !inventory.features.is_empty() {
                        assert_eq!(inventory.features, expected);
                        std::fs::remove_file(in_the_way).unwrap();
                    }
                } else if inventory
                    .features
                    .contains(canaveral_domain::LINUX_VM_FEATURE)
                {
                    expected.insert(canaveral_domain::LINUX_VM_FEATURE.into());
                    assert_eq!(inventory.features, expected);
                    propose(
                        self.store.as_ref(),
                        None,
                        Actor::Node(self.subject.actor()),
                        Mutation::ReportInventory {
                            node_id: self.subject.node_id,
                            incarnation: self.subject.incarnation,
                            inventory,
                        },
                        None,
                    )
                    .await
                    .unwrap();
                    self.reported = true;
                }
            }
            let (state, key) = (self.state, self.key);
            let pass = self
                .member
                .pass(&self.probe, Some(client.as_ref()), &mut |request, probe| {
                    contact_placement(state, key, request, probe)
                })
                .await;
            let passed = pass.is_ok();
            let shown = format!("{pass:?}");
            if shown != seen {
                println!("{what}: the daemon's pass now gives {shown}");
                seen = shown;
            }
            self.planner
                .step(&self.store, true, Some(self.imports), None)
                .await
                .unwrap();
            if let Some(answer) = tokio::task::block_in_place(&mut done) {
                println!("{what}: {:.1} s", started.elapsed().as_secs_f64());
                return answer;
            }
            if started.elapsed().as_secs() >= seconds {
                Seen(self.local.to_owned()).explain();
                println!("the last pass of the daemon: {pass:?}");
                self.explain_control(client.as_ref()).await;
                panic!("timed out: {what}");
            }
            tokio::time::sleep(self.member.next_pause(passed)).await;
        }
    }

    /// One second of ordinary work, for what only control can tell.
    async fn work_on(&mut self) {
        let started = std::time::Instant::now();
        self.until("a second passed", 30, || {
            (started.elapsed().as_secs() >= 1).then_some(())
        })
        .await;
    }

    /// What the executor and control say of each execution, and what it can
    /// look up.
    async fn explain_control(&self, client: &dyn Executor) {
        for entry in std::fs::read_dir(self.local.join("queue")).unwrap() {
            let path = entry.unwrap().path();
            if path.to_string_lossy().ends_with("-intent.json") {
                let intent: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                let dispatch: RemoteDispatch =
                    serde_json::from_value(intent["dispatch"].clone()).unwrap();
                let work = dispatch.work;
                println!("{work:?}: {:?}", client.observe(&dispatch).await);
                let node = Actor::Node(self.subject.actor());
                for (actor, kind) in [
                    (node, QueryKind::ProjectEndpoints { consumer: work }),
                    (
                        Actor::Node(self.controller),
                        QueryKind::PermanentExecution {
                            object: work.object,
                            replica: work.replica,
                        },
                    ),
                ] {
                    let at = now();
                    let answer = self.store.read(Query { actor, at, kind }).await.unwrap();
                    println!("{:?}", answer.map(|reply| reply.value));
                }
            }
            for name in ["lasting", "hello"] {
                let name = format!("{name}.{}", canaveral_network::PROJECT_ZONE);
                let watch = DnsWatch::start(self.root, &path, &name, "lookup", "watch", 2, None);
                if watch.is_some() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    async fn disk(&self, volume: Object) -> VolumeCopy {
        let view = self
            .read(
                Actor::Node(self.controller),
                QueryKind::VolumeCopy { object: volume },
            )
            .await;
        let View::VolumeCopy {
            copy: Some(copy),
            volume,
        } = view
        else {
            panic!("the disk is gone")
        };
        // It fills its volume from the start, which is no warning.
        assert!(!volume.conditions.contains(&VolumeCondition::NearlyFull));
        assert_eq!(volume.usage, None);
        *copy
    }

    /// A person's way in, through control and the host's own connection.
    async fn enter(&self, vm: Object) {
        use canaverald::client_stream::Offer;
        use tokio::io::AsyncReadExt;
        for (door, greeting) in [(VmDoor::Screen, "RFB 003.008\n"), (VmDoor::Ssh, "SSH-2.0-")] {
            let View::ClientTarget(target) = self
                .read(self.operator, QueryKind::VmTarget { object: vm, door })
                .await
            else {
                panic!("a client target")
            };
            let [work] = target.copies[..] else {
                panic!("the running VM is not offered: {target:?}")
            };
            let offer = Offer {
                work,
                door: target.door,
            };
            let mut tunnel = self.relay.open(offer).await.unwrap();
            let mut heard = vec![0; greeting.len()];
            tokio::time::timeout(Duration::from_secs(10), tunnel.read_exact(&mut heard))
                .await
                .expect("the machine said nothing")
                .unwrap();
            assert_eq!(heard, greeting.as_bytes());
            println!("a person entered the VM: {door:?}");
        }
    }

    pub(super) async fn run(mut self) {
        let _machines = Machines(machines(self.local));
        let key = self.local.join("key");
        assert!(Tool::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        let public = std::fs::read_to_string(key.with_extension("pub")).unwrap();
        let volume = volume_object(self.project, Uuid::new_v4());
        let vm = Object {
            collection: Collection::Permanent {
                project: self.project,
                resource_kind: PermanentKind::Vm,
            },
            id: Uuid::new_v4(),
        };
        self.propose(Mutation::CreateVolume {
            manager: Default::default(),
            object: volume,
            spec: VolumeSpec {
                name: "disk".into(),
                size_bytes: DISK_BYTES,
                placement: VolumePlacement::Local {
                    node_id: self.subject.node_id,
                },
            },
            snapshot_id: None,
        })
        .await;
        self.propose(Mutation::CreatePermanent {
            object: vm,
            manager: PermanentManager::Direct,
            spec: Box::new(PermanentSpec {
                schema_version: 1,
                name: "lasting".into(),
                workload: PermanentConfig::Vm(VmSpec {
                    architecture: std::env::consts::ARCH.into(),
                    resources: Resources {
                        cpu_millicores: 2000,
                        memory_bytes: MEMORY,
                        disk_bytes: 0,
                        gpu_memory_bytes: 0,
                    },
                    boot: VmBoot::Linux {
                        image: ImageRef { id: system().id },
                    },
                    volumes: vec![VolumeRef { id: volume.id }],
                    secrets: Vec::new(),
                    stopped: false,
                    ssh_keys: vec![public.trim().into()],
                }),
            }),
        })
        .await;

        // The first executor is a process of its own, which gets killed.
        let mut first = executor_process(self.local, Some(self.socket));
        let seen = Seen(self.local.to_owned());
        let guest = self
            .until("a new VM answers over SSH", 300, || seen.guest())
            .await;
        assert_eq!(guest.say("hostname"), "lasting");
        // The server finds the VM by its name, once the host has reported it.
        let found = self
            .until("the VM has a name in its project", 120, || {
                guest.peer_finds("lasting")
            })
            .await;
        assert_eq!(
            found.split_whitespace().next(),
            Some(guest.address.as_str())
        );
        // The server answers one request and then rests for 15 seconds.
        let fetch = format!(
            "curl -fsS --retry 30 --retry-delay 1 --retry-all-errors --max-time 60 \
             http://hello.{}/",
            canaveral_network::PROJECT_ZONE
        );
        assert_eq!(guest.say(&fetch), "hello-canaveral");
        let boot = "cat /proc/sys/kernel/random/boot_id";
        let identity = "cat /etc/machine-id /etc/ssh/ssh_host_ed25519_key.pub";
        let (first_boot, who) = (guest.say(boot), guest.say(identity));
        guest.say("echo kept > note && sync");
        self.enter(vm).await;

        first.0.kill().unwrap();
        first.0.wait().unwrap();
        // The daemon asks for its work while nobody answers.
        let gone = std::time::Instant::now();
        self.until("the executor is away", 30, || {
            (gone.elapsed().as_secs() >= 8).then_some(())
        })
        .await;
        let control = Arc::new(executor::FixtureControl::default());
        let finish = FinishWorker(control.clone());
        let worker = {
            let (local, daemon) = (self.local.to_owned(), self.daemon.to_owned());
            let (socket, ca) = (self.socket.to_owned(), self.ca.clone());
            tokio::task::spawn_blocking(move || {
                executor::Worker::run_fixture(
                    daemon,
                    local.join("queue"),
                    local.join("host-worker.json"),
                    Some(socket),
                    ca,
                    control,
                )
            })
        };
        let next_boot = |last: String| {
            let seen = seen.clone();
            move || {
                let guest = seen.guest()?;
                let now = guest.ssh(boot)?;
                (now != last).then_some((guest, now))
            }
        };
        // Nobody asked for this start.
        let (guest, second_boot) = self
            .until("the VM is back after a crash", 300, next_boot(first_boot))
            .await;
        assert_eq!(guest.say("cat note"), "kept");
        assert_eq!(guest.say(identity), who);
        let clean = "journalctl -q -b -1 -o cat | grep -c 'Reached target .*Power'";
        assert_eq!(guest.say(clean), "1", "the guest lost its power");

        self.propose(Self::change(vm, serde_json::json!({"stopped": true})))
            .await;
        self.until("the VM is off", 200, || {
            (seen.machines() == 0).then_some(())
        })
        .await;
        for _ in 0..60 {
            if self.disk(volume).await.attachment.is_none() {
                break;
            }
            self.work_on().await;
        }
        assert!(self.disk(volume).await.attachment.is_none());

        let more = serde_json::json!({
            "stopped": false, "resources": {"memoryBytes": 2 * MEMORY},
        });
        // Other settings wait until the host has confirmed the end.
        let asked = std::time::Instant::now();
        loop {
            let result = self.try_propose(Self::change(vm, more.clone())).await;
            if matches!(result, Outcome::V1(Applied::Resource(_))) {
                break;
            }
            assert!(
                matches!(
                    result,
                    Outcome::V1(Applied::Rejected(ErrorCode::PermanentBusy))
                ) && asked.elapsed().as_secs() < 60,
                "{result:?}"
            );
            self.work_on().await;
        }
        let (guest, _) = self
            .until("the VM is on again", 300, next_boot(second_boot))
            .await;
        assert_eq!(guest.say("cat note"), "kept");
        assert_eq!(guest.say(clean), "1", "the guest lost its power");
        let memory = "awk '/MemTotal/ {print int($2 / 1024)}' /proc/meminfo";
        assert!(guest.say(memory).parse::<u64>().unwrap() > 1500);

        for object in [vm, self.server] {
            self.propose(Mutation::DeletePermanent { object }).await;
        }
        let (root, project) = (self.root.to_owned(), self.project);
        self.until("everything is off", 200, || {
            (seen.machines() == 0 && owned_tasks(&root, project).lines().count() <= 1).then_some(())
        })
        .await;
        // The disk stays until somebody deletes it.
        assert!(self.disk(volume).await.provisioned);
        drop(finish);
        tokio::time::timeout(Duration::from_secs(15), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
}
