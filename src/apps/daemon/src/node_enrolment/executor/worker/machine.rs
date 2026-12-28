//! Linux virtual machines, the second kind of execution on this host.
//!
//! A machine is supervised like a container: the same lease, network and
//! receipts. Only what runs differs. Its disk lives in the volume it names
//! and stays there when the machine ends.
use super::*;
use canaveral_domain::{VmBoot, VmSpec};
use canaveral_image_cache::{
    system::{
        listed::listed,
        node::{NodeImages, Source, Sources},
        ImageFiles, ImageProblem, ImageState,
    },
    Digest, Limits, MediaKind, ProjectLimits,
};
use canaveral_vm::{
    first_boot::FirstBoot,
    qemu::{Config, Firmware, QemuDriver},
    Boot, BootDisk, ContinuousInstant, Driver, DriverError, ErrorCode as DriverCode, LastingBoot,
    NamespaceLink, RunRef, StopOutcome,
};
use std::{os::unix::fs::MetadataExt, sync::OnceLock};

/// How long a guest gets to shut down before it loses its power.
const SHUTDOWN: Duration = Duration::from_secs(60);
/// The same after a restart of this executor. It counts from the start of
/// the executor, so one stubborn guest does not hold up the others for long.
const RESTART_SHUTDOWN: Duration = Duration::from_secs(20);
/// What stays of a guest's lease when its shutdown has to end.
const SHUTDOWN_MARGIN_NS: u64 = 5_000_000_000;
/// A busy host answers slowly. The guest's own watchdog keeps the deadline
/// meanwhile, so a slow answer is no reason to end a guest.
const PATIENCE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(50);
/// Room in the volume for the firmware settings and the file system.
const DISK_RESERVE: u64 = 80 << 20;
const MIB: u64 = 1 << 20;
/// The images leave this much of the host's disk alone.
const IMAGES_KEEP_FREE: u64 = 2 << 30;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Settings {
    /// What the driver keeps about machines that run.
    root: PathBuf,
    image_root: PathBuf,
    image_cache_bytes: u64,
    qemu: Tool,
    firmware_code: PathBuf,
    firmware_variables: PathBuf,
}

/// What this host needs to run machines.
pub(super) struct Machines {
    driver: QemuDriver,
    images: NodeImages,
    opened: std::time::Instant,
}

struct ListedImages;

impl Sources for ListedImages {
    fn find(&self, _: Uuid, image: Uuid) -> Option<Source> {
        listed()
            .iter()
            .find(|listed| listed.id == image)
            .map(|listed| listed.source())
    }
}

impl Settings {
    pub(super) fn open(
        &self,
        installation: Uuid,
        cgroups: &Path,
        io: &tokio::runtime::Handle,
    ) -> Result<Machines, Failure> {
        let unavailable = |step: &'static str| {
            move |error: &dyn std::fmt::Display| {
                tracing::error!(condition = UNAVAILABLE, step, %error,
                    "this host cannot run virtual machines");
                local(UNAVAILABLE)
            }
        };
        self.qemu.container()?;
        private_file::private_state_dir(&self.root)
            .map_err(|error| unavailable("state folder")(&error))?;
        let subtree = cgroups.join("vm");
        match fs::create_dir(&subtree) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(unavailable("control group")(&error));
            }
            _ => {}
        }
        let driver = QemuDriver::new(Config {
            installation,
            root: self.root.clone(),
            qemu_system: self.qemu.path.clone(),
            // Only a guest without a disk of its own needs the image tool.
            qemu_img: self.qemu.path.clone(),
            helper: helper().map_err(|error| unavailable("helper")(&error))?,
            cgroup_subtree: Some(subtree),
            // Control reserves the room before it sends a machine here.
            limits: canaveral_vm::Limits {
                vcpus: u16::MAX,
                memory_mib: u64::MAX / MIB,
            },
            firmware: Some(Firmware {
                code: self.firmware_code.clone(),
                variables_template: self.firmware_variables.clone(),
            }),
        })
        .map_err(|error| unavailable("driver")(&error))?;
        let probe = driver
            .probe()
            .map_err(|error| unavailable("driver")(&error))?;
        if !probe.accelerator_present || probe.architectures.is_empty() {
            return Err(unavailable("hardware")(&"KVM or QEMU is missing"));
        }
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
            ListedImages,
            io.clone(),
        )
        .map_err(|error| unavailable("images")(&error))?;
        let machines = Machines {
            driver,
            images,
            opened: std::time::Instant::now(),
        };
        machines.ask_left_to_shut_down();
        Ok(machines)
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

/// Repeat what a busy host did not answer. A refusal is an answer.
fn patient<T>(mut call: impl FnMut() -> canaveral_vm::Result<T>) -> canaveral_vm::Result<T> {
    let until = std::time::Instant::now() + PATIENCE;
    loop {
        match call() {
            Err(DriverError::OutcomeUnknown(_)) if std::time::Instant::now() < until => {
                std::thread::sleep(PAUSE);
            }
            result => return result,
        }
    }
}

fn state(driver: &QemuDriver, instance: &InstanceHandle) -> canaveral_vm::Result<VmState> {
    patient(|| match driver.observe(instance) {
        // QEMU is there and does not answer. Its watchdog still ends it.
        Err(DriverError::OutcomeUnknown(DriverCode::CannotObserveHypervisorState)) => {
            Ok(VmState::Running)
        }
        // A guest that sleeps still has its memory and its lease.
        Ok(seen) if seen.state == VmState::Suspended => Ok(VmState::Running),
        Ok(seen) => Ok(seen.state),
        Err(error) => Err(error),
    })
}

fn halt(driver: &QemuDriver, run: &RunRef) -> canaveral_vm::Result<()> {
    patient(|| match driver.force_stop(run)? {
        StopOutcome::Stopped => Ok(()),
        StopOutcome::ExitedUnverified => driver.acknowledge_exit(run),
        _ => Err(DriverError::OutcomeUnknown(DriverCode::StopTimedOut)),
    })
}

/// Presses the power button and waits. Whether the guest is off by then or
/// not, the caller still has to halt it.
fn shut_down(
    driver: &QemuDriver,
    run: &RunRef,
    more_time: impl Fn() -> bool,
) -> canaveral_vm::Result<()> {
    if state(driver, &run.instance)? != VmState::Running {
        return Ok(());
    }
    patient(|| driver.system_powerdown(run))?;
    while more_time() && state(driver, &run.instance)? == VmState::Running {
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

impl Machines {
    /// The machine of one execution, which the driver knows by its ID.
    fn left(&self, execution: Uuid) -> canaveral_vm::Result<Option<InstanceHandle>> {
        Ok(patient(|| self.driver.list())?
            .into_iter()
            .map(|prepared| prepared.instance)
            .find(|instance| instance.id == execution))
    }

    fn run_of(&self, instance: &InstanceHandle) -> canaveral_vm::Result<Option<RunRef>> {
        Ok(patient(|| self.driver.observe(instance))?
            .generation
            .map(|generation| RunRef {
                instance: instance.clone(),
                generation,
            }))
    }

    /// No execution outlives its executor. Ask every guest an earlier one
    /// left behind at once, so that they shut down while recovery visits
    /// them one by one.
    fn ask_left_to_shut_down(&self) {
        for prepared in self.driver.list().unwrap_or_default() {
            if let Ok(Some(run)) = self.run_of(&prepared.instance) {
                let _ = self.driver.system_powerdown(&run);
            }
        }
    }

    /// Ends an execution that may still run. `recovering` gives a guest that
    /// an earlier executor left the rest of its time to shut down.
    pub(super) fn end(&self, execution: Uuid, recovering: bool) -> Result<(), Failure> {
        let end = || {
            let Some(instance) = self.left(execution)? else {
                return Ok(());
            };
            let Some(run) = self.run_of(&instance)? else {
                return Ok(());
            };
            if recovering {
                let until = self.opened + RESTART_SHUTDOWN;
                // Whatever this could not confirm, the halt does.
                let _ = shut_down(&self.driver, &run, || std::time::Instant::now() < until);
            }
            halt(&self.driver, &run)
        };
        end().map_err(|error| {
            tracing::warn!(condition = "host_executor_stop_unconfirmed", %execution, %error,
                "a virtual machine did not confirm its stop");
            local("host_executor_stop_unconfirmed")
        })
    }

    pub(super) fn remove(&self, execution: Uuid) -> Result<(), Failure> {
        self.end(execution, false)?;
        let removed = self.left(execution).and_then(|instance| match instance {
            Some(instance) => patient(|| self.driver.destroy(&instance)),
            None => Ok(()),
        });
        removed.map_err(|error| {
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
        disk: &LastingBoot,
        project: Uuid,
        image: Uuid,
        user: Uuid,
    ) -> Result<bool, Failure> {
        const TOO_SMALL: &str = "host_executor_machine_disk_too_small";
        let mut refusal = None;
        let mut gone = false;
        let bytes = disk_bytes(&disk.directory).map_err(disk_unavailable)?;
        if bytes == 0 {
            return Err(local(TOO_SMALL));
        }
        let result = self.driver.provision(disk, bytes, || {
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

/// The largest disk that fits in the volume of `directory`, in whole MiB. It
/// is never smaller than the disk that is there.
fn disk_bytes(directory: &Path) -> std::io::Result<u64> {
    let volume = rustix::fs::statvfs(directory)?;
    let free = volume.f_bavail.saturating_mul(volume.f_frsize);
    let (length, taken) = match directory.join("disk.raw").symlink_metadata() {
        Ok(disk) => (disk.len(), disk.blocks() * 512),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (0, 0),
        Err(error) => return Err(error),
    };
    Ok(fitting_disk(length, taken, free))
}

fn fitting_disk(length: u64, taken: u64, free: u64) -> u64 {
    let room = taken.saturating_add(free).saturating_sub(DISK_RESERVE);
    (room / MIB * MIB).max(length)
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

/// The machine of one execution, once its disk is ready.
pub(super) struct Machine {
    machines: Arc<Machines>,
    disk: LastingBoot,
    run: OnceLock<RunRef>,
    instance: OnceLock<InstanceHandle>,
}

impl Machine {
    fn missing() -> DriverError {
        DriverError::Refused(DriverCode::InstanceNotOwned)
    }

    /// The socket of its screen, once it is prepared.
    pub(super) fn screen(&self) -> Option<PathBuf> {
        let instance = self.instance.get()?;
        Some(self.machines.driver.screen_socket(instance))
    }

    fn run(&self) -> canaveral_vm::Result<&RunRef> {
        self.run.get().ok_or(Self::missing())
    }

    pub(super) fn start_paused(&self) -> canaveral_vm::Result<()> {
        let instance = self.instance.get().ok_or(Self::missing())?;
        let run = self
            .machines
            .driver
            .start_paused(instance)
            .inspect_err(|error| {
                tracing::warn!(condition = "host_executor_machine_start_failed",
                    execution = %instance.id, %error, "a virtual machine did not start");
            })?;
        self.run.set(run).map_err(|_| Self::missing())
    }

    pub(super) fn arm(&self, until: ContinuousInstant, epoch: u64) -> canaveral_vm::Result<()> {
        patient(|| self.machines.driver.arm_deadline(self.run()?, until, epoch))
    }

    pub(super) fn resume(&self) -> canaveral_vm::Result<()> {
        patient(|| self.machines.driver.resume(self.run()?))
    }

    pub(super) fn state(&self) -> canaveral_vm::Result<VmState> {
        state(&self.machines.driver, &self.run()?.instance)
    }

    /// Lets the guest shut down on its own, for as long as its lease lasts.
    pub(super) fn shut_down(&self, armed_until: u64, clock: &BootClock) {
        let Ok(run) = self.run() else {
            return;
        };
        let until = std::time::Instant::now() + SHUTDOWN;
        let asked = shut_down(&self.machines.driver, run, || {
            std::time::Instant::now() < until
                && clock
                    .sample_non_decreasing()
                    .is_some_and(|(_, now)| now.0.saturating_add(SHUTDOWN_MARGIN_NS) < armed_until)
        });
        if let Err(error) = asked {
            tracing::warn!(condition = "host_executor_machine_shutdown_unconfirmed",
                execution = %run.instance.id, %error, "a virtual machine did not shut down by itself");
        }
    }

    pub(super) fn halt(&self) -> canaveral_vm::Result<()> {
        halt(&self.machines.driver, self.run()?)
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
            .clone()
            .ok_or_else(|| local("host_executor_workload_unsupported"))?;
        let image =
            system_image(intent).ok_or_else(|| local("host_executor_workload_unsupported"))?;
        let [volume] = spec.volumes.as_slice() else {
            return Err(local("host_executor_workload_unsupported"));
        };
        let directory = self
            .writers
            .as_ref()
            .ok_or(ErrorCode::VolumeNotReady)
            .and_then(|writers| writers.machine_folder(intent.dispatch.work, volume.id))
            .map_err(Failure::Api)?;
        let disk = LastingBoot { directory };
        let mut fence_read = std::time::Instant::now();
        loop {
            while !disk.directory.join("disk.raw").exists()
                && !machines.image_ready(project.project_id, image)?
            {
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
            if machines.provision(&disk, project.project_id, image, intent.generation)? {
                break;
            }
        }
        Ok(Some(Machine {
            machines,
            disk,
            run: OnceLock::new(),
            instance: OnceLock::new(),
        }))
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
        let settings = FirstBoot {
            instance: intent.dispatch.work.object.id,
            host_name: host_name(&intent.dispatch.spec.name),
            ssh_keys: spec.ssh_keys.clone(),
            mac: link.mac,
            address: link.address,
            prefix: link.prefix,
            gateway: link.gateway,
            routes: link.routes,
            search: network::PROJECT_ZONE.into(),
        }
        .disk()
        .map_err(engine_unavailable)?;
        let base = private.join("settings.img");
        private_file::write_durable(&base, &settings, false).map_err(engine_unavailable)?;
        let host = machine_spec(
            spec,
            BootDisk {
                base,
                sha256: Digest::of(&settings).0,
            },
            machine.disk.clone(),
            NamespaceLink {
                namespace: private.join("netns"),
                tap: link.tap,
                mac: link.mac,
            },
        )?;
        let prepared = machine
            .machines
            .driver
            .prepare(intent.generation, &host)
            .map_err(|error| {
                let condition = "host_executor_machine_refused";
                tracing::warn!(condition, execution = %intent.generation, %error,
                    "this host refused a virtual machine");
                local(condition)
            })?;
        machine
            .instance
            .set(prepared.instance)
            .map_err(|_| engine_unavailable("machine prepared twice"))
    }
}

fn machine_spec(
    spec: &VmSpec,
    disk: BootDisk,
    boot: LastingBoot,
    link: NamespaceLink,
) -> Result<canaveral_vm::VmSpec, Failure> {
    let unsupported = || local("host_executor_workload_unsupported");
    let resources = spec.resources;
    if !spec.secrets.is_empty() || resources.gpu_memory_bytes != 0 {
        return Err(unsupported());
    }
    Ok(canaveral_vm::VmSpec {
        architecture: canaverald::compute::spec::architecture(&spec.architecture)
            .map_err(|_| unsupported())?,
        vcpus: u16::try_from(resources.cpu_millicores.div_ceil(1000).max(1))
            .map_err(|_| unsupported())?,
        memory_mib: resources.memory_bytes / MIB,
        disk,
        boot: Boot::Lasting(boot),
        network: canaveral_vm::Network::Namespace(link),
        serial_log: true,
        agent_channel: false,
        additional_devices: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_fills_its_volume_and_never_shrinks() {
        let gib = 1 << 30;
        assert_eq!(fitting_disk(0, 0, gib), gib - DISK_RESERVE);
        assert_eq!(fitting_disk(0, 0, gib + 4096), gib - DISK_RESERVE);
        // The same volume again, and the volume after it grew.
        let disk = gib - DISK_RESERVE;
        assert_eq!(fitting_disk(disk, disk, DISK_RESERVE), disk);
        assert_eq!(fitting_disk(disk, disk, DISK_RESERVE + gib), disk + gib);
        // Something else took the room that was left.
        assert_eq!(fitting_disk(disk, disk, 0), disk);
        assert_eq!(fitting_disk(0, 0, DISK_RESERVE / 2), 0);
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
