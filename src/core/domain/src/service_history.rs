//! The earlier settings of a service, kept so that it can go back to them.

use crate::permanent::PermanentSpec;
use canaveral_domain_container::ServiceImages;
use canaveral_domain_foundation::{Timestamp, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How many earlier versions of a service's settings are kept.
pub const MAX_SERVICE_VERSIONS: usize = 10;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ServiceChangeActor {
    /// The name stays readable after the account is gone.
    Person {
        account_id: Uuid,
        display_name: String,
    },
    ProjectKey {
        key_id: Uuid,
    },
}

/// How one version of the settings came to be, and whether it worked. Both
/// are unknown for settings from before versions were kept.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_by: Option<ServiceChangeActor>,
    /// Every copy was ready when the settings were replaced, or when the
    /// service was stopped or scaled before that.
    pub was_ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeptServiceVersion {
    pub generation: Version,
    pub change: ServiceChange,
    pub spec: PermanentSpec,
    /// The exact images it ran, once they had been resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ServiceImages>,
}

/// The stored record of one service. Its current settings are in the
/// resource itself.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceHistory {
    pub current: ServiceChange,
    /// Oldest first.
    pub versions: Vec<KeptServiceVersion>,
}

/// What `listServiceVersions` answers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceVersions {
    pub generation: Version,
    #[serde(flatten)]
    pub change: ServiceChange,
    /// Newest first.
    pub versions: Vec<ServiceVersion>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceVersion {
    pub generation: Version,
    #[serde(flatten)]
    pub change: ServiceChange,
    pub spec: PermanentSpec,
    pub missing_volumes: Vec<Uuid>,
}
