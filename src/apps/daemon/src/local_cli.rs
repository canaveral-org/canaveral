use crate::config::{self, Serve};
use canaveral_domain::ErrorCode;
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{fmt, path::PathBuf};

#[derive(Clone, Copy, ValueEnum)]
pub enum Output {
    Text,
    Json,
}

#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
pub struct Args {
    #[arg(long, global = true, value_enum, default_value = "text")]
    pub output: Output,
    #[arg(
        long,
        exclusive = true,
        help = "Print the state format version and exit"
    )]
    state_format_version: bool,
    #[arg(
        long,
        exclusive = true,
        help = "Print the API contract this build serves, as OpenAPI JSON, and exit"
    )]
    openapi: bool,
    #[command(subcommand)]
    command: Option<Operation>,
}

impl Args {
    pub fn has_command(&self) -> bool {
        self.command.is_some() && !self.state_format_version && !self.openapi
    }
}

#[derive(Subcommand)]
enum Operation {
    Serve(Box<Serve>),
    Join(crate::node_enrolment::Join),
    /// Create a public learner request using this enrolled node's local keys.
    ControlRequest {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        system: bool,
        #[arg(long)]
        replication_address: std::net::SocketAddr,
        #[arg(long)]
        enrolment_address: Vec<std::net::SocketAddr>,
    },
    #[cfg(feature = "installer")]
    #[command(flatten)]
    Installer(crate::install_cli::ServiceCommand),
    #[command(about = "Read the pending operator setup credential from its private state file")]
    SetupCredential {
        #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        system: bool,
    },
    #[command(about = "Run the native mesh worker inside its provisioned Linux network namespace")]
    MeshWorker(crate::node_enrolment::mesh::Worker),
    #[command(about = "Fail unless this host's mesh worker answers, also without control")]
    MeshWorkerCheck(crate::node_enrolment::mesh::Check),
    #[command(
        about = "Create or remove the WireGuard link a host gives its mesh network namespace"
    )]
    MeshLink(crate::node_enrolment::mesh::Link),
    #[command(
        about = "Check, set up, close or remove the network a Linux host gives its mesh and project containers"
    )]
    HostNetwork(crate::host_network::HostNetwork),
    #[command(about = "End this Linux host's containers at their deadline, beside its executor")]
    HostKeeper(crate::host_keeper::HostKeeper),
    #[command(
        about = "Check, fetch, run, configure or release the container runtime of a Linux host"
    )]
    HostRuntime(crate::host_runtime::HostRuntime),
    /// Install the pinned tunnel connector on a Linux ingress host.
    #[cfg(target_os = "linux")]
    InstallTunnelConnector {
        #[arg(long, default_value = "canaveral-core")]
        ingress_account: String,
    },
    #[command(about = "Run the independent supervisor for dedicated Linux container executions")]
    HostExecutor(crate::node_enrolment::executor::Worker),
    #[command(
        about = "Fail unless this host's executor can run containers, or waits for its organisation"
    )]
    HostExecutorCheck(crate::node_enrolment::executor::Check),
    #[command(
        about = "Remove the container namespace a previous executor journal left behind, with the executor stopped"
    )]
    HostExecutorClearNamespace(crate::node_enrolment::executor::ClearNamespace),
    #[command(
        about = "Accept this host's control nodes for an executor that serves its daemon on a socket"
    )]
    HostExecutorTrustControl(crate::node_enrolment::executor::TrustControl),
    #[command(about = "Run microVMs on this enrolled Linux worker, as root")]
    MicrovmHost(crate::node_enrolment::microvm::Host),
    #[command(
        about = "Lend this Mac's iPhone and iPad simulators to the cluster, or stop doing so"
    )]
    Simulators(crate::node_enrolment::simulators::Command),
    #[command(about = "Replace this node's local mesh key while the daemon is stopped")]
    MeshRotateLocal {
        #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        system: bool,
    },
    #[command(about = "Export this enrolled host's VM supervisor placement pins")]
    VmPlacement {
        #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        system: bool,
    },
    /// Restore this cluster's lost control node on this machine from a backup.
    /// Stop the daemon first. The machine must have the lost node's addresses.
    Restore(crate::state_backup::Restore),
    Status {
        #[arg(long, required = true)]
        local: bool,
        #[arg(long)]
        system: bool,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        runtime_dir: Option<PathBuf>,
    },
}

#[derive(Debug)]
pub enum Failure {
    Api(ErrorCode),
    Local(&'static str),
    Startup(String),
    Network,
}

impl Failure {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Local(_) | Self::Startup(_) => 2,
            Self::Network => 7,
            Self::Api(code) => match code.status() {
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
            Self::Api(code) => json!(canaveral_domain::Problem::from(*code)),
            Self::Network => json!({"code": "network_error", "title": self.to_string()}),
            _ => json!({"code": "local_error", "title": self.to_string()}),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(code) => write!(out, "{} ({})", code.title(), code.code()),
            Self::Local(message) => out.write_str(message),
            Self::Startup(message) => out.write_str(message),
            Self::Network => out.write_str("could not complete request to Canaveral"),
        }
    }
}

pub async fn run(args: Args) -> Result<Option<Value>, Failure> {
    match args
        .command
        .expect("subcommand validated before starting the runtime")
    {
        Operation::Join(join) => crate::node_enrolment::join(join).await.map(Some),
        Operation::ControlRequest {
            state_dir,
            system,
            replication_address,
            enrolment_address,
        } => {
            let state = config::state_path(system, state_dir)?;
            crate::node_enrolment::BootstrapReplica::learner_request(
                &state,
                replication_address,
                enrolment_address,
            )
            .map(Some)
        }
        #[cfg(feature = "installer")]
        Operation::Installer(command) => {
            // An earlier setup that still runs also keeps the network busy.
            #[cfg(target_os = "linux")]
            let takeover = command.adopts().map(crate::takeover::plan).transpose()?;
            // A retry without the option goes on with what the first run recorded.
            #[cfg(target_os = "linux")]
            let resumes = takeover.is_none()
                && command.installs()
                && rustix::process::geteuid().is_root()
                && {
                    let moves = canaveral_install::unfinished_takeover()
                        .map_err(|error| Failure::Startup(error.to_string()))?;
                    crate::takeover::unused(&moves)?;
                    !moves.is_empty()
                };
            #[cfg(target_os = "linux")]
            if command.gives_back() {
                crate::takeover::vacant()?;
            }
            #[cfg(not(target_os = "linux"))]
            let takeover = match command.adopts() {
                Some(_) => return Err(Failure::Local("taking over a setup requires Linux")),
                None => None,
            };
            // Say what this machine lacks before anything changes.
            // The installer itself refuses anybody but root.
            if command.manages_mesh() && rustix::process::geteuid().is_root() {
                crate::host_network::suitable()?;
            }
            #[cfg(target_os = "linux")]
            if rustix::process::geteuid().is_root()
                && command
                    .runs_containers(canaveral_install::installed_runtime)
                    .map_err(|error| Failure::Startup(error.to_string()))?
            {
                crate::host_runtime::suitable(takeover.is_some() || resumes)?;
            }
            command
                .run(takeover)
                .map_err(|error| Failure::Startup(error.to_string()))
        }
        Operation::Serve(serve) => {
            Box::pin(serve.run(args.output)).await?;
            Ok(None)
        }
        Operation::Restore(restore) => restore.run().await.map(Some),
        Operation::VmPlacement { state_dir, system } => {
            let state = config::state_path(system, state_dir)?;
            crate::node_enrolment::MemberState::vm_placement(&state).map(Some)
        }
        Operation::Status {
            local: _,
            system,
            config,
            state_dir,
            runtime_dir,
        } => config::inspect_local(system, config, state_dir, runtime_dir).map(Some),
        Operation::SetupCredential { state_dir, system } => {
            let token = config::setup_credential(state_dir, system)?;
            Ok(Some(json!({"setupCredential": token})))
        }
        Operation::MeshWorker(worker) => {
            worker.run().await?;
            Ok(None)
        }
        Operation::MeshLink(link) => link.run().map(Some),
        Operation::HostNetwork(network) => network.run().map(Some),
        // It never returns while it holds deadlines.
        Operation::HostKeeper(keeper) => keeper.run().map(Some),
        Operation::HostRuntime(runtime) => runtime.run().map(Some),
        #[cfg(target_os = "linux")]
        Operation::InstallTunnelConnector { ingress_account } => {
            let uid = nix::unistd::User::from_name(&ingress_account)
                .ok()
                .flatten()
                .filter(|user| !user.uid.is_root())
                .ok_or_else(|| crate::local("tunnel ingress account is unavailable"))?
                .uid;
            tokio::task::spawn_blocking(move || {
                canaverald::tunnel::connector::install(uid.as_raw())
            })
            .await
            .map_err(|_| crate::local("tunnel connector install stopped"))?
            .map_err(|error| Failure::Startup(error.to_string()))?;
            Ok(Some(
                json!({"installed": true, "restartRequired": ["canaveral-executor.service", "canaveral-core.service"]}),
            ))
        }
        Operation::MeshWorkerCheck(check) => check.run().await.map(Some),
        Operation::HostExecutorCheck(check) => check.run().await.map(Some),
        Operation::HostExecutorClearNamespace(clear) => clear.run().map(Some),
        Operation::HostExecutorTrustControl(trust) => trust.run().map(Some),
        Operation::HostExecutor(worker) => {
            worker.run().await?;
            Ok(None)
        }
        Operation::MicrovmHost(host) => {
            host.run().await?;
            Ok(None)
        }
        Operation::Simulators(command) => command.run().map(Some),
        Operation::MeshRotateLocal { state_dir, system } => {
            let state = config::state_path(system, state_dir)?;
            crate::node_enrolment::mesh::IdentityFile::rotate(&state)?;
            Ok(Some(json!({})))
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    fn command_paths(command: &clap::Command) -> Vec<String> {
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

        let mut paths = Vec::new();
        collect(command, "", &mut paths);
        paths
    }

    #[test]
    fn command_paths_include_nested_and_flattened_commands() {
        #[derive(Parser)]
        struct Root {
            #[command(subcommand)]
            operation: Outer,
        }
        #[derive(clap::Subcommand)]
        enum Outer {
            #[command(flatten)]
            Local(Group),
        }
        #[derive(clap::Subcommand)]
        enum Group {
            Status {
                #[command(subcommand)]
                operation: Nested,
            },
        }
        #[derive(clap::Subcommand)]
        enum Nested {
            Remote,
        }

        assert_eq!(command_paths(&Root::command()), ["status remote", "status"]);
    }

    #[test]
    fn daemon_command_surface_is_local() {
        let grammar = super::Args::command();
        let commands = command_paths(&grammar);
        let mut expected = vec![
            "serve",
            "join",
            "control-request",
            "setup-credential",
            "mesh-worker",
            "mesh-worker-check",
            "mesh-link",
            "host-network",
            "host-keeper",
            "host-runtime",
            "host-executor",
            "host-executor-check",
            "host-executor-clear-namespace",
            "host-executor-trust-control",
            "microvm-host",
            "simulators",
            "simulators enable",
            "simulators disable",
            "simulators status",
            "mesh-rotate-local",
            "vm-placement",
            "restore",
            "status",
        ];
        expected.extend(
            ["install", "uninstall"]
                .into_iter()
                .filter(|_| cfg!(feature = "installer")),
        );
        if cfg!(target_os = "linux") {
            expected.push("install-tunnel-connector");
        }
        assert_eq!(
            commands
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            expected.into_iter().map(str::to_owned).collect()
        );
        assert!(super::Args::try_parse_from(["canaverald", "status"]).is_err());
        assert!(super::Args::try_parse_from(["canaverald", "status", "--local"]).is_ok());
        for name in ["api", "session_file", "ca_cert", "operation_id"] {
            assert!(!grammar.get_arguments().any(|arg| arg.get_id() == name));
        }
    }

    #[test]
    fn subcommand_inventory() {
        let command = super::Args::command();
        let paths = command_paths(&command);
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
        println!("CORE_CLI_SUBCOMMANDS={}", serde_json::json!(paths));
    }
}
