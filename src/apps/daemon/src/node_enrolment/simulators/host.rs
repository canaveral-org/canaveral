//! The simulators on this Mac: what its owner lends, and each lease's record
//! and device. A record is written before its simulator is made and goes last,
//! so a restarted daemon finds every simulator it started.

use super::*;
use canaveral_domain::EphemeralRequest;
use canaveral_mobile::{
    Arch, Assignment, Code, CommandRunner, Desired, Ended, Grant, IosConfig, IosDevice, IosDriver,
    IosImage, MobileError, NativeHost, Phase, ProcessRunner,
};
use canaveral_mobile_control::SimulatorControl;
use canaverald::compute::ios::{assignment_context, remove_ended};
use std::{io::Read, path::PathBuf};

const SETTINGS: &str = "simulators.json";
const RECORDS: &str = "simulators";
const SETTINGS_BYTES: u64 = 64 * 1024;

/// How long a granted lease may take to get a running simulator, waiting for
/// memory included.
const START: u64 = 5 * 60;
/// The last moments of a lease, in which its end is no failure.
const ENDING: Duration = Duration::from_secs(2);

/// What the Mac's owner agreed to. Only the daemon's own account can write it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Settings {
    pub(super) enabled: bool,
    /// The simulators themselves. Their control sockets need a short path.
    pub(super) storage: PathBuf,
    pub(super) idb: PathBuf,
    pub(super) idb_companion: PathBuf,
    pub(super) devices: BTreeSet<String>,
}

impl Settings {
    /// `None` until the owner turned simulators on for the first time.
    pub(super) fn read(state_dir: &Path) -> Result<Option<Self>, Failure> {
        let unreadable = |error: std::io::Error| {
            tracing::error!(%error, "could not read the simulator settings");
            local("simulator_settings_unreadable")
        };
        let file = match private_file::open_private(&state_dir.join(SETTINGS), false) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unreadable(error)),
        };
        let mut content = String::new();
        file.take(SETTINGS_BYTES)
            .read_to_string(&mut content)
            .map_err(unreadable)?;
        serde_json::from_str(&content)
            .map(Some)
            .map_err(|_| local("simulator_settings_invalid"))
    }

    pub(super) fn write(&self, state_dir: &Path) -> Result<(), Failure> {
        let content = serde_json::to_vec_pretty(self).expect("settings are JSON");
        private_file::write_durable(&state_dir.join(SETTINGS), &content, true)
            .map_err(|_| local("simulator_settings_unwritable"))
    }

    fn config(&self) -> IosConfig {
        let environment = ["HOME", "USER", "TMPDIR"]
            .into_iter()
            .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
            .chain([("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into())])
            .collect();
        let lent = self.devices.iter().filter(|_| self.enabled);
        IosConfig {
            storage: self.storage.join("devices"),
            journals: self.storage.join("removals"),
            xcrun: "/usr/bin/xcrun".into(),
            idb: self.idb.clone(),
            idb_companion: self.idb_companion.clone(),
            environment,
            images: lent
                .filter_map(|name| IosDevice::from_name(name))
                .map(|device| IosImage {
                    device,
                    arch: ARCH,
                    shared_host: true,
                })
                .collect(),
        }
    }
}

const ARCH: Arch = if cfg!(target_arch = "aarch64") {
    Arch::Arm64
} else {
    Arch::Amd64
};

/// A clock that runs on while the Mac sleeps, so a nap never lengthens a lease.
pub(super) fn continuous() -> Duration {
    use rustix::time::{clock_gettime, ClockId};
    #[cfg(target_os = "linux")]
    let clock = ClockId::Boottime;
    #[cfg(not(target_os = "linux"))]
    let clock = ClockId::Monotonic;
    let now = clock_gettime(clock);
    Duration::new(
        now.tv_sec.unsigned_abs(),
        u32::try_from(now.tv_nsec).unwrap_or_default(),
    )
}

pub(super) struct Host {
    driver: IosDriver,
    /// What the owner had set when this was opened.
    settings: Settings,
    state_dir: PathBuf,
    records: PathBuf,
}

type Simulator = Assignment<IosDevice>;

impl Host {
    pub(super) fn native(state_dir: &Path, settings: &Settings) -> Result<Self, Failure> {
        // This program is its own lease helper; see `main`.
        let helper = std::env::current_exe().map_err(|_| local("simulator_helper_missing"))?;
        let native = NativeHost::new(helper).map_err(failure)?;
        Self::open(
            state_dir,
            settings,
            Arc::new(ProcessRunner),
            Arc::new(native),
        )
    }

    pub(super) fn open(
        state_dir: &Path,
        settings: &Settings,
        commands: Arc<dyn CommandRunner>,
        native: Arc<dyn canaveral_mobile::Host>,
    ) -> Result<Self, Failure> {
        let records = state_dir.join(RECORDS);
        private_file::private_state_dir(&records)
            .map_err(|_| local("simulator_records_unavailable"))?;
        Ok(Self {
            driver: IosDriver::new(settings.config(), commands, native).map_err(failure)?,
            settings: settings.clone(),
            state_dir: state_dir.to_owned(),
            records,
        })
    }

    /// Every device that the owner lends and this Mac can run.
    pub(super) fn devices(&self) -> Result<BTreeSet<String>, Failure> {
        let offers = self.driver.offers().map_err(failure)?;
        Ok(offers
            .into_iter()
            .filter(|offer| offer.missing.is_none())
            .map(|offer| offer.device.name())
            .collect())
    }

    /// Every device that this Mac could lend.
    pub(super) fn installed(&self) -> Result<BTreeSet<String>, Failure> {
        let installed = self.driver.installed().map_err(failure)?;
        Ok(installed.iter().map(IosDevice::name).collect())
    }

    /// The memory in MiB for a new simulator, or none while the Mac is short of
    /// it or does not say.
    pub(super) fn free_memory(&self) -> u64 {
        self.driver.available_memory().unwrap_or_else(|error| {
            tracing::debug!(%error, "no memory for a new simulator");
            0
        })
    }

    pub(super) fn record(&self, lease: Uuid) -> PathBuf {
        self.records.join(format!("{lease}.json"))
    }

    fn read(&self, lease: Uuid) -> std::io::Result<Option<Simulator>> {
        match private_file::read(&self.record(lease)) {
            Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Every lease this Mac has a record of.
    pub(super) fn leases(&self) -> Vec<Uuid> {
        std::fs::read_dir(&self.records)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.strip_suffix(".json")?.parse().ok()
            })
            .collect()
    }

    /// What the borrower of a ready simulator does with it.
    pub(super) fn control(&self, lease: Uuid) -> Result<SimulatorControl, MobileError> {
        let held = self.held(lease)?;
        let target = self.driver.target(&held)?;
        let tools = self.driver.tools(&held, &target)?;
        Ok(SimulatorControl::new(target, tools))
    }

    /// Whether a lease still has its simulator.
    pub(super) fn lent(&self, lease: Uuid) -> Result<(), MobileError> {
        self.driver.lent(&self.held(lease)?)
    }

    fn held(&self, lease: Uuid) -> Result<Simulator, MobileError> {
        let missing = || MobileError::new(Code::LeaseEnded, "There is no such simulator.");
        self.read(lease)
            .map_err(|error| MobileError::new(Code::Storage, format!("record: {error}")))?
            .ok_or_else(missing)
    }

    /// Brings one lease closer to what control says about it.
    pub(super) fn step(
        &self,
        node: NodeActor,
        request: &EphemeralRequest,
        at: Timestamp,
        sampled: Duration,
    ) -> Option<LeaseOutcome> {
        let lease = request.lease?;
        let known = match self.read(lease.id) {
            Ok(known) => known,
            Err(error) => {
                tracing::warn!(condition = "simulator_record_unreadable", lease = %lease.id, %error, "a simulator lease waits for its record");
                return None;
            }
        };
        if !request.state.running() {
            // Without a record nothing was ever started for this lease.
            let Some(simulator) = known else {
                return Some(LeaseOutcome::Removed);
            };
            return match remove_ended(&self.driver, node, request, &simulator) {
                Ok(removed) => removed.map(|_| LeaseOutcome::Removed),
                Err(error) => unfinished(lease.id, &error),
            };
        }
        let starting = request.state == EphemeralState::Admitted;
        let simulator = match known {
            Some(simulator) => simulator,
            None if starting => match self.begin(request, lease.id) {
                Ok(simulator) => simulator?,
                Err(outcome) => return Some(outcome),
            },
            None => return Some(LeaseOutcome::Failed),
        };
        let deadline = lease
            .notice_deadline
            .map_or(lease.deadline, |notice| notice.min(lease.deadline));
        let remaining = || {
            Duration::from_secs(deadline.saturating_sub(at))
                .saturating_sub(continuous().saturating_sub(sampled))
        };
        // Its supervisor ends it now. Control says next whether time was up or
        // the lease was renewed.
        if remaining() < ENDING {
            return None;
        }
        let grant = || Grant {
            lease: lease.id,
            revision: request.version,
            remaining_seconds: remaining().as_secs_f64(),
            fenced: lease.fenced,
        };
        let late = starting && at.saturating_sub(lease.admitted_at) > START;
        let reason = match self.driver.reconcile(&simulator, Desired::Running, &grant) {
            Ok(report) => match report.phase {
                Phase::Ready => return starting.then_some(LeaseOutcome::Ready),
                Phase::Starting if !late => return None,
                _ => report.detail,
            },
            Err(error) if !late && passing(&error) => return None,
            Err(error) => error.message,
        };
        match self.driver.remove(&simulator, lease.id, Ended::Failed) {
            Ok(()) => {
                tracing::warn!(condition = "simulator_failed", lease = %lease.id, reason, "a borrowed simulator ended early and is removed");
                Some(LeaseOutcome::Failed)
            }
            Err(error) => unfinished(lease.id, &error),
        }
    }

    /// Records a new lease. `Ok(None)` when the record could not be written yet, or when
    /// the owner changed the settings since this turn began.
    fn begin(
        &self,
        request: &EphemeralRequest,
        lease: Uuid,
    ) -> Result<Option<Simulator>, LeaseOutcome> {
        let Some(device) = IosDevice::from_name(&request.spec.image) else {
            return Err(LeaseOutcome::Failed);
        };
        let whole = |amount: u64, unit: u64| {
            u32::try_from(amount.div_ceil(unit))
                .unwrap_or(u32::MAX)
                .max(1)
        };
        let resources = request.spec.resources;
        let simulator = Assignment {
            machine_id: lease,
            lease,
            context: assignment_context(request),
            arch: ARCH,
            device,
            resources: canaveral_mobile::Resources {
                cpu: whole(resources.cpu_millicores, 1000),
                memory_mib: whole(resources.memory_bytes, 1 << 20),
                disk_gib: whole(resources.disk_bytes, 1 << 30),
            },
        };
        let content = serde_json::to_vec(&simulator).expect("an assignment is JSON");
        match private_file::write_durable(&self.record(lease), &content, false) {
            Ok(()) => {
                // Turning them off changes the settings first and then looks for records.
                // So either that finds this record, or this finds the new settings. The
                // same goes for a new folder. The next turn follows the new settings.
                let settings = Settings::read(&self.state_dir);
                let same = matches!(settings, Ok(Some(settings)) if settings == self.settings);
                Ok((same && self.settings.enabled).then_some(simulator))
            }
            Err(error) => {
                tracing::warn!(condition = "simulator_record_unwritable", %lease, %error, "a simulator lease waits for its record");
                Ok(None)
            }
        }
    }

    /// Removes what is left of a lease that control no longer knows.
    pub(super) fn forget(&self, lease: Uuid) {
        let gone = || -> Result<(), MobileError> {
            if let Some(simulator) = self.read(lease).map_err(unreadable)? {
                self.driver.remove(&simulator, lease, Ended::Expired)?;
                self.driver.forget(&simulator)?;
                private_file::remove_durable(&self.record(lease)).map_err(unreadable)?;
            }
            Ok(())
        };
        if let Err(error) = gone() {
            unfinished(lease, &error);
        }
    }

    /// Ends and removes every simulator, whatever control says about it. Returns the
    /// leases of which something may be left, and why. Repeat it until there are none.
    /// The records stay, because control still asks about them.
    pub(super) fn withdraw(&self) -> Vec<(Uuid, MobileError)> {
        let end = |lease| -> Result<(), MobileError> {
            if let Some(simulator) = self.read(lease).map_err(unreadable)? {
                // Unlike the removal, this ends the access also while a step holds the lock.
                self.driver.stop(&simulator)?;
                self.driver.remove(&simulator, lease, Ended::Failed)?;
            }
            Ok(())
        };
        let leases = self.leases().into_iter();
        leases
            .filter_map(|lease| Some((lease, end(lease).err()?)))
            .collect()
    }
}

/// Whether a later look at the same simulator can still find it well.
fn passing(error: &MobileError) -> bool {
    error.retryable() || matches!(error.code, Code::CommandUnknown | Code::Storage)
}

/// The removal is repeated until it is proven, so this only says what it waits for.
fn unfinished(lease: Uuid, error: &MobileError) -> Option<LeaseOutcome> {
    if !error.retryable() {
        tracing::warn!(condition = "simulator_removal_waiting", %lease, %error, "a simulator could not be removed yet");
    }
    None
}

fn unreadable(error: std::io::Error) -> MobileError {
    MobileError::new(Code::Storage, format!("record: {error}"))
}

fn failure(error: MobileError) -> Failure {
    Failure::Startup(error.message)
}
