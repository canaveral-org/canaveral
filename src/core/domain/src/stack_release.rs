//! Stored release intent, service-version references and installation progress.

use crate::{model::Mutation, permanent::PermanentSpec, service_history::ServiceChangeActor};
use canaveral_domain_foundation::{
    ErrorCode, Fingerprint, Object, ProjectScope, Timestamp, Version,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_STACK_RELEASES: usize = 10;
pub const MAX_RELEASE_SERVICES: usize = 64;
pub const MAX_RELEASE_RESOURCES: usize = 64;

/// Desired settings in the order in which the stack file declares its services.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseTarget {
    /// The current service, or the ID to use if the name is free.
    pub service: Uuid,
    /// The project admin explicitly chose to take over this unmanaged service.
    #[serde(default)]
    pub adopt: bool,
    #[serde(default)]
    pub overwrite: bool,
    pub spec: PermanentSpec,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum StackReleaseAction {
    /// Installs the declared services and resources in one committed plan.
    Apply {
        intent: Uuid,
        services: Vec<StackReleaseTarget>,
        removals: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirm: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        resources: Vec<StackReleaseResource>,
    },
    /// A missing release number means the previous completely installed release.
    RollBack {
        to: Option<Version>,
        remove: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        confirm: bool,
    },
    /// Install or check the next service. The position excludes stale retries.
    Advance {
        number: Version,
        position: u16,
        #[serde(default)]
        epoch: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseMember {
    pub name: String,
    /// The service history that owns the pinned settings.
    pub service: Uuid,
    pub revision: Version,
    /// The pinned image digest by container name when listing releases.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, String>,
    #[serde(default)]
    pub adopt: bool,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub expected_state: Option<Fingerprint>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackRelease {
    pub stack: String,
    pub number: Version,
    /// Set on replies while the last fully installed release still matches the stack.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
    pub created_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<ServiceChangeActor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored_from: Option<Version>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_of: Option<Version>,
    /// Correlates repeated applies of the same file and options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<Uuid>,
    pub services: Vec<StackReleaseMember>,
    pub changed_services: Vec<String>,
    /// Services added after the release that rollback leaves with the stack.
    pub kept_services: Vec<String>,
    pub removed_services: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupted_services: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub room_risks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub room_unknown: Vec<String>,
    pub result: StackReleaseResult,
    /// The current wait, populated when reading an installing release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<StackReleasePending>,
    /// State changes of the installation, in commit order.
    pub steps: Vec<StackReleaseStep>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleasePending {
    pub reason: StackReleasePendingReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackReleasePendingReason {
    StartingStep,
    StoppingCopies,
    MovingVolume,
    PullingImages,
    StartingCopy,
    Readiness,
    ExtraCapacity,
    ExecutorCapacity,
    ExecutorSlotHeld,
    Removal,
    Restoring,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseStep {
    pub service: String,
    pub at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<ServiceChangeActor>,
    pub action: StackReleaseStepAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackReleaseStepAction {
    Started,
    Parking,
    WaitingForRoom,
    Installed,
    Removed,
    DeletionPending,
    Restoring,
    Restored,
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StackReleaseResult {
    Installing {
        position: u16,
    },
    Installed,
    Replaced {
        number: Version,
        at: Timestamp,
        by: Option<ServiceChangeActor>,
    },
    Stopped {
        service: String,
        reason: ErrorCode,
        #[serde(rename = "recoveryError", skip_serializing_if = "Option::is_none")]
        recovery_error: Option<ErrorCode>,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseHistory {
    /// When the last resource managed by this stack went away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_at: Option<Timestamp>,
    pub releases: Vec<StackRelease>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseProgress {
    pub waiting: Option<StackReleaseWait>,
    pub recovering: Option<ErrorCode>,
    pub deadline: Option<Timestamp>,
    pub room_since: Option<Timestamp>,
    /// The latest progress, or the latest observation during final readiness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_at: Option<Timestamp>,
    pub epoch: u64,
    pub parked: BTreeMap<Uuid, Fingerprint>,
    pub restoring_donors: bool,
    pub donor_wait: Option<StackReleaseWait>,
    pub removing: Option<Object>,
    /// A changed service whose readiness is being checked after the last step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finishing: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseActive {
    pub cursor: StackReleaseCursor,
    pub progress: StackReleaseProgress,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseCursor {
    pub project: ProjectScope,
    pub name: String,
    pub number: Version,
    pub position: u16,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseWait {
    pub service: Uuid,
    pub generation: Version,
    /// False while control is still releasing the stopped copy.
    pub installed: bool,
    /// Number of individual executions that proved readiness during this step.
    #[serde(default)]
    pub ready: u16,
    #[serde(default)]
    pub attempted: bool,
    #[serde(default)]
    pub room_blocked: bool,
    #[serde(default)]
    pub settling: BTreeMap<u16, StackReadyCopy>,
    #[serde(default)]
    pub proven: BTreeMap<u16, Version>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub downloaded: BTreeMap<u16, u64>,
    /// When progress stopped outside image pulls and the readiness window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<Timestamp>,
    /// Only a service created by this step can be removed after a failed start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
    /// The earlier version to restore if this service fails. Held only
    /// during the active step, in the executing service's history.
    pub fallback: Option<Version>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReadyCopy {
    pub permit: Version,
    pub exits: u32,
    pub restarts: u32,
    pub since: Timestamp,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseWork {
    pub resources: Vec<StackReleaseResource>,
    pub transfers: Vec<StackVolumeTransfer>,
    pub removals: BTreeMap<String, Fingerprint>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackVolumeTransfer {
    pub donor: StackReleaseMember,
    pub receiver: String,
}

/// A route or volume operation, including an optional management change.
/// The release validates the allowed mutations and project before keeping it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StackReleaseResource {
    pub name: String,
    pub object: Object,
    pub operations: Vec<Mutation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_state: Option<Fingerprint>,
}
