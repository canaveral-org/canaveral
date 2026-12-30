use crate::{name, Plugin, Requirement};
use std::{collections::BTreeMap, fmt};

/// The plugins of one build, by name.
#[derive(Debug, Default)]
pub struct Registry(BTreeMap<&'static str, &'static Plugin>);

/// Names that stored data already uses for something else. A host records the
/// profile of an ordinary container as `standard`, where a plugin's name can
/// also stand.
const RESERVED: &[&str] = &["standard"];

/// Why a list of plugins cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refused {
    InvalidName(&'static str),
    Reserved(&'static str),
    Twice(&'static str),
}

impl fmt::Display for Refused {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(out, "{name:?} is not a plugin's name"),
            Self::Reserved(name) => write!(out, "a plugin cannot be called {name}"),
            Self::Twice(name) => write!(out, "two plugins are called {name}"),
        }
    }
}

impl std::error::Error for Refused {}

impl Registry {
    pub fn new(plugins: &[&'static Plugin]) -> Result<Self, Refused> {
        let mut found = BTreeMap::new();
        for plugin in plugins {
            if !name::valid(plugin.name) {
                return Err(Refused::InvalidName(plugin.name));
            }
            if RESERVED.contains(&plugin.name) {
                return Err(Refused::Reserved(plugin.name));
            }
            if found.insert(plugin.name, *plugin).is_some() {
                return Err(Refused::Twice(plugin.name));
            }
        }
        Ok(Self(found))
    }

    pub fn get(&self, name: &str) -> Option<&'static Plugin> {
        self.0.get(name).copied()
    }

    /// Every plugin, ordered by name.
    pub fn iter(&self) -> impl Iterator<Item = &'static Plugin> + '_ {
        self.0.values().copied()
    }

    /// Who could provide each of `plugin`'s needs: other plugins for an
    /// endpoint, and nobody for a feature that `machine` lacks. An empty list
    /// of providers is a need that cannot be met.
    pub fn providers(
        &self,
        plugin: &Plugin,
        machine: impl Fn(&str) -> bool,
    ) -> Vec<(Requirement, Provided)> {
        plugin
            .needs
            .iter()
            .map(|need| {
                let provided = match need {
                    Requirement::Feature(feature) if machine(feature) => Provided::ByMachine,
                    Requirement::Feature(_) => Provided::ByNobody,
                    Requirement::Endpoint(speaks) => {
                        let names: Vec<_> = self
                            .iter()
                            .filter(|other| other.endpoints.iter().any(|end| end.speaks == *speaks))
                            .map(|other| other.name)
                            .collect();
                        if names.is_empty() {
                            Provided::ByNobody
                        } else {
                            Provided::ByPlugins(names)
                        }
                    }
                };
                (*need, provided)
            })
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Provided {
    ByMachine,
    ByPlugins(Vec<&'static str>),
    ByNobody,
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::testing::{NOTES, QUEUE};

    #[test]
    fn a_need_finds_its_provider_and_neither_plugin_knows_the_other() {
        let both = Registry::new(&[&NOTES, &QUEUE]).unwrap();
        let needs = both.providers(&NOTES, |feature| feature == "test_feature");
        assert_eq!(
            needs,
            [
                (
                    Requirement::Endpoint("test_queue"),
                    Provided::ByPlugins(vec!["test_queue"])
                ),
                (Requirement::Feature("test_feature"), Provided::ByMachine),
            ]
        );
        let alone = Registry::new(&[&NOTES]).unwrap();
        for (_, provided) in alone.providers(&NOTES, |_| false) {
            assert_eq!(provided, Provided::ByNobody);
        }
    }

    #[test]
    fn two_plugins_with_one_name_are_refused() {
        assert_eq!(
            Registry::new(&[&NOTES, &QUEUE, &NOTES]).unwrap_err(),
            Refused::Twice("test_notes")
        );
    }

    #[test]
    fn a_name_that_stored_data_already_uses_is_refused() {
        static ORDINARY: Plugin = Plugin {
            name: "standard",
            ..QUEUE
        };
        assert_eq!(
            Registry::new(&[&ORDINARY]).unwrap_err(),
            Refused::Reserved("standard")
        );
    }

    #[test]
    fn a_plugin_that_is_not_built_in_is_not_found() {
        let registry = Registry::new(&[&QUEUE]).unwrap();
        assert!(registry.get("test_queue").is_some());
        assert!(registry.get("test_notes").is_none());
    }
}
