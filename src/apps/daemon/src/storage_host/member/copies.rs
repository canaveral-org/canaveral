//! Snapshots and restores on the worker. They can take minutes, so one at a
//! time runs beside the volume work, which only opens the volume for it.
use super::super::local::{snapshots, LocalVolumeDriver};
use super::super::VolumeCall;
use super::{snapshots::before, Reply, Request, SnapshotTask, SnapshotWork};
use canaveral_domain::{
    ErrorCode, VolumeEngineFloor, VolumeSnapshotFailure, VolumeSnapshotReport, VolumeSnapshotResult,
};
use canaveral_volume::{
    snapshot::{Freeze, Snapshot, SnapshotError, SnapshotId},
    Error, Refusal,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

const HELD: ErrorCode = ErrorCode::VolumeNotReady;
/// The longest that a service may wait for its volume.
const MAX_PAUSE: Duration = Duration::from_secs(30);
/// How often a snapshot starts again after its service had to stop.
const ATTEMPTS: u32 = 3;
/// Before a restore that failed is tried again.
const RETRY: Duration = Duration::from_secs(30);

pub(super) type Writes = Arc<dyn Freeze + Send + Sync>;

pub(super) struct Copies {
    root: PathBuf,
    after: Option<Uuid>,
    running: Option<Running>,
    /// The snapshot that was given up last, and how often.
    given_up: Option<(Uuid, u32)>,
    filled: Option<(Uuid, Result<(), SnapshotError>)>,
    retry: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Task {
    Create(Uuid),
    Remove(Uuid),
    Fill { volume: Uuid },
}

enum Done {
    Created(Snapshot),
    Removed,
    Filled,
}

struct Running {
    task: Task,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<Done, SnapshotError>>>,
}

impl Running {
    fn start(
        task: Task,
        stop: Arc<AtomicBool>,
        work: impl FnOnce(&AtomicBool) -> Result<Done, SnapshotError> + Send + 'static,
    ) -> Result<Self, ErrorCode> {
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("host-volume-copy".into())
            .spawn(move || {
                work(&stopped).map_err(|error| match stopped.load(Ordering::Acquire) {
                    // Whatever else went wrong follows from that.
                    true => SnapshotError::Stopped,
                    false => error,
                })
            })
            .map_err(|_| HELD)?;
        Ok(Self {
            task,
            stop,
            thread: Some(thread),
        })
    }

    fn finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(|thread| thread.is_finished())
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    fn join(&mut self) -> Result<Done, SnapshotError> {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(SnapshotError::Stopped),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
        let _ = self.join();
    }
}

/// What became of a volume that is filled from a snapshot.
pub(super) enum Filling {
    Done,
    Running,
    /// The snapshot cannot fill it, however often this is tried.
    Refused,
    /// The engine did not make this volume.
    Absent,
}

impl Copies {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            after: None,
            running: None,
            given_up: None,
            filled: None,
            retry: None,
        }
    }

    /// Whether `volume` is being filled now. With `cancel` that stops, and
    /// the volume stays taken until it has.
    pub(super) fn filling(&mut self, volume: Uuid, cancel: bool) -> bool {
        self.collect();
        let Some(running) = &self.running else {
            return false;
        };
        let filling = matches!(running.task, Task::Fill { volume: other } if other == volume);
        if filling && cancel {
            running.stop();
        }
        filling
    }

    /// Fill the volume that `call` made. A finished restore is recorded on
    /// the volume, so asking again after a lost answer costs nothing.
    pub(super) fn fill(
        &mut self,
        driver: &LocalVolumeDriver,
        call: &VolumeCall,
        floor: &VolumeEngineFloor,
        snapshot: Uuid,
    ) -> Result<Filling, ErrorCode> {
        self.collect();
        match self.filled.take_if(|(volume, _)| *volume == call.volume) {
            Some((_, Ok(()))) => return Ok(Filling::Done),
            Some((_, Err(error))) if hopeless(&error) => {
                tracing::error!(volume = %call.volume, %snapshot, %error, "could not restore a volume from its snapshot");
                return Ok(Filling::Refused);
            }
            Some((_, Err(error))) => {
                tracing::warn!(volume = %call.volume, %snapshot, %error, "restoring a volume is tried again");
                self.retry = Some(Instant::now() + RETRY);
            }
            None => {}
        }
        if self.running.is_some() || self.retry.is_some_and(|retry| Instant::now() < retry) {
            return Ok(Filling::Running);
        }
        self.retry = None;
        let target = match driver.restore_target(call, floor) {
            Ok(target) => target,
            Err(SnapshotError::Refused(Refusal::Busy)) => return Ok(Filling::Running),
            Err(SnapshotError::Refused(_)) => return Ok(Filling::Absent),
            Err(_) => return Err(HELD),
        };
        let id = SnapshotId::try_from(snapshot).map_err(|_| HELD)?;
        let root = self.root.clone();
        let task = Task::Fill {
            volume: call.volume,
        };
        self.running = Some(Running::start(task, Arc::default(), move |stop| {
            snapshots(&root)?
                .restore(id, &target, stop)
                .map(|_| Done::Filled)
        })?);
        Ok(Filling::Running)
    }

    /// Keep the result of a restore for the volume's own work.
    fn collect(&mut self) {
        let task = self.running.as_ref().filter(|running| running.finished());
        if let Some(Task::Fill { volume }) = task.map(|running| running.task) {
            let result = self.running.take().expect("finished restore").join();
            self.filled = Some((volume, result.map(|_| ())));
        }
    }

    /// Start, watch or report one snapshot.
    pub(super) async fn step(
        &mut self,
        driver: &LocalVolumeDriver,
        writes: impl FnOnce(&VolumeEngineFloor, &Arc<AtomicBool>) -> Option<Writes>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        self.collect();
        if let Some(running) = &mut self.running {
            let (id, making) = match running.task {
                Task::Create(id) => (id, true),
                Task::Remove(id) => (id, false),
                Task::Fill { .. } => return Ok(()),
            };
            if running.finished() {
                let result = running.join();
                self.running = None;
                let report = match (making, result) {
                    (true, result) => self.outcome(id, result),
                    (false, Ok(_)) => Some(VolumeSnapshotReport::Removed),
                    (false, Err(error)) => {
                        tracing::warn!(snapshot = %id, %error, "could not remove a snapshot");
                        None
                    }
                };
                return match report {
                    Some(report) => match exchange(Request::SnapshotReport { id, report }).await? {
                        Reply::Reported => Ok(()),
                        _ => Err(HELD),
                    },
                    None => Err(HELD),
                };
            }
            if making {
                // It can be deleted while it is made.
                let (_, work) = next(before(id), &mut exchange).await?;
                if !work.is_some_and(|work| {
                    work.id == id && matches!(work.task, SnapshotTask::Create { .. })
                }) {
                    running.stop();
                }
            }
            return Ok(());
        }
        let (after, work) = next(self.after, &mut exchange).await?;
        self.after = after;
        let Some(SnapshotWork { id, task }) = work else {
            return Ok(());
        };
        let name = SnapshotId::try_from(id).map_err(|_| HELD)?;
        let root = self.root.clone();
        let stop = Arc::<AtomicBool>::default();
        let started = match task {
            SnapshotTask::Remove => Running::start(Task::Remove(id), stop, move |_| {
                snapshots(&root)?.delete(name).map(|_| Done::Removed)
            }),
            SnapshotTask::Create { floor } => {
                let source = driver.snapshot_source(&floor);
                let writes = writes(&floor, &stop);
                Running::start(Task::Create(id), stop, move |stop| {
                    create(&root, name, source?, writes, stop).map(Done::Created)
                })
            }
        };
        self.running = Some(started?);
        Ok(())
    }

    /// What control learns of a snapshot. None when the work is simply tried again.
    fn outcome(
        &mut self,
        id: Uuid,
        result: Result<Done, SnapshotError>,
    ) -> Option<VolumeSnapshotReport> {
        let error = match result {
            Ok(Done::Created(snapshot)) => {
                self.given_up = None;
                return Some(VolumeSnapshotReport::Created {
                    result: VolumeSnapshotResult {
                        taken_at: snapshot.created_at_ms / 1000,
                        stored_bytes: snapshot.charged,
                        shares_data: snapshot.cloned,
                        paused_milliseconds: snapshot.pause_ms,
                        took_seconds: snapshot.elapsed_ms.div_ceil(1000),
                    },
                });
            }
            Ok(_) => return None,
            Err(error) => error,
        };
        let failure = match &error {
            SnapshotError::NoRoom { .. } => VolumeSnapshotFailure::NoRoom,
            SnapshotError::PauseTooLong => VolumeSnapshotFailure::PauseTooLong,
            SnapshotError::Unused => VolumeSnapshotFailure::VolumeUnused,
            SnapshotError::Changed => VolumeSnapshotFailure::VolumeChanged,
            SnapshotError::Stopped => {
                let times = match self.given_up {
                    Some((last, times)) if last == id => times + 1,
                    _ => 1,
                };
                self.given_up = Some((id, times));
                if times < ATTEMPTS {
                    tracing::info!(snapshot = %id, "a snapshot starts again later");
                    return None;
                }
                VolumeSnapshotFailure::VolumeChanged
            }
            // Its writer comes or goes, or the root is being checked.
            SnapshotError::Busy
            | SnapshotError::Volume(Error::Busy | Error::JournalBehind)
            | SnapshotError::Refused(
                Refusal::Stale | Refusal::Busy | Refusal::NotDetached | Refusal::JournalBehind,
            ) => {
                tracing::debug!(snapshot = %id, %error, "a snapshot waits for its volume");
                return None;
            }
            _ => VolumeSnapshotFailure::NodeFailed,
        };
        self.given_up = None;
        tracing::warn!(snapshot = %id, ?failure, %error, "could not make a snapshot");
        Some(VolumeSnapshotReport::Failed { failure })
    }
}

/// Trying again reads the same snapshot, or finds the same volume.
fn hopeless(error: &SnapshotError) -> bool {
    matches!(
        error,
        SnapshotError::Damaged
            | SnapshotError::Missing
            | SnapshotError::Conflict
            | SnapshotError::Refused(Refusal::InvalidSize)
    )
}

fn create(
    root: &Path,
    id: SnapshotId,
    source: canaveral_volume::snapshot::Source,
    writes: Option<Writes>,
    stop: &AtomicBool,
) -> Result<Snapshot, SnapshotError> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let writes = writes.as_deref().map(|writes| writes as &dyn Freeze);
    let snapshots = snapshots(root)?;
    let made = snapshots.create(
        id,
        &source,
        now.as_millis().try_into().unwrap_or(u64::MAX),
        writes,
        MAX_PAUSE,
        stop,
    );
    if matches!(made, Err(SnapshotError::Damaged)) {
        // Control never heard of it, and a failed snapshot leaves nothing.
        snapshots.delete(id)?;
    }
    made
}

async fn next(
    after: Option<Uuid>,
    exchange: &mut impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
) -> Result<(Option<Uuid>, Option<SnapshotWork>), ErrorCode> {
    let Reply::Snapshot { next_after, work } = exchange(Request::Snapshot { after }).await? else {
        return Err(HELD);
    };
    if next_after.is_some() && next_after <= after
        || work
            .as_ref()
            .is_some_and(|work| Some(work.id) != next_after)
    {
        return Err(HELD);
    }
    Ok((next_after, work.map(|work| *work)))
}
