//! Linux virtual machines, the second kind of execution on this host.
//!
//! A machine is supervised like a container: the same lease, network and
//! receipts. Only what runs differs. Its disk lives in the volume it names
//! and stays there when the machine ends.
use super::*;
use canaveral_domain::{OwnImageFormat, OwnImageSpec, VmBoot, VmSpec};
use canaveral_image_cache::{
    system::{
        listed::listed,
        node::{NodeImages, Packing, Source, Sources},
        ImageFiles, ImageProblem, ImageState,
    },
    Limits, MediaKind, ProjectLimits,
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

/// The images that projects added, by project and image, as control sent them
/// with the work that uses them. The intents on disk keep them for the next
/// executor, and an image never changes, so one that stays here is no harm.
#[derive(Clone, Default)]
struct OwnImages(Arc<Mutex<BTreeMap<(Uuid, Uuid), Source>>>);

impl OwnImages {
    fn learn(&self, intent: &Intent) {
        let project = intent.dispatch.work.object.collection.project();
        let (Some(project), Some(image), Some(own)) = (
            project,
            system_image(intent),
            intent.dispatch.own_image.as_deref(),
        ) else {
            return;
        };
        let Some(source) = own_source(project.project_id, own) else {
            tracing::warn!(condition = "host_executor_machine_image_unknown", %image,
                "this host cannot read where a system image comes from");
            return;
        };
        self.lock().insert((project.project_id, image), source);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<(Uuid, Uuid), Source>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Sources for OwnImages {
    fn find(&self, project: Uuid, image: Uuid) -> Option<Source> {
        listed()
            .iter()
            .find(|listed| listed.id == image)
            .map(|listed| listed.source())
            .or_else(|| self.lock().get(&(project, image)).cloned())
    }
}

fn own_source(project: Uuid, image: &OwnImageSpec) -> Option<Source> {
    Some(Source {
        project: Some(project),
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
        if let Ok(Ok(())) = opened.await {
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
    fn image_ready(&self, project: Uuid, image: Uuid) -> Result<bool, Failure> {
        match self.images.prepare(project, image, MediaKind::RawDisk) {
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
        let project = intent.dispatch.work.object.collection.project();
        if let (Some(project), Some(image)) = (project, system_image(intent)) {
            self.let_go_of(project.project_id, image, intent.generation);
        }
    }

    fn let_go_of(&self, project: Uuid, image: Uuid, user: Uuid) {
        if let Err(problem) = self.images.release(project, image, user) {
            tracing::debug!(%image, %problem, "the system image stays held");
        }
    }

    /// Makes the disk on the first start and lets it grow with its volume.
    /// `user` holds the image while it is copied. Says no when the image has
    /// to be fetched again first.
    fn provision(
        &self,
        machine: &Machine,
        project: Uuid,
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
                .open(project, image, MediaKind::RawDisk, user)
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
        self.let_go_of(project, image, user);
        match (result, refusal) {
            (Ok(_), _) => Ok(true),
            _ if gone => Ok(false),
            (Err(_), Some(condition)) => Err(local(condition)),
            (Err(error), None) => Err(disk_unavailable(error)),
        }
    }
}

fn system_image(intent: &Intent) -> Option<Uuid> {
    match &intent.dispatch.spec.workload {
        PermanentConfig::Vm(VmSpec {
            boot: VmBoot::Linux { image },
            ..
        }) => Some(image.id),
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
        project: ProjectScope,
        assignment: network::AssignmentId,
    ) -> Result<Option<Machine>, Failure> {
        let PermanentConfig::Vm(spec) = &intent.dispatch.spec.workload else {
            return Ok(None);
        };
        let machines = self
            .machines
            .get()
            .ok_or_else(|| local("host_executor_workload_unsupported"))?;
        let image =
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
            while !machine.has_disk() && !machines.image_ready(project.project_id, image)? {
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
            if machines.provision(&machine, project.project_id, image, intent.generation)? {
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

    #[test]
    fn an_own_image_is_known_only_to_the_project_that_added_it() {
        let own = OwnImages::default();
        let [project, other, image] = [1, 2, 3].map(Uuid::from_u128);
        let checksum = format!("sha256:{}", "ab".repeat(32));
        let mut spec = OwnImageSpec {
            name: "Our base".into(),
            architecture: "aarch64".into(),
            source: "https://images.example.com/base.raw".into(),
            checksum: checksum.clone(),
            download_bytes: Some(4096),
            format: OwnImageFormat::Raw,
        };
        let source = own_source(project, &spec).unwrap();
        assert_eq!(
            source,
            Source {
                project: Some(project),
                url: spec.source.clone(),
                checksum: checksum.parse().unwrap(),
                size: Some(4096),
                packing: Packing::Plain,
                media: MediaKind::RawDisk,
            }
        );
        own.lock().insert((project, image), source.clone());
        assert_eq!(own.find(project, image), Some(source.clone()));
        assert_eq!(own.find(other, image), None);
        // A listed image stays the listed one, whatever a project says.
        let listed = &listed()[0];
        own.lock().insert((project, listed.id), source);
        assert_eq!(own.find(project, listed.id), Some(listed.source()));

        spec.format = OwnImageFormat::Qcow2;
        assert_eq!(own_source(project, &spec).unwrap().packing, Packing::Qcow2);
        spec.checksum = "latest".into();
        assert_eq!(own_source(project, &spec), None);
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
