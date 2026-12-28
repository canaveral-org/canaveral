//! Snapshots of volumes, and new volumes made from them.
//!
//! A snapshot belongs to its project and not to its volume, so it outlives
//! the volume. Its data stays on the node that made it. The node repeats its
//! work until control has the answer: making and removing a snapshot are
//! idempotent under the snapshot's engine ID.

use crate::{
    engine_uuid, NodeActor, Object, ProjectScope, Timestamp, Version, VolumeSnapshotCopy,
    VolumeSnapshotCopyData,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// A node with this inventory feature can make, restore and remove snapshots.
pub const VOLUME_SNAPSHOT_FEATURE: &str = "volume_snapshot";
/// It also sees what a service writes during the copy, so writes only wait
/// while it reads the last of that.
pub const VOLUME_SNAPSHOT_FOLLOW_FEATURE: &str = "volume_snapshot_follow";
/// Volumes that can be filled from one snapshot at a time.
pub const MAX_SNAPSHOT_RESTORES: usize = 8;
/// Thirty days.
pub const MAX_SNAPSHOT_HOURS: u16 = 720;
pub const MAX_SNAPSHOTS_KEPT: u16 = 90;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeSnapshotState {
    Creating,
    Ready,
    Failed,
    Deleting,
}

/// Why there is no snapshot. The volume and its service go on as before.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeSnapshotFailure {
    NoRoom,
    /// The service would have waited longer than allowed.
    PauseTooLong,
    /// Nothing has used the volume yet, so there is no data to keep.
    VolumeUnused,
    /// The volume got another writer or size while it was copied.
    VolumeChanged,
    /// The node could not make it. Its log says why.
    NodeFailed,
    /// The node is gone, and the data with it.
    NodeLost,
}

/// The volume a snapshot was taken of, with the name it had then.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotSource {
    pub id: Uuid,
    pub name: String,
    /// It held the data of a database. Whoever may not change databases must
    /// not get at that data through the snapshot.
    pub database: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotResult {
    pub taken_at: Timestamp,
    /// The room it counts for on its node.
    pub stored_bytes: u64,
    /// It shares blocks with the volume until either changes.
    pub shares_data: bool,
    /// How long writes waited. None when nothing used the volume.
    pub paused_milliseconds: Option<u64>,
    pub took_seconds: u64,
}

/// How often a volume gets a snapshot by itself, and how many of those stay.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotTimes {
    pub every_hours: u16,
    pub keep: u16,
}

impl Default for VolumeSnapshotTimes {
    fn default() -> Self {
        Self {
            every_hours: 24,
            keep: 7,
        }
    }
}

impl VolumeSnapshotTimes {
    pub fn valid(self) -> bool {
        (1..=MAX_SNAPSHOT_HOURS).contains(&self.every_hours)
            && (1..=MAX_SNAPSHOTS_KEPT).contains(&self.keep)
    }
}

/// The last snapshot of a schedule that did not work.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotProblem {
    pub at: Timestamp,
    pub reason: VolumeSnapshotFailure,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotSchedule {
    pub every_hours: u16,
    /// Snapshots that people made do not count, and always stay.
    pub keep: u16,
    /// In the past while the node cannot make one. It then makes one, not
    /// one for each time it missed.
    pub next_at: Timestamp,
    /// When the last good one was started.
    pub last_ready_at: Option<Timestamp>,
    pub problem: Option<VolumeSnapshotProblem>,
}

impl VolumeSnapshotSchedule {
    /// One that failed is tried again after an hour.
    pub fn due_at(&self) -> Timestamp {
        self.problem.map_or(self.next_at, |problem| {
            self.next_at.min(problem.at.saturating_add(60 * 60))
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshot {
    pub id: Uuid,
    pub project: ProjectScope,
    pub version: Version,
    pub volume: VolumeSnapshotSource,
    pub node_id: Uuid,
    /// The size of the volume, and of every volume made from this.
    pub size_bytes: u64,
    pub state: VolumeSnapshotState,
    pub created_at: Timestamp,
    pub result: Option<VolumeSnapshotResult>,
    pub failure: Option<VolumeSnapshotFailure>,
    /// The schedule of the volume made it, and removes it in time.
    #[serde(default)]
    pub scheduled: bool,
    /// The node that made it is gone. It lives on in its copies.
    #[serde(default)]
    pub node_lost: bool,
    #[serde(default)]
    pub copies: Vec<VolumeSnapshotCopy>,
}

/// What control keeps beside a snapshot for as long as its data exists.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotData {
    pub node: NodeActor,
    /// The copy of the volume it is made from.
    pub copy_id: Uuid,
    pub reserved_bytes: u64,
    /// The volumes being filled from it. It stays until they are.
    pub restores: BTreeSet<Uuid>,
    /// The node that made it has nothing of it any more, and is charged
    /// nothing for it. Only copies are left.
    #[serde(default)]
    pub removed: bool,
    /// By the node that keeps each.
    #[serde(default)]
    pub copies: BTreeMap<Uuid, VolumeSnapshotCopyData>,
}

/// The longest that a snapshot may hold back the writes of a service. A
/// larger volume on a slow disk needs its service stopped for one.
pub const MAX_SNAPSHOT_PAUSE_SECONDS: u64 = 30;

/// What a snapshot takes, before anyone asks for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSnapshotPreview {
    pub block: Option<VolumeSnapshotBlock>,
    pub needed_bytes: u64,
    /// What it counts for until it is ready. There has to be room for this.
    pub reserved_bytes: u64,
    pub copy_seconds: u64,
    /// How long writes would wait. None when nothing uses the volume.
    pub pause_seconds: Option<u64>,
    /// After this long the snapshot gives up, so that the service continues.
    pub max_pause_seconds: u64,
    /// The times come from an earlier snapshot on that node, not from a
    /// careful assumption.
    pub measured: bool,
}

/// Why a volume cannot get a snapshot now.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeSnapshotBlock {
    /// The volume is not whole, is being deleted or is not on a node yet.
    VolumeNotReady,
    /// Nothing has used the volume yet.
    VolumeUnused,
    SnapshotInProgress,
    NodeUnavailable,
    /// The node runs software that cannot make snapshots.
    NodeOutdated,
    NodeFull,
    /// The project or its organisation has no room left.
    OverQuota,
}

/// What a node has to do for one snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VolumeSnapshotTask {
    /// Copy the volume, with whatever writer it has now.
    Create {
        volume: Object,
        copy_id: Uuid,
    },
    Remove,
    /// Fetch a sealed copy from the node that has the snapshot, and check it.
    Receive {
        copy_id: Uuid,
        source: NodeActor,
    },
    /// Remove a copy, or what there is of it.
    Discard {
        copy_id: Uuid,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VolumeSnapshotJob {
    pub object: Object,
    pub task: VolumeSnapshotTask,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum VolumeSnapshotReport {
    Created {
        result: VolumeSnapshotResult,
    },
    /// Nothing of it is left on the node.
    Failed {
        failure: VolumeSnapshotFailure,
    },
    Removed,
}

/// The snapshot's name in the engine, where public IDs of different projects
/// could meet.
pub fn volume_snapshot_engine_id(object: Object) -> Uuid {
    engine_uuid(&("volume-snapshot-v1", object))
}

pub const fn volume_snapshot_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: crate::Collection::VolumeSnapshots { project },
        id,
    }
}
