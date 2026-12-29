//! Moving a volume to another node.
//!
//! Control keeps one current [`VolumeCopy`] per volume and only that copy can
//! be granted a writer. A move keeps a second copy beside it, in its own
//! record, which nothing can attach. One committed switch exchanges the two.

use crate::{Fingerprint, NodeActor, Object, Timestamp, Version, VolumeCopy, VolumeEngineFloor};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A node with this inventory feature can send and receive a moving volume.
pub const VOLUME_MOVE_FEATURE: &str = "volume_move";
/// How long the previous copy is kept unless the request says otherwise.
pub const VOLUME_MOVE_KEEP_SECONDS: u64 = 7 * 24 * 60 * 60;
pub const MAX_VOLUME_MOVE_KEEP_SECONDS: u64 = 365 * 24 * 60 * 60;
/// Failed attempts at the last part after which the service goes back.
pub const MAX_VOLUME_MOVE_FAILURES: u8 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeMovePhase {
    /// The service runs while the first copy is made.
    Copying,
    /// The service is stopped for the last difference.
    Finishing,
    /// The volume is on its new node. The previous copy is kept.
    Keeping,
    /// The copy that is not the volume is being removed. That waits while the
    /// volume itself is not there.
    Removing,
    Ended,
}

impl VolumeMovePhase {
    pub const ALL: [Self; 5] = [
        Self::Copying,
        Self::Finishing,
        Self::Keeping,
        Self::Removing,
        Self::Ended,
    ];

    /// The volume has not switched and still might.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Copying | Self::Finishing)
    }
}

/// The second copy of move `id`, which the caller named, so that a repeated
/// request makes the same copy.
pub fn volume_move_copy_id(object: Object, id: Uuid) -> Uuid {
    crate::storage::engine_uuid(&("volume-move-copy-v1", object, id))
}

/// Why a volume stayed where it was.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeMoveFailure {
    Cancelled,
    SourceFailed,
    TargetFailed,
    TargetFull,
    ChecksumMismatch,
    TimedOut,
}

/// Why a volume cannot move to a node, or its service cannot stop for it yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeMoveBlock {
    /// An earlier move still holds a second copy.
    MoveInProgress,
    /// A snapshot of the volume is being made.
    SnapshotInProgress,
    /// The volume is not whole, is being deleted or is not on a node yet.
    VolumeNotReady,
    /// Only a volume pinned to one worker node can move, and not one that
    /// holds a database's data.
    PlacementUnsupported,
    SameNode,
    NodeNotFound,
    /// The node cannot hold volumes and services of this organisation.
    NodeUnsuitable,
    /// The node is away, draining, fenced or not on the cluster network.
    NodeUnavailable,
    SourceUnavailable,
    /// The volume's node or the new one runs software that cannot move volumes.
    NodeOutdated,
    NodeFull,
    /// A service uses several volumes, which would have to move together.
    SeveralVolumes,
    /// The node has no room for a service of the volume or cannot run it.
    ServiceDoesNotFit,
}

/// What the first copy took.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMoveFirstCopy {
    pub sent_bytes: u64,
    pub seconds: u64,
}

/// The part of a move that anyone who may read the volume sees.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMoveStatus {
    pub id: Uuid,
    pub from_node_id: Uuid,
    pub to_node_id: Uuid,
    pub phase: VolumeMovePhase,
    /// Whether the volume switched to the new node.
    pub moved: bool,
    pub failure: Option<VolumeMoveFailure>,
    /// Why the service has not been stopped although the first copy is done.
    pub waiting: Option<VolumeMoveBlock>,
    pub first_copy: Option<VolumeMoveFirstCopy>,
    /// How long the services will be down, as well as it is known now.
    pub downtime_seconds: u64,
    pub keep_seconds: u64,
    /// On the cluster clock, once the previous copy is being kept.
    pub remove_at: Option<Timestamp>,
}

/// The source's word for what it sent while nothing was attached.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMoveProof {
    pub epoch: Version,
    pub digest: Fingerprint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMove {
    pub object: Object,
    pub from: NodeActor,
    pub to: NodeActor,
    pub status: VolumeMoveStatus,
    /// The copy that is not the volume: the new one until the switch and the
    /// previous one after it.
    pub other: Option<VolumeCopy>,
    /// The digest of the secret the target shows the source.
    pub access: Option<Fingerprint>,
    pub sent: Option<VolumeMoveProof>,
    pub received: Option<Fingerprint>,
    pub failures: u8,
    /// A person gave the second copy up, even as the last one.
    pub given_up: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeMovePass {
    First,
    Final,
}

/// What a node says about its half of a move.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VolumeMoveReport {
    /// The target is about to connect with this secret's digest.
    Access {
        digest: Fingerprint,
    },
    /// The target holds everything the source had while the service ran.
    FirstCopied {
        sent_bytes: u64,
        seconds: u64,
    },
    /// The source sent its final content.
    Sent {
        proof: VolumeMoveProof,
    },
    /// The target stored that content and read it back.
    Received {
        digest: Fingerprint,
    },
    Failed {
        failure: VolumeMoveFailure,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeMoveSide {
    Source,
    Target,
}

/// One node's half of a pass that may run now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeMoveJob {
    pub id: Uuid,
    pub side: VolumeMoveSide,
    pub pass: VolumeMovePass,
    /// The node of the other half.
    pub peer: NodeActor,
    pub floor: VolumeEngineFloor,
    pub engine_consumer: Uuid,
    pub access: Option<Fingerprint>,
}

/// A move that is not over, as control drives it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMoveStep {
    pub object: Object,
    pub id: Uuid,
    pub phase: VolumeMovePhase,
    pub downtime_seconds: u64,
    /// Whether [`VolumeMovePhase`] or what it waits for would change now.
    pub due: bool,
}

/// What a move would do, before anyone asks for it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeMovePreview {
    pub block: Option<VolumeMoveBlock>,
    /// Neither this nor `services` is told to a key that cannot read the
    /// project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// The services that stop, by ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<Vec<Uuid>>,
    /// The first copy, with the services running.
    pub copy_seconds: u64,
    /// From the stop of the services until they may start again.
    pub downtime_seconds: u64,
}
