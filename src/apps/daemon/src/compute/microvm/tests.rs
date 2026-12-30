use super::*;
use canaveral_domain::{EphemeralLease, EphemeralSpec, NetworkAccess, Resources};
use canaveral_vm::{
    testing::{Injection, MemoryDriver, Operation},
    BootDisk, Limits,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

#[derive(Clone)]
struct FakeProvider {
    engine: MemoryDriver,
    kvm: bool,
    agent: Arc<AtomicBool>,
    /// How long preparing the disk takes.
    staging: Duration,
    /// How long the next look at the engine takes.
    late: Arc<Mutex<Duration>>,
    preparation: Arc<Mutex<Option<(VmSpec, u64, SupervisorToken)>>>,
    /// How often a guest was asked to end its programs.
    rested: Arc<Mutex<usize>>,
    /// What this host lost of the microVM, and whether it still runs then.
    lost: Arc<Mutex<Lost>>,
}

#[derive(Clone, Copy, Default)]
struct Lost {
    directory: bool,
    disk: bool,
    runs: bool,
}

impl Provider for FakeProvider {
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        let mut probe = self.engine.probe()?;
        probe.accelerator_present = self.kvm;
        probe.architectures = vec![Architecture::Aarch64];
        probe.limits = Limits {
            vcpus: 4,
            memory_mib: 2048,
        };
        Ok(probe)
    }

    fn now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.engine.continuous_now()
    }

    fn scoped(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        self.engine
            .advance(std::mem::take(&mut *self.late.lock().unwrap()));
        if self.lost.lock().unwrap().directory {
            // A driver knows nothing of a microVM without its directory.
            return Box::new(MemoryDriver::new(Uuid::new_v4()).scoped(owner));
        }
        self.engine.for_supervisor(owner)
    }

    fn prepare(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
        spec: &VmSpec,
        disk_bytes: u64,
    ) -> canaveral_vm::Result<InstanceHandle> {
        let prepared = self.engine.scoped(owner).prepare(id, spec)?;
        self.engine.advance(self.staging);
        *self.preparation.lock().unwrap() = Some((spec.clone(), disk_bytes, *owner));
        Ok(prepared.instance)
    }

    fn start_paused(
        &self,
        instance: &InstanceHandle,
        owner: &SupervisorToken,
        due: ContinuousInstant,
    ) -> canaveral_vm::Result<RunRef> {
        let driver = self.engine.scoped(owner);
        let result = driver.start_paused(instance);
        // Model the initial timer already installed when the launch reply is lost.
        let observed = driver.observe(instance)?;
        if let (VmState::Paused, Some(generation)) = (observed.state, observed.generation) {
            driver.arm_deadline(
                &RunRef {
                    instance: instance.clone(),
                    generation,
                },
                due,
                0,
            )?;
        }
        result
    }

    fn recover_for_cleanup(
        &self,
        id: Uuid,
        owner: &SupervisorToken,
    ) -> canaveral_vm::Result<Option<InstanceHandle>> {
        if self.lost.lock().unwrap().directory {
            return Ok(None);
        }
        let live = self
            .engine
            .list()?
            .into_iter()
            .find(|p| p.instance.id == id);
        let pending = self
            .engine
            .pending_removals()?
            .into_iter()
            .find(|handle| handle.id == id);
        if live.is_some() || pending.is_some() {
            if self
                .preparation
                .lock()
                .unwrap()
                .as_ref()
                .map(|(_, _, issued)| issued)
                != Some(owner)
            {
                return Err(DriverError::Refused(ErrorCode::SupervisorTokenMismatch));
            }
            if let Some(pending) = pending {
                self.engine.scoped(owner).destroy(&pending)?;
            }
        }
        Ok(live.map(|p| p.instance))
    }

    fn rest(&self, _: &InstanceHandle, _: Duration) -> io::Result<()> {
        *self.rested.lock().unwrap() += 1;
        Ok(())
    }

    fn keep(&self, instance: &InstanceHandle, owner: &SupervisorToken) -> canaveral_vm::Result<()> {
        let observed = self.engine.scoped(owner).observe(instance)?;
        assert_eq!(observed.state, VmState::Stopped);
        assert!(!self.lost.lock().unwrap().disk, "there is no disk to keep");
        Ok(())
    }

    fn remains(&self, id: Uuid) -> canaveral_vm::Result<SandboxRemains> {
        let lost = *self.lost.lock().unwrap();
        let prepared = self.engine.list()?;
        let record = !lost.directory && prepared.iter().any(|one| one.instance.id == id);
        Ok(SandboxRemains {
            record,
            disk: record && !lost.disk,
            processes: lost.runs,
        })
    }

    fn connect_agent(&self, _: &InstanceHandle, _: Duration) -> io::Result<UnixStream> {
        if self.agent.load(Ordering::Relaxed) {
            Ok(UnixStream::pair()?.0)
        } else {
            Err(io::ErrorKind::ConnectionRefused.into())
        }
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    provider: FakeProvider,
    request: EphemeralRequest,
}

impl Fixture {
    fn new() -> Self {
        let node = NodeActor {
            node_id: Uuid::new_v4(),
            incarnation: 2,
        };
        Self {
            directory: tempfile::tempdir().unwrap(),
            provider: FakeProvider {
                engine: MemoryDriver::new(Uuid::new_v4()),
                kvm: true,
                agent: Arc::new(AtomicBool::new(true)),
                staging: Duration::ZERO,
                late: Default::default(),
                preparation: Default::default(),
                rested: Default::default(),
                lost: Default::default(),
            },
            request: EphemeralRequest {
                id: Uuid::new_v4(),
                generation: 1,
                project: ProjectScope {
                    organisation_id: Uuid::new_v4(),
                    project_id: Uuid::new_v4(),
                },
                spec: EphemeralSpec {
                    kind: EphemeralKind::LinuxSandbox,
                    architecture: "aarch64".into(),
                    workload_kind: WorkloadKind::General,
                    image: "alpine/dev".into(),
                    image_source: ImageSource::Installation,
                    resources: Resources {
                        cpu_millicores: 2000,
                        memory_bytes: 256 * MIB,
                        disk_bytes: 64 * MIB,
                        gpu_memory_bytes: 0,
                    },
                    duration_seconds: 10,
                    access: Default::default(),
                    priority: 1,
                    level: None,
                    preemptible: true,
                    pause_at_end: false,
                    queue_deadline: 100,
                },
                created_at: 1,
                sequence: 1,
                submitted_turn: 1,
                version: 3,
                state: EphemeralState::Admitted,
                refusal: None,
                lease: Some(EphemeralLease {
                    id: Uuid::new_v4(),
                    node,
                    admitted_at: 10,
                    deadline: 20,
                    max_deadline: 100,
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
            },
        }
    }

    fn runtime(&self) -> LinuxMicroVm {
        LinuxMicroVm::new(
            self.directory.path().join("leases"),
            self.request.lease.unwrap().node,
            vec![InstallationImage {
                project: self.request.project,
                name: self.request.spec.image.clone(),
                architecture: Architecture::Aarch64,
                media: ResolvedBoot {
                    disk: BootDisk {
                        base: "/images/raw".into(),
                        sha256: [1; 32],
                    },
                    boot: Boot::Kernel {
                        kernel: "/images/kernel".into(),
                        initrd: None,
                        command_line: "quiet".into(),
                    },
                },
            }],
            Box::new(self.provider.clone()),
        )
        .unwrap()
    }

    fn instance(&self) -> InstanceHandle {
        self.provider.engine.list().unwrap().remove(0).instance
    }

    fn observe(&self) -> canaveral_vm::Observation {
        let owner = self
            .provider
            .preparation
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .2;
        self.provider
            .engine
            .scoped(&owner)
            .observe(&self.instance())
            .unwrap()
    }

    fn expire(&mut self) {
        self.request.version += 1;
        self.request.state = EphemeralState::Expired;
    }
}

fn apply(
    runtime: &LinuxMicroVm,
    request: &EphemeralRequest,
    at: Timestamp,
) -> Result<LeaseProgress, LeaseError> {
    runtime.reconcile(request, at, runtime.clock_sample()?)
}

#[test]
fn validates_project_image_resources_and_kvm_before_provisioning() {
    let mut fx = Fixture::new();
    fx.provider.kvm = false;
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Err(LeaseError::EngineUnavailable)
    ));
    fx.provider.kvm = true;
    let runtime = fx.runtime();
    let mut request = fx.request.clone();
    request.project.organisation_id = Uuid::new_v4();
    assert!(matches!(
        runtime.host_spec(&request, Uuid::new_v4()),
        Err(LeaseError::Media(MediaRefusal::ImageMissing))
    ));
    request = fx.request.clone();
    request.spec.image = "/etc/passwd".into();
    assert!(matches!(
        runtime.host_spec(&request, Uuid::new_v4()),
        Err(LeaseError::Media(MediaRefusal::ImageMissing))
    ));
    request = fx.request.clone();
    request.spec.access.insert(NetworkAccess::Internet);
    assert!(matches!(
        runtime.host_spec(&request, Uuid::new_v4()),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request = fx.request.clone();
    request.spec.resources.cpu_millicores = 1999;
    assert!(matches!(
        runtime.host_spec(&request, Uuid::new_v4()),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request.spec.resources.cpu_millicores = 5000;
    assert!(matches!(
        runtime.host_spec(&request, Uuid::new_v4()),
        Err(LeaseError::Media(MediaRefusal::InvalidShape))
    ));
    request = fx.request.clone();
    request.lease.as_mut().unwrap().node.incarnation += 1;
    assert!(matches!(
        apply(&runtime, &request, 10),
        Err(LeaseError::WrongAssignment)
    ));
    let unavailable = DriverError::Failed(ErrorCode::ScriptedFailure);
    fx.provider
        .engine
        .inject(Operation::Prepare, Injection::Before, unavailable);
    assert!(
        matches!(apply(&runtime, &fx.request, 10), Err(LeaseError::Driver(error)) if error == unavailable)
    );
    assert!(fx.provider.preparation.lock().unwrap().is_none());
    drop(runtime);
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    let preparation = fx.provider.preparation.lock().unwrap();
    let (spec, bytes, _) = preparation.as_ref().unwrap();
    assert_eq!((spec.vcpus, spec.memory_mib, *bytes), (2, 256, 64 * MIB));
    assert_eq!(spec.network, Network::None);
    assert!(spec.agent_channel);
    // The guest answers for this lease, whatever the image's own arguments say.
    let lease = fx.request.lease.unwrap().id;
    let Boot::Kernel { command_line, .. } = &spec.boot else {
        panic!("a microVM boots a kernel directly");
    };
    assert_eq!(*command_line, sandbox_command_line(lease));
}

#[test]
fn a_start_that_can_never_succeed_fails_and_a_passing_refusal_is_retried() {
    let refuse = |fx: &Fixture, code| {
        let refusal = DriverError::Refused(code);
        fx.provider
            .engine
            .inject(Operation::Prepare, Injection::Before, refusal);
        apply(&fx.runtime(), &fx.request, 10)
    };
    let fx = Fixture::new();
    assert!(matches!(
        refuse(&fx, ErrorCode::BaseImageVerificationFailed),
        Err(LeaseError::Unstartable(
            ErrorCode::BaseImageVerificationFailed
        ))
    ));
    // Control may not have heard of it yet. It is not started after all.
    assert_eq!(
        apply(&fx.runtime(), &fx.request, 10).unwrap(),
        LeaseProgress::Failed
    );
    assert!(fx.provider.preparation.lock().unwrap().is_none());

    let fx = Fixture::new();
    assert!(matches!(
        refuse(&fx, ErrorCode::FirecrackerIdentityExhausted),
        Err(LeaseError::Driver(_))
    ));
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
}

#[test]
fn a_start_that_keeps_failing_is_given_up_after_its_limit() {
    let mut fx = Fixture::new();
    let lease = fx.request.lease.as_mut().unwrap();
    lease.deadline = 10 + 10 * PREPARE_LIMIT.as_secs();
    lease.max_deadline = lease.deadline;
    let code = ErrorCode::CannotStageInstanceDiskOrBootFiles;
    let fail = |at| {
        let failure = DriverError::Failed(code);
        fx.provider
            .engine
            .inject(Operation::Prepare, Injection::Before, failure);
        apply(&fx.runtime(), &fx.request, at)
    };
    let second = Duration::from_secs(1);
    assert!(matches!(fail(10), Err(LeaseError::Driver(_))));
    fx.provider.engine.advance(PREPARE_LIMIT - second);
    let last = 10 + PREPARE_LIMIT.as_secs();
    assert!(matches!(fail(last - 1), Err(LeaseError::Driver(_))));
    fx.provider.engine.advance(second);
    assert!(matches!(fail(last), Err(LeaseError::Unstartable(found)) if found == code));
    assert_eq!(
        apply(&fx.runtime(), &fx.request, last).unwrap(),
        LeaseProgress::Failed
    );
}

#[test]
fn a_guest_is_ready_only_once_its_agent_answers() {
    let fx = Fixture::new();
    let runtime = fx.runtime();
    fx.provider.agent.store(false, Ordering::Relaxed);
    let lease = fx.request.lease.unwrap().id;
    for _ in 0..2 {
        assert_eq!(
            apply(&runtime, &fx.request, 10).unwrap(),
            LeaseProgress::Pending
        );
        assert!(runtime.connect_agent(lease).is_err());
    }
    assert_eq!(fx.observe().state, VmState::Running);
    fx.provider.engine.advance(Duration::from_secs(3));
    fx.provider.agent.store(true, Ordering::Relaxed);
    let LeaseProgress::Ready { startup } = apply(&runtime, &fx.request, 13).unwrap() else {
        panic!("the agent answered");
    };
    assert!(startup >= Duration::from_secs(3));
    assert!(runtime.connect_agent(lease).is_ok());
}

#[test]
fn slow_preparation_or_a_restart_leaves_the_guest_its_whole_boot_time() {
    for restart in [false, true] {
        let mut fx = Fixture::new();
        let lease = fx.request.lease.as_mut().unwrap();
        lease.deadline = 10 + 10 * BOOT_LIMIT.as_secs();
        lease.max_deadline = lease.deadline;
        fx.provider.agent.store(false, Ordering::Relaxed);
        if !restart {
            fx.provider.staging = 2 * BOOT_LIMIT;
        }
        let mut waited = Duration::ZERO;
        let mut runtime = fx.runtime();
        if restart {
            // The node process ends after the launch and before the resume.
            let lost = DriverError::OutcomeUnknown(ErrorCode::ScriptedFailure);
            fx.provider
                .engine
                .inject(Operation::StartPaused, Injection::After, lost);
            assert!(matches!(
                apply(&runtime, &fx.request, 10),
                Err(LeaseError::Driver(error)) if error == lost
            ));
            fx.provider.engine.advance(2 * BOOT_LIMIT);
            waited = 2 * BOOT_LIMIT;
            runtime = fx.runtime();
        }
        assert_eq!(
            apply(&runtime, &fx.request, 10 + waited.as_secs()).unwrap(),
            LeaseProgress::Pending
        );
        assert_eq!(fx.observe().state, VmState::Running);
        fx.provider.agent.store(true, Ordering::Relaxed);
        let LeaseProgress::Ready { startup } =
            apply(&runtime, &fx.request, 10 + 2 * BOOT_LIMIT.as_secs()).unwrap()
        else {
            panic!("the agent answered in time");
        };
        assert!(startup >= 2 * BOOT_LIMIT);
    }
}

#[test]
fn a_guest_whose_agent_never_answers_is_removed() {
    let mut fx = Fixture::new();
    let lease = fx.request.lease.as_mut().unwrap();
    lease.deadline = 10 + 2 * BOOT_LIMIT.as_secs();
    lease.max_deadline = lease.deadline;
    let runtime = fx.runtime();
    fx.provider.agent.store(false, Ordering::Relaxed);
    assert_eq!(
        apply(&runtime, &fx.request, 10).unwrap(),
        LeaseProgress::Pending
    );
    fx.provider.engine.advance(BOOT_LIMIT);
    assert_eq!(
        apply(&runtime, &fx.request, 10 + BOOT_LIMIT.as_secs()).unwrap(),
        LeaseProgress::Failed
    );
    assert!(fx.provider.engine.list().unwrap().is_empty());
}

#[test]
fn retry_refuses_saved_network_attachments_and_allows_cleanup() {
    for network in [
        Network::Isolated,
        Network::NamedAttachment("fixture".into()),
    ] {
        let mut fx = Fixture::new();
        let unavailable = DriverError::Failed(ErrorCode::ScriptedFailure);
        fx.provider
            .engine
            .inject(Operation::Prepare, Injection::Before, unavailable);
        let runtime = fx.runtime();
        assert!(
            matches!(apply(&runtime, &fx.request, 10), Err(LeaseError::Driver(error)) if error == unavailable)
        );
        let path = runtime
            .root
            .join(format!("{}.json", fx.request.lease.unwrap().id));
        let mut record = journal::read::<Record>(&path).unwrap().unwrap();
        assert!(matches!(record.phase, Phase::Preparing));
        let spec = record.host_spec.as_mut().unwrap();
        assert_eq!(spec.network, Network::None);
        spec.network = network;
        journal::save(&path, &record).unwrap();
        drop(runtime);

        let runtime = fx.runtime();
        assert!(matches!(
            apply(&runtime, &fx.request, 10),
            Err(LeaseError::State(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
        assert!(fx.provider.preparation.lock().unwrap().is_none());
        assert!(fx.provider.engine.list().unwrap().is_empty());

        fx.expire();
        assert_eq!(
            apply(&runtime, &fx.request, 20).unwrap(),
            LeaseProgress::Removed
        );
        let record = journal::read::<Record>(&path).unwrap().unwrap();
        assert!(matches!(record.phase, Phase::Removed));
    }
}

#[test]
fn restart_adopts_one_run_and_watchdog_enforces_the_committed_deadline() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    assert!(matches!(
        apply(&runtime, &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    let running = fx.observe();
    assert_eq!(running.state, VmState::Running);
    drop(runtime);
    fx.request.state = EphemeralState::Ready;
    fx.request.version += 1;
    fx.provider.engine.advance(Duration::from_secs(8));
    let runtime = fx.runtime();
    assert!(matches!(
        apply(&runtime, &fx.request, 18),
        Ok(LeaseProgress::Ready { .. })
    ));
    assert_eq!(fx.observe(), running);
    drop(runtime);
    fx.provider.engine.advance(Duration::from_secs(2));
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.expire();
    let runtime = fx.runtime();
    assert_eq!(
        apply(&runtime, &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.list().unwrap().is_empty());
    assert_eq!(
        apply(&runtime, &fx.request, 21).unwrap(),
        LeaseProgress::Removed
    );
}

#[test]
fn renewal_changes_the_watchdog_deadline_and_a_stale_lease_cannot_release_it() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    apply(&runtime, &fx.request, 10).unwrap();
    let mut stale = fx.request.clone();
    fx.provider.engine.advance(Duration::from_secs(5));
    fx.request.state = EphemeralState::Ready;
    fx.request.version += 1;
    fx.request.lease.as_mut().unwrap().deadline = 25;
    assert!(matches!(
        apply(&runtime, &fx.request, 15),
        Ok(LeaseProgress::Ready { .. })
    ));
    stale.state = EphemeralState::Released;
    assert!(matches!(
        apply(&runtime, &stale, 16),
        Err(LeaseError::StaleRequest)
    ));
    fx.provider.engine.advance(Duration::from_secs(5));
    assert_eq!(fx.observe().state, VmState::Running);
    fx.request.version += 1;
    fx.request.state = EphemeralState::Released;
    fx.provider.engine.interrupt_destroy();
    assert!(matches!(
        apply(&runtime, &fx.request, 20),
        Err(LeaseError::Driver(DriverError::OutcomeUnknown(_)))
    ));
    assert_eq!(fx.provider.engine.pending_removals().unwrap().len(), 1);
    drop(runtime);
    assert_eq!(
        apply(&fx.runtime(), &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.pending_removals().unwrap().is_empty());
}

#[test]
fn restart_recovers_paused_start_and_lost_resume_reply_without_repeating_either() {
    let fx = Fixture::new();
    let unknown = DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::After, unknown);
    assert!(
        matches!(apply(&fx.runtime(), &fx.request, 10), Err(LeaseError::Driver(error)) if error == unknown)
    );
    let paused = fx.observe();
    assert_eq!(paused.state, VmState::Paused);
    fx.provider
        .engine
        .inject(Operation::Resume, Injection::After, unknown);
    assert!(
        matches!(apply(&fx.runtime(), &fx.request, 10), Err(LeaseError::Driver(error)) if error == unknown)
    );
    assert_eq!(fx.observe().state, VmState::Running);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::Before, unknown);
    fx.provider
        .engine
        .inject(Operation::Resume, Injection::Before, unknown);
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 10),
        Ok(LeaseProgress::Ready { .. })
    ));
    assert_eq!(fx.observe().generation, paused.generation);
}

#[test]
fn release_never_claims_an_unrelated_instance_or_cleans_an_unknown_stop() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    let id = fx.request.lease.unwrap().id;
    let host = runtime.host_spec(&fx.request, id).unwrap();
    let foreign = fx.provider.engine.prepare(id, &host).unwrap().instance;
    fx.request.state = EphemeralState::Released;
    assert!(matches!(
        apply(&runtime, &fx.request, 10),
        Err(LeaseError::Driver(DriverError::Refused(
            ErrorCode::SupervisorTokenMismatch
        )))
    ));
    assert_eq!(fx.instance(), foreign);

    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    apply(&runtime, &fx.request, 10).unwrap();
    fx.request.version += 1;
    fx.request.state = EphemeralState::Released;
    let unknown = DriverError::OutcomeUnknown(ErrorCode::CannotVerifyWorkloadStop);
    fx.provider
        .engine
        .inject(Operation::ForceStop, Injection::Before, unknown);
    assert!(
        matches!(apply(&runtime, &fx.request, 11), Err(LeaseError::Driver(error)) if error == unknown)
    );
    assert_eq!(fx.observe().state, VmState::Running);
    assert_eq!(
        apply(&runtime, &fx.request, 11).unwrap(),
        LeaseProgress::Removed
    );
}

#[test]
fn watchdog_expires_a_paused_launch_with_a_lost_reply() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    let unknown = DriverError::OutcomeUnknown(ErrorCode::InterruptedLaunch);
    fx.provider
        .engine
        .inject(Operation::StartPaused, Injection::After, unknown);
    let sampled = runtime.clock_sample().unwrap();
    // Time spent obtaining the committed record counts toward the deadline.
    fx.provider.engine.advance(Duration::from_secs(3));
    assert!(matches!(
        runtime.reconcile(&fx.request, 10, sampled),
        Err(LeaseError::Driver(error)) if error == unknown
    ));
    assert_eq!(fx.observe().state, VmState::Paused);
    drop(runtime);
    fx.provider.engine.advance(Duration::from_secs(7));
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.expire();
    assert_eq!(
        apply(&fx.runtime(), &fx.request, 20).unwrap(),
        LeaseProgress::Removed
    );
    assert!(fx.provider.engine.list().unwrap().is_empty());
}

impl Fixture {
    fn change(&mut self, state: EphemeralState, change: impl FnOnce(&mut EphemeralLease)) {
        self.request.version += 1;
        self.request.state = state;
        change(self.request.lease.as_mut().unwrap());
    }

    /// Runs the microVM and asks to pause it.
    fn pausing() -> Self {
        let mut fx = Self::new();
        let first = apply(&fx.runtime(), &fx.request, 10);
        assert!(matches!(first, Ok(LeaseProgress::Ready { .. })));
        fx.change(EphemeralState::Pausing, |_| ());
        fx
    }

    /// Runs the microVM and pauses it.
    fn paused() -> Self {
        let mut fx = Self::pausing();
        let kept = apply(&fx.runtime(), &fx.request, 11);
        assert!(matches!(kept, Ok(LeaseProgress::Kept)), "{kept:?}");
        fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
        fx
    }

    fn lose(&self, lost: Lost) {
        *self.provider.lost.lock().unwrap() = lost;
    }

    /// What the node makes of the request now.
    fn now(&self, at: Timestamp) -> LeaseProgress {
        apply(&self.runtime(), &self.request, at).unwrap()
    }

    /// Gives it its room back at `at`.
    fn resume(&mut self, at: Timestamp) {
        self.change(EphemeralState::Admitted, |lease| {
            lease.resumed_until = lease.kept_until.take();
            lease.admitted_at = at;
            lease.deadline = at + 10;
            lease.max_deadline = at + 100;
        });
    }
}

#[test]
fn a_paused_microvm_keeps_its_disk_and_starts_again_after_its_first_deadline() {
    let mut fx = Fixture::paused();
    assert_eq!(*fx.provider.rested.lock().unwrap(), 1);
    let instance = fx.instance();
    assert_eq!(fx.observe().state, VmState::Stopped);
    // The node process starts anew, and the first deadline passes.
    fx.provider.engine.advance(Duration::from_secs(60));
    let kept = apply(&fx.runtime(), &fx.request, 70);
    assert!(matches!(kept, Ok(LeaseProgress::Kept)), "{kept:?}");
    assert_eq!(fx.instance(), instance);
    assert_eq!(
        *fx.provider.rested.lock().unwrap(),
        1,
        "it was stopped twice"
    );
    fx.resume(70);
    let ready = apply(&fx.runtime(), &fx.request, 70);
    assert!(
        matches!(ready, Ok(LeaseProgress::Ready { .. })),
        "{ready:?}"
    );
    assert_eq!(fx.instance(), instance);
    assert_eq!(fx.observe().state, VmState::Running);
}

#[test]
fn a_resumed_microvm_that_does_not_start_keeps_its_disk() {
    let mut fx = Fixture::paused();
    let instance = fx.instance();
    fx.provider.agent.store(false, Ordering::Relaxed);
    fx.resume(20);
    fx.request.lease.as_mut().unwrap().deadline = 110;
    let booting = apply(&fx.runtime(), &fx.request, 20);
    assert!(matches!(booting, Ok(LeaseProgress::Pending)), "{booting:?}");
    fx.provider.engine.advance(BOOT_LIMIT);
    let at = 20 + BOOT_LIMIT.as_secs();
    let kept = apply(&fx.runtime(), &fx.request, at);
    assert!(matches!(kept, Ok(LeaseProgress::Kept)), "{kept:?}");
    assert_eq!(fx.instance(), instance);
    assert_eq!(fx.observe().state, VmState::Stopped);
}

#[test]
fn a_paused_microvm_is_removed_at_its_end_and_never_replaced_by_a_new_one() {
    let mut fx = Fixture::paused();
    fx.change(EphemeralState::Released, |_| ());
    let removed = apply(&fx.runtime(), &fx.request, 30);
    assert!(matches!(removed, Ok(LeaseProgress::Removed)), "{removed:?}");
    assert!(fx.provider.engine.list().unwrap().is_empty());

    // Its journal and its disk are lost.
    let mut fx = Fixture::paused();
    let runtime = fx.runtime();
    runtime.forget(fx.request.lease.unwrap().id).unwrap();
    fx.resume(20);
    assert_eq!(fx.now(20), LeaseProgress::Lost);
    assert!(fx.provider.engine.list().unwrap().is_empty());
}

/// Control can be away when the guest of a resumed microVM answers. Until it
/// has heard that, a stop of the microVM must not cost the files.
#[test]
fn a_resumed_microvm_that_stops_before_control_saw_it_ready_keeps_its_disk() {
    let resumed = || {
        let mut fx = Fixture::paused();
        let instance = fx.instance();
        fx.resume(20);
        assert!(matches!(fx.now(20), LeaseProgress::Ready { .. }));
        (fx, instance)
    };
    let halt = |fx: &Fixture| {
        let run = RunRef {
            instance: fx.instance(),
            generation: fx.observe().generation.unwrap(),
        };
        let owner = fx.provider.preparation.lock().unwrap().as_ref().unwrap().2;
        let stopped = fx.provider.engine.scoped(&owner).force_stop(&run);
        assert_eq!(stopped, Ok(StopOutcome::Stopped));
    };
    // It stops by itself.
    let (mut fx, instance) = resumed();
    halt(&fx);
    assert_eq!(fx.now(21), LeaseProgress::Kept);
    // Control still wants it to run, so it starts again.
    assert!(matches!(fx.now(22), LeaseProgress::Ready { .. }));
    halt(&fx);
    assert_eq!(fx.now(23), LeaseProgress::Kept);
    assert_eq!(fx.instance(), instance);
    // Control heard that it was ready after all, and nothing runs any more.
    fx.change(EphemeralState::Ready, |lease| lease.resumed_until = None);
    assert_eq!(fx.now(24), LeaseProgress::Kept);
    assert_eq!(fx.instance(), instance);

    // Its time runs out.
    let (fx, instance) = resumed();
    fx.provider.engine.advance(Duration::from_secs(10));
    assert_eq!(fx.now(30), LeaseProgress::Kept);
    assert_eq!(fx.instance(), instance);

    // Control has heard it, so this is a stop like any other.
    let (mut fx, _) = resumed();
    fx.change(EphemeralState::Ready, |lease| lease.resumed_until = None);
    halt(&fx);
    assert_eq!(fx.now(21), LeaseProgress::Failed);
    assert!(fx.provider.engine.list().unwrap().is_empty());
}

/// The backup is from before the pause, so the restored control node believes
/// that the microVM runs.
#[test]
fn a_restore_from_before_a_pause_does_not_cost_the_disk() {
    let mut fx = Fixture::paused();
    let instance = fx.instance();
    fx.change(EphemeralState::Ready, |lease| lease.kept_until = None);
    fx.request.version += 1 << 40;
    assert_eq!(fx.now(12), LeaseProgress::Kept);
    assert_eq!(fx.now(12), LeaseProgress::Kept, "control missed the report");
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
    fx.resume(30);
    assert!(matches!(fx.now(30), LeaseProgress::Ready { .. }));
    assert_eq!(fx.instance(), instance);
}

/// The node has not seen the renewal when the pause arrives.
#[test]
fn a_pause_right_after_a_renewal_can_be_repeated() {
    let renewed = |lease: &mut EphemeralLease| lease.deadline += 5;
    let mut fx = Fixture::pausing();
    renewed(fx.request.lease.as_mut().unwrap());
    assert_eq!(fx.now(11), LeaseProgress::Kept);
    assert_eq!(fx.now(11), LeaseProgress::Kept, "control missed the report");
    fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
    assert_eq!(fx.now(12), LeaseProgress::Kept);

    // The disk is away when a resume with its new deadline arrives.
    fx.lose(Lost {
        disk: true,
        ..Lost::default()
    });
    fx.resume(30);
    assert_eq!(fx.now(30), LeaseProgress::Lost);
    assert_eq!(fx.now(30), LeaseProgress::Lost, "control missed the report");
}

/// The journals went away while it ran, so its pause ended without its files.
/// They come back just after control gave it its room for a resume.
#[test]
fn a_journal_that_comes_back_after_a_resume_does_not_cost_the_disk() {
    let mut fx = Fixture::pausing();
    let instance = fx.instance();
    let journals = fx.directory.path().join("leases");
    let away = fx.directory.path().join("away");
    fs::rename(&journals, &away).unwrap();
    fx.provider.engine.advance(Duration::from_secs(10));
    assert_eq!(fx.now(20), LeaseProgress::Lost);
    fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
    fx.resume(30);
    fs::remove_dir_all(&journals).unwrap();
    fs::rename(&away, &journals).unwrap();
    assert_eq!(fx.now(30), LeaseProgress::Kept);
    assert_eq!(fx.instance(), instance);
    // The next resume finds them.
    fx.change(EphemeralState::Paused, |lease| {
        lease.kept_until = lease.resumed_until.take();
    });
    fx.resume(31);
    assert!(matches!(fx.now(31), LeaseProgress::Ready { .. }));
    assert_eq!(fx.instance(), instance);
}

/// The disk with the node's state is not mounted for a while.
#[test]
fn a_paused_microvm_outlives_a_time_without_its_journal() {
    let mut fx = Fixture::paused();
    let instance = fx.instance();
    let journals = fx.directory.path().join("leases");
    let away = fx.directory.path().join("away");
    fs::rename(&journals, &away).unwrap();
    assert_eq!(fx.now(30), LeaseProgress::Pending);
    fx.resume(30);
    assert_eq!(fx.now(30), LeaseProgress::Lost);
    fx.change(EphemeralState::Paused, |lease| {
        lease.kept_until = lease.resumed_until.take();
    });
    assert_eq!(fx.now(31), LeaseProgress::Pending);

    fs::remove_dir_all(&journals).unwrap();
    fs::rename(&away, &journals).unwrap();
    assert_eq!(fx.now(32), LeaseProgress::Kept);
    fx.resume(33);
    assert!(matches!(fx.now(33), LeaseProgress::Ready { .. }));
    assert_eq!(fx.instance(), instance);

    // A pause ends without the journal too, once nothing runs any more.
    let fx = Fixture::pausing();
    fs::remove_dir_all(fx.directory.path().join("leases")).unwrap();
    let running = Lost {
        runs: true,
        ..Lost::default()
    };
    fx.lose(running);
    assert_eq!(fx.now(11), LeaseProgress::Pending);
    fx.lose(Lost::default());
    assert_eq!(fx.now(20), LeaseProgress::Lost);
}

#[test]
fn a_pause_ends_when_the_files_of_the_microvm_are_lost() {
    let mut fx = Fixture::pausing();
    let gone = Lost {
        directory: true,
        ..Lost::default()
    };
    fx.lose(Lost { runs: true, ..gone });
    // Its watchdog ends it at the deadline. Until then it holds its room.
    assert_eq!(fx.now(11), LeaseProgress::Pending);
    fx.lose(gone);
    assert_eq!(fx.now(20), LeaseProgress::Lost);
    assert_eq!(fx.now(20), LeaseProgress::Lost, "control missed the report");
    fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
    fx.resume(30);
    assert_eq!(fx.now(30), LeaseProgress::Lost);
    fx.change(EphemeralState::Released, |_| ());
    fx.lose(Lost { runs: true, ..gone });
    assert!(matches!(
        apply(&fx.runtime(), &fx.request, 31),
        Err(LeaseError::OwnershipUnconfirmed)
    ));
    fx.lose(gone);
    assert_eq!(fx.now(31), LeaseProgress::Removed);

    // Only its disk is lost.
    let mut fx = Fixture::pausing();
    fx.lose(Lost {
        disk: true,
        ..Lost::default()
    });
    assert_eq!(fx.now(11), LeaseProgress::Lost);
    assert_eq!(fx.observe().state, VmState::Stopped);
    fx.change(EphemeralState::Paused, |lease| lease.kept_until = Some(900));
    fx.resume(30);
    assert_eq!(fx.now(30), LeaseProgress::Lost);
    assert_eq!(fx.observe().state, VmState::Stopped, "it started again");
    fx.change(EphemeralState::Released, |_| ());
    assert_eq!(fx.now(31), LeaseProgress::Removed);
    assert!(fx.provider.engine.list().unwrap().is_empty());
}

#[test]
fn a_microvm_that_pauses_at_its_end_waits_for_control_with_its_disk() {
    for (ended, renewed) in [(false, false), (false, true), (true, false)] {
        let mut fx = Fixture::new();
        fx.request.spec.pause_at_end = true;
        let first = apply(&fx.runtime(), &fx.request, 10);
        assert!(matches!(first, Ok(LeaseProgress::Ready { .. })));
        fx.change(EphemeralState::Ready, |_| ());
        let instance = fx.instance();
        // Its deadline passes while control is away.
        fx.provider.engine.advance(Duration::from_secs(60));
        for _ in 0..2 {
            let waits = apply(&fx.runtime(), &fx.request, 70);
            assert!(matches!(waits, Ok(LeaseProgress::Kept)), "{waits:?}");
        }
        assert_eq!(fx.instance(), instance);
        assert_eq!(fx.observe().state, VmState::Stopped);
        if renewed {
            // Control had renewed it before that, and says so only now.
            fx.change(EphemeralState::Ready, |lease| lease.deadline = 80);
            assert_eq!(fx.now(71), LeaseProgress::Kept);
            assert_eq!(fx.instance(), instance);
        }
        if ended {
            fx.change(EphemeralState::Expired, |_| ());
            let removed = apply(&fx.runtime(), &fx.request, 71);
            assert!(matches!(removed, Ok(LeaseProgress::Removed)), "{removed:?}");
            assert!(fx.provider.engine.list().unwrap().is_empty());
        } else {
            fx.change(EphemeralState::Pausing, |_| ());
            let kept = apply(&fx.runtime(), &fx.request, 71);
            assert!(matches!(kept, Ok(LeaseProgress::Kept)), "{kept:?}");
            assert_eq!(fx.instance(), instance);
        }
    }
}

#[test]
fn a_deadline_during_a_step_does_not_cost_the_disk() {
    for pause_at_end in [true, false] {
        let mut fx = Fixture::new();
        fx.request.spec.pause_at_end = pause_at_end;
        let first = apply(&fx.runtime(), &fx.request, 10);
        assert!(matches!(first, Ok(LeaseProgress::Ready { .. })));
        fx.change(EphemeralState::Ready, |_| ());
        fx.provider.engine.advance(Duration::from_secs(9));
        *fx.provider.late.lock().unwrap() = Duration::from_secs(1);
        let ended = if pause_at_end {
            LeaseProgress::Kept
        } else {
            LeaseProgress::Failed
        };
        assert_eq!(fx.now(19), ended);
        assert_eq!(
            fx.provider.engine.list().unwrap().len(),
            usize::from(pause_at_end)
        );
    }
}

/// A restored control node knows the request from before a renewal. It raises
/// the version, because this node refuses an older one, also to end the lease.
#[test]
fn a_lease_ends_at_an_earlier_deadline_that_a_restored_control_node_knows() {
    let mut fx = Fixture::new();
    let runtime = fx.runtime();
    apply(&runtime, &fx.request, 10).unwrap();
    let mut restored = fx.request.clone();
    fx.request.state = EphemeralState::Ready;
    fx.request.version += 1;
    fx.request.lease.as_mut().unwrap().deadline = 90;
    apply(&runtime, &fx.request, 11).unwrap();

    restored.state = EphemeralState::Expired;
    restored.version += 1;
    assert!(matches!(
        apply(&runtime, &restored, 20),
        Err(LeaseError::StaleRequest)
    ));
    restored.version += 1 << 40;
    assert_eq!(
        apply(&runtime, &restored, 20).unwrap(),
        LeaseProgress::Removed
    );
}

#[test]
fn priority_notice_leaves_the_microvm_and_disk_until_pause_is_committed() {
    let mut fx = Fixture::new();
    assert!(matches!(fx.now(10), LeaseProgress::Ready { .. }));
    let instance = fx.instance();
    fx.change(EphemeralState::PreemptionNotice, |lease| {
        lease.priority_interrupted = true;
        lease.notice_from = Some(EphemeralState::Ready);
        lease.notice_deadline = Some(12);
        lease.notice_hold = Some(Uuid::from_u128(77));
    });
    let _ = fx.now(11);
    assert_eq!(fx.observe().state, VmState::Running);
    let _ = fx.now(12);
    assert_eq!(fx.observe().state, VmState::Running);
    fx.change(EphemeralState::Pausing, |lease| {
        lease.notice_from = None;
        lease.notice_deadline = None;
        lease.notice_hold = None;
    });
    assert_eq!(fx.now(13), LeaseProgress::Kept);
    assert_eq!(fx.observe().state, VmState::Stopped);
    assert_eq!(fx.instance(), instance);
}
