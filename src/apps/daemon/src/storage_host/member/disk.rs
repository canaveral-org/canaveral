//! The worker owns the root and never opens a store. A partial or mixed
//! floor snapshot cannot authorize a disk call.
use super::super::{
    local::{LocalVolumeDriver, LIMITS},
    VolumeDriver, FLOOR_PAGE,
};
use super::{Moves, Reply, Request, Work};
#[cfg(target_os = "linux")]
use super::{WriterJob, WriterReceipt};
use canaveral_domain::{ErrorCode, Version, VolumeEngineFloor};
use std::path::PathBuf;
use uuid::Uuid;

pub struct MemberDisk {
    pub(super) driver: LocalVolumeDriver,
    pub(super) recovery: Option<Recovery>,
    after: Option<Uuid>,
    moves: Option<Moves>,
    #[cfg(target_os = "linux")]
    pub(super) writer_after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    turn: u8,
}

#[derive(Default)]
pub(super) struct Recovery {
    revision: Option<Version>,
    floors: Vec<VolumeEngineFloor>,
}

impl MemberDisk {
    pub fn new(root: PathBuf) -> Self {
        Self {
            driver: LocalVolumeDriver::new(root, LIMITS),
            recovery: Some(Recovery::default()),
            after: None,
            moves: None,
            #[cfg(target_os = "linux")]
            writer_after: None,
            #[cfg(target_os = "linux")]
            turn: 0,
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

    /// With the optional mount port installed, take turns between disk
    /// work, writer work and moves. Never use a partial recovery snapshot or hold a
    /// runtime lock while waiting for the controller.
    #[cfg(target_os = "linux")]
    pub async fn worker_step(
        &mut self,
        writers: Option<&super::ServiceWriters>,
        runtime: &std::sync::Mutex<canaveral_container::Runtime>,
        exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let Some(writers) = writers.filter(|_| self.recovery.is_none()) else {
            return self.step(exchange).await;
        };
        self.turn = (self.turn + 1) % 3;
        match self.turn {
            0 => return self.step(exchange).await,
            2 => return self.move_step(exchange).await,
            _ => {}
        }
        let apply = |driver: &_, job: &_| writers.apply(driver, runtime, job);
        match self.writer_turn(apply, exchange).await? {
            Some(job) => writers.reported(&job),
            None => Ok(()),
        }
    }

    /// The next attach or detach. Returns the one that control has recorded.
    #[cfg(target_os = "linux")]
    pub(super) async fn writer_turn(
        &mut self,
        apply: impl FnOnce(&LocalVolumeDriver, &WriterJob) -> Result<WriterReceipt, ErrorCode>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<Option<WriterJob>, ErrorCode> {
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
        let Some(job) = job else { return Ok(None) };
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
        Ok(Some(*job))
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
        // What still runs on this volume must not hold up the others.
        if self
            .moves
            .as_mut()
            .is_some_and(|moves| !moves.release(call.volume))
        {
            self.after = next_after;
            return Ok(());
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
}
