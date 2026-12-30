//! Local execution of committed Linux sandbox leases.

use super::{journal, spec, MediaRefusal, ResolvedBoot};
use canaveral_agent_protocol::boot::sandbox_command_line;
use canaveral_domain::{
    EphemeralImage, EphemeralKind, EphemeralRequest, EphemeralState, Fingerprint, ImageSource,
    NodeActor, ProjectScope, Timestamp, Version, WorkloadKind,
};
use canaveral_vm::{
    firecracker::SandboxRemains, Architecture, Boot, Driver, DriverError, ErrorCode,
    InstanceHandle, Network, Probe, RunRef, StopOutcome, SupervisorToken, VmSpec, VmState,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

pub use canaveral_vm::ContinuousInstant;

#[cfg(target_os = "linux")]
pub mod host;

const MIB: u64 = 1 << 20;
/// How long a guest may take from its start until its agent answers.
const BOOT_LIMIT: Duration = Duration::from_secs(60);
/// How long a node tries to prepare a microVM. A full disk can pass by itself,
/// but the request must not hold the node until its deadline.
const PREPARE_LIMIT: Duration = Duration::from_secs(60);
/// One attempt to reach the agent. A guest that still boots does not answer.
const AGENT_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a guest may take to end its programs and write its disk before a
/// pause. After it the machine stops anyway, as after a power cut.
const REST_LIMIT: Duration = Duration::from_secs(20);

/// An operator-provisioned installation image. The paths name trusted host
/// files. Request image names are only catalog keys.
pub struct InstallationImage {
    pub project: ProjectScope,
    pub name: String,
    pub architecture: Architecture,
    pub media: ResolvedBoot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseProgress {
    /// The guest's agent answered while a watchdog was armed. `startup` runs
    /// from the first sight of the lease to that answer.
    Ready { startup: Duration },
    /// The guest still boots, or a launch has an unresolved driver outcome.
    Pending,
    /// An ending lease has no VM or files left to reclaim.
    Removed,
    /// A lease stopped or expired locally and its disposal is confirmed.
    Failed,
    /// The microVM is stopped, and its disk is kept for a later start.
    Kept,
    /// Nothing of the microVM runs, and this host does not find its disk now.
    /// The disk can come back, for example when it was not mounted.
    Lost,
}

#[derive(Debug)]
pub enum LeaseError {
    WrongAssignment,
    StaleRequest,
    MissingJournal,
    EngineUnavailable,
    OwnershipUnconfirmed,
    /// This host can never start the requested microVM. Nothing of it is left.
    Unstartable(ErrorCode),
    Media(MediaRefusal),
    State(io::Error),
    Driver(DriverError),
}

impl From<io::Error> for LeaseError {
    fn from(error: io::Error) -> Self {
        Self::State(error)
    }
}

impl From<DriverError> for LeaseError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error)
    }
}

trait Provider: Send + Sync {
    fn probe(&self) -> canaveral_vm::Result<Probe>;
    fn now(&self) -> canaveral_vm::Result<ContinuousInstant>;
    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_>;
    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle>;
    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef>;
    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>>;
    /// Ask the guest to end its programs and write its disk.
    fn rest(&self, instance: &InstanceHandle, timeout: Duration) -> io::Result<()>;
    /// Keep the disk of a stopped instance, so that it can start again.
    fn keep(&self, instance: &InstanceHandle, owner: &SupervisorToken) -> canaveral_vm::Result<()>;
    /// What this host still has of a microVM.
    fn remains(&self, id: Uuid) -> canaveral_vm::Result<SandboxRemains>;
    /// Open the private channel to the guest's agent.
    fn connect_agent(&self, instance: &InstanceHandle, timeout: Duration)
        -> io::Result<UnixStream>;
}

#[cfg(target_os = "linux")]
impl Provider for canaveral_vm::firecracker::FirecrackerDriver {
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        Driver::probe(self)
    }

    fn now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.continuous_now()
    }

    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        self.for_supervisor(owner)
    }

    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle> {
        self.prepare_sandbox(id, owner, spec, disk_bytes)
            .map(|prepared| prepared.instance)
    }

    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef> {
        self.start_sandbox_paused(instance, owner, due)
    }

    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>> {
        self.recover_sandbox_for_cleanup(id, owner)
    }

    fn rest(&self, instance: &InstanceHandle, timeout: Duration) -> io::Result<()> {
        canaveral_vm::firecracker::FirecrackerDriver::rest(self, instance, timeout)
    }

    fn keep(&self, instance: &InstanceHandle, owner: &SupervisorToken) -> canaveral_vm::Result<()> {
        self.keep_sandbox(instance, owner)
    }

    fn remains(&self, id: Uuid) -> canaveral_vm::Result<SandboxRemains> {
        self.sandbox_remains(id)
    }

    fn connect_agent(
        &self,
        instance: &InstanceHandle,
        timeout: Duration,
    ) -> io::Result<UnixStream> {
        canaveral_vm::firecracker::FirecrackerDriver::connect_agent(self, instance, timeout)
    }
}

/// Whether a refusal to prepare a microVM can end by itself, so that another
/// try makes sense.
fn passes(refusal: ErrorCode) -> bool {
    matches!(
        refusal,
        ErrorCode::FirecrackerIdentityExhausted
            | ErrorCode::FirecrackerIdentityInUse
            | ErrorCode::FirecrackerIdentityLookupFailed
            | ErrorCode::InstanceLockUnavailable
            | ErrorCode::InstanceStopIsInProgress
    )
}

/// Host adapter for a single node incarnation. Only the local reconciler may
/// call it with committed records. Operations are synchronous.
pub struct LinuxMicroVm {
    root: PathBuf,
    node: NodeActor,
    images: Vec<InstallationImage>,
    provider: Box<dyn Provider>,
}

#[derive(Deserialize, Serialize)]
struct Record {
    project: ProjectScope,
    request_id: Uuid,
    generation: u64,
    lease_id: Uuid,
    node: NodeActor,
    spec: Fingerprint,
    version: Version,
    owner: SupervisorToken,
    started_at: ContinuousInstant,
    host_spec: Option<VmSpec>,
    cutoff: Cutoff,
    phase: Phase,
    /// It starts from a kept disk, which a failed start must not cost. Only
    /// control knows for how long, so every step takes this from the lease.
    #[serde(skip)]
    restarted: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Cutoff {
    committed: Timestamp,
    local: ContinuousInstant,
    epoch: Version,
    pending: bool,
}

#[derive(Clone, Deserialize, Serialize)]
enum Phase {
    Preparing,
    Starting(InstanceHandle),
    Resuming {
        run: RunRef,
        resumed_at: ContinuousInstant,
    },
    Running {
        run: RunRef,
        startup: Duration,
    },
    /// Paused: stopped, with its disk.
    Kept(InstanceHandle),
    Removing {
        instance: Option<InstanceHandle>,
        generation: Option<Uuid>,
    },
    Removed,
}

impl Phase {
    fn generation(&self) -> Option<Uuid> {
        match self {
            Self::Resuming { run, .. } | Self::Running { run, .. } => Some(run.generation),
            Self::Removing { generation, .. } => *generation,
            _ => None,
        }
    }

    fn instance(&self) -> Option<InstanceHandle> {
        match self {
            Self::Starting(instance) | Self::Kept(instance) => Some(instance.clone()),
            Self::Resuming { run, .. } | Self::Running { run, .. } => Some(run.instance.clone()),
            Self::Removing { instance, .. } => instance.clone(),
            Self::Preparing | Self::Removed => None,
        }
    }
}

/// Create a directory only its owner can enter, or check that it is one.
#[cfg(any(target_os = "linux", test))]
fn private_directory(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)?;
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

impl LinuxMicroVm {
    #[cfg(target_os = "linux")]
    pub fn firecracker(
        journal_root: PathBuf,
        node: NodeActor,
        images: Vec<InstallationImage>,
        config: canaveral_vm::firecracker::Config,
    ) -> Result<Self, LeaseError> {
        private_directory(&config.root)?;
        let driver = canaveral_vm::firecracker::FirecrackerDriver::new(config)?;
        Self::new(journal_root, node, images, Box::new(driver))
    }

    #[cfg(any(target_os = "linux", test))]
    fn new(
        root: PathBuf,
        node: NodeActor,
        images: Vec<InstallationImage>,
        provider: Box<dyn Provider>,
    ) -> Result<Self, LeaseError> {
        private_directory(&root)?;
        Ok(Self {
            root,
            node,
            images,
            provider,
        })
    }

    /// Probe before admitting Linux sandbox work to this node.
    pub fn probe(&self) -> Result<Probe, LeaseError> {
        let probe = self.provider.probe()?;
        if !probe.accelerator_present
            || !probe.supervised_deadlines
            || probe.architectures.is_empty()
        {
            return Err(LeaseError::EngineUnavailable);
        }
        Ok(probe)
    }

    /// Take this sample immediately before reading the authoritative lease and
    /// its committed clock. A later host sample could lengthen the lease by
    /// time spent in the read, queue or driver.
    pub fn clock_sample(&self) -> Result<ContinuousInstant, LeaseError> {
        Ok(self.provider.now()?)
    }

    /// The images this node can start.
    pub fn images(&self) -> BTreeSet<EphemeralImage> {
        self.images
            .iter()
            .map(|image| EphemeralImage {
                project: Some(image.project),
                name: image.name.clone(),
                architecture: match image.architecture {
                    Architecture::X86_64 => "x86_64",
                    Architecture::Aarch64 => "aarch64",
                }
                .into(),
            })
            .collect()
    }

    /// Every lease this node has a journal for.
    pub fn leases(&self) -> Result<Vec<Uuid>, LeaseError> {
        let mut leases = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                leases.extend(
                    path.file_stem()
                        .and_then(|stem| stem.to_str()?.parse::<Uuid>().ok()),
                );
            }
        }
        Ok(leases)
    }

    /// Remove the microVM and the journal of a lease that control no longer
    /// counts on this node.
    pub fn forget(&self, lease_id: Uuid) -> Result<(), LeaseError> {
        let _lock = self.lock(lease_id)?;
        let path = self.root.join(format!("{lease_id}.json"));
        if let Some(mut record) = journal::read::<Record>(&path)? {
            self.remove(&path, &mut record)?;
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// Open the agent channel of a lease whose guest is ready. The stream
    /// starts with the agent's generation.
    pub fn connect_agent(&self, lease_id: Uuid) -> Result<UnixStream, LeaseError> {
        let path = self.root.join(format!("{lease_id}.json"));
        let record = journal::read::<Record>(&path)?.ok_or(LeaseError::MissingJournal)?;
        let Phase::Running { run, .. } = &record.phase else {
            return Err(LeaseError::WrongAssignment);
        };
        Ok(self.provider.connect_agent(&run.instance, AGENT_TIMEOUT)?)
    }

    /// Reconcile a fresh authoritative request. `sampled_at` is from this
    /// host's `clock_sample` immediately before the same committed read.
    pub fn reconcile(
        &self,
        request: &EphemeralRequest,
        committed_now: Timestamp,
        sampled_at: ContinuousInstant,
    ) -> Result<LeaseProgress, LeaseError> {
        let lease = request.lease.ok_or(LeaseError::WrongAssignment)?;
        if request.spec.kind != EphemeralKind::LinuxSandbox || lease.node != self.node {
            return Err(LeaseError::WrongAssignment);
        }
        let ending = matches!(
            request.state,
            EphemeralState::Released
                | EphemeralState::Expired
                | EphemeralState::Preempted
                | EphemeralState::Destroyed
        );
        let pausing = request.state == EphemeralState::Pausing || request.state.paused();
        if !ending && !pausing && !request.state.running() {
            return Err(LeaseError::WrongAssignment);
        }
        let _lock = self.lock(lease.id)?;
        let path = self.root.join(format!("{}.json", lease.id));
        let fingerprint =
            Fingerprint::of(&serde_json::to_vec(&request.spec).map_err(io::Error::other)?);
        let now = self.clock_sample()?;
        if committed_now < lease.admitted_at || sampled_at > now {
            return Err(LeaseError::StaleRequest);
        }
        // This notice may be withdrawn. A priority pause needs the committed
        // Pausing state, and the notice must never arm a destructive timeout.
        let deadline = if lease.priority_interrupted {
            lease.deadline
        } else {
            lease
                .notice_deadline
                .map_or(lease.deadline, |notice| notice.min(lease.deadline))
        };
        let remaining = deadline.saturating_sub(committed_now);
        if lease.deadline > lease.max_deadline || lease.deadline < lease.admitted_at {
            return Err(LeaseError::StaleRequest);
        }
        let local = sampled_at
            .checked_add(Duration::from_secs(remaining))
            .ok_or(LeaseError::StaleRequest)?;
        let mut record = if let Some(record) = journal::read::<Record>(&path)? {
            if record.project != request.project
                || record.request_id != request.id
                || record.generation != request.generation
                || record.lease_id != lease.id
                || record.node != lease.node
                || record.spec != fingerprint
            {
                return Err(LeaseError::WrongAssignment);
            }
            if request.version < record.version
                || (request.version == record.version && deadline != record.cutoff.committed)
            {
                return Err(LeaseError::StaleRequest);
            }
            record
        } else {
            if pausing || (!ending && lease.resumed_until.is_some()) {
                // The directory with the journals can be missing for a while,
                // and its files come back with it. So this neither ends the
                // lease nor starts anew from the image, which would hide it.
                return if request.state.paused() || self.provider.remains(lease.id)?.processes {
                    Ok(LeaseProgress::Pending)
                } else {
                    Ok(LeaseProgress::Lost)
                };
            }
            if !ending && request.state != EphemeralState::Admitted {
                return Err(LeaseError::MissingJournal);
            }
            Record {
                project: request.project,
                request_id: request.id,
                generation: request.generation,
                lease_id: lease.id,
                node: lease.node,
                spec: fingerprint,
                version: request.version,
                owner: SupervisorToken::issue(),
                started_at: sampled_at,
                host_spec: if ending || lease.fenced || local <= now {
                    None
                } else {
                    Some(self.host_spec(request, lease.id)?)
                },
                cutoff: Cutoff {
                    committed: deadline,
                    local,
                    epoch: request.version,
                    pending: true,
                },
                phase: Phase::Preparing,
                restarted: false,
            }
        };
        record.restarted = lease.resumed_until.is_some();
        if pausing {
            let changed = request.version != record.version;
            record.version = request.version;
            // It can have been renewed since the last step.
            record.cutoff.committed = deadline;
            if changed
                || request.state == EphemeralState::Pausing
                || !matches!(record.phase, Phase::Kept(_))
            {
                return self.keep(&path, &mut record);
            }
            return Ok(LeaseProgress::Kept);
        }
        if let (Phase::Kept(instance), EphemeralState::Admitted) =
            (record.phase.clone(), request.state)
        {
            let remains = self.provider.remains(instance.id)?;
            if !(remains.record && remains.disk) {
                record.version = request.version;
                record.cutoff.committed = deadline;
                return self.keep(&path, &mut record);
            }
            // Files that were away and came back can still name an old run.
            Self::stop(&*self.provider.scoped(&record.owner), &instance, None)?;
            self.provider.keep(&instance, &record.owner)?;
            record.phase = Phase::Starting(instance);
            record.started_at = sampled_at;
            record.cutoff = Cutoff {
                committed: deadline,
                local,
                epoch: request.version,
                pending: true,
            };
            record.version = request.version;
            if local <= now {
                return self.keep(&path, &mut record);
            }
            journal::save(&path, &record)?;
            let instance = record.phase.instance().expect("just set");
            // The next step finds out what a failed start left.
            self.provider
                .start_paused(&instance, &record.owner, record.cutoff.local)?;
            let driver = self.provider.scoped(&record.owner);
            return self.recover_start(&*driver, &path, &mut record, instance);
        }
        let out_of_time = remaining == 0 || local <= now || record.cutoff.local <= now;
        let cleanup = ending || lease.fenced || out_of_time;
        let changed_deadline =
            request.version > record.version && deadline != record.cutoff.committed;
        if changed_deadline || (!cleanup && local < record.cutoff.local) {
            record.cutoff = Cutoff {
                committed: deadline,
                local,
                epoch: request.version,
                pending: true,
            };
        }
        record.version = request.version;
        if cleanup || matches!(record.phase, Phase::Removing { .. } | Phase::Removed) {
            if ending {
                self.remove(&path, &mut record)?;
                return Ok(LeaseProgress::Removed);
            }
            if request.state == EphemeralState::Ready && request.spec.pause_at_end {
                // Control pauses it before its deadline, but was away. It says
                // next whether the disk stays.
                return self.keep(&path, &mut record);
            }
            return self.give_up(&path, &mut record);
        }

        // A saved launch plan must still satisfy the current lease network policy.
        if matches!(record.phase, Phase::Preparing)
            && record
                .host_spec
                .as_ref()
                .is_some_and(|spec| spec.network != Network::None)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Linux microVM leases require a disconnected network",
            )
            .into());
        }

        journal::save(&path, &record)?;
        let driver = self.provider.scoped(&record.owner);
        match record.phase.clone() {
            Phase::Preparing => {
                if request.state != EphemeralState::Admitted {
                    return Err(LeaseError::MissingJournal);
                }
                let spec = record
                    .host_spec
                    .as_ref()
                    .ok_or(LeaseError::MissingJournal)?;
                let prepared = self.provider.prepare(
                    lease.id,
                    &record.owner,
                    spec,
                    request.spec.resources.disk_bytes,
                );
                let given_up = match prepared {
                    Err(DriverError::Refused(code)) if !passes(code) => Some(code),
                    Err(
                        DriverError::Refused(code)
                        | DriverError::Failed(code)
                        | DriverError::OutcomeUnknown(code),
                    ) => {
                        let tried = self.clock_sample()?.elapsed();
                        (tried.saturating_sub(record.started_at.elapsed()) >= PREPARE_LIMIT)
                            .then_some(code)
                    }
                    _ => None,
                };
                if let Some(code) = given_up {
                    self.remove(&path, &mut record)?;
                    return Err(LeaseError::Unstartable(code));
                }
                let instance = prepared?;
                record.host_spec = None;
                record.phase = Phase::Starting(instance.clone());
                journal::save(&path, &record)?;
                if self.clock_sample()? >= record.cutoff.local {
                    self.remove(&path, &mut record)?;
                    return Ok(LeaseProgress::Failed);
                }
                self.provider
                    .start_paused(&instance, &record.owner, record.cutoff.local)?;
                self.recover_start(&*driver, &path, &mut record, instance)
            }
            Phase::Starting(instance) => self.recover_start(&*driver, &path, &mut record, instance),
            Phase::Resuming { run, resumed_at } => {
                self.confirm_running(&*driver, &path, &mut record, run, resumed_at)
            }
            Phase::Running { run, startup } => {
                let observed = driver.observe(&run.instance)?;
                if observed.generation == Some(run.generation) && observed.state == VmState::Running
                {
                    self.arm(&*driver, &path, &mut record, &run)?;
                    return Ok(LeaseProgress::Ready { startup });
                }
                if request.spec.pause_at_end && self.clock_sample()? >= record.cutoff.local {
                    // Its time ran out during this step.
                    return self.keep(&path, &mut record);
                }
                self.finish_inactive(&path, &mut record, observed.state)
            }
            // Control believes that it runs: it heard late that a resumed one
            // was ready, its time was over here before a renewal arrived, or it
            // was restored from before the pause. The files are here, so it is
            // paused.
            Phase::Kept(_) => self.keep(&path, &mut record),
            Phase::Removing { .. } | Phase::Removed => unreachable!("cleanup handled above"),
        }
    }

    fn host_spec(&self, request: &EphemeralRequest, lease_id: Uuid) -> Result<VmSpec, LeaseError> {
        let invalid = LeaseError::Media(MediaRefusal::InvalidShape);
        request
            .spec
            .validate(request.project)
            .map_err(|_| LeaseError::Media(MediaRefusal::InvalidShape))?;
        let resources = request.spec.resources;
        if request.spec.workload_kind != WorkloadKind::General
            || request.spec.image_source != ImageSource::Installation
            || !request.spec.access.is_empty()
            || resources.gpu_memory_bytes != 0
            || resources.cpu_millicores == 0
            || !resources.cpu_millicores.is_multiple_of(1000)
            || resources.memory_bytes == 0
            || !resources.memory_bytes.is_multiple_of(MIB)
            || resources.disk_bytes == 0
            || !resources.disk_bytes.is_multiple_of(512)
        {
            return Err(invalid);
        }
        let architecture =
            spec::architecture(&request.spec.architecture).map_err(LeaseError::Media)?;
        let probe = self.probe()?;
        let vcpus = resources.cpu_millicores / 1000;
        let memory_mib = resources.memory_bytes / MIB;
        if !probe.architectures.contains(&architecture)
            || vcpus > u64::from(probe.limits.vcpus)
            || memory_mib > probe.limits.memory_mib
        {
            return Err(invalid);
        }
        let mut images = self.images.iter().filter(|image| {
            image.project == request.project
                && image.name == request.spec.image
                && image.architecture == architecture
        });
        let image = images
            .next()
            .ok_or(LeaseError::Media(MediaRefusal::ImageMissing))?;
        // The image starts Canaveral's agent and nothing before it.
        let Boot::Kernel {
            kernel,
            initrd: None,
            ..
        } = &image.media.boot
        else {
            return Err(invalid);
        };
        if images.next().is_some() {
            return Err(invalid);
        }
        Ok(VmSpec {
            architecture,
            vcpus: vcpus as u16,
            memory_mib,
            disk: image.media.disk.clone(),
            boot: Boot::Kernel {
                kernel: kernel.clone(),
                initrd: None,
                command_line: sandbox_command_line(lease_id),
            },
            network: Network::None,
            serial_log: true,
            agent_channel: true,
            additional_devices: Vec::new(),
        })
    }

    fn lock(&self, lease_id: Uuid) -> Result<File, LeaseError> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(
                self.root
                    .join(format!(".lock-{:02x}", lease_id.as_bytes()[0])),
            )?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(file)
    }

    fn recover_start(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        instance: InstanceHandle,
    ) -> Result<LeaseProgress, LeaseError> {
        let observed = driver.observe(&instance)?;
        if let (VmState::Paused, Some(generation)) = (observed.state, observed.generation) {
            let run = RunRef {
                instance,
                generation,
            };
            self.arm(driver, path, record, &run)?;
            // Preparing the disk can take longer than a boot, so the guest's
            // own time starts here.
            let resumed_at = self.clock_sample()?;
            record.phase = Phase::Resuming {
                run: run.clone(),
                resumed_at,
            };
            journal::save(path, record)?;
            driver.resume(&run)?;
            return self.confirm_running(driver, path, record, run, resumed_at);
        }
        self.finish_inactive(path, record, observed.state)
    }

    fn confirm_running(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        run: RunRef,
        resumed_at: ContinuousInstant,
    ) -> Result<LeaseProgress, LeaseError> {
        let observed = driver.observe(&run.instance)?;
        if observed.generation != Some(run.generation) || observed.state != VmState::Running {
            if observed.generation == Some(run.generation) && observed.state == VmState::Paused {
                // A resume may have been submitted before the crash. Never issue it twice.
                return self.give_up(path, record);
            }
            return self.finish_inactive(path, record, observed.state);
        }
        self.arm(driver, path, record, &run)?;
        let answered = self.provider.connect_agent(&run.instance, AGENT_TIMEOUT);
        let now = self.clock_sample()?.elapsed();
        if answered.is_err() {
            if now.saturating_sub(resumed_at.elapsed()) < BOOT_LIMIT {
                return Ok(LeaseProgress::Pending);
            }
            return self.give_up(path, record);
        }
        let startup = now.saturating_sub(record.started_at.elapsed());
        record.phase = Phase::Running { run, startup };
        journal::save(path, record)?;
        Ok(LeaseProgress::Ready { startup })
    }

    fn arm(
        &self,
        driver: &dyn Driver,
        path: &Path,
        record: &mut Record,
        run: &RunRef,
    ) -> Result<(), LeaseError> {
        if record.cutoff.local <= self.clock_sample()? {
            return Err(LeaseError::StaleRequest);
        }
        if record.cutoff.pending {
            driver.arm_deadline(run, record.cutoff.local, record.cutoff.epoch)?;
            record.cutoff.pending = false;
            journal::save(path, record)?;
        }
        Ok(())
    }

    fn finish_inactive(
        &self,
        path: &Path,
        record: &mut Record,
        state: VmState,
    ) -> Result<LeaseProgress, LeaseError> {
        match state {
            VmState::Stopped | VmState::ExitedUnverified => self.give_up(path, record),
            VmState::NotOwned if record.restarted => self.keep(path, record),
            VmState::NotOwned => Err(LeaseError::OwnershipUnconfirmed),
            _ => Ok(LeaseProgress::Pending),
        }
    }

    /// End a lease that cannot go on. A microVM that was paused before is
    /// paused again, and any other is removed.
    fn give_up(&self, path: &Path, record: &mut Record) -> Result<LeaseProgress, LeaseError> {
        if record.restarted {
            return self.keep(path, record);
        }
        self.remove(path, record)?;
        Ok(LeaseProgress::Failed)
    }

    /// Stop the microVM and keep its disk, if this host still has it.
    fn keep(&self, path: &Path, record: &mut Record) -> Result<LeaseProgress, LeaseError> {
        let instance = match &record.phase {
            Phase::Preparing | Phase::Removing { .. } | Phase::Removed => None,
            phase => phase.instance(),
        };
        let Some(instance) = instance else {
            self.remove(path, record)?;
            return Ok(LeaseProgress::Failed);
        };
        let remains = self.provider.remains(instance.id)?;
        if !remains.record {
            // Without its files only its watchdog can end what still runs, at
            // the latest at the deadline.
            if remains.processes {
                return Ok(LeaseProgress::Pending);
            }
            record.phase = Phase::Kept(instance);
        } else if !matches!(record.phase, Phase::Kept(_)) {
            let driver = self.provider.scoped(&record.owner);
            if driver.observe(&instance)?.state == VmState::Running {
                if let Err(error) = self.provider.rest(&instance, REST_LIMIT) {
                    tracing::warn!(condition = "microvm_pause_unclean", lease = %record.lease_id, ?error, "a microVM did not end its programs before its pause");
                }
            }
            Self::stop(&*driver, &instance, record.phase.generation())?;
            if remains.disk {
                self.provider.keep(&instance, &record.owner)?;
            }
            record.phase = Phase::Kept(instance);
        }
        journal::save(path, record)?;
        Ok(if remains.record && remains.disk {
            LeaseProgress::Kept
        } else {
            LeaseProgress::Lost
        })
    }

    /// Stop whatever runs of an instance, and prove it. `generation` is the
    /// run that the journal names.
    fn stop(
        driver: &dyn Driver,
        instance: &InstanceHandle,
        generation: Option<Uuid>,
    ) -> Result<(), LeaseError> {
        let observed = driver.observe(instance)?;
        // A kept instance has no run. The journal can still name its last one.
        if observed.state == VmState::Stopped && observed.generation.is_none() {
            return Ok(());
        }
        if observed.state == VmState::NotOwned
            || generation.is_some_and(|generation| observed.generation != Some(generation))
        {
            return Err(LeaseError::OwnershipUnconfirmed);
        }
        if observed.state == VmState::Stopped {
            return Ok(());
        }
        let generation = observed
            .generation
            .ok_or(LeaseError::OwnershipUnconfirmed)?;
        let run = RunRef {
            instance: instance.clone(),
            generation,
        };
        let stopped = match observed.state {
            VmState::ExitedUnverified => StopOutcome::ExitedUnverified,
            _ => driver.force_stop(&run)?,
        };
        match stopped {
            StopOutcome::Stopped => (),
            StopOutcome::ExitedUnverified => driver.acknowledge_exit(&run)?,
            _ => return Err(LeaseError::OwnershipUnconfirmed),
        }
        let proof = driver.observe(instance)?;
        if proof.state != VmState::Stopped || proof.generation != Some(generation) {
            return Err(LeaseError::OwnershipUnconfirmed);
        }
        Ok(())
    }

    fn remove(&self, path: &Path, record: &mut Record) -> Result<(), LeaseError> {
        if matches!(record.phase, Phase::Removed) {
            return Ok(());
        }
        let expected = record.phase.instance();
        let generation = record.phase.generation();
        record.phase = Phase::Removing {
            instance: expected.clone(),
            generation,
        };
        journal::save(path, record)?;
        let remains = self.provider.remains(record.lease_id)?;
        if remains.processes && !remains.record {
            // Its files are lost. Its watchdog ends it at its deadline.
            return Err(LeaseError::OwnershipUnconfirmed);
        }
        if let Some(instance) = self
            .provider
            .recover_for_cleanup(record.lease_id, &record.owner)?
        {
            if instance.id != record.lease_id || expected.is_some_and(|handle| handle != instance) {
                return Err(LeaseError::OwnershipUnconfirmed);
            }
            let driver = self.provider.scoped(&record.owner);
            Self::stop(&*driver, &instance, generation)?;
            driver.destroy(&instance)?;
        }
        record.phase = Phase::Removed;
        journal::save(path, record)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
