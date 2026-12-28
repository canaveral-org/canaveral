//! Copies of a snapshot on other machines of the cluster.
//!
//! A snapshot is on the same disk as its volume, so it goes with that disk.
//! A copy is on another node, sealed with a key that this node does not keep.
//! It counts as a copy only after the node has opened and compared all of it.

use crate::{NodeActor, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A node with this inventory feature can send, keep and restore copies.
pub const VOLUME_SNAPSHOT_COPY_FEATURE: &str = "volume_snapshot_copy";
/// Each copy is on a node of its own.
pub const MAX_SNAPSHOT_COPIES: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeSnapshotCopyState {
    Copying,
    /// The node opened and compared all of it.
    Ready,
    Failed,
    Removing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeSnapshotCopyFailure {
    NoRoom,
    /// Its data is not what was sent.
    Damaged,
    /// The node could not keep it. Its log says why.
    NodeFailed,
    /// The node is gone, and the copy with it.
    NodeLost,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotCopy {
    pub node_id: Uuid,
    pub state: VolumeSnapshotCopyState,
    pub created_at: Timestamp,
    /// The room it counts for, once it is whole.
    pub stored_bytes: Option<u64>,
    /// When all of it was last opened and compared.
    pub checked_at: Option<Timestamp>,
    pub failure: Option<VolumeSnapshotCopyFailure>,
}

/// What control keeps of a copy for as long as its data exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotCopyData {
    /// A second copy on the same node gets another ID, so that a late answer
    /// about the first one says nothing about it.
    pub id: Uuid,
    pub node: NodeActor,
    pub reserved_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VolumeSnapshotCopyReport {
    /// All of it is on the disk, opened and compared.
    Stored {
        stored_bytes: u64,
    },
    /// Nothing of it is left on the node.
    Failed {
        failure: VolumeSnapshotCopyFailure,
    },
    Removed,
}

/// The most room a sealed copy can take. Every 4 MiB carries its digest and
/// its seal, and the front names the snapshot. Empty parts are left out.
pub const fn sealed_copy_bytes(size_bytes: u64) -> u64 {
    size_bytes
        .saturating_add(size_bytes.div_ceil(4 << 20).saturating_mul(64))
        .saturating_add(64 << 10)
}
