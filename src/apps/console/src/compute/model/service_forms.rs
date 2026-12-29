//! The form that changes what one container of a service listens on and is
//! checked by. Its size has a form of its own, in [`super::service_create`]. What is typed
//! is checked before anything is sent, by the rules of the contract.

use canaveral_sdk::types::{PermanentServicePort, ServiceSpec};

use super::errors::{self, Wording};

/// The most copies the contract lets a service have.
pub const MAX_COPIES: u64 = 32;
/// The most ports of one container.
pub const MAX_PORTS: usize = 8;
/// The longest name of a port.
pub(super) const MAX_NAME: usize = 63;

/// A whole number that a person typed.
pub(super) fn number(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// What the form of a container holds.
pub struct ContainerForm<'a> {
    /// As [`ports`] reads them.
    pub ports: &'a str,
    /// The name of the port to check, or nothing for no health check.
    pub check: &'a str,
    pub interval: &'a str,
    pub timeout: &'a str,
    pub failures: &'a str,
    pub successes: &'a str,
}

/// How a container is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckEntry {
    pub port: String,
    pub interval_seconds: u64,
    pub timeout_seconds: u64,
    pub failure_threshold: u64,
    pub success_threshold: u64,
}

impl CheckEntry {
    /// The check of `port` that a form starts with.
    pub fn usual(port: &str) -> Self {
        Self {
            port: port.to_owned(),
            interval_seconds: 10,
            timeout_seconds: 5,
            failure_threshold: 3,
            success_threshold: DEFAULT_SUCCESSES,
        }
    }
}

/// A container as the form describes it, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerEntry {
    /// Each port's name and number.
    pub ports: Vec<(String, u64)>,
    pub check: Option<CheckEntry>,
}

/// Whether `name` is one that the contract takes for a service or a port.
pub(crate) fn label(name: &str) -> bool {
    let ends = |character: Option<char>| character.is_some_and(|one| one != '-');
    name.len() <= MAX_NAME
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && ends(name.chars().next())
        && ends(name.chars().next_back())
}

/// Ports that a person typed: a name and a number each, separated by commas,
/// such as "http 8080, metrics 9090". Nothing typed is no port.
pub(super) fn ports(text: &str) -> Result<Vec<(String, u64)>, Wording> {
    let ports: Vec<_> = text
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let words: Vec<_> = part.split_whitespace().collect();
            let [name, port] = words.as_slice() else {
                return Err(errors::PORTS_INVALID);
            };
            let port = number(port).filter(|port| (1..=u64::from(u16::MAX)).contains(port));
            match port {
                Some(port) if label(name) => Ok(((*name).to_owned(), port)),
                _ => Err(errors::PORTS_INVALID),
            }
        })
        .collect::<Result<_, _>>()?;
    if ports.len() > MAX_PORTS {
        return Err(errors::PORTS_INVALID);
    }
    Ok(ports)
}

/// Ports as a person types them, which [`ports`] reads back.
fn ports_entry(ports: &[PermanentServicePort]) -> String {
    ports
        .iter()
        .map(|port| format!("{} {}", port.name, port.port))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Checks the form of container `index` of the service of `spec`. A copy has
/// each port once, by name and by number, in all its containers together.
pub fn container(
    form: &ContainerForm<'_>,
    spec: &ServiceSpec,
    index: usize,
) -> Result<ContainerEntry, Wording> {
    let ports = ports(form.ports).map_err(|error| error.at(0))?;
    let others = spec.workload.config.containers.iter().enumerate();
    let mut taken: Vec<_> = others
        .filter(|(other, _)| *other != index)
        .flat_map(|(_, other)| &other.ports)
        .map(|port| (port.name.as_str(), port.port))
        .collect();
    for (name, port) in &ports {
        if taken.iter().any(|(known, at)| known == name || at == port) {
            return Err(errors::PORTS_TWICE.at(0));
        }
        taken.push((name, *port));
    }
    let check = match form.check.trim() {
        "" => None,
        name if !ports.iter().any(|(port, _)| port == name) => {
            return Err(errors::CHECK_PORT_UNKNOWN.at(1));
        }
        name => {
            let within = |text: &str, most: u64| {
                number(text)
                    .filter(|number| (1..=most).contains(number))
                    .ok_or(errors::CHECK_INVALID)
            };
            let interval_seconds = within(form.interval, 3600).map_err(|error| error.at(2))?;
            Some(CheckEntry {
                port: name.to_owned(),
                interval_seconds,
                timeout_seconds: within(form.timeout, interval_seconds)
                    .map_err(|error| error.at(3))?,
                failure_threshold: within(form.failures, 20).map_err(|error| error.at(4))?,
                success_threshold: within(form.successes, 20).map_err(|error| error.at(5))?,
            })
        }
    };
    Ok(ContainerEntry { ports, check })
}

/// How many times in a row a check has to pass when the service does not say.
pub const DEFAULT_SUCCESSES: u64 = 2;

/// What the form of a container holds when it opens, in the order of
/// [`ContainerForm`].
pub struct ContainerFill {
    pub ports: String,
    pub check: String,
    pub interval: String,
    pub timeout: String,
    pub failures: String,
    pub successes: String,
}

/// The form of container `index` of the service of `spec`, filled in. The
/// numbers of a container without a health check are a start for one.
pub fn container_fill(spec: &ServiceSpec, index: usize) -> Option<ContainerFill> {
    let container = spec.workload.config.containers.get(index)?;
    let check = container.health_check.iter().flatten().next();
    let number = |of: fn(&canaveral_sdk::types::PermanentHealthCheck) -> u64, start: u64| {
        check.map_or(start, of).to_string()
    };
    Some(ContainerFill {
        ports: ports_entry(&container.ports),
        check: check.map(|check| check.port.clone()).unwrap_or_default(),
        interval: number(|check| check.interval_seconds, 10),
        timeout: number(|check| check.timeout_seconds, 5),
        failures: number(|check| check.failure_threshold, 3),
        successes: number(
            |check| check.success_threshold.unwrap_or(DEFAULT_SUCCESSES),
            DEFAULT_SUCCESSES,
        ),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: &str = "1b000000-0000-4000-8000-000000000001";

    fn spec() -> ServiceSpec {
        let container = |name: &str, port: u64| {
            json!({ "name": name, "image": { "id": ID }, "ports": [{ "name": name, "port": port }],
                    "resources": { "cpuMillicores": 500, "memoryBytes": 1024, "diskBytes": 0,
                                   "gpuMemoryBytes": 0 },
                    "restartPolicy": "always", "secrets": [], "volumes": [] })
        };
        serde_json::from_value(json!({
            "name": "web", "schemaVersion": 1, "workload": { "kind": "service", "config": {
                "architecture": "x86_64", "replicas": 1,
                "containers": [container("http", 8080), container("proxy", 9000)] } }
        }))
        .unwrap()
    }

    fn form<'a>(ports: &'a str, check: &'a str) -> ContainerForm<'a> {
        ContainerForm {
            ports,
            check,
            interval: "10",
            timeout: "5",
            failures: "3",
            successes: "2",
        }
    }

    #[test]
    fn a_container_form_is_checked_before_it_is_sent() {
        let spec = spec();
        let read = |form: &ContainerForm<'_>| container(form, &spec, 0);
        let entry = read(&form("http 8080, metrics 9090", " http ")).unwrap();
        assert_eq!(
            entry.ports,
            [("http".to_owned(), 8080), ("metrics".to_owned(), 9090)]
        );
        assert_eq!(entry.check.unwrap().port, "http");
        assert_eq!(read(&form("", "")).unwrap().check, None);

        let refused = |form: ContainerForm<'_>| read(&form).unwrap_err();
        for ports in ["8080", "Http 8080", "http 0", "http 65536", "-a 1", "a b 1"] {
            assert_eq!(refused(form(ports, "")), errors::PORTS_INVALID);
        }
        // The other container has proxy, on 9000.
        for ports in ["a 1, a 2", "a 1, b 1", "proxy 1", "a 9000"] {
            assert_eq!(refused(form(ports, "")), errors::PORTS_TWICE);
        }
        assert_eq!(
            refused(form("http 8080", "web")),
            errors::CHECK_PORT_UNKNOWN
        );
        // An answer has to arrive before the next check.
        let mut slow = form("http 8080", "http");
        slow.timeout = "11";
        assert_eq!(refused(slow), errors::CHECK_INVALID);
        // Numbers without a port to check are not read.
        let mut off = form("http 8080", "");
        off.interval = "";
        assert!(read(&off).is_ok());
    }
}
