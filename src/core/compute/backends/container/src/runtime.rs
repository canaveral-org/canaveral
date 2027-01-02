use crate::journal::{Boundary, Journal};
use crate::registry::{LocalImage, PulledImage, RegistryProject, ResolvedImage};
use crate::*;
use canaveral_domain_container::ProjectImage;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

mod settled;

const MAX_SPEC_BYTES: usize = 16 * 1024;
const MAX_INVENTORY_NAMES: usize = 32;
const MAX_OBJECT_NAME: usize = 128;
const MAX_REPLICAS: usize = 1024;
const MAX_RECEIPTS: usize = 4096;
const RESERVED_REFUSALS: usize = 64;

/// How much this journal may hold. Only tests lower it.
struct Capacity {
    replicas: usize,
    receipts: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EngineMember {
    Missing,
    Removed,
    Prepared,
    Running,
    Exited(u32),
    Stopped,
    /// Owned inventory can be stopped, but cannot establish execution evidence.
    Containable,
    Unknown,
    Foreign,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn without_task(phase: Option<&str>, ended: bool) -> EngineMember {
    match phase {
        Some("prepared") => EngineMember::Prepared,
        Some("stopped") => EngineMember::Stopped,
        // A reboot took the task and its cgroup, or the keeper ended the
        // replica and containerd dropped the dead task when it came back. The
        // member can be stopped, but nothing shows how it ended. Any other
        // missing task is unexplained, so it stays held.
        Some("starting") if ended => EngineMember::Containable,
        _ => EngineMember::Unknown,
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn retain_member_exit(
    inventory: EngineMember,
    waited: Option<u32>,
    empty: bool,
) -> EngineMember {
    match (inventory, waited, empty) {
        (
            EngineMember::Unknown | EngineMember::Stopped | EngineMember::Containable,
            Some(status),
            true,
        ) => EngineMember::Exited(status),
        _ => inventory,
    }
}

#[cfg(any(target_os = "linux", test))]
fn natural_exits_at_cutoff(
    execution: Execution,
    prefix: ObjectPrefix,
    members: &[ContainerSpec],
    states: Vec<EngineMember>,
    live: &BTreeSet<String>,
) -> Vec<(u16, u32)> {
    members
        .iter()
        .zip(states)
        .enumerate()
        .filter_map(|(ordinal, (member, state))| match state {
            EngineMember::Exited(status)
                if !live.contains(&execution.object(prefix, &member.name)) =>
            {
                Some((u16::try_from(ordinal).ok()?, status))
            }
            _ => None,
        })
        .collect()
}

pub(crate) struct Probe {
    pub(crate) states: Vec<EngineMember>,
    pub(crate) other: Vec<String>,
    pub(crate) owned_artifacts: bool,
    pub(crate) directory_authority_lost: bool,
}

pub(crate) enum ExclusionInventory {
    Absent,
    Present,
    Unreachable,
}

pub(crate) enum PruneResult {
    Pruned,
    Failed(PruneFailure),
}

pub(crate) struct Target<'a> {
    pub(crate) root: Uuid,
    pub(crate) execution: Execution,
    pub(crate) namespace_owner: Option<Execution>,
    pub(crate) spec: &'a ReplicaSpec,
    #[cfg(target_os = "linux")]
    pub(crate) directory_spec_digests: &'a BTreeMap<MemberName, [u8; 32]>,
    pub(crate) network: Option<&'a AttachedNetwork>,
    pub(crate) stamp: Uuid,
    pub(crate) images: Option<&'a [PulledImage]>,
    #[cfg(target_os = "linux")]
    pub(crate) watchdog: Option<&'a StopWatchdog>,
    pub(crate) prefix: ObjectPrefix,
}

impl Target<'_> {
    /// The engine object name of `member` under this replica's prefix.
    pub(crate) fn object(&self, member: &MemberName) -> String {
        self.execution.object(self.prefix, member)
    }

    /// The same digest under the other prefix. Its presence makes the
    /// member ambiguous, and an ambiguous member is never adopted.
    pub(crate) fn other_object(&self, member: &MemberName) -> String {
        self.execution.object(self.prefix.other(), member)
    }

    /// Holds each member whose digest also names an engine object, a
    /// committed snapshot or a member cgroup under the other prefix, and
    /// names that alternate in `other` so the observation reports the
    /// actual conflicting object. `other` lists the engine names the caller
    /// already found; `group_present` reads the other prefix's member cgroup.
    pub(crate) fn hold_alternates(
        &self,
        states: &mut [EngineMember],
        other: &mut Vec<String>,
        committed: &BTreeSet<String>,
        mut group_present: impl FnMut(&ContainerSpec) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        for (state, member) in states.iter_mut().zip(&self.spec.containers) {
            let alternate = self.other_object(&member.name);
            let listed = other.contains(&alternate);
            if listed || committed.contains(&alternate) || group_present(member)? {
                *state = EngineMember::Foreign;
                if !listed {
                    other.push(alternate);
                }
            }
        }
        Ok(())
    }
}

/// The engine side of [`ImagePreparer`].
pub(crate) trait PrepareImages: Send + Sync {
    fn prepare(
        &self,
        root: Uuid,
        owner: Execution,
        execution: Execution,
        images: &[PulledImage],
    ) -> Result<(), Error>;
    /// Looks for a pinned image this machine has, with no effect on it.
    fn find(
        &self,
        root: Uuid,
        owner: Execution,
        project: RegistryProject,
        pin: &ResolvedImage,
    ) -> Result<LocalImage, Error>;
    fn unused(&self, images: &UnusedImages) -> Result<BTreeSet<ProjectImage>, Error>;
    fn sweep(&self, images: &UnusedImages, passed: Duration) -> Result<usize, Error>;
    fn make_room(
        &self,
        images: &UnusedImages,
        bytes: u64,
        needed: &BTreeSet<ProjectImage>,
    ) -> Result<usize, Error>;
}

/// Unpacks a replica's verified images into the engine before create,
/// without holding the runtime. A create that finds an image registered
/// here and unpacked does not import it again, so the runtime is never
/// held across an unpack that a preparer already did. Best effort: when
/// preparing fails, create imports as before.
#[derive(Clone)]
pub struct ImagePreparer {
    engine: std::sync::Arc<dyn PrepareImages>,
    root: Uuid,
    owner: Execution,
    execution: Execution,
}

impl ImagePreparer {
    pub fn prepare(&self, images: &[PulledImage]) -> Result<(), Error> {
        self.engine
            .prepare(self.root, self.owner, self.execution, images)
    }

    /// The image `project` pinned, if this machine still has it as it was
    /// fetched for that project. Needs no registry. The first call after the
    /// runtime opened reads every file of the image, so call it without the
    /// runtime.
    pub fn find(&self, project: RegistryProject, pin: &ResolvedImage) -> Result<LocalImage, Error> {
        if project.organisation != self.execution.organisation {
            return Ok(LocalImage::Absent);
        }
        self.engine.find(self.root, self.owner, project, pin)
    }
}

/// Whose namespace a journal can create in.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub struct NamespaceOwnership {
    pub(crate) root: Uuid,
    pub(crate) organisation: Id,
    /// The execution that made it, if the journal noted one.
    pub(crate) owner: Option<Execution>,
}

/// The organisation's images that nothing on this machine uses: no container,
/// no replica in the journal and no copy that is being started. Works on the
/// engine without holding the runtime.
#[derive(Clone)]
pub struct UnusedImages {
    engine: std::sync::Arc<dyn PrepareImages>,
    pub(crate) root: Uuid,
    pub(crate) owner: Execution,
    /// The images of the replicas in the journal.
    pub(crate) reserved: BTreeSet<String>,
}

impl UnusedImages {
    /// What the projects that fetched them call these images.
    pub fn fetched(&self) -> Result<BTreeSet<ProjectImage>, Error> {
        self.engine.unused(self)
    }

    /// Removes each image that nothing used for a week. `passed` is the time
    /// since the last call. Returns how many images it removed.
    pub fn sweep(&self, passed: Duration) -> Result<usize, Error> {
        self.engine.sweep(self, passed)
    }

    /// Removes images until `bytes` are free, those that `needed` names only
    /// after all the others. Returns how many images it removed, which may
    /// not have been enough.
    pub fn make_room(&self, bytes: u64, needed: &BTreeSet<ProjectImage>) -> Result<usize, Error> {
        self.engine.make_room(self, bytes, needed)
    }
}

pub(crate) trait Engine: Send {
    #[cfg(target_os = "linux")]
    fn directory_bindings(&mut self) -> Option<&mut crate::attached_volumes::DirectoryBindings> {
        None
    }

    fn needs_registry_images(&self) -> bool {
        true
    }
    /// Unpacks verified images without the runtime, or `None` when this
    /// engine only imports inside create.
    fn image_preparer(&self) -> Option<std::sync::Arc<dyn PrepareImages>> {
        None
    }
    #[cfg(target_os = "linux")]
    fn arm_stop_watchdog(&mut self, _: &Target<'_>, _: u64) -> Result<StopWatchdog, Error> {
        Err(Error::EngineUnavailable)
    }
    /// Guards the group with this number, whose processes already run.
    #[cfg(target_os = "linux")]
    fn resume_stop_watchdog(
        &mut self,
        _: &Target<'_>,
        _: u64,
        _: u64,
    ) -> Result<StopWatchdog, Error> {
        Err(Error::EngineUnavailable)
    }
    /// Goes on reading the output of a replica that already runs.
    #[cfg(target_os = "linux")]
    fn resume_output(&mut self, _: &Target<'_>) -> Result<(), Error> {
        Err(Error::EngineUnavailable)
    }
    /// Drops what an earlier process left to read of every other replica.
    #[cfg(target_os = "linux")]
    fn discard_output_left(&mut self) {}
    #[cfg(target_os = "linux")]
    fn fence_execution(&mut self, _: &Target<'_>) -> Result<(), Error> {
        Err(Error::EngineUnavailable)
    }
    /// Sends `signal` to one running member, or returns false for one that
    /// would not act on it.
    fn request_exit(
        &mut self,
        _: &Target<'_>,
        _: &MemberName,
        _signal: u32,
    ) -> Result<bool, Error> {
        Ok(false)
    }
    fn containment_confirmed(&self, _: &Target<'_>) -> Result<bool, Error> {
        Ok(false)
    }
    fn probe(&mut self, target: &Target<'_>) -> Result<Probe, Error>;
    fn directory_spec_digests(
        &self,
        _: &Target<'_>,
    ) -> Result<BTreeMap<MemberName, [u8; 32]>, Error> {
        Ok(BTreeMap::new())
    }
    /// Reads the journal label on the organisation's namespace, with no effect.
    fn namespace_claim(&mut self, root: Uuid, organisation: Id) -> Result<NamespaceClaim, Error>;
    /// Removes the organisation namespace labelled by `root` and the images
    /// that root labelled, only when nothing else remains in it. With
    /// `keep_images` an image keeps the namespace too.
    fn remove_namespace(
        &mut self,
        root: Uuid,
        organisation: Id,
        keep_images: bool,
    ) -> Result<Result<usize, ClearRefusal>, Error>;
    fn exclusion_inventory(&mut self, target: &Target<'_>) -> Result<ExclusionInventory, Error>;
    fn prune(
        &mut self,
        root: Uuid,
        organisation: Execution,
        image: &ImageDigest,
    ) -> Result<PruneResult, Error>;
    fn dispatch(
        &mut self,
        target: &Target<'_>,
        prior: Option<Uuid>,
        effect: Effect,
    ) -> Result<(), Error>;
    fn converge(
        &mut self,
        target: &Target<'_>,
        preceding: Uuid,
        effect: Effect,
    ) -> Result<(), Error>;
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
enum Phase {
    Creating,
    Created,
    Started,
    Stopped,
    Destroyed,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Pending {
    operation: OperationId,
    effect: Effect,
    stamp: Uuid,
    #[serde(default)]
    converging: bool,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    execution: Execution,
    spec: ReplicaSpec,
    /// Exact rendered OCI digests, captured from verified bindings before dispatch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    directory_spec_digests: BTreeMap<MemberName, [u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    network: Option<AttachedNetwork>,
    phase: Phase,
    stamp: Uuid,
    pending: Option<Pending>,
    evidence: Vec<Lifecycle>,
    replica_evidence: Lifecycle,
    exclusion: Option<ExclusionProof>,
    /// See [`Receipt::kind`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    /// Recorded by every `CNVREPL5` entry. [`upgrade_previous`] records
    /// `cnv` for the `CNVREPL4` entries 0.10.0-rc.1 journaled, which keep the
    /// objects they already issued.
    prefix: ObjectPrefix,
}

/// Upgrades a `CNVREPL4` state, the format 0.10.0-rc.1 wrote: its replica
/// entries record no prefix and used `cnv-` names. A recorded prefix is kept
/// and an unknown one refuses at decoding. Anything other than an object
/// with a list of entry objects refuses the open.
fn upgrade_previous(mut state: serde_json::Value) -> Result<serde_json::Value, Error> {
    let entries = state
        .get_mut("replicas")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or(Error::Journal)?;
    for entry in entries {
        let entry = entry.as_object_mut().ok_or(Error::Journal)?;
        if !entry.contains_key("prefix") {
            let prefix = serde_json::to_value(ObjectPrefix::journaled_before_cvl())
                .map_err(|_| Error::Journal)?;
            entry.insert("prefix".into(), prefix);
        }
    }
    Ok(state)
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
enum ExclusionProof {
    Inventory,
    Supervisor(Id),
}

impl Entry {
    fn target(&self, root: Uuid, namespace_owner: Option<Execution>) -> Target<'_> {
        Target {
            root,
            execution: self.execution,
            namespace_owner,
            spec: &self.spec,
            #[cfg(target_os = "linux")]
            directory_spec_digests: &self.directory_spec_digests,
            network: self.network.as_ref(),
            stamp: self.pending.map_or(self.stamp, |pending| pending.stamp),
            images: None,
            #[cfg(target_os = "linux")]
            watchdog: None,
            prefix: self.prefix,
        }
    }

    fn complete(&mut self, pending: Pending) {
        self.stamp = pending.stamp;
        self.pending = None;
        self.phase = match pending.effect {
            Effect::Create => Phase::Created,
            Effect::Start => Phase::Started,
            Effect::Stop => Phase::Stopped,
            Effect::Destroy => Phase::Destroyed,
        };
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
enum Operation {
    Create([u8; 32]),
    Mutate(Effect),
    Observe(Readiness),
    Attest(Option<[u8; 32]>),
    Prune(ImageDigest),
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    execution: Execution,
    operation: Operation,
    outcome: Outcome,
    /// What the execution runs, when that is not a service. No release has
    /// written one: every host so far refuses other work before a create. One
    /// that runs another kind must name it here and in its [`Entry`], because
    /// control settles service permits only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
}

impl Operation {
    /// Only these take a replica away, so nothing may keep them from it.
    fn contains(&self) -> bool {
        matches!(self, Self::Mutate(Effect::Stop | Effect::Destroy))
    }
}

impl Receipt {
    /// An earlier version stored these refusals of a stop or destroy, although
    /// it had sent nothing. The same request may ask again.
    fn may_ask_again(&self, request: Request, operation: &Operation) -> bool {
        self.execution == request.execution
            && &self.operation == operation
            && operation.contains()
            && matches!(
                self.outcome,
                Outcome::Refused(Refusal::Ownership | Refusal::Capacity)
            )
    }
}

#[derive(Deserialize, Serialize)]
struct State {
    organisation: Id,
    namespace_owner: Option<Execution>,
    replicas: Vec<Entry>,
    receipts: BTreeMap<OperationId, Receipt>,
    floor: Option<OperationId>,
    cache_prunes: BTreeMap<OperationId, ImageDigest>,
    sequence: u64,
    /// Absent until the first removal. An older host ignores and drops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<settled::Settled>,
}

/// A single owner of a private runtime journal and its engine namespace set.
pub struct Runtime {
    engine: Box<dyn Engine>,
    journal: Journal,
    state: State,
    root: Uuid,
    committed_prefix: Option<OperationId>,
    execution_floors: BTreeMap<Execution, OperationId>,
    host: Option<HostIdentity>,
    capacity: Capacity,
    supervisor_key: Option<[u8; 32]>,
    prepared_images: Option<Vec<PulledImage>>,
    #[cfg(target_os = "linux")]
    watchdog: Option<std::sync::Arc<StopWatchdog>>,
}

impl Runtime {
    #[cfg(target_os = "linux")]
    pub(crate) fn root(&self) -> Uuid {
        self.root
    }

    pub(crate) fn build(
        path: &Path,
        organisation: Id,
        floors: &AuthorityFloors,
        engine: Box<dyn Engine>,
        supervisor_key: Option<[u8; 32]>,
    ) -> Result<Self, Error> {
        let mut journal = Journal::open(path)?;
        let state = journal.load(
            State {
                organisation,
                namespace_owner: None,
                replicas: Vec::new(),
                receipts: BTreeMap::new(),
                floor: None,
                cache_prunes: BTreeMap::new(),
                sequence: 0,
                settled: None,
            },
            upgrade_previous,
        )?;
        if state.organisation != organisation {
            return Err(Error::PrivateDirectory);
        }
        let root = journal.root()?;
        let mut runtime = Self {
            engine,
            journal,
            state,
            root,
            committed_prefix: None,
            execution_floors: BTreeMap::new(),
            host: None,
            capacity: Capacity {
                replicas: MAX_REPLICAS,
                receipts: MAX_RECEIPTS,
            },
            supervisor_key,
            prepared_images: None,
            #[cfg(target_os = "linux")]
            watchdog: None,
        };
        runtime.refresh_floors(floors)?;
        Ok(runtime)
    }

    /// Bind one trusted, dedicated host directory to this exact execution.
    /// Keep its path and backing mount stable and visible to containerd and
    /// runc through confirmed destruction. Call this after opening the
    /// runtime and before creating or recovering a replica with these mounts.
    /// A recovered execution accepts only its original attachment identity.
    #[cfg(target_os = "linux")]
    pub fn bind_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        destination: &str,
        source: &Path,
        read_only: bool,
    ) -> Result<VolumeMount, Error> {
        self.pin_directory(
            project,
            execution,
            member,
            destination,
            (source, read_only, None),
        )
    }

    /// Pin a mounted service writer. Only the storage host knows the volume
    /// ID. An ordinary directory binding cannot stand in for one.
    #[cfg(target_os = "linux")]
    pub fn bind_service_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        destination: &str,
        source: &Path,
        volume: Uuid,
    ) -> Result<VolumeMount, Error> {
        self.pin_directory(
            project,
            execution,
            member,
            destination,
            (source, false, Some(volume)),
        )
    }

    /// Pin the directory a container finds its secrets in. The files may still
    /// follow, until the container is created.
    #[cfg(target_os = "linux")]
    pub fn bind_secrets_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        source: &Path,
    ) -> Result<VolumeMount, Error> {
        self.pin_directory(
            project,
            execution,
            member,
            crate::SECRETS_DIRECTORY,
            (source, true, None),
        )
    }

    /// Pin the directory with the files of a container's AI model. It always
    /// appears read-only at [`MODEL_DIRECTORY`](crate::MODEL_DIRECTORY).
    #[cfg(target_os = "linux")]
    pub fn bind_model_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        source: &Path,
    ) -> Result<VolumeMount, Error> {
        self.pin_directory(
            project,
            execution,
            member,
            crate::MODEL_DIRECTORY,
            (source, true, None),
        )
    }

    /// Pin the directory with the launcher of a member that takes secrets as
    /// variables.
    #[cfg(target_os = "linux")]
    pub fn bind_launcher_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        source: &Path,
    ) -> Result<VolumeMount, Error> {
        self.pin_directory(
            project,
            execution,
            member,
            crate::LAUNCHER_DIRECTORY,
            (source, true, None),
        )
    }

    #[cfg(target_os = "linux")]
    fn pin_directory(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        member: &MemberName,
        destination: &str,
        (source, read_only, volume): (&Path, bool, Option<Uuid>),
    ) -> Result<VolumeMount, Error> {
        if project.organisation != self.state.organisation
            || execution.organisation != project.organisation
            || self.settled(execution)
        {
            return Err(Error::PrivateDirectory);
        }
        let recorded = if let Some(index) = self.find(execution) {
            let entry = &self.state.replicas[index];
            if entry.phase == Phase::Destroyed {
                return Err(Error::PrivateDirectory);
            }
            Some(
                entry
                    .spec
                    .containers
                    .iter()
                    .find(|container| container.name == *member)
                    .and_then(|container| {
                        container
                            .volumes
                            .iter()
                            .find(|mount| mount.destination == destination)
                    })
                    .ok_or(Error::PrivateDirectory)?,
            )
        } else {
            None
        };
        self.engine
            .directory_bindings()
            .ok_or(Error::PrivateDirectory)?
            .bind(
                (self.root, project, execution),
                member,
                (destination, source, read_only),
                recorded,
                volume,
            )
    }

    /// Take a snapshot of the attachment IDs, never the source paths or
    /// directory handles. Creation rechecks the live pins after image pull.
    #[cfg(target_os = "linux")]
    pub fn service_volume_mounts(
        &mut self,
        project: RegistryProject,
        execution: Execution,
        service: &canaveral_domain_container::ServiceSpec,
    ) -> Result<BTreeMap<Uuid, VolumeMount>, Error> {
        self.engine
            .directory_bindings()
            .ok_or(Error::PrivateDirectory)?
            .service_mounts(project, execution, service)
    }

    /// Release the directory pins for one execution with no live
    /// or pending journal entry. Returns whether any bindings were removed.
    #[cfg(target_os = "linux")]
    pub fn discard_unused_directory_bindings(
        &mut self,
        execution: Execution,
    ) -> Result<bool, Error> {
        self.journal.healthy()?;
        if execution.organisation != self.state.organisation
            || self.find(execution).is_some_and(|index| {
                let entry = &self.state.replicas[index];
                entry.phase != Phase::Destroyed || entry.pending.is_some()
            })
        {
            return Err(Error::PrivateDirectory);
        }
        Ok(self
            .engine
            .directory_bindings()
            .ok_or(Error::PrivateDirectory)?
            .remove(execution))
    }

    /// Supplies one-use bundles for the same project as the committed
    /// placement, then invokes the ordinary journaled create entry point.
    pub fn create_with_registry_images(
        &mut self,
        project: RegistryProject,
        request: Request,
        spec: ReplicaSpec,
        images: Vec<PulledImage>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        self.create_registry(project, request, spec, images, None, floors)
    }

    /// Reads which journal the organisation's engine namespace names, with
    /// no effect. It names an `Ownership` refusal on create: a namespace that
    /// another journal left behind refuses every create from this one.
    pub fn namespace_claim(&mut self) -> Result<NamespaceClaim, Error> {
        self.engine
            .namespace_claim(self.root, self.state.organisation)
    }

    /// What create wants of an engine namespace that exists. Asks the engine
    /// nothing, so the caller can let go of this runtime before it does.
    pub fn namespace_ownership(&self) -> NamespaceOwnership {
        NamespaceOwnership {
            root: self.root,
            organisation: self.state.organisation,
            owner: self.state.namespace_owner,
        }
    }

    /// Removes, at an operator's request, the organisation namespace that
    /// another journal left behind, with the images that journal labelled.
    /// The operator asserts that journal will never run again; this runtime
    /// never adopts or clears it on its own. Anything else in the namespace
    /// refuses the removal and nothing is deleted. Returns the number of
    /// images removed.
    pub fn clear_foreign_namespace(
        &mut self,
        previous: Uuid,
    ) -> Result<Result<usize, ClearRefusal>, Error> {
        if previous == self.root {
            return Ok(Err(ClearRefusal::LiveJournal));
        }
        self.engine
            .remove_namespace(previous, self.state.organisation, false)
    }

    /// Removes this journal's own organisation namespace once the last image
    /// is gone from it, the journal accounts for no replica that is not
    /// destroyed and no operation is pending. The caller must also hold off
    /// image preparers. `None` means the journal owns no namespace. A refusal
    /// or engine error leaves the namespace and its ownership in place for a
    /// later retry; only a confirmed removal forgets the founding execution.
    pub fn retire_empty_namespace(&mut self) -> Result<Option<Result<usize, ClearRefusal>>, Error> {
        self.journal.healthy()?;
        if self.state.namespace_owner.is_none() {
            return Ok(None);
        }
        if !self.state.cache_prunes.is_empty()
            || self
                .state
                .replicas
                .iter()
                .any(|entry| entry.phase != Phase::Destroyed || entry.pending.is_some())
        {
            return Ok(Some(Err(ClearRefusal::ReplicasRemain)));
        }
        // Remove first: a namespace left with a forgotten owner label would
        // refuse this journal's next create.
        let removed =
            match self
                .engine
                .remove_namespace(self.root, self.state.organisation, true)?
            {
                Ok(images) => images,
                Err(ClearRefusal::Absent) => 0,
                Err(refusal) => return Ok(Some(Err(refusal))),
            };
        self.state.namespace_owner = None;
        self.journal.store(&self.state)?;
        Ok(Some(Ok(removed)))
    }

    /// Prepare an entire replica to use one pinned project namespace.
    /// Journal the exact pins along with the runtime spec before any effect.
    pub fn create_with_registry_images_and_network(
        &mut self,
        project: RegistryProject,
        request: Request,
        spec: ReplicaSpec,
        images: Vec<PulledImage>,
        network: AttachedNetwork,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        if !network.matches(project, request.execution) {
            return Ok(Outcome::Refused(Refusal::Ownership));
        }
        self.create_registry(project, request, spec, images, Some(network), floors)
    }

    fn create_registry(
        &mut self,
        project: RegistryProject,
        request: Request,
        spec: ReplicaSpec,
        images: Vec<PulledImage>,
        network: Option<AttachedNetwork>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        if project.organisation != request.execution.organisation
            || images.iter().any(|image| image.project() != project)
        {
            return Ok(Outcome::Refused(Refusal::ImageNotPrepared));
        }
        self.prepared_images = Some(images);
        let result = self.create_inner(request, spec, network, Some(project), floors);
        self.prepared_images = None;
        result
    }

    /// Arm forced stop for an owned, prepared project-network replica. This
    /// creates the exact cgroup before any task can enter it.
    #[cfg(target_os = "linux")]
    pub fn arm_stop_watchdog(
        &mut self,
        execution: Execution,
        stop_at_boottime_ns: u64,
        floors: &AuthorityFloors,
    ) -> Result<StopWatchdog, Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        if self.reject_destroyed(execution, floors)? {
            return Err(Error::NoEffect);
        }
        let index = self.find(execution).ok_or(Error::NoEffect)?;
        let entry = &self.state.replicas[index];
        if entry.phase != Phase::Created || entry.pending.is_some() || entry.network.is_none() {
            return Err(Error::NoEffect);
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        self.engine.arm_stop_watchdog(&target, stop_at_boottime_ns)
    }

    /// Guard a replica that an earlier process started and left running,
    /// under the deadline a keeper still holds for its group. Volumes and
    /// secrets are bound to the process that handed them over, so a replica
    /// that has any cannot be resumed.
    #[cfg(target_os = "linux")]
    pub fn resume_stop_watchdog(
        &mut self,
        execution: Execution,
        group: u64,
        stop_at_boottime_ns: u64,
        floors: &AuthorityFloors,
    ) -> Result<StopWatchdog, Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        if self.reject_destroyed(execution, floors)? {
            return Err(Error::NoEffect);
        }
        let index = self.find(execution).ok_or(Error::NoEffect)?;
        let entry = &self.state.replicas[index];
        if entry.phase != Phase::Started
            || entry.pending.is_some()
            || entry.network.is_none()
            || entry.spec.needs_delivery()
        {
            return Err(Error::NoEffect);
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        let guard = self
            .engine
            .resume_stop_watchdog(&target, group, stop_at_boottime_ns)?;
        self.engine.resume_output(&target)?;
        Ok(guard)
    }

    /// Call once every replica that goes on has been resumed.
    #[cfg(target_os = "linux")]
    pub fn discard_output_left(&mut self) {
        self.engine.discard_output_left();
    }

    #[cfg(target_os = "linux")]
    pub fn start_guarded(
        &mut self,
        request: Request,
        watchdog: &std::sync::Arc<StopWatchdog>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        self.watchdog = Some(std::sync::Arc::clone(watchdog));
        let result = self.start(request, floors);
        self.watchdog = None;
        result
    }

    /// Irreversibly inhibit an owned project execution through its local
    /// cgroup, independently of containerd reachability. This issues a
    /// containment request and supplies no definitive stop proof.
    #[cfg(target_os = "linux")]
    pub fn fence_execution(&mut self, execution: Execution) -> Result<(), Error> {
        self.journal.healthy()?;
        let index = self.find(execution).ok_or(Error::NoEffect)?;
        let entry = &self.state.replicas[index];
        if entry.network.is_none() {
            return Err(Error::NoEffect);
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        self.engine.fence_execution(&target)
    }

    /// Asks the running members of an execution with `signal` to end by
    /// themselves, and names the ones to wait for. It records nothing and proves nothing: the
    /// caller still has to stop the execution, whatever they do.
    pub fn request_exit(
        &mut self,
        execution: Execution,
        signal: u32,
    ) -> Result<Vec<MemberName>, Error> {
        self.journal.healthy()?;
        let index = self.find(execution).ok_or(Error::NoEffect)?;
        let entry = &self.state.replicas[index];
        if entry.phase != Phase::Started || entry.pending.is_some() {
            return Err(Error::NoEffect);
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        let probe = self.engine.probe(&target)?;
        let mut asked = Vec::new();
        for (member, state) in entry.spec.containers.iter().zip(probe.states) {
            // One member that cannot be asked must not keep the others from it.
            if state == EngineMember::Running
                && self
                    .engine
                    .request_exit(&target, &member.name, signal)
                    .unwrap_or(false)
            {
                asked.push(member.name.clone());
            }
        }
        Ok(asked)
    }

    /// After fencing, prove this exact replica never passed a start effect.
    /// A stopped inventory alone cannot distinguish an interrupted launch
    /// from a task that was previously released.
    pub fn prove_unreleased(&mut self, execution: Execution) -> Result<bool, Error> {
        self.journal.healthy()?;
        let Some(index) = self.find(execution) else {
            return Ok(false);
        };
        let entry = &self.state.replicas[index];
        if entry.phase != Phase::Created || entry.pending.is_some() {
            return Ok(false);
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        if !self.engine.containment_confirmed(&target)? {
            return Ok(false);
        }
        let probe = self.engine.probe(&target)?;
        Ok(probe.states.len() == entry.spec.containers.len()
            && probe
                .states
                .iter()
                .all(|member| *member == EngineMember::Prepared))
    }

    /// Sample fresh owned inventory without allocating an operation receipt.
    /// Reconcile pending effects and persist new observation sequences.
    pub fn observe_current(
        &mut self,
        execution: Execution,
        floors: &AuthorityFloors,
    ) -> Result<Observation, Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        let observation = self.inspect(execution, Readiness::Unknown)?;
        self.journal.store(&self.state)?;
        Ok(observation)
    }

    /// Sample owned tasks after containment but before their records are
    /// removed. A task that was live at the cutoff cannot supply a natural
    /// exit code, even when the engine now reports it as exited.
    #[cfg(target_os = "linux")]
    pub fn exits_before_fence(
        &mut self,
        execution: Execution,
        cutoffs: &ExitCutoffs,
    ) -> Result<Vec<(u16, u32)>, Error> {
        let Some(live) = cutoffs.live_members(self.root, execution) else {
            return Ok(Vec::new());
        };
        self.journal.healthy()?;
        let index = self.find(execution).ok_or(Error::NoEffect)?;
        let entry = &self.state.replicas[index];
        // An in-flight Start could still put a task into a group after the
        // snapshot. An exit from that task cannot be attributed to the cut.
        if entry.phase != Phase::Started || entry.pending.is_some() {
            return Ok(Vec::new());
        }
        let target = entry.target(self.root, self.namespace_owner(execution));
        let probe = self.engine.probe(&target)?;
        if !self.untracked(execution, probe.other).is_empty()
            || probe.states.contains(&EngineMember::Foreign)
        {
            return Ok(Vec::new());
        }
        Ok(natural_exits_at_cutoff(
            execution,
            entry.prefix,
            &entry.spec.containers,
            probe.states,
            live,
        ))
    }

    /// A preparer for `execution`'s images, once its organisation's engine
    /// namespace is owned by this runtime and only when the engine has one.
    pub fn image_preparer(&self, execution: Execution) -> Option<ImagePreparer> {
        let owner = self.namespace_owner(execution)?;
        Some(ImagePreparer {
            engine: self.engine.image_preparer()?,
            root: self.root,
            owner,
            execution,
        })
    }

    /// The images to keep for a while or to remove, once this runtime owns
    /// the engine namespace of its organisation.
    pub fn unused_images(&self) -> Option<UnusedImages> {
        let replicas = self.state.replicas.iter();
        let live = replicas.filter(|entry| entry.phase != Phase::Destroyed);
        let members = live.flat_map(|entry| &entry.spec.containers);
        Some(UnusedImages {
            engine: self.engine.image_preparer()?,
            root: self.root,
            owner: self.state.namespace_owner?,
            reserved: members.map(|member| member.image.as_str().into()).collect(),
        })
    }

    fn namespace_owner(&self, execution: Execution) -> Option<Execution> {
        self.state
            .namespace_owner
            .filter(|owner| owner.organisation == execution.organisation)
    }

    fn find(&self, execution: Execution) -> Option<usize> {
        self.state
            .replicas
            .iter()
            .position(|entry| entry.execution == execution)
    }

    fn destroy_pending(&self, execution: Execution) -> Option<(usize, Pending, StopChallenge)> {
        let index = self.find(execution)?;
        let pending = self.state.replicas[index].pending?;
        (pending.effect == Effect::Destroy).then_some((
            index,
            pending,
            StopChallenge {
                root: self.root,
                execution,
                stamp: pending.stamp,
            },
        ))
    }

    fn reject_destroyed(
        &self,
        execution: Execution,
        floors: &AuthorityFloors,
    ) -> Result<bool, Error> {
        if !floors.retired(execution) {
            return Ok(false);
        }
        if self
            .find(execution)
            .is_some_and(|index| self.state.replicas[index].phase != Phase::Destroyed)
        {
            return Err(Error::DestroyFloorConflict(execution));
        }
        Ok(true)
    }

    fn refresh_floors(&mut self, floors: &AuthorityFloors) -> Result<(), Error> {
        if floors.sealed.len() > MAX_REPLICAS
            || floors.destroyed.len() > MAX_REPLICAS
            || floors.slot_floors.len() > MAX_REPLICAS
        {
            return Err(Error::AuthorityFloor);
        }
        self.committed_prefix = self.committed_prefix.max(floors.sealed_through);
        for entry in &self.state.replicas {
            if entry.phase == Phase::Destroyed {
                self.execution_floors.remove(&entry.execution);
            } else if let Some(&incoming) = floors.sealed.get(&entry.execution) {
                let floor = self
                    .execution_floors
                    .entry(entry.execution)
                    .or_insert(incoming);
                *floor = (*floor).max(incoming);
            }
        }
        Ok(())
    }

    fn sealed(&self, execution: Execution, operation: OperationId) -> bool {
        self.state
            .floor
            .max(self.committed_prefix)
            .is_some_and(|floor| operation <= floor)
            || self
                .execution_floors
                .get(&execution)
                .is_some_and(|floor| operation <= *floor)
            || self.settled(execution)
    }

    fn reply(
        &mut self,
        request: Request,
        operation: &Operation,
        floors: &AuthorityFloors,
    ) -> Result<Option<Outcome>, Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        if self.reject_destroyed(request.execution, floors)? {
            return Ok(Some(Outcome::Refused(Refusal::StaleExecution)));
        }
        if self.sealed(request.execution, request.operation)
            || floors
                .sealed
                .get(&request.execution)
                .is_some_and(|floor| request.operation <= *floor)
        {
            return Ok(Some(Outcome::Refused(Refusal::OperationSealed)));
        }
        if self
            .state
            .receipts
            .get(&request.operation)
            .is_some_and(|receipt| receipt.may_ask_again(request, operation))
        {
            self.state.receipts.remove(&request.operation);
        }
        if let Some(receipt) = self.state.receipts.get(&request.operation) {
            return Ok(Some(
                if receipt.execution == request.execution && &receipt.operation == operation {
                    receipt.outcome.clone()
                } else {
                    Outcome::Refused(Refusal::OperationConflict)
                },
            ));
        }
        // A full journal still takes a stop and a destroy of each replica it
        // holds. Otherwise a full host could never be emptied.
        let full = self.full() && !operation.contains();
        if full && self.state.receipts.len() >= self.capacity.receipts + RESERVED_REFUSALS {
            return Err(Error::ReceiptCapacity);
        }
        let refusal = if request.execution.organisation != self.state.organisation {
            Some(Refusal::Ownership)
        } else if full {
            Some(Refusal::Capacity)
        } else {
            None
        };
        refusal
            .map(|refusal| self.refuse(request, operation.clone(), refusal))
            .transpose()
    }

    fn full(&self) -> bool {
        self.state.receipts.len() >= self.capacity.receipts
    }

    /// Stores the refusal, so that a repeated request gets the same answer.
    /// A stop or destroy looks again when ownership was in doubt, and adds
    /// nothing to a full journal unless it reaches the engine.
    fn refuse(
        &mut self,
        request: Request,
        operation: Operation,
        refusal: Refusal,
    ) -> Result<Outcome, Error> {
        let outcome = Outcome::Refused(refusal);
        if operation.contains() && (refusal == Refusal::Ownership || self.full()) {
            return Ok(outcome);
        }
        self.record(request, operation, outcome)
    }

    fn record(
        &mut self,
        request: Request,
        operation: Operation,
        outcome: Outcome,
    ) -> Result<Outcome, Error> {
        self.state.receipts.insert(
            request.operation,
            Receipt {
                execution: request.execution,
                operation,
                outcome: outcome.clone(),
                kind: None,
            },
        );
        self.journal.store(&self.state)?;
        Ok(outcome)
    }

    fn dispatch(
        &mut self,
        index: usize,
        request: Request,
        operation: Operation,
        effect: Effect,
        converging: bool,
    ) -> Result<Outcome, Error> {
        let pending = Pending {
            operation: request.operation,
            effect,
            stamp: Uuid::new_v4(),
            converging,
        };
        self.state.replicas[index].pending = Some(pending);
        self.record(request, operation, Outcome::Held)?;
        self.send(index, pending)
    }

    fn send(&mut self, index: usize, pending: Pending) -> Result<Outcome, Error> {
        self.journal.boundary(Boundary::Dispatch)?;
        let effect = pending.effect;
        let entry = &self.state.replicas[index];
        let namespace_owner = self.namespace_owner(entry.execution);
        let prior = (effect != Effect::Create).then_some(entry.stamp);
        let mut target = entry.target(self.root, namespace_owner);
        if effect == Effect::Create {
            target.images = self.prepared_images.as_deref();
        }
        #[cfg(target_os = "linux")]
        if effect == Effect::Start {
            target.watchdog = self.watchdog.as_deref();
        }
        match if pending.converging {
            self.engine.converge(&target, entry.stamp, effect)
        } else {
            self.engine.dispatch(&target, prior, effect)
        } {
            Ok(()) => {}
            Err(Error::NoEffect) if !pending.converging => {
                let execution = entry.execution;
                let operation = self
                    .state
                    .receipts
                    .get(&pending.operation)
                    .ok_or(Error::Journal)?
                    .operation
                    .clone();
                if effect == Effect::Create {
                    self.state.replicas.remove(index);
                } else {
                    self.state.replicas[index].pending = None;
                }
                return self.record(
                    Request {
                        execution,
                        operation: pending.operation,
                    },
                    operation,
                    Outcome::Failed(effect),
                );
            }
            Err(_) => return Ok(Outcome::Held),
        }
        self.complete(index, pending)?;
        self.journal.store(&self.state)?;
        Ok(Outcome::Applied(effect))
    }

    fn complete(&mut self, index: usize, pending: Pending) -> Result<(), Error> {
        self.state.replicas[index].complete(pending);
        // A sealed operation can still be reconciled, but cannot mint a new receipt.
        if let Some(receipt) = self.state.receipts.get_mut(&pending.operation) {
            receipt.outcome = Outcome::Applied(pending.effect);
        } else if self
            .state
            .floor
            .is_none_or(|floor| pending.operation > floor)
        {
            return Err(Error::Journal);
        }
        #[cfg(target_os = "linux")]
        if pending.effect == Effect::Destroy {
            if let Some(bindings) = self.engine.directory_bindings() {
                bindings.remove(self.state.replicas[index].execution);
            }
        }
        Ok(())
    }

    fn change(
        &mut self,
        request: Request,
        effect: Effect,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        let operation = Operation::Mutate(effect);
        if let Some(outcome) = self.reply(request, &operation, floors)? {
            if outcome == Outcome::Held {
                if let Some(index) = self.find(request.execution) {
                    if self.state.replicas[index]
                        .pending
                        .is_some_and(|pending| pending.operation == request.operation)
                    {
                        return self.retry(index);
                    }
                }
            }
            return Ok(outcome);
        }
        let Some(index) = self.find(request.execution) else {
            return self.refuse(request, operation, Refusal::StaleExecution);
        };
        let entry = &self.state.replicas[index];
        if let Some(mut pending) = entry.pending {
            if !matches!(effect, Effect::Stop | Effect::Destroy) {
                return Ok(Outcome::Held);
            }
            // Reuse the uncertain stamp. Recovery accepts only this stamp
            // and its durable predecessor, even after repeated interruptions.
            if let Some(receipt) = self.state.receipts.get_mut(&pending.operation) {
                receipt.outcome = Outcome::Superseded;
            }
            pending.operation = request.operation;
            pending.effect = effect;
            pending.converging = true;
            self.state.replicas[index].pending = Some(pending);
            self.record(request, operation, Outcome::Held)?;
            return self.send(index, pending);
        }
        let allowed = matches!(
            (entry.phase, effect),
            (Phase::Created, Effect::Start | Effect::Stop)
                | (Phase::Started, Effect::Stop)
                | (Phase::Stopped, Effect::Destroy)
        );
        if !allowed {
            return self.refuse(request, operation, Refusal::WrongPhase);
        }
        let target = entry.target(self.root, self.namespace_owner(entry.execution));
        let probe = self.engine.probe(&target);
        let Ok(probe) = probe else {
            return Ok(Outcome::Held);
        };
        if probe.states.contains(&EngineMember::Foreign) {
            return self.refuse(request, operation, Refusal::Ownership);
        }
        if effect == Effect::Start && probe.directory_authority_lost {
            return Ok(Outcome::Held);
        }
        let accounted = probe.states.len() == entry.spec.containers.len()
            && probe.states.iter().all(|member| {
                use EngineMember::*;
                if effect == Effect::Stop && probe.directory_authority_lost {
                    return matches!(member, Containable | Stopped | Missing | Removed);
                }
                match entry.phase {
                    Phase::Created => matches!(member, Prepared | Stopped),
                    Phase::Started => {
                        matches!(member, Running | Exited(_) | Stopped)
                            || (effect == Effect::Stop && *member == Containable)
                    }
                    Phase::Stopped => matches!(member, Stopped | Removed | Missing),
                    _ => false,
                }
            });
        if !accounted {
            return Ok(Outcome::Held);
        }
        // Converging stop proves task absence and an empty cgroup itself.
        let converging = probe.directory_authority_lost
            || probe.states.contains(&EngineMember::Containable)
            || (effect == Effect::Destroy
                && probe
                    .states
                    .iter()
                    .any(|member| *member != EngineMember::Stopped));
        self.dispatch(index, request, operation, effect, converging)
    }

    fn retry(&mut self, index: usize) -> Result<Outcome, Error> {
        let entry = &self.state.replicas[index];
        let pending = entry.pending.ok_or(Error::Journal)?;
        let mut target = entry.target(self.root, self.namespace_owner(entry.execution));
        if self.sealed(entry.execution, pending.operation) {
            return Ok(Outcome::Held);
        }
        if self
            .engine
            .probe(&target)
            .is_ok_and(|probe| confirms(&probe.states, entry.spec.containers.len(), pending.effect))
        {
            self.complete(index, pending)?;
            self.journal.store(&self.state)?;
            return Ok(Outcome::Applied(pending.effect));
        }
        if pending.effect == Effect::Create {
            return Ok(Outcome::Held);
        }
        if pending.converging {
            return self.send(index, pending);
        }
        target.stamp = entry.stamp;
        if self.engine.probe(&target).is_ok_and(|probe| {
            !probe.directory_authority_lost
                && probe.states.len() == entry.spec.containers.len()
                && probe
                    .states
                    .iter()
                    .all(|member| match (entry.phase, pending.effect) {
                        (Phase::Created, Effect::Start | Effect::Stop) => {
                            *member == EngineMember::Prepared
                        }
                        (Phase::Started, Effect::Stop) => {
                            matches!(member, EngineMember::Running | EngineMember::Exited(_))
                        }
                        (Phase::Stopped, Effect::Destroy) => *member == EngineMember::Stopped,
                        _ => false,
                    })
        }) {
            return self.send(index, pending);
        }
        if matches!(pending.effect, Effect::Stop | Effect::Destroy) {
            let pending = Pending {
                converging: true,
                ..pending
            };
            self.state.replicas[index].pending = Some(pending);
            self.journal.store(&self.state)?;
            return self.send(index, pending);
        }
        Ok(Outcome::Held)
    }

    fn inspect(
        &mut self,
        execution: Execution,
        readiness: Readiness,
    ) -> Result<Observation, Error> {
        let Some(index) = self.find(execution) else {
            let empty = ReplicaSpec {
                containers: Vec::new(),
            };
            let target = Target {
                root: self.root,
                execution,
                namespace_owner: self.namespace_owner(execution),
                spec: &empty,
                #[cfg(target_os = "linux")]
                directory_spec_digests: &BTreeMap::new(),
                network: None,
                stamp: Uuid::nil(),
                images: None,
                #[cfg(target_os = "linux")]
                watchdog: None,
                prefix: ObjectPrefix::CURRENT,
            };
            let foreign = self.engine.probe(&target).map_or_else(
                |_| Vec::new(),
                |probe| self.untracked(execution, probe.other),
            );
            return Ok(Observation {
                execution,
                replica: Lifecycle::Unknown,
                members: Vec::new(),
                readiness,
                held: true,
                foreign,
            });
        };
        let entry = &self.state.replicas[index];
        let target = entry.target(self.root, self.namespace_owner(entry.execution));
        let probe = self.engine.probe(&target).unwrap_or_else(|_| Probe {
            states: vec![EngineMember::Unknown; entry.spec.containers.len()],
            other: Vec::new(),
            owned_artifacts: false,
            directory_authority_lost: false,
        });
        let mut foreign: BTreeSet<_> = self.untracked(execution, probe.other).into_iter().collect();
        let correct_count = probe.states.len() == entry.spec.containers.len();
        if let Some(pending) = entry.pending {
            let confirmed = confirms(&probe.states, entry.spec.containers.len(), pending.effect);
            if confirmed {
                self.complete(index, pending)?;
            }
        }
        let entry = &mut self.state.replicas[index];
        let mut held = entry.pending.is_some() || !correct_count;
        let mut members = Vec::with_capacity(entry.spec.containers.len());
        for (position, member) in entry.spec.containers.iter().enumerate() {
            let observed = probe
                .states
                .get(position)
                .copied()
                .unwrap_or(EngineMember::Unknown);
            if observed == EngineMember::Foreign {
                foreign.insert(execution.object(entry.prefix, &member.name));
            }
            let lifecycle = match observed {
                EngineMember::Running => Lifecycle::Running,
                EngineMember::Exited(status) => Lifecycle::Exited {
                    status,
                    sequence: 0,
                },
                EngineMember::Prepared if entry.phase == Phase::Created => {
                    Lifecycle::Absent { sequence: 0 }
                }
                EngineMember::Stopped => Lifecycle::Absent { sequence: 0 },
                EngineMember::Missing | EngineMember::Removed
                    if matches!(entry.phase, Phase::Stopped | Phase::Destroyed) =>
                {
                    Lifecycle::Absent { sequence: 0 }
                }
                _ => Lifecycle::Unknown,
            };
            held |= lifecycle == Lifecycle::Unknown;
            let evidence = assign_sequence(
                lifecycle,
                &mut entry.evidence[position],
                &mut self.state.sequence,
            )?;
            members.push(MemberObservation {
                member: member.name.clone(),
                lifecycle: evidence,
            });
        }
        let replica = if held {
            Lifecycle::Unknown
        } else if members
            .iter()
            .all(|member| member.lifecycle == Lifecycle::Running)
        {
            Lifecycle::Running
        } else if members
            .iter()
            .all(|member| matches!(member.lifecycle, Lifecycle::Exited { .. }))
        {
            let status = members
                .iter()
                .filter_map(|member| match member.lifecycle {
                    Lifecycle::Exited { status, .. } if status != 0 => Some(status),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            Lifecycle::Exited {
                status,
                sequence: 0,
            }
        } else if members
            .iter()
            .all(|member| matches!(member.lifecycle, Lifecycle::Absent { .. }))
        {
            Lifecycle::Absent { sequence: 0 }
        } else {
            Lifecycle::Degraded
        };
        let replica = assign_sequence(
            replica,
            &mut entry.replica_evidence,
            &mut self.state.sequence,
        )?;
        Ok(Observation {
            execution,
            replica,
            members,
            readiness,
            held,
            foreign: foreign.into_iter().take(MAX_INVENTORY_NAMES).collect(),
        })
    }

    fn untracked(&self, execution: Execution, names: Vec<String>) -> Vec<String> {
        names
            .into_iter()
            .filter(|name| {
                name.len() <= MAX_OBJECT_NAME
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|name| {
                !self.state.replicas.iter().any(|entry| {
                    entry.execution.organisation == execution.organisation
                        && entry.phase != Phase::Destroyed
                        && entry.spec.containers.iter().any(|member| {
                            entry.execution.object(entry.prefix, &member.name) == *name
                        })
                })
            })
            .take(MAX_INVENTORY_NAMES)
            .collect()
    }
}

fn confirms(states: &[EngineMember], count: usize, effect: Effect) -> bool {
    states.len() == count
        && states.iter().all(|state| match effect {
            Effect::Create => *state == EngineMember::Prepared,
            Effect::Start => matches!(state, EngineMember::Running | EngineMember::Exited(_)),
            Effect::Stop => *state == EngineMember::Stopped,
            Effect::Destroy => *state == EngineMember::Removed,
        })
}

fn assign_sequence(
    current: Lifecycle,
    previous: &mut Lifecycle,
    sequence: &mut u64,
) -> Result<Lifecycle, Error> {
    let repeated = match (current, *previous) {
        (Lifecycle::Exited { status: new, .. }, Lifecycle::Exited { status: old, .. }) => {
            new == old
        }
        (Lifecycle::Absent { .. }, Lifecycle::Absent { .. }) => true,
        _ => false,
    };
    if repeated {
        return Ok(*previous);
    }
    *previous = match current {
        Lifecycle::Exited { status, .. } => {
            *sequence = sequence.checked_add(1).ok_or(Error::Journal)?;
            Lifecycle::Exited {
                status,
                sequence: *sequence,
            }
        }
        Lifecycle::Absent { .. } => {
            *sequence = sequence.checked_add(1).ok_or(Error::Journal)?;
            Lifecycle::Absent {
                sequence: *sequence,
            }
        }
        other => other,
    };
    Ok(*previous)
}

impl Runtime {
    fn delivery_admitted(
        &mut self,
        execution: Execution,
        project: Option<RegistryProject>,
        spec: &ReplicaSpec,
    ) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(bindings) = self.engine.directory_bindings() {
            return bindings.admits(execution, project, spec);
        }
        let _ = (execution, project);
        !spec.needs_delivery()
    }

    fn create_inner(
        &mut self,
        request: Request,
        spec: ReplicaSpec,
        network: Option<AttachedNetwork>,
        project: Option<RegistryProject>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        use sha2::{Digest, Sha256};
        let spec_bytes = match &network {
            Some(network) => serde_json::to_vec(&(&spec, network)),
            None => serde_json::to_vec(&spec),
        }
        .map_err(|_| Error::Journal)?;
        let operation = Operation::Create(Sha256::digest(&spec_bytes).into());
        let reply = self.reply(request, &operation, floors)?;
        let delivery = self.delivery_admitted(request.execution, project, &spec);
        if let Some(outcome) = reply {
            if matches!(outcome, Outcome::Applied(Effect::Create) | Outcome::Held) {
                if !delivery {
                    return Ok(Outcome::Held);
                }
                if outcome == Outcome::Held && spec.needs_delivery() {
                    if let Some(index) = self.find(request.execution) {
                        if self.state.replicas[index]
                            .pending
                            .is_some_and(|pending| pending.operation == request.operation)
                        {
                            return self.retry(index);
                        }
                    }
                }
            }
            return Ok(outcome);
        }
        let refusal = if spec_bytes.len() > MAX_SPEC_BYTES || !spec.validate() {
            Some(Refusal::InvalidSpec)
        } else if !delivery {
            Some(Refusal::UnsupportedInput)
        } else if self.state.replicas.iter().any(|entry| {
            entry.execution.same_slot(request.execution)
                && (entry.phase != Phase::Destroyed
                    || entry.execution == request.execution
                    || entry.execution.generation > request.execution.generation
                    || entry.execution.node_incarnation > request.execution.node_incarnation)
        }) {
            Some(Refusal::StaleExecution)
        } else if self.state.replicas.len() >= self.capacity.replicas {
            Some(Refusal::Capacity)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return self.record(request, operation, Outcome::Refused(refusal));
        }
        if self
            .state
            .cache_prunes
            .values()
            .any(|digest| spec.containers.iter().any(|member| &member.image == digest))
        {
            return Ok(Outcome::Refused(Refusal::PruneInFlight));
        }
        if self.engine.needs_registry_images()
            && !self.prepared_images.as_ref().is_some_and(|images| {
                spec.containers.iter().all(|member| {
                    images
                        .iter()
                        .any(|image| image.image_digest() == &member.image)
                }) && images.iter().all(|image| {
                    spec.containers
                        .iter()
                        .any(|member| image.image_digest() == &member.image)
                })
            })
        {
            return Ok(Outcome::Refused(Refusal::ImageNotPrepared));
        }
        let mut candidate = Entry {
            execution: request.execution,
            evidence: vec![Lifecycle::Unknown; spec.containers.len()],
            replica_evidence: Lifecycle::Unknown,
            exclusion: None,
            kind: None,
            spec,
            directory_spec_digests: BTreeMap::new(),
            network,
            phase: Phase::Creating,
            stamp: Uuid::nil(),
            pending: None,
            prefix: ObjectPrefix::CURRENT,
        };
        let target = candidate.target(self.root, self.namespace_owner(candidate.execution));
        let prior = self.engine.probe(&target);
        match prior {
            Ok(probe)
                if !probe.directory_authority_lost
                    && probe.states.iter().all(|state| {
                        matches!(state, EngineMember::Missing | EngineMember::Removed)
                    })
                    && probe.states.len() == candidate.spec.containers.len() => {}
            Ok(probe)
                if probe.states.iter().any(|state| {
                    matches!(
                        state,
                        EngineMember::Foreign
                            | EngineMember::Prepared
                            | EngineMember::Running
                            | EngineMember::Exited(_)
                            | EngineMember::Stopped
                    )
                }) =>
            {
                return self.record(request, operation, Outcome::Refused(Refusal::Ownership));
            }
            _ => return Ok(Outcome::Held),
        }
        if candidate.spec.needs_delivery() {
            candidate.directory_spec_digests = match self.engine.directory_spec_digests(&target) {
                Ok(digests) => digests,
                Err(_) => return Ok(Outcome::Held),
            };
        }
        let index = self.state.replicas.len();
        self.state.namespace_owner.get_or_insert(request.execution);
        self.state.replicas.push(candidate);
        self.dispatch(index, request, operation, Effect::Create, false)
    }
}

impl ContainerRuntime for Runtime {
    fn create(
        &mut self,
        request: Request,
        spec: ReplicaSpec,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        self.create_inner(request, spec, None, None, floors)
    }

    fn start(&mut self, request: Request, floors: &AuthorityFloors) -> Result<Outcome, Error> {
        self.change(request, Effect::Start, floors)
    }

    fn stop(&mut self, request: Request, floors: &AuthorityFloors) -> Result<Outcome, Error> {
        self.change(request, Effect::Stop, floors)
    }

    fn destroy(&mut self, request: Request, floors: &AuthorityFloors) -> Result<Outcome, Error> {
        self.change(request, Effect::Destroy, floors)
    }

    fn observe(
        &mut self,
        request: Request,
        readiness: Readiness,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        let operation = Operation::Observe(readiness);
        if let Some(outcome) = self.reply(request, &operation, floors)? {
            return Ok(outcome);
        }
        let observed = self.inspect(request.execution, readiness)?;
        self.record(request, operation, Outcome::Observed(observed))
    }

    fn record_attested_exclusion(
        &mut self,
        request: Request,
        proof: Option<SupervisorStopProof>,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        let operation = Operation::Attest(proof.map(SupervisorStopProof::digest));
        if let Some(outcome) = self.reply(request, &operation, floors)? {
            return Ok(outcome);
        }
        let Some((index, pending, challenge)) = self.destroy_pending(request.execution) else {
            return self.record(request, operation, Outcome::Refused(Refusal::WrongPhase));
        };
        let entry = &self.state.replicas[index];
        let target = entry.target(self.root, self.namespace_owner(request.execution));
        let exclusion = match self.engine.exclusion_inventory(&target) {
            Ok(ExclusionInventory::Absent) => ExclusionProof::Inventory,
            Ok(ExclusionInventory::Present) => {
                return Ok(Outcome::Refused(Refusal::ExclusionVisible));
            }
            Ok(ExclusionInventory::Unreachable) => {
                let Some(evidence) = proof
                    .zip(self.supervisor_key)
                    .and_then(|(proof, key)| proof.verify(&key, challenge))
                else {
                    return Ok(Outcome::Refused(Refusal::InvalidProof));
                };
                ExclusionProof::Supervisor(evidence)
            }
            Err(_) => return Ok(Outcome::Held),
        };
        self.complete(index, pending)?;
        self.state.replicas[index].exclusion = Some(exclusion);
        self.record(request, operation, Outcome::ExclusionRecorded)
    }

    fn exclusion_challenge(
        &mut self,
        execution: Execution,
        floors: &AuthorityFloors,
    ) -> Result<Option<StopChallenge>, Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        if self.reject_destroyed(execution, floors)? {
            return Ok(None);
        }
        Ok(self
            .destroy_pending(execution)
            .map(|(_, _, challenge)| challenge))
    }

    fn prune_cached_image(
        &mut self,
        request: Request,
        image: ImageDigest,
        floors: &AuthorityFloors,
    ) -> Result<Outcome, Error> {
        let operation = Operation::Prune(image.clone());
        let reply = self.reply(request, &operation, floors)?;
        if let Some(outcome) = reply {
            if outcome != Outcome::Held || !self.state.cache_prunes.contains_key(&request.operation)
            {
                return Ok(outcome);
            }
        } else {
            if self.state.replicas.iter().any(|entry| {
                entry.phase != Phase::Destroyed
                    && entry
                        .spec
                        .containers
                        .iter()
                        .any(|member| member.image == image)
            }) || self
                .state
                .cache_prunes
                .values()
                .any(|other| other == &image)
            {
                return self.record(request, operation, Outcome::Refused(Refusal::WrongPhase));
            }
            self.state
                .cache_prunes
                .insert(request.operation, image.clone());
            self.record(request, operation.clone(), Outcome::Held)?;
        }
        self.journal.boundary(Boundary::Dispatch)?;
        let outcome = match self.engine.prune(self.root, request.execution, &image) {
            Ok(PruneResult::Pruned) => Outcome::CachePruned,
            Ok(PruneResult::Failed(reason)) => Outcome::PruneFailed(reason),
            Err(_) => return Ok(Outcome::Held),
        };
        self.state.cache_prunes.remove(&request.operation);
        self.record(request, operation, outcome)
    }

    fn seal_operations_through(
        &mut self,
        through: OperationId,
        floors: &AuthorityFloors,
    ) -> Result<(), Error> {
        self.journal.healthy()?;
        self.refresh_floors(floors)?;
        if floors
            .sealed_through
            .is_none_or(|committed| committed < through)
        {
            return Err(Error::UncommittedSeal);
        }
        if self.state.floor.is_some_and(|floor| through <= floor) {
            return Ok(());
        }
        if self.state.replicas.iter().any(|entry| {
            entry
                .pending
                .is_some_and(|pending| pending.operation <= through)
        }) || self
            .state
            .cache_prunes
            .keys()
            .any(|operation| *operation <= through)
        {
            return Err(Error::UnacknowledgedOperation);
        }
        self.state.receipts.retain(|operation, _| {
            *operation > through || self.state.cache_prunes.contains_key(operation)
        });
        // Retire local tombstones only once external authority also excludes
        // the execution after a restore. Keep a tombstone with live receipts.
        self.state.replicas.retain(|entry| {
            entry.phase != Phase::Destroyed
                || !floors.retired(entry.execution)
                || self
                    .state
                    .receipts
                    .values()
                    .any(|receipt| receipt.execution == entry.execution)
        });
        self.state.floor = Some(through);
        self.journal.store(&self.state)
    }
}

#[cfg(test)]
mod tests;
