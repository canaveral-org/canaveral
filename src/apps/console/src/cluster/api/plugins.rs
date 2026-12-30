//! What can be plugged in, as the installation lists it. The screens offer and
//! name what is in the list, so a new plugin needs no new code here.

use canaveral_sdk::types::Plugin;
use gpui_kit::{App, AppContext as _, Entity, Global};
use serde_json::Value;

use super::Live;

struct Plugins(Entity<Live<Vec<Plugin>>>);

impl Global for Plugins {}

/// What can be plugged in: `listPlugins`. The first call creates it; later
/// calls share it. An older installation has no such list.
pub fn plugins(cx: &mut App) -> Entity<Live<Vec<Plugin>>> {
    if let Some(Plugins(live)) = cx.try_global::<Plugins>() {
        return live.clone();
    }
    let live = cx.new(|cx| Live::call(|client| client.list_plugins(), decode, Vec::is_empty, cx));
    cx.set_global(Plugins(live.clone()));
    live
}

/// The plugins of `live` as they were last read, or none.
pub fn known_plugins(live: &Live<Vec<Plugin>>) -> &[Plugin] {
    live.last_read().map_or(&[], |read| read.value)
}

/// One that a newer installation describes in another way is left out, and
/// then shows by its stored name.
fn decode(value: Value) -> Option<Vec<Plugin>> {
    let items = value["items"].as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::decode;

    #[test]
    fn a_plugin_that_cannot_be_read_does_not_hide_the_others() {
        let known = json!({
            "name": "test_engine", "title": "Test", "summary": "A test.", "group": "database",
            "longestName": 60, "endpoints": [], "actions": ["stop", "a_new_action"], "cannot": [],
        });
        let read = decode(json!({ "items": [{ "name": "newer" }, known] })).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].title, "Test");
        assert!(decode(json!({})).is_none());
    }
}
