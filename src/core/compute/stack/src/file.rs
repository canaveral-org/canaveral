//! Reads a stack file and reports everything that is wrong with it at once,
//! each with its line. The limits are those of the API, so that a file which
//! passes is refused later only for what the cluster knows and a file cannot.

use crate::{
    label,
    model::{DEFAULT_CPU, UNITS},
    yaml::{self, Node, Value},
    Architecture, Audience, Bytes, Container, Cpu, Health, Image, Listener, Problem, Restart,
    Route, Service, Stack, Volume,
};
use std::collections::{btree_map, BTreeMap, BTreeSet};

const MEMORY: (u64, u64) = (1 << 20, 1 << 40);
const VOLUME: (u64, u64) = (4096, 1 << 40);
/// The largest whole number that every JSON reader keeps exactly.
const MAX_AMOUNT: u64 = (1 << 53) - 1;
/// The most routes a project can have.
const MAX_ROUTES: usize = 256;
/// Domains the cluster never gives to a route, and everything below them.
const RESERVED_DOMAINS: [&str; 12] = [
    "cvl",
    "cnv",
    "localhost",
    "invalid",
    "local",
    "internal",
    "home.arpa",
    "onion",
    "test",
    "example",
    "in-addr.arpa",
    "ip6.arpa",
];
/// Directories that belong to the system inside a container. A volume can be
/// below one, such as at /var/lib/app.
const SYSTEM: [&str; 14] = [
    "/bin",
    "/boot",
    "/etc",
    "/home",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/lost-found",
    "/opt",
    "/root",
    "/sbin",
    "/usr",
    "/var",
];
/// Neither these nor anything in them can be a volume.
const PROVIDED: [&str; 8] = [
    "/dev",
    "/proc",
    "/run",
    "/sys",
    "/tmp",
    "/etc/hostname",
    "/etc/hosts",
    "/etc/resolv.conf",
];

/// A file that passed every check.
#[derive(Clone, Debug)]
pub struct File {
    pub stack: Stack,
    lines: BTreeMap<String, usize>,
}

impl File {
    /// The line of a setting such as `services.web.containers.web.memory`,
    /// or of the closest thing around it that is written in the file.
    pub fn line(&self, path: &str) -> usize {
        let mut path = path;
        loop {
            if let Some(line) = self.lines.get(path) {
                return *line;
            }
            match path.rsplit_once('.') {
                Some((parent, _)) => path = parent,
                None => return 1,
            }
        }
    }
}

/// Reads and checks a stack file. The problems are in the order of the file.
pub fn read(text: &str) -> Result<File, Vec<Problem>> {
    let mut check = Check::default();
    let root = match yaml::read(text, &mut check.problems) {
        Ok(root) => root,
        Err(problem) => {
            check.problems.push(problem);
            return Err(sorted(check.problems));
        }
    };
    let stack = check.stack(&root);
    match stack {
        Some(stack) if check.problems.is_empty() => Ok(File {
            stack,
            lines: check.lines,
        }),
        _ => Err(sorted(check.problems)),
    }
}

fn sorted(mut problems: Vec<Problem>) -> Vec<Problem> {
    problems.sort();
    problems.dedup();
    problems
}

#[derive(Default)]
struct Check {
    problems: Vec<Problem>,
    lines: BTreeMap<String, usize>,
}

/// The settings written for one thing, such as `service "web"`.
struct Fields<'a> {
    what: String,
    path: String,
    line: usize,
    nodes: BTreeMap<&'a str, &'a Node>,
}

/// One named thing in a section, such as a service.
struct Named<'a> {
    name: &'a str,
    path: String,
    line: usize,
    node: &'a Node,
}

impl Check {
    fn problem(&mut self, line: usize, message: impl Into<String>) {
        self.problems.push(Problem::new(line, message));
    }

    fn fields<'a>(
        &mut self,
        node: &'a Node,
        line: usize,
        path: &str,
        what: String,
        allowed: &[&str],
    ) -> Option<Fields<'a>> {
        let entries = match &node.value {
            Value::Map(entries) => entries.as_slice(),
            Value::Empty => &[],
            _ => {
                let list = allowed.join(", ");
                self.problem(node.line, format!("{what} must have settings: {list}"));
                return None;
            }
        };
        let mut nodes = BTreeMap::new();
        for entry in entries {
            if allowed.contains(&entry.key.as_str()) {
                self.lines.insert(join(path, &entry.key), entry.line);
                nodes.insert(entry.key.as_str(), &entry.node);
            } else {
                let list = allowed.join(", ");
                self.problem(
                    entry.line,
                    format!(
                        "{what} has no setting {}. It has: {list}",
                        shown(&entry.key)
                    ),
                );
            }
        }
        Some(Fields {
            what,
            path: path.into(),
            line,
            nodes,
        })
    }

    /// The entries of a section whose keys are names that the user chose.
    fn named<'a>(&mut self, fields: &Fields<'a>, section: &str) -> Vec<Named<'a>> {
        self.entries(fields, section, |name| {
            if label(name) {
                Ok(())
            } else {
                Err(format!(
                    "{} cannot be a name. Use at most 63 lowercase letters, digits and \
                     hyphens, with a letter or digit at both ends",
                    shown(name)
                ))
            }
        })
    }

    fn entries<'a>(
        &mut self,
        fields: &Fields<'a>,
        section: &str,
        valid: impl Fn(&str) -> Result<(), String>,
    ) -> Vec<Named<'a>> {
        let Some(node) = fields.nodes.get(section) else {
            return Vec::new();
        };
        let entries = match &node.value {
            Value::Map(entries) => entries.as_slice(),
            Value::Empty => &[],
            _ => {
                self.problem(
                    node.line,
                    format!("{section:?} must be a list of names with their settings"),
                );
                return Vec::new();
            }
        };
        let mut named = Vec::new();
        for entry in entries {
            if let Err(message) = valid(&entry.key) {
                self.problem(entry.line, message);
                continue;
            }
            let path = join(&join(&fields.path, section), &entry.key);
            self.lines.insert(path.clone(), entry.line);
            named.push(Named {
                name: &entry.key,
                path,
                line: entry.line,
                node: &entry.node,
            });
        }
        named
    }

    /// A setting that may be left out. `None` also when it is wrong, which
    /// has then been reported.
    fn optional<T>(
        &mut self,
        fields: &Fields<'_>,
        name: &str,
        parse: impl Fn(&str) -> Result<T, String>,
    ) -> Option<T> {
        let node = fields.nodes.get(name)?;
        self.scalar(node, name, parse)
    }

    fn scalar<T>(
        &mut self,
        node: &Node,
        name: &str,
        parse: impl Fn(&str) -> Result<T, String>,
    ) -> Option<T> {
        let parsed = match &node.value {
            Value::Text(text) => parse(text),
            Value::Empty => Err(format!("{name:?} has no value")),
            _ => Err(format!("{name:?} must be a single value")),
        };
        parsed
            .map_err(|message| self.problem(node.line, message))
            .ok()
    }

    fn required<T>(
        &mut self,
        fields: &Fields<'_>,
        name: &str,
        example: &str,
        parse: impl Fn(&str) -> Result<T, String>,
    ) -> Option<T> {
        if !fields.nodes.contains_key(name) {
            self.problem(
                fields.line,
                format!("{} needs {name:?}, such as {example}", fields.what),
            );
        }
        self.optional(fields, name, parse)
    }

    /// A list of single values, each with its line.
    fn list<'a>(&mut self, fields: &Fields<'a>, name: &str) -> Option<Vec<(&'a str, usize)>> {
        let node = fields.nodes.get(name)?;
        let Value::List(items) = &node.value else {
            self.problem(node.line, format!("{name:?} must be a list"));
            return None;
        };
        let mut texts = Vec::new();
        for item in items {
            if let Value::Text(text) = &item.value {
                texts.push((text.as_str(), item.line));
            } else {
                let message = format!("each item of {name:?} must be a single value");
                self.problem(item.line, message);
            }
        }
        Some(texts)
    }

    fn stack(&mut self, root: &Node) -> Option<Stack> {
        let fields = self.fields(
            root,
            root.line,
            "",
            "the file".into(),
            &["stack", "services", "volumes", "routes"],
        )?;
        let name = self.required(&fields, "stack", "shop", |text| {
            label(text).then(|| text.to_owned()).ok_or_else(|| {
                format!("{text:?} cannot be the name of a stack. Use lowercase letters, digits and hyphens")
            })
        });
        let volumes: BTreeMap<_, _> = self
            .named(&fields, "volumes")
            .into_iter()
            .filter_map(|named| Some((named.name.to_owned(), self.volume(&named)?)))
            .collect();
        let volume_names = keys(&fields, "volumes");
        let services: BTreeMap<_, _> = self
            .named(&fields, "services")
            .into_iter()
            .filter_map(|named| Some((named.name.to_owned(), self.service(&named)?)))
            .collect();
        let service_names = keys(&fields, "services");
        if service_names.is_empty() {
            self.problem(fields.line, "a stack needs at least one service");
        }
        self.volume_users(&services, &volume_names);
        let routes = self.routes(&fields, &service_names);
        Some(Stack {
            name: name?,
            services,
            volumes,
            routes,
        })
    }

    fn routes(
        &mut self,
        fields: &Fields<'_>,
        services: &BTreeSet<&str>,
    ) -> BTreeMap<String, Route> {
        let entries = self.named(fields, "routes");
        if entries.len() > MAX_ROUTES {
            // Checking each of them would only bury this under more problems.
            let message = format!("a stack can have at most {MAX_ROUTES} routes");
            self.problem(fields.nodes["routes"].line, message);
            return BTreeMap::new();
        }
        let ports = self.written_ports();
        let mut addresses = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for named in &entries {
            let Some(route) = self.route(named) else {
                continue;
            };
            self.route_target(named, &route, services, &ports);
            let (setting, address) = match &route.listener {
                Listener::Tcp(port) => ("tcp", format!("port {port}")),
                Listener::Https(hostname) => ("https", hostname.clone()),
            };
            match addresses.entry(address) {
                btree_map::Entry::Vacant(free) => {
                    free.insert(named.name);
                }
                btree_map::Entry::Occupied(used) => {
                    let message = format!(
                        "route {:?} uses {}, which route {:?} already uses",
                        named.name,
                        used.key(),
                        used.get()
                    );
                    let line = self.line(&join(&named.path, setting), named.line);
                    self.problem(line, message);
                }
            }
            routes.insert(named.name.to_owned(), route);
        }
        routes
    }

    fn volume(&mut self, named: &Named<'_>) -> Option<Volume> {
        let what = format!("volume {:?}", named.name);
        let fields = self.fields(named.node, named.line, &named.path, what, &["size"])?;
        let size = self.required(&fields, "size", "10GiB", |text| {
            let size = bytes("size", text, VOLUME)?;
            if !size.0.is_multiple_of(4096) {
                return Err(format!("\"size\" must be a multiple of 4KiB, not {text:?}"));
            }
            Ok(size)
        })?;
        Some(Volume { size, fixed: false })
    }

    fn service(&mut self, named: &Named<'_>) -> Option<Service> {
        let what = format!("service {:?}", named.name);
        let fields = self.fields(
            named.node,
            named.line,
            &named.path,
            what,
            &["architecture", "replicas", "internet", "containers"],
        )?;
        let architecture = self.required(&fields, "architecture", "aarch64 or x86_64", |text| {
            word(
                "architecture",
                text,
                Architecture::WORDS,
                Architecture::from_word,
            )
        });
        let replicas = self.optional(&fields, "replicas", |text| {
            number("replicas", text, 1, 32).map(|value| value as u16)
        });
        let internet = self.optional(&fields, "internet", |text| match text {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("\"internet\" must be true or false, not {text:?}")),
        });
        let entries = self.named(&fields, "containers");
        if keys(&fields, "containers").is_empty() {
            let message = format!("{} needs at least one container", fields.what);
            self.problem(fields.line, message);
        }
        if entries.len() > 8 {
            let message = format!("{} can have at most 8 containers", fields.what);
            self.problem(fields.line, message);
        }
        let containers: BTreeMap<_, _> = entries
            .iter()
            .filter_map(|entry| Some((entry.name.to_owned(), self.container(entry)?)))
            .collect();
        let service = Service {
            architecture: architecture?,
            replicas: replicas.unwrap_or(1),
            stopped: false,
            internet: internet.unwrap_or(false),
            containers,
        };
        self.shared_ports(&fields, &service);
        if service.replicas > 1 && service.containers.values().any(|c| !c.volumes.is_empty()) {
            let message = format!(
                "{} uses a volume, so it can have only one replica",
                fields.what
            );
            let line = self.line(&join(&fields.path, "replicas"), fields.line);
            self.problem(line, message);
        }
        Some(service)
    }

    /// Containers of a service share one network, so a port name and number
    /// can be used only once.
    fn shared_ports(&mut self, fields: &Fields<'_>, service: &Service) {
        let mut names = BTreeSet::new();
        let mut numbers = BTreeSet::new();
        for (container, spec) in &service.containers {
            for (name, number) in &spec.ports {
                let path = format!("{}.containers.{container}.ports.{name}", fields.path);
                let line = self.line(&path, fields.line);
                if !names.insert(name) {
                    let message = format!("{} has two ports named {name:?}", fields.what);
                    self.problem(line, message);
                }
                if !numbers.insert(number) {
                    let message = format!("{} uses port {number} twice", fields.what);
                    self.problem(line, message);
                }
            }
        }
    }

    fn container(&mut self, named: &Named<'_>) -> Option<Container> {
        let what = format!("container {:?}", named.name);
        let fields = self.fields(
            named.node,
            named.line,
            &named.path,
            what,
            &[
                "image",
                "cpu",
                "memory",
                "disk",
                "gpu-memory",
                "command",
                "args",
                "environment",
                "ports",
                "clients",
                "health",
                "restart",
                "volumes",
                "secrets",
            ],
        )?;
        let image = self.required(
            &fields,
            "image",
            "ghcr.io/example/web:1.4@sha256:<digest>",
            image,
        );
        let cpu = self.optional(&fields, "cpu", cpu);
        let memory = self.required(&fields, "memory", "256MiB", |text| {
            bytes("memory", text, MEMORY)
        });
        let disk = self.optional(&fields, "disk", |text| bytes("disk", text, (0, MAX_AMOUNT)));
        let gpu_memory = self.optional(&fields, "gpu-memory", |text| {
            bytes("gpu-memory", text, (0, MAX_AMOUNT))
        });
        let (command, args) = self.process(&fields);
        let environment = self.environment(&fields);
        let ports = self.ports(&fields);
        let clients = self.clients(&fields, &ports);
        let health = self.health(&fields, &ports);
        let restart = self.optional(&fields, "restart", |text| {
            word("restart", text, Restart::WORDS, Restart::from_word)
        });
        let volumes = self.mounts(&fields);
        let secrets = self.secrets(&fields);
        Some(Container {
            image: image?,
            cpu: cpu.unwrap_or(DEFAULT_CPU),
            memory: memory?,
            disk: disk.unwrap_or_default(),
            gpu_memory: gpu_memory.unwrap_or_default(),
            command,
            args,
            environment,
            ports,
            clients,
            health,
            restart: restart.unwrap_or(Restart::Always),
            volumes,
            secrets,
        })
    }

    fn process(&mut self, fields: &Fields<'_>) -> (Option<Vec<String>>, Option<Vec<String>>) {
        let mut items = |name| {
            self.list(fields, name)
                .map(|items| items.into_iter().map(|(text, _)| text.to_owned()).collect())
        };
        let command: Option<Vec<String>> = items("command");
        let args: Option<Vec<String>> = items("args");
        if let Some(command) = &command {
            let first = command.first().map(String::as_str).unwrap_or_default();
            if !program(first) {
                let line = fields.nodes["command"].line;
                self.problem(
                    line,
                    "\"command\" must start with a program, such as node or /usr/bin/node",
                );
            }
        }
        let all = || command.iter().chain(&args).flatten();
        if all().count() > 64
            || all().any(|item| item.len() > 4096 || item.contains('\0'))
            || all().map(String::len).sum::<usize>() > 16 * 1024
        {
            let line = ["command", "args"]
                .iter()
                .find_map(|name| fields.nodes.get(name))
                .map_or(fields.line, |node| node.line);
            self.problem(
                line,
                "\"command\" and \"args\" together can have 64 items and 16KiB, with 4KiB per item",
            );
        }
        (command, args)
    }

    /// Never repeats a value, because it can be a password, and no name either:
    /// in `{ PASSWORD: abc,def }` YAML ends the value at the comma and reads
    /// the rest as a name.
    fn environment(&mut self, fields: &Fields<'_>) -> BTreeMap<String, String> {
        let entries = self.entries(fields, "environment", |name| {
            let valid = name.bytes().enumerate().all(|(index, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
            });
            if valid && (1..=128).contains(&name.len()) {
                Ok(())
            } else {
                Err(
                    "an environment variable is written as NAME: value. The name has letters, \
                     digits and underscores, and no digit in front"
                        .into(),
                )
            }
        });
        let mut environment = BTreeMap::new();
        if entries.len() > 64 {
            let message = format!("{} can have at most 64 environment variables", fields.what);
            self.problem(fields.nodes["environment"].line, message);
        }
        for entry in entries {
            let wrong = match &entry.node.value {
                Value::Text(text) if text.contains('\0') || text.len() > 4096 => {
                    "the value here must be at most 4KiB, without zero bytes"
                }
                Value::Text(text) => {
                    environment.insert(entry.name.to_owned(), text.clone());
                    continue;
                }
                Value::Empty => {
                    "the variable here has no value. Write \"\" for an empty one, and put a value \
                     that contains a comma in quotes"
                }
                _ => "the variable here must have a single value",
            };
            self.problem(entry.line, wrong);
        }
        let size: usize = environment
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        if size > 16 * 1024 {
            let message = format!("the environment of {} is larger than 16KiB", fields.what);
            self.problem(fields.nodes["environment"].line, message);
        }
        environment
    }

    fn ports(&mut self, fields: &Fields<'_>) -> BTreeMap<String, u16> {
        let entries = self.named(fields, "ports");
        self.at_most_8(fields, "ports", entries.len());
        entries
            .iter()
            .filter_map(|entry| {
                let port = self.scalar(entry.node, entry.name, |text| port(entry.name, text))?;
                Some((entry.name.to_owned(), port))
            })
            .collect()
    }

    fn clients(&mut self, fields: &Fields<'_>, ports: &BTreeMap<String, u16>) -> BTreeSet<String> {
        let items = self.list(fields, "clients").unwrap_or_default();
        let defined = keys(fields, "ports");
        let mut clients = BTreeSet::new();
        for (name, line) in items {
            // A value pasted here by mistake must not end up in a log.
            if !label(name) {
                self.problem(
                    line,
                    "\"clients\" lists names of ports. A name has lowercase letters, digits and \
                     hyphens",
                );
            } else if !ports.contains_key(name) && !defined.contains(name) {
                let message = format!("{} has no port {name:?}", fields.what);
                self.problem(line, message);
            } else if clients.insert(name.to_owned()) {
                let path = format!("{}.clients.{name}", fields.path);
                self.lines.insert(path, line);
            } else {
                self.problem(line, format!("port {name:?} is listed twice"));
            }
        }
        clients
    }

    fn health(&mut self, fields: &Fields<'_>, ports: &BTreeMap<String, u16>) -> Option<Health> {
        let node = fields.nodes.get("health")?;
        let path = join(&fields.path, "health");
        let what = format!("the health check of {}", fields.what);
        let health = self.fields(
            node,
            node.line,
            &path,
            what,
            &[
                "port",
                "start-period",
                "interval",
                "timeout",
                "failures",
                "successes",
            ],
        )?;
        let defined = keys(fields, "ports");
        let port = self.required(&health, "port", "http", |text| {
            if ports.contains_key(text) || defined.contains(text) {
                Ok(text.to_owned())
            } else {
                Err(format!("{} has no port {text:?}", fields.what))
            }
        });
        let interval = self
            .optional(&health, "interval", |text| seconds("interval", text))
            .unwrap_or(10);
        let timeout = self
            .optional(&health, "timeout", |text| seconds("timeout", text))
            .unwrap_or(2.min(interval));
        if timeout > interval {
            let line = self.line(&join(&path, "timeout"), node.line);
            self.problem(line, "\"timeout\" cannot be longer than \"interval\"");
        }
        let mut times = |name, default| {
            self.optional(&health, name, |text| number(name, text, 1, 20))
                .map_or(default, |value| value as u8)
        };
        let failures = times("failures", 3);
        let successes = times("successes", 2);
        Some(Health {
            port: port?,
            start_period_seconds: self
                .optional(&health, "start-period", |text| {
                    seconds("start-period", text)
                })
                .unwrap_or_default(),
            interval_seconds: interval,
            timeout_seconds: timeout,
            failures,
            successes,
        })
    }

    fn mounts(&mut self, fields: &Fields<'_>) -> BTreeMap<String, String> {
        let entries = self.named(fields, "volumes");
        self.at_most_8(fields, "volumes", entries.len());
        let mut used: Vec<String> = Vec::new();
        entries
            .iter()
            .filter_map(|entry| {
                let directory = self.scalar(entry.node, entry.name, directory)?;
                let other = used
                    .iter()
                    .find(|other| within(&directory, other) || within(other, &directory));
                if let Some(other) = other {
                    let message = if *other == directory {
                        format!("{} has two volumes at {directory}", fields.what)
                    } else {
                        format!(
                            "{} has volumes at {other} and {directory}. One can't be inside \
                             another",
                            fields.what
                        )
                    };
                    self.problem(entry.line, message);
                }
                used.push(directory.clone());
                Some((entry.name.to_owned(), directory))
            })
            .collect()
    }

    fn secrets(&mut self, fields: &Fields<'_>) -> BTreeSet<String> {
        let items = self.list(fields, "secrets").unwrap_or_default();
        self.at_most_8(fields, "secrets", items.len());
        let mut secrets = BTreeSet::new();
        for (name, line) in items {
            // A value pasted here by mistake must not end up in a log.
            if !label(name) {
                self.problem(
                    line,
                    "\"secrets\" lists names of secrets, not values. A name has lowercase \
                     letters, digits and hyphens",
                );
            } else if secrets.insert(name.to_owned()) {
                let path = format!("{}.secrets.{name}", fields.path);
                self.lines.insert(path, line);
            } else {
                self.problem(line, format!("secret {name:?} is listed twice"));
            }
        }
        secrets
    }

    fn route(&mut self, named: &Named<'_>) -> Option<Route> {
        let what = format!("route {:?}", named.name);
        let fields = self.fields(
            named.node,
            named.line,
            &named.path,
            what,
            &["tcp", "https", "to", "audience"],
        )?;
        let listener = match (fields.nodes.get("tcp"), fields.nodes.get("https")) {
            (Some(node), None) => self
                .scalar(node, "tcp", |text| port("tcp", text))
                .map(Listener::Tcp),
            (None, Some(node)) => self.scalar(node, "https", hostname).map(Listener::Https),
            _ => {
                let message = format!(
                    "{} needs either \"tcp\" with a port or \"https\" with a hostname",
                    fields.what
                );
                self.problem(fields.line, message);
                None
            }
        };
        let to = self.required(&fields, "to", "web/http", |text| {
            text.split_once('/')
                .filter(|(service, port)| label(service) && label(port))
                .map(|(service, port)| (service.to_owned(), port.to_owned()))
                .ok_or_else(|| {
                    format!(
                        "\"to\" must name a service and its port, such as web/http, not {text:?}"
                    )
                })
        });
        let audience = self.required(&fields, "audience", "public", |text| {
            word("audience", text, Audience::WORDS, Audience::from_word)
        });
        let (service, port) = to?;
        Some(Route {
            listener: listener?,
            service,
            port,
            audience: audience?,
        })
    }

    fn route_target(
        &mut self,
        named: &Named<'_>,
        route: &Route,
        services: &BTreeSet<&str>,
        ports: &BTreeSet<(String, String)>,
    ) {
        let line = self.line(&join(&named.path, "to"), named.line);
        let Route { service, port, .. } = route;
        if !services.contains(service.as_str()) {
            let message = format!(
                "route {:?} goes to service {service:?}, which is not defined",
                named.name
            );
            self.problem(line, message);
        } else if !ports.contains(&(service.clone(), port.clone())) {
            let message = format!(
                "route {:?} goes to port {port:?}, which service {service:?} does not have",
                named.name
            );
            self.problem(line, message);
        }
    }

    /// The service and name of every port in the file, also of one with a
    /// wrong number. Names have no dots, so a path splits into its parts.
    fn written_ports(&self) -> BTreeSet<(String, String)> {
        self.lines
            .keys()
            .filter_map(|path| {
                let mut parts = path.split('.');
                let service = parts.next().filter(|part| *part == "services");
                let service = service.and_then(|_| parts.next())?;
                let port = parts.nth(2).filter(|part| *part == "ports");
                let port = port.and_then(|_| parts.next())?;
                Some((service.to_owned(), port.to_owned()))
            })
            .collect()
    }

    /// A volume has one writer, so a second use would wait forever.
    fn volume_users(&mut self, services: &BTreeMap<String, Service>, names: &BTreeSet<&str>) {
        let mut users = BTreeMap::new();
        for (service, spec) in services {
            for (container, spec) in &spec.containers {
                for volume in spec.volumes.keys() {
                    let path =
                        format!("services.{service}.containers.{container}.volumes.{volume}");
                    let line = self.line(&path, 1);
                    if !names.contains(volume.as_str()) {
                        let message = format!(
                            "service {service:?} uses volume {volume:?}, which is not defined"
                        );
                        self.problem(line, message);
                    } else if let Some((other, _)) = users.insert(volume, (service, container)) {
                        let message = format!(
                            "volume {volume:?} is already used by service {other:?}. Only one \
                             container can use a volume"
                        );
                        self.problem(line, message);
                    }
                }
            }
        }
    }

    fn at_most_8(&mut self, fields: &Fields<'_>, name: &str, count: usize) {
        if count > 8 {
            let message = format!("{} can have at most 8 {name}", fields.what);
            self.problem(fields.nodes[name].line, message);
        }
    }

    fn line(&self, path: &str, otherwise: usize) -> usize {
        self.lines.get(path).copied().unwrap_or(otherwise)
    }
}

fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.into()
    } else {
        format!("{path}.{name}")
    }
}

/// What was written where a name belongs. Only text that looks like a name is
/// repeated: `PASSWORD=…` in the wrong place must not end up in a log.
fn shown(name: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    if name.len() <= 63 && name.bytes().all(plain) {
        format!("{name:?}")
    } else {
        "what is written here".into()
    }
}

/// Every name in a section, also of an entry that has a problem of its own,
/// so that one mistake is not reported again wherever the name is used.
fn keys<'a>(fields: &Fields<'a>, section: &str) -> BTreeSet<&'a str> {
    match fields.nodes.get(section).map(|node| &node.value) {
        Some(Value::Map(entries)) => entries.iter().map(|entry| entry.key.as_str()).collect(),
        _ => BTreeSet::new(),
    }
}

fn word<T>(
    name: &str,
    text: &str,
    words: &[&str],
    read: impl Fn(&str) -> Option<T>,
) -> Result<T, String> {
    read(text).ok_or_else(|| format!("{name:?} must be {}, not {text:?}", words.join(" or ")))
}

fn number(name: &str, text: &str, least: u64, most: u64) -> Result<u64, String> {
    digits(text)
        .filter(|value| (least..=most).contains(value))
        .ok_or_else(|| format!("{name:?} must be a number from {least} to {most}, not {text:?}"))
}

/// Rust also reads a leading plus sign, which YAML gives no meaning here.
fn digits(text: &str) -> Option<u64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| text.parse().ok())?
}

fn port(name: &str, text: &str) -> Result<u16, String> {
    number(name, text, 1, 65535).map(|value| value as u16)
}

fn seconds(name: &str, text: &str) -> Result<u16, String> {
    text.strip_suffix('s')
        .and_then(digits)
        .filter(|value| (1..=3600).contains(value))
        .map(|value| value as u16)
        .ok_or_else(|| format!("{name:?} must be a time from 1s to 3600s, not {text:?}"))
}

fn bytes(name: &str, text: &str, (least, most): (u64, u64)) -> Result<Bytes, String> {
    let units = UNITS.iter().copied().chain([("B", 1)]);
    let value = units
        .into_iter()
        .find_map(|(unit, size)| {
            let count = digits(text.strip_suffix(unit)?)?;
            count.checked_mul(size)
        })
        .ok_or_else(|| {
            format!(
                "{name:?} must be a whole number with KiB, MiB, GiB or TiB, such as 256MiB, not \
                 {text:?}"
            )
        })?;
    if !(least..=most).contains(&value) {
        let (least, most) = (Bytes(least), Bytes(most));
        return Err(format!(
            "{name:?} must be from {least} to {most}, not {text:?}"
        ));
    }
    Ok(Bytes(value))
}

fn cpu(text: &str) -> Result<Cpu, String> {
    let (whole, part) = text.split_once('.').unwrap_or((text, "0"));
    let value = || {
        let thousandths = digits(part).filter(|_| (1..=3).contains(&part.len()))?;
        let scale = 10_u64.pow(3 - part.len() as u32);
        digits(whole)?
            .checked_mul(1000)?
            .checked_add(thousandths * scale)
    };
    value()
        .filter(|_| !whole.is_empty())
        .filter(|value| (1..=64_000).contains(value))
        .map(Cpu)
        .ok_or_else(|| {
            format!("\"cpu\" must be a number of cores from 0.001 to 64, such as 0.5, not {text:?}")
        })
}

/// A full path, a name to look up in the container, or a path from its
/// working directory.
fn program(path: &str) -> bool {
    if path.starts_with('/') {
        return full_path(path);
    }
    path.len() <= 256
        && path.split('/').all(|part| !matches!(part, "" | ".."))
        && path != "."
        && !path.ends_with("/.")
}

fn full_path(path: &str) -> bool {
    path.len() <= 256
        && path
            .strip_prefix('/')
            .is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")))
}

/// Whether `path` is `directory` or something in it.
fn within(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn directory(text: &str) -> Result<String, String> {
    let name = |part: &str| {
        part.len() <= 63
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    };
    if !full_path(text) || !text.split('/').all(name) {
        return Err(format!(
            "a volume needs the full path of a directory, such as /data or /var/lib/app, not \
             {text:?}"
        ));
    }
    if SYSTEM.contains(&text) || PROVIDED.iter().any(|provided| within(text, provided)) {
        return Err(format!(
            "{text} belongs to the system. Use one such as /data or /var/lib/app"
        ));
    }
    Ok(text.to_owned())
}

/// Lowercase ASCII only, the form in which the cluster keeps a hostname.
/// Another spelling of it would look like a change forever.
fn hostname(text: &str) -> Result<String, String> {
    // Only names in another script may have two hyphens there.
    let hyphens = |part: &str| part.get(2..4) == Some("--") && !part.starts_with("xn--");
    if text.len() > 242
        || !text.contains('.')
        || !text.split('.').all(|part| label(part) && !hyphens(part))
    {
        return Err(format!(
            "\"https\" must be a full hostname in lowercase, such as shop.example.com, not {}",
            shown(text)
        ));
    }
    if number_address(text) {
        return Err(format!(
            "\"https\" must be a hostname, such as shop.example.com, not the address {text}"
        ));
    }
    let below = |domain: &&str| {
        text.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    if let Some(domain) = RESERVED_DOMAINS.iter().copied().find(below) {
        return Err(format!(
            "{text:?} cannot be used: names that end in {domain} are reserved"
        ));
    }
    Ok(text.to_owned())
}

/// Whether programs read the name as an IPv4 address, such as `1.2.3.4`,
/// `10.1` or `0x7f.1`.
fn number_address(name: &str) -> bool {
    let number = |part: &str| {
        part.bytes().all(|byte| byte.is_ascii_digit())
            || part.strip_prefix("0x").is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
    };
    name.split('.').count() <= 4 && name.split('.').all(number)
}

/// `registry/repository[:tag]@sha256:…`. A tag alone is refused with the line
/// to write instead, because it can point to another image tomorrow.
fn image(text: &str) -> Result<Image, String> {
    let (name, digest) = match text.split_once('@') {
        Some((name, digest)) => (name, Some(digest)),
        None => (text, None),
    };
    // First, and without repeating the text: in `user:password@registry/web`
    // the part before the @ is a login.
    if let Some(digest) = digest.filter(|digest| !sha256(digest)) {
        return Err(if digest.contains(['/', '@']) {
            "an image cannot contain a login. Write it as \
             ghcr.io/example/web:1.4@sha256:<digest>"
        } else {
            "after the @ of an image comes its digest: sha256: and 64 digits from 0 to 9 and a to f"
        }
        .into());
    }
    let (repository, tag) = match name.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => (repository, Some(tag)),
        _ => (name, None),
    };
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let piece = |part: &str| {
        part.starts_with(word)
            && part.ends_with(word)
            && part.split(word).all(|between| {
                matches!(between, "" | "." | "_" | "__") || between.bytes().all(|byte| byte == b'-')
            })
    };
    let registry = |part: &str| {
        let (host, port) = part.split_once(':').unwrap_or((part, "1"));
        // An address ends in a number, a name does not.
        let last = host.rsplit('.').next().unwrap_or_default();
        host.contains('.')
            && host.split('.').all(label)
            && last.starts_with(|c: char| c.is_ascii_lowercase())
            && !port.starts_with('0')
            && digits(port).is_some_and(|port| (1..=65535).contains(&port))
    };
    let tag_valid = tag.is_none_or(|tag| {
        (1..=128).contains(&tag.len())
            && !tag.starts_with(['.', '-'])
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    });
    // Without a registry a name means Docker Hub elsewhere. Say so instead of
    // guessing.
    let (full, host, path) = match repository.split_once('/') {
        Some((host, path)) if registry(host) => (repository.to_owned(), host, path),
        Some((first, _)) if first.contains(['.', ':']) => (String::new(), "", ""),
        Some(_) => (format!("docker.io/{repository}"), "", repository),
        None => (format!("docker.io/library/{repository}"), "", repository),
    };
    if !tag_valid || full.is_empty() || full.len() > 255 || !path.split('/').all(piece) {
        return Err(format!(
            "{text:?} is not an image. Write it as ghcr.io/example/web:1.4@sha256:<digest>"
        ));
    }
    let suffix = tag.map(|tag| format!(":{tag}")).unwrap_or_default();
    let Some(digest) = digest else {
        return Err(format!(
            "{text:?} can point to another image tomorrow. Add the digest and write: image: \
             {full}{suffix}@sha256:<digest>"
        ));
    };
    if host.is_empty() {
        return Err(format!(
            "{text:?} does not name its registry. Write: image: {full}{suffix}@{digest}"
        ));
    }
    Ok(Image {
        repository: full,
        tag: tag.map(str::to_owned),
        digest: digest.to_owned(),
    })
}

fn sha256(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}
