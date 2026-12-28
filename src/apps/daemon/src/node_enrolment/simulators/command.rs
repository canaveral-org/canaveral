//! `canaverald simulators`: how the owner of a Mac lends its simulators. Only
//! someone with this account on this Mac can do it; no cluster operator can.

use super::{host::Host, *};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;

const WARNING: &str = "\
Nothing was changed. Read this first:

An app in a simulator is an ordinary program of your account on this Mac. It can
read, change and delete your files, use your network and reach whatever this Mac
reaches. Canaveral cannot prevent that. Everyone who may borrow a simulator, and
every agent they use, can run such an app.

Turn this on only when you trust them with everything on this Mac. To do so, run
the same command with --accept-risk.";

#[derive(clap::Args)]
pub(crate) struct Command {
    #[arg(long, global = true, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Lend this Mac's simulators. Off until you do this.
    Enable(Enable),
    /// Stop lending. Borrowed simulators end and are removed within seconds.
    Disable,
    /// Show whether this Mac lends simulators, and which it has.
    Status,
}

#[derive(clap::Args)]
struct Enable {
    /// Accept that apps in a simulator can reach this Mac's files and network.
    #[arg(long)]
    accept_risk: bool,
    /// Lend only this device, as `status` names it. Repeat it for more.
    /// Without it, the Mac lends every device it has now.
    #[arg(long = "only", value_name = "DEVICE")]
    only: Vec<String>,
    /// Where the simulators are kept. The path has to be short. Without it,
    /// `.canaveral/simulators` in your home directory.
    #[arg(long)]
    storage: Option<PathBuf>,
    #[arg(long)]
    idb: Option<PathBuf>,
    #[arg(long)]
    idb_companion: Option<PathBuf>,
}

impl Command {
    pub(crate) fn run(self) -> Result<Value, Failure> {
        let state = crate::config::state_path(false, self.state_dir)?;
        if !cfg!(target_os = "macos") {
            return Err(local("simulators need a Mac with Xcode"));
        }
        let node = joined(&state)?;
        let known = Settings::read(&state)?;
        match self.action {
            Action::Enable(_) if rustix::process::geteuid().is_root() => Err(local(
                "run this in the account that uses Xcode on this Mac, not as root",
            )),
            Action::Enable(enable) if !enable.accept_risk => Err(local(WARNING)),
            Action::Enable(enable) => {
                let settings = enable.settings(&state, node, known)?;
                settings.write(&state)?;
                tracing::warn!(
                    condition = "simulators_enabled",
                    devices = settings.devices.len(),
                    "this Mac lends simulators; their apps can reach its files and network"
                );
                Ok(json!({"enabled": true, "devices": settings.devices}))
            }
            Action::Disable => {
                // Kept, because leases that run still need its paths.
                if let Some(mut settings) = known {
                    settings.enabled = false;
                    settings.write(&state)?;
                }
                Ok(json!({"enabled": false}))
            }
            Action::Status => {
                let settings = known.map_or_else(Settings::unset, Ok)?;
                let host = Host::native(&state, node, &settings)?;
                let lent = settings.devices.iter().filter(|_| settings.enabled);
                Ok(json!({
                    "enabled": settings.enabled,
                    "devices": lent.collect::<Vec<_>>(),
                    "installed": host.installed()?,
                    "borrowed": host.leases().len(),
                }))
            }
        }
    }
}

/// This Mac as a worker. A control node is refused: its keys to the cluster lie
/// in the files that an app in a simulator can read.
fn joined(state: &Path) -> Result<NodeActor, Failure> {
    let worker =
        !BootstrapReplica::is_first_voter(state)? && !BootstrapReplica::has_provision(state)?;
    let member = MemberState::read(state)?.filter(|_| worker).ok_or_else(|| {
        local("this Mac has to join a cluster as a worker first; a control node cannot lend simulators")
    })?;
    Ok(member.local_identity()?.0.actor())
}

impl Settings {
    /// Enough to list what this Mac has. It makes no directory.
    fn unset() -> Result<Self, Failure> {
        Ok(Self {
            enabled: false,
            storage: default_storage()?,
            idb: "/usr/bin/false".into(),
            idb_companion: "/usr/bin/false".into(),
            devices: BTreeSet::new(),
        })
    }
}

fn default_storage() -> Result<PathBuf, Failure> {
    std::env::home_dir()
        .map(|home| home.join(".canaveral/simulators"))
        .ok_or_else(|| local("this account has no home directory; use --storage"))
}

impl Enable {
    fn settings(
        self,
        state: &Path,
        node: NodeActor,
        known: Option<Settings>,
    ) -> Result<Settings, Failure> {
        let storage = match self.storage {
            Some(path) => std::path::absolute(path).map_err(|_| local("invalid storage path"))?,
            None => match &known {
                Some(known) => known.storage.clone(),
                None => default_storage()?,
            },
        };
        let settings = Settings {
            enabled: true,
            storage,
            idb: tool("idb", self.idb)?,
            idb_companion: tool("idb_companion", self.idb_companion)?,
            devices: BTreeSet::new(),
        };
        let host = Host::native(state, node, &settings)?;
        if known.is_some_and(|known| known.storage != settings.storage) && !host.leases().is_empty()
        {
            return Err(local(
                "simulators are still borrowed; disable them and wait until they are gone before you move them",
            ));
        }
        let installed = host.installed()?;
        let devices = if self.only.is_empty() {
            installed
        } else {
            let only: BTreeSet<_> = self.only.into_iter().collect();
            if let Some(missing) = only.difference(&installed).next() {
                return Err(Failure::Startup(format!(
                    "this Mac does not have {missing}; `canaverald simulators status` lists what it has"
                )));
            }
            only
        };
        if devices.is_empty() {
            return Err(local(
                "Xcode has no iOS simulator on this Mac; install iOS in Xcode first",
            ));
        }
        if devices.len() > MAX_DEVICES {
            return Err(local(
                "this Mac has too many devices to lend them all; name them with --only",
            ));
        }
        Ok(Settings {
            devices,
            ..settings
        })
    }
}

fn tool(name: &'static str, chosen: Option<PathBuf>) -> Result<PathBuf, Failure> {
    let places = match chosen {
        Some(path) => vec![std::path::absolute(&path).unwrap_or(path)],
        None => std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
            .map(|place| place.join(name))
            .collect(),
    };
    places
        .into_iter()
        .find(|path| path.is_absolute() && path.is_file())
        .ok_or_else(|| {
            Failure::Startup(format!(
                "{name} was not found; install idb and idb_companion first, or say where it is with --{}",
                name.replace('_', "-")
            ))
        })
}
