//! `canaverald simulators`: how the owner of a Mac lends its simulators. Only
//! someone with this account on this Mac can do it; no cluster operator can.

use super::{host::Host, *};
use clap::Subcommand;
use serde_json::{Value, json};
use std::path::PathBuf;

/// How long `disable` waits until everything is gone.
const REMOVAL: Duration = Duration::from_secs(90);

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
    /// Stop lending. Ends and removes what is borrowed, also while the daemon or
    /// the control node is down.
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
        // Whoever withdraws needs no cluster for it.
        if !matches!(self.action, Action::Disable) {
            joined(&state)?;
        }
        let known = Settings::read(&state)?;
        match self.action {
            Action::Enable(_) | Action::Disable if rustix::process::geteuid().is_root() => Err(
                local("run this in the account that uses Xcode on this Mac, not as root"),
            ),
            Action::Enable(enable) if !enable.accept_risk => Err(local(WARNING)),
            Action::Enable(enable) => {
                let settings = enable.settings(&state, known)?;
                settings.write(&state)?;
                tracing::warn!(
                    condition = "simulators_enabled",
                    devices = settings.devices.len(),
                    "this Mac lends simulators; their apps can reach its files and network"
                );
                Ok(json!({"enabled": true, "devices": settings.devices}))
            }
            Action::Disable => {
                if let Some(mut settings) = known {
                    // Kept, because the removal needs its paths.
                    settings.enabled = false;
                    settings.write(&state)?;
                    gone(&Host::native(&state, &settings)?, REMOVAL)?;
                }
                Ok(json!({"enabled": false}))
            }
            Action::Status => {
                let settings = known.map_or_else(Settings::unset, Ok)?;
                let host = Host::native(&state, &settings)?;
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

/// Whether this Mac is a worker. A control node is refused: its keys to the
/// cluster lie in the files that an app in a simulator can read.
fn joined(state: &Path) -> Result<(), Failure> {
    let worker =
        !BootstrapReplica::is_first_voter(state)? && !BootstrapReplica::has_provision(state)?;
    if !worker || MemberState::read(state)?.is_none() {
        return Err(local(
            "this Mac has to join a cluster as a worker first; a control node cannot lend simulators",
        ));
    }
    Ok(())
}

/// Removes every borrowed simulator, or says which may still run.
fn gone(host: &Host, patience: Duration) -> Result<(), Failure> {
    let end = Instant::now() + patience;
    loop {
        let left = host.withdraw();
        if left.is_empty() {
            return Ok(());
        }
        if Instant::now() >= end {
            let left: Vec<_> = left
                .iter()
                .map(|(lease, reason)| format!("\n- {lease}: {reason}"))
                .collect();
            return Err(Failure::Startup(format!(
                "This Mac lends nothing new, but these simulators are not proven gone. Run this again, or restart the Mac to end them:{}",
                left.concat()
            )));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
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

/// The folder of the simulators changes only while lending is off and nothing is
/// left. The daemon could otherwise start one in the old folder and look for it in
/// the new one.
pub(super) fn may_move(known: &Settings, storage: &Path, borrowed: bool) -> Result<(), Failure> {
    if known.storage != storage && (known.enabled || borrowed) {
        return Err(local(
            "to move the simulators, first run `canaverald simulators disable` and wait until `canaverald simulators status` says that none is borrowed",
        ));
    }
    Ok(())
}

fn default_storage() -> Result<PathBuf, Failure> {
    std::env::home_dir()
        .map(|home| home.join(".canaveral/simulators"))
        .ok_or_else(|| local("this account has no home directory; use --storage"))
}

impl Enable {
    fn settings(self, state: &Path, known: Option<Settings>) -> Result<Settings, Failure> {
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
        let host = Host::native(state, &settings)?;
        if let Some(known) = known {
            may_move(&known, &settings.storage, !host.leases().is_empty())?;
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
