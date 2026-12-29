//! Whether a machine can go down now, for example to update Canaveral on it,
//! and whether it is back afterwards. The answers here only explain: nothing
//! in this module stops work.

use crate::{Timestamp, WorkRef};
use serde::Serialize;
use std::collections::BTreeSet;
use uuid::Uuid;

/// A host reports every 15 seconds and has missed three reports after this.
pub const NODE_REPORT_STALE_SECONDS: Timestamp = 45;

/// One program of a node that runs now. A node lists it among the features
/// it reports, as names that earlier versions keep without knowing them, so
/// machines with different versions store the same record.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningProgram {
    pub version: String,
    /// The first 16 hexadecimal digits of the SHA-256 of the program file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    /// The version of the stored state this program reads and writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_format: Option<u32>,
    /// When it started, by the node's own clock. It changes with every start.
    pub started_at: Timestamp,
    /// When it last read its own copy of the stored state as new as the
    /// leader's. Only a program with the control role has such a copy, and a
    /// version from before this name does not say so.
    #[serde(skip)]
    pub state_read_at: Option<Timestamp>,
}

impl RunningProgram {
    /// The names a node reports for this program, which `role` tells apart.
    pub fn feature_names(&self, role: &str) -> Vec<String> {
        let version: String = self
            .version
            .to_ascii_lowercase()
            .chars()
            .map(|ch| match ch {
                'a'..='z' | '0'..='9' => ch.to_string(),
                '-' => "__".to_owned(),
                _ => "_".to_owned(),
            })
            .collect();
        let mut names = vec![
            format!("{role}_version_{version}"),
            format!("{role}_started_{}", self.started_at),
        ];
        names.extend(
            self.build
                .iter()
                .map(|build| format!("{role}_build_{build}")),
        );
        names.extend(
            self.state_format
                .iter()
                .map(|format| format!("{role}_state_{format}")),
        );
        names.extend(
            self.state_read_at
                .iter()
                .map(|at| format!("{role}_read_{at}")),
        );
        names
    }

    fn from_features(features: &BTreeSet<String>, role: &str) -> Option<Self> {
        let value = |field: &str| {
            features.iter().find_map(|name| {
                name.strip_prefix(role)?
                    .strip_prefix('_')?
                    .strip_prefix(field)?
                    .strip_prefix('_')
            })
        };
        Some(Self {
            version: value("version")?.replace("__", "-").replace('_', "."),
            build: value("build").map(str::to_owned),
            state_format: value("state").and_then(|format| format.parse().ok()),
            started_at: value("started")?.parse().ok()?,
            state_read_at: value("read").and_then(|at| at.parse().ok()),
        })
    }
}

/// What a node runs. A node from before these reports has neither.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeSoftware {
    /// The program that talks to the rest of the cluster.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon: Option<RunningProgram>,
    /// The program that runs containers and virtual machines, on a node that
    /// has a separate one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor: Option<RunningProgram>,
}

impl NodeSoftware {
    pub const DAEMON: &str = "daemon";
    pub const EXECUTOR: &str = "executor";

    pub fn from_features(features: &BTreeSet<String>) -> Self {
        Self {
            daemon: RunningProgram::from_features(features, Self::DAEMON),
            executor: RunningProgram::from_features(features, Self::EXECUTOR),
        }
    }
}

/// Why a machine is not back.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotBackReason {
    /// It is shut out, because the cluster took it for lost.
    Fenced,
    /// It has not reported lately, or it has the control role and its own copy
    /// of the stored state has fallen behind.
    NoContact,
    /// It says that something is wrong, such as a full disk.
    Unhealthy,
    /// It started moments ago. What is known about its apps can still be
    /// from before that.
    JustStarted,
}

/// Why a machine cannot go down now, whatever runs on it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceBlockReason {
    /// Another machine is not back.
    OtherNodeDown,
    /// Another machine is being emptied.
    OtherNodeDraining,
    /// Too few machines with the control role would be left to decide
    /// anything.
    ControlMajority,
    /// A copy of an app on another machine, or without one, is not ready.
    AppNotReady,
    /// No other machine has room for a copy that runs on this one.
    NoRoom,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceBlocker {
    pub reason: MaintenanceBlockReason,
    /// The other machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
}

/// What happens to work on a machine that is emptied.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Leaving {
    /// Another copy starts elsewhere before this one stops.
    Moves,
    /// Its data is on this machine. It stops after everything that can move,
    /// and starts again when the machine is back.
    WaitsWithData,
    /// A virtual machine. It stops at once. Only a protected one starts
    /// elsewhere.
    Stops,
    /// Borrowed work. It ends by itself.
    Ends,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeavingWork {
    pub work: WorkRef,
    pub how: Leaving,
    /// The app has no other copy.
    pub only_copy: bool,
    /// When borrowed work ends at the latest, unless it is renewed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeMaintenance {
    pub node_id: Uuid,
    pub name: String,
    pub control: bool,
    /// It can run work. A machine that cannot is never drained.
    pub host: bool,
    pub draining: bool,
    pub software: NodeSoftware,
    /// Empty once the machine is back.
    pub not_back: Vec<NotBackReason>,
    /// Copies on this machine that are not ready.
    pub starting: Vec<WorkRef>,
    /// Empty when nothing outside this machine stops it from going down.
    pub blockers: Vec<MaintenanceBlocker>,
    /// What still runs here. A machine that is being emptied can go down
    /// once this is empty.
    pub leaving: Vec<LeavingWork>,
    /// Going down pauses every decision of the cluster, because it has one
    /// or two machines with the control role. Running apps go on.
    pub pauses_control: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeMaintenanceReport {
    /// In the order to update them: first the machines with the control
    /// role. Those know from each worker what it supports, but an older one
    /// does not know what a newer worker asks for.
    pub items: Vec<NodeMaintenance>,
}

/// What decides whether a node counts as back.
#[derive(Clone, Copy, Debug)]
pub struct Presence {
    pub fenced: bool,
    pub healthy: bool,
    /// The last report, by the clock of a machine with the control role or
    /// by the node's own.
    pub last_report_at: Timestamp,
    pub started_at: Option<Timestamp>,
}

impl Presence {
    /// `settles` is how long old reports about containers can outlive a
    /// restart.
    pub fn missing(&self, now: Timestamp, settles: Timestamp) -> Vec<NotBackReason> {
        let mut reasons = Vec::new();
        if self.fenced {
            reasons.push(NotBackReason::Fenced);
        }
        if self.last_report_at.abs_diff(now) > NODE_REPORT_STALE_SECONDS {
            reasons.push(NotBackReason::NoContact);
        }
        if !self.healthy {
            reasons.push(NotBackReason::Unhealthy);
        }
        if self
            .started_at
            .is_some_and(|started| now < started.saturating_add(settles))
        {
            reasons.push(NotBackReason::JustStarted);
        }
        reasons
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_survives_the_trip_through_feature_names() {
        let program = RunningProgram {
            version: "0.10.0-rc.1".into(),
            build: Some("0123456789abcdef".into()),
            state_format: Some(72),
            started_at: 1_700_000_000,
            state_read_at: Some(1_700_000_015),
        };
        let executor = RunningProgram {
            version: "0.9.12".into(),
            build: None,
            state_format: None,
            started_at: 9,
            state_read_at: None,
        };
        let mut features: BTreeSet<String> = ["service_image".to_owned(), "linux_vm".into()].into();
        assert_eq!(
            NodeSoftware::from_features(&features),
            NodeSoftware::default()
        );
        features.extend(program.feature_names(NodeSoftware::DAEMON));
        features.extend(executor.feature_names(NodeSoftware::EXECUTOR));
        assert!(features.iter().all(|name| {
            name.len() <= 64
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'_')
        }));
        assert_eq!(
            NodeSoftware::from_features(&features),
            NodeSoftware {
                daemon: Some(program),
                executor: Some(executor),
            }
        );
        // Half a report says nothing.
        let half = ["daemon_version_1_0_0".to_owned()].into();
        assert_eq!(NodeSoftware::from_features(&half), NodeSoftware::default());
    }

    #[test]
    fn a_machine_is_back_once_it_reports_and_old_reports_are_gone() {
        let there = Presence {
            fenced: false,
            healthy: true,
            last_report_at: 1_000,
            started_at: Some(980),
        };
        assert_eq!(there.missing(1_000, 20), []);
        assert_eq!(there.missing(999, 20), [NotBackReason::JustStarted]);
        assert_eq!(there.missing(1_046, 20), [NotBackReason::NoContact]);
        // The clocks of two machines differ a little.
        assert_eq!(there.missing(1_045, 20), []);
        let fenced = Presence {
            fenced: true,
            healthy: false,
            started_at: None,
            ..there
        };
        assert_eq!(
            fenced.missing(1_000, 20),
            [NotBackReason::Fenced, NotBackReason::Unhealthy]
        );
    }
}
