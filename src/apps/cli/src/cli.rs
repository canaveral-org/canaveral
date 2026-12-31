use crate::local;
use canaveral_sdk::{
    ApiOrigin, Body, Call, CanaveralClient, CertificateProblem, ClientOptions, ConfigError,
    CredentialKind, Credentials, Error, ErrorCode, ListOptions, Secret, UncertainReason, Url,
    generate_credential, setup_account_id,
    stored::{
        ProfileName, ProfileStore, SessionStore, StoreError, read_ca_certificate, read_credential,
    },
};
use clap::{Parser, Subcommand, ValueEnum};
use context::{ContextFile, Led, Place, Reference};
use render::{Format, View};
use serde_json::{Value, json};
use std::{
    fmt,
    io::{ErrorKind, IsTerminal},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

#[path = "access/apps.rs"]
mod apps;
#[path = "cluster/backup.rs"]
mod backup;
#[path = "networking/client_connect.rs"]
mod client_connect;
#[path = "cluster/cluster.rs"]
mod cluster;
pub mod completion;
#[path = "access/context.rs"]
mod context;
#[path = "storage/database.rs"]
mod database;
#[path = "cluster/direct.rs"]
mod direct;
#[path = "compute/ephemeral.rs"]
mod ephemeral;
#[path = "compute/image.rs"]
mod image;
#[path = "networking/ingress_client.rs"]
mod ingress_client;
#[path = "cluster/installation.rs"]
mod installation;
#[path = "access/link.rs"]
mod link;
#[path = "compute/logs.rs"]
mod logs;
#[path = "mcp/mod.rs"]
mod mcp;
#[path = "storage/model.rs"]
mod model;
#[path = "access/operators.rs"]
mod operators;
#[path = "cluster/os/mod.rs"]
mod os;
mod output;
#[path = "cluster/overview.rs"]
mod overview;
#[path = "compute/permanent.rs"]
mod permanent;
#[path = "cluster/plugins.rs"]
mod plugins;
#[path = "cluster/priority.rs"]
mod priority;
#[path = "cluster/recovery_key.rs"]
mod recovery_key;
#[path = "compute/reference.rs"]
mod reference;
pub mod render;
#[path = "access/resources.rs"]
mod resources;
#[path = "compute/rollback.rs"]
mod rollback;
#[path = "compute/run.rs"]
mod run;
#[path = "storage/secret.rs"]
mod secret;
#[path = "storage/serve.rs"]
mod serve;
#[path = "compute/service_image.rs"]
mod service_image;
#[path = "cluster/settings.rs"]
mod settings;
#[path = "compute/simulator.rs"]
mod simulator;
#[path = "compute/stack.rs"]
mod stack;
#[path = "cluster/upgrade.rs"]
mod upgrade;
#[path = "access/upgrade_preview.rs"]
mod upgrade_preview;
#[path = "cluster/usage.rs"]
mod usage;
#[path = "compute/vm.rs"]
mod vm;
#[path = "storage/volume.rs"]
mod volume;
#[path = "compute/wait.rs"]
mod wait;
#[path = "cluster/work.rs"]
mod work;

#[derive(Clone, Copy, ValueEnum)]
pub enum Output {
    /// Tables on a terminal, and indented JSON in a pipe or a file
    Text,
    /// Tables, also in a pipe or a file
    Table,
    /// JSON on one line, for scripts
    Json,
}

#[derive(Parser)]
#[command(name = "canaveral", version, about, arg_required_else_help = true)]
pub struct Args {
    #[arg(long, global = true, value_enum, default_value = "text")]
    pub output: Output,
    #[arg(
        long,
        global = true,
        conflicts_with = "output",
        help = "Short for --output json"
    )]
    pub json: bool,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_API",
        help = "API origin [default: the profile's origin, or http://127.0.0.1:8080]"
    )]
    api: Option<Url>,
    #[arg(long, global = true, env = "CANAVERAL_CORE_SESSION_FILE")]
    session_file: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_PROFILE",
        conflicts_with = "session_file",
        help = "Use the sign-in, origin and CA of this profile. login creates it"
    )]
    profile: Option<String>,
    #[arg(
        long,
        global = true,
        env = "CANAVERAL_CORE_CA_CERT",
        help = "Trust this PEM CA for HTTPS [default: the profile's CA, or public authorities]"
    )]
    ca_cert: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Reuse the ID only with the same method, path and intent"
    )]
    operation_id: Option<Uuid>,
    #[command(subcommand)]
    command: Operation,
}

#[derive(Subcommand)]
enum Device {
    List,
    Remove {
        device: Uuid,
        /// Remove another person's device as an operator.
        #[arg(long)]
        account: Option<Uuid>,
    },
}

#[derive(Subcommand)]
enum Operation {
    #[command(about = "Serve project-scoped MCP tools over stdio")]
    Mcp(mcp::Options),
    Node {
        /// Reach a machine with Canaveral OS itself at this address, for
        /// example when its cluster is down. This needs the keys that its
        /// installation left on this computer, and the id of the machine from
        /// then instead of the node id.
        #[arg(long, value_name = "ADDRESS", value_parser = direct::address)]
        direct: Option<std::net::SocketAddr>,
        #[command(subcommand)]
        command: cluster::Node,
    },
    NodeDefaults {
        #[command(subcommand)]
        command: cluster::Defaults,
    },
    JoinToken {
        #[command(subcommand)]
        command: cluster::Token,
    },
    #[command(about = "Show and change the settings of the cluster, a project or a machine")]
    Settings {
        #[command(subcommand)]
        command: settings::Settings,
    },
    /// List what can be plugged in, such as the kinds of databases.
    Plugins,
    /// Install Canaveral OS on a machine.
    Os {
        #[command(subcommand)]
        command: os::Os,
    },
    Setup {
        #[arg(long)]
        credential_file: Option<PathBuf>,
        #[arg(long, conflicts_with = "accept")]
        password_file: Option<PathBuf>,
        #[arg(long, required_unless_present = "accept", conflicts_with = "accept")]
        display_name: Option<String>,
        #[arg(long, help = "Join under the account in the session file")]
        accept: bool,
        #[arg(
            long,
            conflicts_with = "accept",
            help = "Where an operator's setup writes the new installation recovery key"
        )]
        recovery_key_file: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with_all = ["accept", "recovery_key_file"],
            help = "Register this Ed25519 public key (base64url) as the installation recovery \
                    key instead of generating one, when the key was generated on another \
                    operator machine"
        )]
        recovery_public_key: Option<String>,
    },
    #[command(about = "Manage the offline installation recovery key")]
    RecoveryKey {
        #[command(subcommand)]
        command: recovery_key::RecoveryKey,
    },
    #[command(about = "Unlock a backup of the cluster state with the recovery key")]
    Backup {
        #[command(subcommand)]
        command: backup::Backup,
    },
    /// Sign in to an account.
    #[command(after_help = "Example:\n  canaveral login")]
    Login {
        /// The ID that `setup` printed [default: the account that this profile
        /// signed in to last, at the same address]
        account_id: Option<Uuid>,
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    Logout,
    Whoami,
    /// Change the signed-in account.
    Account {
        #[command(subcommand)]
        command: installation::Account,
    },
    /// List or remove devices for private service connections.
    Device {
        #[command(subcommand)]
        command: Device,
    },
    /// Invite and remove the operators of the installation.
    Operator {
        #[command(subcommand)]
        command: operators::Operator,
    },
    /// Read or rename the installation.
    Installation {
        #[command(subcommand)]
        command: installation::Installation,
    },
    /// Explain where a workload of the given size would be placed.
    Placement(installation::Placement),
    /// Count the waiting ephemeral requests of the installation.
    Queue,
    /// Show what runs, what waits and why, and what would make room.
    ///
    /// Without a project this shows the whole cluster, for operators.
    Work {
        /// Organisation of the project, by name or ID [default: the one set with `use`]
        #[arg(long, short, requires = "project", add = completion::organisations())]
        organisation: Option<Reference>,
        /// Show only this project, by name or ID
        #[arg(long, short, add = completion::projects())]
        project: Option<Reference>,
    },
    /// Show and set priority levels: which work gets room first.
    Priority {
        #[command(subcommand)]
        command: priority::Priority,
    },
    /// Request, follow and give back ephemeral environments in a project.
    Environment {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: ephemeral::Environment,
    },
    /// Borrow an iPhone or iPad simulator on a Mac, and give it back.
    Simulator {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: simulator::Simulator,
    },
    /// Choose the organisation and project that commands use when none is named.
    #[command(after_help = "Example:\n  canaveral use acme shop")]
    Use(context::Use),
    /// Connect to a cluster with a link, or make a link for someone else.
    Cluster {
        #[command(subcommand)]
        command: link::Cluster,
    },
    /// Show the machines, every service with its ready copies, and what waits.
    ///
    /// In a pipe or with --json it prints the installation, its nodes and the
    /// daemon's diagnostics.
    #[command(after_help = "Example:\n  canaveral status")]
    Status,
    /// Preview project role changes from v0.10.0-rc.1 before upgrading.
    ///
    /// The comparison only holds for v0.10.0-rc.1. On a later build, members
    /// and viewers may already have lost the rights it lists.
    UpgradePreview {
        #[arg(long)]
        organisation: Option<Uuid>,
    },
    #[command(about = "Print the API contract that the daemon serves, as JSON")]
    Openapi,
    /// Print the script that completes commands and names in your shell.
    ///
    /// Names come from the cluster and the project that the command would use.
    #[command(after_help = "Add the line for your shell to its settings file:\n  \
        bash  eval \"$(canaveral completion bash)\"\n  \
        zsh   eval \"$(canaveral completion zsh)\"   (after compinit)\n  \
        fish  canaveral completion fish | source")]
    Completion {
        #[arg(value_enum)]
        shell: completion::Shell,
    },
    Org {
        #[command(subcommand)]
        command: resources::Org,
    },
    Member {
        /// Organisation, by name or ID [default: the one set with `use`]
        #[arg(long, short, add = completion::organisations())]
        organisation: Option<Reference>,
        /// Project, by name or ID, for its members instead of the organisation's
        #[arg(long, short, global = true, add = completion::projects())]
        project: Option<Reference>,
        #[command(subcommand)]
        command: resources::Member,
    },
    Project {
        /// Organisation, by name or ID [default: the one set with `use`]
        #[arg(long, short, add = completion::organisations())]
        organisation: Option<Reference>,
        #[command(subcommand)]
        command: resources::Project,
    },
    /// Choose the apps a project shows to its members, and use them.
    App {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: apps::Command,
    },
    /// Manage the AI models of this installation.
    Model {
        #[command(subcommand)]
        command: model::Command,
    },
    /// See the system images that VMs start from, and add your own.
    Image {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: image::Command,
    },
    /// Manage project databases and their service connections.
    Database {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: database::Command,
    },
    Volume {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: volume::Command,
    },
    /// Manage the passwords and keys a project keeps for its services.
    ///
    /// A container of a service that names a secret reads it from a file, and
    /// also from an environment variable if the service gives it one.
    Secret {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: secret::Command,
    },
    Ingress {
        #[command(subcommand)]
        command: ingress_client::Command,
    },
    /// Create, list, change and delete services.
    Service {
        #[command(flatten)]
        scope: Place,
        #[command(subcommand)]
        command: ingress_client::Service,
    },
    /// Reach one port of a private service from this computer.
    ///
    /// The port has to be open to clients: set "clients": true on it in the
    /// service's spec, or list it under clients in its stack file. It stays
    /// reachable until you stop the command, and only for programs on this
    /// computer.
    #[command(after_help = "Example:\n  canaveral connect web")]
    Connect(client_connect::Connect),
    /// Open a terminal in a virtual machine, and copy its files.
    Vm {
        #[command(flatten)]
        scope: Place,
        #[command(subcommand)]
        command: vm::Command,
    },
    #[command(
        about = "Show what machines and services really use, now and in the last hour",
        args_conflicts_with_subcommands = true
    )]
    Usage(usage::Usage),
    Permanent {
        #[command(flatten)]
        place: Place,
        #[arg(value_enum)]
        kind: permanent::Kind,
        #[command(subcommand)]
        command: permanent::Stored,
    },
    Key {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: resources::Key,
    },
    /// Deploy a whole app from one file.
    Stack {
        #[command(flatten)]
        place: Place,
        #[command(subcommand)]
        command: stack::Command,
    },
}

impl Args {
    /// How a person sees the result of the command.
    pub fn view(&self) -> View {
        let listing = match &self.command {
            Operation::Openapi => return View::Document,
            Operation::Use(_) => return View::Sentence(context::sentence),
            Operation::Status => return View::Text(overview::show),
            Operation::Work { .. } => return View::Text(work::show),
            Operation::RecoveryKey { command } if command.prints_document() => {
                return View::Document;
            }
            Operation::Node { command, .. } => command.listing(),
            Operation::JoinToken { command } => command.listing(),
            Operation::Environment { command, .. } => command.listing(),
            Operation::Simulator { command, .. } => command.listing(),
            Operation::Org { command } => command.listing(),
            Operation::Member {
                project, command, ..
            } => command.listing(project.is_some()),
            Operation::Project { command, .. } => command.listing(),
            Operation::App { command, .. } => command.listing(),
            Operation::Plugins => Some(&plugins::PLUGINS),
            Operation::Database { command, .. } => command.listing(),
            Operation::Volume { command, .. } => return command.view(),
            Operation::Secret { command, .. } => command.listing(),
            Operation::Permanent {
                kind,
                command: permanent::Stored::Common(command),
                ..
            } => command.listing(*kind),
            Operation::Service {
                command: ingress_client::Service::Common(command),
                ..
            } => command.listing(permanent::Kind::Service),
            Operation::Key { command, .. } => command.listing(),
            _ => None,
        };
        listing.map_or(View::Fields, View::Listing)
    }
}

/// A refusal as the API reported it, or as the CLI reports one that it found
/// before it sent the request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal {
    pub code: ErrorCode,
    /// The HTTP status of the refusal.
    pub status: u16,
    /// The problem's title, as the API sent it.
    pub title: String,
    /// JSON Pointer to the invalid field.
    pub field: Option<String>,
    /// What the API explained beside the code.
    pub detail: Option<String>,
}

impl Refusal {
    fn local(code: ErrorCode, status: u16, title: &str) -> Self {
        Self {
            code,
            status,
            title: title.to_owned(),
            field: None,
            detail: None,
        }
    }

    /// The problem that `canaveral auth` reports without a stored session.
    pub fn unauthenticated() -> Self {
        Self::local(ErrorCode::Unauthenticated, 401, "Authentication required")
    }

    fn invalid_credentials() -> Self {
        Self::local(ErrorCode::InvalidCredentials, 401, "Invalid credentials")
    }

    fn json(&self) -> Value {
        let mut problem = json!({
            "type": format!("urn:canaveral:problem:{}", self.code),
            "title": self.title,
            "status": self.status,
            "code": self.code.as_str(),
        });
        if let Some(field) = &self.field {
            problem["field"] = json!(field);
        }
        if let Some(detail) = &self.detail {
            problem["detail"] = json!(detail);
        }
        problem
    }

    /// The problem that the API reports for a body it cannot read, which the
    /// CLI also reports for an input that it refuses before sending it.
    fn invalid_request() -> Self {
        Self::local(ErrorCode::InvalidRequest, 400, "Invalid request")
    }
}

/// Reads `value` into a generated SDK type, or `None` when it does not
/// decode or has a field that the type does not declare. A field that the
/// type leaves out when it is absent may be `null`.
fn decode_known<T: serde::de::DeserializeOwned + serde::Serialize>(value: &Value) -> Option<T> {
    fn known(input: &Value, typed: &Value) -> bool {
        match (input, typed) {
            (Value::Object(input), Value::Object(typed)) => {
                input.iter().all(|(key, value)| match typed.get(key) {
                    Some(typed) => known(value, typed),
                    None => value.is_null(),
                })
            }
            (Value::Array(input), Value::Array(typed)) => input
                .iter()
                .zip(typed)
                .all(|(value, typed)| known(value, typed)),
            _ => true,
        }
    }
    let decoded = serde_json::from_value(value.clone()).ok()?;
    let typed = serde_json::to_value(&decoded).ok()?;
    known(value, &typed).then_some(decoded)
}

impl fmt::Display for Refusal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} ({})", self.title, self.code)?;
        match &self.detail {
            Some(detail) => write!(out, ": {detail}"),
            None => Ok(()),
        }
    }
}

/// The start of a machine or of a service that a change was for. A repeat must
/// name it, or it would be a new change after a restart.
#[derive(Clone, Debug)]
pub enum Start {
    Machine(Uuid),
    /// A service that never started has none.
    Service(Option<String>),
}

impl fmt::Display for Start {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Machine(id) => write!(out, "--boot-id {id}"),
            Self::Service(id) => write!(out, "--start-id {}", id.as_deref().unwrap_or(NO_START)),
        }
    }
}

/// What --start-id takes for a service without a start.
pub(crate) const NO_START: &str = "none";

#[derive(Debug)]
pub enum Failure {
    Api(Refusal),
    LastProjectAdmin(Refusal),
    /// A setting was refused; `allowed` says what can be chosen.
    Setting {
        refusal: Refusal,
        allowed: Box<str>,
    },
    /// A daemon from before the role was renamed does not know `admin`.
    AdminRoleRefused(Refusal),
    UpgradePreviewIncomplete(Value),
    /// A machine did not do what was asked. Holds its receipt.
    Machine(Value),
    CurrentVersion {
        refusal: Refusal,
        version: u64,
    },
    ControlLeader(std::net::SocketAddr),
    Local(&'static str),
    /// Why a machine cannot be reached without its cluster.
    Direct(String),
    Unreachable(std::net::SocketAddr),
    /// A local refusal that names what the person gave.
    Guide(String),
    /// No resource of the project has the name that the command gave.
    UnknownName {
        kind: &'static str,
        name: String,
    },
    /// Several have it, so the command must give one of their IDs.
    SharedName {
        kind: &'static str,
        name: String,
        ids: Vec<Uuid>,
    },
    /// `--wait` ended before the change to this service was finished. Says
    /// where it stands, and what ended it if that was not the time.
    Unsettled {
        id: Uuid,
        message: String,
        cause: Option<Box<Failure>>,
    },
    /// The image can't run as asked. Says what to do about it.
    Image(String),
    /// The command in a microVM ended with this code. It said the rest itself.
    Command(u8),
    /// No Mac lends the simulator. Says which ones there are.
    Simulator(String),
    Network,
    /// The server's certificate was refused, so nothing was sent.
    Certificate(CertificateProblem),
    /// The API answered a mutation with 408 or a 5xx, or its answer was lost, so
    /// the change may have been applied.
    Uncertain {
        operation_id: Option<Uuid>,
        start: Option<Start>,
        status: Option<u16>,
        refusal: Option<Box<Refusal>>,
        /// What the change was for, when the command gave its name.
        named: Option<Uuid>,
        /// The version that it was for, when the command looked it up.
        version: Option<u64>,
        /// The generation that a rollback chose itself. A repeat would choose
        /// another one, because a rollback changes which are kept.
        to: Option<u64>,
        /// Where it was, when the command gave no ID for that.
        led: Box<Led>,
    },
    /// Mistakes in a stack file: each line, and the message with its place.
    StackFile {
        problems: Vec<(usize, String)>,
    },
    /// The plan was printed and cannot be applied.
    StackBlocked,
    /// A plan removes or stops something, and nobody could be asked.
    StackNeedsYes,
    /// A resource to export that the project does not have.
    StackMissing(String),
    /// A stack was applied up to this resource.
    StackStopped {
        item: String,
        reason: String,
        retry: bool,
        /// What the next run needs to finish a removal that was begun.
        remove: Option<String>,
        /// What has to be deleted by hand, because the next run cannot find it,
        /// and what that run must then leave out.
        delete: Option<(Uuid, Option<String>)>,
        /// The service may be stopped now.
        down: bool,
        cause: Option<Box<Failure>>,
    },
}

impl Failure {
    /// The same failure of a change to the resource that a name led to.
    fn of(mut self, resource: Option<Uuid>, looked_up: Option<u64>) -> Self {
        if let Self::Uncertain { named, version, .. } = &mut self {
            *named = resource;
            *version = looked_up;
        }
        self
    }

    /// The same failure of a rollback that chose where to go back to.
    fn going_back_to(mut self, generation: Option<u64>) -> Self {
        if let Self::Uncertain { to, .. } = &mut self {
            *to = generation;
        }
        self
    }

    /// The same failure of a change in the place that names led to.
    fn within(mut self, place: Led) -> Self {
        if let Self::Uncertain { led, .. } = &mut self {
            **led = place;
        }
        self
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Command(code) => *code,
            Self::UpgradePreviewIncomplete(_) => 9,
            Self::Machine(receipt) => match receipt["outcome"].as_str() {
                Some("undelivered") => 7,
                _ => 5,
            },
            Self::UnknownName { .. } => 4,
            Self::Network
            | Self::Certificate(_)
            | Self::ControlLeader(_)
            | Self::Unreachable(_) => 7,
            Self::Local(_)
            | Self::Guide(_)
            | Self::Image(_)
            | Self::Direct(_)
            | Self::SharedName { .. }
            | Self::Simulator(_)
            | Self::StackFile { .. } => 2,
            Self::StackBlocked | Self::StackNeedsYes | Self::StackStopped { cause: None, .. } => 5,
            Self::StackMissing(_) => 4,
            Self::StackStopped {
                cause: Some(cause), ..
            } => cause.exit_code(),
            Self::Uncertain { .. } => 8,
            Self::Unsettled { .. } => 10,
            Self::Api(refusal)
            | Self::LastProjectAdmin(refusal)
            | Self::Setting { refusal, .. }
            | Self::AdminRoleRefused(refusal)
            | Self::CurrentVersion { refusal, .. } => match refusal.status {
                401 | 403 => 3,
                404 | 410 => 4,
                409 | 412 | 428 => 5,
                429 => 6,
                500..=599 => 7,
                _ => 2,
            },
        }
    }

    pub fn json(&self) -> Value {
        match self {
            Self::Api(refusal)
            | Self::LastProjectAdmin(refusal)
            | Self::AdminRoleRefused(refusal) => refusal.json(),
            Self::UpgradePreviewIncomplete(report) => report.clone(),
            Self::Setting { refusal, allowed } => {
                let mut problem = refusal.json();
                problem["allowed"] = json!(allowed);
                problem
            }
            Self::Machine(receipt) => json!({
                "code": "machine_not_changed", "title": self.to_string(), "outcome": receipt["outcome"],
            }),
            Self::CurrentVersion { refusal, version } => {
                let mut problem = refusal.json();
                problem["etag"] = json!(format!("\"{version}\""));
                problem
            }
            Self::ControlLeader(address) => {
                json!({"code": "control_leader_required", "leader": address})
            }
            Self::UnknownName { .. } => json!({"code": "not_found", "title": self.to_string()}),
            Self::SharedName { ids, .. } => {
                json!({"code": "ambiguous_name", "title": self.to_string(), "ids": ids})
            }
            Self::Unsettled { id, cause, .. } => json!({
                "code": "wait_ended",
                "title": self.to_string(),
                "resourceId": id,
                "cause": cause.as_ref().map(|cause| cause.json()),
            }),
            Self::Network | Self::Unreachable(_) => {
                json!({"code": "network_error", "title": self.to_string()})
            }
            Self::Certificate(_) => {
                json!({"code": "certificate_refused", "title": self.to_string()})
            }
            Self::Uncertain {
                operation_id,
                start,
                status,
                refusal,
                named,
                led,
                version,
                to,
            } => {
                let mut problem = json!({
                    "code": "outcome_unknown", "title": self.to_string(), "operationId": operation_id,
                    "status": status, "apiCode": refusal.as_ref().map(|refusal| refusal.code.as_str()),
                });
                match start {
                    Some(Start::Machine(id)) => problem["bootId"] = json!(id),
                    Some(Start::Service(id)) => problem["startId"] = json!(id),
                    None => {}
                }
                if let Some(id) = named {
                    problem["resourceId"] = json!(id);
                }
                if let Some(id) = led.organisation {
                    problem["organisationId"] = json!(id);
                }
                if let Some(id) = led.project {
                    problem["projectId"] = json!(id);
                }
                if let Some(version) = version {
                    problem["version"] = json!(version);
                }
                if let Some(generation) = to {
                    problem["to"] = json!(generation);
                }
                problem
            }
            Self::StackFile { problems } => json!({
                "code": "invalid_stack_file",
                "title": "The stack file has mistakes",
                "problems": problems
                    .iter()
                    .map(|(line, message)| json!({"line": line, "message": message}))
                    .collect::<Vec<_>>(),
            }),
            Self::StackBlocked => json!({"code": "stack_blocked", "title": self.to_string()}),
            Self::StackMissing(_) => {
                json!({"code": "stack_resource_missing", "title": self.to_string()})
            }
            Self::StackNeedsYes => json!({"code": "stack_needs_yes", "title": self.to_string()}),
            Self::StackStopped {
                item,
                remove,
                delete,
                down,
                cause,
                ..
            } => {
                let title = self.to_string();
                let cause = cause.as_deref().map(|cause| {
                    let mut problem = cause.json();
                    if matches!(cause, Self::Uncertain { .. }) {
                        // Continue the stack with its own instructions. Its
                        // individual operation ID is diagnostic only here.
                        problem["title"] = json!(&title);
                    }
                    problem
                });
                json!({
                    "code": "stack_stopped",
                    "title": title,
                    "resource": item,
                    "nextRunNeeds": remove,
                    "deleteById": delete.as_ref().map(|(id, _)| id),
                    "mayBeStopped": down,
                    "cause": cause,
                })
            }
            _ => json!({"code": "local_error", "title": self.to_string()}),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(refusal) => refusal.fmt(out),
            Self::UpgradePreviewIncomplete(report) => {
                let pretty = serde_json::to_string_pretty(report).map_err(|_| fmt::Error)?;
                out.write_str(&pretty)
            }
            Self::Machine(receipt) => out.write_str(
                receipt["message"]
                    .as_str()
                    .unwrap_or("the machine gave an answer that this version does not know"),
            ),
            Self::LastProjectAdmin(refusal) => write!(
                out,
                "A project needs at least one admin ({}). Make someone else an admin first.",
                refusal.code
            ),
            Self::Setting { refusal, allowed } => write!(out, "{refusal}. Allowed: {allowed}"),
            Self::AdminRoleRefused(refusal) => write!(
                out,
                "{refusal}. A daemon that is not upgraded yet does not know the admin role. Until you upgrade it, make this change with the CLI of its own release."
            ),
            Self::CurrentVersion { refusal, version } => {
                write!(out, "{refusal}. Current ETag: \"{version}\"")
            }
            Self::ControlLeader(address) => write!(
                out,
                "Retry on control leader {address} (control_leader_required)"
            ),
            Self::Local(message) => out.write_str(message),
            Self::Unreachable(address) => write!(
                out,
                "no answer from {address} that proves to be this machine. It may be off or have \
                 another address, or it no longer knows the key on this computer"
            ),
            Self::Guide(message) | Self::Unsettled { message, .. } => out.write_str(message),
            Self::UnknownName { kind, name } => write!(
                out,
                "No {kind} in this project is named {name:?}. Check the name in the list, or give the ID."
            ),
            Self::SharedName { kind, name, ids } => {
                write!(
                    out,
                    "{} {kind}s in this project are named {name:?}. Give the ID of the one you mean:",
                    ids.len()
                )?;
                ids.iter().try_for_each(|id| write!(out, " {id}"))
            }
            Self::Image(message) | Self::Direct(message) | Self::Simulator(message) => {
                out.write_str(message)
            }
            Self::Command(code) => write!(out, "the command ended with code {code}"),
            Self::StackFile { problems } => {
                for (index, (_, message)) in problems.iter().enumerate() {
                    if index > 0 {
                        out.write_str("\n")?;
                    }
                    out.write_str(message)?;
                }
                Ok(())
            }
            Self::StackBlocked => out.write_str("Nothing was changed."),
            Self::StackMissing(item) => write!(out, "this project has no {item}"),
            Self::StackNeedsYes => out.write_str(
                "Nothing was changed. This removes something, stops it for a while, or takes \
                 a volume from it. Look at the plan, and add --yes to do it.",
            ),
            Self::StackStopped {
                item,
                reason,
                retry,
                remove,
                delete,
                down,
                ..
            } => {
                if !retry {
                    return out.write_str(reason);
                }
                write!(out, "Stopped at {item}: {reason}. ")?;
                if *down {
                    write!(out, "The {item} may not be running now. ")?;
                }
                if let Some((id, without)) = delete {
                    write!(
                        out,
                        "What was done before it stays. Nothing manages the {item} now, and the \
                         next run cannot remove it. Look at {id} and delete it by that ID. Then \
                         run the same command again"
                    )?;
                    if let Some(flag) = without {
                        write!(out, " without {flag}")?;
                    }
                    return out.write_str(" to continue.");
                }
                out.write_str("What was done before it stays. Run the same command again")?;
                if let Some(flag) = remove {
                    write!(out, " with {flag}")?;
                }
                out.write_str(" to continue.")
            }
            Self::Network => out.write_str("could not complete request to Canaveral"),
            Self::Certificate(problem) => out.write_str(match problem {
                CertificateProblem::Untrusted => {
                    "the server's certificate is not the one that this cluster should have, so \
                     nothing was sent. If the cluster got a new certificate, ask its admin for a \
                     new connection link"
                }
                CertificateProblem::OtherAddress => {
                    "the server's certificate is for another address, so nothing was sent. Use an \
                     address that the certificate names"
                }
                CertificateProblem::OutOfDate => {
                    "the server's certificate has expired or is not valid yet, so nothing was sent. \
                     Check this computer's clock, then ask the cluster's admin to renew it"
                }
            }),
            Self::Uncertain {
                operation_id,
                start,
                status,
                refusal,
                named,
                led,
                version,
                to,
            } => {
                match (refusal, status) {
                    (Some(refusal), _) => write!(out, "Canaveral answered {refusal}")?,
                    (None, Some(status)) => write!(out, "Canaveral answered with status {status}")?,
                    (None, None) => out.write_str("Canaveral did not answer")?,
                }
                out.write_str(" before it confirmed the change, so the change may have been applied (outcome_unknown). ")?;
                let Some(operation) = operation_id else {
                    return out.write_str("Read the current state before you repeat it.");
                };
                out.write_str("Repeat the same command with ")?;
                if let Some(id) = named {
                    write!(out, "the ID {id} instead of a name, ")?;
                }
                if let Some(version) = version {
                    write!(out, "--version {version}, ")?;
                }
                if let Some(generation) = to {
                    write!(out, "--to {generation}, ")?;
                }
                match start {
                    Some(start) => write!(
                        out,
                        "--operation-id {operation} {start}: the machine then does it at most once."
                    ),
                    None => write!(
                        out,
                        "--operation-id {operation} within 24 hours: Canaveral then applies it at most once and reports the outcome."
                    ),
                }?;
                match (led.organisation, led.project) {
                    (Some(organisation), Some(project)) => write!(
                        out,
                        " In that command, give the organisation as {organisation} and the project as {project}."
                    ),
                    (Some(id), None) => write!(out, " In that command, give the organisation as {id}."),
                    (None, Some(id)) => write!(out, " In that command, give the project as {id}."),
                    (None, None) => Ok(()),
                }
            }
        }
    }
}

impl From<ConfigError> for Failure {
    fn from(error: ConfigError) -> Self {
        Self::Local(match error {
            ConfigError::InvalidOrigin => {
                "API address must be an HTTPS origin or a loopback HTTP origin"
            }
            ConfigError::InvalidCaCertificate => "invalid HTTPS CA certificate",
            ConfigError::Unavailable => return Self::Network,
        })
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        Self::Local(match error {
            StoreError::NotSignedIn => return Self::Api(Refusal::unauthenticated()),
            StoreError::UnreadableSession => "could not read user-only session file",
            StoreError::InvalidSession => "invalid session file",
            StoreError::WrongOrigin => "session file is invalid for this API origin",
            StoreError::UnwritableSession => "could not write user-only session file",
            StoreError::UnremovableSession => "could not remove session file",
            StoreError::NoHome => "HOME is unset",
            StoreError::UnreadableCredential => "could not read user-only credential file",
            StoreError::UnreadableCaCertificate => "could not read HTTPS CA certificate",
            StoreError::UnsafeDirectory => {
                "another user can change the directory of the session or profile"
            }
            StoreError::Busy => "another Canaveral program is changing the sign-in; try again",
            StoreError::InvalidProfileName => {
                "a profile name is 1 to 64 lowercase letters, digits, - or _"
            }
            StoreError::UnreadableProfile => "could not read user-only profile",
            StoreError::UnwritableProfile => "could not write user-only profile",
            StoreError::InvalidClusterName => "a cluster's name is 1 to 64 visible characters",
            StoreError::ClusterNameTaken => {
                "another saved cluster has this name. Make sure that this one is not a copy, then \
                 give it a name of your own with --name"
            }
            StoreError::ClusterChanged => {
                "this cluster is already saved with another address or certificate. If you did not \
                 expect that, ask its admin first. Then repeat the command with --replace and sign \
                 in again"
            }
        })
    }
}

/// The API's refusal, if this version knows its stable code.
fn refusal(error: &Error) -> Option<Refusal> {
    let reply = error.api_error()?;
    let code = reply.problem.code.clone();
    if matches!(code, ErrorCode::Unknown(_)) {
        return None;
    }
    Some(Refusal {
        status: error.status().unwrap_or(reply.status),
        title: reply
            .problem
            .title
            .clone()
            .unwrap_or_else(|| code.to_string()),
        field: reply.problem.field.clone(),
        detail: reply.problem.detail.clone(),
        code,
    })
}

/// Whether the address refused the connection, so the request never left.
fn nothing_listens(error: &Error) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(error) = source {
        let io = error.downcast_ref::<std::io::Error>();
        if io.is_some_and(|io| io.kind() == ErrorKind::ConnectionRefused) {
            return true;
        }
        source = error.source();
    }
    false
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        if let Some(problem) = error.certificate_problem() {
            return Self::Certificate(problem);
        }
        if let Error::UncertainMutation(uncertain) = &error {
            let lost = uncertain.reason == UncertainReason::Transport
                && (uncertain.api_error.is_some() || !nothing_listens(&uncertain.cause));
            if lost
                || matches!(
                    uncertain.reason,
                    UncertainReason::Server | UncertainReason::Timeout | UncertainReason::Refused
                )
            {
                return Self::Uncertain {
                    // Sign-in, setup and sign-out cannot be repeated with their ID.
                    operation_id: uncertain.operation_id.filter(|_| uncertain.can_retry()),
                    start: None,
                    status: uncertain.cause.status(),
                    refusal: refusal(&error).map(Box::new),
                    named: None,
                    led: Box::default(),
                    version: None,
                    to: None,
                };
            }
        }
        let (Some(refusal), Some(reply)) = (refusal(&error), error.api_error()) else {
            return Self::Network;
        };
        match (reply.status, reply.version, reply.leader) {
            (412, Some(version), _) => Self::CurrentVersion { refusal, version },
            (_, _, Some(leader)) if refusal.code == ErrorCode::ControlLeaderRequired => {
                Self::ControlLeader(leader)
            }
            _ => Self::Api(refusal),
        }
    }
}

const LOCAL_API: &str = "http://127.0.0.1:8080";

fn local_api() -> Url {
    LOCAL_API.parse().expect("a URL")
}

/// `saved` is the CA certificate of a profile, which `--ca-cert` overrides.
fn connect(
    url: Url,
    ca_cert: Option<&Path>,
    saved: Option<Vec<u8>>,
    adjust: fn(&mut ClientOptions),
) -> Result<CanaveralClient, Failure> {
    let mut options = ClientOptions::new(ApiOrigin::new(url)?, Credentials::anonymous());
    if options.origin.is_https() {
        // Without either the cluster has a certificate of a public authority.
        options.ca_certificate = match ca_cert {
            Some(path) => Some(read_ca_certificate(path)?),
            None => saved,
        };
    }
    adjust(&mut options);
    Ok(CanaveralClient::new(options)?)
}

const STORE_RETRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone)]
struct Api {
    client: CanaveralClient,
    store: SessionStore,
    operation_id: Option<Uuid>,
    /// Where the profile keeps the chosen organisation and project. A single
    /// session file has none.
    context: Option<ContextFile>,
    /// Where names and that choice led this command.
    led: Arc<Mutex<Led>>,
    /// Whether a person reads the result, for whom a list may read more.
    person: bool,
    /// This is one machine, which knows the key of the operator.
    direct: bool,
}

/// The profile that a command signs in to.
struct Signing {
    profiles: ProfileStore,
    name: ProfileName,
    ca_certificate: Option<Vec<u8>>,
}

impl Signing {
    /// Only a named profile supplies its address, so a person who names none
    /// keeps the default of earlier versions. An address that the default
    /// profile signed in to keeps the certificate that it trusted there: its
    /// session must not go to whoever else has a certificate for that name.
    fn open(
        profiles: ProfileStore,
        name: ProfileName,
        named: bool,
        api: Option<Url>,
    ) -> Result<(Option<Url>, Self), Failure> {
        let saved = match &api {
            _ if named => profiles.get(&name)?,
            Some(api) if api.scheme() == "https" => {
                let origin = ApiOrigin::new(api.clone())?;
                profiles.get(&name)?.filter(|saved| saved.origin == origin)
            }
            _ => None,
        };
        let url = api.or_else(|| saved.as_ref()?.origin.to_string().parse().ok());
        let signing = Self {
            ca_certificate: saved.and_then(|profile| profile.ca_certificate),
            profiles,
            name,
        };
        Ok((url, signing))
    }

    /// The account that the profile signed in to last. Another address is
    /// another cluster, where that account does not exist.
    fn last_account(&self, origin: &ApiOrigin) -> Result<Option<Uuid>, Failure> {
        let saved = self.profiles.get(&self.name)?;
        Ok(saved
            .filter(|saved| saved.origin == *origin)
            .and_then(|saved| saved.account))
    }
}

impl Api {
    fn open(
        url: Url,
        store: SessionStore,
        operation_id: Option<Uuid>,
        ca_cert: Option<&Path>,
        saved: Option<Vec<u8>>,
    ) -> Result<Self, Failure> {
        let client = connect(url, ca_cert, saved, |options| {
            options.read_retries = 0;
            options.mutation_retries = 0;
        })?
        .with_store_retry_window(STORE_RETRY_WINDOW);
        Ok(Self {
            client,
            store,
            operation_id,
            context: None,
            led: Arc::default(),
            person: false,
            direct: false,
        })
    }

    fn session(&self) -> Result<Credentials, Failure> {
        Ok(self.store.load(self.client.origin())?)
    }

    /// Send a call with the stored session.
    async fn send<R: 'static>(&self, call: Call<R>) -> Result<Value, Failure> {
        if self.direct {
            return self.send_signed_out(call).await;
        }
        self.send_signed_out(call.credentials(self.session()?))
            .await
    }

    async fn send_signed_out<R: 'static>(&self, call: Call<R>) -> Result<Value, Failure> {
        // The command prints the JSON as the API sent it.
        let call = call.untyped();
        let call = match self.operation_id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let response = call
            .await
            .map_err(|error| Failure::from(error).within(self.led()))?;
        let mut value = match response.data {
            Value::Null if response.status == 204 => return Ok(json!({})),
            Value::Null => return Err(Failure::Network),
            value => value,
        };
        // Organisation versions are transport metadata. Make them available to
        // CLI callers, which supply the version when they edit an organisation.
        if let (Some(version), Some(object)) = (response.version, value.as_object_mut()) {
            object.entry("version").or_insert(json!(version));
        }
        Ok(value)
    }
}

fn secret(file: Option<&Path>, prompt: &str) -> Result<Secret, Failure> {
    match file {
        Some(file) => Ok(read_credential(file)?),
        None => rpassword::prompt_password(prompt)
            .map(Secret::new)
            .map_err(|_| local("could not read secret from terminal")),
    }
}

fn token(kind: CredentialKind) -> Result<Secret, Failure> {
    generate_credential(kind).map_err(|_| local("could not generate credentials"))
}

/// The API as a command reaches it, with the stored sign-in, and the profile
/// that holds it. A single session file has none.
fn open(
    url: Option<Url>,
    session_file: Option<PathBuf>,
    profile: Option<&str>,
    ca_cert: Option<&Path>,
    operation_id: Option<Uuid>,
) -> Result<(Api, Option<Signing>), Failure> {
    let (store, url, signing) = match session_file {
        Some(file) => (SessionStore::new(file), url, None),
        None => {
            let profiles = ProfileStore::shared()?;
            let name = match profile {
                Some(name) => ProfileName::new(name)?,
                None => ProfileName::default_profile(),
            };
            let (url, signing) = Signing::open(profiles, name, profile.is_some(), url)?;
            (signing.profiles.session(&signing.name), url, Some(signing))
        }
    };
    let saved = signing
        .as_ref()
        .and_then(|signing| signing.ca_certificate.clone());
    let url = url.unwrap_or_else(local_api);
    let mut api = Api::open(url, store, operation_id, ca_cert, saved)?;
    api.context = signing
        .as_ref()
        .map(|signing| ContextFile::new(&signing.profiles, &signing.name));
    Ok((api, signing))
}

pub async fn run(args: Args) -> Result<Option<Value>, Failure> {
    if let Operation::Mcp(options) = args.command {
        let url = args.api.unwrap_or_else(local_api);
        let api = connect(url, args.ca_cert.as_deref(), None, mcp::limits)?;
        mcp::run(api, options).await?;
        return Ok(None);
    }
    if let Operation::Os { command } = args.command {
        return command.run_offline().map(Some);
    }
    if let Operation::RecoveryKey { command } = &args.command {
        if let Some(result) = command.run_offline() {
            return result.map(Some);
        }
    }
    if let Operation::Completion { shell } = args.command {
        return shell.print().map(|()| None);
    }
    if let Operation::Backup { command } = &args.command {
        return command.run().map(Some);
    }
    if let Operation::Cluster {
        command: link::Cluster::Connect(connect),
    } = args.command
    {
        return connect.run().await.map(Some);
    }
    let given = vm::Given {
        api: args.api.clone(),
        session_file: args.session_file.clone(),
        profile: args.profile.clone(),
        ca_cert: args.ca_cert.clone(),
    };
    if let Operation::Node {
        direct: Some(address),
        command,
    } = args.command
    {
        return command
            .run_direct(address, args.operation_id)
            .await
            .map(Some);
    }
    let elsewhere = args.api.is_some()
        || args.ca_cert.is_some()
        || args.session_file.is_some()
        || args.profile.is_some();
    let (mut api, signing) = open(
        args.api,
        args.session_file,
        args.profile.as_deref(),
        args.ca_cert.as_deref(),
        args.operation_id,
    )?;
    api.person = matches!(Format::detect(args.output), Format::Person(_));
    if api.person {
        api.client = api.client.with_store_retry_notice(report_store_retry);
    }
    let client = &api.client;
    let result = match args.command {
        Operation::Use(command) => command.run(&api).await?,
        Operation::Mcp(_)
        | Operation::Backup { .. }
        | Operation::Completion { .. }
        | Operation::Os { .. } => unreachable!(),
        Operation::Node { command, .. } => command.run(&api).await?,
        Operation::NodeDefaults { command } => command.run(&api).await?,
        Operation::JoinToken { command } => command.run(&api).await?,
        Operation::Settings { command } => command.run(&api).await?,
        Operation::Plugins => plugins::list(&api).await?,
        Operation::Setup {
            credential_file,
            password_file,
            display_name,
            accept,
            recovery_key_file,
            recovery_public_key,
        } => {
            let new_key = match recovery_public_key {
                Some(text) => recovery_key::NewKey::Public(recovery_key::parse_public_key(&text)?),
                None => recovery_key::NewKey::File(recovery_key_file.clone()),
            };
            if recovery_key_file
                .as_ref()
                .is_some_and(|path| path.symlink_metadata().is_ok())
            {
                return Err(local(
                    "the recovery key file already exists; choose another path",
                ));
            }
            let credential = secret(credential_file.as_deref(), "Setup credential: ")?;
            let account_id = setup_account_id(credential.expose())
                .map_err(|_| Failure::Api(Refusal::invalid_credentials()))?;
            let result = if accept {
                let body = json!({"token": credential.expose()});
                api.send(client.redeem_setup(Body::raw(body))).await
            } else {
                let password = secret(password_file.as_deref(), "New password: ")?;
                let body = json!({
                    "token": credential.expose(), "displayName": display_name,
                    "password": password.expose(),
                });
                let result = api
                    .send_signed_out(client.redeem_setup(Body::raw(body)))
                    .await;
                if matches!(
                    result,
                    Err(Failure::Network
                        | Failure::Api(Refusal {
                            code: ErrorCode::Unavailable,
                            ..
                        })
                        | Failure::Uncertain { .. })
                ) {
                    eprintln!("Setup status is uncertain. Login ID: {account_id}");
                }
                match result {
                    Ok(account) if account.get("operator") == Some(&Value::Bool(true)) => Ok(
                        operator_recovery_key(&api, account, account_id, &password, new_key).await,
                    ),
                    other => other,
                }
            };
            let account = result?;
            if api.person && std::io::stderr().is_terminal() && !accept {
                let options = if elsewhere {
                    ", with the same --api, --ca-cert, --profile or --session-file"
                } else {
                    ""
                };
                eprintln!("Next, sign in{options}: canaveral login {account_id}");
            }
            account
        }
        Operation::Login {
            account_id,
            password_file,
        } => {
            let (account_id, prompt) = match account_id {
                Some(id) => (id, "Password: ".to_owned()),
                None => {
                    let last = signing
                        .as_ref()
                        .map_or(Ok(None), |it| it.last_account(client.origin()))?
                        .ok_or(local(
                            "this profile has not signed in here before. Give the account ID that \
                         `canaveral setup` printed",
                        ))?;
                    (last, format!("Password of account {last}: "))
                }
            };
            let password = secret(password_file.as_deref(), &prompt)?;
            let body = json!({
                "accountId": account_id, "password": password.expose(), "delivery": "bearer",
            });
            let result = api
                .send_signed_out(client.sign_in(Uuid::new_v4(), Body::raw(body)))
                .await?;
            let token = result
                .get("token")
                .and_then(Value::as_str)
                .filter(|token| CredentialKind::Session.check(token).is_ok())
                .ok_or(Failure::Network)?;
            if let Some(signing) = &signing {
                // The certificate that this sign-in trusted, for the next one.
                let ca_certificate = match (&args.ca_cert, client.origin().is_https()) {
                    (Some(path), true) => Some(read_ca_certificate(path)?),
                    (None, true) => signing.ca_certificate.clone(),
                    (_, false) => None,
                };
                signing.profiles.signed_in(
                    &signing.name,
                    client.origin(),
                    account_id,
                    ca_certificate,
                    token,
                )?;
            } else {
                api.store.save(client.origin(), token)?;
            }
            result.get("session").cloned().ok_or(Failure::Network)?
        }
        Operation::Device { command } => match command {
            Device::List => api.send(client.list_client_devices()).await?,
            Device::Remove { device, account } => {
                if let Some(account) = account {
                    api.send(client.remove_account_client_device(account, device))
                        .await?
                } else {
                    let account = api
                        .send(client.get_me())
                        .await?
                        .get("account")
                        .and_then(|value| value.get("id"))
                        .and_then(serde_json::Value::as_str)
                        .and_then(|text| Uuid::parse_str(text).ok())
                        .ok_or(Failure::Network)?;
                    let result = api.send(client.remove_client_device(device)).await?;
                    api.store
                        .forget_client_device(client.origin(), account, device)?;
                    result
                }
            }
        },
        Operation::Logout => {
            let session = match api.session() {
                Err(Failure::Api(Refusal {
                    code: ErrorCode::Unauthenticated,
                    ..
                })) => return Ok(Some(json!({}))),
                session => session?,
            };
            let sign_out = client.sign_out().credentials(session.clone());
            match api.send_signed_out(sign_out).await {
                Ok(_)
                | Err(Failure::Api(Refusal {
                    code: ErrorCode::Unauthenticated,
                    ..
                })) => {
                    // Another program may have signed in again meanwhile.
                    api.store.forget(&session)?;
                    json!({})
                }
                Err(error) => return Err(error),
            }
        }
        Operation::RecoveryKey { command } => command.run(&api).await?,
        Operation::Whoami => api.send(client.get_me()).await?,
        Operation::Account { command } => command.run(&api).await?,
        Operation::Operator { command } => command.run(&api).await?,
        Operation::Installation { command } => command.run(&api).await?,
        Operation::Placement(placement) => placement.run(&api).await?,
        Operation::Priority { command } => command.run(&api).await?,
        Operation::Queue => api.send(client.get_ephemeral_queue()).await?,
        Operation::Environment { place, command } => {
            let scope = place.resolve(&api).await?;
            match command.run(&api, scope.organisation, scope.project).await? {
                Some(value) => value,
                None => return Ok(None),
            }
        }
        // Without a project this is the cluster, also when `use` chose one.
        Operation::Work { project: None, .. } => api.send(client.get_work_queue()).await?,
        Operation::Work {
            organisation,
            project,
        } => {
            let place = Place {
                organisation,
                project,
            };
            let scope = place.resolve(&api).await?;
            api.send(client.get_project_work_queue(scope.organisation, scope.project))
                .await?
        }
        Operation::Simulator { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::UpgradePreview { organisation } => {
            upgrade_preview::run(&api, organisation).await?
        }
        Operation::Openapi => api.send(client.get_open_api()).await?,
        Operation::Cluster {
            command: link::Cluster::Link(link),
        } => {
            let trusted = match (&args.ca_cert, &signing) {
                (Some(path), _) => Some(read_ca_certificate(path)?),
                (None, Some(signing)) => signing.ca_certificate.clone(),
                (None, None) => None,
            };
            link.run(&api, trusted, signing.as_ref(), CanaveralClient::new)
                .await?
        }
        Operation::Cluster { .. } => unreachable!(),
        Operation::Status if api.person => overview::read(&api).await?,
        Operation::Status => {
            let installation = api.send(client.get_installation()).await?;
            let nodes = api.send(client.list_nodes(ListOptions::default())).await?;
            let diagnostics = api.send(client.get_installation_diagnostics()).await?;
            json!({"installation": installation, "nodes": nodes["items"], "diagnostics": diagnostics})
        }
        Operation::Org { command } => command.run(&api).await?,
        Operation::Member {
            organisation,
            project,
            command,
        } => {
            let organisation = context::organisation(&api, organisation.as_ref()).await?;
            let project = match &project {
                Some(project) => Some(context::project_id(&api, organisation, project).await?),
                None => None,
            };
            let explain =
                project.is_some() && command.sets_role() && !matches!(args.output, Output::Json);
            let member = command.run(&api, organisation, project).await?;
            // On stderr, so the member stays the only thing on stdout.
            if let Some(note) = explain.then(|| resources::role_note(&member)).flatten() {
                eprintln!("{note}");
            }
            member
        }
        Operation::Project {
            organisation,
            command,
        } => {
            let organisation = context::organisation(&api, organisation.as_ref()).await?;
            command.run(&api, organisation).await?
        }
        Operation::App { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Model { command } => command.run(&api).await?,
        Operation::Image { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Database { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Volume { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Secret { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Ingress { command } => command.run(&api).await?,
        Operation::Service {
            scope,
            command: ingress_client::Service::Logs(options),
        } => {
            let scope = scope.resolve(&api).await?;
            let mut out = std::io::stdout().lock();
            let mut notices = std::io::stderr();
            options
                .run(&api, scope, args.output, &mut out, &mut notices)
                .await?;
            return Ok(None);
        }
        Operation::Service {
            scope,
            command: ingress_client::Service::Common(command),
        } => {
            let scope = scope.resolve(&api).await?;
            command
                .run(
                    &api,
                    scope.organisation,
                    scope.project,
                    permanent::Kind::Service,
                )
                .await?
        }
        Operation::Connect(connect) => {
            connect.run(&api, args.output).await?;
            return Ok(None);
        }
        Operation::Vm { scope, command } => {
            let scope = scope.resolve(&api).await?;
            command
                .run(&api, scope.organisation, scope.project, &given)
                .await?;
            return Ok(None);
        }
        Operation::Usage(usage) => usage.run(&api).await?,
        Operation::Permanent {
            place,
            kind,
            command,
        } => {
            let scope = place.resolve(&api).await?;
            permanent::Command::from(command)
                .run(&api, scope.organisation, scope.project, kind)
                .await?
        }
        Operation::Key { place, command } => {
            let scope = place.resolve(&api).await?;
            command.run(&api, scope.organisation, scope.project).await?
        }
        Operation::Stack { place, command } => {
            let scope = place.resolve(&api).await?;
            let format = Format::detect(args.output);
            return command
                .run(&api, scope.organisation, scope.project, format)
                .await;
        }
    };
    Ok(Some(result))
}

fn report_store_retry(operation_id: Option<Uuid>) {
    use std::io::Write;
    let mut stderr = std::io::stderr().lock();
    let _ = match operation_id {
        Some(id) => writeln!(stderr, "Store unavailable. Retrying operation {id}"),
        None => writeln!(stderr, "Store unavailable. Retrying the read"),
    };
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn subcommand_inventory() {
        fn collect(command: &clap::Command, prefix: &str, paths: &mut Vec<String>) {
            for subcommand in command.get_subcommands() {
                let name = subcommand.get_name();
                let path = if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix} {name}")
                };
                collect(subcommand, &path, paths);
                paths.push(path);
            }
        }

        let command = super::Args::command();
        let mut paths = Vec::new();
        collect(&command, "", &mut paths);
        println!("CORE_CLI_SUBCOMMANDS={}", serde_json::json!(paths));
        let flags: Vec<_> = command
            .get_arguments()
            .filter_map(|arg| {
                arg.get_long()
                    .filter(|name| *name == "state-format-version")
            })
            .map(|name| format!("--{name}"))
            .chain(
                ["install", "uninstall"]
                    .into_iter()
                    .filter_map(|name| command.find_subcommand(name))
                    .flat_map(|subcommand| {
                        subcommand
                            .get_arguments()
                            .filter(|arg| !arg.is_global_set())
                            .filter_map(|arg| arg.get_long())
                            .map(|flag| format!("{} --{flag}", subcommand.get_name()))
                    }),
            )
            .collect();
        println!("CORE_INSTALLER_CLI_FLAGS={}", serde_json::json!(flags));
    }
}

/// A CLI that talks to an API in memory, signed in.
#[cfg(test)]
fn fake_api(fake: &canaveral_sdk::testing::FakeApi, directory: &Path) -> Api {
    let origin = ApiOrigin::new("http://localhost".parse().unwrap()).unwrap();
    let mut options = ClientOptions::new(origin, Credentials::anonymous());
    options.read_retries = 0;
    options.mutation_retries = 0;
    let api = Api {
        client: fake
            .client_with(options)
            .with_store_retry_window(STORE_RETRY_WINDOW),
        store: SessionStore::new(directory.join("session.json")),
        operation_id: None,
        context: None,
        led: Arc::default(),
        person: false,
        direct: false,
    };
    let token = generate_credential(CredentialKind::Session).unwrap();
    api.store.save(api.client.origin(), token.expose()).unwrap();
    api
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test(start_paused = true)]
    async fn a_short_store_outage_retries_the_exact_write_and_read() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let operation = "editOrganisation";
        for _ in 0..2 {
            fake.reply(operation, FakeResponse::problem(503, "unavailable"));
        }
        let edited = json!({"name": "New name"});
        fake.reply(operation, FakeResponse::new(200, edited.clone()));
        let result = api
            .send(
                api.client
                    .edit_organisation(Uuid::new_v4(), 8, Body::raw(edited.clone())),
            )
            .await
            .unwrap();
        assert_eq!(result, edited);
        let requests = fake.requests();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].operation_id.is_some());
        assert_eq!(requests[0].expected_version, Some(8));
        assert!(requests.iter().all(|request| request == &requests[0]));

        fake.reply("getMe", FakeResponse::problem(503, "unavailable"));
        let me = json!({"account": {"id": Uuid::new_v4()}});
        fake.reply("getMe", FakeResponse::new(200, me.clone()));
        assert_eq!(api.send(api.client.get_me()).await.unwrap(), me);
        let requests = fake.requests();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[3], requests[4]);
        assert_eq!(requests[3].operation_id, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_retry_stops_at_a_refusal_and_keeps_the_unknown_outcome() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let create = || {
            api.send(
                api.client
                    .create_organisation(Uuid::new_v4(), Body::raw(json!({}))),
            )
        };
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(503, "unavailable"),
        );
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(403, "permission_denied"),
        );
        let problem = create().await.unwrap_err().json();
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
        assert_eq!(problem["code"], "outcome_unknown");
        assert_eq!(problem["operationId"], json!(requests[0].operation_id));
        assert_eq!(problem["apiCode"], "permission_denied");

        fake.reply(
            "createOrganisation",
            FakeResponse::problem(403, "permission_denied"),
        );
        let problem = create().await.unwrap_err().json();
        assert_eq!(fake.requests().len(), 3);
        assert_eq!(problem["code"], "permission_denied");
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_store_retry_does_not_extend_the_retry_budget() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(503, "unavailable"),
        );
        fake.hang("createOrganisation");
        let started = tokio::time::Instant::now();
        let problem = api
            .send(
                api.client
                    .create_organisation(Uuid::new_v4(), Body::raw(json!({}))),
            )
            .await
            .unwrap_err()
            .json();
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(15));
        let requests = fake.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0], requests[1]);
        assert_eq!(problem["code"], "outcome_unknown");
        assert_eq!(problem["operationId"], json!(requests[0].operation_id));
    }

    #[test]
    fn shared_options_never_replace_the_help_of_a_command() {
        use clap::CommandFactory;
        for command in Args::command().get_subcommands() {
            let about = command.get_about().map(ToString::to_string);
            let about = about.unwrap_or_default();
            assert!(
                !about.contains("fall back"),
                "{}: {about}",
                command.get_name()
            );
        }
    }

    #[test]
    fn an_address_keeps_the_certificate_of_its_sign_in_without_the_option() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileStore::new(directory.path().join("profiles"));
        let ca = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_vec();
        let home = ApiOrigin::new("https://canaveral.example".parse().unwrap()).unwrap();
        for name in ["default", "lab"] {
            let profile = canaveral_sdk::stored::Profile {
                ca_certificate: Some(ca.clone()),
                ..canaveral_sdk::stored::Profile::new(ProfileName::new(name).unwrap(), home.clone())
            };
            profiles.save(&profile).unwrap();
        }
        let open = |named: Option<&str>, api: Option<&str>| {
            let name = ProfileName::new(named.unwrap_or("default")).unwrap();
            let api = api.map(|api| api.parse().unwrap());
            let (url, signing) =
                Signing::open(profiles.clone(), name, named.is_some(), api).unwrap();
            (url.map(|url| url.to_string()), signing.ca_certificate)
        };
        let address = Some("https://canaveral.example/".to_owned());
        assert_eq!(
            open(None, Some("https://canaveral.example")),
            (address.clone(), Some(ca.clone()))
        );
        assert_eq!(open(Some("lab"), None), (address, Some(ca)));
        // Another address is another cluster, and none is the local default.
        let elsewhere = Some("https://other.example/".to_owned());
        assert_eq!(open(None, elsewhere.as_deref()), (elsewhere.clone(), None));
        assert_eq!(open(None, None), (None, None));
    }

    #[tokio::test]
    async fn a_mutation_answered_with_a_server_error_has_an_unknown_outcome() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let create = || {
            api.send(
                api.client
                    .create_organisation(Uuid::new_v4(), Body::raw(json!({}))),
            )
        };

        fake.reply(
            "createOrganisation",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        let failure = create().await.unwrap_err();
        let id = fake.requests()[0].operation_id.unwrap();
        assert_eq!(failure.exit_code(), 8);
        let problem = failure.json();
        assert_eq!(problem["code"], "outcome_unknown");
        assert_eq!(problem["operationId"], json!(id));
        assert_eq!(problem["apiCode"], "unavailable");
        assert_eq!(problem["status"], 503);
        assert!(
            failure
                .to_string()
                .contains(&format!("--operation-id {id}"))
        );

        // A proxy's answer without a problem, and a timeout.
        fake.reply(
            "createOrganisation",
            FakeResponse::new(502, json!("bad gateway")),
        );
        let failure = create().await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["apiCode"].clone()),
            (8, Value::Null)
        );
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(408, "request_timeout"),
        );
        assert_eq!(create().await.unwrap_err().exit_code(), 8);

        // A refusal changed nothing, and a read has no outcome to report.
        fake.reply(
            "createOrganisation",
            FakeResponse::problem(409, "already_exists"),
        );
        let failure = create().await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (5, json!("already_exists"))
        );
        fake.reply(
            "getMe",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        let failure = api.send(api.client.get_me()).await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), failure.json()["code"].clone()),
            (7, json!("unavailable"))
        );

        // Sign-out is never repeated, so there is no ID to repeat it with.
        fake.reply("signOut", FakeResponse::problem(500, "internal"));
        let failure = api.send(api.client.sign_out()).await.unwrap_err();
        assert_eq!(failure.exit_code(), 8);
        assert_eq!(failure.json()["operationId"], Value::Null);
        assert!(
            failure
                .to_string()
                .ends_with("Read the current state before you repeat it.")
        );
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn a_later_operator_gets_no_recovery_key_of_their_own() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(&fake, directory.path());
        let session = generate_credential(CredentialKind::Session).unwrap();
        fake.reply(
            "signIn",
            FakeResponse::new(201, json!({"token": session.expose()})),
        );
        fake.reply(
            "getRecoveryKey",
            FakeResponse::new(200, json!({"fingerprint": "sha256:00"})),
        );
        fake.reply("signOut", FakeResponse::new(204, Value::Null));
        let file = directory.path().join("recovery.txt");
        let account = operator_recovery_key(
            &api,
            json!({"operator": true}),
            Uuid::from_u128(1),
            &Secret::new("a password for this test".into()),
            recovery_key::NewKey::File(Some(file.clone())),
        )
        .await;
        assert_eq!(account, json!({"operator": true}));
        assert!(!file.exists());
        let requests = fake.requests();
        let sent: Vec<_> = requests.iter().map(|r| r.operation.as_str()).collect();
        assert_eq!(sent, ["signIn", "getRecoveryKey", "signOut"]);
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[tokio::test]
    async fn a_run_that_cannot_start_fails_and_leaves_no_request_behind() {
        let run = || {
            let args = "canaveral environment --organisation 00000000-0000-0000-0000-000000000001 \
                --project 00000000-0000-0000-0000-000000000002 run --image small -- true";
            match Args::parse_from(args.split_whitespace()).command {
                Operation::Environment { command, .. } => command,
                _ => panic!("expected an environment command"),
            }
        };
        let directory = tempfile::tempdir().unwrap();
        let state = |state: &str| FakeResponse::new(200, json!({"state": state, "generation": 4}));

        let fake = FakeApi::new();
        let api = fake_api(&fake, directory.path());
        fake.reply("submitEphemeral", state("refused"));
        fake.reply("getEphemeral", state("refused"));
        fake.reply("getEphemeral", state("refused"));
        let failure = run().run(&api, Uuid::nil(), Uuid::nil()).await.unwrap_err();
        assert_eq!(failure.exit_code(), 2);

        // The API fails while the request waits. The request is withdrawn.
        let fake = FakeApi::new();
        let api = fake_api(&fake, directory.path());
        fake.reply("submitEphemeral", state("waiting"));
        fake.reply("getEphemeral", state("waiting"));
        fake.reply(
            "explainEphemeral",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        fake.reply("getEphemeral", state("waiting"));
        fake.reply("cancelEphemeral", state("cancelled"));
        fake.reply("getEphemeral", state("cancelled"));
        let failure = run().run(&api, Uuid::nil(), Uuid::nil()).await.unwrap_err();
        assert_eq!(failure.exit_code(), 7);
        let requests = fake.requests();
        let cancelled = requests
            .iter()
            .filter(|request| request.operation == "cancelEphemeral");
        assert_eq!(cancelled.count(), 1);
    }
}

#[cfg(test)]
mod input_tests {
    use super::decode_known;
    use canaveral_sdk::types::{IngressLimits, VolumeCreate};
    use serde_json::json;

    #[test]
    fn inputs_decode_into_generated_types_and_refuse_unknown_fields() {
        let node = "00000000-0000-0000-0000-000000000001";
        let spec = json!({"sizeBytes": 1024, "placement": {"kind": "local", "nodeId": node}});
        let decoded: VolumeCreate = decode_known(&spec).unwrap();
        assert_eq!(json!(decoded), spec);
        // A field the type does not declare is refused, also inside a union.
        let mut unknown = spec.clone();
        unknown["placement"]["future"] = json!(1);
        assert!(decode_known::<VolumeCreate>(&unknown).is_none());
        unknown = spec.clone();
        unknown["future"] = json!(1);
        assert!(decode_known::<VolumeCreate>(&unknown).is_none());
        assert!(decode_known::<VolumeCreate>(&json!({"sizeBytes": 1024})).is_none());
        // An optional field may be left out or be null.
        let limits = json!({"projectRoutes": 1, "projectConnections": 1, "nodeListeners": 1,
            "nodeConnections": 1, "nodeRefreshesPerFiveSeconds": 1});
        assert!(decode_known::<IngressLimits>(&limits).is_some());
        let mut null = limits.clone();
        null["connectionIdleSeconds"] = json!(null);
        assert!(decode_known::<IngressLimits>(&null).is_some());
    }
}

/// After a new operator's setup, generate the installation recovery key on
/// this machine and register its public key with a short-lived session
/// (D124). Setup has already succeeded, so a failure here only warns.
async fn operator_recovery_key(
    api: &Api,
    mut account: Value,
    account_id: Uuid,
    password: &Secret,
    new_key: recovery_key::NewKey,
) -> Value {
    let given = match &new_key {
        recovery_key::NewKey::Public(public_key) => Some(*public_key),
        recovery_key::NewKey::File(_) => None,
    };
    let body = json!({
        "accountId": account_id, "password": password.expose(), "delivery": "bearer",
    });
    let session = api
        .send_signed_out(api.client.sign_in(Uuid::new_v4(), Body::raw(body)))
        .await
        .and_then(|reply| {
            reply
                .get("token")
                .and_then(Value::as_str)
                .and_then(|token| Credentials::bearer(token.to_owned()).ok())
                .ok_or(Failure::Network)
        });
    // A later operator joins an installation that has its key. A new key file
    // would look like one that recovers it.
    let has_key = match &session {
        Ok(credentials) => {
            let status = api.client.get_recovery_key();
            api.send_signed_out(status.credentials(credentials.clone()))
                .await
                .is_ok()
        }
        Err(_) => false,
    };
    let registered = match &session {
        Ok(_) if has_key => Ok(None),
        Ok(credentials) => recovery_key::create(api, credentials, new_key)
            .await
            .map(Some),
        Err(_) => Err(Failure::Network),
    };
    if let Ok(credentials) = session {
        // The session existed only to register the key.
        let _ = api
            .send_signed_out(api.client.sign_out().credentials(credentials))
            .await;
    }
    match registered {
        Ok(Some(recovery)) => account["recoveryKey"] = recovery,
        Ok(None) => eprintln!(
            "This installation already has a recovery key, so setup made none. \
             The operator who set it up keeps it."
        ),
        Err(failure) => eprintln!(
            "{}",
            recovery_key::setup_unregistered_notice(&failure, given.as_ref())
        ),
    }
    account
}
