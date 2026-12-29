//! The network settings of a machine, and what happened to the last change.
//!
//! New settings can cut a machine off, and nobody can then reach it to put the
//! old ones back. So the machine only tries them. It returns to the old ones by
//! itself, unless an operator keeps the new ones: a request that arrives over
//! the new connection shows that it works. The machine does not decide that
//! itself, because a control node always reaches itself.

use super::fits;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use uuid::Uuid;

/// One port with settings of its own. Every other port asks its network.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// The hardware address, because a name can change.
    pub port: String,
    /// With the length of the prefix. Without it, the network gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name_servers: Vec<IpAddr>,
}

impl Settings {
    /// Whether this has the right form. The machine says more about it.
    pub fn valid(&self) -> bool {
        let address = self.address.as_deref().map(address);
        port(&self.port)
            && match (address, self.router) {
                (None, router) => router.is_none(),
                (Some(None), _) => false,
                (Some(Some(address)), router) => {
                    router.is_none_or(|router| router.is_ipv4() == address.is_ipv4())
                }
            }
            && self.name_servers.len() <= 3
    }
}

/// A hardware address as Linux writes it.
fn port(text: &str) -> bool {
    text.len() == 17
        && text.bytes().enumerate().all(|(place, c)| match place % 3 {
            2 => c == b':',
            _ => matches!(c, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// The address in a text such as 192.0.2.5/24.
fn address(text: &str) -> Option<IpAddr> {
    let (address, prefix) = text.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    let longest = if address.is_ipv4() { 32 } else { 128 };
    (prefix.bytes().all(|c| c.is_ascii_digit())
        && prefix
            .parse::<u8>()
            .is_ok_and(|prefix| (1..=longest).contains(&prefix)))
    .then_some(address)
}

/// Tries settings. Without any, every port asks its network again.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Try {
    pub boot_id: Uuid,
    /// Also names the change from then on.
    pub operation_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Keep {
    pub operation_id: Uuid,
    pub change_id: Uuid,
}

/// What a machine says about it. A newer one can say more, which is ignored.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    /// The settings in use. Absent when every port asks its network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Used>,
    /// The last change since the machine started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Used {
    pub port: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<IpAddr>,
    #[serde(default)]
    pub name_servers: Vec<IpAddr>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: Uuid,
    pub state: ChangeState,
    /// Why the machine went back, for a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeState {
    /// The machine finds out whether the settings work at all.
    Trying,
    /// They seem to work. The machine goes back unless somebody keeps them.
    Waiting,
    Kept,
    Undone,
}

impl Network {
    pub fn valid(&self) -> bool {
        self.settings.as_ref().is_none_or(|used| {
            port(&used.port)
                && used
                    .address
                    .as_deref()
                    .is_none_or(|text| address(text).is_some())
                && used.name_servers.len() <= 3
        }) && self
            .change
            .as_ref()
            .and_then(|change| change.message.as_deref())
            .is_none_or(|message| fits(message, 512))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn network_settings_have_one_form() {
        let valid = |rest: Value| {
            let mut settings = json!({"port": "52:54:00:12:34:56"});
            for (name, value) in rest.as_object().unwrap() {
                settings[name] = value.clone();
            }
            serde_json::from_value::<Settings>(settings).is_ok_and(|settings| settings.valid())
        };
        for right in [
            json!({}),
            json!({"nameServers": ["192.0.2.1"]}),
            json!({"address": "192.0.2.5/24", "router": "192.0.2.1"}),
            json!({"address": "2001:db8::5/64", "router": "fe80::1"}),
        ] {
            assert!(valid(right.clone()), "{right}");
        }
        for wrong in [
            json!({"port": "eth0"}),
            json!({"port": "52:54:00:12:34:5G"}),
            json!({"address": "192.0.2.5"}),
            json!({"address": "192.0.2.5/0"}),
            json!({"address": "192.0.2.5/33"}),
            json!({"address": "192.0.2.5/+24"}),
            json!({"address": "192.0.2.5/24\nGateway=192.0.2.9"}),
            json!({"address": "192.0.2.5/24", "router": "2001:db8::1"}),
            json!({"router": "192.0.2.1"}),
            json!({"nameServers": ["192.0.2.1", "192.0.2.2", "192.0.2.3", "192.0.2.4"]}),
            json!({"nameServers": ["example.test"]}),
            json!({"wifi": {"network": "00", "password": "example"}}),
        ] {
            assert!(!valid(wrong.clone()), "{wrong}");
        }
    }

    #[test]
    fn a_newer_machine_can_say_more_about_its_network() {
        let read: Network = serde_json::from_value(json!({
            "settings": {"port": "52:54:00:12:34:56", "later": true},
            "change": {"id": Uuid::nil(), "state": "waiting", "later": true},
            "later": true,
        }))
        .unwrap();
        assert!(read.valid());
        let mut escape = read;
        escape.change.as_mut().unwrap().message = Some("\u{1b}[2J".into());
        assert!(!escape.valid());
    }
}
