//! Reads what the programs and files of a Linux system say about it.

use super::{
    details::{
        Disk, Hardware, LINE_CHARS, LOG_LINES, Log, LogLine, Network, Service, service_name,
    },
    plain,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    net::IpAddr,
    path::Path,
};

/// The most of a log in one answer, so that it fits with its other fields.
const LOG_BYTES: usize = 160 * 1024;
const MOST: usize = 256;

/// The services in the output of `systemctl show`, one block of NAME=VALUE for
/// each. Those that did their work and ended are left out, except when they
/// can be restarted.
pub(super) fn services(output: &str, restartable: impl Fn(&str) -> bool) -> Vec<Service> {
    let mut services: Vec<Service> = Vec::new();
    for block in output.split("\n\n") {
        let value = |name: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
        };
        let (Some(name), Some(state)) = (value("Id"), value("ActiveState")) else {
            continue;
        };
        let restartable = restartable(name);
        if value("LoadState") != Some("loaded")
            || !service_name(name)
            || (state == "inactive" && !restartable)
            || services.iter().any(|service| service.name == name)
        {
            continue;
        }
        services.push(Service {
            name: name.into(),
            description: plain(value("Description").unwrap_or_default(), 256),
            state: plain(state, 64),
            reason: value("Result")
                .filter(|_| state == "failed")
                .map(|reason| plain(reason, 64)),
            started_at: value("ActiveEnterTimestamp")
                .and_then(|at| at.strip_prefix('@')?.parse().ok()),
            start_id: value("InvocationID").map(|id| plain(id, 64)),
            restartable,
        });
    }
    services.truncate(MOST);
    services
}

/// The lines in the JSON output of `journalctl`. The newest stay when they are
/// too long together.
pub(super) fn log(output: &str) -> Log {
    let mut lines = Vec::new();
    let mut bytes = 0;
    for line in output.lines().rev().take(LOG_LINES.into()) {
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let text = |name: &str| line[name].as_str();
        let line = LogLine {
            at: text("__REALTIME_TIMESTAMP")
                .and_then(|at| at.parse::<u64>().ok())
                .unwrap_or_default()
                / 1_000_000,
            from: text("_SYSTEMD_UNIT")
                .filter(|unit| unit.ends_with(".service"))
                .or(text("SYSLOG_IDENTIFIER"))
                .map(|from| plain(from, 128)),
            level: text("PRIORITY")
                .and_then(|level| level.parse().ok())
                .filter(|level| *level <= 7),
            text: message(&line["MESSAGE"]),
        };
        // JSON can double the size of a text, and adds the names of the fields.
        bytes += 2 * (line.text.len() + line.from.as_ref().map_or(0, String::len)) + 200;
        if bytes > LOG_BYTES {
            break;
        }
        lines.push(line);
    }
    lines.reverse();
    Log { lines }
}

/// journalctl writes a list of bytes when a message is no plain text.
fn message(message: &Value) -> String {
    match message {
        Value::String(text) => plain(text, LINE_CHARS),
        Value::Array(bytes) => {
            let bytes: Vec<u8> = bytes
                .iter()
                .filter_map(|byte| byte.as_u64()?.try_into().ok())
                .collect();
            plain(&String::from_utf8_lossy(&bytes), LINE_CHARS)
        }
        _ => "(too long to show)".into(),
    }
}

#[derive(Deserialize)]
struct Links {
    #[serde(rename = "Interfaces", default)]
    interfaces: Vec<Link>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", default)]
#[derive(Default)]
struct Link {
    name: String,
    r#type: String,
    operational_state: String,
    hardware_address: Vec<u8>,
    addresses: Vec<Address>,
    routes: Vec<Route>,
    #[serde(rename = "DNS")]
    dns: Vec<Address>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Address {
    address: Vec<u8>,
    prefix_length: Option<u8>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Route {
    destination_prefix_length: Option<u8>,
    gateway: Vec<u8>,
}

fn ip(bytes: &[u8]) -> Option<String> {
    let address: IpAddr = match bytes.len() {
        4 => <[u8; 4]>::try_from(bytes).ok()?.into(),
        16 => <[u8; 16]>::try_from(bytes).ok()?.into(),
        _ => return None,
    };
    Some(address.to_string())
}

/// The network ports in the JSON output of `networkctl`.
pub(super) fn networks(output: &str) -> serde_json::Result<Vec<Network>> {
    let links = serde_json::from_str::<Links>(output)?.interfaces;
    Ok(links
        .into_iter()
        .filter(|link| link.r#type != "loopback")
        .take(MOST)
        .map(|link| {
            let mac: Vec<_> = link
                .hardware_address
                .iter()
                .take(32)
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let addresses = |list: &[Address]| -> Vec<String> {
                list.iter()
                    .filter_map(|address| {
                        let ip = ip(&address.address)?;
                        Some(match address.prefix_length {
                            Some(length) => format!("{ip}/{length}"),
                            None => ip,
                        })
                    })
                    .take(64)
                    .collect()
            };
            Network {
                name: plain(&link.name, 64),
                kind: plain(&link.r#type, 64),
                state: plain(&link.operational_state, 64),
                hardware_address: (!mac.is_empty()).then(|| mac.join(":")),
                addresses: addresses(&link.addresses),
                gateways: link
                    .routes
                    .iter()
                    .filter(|route| route.destination_prefix_length == Some(0))
                    .filter_map(|route| ip(&route.gateway))
                    .take(64)
                    .collect(),
                name_servers: addresses(&link.dns),
            }
        })
        .collect())
}

/// What the kernel says about the machine. `space` is the size and the free
/// room of the disk that the machine keeps everything on.
pub(super) fn hardware(root: &Path, networks: Vec<Network>, space: (u64, u64)) -> Hardware {
    let read = |name: &str| -> io::Result<String> {
        let mut text = String::new();
        fs::File::open(root.join(name))?
            .take(256 * 1024)
            .read_to_string(&mut text)?;
        Ok(text)
    };
    let word = |name: &str| {
        let text = plain(
            read(name)
                .ok()?
                .trim_matches(|c: char| c == '\0' || c.is_whitespace()),
            128,
        );
        (!text.is_empty()).then_some(text)
    };
    let dmi = |name: &str| word(&format!("sys/class/dmi/id/{name}"));
    let model = match (dmi("sys_vendor"), dmi("product_name")) {
        (Some(vendor), Some(product)) => Some(format!("{vendor} {product}")),
        (vendor, product) => product
            .or(vendor)
            .or_else(|| word("sys/firmware/devicetree/base/model")),
    };
    let cpus = read("proc/cpuinfo").unwrap_or_default();
    let field = |text: &str, name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.trim_start().strip_prefix(':'))
            .map(|value| value.trim().to_owned())
    };
    let memory = read("proc/meminfo").unwrap_or_default();
    let mut disks: Vec<_> = fs::read_dir(root.join("sys/block"))
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let path = format!("sys/block/{name}");
            // Only a real disk has a device behind it.
            root.join(&path)
                .join("device")
                .try_exists()
                .ok()
                .filter(|real| *real)?;
            let sectors: u64 = word(&format!("{path}/size"))?.parse().ok()?;
            (sectors > 0).then(|| Disk {
                model: word(&format!("{path}/device/model"))
                    .or_else(|| word(&format!("{path}/device/name"))),
                bytes: sectors * 512,
                removable: word(&format!("{path}/removable")).as_deref() == Some("1"),
                name: plain(&name, 64),
            })
        })
        .collect();
    disks.sort_by(|a, b| a.name.cmp(&b.name));
    disks.truncate(MOST);
    Hardware {
        model,
        firmware: dmi("bios_version"),
        processor: field(&cpus, "model name").map(|name| plain(&name, 128)),
        threads: cpus
            .lines()
            .filter(|line| line.starts_with("processor"))
            .count() as u32,
        memory_bytes: field(&memory, "MemTotal")
            .and_then(|size| size.strip_suffix(" kB")?.parse::<u64>().ok())
            .unwrap_or_default()
            * 1024,
        space_bytes: space.0,
        free_bytes: space.1,
        disks,
        networks,
    }
}

#[cfg(test)]
mod tests {
    use super::super::details::services_valid;
    use super::*;

    #[test]
    fn services_are_read_from_systemctl() {
        let output = "Result=success\nInvocationID=0123abcd\nId=canaveral-core.service\nDescription=Canaveral=core\nLoadState=loaded\nActiveState=active\nActiveEnterTimestamp=@1700000000\n\n\
            Id=broken.service\nDescription=A \u{1b}[31m word\nLoadState=loaded\nActiveState=failed\nResult=exit-code\nActiveEnterTimestamp=\nInvocationID=\n\n\
            Id=done.service\nLoadState=loaded\nActiveState=inactive\n\n\
            Id=stopped.service\nLoadState=loaded\nActiveState=inactive\n\n\
            Id=gone.service\nLoadState=not-found\nActiveState=inactive\n";
        let found = services(output, |name| {
            ["canaveral-core.service", "stopped.service", "gone.service"].contains(&name)
        });
        assert!(services_valid(&found));
        let names: Vec<_> = found.iter().map(|service| service.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "canaveral-core.service",
                "broken.service",
                "stopped.service"
            ]
        );
        assert_eq!(found[0].description, "Canaveral=core");
        assert_eq!(found[0].start_id.as_deref(), Some("0123abcd"));
        assert_eq!(found[0].started_at, Some(1_700_000_000));
        assert_eq!(
            (found[0].reason.as_deref(), found[0].restartable),
            (None, true)
        );
        assert_eq!(found[1].reason.as_deref(), Some("exit-code"));
        assert_eq!((found[1].started_at, found[1].restartable), (None, false));
    }

    #[test]
    fn a_log_keeps_the_newest_lines_as_plain_text() {
        let output = concat!(
            r#"{"__REALTIME_TIMESTAMP":"1700000000999999","_SYSTEMD_UNIT":"a.service","PRIORITY":"3","MESSAGE":"one\u001b[2J"}"#,
            "\nnot json\n",
            r#"{"__REALTIME_TIMESTAMP":"1700000001000000","SYSLOG_IDENTIFIER":"kernel","MESSAGE":[104,105,255]}"#,
            "\n",
            r#"{"__REALTIME_TIMESTAMP":"1700000002000000","_SYSTEMD_UNIT":"init.scope","MESSAGE":null}"#,
            "\n",
        );
        let read = log(output);
        assert!(read.valid());
        assert_eq!(read.lines.len(), 3);
        assert_eq!(read.lines[0].at, 1_700_000_000);
        assert_eq!(read.lines[0].from.as_deref(), Some("a.service"));
        assert_eq!(
            (read.lines[0].level, read.lines[0].text.as_str()),
            (Some(3), "one [2J")
        );
        assert_eq!(read.lines[1].from.as_deref(), Some("kernel"));
        assert_eq!(read.lines[1].text, "hi\u{fffd}");
        assert_eq!(read.lines[2].text, "(too long to show)");

        let many: String = (0..600)
            .map(|at| {
                let text = "\\\"".repeat(1500);
                format!("{{\"__REALTIME_TIMESTAMP\":\"{at}000000\",\"MESSAGE\":\"{text}\"}}\n")
            })
            .collect();
        let read = log(&many);
        assert!(read.valid());
        assert_eq!(read.lines.last().unwrap().at, 599);
        let size = serde_json::to_vec(&super::super::Answer::Log(read))
            .unwrap()
            .len();
        assert!(size < super::super::ANSWER_BYTES, "{size}");

        // Any program can choose a long name for itself.
        let name = "\u{1f680}".repeat(200);
        let line = format!("{{\"SYSLOG_IDENTIFIER\":\"{name}\",\"MESSAGE\":\"short\"}}\n");
        let read = log(&line.repeat(LOG_LINES.into()));
        assert!(read.valid());
        let size = serde_json::to_vec(&super::super::Answer::Log(read))
            .unwrap()
            .len();
        assert!(size < super::super::ANSWER_BYTES, "{size}");
    }

    #[test]
    fn hardware_is_read_from_the_kernel_and_the_network_service() {
        let networks = networks(
            r#"{"Interfaces":[{"Index":1,"Name":"lo","Type":"loopback"},
            {"Name":"end0","Type":"ether","OperationalState":"routable","HardwareAddress":[2,0,0,0,0,10],
            "Addresses":[{"Family":2,"Address":[192,0,2,7],"PrefixLength":24}],
            "Routes":[{"DestinationPrefixLength":0,"Gateway":[192,0,2,1]},{"DestinationPrefixLength":24}],
            "DNS":[{"Family":2,"Address":[192,0,2,53]}]}]}"#,
        )
        .unwrap();
        // What cannot be read is not the same as a machine without ports.
        assert!(super::networks(r#"{"Interfaces":[{"Name":7}]}"#).is_err());
        assert_eq!(networks.len(), 1);
        assert_eq!(
            networks[0].hardware_address.as_deref(),
            Some("02:00:00:00:00:0a")
        );
        assert_eq!(networks[0].addresses, ["192.0.2.7/24"]);
        assert_eq!(networks[0].gateways, ["192.0.2.1"]);
        assert_eq!(networks[0].name_servers, ["192.0.2.53"]);

        let root = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("sys/class/dmi/id/sys_vendor", "Example\n"),
            ("sys/class/dmi/id/product_name", "Machine 1\n"),
            (
                "proc/cpuinfo",
                "processor\t: 0\nmodel name\t: CPU: fast\n\nprocessor\t: 1\nmodel name\t: CPU: fast\n",
            ),
            ("proc/meminfo", "MemTotal:        1024 kB\n"),
            ("sys/block/sda/size", "8\n"),
            ("sys/block/sda/removable", "1\n"),
            ("sys/block/sda/device/model", "Stick   \n"),
            ("sys/block/dm-0/size", "8\n"),
        ] {
            let path = root.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let found = hardware(root.path(), networks, (100, 40));
        assert!(found.valid());
        assert_eq!(found.model.as_deref(), Some("Example Machine 1"));
        assert_eq!(found.processor.as_deref(), Some("CPU: fast"));
        assert_eq!((found.threads, found.memory_bytes), (2, 1024 * 1024));
        assert_eq!((found.space_bytes, found.free_bytes), (100, 40));
        assert_eq!(
            found.disks,
            [Disk {
                name: "sda".into(),
                model: Some("Stick".into()),
                bytes: 4096,
                removable: true,
            }]
        );
        // A small computer names itself in another place, and little is known.
        let empty = tempfile::tempdir().unwrap();
        assert!(hardware(empty.path(), Vec::new(), (0, 0)).valid());
    }
}
