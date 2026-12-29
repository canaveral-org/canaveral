use super::{
    acquire_writer, attach_request, committed_dispatch, detach_request,
    filesystem::{
        flush_or_hold, invalid, not_held, prepare_ext4, private_mount, volume_mounts, MOUNT_PREFIX,
    },
    grow_request,
};
use crate::storage_host::{
    local::{diverged, fault, floors, nonzero, LocalVolumeDriver},
    service::WriterJob,
    HostResult, ServiceVolumeAdmission, ServiceVolumeDriver, ServiceVolumeRuns, ServiceVolumeScan,
    ServiceVolumeSet, ServiceVolumeStep, StorageHost, VolumeFault,
};
use canaveral_container::{
    registry::RegistryProject, Execution, MemberName, Runtime, VerifiedTool, VolumeMount,
};
use canaveral_domain::{
    permanent_assignment, NodeActor, Object, PermanentWork, Store, VolumeCopy, VolumeEngineFloor,
    VolumeEvent, VolumeUsage,
};
use canaveral_volume::{linux, snapshot, Attachment, CopyFloor, Outcome, Refusal};
use rustix::{
    fs::{self, AtFlags, Mode, OFlags, StatxFlags},
    mount::{self, MountFlags, UnmountFlags},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd},
    path::{Path, PathBuf},
    process::Stdio,
};
use uuid::Uuid;

const GUEST_ID: u32 = 65534;

/// A private mount tree visible to containerd and the formatter pinned by
/// the executor's installation. The API daemon does not install this port.
pub struct ServiceMount {
    pub root: PathBuf,
    pub mkfs: VerifiedTool,
}

impl StorageHost<LocalVolumeDriver> {
    /// Drive one enrolled-host page. Keep the same runs with this runtime
    /// through launch, stop, and the final acknowledgement.
    pub async fn scan_local_service_volumes(
        &mut self,
        store: &impl Store,
        runs: &mut ServiceVolumeRuns<ServiceVolume>,
        admission: ServiceVolumeAdmission,
        mount: &ServiceMount,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeScan> {
        self.scan_service_volumes(store, runs, admission, mount, |work| unpin(runtime, work))
            .await
    }

    /// Only a complete, verified set can go to `replica_spec_with_volumes`.
    /// Keep the slots and runtime pins until confirmed destruction. Rebinding
    /// the same writer after a partial failure reuses its directory pin.
    pub async fn bind_service_volumes(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<ServiceVolume>,
        mount: &ServiceMount,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeStep<BTreeMap<Uuid, VolumeMount>>> {
        self.prepare_service_bindings(store, set, mount, |holder, member, path| {
            holder.bind(runtime, member, path)
        })
        .await
    }

    /// Ask the same runtime to discard unused directory pins. Its journal
    /// rejects a live or pending execution even with committed stop evidence.
    pub async fn release_service_volumes(
        &mut self,
        store: &impl Store,
        set: &mut ServiceVolumeSet<ServiceVolume>,
        runtime: &mut Runtime,
    ) -> HostResult<ServiceVolumeStep<()>> {
        self.release_service_bindings(store, set, |work| unpin(runtime, work))
            .await
    }
}

pub(crate) fn unpin(runtime: &mut Runtime, work: PermanentWork) -> Result<(), VolumeFault> {
    runtime
        .discard_unused_directory_bindings(execution(work)?)
        .map(|_| ())
        .map_err(diverged)
}

fn execution(work: PermanentWork) -> Result<Execution, VolumeFault> {
    let project = work
        .object
        .collection
        .project()
        .ok_or_else(|| diverged("missing service project"))?;
    Ok(Execution {
        organisation: project.organisation_id.try_into().map_err(diverged)?,
        workload: permanent_assignment(work.object, work.replica)
            .try_into()
            .map_err(diverged)?,
        generation: nonzero(work.generation())?,
        slot: work.replica,
        node_incarnation: nonzero(work.node().incarnation)?,
        permit: Uuid::from_u128(work.permit.id.into())
            .try_into()
            .map_err(diverged)?,
    })
}

impl ServiceVolumeDriver for LocalVolumeDriver {
    type Holder = ServiceVolume;
    type Mount = ServiceMount;

    fn acquire_writer(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<Self::Holder, VolumeFault> {
        self.attach_service_volume(node, work, object, copy, floor)
    }

    fn mount_writer(
        &self,
        holder: &mut Self::Holder,
        mount: &Self::Mount,
    ) -> Result<(), VolumeFault> {
        holder.mount(&mount.root, &mount.mkfs).map(|_| ())
    }

    fn verify_mount(&self, holder: &Self::Holder) -> Result<(), VolumeFault> {
        holder.mounted_path().map(|_| ()).map_err(io_fault)
    }

    /// The data file first, then the filesystem in it. A crash in between
    /// leaves a smaller filesystem, which the same operation or the next
    /// mount extends.
    fn grow_writer(
        &self,
        node: NodeActor,
        holder: &mut Self::Holder,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<u64, VolumeFault> {
        let dispatch = committed_dispatch(node, holder.work, holder.object, copy, floor)?;
        let (request, size) = grow_request(
            node,
            holder.work,
            dispatch,
            floor,
            holder.attachment.identity(),
        )?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        match engine
            .grow_attached(request, size, &mut holder.attachment, &floors(&[floor])?)
            .map_err(fault)?
        {
            Outcome::Grown(usage, _) if usage.logical == size => {}
            Outcome::Refused(Refusal::NoRoom) => return Err(VolumeFault::Full),
            other => return Err(diverged(other)),
        }
        holder.fill().map_err(io_fault)?;
        Ok(size)
    }

    fn release_writer(
        &self,
        node: NodeActor,
        holder: &mut Self::Holder,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<(), VolumeFault> {
        self.detach_service_volume(node, holder, copy, floor)
            .map(|_| ())
    }
}

/// An exclusive path attachment held by the service executor. The engine
/// journal retains the writer after a crash. A surviving loop mount retains
/// the locked file description and blocks release even with a stop proof.
pub struct ServiceVolume {
    object: Object,
    work: PermanentWork,
    attachment: Attachment,
    mount: Option<Mount>,
}

struct Mount {
    path: PathBuf,
    device: File,
    parent_mount: u64,
    mount_id: Option<u64>,
}

impl LocalVolumeDriver {
    /// Acquire a fresh writer for a committed path attachment. Replay
    /// after losing the handle holds the copy for stop and recovery.
    pub fn attach_service_volume(
        &self,
        node: NodeActor,
        work: PermanentWork,
        object: Object,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<ServiceVolume, VolumeFault> {
        let dispatch = committed_dispatch(node, work, object, copy, floor)?;
        let request = attach_request(node, work, dispatch, floor)?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let attachment = acquire_writer(engine, request, &floors(&[floor])?)?;
        Ok(ServiceVolume {
            object,
            work,
            attachment,
            mount: None,
        })
    }

    /// Make room for the writer in `job` when a mount that an earlier
    /// executor left still holds the disk lock. Only a control node restored
    /// from a backup attaches without a detach of that writer first. This
    /// proves nothing about its execution: while one still has the volume
    /// open, the lock stays held and so does the attach.
    pub(in crate::storage_host) fn release_left_writer(
        &self,
        work: PermanentWork,
        job: &WriterJob,
        mount: &ServiceMount,
    ) -> Result<(), VolumeFault> {
        let node = work.node();
        let dispatch = committed_dispatch(node, work, job.object, &job.copy, job.floor)?;
        let request = attach_request(node, work, dispatch, job.floor)?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let file = engine
            .data_file(request, &floors(&[job.floor])?)
            .map_err(fault)?;
        mount.release_left(file)
    }

    /// Release only after a committed stop proof, successful writeback and
    /// regular unmount. An unknown or busy mount keeps its writer.
    pub fn detach_service_volume(
        &self,
        node: NodeActor,
        volume: &mut ServiceVolume,
        copy: &VolumeCopy,
        floor: VolumeEngineFloor,
    ) -> Result<VolumeEvent, VolumeFault> {
        let dispatch = committed_dispatch(node, volume.work, volume.object, copy, floor)?;
        let engine = self.engine.as_ref().ok_or(VolumeFault::Closed)?;
        let (request, proof) = detach_request(
            node,
            volume.work,
            dispatch,
            floor,
            volume.attachment.identity(),
        )?;
        let floors = floors(&[floor])?;
        volume.unmount().map_err(io_fault)?;
        let handle = volume
            .attachment
            .disk()
            .is_some()
            .then_some(&mut volume.attachment);
        let outcome = engine
            .detach(request, handle, Some(proof), &floors)
            .map_err(fault)?;
        let id = request.identity;
        if outcome
            != Outcome::Detached(CopyFloor::live(id.volume, id.copy, id.generation, id.epoch))
        {
            return Err(diverged(outcome));
        }
        Ok(VolumeEvent::Detached {
            proof_id: dispatch.proof_id,
        })
    }
}

impl ServiceMount {
    pub(crate) fn checked_root(root: &Path) -> io::Result<u64> {
        if root.canonicalize()? != root || !root.is_absolute() {
            return Err(invalid("noncanonical volume mount root"));
        }
        let parent_mount = mount_id(&linux::open_mount_root(root).map_err(io::Error::other)?)?;
        let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
        if !private_mount(&mounts, parent_mount) {
            return Err(invalid("volume mount root needs private propagation"));
        }
        Ok(parent_mount)
    }

    /// Let writes to every volume mounted under `root` continue. An executor
    /// that ended during a snapshot left one paused, and the kernel keeps it
    /// that way: a service that writes to it hangs and cannot even be killed.
    /// So this comes before anything that waits for a service to end.
    pub(crate) fn resume_left(root: &Path) -> io::Result<()> {
        let parent_mount = Self::checked_root(root)?;
        let info = std::fs::read_to_string("/proc/self/mountinfo")?;
        for (id, name, _) in volume_mounts(&info, parent_mount) {
            // One that cannot be resumed must not keep the others paused.
            match Self::resume(&root.join(name), id) {
                Ok(false) => {}
                Ok(true) => {
                    tracing::warn!(%name, "resumed a volume that an earlier executor left paused");
                }
                Err(error) => tracing::error!(%name, %error, "could not resume a paused volume"),
            }
        }
        Ok(())
    }

    fn resume(path: &Path, id: u64) -> io::Result<bool> {
        let directory = open_directory(path)?;
        if mount_id(&directory)? != id {
            return Err(invalid("service volume mount identity changed"));
        }
        match linux::thaw(directory.as_fd()) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Unmount what an earlier executor left mounted for this data file. A
    /// process that still has it open here keeps the mount. One in another
    /// mount namespace keeps the disk lock, which the caller checks again.
    pub(crate) fn release_left(&self, file: (u64, u64)) -> Result<(), VolumeFault> {
        self.unmount_left(file).map_err(io_fault)
    }

    fn unmount_left(&self, file: (u64, u64)) -> io::Result<()> {
        let parent_mount = Self::checked_root(&self.root)?;
        let info = std::fs::read_to_string("/proc/self/mountinfo")?;
        for (id, name, device) in volume_mounts(&info, parent_mount) {
            let Some(device) = open_loop(device)? else {
                continue;
            };
            if linux::loop_backing(device.as_fd())? != file {
                continue;
            }
            let mount = Mount {
                path: self.root.join(name),
                device,
                parent_mount,
                mount_id: Some(id),
            };
            mount.unmount()?;
            tracing::info!("unmounted a service volume that an earlier executor left mounted");
        }
        Ok(())
    }
}

impl ServiceVolume {
    /// Mount in a private host-mount subtree visible to containerd. Keep the
    /// capability after an error so committed cleanup can release it.
    pub fn mount(&mut self, root: &Path, mkfs: &VerifiedTool) -> Result<VolumeEvent, VolumeFault> {
        if self.mount.is_none() {
            self.mount_new(root, mkfs).map_err(io_fault)?;
        }
        self.mounted_path().map_err(io_fault)?;
        Ok(VolumeEvent::Attached)
    }

    fn mount_new(&mut self, root: &Path, mkfs: &VerifiedTool) -> io::Result<()> {
        let parent_mount = ServiceMount::checked_root(root)?;

        let disk = File::from(
            self.attachment
                .disk()
                .ok_or_else(|| invalid("writer released"))?
                .try_clone_to_owned()?,
        );
        // A restored volume keeps the filesystem of the copy it came from.
        let copy = snapshot::origin(&disk).map_err(io::Error::other)?;
        let uuid = Uuid::from(copy.unwrap_or(self.attachment.identity().copy));
        prepare_ext4(&disk, uuid, || format_ext4(&disk, uuid, mkfs))?;
        let device = linux::loop_device(disk.as_fd())?;
        let target = tempfile::Builder::new()
            .prefix(MOUNT_PREFIX)
            .tempdir_in(root)?;
        mount::mount(
            format!("/proc/self/fd/{}", device.as_raw_fd()),
            target.path(),
            "ext4",
            MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
            None,
        )?;
        // Never let TempDir recursively clean a mounted filesystem.
        self.mount = Some(Mount {
            path: target.keep(),
            device,
            parent_mount,
            mount_id: None,
        });
        let mount = self.mount.as_mut().expect("installed mount");
        let directory = mount.open_exact()?;
        mount.mount_id = Some(mount_id(&directory)?);
        // A volume that grew while no service used it. Its data is all there
        // at the old size, so a failure here must not stop the service.
        if let Err(error) = self.fill() {
            tracing::warn!(kind = ?error.kind(), "could not grow the filesystem of a service volume");
        }
        let file = fs::fstat(&disk)?;
        if file.st_blocks * 512 < file.st_size {
            tracing::warn!(
                volume = %self.object.id,
                "this node's disk has no room to reserve a whole volume, so writes in it can fail when the disk is full"
            );
        }
        Ok(())
    }

    /// What the mounted filesystem says about its space.
    pub(crate) fn usage(&self) -> io::Result<VolumeUsage> {
        self.mounted_path()?;
        let mount = self.mount.as_ref().expect("checked mount");
        let space = fs::fstatvfs(mount.open_exact()?)?;
        let bytes = |blocks: u64| blocks.saturating_mul(space.f_frsize);
        Ok(VolumeUsage {
            total_bytes: bytes(space.f_blocks),
            used_bytes: bytes(space.f_blocks.saturating_sub(space.f_bfree)),
            available_bytes: bytes(space.f_bavail),
        })
    }

    /// Make the filesystem as large as the data file.
    fn fill(&self) -> io::Result<()> {
        let mount = self
            .mount
            .as_ref()
            .ok_or_else(|| invalid("volume is not mounted"))?;
        let disk = self
            .attachment
            .disk()
            .ok_or_else(|| invalid("writer released"))?;
        let bytes = u64::try_from(fs::fstat(disk)?.st_size).map_err(io::Error::other)?;
        linux::grow_ext4(mount.device.as_fd(), mount.open_exact()?.as_fd(), bytes)
    }

    pub(crate) fn mounted_path(&self) -> io::Result<&Path> {
        let mount = self
            .mount
            .as_ref()
            .ok_or_else(|| invalid("volume is not mounted"))?;
        if mount.mount_id.is_none() {
            return Err(invalid("volume mount is held"));
        }
        not_held(&mount.path)?;
        mount.open_exact()?;
        Ok(&mount.path)
    }

    /// Bind the mounted writer to the same service permit in containerd.
    pub fn bind(
        &self,
        runtime: &mut Runtime,
        member: &MemberName,
        destination: &str,
    ) -> Result<VolumeMount, VolumeFault> {
        let project = self
            .work
            .object
            .collection
            .project()
            .ok_or_else(|| diverged("missing service project"))?;
        let project = RegistryProject {
            organisation: project.organisation_id.try_into().map_err(diverged)?,
            project: project.project_id.try_into().map_err(diverged)?,
        };
        runtime
            .bind_service_directory(
                project,
                execution(self.work)?,
                member,
                destination,
                self.mounted_path().map_err(io_fault)?,
                self.object.id,
            )
            .map_err(diverged)
    }

    pub(crate) fn mounted_at(&self) -> Option<MountedAt> {
        let mount = self.mount.as_ref()?;
        Some(MountedAt {
            path: mount.path.clone(),
            id: mount.mount_id?,
            device: fs::fstat(&mount.device).ok()?.st_rdev,
        })
    }

    /// Flush and unmount a writer that control no longer knows. Dropping it
    /// afterwards gives up the disk lock.
    pub(in crate::storage_host) fn let_go(&mut self) -> Result<(), VolumeFault> {
        self.unmount().map_err(io_fault)
    }

    fn unmount(&mut self) -> io::Result<()> {
        let Some(mount) = self.mount.as_ref() else {
            return Ok(());
        };
        mount.unmount()?;
        self.mount = None;
        Ok(())
    }
}

/// Unmount a service volume of a host whose containers have all ended.
pub fn release_mount(path: &Path) -> io::Result<()> {
    unmount_flushed(path, open_directory(path)?)
}

fn unmount_flushed(path: &Path, directory: File) -> io::Result<()> {
    flush_or_hold(path, || Ok(fs::syncfs(&directory)?))?;
    drop(directory);
    mount::unmount(path, UnmountFlags::empty())?;
    if let Err(error) = std::fs::remove_dir(path) {
        tracing::warn!(kind = ?error.kind(), "could not remove empty service volume mountpoint");
    }
    Ok(())
}

impl Mount {
    /// Flush, then a regular unmount. The loop device goes with this value's
    /// own handle on it.
    fn unmount(&self) -> io::Result<()> {
        let directory = self.open_exact()?;
        unmount_flushed(&self.path, directory)
    }

    fn open_exact(&self) -> io::Result<File> {
        let directory = open_directory(&self.path)?;
        let id = mount_id(&directory)?;
        let actual = fs::fstat(&directory)?;
        let expected = fs::fstat(&self.device)?;
        if id == self.parent_mount
            || self.mount_id.is_some_and(|previous| previous != id)
            || actual.st_dev != expected.st_rdev
            || actual.st_uid != GUEST_ID
        {
            return Err(invalid("service volume mount identity changed"));
        }
        Ok(directory)
    }
}

/// Names a mounted volume without holding it back from being unmounted.
pub(crate) struct MountedAt {
    path: PathBuf,
    id: u64,
    device: u64,
}

impl MountedAt {
    pub(crate) fn open(&self) -> io::Result<File> {
        let directory = open_directory(&self.path)?;
        if mount_id(&directory)? != self.id || fs::fstat(&directory)?.st_dev != self.device {
            return Err(invalid("service volume mount identity changed"));
        }
        Ok(directory)
    }
}

/// Open the loop device with these numbers. `None` for another kind of device.
fn open_loop(numbers: &str) -> io::Result<Option<File>> {
    let link = std::fs::read_link(Path::new("/sys/dev/block").join(numbers))?;
    let Some(name) = link
        .file_name()
        .filter(|name| name.as_encoded_bytes().starts_with(b"loop"))
    else {
        return Ok(None);
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(Some(
        fs::open(Path::new("/dev").join(name), flags, Mode::empty())?.into(),
    ))
}

fn open_directory(path: &Path) -> io::Result<File> {
    Ok(fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?
    .into())
}

fn mount_id(file: &File) -> io::Result<u64> {
    let stat = fs::statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if stat.stx_mask & StatxFlags::MNT_ID.bits() == 0 || stat.stx_mnt_id == 0 {
        return Err(invalid("mount identity unavailable"));
    }
    Ok(stat.stx_mnt_id)
}

fn format_ext4(disk: &File, uuid: Uuid, mkfs: &VerifiedTool) -> io::Result<()> {
    // Stdin keeps the original locked description open in the formatter,
    // including if the supervising process dies during initialization.
    let status = mkfs
        .command()
        .map_err(io::Error::other)?
        .env_clear()
        // The verified executable can be mke2fs itself. Its default is
        // independent of the mkfs.ext4 symlink used to find it.
        .args(["-t", "ext4", "-O", "extent"])
        .args(["-F", "-q", "-m", "0", "-U"])
        .arg(uuid.to_string())
        .args(["-E", "nodiscard,lazy_journal_init=0,root_owner=65534:65534"])
        .arg("/proc/self/fd/0")
        .stdin(Stdio::from(disk.try_clone()?))
        .stdout(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "could not initialize service volume filesystem",
        ));
    }
    Ok(())
}

fn io_fault(error: io::Error) -> VolumeFault {
    VolumeFault::Engine(error.to_string())
}

/// Needs root, loop devices, `mke2fs` and a mount namespace of its own.
#[cfg(all(test, feature = "native-host-fixture"))]
mod native {
    use super::{attach_request, format_ext4, io_fault, ServiceMount, ServiceVolume};
    use crate::storage_host::{
        local::{
            service::tests::{attach_in, attached_copy, fixture},
            LocalVolumeDriver, LIMITS,
        },
        service::{Pauses, WriterJob},
        VolumeDriver, VolumeFault,
    };
    use canaveral_container::VerifiedTool;
    use canaveral_domain::{
        volume_consumer_id, volume_engine_id, volume_object, PermanentWork, ReportPermit,
        VolumeCopy, VolumeDispatch,
    };
    use canaveral_volume::{
        linux,
        snapshot::{Freeze, SnapshotId, Snapshots},
        Exposure, Floors, Identity, Limits, LocalVolumes, Outcome, Refusal, Request,
    };
    use ring::digest::{digest, SHA256};
    use rustix::{
        fs::{self, FallocateFlags},
        mount::{self, UnmountFlags},
    };
    use std::{
        fs::File,
        io::{self, ErrorKind, Write},
        num::NonZeroU64,
        os::{
            fd::AsFd,
            unix::fs::{MetadataExt, PermissionsExt},
        },
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::Duration,
    };
    use uuid::Uuid;

    const MIB: u64 = 1 << 20;

    fn mkfs() -> VerifiedTool {
        let path = Path::new("/usr/sbin/mke2fs").canonicalize().unwrap();
        let hash = digest(&SHA256, &std::fs::read(&path).unwrap());
        let hash = hash.as_ref().iter().map(|byte| format!("{byte:02x}"));
        VerifiedTool::new(path, hash.collect()).unwrap()
    }

    /// Private roots for the disks and for their mounts.
    fn roots() -> (tempfile::TempDir, [PathBuf; 2]) {
        let home = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
        let path = home.path().canonicalize().unwrap();
        let roots = ["disks", "mounts"].map(|name| path.join(name));
        for root in &roots {
            std::fs::create_dir(root).unwrap();
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        (home, roots)
    }

    fn numbers(volume: &ServiceVolume) -> (u64, u64) {
        let disk = volume.attachment.disk().unwrap();
        let file = File::from(disk.try_clone_to_owned().unwrap());
        file.metadata()
            .map(|file| (file.dev(), file.ino()))
            .unwrap()
    }

    /// Control was restored from a backup twice, so it attaches each time
    /// without a detach of the writer before.
    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_restored_control_node_takes_over_a_volume_that_is_still_mounted() {
        let (_home, [disks, root]) = roots();
        let mount = ServiceMount { root, mkfs: mkfs() };
        let (node, work, attach, mut floor) = fixture();
        let object = volume_object(
            work.object.collection.project().unwrap(),
            Uuid::from_u128(6),
        );
        floor.volume_id = volume_engine_id(object);
        let request = attach_request(node, work, attach, floor).unwrap();
        let (engine, attachment) = attach_in(&disks, request, floor, 64 * MIB);
        drop(engine);
        let mut volume = ServiceVolume {
            object: work.object,
            work,
            attachment,
            mount: None,
        };
        volume.mount(&mount.root, &mount.mkfs).unwrap();
        let left = volume.mounted_path().unwrap().to_owned();
        std::fs::write(left.join("data"), "written after the backup").unwrap();
        // A process of the old execution, which the new writer must wait for.
        let open = File::open(left.join("data")).unwrap();
        // The executor restarts: its handle is gone and the mount is not.
        drop(volume);

        let mut driver = LocalVolumeDriver::new(disks, LIMITS);
        driver.open(&[floor]).unwrap();
        let mut later = |margin: u64| {
            let work = PermanentWork {
                permit: ReportPermit {
                    id: work.permit.id + margin,
                    generation: work.permit.generation + margin,
                    ..work.permit
                },
                ..work
            };
            floor.epoch += margin;
            let attach = VolumeDispatch {
                engine_consumer: volume_consumer_id(work),
                operation_id: attach.operation_id + margin,
                epoch: floor.epoch,
                consumer: Some(work),
                ..attach
            };
            let copy = VolumeCopy {
                dispatch: Some(attach),
                ..attached_copy(work, attach, floor)
            };
            (
                work,
                WriterJob {
                    object,
                    copy,
                    floor,
                },
            )
        };
        let (work, job) = later(1 << 32);
        let acquire = |work, job: &WriterJob| {
            driver.attach_service_volume(node, work, object, &job.copy, job.floor)
        };
        assert!(matches!(acquire(work, &job), Err(VolumeFault::Busy)));
        assert!(driver.release_left_writer(work, &job, &mount).is_err());
        assert!(matches!(acquire(work, &job), Err(VolumeFault::Busy)));
        drop(open);
        driver.release_left_writer(work, &job, &mount).unwrap();
        assert!(!left.exists());

        // The kernel lets go of the loop device a moment later.
        let soon = |work, job: &WriterJob| {
            for _ in 0..100 {
                match acquire(work, job) {
                    Err(VolumeFault::Busy) => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    other => return other.unwrap(),
                }
            }
            panic!("the disk stays locked")
        };
        let read = |volume: &ServiceVolume| {
            std::fs::read_to_string(volume.mounted_path().unwrap().join("data")).unwrap()
        };
        let mut volume = soon(work, &job);
        volume.mount(&mount.root, &mount.mkfs).unwrap();
        assert_eq!(read(&volume), "written after the backup");

        // This time the executor kept its handle and lets go of it itself.
        let (work, job) = later(2 << 32);
        assert!(matches!(acquire(work, &job), Err(VolumeFault::Busy)));
        volume.let_go().unwrap();
        drop(volume);
        let mut volume = soon(work, &job);
        volume.mount(&mount.root, &mount.mkfs).unwrap();
        assert_eq!(read(&volume), "written after the backup");
        volume.let_go().unwrap();
    }

    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_volume_left_paused_by_a_lost_executor_takes_writes_again() {
        let (_home, [disks, root]) = roots();
        let (node, work, dispatch, floor) = fixture();
        let attach = attach_request(node, work, dispatch, floor).unwrap();
        let (_engine, attachment) = attach_in(&disks, attach, floor, 64 * MIB);
        let mut volume = ServiceVolume {
            object: work.object,
            work,
            attachment,
            mount: None,
        };
        volume.mount(&root, &mkfs()).unwrap();
        let (path, disk) = (volume.mounted_path().unwrap().to_owned(), numbers(&volume));
        let directory = File::open(&path).unwrap();
        linux::freeze(directory.as_fd()).unwrap();
        drop(volume);

        let (written, is_written) = std::sync::mpsc::channel();
        let file = path.join("data");
        std::thread::spawn(move || {
            std::fs::write(file, b"waited").unwrap();
            written.send(()).unwrap();
        });
        let wait = |millis| is_written.recv_timeout(Duration::from_millis(millis));
        assert!(wait(300).is_err(), "the volume was not paused");
        ServiceMount::resume_left(&root).unwrap();
        let resumed = wait(10_000);
        if resumed.is_err() {
            // A paused filesystem would keep this process from ending.
            linux::thaw(directory.as_fd()).unwrap();
        }
        resumed.unwrap();
        // Nothing is paused at most starts.
        ServiceMount::resume_left(&root).unwrap();
        drop(directory);
        let left = ServiceMount { root, mkfs: mkfs() };
        left.release_left(disk).unwrap();
        assert!(!path.exists());
    }

    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_service_that_has_to_stop_ends_the_pause_of_its_volume() {
        let (_home, [disks, root]) = roots();
        let (node, work, dispatch, floor) = fixture();
        let attach = attach_request(node, work, dispatch, floor).unwrap();
        let (_engine, attachment) = attach_in(&disks, attach, floor, 64 * MIB);
        let mut volume = ServiceVolume {
            object: work.object,
            work,
            attachment,
            mount: None,
        };
        volume.mount(&root, &mkfs()).unwrap();
        let path = volume.mounted_path().unwrap().to_owned();
        let stop = Arc::<AtomicBool>::default();
        let mut pauses = Pauses::default();
        let start =
            |pauses: &mut Pauses, work| pauses.start(work, volume.mounted_at().unwrap(), &stop);
        let pause = start(&mut pauses, work).unwrap();
        // It can be paused and resumed as often as needed.
        for _ in 0..2 {
            pause.flush().unwrap();
            pause.freeze().unwrap();
            pause.thaw().unwrap();
        }
        pause.freeze().unwrap();
        let (written, is_written) = std::sync::mpsc::channel();
        let file = path.join("data");
        std::thread::spawn(move || {
            std::fs::write(file, b"waited").unwrap();
            written.send(()).unwrap();
        });
        let wait = |millis| is_written.recv_timeout(Duration::from_millis(millis));
        assert!(wait(300).is_err(), "the volume was not paused");
        pauses.ending(work).unwrap().end();
        wait(10_000).unwrap();
        // The snapshot learns that the writes went on without it, and it
        // does not pause this service again.
        assert!(stop.load(Ordering::Relaxed));
        assert!(pause.thaw().is_err());
        assert!(pause.freeze().is_err());
        // Nor does one that starts again, while the service writes its last.
        assert!(start(&mut pauses, work).is_none());
        let mut next = work;
        next.permit.id += 1;
        assert!(start(&mut pauses, next).is_some());
        pauses.keep(|_| false);
        assert!(start(&mut pauses, work).is_some());
        drop(pause);
        // Nothing of it keeps the volume mounted.
        volume.unmount().unwrap();
        assert!(!path.exists());
    }

    /// Nothing writes to the volume, so there is nothing to hold back.
    struct Unmounted;

    impl Freeze for Unmounted {
        fn flush(&self) -> io::Result<()> {
            Ok(())
        }
        fn freeze(&self) -> io::Result<()> {
            Ok(())
        }
        fn thaw(&self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_restored_volume_is_mounted_beside_the_one_it_came_from() {
        let (_home, [disks, root]) = roots();
        let (node, work, dispatch, floor) = fixture();
        let attach = attach_request(node, work, dispatch, floor).unwrap();
        let (engine, attachment) = attach_in(&disks, attach, floor, 64 * MIB);
        let service = |attachment| ServiceVolume {
            object: work.object,
            work,
            attachment,
            mount: None,
        };
        let mut first = service(attachment);
        first.mount(&root, &mkfs()).unwrap();
        std::fs::write(first.mounted_path().unwrap().join("data"), b"kept").unwrap();
        first.unmount().unwrap();

        let no_floors = Floors::unplaced();
        let limits = Limits {
            max_volumes: 2,
            max_receipts: 16,
            max_logical_bytes: 64 * MIB,
        };
        let snapshots = Snapshots::open(&disks, limits).unwrap();
        let id = SnapshotId::try_from(Uuid::from_u128(20)).unwrap();
        let source = engine.snapshot_source(attach.identity, &no_floors).unwrap();
        let (minute, run) = (Duration::from_secs(60), AtomicBool::new(false));
        snapshots
            .create(id, &source, 1, Some(&Unmounted), minute, &run)
            .unwrap();

        let request = |operation, epoch| Request {
            operation: NonZeroU64::new(operation).unwrap(),
            identity: Identity {
                volume: Uuid::from_u128(16).try_into().unwrap(),
                copy: Uuid::from_u128(17).try_into().unwrap(),
                epoch: NonZeroU64::new(epoch).unwrap(),
                ..attach.identity
            },
        };
        let made = engine.provision(request(50, 1), 64 * MIB, &no_floors);
        assert!(matches!(made, Ok(Outcome::Provisioned(..))), "{made:?}");
        let target = engine.restore_target(request(50, 1).identity, &no_floors);
        snapshots.restore(id, &target.unwrap(), &run).unwrap();
        let writer = engine
            .attach(request(51, 2), Exposure::Path, &no_floors)
            .unwrap();
        let mut restored = service(writer.attachment.unwrap());

        // Both filesystems have the same identity.
        first.mount(&root, &mkfs()).unwrap();
        restored.mount(&root, &mkfs()).unwrap();
        let data = |volume: &ServiceVolume| volume.mounted_path().unwrap().join("data");
        std::fs::write(data(&first), b"later").unwrap();
        assert_eq!(std::fs::read(data(&restored)).unwrap(), b"kept");
        for mut volume in [first, restored] {
            volume.unmount().unwrap();
        }
    }

    /// A 24 MiB volume on a 40 MiB disk of its own.
    struct SmallDisk {
        home: tempfile::TempDir,
        engine: LocalVolumes,
        volume: ServiceVolume,
    }

    impl SmallDisk {
        fn new() -> Self {
            let home = tempfile::tempdir_in(std::env::var_os("HOME").unwrap()).unwrap();
            let image = home.path().join("image");
            File::create_new(&image).unwrap().set_len(40 * MIB).unwrap();
            format_ext4(
                &File::options().read(true).write(true).open(&image).unwrap(),
                Uuid::new_v4(),
                &mkfs(),
            )
            .unwrap();
            let disks = home.path().join("disks");
            std::fs::create_dir(&disks).unwrap();
            let mounted = std::process::Command::new("mount")
                .args(["-o", "loop"])
                .args([&image, &disks])
                .status();
            assert!(mounted.unwrap().success());
            // The formatter gives the root of a filesystem to the guest.
            std::os::unix::fs::chown(&disks, Some(0), Some(0)).unwrap();
            for name in ["disks/volumes", "disks/more", "mounts"] {
                let directory = home.path().join(name);
                std::fs::create_dir(&directory).unwrap();
                let private = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(directory, private).unwrap();
            }
            let (node, work, dispatch, floor) = fixture();
            let attach = attach_request(node, work, dispatch, floor).unwrap();
            let engine_root = disks.join("volumes").canonicalize().unwrap();
            let (engine, attachment) = attach_in(&engine_root, attach, floor, 24 * MIB);
            let volume = ServiceVolume {
                object: work.object,
                work,
                attachment,
                mount: None,
            };
            Self {
                home,
                engine,
                volume,
            }
        }

        fn data(&self) -> File {
            let disk = self.volume.attachment.disk().unwrap();
            disk.try_clone_to_owned().unwrap().into()
        }

        fn mount(&mut self) -> PathBuf {
            let root = self.home.path().join("mounts").canonicalize().unwrap();
            self.volume.mount(&root, &mkfs()).unwrap();
            self.volume.mounted_path().unwrap().to_owned()
        }

        fn free(&self) -> u64 {
            let space = fs::statvfs(self.home.path().join("disks")).unwrap();
            space.f_bavail * space.f_frsize
        }

        /// Something else on the node takes the disk, except for `left`.
        fn fill(&self, left: u64) {
            let other = self.home.path().join("disks/other");
            let mut other = File::options()
                .append(true)
                .create(true)
                .open(other)
                .unwrap();
            while self.free() > left {
                let bytes = (self.free() - left).min(MIB);
                match other.write_all(&vec![1; bytes as usize]) {
                    Ok(()) => other.sync_data().unwrap(),
                    Err(error) => {
                        assert_eq!(error.kind(), ErrorKind::StorageFull);
                        break;
                    }
                }
            }
        }

        fn close(self) {
            let disks = self.home.path().join("disks");
            drop((self.volume, self.engine));
            // The kernel lets go of the volume's loop device a moment later.
            mount::unmount(disks, UnmountFlags::DETACH).unwrap();
        }
    }

    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_volume_keeps_its_space_when_the_disk_of_its_node_is_full() {
        let mut disk = SmallDisk::new();
        let mounted = disk.mount();
        let more = disk.home.path().join("disks/more").canonicalize().unwrap();
        let limits = Limits {
            max_volumes: 1,
            max_receipts: 16,
            max_logical_bytes: 24 * MIB,
        };
        let none = Floors::unplaced();
        let engine = LocalVolumes::open(&more, limits, &none).unwrap();
        let request = |step: u64| Request {
            operation: NonZeroU64::new(step).unwrap(),
            identity: Identity {
                epoch: NonZeroU64::new(step).unwrap(),
                ..disk.volume.attachment.identity()
            },
        };

        // Another volume does not fit. That holds up nothing else.
        let refused = engine.provision(request(1), 24 * MIB, &none).unwrap();
        assert_eq!(refused, Outcome::Refused(Refusal::NoRoom));
        let made = engine.provision(request(2), 6 * MIB, &none).unwrap();
        assert!(matches!(made, Outcome::Provisioned(..)), "{made:?}");
        // Make it one from before space was reserved, on a disk with less room
        // than it misses. It is attached and leaves that room to the others.
        let data = std::fs::read_dir(&more)
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| entry.metadata().unwrap().len() == 6 * MIB)
            .unwrap();
        let data = File::options().write(true).open(data.path()).unwrap();
        let holes = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
        fs::fallocate(&data, holes, 0, 6 * MIB).unwrap();
        data.sync_all().unwrap();
        disk.fill(4 * MIB);
        let before = disk.free();
        let attached = engine.attach(request(3), Exposure::Path, &none).unwrap();
        assert!(attached.attachment.is_some(), "{:?}", attached.outcome);
        assert!(disk.free() + MIB > before, "{} of {before}", disk.free());
        drop((attached, data, engine));
        disk.fill(0);

        // The volume itself still takes all it promised, and then says so.
        let mut bulk = File::create_new(mounted.join("bulk")).unwrap();
        let mut written = 0;
        let error = loop {
            match bulk.write_all(&[7; MIB as usize]) {
                Ok(()) => written += MIB,
                Err(error) => break error,
            }
        };
        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert!(written >= 16 * MIB, "{written}");
        bulk.sync_all().unwrap();
        assert!(disk.volume.usage().unwrap().nearly_full());
        drop(bulk);
        std::fs::remove_file(mounted.join("bulk")).unwrap();
        assert!(!disk.volume.usage().unwrap().nearly_full());
        std::fs::write(mounted.join("after"), [7; 4096]).unwrap();
        disk.volume.unmount().unwrap();
        disk.close();
    }

    #[test]
    #[ignore = "requires root and a private mount namespace"]
    fn a_volume_that_lost_writes_stays_mounted_for_every_executor() {
        // Whether the executor that wrote or a new one meets the full disk.
        for restarted in [false, true] {
            let mut small = SmallDisk::new();
            // A volume from before space was reserved, on a disk that then
            // filled up.
            let holes = FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE;
            fs::fallocate(small.data(), holes, 0, 24 * MIB).unwrap();
            let path = small.mount();
            small.fill(2 * MIB);
            let disk = small.data().metadata().unwrap();
            let disk = (disk.dev(), disk.ino());
            std::fs::write(path.join("data"), vec![7; 16 * MIB as usize]).unwrap();

            let root = path.parent().unwrap().to_owned();
            let left = ServiceMount { root, mkfs: mkfs() };
            let SmallDisk {
                home,
                engine,
                mut volume,
            } = small;
            let held = if restarted {
                drop(volume);
                left.release_left(disk).unwrap_err()
            } else {
                let first = io_fault(volume.unmount().unwrap_err());
                assert_eq!(io_fault(volume.unmount().unwrap_err()), first);
                assert_eq!(io_fault(volume.mounted_path().unwrap_err()), first);
                drop(volume);
                first
            };
            // Each later executor finds the same mount and must not flush it.
            for _ in 0..2 {
                assert_eq!(left.release_left(disk), Err(held.clone()));
                assert!(path.join("data").exists());
            }
            let VolumeFault::Engine(message) = held else {
                panic!("{held:?}")
            };
            std::fs::remove_file(message.rsplit_once("delete ").unwrap().1).unwrap();
            left.release_left(disk).unwrap();
            assert!(!path.exists());
            drop(engine);
            // The kernel lets go of the volume's loop device a moment later.
            mount::unmount(home.path().join("disks"), UnmountFlags::DETACH).unwrap();
        }
    }
}
