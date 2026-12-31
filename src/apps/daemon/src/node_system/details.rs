//! What a person can look at in a machine: its services, their log and its
//! hardware.

use super::fits;
use serde::{Deserialize, Serialize};

/// The most lines of the log in one answer.
pub const LOG_LINES: u16 = 500;
/// The most characters in one line of the log.
pub const LINE_CHARS: usize = 2000;
const ITEMS: usize = 256;

/// Which part of the log since the last start of the machine.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    pub lines: u16,
}

impl LogRequest {
    pub fn valid(&self) -> bool {
        (1..=LOG_LINES).contains(&self.lines) && self.service.as_deref().is_none_or(service_name)
    }
}

/// Whether this can only be the name of one service: no pattern, no option.
pub fn service_name(name: &str) -> bool {
    name.len() <= 128
        && name.strip_suffix(".service").is_some_and(|name| {
            name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:@\\".contains(c))
        })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub name: String,
    pub description: String,
    /// The word of systemd, such as active, inactive or failed.
    pub state: String,
    /// Why it failed, in the word of systemd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Names the last start of the service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_id: Option<String>,
    pub restartable: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Log {
    /// The oldest first.
    pub lines: Vec<LogLine>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    pub at: u64,
    /// The service, or the program when it is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// From 0 for an emergency to 7 for a detail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    pub text: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hardware {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processor: Option<String>,
    pub threads: u32,
    pub memory_bytes: u64,
    /// The room for everything that the machine keeps.
    pub space_bytes: u64,
    pub free_bytes: u64,
    pub disks: Vec<Disk>,
    pub networks: Vec<Network>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub bytes: u64,
    pub removable: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    pub name: String,
    /// The word of systemd-networkd, such as ether or wlan.
    pub kind: String,
    /// The word of systemd-networkd, such as routable, carrier or no-carrier.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware_address: Option<String>,
    /// With the length of the prefix.
    pub addresses: Vec<String>,
    pub gateways: Vec<String>,
    pub name_servers: Vec<String>,
}

fn word(text: &str) -> bool {
    fits(text, 256)
}

fn words(text: Option<&str>) -> bool {
    text.is_none_or(word)
}

/// A number that every client can read.
fn number(value: u64) -> bool {
    value < 1 << 53
}

impl Service {
    fn valid(&self) -> bool {
        service_name(&self.name)
            && word(&self.description)
            && word(&self.state)
            && words(self.reason.as_deref())
            && self.started_at.is_none_or(number)
            && words(self.start_id.as_deref())
    }
}

pub fn services_valid(services: &[Service]) -> bool {
    services.len() <= ITEMS && services.iter().all(Service::valid)
}

impl Log {
    pub fn valid(&self) -> bool {
        self.lines.len() <= usize::from(LOG_LINES)
            && self.lines.iter().all(|line| {
                number(line.at)
                    && words(line.from.as_deref())
                    && line.level.is_none_or(|level| level <= 7)
                    && fits(&line.text, LINE_CHARS)
            })
    }
}

impl Hardware {
    pub fn valid(&self) -> bool {
        words(self.model.as_deref())
            && words(self.firmware.as_deref())
            && words(self.processor.as_deref())
            && [self.memory_bytes, self.space_bytes, self.free_bytes]
                .into_iter()
                .all(number)
            && self.disks.len() <= ITEMS
            && self
                .disks
                .iter()
                .all(|disk| word(&disk.name) && words(disk.model.as_deref()) && number(disk.bytes))
            && self.networks.len() <= ITEMS
            && self.networks.iter().all(|network| {
                word(&network.name)
                    && word(&network.kind)
                    && word(&network.state)
                    && words(network.hardware_address.as_deref())
                    && [&network.addresses, &network.gateways, &network.name_servers]
                        .into_iter()
                        .all(|list| list.len() <= ITEMS && list.iter().all(|text| word(text)))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_service_can_be_named() {
        for name in ["canaveral-core.service", "getty@tty1.service"] {
            assert!(service_name(name), "{name}");
        }
        for name in [
            "",
            ".service",
            "ssh",
            "*.service",
            "a*.service",
            "-H.service",
            "../a.service",
            "a b.service",
            "a.service\n",
            "a.timer",
        ] {
            assert!(!service_name(name), "{name}");
        }
        let log = |service: Option<&str>, lines| {
            LogRequest {
                service: service.map(Into::into),
                lines,
            }
            .valid()
        };
        assert!(log(None, 1) && log(Some("a.service"), LOG_LINES));
        assert!(!log(None, 0) && !log(None, LOG_LINES + 1) && !log(Some("*"), 1));
    }
}
