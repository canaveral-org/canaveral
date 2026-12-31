//! Snapshots and restores on the worker. They can take minutes, so one at a
//! time runs beside the volume work, which only opens the volume for it.
use super::super::local::{LocalVolumeDriver, snapshots};
use super::{Reply, Request, SnapshotTask, SnapshotWork, snapshots::before};
use canaveral_domain::{
    ErrorCode, MAX_SNAPSHOT_PAUSE_SECONDS, VolumeEngineFloor, VolumeSnapshotFailure,
    VolumeSnapshotReport, VolumeSnapshotResult,
};
use canaveral_volume::{
    Error, Refusal,
    snapshot::{Freeze, Snapshot, SnapshotError, SnapshotId, Target},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};
use uuid::Uuid;

const HELD: ErrorCode = ErrorCode::VolumeNotReady;
/// The longest that a service may wait for its volume.
const MAX_PAUSE: Duration = Duration::from_secs(MAX_SNAPSHOT_PAUSE_SECONDS);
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
    Created(Box<Snapshot>),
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

    /// Fill the new `volume`, which `target` finds. A finished restore is recorded on
    /// the volume, so asking again after a lost answer costs nothing.
    pub(super) fn fill(
        &mut self,
        target: impl FnOnce() -> Result<Target, SnapshotError>,
        volume: Uuid,
        snapshot: Uuid,
    ) -> Result<Filling, ErrorCode> {
        self.collect();
        match self.filled.take_if(|(filled, _)| *filled == volume) {
            Some((_, Ok(()))) => return Ok(Filling::Done),
            Some((_, Err(error))) if hopeless(&error) => {
                tracing::error!(%volume, %snapshot, %error, "could not restore a volume from its snapshot");
                return Ok(Filling::Refused);
            }
            Some((_, Err(error))) => {
                tracing::warn!(%volume, %snapshot, %error, "restoring a volume is tried again");
                self.retry = Some(Instant::now() + RETRY);
            }
            None => {}
        }
        if self.running.is_some() || self.retry.is_some_and(|retry| Instant::now() < retry) {
            return Ok(Filling::Running);
        }
        self.retry = None;
        let target = match target() {
            Ok(target) => target,
            Err(SnapshotError::Refused(Refusal::Busy)) => return Ok(Filling::Running),
            Err(SnapshotError::Refused(_)) => return Ok(Filling::Absent),
            Err(_) => return Err(HELD),
        };
        let id = SnapshotId::try_from(snapshot).map_err(|_| HELD)?;
        let root = self.root.clone();
        self.running = Some(Running::start(
            Task::Fill { volume },
            Arc::default(),
            move |stop| {
                snapshots(&root)?
                    .restore(id, &target, stop)
                    .map(|_| Done::Filled)
            },
        )?);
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
                    create(&root, name, source?, writes, stop)
                        .map(|made| Done::Created(Box::new(made)))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_host::{VolumeCall, VolumeDriver, VolumeEffect};
    use canaveral_domain::VolumeEvent;
    use canaveral_volume::{
        Attachment, Confinement, Exposure, Floors, Identity, Outcome, Request as Call,
    };
    use std::{
        io,
        os::unix::fs::{FileExt, PermissionsExt},
        sync::Mutex,
    };

    const BYTES: u64 = 8 << 20;
    const SNAPSHOT: Uuid = Uuid::from_u128(500);

    /// A volume root, and a control that has one piece of work at most.
    struct Node {
        directory: tempfile::TempDir,
        driver: LocalVolumeDriver,
        copies: Copies,
        task: Option<SnapshotTask>,
        reports: Vec<VolumeSnapshotReport>,
    }

    impl Node {
        fn new() -> Self {
            // Not in /tmp, which can be a filesystem without attributes.
            let home = std::env::var_os("HOME").unwrap();
            let directory = tempfile::tempdir_in(home).unwrap();
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(directory.path(), private).unwrap();
            let root = directory.path().canonicalize().unwrap();
            let mut driver =
                LocalVolumeDriver::new(root.clone(), crate::storage_host::local::LIMITS);
            driver.open(&[]).unwrap();
            Self {
                directory,
                driver,
                copies: Copies::new(root),
                task: None,
                reports: Vec::new(),
            }
        }

        fn call(number: u128, operation_id: u64) -> (VolumeCall, VolumeEngineFloor) {
            let [volume, copy, consumer] = [0, 100, 200].map(|base| Uuid::from_u128(base + number));
            let call = VolumeCall {
                operation_id,
                volume,
                copy,
                generation: 1,
                epoch: 1,
                consumer,
                effect: VolumeEffect::Provision { size_bytes: BYTES },
            };
            let floor = VolumeEngineFloor {
                volume_id: volume,
                copy_id: copy,
                generation: 1,
                epoch: 1,
                deleted: false,
                attach_authorized: false,
                answered_epoch: None,
            };
            (call, floor)
        }

        fn provision(&mut self, number: u128) -> (VolumeCall, VolumeEngineFloor) {
            let (call, floor) = Self::call(number, number as u64);
            let event = self.driver.call(call, floor).unwrap();
            assert_eq!(event, VolumeEvent::Provisioned { size_bytes: BYTES });
            (call, floor)
        }

        fn writer(call: &VolumeCall, operation: u64) -> Call {
            Call {
                operation: operation.try_into().unwrap(),
                identity: Identity {
                    epoch: 2.try_into().unwrap(),
                    ..crate::storage_host::local::identity(call).unwrap()
                },
            }
        }

        fn release(&self, call: &VolumeCall, mut writer: Attachment) {
            let request = Self::writer(call, 51);
            let engine = self.driver.engine();
            let floors = Floors::unplaced();
            let released = engine.detach(request, Some(&mut writer), None, &floors);
            assert!(matches!(released.unwrap(), Outcome::Detached(_)));
        }

        /// A volume with a service on it, whose data is `fill`.
        fn in_use(&mut self, number: u128, fill: u8) -> (VolumeEngineFloor, Attachment) {
            let (call, mut floor) = self.provision(number);
            let request = Self::writer(&call, 50);
            let attached = self
                .driver
                .engine()
                .attach(
                    request,
                    Exposure::Descriptor(Confinement::OtherUser),
                    &Floors::unplaced(),
                )
                .unwrap();
            let writer = attached.attachment.expect("a writer");
            let disk = writer.disk().unwrap().try_clone_to_owned().unwrap();
            let disk = std::fs::File::from(disk);
            disk.write_all_at(&[fill; 4096], 4 << 20).unwrap();
            floor.epoch = 2;
            floor.answered_epoch = Some(2);
            (floor, writer)
        }

        fn fill(
            &mut self,
            call: &VolumeCall,
            floor: &VolumeEngineFloor,
        ) -> Result<Filling, ErrorCode> {
            let target = || self.driver.restore_target(call, floor);
            self.copies.fill(target, call.volume, SNAPSHOT)
        }

        fn read(&self, call: &VolumeCall) -> Vec<u8> {
            let name = format!("volume-{}-{}-1", call.volume, call.copy);
            let file = std::fs::File::open(self.directory.path().join(name)).unwrap();
            let mut bytes = vec![0; BYTES as usize];
            file.read_exact_at(&mut bytes, 0).unwrap();
            bytes
        }

        async fn step(&mut self, writes: Option<Writes>) -> Result<(), ErrorCode> {
            let task = &mut self.task;
            let reports = &mut self.reports;
            self.copies
                .step(
                    &self.driver,
                    |_, _| writes,
                    async |request| match request {
                        Request::Snapshot { after } => {
                            let due = task.is_some() && after < Some(SNAPSHOT);
                            let work = task.as_ref().filter(|_| due).map(|task| {
                                let task = match task {
                                    SnapshotTask::Create { floor } => {
                                        SnapshotTask::Create { floor: *floor }
                                    }
                                    SnapshotTask::Remove => SnapshotTask::Remove,
                                };
                                Box::new(SnapshotWork { id: SNAPSHOT, task })
                            });
                            let next_after = work.as_ref().map(|work| work.id);
                            Ok(Reply::Snapshot { next_after, work })
                        }
                        Request::SnapshotReport { id, report } => {
                            assert_eq!(id, SNAPSHOT);
                            reports.push(report);
                            *task = None;
                            Ok(Reply::Reported)
                        }
                        other => panic!("unexpected {other:?}"),
                    },
                )
                .await
        }

        /// Work on `task` until control has an answer.
        async fn finish(&mut self, task: SnapshotTask) -> VolumeSnapshotReport {
            self.task = Some(task);
            for _ in 0..2_000 {
                let _ = self.step(None).await;
                if let Some(report) = self.reports.pop() {
                    return report;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("no report")
        }
    }

    #[tokio::test]
    async fn a_new_volume_is_reported_only_when_its_snapshot_is_in_it() {
        let mut node = Node::new();
        let (_, floor) = node.provision(1);
        let floor = VolumeEngineFloor {
            answered_epoch: Some(1),
            ..floor
        };
        assert_eq!(
            node.finish(SnapshotTask::Create { floor }).await,
            VolumeSnapshotReport::Failed {
                failure: VolumeSnapshotFailure::VolumeUnused
            }
        );
        // The service of this one is gone, and nothing mounts it.
        let (floor, writer) = node.in_use(2, 7);
        let (source, _) = Node::call(2, 2);
        node.release(&source, writer);
        let VolumeSnapshotReport::Created { result } =
            node.finish(SnapshotTask::Create { floor }).await
        else {
            panic!("no snapshot")
        };
        assert_eq!(result.paused_milliseconds, None);
        assert!(result.stored_bytes >= 4096 && result.taken_at > 0);

        let (call, floor) = node.provision(3);
        assert_ne!(node.read(&call), node.read(&source));
        let mut waited = false;
        loop {
            match node.fill(&call, &floor) {
                Ok(Filling::Done) => break,
                Ok(Filling::Running) => waited = true,
                _ => panic!("the volume was not filled"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(waited);
        assert_eq!(node.read(&call), node.read(&source));
        // The answer can get lost. The volume itself says that it is filled.
        while !matches!(node.fill(&call, &floor), Ok(Filling::Done)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!node.copies.filling(call.volume, true));
        // One that was in use before is never overwritten.
        assert!(matches!(
            node.fill(&source, &floor),
            Ok(Filling::Absent) | Err(_)
        ));
        let removed = node.finish(SnapshotTask::Remove).await;
        assert_eq!(removed, VolumeSnapshotReport::Removed);
        // Without its snapshot a new volume is refused, not left waiting.
        let (call, floor) = node.provision(4);
        loop {
            match node.fill(&call, &floor) {
                Ok(Filling::Refused) => break,
                Ok(Filling::Running) => {}
                _ => panic!("a volume without data"),
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A service that has to stop each time its writes would wait.
    #[derive(Default)]
    struct Leaves {
        stop: Mutex<Option<Arc<AtomicBool>>>,
    }

    impl Freeze for Leaves {
        fn flush(&self) -> io::Result<()> {
            Ok(())
        }
        fn freeze(&self) -> io::Result<()> {
            // The test hands it over right after the copy starts.
            loop {
                if let Some(stop) = self.stop.lock().unwrap().as_ref() {
                    stop.store(true, Ordering::Release);
                    return Err(io::ErrorKind::Interrupted.into());
                }
                std::thread::yield_now();
            }
        }
        fn thaw(&self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_snapshot_gives_way_to_its_service_and_starts_again() {
        let mut node = Node::new();
        let (floor, _writer) = node.in_use(1, 7);
        // Nothing holds back its writes yet, so there is nothing to report.
        node.task = Some(SnapshotTask::Create { floor });
        node.step(None).await.unwrap();
        node.wait().await;
        assert_eq!(node.step(None).await, Err(HELD));
        assert!(node.reports.is_empty());

        for attempt in 1..=ATTEMPTS {
            assert!(node.reports.is_empty());
            node.copies.after = None;
            let leaves = Arc::new(Leaves::default());
            node.step(Some(leaves.clone())).await.unwrap();
            let running = node.copies.running.as_ref().expect("a copy");
            *leaves.stop.lock().unwrap() = Some(Arc::clone(&running.stop));
            node.wait().await;
            let done = node.step(None).await;
            assert_eq!(done.is_ok(), attempt == ATTEMPTS);
        }
        assert_eq!(
            node.reports,
            [VolumeSnapshotReport::Failed {
                failure: VolumeSnapshotFailure::VolumeChanged
            }]
        );
    }

    impl Node {
        async fn wait(&self) {
            while !self.copies.running.as_ref().is_none_or(Running::finished) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
}
