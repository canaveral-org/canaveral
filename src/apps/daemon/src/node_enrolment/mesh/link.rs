//! Root's part of a mesh whose WireGuard socket stays on the host.
#[cfg(not(target_os = "linux"))]
use super::local;
use super::Failure;
use clap::{Args, ValueEnum};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    Prepare,
    Remove,
}

/// Creates the link the mesh worker configures with `--host-socket`. Run it
/// in the host's network namespace, again after each boot; it changes
/// nothing when the link is already there.
#[derive(Args)]
pub(crate) struct Link {
    action: Action,
    /// Network namespace of the mesh worker, such as `/run/netns/mesh`.
    #[arg(long)]
    namespace: PathBuf,
    #[arg(long, default_value = "cnvwg0")]
    interface: String,
    #[arg(long)]
    installation: Uuid,
    #[arg(long)]
    node: Uuid,
}

impl Link {
    #[cfg(target_os = "linux")]
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        use canaveral_mesh::linux::{ownership_marker, prepare_host_link, remove_host_link};
        let marker = ownership_marker(self.installation, self.node);
        let failed = |error| Failure::Startup(format!("mesh_link_failed: {error}"));
        match self.action {
            Action::Prepare => prepare_host_link(&self.namespace, &self.interface, &marker)
                .map(|created| serde_json::json!({"interface": self.interface, "created": created}))
                .map_err(failed),
            Action::Remove => remove_host_link(&self.namespace, &self.interface, &marker)
                .map(|removed| serde_json::json!({"interface": self.interface, "removed": removed}))
                .map_err(failed),
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (
            self.action,
            self.namespace,
            self.interface,
            self.installation,
            self.node,
        );
        Err(local("mesh_unavailable: the mesh link requires Linux"))
    }
}

/// The mark on the link of the node that is enrolled in `state`, whose files
/// belong to `account`.
#[cfg(target_os = "linux")]
pub(crate) fn link_owner(state: &std::path::Path, account: u32) -> Result<String, Failure> {
    let subject = crate::node_enrolment::MemberState::subject_of(state, account)?;
    Ok(canaveral_mesh::linux::ownership_marker(
        subject.installation_id,
        subject.node_id,
    ))
}
