//! The settings of the cluster, of one machine or of one project: what is in
//! use, who changed what, and a change. The screen draws them from the list
//! that the API returns, so a new setting needs no new code here.

use canaveral_sdk::{
    ListOptions,
    types::{Id, Setting, SettingChange, SettingPatch},
};
use gpui_kit::{App, AppContext as _, Entity};
use serde_json::Value;

use super::{Live, pages};
use crate::{
    api::{
        MutationId,
        changes::{client, send},
    },
    model::{
        errors::Wording,
        settings::{Settings, SettingsPlace},
    },
};

/// The settings at `place` with the values in use.
pub fn settings(place: SettingsPlace, cx: &mut App) -> Entity<Live<Settings>> {
    cx.new(|cx| {
        Live::call(
            move |client| match place {
                SettingsPlace::Cluster => client.list_settings(),
                SettingsPlace::Machine(id) => client.list_node_settings(id),
                SettingsPlace::Project(organisation, id) => {
                    client.list_project_settings(organisation, id)
                }
            },
            decode,
            |_| false,
            cx,
        )
    })
}

/// A setting of a kind that a newer installation added is counted, not
/// dropped: the others stay usable.
fn decode(value: Value) -> Option<Settings> {
    let version = value["version"].as_u64()?;
    let items = value["items"].as_array()?;
    let known: Vec<_> = items
        .iter()
        .filter_map(|item| serde_json::from_value::<Setting>(item.clone()).ok())
        .collect();
    Some(Settings {
        version,
        unknown: items.len() - known.len(),
        items: known,
    })
}

/// Who changed what, newest first. The cluster's history has its machines in
/// it. A change that this version cannot read is `None`.
pub fn setting_changes(
    project: Option<(Id, Id)>,
    cx: &mut App,
) -> Entity<Live<Vec<Option<SettingChange>>>> {
    cx.new(|cx| {
        pages(
            move |client, cursor| {
                let options = ListOptions {
                    cursor,
                    limit: None,
                };
                match project {
                    Some((organisation, id)) => {
                        client.list_project_setting_changes(organisation, id, options)
                    }
                    None => client.list_setting_changes(options),
                }
            },
            |item| Some(serde_json::from_value(item).ok()),
            cx,
        )
    })
}

/// Changes one setting at `place`, or goes back to the default, on the
/// version that was read.
pub fn change_setting(
    place: SettingsPlace,
    version: u64,
    patch: SettingPatch,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let call = match place {
        SettingsPlace::Cluster => client.change_setting(version, patch),
        SettingsPlace::Machine(id) => client.change_node_setting(id, version, patch),
        SettingsPlace::Project(organisation, id) => {
            client.change_project_setting(organisation, id, version, patch)
        }
    };
    Ok(send(call, true, reload, cx))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::decode;

    #[test]
    fn a_setting_of_an_unknown_kind_does_not_hide_the_others() {
        let days = json!({
            "key": "example.days", "name": "Example", "explanation": "An example.",
            "type": "integer", "unit": "days", "levels": ["cluster"],
            "takesEffect": "not_used_yet", "default": 14, "allowed": "1 to 365 days",
            "minimum": 1, "maximum": 365, "value": 14, "source": "default",
            "limited": false, "chosen": null, "limits": null,
        });
        let mut newer = days.clone();
        newer["type"] = json!("switch");
        newer["value"] = json!(true);
        let read = decode(json!({ "version": 4, "items": [newer, days] })).unwrap();
        assert_eq!((read.version, read.items.len(), read.unknown), (4, 1, 1));
        assert!(decode(json!({ "items": [] })).is_none());
    }
}
