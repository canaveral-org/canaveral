//! Writes a stack as a file. The same stack always gives the same text, and
//! reading that text gives the same stack.

use crate::{
    Architecture, Container, Health, Item, Kind, Listener, Live, Manager, Resource, Restart, Route,
    Service, Stack, Volume, label,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{Display, Write as _},
};
use uuid::Uuid;

/// The file of a running app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Exported {
    pub text: String,
    /// What is not in the file, and what applying the file does to it.
    pub left_out: Vec<String>,
}

/// Writes what the stack `id` manages and what nothing manages as one stack,
/// or only `items` when there are any.
pub fn export(name: &str, id: Uuid, live: &Live, items: &[Item]) -> Exported {
    let mut left_out = Vec::new();
    let stack = Stack {
        name: name.into(),
        volumes: kept(Kind::Volume, &live.volumes, id, items, &mut left_out),
        services: kept(Kind::Service, &live.services, id, items, &mut left_out),
        routes: kept(Kind::Route, &live.routes, id, items, &mut left_out),
    };
    let stopped = stack.services.iter().filter(|(_, service)| service.stopped);
    left_out.extend(stopped.map(|(name, _)| {
        format!("service {name:?} is stopped now, but in the file it is one that runs")
    }));
    let fixed = stack.volumes.iter().filter(|(_, volume)| volume.fixed);
    left_out.extend(fixed.map(|(name, _)| {
        format!("volume {name:?} is on a chosen node, which the file does not say")
    }));
    left_out.extend(stack.services.iter().filter_map(|(name, service)| {
        let containers = service.containers.values();
        let names: BTreeSet<_> = containers.flat_map(|row| &row.secrets).collect();
        let names: Vec<_> = names.into_iter().map(String::as_str).collect();
        (!names.is_empty()).then(|| {
            format!(
                "service {name:?} uses secrets, and the file has only their names: {}",
                names.join(", ")
            )
        })
    }));
    let text = write(&stack);
    // What the API accepts and a file refuses, such as two services on one
    // volume, is said here instead of when someone applies the file.
    if let Err(problems) = crate::read(&text) {
        left_out.extend(
            problems
                .iter()
                .map(|problem| format!("the file needs a change before it can be used, {problem}")),
        );
    }
    Exported { text, left_out }
}

fn kept<T: Clone>(
    kind: Kind,
    rows: &[Resource<T>],
    stack: Uuid,
    items: &[Item],
    left_out: &mut Vec<String>,
) -> BTreeMap<String, T> {
    let mine = |row: &Resource<T>| row.manager == Manager::Stack(stack);
    let mut rows: Vec<_> = rows.iter().collect();
    // Names are not unique. Applying the file changes the one that the stack
    // has, so that one goes before any other with its name.
    rows.sort_by_key(|row| (&row.name, !mine(row), row.id));
    let mut names = BTreeSet::new();
    let mut kept = BTreeMap::new();
    for row in rows {
        let name = &row.name;
        let named = |item: &Item| item.kind == kind && item.name == *name;
        let wanted = items.is_empty() || items.iter().any(named);
        // Whether applying the file finds it missing from the stack.
        let mut missing = mine(row);
        let why = if !wanted {
            if !mine(row) || row.deleting {
                continue;
            }
            "it was not asked for".into()
        } else if !mine(row) && row.manager != Manager::Direct {
            "something else manages it".into()
        } else if row.deleting {
            missing = false;
            "it is being removed".into()
        } else if !names.insert(name) {
            // A name that is in the file keeps both.
            missing = mine(row) && !kept.contains_key(name);
            format!("there is another {kind} with that name")
        } else {
            match &row.spec {
                Ok(spec) => {
                    kept.insert(name.clone(), spec.clone());
                    continue;
                }
                Err(why) => format!("it has {why}"),
            }
        };
        let effect = match kind {
            _ if !missing => "",
            Kind::Volume => ". Applying the file does not delete it",
            Kind::Service | Kind::Route => ". Applying the file removes it",
        };
        left_out.push(format!(
            "{kind} {name:?} with the ID {} is not in the file, because {why}{effect}",
            row.id
        ));
    }
    kept
}

/// Writes a stack as a file. Settings that have their default are left out.
pub fn write(stack: &Stack) -> String {
    let mut out = Lines::default();
    out.row(0, "stack", text(&stack.name));
    out.section(0, "services", &stack.services, service);
    out.section(0, "volumes", &stack.volumes, |out, volume: &Volume| {
        out.row(2, "size", volume.size);
    });
    out.section(0, "routes", &stack.routes, route);
    out.0
}

#[derive(Default)]
struct Lines(String);

impl Lines {
    fn open(&mut self, depth: usize, key: &str) {
        let key = text(key);
        writeln!(self.0, "{:1$}{key}:", "", depth * 2).expect("a string takes any text");
    }

    fn row(&mut self, depth: usize, key: &str, value: impl Display) {
        let key = text(key);
        writeln!(self.0, "{:1$}{key}: {value}", "", depth * 2).expect("a string takes any text");
    }

    fn section<T>(
        &mut self,
        depth: usize,
        key: &str,
        entries: &BTreeMap<String, T>,
        each: impl Fn(&mut Self, &T),
    ) {
        if entries.is_empty() {
            return;
        }
        self.open(depth, key);
        for (name, entry) in entries {
            self.open(depth + 1, name);
            each(self, entry);
        }
    }

    fn rows<T: Display>(
        &mut self,
        depth: usize,
        key: &str,
        entries: impl ExactSizeIterator<Item = (impl AsRef<str>, T)>,
    ) {
        if entries.len() == 0 {
            return;
        }
        self.open(depth, key);
        for (name, value) in entries {
            self.row(depth + 1, name.as_ref(), value);
        }
    }

    fn list(&mut self, depth: usize, key: &str, items: impl Iterator<Item = impl AsRef<str>>) {
        let items: Vec<_> = items.map(|item| text(item.as_ref())).collect();
        self.row(depth, key, format!("[{}]", items.join(", ")));
    }
}

fn service(out: &mut Lines, service: &Service) {
    let Service {
        architecture,
        replicas,
        stopped: _,
        internet,
        containers,
    } = service;
    out.row(2, "architecture", Architecture::word(*architecture));
    if *replicas != 1 {
        out.row(2, "replicas", replicas);
    }
    if *internet {
        out.row(2, "internet", true);
    }
    out.section(2, "containers", containers, container);
}

fn container(out: &mut Lines, container: &Container) {
    let Container {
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
    } = container;
    let tag = image
        .tag
        .as_ref()
        .map(|tag| format!(":{tag}"))
        .unwrap_or_default();
    let image = format!("{}{tag}@{}", image.repository, image.digest);
    out.row(4, "image", image);
    out.row(4, "cpu", cpu);
    out.row(4, "memory", memory);
    for (name, size) in [("disk", disk), ("gpu-memory", gpu_memory)] {
        if size.0 != 0 {
            out.row(4, name, size);
        }
    }
    for (name, items) in [("command", command), ("args", args)] {
        if let Some(items) = items {
            out.list(4, name, items.iter());
        }
    }
    let values = environment.iter().map(|(name, value)| (name, text(value)));
    out.rows(4, "environment", values);
    out.rows(4, "ports", ports.iter());
    if !clients.is_empty() {
        out.list(4, "clients", clients.iter());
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
        out.open(4, "health");
        out.row(5, "port", text(port));
        if *start_period_seconds != 0 {
            out.row(5, "start-period", format!("{start_period_seconds}s"));
        }
        out.row(5, "interval", format!("{interval_seconds}s"));
        out.row(5, "timeout", format!("{timeout_seconds}s"));
        out.row(5, "failures", failures);
        out.row(5, "successes", successes);
    }
    if *restart != Restart::Always {
        out.row(4, "restart", restart.word());
    }
    out.rows(4, "volumes", volumes.iter());
    if !secrets.is_empty() {
        out.list(4, "secrets", secrets.iter());
    }
}

fn route(out: &mut Lines, route: &Route) {
    match &route.listener {
        Listener::Tcp(port) => out.row(2, "tcp", port),
        Listener::Https(hostname) => out.row(2, "https", hostname),
    }
    out.row(2, "to", route.target());
    out.row(2, "audience", route.audience.word());
}

/// Quotes everything that YAML, or another program that reads it, could take
/// for something else than this text.
fn text(value: &str) -> String {
    let word = value.replace(['_', '-'], "");
    let plain = label(&value.to_ascii_lowercase().replace('_', "-"))
        && word.starts_with(|first: char| first.is_ascii_alphabetic())
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "null" | "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n"
        );
    if plain {
        return value.into();
    }
    let mut quoted = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => quoted.extend(['\\', c]),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            // Of the rest, some ends a line in YAML and some cannot be seen.
            ' '..='~' => quoted.push(c),
            _ if c.is_alphanumeric() => quoted.push(c),
            _ => write!(quoted, "\\U{:08X}", u32::from(c)).expect("a string takes any text"),
        }
    }
    quoted.push('"');
    quoted
}
