use super::*;
use canaveral_container::{
    keeper, ContainerRuntime, Effect, Lifecycle, Outcome as ContainerOutcome,
};
use canaveral_vm::{
    ContinuousInstant, Driver, DriverError, ErrorCode as DriverCode, InstanceHandle, Observation,
    Prepared, Probe, RunRef, StopOutcome, SupervisorToken, VmSpec, VmState,
};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Mutex,
};

const UNSUPPORTED: DriverError = DriverError::Refused(DriverCode::DeadlineUnsupported);
const UNKNOWN: DriverError = DriverError::OutcomeUnknown(DriverCode::RunContainmentUnverified);

/// How this replica ends when this process no longer can end it.
pub(super) struct Kept {
    pub(super) keeper: Arc<keeper::Client>,
    pub(super) service: Uuid,
    pub(super) launch: [u8; 32],
}

pub(super) struct ContainerDriver {
    pub(super) instance: InstanceHandle,
    pub(super) generation: Uuid,
    /// The verified checkpoint epoch that also fixed the roster and placement.
    pub(super) epoch: ExecutorEpoch,
    pub(super) execution: containers::Execution,
    pub(super) clock: BootClock,
    pub(super) runtime: Arc<Mutex<containers::Runtime>>,
    pub(super) writers: Option<Arc<canaverald::member_volumes::ServiceWriters>>,
    pub(super) work: PermanentWork,
    pub(super) owner: SupervisorToken,
    pub(super) watchdog: Mutex<Option<Arc<containers::StopWatchdog>>>,
    pub(super) kept: Option<Kept>,
    pub(super) phase: Mutex<Phase>,
    pub(super) armed_until: AtomicU64,
    pub(super) forced: AtomicBool,
    pub(super) exit: Mutex<Option<(u16, u32)>>,
    pub(super) exit_path: PathBuf,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Phase {
    Empty,
    Prepared,
    Paused,
    Released,
    Stopped,
}

struct Binding<'a>(&'a ContainerDriver);

impl ContainerDriver {
    pub(super) fn set_phase(&self, phase: Phase) -> Result<(), Failure> {
        *self
            .phase
            .lock()
            .map_err(|_| local("host_executor_driver_unavailable"))? = phase;
        Ok(())
    }

    pub(super) fn operation(&self, offset: u64) -> containers::Request {
        // A validated permit is a bounded globally unique control sequence.
        let operation = self.execution.permit;
        let uuid: Uuid = operation.into();
        let base = u64::try_from(uuid.as_u128()).expect("validated permit");
        containers::Request {
            operation: NonZeroU64::new(base * 32 + offset).expect("positive permit"),
            execution: self.execution,
        }
    }

    /// Stops taking exits as natural ones, before the task is asked to end.
    /// It can write its last, so no snapshot holds back its volume from here.
    pub(super) fn ending(&self) {
        if let Some(writers) = &self.writers {
            writers.let_go(self.work);
        }
        self.forced.store(true, Ordering::Release);
    }

    pub(super) fn fence(&self) {
        self.ending();
        let armed = self.armed_until.swap(0, Ordering::AcqRel) != 0;
        let Some(guard) = self.watchdog.lock().ok().and_then(|guard| guard.clone()) else {
            return;
        };
        guard.fence();
        if let (true, Some(kept), Ok((group, _))) = (armed, &self.kept, guard.group()) {
            kept.keeper.end(&group);
        }
    }

    /// Have the keeper confirm a deadline before this process counts on it.
    /// Returns whether it did. A silent keeper still holds the deadline before
    /// this one, so a short silence ends nothing.
    fn confirm(
        &self,
        guard: &containers::StopWatchdog,
        deadline: u64,
        first: bool,
    ) -> canaveral_vm::Result<bool> {
        let Some(kept) = &self.kept else {
            return Ok(true);
        };
        let (group, inode) = guard.group().map_err(|_| UNKNOWN)?;
        let confirmed = if first {
            kept.keeper.register(&keeper::Registration {
                group,
                inode,
                deadline,
                execution: self.execution,
                generation: self.generation,
                service: kept.service,
                launch: kept.launch,
            })
        } else {
            kept.keeper.renew(&group, deadline)
        };
        let Err(failure) = confirmed else {
            return Ok(true);
        };
        let waits = !first && failure == keeper::Failure::Unreachable && self.within_deadline();
        tracing::warn!(
            condition = "host_executor_keeper_deadline_unconfirmed",
            permit = %Uuid::from(self.execution.permit),
            first,
            waits,
            ?failure,
            "the keeper did not confirm this container's new deadline"
        );
        if waits {
            Ok(false)
        } else {
            Err(UNKNOWN)
        }
    }

    fn within_deadline(&self) -> bool {
        self.clock
            .sample_non_decreasing()
            .is_some_and(|(_, now)| now.0 < self.armed_until.load(Ordering::Acquire))
    }

    fn observe_owned(&self, instance: &InstanceHandle) -> canaveral_vm::Result<Observation> {
        if instance != &self.instance {
            return Ok(Observation::new(VmState::NotOwned, None));
        }
        let phase = *self.phase.lock().map_err(|_| UNKNOWN)?;
        match phase {
            Phase::Empty | Phase::Prepared | Phase::Stopped => {
                return Ok(Observation::new(VmState::Stopped, None));
            }
            Phase::Paused => {
                return Ok(Observation::new(VmState::Paused, Some(self.generation)));
            }
            Phase::Released => {}
        }
        let observed = self
            .runtime
            .lock()
            .map_err(|_| UNKNOWN)?
            .observe_current(self.execution, &container_floors())
            .map_err(|_| UNKNOWN)?;
        // Sampled after the tasks: the keeper can end the group at any time.
        let unfenced = self
            .watchdog
            .lock()
            .map_err(|_| UNKNOWN)?
            .as_ref()
            .is_some_and(|guard| guard.unfenced());
        let authorized = unfenced && self.within_deadline();
        if authorized && !self.forced.load(Ordering::Acquire) && observed.foreign.is_empty() {
            self.record_exits(observed.members.iter().enumerate().filter_map(
                |(ordinal, member)| match member.lifecycle {
                    Lifecycle::Exited { status, .. } => {
                        Some((u16::try_from(ordinal).ok()?, status))
                    }
                    _ => None,
                },
            ))?;
        }
        let state = match observed.replica {
            Lifecycle::Running if !observed.held => VmState::Running,
            // Require explicit cgroup containment and task cleanup before
            // reporting stop, even after an engine exit report.
            Lifecycle::Exited { .. } | Lifecycle::Absent { .. } => VmState::ExitedUnverified,
            _ => VmState::LaunchUnknown,
        };
        Ok(Observation::new(state, Some(self.generation)))
    }

    fn record_exits(
        &self,
        observed: impl IntoIterator<Item = (u16, u32)>,
    ) -> canaveral_vm::Result<()> {
        let mut known = self.exit.lock().map_err(|_| UNKNOWN)?;
        let exit = NaturalExit::accumulate(*known, observed);
        if exit != *known {
            *known = exit;
            if let Some(exit) = exit {
                if let Err(error) = NaturalExit::persist(&self.exit_path, self.generation, exit) {
                    tracing::warn!(condition = "host_executor_exit_evidence_unavailable", %error, "could not save natural exit before cleanup");
                }
            }
        }
        Ok(())
    }

    pub(super) fn fence_natural_end(&self) -> canaveral_vm::Result<()> {
        let deadline = self.armed_until.load(Ordering::Acquire);
        let natural_end = self.exit.lock().map_err(|_| UNKNOWN)?.is_some();
        let cutoff = if natural_end {
            self.watchdog
                .lock()
                .map_err(|_| UNKNOWN)?
                .as_ref()
                .map(|guard| guard.fence_with_exit_cutoff())
        } else {
            None
        };
        let before_deadline = self
            .clock
            .sample_non_decreasing()
            .is_some_and(|(_, at)| at.0 < deadline);
        self.fence();
        if let Some(cutoff) = cutoff.filter(|_| before_deadline) {
            let mut runtime = self.runtime.lock().map_err(|_| UNKNOWN)?;
            if let Ok(exits) = runtime.exits_before_fence(self.execution, &cutoff) {
                self.record_exits(exits)?;
            }
        }
        Ok(())
    }

    fn now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        let (_, instant) = self.clock.sample_non_decreasing().ok_or(UNKNOWN)?;
        Ok(ContinuousInstant::from_elapsed(Duration::from_nanos(
            instant.0,
        )))
    }
}

impl Driver for ContainerDriver {
    fn for_supervisor(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        if owner == &self.owner {
            Box::new(Binding(self))
        } else {
            Box::new(Rejected)
        }
    }
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        Err(UNSUPPORTED)
    }
    fn list(&self) -> canaveral_vm::Result<Vec<Prepared>> {
        Err(UNSUPPORTED)
    }
    fn prepare(&self, _: Uuid, _: &VmSpec) -> canaveral_vm::Result<Prepared> {
        Err(UNSUPPORTED)
    }
    fn start(&self, _: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        Err(UNSUPPORTED)
    }
    fn start_paused(&self, _: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        Err(UNSUPPORTED)
    }
    fn continuous_now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.now()
    }
    fn arm_deadline(&self, _: &RunRef, _: ContinuousInstant, _: u64) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn pause(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn resume(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn force_stop(&self, _: &RunRef) -> canaveral_vm::Result<StopOutcome> {
        Err(UNSUPPORTED)
    }
    fn observe(&self, instance: &InstanceHandle) -> canaveral_vm::Result<Observation> {
        self.observe_owned(instance)
    }
    fn acknowledge_exit(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn destroy(&self, _: &InstanceHandle) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn pending_removals(&self) -> canaveral_vm::Result<Vec<InstanceHandle>> {
        Err(UNSUPPORTED)
    }
    fn stop_bound(&self) -> Duration {
        Duration::from_secs(8)
    }
}

struct Rejected;

impl Driver for Rejected {
    fn for_supervisor(&self, _: &SupervisorToken) -> Box<dyn Driver + '_> {
        Box::new(Rejected)
    }
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        Err(UNSUPPORTED)
    }
    fn list(&self) -> canaveral_vm::Result<Vec<Prepared>> {
        Err(UNSUPPORTED)
    }
    fn prepare(&self, _: Uuid, _: &VmSpec) -> canaveral_vm::Result<Prepared> {
        Err(UNSUPPORTED)
    }
    fn start(&self, _: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        Err(UNSUPPORTED)
    }
    fn start_paused(&self, _: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        Err(UNSUPPORTED)
    }
    fn continuous_now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        Err(UNSUPPORTED)
    }
    fn arm_deadline(&self, _: &RunRef, _: ContinuousInstant, _: u64) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn pause(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn resume(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn force_stop(&self, _: &RunRef) -> canaveral_vm::Result<StopOutcome> {
        Err(UNSUPPORTED)
    }
    fn observe(&self, _: &InstanceHandle) -> canaveral_vm::Result<Observation> {
        Err(UNSUPPORTED)
    }
    fn acknowledge_exit(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn destroy(&self, _: &InstanceHandle) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn pending_removals(&self) -> canaveral_vm::Result<Vec<InstanceHandle>> {
        Err(UNSUPPORTED)
    }
    fn stop_bound(&self) -> Duration {
        Duration::MAX
    }
}

impl Binding<'_> {
    fn exact(&self, run: &RunRef) -> canaveral_vm::Result<()> {
        if run.instance == self.0.instance && run.generation == self.0.generation {
            Ok(())
        } else {
            Err(DriverError::Refused(DriverCode::StaleRun))
        }
    }
}

impl Driver for Binding<'_> {
    fn for_supervisor(&self, owner: &SupervisorToken) -> Box<dyn Driver + '_> {
        self.0.for_supervisor(owner)
    }
    fn probe(&self) -> canaveral_vm::Result<Probe> {
        Err(UNSUPPORTED)
    }
    fn list(&self) -> canaveral_vm::Result<Vec<Prepared>> {
        Err(UNSUPPORTED)
    }
    fn prepare(&self, _: Uuid, _: &VmSpec) -> canaveral_vm::Result<Prepared> {
        Err(UNSUPPORTED)
    }
    fn start(&self, _: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        Err(UNSUPPORTED)
    }
    fn start_paused(&self, instance: &InstanceHandle) -> canaveral_vm::Result<RunRef> {
        let mut phase = self.0.phase.lock().map_err(|_| UNKNOWN)?;
        if instance != &self.0.instance || *phase != Phase::Prepared {
            return Err(UNSUPPORTED);
        }
        *phase = Phase::Paused;
        Ok(RunRef {
            instance: instance.clone(),
            generation: self.0.generation,
        })
    }
    fn continuous_now(&self) -> canaveral_vm::Result<ContinuousInstant> {
        self.0.now()
    }
    fn arm_deadline(
        &self,
        run: &RunRef,
        instant: ContinuousInstant,
        epoch: u64,
    ) -> canaveral_vm::Result<()> {
        self.exact(run)?;
        if !self.0.epoch.admits(epoch) {
            return Err(UNSUPPORTED);
        }
        let deadline = u64::try_from(instant.elapsed().as_nanos()).map_err(|_| UNSUPPORTED)?;
        // Not locked while the keeper answers: a fence must not wait for it.
        let armed = self.0.watchdog.lock().map_err(|_| UNKNOWN)?.clone();
        if let Some(guard) = armed {
            if self.0.confirm(&guard, deadline, false)? {
                guard.renew(deadline).map_err(|_| UNKNOWN)?;
                self.0.armed_until.store(deadline, Ordering::Release);
            }
            return Ok(());
        }
        let guard = self
            .0
            .runtime
            .lock()
            .map_err(|_| UNKNOWN)?
            .arm_stop_watchdog(self.0.execution, deadline, &container_floors())
            .map_err(|_| UNKNOWN)?;
        self.0.confirm(&guard, deadline, true)?;
        *self.0.watchdog.lock().map_err(|_| UNKNOWN)? = Some(Arc::new(guard));
        self.0.armed_until.store(deadline, Ordering::Release);
        Ok(())
    }
    fn pause(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn resume(&self, run: &RunRef) -> canaveral_vm::Result<()> {
        self.exact(run)?;
        let guard = self
            .0
            .watchdog
            .lock()
            .map_err(|_| UNKNOWN)?
            .clone()
            .ok_or(UNSUPPORTED)?;
        {
            let mut phase = self.0.phase.lock().map_err(|_| UNKNOWN)?;
            if *phase != Phase::Paused {
                return Err(UNSUPPORTED);
            }
            *phase = Phase::Released;
        }
        match self
            .0
            .runtime
            .lock()
            .map_err(|_| UNKNOWN)?
            .start_guarded(self.0.operation(2), &guard, &container_floors())
            .map_err(|_| UNKNOWN)?
        {
            ContainerOutcome::Applied(Effect::Start) => Ok(()),
            _ => {
                guard.fence();
                Err(UNKNOWN)
            }
        }
    }
    fn force_stop(&self, run: &RunRef) -> canaveral_vm::Result<StopOutcome> {
        self.exact(run)?;
        self.0.fence_natural_end()?;
        let mut runtime = self.0.runtime.lock().map_err(|_| UNKNOWN)?;
        match runtime
            .stop(self.0.operation(3), &container_floors())
            .map_err(|_| UNKNOWN)?
        {
            ContainerOutcome::Applied(Effect::Stop) => {
                *self.0.phase.lock().map_err(|_| UNKNOWN)? = Phase::Stopped;
                Ok(StopOutcome::Stopped)
            }
            _ => Ok(StopOutcome::Unknown),
        }
    }
    fn observe(&self, instance: &InstanceHandle) -> canaveral_vm::Result<Observation> {
        self.0.observe_owned(instance)
    }
    fn acknowledge_exit(&self, _: &RunRef) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn destroy(&self, _: &InstanceHandle) -> canaveral_vm::Result<()> {
        Err(UNSUPPORTED)
    }
    fn pending_removals(&self) -> canaveral_vm::Result<Vec<InstanceHandle>> {
        Err(UNSUPPORTED)
    }
    fn stop_bound(&self) -> Duration {
        self.0.stop_bound()
    }
}
