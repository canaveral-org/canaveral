//! What the settings say. The names and explanations of the settings come
//! from the API.

use canaveral_sdk::types::{
    Setting, SettingChange, SettingChoice, SettingLevel, SettingLimits, SettingSource,
    SettingTakesEffect, SettingUnit, SettingValue,
};

use super::{super::settings::SettingsPlace, nodes};

pub const SECTION: &str = "Settings";
pub const LOADING: &str = "Loading settings…";
pub const CHANGE: &str = "Change";
pub const SAVE: &str = "Save";
pub const CHANGE_TITLE: &str = "Change a setting";
pub const USE_DEFAULT: &str = "Use our default";
pub const USE_CLUSTER: &str = "Use the cluster's value";
pub const ALLOWED: &str = "Allowed";
pub const NOT_USED_YET: &str = "Does not work yet";
pub const HISTORY: &str = "Changes to settings";
pub const HISTORY_LOADING: &str = "Loading changes…";
pub const HISTORY_EMPTY: &str = "Nobody has changed a setting yet.";
pub const EMPTY: &str = "There are no settings to show.";
pub const UNREADABLE_CHANGE: &str = "A change that this version of the Console cannot show.";

pub const DAYS: &str = "Days";
pub const PERCENT: &str = "Percent";
pub const NUMBER: &str = "Number";
pub const ADDRESSES: &str = "Addresses, separated by commas";
pub const PROJECT_MINIMUM: &str = "Smallest that a project may choose, or empty";
pub const PROJECT_MAXIMUM: &str = "Largest that a project may choose, or empty";
pub const MACHINE_MINIMUM: &str = "Smallest that a machine may have, or empty";
pub const MACHINE_MAXIMUM: &str = "Largest that a machine may have, or empty";

pub fn intro(place: SettingsPlace) -> &'static str {
    match place {
        SettingsPlace::Cluster => {
            "Everything you can adjust in the cluster. What you leave alone follows our defaults."
        }
        SettingsPlace::Machine(_) => {
            "What can differ on this machine. What you leave alone follows the cluster."
        }
        SettingsPlace::Project(..) => {
            "What can differ in this project. What you leave alone follows the cluster."
        }
    }
}

pub fn change_intro(place: SettingsPlace) -> &'static str {
    match place {
        SettingsPlace::Cluster => {
            "This changes the setting for the whole cluster, except where a project or a machine has its own value."
        }
        SettingsPlace::Machine(_) => "This changes the setting for this machine only.",
        SettingsPlace::Project(..) => "This changes the setting for this project only.",
    }
}

/// The words for going back, as a button and as the title of its dialog.
pub fn reset(place: SettingsPlace) -> &'static str {
    match place {
        SettingsPlace::Cluster => USE_DEFAULT,
        SettingsPlace::Machine(_) | SettingsPlace::Project(..) => USE_CLUSTER,
    }
}

pub fn reset_intro(place: SettingsPlace) -> &'static str {
    match place {
        SettingsPlace::Cluster => {
            "The setting goes back to our default and follows it from then on. Limits that you set are removed too."
        }
        SettingsPlace::Machine(_) => {
            "This machine goes back to the value of the cluster and follows it from then on."
        }
        SettingsPlace::Project(..) => {
            "This project goes back to the value of the cluster and follows it from then on."
        }
    }
}

/// How many settings this version of the Console cannot show.
pub fn unknown(count: usize) -> String {
    match count {
        1 => "The cluster has 1 more setting that this version of the Console cannot show.".into(),
        count => format!(
            "The cluster has {count} more settings that this version of the Console cannot show."
        ),
    }
}

/// A value in words, such as "14 days".
pub fn value(value: &SettingValue, unit: &SettingUnit) -> String {
    match value {
        SettingValue::Variant1(number) => match (unit, *number) {
            (SettingUnit::Days, 1) => "1 day".into(),
            (SettingUnit::Days, number) => format!("{number} days"),
            (SettingUnit::Percent, number) => format!("{number}%"),
            (_, number) => number.to_string(),
        },
        SettingValue::Variant2(addresses) => addresses.join(", "),
        SettingValue::NodeRoles(roles) => nodes::roles(roles),
        SettingValue::NodeBudgets(budgets) => nodes::budgets(budgets)
            .into_iter()
            .map(|(name, amount)| format!("{name}: {amount}"))
            .collect::<Vec<_>>()
            .join(". "),
    }
}

fn limits(limits: &SettingLimits, unit: &SettingUnit) -> Option<String> {
    let number = |number: u64| match unit {
        SettingUnit::Percent => format!("{number}%"),
        SettingUnit::Days if number == 1 => "1 day".into(),
        SettingUnit::Days => format!("{number} days"),
        _ => number.to_string(),
    };
    match (limits.minimum.flatten(), limits.maximum.flatten()) {
        (None, None) => None,
        (Some(least), None) => Some(format!("At least {}", number(least))),
        (None, Some(most)) => Some(format!("At most {}", number(most))),
        (Some(least), Some(most)) => Some(format!("{} to {}", number(least), number(most))),
    }
}

/// Where the value in use comes from.
pub fn source(setting: &Setting, place: SettingsPlace) -> String {
    let source = match &setting.source {
        SettingSource::Default => "Our default",
        SettingSource::Cluster if place == SettingsPlace::Cluster => "Chosen here",
        SettingSource::Cluster => "The cluster",
        SettingSource::Project | SettingSource::Machine => "Chosen here",
        other @ SettingSource::Unknown(_) => other.as_str(),
    };
    // The cluster's limits can change a value that nobody chose here.
    match (setting.limited, &setting.chosen) {
        (true, None) => format!("{source}, adjusted to the cluster's limits"),
        _ => source.into(),
    }
}

/// What a person reads before changing a setting.
pub fn fields(setting: &Setting, place: SettingsPlace) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("In use", value(&setting.value, &setting.unit)),
        ("Comes from", source(setting, place)),
        ("Our default", value(&setting.default, &setting.unit)),
    ];
    if let (true, Some(chosen)) = (setting.limited, &setting.chosen) {
        fields.push((
            "Chosen",
            format!(
                "{}, which the cluster does not allow now",
                value(chosen, &setting.unit)
            ),
        ));
    }
    fields.push((ALLOWED, setting.allowed.clone()));
    if let Some(limits) = setting
        .limits
        .as_ref()
        .and_then(|limits| self::limits(limits, &setting.unit))
    {
        let name = match place {
            SettingsPlace::Cluster if setting.levels.contains(&SettingLevel::Project) => {
                "For projects"
            }
            SettingsPlace::Cluster => "For machines",
            SettingsPlace::Project(..) => "For this project",
            SettingsPlace::Machine(..) => "For this machine",
        };
        fields.push((name, limits));
    }
    let works = match setting.takes_effect {
        SettingTakesEffect::NewJoins => Some("For machines that join after a change"),
        SettingTakesEffect::Live => Some("Without a restart"),
        SettingTakesEffect::NotUsedYet => {
            Some("Later: this version of Canaveral does not use it yet")
        }
        // A moment that this version does not know.
        SettingTakesEffect::Unknown(_) => None,
    };
    if let Some(works) = works {
        fields.push(("Works", works.into()));
    }
    fields
}

/// The name of a button about one setting, such as "Change Public DNS
/// resolvers".
pub fn action(label: &str, setting: &Setting) -> String {
    format!("{label}: {}", setting.name)
}

fn choice(choice: &SettingChoice, unit: &SettingUnit, cluster: bool) -> String {
    let value = choice.value.as_ref().map_or_else(
        || {
            if cluster {
                "our default"
            } else {
                "the cluster's value"
            }
            .to_owned()
        },
        |value| self::value(value, unit),
    );
    match choice.limits.as_ref().and_then(|it| limits(it, unit)) {
        Some(limits) => format!("{value} (limits: {})", limits.to_lowercase()),
        None => value,
    }
}

/// One change, such as "Ada Example changed How long a paused microVM is
/// kept from our default to 30 days". `known` are the settings of this place,
/// which name it; a machine's setting is one of the cluster's too.
pub fn change(change: &SettingChange, known: &[Setting]) -> String {
    let setting = known.iter().find(|setting| setting.key == change.key);
    let name = setting.map_or(change.key.as_str(), |setting| &setting.name);
    let unit = setting.map_or(&SettingUnit::None, |setting| &setting.unit);
    let cluster = change.level == SettingLevel::Cluster;
    let place = match change.node_id {
        Some(node) => format!(" on machine {node}"),
        None => String::new(),
    };
    format!(
        "{} changed {name}{place} from {} to {}",
        change.changed_by.display_name,
        choice(&change.from, unit, cluster),
        choice(&change.to, unit, cluster),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn setting() -> Setting {
        serde_json::from_value(json!({
            "key": "example.days", "name": "Example time", "explanation": "An example.",
            "type": "integer", "unit": "days", "levels": ["cluster", "project"],
            "takesEffect": "not_used_yet", "default": 14, "allowed": "1 to 30 days",
            "minimum": 1, "maximum": 30, "value": 30, "source": "project",
            "limited": true, "chosen": 60, "limits": { "minimum": null, "maximum": 30 },
        }))
        .unwrap()
    }

    #[test]
    fn a_setting_says_where_its_value_comes_from_and_what_limits_it() {
        let place = SettingsPlace::Project(uuid(), uuid());
        let shown = fields(&setting(), place);
        assert!(shown.contains(&("In use", "30 days".into())));
        assert!(shown.contains(&("Comes from", "Chosen here".into())));
        assert!(shown.contains(&("Our default", "14 days".into())));
        assert!(shown.contains(&(
            "Chosen",
            "60 days, which the cluster does not allow now".into()
        )));
        let shown = fields(&setting(), SettingsPlace::Cluster);
        assert!(shown.contains(&("For projects", "At most 30 days".into())));
    }

    #[test]
    fn a_default_that_the_limits_change_is_not_called_our_default() {
        let limited = Setting {
            value: serde_json::from_value(json!(7)).unwrap(),
            source: SettingSource::Default,
            chosen: None,
            ..setting()
        };
        for place in [
            SettingsPlace::Cluster,
            SettingsPlace::Machine(uuid()),
            SettingsPlace::Project(uuid(), uuid()),
        ] {
            let shown = fields(&limited, place);
            assert!(shown.contains(&("In use", "7 days".into())));
            assert!(shown.contains(&(
                "Comes from",
                "Our default, adjusted to the cluster's limits".into()
            )));
            assert!(shown.contains(&("Our default", "14 days".into())));
        }
    }

    #[test]
    fn a_change_says_who_changed_what() {
        let read = |level: &str, node: serde_json::Value| -> SettingChange {
            serde_json::from_value(json!({
                "id": uuid(), "key": "example.days", "level": level, "nodeId": node,
                "changedBy": { "accountId": uuid(), "displayName": "Ada Example" },
                "from": { "value": null, "limits": null },
                "to": { "value": 1, "limits": { "maximum": 30 } },
                "changedAt": 1,
            }))
            .unwrap()
        };
        assert_eq!(
            change(&read("cluster", json!(null)), &[setting()]),
            "Ada Example changed Example time from our default to 1 day (limits: at most 30 days)"
        );
        let on_machine = change(&read("machine", json!(uuid())), &[]);
        assert!(on_machine.contains("changed example.days on machine"));
        assert!(on_machine.contains("from the cluster's value to 1"));
    }

    fn uuid() -> canaveral_sdk::types::Id {
        "9b000000-0000-4000-8000-000000000001".parse().unwrap()
    }
}
