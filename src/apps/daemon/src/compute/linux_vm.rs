//! The hypervisor side of the Linux virtual machines that the host's executor
//! runs. The executor owns the lease, the image, the volume and the network
//! of an execution. This module gives them to QEMU and ends what runs.

use canaveral_vm::{
    Boot, BootDisk, ContinuousInstant, Driver, DriverError, ErrorCode, InstanceHandle, LastingBoot,
    Limits, NamespaceLink, Network, Result, RunRef, StopOutcome, VmState,
    first_boot::FirstBoot,
    qemu::{Config, Firmware, QemuDriver},
};
use std::{
    fs::File,
    io,
    net::Ipv4Addr,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How long a guest gets to shut down before it loses its power.
const SHUTDOWN: Duration = Duration::from_secs(60);
/// The same after a restart of the executor. It counts from the start of the
/// executor, so one stubborn guest does not hold up the others for long.
const RESTART_SHUTDOWN: Duration = Duration::from_secs(20);
/// A busy host answers slowly. The guest's own watchdog keeps the deadline
/// meanwhile, so a slow answer is no reason to end a guest.
const PATIENCE: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_millis(50);
/// Room in the volume for the firmware settings and the file system.
const DISK_RESERVE: u64 = 80 << 20;
const DISK: &str = "disk.raw";
const PARTIAL_DISK: &str = "disk.partial";
const MIB: u64 = 1 << 20;

/// The programs and folders of this host.
pub struct Settings {
    pub installation: Uuid,
    /// What the driver keeps about machines that run.
    pub root: PathBuf,
    pub qemu: PathBuf,
    /// The folder of a QEMU that brings its own libraries.
    pub bundle: Option<PathBuf>,
    pub firmware_code: PathBuf,
    pub firmware_variables: PathBuf,
    /// The program that watches over a machine's deadline.
    pub helper: PathBuf,
    pub cgroup: PathBuf,
}

/// What the guest is told at its first start.
pub struct Guest {
    pub id: Uuid,
    pub host_name: String,
    pub mac: [u8; 6],
    pub address: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Ipv4Addr,
    pub routes: Vec<(Ipv4Addr, u8)>,
    pub search: String,
}

/// Where the guest's network card is.
pub struct Link {
    pub namespace: PathBuf,
    pub tap: String,
}

/// Why a machine was not prepared.
#[derive(Debug)]
pub enum Refusal {
    Unsupported,
    /// The settings of the guest could not be written.
    Guest(io::Error),
    Driver(DriverError),
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        Self::Guest(error)
    }
}

impl From<DriverError> for Refusal {
    fn from(error: DriverError) -> Self {
        Self::Driver(error)
    }
}

pub struct Hypervisor {
    driver: QemuDriver,
    opened: Instant,
}

/// Repeat what a busy host did not answer. A refusal is an answer.
fn patient<T>(mut call: impl FnMut() -> Result<T>) -> Result<T> {
    let until = Instant::now() + PATIENCE;
    loop {
        match call() {
            Err(DriverError::OutcomeUnknown(_)) if Instant::now() < until => {
                std::thread::sleep(PAUSE);
            }
            result => return result,
        }
    }
}

impl Hypervisor {
    pub fn check(&self) -> Result<()> {
        let probe = self.driver.probe()?;
        if !probe.accelerator_present || probe.architectures.is_empty() {
            return Err(DriverError::Refused(ErrorCode::KvmIsUnavailable));
        }
        Ok(())
    }

    /// Opens the hypervisor to run guests.
    pub fn open(settings: Settings) -> Result<Arc<Self>> {
        let hypervisor = Self::new(settings)?;
        hypervisor.check()?;
        Ok(Arc::new(hypervisor))
    }

    /// Asks every guest that an earlier executor left behind to shut down.
    /// What this opens can end and remove a guest and start none, so it needs
    /// no QEMU: a guest is a process with records that this program wrote.
    pub fn open_to_end(
        installation: Uuid,
        root: PathBuf,
        helper: PathBuf,
        cgroup: PathBuf,
    ) -> Result<Self> {
        let hypervisor = Self::new(Settings {
            installation,
            root,
            qemu: helper.clone(),
            bundle: None,
            firmware_code: helper.clone(),
            firmware_variables: helper.clone(),
            helper,
            cgroup,
        })?;
        hypervisor.ask_left_to_shut_down();
        Ok(hypervisor)
    }

    fn new(settings: Settings) -> Result<Self> {
        let driver = QemuDriver::new(Config {
            installation: settings.installation,
            root: settings.root,
            // Only a guest without a disk of its own needs the image tool.
            qemu_img: settings.qemu.clone(),
            qemu_bundle: settings.bundle,
            qemu_system: settings.qemu,
            helper: settings.helper,
            cgroup_subtree: Some(settings.cgroup),
            // Control reserves the room before it sends a machine here.
            limits: Limits {
                vcpus: u16::MAX,
                memory_mib: u64::MAX / MIB,
            },
            firmware: Some(Firmware {
                code: settings.firmware_code,
                variables_template: settings.firmware_variables,
            }),
        })?;
        Ok(Self {
            driver,
            opened: Instant::now(),
        })
    }

    /// The machine whose disk is in `folder`.
    pub fn machine(self: &Arc<Self>, folder: PathBuf) -> Machine {
        Machine {
            hypervisor: self.clone(),
            folder,
            instance: OnceLock::new(),
            run: OnceLock::new(),
        }
    }

    /// Ends an execution that may still run. `recovering` gives a guest that
    /// an earlier executor left the rest of its time to shut down.
    pub fn end(&self, execution: Uuid, recovering: bool) -> Result<()> {
        let Some(instance) = self.left(execution)? else {
            return Ok(());
        };
        let Some(run) = self.run_of(&instance)? else {
            return Ok(());
        };
        if recovering {
            let until = self.opened + RESTART_SHUTDOWN;
            // Whatever this could not confirm, the halt does.
            let _ = self.shut_down(&run, || Instant::now() < until);
        }
        self.halt(&run)
    }

    /// Removes what is left of an execution that ended. Its disk stays.
    pub fn remove(&self, execution: Uuid) -> Result<()> {
        match self.left(execution)? {
            Some(instance) => patient(|| self.driver.destroy(&instance)),
            None => Ok(()),
        }
    }

    /// The machine of one execution, which the driver knows by its ID.
    fn left(&self, execution: Uuid) -> Result<Option<InstanceHandle>> {
        Ok(patient(|| self.driver.list())?
            .into_iter()
            .map(|prepared| prepared.instance)
            .find(|instance| instance.id == execution))
    }

    fn run_of(&self, instance: &InstanceHandle) -> Result<Option<RunRef>> {
        Ok(patient(|| self.driver.observe(instance))?
            .generation
            .map(|generation| RunRef {
                instance: instance.clone(),
                generation,
            }))
    }

    /// No execution outlives its executor. Ask all of them at once, so that
    /// they shut down while recovery visits them one by one.
    fn ask_left_to_shut_down(&self) {
        for prepared in self.driver.list().unwrap_or_default() {
            if let Ok(Some(run)) = self.run_of(&prepared.instance) {
                let _ = self.driver.system_powerdown(&run);
            }
        }
    }

    fn state(&self, instance: &InstanceHandle) -> Result<VmState> {
        patient(|| match self.driver.observe(instance) {
            // QEMU is there and does not answer. Its watchdog still ends it.
            Err(DriverError::OutcomeUnknown(ErrorCode::CannotObserveHypervisorState)) => {
                Ok(VmState::Running)
            }
            // A guest that sleeps still has its memory and its lease.
            Ok(seen) if seen.state == VmState::Suspended => Ok(VmState::Running),
            Ok(seen) => Ok(seen.state),
            Err(error) => Err(error),
        })
    }

    fn halt(&self, run: &RunRef) -> Result<()> {
        patient(|| match self.driver.force_stop(run)? {
            StopOutcome::Stopped => Ok(()),
            StopOutcome::ExitedUnverified => self.driver.acknowledge_exit(run),
            _ => Err(DriverError::OutcomeUnknown(ErrorCode::StopTimedOut)),
        })
    }

    /// Presses the power button and waits. Whether the guest is off by then
    /// or not, the caller still has to halt it.
    fn shut_down(&self, run: &RunRef, more_time: impl Fn() -> bool) -> Result<()> {
        if self.state(&run.instance)? != VmState::Running {
            return Ok(());
        }
        patient(|| self.driver.system_powerdown(run))?;
        while more_time() && self.state(&run.instance)? == VmState::Running {
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

/// The machine of one execution.
pub struct Machine {
    hypervisor: Arc<Hypervisor>,
    folder: PathBuf,
    instance: OnceLock<InstanceHandle>,
    run: OnceLock<RunRef>,
}

impl Machine {
    pub fn has_disk(&self) -> bool {
        self.folder.join(DISK).exists()
    }

    /// The size its disk gets, which fills its volume. Zero is no room.
    pub fn disk_bytes(&self) -> io::Result<u64> {
        disk_bytes(&self.folder)
    }

    /// Makes the disk on the first start and lets it grow after that. `image`
    /// is opened only for a new disk.
    pub fn provision(
        &self,
        bytes: u64,
        image: impl FnOnce() -> io::Result<File>,
    ) -> io::Result<()> {
        self.hypervisor
            .driver
            .provision(&self.boot(), bytes, image)?;
        Ok(())
    }

    fn boot(&self) -> LastingBoot {
        LastingBoot {
            directory: self.folder.clone(),
        }
    }

    /// Prepares the machine for its start. `write` keeps the settings of the
    /// guest in a file of this execution and says where.
    pub fn prepare(
        &self,
        execution: Uuid,
        spec: &canaveral_domain::VmSpec,
        guest: Guest,
        link: Link,
        write: impl FnOnce(&[u8]) -> io::Result<PathBuf>,
    ) -> std::result::Result<(), Refusal> {
        let resources = spec.resources;
        if !spec.secrets.is_empty() || resources.gpu_memory_bytes != 0 {
            return Err(Refusal::Unsupported);
        }
        let architecture =
            super::spec::architecture(&spec.architecture).map_err(|_| Refusal::Unsupported)?;
        let vcpus = u16::try_from(resources.cpu_millicores.div_ceil(1000).max(1))
            .map_err(|_| Refusal::Unsupported)?;
        let mac = guest.mac;
        let settings = FirstBoot {
            instance: guest.id,
            host_name: guest.host_name,
            ssh_keys: spec.ssh_keys.clone(),
            mac,
            address: guest.address,
            prefix: guest.prefix,
            gateway: guest.gateway,
            routes: guest.routes,
            search: guest.search,
        }
        .disk()?;
        let host = canaveral_vm::VmSpec {
            architecture,
            vcpus,
            memory_mib: resources.memory_bytes / MIB,
            disk: BootDisk {
                base: write(&settings)?,
                sha256: canaveral_image_cache::Digest::of(&settings).0,
            },
            boot: Boot::Lasting(self.boot()),
            network: Network::Namespace(NamespaceLink {
                namespace: link.namespace,
                tap: link.tap,
                mac,
            }),
            serial_log: true,
            agent_channel: false,
            additional_devices: Vec::new(),
        };
        let prepared = self.hypervisor.driver.prepare(execution, &host)?;
        self.instance
            .set(prepared.instance)
            .map_err(|_| Refusal::Driver(MISSING))
    }

    /// The socket of its screen, once it is prepared.
    pub fn screen(&self) -> Option<PathBuf> {
        let instance = self.instance.get()?;
        Some(self.hypervisor.driver.screen_socket(instance))
    }

    fn run(&self) -> Result<&RunRef> {
        self.run.get().ok_or(MISSING)
    }

    pub fn start_paused(&self) -> Result<()> {
        let instance = self.instance.get().ok_or(MISSING)?;
        let run = self
            .hypervisor
            .driver
            .start_paused(instance)
            .inspect_err(|error| {
                tracing::warn!(condition = "host_executor_machine_start_failed",
                    execution = %instance.id, %error, "a virtual machine did not start");
            })?;
        self.run.set(run).map_err(|_| MISSING)
    }

    pub fn arm(&self, until: ContinuousInstant, epoch: u64) -> Result<()> {
        patient(|| {
            self.hypervisor
                .driver
                .arm_deadline(self.run()?, until, epoch)
        })
    }

    pub fn resume(&self) -> Result<()> {
        patient(|| self.hypervisor.driver.resume(self.run()?))
    }

    pub fn state(&self) -> Result<VmState> {
        self.hypervisor.state(&self.run()?.instance)
    }

    /// Lets the guest shut down on its own, for as long as its lease lasts.
    pub fn shut_down(&self, leased: impl Fn() -> bool) {
        let Ok(run) = self.run() else {
            return;
        };
        let until = Instant::now() + SHUTDOWN;
        let asked = self
            .hypervisor
            .shut_down(run, || Instant::now() < until && leased());
        if let Err(error) = asked {
            tracing::warn!(condition = "host_executor_machine_shutdown_unconfirmed",
                execution = %run.instance.id, %error, "a virtual machine did not shut down by itself");
        }
    }

    pub fn halt(&self) -> Result<()> {
        self.hypervisor.halt(self.run()?)
    }
}

const MISSING: DriverError = DriverError::Refused(ErrorCode::InstanceNotOwned);

/// The largest disk that fits in the volume of `folder`, in whole MiB. It is
/// never smaller than the disk that is there.
fn disk_bytes(folder: &Path) -> io::Result<u64> {
    let volume = rustix::fs::statvfs(folder)?;
    let free = volume.f_bavail.saturating_mul(volume.f_frsize);
    let (length, taken) = own_room(folder)?;
    Ok(fitting_disk(length, taken, free))
}

/// The length of the disk, and the bytes in the volume that are its own. A
/// first start that was interrupted leaves a partial disk, which holds room
/// for a whole one. The next start removes it first.
fn own_room(folder: &Path) -> io::Result<(u64, u64)> {
    let file = |name| match folder.join(name).symlink_metadata() {
        Ok(file) => Ok((file.len(), file.blocks() * 512)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((0, 0)),
        Err(error) => Err(error),
    };
    let (length, taken) = file(DISK)?;
    Ok((length, taken + file(PARTIAL_DISK)?.1))
}

fn fitting_disk(length: u64, taken: u64, free: u64) -> u64 {
    let room = taken.saturating_add(free).saturating_sub(DISK_RESERVE);
    (room / MIB * MIB).max(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing here is a QEMU, and no process has to answer for one that is
    /// gone.
    #[test]
    fn a_host_without_qemu_can_end_and_remove_but_not_start() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let open = |cgroup: &str| {
            Hypervisor::open_to_end(
                Uuid::from_u128(1),
                root.path().to_owned(),
                root.path().join("no-such-program"),
                cgroup.into(),
            )
        };
        let hypervisor = open("/sys/fs/cgroup").unwrap();
        for recovering in [true, false] {
            hypervisor.end(Uuid::from_u128(2), recovering).unwrap();
        }
        hypervisor.remove(Uuid::from_u128(2)).unwrap();
        assert!(hypervisor.check().is_err());
        assert!(open("/proc").is_err());
    }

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
    fn a_first_start_that_was_interrupted_can_be_done_again() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(own_room(folder.path()).unwrap(), (0, 0));
        let write = |name, bytes| {
            let file = File::create(folder.path().join(name)).unwrap();
            rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, bytes).unwrap();
        };
        // The disk itself is not there, but its room is taken already.
        write(PARTIAL_DISK, 4 * MIB);
        let (length, partial) = own_room(folder.path()).unwrap();
        assert_eq!(length, 0);
        assert!(partial >= 4 * MIB);
        assert_eq!(
            fitting_disk(length, partial, DISK_RESERVE) / MIB,
            partial / MIB
        );
        write(DISK, 2 * MIB);
        let (length, both) = own_room(folder.path()).unwrap();
        assert_eq!(length, 2 * MIB);
        assert!(both >= partial + 2 * MIB);
    }
}
