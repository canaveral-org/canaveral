//! Keep the executor's live writers across independent control exchanges.
//! The launch path receives attachment identities, never a worker-supplied path.
use super::{
    bindings::destinations, ServiceVolumeAction, ServiceVolumeSlot, WriterJob, WriterState,
};
use crate::storage_host::{
    local::{unpin, LocalVolumeDriver, ServiceMount, ServiceVolume},
    member::WriterReceipt,
    VolumeFault, VolumeHold,
};
use canaveral_container::{Runtime, VerifiedTool};
use canaveral_domain::{
    volume_engine_id, volume_object, ErrorCode, NodeActor, PermanentWork, ServiceSpec,
    VolumeOperation,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const HELD: ErrorCode = ErrorCode::VolumeNotReady;

pub struct ServiceWriters {
    host: NodeActor,
    mount: ServiceMount,
    slots: Mutex<BTreeMap<Uuid, ServiceVolumeSlot<ServiceVolume>>>,
    held: Mutex<BTreeMap<Uuid, VolumeHold>>,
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
        })
    }

    /// Let writes to volumes that a lost executor left paused continue.
    pub fn resume_left(root: &Path) -> std::io::Result<()> {
        ServiceMount::resume_left(root)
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
        runtime: &Mutex<Runtime>,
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
        let before_release = || {
            let mut runtime = runtime.lock().map_err(|_| VolumeFault::Closed)?;
            unpin(&mut runtime, work)
        };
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
                let mut runtime = runtime.lock().map_err(|_| HELD)?;
                unpin(&mut runtime, lapsed.work).map_err(|_| ErrorCode::VolumeWriterBusy)?;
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
            // The next sweep attaches once the disk lock is free.
            if !releasing && reason == VolumeHold::Fault(VolumeFault::Busy) {
                if let Err(fault) = driver.release_left_writer(work, job, &self.mount) {
                    reason = VolumeHold::Fault(fault);
                }
            }
            return Err(self.hold(job.object.id, reason));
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
