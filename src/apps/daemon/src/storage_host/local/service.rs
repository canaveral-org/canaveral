mod filesystem;

use super::{LocalVolumeDriver, diverged, fault, nonzero};
use crate::storage_host::{VolumeFault, service::WriterJob};
use canaveral_domain::{
    Collection, NodeActor, Object, PermanentKind, PermanentWork, VolumeCopy, VolumeDispatch,
    VolumeEngineFloor, VolumeExposure, VolumeOperation, volume_consumer_id, volume_detach_proof_id,
};
use canaveral_volume::{
    AttachReply, Attachment, ConsumerId, CopyFloor, CopyId, Floors, Identity, LocalVolumes,
    Observation, Outcome, Refusal, Request, VolumeId, VolumeState,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use filesystem::not_held;
#[cfg(target_os = "linux")]
pub(crate) use linux::MountedAt;
#[cfg(target_os = "linux")]
pub(crate) use linux::unpin;
#[cfg(target_os = "linux")]
pub use linux::{ServiceMount, ServiceVolume, release_mount};

/// Match a node-scoped committed floor and dispatch before handing a service
/// or a virtual machine any disk capability. The operation must belong to this exact execution.
fn request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
) -> Result<Request, VolumeFault> {
    if work.node() != node
        || !matches!(
            work.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service | PermanentKind::Vm,
                ..
            }
        )
        || dispatch.consumer != Some(work)
        || dispatch.engine_consumer != volume_consumer_id(work)
        || dispatch.engine_generation != floor.generation
        || dispatch.epoch != floor.epoch
        || floor.deleted
    {
        return Err(diverged("service volume dispatch identity"));
    }
    Ok(Request {
        operation: nonzero(dispatch.operation_id)?,
        identity: Identity {
            volume: VolumeId::try_from(floor.volume_id).map_err(fault)?,
            copy: CopyId::try_from(floor.copy_id).map_err(fault)?,
            generation: nonzero(floor.generation)?,
            epoch: nonzero(floor.epoch)?,
            consumer: ConsumerId::try_from(dispatch.engine_consumer).map_err(fault)?,
        },
    })
}

fn attach_request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
) -> Result<Request, VolumeFault> {
    if dispatch.operation
        != (VolumeOperation::Attach {
            exposure: VolumeExposure::Path,
        })
        || !floor.attach_authorized
        || dispatch.proof_id.is_some()
    {
        return Err(diverged("service volume attach is not authorized"));
    }
    request(node, work, dispatch, floor)
}

fn acquire_writer(
    engine: &LocalVolumes,
    request: Request,
    floors: &Floors,
) -> Result<Attachment, VolumeFault> {
    // Control attaches only a copy it counts as released. A journal that
    // still names an older writer means that control was restored from a
    // backup and does not know that writer.
    let reply = engine
        .attach_after_lapsed_writer(request, floors)
        .map_err(fault)?;
    let (issued, attachment) = match reply {
        AttachReply {
            outcome: Outcome::Attached(issued),
            attachment: Some(attachment),
        } => (issued, attachment),
        AttachReply { outcome, .. } => return Err(diverged(outcome)),
    };
    let id = request.identity;
    if issued != CopyFloor::live(id.volume, id.copy, id.generation, id.epoch)
        || attachment.identity() != id
    {
        return Err(diverged("service volume writer identity"));
    }
    Ok(attachment)
}

fn detach_request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
    holder: Identity,
) -> Result<(Request, canaveral_volume::StopAttestation), VolumeFault> {
    let request = request(node, work, dispatch, floor)?;
    if dispatch.operation != VolumeOperation::Detach || request.identity != holder {
        return Err(diverged("detach does not name this writer"));
    }
    let proof = dispatch
        .proof_id
        .ok_or_else(|| diverged("missing committed stop proof"))?;
    Ok((
        request,
        canaveral_volume::StopAttestation {
            proof: canaveral_volume::ProofId::try_from(proof).map_err(fault)?,
            stopped: holder,
        },
    ))
}

#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
fn grow_request(
    node: NodeActor,
    work: PermanentWork,
    dispatch: VolumeDispatch,
    floor: VolumeEngineFloor,
    holder: Identity,
) -> Result<(Request, u64), VolumeFault> {
    let request = request(node, work, dispatch, floor)?;
    if dispatch.operation != VolumeOperation::Grow
        || !floor.attach_authorized
        || request.identity != holder
    {
        return Err(diverged("grow does not name this writer"));
    }
    let size = dispatch
        .size_bytes
        .ok_or_else(|| diverged("missing committed volume size"))?;
    Ok((request, size))
}

fn committed_dispatch(
    node: NodeActor,
    work: PermanentWork,
    object: Object,
    copy: &VolumeCopy,
    floor: VolumeEngineFloor,
) -> Result<VolumeDispatch, VolumeFault> {
    let Some(dispatch) = copy.dispatch else {
        return Err(diverged("missing service volume dispatch"));
    };
    if !matches!(object.collection, Collection::Volumes { .. })
        || object.collection.project() != work.object.collection.project()
        || copy.engine_volume(object) != floor.volume_id
        || copy.id != floor.copy_id
        || copy.node != node
        || copy.stale
        || copy.epoch != floor.epoch
        || copy.engine_generation != floor.generation
        || copy
            .attachment
            .is_none_or(|attachment| attachment.work != work)
    {
        return Err(diverged("wrong committed service volume copy"));
    }
    Ok(dispatch)
}

impl LocalVolumeDriver {
    /// After a restart there is no handle to unmount. Only recover a path
    /// that control acknowledged as attached and then ordered stopped.
    ///
    /// When only the executor restarted, its loop mount is still there and
    /// holds the disk lock. `release_mount` gets the data file's device and
    /// inode and removes that one mount. It runs only after the runtime
    /// confirmed the old execution gone, and cannot release the lock while
    /// any process still has the volume: the lock must be free afterwards.
    pub(in crate::storage_host) fn recover_service_writer(
        &self,
        node: NodeActor,
        job: &WriterJob,
        before_release: impl FnOnce() -> Result<(), VolumeFault>,
        release_mount: impl FnOnce((u64, u64)) -> Result<(), VolumeFault>,
    ) -> Result<(), VolumeFault> {
        let WriterJob {
            object,
            copy,
            floor,
        } = *job;
        let attachment = copy.attachment.ok_or(VolumeFault::Closed)?;
        let work = attachment.work;
        let dispatch = committed_dispatch(node, work, object, &copy, floor)?;
        if dispatch.operation != VolumeOperation::Detach
            || dispatch.proof_id.is_none()
            || dispatch.proof_id != volume_detach_proof_id(object, &copy)
            || attachment.attached
            || attachment.held
            || attachment.refused_without_holder
            || attachment
                .first_dispatch
                .is_none_or(|first| first >= dispatch.operation_id)
            || !copy.provisioned
            || copy.ownership_uncertain
            || copy.engine_consumer != dispatch.engine_consumer
            || floor.attach_authorized
            || floor.answered_epoch != Some(copy.epoch)
            || copy.answered_epoch != floor.answered_epoch
        {
            return Err(diverged("unconfirmed stopped service writer"));
        }
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let floors = super::floors(&[floor])?;
        let target = request(node, work, dispatch, floor)?;
        // Observe first: a surviving loop or inherited descriptor must
        // hold the writer without consuming the pending operation ID.
        let observe = || match engine.observe(target, &floors).map_err(fault)? {
            Outcome::Observed(Observation {
                identity: Some(holder),
                state:
                    state @ (VolumeState::AttachedLive
                    | VolumeState::AttachedUncertain
                    | VolumeState::Ready),
                ..
            }) => Ok((holder, state)),
            _ => Err(VolumeFault::Busy),
        };
        let (holder, mut state) = observe()?;
        let (request, proof) = detach_request(node, work, dispatch, floor, holder)?;
        let expected = CopyFloor::live(holder.volume, holder.copy, holder.generation, holder.epoch);
        before_release()?;
        if state == VolumeState::AttachedLive {
            release_mount(engine.data_file(target, &floors).map_err(fault)?)?;
            let (after, now) = observe()?;
            if after != holder || now == VolumeState::AttachedLive {
                return Err(VolumeFault::Busy);
            }
            state = now;
        }
        // Resolution checks the holder and takes the exclusive disk lock
        // again under the engine's journal lock. Ready alone proves nothing:
        // a lost reply needs the exact receipt, including the stop proof.
        match engine
            .resolve_detach(request, proof, &floors)
            .map_err(fault)?
        {
            Outcome::Resolved(actual) if actual == expected => Ok(()),
            Outcome::Refused(Refusal::OperationConflict) if state == VolumeState::Ready => {
                match engine
                    .detach(request, None, Some(proof), &floors)
                    .map_err(fault)?
                {
                    Outcome::Detached(actual) if actual == expected => Ok(()),
                    other => Err(diverged(other)),
                }
            }
            other => Err(diverged(other)),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::storage_host::local::floors;
    use canaveral_domain::{
        Object, PermanentProtection, ProjectScope, ReportPermit, volume_engine_id,
    };
    use canaveral_volume::Limits;
    use std::{num::NonZeroU64, os::unix::fs::PermissionsExt};
    use uuid::Uuid;

    pub(super) fn fixture() -> (NodeActor, PermanentWork, VolumeDispatch, VolumeEngineFloor) {
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let work = PermanentWork {
            object: Object {
                id: Uuid::from_u128(3),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(4),
                        project_id: Uuid::from_u128(5),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            replica: 0,
            permit: ReportPermit {
                id: 8,
                node,
                generation: 1,
                reservation_revision: Some(2),
                protection: PermanentProtection::Local,
            },
        };
        let floor = VolumeEngineFloor {
            volume_id: Uuid::from_u128(6),
            copy_id: Uuid::from_u128(7),
            generation: 1,
            epoch: 2,
            deleted: false,
            attach_authorized: true,
            answered_epoch: Some(1),
        };
        let dispatch = VolumeDispatch {
            restore: None,
            engine_generation: floor.generation,
            engine_consumer: volume_consumer_id(work),
            operation_id: 2,
            generation: 1,
            epoch: floor.epoch,
            consumer: Some(work),
            operation: VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
            proof_id: None,
            size_bytes: None,
        };
        (node, work, dispatch, floor)
    }

    #[test]
    fn writer_is_fenced_by_node_incarnation_permit_and_committed_epoch() {
        let (node, work, dispatch, floor) = fixture();
        assert!(attach_request(node, work, dispatch, floor).is_ok());
        let newer_node = NodeActor {
            incarnation: node.incarnation + 1,
            ..node
        };
        assert!(attach_request(newer_node, work, dispatch, floor).is_err());
        let next_permit = ReportPermit {
            id: work.permit.id + 1,
            ..work.permit
        };
        let next_work = PermanentWork {
            permit: next_permit,
            ..work
        };
        assert!(attach_request(node, next_work, dispatch, floor).is_err());
        let newer_floor = VolumeEngineFloor {
            epoch: floor.epoch + 1,
            ..floor
        };
        assert!(attach_request(node, work, dispatch, newer_floor).is_err());
        let no_dispatch = VolumeEngineFloor {
            attach_authorized: false,
            ..floor
        };
        assert!(attach_request(node, work, dispatch, no_dispatch).is_err());
    }

    #[test]
    fn a_virtual_machine_gets_its_disk_and_a_route_gets_none() {
        let (node, mut work, mut dispatch, floor) = fixture();
        for (kind, admitted) in [(PermanentKind::Vm, true), (PermanentKind::Route, false)] {
            let Collection::Permanent { resource_kind, .. } = &mut work.object.collection else {
                unreachable!()
            };
            *resource_kind = kind;
            dispatch.consumer = Some(work);
            dispatch.engine_consumer = volume_consumer_id(work);
            assert_eq!(
                attach_request(node, work, dispatch, floor).is_ok(),
                admitted
            );
        }
    }

    #[test]
    fn stale_cleanup_cannot_unmount_a_new_writer() {
        let (node, work, mut dispatch, floor) = fixture();
        let writer = attach_request(node, work, dispatch, floor)
            .unwrap()
            .identity;
        dispatch.operation = VolumeOperation::Detach;
        dispatch.operation_id += 1;
        assert!(detach_request(node, work, dispatch, floor, writer).is_err());
        dispatch.proof_id = Some(Uuid::from_u128(10));
        assert!(detach_request(node, work, dispatch, floor, writer).is_ok());
        let next_writer = Identity {
            epoch: writer.epoch.checked_add(1).unwrap(),
            ..writer
        };
        assert!(detach_request(node, work, dispatch, floor, next_writer).is_err());
    }

    fn attached_disk(
        attach: Request,
        floor: VolumeEngineFloor,
    ) -> (tempfile::TempDir, LocalVolumes, Attachment) {
        #[cfg(target_os = "linux")]
        let directory = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        #[cfg(target_os = "macos")]
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = directory.path().canonicalize().unwrap();
        let (engine, writer) = attach_in(&root, attach, floor, 4096);
        (directory, engine, writer)
    }

    pub(super) fn attach_in(
        root: &std::path::Path,
        attach: Request,
        floor: VolumeEngineFloor,
        bytes: u64,
    ) -> (LocalVolumes, Attachment) {
        let engine = LocalVolumes::open(
            root,
            Limits {
                max_volumes: 2,
                max_receipts: 16,
                max_logical_bytes: bytes,
            },
            &Floors::unplaced(),
        )
        .unwrap();
        let provision = Request {
            operation: NonZeroU64::MIN,
            identity: Identity {
                epoch: NonZeroU64::MIN,
                ..attach.identity
            },
        };
        assert!(matches!(
            engine
                .provision(provision, bytes, &Floors::unplaced())
                .unwrap(),
            Outcome::Provisioned(..)
        ));
        let floors = floors(&[floor]).unwrap();
        let writer = acquire_writer(&engine, attach, &floors).unwrap();
        (engine, writer)
    }

    fn no_mount(_: (u64, u64)) -> Result<(), VolumeFault> {
        panic!("nothing holds the disk")
    }

    /// The copy as control has it after it sent `attach`.
    pub(super) fn attached_copy(
        work: PermanentWork,
        attach: VolumeDispatch,
        floor: VolumeEngineFloor,
    ) -> VolumeCopy {
        VolumeCopy {
            id: floor.copy_id,
            node: work.node(),
            reserved_bytes: 4096,
            engine_id: None,
            engine_generation: floor.generation,
            engine_consumer: attach.engine_consumer,
            provision_started: true,
            provisioned: true,
            ownership_uncertain: false,
            refusal: None,
            stale: false,
            answered_epoch: Some(floor.epoch),
            observed_bytes: Some(4096),
            observed_sequence: 2,
            epoch: floor.epoch,
            attachment: Some(
                serde_json::from_value(serde_json::json!({
                    "work": work, "attached":false, "firstDispatch":attach.operation_id,
                    "refusedWithoutHolder":false,"exposure":"path","held":false
                }))
                .unwrap(),
            ),
            dispatch: None,
            no_room: false,
        }
    }

    fn restarted_writer() -> (tempfile::TempDir, LocalVolumeDriver, WriterJob, Attachment) {
        use crate::storage_host::VolumeDriver;
        let (node, work, attach, mut floor) = fixture();
        let object = canaveral_domain::volume_object(
            work.object.collection.project().unwrap(),
            Uuid::from_u128(6),
        );
        floor.volume_id = volume_engine_id(object);
        let (directory, engine, writer) =
            attached_disk(attach_request(node, work, attach, floor).unwrap(), floor);
        drop(engine);
        let mut copy = attached_copy(work, attach, floor);
        copy.dispatch = Some(VolumeDispatch {
            restore: None,
            operation_id: 3,
            operation: VolumeOperation::Detach,
            proof_id: volume_detach_proof_id(object, &copy),
            ..attach
        });
        floor.answered_epoch = copy.answered_epoch;
        floor.attach_authorized = false;
        let mut driver = LocalVolumeDriver::new(
            directory.path().canonicalize().unwrap(),
            crate::storage_host::local::LIMITS,
        );
        driver.open(&[floor]).unwrap();
        (
            directory,
            driver,
            WriterJob {
                object,
                copy,
                floor,
            },
            writer,
        )
    }

    #[test]
    fn lost_handle_waits_for_exclusive_disk_and_runtime_stop_then_preserves_data() {
        use std::{fs::File, os::unix::fs::FileExt};
        let (_dir, driver, job, writer) = restarted_writer();
        let node = job.copy.node;
        let inherited = File::from(writer.disk().unwrap().try_clone_to_owned().unwrap());
        inherited.write_all_at(b"persist", 0).unwrap();
        inherited.sync_all().unwrap();
        let identity = writer.identity();
        drop(writer);
        // A loop mount retains the same locked file description.
        // It stays held while the old execution may still run, and while
        // anything has the disk after the unmount.
        assert!(
            driver
                .recover_service_writer(node, &job, || Err(VolumeFault::Busy), no_mount)
                .is_err()
        );
        assert_eq!(
            driver.recover_service_writer(node, &job, || Ok(()), |_| Ok(())),
            Err(VolumeFault::Busy)
        );
        drop(inherited);
        assert!(
            driver
                .recover_service_writer(node, &job, || Err(VolumeFault::Busy), no_mount)
                .is_err()
        );
        let target = Request {
            operation: nonzero(3).unwrap(),
            identity,
        };
        let engine = driver.engine.as_ref().unwrap();
        let floors = floors(&[job.floor]).unwrap();
        assert!(matches!(
            engine.observe(target, &floors).unwrap(),
            Outcome::Observed(Observation {
                state: VolumeState::AttachedUncertain,
                ..
            })
        ));
        driver
            .recover_service_writer(node, &job, || Ok(()), no_mount)
            .unwrap();
        // A lost reply repeats the exact resolution, without another handoff.
        driver
            .recover_service_writer(node, &job, || Ok(()), no_mount)
            .unwrap();
        let next = Request {
            operation: nonzero(4).unwrap(),
            identity: Identity {
                epoch: nonzero(3).unwrap(),
                ..identity
            },
        };
        let new_writer = acquire_writer(engine, next, &floors).unwrap();
        let file = File::from(new_writer.disk().unwrap().try_clone_to_owned().unwrap());
        let mut buf = [0; 7];
        file.read_exact_at(&mut buf, 0).unwrap();
        assert_eq!(&buf, b"persist");
        drop(file);
        drop(new_writer);
        assert!(
            driver
                .recover_service_writer(node, &job, || panic!("newer epoch"), no_mount)
                .is_err()
        );
    }

    #[test]
    fn a_restored_control_node_attaches_over_a_writer_it_does_not_know() {
        let (_dir, driver, job, writer) = restarted_writer();
        let engine = driver.engine.as_ref().unwrap();
        let floors = floors(&[job.floor]).unwrap();
        let next = Request {
            operation: nonzero(1 << 33).unwrap(),
            identity: Identity {
                epoch: nonzero(1 << 32).unwrap(),
                consumer: ConsumerId::try_from(Uuid::from_u128(77)).unwrap(),
                ..writer.identity()
            },
        };
        // The old writer may still run. Asking again later still works.
        for _ in 0..2 {
            assert!(matches!(
                acquire_writer(engine, next, &floors),
                Err(VolumeFault::Busy)
            ));
        }
        drop(writer);
        let writer = acquire_writer(engine, next, &floors).unwrap();
        assert_eq!(writer.identity(), next.identity);
    }

    #[test]
    fn a_disk_left_mounted_is_released_once_its_old_execution_is_gone() {
        use std::{cell::Cell, fs::File, os::unix::fs::MetadataExt};
        let (_dir, driver, job, writer) = restarted_writer();
        let node = job.copy.node;
        // The loop device of the earlier executor's mount.
        let loop_disk = File::from(writer.disk().unwrap().try_clone_to_owned().unwrap());
        drop(writer);
        let stat = loop_disk.metadata().unwrap();
        let gone = Cell::new(false);
        driver
            .recover_service_writer(
                node,
                &job,
                || {
                    gone.set(true);
                    Ok(())
                },
                |file| {
                    assert!(gone.get());
                    assert_eq!(file, (stat.dev(), stat.ino()));
                    drop(loop_disk);
                    Ok(())
                },
            )
            .unwrap();
    }

    #[test]
    fn lost_handle_needs_a_matching_acknowledged_path_and_stop_proof() {
        let (_dir, driver, job, writer) = restarted_writer();
        drop(writer);
        let node = job.copy.node;
        let blocked = |changed: WriterJob| {
            assert!(
                driver
                    .recover_service_writer(node, &changed, || panic!("invalid dispatch"), no_mount)
                    .is_err()
            );
        };
        let mut changed = job;
        changed.copy.dispatch.as_mut().unwrap().proof_id = None;
        blocked(changed);
        let mut changed = job;
        changed.copy.dispatch.as_mut().unwrap().proof_id = Some(Uuid::from_u128(55));
        blocked(changed);
        let mut changed = job;
        changed.copy.attachment.as_mut().unwrap().held = true;
        blocked(changed);
        let mut changed = job;
        changed.copy.stale = true;
        blocked(changed);
        let mut changed = job;
        changed.copy.answered_epoch = Some(1);
        changed.floor.answered_epoch = Some(1);
        blocked(changed);
        let mut changed = job;
        changed.floor.attach_authorized = true;
        blocked(changed);
        driver
            .recover_service_writer(node, &job, || Ok(()), no_mount)
            .unwrap();
    }

    #[test]
    fn restarted_writer_requires_the_exact_prior_detach_receipt() {
        let (_dir, driver, job, mut writer) = restarted_writer();
        let node = job.copy.node;
        let dispatch = job.copy.dispatch.unwrap();
        let (request, proof) = detach_request(
            node,
            dispatch.consumer.unwrap(),
            dispatch,
            job.floor,
            writer.identity(),
        )
        .unwrap();
        let engine = driver.engine.as_ref().unwrap();
        assert!(matches!(
            engine
                .detach(
                    request,
                    Some(&mut writer),
                    Some(proof),
                    &floors(&[job.floor]).unwrap()
                )
                .unwrap(),
            Outcome::Detached(_)
        ));
        driver
            .recover_service_writer(node, &job, || Ok(()), no_mount)
            .unwrap();
        let mut other = job;
        other.copy.dispatch.as_mut().unwrap().operation_id += 1;
        assert!(
            driver
                .recover_service_writer(node, &other, || Ok(()), no_mount)
                .is_err()
        );
    }

    #[test]
    fn a_replayed_attach_cannot_mint_a_second_writer_handle() {
        let (node, work, dispatch, floor) = fixture();
        let attach = attach_request(node, work, dispatch, floor).unwrap();
        let (_dir, engine, writer) = attached_disk(attach, floor);
        let floors = floors(&[floor]).unwrap();
        assert_eq!(writer.identity(), attach.identity);
        assert!(writer.disk().is_some());
        assert!(acquire_writer(&engine, attach, &floors).is_err());
        let next = Request {
            operation: attach.operation.checked_add(1).unwrap(),
            identity: Identity {
                epoch: attach.identity.epoch.checked_add(1).unwrap(),
                ..attach.identity
            },
        };
        assert!(acquire_writer(&engine, next, &floors).is_err());
    }
}
