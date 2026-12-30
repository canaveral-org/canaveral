use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

/// How stored data and messages name a plugin.
///
/// The name can be one that this version does not have: a newer version wrote
/// it, or the plugin was removed. It is then kept as it is, and only an attempt
/// to run it is refused. A name also serves as the feature a node reports when
/// its software has the plugin, so both follow the same rule.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct PluginName(String);

/// The text is not a plugin's name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidName;

impl fmt::Display for InvalidName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a plugin's name has 1 to 64 lowercase letters, digits and underscores")
    }
}

impl std::error::Error for InvalidName {}

impl PluginName {
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidName> {
        let name = name.into();
        if valid(&name) {
            Ok(Self(name))
        } else {
            Err(InvalidName)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn valid(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

impl fmt::Display for PluginName {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PluginName {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(input)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_of_an_unknown_plugin_is_kept_unchanged() {
        let stored = r#""from_a_newer_version_2""#;
        let name: PluginName = serde_json::from_str(stored).unwrap();
        assert_eq!(serde_json::to_string(&name).unwrap(), stored);
    }

    #[test]
    fn a_name_is_also_a_valid_feature_of_a_node() {
        let long = "a".repeat(65);
        for name in ["", "Upper", "a-b", "a b", "é", long.as_str()] {
            assert_eq!(PluginName::new(name), Err(InvalidName), "{name}");
            let stored = serde_json::to_string(name).unwrap();
            assert!(serde_json::from_str::<PluginName>(&stored).is_err());
        }
        assert!(PluginName::new("a".repeat(64)).is_ok());
    }
}
