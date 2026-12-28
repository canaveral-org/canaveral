//! The worker owns the root and never opens a store. A partial or mixed
//! floor snapshot cannot authorize a disk call.
use super::super::{
    local::{LocalVolumeDriver, LIMITS},
    VolumeDriver, FLOOR_PAGE,
};
use super::{Reply, Request, Work};
use canaveral_domain::{ErrorCode, Version, VolumeEngineFloor};
use std::path::PathBuf;
use uuid::Uuid;

/// The requests the worker may send on top of its ordinary one per second
/// while a volume changes hands: enough to release it and give it to the next
/// writer. It is all the host has in hand for its volumes together, and each
/// ordinary call gives one back, so a volume that cannot move on, or many
/// that move at once, end at the ordinary pace. With the ordinary requests of
/// this worker and of the placement loop (5 and 14) it stays within a node's
/// 32 placement requests per five seconds.
#[cfg(target_os = "linux")]
const EXTRA_REQUESTS: u32 = 10;
/// Between two of them when there was nothing to do yet: control first has to
/// record the end of the container, and then to place the next one.
#[cfg(target_os = "linux")]
const EXTRA_PAUSE: std::time::Duration = std::time::Duration::from_millis(300);

/// The extra requests left since a container ended or a writer step succeeded.
#[cfg(target_os = "linux")]
struct Haste {
    left: u32,
    allowance: u32,
    /// The next call comes before its time and is paid for already.
    early: bool,
}

#[cfg(target_os = "linux")]
impl Haste {
    /// Use one extra request, if there is one.
    fn spend(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        self.allowance -= 1;
        true
    }

    /// An ordinary call without haste gives one extra request back.
    fn begin(&mut self) {
        if !std::mem::take(&mut self.early) && self.left == 0 {
            self.allowance = EXTRA_REQUESTS.min(self.allowance + 1);
        }
    }

    fn arm(&mut self) {
        self.left = self.allowance;
    }
}

pub struct MemberDisk {
    driver: LocalVolumeDriver,
    recovery: Option<Recovery>,
    after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    writer_after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    writer_turn: bool,
    #[cfg(target_os = "linux")]
    haste: Haste,
}

#[derive(Default)]
struct Recovery {
    revision: Option<Version>,
    floors: Vec<VolumeEngineFloor>,
}

impl MemberDisk {
    pub fn new(root: PathBuf) -> Self {
        Self {
            driver: LocalVolumeDriver::new(root, LIMITS),
            recovery: Some(Recovery::default()),
            after: None,
            #[cfg(target_os = "linux")]
            writer_after: None,
            #[cfg(target_os = "linux")]
            writer_turn: false,
            #[cfg(target_os = "linux")]
            haste: Haste {
                left: 0,
                allowance: EXTRA_REQUESTS,
                early: false,
            },
        }
    }

    /// A container ended, so its volumes are about to change hands. Returns
    /// whether the worker may look now, before its next ordinary call.
    #[cfg(target_os = "linux")]
    pub fn hurry(&mut self) -> bool {
        self.haste.arm();
        self.haste.early = self.haste.spend();
        self.haste.early
    }

    /// With the optional mount port installed, alternate disk work and
    /// writer work. Never use a partial recovery snapshot or hold a
    /// runtime lock while waiting for the controller. While a volume changes
    /// hands the worker goes on for a few requests instead of waiting for its
    /// turn.
    #[cfg(target_os = "linux")]
    pub async fn worker_step(
        &mut self,
        writers: Option<&super::ServiceWriters>,
        runtime: &std::sync::Mutex<canaveral_container::Runtime>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let Some(writers) = writers else {
            return self.step(exchange).await;
        };
        self.haste.begin();
        if self.recovery.is_some() {
            self.step(&mut exchange).await?;
            if self.recovery.is_some() || !self.haste.spend() {
                return Ok(());
            }
        } else {
            self.writer_turn = !self.writer_turn;
            if !self.writer_turn {
                self.step(&mut exchange).await?;
                if !self.haste.spend() {
                    return Ok(());
                }
            }
        }
        loop {
            let found = self.writer(writers, runtime, &mut exchange).await?;
            if !self.haste.spend() {
                return Ok(());
            }
            if !found {
                tokio::time::sleep(EXTRA_PAUSE).await;
            }
        }
    }

    /// One look at the writer work after the cursor. Returns whether to look
    /// again at once: it found some, or there is more of the list.
    #[cfg(target_os = "linux")]
    async fn writer(
        &mut self,
        writers: &super::ServiceWriters,
        runtime: &std::sync::Mutex<canaveral_container::Runtime>,
        exchange: &mut impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<bool, ErrorCode> {
        let after = self.writer_after;
        let Some(job) = self.next_writer(exchange).await? else {
            return Ok(self.writer_after.is_some());
        };
        let receipt = writers.apply(&self.driver, runtime, &job)?;
        // The report counts too, but it is never left out.
        self.haste.spend();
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
        writers.reported(&job)?;
        self.haste.arm();
        Ok(true)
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
        let Work { call, floor } = *work;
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
        let event = match self.driver.call(call, floor) {
            Ok(event) => event,
            Err(_) => {
                self.recovery = Some(Recovery::default());
                self.after = next_after;
                return Err(held);
            }
        };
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
    use super::*;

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

    /// A volume that never moves on: a hurried call looks for it until the
    /// extra requests are gone. They come back one ordinary call at a time, and
    /// no call at rest sends more than its one request.
    #[cfg(target_os = "linux")]
    #[test]
    fn extra_requests_end_and_come_back_slowly() {
        let mut disk = MemberDisk::new(PathBuf::new());
        let calls = |disk: &mut MemberDisk, count: usize| {
            let mut requests = Vec::new();
            for _ in 0..count {
                let mut sent = 0;
                disk.haste.begin();
                loop {
                    sent += 1;
                    if !disk.haste.spend() {
                        break;
                    }
                }
                requests.push(sent);
            }
            requests
        };
        assert_eq!(calls(&mut disk, 4), [1, 1, 1, 1]);
        // Containers that end one after another: each hurried look counts.
        assert!(disk.hurry());
        assert_eq!(calls(&mut disk, 3), [10, 1, 1]);
        // Two ordinary calls gave two back, so the next hurry is short.
        assert!(disk.hurry());
        assert_eq!(calls(&mut disk, 1), [2]);
        assert!(!disk.hurry());
        assert_eq!(calls(&mut disk, 20), [1; 20]);
        assert!(disk.hurry());
        assert_eq!(calls(&mut disk, 2), [10, 1]);
    }
}
