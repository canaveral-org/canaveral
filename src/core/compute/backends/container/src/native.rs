mod disk;
use disk::Disk;
pub use disk::ImageDiskBudget;
mod cgroup;
mod images;
use crate::attached_volumes::DirectoryBindings;
use crate::attached_volumes::DirectoryMount;
use crate::oci;
use crate::registry::local::{self, Checks, Importer};
use crate::registry::unused;
use crate::registry::{Archive, LocalImage, PulledImage, RegistryProject, ResolvedImage};
use canaveral_domain_container::ProjectImage;
use cgroup::Cgroups;
pub use cgroup::{CgroupBudget, ExitCutoffs};
pub(crate) mod keeper;
mod launcher;
pub use launcher::LAUNCHER;
mod output;
pub use output::OutputReader;
mod rpc;
mod stop_watchdog;
mod wire;
pub use stop_watchdog::StopWatchdog;

use crate::runtime::{
    Engine, EngineMember, ExclusionInventory, NamespaceOwnership, PrepareImages, Probe,
    PruneResult, Target, UnusedImages, retain_member_exit, without_task,
};
use crate::{
    AttachedNetwork, AuthorityFloors, ContainerSpec, Effect, Error, Id, MemberName, PruneFailure,
    Runtime, spec,
};
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Seek, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use wire as w;

const ROOT: &str = "canaveral.journal";
const OWNER: &str = oci::OWNER;
const STAMP: &str = "canaveral.operation";
const PHASE: &str = "canaveral.phase";
const NETWORK: &str = "canaveral.network";
const SNAPSHOT_GC_ROOT: &str = "containerd.io/gc.root";
const SNAPSHOTTER: &str = "overlayfs";
const RUNTIME: &str = "io.containerd.runc.v2";

/// Device, inode, length and time of the last change.
type FileStamp = (u64, u64, u64, i64, i64);

/// A binary pinned by a trusted installation receipt.
pub struct VerifiedTool {
    path: PathBuf,
    sha256: String,
}

impl VerifiedTool {
    pub fn new(path: PathBuf, sha256: String) -> Result<Self, Error> {
        let tool = Self { path, sha256 };
        tool.verify()?;
        Ok(tool)
    }

    /// Build a command after rechecking the installation receipt.
    pub fn command(&self) -> Result<std::process::Command, Error> {
        self.verify()?;
        Ok(std::process::Command::new(&self.path))
    }

    fn verify(&self) -> Result<(), Error> {
        self.verify_file()?;
        let mut hash = Sha256::new();
        io::copy(&mut File::open(&self.path)?, &mut hash)?;
        if format!("{:x}", hash.finalize()) != self.sha256 {
            return Err(Error::EngineUnavailable);
        }
        Ok(())
    }

    /// Checks everything but the content, and says which file that was. A
    /// change of the content also changes this.
    fn verify_file(&self) -> Result<FileStamp, Error> {
        if !spec::valid_hash(&self.sha256) || self.path.canonicalize()? != self.path {
            return Err(Error::PrivateDirectory);
        }
        let file = std::fs::symlink_metadata(&self.path)?;
        if !file.is_file()
            || file.uid() != 0
            || file.mode() & 0o022 != 0
            || file.mode() & 0o100 == 0
            || self.path.ancestors().skip(1).any(|ancestor| {
                std::fs::symlink_metadata(ancestor).map_or(true, |dir| {
                    !dir.is_dir() || dir.uid() != 0 || dir.mode() & 0o022 != 0
                })
            })
        {
            return Err(Error::PrivateDirectory);
        }
        // A later mount can forbid it, which changes nothing about the file.
        crate::can_run(&self.path)?;
        Ok((
            file.dev(),
            file.ino(),
            file.len(),
            file.ctime(),
            file.ctime_nsec(),
        ))
    }

    fn path_string(&self) -> Result<String, Error> {
        self.path
            .to_str()
            .map(str::to_owned)
            .ok_or(Error::PrivateDirectory)
    }
}

pub struct ContainerdConfig {
    pub organisation: Id,
    pub supervisor_key: Option<[u8; 32]>,
    pub cgroups: CgroupBudget,
    pub image_disk: ImageDiskBudget,
    pub socket: PathBuf,
    pub version: String,
    pub ctr: VerifiedTool,
    pub shim: VerifiedTool,
    pub runc: VerifiedTool,
    /// The system calls that a plugin asks for. The runtime gives only those
    /// that [`may_give`] allows.
    pub system_calls: fn(&canaveral_domain_container::PluginName) -> &'static [&'static str],
}

pub use oci::may_give;

/// A synchronous controller for a separately supervised, private containerd.
pub type Containerd = Runtime;

struct Native {
    shared: Arc<Shared>,
    directories: DirectoryBindings,
    executor: tokio::runtime::Runtime,
    exit_watches: Mutex<BTreeMap<String, rpc::ExitWatch>>,
    output: Arc<OnceLock<output::Collector>>,
    capture_unavailable: fn(crate::Execution),
}

/// What the controller and its image preparer share: the verified engine
/// configuration, cgroups and image disk of one containerd.
struct Shared {
    config: ContainerdConfig,
    cgroups: Cgroups,
    disk: Disk,
    uid: u32,
    checks: Checks,
}

impl std::ops::Deref for Native {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.shared
    }
}

impl Runtime {
    pub fn open(
        path: &Path,
        config: ContainerdConfig,
        floors: &AuthorityFloors,
    ) -> Result<Self, Error> {
        Self::open_with_output(path, config, floors, |_| {}).map(|(runtime, _)| runtime)
    }

    /// Reads what this runtime's replicas use, without the runtime.
    /// `parent` is the group that `ContainerdConfig::cgroups` named.
    pub fn usage_reader(&self, parent: PathBuf) -> crate::UsageReader {
        crate::UsageReader::new(parent, self.root())
    }

    pub fn open_with_output(
        path: &Path,
        config: ContainerdConfig,
        floors: &AuthorityFloors,
        capture_unavailable: fn(crate::Execution),
    ) -> Result<(Self, OutputReader), Error> {
        Self::open_monitored(path, config, floors, capture_unavailable)
            .map(|(runtime, output, _)| (runtime, output))
    }

    pub fn open_monitored(
        path: &Path,
        config: ContainerdConfig,
        floors: &AuthorityFloors,
        capture_unavailable: fn(crate::Execution),
    ) -> Result<(Self, OutputReader, ContainerdHealth), Error> {
        let uid = rustix::process::geteuid().as_raw();
        verify_socket(&config.socket, uid)?;
        config.ctr.verify()?;
        config.shim.verify()?;
        config.runc.verify()?;
        let executor = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let disk = Disk::open(&config.image_disk, path)?;
        let cgroups = Cgroups::open(&config.cgroups)?;
        let config_key = config.supervisor_key;
        let output = Arc::new(OnceLock::new());
        let native = Native {
            directories: DirectoryBindings::new(),
            shared: Arc::new(Shared {
                config,
                cgroups,
                disk,
                uid,
                checks: Checks::default(),
            }),
            executor,
            exit_watches: Mutex::new(BTreeMap::new()),
            output: Arc::clone(&output),
            capture_unavailable,
        };
        native.executor.block_on(native.check_version())?;
        native.cgroups.configure()?;
        let health = ContainerdHealth {
            shared: Arc::clone(&native.shared),
            verified: Mutex::default(),
        };
        let runtime = Self::build(
            path,
            native.config.organisation,
            floors,
            Box::new(native),
            config_key,
        )?;
        // The journal and engine can run without capture. Leave the collector
        // unset on setup failure and report the condition for each affected task.
        let reader = match output::Collector::open(path) {
            Ok(collector) => {
                let reader = collector.reader();
                let _ = output.set(collector);
                reader
            }
            Err(error) => {
                let _ = writeln!(
                    io::stderr(),
                    "host_executor_output_capture_unavailable: {error}"
                );
                OutputReader::default()
            }
        };
        Ok((runtime, reader, health))
    }
}

/// Checks the same containerd service the runtime will use, without taking
/// the execution journal lock or touching workloads.
pub struct ContainerdHealth {
    shared: Arc<Shared>,
    /// The tools as they were when their content was last right.
    verified: Mutex<[Option<FileStamp>; 3]>,
}

impl ContainerdHealth {
    pub async fn check(&self) -> Result<(), Error> {
        self.check_tools()?;
        self.shared.check_version().await
    }

    /// Whether create accepts the organisation's namespace as it is now, or makes
    /// it. Reads it with no effect.
    pub async fn accepts_namespace(&self, wanted: NamespaceOwnership) -> Result<bool, Error> {
        let org = crate::spec::organisation_namespace(wanted.organisation);
        let namespace = self.shared.namespace(&org).await?;
        Ok(namespace.is_none_or(|namespace| is_own_namespace(wanted, &namespace)))
    }

    /// A start checks these too. Reading them whole at every look costs too
    /// much, so that is only for a file that changed.
    fn check_tools(&self) -> Result<(), Error> {
        let config = &self.shared.config;
        let mut verified = self
            .verified
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (tool, verified) in [&config.ctr, &config.shim, &config.runc]
            .into_iter()
            .zip(verified.iter_mut())
        {
            verify_changed(tool, verified)?;
        }
        Ok(())
    }
}

fn verify_changed(tool: &VerifiedTool, verified: &mut Option<FileStamp>) -> Result<(), Error> {
    let found = tool.verify_file()?;
    if *verified != Some(found) {
        tool.verify()?;
        *verified = Some(found);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn a_look_reads_a_tool_again_when_it_changed() {
    // Any program that root owns and nobody else can change.
    let path = Path::new("/bin/sh").canonicalize().unwrap();
    let sha256 = format!("{:x}", Sha256::digest(std::fs::read(&path).unwrap()));
    let tool = VerifiedTool::new(path.clone(), sha256).unwrap();
    let mut verified = None;
    verify_changed(&tool, &mut verified).unwrap();
    let now = verified.unwrap();
    // The receipt names other content, as after a change of the file.
    let other = VerifiedTool {
        path,
        sha256: "0".repeat(64),
    };
    assert!(matches!(
        verify_changed(&other, &mut None),
        Err(Error::EngineUnavailable)
    ));
    let mut earlier = Some((now.0, now.1, now.2, now.3 - 1, now.4));
    assert!(verify_changed(&other, &mut earlier).is_err());
    verify_changed(&other, &mut Some(now)).unwrap();
    let gone = VerifiedTool {
        path: "/usr/bin/there-is-no-such-tool".into(),
        sha256: "0".repeat(64),
    };
    assert!(verify_changed(&gone, &mut Some(now)).is_err());
}

fn verify_socket(path: &Path, uid: u32) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::PrivateDirectory)?;
    let socket = std::fs::symlink_metadata(path)?;
    let directory = std::fs::symlink_metadata(parent)?;
    if path.canonicalize()? != path
        || !socket.file_type().is_socket()
        || socket.uid() != uid
        || socket.mode() & 0o077 != 0
        || !directory.is_dir()
        || directory.uid() != uid
        || directory.mode() & 0o7777 != 0o700
    {
        return Err(Error::PrivateDirectory);
    }
    Ok(())
}

impl Engine for Native {
    fn directory_bindings(&mut self) -> Option<&mut DirectoryBindings> {
        Some(&mut self.directories)
    }

    fn image_preparer(&self) -> Option<Arc<dyn PrepareImages>> {
        Some(self.shared.clone())
    }

    fn fence_execution(&mut self, target: &Target<'_>) -> Result<(), Error> {
        self.cgroups.fence_replica(target.root, target.execution)
    }
    fn request_exit(
        &mut self,
        target: &Target<'_>,
        member: &MemberName,
        signal: u32,
    ) -> Result<bool, Error> {
        self.executor.block_on(async {
            let (org, id) = (target.execution.namespace(), target.object(member));
            let Some(task) = self.task(&org, &id).await? else {
                return Ok(false);
            };
            if task.state != 2 || !self.task_in_cgroup(target, &id, task.pid)? {
                return Ok(false);
            }
            let read = |file| {
                std::fs::read_to_string(format!("/proc/{}/{file}", task.pid)).unwrap_or_default()
            };
            if !crate::stop_task::acts_on(signal, &read("status"), &read("wchan")) {
                return Ok(false);
            }
            self.signal(&org, &id, signal, false).await?;
            Ok(true)
        })
    }
    fn arm_stop_watchdog(
        &mut self,
        target: &Target<'_>,
        deadline: u64,
    ) -> Result<StopWatchdog, Error> {
        let group = self.cgroups.prepare(target.root, target.execution)?;
        StopWatchdog::arm(group, target.root, target.execution, deadline)
    }

    fn resume_stop_watchdog(
        &mut self,
        target: &Target<'_>,
        group: u64,
        deadline: u64,
    ) -> Result<StopWatchdog, Error> {
        let group = self.cgroups.running(target.root, target.execution, group)?;
        StopWatchdog::resume(group, target.root, target.execution, deadline)
    }

    fn resume_output(&mut self, target: &Target<'_>) -> Result<(), Error> {
        let Some(output) = self.output.get() else {
            // Nobody would empty the pipes these containers write to.
            return Err(Error::EngineUnavailable);
        };
        target.spec.containers.iter().try_for_each(|member| {
            output.resume_member(
                target.execution,
                member.name.as_str(),
                &target.object(&member.name),
            )
        })
    }

    fn discard_output_left(&mut self) {
        if let Some(output) = self.output.get() {
            output.discard_left();
        }
    }

    fn containment_confirmed(&self, target: &Target<'_>) -> Result<bool, Error> {
        self.cgroups
            .containment_confirmed(target.root, target.execution)
    }

    fn probe(&mut self, target: &Target<'_>) -> Result<Probe, Error> {
        self.executor.block_on(self.inspect(target))
    }

    fn directory_spec_digests(
        &self,
        target: &Target<'_>,
    ) -> Result<BTreeMap<MemberName, [u8; 32]>, Error> {
        target
            .spec
            .containers
            .iter()
            .filter(|member| !member.volumes.is_empty())
            .map(|member| {
                let id = target.object(&member.name);
                let spec = self.member_spec(target, member, &id, oci::Rendering::CURRENT)?;
                Ok((member.name.clone(), Sha256::digest(spec).into()))
            })
            .collect()
    }

    fn namespace_claim(
        &mut self,
        root: uuid::Uuid,
        organisation: crate::Id,
    ) -> Result<crate::NamespaceClaim, Error> {
        use crate::NamespaceClaim::*;
        let org = crate::spec::organisation_namespace(organisation);
        let namespace = self.executor.block_on(self.namespace(&org))?;
        Ok(match namespace {
            None => Absent,
            Some(namespace) => match namespace
                .labels
                .get(ROOT)
                .and_then(|label| label.parse::<uuid::Uuid>().ok())
            {
                Some(label) if label == root => ThisJournal,
                Some(label) => OtherJournal(label),
                None => Unlabelled,
            },
        })
    }

    fn remove_namespace(
        &mut self,
        root: uuid::Uuid,
        organisation: crate::Id,
        keep_images: bool,
    ) -> Result<Result<usize, crate::ClearRefusal>, Error> {
        use crate::ClearRefusal::*;
        self.executor.block_on(async {
            self.check_version().await?;
            let org = crate::spec::organisation_namespace(organisation);
            let Some(namespace) = self.namespace(&org).await? else {
                return Ok(Err(Absent));
            };
            let label = namespace
                .labels
                .get(ROOT)
                .and_then(|label| label.parse::<uuid::Uuid>().ok());
            if label != Some(root)
                || namespace.labels.get("canaveral.organisation")
                    != Some(&uuid::Uuid::from(organisation).to_string())
            {
                return Ok(Err(OtherLabel(label)));
            }
            // Committed layers belong to the images and go with them. Every
            // other object blocks removal, and nothing is deleted then.
            let mut present = Vec::new();
            let containers = required(
                self.rpc::<w::Containers>(&org, w::CONTAINERS, "List", w::Empty {})
                    .await?,
            )?;
            present.extend(
                containers
                    .containers
                    .into_iter()
                    .map(|container| format!("container {}", container.id)),
            );
            let tasks = required(
                self.rpc::<w::Tasks>(&org, w::TASKS, "List", w::Empty {})
                    .await?,
            )?;
            present.extend(
                tasks
                    .tasks
                    .into_iter()
                    .map(|task| format!("task {}", task.id)),
            );
            let snapshots = required(
                self.socket()?
                    .invoke_stream::<w::SnapshotList>(
                        &org,
                        w::SNAPSHOTS,
                        "List",
                        w::Name::from(SNAPSHOTTER),
                    )
                    .await?,
            )?;
            present.extend(
                snapshots
                    .into_iter()
                    .flat_map(|batch| batch.infos)
                    .filter(|snapshot| snapshot.kind != 3 && !images::is_view(root, snapshot))
                    .map(|snapshot| format!("snapshot {}", snapshot.name)),
            );
            let leases = required(
                self.rpc::<w::Leases>(&org, w::LEASES, "List", w::Empty {})
                    .await?,
            )?;
            present.extend(
                leases
                    .leases
                    .into_iter()
                    .map(|lease| format!("lease {}", lease.id)),
            );
            let images = required(
                self.rpc::<w::Images>(&org, w::IMAGES, "List", w::Empty {})
                    .await?,
            )?;
            let (owned, other): (Vec<_>, Vec<_>) = images
                .images
                .into_iter()
                .partition(|image| image.labels.get(ROOT) == Some(&root.to_string()));
            present.extend(
                other
                    .into_iter()
                    .map(|image| format!("image {}", image.name)),
            );
            if !present.is_empty() {
                present.sort();
                return Ok(Err(Present(present)));
            }
            let removed = owned.len();
            if keep_images && removed > 0 {
                return Ok(Err(ImagesKept(removed)));
            }
            for image in owned {
                required(
                    self.rpc::<w::Empty>(
                        &org,
                        w::IMAGES,
                        "Delete",
                        w::DeleteImage {
                            name: image.name,
                            sync: true,
                            target: image.target,
                        },
                    )
                    .await?,
                )?;
            }
            required(
                self.rpc::<w::Empty>(&org, w::NAMESPACES, "Delete", w::Name::from(org.as_str()))
                    .await?,
            )?;
            if self.namespace(&org).await?.is_some() {
                return Err(Error::EngineUnavailable);
            }
            Ok(Ok(removed))
        })
    }

    fn exclusion_inventory(&mut self, target: &Target<'_>) -> Result<ExclusionInventory, Error> {
        self.executor.block_on(async {
            use std::io::ErrorKind;
            use tokio::net::UnixStream;
            match tokio::time::timeout(
                Duration::from_secs(8),
                UnixStream::connect(&self.config.socket),
            )
            .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(err))
                    if matches!(
                        err.kind(),
                        ErrorKind::ConnectionRefused | ErrorKind::NotFound
                    ) =>
                {
                    return Ok(ExclusionInventory::Unreachable);
                }
                Ok(Err(err)) => return Err(err.into()),
                Err(_) => return Err(Error::EngineUnavailable),
            }
            let probe = self.inspect(target).await?;
            if probe.states.len() == target.spec.containers.len()
                && !probe.owned_artifacts
                && probe
                    .states
                    .iter()
                    .all(|state| matches!(state, EngineMember::Missing | EngineMember::Removed))
                && self.cgroups.replica_empty(target.root, target.execution)?
            {
                Ok(ExclusionInventory::Absent)
            } else {
                Ok(ExclusionInventory::Present)
            }
        })
    }

    fn prune(
        &mut self,
        root: uuid::Uuid,
        execution: crate::Execution,
        image: &crate::ImageDigest,
    ) -> Result<PruneResult, Error> {
        self.executor.block_on(async {
            self.check_version().await?;
            self.disk.check_journal()?;
            let org = execution.namespace();
            let namespace = required(self.namespace(&org).await?)?;
            if namespace.name != org
                || namespace.labels.get(ROOT) != Some(&root.to_string())
                || namespace.labels.get("canaveral.organisation")
                    != Some(&uuid::Uuid::from(execution.organisation).to_string())
            {
                return Err(Error::EngineUnavailable);
            }
            let Some(registered) = self.registered_image(&org, image).await? else {
                return Ok(PruneResult::Pruned);
            };
            let target = required(registered.target)?;
            if registered.name != image.as_str()
                || registered.labels.get(ROOT) != Some(&root.to_string())
                || target.digest != image.digest()
            {
                return Err(Error::EngineUnavailable);
            }
            let containers = required(
                self.rpc::<w::Containers>(&org, w::CONTAINERS, "List", w::Empty {})
                    .await?,
            )?;
            if containers
                .containers
                .iter()
                .any(|object| object.image == image.as_str())
            {
                // Prune admission excludes every live journal reference.
                // A positive engine reference therefore needs reconciliation
                // outside this prune; leave both the image and object intact.
                return Ok(PruneResult::Failed(PruneFailure::ImageReferenced));
            }
            required(
                self.rpc::<w::Empty>(
                    &org,
                    w::IMAGES,
                    "Delete",
                    w::DeleteImage {
                        name: registered.name,
                        sync: true,
                        target: Some(target),
                    },
                )
                .await?,
            )?;
            if self.registered_image(&org, image).await?.is_some() {
                return Err(Error::EngineUnavailable);
            }
            Ok(PruneResult::Pruned)
        })
    }

    fn dispatch(
        &mut self,
        target: &Target<'_>,
        prior: Option<uuid::Uuid>,
        effect: Effect,
    ) -> Result<(), Error> {
        self.executor.block_on(async {
            self.check_version().await?;
            self.disk.check_journal()?;
            if effect == Effect::Create {
                tokio::time::timeout(Duration::from_secs(180), self.create(target))
                    .await
                    .map_err(|_| Error::EngineUnavailable)?
            } else {
                let prior = prior.ok_or(Error::EngineUnavailable)?;
                tokio::time::timeout(Duration::from_secs(90), self.change(target, prior, effect))
                    .await
                    .map_err(|_| Error::EngineUnavailable)?
            }
        })
    }

    fn converge(
        &mut self,
        target: &Target<'_>,
        preceding: uuid::Uuid,
        effect: Effect,
    ) -> Result<(), Error> {
        self.executor.block_on(async {
            self.check_version().await?;
            self.disk.check_journal()?;
            tokio::time::timeout(
                Duration::from_secs(90),
                self.contain(target, preceding, effect),
            )
            .await
            .map_err(|_| Error::EngineUnavailable)?
        })
    }
}

fn required<T>(value: Option<T>) -> Result<T, Error> {
    value.ok_or(Error::EngineUnavailable)
}

fn require_predecessor<T>(
    lookup: Result<Option<T>, Error>,
    matches: impl FnOnce(&T) -> Result<bool, Error>,
) -> Result<T, Error> {
    let object = required(lookup?)?;
    if matches(&object)? {
        Ok(object)
    } else {
        Err(Error::NoEffect)
    }
}

#[cfg(test)]
#[test]
fn predecessor_lookup_preserves_transient_errors() {
    assert!(matches!(
        require_predecessor::<()>(Err(Error::EngineUnavailable), |()| Ok(true)),
        Err(Error::EngineUnavailable)
    ));
    assert!(matches!(
        require_predecessor::<()>(Ok(None), |()| Ok(true)),
        Err(Error::EngineUnavailable)
    ));
    assert!(matches!(
        require_predecessor(Ok(Some(())), |()| Ok(false)),
        Err(Error::NoEffect)
    ));
}

fn matches_member_spec(
    actual: &[u8],
    recorded: Option<&[u8; 32]>,
    cleanup: bool,
    render: impl FnOnce() -> Result<Vec<u8>, Error>,
) -> Result<bool, Error> {
    if let (true, Some(expected)) = (cleanup, recorded) {
        let digest: [u8; 32] = Sha256::digest(actual).into();
        return Ok(digest == *expected);
    }
    // A live start and older journal entries require the original bindings.
    Ok(actual == render()?)
}

/// Whether `actual` is a description of this member that this release or an
/// earlier one wrote. Without the earlier ones, an upgraded host would read
/// its own running containers as foreign and never stop or remove them.
fn matches_rendered_spec(
    actual: &[u8],
    recorded: Option<&[u8; 32]>,
    cleanup: bool,
    render: impl Fn(oci::Rendering) -> Result<Vec<u8>, Error>,
) -> Result<bool, Error> {
    for rendering in oci::Rendering::ALL {
        if matches_member_spec(actual, recorded, cleanup, || render(rendering))? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[test]
fn containers_of_an_earlier_release_stay_owned_after_an_upgrade() {
    let render = |rendering: oci::Rendering| Ok(format!("{rendering:?}").into_bytes());
    for cleanup in [false, true] {
        for owned in ["FileCalls", "LowPorts", "TcpAndUdp", "AnyProtocol"] {
            assert!(matches_rendered_spec(owned.as_bytes(), None, cleanup, render).unwrap());
        }
        assert!(!matches_rendered_spec(b"foreign", None, cleanup, render).unwrap());
    }
    // A recorded digest still decides cleanup alone.
    let recorded: [u8; 32] = Sha256::digest(b"recorded").into();
    assert!(matches_rendered_spec(b"recorded", Some(&recorded), true, render).unwrap());
    assert!(!matches_rendered_spec(b"AnyProtocol", Some(&recorded), true, render).unwrap());
}

#[cfg(test)]
#[test]
fn only_cleanup_may_use_an_exact_recorded_directory_spec() {
    let owned = br#"{"mounts":[{"destination":"/config","source":"/original"}]}"#;
    let changed = br#"{"mounts":[{"destination":"/config","source":"/other"}]}"#;
    let recorded: [u8; 32] = Sha256::digest(owned).into();
    let unavailable = || Err(Error::PrivateDirectory);
    assert!(matches_member_spec(owned, Some(&recorded), true, unavailable).unwrap());
    // A mismatched digest cannot fall back to a newly rendered spec.
    assert!(!matches_member_spec(changed, Some(&recorded), true, || Ok(changed.to_vec())).unwrap());
    assert!(matches!(
        matches_member_spec(owned, Some(&recorded), false, unavailable),
        Err(Error::PrivateDirectory)
    ));
    assert!(matches!(
        matches_member_spec(owned, None, true, unavailable),
        Err(Error::PrivateDirectory)
    ));
    assert!(matches_member_spec(owned, None, true, || Ok(owned.to_vec())).unwrap());
}

fn labels(target: &Target<'_>) -> BTreeMap<String, String> {
    BTreeMap::from([
        (ROOT.into(), target.root.to_string()),
        (OWNER.into(), target.execution.owner()),
    ])
}

fn network_label(target: &Target<'_>) -> &'static str {
    if target.network.is_some() {
        "attached-project"
    } else {
        "isolated-placeholder"
    }
}

fn has(actual: &BTreeMap<String, String>, required: &BTreeMap<String, String>) -> bool {
    required
        .iter()
        .all(|(key, value)| actual.get(key) == Some(value))
}

fn snapshot_key(id: &str) -> w::SnapshotKey {
    w::SnapshotKey {
        snapshotter: SNAPSHOTTER.into(),
        key: id.into(),
    }
}

impl Shared {
    fn socket(&self) -> Result<rpc::Socket<'_>, Error> {
        verify_socket(&self.config.socket, self.uid)?;
        Ok(rpc::Socket {
            path: &self.config.socket,
            uid: self.uid,
            cgroups: &self.cgroups,
        })
    }

    async fn rpc<T: Message + Default>(
        &self,
        org: &str,
        service: &str,
        method: &str,
        message: impl Message,
    ) -> Result<Option<T>, Error> {
        self.socket()?.invoke(org, service, method, message).await
    }

    async fn check_version(&self) -> Result<(), Error> {
        let response = required(
            self.rpc::<w::Version>("default", w::VERSION, "Version", w::Empty {})
                .await?,
        )?;
        if response.version.trim_start_matches('v') != self.config.version {
            return Err(Error::EngineUnavailable);
        }
        Ok(())
    }

    async fn namespace(&self, org: &str) -> Result<Option<w::Namespace>, Error> {
        self.socket()?.open().await?.namespace(org).await
    }

    async fn snapshot(&self, org: &str, id: &str) -> Result<Option<w::Snapshot>, Error> {
        self.socket()?.open().await?.snapshot(org, id).await
    }
}

/// The lookups of one look at a replica, all on the connection it opened.
impl rpc::Connection {
    async fn namespace(&self, org: &str) -> Result<Option<w::Namespace>, Error> {
        // The pinned service's Get returns empty labels for both a missing
        // namespace and an actual unlabeled namespace. List distinguishes
        // them, without ever adopting an unlabeled object.
        let listing = required(
            self.invoke::<w::Namespaces>(org, w::NAMESPACES, "List", w::Empty {})
                .await?,
        )?;
        Ok(listing
            .namespaces
            .into_iter()
            .find(|namespace| namespace.name == org))
    }

    async fn snapshot(&self, org: &str, id: &str) -> Result<Option<w::Snapshot>, Error> {
        self.invoke::<w::SnapshotReply>(org, w::SNAPSHOTS, "Stat", snapshot_key(id))
            .await?
            .map(|response| required(response.info))
            .transpose()
    }

    async fn container(&self, org: &str, id: &str) -> Result<Option<w::Container>, Error> {
        self.invoke::<w::ContainerReply>(org, w::CONTAINERS, "Get", w::Name::from(id))
            .await?
            .map(|response| required(response.container))
            .transpose()
    }

    async fn task(&self, org: &str, id: &str) -> Result<Option<w::Task>, Error> {
        self.invoke::<w::TaskReply>(org, w::TASKS, "Get", w::Name::from(id))
            .await?
            .map(|reply| {
                let task = required(reply.process)?;
                if task.id != id || (!task.container_id.is_empty() && task.container_id != id) {
                    return Err(Error::EngineUnavailable);
                }
                Ok(task)
            })
            .transpose()
    }
}

impl Native {
    fn owns_namespace(target: &Target<'_>, namespace: &w::Namespace) -> bool {
        owns_namespace(
            target.root,
            target.execution,
            target.namespace_owner,
            namespace,
        )
    }

    async fn container(&self, org: &str, id: &str) -> Result<Option<w::Container>, Error> {
        self.socket()?.open().await?.container(org, id).await
    }

    async fn task(&self, org: &str, id: &str) -> Result<Option<w::Task>, Error> {
        self.socket()?.open().await?.task(org, id).await
    }

    async fn waited_exit(&self, id: &str) -> Option<u32> {
        let mut receipt = self.exit_watches.lock().ok()?.get(id)?.receiver.clone();
        if receipt.borrow().is_none() {
            // An empty cgroup can become visible just before the shim's
            // Wait response. Give that response a bounded chance to arrive.
            let _ = tokio::time::timeout(Duration::from_millis(150), receipt.changed()).await;
        }
        let value = *receipt.borrow();
        value
    }

    fn remove_exit_watch(&self, id: &str) -> Result<(), Error> {
        self.exit_watches
            .lock()
            .map_err(|_| Error::EngineUnavailable)?
            .remove(id);
        Ok(())
    }

    fn task_in_cgroup(&self, target: &Target<'_>, id: &str, pid: u32) -> Result<bool, Error> {
        if pid == 0 || self.cgroup_empty(target, id)? {
            return Ok(false);
        }
        let membership = match std::fs::read_to_string(format!("/proc/{pid}/cgroup")) {
            Ok(membership) => membership,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let path = self.cgroups.oci_path(target.root, target.execution, id);
        Ok(membership
            .lines()
            .any(|line| line.strip_prefix("0::") == Some(&path)))
    }

    /// Whether the replica holds a member cgroup under the other prefix.
    fn other_group_present(
        &self,
        target: &Target<'_>,
        member: &ContainerSpec,
    ) -> Result<bool, Error> {
        Ok(self
            .cgroups
            .member(
                target.root,
                target.execution,
                &target.other_object(&member.name),
            )?
            .is_some())
    }

    fn cgroup_empty(&self, target: &Target<'_>, id: &str) -> Result<bool, Error> {
        let Some(group) = self.cgroups.member(target.root, target.execution, id)? else {
            return Ok(true);
        };
        cgroup::empty(&group)
    }

    fn directory_mounts<'a>(
        &'a self,
        target: &Target<'_>,
        member: &ContainerSpec,
    ) -> Result<Vec<DirectoryMount<'a>>, Error> {
        self.directories.mounts(target.execution, member)
    }

    fn verify_directories(&self, target: &Target<'_>) -> Result<(), Error> {
        self.directories.verify(target.execution, target.spec)
    }

    fn owns_container(
        &self,
        target: &Target<'_>,
        member: &ContainerSpec,
        id: &str,
        container: &w::Container,
        cleanup: bool,
    ) -> Result<bool, Error> {
        let Some(spec) = &container.spec else {
            return Ok(false);
        };
        let runtime = self.runc_options()?;
        let owned = container.id == id
            && has(&container.labels, &labels(target))
            && container
                .labels
                .get(NETWORK)
                .is_some_and(|network| network == network_label(target))
            && container.snapshotter == SNAPSHOTTER
            && container.snapshot_key == id
            && container.image == member.image.as_str()
            && spec.type_url == oci::SPEC_TYPE
            && container.runtime.as_ref().is_some_and(|actual| {
                actual.name == RUNTIME
                    && actual.options.as_ref().is_some_and(|options| {
                        options.type_url == runtime.type_url && options.value == runtime.value
                    })
            });
        if !owned {
            return Ok(false);
        }
        matches_rendered_spec(
            &spec.value,
            target.directory_spec_digests.get(&member.name),
            cleanup,
            |rendering| self.member_spec(target, member, id, rendering),
        )
    }

    fn member_spec(
        &self,
        target: &Target<'_>,
        member: &ContainerSpec,
        id: &str,
        rendering: oci::Rendering,
    ) -> Result<Vec<u8>, Error> {
        oci::spec(
            member,
            &self.cgroups.oci_path(target.root, target.execution, id),
            &target.execution.owner(),
            target.network,
            &self.directory_mounts(target, member)?,
            match &member.profile {
                crate::Profile::Standard => &[],
                crate::Profile::Plugin(name) => (self.config.system_calls)(name),
            },
            rendering,
        )
    }

    fn runc_options(&self) -> Result<w::Any, Error> {
        Ok(w::Any {
            type_url: "containerd.runc.v1.Options".into(),
            value: w::RuncOptions {
                binary_name: self.config.runc.path_string()?,
            }
            .encode_to_vec(),
        })
    }

    fn owns_snapshot(target: &Target<'_>, id: &str, snapshot: &w::Snapshot) -> bool {
        snapshot.name == id && snapshot.kind == 2 && has(&snapshot.labels, &labels(target))
    }

    async fn inspect(&self, target: &Target<'_>) -> Result<Probe, Error> {
        use EngineMember::*;
        let directory_authority_lost = self.verify_directories(target).is_err();
        let org = target.execution.namespace();
        let engine = self.socket()?.open().await?;
        let namespace = engine.namespace(&org).await?;
        if namespace
            .as_ref()
            .is_some_and(|namespace| !Self::owns_namespace(target, namespace))
        {
            return Ok(Probe {
                states: vec![Foreign; target.spec.containers.len()],
                other: vec![org],
                owned_artifacts: false,
                directory_authority_lost,
            });
        }
        if namespace.is_none() {
            let mut states = Vec::new();
            for member in &target.spec.containers {
                states.push(
                    if self.cgroup_empty(target, &target.object(&member.name))? {
                        Missing
                    } else {
                        Unknown
                    },
                );
            }
            // Without a namespace only a member cgroup can name the other
            // prefix; the probe reports that group's name.
            let mut other = Vec::new();
            target.hold_alternates(&mut states, &mut other, &BTreeSet::new(), |member| {
                self.other_group_present(target, member)
            })?;
            return Ok(Probe {
                states,
                other,
                owned_artifacts: false,
                directory_authority_lost,
            });
        }
        let mut states = Vec::new();
        for member in &target.spec.containers {
            let id = target.object(&member.name);
            let container = engine.container(&org, &id).await?;
            let snapshot = engine.snapshot(&org, &id).await?;
            if container.is_none() && snapshot.is_none() {
                let absent = engine.task(&org, &id).await?.is_none()
                    && self
                        .cgroups
                        .member(target.root, target.execution, &id)?
                        .is_none();
                states.push(if absent { Removed } else { Unknown });
                continue;
            }
            let state = match (container, snapshot) {
                (Some(container), Some(snapshot))
                    if self.owns_container(
                        target,
                        member,
                        &id,
                        &container,
                        directory_authority_lost,
                    )? && Self::owns_snapshot(target, &id, &snapshot) =>
                {
                    if container.labels.get(STAMP) != Some(&target.stamp.to_string()) {
                        Unknown
                    } else if directory_authority_lost {
                        match engine.task(&org, &id).await? {
                            None if self.cgroup_empty(target, &id)? => {
                                if container.labels.get(PHASE).map(String::as_str)
                                    == Some("stopped")
                                {
                                    Stopped
                                } else {
                                    Containable
                                }
                            }
                            Some(task)
                                if matches!(task.state, 1 | 2)
                                    && self.task_in_cgroup(target, &id, task.pid)? =>
                            {
                                Containable
                            }
                            Some(task) if task.state == 3 && task.exited_at.is_some() => {
                                Containable
                            }
                            _ => Unknown,
                        }
                    } else {
                        match engine.task(&org, &id).await {
                            Ok(Some(task))
                                if task.state == 2
                                    && self.task_in_cgroup(target, &id, task.pid)? =>
                            {
                                Running
                            }
                            Ok(Some(task)) if task.state == 3 && task.exited_at.is_some() => {
                                Exited(task.exit_status)
                            }
                            task if self.cgroup_empty(target, &id)? => {
                                let waited = self.waited_exit(&id).await;
                                let inventory = match &task {
                                    Ok(None) => without_task(
                                        container.labels.get(PHASE).map(String::as_str),
                                        target
                                            .network
                                            .is_some_and(AttachedNetwork::predates_this_boot)
                                            || self
                                                .cgroups
                                                .contained(target.root, target.execution)?,
                                    ),
                                    _ => Unknown,
                                };
                                match (task, waited) {
                                    (Err(error), None) => return Err(error),
                                    _ => retain_member_exit(inventory, waited, true),
                                }
                            }
                            Err(error) => return Err(error),
                            _ => Unknown,
                        }
                    }
                }
                (Some(container), _)
                    if !self.owns_container(
                        target,
                        member,
                        &id,
                        &container,
                        directory_authority_lost,
                    )? =>
                {
                    Foreign
                }
                (_, Some(snapshot)) if !Self::owns_snapshot(target, &id, &snapshot) => Foreign,
                (None, Some(_))
                    if engine.task(&org, &id).await?.is_none()
                        && self.cgroup_empty(target, &id)? =>
                {
                    Stopped
                }
                _ => Unknown,
            };
            states.push(state);
        }
        if states
            .iter()
            .all(|state| matches!(state, Removed | Stopped))
            && !self.cgroups.replica_empty(target.root, target.execution)?
        {
            states.fill(Unknown);
        }
        let list = required(
            engine
                .invoke::<w::Containers>(&org, w::CONTAINERS, "List", w::Empty {})
                .await?,
        )?;
        let wanted = labels(target);
        let mut owned_artifacts = list
            .containers
            .iter()
            .any(|container| has(&container.labels, &wanted));
        let mut other: Vec<_> = list
            .containers
            .into_iter()
            .map(|container| container.id)
            .collect();
        let tasks = required(
            engine
                .invoke::<w::Tasks>(&org, w::TASKS, "List", w::Empty {})
                .await?,
        )?;
        other.extend(tasks.tasks.into_iter().map(|task| task.id));
        let snapshots = required(
            engine
                .invoke_stream::<w::SnapshotList>(
                    &org,
                    w::SNAPSHOTS,
                    "List",
                    w::Name::from(SNAPSHOTTER),
                )
                .await?,
        )?;
        // Committed layers belong to the immutable image cache, and so does a
        // view that only looks up where they are. All other snapshots are
        // independently visible to the ownership gate.
        let mut committed = BTreeSet::new();
        for snapshot in snapshots.into_iter().flat_map(|batch| batch.infos) {
            owned_artifacts |= has(&snapshot.labels, &wanted);
            if images::is_view(target.root, &snapshot) {
                continue;
            }
            if snapshot.kind == 3 {
                committed.insert(snapshot.name);
            } else {
                other.push(snapshot.name);
            }
        }
        // A member whose digest also names an object under the other prefix
        // is ambiguous: neither set is adopted, reaped or recreated. A
        // committed snapshot or member cgroup under that name is not in the
        // listing, so the probe names it as the conflicting object.
        target.hold_alternates(&mut states, &mut other, &committed, |member| {
            self.other_group_present(target, member)
        })?;
        if target.spec.needs_delivery() && !directory_authority_lost {
            self.verify_directories(target)?;
        }
        Ok(Probe {
            states,
            other,
            owned_artifacts,
            directory_authority_lost,
        })
    }

    async fn create(&self, target: &Target<'_>) -> Result<(), Error> {
        self.verify_directories(target)?;
        let _network_pins = target
            .network
            .map(AttachedNetwork::verify)
            .transpose()
            .map_err(|_| Error::NoEffect)?;
        let org = target.execution.namespace();
        let probe = self.inspect(target).await?;
        if probe.directory_authority_lost
            || !probe
                .states
                .iter()
                .all(|state| matches!(state, EngineMember::Missing | EngineMember::Removed))
        {
            return Err(Error::EngineUnavailable);
        }
        if self.namespace(&org).await?.is_none() {
            let owner = target.namespace_owner.ok_or(Error::NoEffect)?;
            let mut ownership = labels(target);
            ownership.insert(OWNER.into(), owner.owner());
            ownership.insert(
                "canaveral.organisation".into(),
                uuid::Uuid::from(target.execution.organisation).to_string(),
            );
            let namespace = w::Namespace {
                name: org.clone(),
                labels: ownership,
            };
            required(
                self.rpc::<w::NamespaceReply>(
                    &org,
                    w::NAMESPACES,
                    "Create",
                    w::NamespaceReply {
                        namespace: Some(namespace),
                    },
                )
                .await?,
            )?;
        }
        let namespace = required(self.namespace(&org).await?)?;
        if !Self::owns_namespace(target, &namespace) {
            return Err(Error::EngineUnavailable);
        }
        let mut images = BTreeMap::new();
        for member in &target.spec.containers {
            if !images.contains_key(member.image.as_str()) {
                let image = target
                    .images
                    .and_then(|images| {
                        images
                            .iter()
                            .find(|image| image.image_digest() == &member.image)
                    })
                    .ok_or(Error::NoEffect)?;
                let chain = self
                    .import(target.root, &org, image, Importer::Create)
                    .await
                    .map_err(|error| {
                        #[cfg(feature = "native-fixture")]
                        if std::env::var_os("CNV_CONTAINER_FIXTURE").is_some() {
                            eprintln!("verified image import failed: {error}");
                        }
                        let _ = error;
                        Error::NoEffect
                    })?;
                images.insert(member.image.as_str(), chain);
            }
        }
        for member in &target.spec.containers {
            let id = target.object(&member.name);
            let chain = images
                .get(member.image.as_str())
                .ok_or(Error::EngineUnavailable)?;
            // Garbage collection can run between snapshot Prepare and
            // container Create. Destroy removes this owned GC root explicitly.
            let mut active_labels = labels(target);
            active_labels.insert(SNAPSHOT_GC_ROOT.into(), "canaveral".into());
            let create = w::Prepare {
                snapshotter: SNAPSHOTTER.into(),
                key: id.clone(),
                parent: chain.clone(),
                labels: active_labels,
            };
            required(
                self.rpc::<w::Mounts>(&org, w::SNAPSHOTS, "Prepare", create)
                    .await?,
            )?;
            let mut object_labels = labels(target);
            object_labels.insert(STAMP.into(), target.stamp.to_string());
            object_labels.insert(PHASE.into(), "prepared".into());
            object_labels.insert(NETWORK.into(), network_label(target).into());
            let container = w::Container {
                id: id.clone(),
                labels: object_labels,
                image: member.image.as_str().into(),
                runtime: Some(w::Runtime {
                    name: RUNTIME.into(),
                    options: Some(self.runc_options()?),
                }),
                spec: Some(w::Any {
                    type_url: oci::SPEC_TYPE.into(),
                    value: self.member_spec(target, member, &id, oci::Rendering::CURRENT)?,
                }),
                snapshotter: SNAPSHOTTER.into(),
                snapshot_key: id,
            };
            required(
                self.rpc::<w::ContainerReply>(
                    &org,
                    w::CONTAINERS,
                    "Create",
                    w::ContainerReply {
                        container: Some(container),
                    },
                )
                .await?,
            )?;
        }
        if self
            .inspect(target)
            .await?
            .states
            .iter()
            .all(|state| *state == EngineMember::Prepared)
        {
            Ok(())
        } else {
            Err(Error::EngineUnavailable)
        }
    }
}

impl Shared {
    /// Runs `task` on the organisation's images, without the runtime. `None`
    /// means that its namespace is not there.
    fn with_images<T>(
        &self,
        root: uuid::Uuid,
        owner: crate::Execution,
        task: impl AsyncFnOnce(&images::Images<'_>) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        executor.block_on(async {
            let org = owner.namespace();
            let Some(namespace) = self.namespace(&org).await? else {
                return Ok(None);
            };
            if !owns_namespace(root, owner, Some(owner), &namespace) {
                return Err(Error::EngineUnavailable);
            }
            task(&self.images(root, &org)).await.map(Some)
        })
    }

    async fn registered_image(
        &self,
        org: &str,
        image: &crate::ImageDigest,
    ) -> Result<Option<w::Image>, Error> {
        self.rpc::<w::ImageReply>(org, w::IMAGES, "Get", w::Name::from(image.as_str()))
            .await?
            .map(|reply| required(reply.image))
            .transpose()
    }

    async fn import(
        &self,
        root: uuid::Uuid,
        org: &str,
        verified: &PulledImage,
        importer: Importer,
    ) -> Result<String, Error> {
        self.config.ctr.verify()?;
        if let Some(archive) = &verified.archive {
            if archive.compressed > self.disk.max_image_bytes
                || archive.expanded > self.disk.max_image_bytes
                || self.disk.cache_block_size()? > archive.block_size
            {
                return Err(Error::ImageUnpackBudget);
            }
        }
        // A create under the runtime lock finds here what a preparer already
        // unpacked outside it, and does not unpack it again.
        local::import(&self.images(root, org), &self.checks, verified, importer).await?;
        verified.layers.last().cloned().ok_or(Error::NoEffect)
    }

    async fn unpack(&self, root: uuid::Uuid, org: &str, image: &Archive) -> Result<(), Error> {
        let platform = match std::env::consts::ARCH {
            "x86_64" => "linux/amd64",
            "aarch64" => "linux/arm64",
            _ => return Err(Error::NoEffect),
        };
        let bytes = image
            .bytes
            .saturating_add(image.expanded)
            .saturating_add(16 * 1024 * 1024);
        self.disk
            .check_cache(bytes)
            .map_err(|_| Error::ImageRoom(bytes))?;
        let mut archive = image.file.try_clone()?;
        archive.rewind()?;
        let label = format!("{ROOT}={root}");
        self.ctr_import(
            org,
            &[
                "images",
                "import",
                "--local",
                "--platform",
                platform,
                "--snapshotter",
                SNAPSHOTTER,
                "--sync-fs",
                "--label",
                &label,
                "-",
            ],
            archive,
        )
        .await
    }

    async fn ctr_import(&self, org: &str, arguments: &[&str], archive: File) -> Result<(), Error> {
        verify_socket(&self.config.socket, self.uid)?;
        self.disk.check_cache(8 * 1024 * 1024)?;
        let mut command = tokio::process::Command::new(&self.config.ctr.path);
        command
            .env_clear()
            .kill_on_drop(true)
            .stdin(Stdio::from(archive))
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .arg("--address")
            .arg(&self.config.socket)
            .args(["--namespace", org, "--timeout", "90s"])
            .args(arguments);
        let mut child = command.spawn()?;
        let transfer = async {
            if !child.wait().await?.success() {
                return Err(Error::EngineUnavailable);
            }
            Ok(())
        };
        let monitor = async {
            let mut poll = tokio::time::interval(Duration::from_millis(100));
            loop {
                poll.tick().await;
                self.disk.check_cache(8 * 1024 * 1024)?;
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(100), async {
            tokio::select! { result = transfer => result, result = monitor => result }
        })
        .await
        .map_err(|_| Error::EngineUnavailable)?;
        self.disk.check_cache(8 * 1024 * 1024)?;
        result
    }
}

impl Native {
    async fn change(
        &self,
        target: &Target<'_>,
        prior: uuid::Uuid,
        effect: Effect,
    ) -> Result<(), Error> {
        self.verify_directories(target)?;
        let containers = self.preceding_containers(target, prior).await?;
        if effect != Effect::Start {
            return self.contain(target, prior, effect).await;
        }
        let _network_pins = target
            .network
            .map(AttachedNetwork::verify)
            .transpose()
            .map_err(|_| Error::NoEffect)?;
        let org = target.execution.namespace();
        self.config.runc.verify().map_err(|_| Error::NoEffect)?;
        self.config.shim.verify().map_err(|_| Error::NoEffect)?;
        if let Some(watchdog) = target.watchdog {
            let group = watchdog.release_group(target.root, target.execution)?;
            if target.network.is_none()
                || !self
                    .cgroups
                    .owns_replica(target.root, target.execution, group)?
            {
                return Err(Error::NoEffect);
            }
        } else if target.network.is_some() {
            return Err(Error::NoEffect);
        } else {
            self.cgroups.prepare(target.root, target.execution)?;
        }
        let mut containers = containers;
        // Stamp every engine object that can dispatch a task before releasing
        // any member. A crash or mixed stamp holds the entire replica.
        for container in &mut containers {
            self.mark(&org, target, container, "starting").await?;
        }
        for (container, member) in containers.iter().zip(&target.spec.containers) {
            match self.prepare_task(target, &org, &container.id, member).await {
                Ok(()) => {}
                Err(Error::EngineRejected) => {
                    // The pinned shim returned a terminal create error. No
                    // task has been released. Clean the staged tasks, verify
                    // the execution is empty and restore the preceding stamp.
                    self.abort_start(target, prior, &org, &mut containers)
                        .await?;
                    return Err(Error::NoEffect);
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(network) = target.network {
            if self
                .verify_task_networks(target, &org, &containers, network)
                .await
                .is_err()
            {
                self.abort_start(target, prior, &org, &mut containers)
                    .await?;
                return Err(Error::NoEffect);
            }
        }
        if self
            .verify_task_directories(target, &org, &containers)
            .await
            .is_err()
        {
            self.abort_start(target, prior, &org, &mut containers)
                .await?;
            return Err(Error::NoEffect);
        }
        for container in &containers {
            if let Some(watchdog) = target.watchdog {
                watchdog
                    .release_group(target.root, target.execution)
                    .map_err(|_| Error::EngineUnavailable)?;
            }
            self.start_task(target, &org, &container.id).await?;
        }
        Ok(())
    }

    async fn verify_task_directories(
        &self,
        target: &Target<'_>,
        org: &str,
        containers: &[w::Container],
    ) -> Result<(), Error> {
        self.verify_directories(target)?;
        for (container, member) in containers.iter().zip(&target.spec.containers) {
            if member.volumes.is_empty() {
                continue;
            }
            let task = required(self.task(org, &container.id).await?)?;
            if task.state != 1 || !self.task_in_cgroup(target, &container.id, task.pid)? {
                return Err(Error::EngineUnavailable);
            }
            self.directories
                .verify_task(target.execution, &member.name, task.pid)?;
        }
        Ok(())
    }

    async fn verify_task_networks(
        &self,
        target: &Target<'_>,
        org: &str,
        containers: &[w::Container],
        network: &AttachedNetwork,
    ) -> Result<(), Error> {
        for container in containers {
            let task = required(self.task(org, &container.id).await?)?;
            if task.state != 1 || !self.task_in_cgroup(target, &container.id, task.pid)? {
                return Err(Error::EngineUnavailable);
            }
            network.verify_task(task.pid)?;
        }
        Ok(())
    }

    async fn abort_start(
        &self,
        target: &Target<'_>,
        prior: uuid::Uuid,
        org: &str,
        containers: &mut [w::Container],
    ) -> Result<(), Error> {
        for (container, member) in containers.iter().zip(&target.spec.containers) {
            if self
                .task(org, &container.id)
                .await?
                .is_some_and(|task| task.state == 2)
            {
                return Err(Error::EngineUnavailable);
            }
            self.stop_task(target, org, &container.id).await?;
            if let Some(output) = self.output.get() {
                output.finish(target.execution, member.name.as_str()).await;
            }
        }
        if let Some(output) = self.output.get() {
            output.discard(target.execution);
        }
        if !self.cgroups.replica_empty(target.root, target.execution)? {
            return Err(Error::EngineUnavailable);
        }
        if target.watchdog.is_none() {
            self.cgroups.remove(target.root, target.execution)?;
        }
        let prepared = Target {
            stamp: prior,
            ..*target
        };
        for container in containers {
            self.mark(org, &prepared, container, "prepared").await?;
        }
        Ok(())
    }

    async fn preceding_containers(
        &self,
        target: &Target<'_>,
        prior: uuid::Uuid,
    ) -> Result<Vec<w::Container>, Error> {
        let org = target.execution.namespace();
        require_predecessor(self.namespace(&org).await, |namespace| {
            Ok(Self::owns_namespace(target, namespace))
        })?;
        let mut containers = Vec::new();
        let prior = prior.to_string();
        for member in &target.spec.containers {
            let id = target.object(&member.name);
            let container = require_predecessor(self.container(&org, &id).await, |container| {
                Ok(container.labels.get(STAMP) == Some(&prior)
                    && self.owns_container(target, member, &id, container, false)?)
            })?;
            require_predecessor(self.snapshot(&org, &id).await, |snapshot| {
                Ok(Self::owns_snapshot(target, &id, snapshot))
            })?;
            containers.push(container);
        }
        Ok(containers)
    }

    async fn contain(
        &self,
        target: &Target<'_>,
        preceding: uuid::Uuid,
        effect: Effect,
    ) -> Result<(), Error> {
        let org = target.execution.namespace();
        let namespace = self.namespace(&org).await?;
        if namespace
            .as_ref()
            .is_some_and(|namespace| !Self::owns_namespace(target, namespace))
        {
            return Err(Error::EngineUnavailable);
        }
        let has_directory_mounts = target.spec.needs_delivery();
        if !has_directory_mounts {
            self.verify_directories(target)?;
        }
        let stamps = [preceding.to_string(), target.stamp.to_string()];
        let mut objects = Vec::new();
        for member in &target.spec.containers {
            let id = target.object(&member.name);
            if has_directory_mounts {
                let alternate = target.other_object(&member.name);
                if self.other_group_present(target, member)?
                    || self.container(&org, &alternate).await?.is_some()
                    || self.snapshot(&org, &alternate).await?.is_some()
                    || self.task(&org, &alternate).await?.is_some()
                {
                    return Err(Error::EngineUnavailable);
                }
            }
            let container = self.container(&org, &id).await?;
            let snapshot = self.snapshot(&org, &id).await?;
            if let Some(container) = &container {
                if namespace.is_none()
                    || !self.owns_container(target, member, &id, container, true)?
                    || !container
                        .labels
                        .get(STAMP)
                        .is_some_and(|stamp| stamps.contains(stamp))
                {
                    return Err(Error::EngineUnavailable);
                }
            } else if self.task(&org, &id).await?.is_some() || !self.cgroup_empty(target, &id)? {
                return Err(Error::EngineUnavailable);
            }
            if snapshot.as_ref().is_some_and(|snapshot| {
                namespace.is_none() || !Self::owns_snapshot(target, &id, snapshot)
            }) {
                return Err(Error::EngineUnavailable);
            }
            objects.push((id, container, snapshot.is_some()));
        }

        for ((id, container, _), member) in objects.iter_mut().zip(&target.spec.containers) {
            if let Some(container) = container {
                self.mark(&org, target, container, "stopping").await?;
                self.stop_task(target, &org, id).await?;
                self.mark(&org, target, container, "stopped").await?;
            }
            if let Some(output) = self.output.get() {
                output.finish(target.execution, member.name.as_str()).await;
            }
        }
        if !self.cgroups.replica_empty(target.root, target.execution)? {
            return Err(Error::EngineUnavailable);
        }
        if effect == Effect::Destroy {
            for (id, container, snapshot) in &objects {
                if container.is_some() {
                    self.rpc::<w::Empty>(&org, w::CONTAINERS, "Delete", w::Name::from(id.as_str()))
                        .await?;
                }
                if *snapshot {
                    self.rpc::<w::Empty>(&org, w::SNAPSHOTS, "Remove", snapshot_key(id))
                        .await?;
                }
            }
        }
        // Re-read every member after the last mutation, including members
        // that had no container record at the start of recovery.
        for (id, _, _) in &objects {
            if self.task(&org, id).await?.is_some()
                || !self.cgroup_empty(target, id)?
                || (effect == Effect::Destroy
                    && (self.container(&org, id).await?.is_some()
                        || self.snapshot(&org, id).await?.is_some()))
            {
                return Err(Error::EngineUnavailable);
            }
            self.remove_exit_watch(id)?;
        }
        if effect == Effect::Destroy {
            if let Some(output) = self.output.get() {
                output.discard(target.execution);
            }
        }
        if target.network.is_none() || effect == Effect::Destroy {
            self.cgroups.remove(target.root, target.execution)?;
        }
        Ok(())
    }

    async fn mark(
        &self,
        org: &str,
        target: &Target<'_>,
        container: &mut w::Container,
        phase: &str,
    ) -> Result<(), Error> {
        container
            .labels
            .insert(STAMP.into(), target.stamp.to_string());
        container.labels.insert(PHASE.into(), phase.into());
        let reply = required(
            self.rpc::<w::ContainerReply>(
                org,
                w::CONTAINERS,
                "Update",
                w::ContainerUpdate {
                    container: Some(container.clone()),
                    mask: Some(w::FieldMask {
                        paths: vec!["labels".into()],
                    }),
                },
            )
            .await?,
        )?;
        if required(reply.container)?.labels != container.labels {
            return Err(Error::EngineUnavailable);
        }
        Ok(())
    }

    async fn prepare_task(
        &self,
        target: &Target<'_>,
        org: &str,
        id: &str,
        member: &ContainerSpec,
    ) -> Result<(), Error> {
        if self.task(org, id).await?.is_some() || !self.cgroup_empty(target, id)? {
            return Err(Error::EngineUnavailable);
        }
        self.remove_exit_watch(id)?;
        let mut rootfs = required(
            self.rpc::<w::Mounts>(org, w::SNAPSHOTS, "Mounts", snapshot_key(id))
                .await?,
        )?
        .mounts;
        if rootfs.is_empty() {
            return Err(Error::EngineUnavailable);
        }
        // Capabilities and set-user-ID bits on an image's files must not take
        // effect. With `nosuid` the kernel ignores both when a program starts.
        for mount in &mut rootfs {
            mount.options.push("nosuid".into());
        }
        self.directory_mounts(target, member)?;
        let [stdout, stderr] = output::task_streams(
            self.output
                .get()
                .and_then(|output| output.open_member(target.execution, member.name.as_str(), id)),
            || (self.capture_unavailable)(target.execution),
        );
        required(
            self.rpc::<w::Empty>(
                org,
                w::TASKS,
                "Create",
                w::TaskCreate {
                    container_id: id.into(),
                    rootfs,
                    stdin: String::new(),
                    stdout,
                    stderr,
                    options: Some(self.runc_options()?),
                    runtime_path: self.config.shim.path_string()?,
                },
            )
            .await?,
        )?;
        Ok(())
    }

    async fn start_task(&self, target: &Target<'_>, org: &str, id: &str) -> Result<(), Error> {
        let watch = self.socket()?.watch_exit(org, id).await?;
        self.exit_watches
            .lock()
            .map_err(|_| Error::EngineUnavailable)?
            .insert(id.into(), watch);
        required(
            self.rpc::<w::Empty>(org, w::TASKS, "Start", w::Name::from(id))
                .await?,
        )?;
        match self.task(org, id).await {
            Ok(Some(task)) if task.state == 2 && self.task_in_cgroup(target, id, task.pid)? => {
                Ok(())
            }
            Ok(Some(task)) if task.state == 3 && task.exited_at.is_some() => Ok(()),
            _ if self.cgroup_empty(target, id)? && self.waited_exit(id).await.is_some() => Ok(()),
            _ => Err(Error::EngineUnavailable),
        }
    }

    async fn signal(&self, org: &str, id: &str, signal: u32, all: bool) -> Result<(), Error> {
        let kill = w::Kill {
            container_id: id.into(),
            signal,
            all,
        };
        self.rpc::<w::Empty>(org, w::TASKS, "Kill", kill)
            .await
            .map(|_| ())
    }

    async fn stop_task(&self, target: &Target<'_>, org: &str, id: &str) -> Result<(), Error> {
        use crate::stop_task::{self, Task};

        let inspect = async || {
            match self.task(org, id).await {
                Ok(None) => Ok(Task::Gone),
                Ok(Some(task)) if task.state == 3 && task.exited_at.is_some() => Ok(Task::Exited),
                Ok(Some(task))
                    if matches!(task.state, 1 | 2)
                        && self.task_in_cgroup(target, id, task.pid)? =>
                {
                    Ok(if task.state == 1 {
                        Task::Created
                    } else {
                        Task::Running
                    })
                }
                // A stale PID or a disconnected shim is transient only
                // while independent inventory already shows an empty group.
                _ if self.cgroup_empty(target, id)? => Ok(Task::Going),
                Err(error) => Err(error),
                _ => Err(Error::EngineUnavailable),
            }
        };
        stop_task::stop(
            inspect,
            async |signal, all| {
                let _ = self.signal(org, id, signal, all).await;
            },
            async || {
                let _ = self
                    .rpc::<w::Empty>(org, w::TASKS, "Delete", w::Name::from(id))
                    .await;
            },
            || self.cgroup_empty(target, id),
        )
        .await
    }
}

fn is_own_namespace(wanted: NamespaceOwnership, namespace: &w::Namespace) -> bool {
    wanted
        .owner
        .is_some_and(|owner| owns_namespace(wanted.root, owner, Some(owner), namespace))
}

#[cfg(test)]
#[test]
fn a_namespace_needs_the_journal_the_organisation_and_the_noted_owner() {
    let id = |value| Id::try_from(uuid::Uuid::from_u128(value)).unwrap();
    let execution = |permit| crate::Execution {
        organisation: id(1),
        workload: id(4),
        generation: std::num::NonZeroU64::MIN,
        slot: 0,
        node_incarnation: std::num::NonZeroU64::MIN,
        permit: id(permit),
    };
    let (root, owner) = (uuid::Uuid::from_u128(7), execution(2));
    let wanted = |root, owner| NamespaceOwnership {
        root,
        organisation: id(1),
        owner,
    };
    let namespace = || w::Namespace {
        name: owner.namespace(),
        labels: [
            (ROOT.into(), root.to_string()),
            (OWNER.into(), owner.owner()),
            (
                "canaveral.organisation".into(),
                uuid::Uuid::from_u128(1).to_string(),
            ),
        ]
        .into(),
    };
    assert!(is_own_namespace(wanted(root, Some(owner)), &namespace()));
    for other in [
        wanted(uuid::Uuid::from_u128(8), Some(owner)),
        wanted(root, Some(execution(3))),
        // As after a restore of a journal from before the first container.
        wanted(root, None),
    ] {
        assert!(!is_own_namespace(other, &namespace()), "{other:?}");
    }
    for label in [ROOT, OWNER, "canaveral.organisation"] {
        let mut lost = namespace();
        lost.labels.remove(label);
        assert!(
            !is_own_namespace(wanted(root, Some(owner)), &lost),
            "{label}"
        );
    }
}

fn owns_namespace(
    root: uuid::Uuid,
    execution: crate::Execution,
    owner: Option<crate::Execution>,
    namespace: &w::Namespace,
) -> bool {
    namespace.name == execution.namespace()
        && namespace.labels.get(ROOT) == Some(&root.to_string())
        && namespace.labels.get("canaveral.organisation")
            == Some(&uuid::Uuid::from(execution.organisation).to_string())
        && owner.is_some_and(|owner| namespace.labels.get(OWNER) == Some(&owner.owner()))
}

impl PrepareImages for Shared {
    /// Imports into the organisation's existing, owned namespace on an
    /// executor of its own, so the caller holds no runtime meanwhile.
    fn prepare(
        &self,
        root: uuid::Uuid,
        owner: crate::Execution,
        execution: crate::Execution,
        images: &[PulledImage],
    ) -> Result<(), Error> {
        let executor = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        executor.block_on(async {
            let org = execution.namespace();
            let namespace = self.namespace(&org).await?.ok_or(Error::NoEffect)?;
            if !owns_namespace(root, execution, Some(owner), &namespace) {
                return Err(Error::EngineUnavailable);
            }
            for image in images {
                self.import(root, &org, image, Importer::Preparer).await?;
            }
            Ok(())
        })
    }

    fn find(
        &self,
        root: uuid::Uuid,
        owner: crate::Execution,
        project: RegistryProject,
        pin: &ResolvedImage,
    ) -> Result<LocalImage, Error> {
        let found = self.with_images(root, owner, async |store| {
            local::find(store, &self.checks, project, pin).await
        });
        Ok(found?.unwrap_or(LocalImage::Absent))
    }

    fn unused(&self, images: &UnusedImages) -> Result<BTreeSet<ProjectImage>, Error> {
        let found = self.with_images(images.root, images.owner, async |store| {
            unused::fetched(store, &self.checks, &images.reserved).await
        });
        Ok(found?.unwrap_or_default())
    }

    fn sweep(&self, images: &UnusedImages, passed: Duration) -> Result<usize, Error> {
        let removed = self.with_images(images.root, images.owner, async |store| {
            unused::sweep(store, &self.checks, &images.reserved, passed).await
        });
        Ok(removed?.unwrap_or_default())
    }

    fn make_room(
        &self,
        images: &UnusedImages,
        bytes: u64,
        needed: &BTreeSet<ProjectImage>,
    ) -> Result<usize, Error> {
        // Nothing makes room for an image that is larger than the disk.
        if bytes > self.disk.cache_size()? {
            return Ok(0);
        }
        let enough = || self.disk.check_cache(bytes).is_ok();
        let removed = self.with_images(images.root, images.owner, async |store| {
            unused::make_room(store, &self.checks, &images.reserved, needed, enough).await
        });
        Ok(removed?.unwrap_or_default())
    }
}
