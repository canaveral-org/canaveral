//! The process that ends this host's containers at their deadline, also when
//! the executor that started them is gone.
use crate::local_cli::Failure;
use clap::{Args, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    /// Hold the deadlines until this process is stopped.
    Run,
    /// Fail unless the keeper answers, as the executor wants before each start.
    Check,
    /// End every container of this host. Its service does this each time the
    /// keeper has stopped, because nothing holds a deadline then.
    End,
}

/// Where the installed executor finds the keeper.
pub(crate) const SOCKET: &str = "/run/canaveral-keeper/keeper.sock";

/// Ends a container at the last deadline that the host executor confirmed.
/// Run it as root in a service of its own, which stays up when the executor
/// restarts and when Canaveral is updated.
#[derive(Args)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(crate) struct HostKeeper {
    action: Action,
    /// The executor's `cgroupParent`.
    #[arg(long, default_value = "/sys/fs/cgroup/canaveral-executor")]
    cgroup_parent: PathBuf,
    /// The executor's `keeperSocket`. Only root may use its directory.
    #[arg(long, default_value = SOCKET)]
    socket: PathBuf,
}

#[cfg(not(target_os = "linux"))]
impl HostKeeper {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        Err(Failure::Local("containers require a Linux host"))
    }
}

#[cfg(target_os = "linux")]
impl HostKeeper {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        use canaveral_container::keeper;
        let failed =
            |error: canaveral_container::Error| Failure::Startup(format!("host keeper: {error}"));
        match self.action {
            Action::Check => {
                keeper::check(self.socket)
                    .map_err(|failure| Failure::Startup(format!("host keeper: {failure:?}")))?;
                Ok(serde_json::json!({"answers": true}))
            }
            Action::End => {
                keeper::end_all(&self.cgroup_parent).map_err(failed)?;
                Ok(serde_json::json!({"ended": true}))
            }
            Action::Run => {
                let never = keeper::run(self.cgroup_parent, &self.socket, |entry| {
                    tracing::warn!(
                        condition = "host_keeper_deadline_passed",
                        permit = %uuid::Uuid::from(entry.registration.execution.permit),
                        service = %entry.registration.service,
                        "no executor renewed this container in time; the keeper ends it"
                    );
                })
                .map_err(failed)?;
                match never {}
            }
        }
    }
}

#[cfg(all(test, target_os = "linux", feature = "native-host-fixture"))]
pub(crate) mod native;
