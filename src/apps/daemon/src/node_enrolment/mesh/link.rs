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

/// The mark on the link of the node whose files `account` keeps in `state`.
/// The first control node never enrolled, so its store says who it is.
#[cfg(target_os = "linux")]
pub(crate) fn link_owner(state: &std::path::Path, account: u32) -> Result<String, Failure> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Control {
        installation_id: Uuid,
        node_id: Uuid,
    }
    let (installation, node) = match crate::node_enrolment::MemberState::subject_of(state, account)?
    {
        Some(subject) => (subject.installation_id, subject.node_id),
        None => crate::node_enrolment::load_from(&state.join("identity.json"), account)?
            .map(|control: Control| (control.installation_id, control.node_id))
            .ok_or(Failure::Local("this machine is not a node yet"))?,
    };
    Ok(canaveral_mesh::linux::ownership_marker(installation, node))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_first_control_node_owns_its_link_without_enrolling() {
        let state = tempfile::tempdir().unwrap();
        let account = nix::unistd::getuid().as_raw();
        assert!(link_owner(state.path(), account).is_err());
        let [installation, node] = [Uuid::new_v4(), Uuid::new_v4()];
        for replicated in [false, true] {
            let identity = serde_json::json!({
                "installationId": installation, "nodeId": node, "epoch": 1, "replicated": replicated,
            });
            crate::private_file::write_durable(
                &state.path().join("identity.json"),
                identity.to_string().as_bytes(),
                replicated,
            )
            .unwrap();
            assert_eq!(
                link_owner(state.path(), account).unwrap(),
                canaveral_mesh::linux::ownership_marker(installation, node)
            );
        }
        // Another account's file proves nothing.
        assert!(link_owner(state.path(), account + 1).is_err());
    }
}
