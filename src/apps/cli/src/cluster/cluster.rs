use super::{
    Api, Failure, NO_START, Start,
    render::{self, Cell, Listing, Tone},
};
use crate::local;
use canaveral_sdk::{
    Body, CredentialKind, JoinMaterial, JoinStringError, ListOptions, ReadNodeLogOptions,
    RemoveNodeOptions, compose_join_string,
    types::{HostRoleV1, NodeBudgets, NodeRoles, NodeTenancy},
};
use clap::{Args, Subcommand};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    io::Write as _,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;

/// A machine goes back after two minutes. With the time that it needs to report
/// again, the operator still hears why.
const NETWORK_WAIT: Duration = Duration::from_secs(200);
const NETWORK_LOOK: Duration = Duration::from_secs(2);
const NETWORK_ANSWER: Duration = Duration::from_secs(10);

#[derive(Subcommand)]
pub(super) enum Node {
    ControlSet,
    /// Submit a prepared membership step from a JSON file using --operation-id.
    Membership {
        request_file: PathBuf,
    },
    List {
        #[arg(long)]
        limit: Option<u16>,
        #[arg(long)]
        cursor: Option<String>,
    },
    Show {
        node_id: Uuid,
    },
    Usage {
        node_id: Uuid,
    },
    /// Show the version, health and updates of a machine with Canaveral OS.
    System {
        node_id: Uuid,
    },
    /// Restart a machine with Canaveral OS. Work on it stops; drain it first
    /// to move that away.
    Restart(Machine),
    /// Shut down a machine with Canaveral OS. Canaveral cannot turn it on
    /// again. Work on it stops; drain it first to move that away.
    ShutDown(Machine),
    /// Show the system services of a machine with Canaveral OS.
    Services {
        node_id: Uuid,
    },
    /// Restart one system service of a machine with Canaveral OS, such as
    /// canaveral-core.service. Workloads keep running.
    RestartService {
        node_id: Uuid,
        service: String,
        /// The startId that `node services` showed, or none for a service
        /// that has no startId. Without this option, the present start of the
        /// service is looked up first.
        #[arg(long)]
        start_id: Option<String>,
    },
    /// Show the newest lines of the system log of a machine with Canaveral OS.
    Log {
        node_id: Uuid,
        /// Only the lines of this service.
        #[arg(long)]
        service: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=500))]
        lines: Option<u16>,
    },
    /// Show the hardware, disks and network ports of a machine with
    /// Canaveral OS.
    Hardware {
        node_id: Uuid,
    },
    /// Show the network settings that were chosen for a machine with Canaveral
    /// OS, and what happened to the last change.
    Network {
        node_id: Uuid,
    },
    /// Change the network settings of a machine with Canaveral OS. They stay
    /// only when they work and the machine can still be reached after that.
    /// Otherwise it goes back to the old ones by itself, two minutes after it
    /// started to use the new ones.
    NetworkSettings {
        #[command(flatten)]
        machine: Machine,
        /// The network port, by the name or the hardwareAddress that
        /// `node hardware` showed.
        #[arg(long, required_unless_present = "automatic")]
        port: Option<String>,
        /// The address with the length of its prefix, for example
        /// 192.0.2.5/24. Without it, the network gives one.
        #[arg(long, value_parser = address, conflicts_with = "automatic")]
        address: Option<String>,
        #[arg(long, requires = "address", conflicts_with = "automatic")]
        router: Option<IpAddr>,
        /// A DNS server. Repeat it for more, at most three.
        #[arg(long, conflicts_with = "automatic")]
        name_server: Vec<IpAddr>,
        /// Let every port ask its network for an address again. This also
        /// drops a Wi-Fi network that was chosen on the machine.
        #[arg(long, conflicts_with = "port")]
        automatic: bool,
    },
    /// Keep the network settings that a machine tries. `node
    /// network-settings` does this by itself. Use it when the machine now has
    /// another address, which that command cannot know.
    NetworkKeep {
        node_id: Uuid,
        /// The id of the change that `node network` showed.
        #[arg(long)]
        change_id: Uuid,
    },
    /// Save everything that helps to find a problem with a machine in one new
    /// file: its settings, health, services, hardware, network and newest log.
    /// Read it before you share it, because it holds names, addresses and log lines.
    Report {
        node_id: Uuid,
        #[arg(long)]
        output_file: PathBuf,
    },
    /// Let a machine with Canaveral OS install the newest version of its
    /// track now. It restarts when there is one.
    UpdateSystem(Machine),
    /// Choose which versions a machine with Canaveral OS installs, and when.
    /// This replaces all earlier choices.
    UpdateSettings {
        #[command(flatten)]
        machine: Machine,
        /// Where new versions come from. With none, it looks for no new version.
        #[arg(long, value_parser = ["none", "dev", "nightly", "stable"])]
        track: String,
        /// When a new version is installed. With approval it waits for
        /// `node update-system`. Without this, the track decides.
        #[arg(long, value_parser = ["at-once", "night", "approval"])]
        install: Option<String>,
        /// The hours for --install night in UTC, for example 02-05.
        #[arg(long, value_parser = hours)]
        hours: Option<Value>,
        /// Take the newest version of the track once, also when it is older.
        #[arg(long)]
        take_older: bool,
    },
    /// Show what a machine with Canaveral OS can have besides its system, such
    /// as the runtime for containers, and why it cannot have or use one.
    Runtimes {
        node_id: Uuid,
    },
    /// Choose the runtimes of a machine with Canaveral OS. This replaces the
    /// earlier choice, so name those that stay too. The machine fetches them
    /// and restarts when something changes. Work on it stops; drain it first
    /// to move that away. A runtime only goes from a drained machine that
    /// holds no work for it, or from one without a role. Undrain it or give it
    /// a role after that restart, not before.
    ChooseRuntimes {
        #[command(flatten)]
        machine: Machine,
        /// The id of a runtime that `node runtimes` showed. Repeat it for more.
        #[arg(long, required_unless_present = "none")]
        runtime: Vec<String>,
        /// Have no runtime at all.
        #[arg(long, conflicts_with = "runtime")]
        none: bool,
    },
    /// Start the previous version of a machine with Canaveral OS again. It
    /// restarts, and does not install the present version again by itself.
    GoBack {
        #[command(flatten)]
        machine: Machine,
        /// The previousVersion that `node system` showed.
        #[arg(long)]
        version: String,
    },
    /// Change what a node is called, offers and serves.
    Update {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        roles_file: Option<PathBuf>,
        #[arg(long)]
        budgets_file: Option<PathBuf>,
        #[arg(long)]
        tenancy_file: Option<PathBuf>,
    },
    /// Remove a node for good.
    ///
    /// Services on it may have received secrets. The admins of each project see
    /// in `secret list` which ones to replace. If it was ever a control node, it
    /// may have been able to read every secret: have all of them replaced.
    Remove {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        force: bool,
    },
    Identity {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        mesh_public_key: String,
        #[arg(long)]
        endpoint: Vec<String>,
    },
    /// Show whether each node is back and whether it can go down now.
    Maintenance,
    Upgrade(super::upgrade::Upgrade),
    /// Empty a node: control moves its services and VMs to other nodes. A
    /// service with volumes stops last and waits for the node. Pass
    /// --operation-id to retry the same drain safely.
    Drain {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Let a drained node take placements again and start what waits for it.
    Undrain {
        node_id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

#[derive(Args)]
pub(super) struct Machine {
    node_id: Uuid,
    /// The bootId that `node system` showed. Without it, the present start of
    /// the machine is looked up first.
    #[arg(long)]
    boot_id: Option<Uuid>,
}

/// Two different full hours, such as 22-04.
fn hours(text: &str) -> Result<Value, String> {
    let hour = |text: &str| text.parse::<u8>().ok().filter(|hour| *hour < 24);
    text.split_once('-')
        .and_then(|(from, to)| Some((hour(from)?, hour(to)?)))
        .filter(|(from, to)| from != to)
        .map(|(from, to)| json!({"from": from, "to": to}))
        .ok_or("use two different hours from 00 to 23, for example 02-05".into())
}

/// An address with the length of its prefix.
fn address(text: &str) -> Result<String, String> {
    text.split_once('/')
        .filter(|(address, prefix)| {
            let longest = match address.parse() {
                Ok(IpAddr::V4(_)) => 32,
                Ok(IpAddr::V6(_)) => 128,
                Err(_) => return false,
            };
            prefix
                .parse::<u8>()
                .is_ok_and(|prefix| (1..=longest).contains(&prefix))
        })
        .map(|_| text.to_owned())
        .ok_or("use an address with the length of its prefix, for example 192.0.2.5/24".into())
}

/// What a machine said about itself, or why it did not.
async fn look<T: 'static>(api: &Api, call: canaveral_sdk::Call<T>) -> Result<Value, Failure> {
    let reply = api.send(call).await?;
    if reply["outcome"] == "answered" {
        Ok(reply)
    } else {
        Err(Failure::Machine(reply))
    }
}

/// Restarts a service that is in the list of the machine.
async fn restart_service(
    api: &Api,
    node: Uuid,
    service: String,
    start_id: Option<String>,
) -> Result<Value, Failure> {
    let client = &api.client;
    let start_id = match start_id {
        Some(id) => Some(id).filter(|id| id != NO_START),
        None if api.operation_id.is_some() => {
            return Err(local(
                "--operation-id repeats an earlier request, so it needs the --start-id of that request too. Nothing was sent",
            ));
        }
        None => {
            let found = look(api, client.list_node_services(node)).await?;
            let found = found["services"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|found| found["name"] == service.as_str())
                .ok_or(local(
                    "this machine has no such service. See: canaveral node services",
                ))?;
            found["startId"].as_str().map(Into::into)
        }
    };
    let mut body = json!({ "service": service });
    if let Some(id) = &start_id {
        body["startId"] = json!(id);
    }
    let call = client.restart_node_service(node, Body::raw(body));
    once(api, call, Start::Service(start_id)).await
}

/// The hardware address of a port that a person named in either way.
async fn port(api: &Api, node: Uuid, name: &str) -> Result<String, Failure> {
    if name.contains(':') {
        return Ok(name.to_lowercase());
    }
    let found = look(api, api.client.get_node_hardware(node)).await?;
    found["hardware"]["networks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|port| port["name"] == name)
        .and_then(|port| port["hardwareAddress"].as_str())
        .map(Into::into)
        .ok_or(local(
            "this machine has no such network port. See: canaveral node hardware",
        ))
}

/// How to keep new network settings at an address that this computer does not
/// try. A cluster does not know the id that the machine got when it was installed.
fn elsewhere(machine: Option<Uuid>, change: Uuid) -> String {
    let (machine, which) = match machine {
        Some(machine) => (machine.to_string(), ""),
        None => (
            "MACHINE-ID".into(),
            "\nMACHINE-ID is the id from its installation, not the id of the node.",
        ),
    };
    format!(
        "The machine tries the new settings. This command keeps them when it still reaches the machine.\n\
         If the machine then has another address and this computer has its keys, keep them within two minutes:\n  \
         canaveral node --direct ADDRESS network-keep {machine} --change-id {change}{which}"
    )
}

/// Keeps new network settings once the machine answers with them. This request
/// takes the way that they may have broken, so nothing else can keep them.
///
/// `moved` is the way to an address that the machine gets with the change.
async fn keep_network(
    api: &Api,
    moved: Option<&Api>,
    node: Uuid,
    change: Uuid,
) -> Result<Value, Failure> {
    let ended = |outcome: &str, message: &str| {
        Failure::Machine(json!({ "outcome": outcome, "message": message }))
    };
    let end = Instant::now() + NETWORK_WAIT;
    let mut ways = moved.into_iter().chain([api]).cycle();
    while let Some(api) = ways.next().filter(|_| Instant::now() < end) {
        tokio::time::sleep(NETWORK_LOOK).await;
        // The machine is away for a moment, and its control node may be too.
        // An address that it no longer has may stay silent for long.
        let reply = look(api, api.client.get_node_network(node));
        let Ok(Ok(mut reply)) = tokio::time::timeout(NETWORK_ANSWER, reply).await else {
            continue;
        };
        let present = &reply["network"]["change"];
        if present["id"] != json!(change) {
            return Err(ended(
                "changed",
                "The machine restarted, or somebody else changed its network. These settings are not in use.",
            ));
        }
        match present["state"].as_str() {
            Some("waiting") => {
                let body = Body::raw(json!({ "changeId": change }));
                let kept = api.send(api.client.keep_node_network(node, body)).await;
                // After a lost answer, the next look shows what became of it.
                if kept.is_ok_and(|receipt| receipt["outcome"] == "accepted") {
                    reply["network"]["change"]["state"] = json!("kept");
                    return Ok(reply);
                }
            }
            Some("kept") => return Ok(reply),
            Some("undone") => {
                let why = present["message"].as_str();
                return Err(ended(
                    "undone",
                    why.unwrap_or("The machine went back to its earlier settings."),
                ));
            }
            _ => {}
        }
    }
    Err(ended(
        "undelivered",
        "The machine did not answer with the new settings. It goes back to the earlier ones by itself. See: canaveral node network",
    ))
}

/// Sends a machine something that must not happen twice. `start` is the one
/// that the request names.
async fn once<T: 'static>(
    api: &Api,
    call: canaveral_sdk::Call<T>,
    start: Start,
) -> Result<Value, Failure> {
    // Chosen here, because a repeat needs it also when the machine is silent.
    let id = api.operation_id.unwrap_or_else(Uuid::new_v4);
    once_as(api, id, call, start).await
}

async fn once_as<T: 'static>(
    api: &Api,
    id: Uuid,
    call: canaveral_sdk::Call<T>,
    start: Start,
) -> Result<Value, Failure> {
    let receipt = match api.send(call.operation_id(id)).await {
        Ok(receipt) => receipt,
        Err(Failure::Uncertain {
            operation_id,
            status,
            refusal,
            named,
            version,
            to,
            led,
            ..
        }) => {
            return Err(Failure::Uncertain {
                operation_id,
                start: Some(start),
                status,
                refusal,
                named,
                version,
                to,
                led,
            });
        }
        Err(failure) => return Err(failure),
    };
    match receipt["outcome"].as_str() {
        Some("accepted") => Ok(receipt),
        Some(
            "changed" | "unsupported" | "busy" | "refused" | "unsuitable" | "in_use"
            | "undelivered",
        ) => Err(Failure::Machine(receipt)),
        // The machine may do it, or may have done it.
        _ => Err(Failure::Uncertain {
            operation_id: Some(id),
            start: Some(start),
            status: None,
            refusal: None,
            named: None,
            version: None,
            to: None,
            led: Default::default(),
        }),
    }
}

/// The runtimes of a machine, as its system reported them.
async fn runtimes(api: &Api, node: Uuid) -> Result<Value, Failure> {
    let report = api.send(api.client.get_node_system(node)).await?;
    match &report["system"]["runtimes"] {
        Value::Array(runtimes) => Ok(json!({
            "nodeId": node,
            "state": report["state"],
            "reportedAt": report["reportedAt"],
            "bootId": report["system"]["bootId"],
            "items": runtimes,
        })),
        _ if report["system"].is_null() => Err(local(
            "this machine has not reported its operating system. Only Canaveral OS has runtimes to choose",
        )),
        _ => Err(local(
            "the operating system of this machine has no runtimes to choose. A newer version of Canaveral OS may have them",
        )),
    }
}

/// Everything that can be read about a machine, in one new file. What cannot
/// be read is in it with the reason, because that is part of the problem.
async fn report(api: &Api, node: Uuid, path: &Path) -> Result<Value, Failure> {
    let client = &api.client;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    // Before asking anything, so that a wrong name costs nothing.
    let mut file = options
        .open(path)
        .map_err(|_| local("could not create the report. The file must not exist yet"))?;
    let part = |result: Result<Value, Failure>| match result {
        Ok(value) => value,
        Err(failure) => json!({ "problem": failure.json() }),
    };
    // Without an answer to the first question, there is nothing to report. Only
    // the cluster knows the node, so the machine itself is asked for its state.
    let system = api.send(client.get_node_system(node));
    let first = match api.direct {
        true => match system.await {
            Err(Failure::Network) => Err(Failure::Network),
            system => Ok((Value::Null, part(system))),
        },
        false => match api.send(client.get_node(node)).await {
            Ok(machine) => Ok((machine, part(system.await))),
            Err(failure) => Err(failure),
        },
    };
    let (machine, system) = first.inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })?;
    let report = json!({
        "node": machine,
        "system": system,
        "services": part(api.send(client.list_node_services(node)).await),
        "hardware": part(api.send(client.get_node_hardware(node)).await),
        "network": part(api.send(client.get_node_network(node)).await),
        "log": part(api.send(client.read_node_log(node, ReadNodeLogOptions {
            service: None,
            lines: Some(500),
        })).await),
    });
    let text = serde_json::to_string_pretty(&report).map_err(|_| Failure::Network)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    if written.is_err() {
        let _ = std::fs::remove_file(path);
        return Err(local("could not write the report"));
    }
    Ok(json!({ "file": path, "bytes": text.len() }))
}

const NOT_REPORTED: &str = "this machine has not reported its operating system in the last minute, so nothing was sent. See: canaveral node system";

enum Ask {
    Restart,
    ShutDown,
    Update,
    /// With the rest of the body.
    Settings(Value),
    GoBack(Value),
    Runtimes(Value),
}

impl Machine {
    /// The start of the machine that a request is for.
    async fn start(&self, api: &Api) -> Result<Uuid, Failure> {
        match self.boot_id {
            Some(id) => Ok(id),
            // The present start would make a repeat a second request.
            None if api.operation_id.is_some() => Err(local(
                "--operation-id repeats an earlier request, so it needs the --boot-id of that request too. Nothing was sent",
            )),
            None => {
                let report = api.send(api.client.get_node_system(self.node_id)).await?;
                report["system"]["bootId"]
                    .as_str()
                    .filter(|_| report["state"] == "current")
                    .and_then(|id| id.parse().ok())
                    .ok_or(local(NOT_REPORTED))
            }
        }
    }

    /// Asks a machine for something that must not happen twice.
    async fn ask(self, api: &Api, what: Ask) -> Result<Value, Failure> {
        let client = &api.client;
        let boot_id = self.start(api).await?;
        let body = |mut rest: Value| {
            rest["bootId"] = json!(boot_id);
            rest
        };
        let node = self.node_id;
        let call = match what {
            Ask::Restart => client.restart_node(node, Body::raw(body(json!({})))),
            Ask::ShutDown => client.shut_down_node(node, Body::raw(body(json!({})))),
            Ask::Update => client.update_node_system(node, Body::raw(body(json!({})))),
            Ask::Settings(rest) => client.set_node_update_settings(node, Body::raw(body(rest))),
            Ask::Runtimes(rest) => client.set_node_runtimes(node, Body::raw(body(rest))),
            Ask::GoBack(rest) => client.go_back_node_system(node, Body::raw(body(rest))),
        };
        once(api, call, Start::Machine(boot_id)).await
    }
}

#[derive(Subcommand)]
pub(super) enum Defaults {
    Show,
    Update {
        #[arg(long)]
        version: u64,
        #[arg(long)]
        roles_file: PathBuf,
        #[arg(long)]
        budgets_file: PathBuf,
    },
}

#[derive(Subcommand)]
pub(super) enum Token {
    Material,
    List {
        #[arg(long)]
        limit: Option<u16>,
        #[arg(long)]
        cursor: Option<String>,
    },
    Create {
        #[arg(long)]
        id: Option<Uuid>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        ttl_seconds: Option<u32>,
        #[arg(long)]
        roles_file: Option<PathBuf>,
        #[arg(long, help = "Override the committed control enrolment endpoints")]
        endpoint: Vec<SocketAddr>,
    },
    Revoke {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
}

fn load<T: DeserializeOwned>(path: &Path) -> Result<T, Failure> {
    let bytes =
        std::fs::read(path).map_err(|_| local("could not read node configuration input"))?;
    serde_json::from_slice(&bytes).map_err(|_| local("invalid node configuration input"))
}

/// Node roles from a file, each host role once and in the API's order. A
/// role that the API does not define is refused here.
fn roles(path: &Path) -> Result<NodeRoles, Failure> {
    let mut roles = load::<NodeRoles>(path)?;
    if roles
        .host
        .iter()
        .any(|role| matches!(role, HostRoleV1::Unknown(_)))
    {
        return Err(local("invalid node configuration input"));
    }
    roles.host.sort();
    roles.host.dedup();
    Ok(roles)
}

/// A node tenancy from a file. A kind that the API does not define is
/// refused here.
fn tenancy(path: &Path) -> Result<NodeTenancy, Failure> {
    let tenancy = load::<NodeTenancy>(path)?;
    let known = match &tenancy {
        NodeTenancy::Shared(shared) => shared.kind == "shared",
        NodeTenancy::Dedicated(dedicated) => dedicated.kind == "dedicated",
    };
    if !known {
        return Err(local("invalid node configuration input"));
    }
    Ok(tenancy)
}

const SECRETS_LEFT: &str = "Services on this node may have received secrets. \
     The admins of each project now see in `canaveral secret list` which ones to replace. \
     If the node was ever a control node, have every secret of every project replaced.";

pub(super) static NODES: Listing = Listing {
    columns: &[
        ("NAME", |node| Cell::of(&node["name"])),
        ("STATE", state),
        ("ROLES", |node| {
            Cell::new(role_names(&node["cluster"]["roles"]))
        }),
        ("CPUS", |node| Cell::of(&node["inventory"]["logicalCpus"])),
        ("MEMORY", |node| {
            Cell::new(render::bytes(&node["inventory"]["memoryBytes"]))
        }),
        ("PLATFORM", |node| {
            let inventory = &node["inventory"];
            Cell::new(format!(
                "{} {}",
                render::words(&inventory["platform"]),
                inventory["architecture"].as_str().unwrap_or("-")
            ))
        }),
        ("ID", |node| Cell::of(&node["id"])),
    ],
    empty: "No nodes.",
};

static RUNTIMES: Listing = Listing {
    columns: &[
        ("ID", |runtime| Cell::of(&runtime["id"])),
        ("NAME", |runtime| Cell::of(&runtime["title"])),
        ("STATE", |runtime| {
            let state = runtime["state"].as_str();
            let tone = match state {
                Some("active") => Tone::Good,
                Some("failed") => Tone::Bad,
                Some("chosen") => Tone::Waiting,
                _ => Tone::Plain,
            };
            match &runtime["unavailable"] {
                Value::Null if state == Some("chosen") => {
                    Cell::toned("starts with the next restart", tone)
                }
                Value::Null if state == Some("available") && runtime["chosen"] == true => {
                    Cell::new("not downloaded yet")
                }
                Value::Null => Cell::toned(render::words(&runtime["state"]), tone),
                _ => Cell::new("not available"),
            }
        }),
        ("CHOSEN", |runtime| {
            Cell::new(if runtime["chosen"] == true {
                "yes"
            } else {
                "no"
            })
        }),
        ("WHY", |runtime| {
            // What the machine lacks can be why the runtime does not work.
            let both = [&runtime["unavailable"], &runtime["reason"]];
            let both: Vec<&str> = both.into_iter().filter_map(Value::as_str).collect();
            if both.is_empty() {
                Cell::of(&Value::Null)
            } else {
                Cell::new(both.join(" "))
            }
        }),
    ],
    empty: "The machine has found no runtimes that it can have. It looks again when it looks for an update, and for that it has to follow a track. See: canaveral node update-settings",
};

static JOIN_TOKENS: Listing = Listing {
    columns: &[
        ("NAME", |token| Cell::of(&token["name"])),
        ("STATE", |token| {
            let tone = match token["state"].as_str() {
                Some("available") => Tone::Good,
                _ => Tone::Plain,
            };
            Cell::toned(render::words(&token["state"]), tone)
        }),
        ("EXPIRES", |token| {
            Cell::new(render::when(&token["expiresAt"]))
        }),
        ("ID", |token| Cell::of(&token["id"])),
    ],
    empty: "No join tokens.",
};

/// Whether a node takes work, and otherwise the most important reason.
fn state(node: &Value) -> Cell {
    let cluster = &node["cluster"];
    let set = |field: &str| cluster["placement"][field] == true;
    match cluster["state"].as_str() {
        Some("active") if set("fenced") => Cell::toned("fenced", Tone::Bad),
        Some("active") if node["inventory"]["health"]["healthy"] == false => {
            Cell::toned("unhealthy", Tone::Bad)
        }
        Some("active") if set("draining") => Cell::toned("draining", Tone::Waiting),
        Some("active") => Cell::toned("active", Tone::Good),
        Some("joining") => Cell::toned("joining", Tone::Waiting),
        _ => Cell::new(render::words(&cluster["state"])),
    }
}

fn role_names(roles: &Value) -> String {
    let control = (roles["control"] == true).then_some("control");
    let host = roles["host"].as_array().into_iter().flatten();
    let names: Vec<_> = control
        .into_iter()
        .chain(host.filter_map(Value::as_str))
        .collect();
    if names.is_empty() {
        return "-".into();
    }
    names.join(", ")
}

impl Node {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        match self {
            Self::List { .. } => Some(&NODES),
            Self::Runtimes { .. } => Some(&RUNTIMES),
            Self::Maintenance | Self::Upgrade(_) => Some(&super::upgrade::MACHINES),
            _ => None,
        }
    }

    /// The machine that this is about, for what that machine does itself.
    fn machine(&self) -> Option<Uuid> {
        match self {
            Self::System { node_id }
            | Self::Runtimes { node_id }
            | Self::Services { node_id }
            | Self::RestartService { node_id, .. }
            | Self::Log { node_id, .. }
            | Self::Hardware { node_id }
            | Self::Network { node_id }
            | Self::NetworkKeep { node_id, .. }
            | Self::Report { node_id, .. } => Some(*node_id),
            Self::Restart(machine)
            | Self::ShutDown(machine)
            | Self::UpdateSystem(machine)
            | Self::UpdateSettings { machine, .. }
            | Self::ChooseRuntimes { machine, .. }
            | Self::NetworkSettings { machine, .. }
            | Self::GoBack { machine, .. } => Some(machine.node_id),
            _ => None,
        }
    }

    /// Without the cluster.
    pub(super) async fn run_direct(
        self,
        address: SocketAddr,
        operation_id: Option<Uuid>,
    ) -> Result<Value, Failure> {
        let machine = self.machine().ok_or(local(
            "only the cluster can do this, so it does not work with --direct",
        ))?;
        let api = super::direct::open(address, machine, operation_id)?;
        let new = match &self {
            Self::NetworkSettings { address, .. } => address.as_deref(),
            _ => None,
        };
        let moved = new
            .and_then(|new| new.split('/').next()?.parse().ok())
            .map(|new| super::direct::open(SocketAddr::new(new, address.port()), machine, None))
            .transpose()?;
        self.run_over(&api, moved.as_ref())
            .await
            .map_err(|failure| match failure {
                Failure::Network => Failure::Unreachable(address),
                failure => failure,
            })
    }

    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        self.run_over(api, None).await
    }

    async fn run_over(self, api: &Api, moved: Option<&Api>) -> Result<Value, Failure> {
        let client = &api.client;
        let removes = matches!(self, Self::Remove { .. });
        let placed = match self {
            Self::Drain { node_id, .. } | Self::Undrain { node_id, .. } => Some(node_id),
            _ => None,
        };
        let call = match self {
            Self::Maintenance => client.get_node_maintenance().untyped(),
            Self::Upgrade(upgrade) => return upgrade.run(api).await,
            Self::ControlSet => client
                .get_control_set()
                .untyped()
                .untyped()
                .untyped()
                .untyped(),
            Self::Membership { request_file } => {
                if api.operation_id.is_none() {
                    return Err(local("node membership requires --operation-id"));
                }
                client
                    .manage_control_membership(Body::raw(load::<Value>(&request_file)?))
                    .untyped()
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::List { limit, cursor } => client
                .list_nodes(ListOptions { cursor, limit })
                .untyped()
                .untyped()
                .untyped(),
            Self::Usage { node_id } => client.get_node_usage(node_id).untyped(),
            Self::Show { node_id } => client.get_node(node_id).untyped(),
            Self::System { node_id } => client.get_node_system(node_id).untyped(),
            Self::Restart(machine) => return machine.ask(api, Ask::Restart).await,
            Self::ShutDown(machine) => return machine.ask(api, Ask::ShutDown).await,
            Self::Services { node_id } => {
                return look(api, client.list_node_services(node_id)).await;
            }
            Self::RestartService {
                node_id,
                service,
                start_id,
            } => return restart_service(api, node_id, service, start_id).await,
            Self::Log {
                node_id,
                service,
                lines,
            } => {
                let options = ReadNodeLogOptions { service, lines };
                return look(api, client.read_node_log(node_id, options)).await;
            }
            Self::Hardware { node_id } => {
                return look(api, client.get_node_hardware(node_id)).await;
            }
            Self::Network { node_id } => return look(api, client.get_node_network(node_id)).await,
            Self::NetworkSettings {
                machine,
                port: name,
                address,
                router,
                name_server,
                automatic: _,
            } => {
                if router.is_some() && name_server.is_empty() {
                    return Err(local(
                        "with an address of its own, the network tells the machine no DNS server. Name one with --name-server. Nothing was sent",
                    ));
                }
                let node = machine.node_id;
                let boot_id = machine.start(api).await?;
                let mut body = json!({ "bootId": boot_id });
                if let Some(name) = name {
                    let mut settings = json!({ "port": port(api, node, &name).await? });
                    if let Some(address) = address {
                        settings["address"] = json!(address);
                    }
                    if let Some(router) = router {
                        settings["router"] = json!(router);
                    }
                    if !name_server.is_empty() {
                        settings["nameServers"] = json!(name_server);
                    }
                    body["settings"] = settings;
                }
                let id = api.operation_id.unwrap_or_else(Uuid::new_v4);
                let call = client.set_node_network(node, Body::raw(body));
                once_as(api, id, call, Start::Machine(boot_id)).await?;
                eprintln!("{}", elsewhere(api.direct.then_some(node), id));
                return keep_network(api, moved, node, id).await;
            }
            Self::NetworkKeep { node_id, change_id } => {
                let body = Body::raw(json!({ "changeId": change_id }));
                let receipt = api.send(client.keep_node_network(node_id, body)).await?;
                return match receipt["outcome"].as_str() {
                    Some("accepted") => Ok(receipt),
                    _ => Err(Failure::Machine(receipt)),
                };
            }
            Self::Report {
                node_id,
                output_file,
            } => return report(api, node_id, &output_file).await,
            Self::UpdateSystem(machine) => return machine.ask(api, Ask::Update).await,
            Self::UpdateSettings {
                machine,
                track,
                install,
                hours,
                take_older,
            } => {
                if hours.is_some() && install.as_deref() != Some("night") {
                    return Err(local("--hours needs --install night. Nothing was sent"));
                }
                if track == "none" && (install.is_some() || take_older) {
                    return Err(local(
                        "--track none installs nothing, so it takes no --install or --take-older. Nothing was sent",
                    ));
                }
                let mut rest = json!({ "track": track });
                if let Some(install) = install {
                    rest["install"] = json!(install);
                }
                if let Some(hours) = hours {
                    rest["nightHours"] = hours;
                }
                if take_older {
                    rest["takeOlder"] = json!(true);
                }
                return machine.ask(api, Ask::Settings(rest)).await;
            }
            Self::Runtimes { node_id } => return runtimes(api, node_id).await,
            Self::ChooseRuntimes {
                mut machine,
                runtime,
                none: _,
            } => {
                // Nothing that somebody else chose meanwhile is lost.
                let known = runtimes(api, machine.node_id).await?;
                if known["state"] != "current" {
                    return Err(local(NOT_REPORTED));
                }
                let replaces: Vec<_> = known["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|runtime| runtime["chosen"] == true)
                    .map(|runtime| &runtime["id"])
                    .collect();
                // Without the first answer, a repeat cannot tell a choice that
                // somebody made since from the one that it was to replace.
                let same = replaces.len() == runtime.len()
                    && runtime.iter().all(|id| replaces.iter().any(|it| *it == id));
                // With the same one the machine knows whether it took that request.
                if api.operation_id.is_some() && !same {
                    return Err(local(
                        "this machine has another choice now than that request asked for, so nothing was sent. Look with canaveral node runtimes, and choose again without --operation-id",
                    ));
                }
                // The choice is for the start that showed what it replaces. A
                // repeat has to name the start of the first request.
                if machine.boot_id.is_none() && api.operation_id.is_none() {
                    machine.boot_id = known["bootId"].as_str().and_then(|id| id.parse().ok());
                }
                let rest = json!({ "replaces": replaces, "runtimes": runtime });
                let mut receipt = machine.ask(api, Ask::Runtimes(rest)).await?;
                receipt["message"] = json!(
                    "The machine fetches what it does not have yet. The choice counts from its next start."
                );
                return Ok(receipt);
            }
            Self::GoBack { machine, version } => {
                let rest = json!({ "version": version });
                return machine.ask(api, Ask::GoBack(rest)).await;
            }
            Self::Update {
                node_id,
                version,
                name,
                roles_file,
                budgets_file,
                tenancy_file,
            } => {
                let mut patch = serde_json::Map::new();
                if let Some(name) = name {
                    patch.insert("name".into(), json!(name));
                }
                if let Some(path) = roles_file {
                    patch.insert("roles".into(), json!(roles(&path)?));
                }
                if let Some(path) = budgets_file {
                    patch.insert("budgets".into(), json!(load::<NodeBudgets>(&path)?));
                }
                if let Some(path) = tenancy_file {
                    patch.insert("tenancy".into(), json!(tenancy(&path)?));
                }
                if patch.is_empty() {
                    return Err(local(
                        "specify a node name, roles file, budgets file or tenancy file",
                    ));
                }
                client
                    .edit_node(node_id, version, Body::raw(Value::Object(patch)))
                    .untyped()
            }
            Self::Remove {
                node_id,
                version,
                force,
            } => client
                .remove_node(node_id, version, RemoveNodeOptions { force: Some(force) })
                .untyped(),
            Self::Identity {
                node_id,
                version,
                mesh_public_key,
                endpoint,
            } => {
                let body = json!({"meshPublicKey": mesh_public_key, "endpoints": endpoint});
                client
                    .rotate_node_identity(node_id, version, Body::raw(body))
                    .untyped()
            }
            Self::Drain { node_id, version } => client
                .set_node_placement(node_id, version, Body::raw(json!({"draining": true})))
                .untyped(),
            Self::Undrain { node_id, version } => client
                .set_node_placement(node_id, version, Body::raw(json!({"draining": false})))
                .untyped(),
        };
        let reply = api.send(call).await;
        if let Some(node_id) = placed {
            if matches!(reply, Ok(_) | Err(Failure::Uncertain { .. })) {
                super::upgrade::forget_manual_drain(api, node_id);
            }
        }
        let reply = reply?;
        if removes {
            eprintln!("{SECRETS_LEFT}");
        }
        Ok(reply)
    }
}

impl Defaults {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let call = match self {
            Self::Show => api.client.get_node_defaults(),
            Self::Update {
                version,
                roles_file,
                budgets_file,
            } => {
                let body = json!({
                    "roles": roles(&roles_file)?,
                    "budgets": load::<NodeBudgets>(&budgets_file)?,
                });
                api.client.set_node_defaults(version, Body::raw(body))
            }
        };
        api.send(call).await
    }
}

impl Token {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List { .. }).then_some(&JOIN_TOKENS)
    }

    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Material => client.get_join_material().untyped(),
            Self::List { limit, cursor } => client
                .list_join_tokens(ListOptions { cursor, limit })
                .untyped()
                .untyped(),
            Self::Revoke { id, version } => client.revoke_join_token(id, version).untyped(),
            Self::Create {
                id,
                name,
                ttl_seconds,
                roles_file,
                endpoint,
            } => {
                // The joining node checks the authorities; the SDK checks the
                // endpoints and the size before it composes the string.
                let material = api.send(client.get_join_material()).await?;
                let mut material: JoinMaterial =
                    serde_json::from_value(material).map_err(|_| Failure::Network)?;
                if !endpoint.is_empty() {
                    material.endpoints = endpoint;
                }
                let token = super::token(CredentialKind::Join)?;
                let join_string =
                    compose_join_string(material, token.expose()).map_err(|error| {
                        local(match error {
                            JoinStringError::InvalidMaterial => "invalid join string",
                            JoinStringError::TooLarge => "join string exceeds the size limit",
                        })
                    })?;
                let roles = roles_file.as_deref().map(roles).transpose()?;
                let id = id.unwrap_or_else(Uuid::new_v4);
                let mut body = json!({"token": token.expose(), "name": name, "roles": roles});
                if let Some(ttl_seconds) = ttl_seconds {
                    body["ttlSeconds"] = json!(ttl_seconds);
                }
                let metadata = api
                    .send(client.create_join_token(id, Body::raw(body)))
                    .await?;
                return Ok(json!({"joinToken": metadata, "joinString": join_string.expose()}));
            }
        };
        api.send(call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::fake_api;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    const NODE: Uuid = Uuid::from_u128(1);
    const BOOT: Uuid = Uuid::from_u128(2);

    fn receipt(outcome: &str) -> FakeResponse {
        FakeResponse::new(200, json!({"outcome": outcome, "message": "As it went."}))
    }

    #[tokio::test]
    async fn a_restart_names_the_start_that_was_seen_and_fails_unless_accepted() {
        for (outcome, exit) in [
            ("accepted", None),
            ("changed", Some(5)),
            ("busy", Some(5)),
            ("undelivered", Some(7)),
            // Whoever retries this must know that it may have happened.
            ("unknown", Some(8)),
        ] {
            let fake = FakeApi::new();
            let directory = tempfile::tempdir().unwrap();
            let api = fake_api(&fake, directory.path());
            fake.reply(
                "getNodeSystem",
                FakeResponse::new(
                    200,
                    json!({"nodeId": NODE, "now": 1, "state": "current", "system": {"bootId": BOOT}}),
                ),
            );
            fake.reply("restartNode", receipt(outcome));
            let restart = Node::Restart(Machine {
                node_id: NODE,
                boot_id: None,
            });
            let result = restart.run(&api).await;
            assert_eq!(result.err().map(|failure| failure.exit_code()), exit);
            assert_eq!(fake.requests()[1].body, json!({"bootId": BOOT}));
        }
    }

    #[tokio::test]
    async fn a_repeated_restart_names_the_start_of_the_first_one() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&fake, directory.path());
        let restart = |boot_id| {
            Node::Restart(Machine {
                node_id: NODE,
                boot_id,
            })
        };
        // Control does not answer, the machine does not, or the connection ends.
        let mut id = Uuid::nil();
        for silent in [
            Some(FakeResponse::problem(503, "unavailable").header("retry-after", "60")),
            Some(receipt("unknown")),
            None,
        ] {
            match silent {
                Some(answer) => fake.reply("restartNode", answer),
                None => fake.disconnect("restartNode"),
            }
            let failure = restart(Some(BOOT)).run(&api).await.unwrap_err();
            assert_eq!(failure.exit_code(), 8);
            id = fake.requests().pop().unwrap().operation_id.unwrap();
            assert_eq!(failure.json()["code"], "outcome_unknown");
            assert_eq!(failure.json()["bootId"], json!(BOOT));
            assert!(
                failure
                    .to_string()
                    .contains(&format!("--operation-id {id} --boot-id {BOOT}"))
            );
        }

        // By now the machine may have restarted. Without the start that was
        // named first, this would restart it again.
        api.operation_id = Some(id);
        let before = fake.requests().len();
        assert_eq!(restart(None).run(&api).await.unwrap_err().exit_code(), 2);
        assert_eq!(fake.requests().len(), before);
        fake.reply("restartNode", receipt("changed"));
        assert!(restart(Some(BOOT)).run(&api).await.is_err());
        let last = fake.requests().pop().unwrap();
        assert_eq!(last.body, json!({"bootId": BOOT}));
        assert_eq!(last.operation_id, Some(id));
    }

    #[tokio::test]
    async fn update_settings_and_the_way_back_send_only_what_was_chosen() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            node: Node,
        }
        let parse = |line: &str| {
            <Line as clap::Parser>::try_parse_from(line.split(' ')).map(|line| line.node)
        };
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let machine = format!("{NODE} --boot-id {BOOT}");
        for (options, operation, body) in [
            (
                "update-settings --track none",
                "setNodeUpdateSettings",
                json!({"bootId": BOOT, "track": "none"}),
            ),
            (
                "update-settings --track stable --install night --hours 22-04 --take-older",
                "setNodeUpdateSettings",
                json!({
                    "bootId": BOOT, "track": "stable", "install": "night",
                    "nightHours": {"from": 22, "to": 4}, "takeOlder": true,
                }),
            ),
            (
                "go-back --version 6",
                "goBackNodeSystem",
                json!({"bootId": BOOT, "version": "6"}),
            ),
        ] {
            fake.reply(operation, receipt("accepted"));
            let node = parse(&format!("node {options} {machine}")).ok().unwrap();
            node.run(&api).await.unwrap();
            assert_eq!(fake.requests().pop().unwrap().body, body);
        }
        for wrong in [
            "update-settings",
            "update-settings --track weekly",
            "update-settings --track dev --install night --hours 5-5",
            "update-settings --track dev --install night --hours 2-24",
            "update-settings --track dev --install night --hours 2",
            "go-back",
        ] {
            assert!(
                parse(&format!("node {wrong} {machine}")).is_err(),
                "{wrong}"
            );
        }
        let before = fake.requests().len();
        for wrong in [
            "--track dev --hours 22-04",
            "--track dev --install approval --hours 22-04",
            "--track none --install night",
            "--track none --take-older",
        ] {
            let node = parse(&format!("node update-settings {wrong} {machine}"));
            let failure = node.ok().unwrap().run(&api).await.unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{wrong}");
        }
        assert_eq!(fake.requests().len(), before);
    }

    #[tokio::test]
    async fn runtimes_are_shown_with_the_reason_and_chosen_as_a_whole() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(subcommand)]
            node: Node,
        }
        let parse = |line: &str| {
            <Line as clap::Parser>::try_parse_from(line.split(' ')).map(|line| line.node)
        };
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let show = || Node::Runtimes { node_id: NODE };
        let report = |system: Value| {
            let report = json!({"nodeId": NODE, "now": 1, "state": "current", "system": system});
            FakeResponse::new(200, report)
        };
        fake.reply(
            "getNodeSystem",
            report(json!({"bootId": BOOT, "runtimes": [
                {"id": "containers", "title": "Containers", "state": "failed", "chosen": true, "reason": "Its check failed."},
                {"id": "vms", "title": "Virtual machines", "state": "available", "chosen": false, "unavailable": "It needs hardware virtualization."},
            ]})),
        );
        let shown = show().run(&api).await.unwrap();
        let table = show().listing().unwrap();
        let cells = |item: &Value| -> Vec<String> {
            table
                .columns
                .iter()
                .map(|(_, cell)| cell(item).text().to_owned())
                .collect()
        };
        assert_eq!(
            cells(&shown["items"][0]),
            [
                "containers",
                "Containers",
                "failed",
                "yes",
                "Its check failed."
            ]
        );
        assert_eq!(
            cells(&shown["items"][1]),
            [
                "vms",
                "Virtual machines",
                "not available",
                "no",
                "It needs hardware virtualization."
            ]
        );
        let waits = json!({"state": "chosen", "chosen": true});
        assert_eq!(cells(&waits)[2], "starts with the next restart");
        let new = json!({"state": "available", "chosen": true});
        assert_eq!(cells(&new)[2], "not downloaded yet");
        let both = json!({"reason": "Its check failed.", "unavailable": "It needs more."});
        assert_eq!(cells(&both)[4], "It needs more. Its check failed.");
        // An older system has none, which is not the same as an empty list.
        fake.reply("getNodeSystem", report(json!({"bootId": BOOT})));
        assert_eq!(show().run(&api).await.unwrap_err().exit_code(), 2);

        let machine = format!("{NODE} --boot-id {BOOT}");
        for (options, chosen) in [
            (
                "--runtime containers --runtime vms",
                json!(["containers", "vms"]),
            ),
            ("--none", json!([])),
        ] {
            let seen = json!([{"id": "vms", "chosen": true}, {"id": "gpu", "chosen": false}]);
            fake.reply("getNodeSystem", report(json!({"runtimes": seen})));
            fake.reply("setNodeRuntimes", receipt("accepted"));
            let node = parse(&format!("node choose-runtimes {options} {machine}"));
            let said = node.ok().unwrap().run(&api).await.unwrap();
            assert!(said["message"].as_str().unwrap().contains("next start"));
            let body = json!({"bootId": BOOT, "replaces": ["vms"], "runtimes": chosen});
            assert_eq!(fake.requests().pop().unwrap().body, body);
        }
        // One report says both what is chosen and which start it is for.
        fake.reply(
            "getNodeSystem",
            report(json!({"bootId": BOOT, "runtimes": []})),
        );
        fake.reply("setNodeRuntimes", receipt("accepted"));
        let node = parse(&format!("node choose-runtimes --none {NODE}"));
        node.ok().unwrap().run(&api).await.unwrap();
        let body = json!({"bootId": BOOT, "replaces": [], "runtimes": []});
        assert_eq!(fake.requests().pop().unwrap().body, body);
        // What nobody can compare is not sent.
        let old =
            json!({"nodeId": NODE, "now": 1, "state": "outdated", "system": {"runtimes": []}});
        for unknown in [report(json!({"bootId": BOOT})), FakeResponse::new(200, old)] {
            fake.reply("getNodeSystem", unknown);
            let node = parse(&format!("node choose-runtimes --none {machine}"));
            assert!(node.ok().unwrap().run(&api).await.is_err());
            assert_eq!(fake.requests().pop().unwrap().operation, "getNodeSystem");
        }
        // A repeat does not undo what somebody chose since the first request.
        let mut again = fake_api(&fake, directory.path());
        again.operation_id = Some(BOOT);
        for (now, done) in [("vms", true), ("gpu", false)] {
            let seen = json!([{"id": now, "chosen": true}]);
            fake.reply("getNodeSystem", report(json!({"runtimes": seen})));
            let last = if done {
                fake.reply("setNodeRuntimes", receipt("accepted"));
                "setNodeRuntimes"
            } else {
                "getNodeSystem"
            };
            let node = parse(&format!("node choose-runtimes --runtime vms {machine}"));
            assert_eq!(node.ok().unwrap().run(&again).await.is_ok(), done);
            assert_eq!(fake.requests().pop().unwrap().operation, last);
        }
        // After a restart the machine no longer knows the first request.
        fake.reply(
            "getNodeSystem",
            report(json!({"bootId": BOOT, "runtimes": [{"id": "vms", "chosen": true}]})),
        );
        let node = parse(&format!("node choose-runtimes --runtime vms {NODE}"));
        assert!(node.ok().unwrap().run(&again).await.is_err());
        assert_eq!(fake.requests().pop().unwrap().operation, "getNodeSystem");
        for outcome in ["in_use", "unsuitable"] {
            fake.reply("setNodeRuntimes", receipt(outcome));
            fake.reply("getNodeSystem", report(json!({"runtimes": []})));
            let node = parse(&format!("node choose-runtimes --none {machine}"));
            let failure = node.ok().unwrap().run(&api).await.unwrap_err();
            assert_eq!(failure.exit_code(), 5);
        }
        for wrong in ["", " --none --runtime containers"] {
            assert!(parse(&format!("node choose-runtimes {machine}{wrong}")).is_err());
        }
    }

    #[tokio::test]
    async fn a_service_restart_names_the_start_that_was_seen() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&fake, directory.path());
        let restart = |service: &str, start_id: Option<&str>| Node::RestartService {
            node_id: NODE,
            service: service.into(),
            start_id: start_id.map(Into::into),
        };
        let services = json!({
            "nodeId": NODE, "outcome": "answered",
            "services": [{"name": "a.service", "startId": "aa"}, {"name": "b.service"}],
        });
        for (service, body) in [
            (
                "a.service",
                json!({"service": "a.service", "startId": "aa"}),
            ),
            ("b.service", json!({"service": "b.service"})),
        ] {
            fake.reply("listNodeServices", FakeResponse::new(200, services.clone()));
            fake.reply("restartNodeService", receipt("accepted"));
            restart(service, None).run(&api).await.unwrap();
            assert_eq!(fake.requests().pop().unwrap().body, body);
        }
        fake.reply("listNodeServices", FakeResponse::new(200, services));
        assert!(restart("c.service", None).run(&api).await.is_err());

        api.operation_id = Some(BOOT);
        let before = fake.requests().len();
        assert!(restart("a.service", None).run(&api).await.is_err());
        assert_eq!(fake.requests().len(), before);
        fake.reply("restartNodeService", receipt("changed"));
        let failure = restart("a.service", Some("aa")).run(&api).await;
        assert_eq!(failure.unwrap_err().exit_code(), 5);
    }

    #[tokio::test]
    async fn an_unsure_service_restart_says_how_to_repeat_it() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&fake, directory.path());
        let restart = |service: &str, start_id: Option<&str>| Node::RestartService {
            node_id: NODE,
            service: service.into(),
            start_id: start_id.map(Into::into),
        };
        // Control does not answer, the machine does not, or the connection ends.
        for silent in [
            Some(FakeResponse::problem(503, "unavailable").header("retry-after", "60")),
            Some(receipt("unknown")),
            None,
        ] {
            for (service, start) in [("a.service", Some("aa")), ("b.service", None)] {
                let services = json!({
                    "nodeId": NODE, "outcome": "answered",
                    "services": [{"name": "a.service", "startId": "aa"}, {"name": "b.service"}],
                });
                fake.reply("listNodeServices", FakeResponse::new(200, services));
                match silent.clone() {
                    Some(answer) => fake.reply("restartNodeService", answer),
                    None => fake.disconnect("restartNodeService"),
                }
                api.operation_id = None;
                let failure = restart(service, None).run(&api).await.unwrap_err();
                let sent = fake.requests().pop().unwrap();
                let id = sent.operation_id.unwrap();
                assert_eq!(failure.exit_code(), 8);
                assert_eq!(failure.json()["code"], "outcome_unknown");
                assert_eq!(failure.json()["startId"], json!(start));
                let start = start.unwrap_or("none");
                let options = format!("--operation-id {id} --start-id {start}:");
                assert!(failure.to_string().contains(&options), "{failure}");

                // What it says to do sends the same request, and looks up nothing.
                let before = fake.requests().len();
                fake.reply("restartNodeService", receipt("changed"));
                api.operation_id = Some(id);
                let again = restart(service, Some(start)).run(&api).await;
                assert_eq!(again.unwrap_err().exit_code(), 5);
                assert_eq!(fake.requests().len(), before + 1);
                let last = fake.requests().pop().unwrap();
                assert_eq!((last.body, last.operation_id), (sent.body, Some(id)));
            }
        }
    }

    #[tokio::test]
    async fn a_machine_that_is_off_was_asked_nothing() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = port.local_addr().unwrap();
        drop(port);
        let keys = canaveral_sdk::MachineKeys {
            machine: [1; 32],
            operator: [2; 32].into(),
        };
        let api = super::super::direct::open_with(keys, address, None).unwrap();
        let restart = Node::Restart(Machine {
            node_id: NODE,
            boot_id: Some(BOOT),
        });
        let failure = restart.run(&api).await.unwrap_err();
        assert_eq!(failure.exit_code(), 7);
        assert_eq!(failure.json()["code"], "network_error");
    }

    #[tokio::test]
    async fn a_report_holds_what_could_be_read_and_replaces_no_file() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&fake, directory.path());
        let file = directory.path().join("report.json");
        let answers = |fake: &FakeApi| {
            fake.reply("getNode", FakeResponse::new(200, json!({"id": NODE})));
            fake.reply(
                "getNodeSystem",
                FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
            );
            fake.reply(
                "listNodeServices",
                FakeResponse::new(200, json!({"outcome": "answered", "services": []})),
            );
            fake.reply("getNodeHardware", receipt("undelivered"));
            fake.reply("getNodeNetwork", receipt("unsupported"));
            fake.reply(
                "readNodeLog",
                FakeResponse::new(200, json!({"outcome": "answered", "lines": []})),
            );
        };
        let report = || Node::Report {
            node_id: NODE,
            output_file: file.clone(),
        };
        answers(&fake);
        report().run(&api).await.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let read: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(read["node"]["id"], json!(NODE));
        assert!(read["system"]["problem"].is_object());
        assert_eq!(read["hardware"]["outcome"], "undelivered");
        assert_eq!(read["network"]["outcome"], "unsupported");
        assert_eq!(read["log"]["lines"], json!([]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let before = fake.requests().len();
        assert_eq!(report().run(&api).await.unwrap_err().exit_code(), 2);
        assert_eq!(fake.requests().len(), before);

        // A report about no machine is none.
        std::fs::remove_file(&file).unwrap();
        fake.reply("getNode", FakeResponse::problem(404, "not_found"));
        assert_eq!(report().run(&api).await.unwrap_err().exit_code(), 4);
        assert!(!file.exists());

        // The machine itself does not know its node in the cluster.
        api.direct = true;
        answers(&fake);
        let before = fake.requests().len();
        report().run(&api).await.unwrap();
        assert_eq!(fake.requests().len(), before + 5);
        let read: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(read["node"].is_null() && read["system"]["problem"].is_object());
        assert_eq!(read["network"]["outcome"], "unsupported");
        std::fs::remove_file(&file).unwrap();
        fake.disconnect("getNodeSystem");
        assert!(report().run(&api).await.is_err());
        assert!(!file.exists());
    }

    #[derive(clap::Parser)]
    struct NetworkLine {
        #[command(subcommand)]
        node: Node,
    }

    fn network_settings(options: &str) -> Option<Node> {
        let line = format!("node network-settings {NODE} --boot-id {BOOT} {options}");
        <NetworkLine as clap::Parser>::try_parse_from(line.split_whitespace())
            .map(|line| line.node)
            .ok()
    }

    fn change(id: Uuid, state: &str) -> FakeResponse {
        let change = json!({"id": id, "state": state, "message": "As it went."});
        FakeResponse::new(
            200,
            json!({"nodeId": NODE, "outcome": "answered", "network": {"change": change}}),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn new_network_settings_stay_only_after_an_answer_over_them() {
        let id = Uuid::from_u128(7);
        let chosen =
            "--port end0 --address 192.0.2.5/24 --router 192.0.2.1 --name-server 192.0.2.1";
        let gone = || FakeResponse::problem(503, "unavailable").header("retry-after", "60");
        for (looks, exit, lost_keeps) in [
            (
                vec![gone(), change(id, "trying"), change(id, "waiting")],
                None,
                vec![false],
            ),
            (
                vec![change(id, "trying"), change(id, "undone")],
                Some(5),
                vec![],
            ),
            // It restarted, or somebody else was faster.
            (vec![change(BOOT, "kept")], Some(5), vec![]),
            // A lost answer does not matter, because it looks again.
            (
                vec![change(id, "waiting"), change(id, "waiting")],
                None,
                vec![true, false],
            ),
            (
                vec![change(id, "waiting"), change(id, "kept")],
                None,
                vec![true],
            ),
            (vec![gone(); 110], Some(7), vec![]),
        ] {
            let fake = FakeApi::new();
            let directory = tempfile::tempdir().unwrap();
            let mut api = fake_api(&fake, directory.path());
            api.operation_id = Some(id);
            let networks = json!([{"name": "end0", "hardwareAddress": "52:54:00:12:34:56"}]);
            fake.reply(
                "getNodeHardware",
                FakeResponse::new(
                    200,
                    json!({"outcome": "answered", "hardware": {"networks": networks}}),
                ),
            );
            fake.reply("setNodeNetwork", receipt("accepted"));
            for look in looks {
                fake.reply("getNodeNetwork", look);
            }
            for &lost in &lost_keeps {
                fake.reply(
                    "keepNodeNetwork",
                    if lost { gone() } else { receipt("accepted") },
                );
            }
            let result = network_settings(chosen).unwrap().run(&api).await;
            if let Ok(reply) = &result {
                assert_eq!(reply["network"]["change"]["state"], "kept");
            }
            assert_eq!(result.err().map(|failure| failure.exit_code()), exit);
            let bodies: Vec<_> = fake.requests().into_iter().map(|sent| sent.body).collect();
            assert!(bodies.contains(&json!({"bootId": BOOT, "settings": {
                "port": "52:54:00:12:34:56", "address": "192.0.2.5/24", "router": "192.0.2.1",
                "nameServers": ["192.0.2.1"],
            }})));
            let kept = bodies
                .iter()
                .filter(|body| **body == json!({"changeId": id}));
            assert_eq!(kept.count(), lost_keeps.len());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_that_moved_is_asked_at_its_new_address() {
        let id = Uuid::from_u128(7);
        let (old, new) = (FakeApi::new(), FakeApi::new());
        let directory = tempfile::tempdir().unwrap();
        let mut api = fake_api(&old, directory.path());
        api.operation_id = Some(id);
        let moved = fake_api(&new, directory.path());
        old.reply("setNodeNetwork", receipt("accepted"));
        old.disconnect("getNodeNetwork");
        for look in ["trying", "waiting"] {
            new.reply("getNodeNetwork", change(id, look));
        }
        new.reply("keepNodeNetwork", receipt("accepted"));
        let chosen = "--port 52:54:00:12:34:56 --address 192.0.2.5/24 --router 192.0.2.1 --name-server 192.0.2.1";
        let settings = network_settings(chosen).unwrap();
        let reply = settings.run_over(&api, Some(&moved)).await;
        assert_eq!(reply.ok().unwrap()["network"]["change"]["state"], "kept");
        assert_eq!(new.requests().len(), 3);
        assert_eq!(old.requests().len(), 2);
    }

    #[test]
    fn the_way_to_a_new_address_names_the_machine_and_never_its_node() {
        let change = Uuid::from_u128(7);
        let known = elsewhere(Some(NODE), change);
        assert!(known.ends_with(&format!("network-keep {NODE} --change-id {change}")));
        let cluster = elsewhere(None, change);
        assert!(cluster.contains(&format!("network-keep MACHINE-ID --change-id {change}")));
        assert!(cluster.ends_with("not the id of the node."));
    }

    #[tokio::test]
    async fn network_settings_that_cannot_be_meant_are_not_sent() {
        for wrong in [
            "",
            "--automatic --port end0",
            "--automatic --name-server 192.0.2.1",
            "--port end0 --router 192.0.2.1",
            "--port end0 --address 192.0.2.5",
            "--port end0 --address 192.0.2.5/33",
        ] {
            assert!(network_settings(wrong).is_none(), "{wrong}");
        }
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let blind = "--port end0 --address 192.0.2.5/24 --router 192.0.2.1";
        let failure = network_settings(blind).unwrap().run(&api).await;
        assert_eq!(failure.unwrap_err().exit_code(), 2);
        assert!(fake.requests().is_empty());

        fake.reply("setNodeNetwork", receipt("busy"));
        let failure = network_settings("--automatic").unwrap().run(&api).await;
        assert_eq!(failure.unwrap_err().exit_code(), 5);
        assert_eq!(fake.requests().pop().unwrap().body, json!({"bootId": BOOT}));
    }

    #[tokio::test]
    async fn a_machine_without_a_current_report_is_not_restarted_by_guess() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        fake.reply(
            "getNodeSystem",
            FakeResponse::new(
                200,
                json!({"nodeId": NODE, "now": 99, "state": "outdated", "system": {"bootId": BOOT}}),
            ),
        );
        let machine = |boot_id| Machine {
            node_id: NODE,
            boot_id,
        };
        assert!(Node::Restart(machine(None)).run(&api).await.is_err());
        assert_eq!(fake.requests().len(), 1);

        fake.reply("updateNodeSystem", receipt("accepted"));
        let named = Node::UpdateSystem(machine(Some(BOOT)));
        assert_eq!(named.run(&api).await.unwrap()["outcome"], "accepted");
        assert_eq!(fake.requests().len(), 2);
    }
}
