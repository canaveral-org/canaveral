//! Every adjustable setting, with our default. A feature adds a setting to
//! [`registry!`] below and nowhere else: the API, CLI and Console show it
//! from this list.
//!
//! Safety rules, such as signature checks, keeping projects apart and access
//! rights, are never settings.
//!
//! Voters may run different versions of this list while they apply the same
//! log entry. A choice is therefore checked against the list before it is
//! proposed, and read back through it afterwards. Applying a change only
//! compares it with stored state. Enrolling a machine and keeping paused
//! microVMs also read effective settings during apply. Changes to the
//! definitions they use require a new command rule and stored-state format.

use crate::{
    ErrorCode, MAX_API_INTEGER, NodeBudgets, NodeRoles, ProjectScope, Resources, Timestamp, Version,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
};
use uuid::Uuid;

/// The levels where a setting can be changed. Never per project and per
/// machine, so two values cannot compete.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    ClusterOnly,
    ClusterAndMachine,
    ClusterAndProject,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    None,
    MillicoresAndBytes,
    Days,
    Percent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TakesEffect {
    /// For machines that join after the change.
    NewJoins,
    /// After the next reconciliation or operation, without a restart.
    Live,
    /// The part of Canaveral that uses it is not there yet.
    NotUsedYet,
}

/// The type of a setting with our default and the allowed range.
pub enum Kind {
    Integer {
        default: u64,
        minimum: u64,
        maximum: u64,
    },
    /// Different public IPv4 addresses, at least one.
    PublicAddresses {
        default: &'static [Ipv4Addr],
        maximum: usize,
    },
    /// The control role and any set of host roles.
    NodeRoles { default: NodeRoles },
    /// Joining checks the budgets against the machine's own capacity too.
    NodeBudgets {
        default: NodeBudgets,
        maximum: Resources,
    },
}

pub struct Setting {
    pub key: &'static str,
    pub name: &'static str,
    pub explanation: &'static str,
    pub unit: Unit,
    pub scope: Scope,
    pub takes_effect: TakesEffect,
    pub kind: Kind,
}

// The assertion runs when this crate compiles, so every CI build refuses a
// setting without a name, an explanation, a default or a range.
macro_rules! registry {
    ($($name:ident = $definition:expr;)+) => {
        $(
            pub static $name: Setting = $definition;
            const _: () = {
                #[allow(clippy::declare_interior_mutable_const, reason = "the constant only checks the definition")]
                const CHECKED: &Setting = &$definition;
                assert!(
                    complete(CHECKED),
                    concat!(
                        stringify!($name),
                        " needs a key, a name, an explanation and a default within its range"
                    )
                );
            };
        )+

        /// Every setting, in the order it is shown.
        pub static SETTINGS: &[&Setting] = &[$(&$name),+];
    };
}

/// The largest join budget the API can carry.
pub const LARGEST_BUDGET: Resources = Resources {
    cpu_millicores: MAX_API_INTEGER,
    memory_bytes: MAX_API_INTEGER,
    disk_bytes: MAX_API_INTEGER,
    gpu_memory_bytes: MAX_API_INTEGER,
};

const ZERO_RESOURCES: Resources = Resources {
    cpu_millicores: 0,
    memory_bytes: 0,
    disk_bytes: 0,
    gpu_memory_bytes: 0,
};

registry! {
    JOIN_ROLES = Setting {
        key: "machine_join.roles",
        name: "Roles of a joining machine",
        explanation: "Roles given to a joining machine when its join token does not supply roles.",
        unit: Unit::None,
        scope: Scope::ClusterOnly,
        takes_effect: TakesEffect::NewJoins,
        kind: Kind::NodeRoles {
            default: NodeRoles { control: false, host: BTreeSet::new() },
        },
    };
    JOIN_BUDGETS = Setting {
        key: "machine_join.budgets",
        name: "Budgets of a joining machine",
        explanation: "How much of a joining machine Canaveral may use. CPU is in millicores. Memory, disk and GPU memory are in bytes.",
        unit: Unit::MillicoresAndBytes,
        scope: Scope::ClusterOnly,
        takes_effect: TakesEffect::NewJoins,
        kind: Kind::NodeBudgets {
            default: NodeBudgets {
                permanent: ZERO_RESOURCES,
                ephemeral: ZERO_RESOURCES,
                headroom: ZERO_RESOURCES,
                failover_reserve: None,
                volume_bytes: 0,
            },
            maximum: LARGEST_BUDGET,
        },
    };
    PUBLIC_DNS_RESOLVERS = Setting {
        key: "internet_access.dns_resolvers",
        name: "Public DNS resolvers",
        explanation: "Public DNS servers that answer internet names for services with internet access. Changes reach hosts as they check the connection. Canaveral never uses the machine's own DNS server instead.",
        unit: Unit::None,
        scope: Scope::ClusterOnly,
        takes_effect: TakesEffect::Live,
        kind: Kind::PublicAddresses {
            default: &[Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(9, 9, 9, 9)],
            maximum: 3,
        },
    };
    PAUSED_MICROVM_RETENTION = Setting {
        key: "paused_microvm.retention",
        name: "How long a paused microVM is kept",
        explanation: "A microVM that stays paused longer than this is removed with its files. A longer setting can extend an existing pause. A shorter setting applies to new pauses and leaves published deadlines in place.",
        unit: Unit::Days,
        scope: Scope::ClusterAndProject,
        takes_effect: TakesEffect::Live,
        kind: Kind::Integer { default: 14, minimum: 1, maximum: 365 },
    };
    PAUSED_MICROVM_DISK_BUDGET = Setting {
        key: "paused_microvm.disk_budget",
        name: "Disk for paused microVMs",
        explanation: "Share of a machine's disk that all paused microVMs on it may use together. Changes apply to new pauses. Existing pauses keep their files.",
        unit: Unit::Percent,
        scope: Scope::ClusterAndMachine,
        takes_effect: TakesEffect::Live,
        kind: Kind::Integer { default: 20, minimum: 0, maximum: 100 },
    };
}

/// Whether the definition is one a person can understand and use. A budget
/// default is checked by the tests, as its rules cannot run while compiling.
const fn complete(setting: &Setting) -> bool {
    let described = is_key(setting.key)
        && !setting.name.trim_ascii().is_empty()
        && !setting.explanation.trim_ascii().is_empty();
    described
        && match &setting.kind {
            Kind::Integer {
                default,
                minimum,
                maximum,
            } => *minimum <= *default && *default <= *maximum && *maximum <= MAX_API_INTEGER,
            Kind::PublicAddresses { default, maximum } => {
                let mut index = 0;
                while index < default.len() {
                    if !public(default[index]) {
                        return false;
                    }
                    index += 1;
                }
                !default.is_empty() && default.len() <= *maximum
            }
            Kind::NodeRoles { .. } | Kind::NodeBudgets { .. } => true,
        }
}

/// Lowercase words joined by `_` and `.`, at most 64 characters. Stored
/// state keeps any such key, also one this version does not know.
pub const fn is_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !matches!(bytes[index], b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.') {
            return false;
        }
        index += 1;
    }
    !bytes.is_empty() && bytes.len() <= 64
}

/// Whether the address is on the public internet, so that traffic to it
/// never stays on the local network.
const fn public(address: Ipv4Addr) -> bool {
    !matches!(
        address.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [168, 63, 129, 16]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 168, ..]
            | [192, 0, 0 | 2, _]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
    )
}

/// A chosen value. The tag is for stored state; the API shows the bare value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum SettingValue {
    Integer(u64),
    PublicAddresses(Vec<Ipv4Addr>),
    NodeRoles(NodeRoles),
    NodeBudgets(NodeBudgets),
}

impl SettingValue {
    fn api_value(&self) -> serde_json::Value {
        match self {
            Self::Integer(value) => (*value).into(),
            Self::PublicAddresses(value) => serde_json::json!(value),
            Self::NodeRoles(value) => serde_json::json!(value),
            Self::NodeBudgets(value) => serde_json::json!(value),
        }
    }
}

/// What the cluster allows projects or machines to choose. An open end keeps
/// the setting's own range.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingLimits {
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
}

impl SettingLimits {
    pub fn contain(self, value: u64) -> bool {
        self.minimum.is_none_or(|minimum| minimum <= value)
            && self.maximum.is_none_or(|maximum| value <= maximum)
    }
}

/// What one level chose for one setting. Nothing chosen has no row, so a new
/// default reaches everyone who did not choose.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<SettingValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<SettingLimits>,
}

impl SettingChoice {
    fn api_value(&self) -> serde_json::Value {
        serde_json::json!({
            "value": self.value.as_ref().map(SettingValue::api_value),
            "limits": self.limits,
        })
    }
}

/// A level that chooses values.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(
    tag = "level",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SettingsPlace {
    Cluster,
    Project { project: ProjectScope },
    Machine { node_id: Uuid },
}

impl SettingsPlace {
    const fn level(self) -> &'static str {
        match self {
            Self::Cluster => "cluster",
            Self::Project { .. } => "project",
            Self::Machine { .. } => "machine",
        }
    }
}

/// The choices of one level. The version changes with every change here.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingChoices {
    pub version: Version,
    pub choices: BTreeMap<String, SettingChoice>,
}

impl Default for SettingChoices {
    fn default() -> Self {
        Self {
            version: 1,
            choices: BTreeMap::new(),
        }
    }
}

impl SettingChoices {
    pub fn valid(&self) -> bool {
        self.version > 0
            && self.choices.iter().all(|(key, choice)| {
                is_key(key) && (choice.value.is_some() || choice.limits.is_some())
            })
    }

    fn get(&self, setting: &Setting) -> Option<&SettingChoice> {
        self.choices.get(setting.key)
    }
}

/// One change to one setting.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingEdit {
    /// Choose a value, limits for the levels below, or both. What is left
    /// out stays as it is.
    Choose(SettingChoice),
    /// Back to the level above, and in the end to our default.
    Reset,
}

/// One change that was made. `from` and `to` are the choices of that level;
/// nothing chosen means that the level followed the one above it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingChange {
    pub id: Uuid,
    pub key: String,
    pub place: SettingsPlace,
    pub changed_by: SettingChangeActor,
    pub from: SettingChoice,
    pub to: SettingChoice,
    pub changed_at: Timestamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingChangeActor {
    pub account_id: Uuid,
    /// The name at the time of the change.
    pub display_name: String,
}

impl SettingChange {
    pub fn valid(&self) -> bool {
        !self.id.is_nil() && is_key(&self.key) && self.from != self.to
    }

    pub fn api_body(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "key": self.key,
            "level": self.place.level(),
            "nodeId": match self.place {
                SettingsPlace::Machine { node_id } => Some(node_id),
                SettingsPlace::Cluster | SettingsPlace::Project { .. } => None,
            },
            "changedBy": self.changed_by,
            "from": self.from.api_value(),
            "to": self.to.api_value(),
            "changedAt": self.changed_at,
        })
    }
}

/// The setting with this key, if it can be changed at `place`.
fn at(key: &str, place: SettingsPlace) -> Result<&'static Setting, ErrorCode> {
    let setting = SETTINGS
        .iter()
        .find(|setting| setting.key == key)
        .ok_or(ErrorCode::SettingUnknown)?;
    if setting.offered(place) {
        Ok(setting)
    } else {
        Err(ErrorCode::SettingLevel)
    }
}

/// Reads a requested change and checks it against the registry. The limits
/// the cluster chose are checked when the change is applied.
pub fn edit(
    place: SettingsPlace,
    key: &str,
    reset: bool,
    value: Option<serde_json::Value>,
    limits: Option<SettingLimits>,
) -> Result<SettingEdit, ErrorCode> {
    let setting = at(key, place)?;
    match (reset, value, limits) {
        (true, None, None) => Ok(SettingEdit::Reset),
        (true, ..) | (false, None, None) => Err(ErrorCode::InvalidRequest),
        (false, value, limits) => {
            let value = value.map(|value| setting.parse(value)).transpose()?;
            if let Some(limits) = limits {
                if place != SettingsPlace::Cluster || setting.scope == Scope::ClusterOnly {
                    return Err(ErrorCode::SettingLevel);
                }
                setting.check_limits(limits)?;
            }
            Ok(SettingEdit::Choose(SettingChoice { value, limits }))
        }
    }
}

impl Setting {
    fn offered(&self, place: SettingsPlace) -> bool {
        match place {
            SettingsPlace::Cluster => true,
            SettingsPlace::Project { .. } => self.scope == Scope::ClusterAndProject,
            SettingsPlace::Machine { .. } => self.scope == Scope::ClusterAndMachine,
        }
    }

    /// An integer setting resolved through the same rules as the settings list.
    pub fn integer_in_use(
        &self,
        cluster: &SettingChoices,
        narrower: &SettingChoices,
    ) -> Option<u64> {
        let level = match self.scope {
            Scope::ClusterAndProject => Some(("project", narrower)),
            Scope::ClusterAndMachine => Some(("machine", narrower)),
            Scope::ClusterOnly => None,
        };
        match self.in_use(cluster, level).0 {
            SettingValue::Integer(value) => Some(value),
            _ => None,
        }
    }

    fn default_value(&self) -> SettingValue {
        match &self.kind {
            Kind::Integer { default, .. } => SettingValue::Integer(*default),
            Kind::PublicAddresses { default, .. } => {
                SettingValue::PublicAddresses(default.to_vec())
            }
            Kind::NodeRoles { default } => SettingValue::NodeRoles(default.clone()),
            Kind::NodeBudgets { default, .. } => SettingValue::NodeBudgets(*default),
        }
    }

    fn parse(&self, value: serde_json::Value) -> Result<SettingValue, ErrorCode> {
        fn typed<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, ErrorCode> {
            serde_json::from_value(value).map_err(|_| ErrorCode::SettingType)
        }
        let value = match self.kind {
            Kind::Integer { .. } => SettingValue::Integer(typed(value)?),
            Kind::PublicAddresses { .. } => SettingValue::PublicAddresses(typed(value)?),
            Kind::NodeRoles { .. } => SettingValue::NodeRoles(typed(value)?),
            Kind::NodeBudgets { .. } => SettingValue::NodeBudgets(typed(value)?),
        };
        self.check(&value)?;
        Ok(value)
    }

    fn check(&self, value: &SettingValue) -> Result<(), ErrorCode> {
        let allowed = match (&self.kind, value) {
            (
                Kind::Integer {
                    minimum, maximum, ..
                },
                SettingValue::Integer(value),
            ) => (minimum..=maximum).contains(&value),
            (Kind::PublicAddresses { maximum, .. }, SettingValue::PublicAddresses(value)) => {
                (1..=*maximum).contains(&value.len())
                    && value.iter().copied().all(public)
                    && value.iter().collect::<BTreeSet<_>>().len() == value.len()
            }
            (Kind::NodeRoles { .. }, SettingValue::NodeRoles(_)) => true,
            (Kind::NodeBudgets { maximum, .. }, SettingValue::NodeBudgets(value)) => {
                return value.validate(*maximum);
            }
            _ => return Err(ErrorCode::SettingType),
        };
        if allowed {
            Ok(())
        } else {
            Err(ErrorCode::SettingOutOfRange)
        }
    }

    fn check_limits(&self, limits: SettingLimits) -> Result<(), ErrorCode> {
        let Kind::Integer {
            minimum, maximum, ..
        } = self.kind
        else {
            return Err(ErrorCode::SettingType);
        };
        let (low, high) = (
            limits.minimum.unwrap_or(minimum),
            limits.maximum.unwrap_or(maximum),
        );
        if minimum <= low && low <= high && high <= maximum {
            Ok(())
        } else {
            Err(ErrorCode::SettingOutOfRange)
        }
    }

    /// The value in use, where it comes from and whether the cluster's
    /// limits changed it. A stored value this version does not accept reads
    /// as if it was not chosen.
    fn in_use(
        &self,
        cluster: &SettingChoices,
        narrower: Option<(&'static str, &SettingChoices)>,
    ) -> (SettingValue, &'static str, bool) {
        let chosen = |choices: &SettingChoices| {
            choices
                .get(self)
                .and_then(|choice| choice.value.clone())
                .filter(|value| self.check(value).is_ok())
        };
        let (value, source) = narrower
            .and_then(|(level, choices)| Some((chosen(choices)?, level)))
            .or_else(|| Some((chosen(cluster)?, "cluster")))
            .unwrap_or_else(|| (self.default_value(), "default"));
        match (value, self.bounds(cluster)) {
            (SettingValue::Integer(value), Some((minimum, maximum))) => {
                let limited = value.clamp(minimum, maximum);
                (SettingValue::Integer(limited), source, limited != value)
            }
            (value, _) => (value, source, false),
        }
    }

    /// The smallest and largest number in use with the cluster's limits. When
    /// a later version narrows the range of the setting, each limit moves to
    /// the nearest number that is still in it, so the other one keeps holding.
    fn bounds(&self, cluster: &SettingChoices) -> Option<(u64, u64)> {
        let Kind::Integer {
            minimum, maximum, ..
        } = self.kind
        else {
            return None;
        };
        let limits = cluster
            .get(self)
            .and_then(|choice| choice.limits)
            .unwrap_or_default();
        let within = |limit: u64| limit.clamp(minimum, maximum);
        let low = limits.minimum.map_or(minimum, within);
        Some((low, limits.maximum.map_or(maximum, within).max(low)))
    }

    fn allowed(&self, bounds: Option<(u64, u64)>) -> String {
        match &self.kind {
            Kind::Integer { .. } => {
                let (minimum, maximum) = bounds.expect("an integer has bounds");
                match self.unit {
                    Unit::Days => format!("{minimum} to {maximum} days"),
                    Unit::Percent => format!("{minimum} to {maximum}%"),
                    Unit::None | Unit::MillicoresAndBytes => format!("{minimum} to {maximum}"),
                }
            }
            Kind::PublicAddresses { maximum, .. } => {
                format!("1 to {maximum} different public IPv4 addresses")
            }
            Kind::NodeRoles { .. } => "The control role and any set of host roles".into(),
            Kind::NodeBudgets { .. } => {
                "Budgets that fit on the joining machine, with a failover reserve that fits in its ephemeral budget".into()
            }
        }
    }
}

/// The join defaults with the cluster's choices.
pub fn join_defaults(cluster: &SettingChoices) -> (NodeRoles, NodeBudgets) {
    let (SettingValue::NodeRoles(roles), SettingValue::NodeBudgets(budgets)) = (
        JOIN_ROLES.in_use(cluster, None).0,
        JOIN_BUDGETS.in_use(cluster, None).0,
    ) else {
        unreachable!("a value in use has the type of its setting")
    };
    (roles, budgets)
}

/// The public DNS resolvers to use on routed hosts.
pub fn public_dns_resolvers(cluster: &SettingChoices) -> Vec<Ipv4Addr> {
    let (SettingValue::PublicAddresses(resolvers), _, _) =
        PUBLIC_DNS_RESOLVERS.in_use(cluster, None)
    else {
        unreachable!("the public resolver setting has a list of addresses");
    };
    resolvers
}

/// Check a list received by a routed host against this version of the setting.
pub fn valid_public_dns_resolvers(resolvers: &[Ipv4Addr]) -> bool {
    PUBLIC_DNS_RESOLVERS
        .check(&SettingValue::PublicAddresses(resolvers.to_vec()))
        .is_ok()
}

/// A setting as a person or program sees it at one place.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingView {
    pub key: &'static str,
    pub name: &'static str,
    pub explanation: &'static str,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub unit: Unit,
    pub levels: &'static [&'static str],
    pub takes_effect: TakesEffect,
    pub default: serde_json::Value,
    /// What can be chosen here, in words.
    pub allowed: String,
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    pub value: serde_json::Value,
    pub source: &'static str,
    /// The cluster's limits changed the chosen value.
    pub limited: bool,
    /// What was chosen at this place, or null.
    pub chosen: Option<serde_json::Value>,
    /// The limits this cluster chose, or null.
    pub limits: Option<SettingLimits>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SettingList {
    pub items: Vec<SettingView>,
    /// For If-Match on the next change at this place.
    pub version: Version,
}

/// The settings that can be changed at `place`. `narrower` holds the choices
/// of a project or machine.
pub fn list(
    place: SettingsPlace,
    cluster: &SettingChoices,
    narrower: Option<&SettingChoices>,
) -> SettingList {
    let own = narrower.unwrap_or(cluster);
    let items = SETTINGS
        .iter()
        .filter(|setting| setting.offered(place))
        .map(|setting| {
            let (value, source, limited) =
                setting.in_use(cluster, narrower.map(|choices| (place.level(), choices)));
            // The cluster may choose any value in the setting's own range and
            // move its limits; the levels below stay within them.
            let bounds = if narrower.is_some() {
                setting.bounds(cluster)
            } else {
                setting.bounds(&SettingChoices::default())
            };
            SettingView {
                key: setting.key,
                name: setting.name,
                explanation: setting.explanation,
                kind: match setting.kind {
                    Kind::Integer { .. } => "integer",
                    Kind::PublicAddresses { .. } => "public_addresses",
                    Kind::NodeRoles { .. } => "node_roles",
                    Kind::NodeBudgets { .. } => "node_budgets",
                },
                unit: setting.unit,
                levels: match setting.scope {
                    Scope::ClusterOnly => &["cluster"],
                    Scope::ClusterAndMachine => &["cluster", "machine"],
                    Scope::ClusterAndProject => &["cluster", "project"],
                },
                takes_effect: setting.takes_effect,
                default: setting.default_value().api_value(),
                allowed: setting.allowed(bounds),
                minimum: bounds.map(|bounds| bounds.0),
                maximum: bounds.map(|bounds| bounds.1),
                value: value.api_value(),
                source,
                limited,
                chosen: own
                    .get(setting)
                    .and_then(|choice| choice.value.as_ref())
                    .map(SettingValue::api_value),
                limits: cluster.get(setting).and_then(|choice| choice.limits),
            }
        })
        .collect();
    SettingList {
        items,
        version: own.version,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PROJECT: SettingsPlace = SettingsPlace::Project {
        project: ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        },
    };
    const MACHINE: SettingsPlace = SettingsPlace::Machine {
        node_id: Uuid::from_u128(3),
    };

    fn chosen(setting: &Setting, value: Option<u64>, limits: Option<(u64, u64)>) -> SettingChoices {
        let choice = SettingChoice {
            value: value.map(SettingValue::Integer),
            limits: limits.map(|(minimum, maximum)| SettingLimits {
                minimum: Some(minimum),
                maximum: Some(maximum),
            }),
        };
        SettingChoices {
            version: 2,
            choices: [(setting.key.to_owned(), choice)].into(),
        }
    }

    #[test]
    fn all_settings_have_valid_definitions() {
        let keys: BTreeSet<_> = SETTINGS.iter().map(|setting| setting.key).collect();
        assert_eq!(keys.len(), SETTINGS.len(), "a key is used twice");
        for setting in SETTINGS {
            assert_eq!(
                setting.check(&setting.default_value()),
                Ok(()),
                "{}",
                setting.key
            );
        }
        // The defaults decided in Linear.
        assert_eq!(
            PAUSED_MICROVM_RETENTION.default_value(),
            SettingValue::Integer(14)
        );
        assert_eq!(
            PAUSED_MICROVM_DISK_BUDGET.default_value(),
            SettingValue::Integer(20)
        );
        assert_eq!(
            PUBLIC_DNS_RESOLVERS.default_value().api_value(),
            json!(["1.1.1.1", "9.9.9.9"])
        );
    }

    /// The build runs `complete` on every setting, so these cannot compile
    /// as an entry of the registry.
    #[test]
    fn incomplete_definitions_are_refused() {
        fn sample() -> Setting {
            Setting {
                key: "example.days",
                name: "Example",
                explanation: "An example.",
                unit: Unit::Days,
                scope: Scope::ClusterOnly,
                takes_effect: TakesEffect::NotUsedYet,
                kind: Kind::Integer {
                    default: 5,
                    minimum: 1,
                    maximum: 10,
                },
            }
        }
        let with = |change: fn(&mut Setting)| {
            let mut setting = sample();
            change(&mut setting);
            complete(&setting)
        };
        assert!(with(|_| {}));
        assert!(!with(|setting| setting.key = ""));
        assert!(!with(|setting| setting.key = "Example Days"));
        assert!(!with(|setting| setting.name = " "));
        assert!(!with(|setting| setting.explanation = " "));
        let integer = |default, minimum, maximum| Kind::Integer {
            default,
            minimum,
            maximum,
        };
        for kind in [integer(0, 1, 10), integer(11, 1, 10), integer(5, 10, 1)] {
            assert!(!complete(&Setting { kind, ..sample() }));
        }
        const PRIVATE: &[Ipv4Addr] = &[Ipv4Addr::new(192, 168, 1, 1)];
        for default in [&[], PRIVATE] {
            let kind = Kind::PublicAddresses {
                default,
                maximum: 3,
            };
            assert!(!complete(&Setting { kind, ..sample() }));
        }
    }

    #[test]
    fn the_most_specific_choice_wins_within_the_limits_of_the_cluster() {
        let setting = &PAUSED_MICROVM_RETENTION;
        let none = SettingChoices::default();
        let use_ = |cluster: &SettingChoices, project: &SettingChoices| {
            let (value, source, limited) = setting.in_use(cluster, Some(("project", project)));
            (value.api_value(), source, limited)
        };
        assert_eq!(use_(&none, &none), (json!(14), "default", false));
        let cluster = chosen(setting, Some(30), None);
        assert_eq!(use_(&cluster, &none), (json!(30), "cluster", false));
        let project = chosen(setting, Some(60), None);
        assert_eq!(use_(&cluster, &project), (json!(60), "project", false));
        // Limits that came later hold for earlier choices and our default.
        let limits = chosen(setting, None, Some((2, 7)));
        assert_eq!(use_(&limits, &project), (json!(7), "project", true));
        assert_eq!(use_(&limits, &none), (json!(7), "default", true));
        // A value outside the range of this version does not count, and
        // limits outside it end where the range does.
        let broken = chosen(setting, Some(0), Some((0, 9_999)));
        assert_eq!(use_(&broken, &project), (json!(60), "project", false));
        assert_eq!(use_(&broken, &none), (json!(14), "default", false));
        // A version with a narrower range keeps the limit that still fits.
        let narrower = Setting {
            kind: Kind::Integer {
                default: 14,
                minimum: 3,
                maximum: 365,
            },
            key: setting.key,
            name: setting.name,
            explanation: setting.explanation,
            unit: setting.unit,
            scope: setting.scope,
            takes_effect: setting.takes_effect,
        };
        assert_eq!(narrower.bounds(&limits), Some((3, 7)));
        let (value, _, limited) = narrower.in_use(&limits, Some(("project", &project)));
        assert_eq!((value.api_value(), limited), (json!(7), true));
    }

    #[test]
    fn new_defaults_reach_unset_values_without_overwriting_choices() {
        let old = &PAUSED_MICROVM_RETENTION;
        let new = Setting {
            key: old.key,
            name: old.name,
            explanation: old.explanation,
            unit: old.unit,
            scope: old.scope,
            takes_effect: old.takes_effect,
            kind: Kind::Integer {
                default: 21,
                minimum: 1,
                maximum: 365,
            },
        };
        let empty = SettingChoices::default();
        let cluster = chosen(old, Some(14), None);
        let project = chosen(old, Some(7), None);
        let limits = chosen(old, None, Some((1, 18)));
        let persisted = |choices: &SettingChoices| {
            serde_json::from_slice::<SettingChoices>(&serde_json::to_vec(choices).unwrap()).unwrap()
        };
        for (cluster, narrower, before, after) in [
            (&empty, &empty, 14, 21),
            (&cluster, &empty, 14, 14),
            (&empty, &project, 7, 7),
            (&cluster, &project, 7, 7),
            (&limits, &empty, 14, 18),
        ] {
            assert_eq!(old.integer_in_use(cluster, narrower), Some(before));
            assert_eq!(
                new.integer_in_use(&persisted(cluster), &persisted(narrower)),
                Some(after)
            );
        }
    }

    #[test]
    fn a_list_offers_only_what_can_change_there_and_says_what_is_allowed() {
        let none = SettingChoices::default();
        let keys = |place, narrower| {
            list(place, &none, narrower)
                .items
                .iter()
                .map(|item| item.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(keys(SettingsPlace::Cluster, None).len(), SETTINGS.len());
        assert_eq!(keys(PROJECT, Some(&none)), ["paused_microvm.retention"]);
        assert_eq!(keys(MACHINE, Some(&none)), ["paused_microvm.disk_budget"]);

        let cluster = chosen(&PAUSED_MICROVM_RETENTION, Some(5), Some((2, 7)));
        let project = &list(PROJECT, &cluster, Some(&none)).items[0];
        assert_eq!(project.allowed, "2 to 7 days");
        assert_eq!((project.minimum, project.maximum), (Some(2), Some(7)));
        assert_eq!(project.chosen, None);
        let listed = list(SettingsPlace::Cluster, &cluster, None);
        let retention = listed
            .items
            .iter()
            .find(|item| item.key == PAUSED_MICROVM_RETENTION.key)
            .unwrap();
        assert_eq!(retention.allowed, "1 to 365 days");
        assert_eq!(retention.chosen, Some(json!(5)));
        assert_eq!(listed.version, 2);
    }

    #[test]
    fn a_change_is_refused_with_the_reason() {
        use ErrorCode::*;
        let retention = PAUSED_MICROVM_RETENTION.key;
        let disk = PAUSED_MICROVM_DISK_BUDGET.key;
        let dns = PUBLIC_DNS_RESOLVERS.key;
        let cluster = SettingsPlace::Cluster;
        let set = |place, key: &str, value| edit(place, key, false, Some(value), None);
        assert_eq!(
            set(cluster, "no.such_setting", json!(1)),
            Err(SettingUnknown)
        );
        assert_eq!(set(MACHINE, retention, json!(1)), Err(SettingLevel));
        assert_eq!(set(PROJECT, disk, json!(1)), Err(SettingLevel));
        assert_eq!(set(PROJECT, dns, json!(["1.1.1.1"])), Err(SettingLevel));
        assert_eq!(set(cluster, retention, json!("14")), Err(SettingType));
        for (value, allowed) in [(0, false), (1, true), (365, true), (366, false)] {
            assert_eq!(set(cluster, retention, json!(value)).is_ok(), allowed);
        }
        assert_eq!(set(cluster, disk, json!(101)), Err(SettingOutOfRange));
        for refused in [
            json!([]),
            json!(["9.9.9.9", "9.9.9.9"]),
            json!(["192.168.1.1"]),
            json!(["100.64.0.1"]),
            json!(["127.0.0.1"]),
            json!(["168.63.129.16"]),
            json!(["1.1.1.1", "1.0.0.1", "8.8.8.8", "9.9.9.9"]),
        ] {
            assert_eq!(set(cluster, dns, refused), Err(SettingOutOfRange));
        }
        assert!(set(cluster, dns, json!(["8.8.8.8"])).is_ok());
        assert!(valid_public_dns_resolvers(&[
            [8, 8, 8, 8].into(),
            [1, 0, 0, 1].into(),
            [9, 9, 9, 9].into()
        ]));

        let limit = |place, key: &str, minimum, maximum| {
            edit(
                place,
                key,
                false,
                None,
                Some(SettingLimits { minimum, maximum }),
            )
        };
        assert!(limit(cluster, retention, None, Some(30)).is_ok());
        assert_eq!(
            limit(cluster, retention, Some(9), Some(8)),
            Err(SettingOutOfRange)
        );
        assert_eq!(
            limit(cluster, retention, None, Some(366)),
            Err(SettingOutOfRange)
        );
        assert_eq!(limit(PROJECT, retention, None, Some(30)), Err(SettingLevel));
        assert_eq!(limit(cluster, dns, None, Some(1)), Err(SettingLevel));

        assert_eq!(edit(cluster, dns, true, None, None), Ok(SettingEdit::Reset));
        assert_eq!(edit(cluster, dns, false, None, None), Err(InvalidRequest));
        assert_eq!(
            edit(cluster, retention, true, Some(json!(3)), None),
            Err(InvalidRequest)
        );
    }
}
