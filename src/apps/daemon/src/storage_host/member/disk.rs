//! The worker owns the root and never opens a store. A partial or mixed
//! floor snapshot cannot authorize a disk call.
use super::super::{
    FLOOR_PAGE, VolumeCall, VolumeDriver, VolumeEffect, VolumeFault,
    local::{LIMITS, LocalVolumeDriver},
};
use super::{
    Moves, Reply, Request, Work,
    copies::{Copies, Filling},
};
#[cfg(target_os = "linux")]
use super::{WriterJob, WriterReceipt};
use canaveral_domain::{
    ErrorCode, Version, VolumeEngineFloor, VolumeEvent, VolumeOperation, VolumeRefusal,
};
use canaveral_volume::snapshot::{SnapshotError, Target};
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The requests the worker may send on top of its ordinary one per second
/// while a volume changes hands: enough to release it and give it to the next
/// writer. It is all the host has in hand for its volumes together, and each
/// ordinary call gives one back, so a volume that cannot move on, or many
/// that move at once, end at the ordinary pace.
#[cfg(target_os = "linux")]
const EXTRA_REQUESTS: u32 = 10;
/// Between two of them when there was nothing to do yet: control first has to
/// record the end of the container, and then to place the next one.
#[cfg(target_os = "linux")]
pub const EXTRA_PAUSE: Duration = Duration::from_millis(300);
/// How long the worker keeps looking after a container ended or a writer
/// step succeeded.
#[cfg(target_os = "linux")]
const HURRY: Duration = Duration::from_secs(10);
/// Control counts a node's placement requests per this period.
#[cfg(target_os = "linux")]
const REQUEST_PERIOD: Duration = Duration::from_secs(5);
/// What is left for extra requests on a host without containers. Of the 32
/// that control takes from a node per period, the placement loop sends 12
/// and this worker 8 at its ordinary pace, reports included.
#[cfg(target_os = "linux")]
const EXTRA_ROOM: usize = 12;
/// A running container asks for its fence floor every four seconds.
#[cfg(target_os = "linux")]
const RUNNING_REQUESTS: usize = 2;
/// A start asks for the fence floor twice and for its authority once, and
/// then runs.
#[cfg(target_os = "linux")]
const STARTING_REQUESTS: usize = 4;
/// How long after the last sign of a replacement a container that did not
/// come back stops counting as one that still starts.
#[cfg(target_os = "linux")]
const GIVEN_UP: Duration = Duration::from_secs(30);
/// Up to this many containers writers get more turns than disks. On a fuller
/// host the other senders leave no room for the reports that follow.
#[cfg(target_os = "linux")]
const WRITERS_FIRST: usize = 4;

/// When the volume worker may send a request before its turn.
#[cfg(target_os = "linux")]
pub struct Haste {
    left: u32,
    allowance: u32,
    until: Option<Instant>,
    /// The next call comes before its time and is paid for already.
    early: bool,
    running: usize,
    /// Containers that ended and do not run again yet.
    waiting: usize,
    /// When containers came back: their starts still count for a period.
    started: VecDeque<Instant>,
    sent: VecDeque<Instant>,
    writer_turns: u32,
    /// Ordinary calls since the last one for moves.
    since_moves: u32,
    /// The last ordinary turn went to the disks, so usage may follow.
    after_disk: bool,
}

#[cfg(target_os = "linux")]
impl Default for Haste {
    fn default() -> Self {
        Self {
            left: 0,
            allowance: EXTRA_REQUESTS,
            until: None,
            early: false,
            running: 0,
            waiting: 0,
            started: VecDeque::new(),
            sent: VecDeque::new(),
            writer_turns: 0,
            since_moves: 0,
            after_disk: false,
        }
    }
}

#[cfg(target_os = "linux")]
impl Haste {
    /// How many containers run now and how many `ended` since the last call.
    /// Returns whether the worker may look at once.
    pub fn containers(&mut self, running: usize, ended: usize, now: Instant) -> bool {
        if self.until.is_none_or(|until| now >= until + GIVEN_UP) {
            self.waiting = 0;
        }
        let back = running.saturating_sub(self.running);
        self.waiting = self.waiting.saturating_sub(back) + ended;
        self.started.extend(std::iter::repeat_n(now, back));
        self.running = running;
        if ended == 0 {
            return false;
        }
        self.arm(now);
        self.early = self.spend(now);
        self.early
    }

    /// Use one extra request, if there is one and the host's other senders
    /// leave room for it.
    pub fn spend(&mut self, now: Instant) -> bool {
        let old = |at: &Instant| now.saturating_duration_since(*at) >= REQUEST_PERIOD;
        for times in [&mut self.sent, &mut self.started] {
            while times.front().is_some_and(old) {
                times.pop_front();
            }
        }
        let starting = self.waiting + self.started.len();
        let settled = self.running.saturating_sub(self.started.len());
        let others = settled * RUNNING_REQUESTS + starting * STARTING_REQUESTS;
        if !self.active(now) || self.sent.len() + others >= EXTRA_ROOM {
            return false;
        }
        self.left -= 1;
        self.allowance -= 1;
        self.sent.push_back(now);
        true
    }

    /// An ordinary call without haste gives one extra request back. Returns
    /// whether this one is ordinary; an early one is for writers alone.
    pub fn begin(&mut self, now: Instant) -> bool {
        let ordinary = !std::mem::take(&mut self.early);
        if ordinary && !self.active(now) {
            self.allowance = EXTRA_REQUESTS.min(self.allowance + 1);
        }
        ordinary
    }

    /// Whether this ordinary call is for moves on a node that takes part in
    /// them: every third one, and every sixth while a volume is about to
    /// change hands.
    pub fn move_turn(&mut self, now: Instant) -> bool {
        let others = if self.active(now) { 5 } else { 2 };
        let turn = self.since_moves >= others;
        self.since_moves = if turn { 0 } else { self.since_moves + 1 };
        turn
    }

    /// Whether this ordinary call is for disks and not for writers. They take
    /// turns, but three out of four are for writers while a volume is about
    /// to change hands on a host with few containers.
    pub fn disk_turn(&mut self, now: Instant) -> bool {
        let first = self.active(now) && self.running + self.waiting <= WRITERS_FIRST;
        let disk = self.writer_turns >= if first { 3 } else { 1 };
        self.writer_turns = if disk { 0 } else { self.writer_turns + 1 };
        self.after_disk = disk;
        disk
    }

    /// Whether a report of the used space may take this ordinary call. It has
    /// at most the one after a disk turn, since busy volumes always have news.
    /// A volume that changes hands goes first.
    pub fn usage_turn(&mut self, now: Instant) -> bool {
        !self.active(now) && std::mem::take(&mut self.after_disk)
    }

    pub fn arm(&mut self, now: Instant) {
        self.left = self.allowance;
        self.until = Some(now + HURRY);
    }

    /// Whether a volume is still expected to change hands.
    pub fn active(&self, now: Instant) -> bool {
        self.left > 0 && self.until.is_some_and(|until| now < until)
    }
}

/// Finds the new volume that a restore fills.
type RestoreTarget<D> = fn(&D, &VolumeCall, &VolumeEngineFloor) -> Result<Target, SnapshotError>;

pub struct MemberDisk<D = LocalVolumeDriver> {
    pub(super) driver: D,
    restore_target: RestoreTarget<D>,
    copies: Copies,
    pub(super) recovery: Option<Recovery>,
    after: Option<Uuid>,
    moves: Option<Moves>,
    /// The last fault, so that the log names it once and not on every sweep.
    fault: Option<(Uuid, VolumeFault)>,
    #[cfg(target_os = "linux")]
    pub(super) writer_after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    haste: Haste,
}

#[derive(Default)]
pub(super) struct Recovery {
    revision: Option<Version>,
    floors: Vec<VolumeEngineFloor>,
}

impl MemberDisk {
    pub fn new(root: PathBuf) -> Self {
        Self {
            copies: Copies::new(root.clone()),
            driver: LocalVolumeDriver::new(root, LIMITS),
            restore_target: LocalVolumeDriver::restore_target,
            recovery: Some(Recovery::default()),
            after: None,
            moves: None,
            fault: None,
            #[cfg(target_os = "linux")]
            writer_after: None,
            #[cfg(target_os = "linux")]
            haste: Haste::default(),
        }
    }

    /// Take part in moves over this network. A node without one never asks
    /// for a move, so no service stops for a copy that it cannot make.
    pub fn with_moves(self, moves: Option<Moves>) -> Self {
        Self { moves, ..self }
    }

    /// Start, watch and finish this node's halves of moves. The copies run
    /// on their own threads.
    pub async fn move_step(
        &mut self,
        exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        match &mut self.moves {
            Some(moves) if self.recovery.is_none() => moves.step(&self.driver, exchange).await,
            _ => Ok(()),
        }
    }

    /// How many containers run now and how many `ended` since the last call,
    /// so that their volumes are about to change hands. Returns whether the
    /// worker may look now, before its next ordinary call.
    #[cfg(target_os = "linux")]
    pub fn containers(&mut self, running: usize, ended: usize) -> bool {
        self.haste.containers(running, ended, Instant::now())
    }

    /// With the optional mount port installed, take turns between disk work,
    /// writer work, moves and reports of the used space. Snapshots go beside the
    /// disk work, and wait while a volume changes hands. Never use a partial
    /// recovery snapshot or hold a runtime lock while waiting for the
    /// controller. While a volume changes hands the worker goes on for a few
    /// requests instead of waiting for its turn.
    #[cfg(target_os = "linux")]
    pub async fn worker_step(
        &mut self,
        writers: Option<&super::ServiceWriters>,
        runtime: Option<&std::sync::Mutex<canaveral_container::Runtime>>,
        machines: &(dyn Fn(VolumeOperation) -> bool + Sync),
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let Some(writers) = writers else {
            if self.recovery.is_some() {
                return self.step(exchange).await;
            }
            let disk = self.step(&mut exchange).await;
            let copies = self.copies.step(&self.driver, |_, _| None, exchange).await;
            return disk.and(copies);
        };
        let now = Instant::now();
        let ordinary = self.haste.begin(now);
        let moves = ordinary && self.moves.is_some() && self.recovery.is_none();
        if moves && self.haste.move_turn(now) {
            return self.move_step(exchange).await;
        }
        if self.recovery.is_some() {
            self.step(&mut exchange).await?;
            if self.recovery.is_some() || !self.haste.spend(Instant::now()) {
                return Ok(());
            }
        } else if let Some(report) = self
            .haste
            .usage_turn(now)
            .then(|| writers.measure(now))
            .flatten()
        {
            let reply = exchange(Request::Usage { report }).await;
            writers.measured(report, matches!(reply, Ok(Reply::Reported)), now);
            return Ok(());
        } else if self.haste.disk_turn(now) {
            let disk = self.step(&mut exchange).await;
            if self.haste.active(Instant::now()) {
                disk?;
            } else {
                let pause = |floor: &_, stop: &_| writers.pause(floor, stop);
                let copies = self.copies.step(&self.driver, pause, &mut exchange);
                copies.await.and(disk)?;
            }
            if !self.haste.spend(Instant::now()) {
                return Ok(());
            }
        }
        loop {
            let found = self
                .writer(writers, runtime, machines, &mut exchange)
                .await?;
            if !found && self.haste.active(Instant::now()) {
                tokio::time::sleep(EXTRA_PAUSE).await;
            }
            if !self.haste.spend(Instant::now()) {
                return Ok(());
            }
        }
    }

    /// One look at the writer work after the cursor. Returns whether to look
    /// again at once: it found some, or there is more of the list.
    #[cfg(target_os = "linux")]
    async fn writer(
        &mut self,
        writers: &super::ServiceWriters,
        runtime: Option<&std::sync::Mutex<canaveral_container::Runtime>>,
        machines: &(dyn Fn(VolumeOperation) -> bool + Sync),
        exchange: &mut impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<bool, ErrorCode> {
        let apply = |driver: &_, job: &_| writers.apply(driver, runtime, machines, job);
        let Some(job) = self.writer_turn(apply, exchange).await? else {
            return Ok(self.writer_after.is_some());
        };
        writers.reported(&job)?;
        self.haste.arm(Instant::now());
        Ok(true)
    }

    /// The next attach or detach. Returns the one that control has recorded.
    #[cfg(target_os = "linux")]
    pub(super) async fn writer_turn(
        &mut self,
        apply: impl FnOnce(&LocalVolumeDriver, &WriterJob) -> Result<WriterReceipt, ErrorCode>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<Option<WriterJob>, ErrorCode> {
        let after = self.writer_after;
        let Some(job) = self.next_writer(&mut exchange).await? else {
            return Ok(None);
        };
        // A copy that is still being filled is locked. The engine would keep
        // that refusal for good, so the job waits for a later turn.
        let volume = job.floor.volume_id;
        if self
            .moves
            .as_mut()
            .is_some_and(|moves| !moves.unlocked(volume))
        {
            return Ok(None);
        }
        let receipt = apply(&self.driver, &job)?;
        let waits = receipt.no_room();
        // The report counts too, but it is never left out.
        self.haste.spend(Instant::now());
        if !matches!(
            exchange(Request::Writer {
                after,
                receipt: Some(Box::new(receipt))
            })
            .await?,
            Reply::Reported
        ) {
            return Err(ErrorCode::VolumeNotReady);
        }
        if waits {
            return Err(ErrorCode::VolumeNotReady);
        }
        Ok(Some(*job))
    }

    #[cfg(target_os = "linux")]
    async fn next_writer(
        &mut self,
        exchange: &mut impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<Option<Box<super::WriterJob>>, ErrorCode> {
        let after = self.writer_after;
        let Reply::Writer { next_after, job } = exchange(Request::Writer {
            after,
            receipt: None,
        })
        .await?
        else {
            return Err(ErrorCode::VolumeNotReady);
        };
        if next_after.is_some() && next_after <= after || next_after.is_none() && job.is_some() {
            return Err(ErrorCode::VolumeNotReady);
        }
        self.writer_after = next_after;
        Ok(job)
    }
}

impl<D: VolumeDriver> MemberDisk<D> {
    /// One recovery page or one detached step. The caller runs this off
    /// the lease and queue threads, serially, through the member channel.
    pub async fn step(
        &mut self,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let held = ErrorCode::VolumeNotReady;
        if let Some(recovery) = &mut self.recovery {
            let after = recovery.floors.last().map(|f| f.volume_id);
            let Reply::Floors {
                revision,
                items,
                next_after,
            } = exchange(Request::Floors { after }).await?
            else {
                return Err(held);
            };
            if recovery.revision.is_some_and(|r| r != revision)
                || items.len() > usize::from(FLOOR_PAGE)
                || !items.iter().map(|f| f.volume_id).is_sorted_by(|a, b| a < b)
                || items.first().is_some_and(|f| Some(f.volume_id) <= after)
                || next_after.is_some_and(|next| items.last().map(|f| f.volume_id) != Some(next))
            {
                *recovery = Recovery::default();
                return Err(held);
            }
            recovery.revision = Some(revision);
            recovery.floors.extend(items);
            if next_after.is_none() {
                let snapshot = std::mem::take(recovery);
                // The check reads every copy, also one that is being filled.
                if let Some(moves) = &mut self.moves {
                    moves.release_all();
                }
                self.driver.open(&snapshot.floors).map_err(|_| held)?;
                self.recovery = None;
            }
            return Ok(());
        }
        let after = self.after;
        let Reply::Next { next_after, work } = exchange(Request::Next { after }).await? else {
            return Err(held);
        };
        if next_after.is_some() && next_after <= after {
            return Err(held);
        }
        let Some(work) = work else {
            self.after = next_after;
            return Ok(());
        };
        let Work {
            call,
            floor,
            restore,
        } = *work;
        if Some(call.volume) != next_after
            || floor.volume_id != call.volume
            || floor.copy_id != call.copy
            || floor.epoch != call.epoch
            || floor.generation != call.generation
            || floor.deleted
            || floor.attach_authorized
        {
            return Err(held);
        }
        if self.copies.filling(call.volume, restore.is_none()) {
            self.after = next_after;
            return Ok(());
        }
        // What still runs on this volume must not hold up the others.
        if self
            .moves
            .as_mut()
            .is_some_and(|moves| !moves.release(call.volume))
        {
            self.after = next_after;
            return Ok(());
        }
        let mut event = match self.driver.call(call, floor) {
            Ok(event) => event,
            Err(fault) => {
                if self.fault.as_ref() != Some(&(call.volume, fault.clone())) {
                    tracing::warn!(volume = %call.volume, ?fault, "work on a volume cannot finish");
                    self.fault = Some((call.volume, fault.clone()));
                }
                self.recovery = Some(Recovery::default());
                self.after = next_after;
                if fault == VolumeFault::Full && call.effect.takes_room() {
                    // An earlier control refuses this. It then only shows that
                    // the volume waits.
                    let event = VolumeEvent::NoRoom;
                    let _ = exchange(Request::Report { after, call, event }).await;
                }
                return Err(held);
            }
        };
        if let (Some(snapshot), VolumeEffect::Provision { size_bytes }) = (restore, call.effect) {
            let target = || (self.restore_target)(&self.driver, &call, &floor);
            match self.copies.fill(target, call.volume, snapshot)? {
                Filling::Done => event = VolumeEvent::Provisioned { size_bytes },
                Filling::Refused => {
                    event = VolumeEvent::Refused {
                        reason: VolumeRefusal::Rejected,
                    };
                }
                // The refusal says why there is no such volume.
                Filling::Absent if matches!(event, VolumeEvent::Refused { .. }) => {}
                Filling::Absent => return Err(held),
                Filling::Running => {
                    self.after = next_after;
                    return Ok(());
                }
            }
        }
        // A refused delete can stay pending indefinitely. Let later copies
        // progress even when a report is held or lost. The next pass replays
        // the engine receipt unless control already applied it.
        self.after = next_after;
        if !matches!(
            exchange(Request::Report { after, call, event }).await?,
            Reply::Reported
        ) {
            return Err(held);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{VolumeCall, VolumeEffect};
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn volumes_with_constant_news_never_keep_other_work_waiting() {
        let turn = |haste: &mut Haste, news: bool, now| {
            haste.begin(now);
            match haste.usage_turn(now) && news {
                true => "usage",
                false if haste.disk_turn(now) => "disk",
                false => "writer",
            }
        };
        let now = Instant::now();
        let turns = |news| {
            let mut haste = Haste::default();
            [(); 6].map(|()| turn(&mut haste, news, now))
        };
        let all = ["writer", "disk", "usage", "writer", "disk", "usage"];
        assert_eq!(turns(true), all);
        assert_eq!(turns(false), ["writer", "disk"].repeat(3)[..]);
        // Usage waits until a volume has changed hands, and then comes at once.
        let mut haste = Haste::default();
        assert_eq!([(); 2].map(|()| turn(&mut haste, true, now)), all[..2]);
        haste.arm(now);
        assert_eq!([(); 3].map(|()| turn(&mut haste, true, now)), ["writer"; 3]);
        assert_eq!(turn(&mut haste, true, now), "disk");
        assert_eq!(turn(&mut haste, true, now + HURRY), "usage");
    }

    /// A disk without room for anything.
    struct Full;

    impl VolumeDriver for Full {
        fn open(&mut self, _: &[VolumeEngineFloor]) -> Result<(), VolumeFault> {
            Ok(())
        }
        fn call(
            &mut self,
            _: VolumeCall,
            _: VolumeEngineFloor,
        ) -> Result<VolumeEvent, VolumeFault> {
            Err(VolumeFault::Full)
        }
    }

    #[tokio::test]
    async fn a_worker_without_room_says_so_and_keeps_its_work() {
        let floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(2),
            copy_id: Uuid::from_u128(3),
            generation: 1,
            epoch: 1,
            deleted: false,
            attach_authorized: false,
            answered_epoch: None,
        };
        let call = |effect| VolumeCall {
            operation_id: 1,
            volume: floor.volume_id,
            copy: floor.copy_id,
            generation: 1,
            epoch: 1,
            consumer: floor.copy_id,
            effect,
        };
        let grow = VolumeEffect::Grow { size_bytes: 8192 };
        let provision = VolumeEffect::Provision { size_bytes: 4096 };
        for (effect, said) in [
            (provision, true),
            (grow, true),
            (VolumeEffect::Delete, false),
        ] {
            let mut disk = MemberDisk {
                driver: Full,
                restore_target: |_, _, _| unreachable!(),
                copies: Copies::new(PathBuf::new()),
                recovery: None,
                after: None,
                moves: None,
                fault: None,
                #[cfg(target_os = "linux")]
                writer_after: None,
                #[cfg(target_os = "linux")]
                haste: Haste::default(),
            };
            let mut events = Vec::new();
            let result = disk
                .step(async |request| match request {
                    Request::Next { after: None } => Ok(Reply::Next {
                        next_after: Some(floor.volume_id),
                        work: Some(Box::new(Work {
                            call: call(effect),
                            floor,
                            restore: None,
                        })),
                    }),
                    Request::Report {
                        after: None, event, ..
                    } => {
                        events.push(event);
                        // As an earlier control answers.
                        Err(ErrorCode::InvalidRequest)
                    }
                    other => panic!("{other:?}"),
                })
                .await;
            assert_eq!(result, Err(ErrorCode::VolumeNotReady));
            assert_eq!(events == [VolumeEvent::NoRoom], said, "{events:?}");
        }
    }

    #[tokio::test]
    async fn recovery_restarts_at_the_first_page_when_the_floor_revision_changes() {
        let floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(2),
            copy_id: Uuid::from_u128(3),
            generation: 1,
            epoch: 1,
            deleted: false,
            attach_authorized: false,
            answered_epoch: Some(1),
        };
        // A partial page must never reach the driver.
        let mut disk = MemberDisk::new(PathBuf::new());
        let first = async |request| {
            assert!(matches!(request, Request::Floors { after: None }));
            Ok(Reply::Floors {
                revision: 1,
                items: vec![floor],
                next_after: Some(floor.volume_id),
            })
        };
        disk.step(&first).await.unwrap();
        let result = disk
            .step(async |request| {
                assert!(
                    matches!(request, Request::Floors { after } if after == Some(floor.volume_id))
                );
                Ok(Reply::Floors {
                    revision: 2,
                    items: vec![],
                    next_after: None,
                })
            })
            .await;
        assert_eq!(result, Err(ErrorCode::VolumeNotReady));
        disk.step(first).await.unwrap();
    }

    /// Moves get their share at rest, a smaller one while a service waits for
    /// its volume, and never none.
    #[cfg(target_os = "linux")]
    #[test]
    fn moves_wait_longer_while_a_volume_changes_hands() {
        let mut haste = Haste::default();
        let mut now = Instant::now();
        let mut turns = |haste: &mut Haste, count: usize| {
            let mut turns = 0;
            for _ in 0..count {
                assert!(haste.begin(now));
                turns += usize::from(haste.move_turn(now));
                now += Duration::from_millis(100);
            }
            turns
        };
        assert_eq!(turns(&mut haste, 30), 10);
        haste.arm(Instant::now() + Duration::from_secs(3));
        assert_eq!(turns(&mut haste, 30), 5);
        // A call that a container's end brought forward is not theirs.
        let mut haste = Haste::default();
        assert!(haste.containers(0, 1, Instant::now()));
        assert!(!haste.begin(Instant::now()));
    }

    /// A volume that never moves on: a hurried call looks for it until the
    /// extra requests are gone. They come back one ordinary call at a time, and
    /// no call at rest sends more than its one request.
    #[cfg(target_os = "linux")]
    #[test]
    fn extra_requests_end_and_come_back_slowly() {
        let mut haste = Haste::default();
        let mut now = Instant::now();
        // One ordinary call each second, as long as it may go on.
        let mut calls = |haste: &mut Haste, count: usize| {
            let mut requests = Vec::new();
            for _ in 0..count {
                let mut sent = 1;
                haste.begin(now);
                while haste.spend(now) {
                    sent += 1;
                }
                requests.push(sent);
                now += Duration::from_secs(1);
            }
            (requests, now)
        };
        let (rest, now) = calls(&mut haste, 4);
        assert_eq!(rest, [1, 1, 1, 1]);
        // One container alone: eight of the ten in the first period.
        assert!(haste.containers(0, 1, now));
        let (sent, now) = calls(&mut haste, 8);
        assert_eq!(sent, [8, 1, 1, 1, 1, 3, 1, 1]);
        // Two ordinary calls gave two back, so the next hurry is short.
        assert!(haste.containers(0, 1, now));
        let (sent, now) = calls(&mut haste, 8);
        assert_eq!(sent, [2, 1, 1, 1, 1, 1, 1, 1]);
        // It ends by itself when nothing may be sent, and rest stays rest.
        assert!(!haste.containers(6, 0, now));
        assert_eq!(calls(&mut haste, 60).0, [1; 60]);
        let turns = |haste: &mut Haste, from: Instant| -> Vec<_> {
            let call = |second| haste.disk_turn(from + Duration::from_secs(second));
            (0..8).map(call).collect()
        };
        let [w, d] = [false, true];
        assert_eq!(
            turns(&mut haste, now + HURRY * 10),
            [w, d, w, d, w, d, w, d]
        );
        haste.containers(3, 1, now);
        assert_eq!(turns(&mut haste, now), [w, w, w, d, w, w, w, d]);
        // A fuller host stays with the ordinary turns.
        haste.containers(6, 1, now);
        assert_eq!(turns(&mut haste, now), [w, d, w, d, w, d, w, d]);
    }

    /// The other senders of the host come first.
    #[cfg(target_os = "linux")]
    #[test]
    fn extra_requests_leave_room_for_every_container() {
        let extra = |running, ended| {
            let mut haste = Haste::default();
            let long_ago = Instant::now();
            haste.containers(running, 0, long_ago);
            let now = long_ago + REQUEST_PERIOD;
            let mut sent = usize::from(haste.containers(running, ended, now));
            while haste.spend(now) {
                sent += 1;
            }
            sent
        };
        assert_eq!(extra(0, 1), 8);
        assert_eq!(extra(1, 1), 6);
        assert_eq!(extra(3, 1), 2);
        assert_eq!(extra(0, 2), 4);
        assert_eq!(extra(0, 3), 0);
        assert_eq!(extra(6, 0), 0);
        assert_eq!(extra(100, 28), 0);
        // A container counts until it runs again, however long that takes.
        let now = Instant::now();
        let mut haste = Haste::default();
        haste.containers(0, 3, now);
        for second in 0..60 {
            haste.arm(now + Duration::from_secs(second));
        }
        let now = now + Duration::from_secs(60);
        assert!(!haste.spend(now));
        haste.containers(2, 0, now);
        assert!(!haste.spend(now), "their starts are only just over");
        let now = now + REQUEST_PERIOD;
        assert!(haste.spend(now));
        // One that never comes back is given up in the end.
        haste.containers(2, 0, now + Duration::from_secs(60));
        assert_eq!(haste.waiting, 0);
    }
}
