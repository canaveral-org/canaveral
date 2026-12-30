//! What a stack file describes. Maps are ordered by name, so two files that
//! differ only in order are the same stack and give the same plan.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub(crate) const DEFAULT_CPU: Cpu = Cpu(250);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Stack {
    pub name: String,
    pub services: BTreeMap<String, Service>,
    pub volumes: BTreeMap<String, Volume>,
    pub routes: BTreeMap<String, Route>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Service {
    pub architecture: Architecture,
    pub replicas: u16,
    /// Somebody stopped it. A file cannot say this: it describes an app that
    /// runs.
    pub stopped: bool,
    /// Whether the service may reach the internet.
    pub internet: bool,
    pub containers: BTreeMap<String, Container>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Container {
    pub image: Image,
    pub cpu: Cpu,
    pub memory: Bytes,
    pub disk: Bytes,
    pub gpu_memory: Bytes,
    pub command: Option<Vec<String>>,
    pub args: Option<Vec<String>>,
    pub environment: BTreeMap<String, String>,
    /// Port numbers by port name.
    pub ports: BTreeMap<String, u16>,
    /// The ports that people and project keys can reach from their own device.
    pub clients: BTreeSet<String>,
    pub health: Option<Health>,
    pub restart: Restart,
    /// Directories in the container by volume name.
    pub volumes: BTreeMap<String, String>,
    pub secrets: BTreeSet<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Health {
    pub port: String,
    pub start_period_seconds: u16,
    pub interval_seconds: u16,
    pub timeout_seconds: u16,
    pub failures: u8,
    pub successes: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Volume {
    pub size: Bytes,
    /// Somebody chose its node. A file cannot say this, and it never changes.
    pub fixed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Route {
    pub listener: Listener,
    pub service: String,
    pub port: String,
    pub audience: Audience,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Listener {
    Tcp(u16),
    Https(String),
}

/// An image that can never change under the same name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Image {
    /// The registry and repository, such as `ghcr.io/example/web`.
    pub repository: String,
    /// For people only: the digest alone selects the image.
    pub tag: Option<String>,
    /// `sha256:` and 64 hexadecimal digits.
    pub digest: String,
}

impl Image {
    /// What the cluster runs. The tag is not part of it.
    pub fn pinned(&self) -> String {
        format!("{}@{}", self.repository, self.digest)
    }
}

/// Thousandths of a processor core.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Cpu(pub u64);

impl fmt::Display for Cpu {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = format!("{}.{:03}", self.0 / 1000, self.0 % 1000);
        out.write_str(text.trim_end_matches('0').trim_end_matches('.'))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Bytes(pub u64);

pub(crate) const UNITS: [(&str, u64); 4] = [
    ("TiB", 1 << 40),
    ("GiB", 1 << 30),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
];

impl fmt::Display for Bytes {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (unit, size) in UNITS {
            if self.0 != 0 && self.0.is_multiple_of(size) {
                return write!(out, "{}{unit}", self.0 / size);
            }
        }
        write!(out, "{}B", self.0)
    }
}

/// An enum whose values have one spelling in a file.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub(crate) const WORDS: &'static [&'static str] = &[$($word),+];

            pub const fn word(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }

            pub fn from_word(word: &str) -> Option<Self> {
                match word { $($word => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

words!(Architecture { Aarch64 = "aarch64", X86_64 = "x86_64" });
words!(Restart { Always = "always", OnFailure = "on-failure", Never = "never" });
words!(
    /// Who may reach a route.
    Audience { Public = "public", ProjectMembers = "project-members", MeshOnly = "mesh-only" }
);

/// One setting of a resource, as a plan shows and compares it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Setting {
    /// Its place below the resource, such as `containers.web.memory`.
    pub path: String,
    pub value: String,
    /// The value is never shown: people do put passwords in environment
    /// variables and in the arguments of a program.
    pub hidden: bool,
    /// The file may leave it out, because this is what it then gets.
    pub implied: bool,
}

/// A resource as a list of settings. Two resources are equal exactly when
/// their settings are, apart from the tag of an image. Every type is taken
/// apart field by field, so a new field cannot be forgotten here.
pub(crate) trait Settings {
    fn settings(&self) -> Vec<Setting>;
}

#[derive(Default)]
struct Rows(Vec<Setting>);

impl Rows {
    fn add(&mut self, path: impl Into<String>, value: impl fmt::Display, implied: bool) {
        self.0.push(Setting {
            path: path.into(),
            value: value.to_string(),
            hidden: false,
            implied,
        });
    }

    fn hide(&mut self, path: String, value: String) {
        self.0.push(Setting {
            path,
            value,
            hidden: true,
            implied: false,
        });
    }
}

const fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

impl Settings for Service {
    fn settings(&self) -> Vec<Setting> {
        let Self {
            architecture,
            replicas,
            stopped,
            internet,
            containers,
        } = self;
        let mut rows = Rows::default();
        rows.add("architecture", architecture.word(), false);
        rows.add("replicas", replicas, *replicas == 1);
        rows.add("stopped", yes_no(*stopped), !stopped);
        rows.add("internet", yes_no(*internet), !internet);
        for (name, container) in containers {
            container.add_to(&format!("containers.{name}"), &mut rows);
        }
        rows.0
    }
}

impl Container {
    fn add_to(&self, at: &str, rows: &mut Rows) {
        let Self {
            image,
            cpu,
            memory,
            disk,
            gpu_memory,
            command,
            args,
            environment,
            ports,
            clients,
            health,
            restart,
            volumes,
            secrets,
        } = self;
        rows.add(format!("{at}.image"), image.pinned(), false);
        rows.add(format!("{at}.cpu"), cpu, false);
        rows.add(format!("{at}.memory"), memory, false);
        rows.add(format!("{at}.disk"), disk, disk.0 == 0);
        rows.add(format!("{at}.gpu-memory"), gpu_memory, gpu_memory.0 == 0);
        for (name, items) in [("command", command), ("args", args)] {
            if let Some(items) = items {
                rows.hide(format!("{at}.{name}"), format!("{items:?}"));
            }
        }
        for (name, value) in environment {
            rows.hide(format!("{at}.environment.{name}"), value.clone());
        }
        for (name, port) in ports {
            rows.add(format!("{at}.ports.{name}"), port, false);
        }
        for name in clients {
            rows.add(format!("{at}.clients.{name}"), "open", false);
        }
        if let Some(health) = health {
            let Health {
                port,
                start_period_seconds,
                interval_seconds,
                timeout_seconds,
                failures,
                successes,
            } = health;
            rows.add(format!("{at}.health.port"), port, false);
            if *start_period_seconds != 0 {
                rows.add(
                    format!("{at}.health.start-period"),
                    format!("{start_period_seconds}s"),
                    false,
                );
            }
            let interval = format!("{interval_seconds}s");
            rows.add(format!("{at}.health.interval"), interval, false);
            let timeout = format!("{timeout_seconds}s");
            rows.add(format!("{at}.health.timeout"), timeout, false);
            rows.add(format!("{at}.health.failures"), failures, false);
            rows.add(format!("{at}.health.successes"), successes, false);
        }
        let always = *restart == Restart::Always;
        rows.add(format!("{at}.restart"), restart.word(), always);
        for (name, directory) in volumes {
            rows.add(format!("{at}.volumes.{name}"), directory, false);
        }
        for name in secrets {
            rows.add(format!("{at}.secrets.{name}"), "used", false);
        }
    }
}

impl Settings for Volume {
    fn settings(&self) -> Vec<Setting> {
        let Self { size, fixed: _ } = self;
        let mut rows = Rows::default();
        rows.add("size", size, false);
        rows.0
    }
}

impl Settings for Route {
    fn settings(&self) -> Vec<Setting> {
        let Self {
            listener,
            service,
            port,
            audience,
        } = self;
        let mut rows = Rows::default();
        match listener {
            Listener::Tcp(port) => rows.add("tcp", port, false),
            Listener::Https(hostname) => rows.add("https", hostname, false),
        }
        rows.add("to", format!("{service}/{port}"), false);
        rows.add("audience", audience.word(), false);
        rows.0
    }
}
