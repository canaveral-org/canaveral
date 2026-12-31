//! Linux virtual machines, the second kind of execution on this host.
//!
//! A machine is supervised like a container: the same lease, network and
//! receipts. Only what runs differs. Its disk lives in the volume it names
//! and stays there when the machine ends.
use super::*;
use canaveral_domain::{OwnImageFormat, OwnImageSpec, VmBoot, VmSpec};
use canaveral_image_cache::{
    Limits, MediaKind, ProjectLimits,
    system::{
        ImageFiles, ImageProblem, ImageState,
        listed::listed,
        node::{NodeImages, Packing, Source, Sources, project_scope},
    },
};
use canaverald::compute::engine::Engine;
use canaverald::compute::linux_vm::{self, Guest, Hypervisor, Link, Machine, Refusal};

/// The images leave this much of the host's disk alone.
const IMAGES_KEEP_FREE: u64 = 2 << 30;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Settings {
    root: PathBuf,
    image_root: PathBuf,
    image_cache_bytes: u64,
    /// The folder for this release's QEMU, which need not be there yet.
    engine_root: PathBuf,
}

/// How to come by the QEMU in a folder.
pub(super) type GetEngine = fn(&Path) -> std::io::Result<Engine>;

/// What this host needs to run machines.
pub(super) struct Machines {
    hypervisor: Arc<Hypervisor>,
    images: NodeImages,
    own: OwnImages,
}

/// The images that projects added, by scope and image, as control sent them
/// with the work that uses them. The intents on disk keep them for the next
/// executor, and an image never changes, so one that stays here is no harm.
#[derive(Clone, Default)]
struct OwnImages(Arc<Mutex<BTreeMap<(Uuid, Uuid), Source>>>);

impl OwnImages {
    fn learn(&self, intent: &Intent) {
        let (Some((scope, image)), Some(own)) =
            (system_image(intent), intent.dispatch.own_image.as_deref())
        else {
            return;
        };
        let Some(source) = own_source(scope, own) else {
            tracing::warn!(condition = "host_executor_machine_image_unknown", %image,
                "this host cannot read where a system image comes from");
            return;
        };
        self.lock().insert((scope, image), source);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<(Uuid, Uuid), Source>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Sources for OwnImages {
    fn find(&self, scope: Uuid, image: Uuid) -> Option<Source> {
        listed()
            .iter()
            .find(|listed| listed.id == image)
            .map(|listed| listed.source())
            .or_else(|| self.lock().get(&(scope, image)).cloned())
    }
}

fn own_source(scope: Uuid, image: &OwnImageSpec) -> Option<Source> {
    Some(Source {
        project: Some(scope),
        url: image.source.clone(),
        checksum: image.checksum.parse().ok()?,
        size: image.download_bytes,
        packing: match image.format {
            OwnImageFormat::Raw => Packing::Plain,
            OwnImageFormat::Qcow2 => Packing::Qcow2,
        },
        media: MediaKind::RawDisk,
    })
}

impl Settings {
    pub(super) fn open(
        &self,
        installation: Uuid,
        cgroups: &Path,
        io: &tokio::runtime::Handle,
        engine: GetEngine,
    ) -> Result<Machines, Failure> {
        // Most hosts for containers stay like this, so it is no error.
        if !engine::has_kvm() {
            return Err(local("host_executor_without_kvm"));
        }
        let unavailable = |step: &'static str| {
            move |error: &dyn std::fmt::Display| {
                tracing::error!(condition = UNAVAILABLE, step, %error,
                    "this host cannot run virtual machines");
                local(UNAVAILABLE)
            }
        };
        let engine = self
            .engine(engine)
            .map_err(|error| unavailable("QEMU")(&error))?;
        private_file::private_state_dir(&self.root)
            .map_err(|error| unavailable("state folder")(&error))?;
        let subtree = cgroups.join("vm");
        match fs::create_dir(&subtree) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(unavailable("control group")(&error));
            }
            _ => {}
        }
        let hypervisor = Hypervisor::open(linux_vm::Settings {
            installation,
            root: self.root.clone(),
            qemu: engine.program().0,
            bundle: Some(engine.directory.clone()),
            firmware_code: engine.firmware_code(),
            firmware_variables: engine.firmware_variables(),
            helper: helper().map_err(|error| unavailable("helper")(&error))?,
            cgroup: subtree,
        })
        .map_err(|error| unavailable("hypervisor")(&error))?;
        let own = OwnImages::default();
        let images = NodeImages::open(
            &self.image_root,
            Limits {
                total_bytes: self.image_cache_bytes,
                // The listed images count as those of one project.
                per_project: ProjectLimits {
                    total_bytes: self.image_cache_bytes,
                    ..ProjectLimits::default()
                },
                ..Limits::default()
            },
            IMAGES_KEEP_FREE,
            own.clone(),
            io.clone(),
        )
        .map_err(|error| unavailable("images")(&error))?;
        // This only clears away sets that nothing uses any more.
        if let Err(error) = engine.use_now() {
            tracing::warn!(%error, "an older QEMU could not be removed");
        }
        Ok(Machines {
            hypervisor,
            images,
            own,
        })
    }

    fn engine(
        &self,
        get: impl FnOnce(&Path) -> std::io::Result<Engine>,
    ) -> std::io::Result<Engine> {
        private_file::private_state_dir(&self.engine_root)?;
        get(&self.engine_root)
    }
}

/// Tries again until `open` succeeds. What was missing can come after the
/// executor started, such as KVM itself or a connection to download QEMU, and
/// a restart would leave the containers alone for a while.
pub(super) async fn until_open(open: impl Fn() -> Result<(), Failure> + Send + Sync + 'static) {
    const LONGEST: Duration = Duration::from_secs(300);
    let open = Arc::new(open);
    let mut pause = Duration::from_secs(5);
    loop {
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(LONGEST);
        let open = open.clone();
        let (done, opened) = tokio::sync::oneshot::channel();
        // An executor that ends would wait for a blocking task of its runtime.
        std::thread::spawn(move || {
            let _ = done.send(open());
        });
        if matches!(opened.await, Ok(Ok(()))) {
            tracing::info!("this host can run virtual machines now");
            return;
        }
    }
}

/// The program that watches over a machine's deadline: this one.
fn helper() -> std::io::Result<PathBuf> {
    // A test binary cannot take the part of the daemon.
    #[cfg(all(test, feature = "native-host-fixture"))]
    if let Some(helper) = std::env::var_os("CNV_QEMU_HELPER") {
        return Ok(helper.into());
    }
    std::env::current_exe()
}

const UNAVAILABLE: &str = "host_executor_machines_unavailable";

impl Machines {
    /// Ends an execution that may still run. `recovering` gives a guest that
    /// an earlier executor left the rest of its time to shut down.
    pub(super) fn end(&self, execution: Uuid, recovering: bool) -> Result<(), Failure> {
        self.hypervisor.end(execution, recovering).map_err(|error| {
            tracing::warn!(condition = "host_executor_stop_unconfirmed", %execution, %error,
                    "a virtual machine did not confirm its stop");
            local("host_executor_stop_unconfirmed")
        })
    }

    pub(super) fn remove(&self, execution: Uuid) -> Result<(), Failure> {
        self.end(execution, false)?;
        self.hypervisor.remove(execution).map_err(|error| {
            tracing::warn!(condition = "host_executor_destroy_unconfirmed", %execution, %error,
                "a virtual machine could not be removed");
            local("host_executor_destroy_unconfirmed")
        })
    }

    /// One look at an image, which also starts getting it.
    fn image_ready(&self, scope: Uuid, image: Uuid) -> Result<bool, Failure> {
        match self.images.prepare(scope, image, MediaKind::RawDisk) {
            ImageState::Ready => Ok(true),
            ImageState::Failed(problem) => {
                let condition = image_condition(problem);
                tracing::warn!(condition, %image, %problem, "the system image is not available");
                Err(local(condition))
            }
            _ => Ok(false),
        }
    }

    /// An executor that stopped during the copy still holds the image.
    pub(super) fn let_go(&self, intent: &Intent) {
        self.own.learn(intent);
        if let Some((scope, image)) = system_image(intent) {
            self.let_go_of(scope, image, intent.generation);
        }
    }

    fn let_go_of(&self, scope: Uuid, image: Uuid, user: Uuid) {
        if let Err(problem) = self.images.release(scope, image, user) {
            tracing::debug!(%image, %problem, "the system image stays held");
        }
    }

    /// Makes the disk on the first start and lets it grow with its volume.
    /// `user` holds the image while it is copied. Says no when the image has
    /// to be fetched again first.
    fn provision(
        &self,
        machine: &Machine,
        scope: Uuid,
        image: Uuid,
        user: Uuid,
    ) -> Result<bool, Failure> {
        const TOO_SMALL: &str = "host_executor_machine_disk_too_small";
        let mut refusal = None;
        let mut gone = false;
        let bytes = machine.disk_bytes().map_err(disk_unavailable)?;
        if bytes == 0 {
            return Err(local(TOO_SMALL));
        }
        let result = machine.provision(bytes, || {
            let opened = self
                .images
                .open(scope, image, MediaKind::RawDisk, user)
                .map_err(|problem| {
                    // Another image may have taken its room since.
                    gone = matches!(problem, ImageProblem::NotReady);
                    refusal = Some(image_condition(problem));
                    std::io::Error::other(problem.to_string())
                })?;
            if opened.size > bytes {
                refusal = Some(TOO_SMALL);
                return Err(std::io::ErrorKind::StorageFull.into());
            }
            Ok(opened.file)
        });
        self.let_go_of(scope, image, user);
        match (result, refusal) {
            (Ok(()), _) => Ok(true),
            _ if gone => Ok(false),
            (Err(_), Some(condition)) => Err(local(condition)),
            (Err(error), None) => Err(disk_unavailable(error)),
        }
    }
}

/// The image a machine starts from, after the scope of its project.
fn system_image(intent: &Intent) -> Option<(Uuid, Uuid)> {
    let project = intent.dispatch.work.object.collection.project()?;
    let scope = project_scope(project.organisation_id, project.project_id);
    match &intent.dispatch.spec.workload {
        PermanentConfig::Vm(VmSpec {
            boot: VmBoot::Linux { image },
            ..
        }) => Some((scope, image.id)),
        _ => None,
    }
}

fn disk_unavailable(error: std::io::Error) -> Failure {
    let condition = "host_executor_machine_disk_unavailable";
    tracing::warn!(condition, %error, "the disk of a virtual machine could not be prepared");
    local(condition)
}

fn image_condition(problem: ImageProblem) -> &'static str {
    match problem {
        ImageProblem::Unknown | ImageProblem::WrongKind => "host_executor_machine_image_unknown",
        ImageProblem::Unusable(_) => "host_executor_machine_image_unusable",
        _ => "host_executor_machine_image_unavailable",
    }
}

/// A name the guest can use for itself. Any other keeps a plain one.
fn host_name(name: &str) -> String {
    let name: String = name
        .to_lowercase()
        .chars()
        .map(|letter| match letter {
            'a'..='z' | '0'..='9' => letter,
            _ => '-',
        })
        .take(63)
        .collect();
    match name.trim_matches('-') {
        "" => "machine".into(),
        name => name.into(),
    }
}

impl Host {
    /// Gets the image and makes the disk of a machine. Both can take longer
    /// than a lease, so this comes before the request for one. The volume
    /// belongs to this work until control has its receipt.
    pub(super) fn machine(
        &self,
        intent: &Intent,
        assignment: network::AssignmentId,
    ) -> Result<Option<Machine>, Failure> {
        let PermanentConfig::Vm(spec) = &intent.dispatch.spec.workload else {
            return Ok(None);
        };
        let machines = self
            .machines
            .get()
            .ok_or_else(|| local("host_executor_workload_unsupported"))?;
        let (scope, image) =
            system_image(intent).ok_or_else(|| local("host_executor_workload_unsupported"))?;
        machines.own.learn(intent);
        let [volume] = spec.volumes.as_slice() else {
            return Err(local("host_executor_workload_unsupported"));
        };
        let directory = self
            .writers
            .as_ref()
            .ok_or(ErrorCode::VolumeNotReady)
            .and_then(|writers| writers.machine_folder(intent.dispatch.work, volume.id))
            .map_err(Failure::Api)?;
        let machine = machines.hypervisor.machine(directory);
        let mut fence_read = std::time::Instant::now();
        loop {
            while !machine.has_disk() && !machines.image_ready(scope, image)? {
                if fence_read.elapsed() >= Duration::from_secs(10) {
                    fence_read = std::time::Instant::now();
                    // Without an answer the download goes on.
                    let _ = self.refresh_floor(vec![intent.generation]);
                    if self
                        .networks()?
                        .floors
                        .fenced_assignments
                        .contains(&assignment)
                    {
                        return Err(local("host_executor_assignment_fenced"));
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            if machines.provision(&machine, scope, image, intent.generation)? {
                break;
            }
        }
        Ok(Some(machine))
    }

    /// Writes what the guest has to know about its network and prepares it
    /// for its start.
    pub(super) fn prepare_machine(
        &self,
        machine: &Machine,
        intent: &Intent,
        private: &Path,
        handle: network::AttachmentHandle,
        namespace: &network::NetNamespace,
    ) -> Result<(), Failure> {
        let PermanentConfig::Vm(spec) = &intent.dispatch.spec.workload else {
            return Err(local("host_executor_workload_unsupported"));
        };
        let link = self
            .networks()?
            .controller
            .link_guest(handle, namespace)
            .map_err(engine_unavailable)?;
        let guest = Guest {
            id: intent.dispatch.work.object.id,
            host_name: host_name(&intent.dispatch.spec.name),
            mac: link.mac,
            address: link.address,
            prefix: link.prefix,
            gateway: link.gateway,
            routes: link.routes,
            search: network::PROJECT_ZONE.into(),
        };
        let link = Link {
            namespace: private.join("netns"),
            tap: link.tap,
        };
        machine
            .prepare(intent.generation, spec, guest, link, |settings| {
                let file = private.join("settings.img");
                private_file::write_durable(&file, settings, false)?;
                // The hypervisor takes only a disk that nobody writes to.
                fs::set_permissions(&file, fs::Permissions::from_mode(0o400))?;
                Ok(file)
            })
            .map_err(|refusal| match refusal {
                Refusal::Unsupported => local("host_executor_workload_unsupported"),
                Refusal::Guest(error) => engine_unavailable(error),
                Refusal::Driver(error) => {
                    let condition = "host_executor_machine_refused";
                    tracing::warn!(condition, execution = %intent.generation, %error,
                        "this host refused a virtual machine");
                    local(condition)
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_host_that_could_not_run_machines_tries_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let started = tokio::time::Instant::now();
        let seen = tries.clone();
        until_open(move || match seen.fetch_add(1, Ordering::Relaxed) {
            0..=9 => Err(local(UNAVAILABLE)),
            _ => Ok(()),
        })
        .await;
        assert_eq!(tries.load(Ordering::Relaxed), 11);
        // 5, 10, 20, 40, 80 and 160 seconds, then every five minutes.
        assert_eq!(started.elapsed().as_secs(), 315 + 5 * 300);
    }

    fn vm(organisation: u128, project: u128, image: Uuid, own_image: OwnImageSpec) -> Intent {
        let (subject, mut dispatch) = crate::node_enrolment::executor::tests::fixture();
        dispatch.work.object.collection = Collection::Permanent {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(organisation),
                project_id: Uuid::from_u128(project),
            },
            resource_kind: PermanentKind::Vm,
        };
        dispatch.spec.workload = PermanentConfig::Vm(VmSpec {
            architecture: "aarch64".into(),
            resources: Default::default(),
            boot: VmBoot::Linux {
                image: canaveral_domain::ImageRef { id: image },
            },
            volumes: vec![],
            secrets: vec![],
            stopped: false,
            ssh_keys: vec![],
        });
        dispatch.own_image = Some(Box::new(own_image));
        Intent {
            installation: subject.installation_id,
            generation: Uuid::from_u128(4),
            dispatch,
            requires: BTreeSet::new(),
        }
    }

    #[test]
    fn an_own_image_is_known_only_to_the_project_that_added_it() {
        let own = OwnImages::default();
        let image = Uuid::from_u128(3);
        let spec = |byte: &str, format| OwnImageSpec {
            name: "Our base".into(),
            architecture: "aarch64".into(),
            source: format!("https://images.example.com/{byte}"),
            checksum: format!("sha256:{}", byte.repeat(32)),
            download_bytes: Some(4096),
            format,
        };
        // The second organisation uses the same IDs, the third project not.
        let machines = [
            vm(1, 7, image, spec("aa", OwnImageFormat::Raw)),
            vm(2, 7, image, spec("bb", OwnImageFormat::Qcow2)),
        ];
        // What an executor finds after a restart was written as JSON.
        for machine in &machines {
            let kept = serde_json::to_vec(machine).unwrap();
            own.learn(&serde_json::from_slice(&kept).unwrap());
        }
        for (machine, packing) in machines.iter().zip([Packing::Plain, Packing::Qcow2]) {
            let (scope, image) = system_image(machine).unwrap();
            let sent = machine.dispatch.own_image.as_deref().unwrap();
            assert_eq!(
                own.find(scope, image),
                Some(Source {
                    project: Some(scope),
                    url: sent.source.clone(),
                    checksum: sent.checksum.parse().unwrap(),
                    size: Some(4096),
                    packing,
                    media: MediaKind::RawDisk,
                })
            );
        }
        let other = vm(1, 8, image, spec("cc", OwnImageFormat::Raw));
        assert_eq!(own.find(system_image(&other).unwrap().0, image), None);

        // A listed image stays the listed one, whatever a project says.
        let listed = &listed()[0];
        let shadow = vm(1, 7, listed.id, spec("aa", OwnImageFormat::Raw));
        own.learn(&shadow);
        let (scope, _) = system_image(&shadow).unwrap();
        assert_eq!(own.find(scope, listed.id), Some(listed.source()));

        let mut unreadable = spec("aa", OwnImageFormat::Raw);
        unreadable.checksum = "latest".into();
        assert_eq!(own_source(scope, &unreadable), None);
    }

    #[test]
    fn a_guest_gets_a_host_name_that_is_valid() {
        for (name, expected) in [
            ("build", "build"),
            ("Build Server 2", "build-server-2"),
            ("-edge.", "edge"),
            ("日本", "machine"),
        ] {
            assert_eq!(host_name(name), expected);
        }
        assert_eq!(host_name(&"a".repeat(80)).len(), 63);
    }
}
