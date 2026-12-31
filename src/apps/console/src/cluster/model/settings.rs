//! What a person types for a setting, by the kind of its value. A new setting
//! of a kind that is here needs nothing new.

use canaveral_sdk::types::{
    Id, NodeBudgets, Setting, SettingLevel, SettingLimits, SettingPatch, SettingType, SettingUnit,
    SettingValue,
};
use serde_json::{Value, json};

use super::{
    errors::{self, Wording},
    format,
    forms::{self, BudgetForm},
    text::{nodes, settings as words},
};

/// Where settings are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPlace {
    Cluster,
    Machine(Id),
    /// An organisation and its project.
    Project(Id, Id),
}

/// The settings at one place.
#[derive(Clone, Debug)]
pub struct Settings {
    pub version: u64,
    pub items: Vec<Setting>,
    /// How many settings this version of the Console cannot show.
    pub unknown: usize,
}

/// A field of the form: its id, its label and what it starts with.
pub type Entry = (&'static str, &'static str, String, Option<&'static str>);

fn budgets(value: &SettingValue) -> Option<&NodeBudgets> {
    match value {
        SettingValue::NodeBudgets(budgets) => Some(budgets),
        _ => None,
    }
}

fn number(value: &SettingValue) -> Option<u64> {
    match value {
        SettingValue::Variant1(value) => Some(*value),
        _ => None,
    }
}

/// Whether the cluster can limit what projects or machines choose.
fn takes_limits(setting: &Setting, place: SettingsPlace) -> bool {
    place == SettingsPlace::Cluster
        && setting.r#type == SettingType::Integer
        && setting.levels.len() > 1
}

fn limits(setting: &Setting) -> (Option<u64>, Option<u64>) {
    setting.limits.as_ref().map_or((None, None), |limits| {
        (limits.minimum.flatten(), limits.maximum.flatten())
    })
}

/// What the form of a setting asks for, starting with what is chosen here, or
/// else with the value in use. Nothing for a kind that this version does not
/// know.
pub fn entries(setting: &Setting, place: SettingsPlace) -> Vec<Entry> {
    let value = setting.chosen.as_ref().unwrap_or(&setting.value);
    let mut entries = match (&setting.r#type, value) {
        (SettingType::Integer, value) => vec![(
            "setting-value",
            match setting.unit {
                SettingUnit::Days => words::DAYS,
                SettingUnit::Percent => words::PERCENT,
                _ => words::NUMBER,
            },
            number(value).map_or_else(String::new, |value| value.to_string()),
            None,
        )],
        (SettingType::PublicAddresses, SettingValue::Variant2(addresses)) => {
            vec![(
                "setting-value",
                words::ADDRESSES,
                addresses.join(", "),
                None,
            )]
        }
        (SettingType::NodeRoles, SettingValue::NodeRoles(roles)) => {
            vec![(
                "setting-value",
                nodes::ROLES,
                forms::roles_entry(roles),
                None,
            )]
        }
        (SettingType::NodeBudgets, SettingValue::NodeBudgets(budgets)) => {
            forms::budget_entries(budgets)
                .map(|(group, id, label, value)| (id, label, value, Some(group)))
                .collect()
        }
        // A kind that this version does not know. It is shown, not changed.
        _ => Vec::new(),
    };
    if takes_limits(setting, place) {
        let (smallest, largest) = limits(setting);
        let entry = |limit: Option<u64>| limit.map_or_else(String::new, |limit| limit.to_string());
        let project = setting.levels.contains(&SettingLevel::Project);
        entries.push((
            "setting-minimum",
            if project {
                words::PROJECT_MINIMUM
            } else {
                words::MACHINE_MINIMUM
            },
            entry(smallest),
            None,
        ));
        entries.push((
            "setting-maximum",
            if project {
                words::PROJECT_MAXIMUM
            } else {
                words::MACHINE_MAXIMUM
            },
            entry(largest),
            None,
        ));
    }
    entries
}

fn whole(text: &str) -> Result<u64, Wording> {
    let text = text.trim();
    // `parse` alone also takes a plus sign.
    Some(text)
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .filter(|number| *number <= format::MAX_AMOUNT)
        .ok_or(errors::SETTING_NUMBER_INVALID)
}

fn limit(text: &str) -> Result<Option<u64>, Wording> {
    if text.trim().is_empty() {
        Ok(None)
    } else {
        whole(text).map(Some)
    }
}

/// The value that was typed. The API checks the range, and says what is
/// allowed.
fn typed(setting: &Setting, texts: &[String]) -> Result<Value, Wording> {
    Ok(match (&setting.r#type, texts) {
        (SettingType::Integer, [text, ..]) => json!(whole(text).map_err(|error| error.at(0))?),
        (SettingType::PublicAddresses, [text, ..]) => json!(
            text.split(|character: char| character == ',' || character.is_whitespace())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
        ),
        (SettingType::NodeRoles, [text, ..]) => {
            json!(forms::roles(text).map_err(|error| error.at(0))?)
        }
        (SettingType::NodeBudgets, fields) => {
            let form = BudgetForm::from_fields(fields)?;
            let current = setting.chosen.as_ref().unwrap_or(&setting.value);
            let current = budgets(current).ok_or(errors::NOT_LOADED)?;
            json!(forms::budgets(current, &form)?)
        }
        _ => return Err(errors::NOT_LOADED),
    })
}

/// The change that the form asks for: only what differs from what was chosen
/// here. Saving the value in use as it is chooses it, so that a new default
/// no longer changes it.
pub fn patch(
    setting: &Setting,
    place: SettingsPlace,
    texts: &[String],
) -> Result<SettingPatch, Wording> {
    let value = typed(setting, texts)?;
    let value: SettingValue =
        serde_json::from_value(value).map_err(|_| errors::SETTING_NUMBER_INVALID)?;
    let limits = match texts {
        [_, smallest, largest] if takes_limits(setting, place) => {
            let typed = (
                limit(smallest).map_err(|error| error.at(1))?,
                limit(largest).map_err(|error| error.at(2))?,
            );
            (typed != limits(setting)).then_some(SettingLimits {
                minimum: Some(typed.0),
                maximum: Some(typed.1),
            })
        }
        _ => None,
    };
    let changed = match &setting.chosen {
        Some(chosen) => *chosen != value,
        None => value != setting.value || limits.is_none(),
    };
    if !changed && limits.is_none() {
        return Err(errors::SERVICE_NOT_CHANGED);
    }
    Ok(SettingPatch {
        key: setting.key.clone(),
        value: changed.then_some(value),
        limits,
        reset: None,
    })
}

/// Back to the level above, and in the end to our default.
pub fn reset(setting: &Setting) -> SettingPatch {
    SettingPatch {
        key: setting.key.clone(),
        value: None,
        limits: None,
        reset: Some(true),
    }
}

/// Whether something was chosen here that a reset takes away.
pub fn is_chosen(setting: &Setting, place: SettingsPlace) -> bool {
    setting.chosen.is_some() || (place == SettingsPlace::Cluster && setting.limits.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(kind: &str, value: Value) -> Setting {
        serde_json::from_value(json!({
            "key": "example.value", "name": "Example", "explanation": "An example.",
            "type": kind, "unit": "days", "levels": ["cluster", "project"],
            "takesEffect": "not_used_yet", "default": value, "allowed": "1 to 365 days",
            "minimum": 1, "maximum": 365, "value": value, "source": "default",
            "limited": false, "chosen": null, "limits": null,
        }))
        .unwrap()
    }

    const PROJECT: SettingsPlace = SettingsPlace::Project(Id::nil(), Id::nil());

    fn sent(setting: &Setting, place: SettingsPlace, texts: &[&str]) -> Result<Value, Wording> {
        let texts: Vec<_> = texts.iter().map(ToString::to_string).collect();
        patch(setting, place, &texts).map(|patch| json!(patch))
    }

    /// What the form starts with reads back as the same value, whatever the
    /// kind of the setting.
    #[test]
    fn every_kind_of_value_has_a_form_that_reads_back() {
        let amounts = json!({
            "cpuMillicores": 501, "memoryBytes": (1 << 30) + 1, "diskBytes": 7, "gpuMemoryBytes": 3,
        });
        let values = [
            ("integer", json!(14)),
            ("public_addresses", json!(["1.1.1.1", "9.9.9.9"])),
            ("node_roles", json!({ "control": true, "host": ["vm"] })),
            (
                "node_budgets",
                json!({
                    "permanent": amounts, "ephemeral": amounts, "headroom": amounts,
                    "failoverReserve": amounts, "volumeBytes": 7,
                }),
            ),
        ];
        assert_eq!(values.len(), SettingType::KNOWN.len());
        for (kind, value) in values {
            let setting = setting(kind, value.clone());
            let entries = entries(&setting, PROJECT);
            assert!(!entries.is_empty(), "{kind} has no form");
            let texts: Vec<_> = entries.iter().map(|entry| entry.2.as_str()).collect();
            // Nothing was chosen, so saving the value in use chooses it.
            assert_eq!(
                sent(&setting, PROJECT, &texts),
                Ok(json!({ "key": "example.value", "value": value })),
                "{kind}"
            );
        }
    }

    #[test]
    fn only_what_changed_is_sent() {
        let cluster = SettingsPlace::Cluster;
        let mut days = setting("integer", json!(14));
        assert_eq!(entries(&days, cluster).len(), 3);
        // Limits alone do not choose the value too.
        assert_eq!(
            sent(&days, cluster, &["14", "", "30"]),
            Ok(json!({ "key": "example.value", "limits": { "minimum": null, "maximum": 30 } }))
        );
        days.chosen = serde_json::from_value(json!(20)).unwrap();
        days.limits = serde_json::from_value(json!({ "minimum": 2, "maximum": 30 })).unwrap();
        assert_eq!(
            sent(&days, cluster, &["20", "2", "30"]),
            Err(errors::SERVICE_NOT_CHANGED)
        );
        assert_eq!(
            sent(&days, cluster, &["21", "2", "30"]),
            Ok(json!({ "key": "example.value", "value": 21 }))
        );
        // Emptied limits open the range again.
        assert_eq!(
            sent(&days, cluster, &["20", "", ""]),
            Ok(json!({ "key": "example.value", "limits": { "minimum": null, "maximum": null } }))
        );
        // A project has no limits to set.
        assert_eq!(entries(&days, PROJECT).len(), 1);
    }

    #[test]
    fn a_number_is_whole_and_without_its_unit() {
        let days = setting("integer", json!(14));
        for wrong in [
            "",
            "14 days",
            "1.5",
            "-1",
            "+3",
            "99999999999999999999",
            "9007199254740992",
        ] {
            assert_eq!(
                sent(&days, PROJECT, &[wrong]),
                Err(errors::SETTING_NUMBER_INVALID),
                "{wrong}"
            );
        }
    }
}
