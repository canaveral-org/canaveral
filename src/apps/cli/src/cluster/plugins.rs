//! `canaveral plugins`: what can be plugged in, from the list that the API
//! returns, and the lookups that other commands make in it.

use super::{
    render::{Cell, Listing},
    Api, Failure,
};
use canaveral_sdk::types::{Plugin, PluginList};
use serde_json::Value;

pub(super) static PLUGINS: Listing = Listing {
    columns: &[
        ("NAME", |plugin| Cell::of(&plugin["name"])),
        ("TITLE", |plugin| Cell::of(&plugin["title"])),
        ("KIND", |plugin| Cell::of(&plugin["group"])),
        ("VERSION", |plugin| Cell::of(&plugin["version"])),
        ("WHAT IT IS", |plugin| Cell::of(&plugin["summary"])),
    ],
    empty: "Nothing can be plugged in.",
};

pub(super) async fn list(api: &Api) -> Result<Value, Failure> {
    api.send(api.client.list_plugins()).await
}

/// The plugin called `name` in `group`, or `None` when it is not in the list.
pub(super) async fn find(api: &Api, group: &str, name: &str) -> Result<Option<Plugin>, Failure> {
    let list: PluginList =
        serde_json::from_value(list(api).await?).map_err(|_| Failure::Network)?;
    Ok(list
        .items
        .into_iter()
        .find(|plugin| plugin.group == group && plugin.name == name))
}
