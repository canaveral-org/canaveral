use super::*;
#[cfg(any(target_os = "linux", test))]
use canaveral_supervisor::{BootClock, Instant};
#[cfg(any(target_os = "linux", test))]
use canaverald::control_renewal::{AuthorityEpoch, roster_from_verified_checkpoint};
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::sync::atomic::Ordering;
#[cfg(any(target_os = "linux", test))]
use std::sync::atomic::{AtomicBool, AtomicU64};

pub(super) use canaveral_domain::HOST_EXECUTION_SLOTS;

const QUEUE: &str = "CANAVERAL_HOST_EXECUTOR_QUEUE";
const SOCKET: &str = "CANAVERAL_HOST_EXECUTOR_SOCKET";

/// Whether this daemon hands containers to a host executor.
pub(crate) fn is_configured() -> bool {
    [QUEUE, SOCKET]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

#[cfg(target_os = "linux")]
pub(super) use socket::{configured, tunnel_call};
#[cfg(target_os = "linux")]
pub(super) mod tunnel;

/// The daemon's side of the socket, for a fixture with one account.
#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
pub(super) fn socket_fixture(socket: PathBuf) -> Box<dyn placement::Executor> {
    Box::new(socket::Client::new(
        socket,
        rustix::process::geteuid().as_raw(),
    ))
}
#[cfg(any(target_os = "linux", test))]
use std::{collections::BTreeSet, future::Future, pin::Pin};

/// What the threads of this executor got done, for a check of whether it works.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct Turns {
    /// Finished passes over the queue.
    passes: AtomicU64,
    /// Finished looks at containerd, and whether the last one could use it. That
    /// also counts while the system withholds the runtime.
    looks: AtomicU64,
    containers: AtomicBool,
    /// The last look that somebody asked for found a namespace that a start would
    /// accept, or none yet.
    owns: AtomicBool,
    /// Somebody waits for the next look.
    asked: AtomicBool,
}

#[cfg(target_os = "linux")]
impl Turns {
    fn passed(&self) {
        self.passes.fetch_add(1, Ordering::SeqCst);
    }

    fn looked(&self, works: bool) {
        self.containers.store(works, Ordering::SeqCst);
        self.looks.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(any(target_os = "linux", test))]
/// Durable handoff between the enrolment daemon and the separate supervisor.
/// The daemon can queue committed work and observe results.
#[derive(Clone)]
pub(crate) struct Queue {
    root: PathBuf,
    /// Holds the rows that only count in this boot. It is in memory, and both
    /// processes derive it from the queue directory, so neither has to be
    /// told where it is.
    live: PathBuf,
    subject: SubjectId,
    clock: Option<Arc<BootClock>>,
    turns: Arc<Turns>,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Intent {
    installation: Uuid,
    pub(super) generation: Uuid,
    dispatch: RemoteDispatch,
    /// The spec features this work needs. An executor from before this field
    /// refuses the whole intent, where it would drop a setting it cannot read.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    requires: BTreeSet<String>,
}

/// The server that this executor runs for a plugin. Work for a plugin that it
/// does not have never reaches it: the plugin's name is a required feature.
#[cfg(any(target_os = "linux", test))]
fn server(plugin: &PluginName) -> Option<&'static canaveral_plugin::Server> {
    canaveral_plugins::registry().get(plugin.as_str())?.server
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Availability {
    /// Nobody provided this runtime, which is a normal state.
    #[default]
    Absent,
    Ready,
    Broken,
}

/// What this executor can run now, and so what it tells its daemon.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
pub(super) struct Offer {
    containers: Availability,
    machines: Availability,
    /// The machine has a checked way to the internet.
    internet: bool,
    /// It can move volumes.
    moves: bool,
}

#[cfg(any(target_os = "linux", test))]
impl Offer {
    /// Why this host starts no such workload now.
    fn refusal(&self, machine: bool) -> Option<&'static str> {
        let runtime = if machine {
            self.machines
        } else {
            self.containers
        };
        match (runtime, machine) {
            (Availability::Ready, _) => None,
            (Availability::Absent, false) => Some("host_executor_container_runtime_absent"),
            (Availability::Broken, false) => Some("host_executor_container_runtime_broken"),
            (Availability::Absent, true) => Some("host_executor_vm_runtime_absent"),
            (Availability::Broken, true) => Some("host_executor_vm_runtime_broken"),
        }
    }
}

/// Every feature this executor carries out now, and each runtime it lacks.
#[cfg(any(target_os = "linux", test))]
fn features(offer: Offer) -> BTreeSet<String> {
    let follows = traces_disks(std::path::Path::new("/sys/block"));
    #[cfg(target_os = "linux")]
    let follows = follows && !canaveral_volume::linux::locked_down();
    let containers = offer.containers == Availability::Ready;
    let machines = offer.machines == Availability::Ready;
    let either = containers || machines;
    let missing = |runtime, absent, broken| match runtime {
        Availability::Absent => Some(absent),
        Availability::Broken => Some(broken),
        Availability::Ready => None,
    };
    SERVICE_FEATURES
        .into_iter()
        // A host with only virtual machines follows a new control node too.
        .filter(|name| containers || *name == EXECUTOR_CONTROL_CHANGE_FEATURE)
        .chain(either.then_some(VOLUME_SNAPSHOT_FEATURE))
        .chain((either && follows).then_some(VOLUME_SNAPSHOT_FOLLOW_FEATURE))
        .chain((either && offer.moves).then_some(VOLUME_MOVE_FEATURE))
        .chain((containers && offer.internet).then_some(INTERNET_READY_FEATURE))
        .chain(machines.then_some(LINUX_VM_FEATURE))
        .chain(missing(
            offer.containers,
            CONTAINER_RUNTIME_ABSENT,
            CONTAINER_RUNTIME_BROKEN,
        ))
        .chain(missing(
            offer.machines,
            VM_RUNTIME_ABSENT,
            VM_RUNTIME_BROKEN,
        ))
        .chain(
            canaveral_plugins::registry()
                .iter()
                .filter(|plugin| containers && plugin.server.is_some())
                .map(|plugin| plugin.name),
        )
        .map(String::from)
        .chain(canaverald::software::feature_names(NodeSoftware::EXECUTOR))
        .collect()
}

/// The kernel can say what is written to a disk. Not every kernel is built
/// with that.
#[cfg(any(target_os = "linux", test))]
fn traces_disks(disks: &std::path::Path) -> bool {
    std::fs::read_dir(disks).is_ok_and(|disks| {
        disks
            .flatten()
            .any(|disk| disk.path().join("trace").is_dir())
    })
}

/// Tells the daemon beside this executor which features it has.
#[cfg(any(target_os = "linux", test))]
pub(super) fn publish_features(queue: &std::path::Path, offer: Offer) -> Result<(), Failure> {
    save(
        &queue.join(canaverald::EXECUTOR_FEATURES_FILE),
        &features(offer),
        true,
    )
}

#[cfg(any(target_os = "linux", test))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    work: PermanentWork,
    generation: Uuid,
    boot: Uuid,
    valid_through: Instant,
    result: RemoteResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    condition: Option<String>,
}

/// How long the supervisor's last look at a running task counts. It extends a
/// durable `Started` receipt of the same execution and proves nothing alone.
/// The supervisor renews it several times a second and it only counts in the
/// boot that wrote it, so it is never flushed to the disk.
#[cfg(any(target_os = "linux", test))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Running {
    work: PermanentWork,
    generation: Uuid,
    boot: Uuid,
    valid_through: Instant,
}

#[cfg(any(target_os = "linux", test))]
const LIVE_ROOT: &str = "/run/canaveral-executor";

#[cfg(any(target_os = "linux", test))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalAck {
    work: PermanentWork,
    generation: Uuid,
}

#[cfg(any(target_os = "linux", test))]
const RENEWAL_RECORDING_FAILED: &str = "host_executor_renewal_recording_failed";

#[cfg(any(target_os = "linux", test))]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenewalStatus {
    work: PermanentWork,
    generation: Uuid,
    condition: Option<String>,
    recording_failures: u64,
}

#[cfg(any(target_os = "linux", test))]
impl Queue {
    #[cfg(target_os = "linux")]
    pub(super) fn open(root: PathBuf, subject: SubjectId) -> Result<Self, Failure> {
        let clock =
            BootClock::open().ok_or_else(|| local("host_executor_boot_clock_unavailable"))?;
        Self::open_with_clock(root, subject, Some(Arc::new(clock)))
    }

    fn open_with_clock(
        root: PathBuf,
        subject: SubjectId,
        clock: Option<Arc<BootClock>>,
    ) -> Result<Self, Failure> {
        private_file::private_state_dir(&root)
            .map_err(|_| local("host_executor_private_queue_unavailable"))?;
        use std::os::unix::fs::MetadataExt;
        let queue = root
            .metadata()
            .map_err(|_| local("host_executor_private_queue_unavailable"))?;
        let live = if cfg!(test) {
            root.with_extension("live")
        } else {
            // A wiped and newly enrolled node can get the same inode again.
            Path::new(LIVE_ROOT).join(format!(
                "{}-{}-{}",
                subject.installation_id,
                queue.dev(),
                queue.ino()
            ))
        };
        Ok(Self {
            root,
            live,
            subject,
            clock,
            turns: Arc::default(),
        })
    }

    #[cfg(test)]
    pub(super) fn test_queue(root: PathBuf, subject: SubjectId) -> Self {
        Self::open_with_clock(root, subject, Some(Arc::new(BootClock::open().unwrap()))).unwrap()
    }

    #[cfg(test)]
    pub(super) fn record_test_observation(
        &self,
        dispatch: &RemoteDispatch,
        report: Option<ServiceProbeReport>,
    ) {
        let intent = self.intent(dispatch).unwrap().expect("executor intent");
        let (boot, at) = self.sample().unwrap();
        save(
            &self.path(dispatch.work, "receipt"),
            &Receipt {
                work: dispatch.work,
                generation: intent.generation,
                boot,
                valid_through: Instant(at.0 + 30_000_000_000),
                result: RemoteResult::Started,
                condition: None,
            },
            true,
        )
        .unwrap();
        if let Some(report) = report {
            probes::record_test_sample(self, &intent, boot, at, report);
        }
    }

    pub(super) fn sample(&self) -> Option<(Uuid, Instant)> {
        self.clock.as_ref()?.sample_non_decreasing()
    }

    fn path(&self, work: PermanentWork, suffix: &str) -> PathBuf {
        self.root.join(format!("{}-{suffix}.json", work.permit.id))
    }

    fn live_path(&self, work: PermanentWork, suffix: &str) -> PathBuf {
        self.live.join(format!("{}-{suffix}.json", work.permit.id))
    }

    /// Where the project networks keep renewed deadlines.
    #[cfg(target_os = "linux")]
    fn live_network(&self) -> Option<PathBuf> {
        private_file::private_state_dir(&self.live).ok()?;
        Some(self.live.join("network"))
    }

    fn write_live(
        &self,
        work: PermanentWork,
        suffix: &str,
        row: &impl Serialize,
    ) -> std::io::Result<()> {
        private_file::private_state_dir(&self.live)?;
        private_file::write_volatile(&self.live_path(work, suffix), &serde_json::to_vec(row)?)
    }

    /// Saves a row that a reboot makes worthless, in memory where that is
    /// possible and otherwise durably.
    fn save_live(
        &self,
        work: PermanentWork,
        suffix: &str,
        row: &impl Serialize,
    ) -> Result<(), Failure> {
        if self.write_live(work, suffix, row).is_ok() {
            return Ok(());
        }
        // Readers prefer the row in memory, so an old one must not stay.
        let live = self.live_path(work, suffix);
        if private_file::remove(&live).is_err() && live.symlink_metadata().is_ok() {
            return Err(local("host_executor_live_row_unavailable"));
        }
        save(&self.path(work, suffix), row, true)
    }

    /// A directory for one execution's supervisor record. It only counts in
    /// this boot: a restarted executor reads it to go on with a container
    /// that still runs, and can only clean up one that does not.
    fn live_execution(&self, generation: Uuid) -> std::io::Result<PathBuf> {
        let directory = self.live.join(generation.to_string());
        private_file::private_state_dir(&directory)?;
        Ok(directory)
    }

    fn load_live<T: DeserializeOwned>(
        &self,
        work: PermanentWork,
        suffix: &str,
    ) -> Result<Option<T>, Failure> {
        match load(&self.live_path(work, suffix)) {
            Ok(Some(row)) => Ok(Some(row)),
            _ => load(&self.path(work, suffix)),
        }
    }

    pub(super) fn intent(&self, dispatch: &RemoteDispatch) -> Result<Option<Intent>, Failure> {
        let intent = self.bound_intent(dispatch)?;
        if intent.as_ref().is_some_and(|intent| {
            container_launch_digest(&intent.dispatch.spec, &intent.dispatch.images)
                != container_launch_digest(&dispatch.spec, &dispatch.images)
        }) {
            return Err(local("host_executor_work_conflict"));
        }
        Ok(intent)
    }

    fn bound_intent(&self, dispatch: &RemoteDispatch) -> Result<Option<Intent>, Failure> {
        if dispatch.work.node() != self.subject.actor()
            || dispatch.work.permit.reservation_revision.is_none()
            || dispatch.assignment_id
                != permanent_assignment(dispatch.work.object, dispatch.work.replica)
            || !matches!(
                dispatch.spec.workload,
                PermanentConfig::Service(_) | PermanentConfig::Vm(_)
            )
        {
            return Err(local("host_executor_wrong_work"));
        }
        let intent: Option<Intent> = load(&self.path(dispatch.work, "intent"))?;
        match intent {
            Some(intent)
                if intent.installation == self.subject.installation_id
                    && intent.dispatch.work == dispatch.work
                    && intent.dispatch.assignment_id == dispatch.assignment_id
                    && !intent.generation.is_nil() =>
            {
                Ok(Some(intent))
            }
            None => Ok(None),
            Some(_) => Err(local("host_executor_work_conflict")),
        }
    }

    fn enqueue(&self, dispatch: &RemoteDispatch) -> Result<(), Failure> {
        if Self::is_cleanup_dispatch(dispatch) {
            return Err(local("host_executor_cleanup_only"));
        }
        if self.intent(dispatch)?.is_some() {
            return Ok(());
        }
        let intent = Intent {
            requires: match &dispatch.spec.workload {
                PermanentConfig::Service(service) => service
                    .required_features()
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                PermanentConfig::Vm(_) => [LINUX_VM_FEATURE.to_owned()].into(),
                PermanentConfig::Route(_) => return Err(local("host_executor_wrong_work")),
            },
            installation: self.subject.installation_id,
            generation: Uuid::new_v4(),
            dispatch: RemoteDispatch {
                progress: None,
                ..dispatch.clone()
            },
        };
        save(&self.path(dispatch.work, "intent"), &intent, false)
    }

    fn refuse(&self, intent: &Intent, condition: &str) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let reason = match condition {
            "host_executor_execution_capacity" => RemoteRefusal::ExecutorCapacity,
            "host_executor_slot_held" => RemoteRefusal::ExecutorSlotHeld,
            _ => RemoteRefusal::ExecutorRefused,
        };
        tracing::warn!(
            condition,
            permit = work.permit.id,
            "host executor refused a launch"
        );
        save(
            &self.path(work, "receipt"),
            &Receipt {
                work,
                generation: intent.generation,
                boot: Uuid::nil(),
                valid_through: Instant(0),
                result: RemoteResult::Refused { reason },
                condition: Some(condition.to_owned()),
            },
            true,
        )
    }

    fn refuse_unstarted(&self, intent: &Intent, condition: &str) -> Result<(), Failure> {
        let path = self.path(intent.dispatch.work, "execution");
        // A refusal is terminal only while this intent has never had a cut.
        // Creating it exclusively also protects a cut that raced the check.
        let mut cut = recovery::Cut::<()>::new(intent.generation);
        cut.refusal = Some(condition.to_owned());
        save(&path, &cut, false)?;
        self.finish_refusal(intent, &mut cut)
    }

    /// Goes on with a refusal that stopped halfway. It needs no runtime, as
    /// nothing was made for this work. Says nothing of any other cut.
    fn finish_refusal<A: Serialize>(
        &self,
        intent: &Intent,
        cut: &mut recovery::Cut<A>,
    ) -> Result<(), Failure> {
        let Some(condition) = cut.refusal.clone().filter(|_| !cut.may_have_started) else {
            return Ok(());
        };
        let made = self.root.join(intent.generation.to_string());
        if cut.attach_issued || cut.attachment.is_some() || made.symlink_metadata().is_ok() {
            return Ok(());
        }
        self.refuse(intent, &condition)?;
        cut.done = true;
        save(&self.path(intent.dispatch.work, "execution"), cut, true)
    }

    /// Every permit with an intent or a cut left here, readable or not.
    /// Nothing runs or cleans up without one. A late observation can leave
    /// another file behind for good.
    #[cfg(any(target_os = "linux", test))]
    fn known_permits(&self) -> Result<std::collections::BTreeSet<u64>, Failure> {
        let failed = |_| local("host_executor_queue_scan_failed");
        let mut permits = std::collections::BTreeSet::new();
        for row in std::fs::read_dir(&self.root).map_err(failed)? {
            let name = row.map_err(failed)?.file_name();
            permits.extend(
                name.to_str()
                    .and_then(|name| {
                        name.strip_suffix("-intent.json")
                            .or_else(|| name.strip_suffix("-execution.json"))
                    })
                    .and_then(|permit| permit.parse::<u64>().ok()),
            );
        }
        Ok(permits)
    }

    fn queued_intents(&self) -> Result<Vec<Intent>, Failure> {
        let mut intents = Vec::new();
        for row in
            std::fs::read_dir(&self.root).map_err(|_| local("host_executor_queue_scan_failed"))?
        {
            let row = match row {
                Ok(row) => row,
                Err(error) => {
                    tracing::warn!(condition = "host_executor_queue_row_invalid", kind = ?error.kind());
                    continue;
                }
            };
            let name = row.file_name();
            if let Some(permit) = name.to_str().and_then(|name| {
                name.strip_suffix("-execution.json")
                    .or_else(|| name.strip_suffix("-terminal-ack.json"))?
                    .parse::<u64>()
                    .ok()
            }) {
                if let Err(error) = self.prune_completed_orphan(permit) {
                    tracing::debug!(condition = "host_executor_prune_deferred", permit, %error);
                }
                continue;
            }
            let Some(permit) = name
                .to_str()
                .and_then(|name| name.strip_suffix("-intent.json"))
            else {
                continue;
            };
            let path = row.path();
            match load::<Intent>(&path) {
                Ok(Some(intent))
                    if self.path(intent.dispatch.work, "intent") == path
                        && intent.requires.iter().all(|feature| {
                            features(Offer {
                                containers: Availability::Ready,
                                machines: Availability::Ready,
                                internet: true,
                                moves: true,
                            })
                            .contains(feature.as_str())
                        })
                        && self
                            .intent(&intent.dispatch)
                            .is_ok_and(|saved| saved.as_ref() == Some(&intent)) =>
                {
                    intents.push(intent);
                }
                _ => tracing::debug!(
                    condition = "host_executor_queue_row_invalid",
                    permit = permit.parse::<u64>().ok(),
                    "invalid container intent"
                ),
            }
        }
        intents.sort_unstable_by_key(|intent| intent.dispatch.work.permit.id);
        Ok(intents)
    }

    #[cfg(test)]
    pub(crate) fn fixture_attachment_committed(
        &self,
        work: PermanentWork,
        generation: Uuid,
    ) -> Result<bool, Failure> {
        Ok(
            load::<recovery::Cut<serde_json::Value>>(&self.path(work, "execution"))?.is_some_and(
                |cut| {
                    cut.generation == generation
                        && cut.attach_issued
                        && cut.attachment.is_some()
                        && !cut.done
                },
            ),
        )
    }

    fn prune_completed_orphan(&self, permit: u64) -> Result<(), Failure> {
        if !self
            .root
            .join(format!("{permit}-intent.json"))
            .symlink_metadata()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        let cut = self.root.join(format!("{permit}-execution.json"));
        // A prune removes the intent only after checking retirement and
        // removing sidecars. Keep the done cut until the final unlink.
        if load::<recovery::Cut<serde_json::Value>>(&cut)?.is_none_or(|cut| cut.done) {
            for path in [self.root.join(format!("{permit}-terminal-ack.json")), cut] {
                private_file::remove_durable(&path)
                    .map_err(|_| local("host_executor_prune_failed"))?;
            }
        }
        Ok(())
    }

    fn retirement_confirmed(&self, intent: &Intent, fenced: &[Uuid]) -> bool {
        let work = intent.dispatch.work;
        if load::<TerminalAck>(&self.path(work, "terminal-ack")).is_ok_and(|ack| {
            ack.is_some_and(|ack| ack.work == work && ack.generation == intent.generation)
        }) {
            return true;
        }
        // A fence withdraws execution authority immediately. Control can
        // still need this receipt to release a superseded permit.
        fenced.contains(&intent.generation)
            && self
                .path(work, "receipt")
                .symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    }

    fn prune_retired_sidecars(&self, intent: &Intent) -> Result<(), Failure> {
        let private = self.root.join(intent.generation.to_string());
        match private.join("netns").symlink_metadata() {
            Ok(_) => return Err(local("host_executor_prune_namespace_present")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(local("host_executor_prune_failed")),
        }
        match std::fs::remove_dir_all(&private) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(local("host_executor_prune_failed")),
        }
        for suffix in ["running", "probes", "probe-acks", "armed"] {
            let _ = private_file::remove(&self.live_path(intent.dispatch.work, suffix));
        }
        let _ = std::fs::remove_dir_all(self.live.join(intent.generation.to_string()));
        self.remove_execution_rows(
            intent,
            &["receipt", "probes", "probe-acks", "armed", "renewal-status"],
        )
    }

    fn remove_execution_rows(&self, intent: &Intent, suffixes: &[&str]) -> Result<(), Failure> {
        for suffix in suffixes {
            private_file::remove_durable(&self.path(intent.dispatch.work, suffix))
                .map_err(|_| local("host_executor_prune_failed"))?;
        }
        Ok(())
    }

    fn track_renewal_recording<T>(
        &self,
        intent: &Intent,
        request: Result<T, canaveral_supervisor::Outcome>,
    ) -> Result<Option<T>, Failure> {
        let work = intent.dispatch.work;
        let path = self.path(work, "renewal-status");
        let status = load::<RenewalStatus>(&path)
            .and_then(|status| {
                if status.as_ref().is_some_and(|status| {
                    status.work != work || status.generation != intent.generation
                }) {
                    return Err(local("host_executor_renewal_status_conflict"));
                }
                Ok(status)
            })
            .inspect_err(|error| {
                if let Err(outcome) = &request {
                    tracing::warn!(condition = RENEWAL_RECORDING_FAILED, permit = work.permit.id,
                    ?outcome, %error, "supervisor could not record lease renewal");
                }
            })?;
        match request {
            Ok(request) => {
                if let Some(mut status) = status {
                    if status.condition.take().is_some() {
                        save(&path, &status, true)?;
                    }
                }
                Ok(Some(request))
            }
            Err(outcome) => {
                let replace = status.is_some();
                let mut status = status.unwrap_or(RenewalStatus {
                    work,
                    generation: intent.generation,
                    condition: None,
                    recording_failures: 0,
                });
                status.condition = Some(RENEWAL_RECORDING_FAILED.to_owned());
                status.recording_failures = status.recording_failures.saturating_add(1);
                tracing::warn!(
                    condition = RENEWAL_RECORDING_FAILED,
                    permit = work.permit.id,
                    ?outcome,
                    recording_failures = status.recording_failures,
                    "supervisor could not record lease renewal"
                );
                save(&path, &status, replace)?;
                Ok(None)
            }
        }
    }

    fn result(&self, dispatch: &RemoteDispatch, clock: Option<(Uuid, Instant)>) -> RemoteResult {
        let Ok(Some(intent)) = self.intent(dispatch) else {
            return RemoteResult::Unknown;
        };
        let Ok(Some(receipt)) = load::<Receipt>(&self.path(dispatch.work, "receipt")) else {
            return RemoteResult::Unknown;
        };
        if receipt.work != dispatch.work || receipt.generation != intent.generation {
            return RemoteResult::Unknown;
        }
        match receipt.result {
            RemoteResult::Started => {
                let running = load::<Running>(&self.live_path(dispatch.work, "running"))
                    .ok()
                    .flatten()
                    .filter(|running| {
                        running.work == receipt.work
                            && running.generation == receipt.generation
                            && running.boot == receipt.boot
                    });
                let valid_through = running.map_or(receipt.valid_through, |running| {
                    running.valid_through.max(receipt.valid_through)
                });
                if clock.is_some_and(|(boot, now)| boot == receipt.boot && now < valid_through) {
                    return RemoteResult::Started;
                }
                tracing::debug!(
                    permit = dispatch.work.permit.id,
                    receipt_due_ns = valid_through.0,
                    observed_ns = clock.map(|(_, now)| now.0),
                    same_boot = clock.is_some_and(|(boot, _)| boot == receipt.boot),
                    "running execution receipt is no longer usable"
                );
                RemoteResult::Unknown
            }
            RemoteResult::Downloading { .. }
                if clock.is_some_and(|(boot, now)| {
                    boot == receipt.boot && now < receipt.valid_through
                }) =>
            {
                receipt.result
            }
            RemoteResult::Refused { .. } | RemoteResult::Exited { .. } | RemoteResult::Absent => {
                receipt.result
            }
            _ => RemoteResult::Unknown,
        }
    }

    /// Control leaves out the images of a service that only has to end. A
    /// virtual machine never names any, so its dispatch does not tell.
    fn is_cleanup_dispatch(dispatch: &RemoteDispatch) -> bool {
        dispatch.images.is_empty()
            && !matches!(dispatch.spec.workload, PermanentConfig::Vm(_))
            && dispatch
                .progress
                .is_some_and(|progress| progress.work == dispatch.work)
    }

    /// What became of `dispatch`, from this host's own records.
    fn observation(
        &self,
        dispatch: &RemoteDispatch,
        clock: Option<(Uuid, Instant)>,
    ) -> RemoteResult {
        if Self::is_cleanup_dispatch(dispatch) {
            return self.terminal_cleanup_result(dispatch);
        }
        if matches!(dispatch.spec.workload, PermanentConfig::Vm(_)) {
            // A machine that ended may have newer settings by now, which no
            // longer match what this host was asked to run.
            let ended = self.terminal_cleanup_result(dispatch);
            if ended != RemoteResult::Unknown {
                return ended;
            }
        }
        let result = self.result(dispatch, clock);
        if let (RemoteResult::Started, Some((boot, now))) = (result, clock) {
            if let Ok(Some(intent)) = self.intent(dispatch) {
                return probes::observed(self, &intent, dispatch.progress, boot, now)
                    .unwrap_or(RemoteResult::Unknown);
            }
        }
        result
    }

    fn terminal_cleanup_result(&self, dispatch: &RemoteDispatch) -> RemoteResult {
        let work = dispatch.work;
        let Ok(Some(intent)) = self.bound_intent(dispatch) else {
            return RemoteResult::Unknown;
        };
        let Ok(Some(receipt)) = load::<Receipt>(&self.path(work, "receipt")) else {
            return RemoteResult::Unknown;
        };
        if receipt.work == work
            && receipt.generation == intent.generation
            && matches!(
                receipt.result,
                RemoteResult::Absent | RemoteResult::Exited { .. } | RemoteResult::Refused { .. }
            )
        {
            receipt.result
        } else {
            RemoteResult::Unknown
        }
    }
}

#[cfg(any(target_os = "linux", test))]
impl Queue {
    /// Keeps a running execution's `Started` receipt valid. Only the first
    /// one of an execution is durable; the rest renew it in memory. Any other
    /// receipt replaces the durable one and so ends both.
    fn save_started(
        &self,
        intent: &Intent,
        boot: Uuid,
        valid_through: Instant,
    ) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let recorded = load::<Receipt>(&self.path(work, "receipt")).is_ok_and(|receipt| {
            receipt.is_some_and(|receipt| {
                receipt.work == work
                    && receipt.generation == intent.generation
                    && receipt.boot == boot
                    && receipt.result == RemoteResult::Started
            })
        });
        if recorded
            && self
                .save_running(&Running {
                    work,
                    generation: intent.generation,
                    boot,
                    valid_through,
                })
                .is_ok()
        {
            return Ok(());
        }
        self.save_receipt(intent, boot, valid_through, RemoteResult::Started)
    }

    fn save_running(&self, running: &Running) -> std::io::Result<()> {
        self.write_live(running.work, "running", running)
    }

    /// Writes this execution's receipt. An `Unknown` receipt keeps a
    /// condition already recorded for the same execution, so a named loss of
    /// authority survives the cleanup that follows it.
    fn save_receipt(
        &self,
        intent: &Intent,
        boot: Uuid,
        valid_through: Instant,
        result: RemoteResult,
    ) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let path = self.path(work, "receipt");
        // An unknown rewrite and a proven absence after cleanup keep the same
        // execution's loss condition, so the operator sees why the replica
        // went away. Any other result clears it.
        let condition = if matches!(result, RemoteResult::Unknown | RemoteResult::Absent) {
            load::<Receipt>(&path)
                .ok()
                .flatten()
                .filter(|receipt| receipt.work == work && receipt.generation == intent.generation)
                .and_then(|receipt| receipt.condition)
        } else {
            None
        };
        save(
            &path,
            &Receipt {
                work,
                generation: intent.generation,
                boot,
                valid_through,
                result,
                condition,
            },
            true,
        )
    }

    /// Reports by name, at warn level, that a running execution lost its
    /// authority, and carries that condition in its receipt.
    fn record_authority_loss(
        &self,
        intent: &Intent,
        loss: liveness::AuthorityLoss,
        detail: &dyn std::fmt::Debug,
    ) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let condition = loss.condition();
        tracing::warn!(
            condition,
            permit = work.permit.id,
            ?detail,
            "container execution lost its authority to run"
        );
        save(
            &self.path(work, "receipt"),
            &Receipt {
                work,
                generation: intent.generation,
                boot: Uuid::nil(),
                valid_through: Instant(0),
                result: RemoteResult::Unknown,
                condition: Some(condition.to_owned()),
            },
            true,
        )
    }
}

/// A container starts only under voters that are not changing: the voter that
/// grants its first lease refuses a list that is no longer, or not yet, the
/// only one. Control offers the container again.
#[cfg(any(target_os = "linux", test))]
const CONTROL_VOTERS_CHANGING: &str = "host_executor_control_voters_changing";

/// The epoch of the checkpoint this process verified, the same one that
/// projects the roster. Placement and every supervisor deadline use it and
/// never an epoch named by the workload or a reply. The fixed bootstrap
/// `EPOCH` stays an outer gate: a verified checkpoint of any other epoch,
/// for example one reached by editing the member's private state, is
/// refused before control contact and admits no deadline.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ExecutorEpoch(AuthorityEpoch);

#[cfg(any(target_os = "linux", test))]
impl ExecutorEpoch {
    fn of_verified_checkpoint(checkpoint: &Checkpoint) -> Result<Self, Failure> {
        let epoch = AuthorityEpoch::of_verified_checkpoint(checkpoint).ok_or_else(crypto_error)?;
        if epoch.get() != EPOCH {
            tracing::warn!(
                epoch = epoch.get(),
                "container executor refuses a checkpoint outside the bootstrap epoch"
            );
            return Err(crypto_error());
        }
        Ok(Self(epoch))
    }

    pub(super) fn get(self) -> u64 {
        self.0.get()
    }

    /// Exactly the pinned epoch, and still only inside the bootstrap epoch.
    pub(super) fn admits(self, epoch: u64) -> bool {
        self.0.admits(epoch) && epoch == EPOCH
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn control_voters(
    checkpoint: &Checkpoint,
) -> Result<(canaveral_supervisor::renewal::Roster, ExecutorEpoch), Failure> {
    if checkpoint.voter_sets.len() != 1 {
        tracing::warn!(
            condition = CONTROL_VOTERS_CHANGING,
            voter_sets = checkpoint.voter_sets.len(),
            "container start waits for a change of the control voters"
        );
        return Err(local(CONTROL_VOTERS_CHANGING));
    }
    let epoch = ExecutorEpoch::of_verified_checkpoint(checkpoint)?;
    let roster = roster_from_verified_checkpoint(checkpoint, epoch.0).ok_or_else(crypto_error)?;
    Ok((roster, epoch))
}

#[cfg(any(target_os = "linux", test))]
fn refused() -> RemoteResult {
    RemoteResult::Refused {
        reason: RemoteRefusal::ExecutorRefused,
    }
}

#[cfg(any(target_os = "linux", test))]
impl placement::Executor for Queue {
    fn acknowledge_terminal(&self, progress: RemoteProgress) -> Result<(), Failure> {
        if !matches!(
            progress.result,
            RemoteResult::Refused { .. } | RemoteResult::Exited { .. } | RemoteResult::Absent
        ) {
            return Ok(());
        }
        let work = progress.work;
        let intent = load::<Intent>(&self.path(work, "intent"));
        let receipt = load::<Receipt>(&self.path(work, "receipt"));
        if intent.is_err() || receipt.is_err() {
            tracing::warn!(
                condition = "host_executor_queue_row_invalid",
                permit = work.permit.id,
                "cannot match a committed terminal report to the local queue"
            );
            return Ok(());
        }
        let (Ok(Some(intent)), Ok(Some(receipt))) = (intent, receipt) else {
            return Ok(());
        };
        if intent.dispatch.work != work
            || receipt.work != work
            || receipt.generation != intent.generation
            || receipt.result != progress.result
        {
            return Ok(());
        }
        let ack = self.path(work, "terminal-ack");
        if ack.symlink_metadata().is_ok_and(|entry| !entry.is_file()) {
            tracing::warn!(
                condition = "host_executor_queue_row_invalid",
                permit = work.permit.id,
                "terminal acknowledgement path is not a regular file"
            );
            return Ok(());
        }
        save(
            &ack,
            &TerminalAck {
                work,
                generation: intent.generation,
            },
            true,
        )
    }

    fn start<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        let queue = self.clone();
        let dispatch = dispatch.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                if Self::is_cleanup_dispatch(&dispatch) {
                    return RemoteResult::Unknown;
                }
                if queue.enqueue(&dispatch).is_ok() {
                    return RemoteResult::Unknown;
                }
                // A failed directory sync can leave an intent reachable.
                // Never assert no launch while that handoff can still occur.
                if queue
                    .path(dispatch.work, "intent")
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                {
                    tracing::warn!(
                        condition = "host_executor_enqueue_refused",
                        "executor refused dispatch"
                    );
                    return refused();
                }
                tracing::warn!(
                    condition = "host_executor_intent_unconfirmed",
                    "executor dispatch held"
                );
                RemoteResult::Unknown
            })
            .await
            .unwrap_or(RemoteResult::Unknown)
        })
    }

    fn observe<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        let queue = self.clone();
        let dispatch = dispatch.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || queue.observation(&dispatch, queue.sample()))
                .await
                .unwrap_or(RemoteResult::Unknown)
        })
    }
}

#[derive(clap::Args)]
pub(crate) struct Worker {
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: PathBuf,
    #[arg(long, env = "CANAVERAL_HOST_EXECUTOR_QUEUE")]
    queue: PathBuf,
    #[arg(long)]
    config: PathBuf,
    /// Take work on this socket from a daemon with an account of its own,
    /// instead of sharing the queue directory with it.
    #[arg(long, requires = "daemon_account")]
    socket: Option<PathBuf>,
    /// The account of the daemon that may use the socket.
    #[arg(long, requires = "socket")]
    daemon_account: Option<String>,
}

#[cfg(not(target_os = "linux"))]
impl Worker {
    pub(crate) async fn run(self) -> Result<(), Failure> {
        let _ = (self.socket, self.daemon_account);
        Err(local("host_executor_requires_linux"))
    }
}

/// Fails unless the running executor takes work and can use containerd, or still
/// waits for control to dedicate this node to an organisation. It changes nothing, and it works
/// while every runtime is withheld. Run it as the executor's account.
#[derive(clap::Args)]
pub(crate) struct Check {
    #[arg(long, env = "CANAVERAL_HOST_EXECUTOR_QUEUE")]
    queue: PathBuf,
    #[arg(long)]
    config: PathBuf,
    #[arg(long)]
    socket: PathBuf,
    /// Seconds to wait for it. One look at containerd can take several.
    #[arg(long, default_value_t = 20)]
    within: u64,
}

#[cfg(not(target_os = "linux"))]
impl Check {
    pub(crate) async fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (self.queue, self.config, self.socket, self.within);
        Err(local("host_executor_requires_linux"))
    }
}

/// Accepts the control nodes this host is enrolled with, for an executor
/// that serves its daemon on a socket. Run it once after the node joins,
/// with the executor stopped. Later control changes are followed only when
/// the accepted control nodes signed them.
#[derive(clap::Args)]
pub(crate) struct TrustControl {
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: PathBuf,
    #[arg(long, env = "CANAVERAL_HOST_EXECUTOR_QUEUE")]
    queue: PathBuf,
    /// The account of the daemon that owns the state directory.
    #[arg(long)]
    daemon_account: String,
    /// Accept a new enrolment of this host in place of the earlier one.
    #[arg(long)]
    replace: bool,
}

impl TrustControl {
    #[cfg(target_os = "linux")]
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        let account = socket::daemon_account(&self.daemon_account)?.uid.as_raw();
        let _stopped = own_queue(&self.queue)?;
        member::host_trust::Pin::accept(&self.state_dir, account)?
            .store(&self.queue, &self.state_dir, account, self.replace)?
            .summary()
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (
            self.state_dir,
            self.queue,
            self.daemon_account,
            self.replace,
        );
        Err(local("host_executor_requires_linux"))
    }
}

/// Removes the organisation's container namespace that a previous executor
/// journal left behind, with that journal's images. Run it only with the
/// executor stopped, after `host_executor_namespace_foreign` named the
/// journal; it refuses while anything else remains in the namespace.
#[derive(clap::Args)]
pub(crate) struct ClearNamespace {
    #[arg(long, env = "CANAVERAL_HOST_EXECUTOR_QUEUE")]
    queue: PathBuf,
    #[arg(long)]
    config: PathBuf,
    /// The journal UUID that `host_executor_namespace_foreign` logged.
    #[arg(long)]
    previous_journal: Uuid,
}

#[cfg(not(target_os = "linux"))]
impl ClearNamespace {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (self.queue, self.config, self.previous_journal);
        Err(local("host_executor_requires_linux"))
    }
}

/// Takes the executor's queue lock. A running executor holds it, so holding
/// it also proves the executor stays stopped meanwhile.
#[cfg(any(target_os = "linux", test))]
pub(super) fn own_queue(queue: &std::path::Path) -> Result<std::fs::File, Failure> {
    private_file::private_state_dir(queue)
        .map_err(|_| local("host_executor_engine_unavailable"))?;
    let owner = private_file::open_private(&queue.join("supervisor.lock"), true)
        .map_err(|_| local("host_executor_engine_unavailable"))?;
    owner
        .try_lock()
        .map_err(|_| local("host_executor_already_owned"))?;
    Ok(owner)
}

/// Names an operator's refused namespace clear. Nothing was deleted.
#[cfg(any(target_os = "linux", test))]
pub(super) fn clear_refusal_condition(refusal: &canaveral_container::ClearRefusal) -> &'static str {
    use canaveral_container::ClearRefusal::*;
    match refusal {
        LiveJournal => "host_executor_namespace_is_live",
        Absent => "host_executor_namespace_absent",
        OtherLabel(_) => "host_executor_namespace_label_mismatch",
        Present(_) | ReplicasRemain | ImagesKept(_) => "host_executor_namespace_not_empty",
    }
}

/// This journal's emptied namespace stayed in place; the reason says why.
#[cfg(any(target_os = "linux", test))]
pub(super) const NAMESPACE_RETAINED: &str = "host_executor_namespace_retained";
/// A retained namespace is tried again no sooner than this.
#[cfg(any(target_os = "linux", test))]
pub(super) const NAMESPACE_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// An idle host keeps its emptied namespace this long before removing it, so
/// a replacement dispatched after a restart or redeploy finds it in place.
/// Images that a stopped service may start from again keep it for longer.
#[cfg(any(target_os = "linux", test))]
pub(super) const NAMESPACE_SETTLE: std::time::Duration = std::time::Duration::from_secs(60);

/// How soon to look again whether the last image is gone from the namespace.
#[cfg(any(target_os = "linux", test))]
pub(super) const IMAGES_RETRY: std::time::Duration = std::time::Duration::from_secs(600);

/// Paces the removal of this journal's own namespace once the host has held
/// no execution for the settle period, and names each changed outcome once. A failure never touches
/// an execution: the namespace stays and the next idle scan retries.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(super) struct NamespaceRetirement {
    retry_at: Option<std::time::Instant>,
    reported: Option<&'static str>,
    idle_since: Option<std::time::Instant>,
}

#[cfg(any(target_os = "linux", test))]
impl NamespaceRetirement {
    /// An execution is queued or running, which includes preparing its
    /// images, so the settle period starts again once the host is idle.
    pub(super) fn busy(&mut self) {
        self.idle_since = None;
    }

    /// Called on each idle scan: whether the host has now been idle for the
    /// settle period and no retry pause holds.
    pub(super) fn due(&mut self, now: std::time::Instant) -> bool {
        let since = *self.idle_since.get_or_insert(now);
        now >= since + NAMESPACE_SETTLE && self.retry_at.is_none_or(|at| now >= at)
    }

    /// Records the runtime's answer, or `Err` when it could not be asked.
    pub(super) fn record(
        &mut self,
        now: std::time::Instant,
        outcome: Result<Option<Result<usize, canaveral_container::ClearRefusal>>, ()>,
    ) {
        let (reason, refusal) = match outcome {
            Ok(None) => {
                *self = Self::default();
                return;
            }
            Ok(Some(Ok(images))) => {
                tracing::info!(
                    condition = "host_executor_namespace_removed",
                    images,
                    "removed this journal's emptied container namespace"
                );
                *self = Self::default();
                return;
            }
            Ok(Some(Err(canaveral_container::ClearRefusal::ImagesKept(_)))) => {
                self.reported = None;
                self.retry_at = Some(now + IMAGES_RETRY);
                return;
            }
            Ok(Some(Err(refusal))) => (clear_refusal_condition(&refusal), Some(refusal)),
            Err(()) => ("host_executor_engine_unavailable", None),
        };
        if self.reported != Some(reason) {
            tracing::warn!(
                condition = NAMESPACE_RETAINED,
                reason,
                ?refusal,
                "kept this journal's emptied container namespace; it is tried again later"
            );
            self.reported = Some(reason);
        }
        self.retry_at = Some(now + NAMESPACE_RETRY);
    }
}

/// A create refused because the organisation's container namespace names
/// another executor journal, such as one a previous incarnation of this host
/// left behind. Every create stays refused until an operator clears it.
#[cfg(any(target_os = "linux", test))]
pub(super) const NAMESPACE_FOREIGN: &str = "host_executor_namespace_foreign";
/// The whole command that removes what the journal `previous` left behind on
/// a machine whose executor has this queue and configuration.
#[cfg(any(target_os = "linux", test))]
fn clear_command(queue: &std::path::Path, config: &std::path::Path, previous: Uuid) -> String {
    format!(
        "canaverald host-executor-clear-namespace --queue '{}' --config '{}' \
         --previous-journal {previous}",
        queue.display(),
        config.display()
    )
}

/// Says that nothing starts until an operator runs [`clear_command`].
#[cfg(target_os = "linux")]
pub(super) fn report_foreign_namespace(
    queue: &std::path::Path,
    config: &std::path::Path,
    previous: Uuid,
) {
    // By hand it finds a supplied runtime only when it is told where that is.
    let source = std::env::var_os("CANAVERAL_RUNTIME_DIRECTORY").map_or_else(String::new, |path| {
        format!("CANAVERAL_RUNTIME_DIRECTORY='{}' ", path.display())
    });
    let command = source + &clear_command(queue, config, previous);
    tracing::error!(
        condition = NAMESPACE_FOREIGN,
        %previous,
        "no container can start on this machine, because an earlier installation left its \
         images behind. Stop the host executor, run `{command}` and start it again"
    );
}

/// Any other ownership refusal on create.
#[cfg(any(target_os = "linux", test))]
pub(super) const OWNERSHIP_REFUSED: &str = "host_executor_ownership_refused";

/// Names a create the container runtime did not apply. Only an ownership
/// refusal reads the namespace label, so the common outcomes cost no engine
/// call; a failed read still names the ownership refusal.
#[cfg(any(target_os = "linux", test))]
pub(super) fn prepare_refusal(
    result: &canaveral_container::Outcome,
    claim: impl FnOnce() -> Result<canaveral_container::NamespaceClaim, Failure>,
    report_foreign: impl FnOnce(Uuid),
) -> &'static str {
    use canaveral_container::{NamespaceClaim, Outcome, Refusal};
    if *result != Outcome::Refused(Refusal::Ownership) {
        return "host_executor_prepare_unconfirmed";
    }
    match claim() {
        Ok(NamespaceClaim::OtherJournal(previous)) => {
            report_foreign(previous);
            NAMESPACE_FOREIGN
        }
        claim => {
            tracing::warn!(
                condition = OWNERSHIP_REFUSED,
                claim = ?claim.ok(),
                "the container runtime refused ownership of this execution"
            );
            OWNERSHIP_REFUSED
        }
    }
}

#[cfg(test)]
mod endpoints;
#[cfg(any(target_os = "linux", test))]
mod fence_floor;
#[cfg(any(target_os = "linux", test))]
mod liveness;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(super) mod organisation;
#[cfg(any(target_os = "linux", test))]
mod output;
#[cfg(any(target_os = "linux", test))]
mod probes;
#[cfg(any(target_os = "linux", test))]
mod project_endpoints;
#[cfg(test)]
pub(super) use project_endpoints::ReadingHost;
#[cfg(any(target_os = "linux", test))]
pub(super) mod public_dns;
#[cfg(any(target_os = "linux", test))]
mod recovery;
#[cfg(any(target_os = "linux", test))]
mod settled;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
mod socket;
#[cfg(any(target_os = "linux", test))]
mod threads;

#[cfg(target_os = "linux")]
mod usage;
#[cfg(target_os = "linux")]
mod worker;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use worker::reads_machines;
#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
pub(crate) use worker::{FixtureControl, move_networks};

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::node_enrolment::placement::Executor;
    use crate::node_enrolment::private_scratch;

    /// A plugin with the name of another feature would make one mean both.
    #[test]
    fn no_plugin_has_the_name_of_another_feature() {
        let others = [
            VOLUME_SNAPSHOT_FEATURE,
            VOLUME_SNAPSHOT_FOLLOW_FEATURE,
            INTERNET_READY_FEATURE,
            LINUX_VM_FEATURE,
            VOLUME_MOVE_FEATURE,
            canaverald::CONTROL_CHANGE_FEATURE,
            CONTAINER_RUNTIME_ABSENT,
            CONTAINER_RUNTIME_BROKEN,
            VM_RUNTIME_ABSENT,
            VM_RUNTIME_BROKEN,
        ];
        // What the programs report about themselves starts with their role.
        let programs = [NodeSoftware::DAEMON, NodeSoftware::EXECUTOR, "installer"];
        for plugin in canaveral_plugins::registry().iter() {
            assert!(!SERVICE_FEATURES.contains(&plugin.name) && !others.contains(&plugin.name));
            assert!(!programs.iter().any(|role| plugin.name.starts_with(role)));
        }
    }

    #[test]
    fn runtime_availability_controls_offers_and_local_admission_independently() {
        use Availability::{Absent, Broken, Ready};
        let services: BTreeSet<_> = SERVICE_FEATURES
            .into_iter()
            .chain([INTERNET_READY_FEATURE])
            .chain(
                canaveral_plugins::registry()
                    .iter()
                    .filter(|plugin| plugin.server.is_some())
                    .map(|plugin| plugin.name),
            )
            .collect();
        let volumes = [VOLUME_MOVE_FEATURE, VOLUME_SNAPSHOT_FEATURE];
        for containers in [Absent, Ready, Broken] {
            for machines in [Absent, Ready, Broken] {
                let offer = Offer {
                    containers,
                    machines,
                    internet: true,
                    moves: true,
                };
                let told = features(offer);
                let expect = |name: &str, told_so: bool| {
                    assert_eq!(
                        told.contains(name),
                        told_so,
                        "{containers:?} {machines:?} {name}"
                    );
                };
                for name in &services {
                    let always = *name == EXECUTOR_CONTROL_CHANGE_FEATURE;
                    expect(name, always || containers == Ready);
                }
                for name in volumes {
                    expect(name, containers == Ready || machines == Ready);
                }
                expect(LINUX_VM_FEATURE, machines == Ready);
                expect(CONTAINER_RUNTIME_ABSENT, containers == Absent);
                expect(CONTAINER_RUNTIME_BROKEN, containers == Broken);
                expect(VM_RUNTIME_ABSENT, machines == Absent);
                expect(VM_RUNTIME_BROKEN, machines == Broken);
                let reason = |runtime, name: &str| match runtime {
                    Ready => None,
                    Absent => Some(format!("host_executor_{name}_runtime_absent")),
                    Broken => Some(format!("host_executor_{name}_runtime_broken")),
                };
                let refusal = |machine| offer.refusal(machine).map(str::to_owned);
                assert_eq!(refusal(false), reason(containers, "container"));
                assert_eq!(refusal(true), reason(machines, "vm"));
            }
        }
    }

    /// A host without the container runtime can never clean up for it, and
    /// does not have to: nothing was made for work that was only refused.
    #[test]
    fn a_refusal_that_stopped_halfway_is_told_without_the_runtime() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let mut cut = recovery::Cut::<()>::new(intent.generation);
        // One without a refusal can be anything.
        queue.finish_refusal(&intent, &mut cut).unwrap();
        assert!(!cut.done);
        cut.refusal = Some("host_executor_container_runtime_absent".into());
        for made in [true, false] {
            cut.attach_issued = made;
            queue.finish_refusal(&intent, &mut cut).unwrap();
            assert_eq!(cut.done, !made);
        }
        assert_eq!(queue.result(&dispatch, None), refused());
        let path = queue.path(dispatch.work, "execution");
        assert!(load::<recovery::Cut<()>>(&path).unwrap().unwrap().done);
        // The files of a launch are left for the cleanup of its runtime.
        cut.done = false;
        std::fs::create_dir(queue.root.join(intent.generation.to_string())).unwrap();
        queue.finish_refusal(&intent, &mut cut).unwrap();
        assert!(!cut.done);
    }

    #[test]
    fn runtime_loss_cannot_refuse_an_intent_with_a_durable_cut() {
        let (subject, mut dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let path = queue.path(dispatch.work, "execution");
        let mut cut = recovery::Cut::<()>::new(intent.generation);
        cut.may_have_started = true;
        save(&path, &cut, false).unwrap();
        let before = std::fs::read(&path).unwrap();
        let boot = Uuid::from_u128(33);
        queue.save_started(&intent, boot, Instant(50)).unwrap();

        assert!(
            queue
                .refuse_unstarted(&intent, "host_executor_container_runtime_absent")
                .is_err()
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(
            queue.result(&dispatch, Some((boot, Instant(49)))),
            RemoteResult::Started
        );

        dispatch.work.permit.id += 1;
        queue.enqueue(&dispatch).unwrap();
        let fresh = queue.intent(&dispatch).unwrap().unwrap();
        queue
            .refuse_unstarted(&fresh, "host_executor_container_runtime_absent")
            .unwrap();
        assert_eq!(queue.result(&dispatch, None), refused());
        let receipt = load::<Receipt>(&queue.path(dispatch.work, "receipt"))
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.condition.as_deref(),
            Some("host_executor_container_runtime_absent")
        );
    }

    #[test]
    fn only_a_kernel_that_traces_disks_can_follow_a_volume() {
        let disks = private_scratch();
        assert!(!traces_disks(&disks.path().join("none")));
        std::fs::create_dir_all(disks.path().join("loop0/queue")).unwrap();
        assert!(!traces_disks(disks.path()));
        std::fs::create_dir(disks.path().join("loop0/trace")).unwrap();
        assert!(traces_disks(disks.path()));
    }

    #[test]
    fn a_namespace_clear_needs_the_stopped_executor_and_names_each_refusal() {
        use canaveral_container::ClearRefusal::*;
        let directory = private_scratch();
        let queue = directory.path().join("queue");
        let running = own_queue(&queue).unwrap();
        assert_eq!(
            own_queue(&queue).unwrap_err().to_string(),
            local("host_executor_already_owned").to_string()
        );
        // A process that another test starts at this moment has this file open
        // too, so closing it here might not free the lock.
        running.unlock().unwrap();
        drop(own_queue(&queue).unwrap());
        for (refusal, condition) in [
            (LiveJournal, "host_executor_namespace_is_live"),
            (Absent, "host_executor_namespace_absent"),
            (OtherLabel(None), "host_executor_namespace_label_mismatch"),
            (
                Present(vec!["task t".into()]),
                "host_executor_namespace_not_empty",
            ),
            (ReplicasRemain, "host_executor_namespace_not_empty"),
            (ImagesKept(1), "host_executor_namespace_not_empty"),
        ] {
            assert_eq!(clear_refusal_condition(&refusal), condition);
        }
    }

    #[test]
    fn the_command_that_clears_a_namespace_is_complete() {
        use clap::Parser;
        #[derive(Parser)]
        struct Clear {
            #[command(flatten)]
            clear: ClearNamespace,
        }
        let queue = std::path::Path::new("/var/lib/a machine/queue");
        let config = std::path::Path::new("/etc/canaveral/executor.json");
        let previous = Uuid::from_u128(7);
        let command = clear_command(queue, config, previous);
        // As a shell splits it: a quote starts or ends one word.
        let words = command.split('\'').enumerate().flat_map(|(index, part)| {
            if index % 2 == 1 {
                vec![part]
            } else {
                part.split_whitespace().collect()
            }
        });
        let words: Vec<_> = words.collect();
        assert_eq!(words[..2], ["canaverald", "host-executor-clear-namespace"]);
        let parsed = Clear::try_parse_from(&words[1..]).ok().unwrap().clear;
        assert_eq!((&*parsed.queue, &*parsed.config), (queue, config));
        assert_eq!(parsed.previous_journal, previous);
    }

    #[test]
    fn a_retained_namespace_is_named_once_and_retried_after_a_pause() {
        use crate::node_enrolment::mesh::tests::conditions;
        use canaveral_container::ClearRefusal::*;
        let idle = std::time::Instant::now();
        let mut retirement = NamespaceRetirement::default();
        assert!(!retirement.due(idle));
        let start = idle + NAMESPACE_SETTLE;
        assert!(retirement.due(start));
        let ((), logged) = conditions(|| {
            retirement.record(start, Ok(Some(Err(Present(vec!["lease l".into()])))));
            retirement.record(start, Ok(Some(Err(Present(vec!["lease l".into()])))));
        });
        assert_eq!(logged, [("WARN".to_owned(), NAMESPACE_RETAINED.to_owned())]);
        assert!(!retirement.due(start + NAMESPACE_RETRY - std::time::Duration::from_millis(1)));
        assert!(retirement.due(start + NAMESPACE_RETRY));
        // A changed reason is named again; a removal is named and resets.
        let ((), logged) = conditions(|| {
            retirement.record(start, Err(()));
            retirement.record(start, Ok(Some(Ok(2))));
            retirement.record(start, Ok(None));
        });
        assert_eq!(
            logged,
            [
                ("WARN".to_owned(), NAMESPACE_RETAINED.to_owned()),
                (
                    "INFO".to_owned(),
                    "host_executor_namespace_removed".to_owned()
                ),
            ]
        );
        // A reset waits out a fresh settle period before the next attempt.
        assert!(!retirement.due(start));
        let start = start + NAMESPACE_SETTLE;
        assert!(retirement.due(start));
        // Images waiting for a stopped service are no fault to report.
        let ((), logged) = conditions(|| retirement.record(start, Ok(Some(Err(ImagesKept(2))))));
        assert!(logged.is_empty());
        assert!(!retirement.due(start + NAMESPACE_RETRY));
        assert!(retirement.due(start + IMAGES_RETRY));
    }

    #[test]
    fn a_restart_keeps_the_images_for_a_replacement_dispatched_after_the_old_replicas_go() {
        let started = std::time::Instant::now();
        let at = |seconds: u64| started + std::time::Duration::from_secs(seconds);
        let mut retirement = NamespaceRetirement::default();
        // Restart containment destroys the old replicas: every scan is busy.
        retirement.busy();
        // The queue empties at 9 s; the lab saw the replacement about 5 to
        // 12 s later. Every idle scan, four a second, keeps the namespace.
        for quarter in 36..84 {
            let now = started + std::time::Duration::from_millis(quarter * 250);
            assert!(!retirement.due(now), "removed at {quarter} quarter seconds");
        }
        // The replacement is queued at 21 s, pulls, runs and later leaves.
        retirement.busy();
        // Only a full settle period of idleness after that removes it.
        assert!(!retirement.due(at(300)));
        assert!(!retirement.due(at(300) + NAMESPACE_SETTLE - std::time::Duration::from_millis(1)));
        assert!(retirement.due(at(300) + NAMESPACE_SETTLE));
        // The settle period outlasts a missed report window and a lapsed
        // mesh grant, the longest a replacement normally takes to arrive.
        assert!(NAMESPACE_SETTLE >= std::time::Duration::from_secs(25 + 20));
    }

    #[test]
    fn an_ownership_refusal_names_a_namespace_left_by_another_journal() {
        use crate::node_enrolment::mesh::tests::conditions;
        use canaveral_container::{Effect, NamespaceClaim, Outcome, Refusal};
        let refused = Outcome::Refused(Refusal::Ownership);
        let previous = Uuid::from_u128(7);
        let claim = || Ok(NamespaceClaim::OtherJournal(previous));
        let mut reported = None;
        let named = prepare_refusal(&refused, claim, |previous| reported = Some(previous));
        assert_eq!((named, reported), (NAMESPACE_FOREIGN, Some(previous)));
        let unreported = |previous| panic!("{previous} did not leave this namespace");
        for claim in [
            Ok(NamespaceClaim::ThisJournal),
            Ok(NamespaceClaim::Absent),
            Ok(NamespaceClaim::Unlabelled),
            Err(local("host_executor_engine_unavailable")),
        ] {
            let (named, logged) = conditions(|| prepare_refusal(&refused, || claim, unreported));
            assert_eq!(named, OWNERSHIP_REFUSED);
            assert_eq!(logged, [("WARN".to_owned(), OWNERSHIP_REFUSED.to_owned())]);
        }
        // Other outcomes keep their name and never read the namespace.
        for outcome in [
            Outcome::Held,
            Outcome::Refused(Refusal::Capacity),
            Outcome::Failed(Effect::Create),
        ] {
            let (named, logged) = conditions(|| {
                let claim = || panic!("read the namespace for {outcome:?}");
                prepare_refusal(&outcome, claim, unreported)
            });
            assert_eq!(named, "host_executor_prepare_unconfirmed");
            assert!(logged.is_empty());
        }
    }

    #[test]
    fn dns_probe_waits_for_the_exact_committed_attachment() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let generation = queue.intent(&dispatch).unwrap().unwrap().generation;
        let private = queue.root.join(generation.to_string());
        // Both files exist before the host creates and attaches the veth.
        for file in ["netns", "resolv.conf"] {
            private_file::write_durable(&private.join(file), b"fixture", false).unwrap();
        }
        let work = dispatch.work;
        let committed = || {
            queue
                .fixture_attachment_committed(work, generation)
                .unwrap()
        };
        assert!(!committed());
        let path = queue.path(work, "execution");
        let mut cut = recovery::Cut::<u8>::new(generation);
        cut.attach_issued = true;
        save(&path, &cut, false).unwrap();
        assert!(!committed());
        cut.attachment = Some(1);
        save(&path, &cut, true).unwrap();
        assert!(committed());
        assert!(
            !queue
                .fixture_attachment_committed(work, Uuid::new_v4())
                .unwrap()
        );
        cut.done = true;
        save(&path, &cut, true).unwrap();
        assert!(!committed());
    }

    #[test]
    fn queue_scan_skips_corrupt_and_misnamed_intents() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        save(&queue.root.join("999-intent.json"), &intent, false).unwrap();
        private_file::write_durable(&queue.root.join("1-intent.json"), b"broken", false).unwrap();
        assert_eq!(queue.queued_intents().unwrap(), vec![intent.clone()]);
        // A row that cannot be read still belongs to an execution.
        std::fs::write(queue.root.join("4711-intent.json"), "torn").unwrap();
        assert_eq!(
            queue.known_permits().unwrap(),
            [1, intent.dispatch.work.permit.id, 999, 4711].into()
        );
    }

    #[test]
    fn retired_queue_row_cleanup_resumes_and_preserves_a_namespace_pin() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let private = queue.root.join(intent.generation.to_string());
        let pin = private.join("netns");
        private_file::write_durable(&pin, b"", false).unwrap();
        let receipt = queue.path(dispatch.work, "receipt");
        private_file::write_durable(&receipt, b"fixture", false).unwrap();
        assert!(queue.prune_retired_sidecars(&intent).is_err());
        assert!(receipt.exists() && pin.exists());
        private_file::remove_durable(&pin).unwrap();
        queue.prune_retired_sidecars(&intent).unwrap();
        let reopened = Queue::open_with_clock(queue.root, subject, None).unwrap();
        assert_eq!(reopened.intent(&dispatch).unwrap(), Some(intent.clone()));
        reopened.prune_retired_sidecars(&intent).unwrap();
        reopened
            .remove_execution_rows(&intent, &["intent", "execution"])
            .unwrap();
        assert!(!private.exists() && !receipt.exists());
        assert!(reopened.intent(&dispatch).unwrap().is_none());
        // A crash can leave the done cut behind. The next scan removes it, and
        // only then does its permit count as finished.
        let mut cut = recovery::Cut::<u8>::new(intent.generation);
        cut.done = true;
        save(&reopened.path(dispatch.work, "execution"), &cut, false).unwrap();
        let permit = dispatch.work.permit.id;
        std::fs::write(reopened.path(dispatch.work, "probe-acks"), "late").unwrap();
        assert_eq!(reopened.known_permits().unwrap(), [permit].into());
        assert!(reopened.queued_intents().unwrap().is_empty());
        assert!(reopened.known_permits().unwrap().is_empty());
    }

    #[test]
    fn executor_slot_refusals_keep_their_reason() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        for reason in [
            RemoteRefusal::ExecutorCapacity,
            RemoteRefusal::ExecutorSlotHeld,
        ] {
            let (stored, logged) = crate::node_enrolment::mesh::tests::conditions(|| {
                queue.refuse(&intent, reason.reason())
            });
            stored.unwrap();
            assert_eq!(logged, [("WARN".to_owned(), reason.reason().to_owned())]);
            let receipt: Receipt = load(&queue.path(dispatch.work, "receipt"))
                .unwrap()
                .unwrap();
            assert_eq!(receipt.result, RemoteResult::Refused { reason });
            assert_eq!(receipt.condition.as_deref(), Some(reason.reason()));
        }
    }

    #[test]
    fn acknowledged_prelaunch_refusal_prunes_without_a_lease_record() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        queue
            .refuse(&intent, "host_executor_first_placement_refused")
            .unwrap();
        let cut = recovery::Cut::<u8> {
            done: true,
            ..recovery::Cut::new(intent.generation)
        };
        let path = queue.path(dispatch.work, "execution");
        save(&path, &cut, false).unwrap();
        let mut report = RemoteProgress {
            work: dispatch.work,
            sequence: 3,
            result: refused(),
        };
        let mut wrong = report;
        wrong.work.permit.reservation_revision = Some(99);
        queue.acknowledge_terminal(wrong).unwrap();
        assert!(!queue.retirement_confirmed(&intent, &[]));
        assert!(!queue.retirement_confirmed(&intent, &[intent.generation]));
        report.result = RemoteResult::Exited {
            container: 0,
            exit_status: 0,
        };
        queue.acknowledge_terminal(report).unwrap();
        assert!(!queue.retirement_confirmed(&intent, &[]));
        report.result = refused();
        let marker = queue.path(dispatch.work, "terminal-ack");
        std::fs::create_dir(&marker).unwrap();
        queue.acknowledge_terminal(report).unwrap();
        assert!(!queue.retirement_confirmed(&intent, &[]));
        std::fs::remove_dir(&marker).unwrap();
        // A receipt from another generation of the same work is not this
        // execution's terminal result.
        let receipt_path = queue.path(dispatch.work, "receipt");
        let original = std::fs::read(&receipt_path).unwrap();
        let mut stale: Receipt = load(&receipt_path).unwrap().unwrap();
        stale.generation = Uuid::new_v4();
        save(&receipt_path, &stale, true).unwrap();
        queue.acknowledge_terminal(report).unwrap();
        assert!(!queue.retirement_confirmed(&intent, &[]));
        private_file::write_durable(&receipt_path, &original, true).unwrap();
        queue.acknowledge_terminal(report).unwrap();
        let reopened = Queue::open_with_clock(queue.root, subject, None).unwrap();
        assert!(reopened.retirement_confirmed(&intent, &[]));
        let mut other = intent.clone();
        other.generation = Uuid::new_v4();
        assert!(!reopened.retirement_confirmed(&other, &[intent.generation]));
        // Simulate a crash after the intent was durably removed.
        reopened.prune_retired_sidecars(&intent).unwrap();
        reopened
            .remove_execution_rows(&intent, &["intent"])
            .unwrap();
        assert!(path.exists());
        assert!(reopened.queued_intents().unwrap().is_empty());
        assert!(!path.exists());
        assert!(!reopened.retirement_confirmed(&intent, &[]));
        // A report acknowledgement already in flight can finish after the
        // reaper removes the cut. This sidecar is also safe to remove.
        let ack = reopened.path(intent.dispatch.work, "terminal-ack");
        save(
            &ack,
            &TerminalAck {
                work: dispatch.work,
                generation: intent.generation,
            },
            false,
        )
        .unwrap();
        assert!(reopened.queued_intents().unwrap().is_empty());
        assert!(!ack.exists());
        // A cut whose cleanup is not done stays, with its acknowledgement,
        // even when no intent remains.
        save(&path, &recovery::Cut::<u8>::new(intent.generation), false).unwrap();
        save(
            &ack,
            &TerminalAck {
                work: dispatch.work,
                generation: intent.generation,
            },
            false,
        )
        .unwrap();
        assert!(reopened.queued_intents().unwrap().is_empty());
        assert!(path.exists() && ack.exists());
    }

    #[test]
    fn renewal_recording_failure_is_counted_and_visible_after_reopen() {
        use canaveral_supervisor::Outcome;
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let root = directory.path().join("queue");
        let queue = Queue::open_with_clock(root.clone(), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let path = queue.path(dispatch.work, "renewal-status");
        assert_eq!(
            queue.track_renewal_recording(&intent, Ok(1)).unwrap(),
            Some(1)
        );
        assert!(!path.exists());
        for (index, outcome) in [Outcome::WrongRenewalPolicy, Outcome::JournalFull]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                queue
                    .track_renewal_recording::<()>(&intent, Err(outcome))
                    .unwrap(),
                None
            );
            let status: RenewalStatus = load(&path).unwrap().unwrap();
            assert_eq!(status.condition.as_deref(), Some(RENEWAL_RECORDING_FAILED));
            assert_eq!(status.recording_failures, index as u64 + 1);
            assert_eq!(status.work, dispatch.work);
            assert_eq!(status.generation, intent.generation);
        }
        let reopened = Queue::open_with_clock(root, subject, None).unwrap();
        assert_eq!(
            reopened.track_renewal_recording(&intent, Ok(2)).unwrap(),
            Some(2)
        );
        let status: RenewalStatus = load(&path).unwrap().unwrap();
        assert_eq!(status.condition, None);
        assert_eq!(status.recording_failures, 2);
    }

    /// The supervisor looks at every running task several times a second. An
    /// SD card cannot take a flushed file for each look.
    #[test]
    fn a_task_that_keeps_running_leaves_the_disk_alone() {
        use std::os::unix::fs::MetadataExt;
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let mut queue =
            Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        // Every durable write replaces its file, so it changes the inode.
        let files = || {
            std::fs::read_dir(&queue.root)
                .unwrap()
                .map(|entry| entry.unwrap())
                .map(|entry| (entry.file_name(), entry.metadata().unwrap().ino()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let boot = Uuid::from_u128(33);
        let at = |now| Some((boot, Instant(now)));
        queue.save_started(&intent, boot, Instant(3)).unwrap();
        let recorded = files();
        let flushed = private_file::flushes();
        for now in 1..100 {
            queue.save_started(&intent, boot, Instant(now + 3)).unwrap();
            assert_eq!(queue.result(&dispatch, at(now + 2)), RemoteResult::Started);
        }
        assert_eq!(files(), recorded);
        assert_eq!(private_file::flushes(), flushed);
        // Nobody looked again, another boot asks, or the row is another
        // execution's: the durable receipt alone has long lapsed.
        assert_eq!(queue.result(&dispatch, at(102)), RemoteResult::Unknown);
        let other_boot = Some((Uuid::from_u128(34), Instant(50)));
        assert_eq!(queue.result(&dispatch, other_boot), RemoteResult::Unknown);
        let running = |generation| Running {
            work: dispatch.work,
            generation,
            boot,
            valid_through: Instant(1_000),
        };
        queue.save_running(&running(Uuid::from_u128(98))).unwrap();
        assert_eq!(queue.result(&dispatch, at(50)), RemoteResult::Unknown);
        // A loss ends it at once, however long the last look still counts.
        queue.save_running(&running(intent.generation)).unwrap();
        assert_eq!(queue.result(&dispatch, at(50)), RemoteResult::Started);
        queue
            .record_authority_loss(&intent, liveness::AuthorityLoss::LeaseExpired, &"fixture")
            .unwrap();
        assert_eq!(queue.result(&dispatch, at(50)), RemoteResult::Unknown);
        // Without a usable memory-backed directory the receipt stays durable.
        queue.live = queue.path(dispatch.work, "intent").join("live");
        for now in [200, 201] {
            queue.save_started(&intent, boot, Instant(now + 3)).unwrap();
            assert_eq!(queue.result(&dispatch, at(now + 2)), RemoteResult::Started);
        }
    }

    /// Every replica renews its lease every few seconds. An SD card cannot
    /// take the flushed files of each renewal.
    #[test]
    fn lease_renewals_leave_the_disk_alone() {
        use std::os::unix::fs::MetadataExt;
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let mut queue =
            Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let files = |queue: &Queue| {
            std::fs::read_dir(&queue.root)
                .unwrap()
                .map(|entry| entry.unwrap())
                .map(|entry| (entry.file_name(), entry.metadata().unwrap().ino()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = files(&queue);
        let flushed = private_file::flushes();
        let armed = |due| {
            Some(recovery::ArmedDeadline {
                boot: Uuid::from_u128(33),
                due: Instant(due),
            })
        };
        assert_eq!(queue.renewed_deadline(&intent), None);
        let record = queue.live_execution(intent.generation).unwrap();
        assert!(!record.starts_with(&queue.root));
        for due in 1..100 {
            queue.save_renewed_deadline(&intent, armed(due)).unwrap();
        }
        assert_eq!(files(&queue), before);
        assert_eq!(private_file::flushes(), flushed);
        // A restarted executor knows how long the workload may have run.
        let reopened = Queue::open_with_clock(queue.root.clone(), subject, None).unwrap();
        assert_eq!(reopened.renewed_deadline(&intent), Some(armed(99)));
        reopened.save_renewed_deadline(&intent, None).unwrap();
        assert_eq!(reopened.renewed_deadline(&intent), Some(None));
        let other = Intent {
            generation: Uuid::from_u128(98),
            ..intent.clone()
        };
        assert_eq!(reopened.renewed_deadline(&other), None);
        // Retirement leaves nothing behind in memory.
        reopened.prune_retired_sidecars(&intent).unwrap();
        assert_eq!(std::fs::read_dir(&reopened.live).unwrap().count(), 0);
        // Without a memory-backed directory the deadline stays durable.
        queue.live = queue.path(dispatch.work, "intent").join("live");
        assert!(queue.live_execution(intent.generation).is_err());
        queue.save_renewed_deadline(&intent, armed(200)).unwrap();
        assert_ne!(files(&queue), before);
        assert_eq!(queue.renewed_deadline(&intent), Some(armed(200)));
    }

    #[test]
    fn authority_loss_is_named_in_the_receipt_and_survives_cleanup() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&dispatch).unwrap();
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let path = queue.path(dispatch.work, "receipt");
        let condition = || load::<Receipt>(&path).unwrap().unwrap().condition;
        let boot = Uuid::from_u128(33);
        let running = Some((boot, Instant(10)));
        queue
            .save_receipt(&intent, boot, Instant(50), RemoteResult::Started)
            .unwrap();
        assert_eq!(queue.result(&dispatch, running), RemoteResult::Started);
        for loss in [
            liveness::AuthorityLoss::LeaseExpired,
            liveness::AuthorityLoss::AttachmentCutoff,
            liveness::AuthorityLoss::AttachmentRenewalUnconfirmed,
            liveness::AuthorityLoss::AssignmentFenced,
            liveness::AuthorityLoss::ClockUnavailable,
        ] {
            queue
                .record_authority_loss(&intent, loss, &"fixture")
                .unwrap();
            assert_eq!(queue.result(&dispatch, running), RemoteResult::Unknown);
            assert_eq!(condition().as_deref(), Some(loss.condition()));
            assert!(loss.condition().starts_with("host_executor_"));
            // Cleanup rewrites an unknown receipt before it stops anything.
            queue
                .save_receipt(&intent, Uuid::nil(), Instant(0), RemoteResult::Unknown)
                .unwrap();
            assert_eq!(condition().as_deref(), Some(loss.condition()));
        }
        let reopened = Queue::open_with_clock(queue.root, subject, None).unwrap();
        reopened
            .save_receipt(&intent, Uuid::nil(), Instant(0), RemoteResult::Unknown)
            .unwrap();
        assert_eq!(
            condition().as_deref(),
            Some("host_executor_boot_clock_unavailable")
        );
        reopened
            .save_receipt(&intent, Uuid::nil(), Instant(0), RemoteResult::Absent)
            .unwrap();
        assert_eq!(
            condition().as_deref(),
            Some("host_executor_boot_clock_unavailable")
        );
        assert_eq!(reopened.result(&dispatch, running), RemoteResult::Absent);
        let exited = RemoteResult::Exited {
            container: 0,
            exit_status: 1,
        };
        reopened
            .save_receipt(&intent, Uuid::nil(), Instant(0), exited)
            .unwrap();
        assert_eq!(condition(), None);
        assert_eq!(reopened.result(&dispatch, running), exited);
        // Another execution's condition is never carried over.
        reopened
            .record_authority_loss(&intent, liveness::AuthorityLoss::LeaseExpired, &"fixture")
            .unwrap();
        let other = Intent {
            generation: Uuid::from_u128(99),
            ..intent
        };
        reopened
            .save_receipt(&other, Uuid::nil(), Instant(0), RemoteResult::Unknown)
            .unwrap();
        assert_eq!(condition(), None);
    }

    #[tokio::test]
    async fn a_container_starts_under_any_settled_list_of_control_voters() {
        let checkpoint = super::super::control::renewal_tests::heartbeat_tls()
            .await
            .checkpoint;
        let [voters] = checkpoint.voter_sets.as_slice() else {
            panic!("fixture has one voter set");
        };
        let sole = *voters.iter().next().unwrap();
        let (roster, _) = control_voters(&checkpoint).unwrap();
        assert!(roster.keys.keys().eq([&sole]));
        let second = Uuid::from_u128(4242);
        let mut joined = checkpoint.clone();
        joined.voter_sets = vec![[sole, second].into_iter().collect()];
        let authority = joined.authorities[&sole].clone();
        joined.authorities.insert(second, authority);
        let (roster, _) = control_voters(&joined).unwrap();
        assert_eq!(roster.keys.len(), 2);
        let mut joint = checkpoint.clone();
        joint.voter_sets.push([sole, second].into_iter().collect());
        let mut replaced = checkpoint.clone();
        replaced.voter_sets.push([second].into_iter().collect());
        for changing in [joint, replaced] {
            assert!(matches!(
                control_voters(&changing),
                Err(Failure::Local(name)) if name == CONTROL_VOTERS_CHANGING
            ));
        }
    }

    #[tokio::test]
    async fn placement_and_deadlines_take_the_roster_epoch_of_the_verified_checkpoint() {
        let checkpoint = super::super::control::renewal_tests::heartbeat_tls()
            .await
            .checkpoint;
        assert_eq!(checkpoint.epoch, EPOCH);
        let (roster, epoch) = control_voters(&checkpoint).unwrap();
        // One source: the epoch that projected the roster is the one placement
        // and the driver's deadline check use.
        assert_eq!(epoch.get(), checkpoint.epoch);
        assert_eq!(roster.epoch, epoch.get());
        assert!(epoch.admits(roster.epoch));
        // A deadline or placement of any other epoch arms nothing.
        for other in [0, EPOCH + 1, u64::MAX] {
            assert!(!epoch.admits(other), "epoch {other}");
        }
    }

    #[tokio::test]
    async fn a_checkpoint_outside_the_bootstrap_epoch_is_refused_and_widens_no_deadline() {
        let checkpoint = super::super::control::renewal_tests::heartbeat_tls()
            .await
            .checkpoint;
        // A member whose private state names a later epoch verifies a
        // checkpoint of that epoch. The executor still refuses it before
        // control contact, and an older or zero epoch is refused alike.
        for other in [0, EPOCH + 1, u64::MAX] {
            let mut mixed = checkpoint.clone();
            mixed.epoch = other;
            assert!(
                matches!(
                    control_voters(&mixed),
                    Err(Failure::Local(name)) if name == "node certificate operation failed"
                ),
                "epoch {other}"
            );
        }
        // Even a pin taken at a later epoch admits no deadline, neither its
        // own epoch nor the bootstrap one.
        let later = ExecutorEpoch(AuthorityEpoch::new(EPOCH + 1).unwrap());
        for deadline in [0, EPOCH, EPOCH + 1, u64::MAX] {
            assert!(!later.admits(deadline), "deadline epoch {deadline}");
        }
    }

    #[tokio::test]
    async fn a_failed_handoff_is_refused_only_while_no_intent_is_on_disk() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        let mut wrong = dispatch.clone();
        wrong.work.permit.reservation_revision = None;
        assert!(queue.enqueue(&wrong).is_err());
        assert_eq!(queue.start(&wrong).await, refused());
        // A conflicting intent reachable on disk can still be launched.
        let mut conflicting = dispatch.clone();
        conflicting.spec.name.push_str("-earlier");
        queue.enqueue(&conflicting).unwrap();
        assert!(queue.enqueue(&dispatch).is_err());
        assert_eq!(queue.start(&dispatch).await, RemoteResult::Unknown);
    }

    #[tokio::test]
    async fn work_of_a_restored_control_node_does_not_meet_used_permits() {
        let (subject, dispatch) = fixture();
        let directory = tempfile::tempdir().unwrap();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        // What the lost node still handed out after its last backup.
        for permit in 8..12 {
            let mut used = dispatch.clone();
            used.work.permit.id = permit;
            used.spec.name = format!("lost-{permit}");
            queue.enqueue(&used).unwrap();
        }
        // The same numbers again would never start.
        assert!(queue.enqueue(&dispatch).is_err());
        let mut restored = dispatch;
        restored.work.permit.id += canaveral_store::backup::NUMBER_MARGIN;
        queue.enqueue(&restored).unwrap();
        let newest = queue.queued_intents().unwrap().pop().unwrap();
        assert_eq!(newest.dispatch.work, restored.work);
    }

    pub(in crate::node_enrolment) fn fixture() -> (SubjectId, RemoteDispatch) {
        let subject = SubjectId {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(2),
            incarnation: 4,
        };
        let work = PermanentWork {
            object: Object {
                id: Uuid::from_u128(3),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(5),
                        project_id: Uuid::from_u128(6),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            replica: 0,
            permit: ReportPermit {
                id: 8,
                reservation_revision: Some(12),
                protection: PermanentProtection::Local,
                node: subject.actor(),
                generation: 1,
            },
        };
        let manifest = RegistryBlob {
            digest: format!("sha256:{}", "a".repeat(64)),
            size: 642,
            media_type: "application/vnd.oci.image.manifest.v1+json".into(),
        };
        (
            subject,
            RemoteDispatch {
                work,
                assignment_id: permanent_assignment(work.object, work.replica),
                spec: PermanentSpec {
                    schema_version: 1,
                    name: "fixture".into(),
                    workload: PermanentConfig::Service(ServiceSpec {
                        architecture: "aarch64".into(),
                        containers: vec![],
                        replicas: 1,
                        engine: None,
                        stopped: false,
                        internet_access: false,
                    }),
                },
                images: [(
                    Uuid::from_u128(9),
                    RegistryImageDescriptor {
                        name: RegistryRepository {
                            registry: "registry.example".into(),
                            repository: "fixture/hello".into(),
                        },
                        root: manifest.clone(),
                        manifest,
                        platform: RegistryPlatform::Arm64,
                    },
                )]
                .into(),
                own_image: None,
                progress: None,
            },
        )
    }

    #[tokio::test]
    async fn superseded_dispatch_observes_only_its_durable_terminal_receipt() {
        let (subject, original) = fixture();
        let directory = private_scratch();
        let queue = Queue::open_with_clock(directory.path().join("queue"), subject, None).unwrap();
        queue.enqueue(&original).unwrap();
        let intent = queue.intent(&original).unwrap().unwrap();
        let mut retiring = original.clone();
        retiring.spec.name.push_str("-edited");
        retiring.images.clear();
        retiring.progress = Some(RemoteProgress {
            work: original.work,
            sequence: 3,
            result: RemoteResult::Unknown,
        });
        assert!(queue.enqueue(&retiring).is_err());
        assert_eq!(queue.start(&retiring).await, RemoteResult::Unknown);
        assert_eq!(queue.observe(&retiring).await, RemoteResult::Unknown);
        assert!(queue.retirement_confirmed(&intent, &[intent.generation]));
        queue
            .save_receipt(
                &intent,
                Uuid::from_u128(77),
                Instant(u64::MAX),
                RemoteResult::Started,
            )
            .unwrap();
        assert_eq!(queue.observe(&retiring).await, RemoteResult::Unknown);
        queue
            .save_receipt(&intent, Uuid::nil(), Instant(0), RemoteResult::Absent)
            .unwrap();
        let reopened = Queue::open_with_clock(queue.root.clone(), subject, None).unwrap();
        assert!(!reopened.retirement_confirmed(&intent, &[intent.generation]));
        assert_eq!(reopened.observe(&retiring).await, RemoteResult::Absent);
        reopened
            .acknowledge_terminal(RemoteProgress {
                work: retiring.work,
                sequence: 4,
                result: RemoteResult::Absent,
            })
            .unwrap();
        assert!(reopened.retirement_confirmed(&intent, &[intent.generation]));

        let mut wrong = retiring.clone();
        wrong.work.permit.generation += 1;
        wrong.progress.as_mut().unwrap().work = wrong.work;
        assert_eq!(reopened.observe(&wrong).await, RemoteResult::Unknown);
        wrong = retiring.clone();
        wrong.assignment_id = Uuid::nil();
        assert_eq!(reopened.observe(&wrong).await, RemoteResult::Unknown);
        let wrong_intent = Intent {
            generation: Uuid::from_u128(99),
            ..intent
        };
        reopened
            .save_receipt(&wrong_intent, Uuid::nil(), Instant(0), RemoteResult::Absent)
            .unwrap();
        assert_eq!(reopened.observe(&retiring).await, RemoteResult::Unknown);
    }

    /// A daemon and an executor of two versions share this queue. An earlier
    /// executor refuses an intent that says it needs more, where it would
    /// launch the service without its variables.
    #[test]
    fn an_intent_names_the_features_an_earlier_executor_lacks() {
        // The intent as executors read it before the features existed.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(
            dead_code,
            reason = "only decoding is tested; nothing reads the fields"
        )]
        struct EarlierIntent {
            installation: Uuid,
            generation: Uuid,
            dispatch: serde_json::Value,
        }
        let (subject, mut dispatch) = fixture();
        let directory = private_scratch();
        let queue =
            Queue::open_with_clock(directory.path().join("private"), subject, None).unwrap();
        let read =
            |dispatch: &RemoteDispatch| std::fs::read(queue.path(dispatch.work, "intent")).unwrap();
        queue.enqueue(&dispatch).unwrap();
        serde_json::from_slice::<EarlierIntent>(&read(&dispatch)).unwrap();

        dispatch.work.permit.id += 1;
        let PermanentConfig::Service(service) = &mut dispatch.spec.workload else {
            unreachable!()
        };
        service.containers.push(ServiceContainer {
            name: "web".into(),
            image: ImageRef {
                id: Uuid::from_u128(9),
            }
            .into(),
            resources: Resources::default(),
            ports: vec![],
            health_check: None,
            restart_policy: RestartPolicy::Never,
            volumes: vec![],
            secrets: vec![],
            command: None,
            args: None,
            temporary_folders: None,
            environment: Some(vec![EnvironmentVariable {
                name: "GREETING".into(),
                value: "hello".into(),
            }]),
            model: None,
        });
        queue.enqueue(&dispatch).unwrap();
        assert!(serde_json::from_slice::<EarlierIntent>(&read(&dispatch)).is_err());
        assert_eq!(queue.queued_intents().unwrap().len(), 2);

        // This version in turn leaves work alone that needs a later one.
        let mut later: serde_json::Value = serde_json::from_slice(&read(&dispatch)).unwrap();
        assert_eq!(
            later["requires"],
            serde_json::json!([SERVICE_ENVIRONMENT_FEATURE])
        );
        later["requires"] = serde_json::json!(["later"]);
        save(&queue.path(dispatch.work, "intent"), &later, true).unwrap();
        assert_eq!(queue.queued_intents().unwrap().len(), 1);

        let published = |moves| -> BTreeSet<String> {
            publish_features(
                &queue.root,
                Offer {
                    containers: Availability::Ready,
                    moves,
                    ..Offer::default()
                },
            )
            .unwrap();
            let file = queue.root.join(canaverald::EXECUTOR_FEATURES_FILE);
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
        };
        assert!(published(true).contains(VOLUME_MOVE_FEATURE));
        let published = published(false);
        assert!(!published.contains(VOLUME_MOVE_FEATURE));
        assert!(matches!(&dispatch.spec.workload,
            PermanentConfig::Service(service) if service.supported_by(&published)));
        // The features file is no work.
        assert_eq!(queue.queued_intents().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn executor_observes_exact_durable_work_without_launching() {
        let (subject, mut dispatch) = fixture();
        let directory = private_scratch();
        let queue =
            Queue::open_with_clock(directory.path().join("private"), subject, None).unwrap();
        assert_eq!(queue.observe(&dispatch).await, RemoteResult::Unknown);
        assert!(queue.intent(&dispatch).unwrap().is_none());
        assert_eq!(queue.start(&dispatch).await, RemoteResult::Unknown);
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let restarted = Queue::open_with_clock(queue.root.clone(), subject, None).unwrap();
        dispatch.progress = Some(RemoteProgress {
            work: dispatch.work,
            sequence: 2,
            result: RemoteResult::Unknown,
        });
        assert_eq!(restarted.start(&dispatch).await, RemoteResult::Unknown);
        assert_eq!(restarted.intent(&dispatch).unwrap(), Some(intent.clone()));
        let boot = Uuid::from_u128(33);
        let mut receipt = Receipt {
            work: dispatch.work,
            generation: intent.generation,
            boot,
            valid_through: Instant(50),
            result: RemoteResult::Started,
            condition: None,
        };
        save(&queue.path(dispatch.work, "receipt"), &receipt, false).unwrap();
        assert_eq!(
            queue.result(&dispatch, Some((boot, Instant(49)))),
            RemoteResult::Started
        );
        assert_eq!(
            queue.result(&dispatch, Some((boot, Instant(50)))),
            RemoteResult::Unknown
        );
        assert_eq!(
            queue.result(&dispatch, Some((Uuid::nil(), Instant(49)))),
            RemoteResult::Unknown
        );
        let mut changed = dispatch.clone();
        let PermanentConfig::Service(service) = &mut changed.spec.workload else {
            unreachable!();
        };
        service.replicas += 1;
        assert_eq!(queue.intent(&changed).unwrap(), Some(intent.clone()));
        changed.spec.name.push_str("-changed");
        assert!(queue.intent(&changed).is_err());
        let path = queue.path(dispatch.work, "receipt");
        receipt.generation = Uuid::nil();
        save(&path, &receipt, true).unwrap();
        assert_eq!(
            queue.result(&dispatch, Some((boot, Instant(49)))),
            RemoteResult::Unknown
        );
        receipt.generation = intent.generation;
        save(&path, &receipt, true).unwrap();
        dispatch.work.permit.reservation_revision = Some(13);
        assert_eq!(
            queue.result(&dispatch, Some((boot, Instant(49)))),
            RemoteResult::Unknown
        );
        assert!(queue.enqueue(&dispatch).is_err());
    }

    /// A machine names no container image, and neither does a request to end
    /// a service.
    #[tokio::test]
    async fn a_running_vm_is_reported_and_so_is_its_end_under_newer_settings() {
        let (subject, mut dispatch) = fixture();
        dispatch.images.clear();
        dispatch.spec.workload = PermanentConfig::Vm(VmSpec {
            architecture: "x86_64".into(),
            resources: Resources {
                cpu_millicores: 1000,
                memory_bytes: 1 << 30,
                disk_bytes: 0,
                gpu_memory_bytes: 0,
            },
            boot: VmBoot::Linux {
                image: ImageRef {
                    id: Uuid::from_u128(40),
                },
            },
            volumes: vec![VolumeRef {
                id: Uuid::from_u128(41),
            }],
            secrets: vec![],
            stopped: false,
            ssh_keys: vec![],
        });
        let directory = private_scratch();
        let queue =
            Queue::open_with_clock(directory.path().join("private"), subject, None).unwrap();
        assert_eq!(queue.start(&dispatch).await, RemoteResult::Unknown);
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let boot = Uuid::from_u128(33);
        let now = Some((boot, Instant(49)));
        queue.save_started(&intent, boot, Instant(50)).unwrap();
        // Control has heard of the machine from its second question on.
        let mut asked = dispatch.clone();
        for result in [RemoteResult::Unknown, RemoteResult::Started] {
            asked.progress = Some(RemoteProgress {
                work: dispatch.work,
                sequence: 2,
                result,
            });
            assert_eq!(queue.observation(&asked, now), RemoteResult::Started);
        }
        let PermanentConfig::Vm(vm) = &mut asked.spec.workload else {
            unreachable!()
        };
        vm.resources.memory_bytes *= 2;
        assert_eq!(queue.observation(&asked, now), RemoteResult::Unknown);
        let ended = RemoteResult::Exited {
            container: 0,
            exit_status: 0,
        };
        queue
            .save_receipt(&intent, boot, Instant(0), ended)
            .unwrap();
        assert_eq!(queue.observation(&asked, now), ended);
    }

    #[tokio::test]
    async fn proven_absence_is_terminal_and_bound_to_the_exact_intent() {
        let (subject, dispatch) = fixture();
        let directory = private_scratch();
        let queue =
            Queue::open_with_clock(directory.path().join("private"), subject, None).unwrap();
        assert_eq!(queue.start(&dispatch).await, RemoteResult::Unknown);
        let intent = queue.intent(&dispatch).unwrap().unwrap();
        let path = queue.path(dispatch.work, "receipt");
        let mut receipt = Receipt {
            work: dispatch.work,
            generation: intent.generation,
            boot: Uuid::nil(),
            valid_through: Instant(0),
            result: RemoteResult::Absent,
            condition: None,
        };
        save(&path, &receipt, false).unwrap();
        // Absence needs no live clock, unlike a running receipt.
        assert_eq!(queue.result(&dispatch, None), RemoteResult::Absent);
        assert_eq!(queue.observe(&dispatch).await, RemoteResult::Absent);
        // A committed absence report confirms retirement for pruning.
        let report = RemoteProgress {
            work: dispatch.work,
            sequence: 4,
            result: RemoteResult::Absent,
        };
        assert!(!queue.retirement_confirmed(&intent, &[]));
        placement::Executor::acknowledge_terminal(&queue, report).unwrap();
        assert!(queue.retirement_confirmed(&intent, &[]));
        receipt.generation = Uuid::from_u128(77);
        save(&path, &receipt, true).unwrap();
        assert_eq!(queue.result(&dispatch, None), RemoteResult::Unknown);
        // A dispatch that carries a different command conflicts with the
        // queued intent instead of replacing it.
        let mut substituted = dispatch.clone();
        let PermanentConfig::Service(service) = &mut substituted.spec.workload else {
            unreachable!()
        };
        service.containers.push(ServiceContainer {
            name: "client".into(),
            image: ImageRef {
                id: Uuid::from_u128(5),
            }
            .into(),
            resources: Resources::default(),
            ports: Vec::new(),
            health_check: None,
            restart_policy: RestartPolicy::Never,
            volumes: Vec::new(),
            secrets: Vec::new(),
            command: Some(vec!["/bin/sh".into()]),
            args: None,
            environment: None,
            model: None,
            temporary_folders: None,
        });
        assert!(queue.intent(&substituted).is_err());
    }
}
