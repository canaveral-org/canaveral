//! The worker owns the root and never opens a store. A partial or mixed
//! floor snapshot cannot authorize a disk call.
use super::super::{
    local::{LocalVolumeDriver, LIMITS},
    VolumeDriver, VolumeFault, FLOOR_PAGE,
};
use super::{Reply, Request, Work};
use canaveral_domain::{ErrorCode, Version, VolumeEngineFloor, VolumeEvent};
use std::path::PathBuf;
use uuid::Uuid;

pub struct MemberDisk<D = LocalVolumeDriver> {
    driver: D,
    recovery: Option<Recovery>,
    after: Option<Uuid>,
    /// The last fault, so that the log names it once and not on every sweep.
    fault: Option<(Uuid, VolumeFault)>,
    #[cfg(target_os = "linux")]
    writer_after: Option<Uuid>,
    #[cfg(target_os = "linux")]
    last: Turn,
}

/// What a sweep does for a worker that also mounts volumes.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Turn {
    Usage,
    Writer,
    #[default]
    Disk,
}

#[cfg(any(target_os = "linux", test))]
impl Turn {
    /// Busy volumes always have news. It never keeps the other work waiting.
    fn next(self, news: bool) -> Self {
        match self {
            Self::Disk if news => Self::Usage,
            Self::Disk | Self::Usage => Self::Writer,
            Self::Writer => Self::Disk,
        }
    }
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
            fault: None,
            #[cfg(target_os = "linux")]
            writer_after: None,
            #[cfg(target_os = "linux")]
            last: Turn::default(),
        }
    }

    /// With the optional mount port installed, alternate disk work, writer
    /// work and reports of the used space. Never use a partial recovery snapshot or hold a
    /// runtime lock while waiting for the controller.
    #[cfg(target_os = "linux")]
    pub async fn worker_step(
        &mut self,
        writers: Option<&super::ServiceWriters>,
        runtime: &std::sync::Mutex<canaveral_container::Runtime>,
        mut exchange: impl AsyncFnMut(Request) -> Result<Reply, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let Some(writers) = writers.filter(|_| self.recovery.is_none()) else {
            return self.step(exchange).await;
        };
        let now = std::time::Instant::now();
        let news = (self.last == Turn::Disk)
            .then(|| writers.measure(now))
            .flatten();
        self.last = self.last.next(news.is_some());
        if let Some(report) = news {
            let reply = exchange(Request::Usage { report }).await;
            writers.measured(report, matches!(reply, Ok(Reply::Reported)), now);
            return Ok(());
        }
        if self.last == Turn::Disk {
            return self.step(exchange).await;
        }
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
        let Some(job) = job else { return Ok(()) };
        let receipt = writers.apply(&self.driver, runtime, &job)?;
        let waits = receipt.no_room();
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
        writers.reported(&job)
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

    #[test]
    fn volumes_with_constant_news_never_keep_other_work_waiting() {
        let turns = |news| {
            let mut last = Turn::default();
            [(); 6].map(|()| {
                last = last.next(news);
                last
            })
        };
        use Turn::{Disk, Usage, Writer};
        assert_eq!(turns(true), [Usage, Writer, Disk, Usage, Writer, Disk]);
        assert_eq!(turns(false), [Writer, Disk, Writer, Disk, Writer, Disk]);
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
                recovery: None,
                after: None,
                fault: None,
                #[cfg(target_os = "linux")]
                writer_after: None,
                #[cfg(target_os = "linux")]
                last: Turn::default(),
            };
            let mut events = Vec::new();
            let result = disk
                .step(async |request| match request {
                    Request::Next { after: None } => Ok(Reply::Next {
                        next_after: Some(floor.volume_id),
                        work: Some(Box::new(Work {
                            call: call(effect),
                            floor,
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
}
