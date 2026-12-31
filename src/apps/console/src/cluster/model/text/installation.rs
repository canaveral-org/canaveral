//! What the Installation screen says.

use canaveral_sdk::types::{InstallationDiagnostics, InstallationDiagnosticsRolesItem};

use super::super::format;

pub const SETTINGS_SECTION: &str = "Settings";
pub const DIAGNOSTICS_SECTION: &str = "Diagnostics";
pub const INSTALLATION_ID: &str = "Installation ID";
pub const REVISION: &str = "Revision";
pub const RENAME: &str = "Rename";
pub const RENAME_TITLE: &str = "Rename the installation";
pub const RENAME_INTRO: &str = "Every account of the installation sees this name.";
pub const NEW_NAME: &str = "Installation name";

/// What a person who is not an operator sees instead of the installation.
pub fn operator_only() -> Vec<String> {
    vec![
        "Only an operator of the installation can see its settings and diagnostics.".into(),
        "Ask the operator for what you need.".into(),
    ]
}

/// The diagnostics come from one control node, not from the installation as
/// a whole.
pub const DIAGNOSTICS_INTRO: &str =
    "This is the status of the machine that answered. Other machines may report different values.";

fn role(role: &InstallationDiagnosticsRolesItem) -> &str {
    match role {
        InstallationDiagnosticsRolesItem::Control => "Control",
        InstallationDiagnosticsRolesItem::Host => "Host",
        // A role that this version does not know, as the API names it.
        other @ InstallationDiagnosticsRolesItem::Unknown(_) => other.as_str(),
    }
}

/// What an operator needs to check at a glance.
pub fn status(diagnostics: &InstallationDiagnostics) -> Vec<(&'static str, String)> {
    let duties: Vec<_> = diagnostics
        .roles
        .iter()
        .filter_map(|role| match role {
            InstallationDiagnosticsRolesItem::Control => Some("Manages the installation"),
            InstallationDiagnosticsRolesItem::Host => Some("Runs apps and other workloads"),
            InstallationDiagnosticsRolesItem::Unknown(_) => None,
        })
        .collect();
    let recovery = match &diagnostics.loss_retention {
        None => "No extra history is being kept for recovery.",
        Some(retention) if retention.warning => {
            "The history kept for recovery is close to its limit. At that limit, the installation refuses most new changes until the machines that confirm changes catch up. If the warning persists, check that those machines are online and can reach one another."
        }
        Some(_) => "The machine is keeping extra history for recovery.",
    };
    vec![
        (
            "What this machine does",
            if duties.is_empty() {
                "See Technical details.".into()
            } else {
                duties.join(". ")
            },
        ),
        ("Canaveral version", diagnostics.daemon_version.clone()),
        ("Running for", format::duration(diagnostics.uptime_seconds)),
        (
            "Space used by installation records",
            format::bytes(diagnostics.store.size_bytes),
        ),
        ("Recovery history", recovery.into()),
    ]
}

/// Values used to identify the machine and investigate its records.
pub fn technical(diagnostics: &InstallationDiagnostics) -> Vec<(&'static str, String)> {
    let roles: Vec<_> = diagnostics.roles.iter().map(role).collect();
    let store = &diagnostics.store;
    let mut fields = vec![
        ("Machine ID", diagnostics.node_id.to_string()),
        (
            "Roles",
            if roles.is_empty() {
                "None".into()
            } else {
                roles.join(", ")
            },
        ),
        ("Store schema", store.schema_version.to_string()),
        (
            "Last applied entry",
            store
                .last_applied
                .map_or_else(|| "None yet".into(), |entry| entry.to_string()),
        ),
    ];
    match &diagnostics.loss_retention {
        None => fields.push(("Loss retention", "Not held".into())),
        Some(retention) => {
            let voters: Vec<_> = retention
                .voters_without_proof
                .iter()
                .map(ToString::to_string)
                .collect();
            fields.extend([
                ("Loss retention", "Held".into()),
                ("Condition", retention.condition.as_str().into()),
                (
                    "Retained",
                    format!(
                        "{} of {}, in {} entries",
                        format::bytes(retention.bytes),
                        format::bytes(retention.max_bytes),
                        retention.entries
                    ),
                ),
                ("Warns at", format::bytes(retention.warning_bytes)),
                (
                    "Warning",
                    if retention.warning { "Yes" } else { "No" }.into(),
                ),
                (
                    "Oldest retained slot",
                    retention.oldest_retained_slot.to_string(),
                ),
                ("Resolving slot", retention.resolving_slot.to_string()),
                (
                    "Voters without proof",
                    if voters.is_empty() {
                        "None".into()
                    } else {
                        voters.join(", ")
                    },
                ),
            ]);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_diagnostic_has_a_label() {
        let mut value = json!({
            "daemonVersion": "0.10.0", "nodeId": "4d000000-0000-4000-8000-000000000001",
            "roles": ["control", "host", "witness"], "uptimeSeconds": 93_784,
            "store": { "lastApplied": null, "schemaVersion": 3, "sizeBytes": 2_097_152 },
        });
        let without: InstallationDiagnostics = serde_json::from_value(value.clone()).unwrap();
        let fields = technical(&without);
        assert!(fields.contains(&("Roles", "Control, Host, witness".into())));
        let summary = status(&without);
        assert!(summary.contains(&("Running for", "1 day 2 hours".into())));
        assert!(summary.contains(&("Space used by installation records", "2 MB".into())));
        assert!(fields.contains(&("Last applied entry", "None yet".into())));
        assert!(fields.contains(&("Loss retention", "Not held".into())));

        value["lossRetention"] = json!({
            "bytes": 512, "condition": "loss_retention_held", "entries": 4,
            "maxBytes": 1_048_576, "oldestRetainedSlot": 7, "resolvingSlot": 9,
            "votersWithoutProof": [], "warning": false, "warningBytes": 786_432,
        });
        let with: InstallationDiagnostics = serde_json::from_value(value).unwrap();
        let fields = technical(&with);
        assert!(status(&with).contains(&(
            "Recovery history",
            "The machine is keeping extra history for recovery.".into()
        )));
        assert!(fields.contains(&("Condition", "loss_retention_held".into())));
        assert!(fields.contains(&("Retained", "512 bytes of 1 MB, in 4 entries".into())));
        assert!(fields.contains(&("Voters without proof", "None".into())));
        let mut warned = with;
        warned.loss_retention.as_mut().unwrap().warning = true;
        let summary = status(&warned);
        let recovery = &summary
            .iter()
            .find(|(label, _)| *label == "Recovery history")
            .unwrap()
            .1;
        assert!(recovery.contains("history kept for recovery is close to its limit"));
        assert!(recovery.contains("refuses most new changes"));
        assert!(recovery.contains("until the machines that confirm changes catch up"));
        assert!(
            recovery.contains("check that those machines are online and can reach one another")
        );
        let mut labels: Vec<_> = fields.iter().map(|(label, _)| *label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), fields.len(), "every label once");
    }
}
