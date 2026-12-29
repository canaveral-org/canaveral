//! The form that creates a service from an image: what it starts with once
//! the image is known, and the checks before anything is sent, by the rules of
//! the contract.

use canaveral_sdk::types::{
    EnvironmentVariable, HostRoleV1, Id, ImageLookup, ImagePlatform, ImageProblem,
    ImageProblemCode, Node, NodeInventoryPlatform, NodeState, NodeTenancy, RegistryImageRef,
};

use super::{
    errors::{self, Wording},
    format,
    service_forms::{label, number, CheckEntry, MAX_COPIES, MAX_NAME},
};

pub use super::service_forms::MAX_PORTS;

/// The most variables of one container, and the most bytes of a name, of a
/// value and of all of them together.
pub const MAX_VARIABLES: usize = 64;
const MAX_VARIABLE_NAME: usize = 128;
const MAX_VARIABLE_VALUE: usize = 4096;
const MAX_VARIABLES_TOTAL: usize = 16384;
/// The most parts of a command.
const MAX_COMMAND: usize = 64;
const MAX_PROGRAM_BYTES: usize = 256;
const MAX_ARGUMENT_BYTES: usize = 4096;
const MAX_COMMAND_BYTES: usize = 16 * 1024;

/// A port's name and number.
pub type Port = (String, u64);

/// What the form holds when an image has been found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub name: String,
    pub ports: Vec<Port>,
}

/// The parts of the form, in the order in which they are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Name,
    Size,
    Ports,
    Internet,
    Command,
    Variables,
}

/// How much each copy gets: one of a few steps, or what the person typed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Size {
    #[default]
    Small,
    Medium,
    Large,
    Own,
}

impl Size {
    pub const ALL: [Self; 4] = [Self::Small, Self::Medium, Self::Large, Self::Own];

    /// The CPUs and the memory of a step, as a person would type them.
    pub fn amounts(self) -> Option<[&'static str; 2]> {
        match self {
            Self::Small => Some(["0.25", "256 MB"]),
            Self::Medium => Some(["1", "1 GB"]),
            Self::Large => Some(["2", "4 GB"]),
            Self::Own => None,
        }
    }

    /// The same in thousandths of a CPU and in bytes.
    pub fn exact(self) -> Option<(u64, u64)> {
        let [cpu, memory] = self.amounts()?;
        Some((millicores(cpu)?, memory_bytes(memory)?))
    }

    /// The step that gives exactly this much, or one's own.
    pub fn of(each: (u64, u64)) -> Self {
        let step = Self::ALL.into_iter().find(|one| one.exact() == Some(each));
        step.unwrap_or(Self::Own)
    }
}

/// What a copy takes of a machine besides its own size, in thousandths of a
/// CPU and in bytes, where it runs in a small virtual machine: on a Mac, and on
/// a machine that several organisations share. The server counts the same.
const AROUND: (u64, u64) = (100, 128 << 20);

/// What a service that is there gets: how many copies, and the CPUs and memory
/// of each container that changes.
pub type SizeEntry = (u64, Vec<Option<(u64, u64)>>);

/// The machines of one kind that can take a service of an organisation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machines {
    pub count: usize,
    /// What each has set aside for services, and the largest copy that fits
    /// in it, in thousandths of a CPU and in bytes. One where nothing was set
    /// aside is not here.
    rooms: Vec<[(u64, u64); 2]>,
}

impl Machines {
    pub fn of(nodes: &[Node], architecture: &str, organisation: Id) -> Self {
        let takes = |node: &&Node| {
            let (cluster, placement) = (&node.cluster, &node.cluster.placement);
            let ours = match &cluster.tenancy {
                NodeTenancy::Shared(_) => true,
                NodeTenancy::Dedicated(one) => one.organisation_id == organisation,
            };
            ours && node.inventory.architecture == architecture
                && cluster.state == NodeState::Active
                && cluster.roles.host.contains(&HostRoleV1::Container)
                && !placement.draining
                && !placement.fenced
        };
        let nodes: Vec<_> = nodes.iter().filter(takes).collect();
        let rooms = nodes.iter().map(|node| {
            let room = &node.cluster.budgets.permanent;
            let room = (room.cpu_millicores, room.memory_bytes);
            let around = match (&node.inventory.platform, &node.cluster.tenancy) {
                (NodeInventoryPlatform::Linux, NodeTenancy::Dedicated(_)) => (0, 0),
                _ => AROUND,
            };
            let copy = (
                room.0.saturating_sub(around.0),
                room.1.saturating_sub(around.1),
            );
            [room, copy]
        });
        let rooms = rooms.filter(|[(cpu, memory), _]| cpu.min(memory) > &0);
        Self {
            count: nodes.len(),
            rooms: rooms.collect(),
        }
    }

    /// The room of the largest machine: the one with the most memory.
    pub fn largest(&self) -> Option<(u64, u64)> {
        let rooms = self.rooms.iter().map(|[room, _]| *room);
        rooms.max_by_key(|(cpu, memory)| (*memory, *cpu))
    }

    /// Whether a copy of this size fits on a machine that has nothing else.
    /// It does as far as anyone knows when nothing is known of a machine.
    pub fn fit(&self, (cpu, memory): (u64, u64)) -> bool {
        let mut rooms = self.rooms.iter();
        self.rooms.is_empty() || rooms.any(|[_, copy]| cpu <= copy.0 && memory <= copy.1)
    }
}

/// What several containers take together.
pub fn sum(each: impl IntoIterator<Item = (u64, u64)>) -> (u64, u64) {
    each.into_iter().fold((0, 0), |sum: (u64, u64), one| {
        (sum.0.saturating_add(one.0), sum.1.saturating_add(one.1))
    })
}

/// One copy more or less, within what the contract takes.
pub fn step(copies: u64, more: bool) -> Option<u64> {
    let copies = match more {
        true => copies.checked_add(1),
        false => copies.checked_sub(1),
    };
    copies.filter(|copies| (1..=MAX_COPIES).contains(copies))
}

/// A name for a service of `repository`: its last part, as far as the
/// contract takes it.
fn name_of(repository: &str) -> String {
    let last = repository.rsplit('/').next().unwrap_or_default();
    let name: String = last
        .chars()
        .map(|character| match character.to_ascii_lowercase() {
            one if one.is_ascii_lowercase() || one.is_ascii_digit() => one,
            _ => '-',
        })
        .take(MAX_NAME)
        .collect();
    match name.trim_matches('-') {
        "" => "service".into(),
        name => name.into(),
    }
}

/// A name for `port` that none of the `known` ones has.
fn port_name(port: u64, known: &[Port]) -> String {
    let usual = match port {
        80 | 3000 | 5000 | 8000 | 8080 => Some("http"),
        443 | 8443 => Some("https"),
        _ => None,
    };
    usual
        .filter(|usual| known.iter().all(|(name, _)| name != usual))
        .map_or_else(|| format!("port-{port}"), Into::into)
}

/// The ports an image names, each with a name of its own.
fn ports_of(platform: &ImagePlatform) -> Vec<Port> {
    let mut ports: Vec<Port> = Vec::new();
    for port in &platform.ports {
        if ports.len() < MAX_PORTS && ports.iter().all(|(_, known)| known != port) {
            ports.push((port_name(*port, &ports), *port));
        }
    }
    ports
}

/// A port that a person adds to the `known` ones. Without a name it gets one.
pub fn port(name: &str, port: &str, known: &[Port]) -> Result<Port, Wording> {
    let port = number(port)
        .filter(|port| (1..=u64::from(u16::MAX)).contains(port))
        .filter(|_| known.len() < MAX_PORTS)
        .ok_or(errors::PORT_NOT_ADDED)?;
    let name = match name.trim() {
        "" => port_name(port, known),
        name if label(name) => name.into(),
        _ => return Err(errors::PORT_NOT_ADDED),
    };
    match known
        .iter()
        .any(|(taken, at)| *taken == name || *at == port)
    {
        true => Err(errors::PORTS_TWICE),
        false => Ok((name, port)),
    }
}

/// What the form starts with for `platform` of the image that was found.
pub fn start(found: &ImageLookup, platform: &ImagePlatform) -> Start {
    Start {
        name: name_of(&found.image.repository),
        ports: ports_of(platform),
    }
}

/// The version of the image that is chosen first: one that a machine can run
/// now, if there is one.
pub fn first(found: &ImageLookup) -> usize {
    let mut platforms = found.platforms.iter();
    platforms.position(|one| one.available).unwrap_or(0)
}

/// Whether a version of the image can be chosen: a machine can run it now, or
/// no machine can run any, and the service waits for one.
pub fn can_choose(found: &ImageLookup, platform: &ImagePlatform) -> bool {
    platform.available || found.platforms.iter().all(|one| !one.available)
}

/// What stops this version of the image from starting, unless the form can
/// solve it, as with a command.
pub fn blocking(platform: &ImagePlatform) -> Vec<&ImageProblem> {
    let stops = |one: &&ImageProblem| one.blocking && one.code != ImageProblemCode::StartCommand;
    platform.problems.iter().filter(stops).collect()
}

/// Whether an image can run as the form stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ready,
    /// No machine that is there now can run it.
    Waits,
    /// It needs a command first.
    NeedsCommand,
    /// It starts, and then something may go wrong.
    Doubtful,
    /// Nothing in the form helps.
    Blocked,
}

/// Whether this version of the image can run as the form stands, and the
/// problems that are left: first what stops it. `command` and `check` say
/// whether the form has one, which solves what the image lacks.
pub fn verdict(
    platform: &ImagePlatform,
    command: bool,
    check: bool,
) -> (Verdict, Vec<&ImageProblem>) {
    let solved = |one: &ImageProblem| match one.code {
        ImageProblemCode::StartCommand => command,
        ImageProblemCode::HealthCheck => check && !one.blocking,
        _ => false,
    };
    let mut left: Vec<_> = platform
        .problems
        .iter()
        .filter(|one| !solved(one))
        .collect();
    left.sort_by_key(|one| !one.blocking);
    let verdict = if !blocking(platform).is_empty() {
        Verdict::Blocked
    } else if left.iter().any(|one| one.blocking) {
        Verdict::NeedsCommand
    } else if !left.is_empty() {
        Verdict::Doubtful
    } else if !platform.available {
        Verdict::Waits
    } else {
        Verdict::Ready
    };
    (verdict, left)
}

/// What the form holds.
pub struct ServiceForm<'a> {
    pub name: &'a str,
    pub copies: u64,
    pub cpu: &'a str,
    pub memory: &'a str,
    pub ports: &'a [Port],
    /// Whether the first port is checked.
    pub check: bool,
    /// Whether it may open connections to the internet.
    pub internet: bool,
    pub command: &'a str,
    /// Each variable's name and value.
    pub variables: &'a [(String, String)],
}

/// A service as the form describes it, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceEntry {
    pub name: String,
    pub image: RegistryImageRef,
    /// The contract's name of the architecture.
    pub architecture: String,
    pub copies: u64,
    pub cpu_millicores: u64,
    pub memory_bytes: u64,
    pub ports: Vec<(String, u64)>,
    pub check: Option<CheckEntry>,
    pub internet: bool,
    pub command: Option<Vec<String>>,
    pub variables: Vec<EnvironmentVariable>,
}

/// CPUs that a person typed, such as "0.25" or "2", in thousandths.
fn millicores(text: &str) -> Option<u64> {
    let text = text.trim();
    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || text.ends_with('.') || part.len() > 3 || !digits(whole) || !digits(part)
    {
        return None;
    }
    let part: u64 = format!("{part:0<3}").parse().ok()?;
    let millicores = whole.parse::<u64>().ok()?.checked_mul(1000)? + part;
    (1..=format::MAX_AMOUNT)
        .contains(&millicores)
        .then_some(millicores)
}

/// Memory that a person typed, such as "256 MB".
fn memory_bytes(text: &str) -> Option<u64> {
    format::parse_bytes(text).filter(|bytes| *bytes > 0)
}

/// A command that a person typed: the program and what it gets, separated by
/// spaces, with quotes around a part that has spaces. Nothing typed keeps what
/// the image starts.
fn command(text: &str) -> Result<Option<Vec<String>>, Wording> {
    let mut parts = Vec::new();
    let mut part: Option<String> = None;
    let mut quote = None;
    for character in text.trim().chars() {
        match (quote, character) {
            (Some(open), one) if one == open => quote = None,
            (Some(_), one) => part.get_or_insert_default().push(one),
            (None, '"' | '\'') => {
                quote = Some(character);
                part.get_or_insert_default();
            }
            (None, one) if one.is_whitespace() => parts.extend(part.take()),
            (None, one) => part.get_or_insert_default().push(one),
        }
    }
    parts.extend(part);
    if quote.is_some() {
        return Err(errors::COMMAND_INVALID);
    }
    match parts.first() {
        None => Ok(None),
        Some(program)
            if program_path_valid(program)
                && parts.len() <= MAX_COMMAND
                && parts
                    .iter()
                    .all(|part| part.len() <= MAX_ARGUMENT_BYTES && !part.contains('\0'))
                && parts.iter().map(String::len).sum::<usize>() <= MAX_COMMAND_BYTES =>
        {
            Ok(Some(parts))
        }
        Some(_) => Err(errors::COMMAND_INVALID),
    }
}

// Mirrors the container domain's start_arguments_valid path rule.
fn program_path_valid(program: &str) -> bool {
    if program.len() > MAX_PROGRAM_BYTES {
        return false;
    }
    if let Some(path) = program.strip_prefix('/') {
        return path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    }
    !matches!(program, "." | "")
        && !program.ends_with("/.")
        && program.split('/').all(|part| !matches!(part, "" | ".."))
}

/// The variables that a person typed. A row with nothing in it is left out.
fn variables(rows: &[(String, String)]) -> Result<Vec<EnvironmentVariable>, Wording> {
    let mut variables: Vec<EnvironmentVariable> = Vec::new();
    for (name, value) in rows {
        let name = name.trim();
        if name.is_empty() && value.is_empty() {
            continue;
        }
        let mut bytes = name.bytes();
        let valid = bytes
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        if !valid || name.len() > MAX_VARIABLE_NAME {
            return Err(errors::variable_name(name));
        }
        if variables.iter().any(|known| known.name == name) {
            return Err(errors::variable_twice(name));
        }
        if value.len() > MAX_VARIABLE_VALUE || value.contains('\0') {
            return Err(errors::variable_value(name));
        }
        variables.push(EnvironmentVariable {
            name: name.into(),
            value: value.clone(),
        });
    }
    let size = |one: &EnvironmentVariable| one.name.len() + one.value.len();
    let total: usize = variables.iter().map(size).sum();
    if variables.len() > MAX_VARIABLES || total > MAX_VARIABLES_TOTAL {
        return Err(errors::VARIABLES_TOO_LARGE);
    }
    Ok(variables)
}

/// Thousandths of a CPU and bytes as a person would type them, exactly.
/// [`size`] reads them back.
pub fn typed((cpu, memory): (u64, u64)) -> [String; 2] {
    let part = format!("{:03}", cpu % 1000);
    let cpu = match part.trim_end_matches('0') {
        "" => (cpu / 1000).to_string(),
        part => format!("{}.{part}", cpu / 1000),
    };
    [cpu, format::exact_bytes(memory)]
}

/// The CPUs and the memory that a person typed for each copy.
pub fn size(cpu: &str, memory: &str) -> Result<(u64, u64), Wording> {
    let cpu = millicores(cpu).ok_or(errors::CPUS_INVALID)?;
    Ok((cpu, memory_bytes(memory).ok_or(errors::MEMORY_INVALID)?))
}

/// The same for a container that has `kept`: an amount that reads as it did
/// stays, also when it is nothing that a person could type, such as no CPU.
pub fn resized(kept: (u64, u64), [cpu, memory]: &[String; 2]) -> Result<(u64, u64), Wording> {
    let had = typed(kept);
    let cpu = match *cpu == had[0] {
        true => Some(kept.0),
        false => millicores(cpu),
    };
    let memory = match *memory == had[1] {
        true => Some(kept.1),
        false => memory_bytes(memory),
    };
    let cpu = cpu.ok_or(errors::CPUS_INVALID)?;
    Ok((cpu, memory.ok_or(errors::MEMORY_INVALID)?))
}

/// Checks the form for `platform` of the image that was found. Everything that
/// cannot be sent is said with the part of the form that it is in.
pub fn service(
    form: &ServiceForm<'_>,
    found: &ImageLookup,
    platform: &ImagePlatform,
) -> Result<ServiceEntry, Vec<(Part, Wording)>> {
    let name = form.name.trim();
    let named = match label(name) {
        true => Ok(name),
        false => Err(errors::SERVICE_NAME_INVALID),
    };
    let starts = |one: &ImageProblem| one.blocking && one.code == ImageProblemCode::StartCommand;
    let command = match command(form.command) {
        Ok(None) if platform.problems.iter().any(starts) => Err(errors::COMMAND_MISSING),
        command => command,
    };
    let size = size(form.cpu, form.memory);
    let variables = variables(form.variables);
    let (name, (cpu_millicores, memory_bytes), command, variables) =
        match (named, size, command, variables) {
            (Ok(name), Ok(size), Ok(command), Ok(variables)) => (name, size, command, variables),
            (name, size, command, variables) => {
                let wrong = [
                    (Part::Name, name.err()),
                    (Part::Size, size.err()),
                    (Part::Command, command.err()),
                    (Part::Variables, variables.err()),
                ];
                let wrong = wrong.into_iter();
                return Err(wrong
                    .filter_map(|(part, wording)| Some((part, wording?)))
                    .collect());
            }
        };
    let first = form.ports.first().filter(|_| form.check);
    let check = first.map(|(port, _)| CheckEntry::usual(port));
    Ok(ServiceEntry {
        name: name.into(),
        image: found.image.clone(),
        architecture: platform.architecture.as_str().into(),
        copies: form.copies,
        cpu_millicores,
        memory_bytes,
        check,
        ports: form.ports.to_vec(),
        internet: form.internet,
        command,
        variables,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const OURS: &str = "0000000b-0000-4000-8000-000000000001";

    fn found(repository: &str, platforms: Value) -> ImageLookup {
        serde_json::from_value(json!({
            "image": { "registry": "docker.io", "repository": repository, "tag": "1.29",
                       "digest": format!("sha256:{}", "ab".repeat(32)) },
            "platforms": platforms,
        }))
        .unwrap()
    }

    fn platform(architecture: &str, available: bool, ports: &[u64], problems: Value) -> Value {
        json!({ "architecture": architecture, "available": available, "downloadBytes": 1024,
                "command": [], "args": [], "ports": ports, "problems": problems })
    }

    fn problem(code: &str, blocking: bool) -> Value {
        json!([{ "code": code, "blocking": blocking, "detail": "Why." }])
    }

    #[test]
    fn a_found_image_fills_in_the_form() {
        let ports = [80, 443, 8080, 6379];
        let web = found(
            "library/nginx",
            json!([platform("x86_64", true, &ports, json!([]))]),
        );
        let start = start(&web, &web.platforms[0]);
        assert_eq!(start.name, "nginx");
        let ports = start.ports.iter().map(|(name, _)| name.as_str());
        let ports: Vec<_> = ports.collect();
        assert_eq!(ports, ["http", "https", "port-8080", "port-6379"]);
        // What it fills in can be sent as it is.
        let form = form(&start.name, &start.ports, "", &[]);
        assert_eq!(
            service(&form, &web, &web.platforms[0]).unwrap().ports.len(),
            4
        );
        assert_eq!(name_of("acme/My_App.v2"), "my-app-v2");
        assert_eq!(name_of(&"a-".repeat(40)).len(), 63);
        assert_eq!(name_of("acme/__"), "service");
    }

    #[test]
    fn a_version_that_no_machine_can_run_is_not_chosen() {
        let both = |x86: bool, arm: bool| {
            let platforms = json!([
                platform("x86_64", x86, &[], json!([])),
                platform("aarch64", arm, &[], json!([])),
            ]);
            let found = found("a", platforms);
            let can = |index: usize| can_choose(&found, &found.platforms[index]);
            (first(&found), [can(0), can(1)])
        };
        assert_eq!(both(true, true), (0, [true, true]));
        assert_eq!(both(true, false), (0, [true, false]));
        assert_eq!(both(false, true), (1, [false, true]));
        // The service then waits for a machine.
        assert_eq!(both(false, false), (0, [true, true]));
    }

    #[test]
    fn a_size_is_held_against_the_machines_that_can_take_it() {
        let node = |architecture: &str, cpu: u64, memory: u64| {
            let amounts = |cpu: u64, memory: u64| {
                json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": 0,
                        "gpuMemoryBytes": 0 })
            };
            let id = "0000000a-0000-4000-8000-000000000001";
            json!({
                "id": id, "name": "one", "createdAt": 1, "version": 1,
                "inventory": { "architecture": architecture, "platform": "linux",
                               "logicalCpus": 64, "memoryBytes": 1_u64 << 38, "reportedAt": 1 },
                "cluster": {
                    "budgets": { "permanent": amounts(cpu, memory), "ephemeral": amounts(0, 0),
                                 "headroom": amounts(0, 0) },
                    "controlCa": null,
                    "identity": { "certificateFingerprint": null, "endpoints": [],
                                  "meshPublicKey": "key", "revision": 1 },
                    "incarnation": 1, "joinedAt": 1, "ledgerRevision": 1, "overCommitted": false,
                    "placement": { "draining": false, "fenced": false }, "reservationLimit": 1,
                    "roles": { "control": false, "host": ["container"] }, "state": "active",
                    "tenancy": { "kind": "shared" }, "updatedAt": 1,
                },
            })
        };
        let mut full = node("x86_64", 64_000, 64 << 30);
        full["cluster"]["placement"]["draining"] = json!(true);
        let mut other = node("x86_64", 64_000, 64 << 30);
        other["cluster"]["roles"]["host"] = json!(["vm"]);
        let nodes = json!([
            node("x86_64", 8_000, 2 << 30),
            node("x86_64", 1_000, 8 << 30),
            node("x86_64", 0, 0),
            node("aarch64", 32_000, 32 << 30),
            full,
            other,
        ]);
        let of = |nodes: Value| {
            let nodes: Vec<Node> = serde_json::from_value(nodes).unwrap();
            Machines::of(&nodes, "x86_64", OURS.parse().unwrap())
        };
        let machines = of(nodes);
        assert_eq!(machines.count, 3);
        assert_eq!(machines.largest(), Some((1_000, 8 << 30)));
        // Both amounts have to fit on the same machine, with what a copy takes
        // there besides its own size.
        let around = |cpu: u64, memory: u64| (cpu - 100, memory - (128 << 20));
        assert!(machines.fit(around(8_000, 2 << 30)));
        assert!(machines.fit(around(1_000, 8 << 30)));
        assert!(!machines.fit((8_000, 1 << 30)));
        assert!(!machines.fit((1_000, 2 << 30)));
        assert!(!machines.fit((2_000, 4 << 30)));
        // Nothing is known of a machine without a budget, nor of none.
        let unknown = of(json!([node("x86_64", 0, 0)]));
        assert_eq!((unknown.count, unknown.largest()), (1, None));
        assert!(unknown.fit((2_000, 4 << 30)) && Machines::default().fit((1, 1)));

        // One of another organisation takes none of ours. One of our own runs
        // a copy as it is, unless it is a Mac.
        let dedicated = |organisation: &str, platform: &str| {
            let mut node = node("x86_64", 2_000, 4 << 30);
            node["cluster"]["tenancy"] =
                json!({ "kind": "dedicated", "organisationId": organisation });
            node["inventory"]["platform"] = json!(platform);
            of(json!([node]))
        };
        let theirs = dedicated("0000000b-0000-4000-8000-000000000002", "linux");
        assert_eq!((theirs.count, theirs.largest()), (0, None));
        assert!(dedicated(OURS, "linux").fit((2_000, 4 << 30)));
        let mac = dedicated(OURS, "macos");
        assert_eq!(mac.largest(), Some((2_000, 4 << 30)));
        assert!(mac.fit((1_900, 3 << 30)) && !mac.fit((2_000, 3 << 30)));
    }

    #[test]
    fn a_size_that_is_there_is_shown_as_it_would_be_typed() {
        for (each, shown) in [
            ((500, 512 << 20), ["0.5", "512 MB"]),
            ((1, 1536 << 20), ["0.001", "1536 MB"]),
            ((12_050, 3 << 40), ["12.05", "3 TB"]),
            ((1_000, 1000), ["1", "1000 bytes"]),
        ] {
            let typed = typed(each);
            assert_eq!(typed, shown);
            assert_eq!(size(&typed[0], &typed[1]), Ok(each));
            assert_eq!(Size::of(each), Size::Own);
        }
        assert_eq!(Size::of((1_000, 1 << 30)), Size::Medium);
    }

    #[test]
    fn an_amount_that_nobody_changes_stays_what_it_is() {
        let kept = (0, 1000);
        let shown = typed(kept);
        assert_eq!(resized(kept, &shown), Ok(kept));
        let more = |cpu: &str, memory: &str| resized(kept, &[cpu.into(), memory.into()]);
        assert_eq!(more(&shown[0], "1 GB"), Ok((0, 1 << 30)));
        assert_eq!(more("0.5", &shown[1]), Ok((500, 1000)));
        assert_eq!(more("0.0", &shown[1]), Err(errors::CPUS_INVALID));
        assert_eq!(more(&shown[0], "0 GB"), Err(errors::MEMORY_INVALID));
    }

    #[test]
    fn memory_is_read_in_the_units_that_the_form_says() {
        for (text, bytes) in [
            ("256 MB", 256 << 20),
            ("256 MiB", 256 << 20),
            ("1.5gb", 1536 << 20),
            (" 4 GiB ", 4 << 30),
            ("1048576", 1 << 20),
        ] {
            assert_eq!(memory_bytes(text), Some(bytes), "{text}");
        }
        for text in ["", "MB", "0 GB", "4 G", "1,5 GB"] {
            assert_eq!(memory_bytes(text), None, "{text}");
        }
    }

    fn form<'a>(
        name: &'a str,
        ports: &'a [Port],
        command: &'a str,
        variables: &'a [(String, String)],
    ) -> ServiceForm<'a> {
        ServiceForm {
            name,
            copies: 2,
            cpu: "0.5",
            memory: "128 MiB",
            ports,
            check: true,
            internet: false,
            command,
            variables,
        }
    }

    #[test]
    fn a_new_service_is_checked_before_it_is_sent() {
        let web = found("web", json!([platform("aarch64", true, &[], json!([]))]));
        let read = |form: &ServiceForm<'_>| service(form, &web, &web.platforms[0]);
        let ports = [("http".to_owned(), 8080), ("admin".to_owned(), 9000)];
        let entry = read(&form(" web ", &ports, "", &[])).unwrap();
        assert_eq!(
            (entry.name.as_str(), entry.architecture.as_str()),
            ("web", "aarch64")
        );
        assert_eq!((entry.cpu_millicores, entry.memory_bytes), (500, 128 << 20));
        assert_eq!(entry.check.unwrap().port, "http");
        assert_eq!(entry.command, None);
        // Without a port there is nothing to check.
        assert_eq!(read(&form("web", &[], "", &[])).unwrap().check, None);

        for name in ["", "My web", "-web", "web_1"] {
            assert_eq!(
                read(&form(name, &[], "", &[])),
                Err(vec![(Part::Name, errors::SERVICE_NAME_INVALID)])
            );
        }
        let mut wrong = form("web", &[], "", &[]);
        wrong.memory = "0";
        assert_eq!(
            read(&wrong),
            Err(vec![(Part::Size, errors::MEMORY_INVALID)])
        );
        let variables = [("A B".to_owned(), String::new())];
        assert_eq!(
            read(&form("web", &[], "", &variables)),
            Err(vec![(Part::Variables, errors::variable_name("A B"))])
        );
        // One thing that is wrong does not hide another.
        let mut wrong = form("", &[], "../app", &variables);
        wrong.cpu = "0";
        let parts = read(&wrong).unwrap_err().into_iter().map(|(part, _)| part);
        assert_eq!(
            parts.collect::<Vec<_>>(),
            [Part::Name, Part::Size, Part::Command, Part::Variables]
        );
        for cpu in ["", "0", "0.0001", "1.", ".5", "-1", "1,5"] {
            let mut wrong = form("web", &[], "", &[]);
            wrong.cpu = cpu;
            let refused = Err(vec![(Part::Size, errors::CPUS_INVALID)]);
            assert_eq!(read(&wrong), refused, "{cpu}");
        }
        assert_eq!(millicores("1.5"), Some(1500));
        assert_eq!(millicores("0.001"), Some(1));
    }

    #[test]
    fn a_size_is_a_step_that_can_be_sent_and_copies_stay_in_bounds() {
        for size in Size::ALL {
            let Some([cpu, memory]) = size.amounts() else {
                assert_eq!(size, Size::Own);
                continue;
            };
            assert!(millicores(cpu).is_some(), "{size:?}");
            assert!(memory_bytes(memory).is_some(), "{size:?}");
            assert!(size.exact().is_some(), "{size:?}");
        }
        assert_eq!((step(1, true), step(2, false)), (Some(2), Some(1)));
        assert_eq!((step(1, false), step(MAX_COPIES, true)), (None, None));
    }

    #[test]
    fn a_port_is_added_beside_the_ones_that_are_there() {
        let known = [("http".to_owned(), 8080)];
        assert_eq!(
            port(" admin ", " 9000 ", &known),
            Ok(("admin".into(), 9000))
        );
        // Without a name it gets one that is free.
        assert_eq!(port("", "3000", &[]), Ok(("http".into(), 3000)));
        assert_eq!(port("", "3000", &known), Ok(("port-3000".into(), 3000)));
        for (name, number) in [("http", "1"), ("other", "8080")] {
            assert_eq!(port(name, number, &known), Err(errors::PORTS_TWICE));
        }
        for (name, number) in [("a", ""), ("a", "0"), ("a", "65536"), ("A b", "1")] {
            assert_eq!(port(name, number, &known), Err(errors::PORT_NOT_ADDED));
        }
        let full: Vec<_> = (1..=8).map(|one| (format!("p{one}"), one)).collect();
        assert_eq!(port("", "9000", &full), Err(errors::PORT_NOT_ADDED));
    }

    #[test]
    fn an_image_is_judged_by_the_problems_that_the_form_leaves() {
        let judge = |available, problems, command, check| {
            let found = found("a", json!([platform("x86_64", available, &[], problems)]));
            let (verdict, left) = verdict(&found.platforms[0], command, check);
            (verdict, left.len())
        };
        assert_eq!(judge(true, json!([]), false, false), (Verdict::Ready, 0));
        assert_eq!(judge(false, json!([]), false, false), (Verdict::Waits, 0));
        let root = || problem("runs_as_root", false);
        assert_eq!(judge(true, root(), true, true), (Verdict::Doubtful, 1));
        let bare = || problem("start_command", true);
        assert_eq!(judge(true, bare(), false, true), (Verdict::NeedsCommand, 1));
        assert_eq!(judge(true, bare(), true, true), (Verdict::Ready, 0));
        // A health check of the service stands in for the image's own.
        let health = |blocking| problem("health_check", blocking);
        assert_eq!(
            judge(true, health(false), false, false),
            (Verdict::Doubtful, 1)
        );
        assert_eq!(judge(true, health(false), false, true), (Verdict::Ready, 0));
        assert_eq!(
            judge(true, health(true), false, true),
            (Verdict::Blocked, 1)
        );
    }

    #[test]
    fn a_command_is_split_and_checked_like_the_api() {
        let parts = |text: &str| command(text).unwrap().unwrap();
        assert_eq!(command("  "), Ok(None));
        assert_eq!(parts("/bin/app --port  80"), ["/bin/app", "--port", "80"]);
        assert_eq!(
            parts(r#"/bin/sh -c "echo 'a b'" '' x"y z""#),
            ["/bin/sh", "-c", "echo 'a b'", "", "xy z"]
        );
        assert_eq!(parts("app --port 80"), ["app", "--port", "80"]);
        assert_eq!(parts("./bin/app"), ["./bin/app"]);
        for wrong in [
            "/bin/sh -c 'open",
            "\"\"",
            ".",
            "../app",
            "a/.",
            "/bin/./app",
            "x//app",
            "app a\0b",
        ] {
            assert_eq!(command(wrong), Err(errors::COMMAND_INVALID), "{wrong}");
        }
        assert!(command(&"é".repeat(128)).is_ok());
        assert!(command(&"é".repeat(129)).is_err());
        assert!(command(&format!("app {}", "é".repeat(2049))).is_err());
        assert!(command(&format!("app{}", " a".repeat(64))).is_err());
        assert!(command(&format!(
            "app{}",
            format!(" {}", "a".repeat(4096)).repeat(4)
        ))
        .is_err());

        // An image that names no program needs one. Another problem that
        // stops it is nothing the form can solve.
        let bare = found(
            "a",
            json!([platform(
                "x86_64",
                true,
                &[],
                problem("start_command", true)
            )]),
        );
        let bare_platform = &bare.platforms[0];
        assert!(blocking(bare_platform).is_empty());
        assert_eq!(
            service(&form("a", &[], "", &[]), &bare, bare_platform),
            Err(vec![(Part::Command, errors::COMMAND_MISSING)])
        );
        assert!(service(&form("a", &[], "/bin/app", &[]), &bare, bare_platform).is_ok());
        for (code, blocks, count) in [("later_code", true, 1), ("runs_as_root", false, 0)] {
            let other = found(
                "a",
                json!([platform("x86_64", true, &[], problem(code, blocks))]),
            );
            assert_eq!(blocking(&other.platforms[0]).len(), count);
        }
    }

    #[test]
    fn variables_are_checked_by_the_rules_of_the_contract() {
        let row = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let read = variables(&[row(" PORT ", "8080"), row("", ""), row("_empty", "")]).unwrap();
        let read: Vec<_> = read
            .iter()
            .map(|one| (one.name.as_str(), one.value.as_str()))
            .collect();
        assert_eq!(read, [("PORT", "8080"), ("_empty", "")]);
        for name in ["", "1A", "A-B", "A B", "É"] {
            assert_eq!(
                variables(&[row(name, "x")]),
                Err(errors::variable_name(name))
            );
        }
        assert_eq!(
            variables(&[row("A", "1"), row("A", "2")]),
            Err(errors::variable_twice("A"))
        );
        let long = "x".repeat(MAX_VARIABLE_VALUE);
        assert!(variables(&[row("A", &long)]).is_ok());
        assert_eq!(
            variables(&[row("A", &format!("{long}x"))]),
            Err(errors::variable_value("A"))
        );
        let several: Vec<_> = ["A", "B", "C", "D"].map(|name| row(name, &long)).into();
        assert_eq!(variables(&several), Err(errors::VARIABLES_TOO_LARGE));
        let many: Vec<_> = (0..=MAX_VARIABLES)
            .map(|index| row(&format!("A{index}"), ""))
            .collect();
        assert_eq!(variables(&many), Err(errors::VARIABLES_TOO_LARGE));
        assert!(variables(&many[1..]).is_ok());
    }
}
