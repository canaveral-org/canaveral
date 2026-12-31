use super::{
    Api, Failure, completion,
    reference::{self, Reference},
    render::{self, Cell, Listing, Tone},
    resources::Page,
    wait::{Goal, Wait, lost_sight},
};
use canaveral_sdk::{
    Body, Call, CanaveralClient, GetServiceOptions, GetServiceOutput, ListOptions, WatchKind,
    WatchScope,
    types::{
        PermanentManager, PermanentManagerDirect, PermanentManagerStack, PlacementBlockReason,
        RemotePlacementStep, RouteResource, RouteSpec, ServiceResource, ServiceSpec, VmResource,
        VmSpec, VolumeResource,
    },
};
use clap::{Subcommand, ValueEnum};
use futures_util::{StreamExt, stream};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum Kind {
    Vm,
    Service,
    Route,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Vm => "vm",
            Self::Service => "service",
            Self::Route => "route",
        }
    }

    /// What the CLI calls one in a message.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Vm => "VM",
            Self::Service | Self::Route => self.name(),
        }
    }
}

/// Each kind of resource has operations of its own.
macro_rules! of_kind {
    ($kind:expr, $client:expr, $vm:ident, $service:ident, $route:ident, $arguments:tt) => {
        match $kind {
            Kind::Vm => $client.$vm $arguments.untyped(),
            Kind::Service => $client.$service $arguments.untyped(),
            Kind::Route => $client.$route $arguments.untyped(),
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub(super) enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// Create one from an image or a spec file.
    #[command(
        after_help = "Example:\n  canaveral service create --image nginx:1.29 --port 80 --wait"
    )]
    Create {
        /// ID for it, a UUID. Leave it out to get a new one.
        #[arg(value_parser = new_id)]
        id: Option<Uuid>,
        #[arg(long, required_unless_present = "image")]
        spec: Option<PathBuf>,
        #[command(flatten)]
        image: super::service_image::Options,
        #[command(flatten)]
        wait: Wait,
    },
    /// List them with their state.
    List(Page),
    /// Show everything about one.
    Show {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
    },
    /// The last output as the node holds it, without lines or times. Only
    /// `permanent` has it: `service logs` reads more.
    #[command(skip)]
    Logs { id: Reference },
    /// Change one. The file holds only the parts of the spec to change.
    #[command(after_help = "Example:\n  canaveral service edit web --spec change.json --wait")]
    Edit {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        /// Refuse if it changed since this version.
        #[arg(long)]
        version: Option<u64>,
        #[arg(long)]
        spec: PathBuf,
        #[command(flatten)]
        wait: Wait,
    },
    /// Delete one.
    #[command(after_help = "Example:\n  canaveral service delete web --wait")]
    Delete {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        /// Refuse if it changed since this version.
        #[arg(long)]
        version: Option<u64>,
        #[command(flatten)]
        wait: Wait,
    },
    Adopt {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        stack: Uuid,
    },
    Release {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        #[arg(long)]
        version: u64,
    },
    /// Stop every copy of a service. Its settings and volumes stay.
    Stop {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        /// Refuse if the service changed since this version.
        #[arg(long)]
        version: Option<u64>,
        #[command(flatten)]
        wait: Wait,
    },
    /// Start a stopped service again with the settings it has.
    Start {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        /// Refuse if the service changed since this version.
        #[arg(long)]
        version: Option<u64>,
        #[command(flatten)]
        wait: Wait,
    },
    /// Show the earlier settings that a service can go back to.
    Versions {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
    },
    /// Give a service the settings and images it had before. The number of
    /// copies stays, and so does the data in its volumes.
    Rollback {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        #[command(flatten)]
        options: super::rollback::Options,
    },
    /// Replace every copy of a service. It does not answer for a moment.
    Restart {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
    },
    /// Give a service internet access, or take it away. Its copies are replaced.
    ///
    /// Turning it on stops the running copies. New ones wait until a node has a
    /// verified internet connection. A copy that already runs stays when its
    /// node loses that connection.
    InternetAccess {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
        access: Switch,
        /// Refuse if the service changed since this version.
        #[arg(long)]
        version: Option<u64>,
        #[command(flatten)]
        wait: Wait,
    },
    /// Read the next matching watch event or checkpoint.
    Watch {
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
}

/// The commands of `permanent`.
#[derive(Subcommand)]
pub(super) enum Stored {
    #[command(flatten)]
    Common(Box<Command>),
    /// Read the current container tails for a service.
    Logs {
        /// Name in this project, or ID.
        #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
        id: Reference,
    },
}

impl From<Stored> for Command {
    fn from(command: Stored) -> Self {
        match command {
            Stored::Common(command) => *command,
            Stored::Logs { id } => Self::Logs { id },
        }
    }
}

fn new_id(text: &str) -> Result<Uuid, &'static str> {
    text.parse().map_err(
        |_| "an ID is a UUID. Leave it out to get a new one, and give the name with --name",
    )
}

pub(super) fn list_call(
    kind: Kind,
    client: &CanaveralClient,
    org: Uuid,
    project: Uuid,
    options: ListOptions,
) -> Call {
    of_kind!(
        kind,
        client,
        list_vms,
        list_services,
        list_routes,
        (org, project, options)
    )
}

pub(super) static SERVICES: Listing = Listing {
    columns: &[
        ("NAME", |service| Cell::of(&service["spec"]["name"])),
        ("READY", |service| {
            let (ready, wanted) = copies(service);
            let tone = match ready {
                _ if wanted == 0 => Tone::Plain,
                _ if ready == wanted => Tone::Good,
                0 => Tone::Bad,
                _ => Tone::Waiting,
            };
            Cell::toned(format!("{ready}/{wanted}"), tone)
        }),
        ("STATUS", status),
        ("VERSION", |service| Cell::of(&service["version"])),
        ("ID", |service| Cell::of(&service["id"])),
    ],
    empty: "No services in this project.",
};

static VMS: Listing = Listing {
    columns: &[
        ("NAME", |vm| Cell::of(&vm["spec"]["name"])),
        ("STATUS", status),
        ("VERSION", |vm| Cell::of(&vm["version"])),
        ("ID", |vm| Cell::of(&vm["id"])),
    ],
    empty: "No VMs in this project.",
};

static ROUTES: Listing = Listing {
    columns: &[
        ("NAME", |route| Cell::of(&route["spec"]["name"])),
        ("LISTENS ON", |route| {
            let listener = &route["spec"]["workload"]["config"]["listener"];
            Cell::new(match listener["hostname"].as_str() {
                Some(name) => format!("https://{name}"),
                None => format!("{} {}", render::words(&listener["kind"]), listener["port"]),
            })
        }),
        ("STATUS", |route| {
            let ingress = &route["ingressRoutes"][0];
            match ingress["state"].as_str() {
                Some("serving") => Cell::toned("serving", Tone::Good),
                Some(_) => Cell::toned(render::words(&ingress["reason"]), Tone::Waiting),
                None => status(route),
            }
        }),
        ("VERSION", |route| Cell::of(&route["version"])),
        ("ID", |route| Cell::of(&route["id"])),
    ],
    empty: "No routes in this project.",
};

/// The state of each copy that the resource still wants and that its current
/// version reported. A copy whose node no longer confirms it is uncertain,
/// although its last report may say that it was ready.
fn reported(resource: &Value) -> BTreeMap<u64, &str> {
    let order = |report: &Value| {
        let number = |field: &str| report[field].as_u64().unwrap_or(0);
        (number("generation"), number("permitId"), number("sequence"))
    };
    let mut newest = BTreeMap::<u64, &Value>::new();
    for report in resource["observed"].as_array().into_iter().flatten() {
        let Some(copy) = report["replica"].as_u64() else {
            continue;
        };
        let seen = newest.entry(copy).or_insert(report);
        if order(report) > order(seen) {
            *seen = report;
        }
    }
    let wanted = wanted(resource);
    newest
        .into_iter()
        .filter(|(copy, report)| *copy < wanted && report["generation"] == resource["generation"])
        .filter_map(|(copy, report)| {
            if lost(resource, copy, report["permitId"].as_u64().unwrap_or(0)) {
                return Some((copy, "uncertain"));
            }
            Some((copy, report["state"].as_str()?))
        })
        .collect()
}

/// Whether control lost track of this run of a copy. The API names the run
/// only in the message of the condition: "Replica 1, permit 7".
fn lost(resource: &Value, copy: u64, permit: u64) -> bool {
    let conditions = resource["conditions"].as_array().into_iter().flatten();
    conditions
        .filter(|condition| condition["type"] == "host_uncertain")
        .filter(|condition| {
            condition["reason"].as_str().is_some_and(|reason| {
                reason.starts_with("execution_") || reason == "exit_evidence_missing"
            })
        })
        .filter_map(|condition| {
            let message = condition["message"].as_str()?.strip_prefix("Replica ")?;
            let (of, rest) = message.split_once(", permit ")?;
            let run: u64 = rest.split(' ').next()?.parse().ok()?;
            Some((of.parse::<u64>().ok()?, run))
        })
        .any(|(of, run)| of == copy && permit <= run)
}

/// None while the resource is stopped on request.
fn wanted(resource: &Value) -> u64 {
    if stopped(resource) {
        return 0;
    }
    resource["spec"]["workload"]["config"]["replicas"]
        .as_u64()
        .unwrap_or(1)
}

fn stopped(resource: &Value) -> bool {
    resource["spec"]["workload"]["config"]["stopped"] == true
}

/// How many copies of a service are ready, and how many it wants.
pub(super) fn copies(service: &Value) -> (u64, u64) {
    let ready = reported(service)
        .values()
        .filter(|state| **state == "ready")
        .count();
    (ready as u64, wanted(service))
}

pub(super) fn ready_cell() -> Cell {
    Cell::toned("ready", Tone::Good)
}

/// What a resource does now, or why it does not run yet.
pub(super) fn status(resource: &Value) -> Cell {
    if resource["state"] == "deleting" {
        return Cell::toned("deleting", Tone::Waiting);
    }
    if resource[UNREAD] == true {
        return Cell::toned("could not be read", Tone::Waiting);
    }
    let conditions = resource["conditions"].as_array();
    if stopped(resource) {
        let has = |kind: &str| {
            let mut conditions = conditions.into_iter().flatten();
            conditions.any(|condition| condition["type"] == kind)
        };
        return match (has("stopped"), has("host_uncertain")) {
            (true, _) => Cell::new("stopped"),
            (false, true) => Cell::toned("stopping: its node is out of contact", Tone::Bad),
            (false, false) => Cell::toned("stopping", Tone::Waiting),
        };
    }
    let blocked = conditions
        .into_iter()
        .flatten()
        .find(|condition| condition["type"] == "placement_blocked");
    if let Some(blocked) = blocked {
        let reason = blocked["reason"].as_str().unwrap_or("unknown");
        let why = if reason == "ordinary_renewal_disabled" {
            blocked["message"]
                .as_str()
                .map(render::safe)
                .unwrap_or_else(|| why_blocked(reason))
        } else {
            why_blocked(reason)
        };
        return Cell::toned(format!("waits: {why}"), Tone::Bad);
    }
    if let Some(condition) = conditions.and_then(|conditions| conditions.first()) {
        if condition["type"] == "renewal_unavailable" {
            let why = condition["message"]
                .as_str()
                .map(render::safe)
                .unwrap_or_else(|| why_blocked("ordinary_renewal_disabled"));
            return Cell::toned(why, Tone::Bad);
        }
        return Cell::toned(render::words(&condition["type"]), Tone::Waiting);
    }
    let reported = reported(resource);
    let state = ["uncertain", "stopped", "not_ready", "starting"]
        .into_iter()
        .find(|state| reported.values().any(|reported| reported == state));
    match state {
        Some(state @ ("uncertain" | "stopped")) => {
            Cell::toned(render::words(&json!(state)), Tone::Bad)
        }
        Some(state) => Cell::toned(render::words(&json!(state)), Tone::Waiting),
        None if (reported.len() as u64) < wanted(resource) => {
            Cell::toned("not reported yet", Tone::Waiting)
        }
        None => ready_cell(),
    }
}

/// Why the installation cannot place a workload, in the words of the Console.
fn why_blocked(reason: &str) -> String {
    use PlacementBlockReason::*;
    let text = match PlacementBlockReason::from(reason) {
        NoEligibleHost => "no node can take it",
        TenancyNotDedicated => "it needs a node of its own, and none is dedicated",
        PlatformUnsupported => "no node runs its platform",
        RoleMissing => "no node has the host role it needs",
        HostOutdated => "the node runs an earlier version that cannot run it",
        HostJoining => "the node is still joining",
        HostRemoved => "the node was removed",
        HostFenced => "the node is fenced",
        HostDraining => "the node is draining",
        HostNotEnrolled => "the node is not enrolled",
        MeshAdmissionMissing => "the node is not admitted to the mesh",
        InternetAccessUnavailable => {
            "it asks for internet access, and no node has a verified internet connection now"
        }
        ProjectNetworkPoolExhausted => "the project's network addresses are used up",
        ProjectHostSlicesExhausted => "the project's network slices on nodes are used up",
        ProjectHostAddressesExhausted => "the project's addresses on the node are used up",
        HostProjectNetworkLimit => "the node holds as many project networks as it may",
        ProjectNetworkCleanupPending => {
            "the project's network on the node is still being cleaned up"
        }
        VolumeHostMismatch => "its volumes are on another node",
        CapacityHeld => "the capacity it needs is held",
        ArchitectureMismatch => "no node has its architecture",
        ExecutorCapacity => "all container executor places are in use",
        InsufficientBudget => "no node has enough of its budget free",
        ImageSourceNotAllowed => "its image source is not allowed",
        ImagesUnresolved => "its images are not resolved yet",
        VolumeUnavailable => "a volume it needs is unavailable",
        ModelNotReady => "no node has its AI model yet",
        OrdinaryRenewalDisabled => "ordinary renewal is disabled on the control leader",
        OrdinaryRenewalWaitingForVoters => {
            "waiting for enough control voters to enable ordinary renewal"
        }
        OrdinaryRenewalRequiresReplication => "ordinary renewal requires replicated control",
        Unknown(other) => return other.replace('_', " "),
    };
    text.into()
}

pub(super) fn read_spec(path: &Path) -> Result<Value, Failure> {
    use std::io::Read;
    let file =
        std::fs::File::open(path).map_err(|_| crate::local("could not read resource spec"))?;
    let mut buffer = Vec::new();
    file.take(16 * 1024 + 1)
        .read_to_end(&mut buffer)
        .map_err(|_| crate::local("could not read resource spec"))?;
    if buffer.len() > 16 * 1024 {
        return Err(crate::local("resource spec exceeds 16 KiB"));
    }
    serde_json::from_slice(&buffer).map_err(|_| crate::local("invalid resource spec"))
}

impl Command {
    pub(super) fn listing(&self, kind: Kind) -> Option<&'static Listing> {
        matches!(self, Self::List(_)).then_some(match kind {
            Kind::Vm => &VMS,
            Kind::Service => &SERVICES,
            Kind::Route => &ROUTES,
        })
    }

    pub(super) async fn run(
        mut self,
        api: &Api,
        org: Uuid,
        project: Uuid,
        kind: Kind,
    ) -> Result<Value, Failure> {
        let named = match &mut self {
            Self::Edit { id, .. }
            | Self::Delete { id, .. }
            | Self::Adopt { id, .. }
            | Self::Release { id, .. } => id.pin(api, org, project, kind).await?,
            Self::Stop { id, .. }
            | Self::Start { id, .. }
            | Self::Restart { id }
            | Self::InternetAccess { id, .. }
            | Self::Rollback { id, .. }
                if matches!(kind, Kind::Service) =>
            {
                id.pin(api, org, project, kind).await?
            }
            _ => None,
        };
        let wait = self.wait();
        if wait.wait && !matches!(kind, Kind::Service) {
            return Err(crate::local("--wait works for services"));
        }
        let gone = matches!(self, Self::Delete { .. });
        // What a repeat of a change whose outcome is unknown has to name.
        let mut target = named;
        let mut looked_up = None;
        let client = &api.client;
        let service = |id, output| {
            let output = Some(output);
            client.get_service(org, project, id, GetServiceOptions { output })
        };
        let manage = |id, version, manager: PermanentManager| -> Call {
            let body = json!({"manager": manager});
            of_kind!(
                kind,
                client,
                manage_vm,
                manage_service,
                manage_route,
                (org, project, id, version, Body::raw(body))
            )
        };
        let find = |id: Reference| id.find(api, org, project, kind);
        let current = async |id, version: Option<u64>, looked_up: &mut Option<u64>| {
            if let Some(version) = version {
                return Ok(version);
            }
            if api.operation_id.is_some() {
                return Err(crate::local(
                    "--operation-id needs the --version that the first attempt used",
                ));
            }
            let call = match kind {
                Kind::Vm => client.get_vm(org, project, id).untyped(),
                Kind::Service => client
                    .get_service(org, project, id, GetServiceOptions::default())
                    .untyped(),
                Kind::Route => client.get_route(org, project, id).untyped(),
            };
            let version = api.send(call).await?["version"].as_u64();
            *looked_up = version;
            version.ok_or(Failure::Network)
        };
        let list = matches!(&self, Self::List(_));
        let setting = match &self {
            Self::Stop { .. } => json!({"stopped": true}),
            Self::Start { .. } => json!({"stopped": false}),
            Self::InternetAccess { access, .. } => {
                json!({"internetAccess": *access == Switch::On})
            }
            _ => Value::Null,
        };
        // The resource that a change is for, when it can be waited for.
        let mut changed = None;
        let call = match self {
            Self::Create {
                id, spec, image, ..
            } => {
                if id.is_none() && api.operation_id.is_some() {
                    return Err(crate::local(
                        "--operation-id needs the ID that the first attempt used",
                    ));
                }
                let value = match spec {
                    Some(spec) => read_spec(&spec)?,
                    None if matches!(kind, Kind::Service) => image.spec(api, org, project).await?,
                    None => return Err(crate::local("--image creates a service")),
                };
                if !spec_known(kind, &value) {
                    return Err(Failure::Api(super::Refusal::invalid_request()));
                }
                let id = match id {
                    Some(id) => id,
                    None => {
                        // Without an ID nothing else tells a second attempt
                        // from a second service.
                        let name = value["name"].as_str().unwrap_or_default();
                        reference::refuse_taken(name, api, org, project, kind).await?;
                        *target.insert(Uuid::new_v4())
                    }
                };
                changed = Some(id);
                let body = json!({"spec": value});
                of_kind!(
                    kind,
                    client,
                    create_vm,
                    create_service,
                    create_route,
                    (org, project, id, Body::raw(body))
                )
            }
            Self::List(page) => list_call(kind, client, org, project, page.into()),
            Self::Show { id } => {
                let id = find(id).await?;
                match kind {
                    Kind::Vm => client.get_vm(org, project, id).untyped(),
                    Kind::Service => service(id, GetServiceOutput::LastExit).untyped(),
                    Kind::Route => client.get_route(org, project, id).untyped(),
                }
            }
            Self::Logs { id } => {
                if !matches!(kind, Kind::Service) {
                    return Err(crate::local("logs are available for services"));
                }
                let id = find(id).await?;
                let response = api.send(service(id, GetServiceOutput::Running)).await?;
                validate_output(&response)?;
                validate_resource(&response, "service")?;
                let logs = response
                    .get("replicaOutput")
                    .filter(|output| output.is_array())
                    .ok_or(Failure::Network)?;
                return Ok(logs.clone());
            }
            Self::Edit {
                id, version, spec, ..
            } => {
                let body = json!({"spec": read_spec(&spec)?});
                let id = find(id).await?;
                changed = Some(id);
                let version = current(id, version, &mut looked_up).await?;
                of_kind!(
                    kind,
                    client,
                    edit_vm,
                    edit_service,
                    edit_route,
                    (org, project, id, version, Body::raw(body))
                )
            }
            Self::Delete { id, version, .. } => {
                let id = find(id).await?;
                changed = Some(id);
                let version = current(id, version, &mut looked_up).await?;
                of_kind!(
                    kind,
                    client,
                    delete_vm,
                    delete_service,
                    delete_route,
                    (org, project, id, version)
                )
            }
            Self::Adopt { id, version, stack } => manage(
                find(id).await?,
                version,
                PermanentManager::Stack(PermanentManagerStack {
                    id: stack,
                    kind: "stack".into(),
                }),
            ),
            Self::Release { id, version } => manage(
                find(id).await?,
                version,
                PermanentManager::Direct(PermanentManagerDirect {
                    kind: "direct".into(),
                }),
            ),
            Self::Stop { id, version, .. }
            | Self::Start { id, version, .. }
            | Self::InternetAccess { id, version, .. } => {
                if !matches!(kind, Kind::Service) {
                    return Err(crate::local("only a service has this setting"));
                }
                let id = find(id).await?;
                changed = Some(id);
                let version = current(id, version, &mut looked_up).await?;
                let body = json!({"spec": {"workload": {"config": setting}}});
                client
                    .edit_service(org, project, id, version, Body::raw(body))
                    .untyped()
            }
            Self::Versions { .. } | Self::Rollback { .. } if !matches!(kind, Kind::Service) => {
                return Err(crate::local("only services keep earlier versions"));
            }
            Self::Versions { id } => {
                let id = find(id).await?;
                let versions = super::rollback::versions(api, org, project, id).await?;
                return serde_json::to_value(versions).map_err(|_| Failure::Network);
            }
            Self::Rollback { id, options } => {
                let id = find(id).await?;
                return super::rollback::run(api, org, project, id, named, options).await;
            }
            Self::Restart { id } => {
                if !matches!(kind, Kind::Service) {
                    return Err(crate::local("only services can be restarted"));
                }
                let id = find(id).await?;
                changed = Some(id);
                client.restart_service(org, project, id).untyped()
            }
            Self::Watch { cursor } => return watch(api, kind.name(), org, project, cursor).await,
        };
        let mut response = api
            .send(call)
            .await
            .map_err(|failure| failure.of(target, looked_up))?;
        // A change can answer with the new version alone.
        let receipt = changed.is_some()
            && response.as_object().is_some_and(|it| it.len() == 1)
            && response["version"].is_u64();
        if !receipt {
            validate_response(&response, kind, list)?;
        }
        if list && api.person {
            explain(api, &mut response, org, project, kind).await?;
        }
        if matches!(kind, Kind::Service) {
            validate_output(&response)?;
        }
        if let (true, Some(id)) = (wait.wait, changed) {
            let goal = match gone {
                true => Goal::Gone,
                false => match response["version"].as_u64() {
                    Some(version) => Goal::Settled { version },
                    None => return Err(lost_sight(id, Failure::Network)),
                },
            };
            response = match wait.until(api, org, project, id, goal).await? {
                Some(settled) => settled,
                // The answer to the deletion still said that it is going.
                None => json!({"id": id, "state": "deleted"}),
            };
        }
        Ok(response)
    }

    fn wait(&self) -> Wait {
        match self {
            Self::Create { wait, .. }
            | Self::Edit { wait, .. }
            | Self::Delete { wait, .. }
            | Self::Stop { wait, .. }
            | Self::Start { wait, .. }
            | Self::InternetAccess { wait, .. } => *wait,
            _ => Wait::default(),
        }
    }
}

/// Marks a row whose own read failed, so what the page says may be too little.
const UNREAD: &str = "unread";

/// Reads the resources of a page again that are not settled. A page carries
/// stored records only, and just a single read says where a route is served
/// or why nothing can be placed. The rows are for a person: a script gets the
/// page as the API sent it. A read that fails costs its own row only, and the
/// first one without an answer ends the reads that have not started, so that
/// they do not all wait for the same silent server.
pub(super) async fn explain(
    api: &Api,
    page: &mut Value,
    org: Uuid,
    project: Uuid,
    kind: Kind,
) -> Result<(), Failure> {
    let items = page["items"].as_array_mut().ok_or(Failure::Network)?;
    let silent = &AtomicBool::new(false);
    let read = std::mem::take(items)
        .into_iter()
        .map(|mut item| async move {
            let settled = !matches!(kind, Kind::Route) && status(&item) == ready_cell();
            let id = item["id"].as_str().and_then(|id| id.parse().ok());
            let (false, Some(id)) = (settled, id) else {
                return Some(item);
            };
            if silent.load(Relaxed) {
                item[UNREAD] = json!(true);
                return Some(item);
            }
            let client = &api.client;
            let call = match kind {
                Kind::Vm => client.get_vm(org, project, id).untyped(),
                Kind::Service => client
                    .get_service(org, project, id, GetServiceOptions { output: None })
                    .untyped(),
                Kind::Route => client.get_route(org, project, id).untyped(),
            };
            match api.send(call).await {
                Ok(read) if validate_resource(&read, kind.name()).is_ok() => return Some(read),
                // It was removed after the page was read.
                Err(Failure::Api(refusal)) if refusal.status == 404 => return None,
                Ok(_) | Err(Failure::Api(_)) => {}
                Err(_) => silent.store(true, Relaxed),
            }
            item[UNREAD] = json!(true);
            Some(item)
        });
    let read: Vec<_> = stream::iter(read).buffered(8).collect().await;
    items.extend(read.into_iter().flatten());
    Ok(())
}

/// The next change of this kind or checkpoint.
pub(super) async fn watch(
    api: &Api,
    kind: &str,
    organisation_id: Uuid,
    project_id: Uuid,
    cursor: Option<String>,
) -> Result<Value, Failure> {
    let scope = WatchScope::Project {
        organisation_id,
        project_id,
    };
    let client = api.client.with_credentials(api.session()?);
    // The API refuses a watch when it connects or, for example when the
    // cursor expires or access ends, in a frame before it closes the stream.
    let refused =
        |error: canaveral_sdk::Error| super::refusal(&error).map_or(Failure::Network, Failure::Api);
    let mut watch = client.watch_once(scope, cursor).await.map_err(refused)?;
    let next = async {
        while let Some(message) = watch.next().await {
            let message = message.map_err(refused)?;
            let matches = message.subject.is_some_and(|subject| subject.kind == kind);
            if message.kind == WatchKind::Checkpoint || matches {
                if message.kind == WatchKind::Upsert {
                    validate_resource(&message.body["resource"], kind)?;
                }
                return Ok(message.body);
            }
        }
        Err(Failure::Network)
    };
    tokio::time::timeout(Duration::from_secs(10), next)
        .await
        .map_err(|_| Failure::Network)?
}

/// Whether a spec to write decodes into the spec type of its kind, names that
/// kind and has no field the type does not declare. The API checks the rest.
fn spec_known(kind: Kind, value: &Value) -> bool {
    match kind {
        Kind::Vm => super::decode_known::<VmSpec>(value).map(|spec| spec.workload.kind),
        Kind::Service => super::decode_known::<ServiceSpec>(value).map(|spec| spec.workload.kind),
        Kind::Route => super::decode_known::<RouteSpec>(value).map(|spec| spec.workload.kind),
    }
    .is_some_and(|workload| workload == kind.name())
}

pub(super) fn validate_resource(value: &Value, kind: &str) -> Result<(), Failure> {
    fn read<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
        serde_json::from_value(value.clone()).map_err(|_| Failure::Network)
    }
    let workload = match kind {
        "volume" => {
            serde_json::from_value::<VolumeResource>(value.clone())
                .map_err(|_| crate::local("invalid volume response"))?;
            return Ok(());
        }
        "vm" => read::<VmResource>(value)?.spec.workload.kind,
        "service" => {
            let resource = read::<ServiceResource>(value)?;
            if !resource
                .replica_steps
                .iter()
                .flatten()
                .all(|step| placement_step_known(&step.remote_placement))
            {
                return Err(Failure::Network);
            }
            resource.spec.workload.kind
        }
        "route" => read::<RouteResource>(value)?.spec.workload.kind,
        _ => return Err(Failure::Network),
    };
    if workload != kind {
        return Err(Failure::Network);
    }
    Ok(())
}

/// Whether a replica's placement step is one that the API defines, so that
/// `service show` never prints a state or reason it cannot explain.
fn placement_step_known(step: &RemotePlacementStep) -> bool {
    match step {
        RemotePlacementStep::Pending(pending) => pending.state == "pending",
        RemotePlacementStep::Placed(placed) => placed.state == "placed",
        RemotePlacementStep::Blocked(blocked) => {
            blocked.state == "blocked"
                && !matches!(blocked.reason, PlacementBlockReason::Unknown(_))
        }
    }
}

fn validate_output(value: &Value) -> Result<(), Failure> {
    if let Some(output) = value.get("replicaOutput") {
        if !output.as_array().is_some_and(|replicas| {
            replicas
                .iter()
                .all(super::output::members_have_known_fields)
        }) {
            return Err(Failure::Network);
        }
        let entries: Vec<super::output::ReplicaOutput> =
            serde_json::from_value(output.clone()).map_err(|_| Failure::Network)?;
        for entry in entries {
            if let super::output::Tail::Running { members }
            | super::output::Tail::Exited { members } = entry.tail
            {
                if !members.iter().all(super::output::member_is_safe) {
                    return Err(Failure::Network);
                }
            }
        }
    }
    Ok(())
}

fn validate_response(value: &Value, kind: Kind, list: bool) -> Result<(), Failure> {
    if list {
        let items = value.get("items").ok_or(Failure::Network)?;
        for resource in items.as_array().ok_or(Failure::Network)? {
            validate_resource(resource, kind.name())?;
        }
        for field in ["nextCursor", "watchCursor"] {
            if !value
                .get(field)
                .is_some_and(|cursor| cursor.is_null() || cursor.is_string())
            {
                return Err(Failure::Network);
            }
        }
        Ok(())
    } else {
        validate_resource(value, kind.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn listed(observed: Value, conditions: Value) -> Value {
        let mut service = response_fixture(json!({"kind":"service","config":{
            "architecture":"aarch64","replicas":2,"containers":[{"name":"web",
            "image":{"id":Uuid::from_u128(2)},"resources":zero_resources(),"ports":[],
            "healthCheck":null,"restartPolicy":"on_failure","volumes":[],"secrets":[]}]}}));
        service["generation"] = json!(2);
        service["observed"] = observed;
        service["conditions"] = conditions;
        service
    }

    fn copy(replica: u64, generation: u64, permit: u64, state: &str) -> Value {
        json!({"replica":replica,"generation":generation,"permitId":permit,"sequence":1,
            "state":state,"exits":0,"restarts":0,"stopEvidence":null})
    }

    fn row(service: &Value) -> (String, Cell) {
        let (ready, wanted) = copies(service);
        (format!("{ready}/{wanted}"), status(service))
    }

    #[test]
    fn service_rows_count_only_copies_that_are_known_to_be_ready() {
        let ready = listed(
            json!([
                copy(0, 2, 3, "ready"),
                copy(1, 2, 5, "ready"),
                // An earlier run, and a copy that scaling removed.
                copy(1, 2, 2, "stopped"),
                copy(2, 2, 4, "stopped")
            ]),
            json!([]),
        );
        assert_eq!(row(&ready), ("2/2".into(), ready_cell()));
        // The previous version of the service was ready. This one is not yet.
        let edited = listed(
            json!([copy(0, 1, 1, "ready"), copy(1, 1, 2, "ready")]),
            json!([{"type":"readiness_pending","reason":"observation_pending"}]),
        );
        let waiting = |text: &str| Cell::toned(text, Tone::Waiting);
        assert_eq!(row(&edited), ("0/2".into(), waiting("readiness pending")));
        // A lost run keeps its last report. A later run of the copy counts.
        let lost = |permit: u64| {
            listed(
                json!([copy(0, 2, 3, "ready"), copy(1, 2, 5, "ready")]),
                json!([{"type":"host_uncertain","reason":"execution_supervision_lost",
                    "message":format!("Replica 1, permit {permit}")}]),
            )
        };
        assert_eq!(row(&lost(5)), ("1/2".into(), waiting("host uncertain")));
        assert_eq!(row(&lost(4)).0, "2/2");
        // Stopped on request: it wants no copies, and that is no fault.
        let mut stopped = listed(json!([copy(0, 2, 3, "ready")]), json!([]));
        stopped["spec"]["workload"]["config"]["stopped"] = json!(true);
        assert_eq!(row(&stopped), ("0/0".into(), waiting("stopping")));
        stopped["conditions"] = json!([
            {"type":"stopping","reason":"stopped_on_request"},
            {"type":"host_uncertain","reason":"execution_supervision_lost",
                "message":"Replica 0, permit 3"}]);
        let stuck = Cell::toned("stopping: its node is out of contact", Tone::Bad);
        assert_eq!(row(&stopped).1, stuck);
        stopped["conditions"] = json!([{"type":"stopped","reason":"stopped_on_request"}]);
        assert_eq!(row(&stopped), ("0/0".into(), Cell::new("stopped")));
    }

    #[tokio::test]
    async fn a_person_sees_why_a_service_waits_and_where_a_route_is_served() {
        use canaveral_sdk::testing::{FakeApi, FakeResponse};
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        let page = |item: &Value| json!({"items":[item],"nextCursor":null,"watchCursor":"0"});
        // Pages carry stored records, without what a single read derives.
        let stored = listed(
            json!([]),
            json!([{"type":"readiness_pending","reason":"observation_pending"}]),
        );
        let mut read = stored.clone();
        read["conditions"].as_array_mut().unwrap().push(json!(
            {"type":"placement_blocked","reason":"insufficient_budget","message":"Replica 0"}));
        let mut route = response_fixture(json!({"kind":"route","config":{
            "listener":{"kind":"tcp","port":8080},
            "backend":{"kind":"service","serviceId":id,"port":"web"},"audience":"mesh_only"}}));
        route["conditions"] =
            json!([{"type":"publication_pending","reason":"publication_pending"}]);
        let mut served = route.clone();
        served["ingressRoutes"] = json!([{"routeId":id,"port":8080,"claimGeneration":1,
            "state":"serving","reason":"serving"}]);
        let list = |api: &Api, kind| {
            let api = api.clone();
            async move {
                let command = Command::List(Page::default());
                command.run(&api, id, id, kind).await
            }
        };

        // A script gets the page itself, and no other request is made.
        fake.reply("listServices", FakeResponse::new(200, page(&stored)));
        let script = list(&api, Kind::Service).await.unwrap();
        assert_eq!(script, page(&stored));
        assert_eq!(fake.requests().len(), 1);

        api.person = true;
        fake.reply("listServices", FakeResponse::new(200, page(&stored)));
        fake.reply("getService", FakeResponse::new(200, read));
        let shown = list(&api, Kind::Service).await.unwrap();
        assert_eq!(
            status(&shown["items"][0]),
            Cell::toned("waits: no node has enough of its budget free", Tone::Bad)
        );
        fake.reply("listRoutes", FakeResponse::new(200, page(&route)));
        fake.reply("getRoute", FakeResponse::new(200, served));
        let shown = list(&api, Kind::Route).await.unwrap();
        let (_, state) = ROUTES.columns[2];
        assert_eq!(
            state(&shown["items"][0]),
            Cell::toned("serving", Tone::Good)
        );
        // One that was removed meanwhile is left out.
        fake.reply("listRoutes", FakeResponse::new(200, page(&route)));
        fake.reply("getRoute", FakeResponse::problem(404, "not_found"));
        let shown = list(&api, Kind::Route).await.unwrap();
        assert_eq!(shown["items"], json!([]));
        // A read that fails, or that says what this version does not know,
        // costs its own row only.
        let mut strange = stored.clone();
        strange["spec"]["workload"]["kind"] = json!("later");
        let mut good = stored.clone();
        good["conditions"] = json!([{"type":"placement_blocked","reason":"host_outdated"}]);
        for bad in [
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
            FakeResponse::new(200, strange),
        ] {
            let both = json!({"items":[stored, stored],"nextCursor":null,"watchCursor":"0"});
            fake.reply("listServices", FakeResponse::new(200, both));
            fake.reply("getService", bad);
            fake.reply("getService", FakeResponse::new(200, good.clone()));
            let shown = list(&api, Kind::Service).await.unwrap();
            let states: Vec<_> = shown["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(status)
                .collect();
            let why = "waits: the node runs an earlier version that cannot run it";
            assert_eq!(
                states,
                [
                    Cell::toned("could not be read", Tone::Waiting),
                    Cell::toned(why, Tone::Bad)
                ]
            );
        }
        // Without any answer the page is still shown.
        fake.reply("listServices", FakeResponse::new(200, page(&stored)));
        fake.disconnect("getService");
        let shown = list(&api, Kind::Service).await.unwrap();
        assert_eq!(
            status(&shown["items"][0]),
            Cell::toned("could not be read", Tone::Waiting)
        );
    }

    #[test]
    fn logs_command_escapes_untrusted_service_output() {
        let parsed = crate::cli::Args::try_parse_from([
            "canaverald",
            "permanent",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "service",
            "logs",
            "00000000-0000-0000-0000-000000000003",
        ]);
        assert!(parsed.is_ok());
        let mut response = json!({"replicaOutput":[{"replica":0, "state":"exited", "members":[
            {"member":"web", "stdout":{"text":"", "truncated":false},
                "stderr":{"text":"\x1b[2J\u{009b}0merror", "truncated":true}}
        ]}, {"replica":1, "state":"output_busy"}]});
        assert!(validate_output(&response).is_err());
        response["replicaOutput"][0]["members"][0]["stderr"]["text"] =
            json!("\\u{1b}[2J\\u{9b}0merror");
        validate_output(&response).unwrap();
        assert_eq!(
            response["replicaOutput"][0]["members"][0]["stderr"]["text"],
            "\\u{1b}[2J\\u{9b}0merror"
        );
        assert_eq!(
            response["replicaOutput"][0]["members"][0]["stderr"]["truncated"],
            true
        );
        assert_eq!(response["replicaOutput"][1]["state"], "output_busy");
        let mut extra = response.clone();
        extra["replicaOutput"][0]["members"][0]["extra"] = json!("\x1b[2J");
        assert!(validate_output(&extra).is_err());
        let mut raw = response.clone();
        raw["replicaOutput"][0]["members"][0]["stdout"]["raw"] = json!("\x1b[2J");
        assert!(validate_output(&raw).is_err());
    }

    #[test]
    fn a_new_resource_takes_an_id_or_none_and_known_response_types_are_validated() {
        let mut args = vec![
            "canaverald",
            "permanent",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "route",
            "create",
            "--spec",
            "fixture.json",
        ];
        assert!(super::super::Args::try_parse_from(&args).is_ok());
        args.push("00000000-0000-0000-0000-000000000003");
        assert!(super::super::Args::try_parse_from(&args).is_ok());
        // A name belongs in the spec, not in the place of the ID.
        args.pop();
        args.push("web");
        assert!(super::super::Args::try_parse_from(&args).is_err());
        // URL-safe base64 cursors may begin with '-'.
        assert!(
            super::super::Args::try_parse_from([
                "canaverald",
                "permanent",
                "--organisation",
                "00000000-0000-0000-0000-000000000001",
                "--project",
                "00000000-0000-0000-0000-000000000002",
                "vm",
                "watch",
                "--cursor",
                "-fixture",
            ])
            .is_ok()
        );
        let id = Uuid::from_u128(1);
        let mut body = json!({
            "id": id, "project":{"organisationId":id,"projectId":id}, "version":1,"generation":1,
            "state":"desired","managedBy":{"kind":"direct","future":1},"drift":null,"observed":[],"conditions":[],
            "spec":{"schemaVersion":1,"name":"fixture","workload":{"kind":"route","config":{
                "listener":{"kind":"tcp","port":8080,"future":1},
                "backend":{"kind":"service","serviceId":id,"port":"web"},"audience":"mesh_only"}}},
            "items":true
        });
        assert!(validate_response(&body, Kind::Route, false).is_ok());
        body["spec"]["workload"]["config"]["listener"]["port"] = json!("8080");
        assert!(matches!(
            validate_response(&body, Kind::Route, false),
            Err(Failure::Network)
        ));
    }

    fn response_fixture(workload: Value) -> Value {
        let id = Uuid::from_u128(1);
        json!({
            "id": id, "project":{"organisationId":id,"projectId":id},
            "version":1,"generation":1,"state":"desired",
            "managedBy":{"kind":"stack","id":id},"drift":{"kind":"direct"},
            "observed":[{"permitId":1,"replica":0,"generation":1,"sequence":1,
                "state":"ready","exits":0,"restarts":0,"stopEvidence":null}],
            "conditions":[{"type":"not_ready","reason":"replica_unready","message":"pending","choices":["retry"]}],
            "spec":{"schemaVersion":1,"name":"fixture","workload":workload},
        })
    }

    fn zero_resources() -> Value {
        json!({"cpuMillicores":0,"memoryBytes":0,"diskBytes":0,"gpuMemoryBytes":0})
    }

    fn vm_fixture(boot: Value) -> Value {
        let reference = json!({"id":Uuid::from_u128(2)});
        json!({"kind":"vm","config":{"architecture":"aarch64",
            "resources":zero_resources(),"boot":boot,
            "volumes":[reference],"secrets":[reference]}})
    }

    fn add_field_at_each_level(value: &mut Value) {
        match value {
            Value::Object(object) => {
                for value in object.values_mut() {
                    add_field_at_each_level(value);
                }
                object.insert("firmwareVersion".into(), json!("future"));
            }
            Value::Array(values) => values.iter_mut().for_each(add_field_at_each_level),
            _ => {}
        }
    }

    #[test]
    fn text_status_shows_the_container_renewal_setting_to_change() {
        let resource = json!({"conditions":[{
            "type":"placement_blocked","reason":"ordinary_renewal_disabled",
            "message":"Enable ordinary_renewal on the control voters."
        }]});
        assert_eq!(
            status(&resource),
            Cell::toned(
                "waits: Enable ordinary_renewal on the control voters.",
                Tone::Bad
            )
        );
    }

    #[test]
    fn text_status_explains_renewal_while_work_is_running_or_waiting() {
        let running = json!({"conditions":[{
            "type":"renewal_unavailable","reason":"ordinary_renewal_disabled",
            "message":"Control machine 42 has ordinary renewal disabled."
        }]});
        assert_eq!(
            status(&running),
            Cell::toned(
                "Control machine 42 has ordinary renewal disabled.",
                Tone::Bad
            )
        );
        assert_eq!(
            why_blocked("ordinary_renewal_waiting_for_voters"),
            "waiting for enough control voters to enable ordinary renewal"
        );
        assert_eq!(
            why_blocked("ordinary_renewal_requires_replication"),
            "ordinary renewal requires replicated control"
        );
    }

    #[test]
    fn service_show_prints_each_replica_placement_step_and_reason() {
        let reference = json!({"id":Uuid::from_u128(2)});
        let mut shown = response_fixture(json!({"kind":"service","config":{
            "architecture":"aarch64","replicas":3,"containers":[{"name":"web","image":reference,
            "resources":zero_resources(),"ports":[],"healthCheck":null,
            "restartPolicy":"on_failure","volumes":[],"secrets":[]}]}}));
        let node = Uuid::from_u128(7);
        shown["replicaSteps"] = json!([
            {"replica":0,"remotePlacement":{"state":"placed","nodeId":node}},
            {"replica":1,"remotePlacement":{"state":"blocked","reason":"insufficient_budget"}},
            {"replica":2,"remotePlacement":{"state":"pending"}},
        ]);
        shown["conditions"] = json!([{"type":"placement_blocked",
            "reason":"insufficient_budget","message":"Replica 1"}]);
        // `service show` prints the validated response as it came.
        assert!(validate_response(&shown, Kind::Service, false).is_ok());
        let parsed: ServiceResource = serde_json::from_value(shown.clone()).unwrap();
        use RemotePlacementStep::*;
        use canaveral_sdk::types::{
            RemotePlacementStepBlocked, RemotePlacementStepPending, RemotePlacementStepPlaced,
        };
        assert_eq!(
            parsed
                .replica_steps
                .clone()
                .unwrap()
                .into_iter()
                .map(|step| (step.replica, step.remote_placement))
                .collect::<Vec<_>>(),
            [
                (
                    0,
                    Placed(RemotePlacementStepPlaced {
                        node_id: node,
                        state: "placed".into()
                    })
                ),
                (
                    1,
                    Blocked(RemotePlacementStepBlocked {
                        reason: PlacementBlockReason::InsufficientBudget,
                        state: "blocked".into()
                    })
                ),
                (
                    2,
                    Pending(RemotePlacementStepPending {
                        state: "pending".into()
                    })
                ),
            ]
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), shown);
        for bad in [
            json!({"state":"blocked","reason":"no_such_reason"}),
            json!({"state":"placed"}),
        ] {
            let mut wrong = shown.clone();
            wrong["replicaSteps"][1]["remotePlacement"] = bad;
            assert!(matches!(
                validate_response(&wrong, Kind::Service, false),
                Err(Failure::Network)
            ));
        }
    }

    #[test]
    fn all_permanent_cli_responses_accept_additive_fields_at_each_level() {
        let reference = json!({"id":Uuid::from_u128(2)});
        let service = json!({"kind":"service","config":{"architecture":"aarch64","replicas":1,
            "containers":[{"name":"web","image":reference,"resources":zero_resources(),
                "ports":[{"name":"http","port":8080}],"healthCheck":{"port":"http","intervalSeconds":10,
                "timeoutSeconds":1,"failureThreshold":3},"restartPolicy":"on_failure",
                "volumes":[reference],"secrets":[reference]}]}});
        let mut client = service.clone();
        client["config"]["containers"][0]["command"] = json!(["/bin/wget"]);
        client["config"]["containers"][0]["args"] = json!(["-q", "-O-", "http://svc.cvl:8080/"]);
        let route = |listener, backend| {
            json!({"kind":"route","config":{
            "listener":listener,"backend":backend,"audience":"mesh_only"}})
        };
        for (kind, workload, known_field) in [
            (
                Kind::Vm,
                vm_fixture(json!({"platform":"linux","image":reference})),
                "/boot/image/id",
            ),
            (
                Kind::Vm,
                vm_fixture(json!({"platform":"macos","image":reference})),
                "/boot/image/id",
            ),
            (
                Kind::Vm,
                vm_fixture(
                    json!({"platform":"windows","installMedia":reference,"uefi":true,"vtpm":true}),
                ),
                "/boot/uefi",
            ),
            (
                Kind::Service,
                service,
                "/containers/0/healthCheck/timeoutSeconds",
            ),
            (Kind::Service, client, "/containers/0/args"),
            (
                Kind::Route,
                route(
                    json!({"kind":"https","hostname":"example.test"}),
                    json!({"kind":"service","serviceId":Uuid::from_u128(3),"port":"http"}),
                ),
                "/backend/serviceId",
            ),
            (
                Kind::Route,
                route(
                    json!({"kind":"tcp","port":80}),
                    json!({"kind":"environment","requestId":Uuid::from_u128(3),"port":80}),
                ),
                "/backend/port",
            ),
        ] {
            let mut resource = response_fixture(workload);
            assert!(spec_known(kind, &resource["spec"]));
            add_field_at_each_level(&mut resource);
            assert!(validate_response(&resource, kind, false).is_ok());
            let mut page = json!({"items":[resource],"nextCursor":null,"watchCursor":"0"});
            page["future"] = json!(true);
            assert!(validate_response(&page, kind, true).is_ok());
            assert!(!spec_known(kind, &resource["spec"]));
            *resource
                .pointer_mut(&format!("/spec/workload/config{known_field}"))
                .unwrap() = json!({});
            assert!(matches!(
                validate_response(&resource, kind, false),
                Err(Failure::Network)
            ));
        }
    }

    #[tokio::test]
    async fn cli_edit_preserves_future_intent_and_surfaces_the_conflict_etag() {
        use axum::{
            Json, Router,
            http::{HeaderMap, StatusCode},
            routing::get,
        };
        let id = Uuid::from_u128(1);
        let path = format!("/api/v1/organisations/{id}/projects/{id}/vms/{id}");
        let mut fixture =
            response_fixture(vm_fixture(json!({"platform":"linux","image":{"id":id}})));
        add_field_at_each_level(&mut fixture);
        let shown = fixture.clone();
        let routes = Router::new().route(
            &path,
            get(move || async { Json(shown) }).patch(
                move |headers: HeaderMap, Json(patch): Json<Value>| async move {
                    assert_eq!(patch, json!({"spec":{"name":"edited"}}));
                    if headers["if-match"] != "\"1\"" {
                        return (
                            StatusCode::PRECONDITION_FAILED,
                            [("etag", "\"2\"")],
                            Json(json!({"code":"version_conflict"})),
                        );
                    }
                    let mut after = fixture;
                    after["spec"]["name"] = patch["spec"]["name"].clone();
                    after["version"] = json!(2);
                    (StatusCode::OK, [("etag", "\"2\"")], Json(after))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown, stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            axum::serve(listener, routes)
                .with_graceful_shutdown(async {
                    let _ = stopping.await;
                })
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let api = Api::open(
            format!("http://{address}").parse().unwrap(),
            canaveral_sdk::stored::SessionStore::new(directory.path().join("session")),
            None,
            None,
            None,
        )
        .unwrap();
        let token =
            canaveral_sdk::generate_credential(canaveral_sdk::CredentialKind::Session).unwrap();
        api.store.save(api.client.origin(), token.expose()).unwrap();
        let before = Command::Show {
            id: Reference::Id(id),
        }
        .run(&api, id, id, Kind::Vm)
        .await
        .unwrap();
        let spec = directory.path().join("edit.json");
        std::fs::write(&spec, r#"{"name":"edited"}"#).unwrap();
        let edit = |version| Command::Edit {
            id: Reference::Id(id),
            version: Some(version),
            spec: spec.clone(),
            wait: Wait::default(),
        };
        let after = edit(1).run(&api, id, id, Kind::Vm).await.unwrap();
        assert_eq!(after["spec"]["name"], "edited");
        assert_eq!(before["spec"]["workload"], after["spec"]["workload"]);
        let failure = edit(0).run(&api, id, id, Kind::Vm).await.unwrap_err();
        assert_eq!(failure.exit_code(), 5);
        assert_eq!(failure.json()["code"], "version_conflict");
        assert_eq!(failure.json()["etag"], "\"2\"");
        assert!(failure.to_string().ends_with(r#"Current ETag: "2""#));
        shutdown.send(()).unwrap();
        server.await.unwrap();
    }
}

#[cfg(test)]
mod setting_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use clap::Parser;

    fn service(version: u64, stopped: bool) -> Value {
        let id = Uuid::from_u128(1);
        let mut config = json!({"architecture": "aarch64", "replicas": 3, "containers": []});
        let mut conditions = json!([]);
        if stopped {
            config["stopped"] = json!(true);
            conditions = json!([{"type": "stopped", "reason": "stopped_on_request",
                "message": "Stopped on request.", "choices": [], "since": 1_798_403_412}]);
        }
        json!({
            "id": id, "project": {"organisationId": id, "projectId": id},
            "version": version, "generation": 1, "state": "desired",
            "managedBy": {"kind": "direct"}, "observed": [], "conditions": conditions,
            "spec": {"schemaVersion": 1, "name": "web",
                "workload": {"kind": "service", "config": config}},
        })
    }

    #[tokio::test]
    async fn stop_and_start_change_only_that_setting() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        for (stopped, version, sent) in [(true, None, 7), (false, Some(4), 4)] {
            if version.is_none() {
                fake.reply("getService", FakeResponse::new(200, service(sent, false)));
            }
            fake.reply(
                "editService",
                FakeResponse::new(200, service(sent + 1, stopped)),
            );
            let command = if stopped {
                Command::Stop {
                    id: Reference::Id(id),
                    version,
                    wait: Wait::default(),
                }
            } else {
                Command::Start {
                    id: Reference::Id(id),
                    version,
                    wait: Wait::default(),
                }
            };
            let before = fake.requests().len();
            let shown = command.run(&api, id, id, Kind::Service).await.unwrap();
            assert_eq!(shown, service(sent + 1, stopped));
            let requests = fake.requests();
            // A named version is not read first, so a change in between is refused.
            assert_eq!(requests.len() - before, 1 + usize::from(version.is_none()));
            let edit = requests.last().unwrap();
            assert_eq!(
                edit.body,
                json!({"spec": {"workload": {"config": {"stopped": stopped}}}})
            );
            assert_eq!(edit.expected_version, Some(sent));
        }
    }

    #[tokio::test]
    async fn internet_access_changes_only_that_setting() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        for (word, access) in [("on", true), ("off", false)] {
            let parsed = crate::cli::Args::try_parse_from([
                "canaveral",
                "permanent",
                "--organisation",
                "00000000-0000-0000-0000-000000000001",
                "--project",
                "00000000-0000-0000-0000-000000000001",
                "service",
                "internet-access",
                "00000000-0000-0000-0000-000000000001",
                word,
            ]);
            assert!(parsed.is_ok());
            fake.reply("editService", FakeResponse::new(200, service(5, false)));
            let access_switch = if access { Switch::On } else { Switch::Off };
            Command::InternetAccess {
                id: Reference::Id(id),
                access: access_switch,
                version: Some(4),
                wait: Wait::default(),
            }
            .run(&api, id, id, Kind::Service)
            .await
            .unwrap();
            let edit = fake.requests().pop().unwrap();
            assert_eq!(
                edit.body,
                json!({"spec": {"workload": {"config": {"internetAccess": access}}}})
            );
            assert_eq!(edit.expected_version, Some(4));
        }
        let refused = Command::InternetAccess {
            id: Reference::Id(id),
            access: Switch::On,
            version: None,
            wait: Wait::default(),
        }
        .run(&api, id, id, Kind::Vm)
        .await;
        assert!(matches!(refused, Err(Failure::Local(_))));
    }

    #[tokio::test]
    async fn a_restart_is_one_request_for_a_service_only() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        for kind in [Kind::Vm, Kind::Route] {
            let service = Reference::Id(id);
            let failure = Command::Restart { id: service }
                .run(&api, id, id, kind)
                .await;
            assert!(matches!(failure.unwrap_err(), Failure::Local(_)));
        }
        assert!(fake.requests().is_empty());
        fake.reply(
            "restartService",
            FakeResponse::new(200, json!({"version": 9})),
        );
        let shown = Command::Restart {
            id: Reference::Id(id),
        }
        .run(&api, id, id, Kind::Service)
        .await
        .unwrap();
        assert_eq!(shown, json!({"version": 9}));
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test]
    async fn only_services_stop_and_a_newer_version_is_reported() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        for kind in [Kind::Vm, Kind::Route] {
            let failure = Command::Stop {
                id: Reference::Id(id),
                version: None,
                wait: Wait::default(),
            }
            .run(&api, id, id, kind)
            .await
            .unwrap_err();
            assert!(matches!(failure, Failure::Local(_)));
        }
        assert!(fake.requests().is_empty());
        fake.reply(
            "editService",
            FakeResponse::problem(412, "version_conflict"),
        );
        let failure = Command::Stop {
            id: Reference::Id(id),
            version: Some(1),
            wait: Wait::default(),
        }
        .run(&api, id, id, Kind::Service)
        .await
        .unwrap_err();
        assert_eq!(failure.json()["code"], "version_conflict");
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn watch_reports_the_refusal_that_ends_it() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);

        // The API refuses an expired cursor in a frame after the upgrade.
        let stream = fake.accept("watchResources");
        stream.send(serde_json::json!({
            "type": "problem",
            "problem": {"status": 410, "code": "cursor_expired", "title": "Cursor expired"},
        }));
        let failure = watch(&api, "vm", id, id, Some("7".into()))
            .await
            .unwrap_err();
        assert_eq!(failure.exit_code(), 4);
        assert_eq!(failure.json()["code"], "cursor_expired");

        // And access in a refusal of the upgrade itself.
        fake.reply("watchResources", FakeResponse::problem(403, "forbidden"));
        let failure = watch(&api, "vm", id, id, None).await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (3, "forbidden".into())
        );

        // A stream that ends without a problem is still a network failure.
        drop(fake.accept("watchResources"));
        let failure = watch(&api, "vm", id, id, None).await.unwrap_err();
        assert_eq!(failure.exit_code(), 7);
    }
}
