//! What the plugins of this build say about themselves, for a client that
//! offers them.

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use canaveral_domain::MAX_SERVED_DATABASE_NAME;
use canaveral_plugin::{Action, Plugin, Registry, Room};
use serde_json::{Value, json};

/// A name is one DNS label.
const LONGEST_NAME: usize = 63;

pub(super) fn list() -> Response {
    Json(listed(canaveral_plugins::registry())).into_response()
}

fn listed(plugins: &Registry) -> Value {
    json!({ "items": plugins.iter().map(plugin).collect::<Vec<_>>() })
}

fn plugin(plugin: &'static Plugin) -> Value {
    let endpoints = plugin
        .endpoints
        .iter()
        .map(|end| json!({ "name": end.name, "speaks": end.speaks, "port": end.port }));
    let cannot = plugin
        .cannot
        .iter()
        .map(|(action, reason)| json!({ "action": word(*action), "reason": reason }));
    let mut answer = json!({
        "name": plugin.name,
        "title": plugin.title,
        "summary": plugin.summary,
        "group": plugin.group,
        "longestName": match plugin.server {
            Some(_) => MAX_SERVED_DATABASE_NAME,
            None => LONGEST_NAME,
        },
        "endpoints": endpoints.collect::<Vec<_>>(),
        "actions": plugin.actions.iter().copied().map(word).collect::<Vec<_>>(),
        "cannot": cannot.collect::<Vec<_>>(),
    });
    if let Some(server) = plugin.server {
        answer["version"] = server.version.into();
    }
    if let Some(capacity) = plugin.capacity {
        answer["capacity"] =
            json!({ "least": room(capacity.least), "usual": room(capacity.usual) });
    }
    answer
}

fn room(room: Room) -> Value {
    json!({
        "cpuMillicores": room.cpu_millicores,
        "memoryBytes": room.memory_bytes,
        "sizeBytes": room.disk_bytes,
    })
}

fn word(action: Action) -> &'static str {
    match action {
        Action::Stop => "stop",
        Action::Pause => "pause",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_plugin::testing::{NOTES, QUEUE};

    #[test]
    fn a_plugin_that_was_never_named_here_is_listed_in_full() {
        let list = listed(&Registry::new(&[&QUEUE, &NOTES]).unwrap());
        serde_json::from_value::<canaveral_api::PluginList>(list.clone()).unwrap();
        for (item, plugin) in list["items"]
            .as_array()
            .unwrap()
            .iter()
            .zip([&NOTES, &QUEUE])
        {
            assert_eq!(item["name"], plugin.name);
            assert_eq!(item["title"], plugin.title);
            assert_eq!(item["version"].is_string(), plugin.server.is_some());
            assert_eq!(item["capacity"].is_object(), plugin.capacity.is_some());
            assert_eq!(
                item["actions"].as_array().unwrap().len()
                    + item["cannot"].as_array().unwrap().len(),
                Action::ALL.len()
            );
        }
    }
}
