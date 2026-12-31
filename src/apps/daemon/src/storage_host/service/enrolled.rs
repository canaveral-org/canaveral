//! Keep the executor's live writers across independent control exchanges.
//! The launch path receives attachment identities, never a worker-supplied path.
use super::{
    ServiceVolumeAction, ServiceVolumeSlot, WriterJob, WriterState, bindings::destinations,
    pause::Pauses,
};
use crate::storage_host::{
    VolumeFault, VolumeHold,
    local::{LocalVolumeDriver, ServiceMount, ServiceVolume, unpin},
    member::{UsageReport, WriterReceipt},
};
use canaveral_container::{Runtime, VerifiedTool};
use canaveral_domain::{
    Collection, ErrorCode, NodeActor, PermanentKind, PermanentWork, ServiceSpec, Version,
    VolumeEngineFloor, VolumeOperation, VolumeUsage, volume_engine_id, volume_object,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
    time::{Duration, Instant},
};
use uuid::Uuid;

const HELD: ErrorCode = ErrorCode::VolumeNotReady;

pub struct ServiceWriters {
    host: NodeActor,
    mount: ServiceMount,
    slots: Mutex<BTreeMap<Uuid, ServiceVolumeSlot<ServiceVolume>>>,
    held: Mutex<BTreeMap<Uuid, VolumeHold>>,
    pauses: Mutex<Pauses>,
    usage: Mutex<Measured>,
}

/// How often this worker looks at the space in its mounted volumes, and the
/// shortest time between two reports about one of them.
const MEASURE_EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Measured {
    due: Option<Instant>,
    /// What control has per volume, for which attachment, and since when.
    told: BTreeMap<Uuid, (Version, VolumeUsage, Instant)>,
    /// When a report about a volume was last sent, also one that was refused.
    sent: BTreeMap<Uuid, Instant>,
}

impl Measured {
    /// Start with the volume that was reported longest ago, so that one whose
    /// use keeps changing does not hide the others.
    fn in_turn(&self, volumes: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
        let mut volumes: Vec<_> = volumes.collect();
        volumes.sort_by_key(|volume| self.sent.get(volume).copied());
        volumes
    }

    fn answered(&mut self, report: &UsageReport, accepted: bool, now: Instant) {
        self.sent.insert(report.volume, now);
        if accepted {
            let told = (report.epoch, report.usage, now);
            self.told.insert(report.volume, told);
        } else {
            self.due = Some(now + MEASURE_EVERY);
        }
    }

    fn wants(&self, volume: Uuid, epoch: Version, usage: &VolumeUsage, now: Instant) -> bool {
        self.told.get(&volume).is_none_or(|(told, last, at)| {
            *told != epoch || (now >= *at + MEASURE_EVERY && is_news(last, usage))
        })
    }
}

/// Every report is a committed change. Send one only when it tells people
/// something new: another size, a hundredth of the space, or nearly full.
fn is_news(told: &VolumeUsage, now: &VolumeUsage) -> bool {
    told.total_bytes != now.total_bytes
        || told.nearly_full() != now.nearly_full()
        || told.used_bytes.abs_diff(now.used_bytes) >= now.total_bytes.div_ceil(100)
}

impl ServiceWriters {
    pub fn new(
        host: NodeActor,
        disks: &Path,
        root: PathBuf,
        mkfs: VerifiedTool,
    ) -> Result<Self, ErrorCode> {
        // Both must be separate, pre-existing private roots. The mount
        // path and formatter are checked again at the actual effect.
        if disks.canonicalize().map_err(|_| HELD)? != disks
            || root.starts_with(disks)
            || disks.starts_with(&root)
        {
            return Err(HELD);
        }
        ServiceMount::checked_root(&root).map_err(|_| HELD)?;
        Ok(Self {
            host,
            mount: ServiceMount { root, mkfs },
            slots: Mutex::default(),
            held: Mutex::default(),
            pauses: Mutex::default(),
            usage: Mutex::default(),
        })
    }

    /// One mounted volume whose usage control does not know yet.
    pub(crate) fn measure(&self, now: Instant) -> Option<UsageReport> {
        let mut measured = self.usage.lock().ok()?;
        if measured.due.is_some_and(|due| now < due) {
            return None;
        }
        let slots = self.slots.lock().ok()?;
        let writers: BTreeMap<_, _> = slots
            .values()
            .filter(|slot| !slot.holds_a_machine())
            .filter_map(|slot| slot.writer.as_ref())
            .map(|writer| (writer.volume, writer))
            .collect();
        measured
            .told
            .retain(|volume, _| writers.contains_key(volume));
        measured
            .sent
            .retain(|volume, _| writers.contains_key(volume));
        let turns = measured.in_turn(writers.keys().copied());
        let news = turns.into_iter().find_map(|volume| {
            let writer = writers.get(&volume)?;
            let (copy, _, epoch) = writer.copy;
            let usage = (writer.state == WriterState::Mounted)
                .then(|| writer.holder.usage().ok())
                .flatten()?;
            let wanted = measured.wants(volume, epoch, &usage, now);
            wanted.then_some(UsageReport {
                volume,
                copy,
                epoch,
                usage,
            })
        });
        if news.is_none() {
            measured.due = Some(now + MEASURE_EVERY);
        }
        news
    }

    /// A control on an earlier version refuses the report. Ask again later.
    pub(crate) fn measured(&self, report: UsageReport, accepted: bool, now: Instant) {
        if let Ok(mut measured) = self.usage.lock() {
            measured.answered(&report, accepted, now);
        }
    }

    /// Let writes to volumes that a lost executor left paused continue.
    pub fn resume_left(root: &Path) -> std::io::Result<()> {
        ServiceMount::resume_left(root)
    }

    /// Lets a snapshot hold back the writes of the service that has the
    /// volume mounted now. `stop` is set when the service has to go first.
    /// None for a service that is ending: the snapshot then finds its volume
    /// in use and waits.
    pub(crate) fn pause(
        &self,
        floor: &VolumeEngineFloor,
        stop: &Arc<AtomicBool>,
    ) -> Option<Arc<dyn canaveral_volume::snapshot::Freeze + Send + Sync>> {
        let slots = self.slots.lock().ok()?;
        // The slots go by the volume's own name. The engine has another one for
        // a volume that moved.
        let (slot, writer) = slots.values().find_map(|slot| {
            let writer = slot.writer.as_ref().filter(|writer| {
                writer.state == WriterState::Mounted
                    && (writer.volume, writer.copy.0) == (floor.volume_id, floor.copy_id)
            })?;
            Some((slot, writer))
        })?;
        let mounted = writer.holder.mounted_at()?;
        let mut pauses = self.pauses.lock().unwrap_or_else(PoisonError::into_inner);
        pauses.keep(|work| slots.values().any(|slot| slot.work == *work));
        let pause = pauses.start(slot.work, mounted, stop)?;
        Some(pause)
    }

    /// Holds back the writes to a volume, as a snapshot does, until the result
    /// is dropped.
    #[cfg(feature = "native-host-fixture")]
    pub fn pause_for_fixture(
        &self,
        floor: &VolumeEngineFloor,
        stop: &Arc<AtomicBool>,
    ) -> Option<impl Sized> {
        let pause = self.pause(floor, stop)?;
        pause.freeze().ok()?;
        Some(pause)
    }

    /// Call this before anything that waits for the service to end.
    pub fn let_go(&self, work: PermanentWork) {
        let mut pauses = self.pauses.lock().unwrap_or_else(PoisonError::into_inner);
        let pause = pauses.ending(work);
        // Another service can end while the disk of this one takes its time.
        drop(pauses);
        if let Some(pause) = pause {
            pause.end();
        }
    }

    /// Control only learns that the volume is held. Say why here, once for
    /// each new reason, since every sweep tries again.
    fn hold(&self, volume: Uuid, reason: VolumeHold) -> ErrorCode {
        let Ok(mut held) = self.held.lock() else {
            return HELD;
        };
        if held.get(&volume) != Some(&reason) {
            tracing::warn!(%volume, ?reason, "a service volume is held");
            held.insert(volume, reason);
        }
        HELD
    }

    fn free(&self, volume: Uuid) {
        if let Ok(mut held) = self.held.lock() {
            held.remove(&volume);
        }
    }

    pub(crate) fn apply(
        &self,
        driver: &LocalVolumeDriver,
        runtime: Option<&Mutex<Runtime>>,
        ends_machines: &dyn Fn() -> bool,
        job: &WriterJob,
    ) -> Result<WriterReceipt, ErrorCode> {
        let receipt = job.receipt()?;
        let dispatch = job.copy.dispatch.ok_or(HELD)?;
        let work = dispatch.consumer.ok_or(HELD)?;
        let mut slots = self.slots.lock().map_err(|_| HELD)?;
        let key = volume_engine_id(job.object);
        let fresh = ServiceVolumeSlot::new(work, job.object.id).ok_or(HELD)?;
        if work.node() != self.host || job.copy.node != self.host || fresh.object != job.object {
            return Err(ErrorCode::VolumeReportAuthority);
        }
        let service = |work: PermanentWork| {
            matches!(
                work.object.collection,
                Collection::Permanent {
                    resource_kind: PermanentKind::Service,
                    ..
                }
            )
        };
        // Whoever cannot end the previous writer cannot say it stopped. VM
        // writers have no pins in the container journal.
        let ends = |work| {
            if service(work) {
                runtime.is_some()
            } else {
                ends_machines()
            }
        };
        if !ends(work) {
            return Err(HELD);
        }
        let release_pins = |work| {
            if service(work) {
                let mut runtime = runtime
                    .ok_or(VolumeFault::Closed)?
                    .lock()
                    .map_err(|_| VolumeFault::Closed)?;
                unpin(&mut runtime, work)?;
            } else if !ends_machines() {
                return Err(VolumeFault::Closed);
            }
            Ok(())
        };
        let before_release = || release_pins(work);
        let releasing = dispatch.operation == VolumeOperation::Detach;
        let growing = dispatch.operation == VolumeOperation::Grow;
        let slot = if growing {
            // A restarted executor has no writer. It cannot grow under the
            // old one, which control stops and detaches first.
            slots.get_mut(&key).ok_or(HELD)?
        } else if releasing {
            let Some(slot) = slots.get_mut(&key) else {
                driver
                    .recover_service_writer(self.host, job, before_release, |file| {
                        self.mount.release_left(file)
                    })
                    .map_err(|fault| self.hold(job.object.id, VolumeHold::Fault(fault)))?;
                self.free(job.object.id);
                return Ok(receipt);
            };
            slot
        } else {
            // A lost detach acknowledgement can leave a closed slot.
            // Only a new grant may retire it. Never replace a live holder.
            if slots.get(&key).is_some_and(|s| {
                s.work != work
                    && s.writer
                        .as_ref()
                        .is_none_or(|w| w.state == WriterState::Released)
            }) {
                slots.remove(&key);
            }
            // A control node restored from a backup attaches a later writer
            // without knowing this one. The runtime refuses to drop the pins
            // of an execution that is still there.
            if let Some(lapsed) = slots.get_mut(&key).filter(|slot| slot.lapsed(job, work)) {
                release_pins(lapsed.work).map_err(|_| ErrorCode::VolumeWriterBusy)?;
                if let Some(writer) = &mut lapsed.writer {
                    writer
                        .holder
                        .let_go()
                        .map_err(|fault| self.hold(job.object.id, VolumeHold::Fault(fault)))?;
                }
                slots.remove(&key);
            }
            slots.entry(key).or_insert(fresh)
        };
        if slot.work != work {
            return Err(ErrorCode::VolumeWriterBusy);
        }
        let action = if releasing {
            ServiceVolumeAction::Release
        } else if growing {
            ServiceVolumeAction::Grow
        } else {
            ServiceVolumeAction::Prepare(&self.mount)
        };
        if let Err(mut reason) = slot.apply_writer(driver, job, action, before_release) {
            let full = growing && reason == VolumeHold::Fault(VolumeFault::Full);
            // The next sweep attaches once the disk lock is free.
            if !releasing && !growing && reason == VolumeHold::Fault(VolumeFault::Busy) {
                if let Err(fault) = driver.release_left_writer(work, job, &self.mount) {
                    reason = VolumeHold::Fault(fault);
                }
            }
            let held = self.hold(job.object.id, reason);
            return if full {
                Ok(receipt.without_room())
            } else {
                Err(held)
            };
        }
        self.free(job.object.id);
        Ok(receipt)
    }

    pub(crate) fn reported(&self, job: &WriterJob) -> Result<(), ErrorCode> {
        let mut slots = self.slots.lock().map_err(|_| HELD)?;
        let key = volume_engine_id(job.object);
        if slots.get(&key).is_some_and(|s| {
            job.copy.dispatch.and_then(|d| d.consumer) == Some(s.work)
                && s.writer.as_ref().is_some_and(|w| {
                    w.state == WriterState::Released
                        && w.copy == (job.copy.id, job.copy.engine_generation, job.copy.epoch)
                })
        }) {
            slots.remove(&key);
        }
        Ok(())
    }

    /// Where the machine of `work` keeps its disk in its volume. The host
    /// makes the folder and lets nobody else in.
    pub fn machine_folder(&self, work: PermanentWork, volume: Uuid) -> Result<PathBuf, ErrorCode> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let project = work.object.collection.project().ok_or(HELD)?;
        let object = volume_object(project, volume);
        let slots = self.slots.lock().map_err(|_| HELD)?;
        let folder = slots
            .get(&volume_engine_id(object))
            .filter(|slot| self.host == work.node() && slot.work == work && slot.object == object)
            .and_then(|slot| slot.writer.as_ref())
            .filter(|writer| writer.state == WriterState::Mounted)
            .and_then(|writer| writer.holder.mounted_path().ok())
            .ok_or(HELD)?
            .join("machine");
        match std::fs::DirBuilder::new().mode(0o700).create(&folder) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => return Err(HELD),
            _ => {}
        }
        // A service may have used the volume before and left this name.
        std::fs::symlink_metadata(&folder)
            .ok()
            .filter(|found| {
                found.is_dir()
                    && found.uid() == rustix::process::geteuid().as_raw()
                    && found.mode() & 0o077 == 0
            })
            .map(|_| folder)
            .ok_or(HELD)
    }

    /// Run only for an authorized launch intent. Validate the entire set
    /// before pinning any member. The runtime checks the pins again on create.
    pub fn bind(
        &self,
        runtime: &Mutex<Runtime>,
        work: PermanentWork,
        service: &ServiceSpec,
    ) -> Result<(), ErrorCode> {
        let project = work.object.collection.project().ok_or(HELD)?;
        let requested = destinations::<()>(service).map_err(|_| HELD)?;
        let slots = self.slots.lock().map_err(|_| HELD)?;
        if self.host != work.node()
            || requested.is_empty()
            || slots.values().filter(|s| s.work == work).count() != requested.len()
        {
            return Err(HELD);
        }
        let mut ready = Vec::new();
        for (id, (member, path)) in requested {
            let object = volume_object(project, id);
            let slot = slots
                .get(&volume_engine_id(object))
                .filter(|s| s.work == work && s.object == object)
                .ok_or(HELD)?;
            let writer = slot
                .writer
                .as_ref()
                .filter(|w| w.state == WriterState::Mounted)
                .ok_or(HELD)?;
            ready.push((&writer.holder, member, path));
        }
        // Both bind and release take the slots lock before the runtime.
        let mut runtime = runtime.lock().map_err(|_| HELD)?;
        for (holder, member, path) in ready {
            holder.bind(&mut runtime, &member, path).map_err(|_| HELD)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{MEASURE_EVERY, Measured, UsageReport, VolumeUsage, is_news};
    use std::time::{Duration, Instant};
    use uuid::Uuid;

    fn used(used_bytes: u64) -> VolumeUsage {
        VolumeUsage {
            total_bytes: 10_000,
            used_bytes,
            available_bytes: 10_000 - used_bytes,
        }
    }

    fn report(volume: Uuid, used_bytes: u64) -> UsageReport {
        UsageReport {
            volume,
            copy: Uuid::nil(),
            epoch: 1,
            usage: used(used_bytes),
        }
    }

    #[test]
    fn a_volume_that_keeps_changing_does_not_hide_the_others() {
        let [busy, quiet] = [1, 2].map(Uuid::from_u128);
        let start = Instant::now();
        let mut measured = Measured::default();
        assert_eq!(measured.in_turn([busy, quiet].into_iter()), [busy, quiet]);
        assert!(measured.wants(busy, 1, &used(500), start));
        measured.answered(&report(busy, 500), true, start);
        assert_eq!(measured.in_turn([busy, quiet].into_iter()), [quiet, busy]);
        // It is reported again after a while, or at once for a new attachment.
        let soon = start + MEASURE_EVERY - Duration::from_secs(1);
        assert!(!measured.wants(busy, 1, &used(9_500), soon));
        assert!(measured.wants(busy, 2, &used(500), soon));
        let later = start + MEASURE_EVERY;
        assert!(measured.wants(busy, 1, &used(9_500), later));
        assert!(!measured.wants(busy, 1, &used(501), later));
        measured.answered(&report(quiet, 500), true, soon);
        assert_eq!(measured.in_turn([busy, quiet].into_iter()), [busy, quiet]);
        // One whose report is refused, because it is being detached, waits its
        // turn as well.
        measured.answered(&report(busy, 9_500), false, later);
        assert_eq!(measured.in_turn([busy, quiet].into_iter()), [quiet, busy]);
        assert!(measured.wants(busy, 1, &used(9_500), later));
    }

    #[test]
    fn usage_is_news_only_when_it_tells_people_something() {
        assert!(!is_news(&used(500), &used(599)));
        assert!(is_news(&used(500), &used(600)));
        assert!(is_news(&used(600), &used(500)));
        // The last bytes before nearly full, and back.
        assert!(is_news(&used(9_000), &used(9_001)));
        assert!(is_news(&used(9_001), &used(9_000)));
        let larger = VolumeUsage {
            total_bytes: 20_000,
            ..used(500)
        };
        assert!(is_news(&used(500), &larger));
    }
}
