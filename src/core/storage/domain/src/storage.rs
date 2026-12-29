use crate::{NodeActor, Object, PermanentManager, PermanentWork, ProjectScope, Version};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// The engine Canaveral is asked to provision for a project.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseEngine {
    Postgresql,
    Sqlite,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseSpec {
    pub name: String,
    pub engine: DatabaseEngine,
}

/// A committed database declaration and its requested service binding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Database {
    pub id: Uuid,
    pub project: ProjectScope,
    pub version: Version,
    pub spec: DatabaseSpec,
    pub service_id: Option<Uuid>,
}

pub const fn database_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: crate::Collection::Databases { project },
        id,
    }
}

pub const MAX_VOLUME_BYTES: u64 = 1 << 40;
pub const PROJECT_VOLUME_BYTES: u64 = 4 << 40;
pub const ORGANISATION_VOLUME_BYTES: u64 = 16 << 40;
pub const MAX_NODE_VOLUME_COPIES: usize = 1_024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Volume,
    Bucket,
    Database,
    Share,
    Image,
    Snapshot,
    Backup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VolumePlacement {
    Local { node_id: Uuid },
    Scheduled,
    Replicated { copies: u16 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSpec {
    /// Empty only in rows and log entries from before volumes had names. A
    /// volume that is read always has one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub size_bytes: u64,
    pub placement: VolumePlacement,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeState {
    Desired,
    Deleting,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeCondition {
    AllocationPending,
    ProvisionPending,
    GrowthPending,
    DeletionPending,
    AttachmentPending,
    DetachUnconfirmed,
    Unavailable,
    EngineRefused,
    StaleCopy,
    ManagementDrift,
    NearlyFull,
    /// The disk of its node has no room for the volume, or for its growth.
    NodeFull,
    RestorePending,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeObservation {
    pub copy_id: Uuid,
    pub size_bytes: Option<u64>,
    pub attached: bool,
}

/// What the filesystem in a volume last reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeUsage {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

impl VolumeUsage {
    /// Less than a tenth free.
    pub fn nearly_full(&self) -> bool {
        self.available_bytes < self.total_bytes / 10
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct Volume {
    pub id: Uuid,
    pub project: ProjectScope,
    pub spec: VolumeSpec,
    pub generation: Version,
    pub version: Version,
    pub state: VolumeState,
    #[serde(default)]
    pub managed_by: PermanentManager,
    #[serde(default)]
    pub drift: Option<PermanentManager>,
    pub observed: Option<VolumeObservation>,
    #[serde(default)]
    pub usage: Option<VolumeUsage>,
    /// The snapshot that the volume was filled from when it was made.
    #[serde(default)]
    pub restored_from: Option<Uuid>,
    #[serde(default)]
    pub snapshot_schedule: Option<crate::VolumeSnapshotSchedule>,
    pub conditions: Vec<VolumeCondition>,
    /// The last move to another node, and how far it is.
    #[serde(default, rename = "move", skip_serializing_if = "Option::is_none")]
    pub relocation: Option<crate::VolumeMoveStatus>,
}

impl Serialize for Volume {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Volume {
    /// A row from before volumes had names gets the name its ID gives it.
    /// Every voter derives the same one, whenever it upgrades.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut volume = Self::deserialize(deserializer)?;
        if volume.spec.name.is_empty() {
            volume.spec.name = default_volume_name(volume.id);
        }
        Ok(volume)
    }
}

const DEFAULT_NAME: &str = "volume-";
const ID_LENGTH: usize = 32;

/// The name of a volume that was not given one. The whole ID, because a part
/// of it can be the same for the IDs that one machine makes.
pub fn default_volume_name(id: Uuid) -> String {
    format!("{DEFAULT_NAME}{}", id.simple())
}

/// Whether `name` has the form of a default name of another volume. Volumes
/// from before names have no name row, so only this keeps theirs free.
pub fn reserved_volume_name(name: &str, id: Uuid) -> bool {
    name != default_volume_name(id)
        && name.strip_prefix(DEFAULT_NAME).is_some_and(|rest| {
            rest.len() == ID_LENGTH
                && rest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeExposure {
    Descriptor,
    Path,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeAttachment {
    pub work: PermanentWork,
    pub attached: bool,
    pub first_dispatch: Option<Version>,
    pub refused_without_holder: bool,
    pub exposure: Option<VolumeExposure>,
    pub held: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeCopy {
    pub id: Uuid,
    pub node: NodeActor,
    pub reserved_bytes: u64,
    /// The engine's name for this copy when it is not [`volume_engine_id`].
    /// An engine never takes a deleted name back, and a volume may return to
    /// a node it left, so every copy that a move makes has its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_id: Option<Uuid>,
    pub engine_generation: Version,
    pub engine_consumer: Uuid,
    pub provision_started: bool,
    pub provisioned: bool,
    pub ownership_uncertain: bool,
    pub refusal: Option<VolumeRefusal>,
    pub stale: bool,
    pub answered_epoch: Option<Version>,
    pub observed_bytes: Option<u64>,
    pub observed_sequence: Version,
    pub epoch: Version,
    pub attachment: Option<VolumeAttachment>,
    pub dispatch: Option<VolumeDispatch>,
    /// The node had no room to do `dispatch`. It keeps trying.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_room: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeRefusal {
    Missing,
    Unowned,
    OwnershipMismatch,
    Rejected,
    NeverAttached,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum VolumeEvent {
    Provisioned {
        size_bytes: u64,
    },
    Grown {
        size_bytes: u64,
    },
    Attached,
    Detached {
        proof_id: Option<Uuid>,
    },
    DetachUnknown,
    Refused {
        reason: VolumeRefusal,
    },
    /// The node's disk is full. Nothing changed on it and the operation stays
    /// open, so this is no answer to it.
    NoRoom,
    Deleted,
    Observed {
        state: VolumeEngineState,
        size_bytes: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeReport {
    pub operation_id: Version,
    pub copy_id: Uuid,
    pub generation: Version,
    pub epoch: Version,
    pub sequence: Version,
    pub consumer: Option<PermanentWork>,
    pub event: VolumeEvent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeAllocation {
    pub node: NodeActor,
    pub ledger_revision: Version,
    pub volume_version: Version,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeAccess {
    Ready,
    RequiresAttachment,
    Blocked(crate::ErrorCode),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VolumeRequirements {
    pub node: Option<NodeActor>,
    pub access: VolumeAccess,
}

pub const fn volume_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: crate::Collection::Volumes { project },
        id,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeEngineState {
    Ready,
    AttachedLive,
    AttachedUncertain,
    Missing,
    OwnershipMismatch,
    Unowned,
    Deleted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum VolumeOperation {
    Provision,
    Grow,
    Attach { exposure: VolumeExposure },
    Detach,
    ResolveDetach { proof_id: Uuid },
    Delete,
    Observe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeDispatch {
    pub engine_generation: Version,
    pub engine_consumer: Uuid,
    pub operation_id: Version,
    pub generation: Version,
    pub epoch: Version,
    pub consumer: Option<PermanentWork>,
    pub operation: VolumeOperation,
    pub proof_id: Option<Uuid>,
    /// The engine's name of the snapshot that a new volume is filled from
    /// before its provision is reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Uuid>,
    /// The committed target size for Provision and Grow.
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeEngineFloor {
    pub volume_id: Uuid,
    pub copy_id: Uuid,
    pub generation: Version,
    /// The current committed attachment epoch for dispatch authorization.
    pub epoch: Version,
    pub deleted: bool,
    /// Attach also requires a matching outstanding dispatch.
    pub attach_authorized: bool,
    /// The last engine-confirmed epoch. Pass this minimum to engine open.
    pub answered_epoch: Option<Version>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeEngineFloorPage {
    pub revision: Version,
    pub items: Vec<VolumeEngineFloor>,
    pub next_after: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeRecovery {
    pub copy_id: Uuid,
    pub epoch: Version,
    pub stale: bool,
    pub held: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeRecoveryAction {
    ClearHold,
    Discard,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeRecoveryAudit {
    pub actor: Uuid,
    pub object: Object,
    pub node: NodeActor,
    pub copy_id: Uuid,
    pub epoch: Version,
    pub at: crate::Timestamp,
    pub action: VolumeRecoveryAction,
}

/// The engine namespace includes the project because public volume UUIDs
/// can repeat across projects on the same host.
pub fn volume_engine_id(object: Object) -> Uuid {
    engine_uuid(&("volume-engine-v1", object))
}

/// The engine's name for a copy that a move makes.
pub fn moved_volume_engine_id(object: Object, copy_id: Uuid) -> Uuid {
    engine_uuid(&("volume-engine-v2", object, copy_id))
}

impl VolumeCopy {
    /// The name this copy has in its node's engine and floors.
    pub fn engine_volume(&self, object: Object) -> Uuid {
        self.engine_id.unwrap_or_else(|| volume_engine_id(object))
    }
}

/// This identifies a proof; it grants no authority until BeginVolumeOperation
/// verifies the committed stop and returns the proof ID in its dispatch.
pub fn volume_detach_proof_id(object: Object, copy: &VolumeCopy) -> Option<Uuid> {
    let attachment = copy.attachment?;
    (attachment.exposure == Some(VolumeExposure::Path)).then(|| {
        engine_uuid(&(
            "volume-detach-v1",
            copy.engine_volume(object),
            copy.id,
            copy.engine_generation,
            copy.epoch,
            attachment.work,
        ))
    })
}

pub fn volume_consumer_id(work: PermanentWork) -> Uuid {
    engine_uuid(&work)
}

pub(crate) fn engine_uuid(identity: &impl Serialize) -> Uuid {
    let identity = serde_json::to_vec(identity).expect("serializable engine identity");
    let hash = crate::Fingerprint::of(&identity);
    Uuid::from_bytes(hash.bytes()[..16].try_into().expect("fixed length"))
}
