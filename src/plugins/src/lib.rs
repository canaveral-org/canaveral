//! The one place that names the plugins built into Canaveral.
//!
//! To add one: make a crate beside this one that depends on
//! `canaveral-plugin` and has a `pub static PLUGIN: Plugin`, then name it in
//! `Cargo.toml` and in the list below. `tools/ci/boundaries.json` registers
//! its directory as a `plugin`.

use canaveral_plugin::{Plugin, Registry};
use std::sync::LazyLock;

static PLUGINS: &[&Plugin] = &[
    &canaveral_plugin_postgresql::PLUGIN,
    &canaveral_plugin_sqlite::PLUGIN,
];

static REGISTRY: LazyLock<Registry> =
    LazyLock::new(|| Registry::new(PLUGINS).unwrap_or_else(|refused| panic!("{refused}")));

/// Every plugin in this build. The first call panics when the list is wrong,
/// so a program makes it before it does anything else.
pub fn registry() -> &'static Registry {
    &REGISTRY
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_plugin_keeps_its_promises() {
        for plugin in super::registry().iter() {
            canaveral_plugin::testing::check(plugin);
            // Placement does not look at the needs of a server yet.
            assert!(plugin.server.is_none() || plugin.needs.is_empty());
        }
    }
}
