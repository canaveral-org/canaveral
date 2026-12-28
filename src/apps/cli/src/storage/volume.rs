use super::{
    permanent,
    render::{self, Cell, Listing, Tone},
    resources::Page,
    Api, Failure,
};
use canaveral_sdk::{
    types::{
        PermanentWriteManager, PermanentWriteManagerDirect, PermanentWriteManagerStack,
        VolumeCreate, VolumePlacement,
    },
    Body,
};
use clap::Subcommand;
use serde_json::{json, Value};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    Create {
        id: Uuid,
        #[arg(long)]
        spec: PathBuf,
        /// Unique among the project's volumes. Replaces the name in the spec
        #[arg(long)]
        name: Option<String>,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    /// Give the volume another name. Its data and its service stay as they are
    Rename {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        name: String,
    },
    /// Make the volume larger, also while a service uses it
    Grow {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        size_bytes: u64,
    },
    /// Let a stack manage the volume
    Adopt {
        id: Uuid,
        #[arg(long)]
        version: u64,
        #[arg(long)]
        stack: Uuid,
    },
    /// Manage the volume directly
    Release {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    Recovery {
        id: Uuid,
    },
    ClearHold {
        id: Uuid,
        #[arg(long)]
        copy_id: Uuid,
        #[arg(long)]
        epoch: u64,
    },
    DiscardCopy {
        id: Uuid,
        #[arg(long)]
        copy_id: Uuid,
        #[arg(long)]
        epoch: u64,
    },
    Watch {
        #[arg(long, allow_hyphen_values = true)]
        cursor: Option<String>,
    },
}

static VOLUMES: Listing = Listing {
    columns: &[
        ("NAME", |volume| Cell::of(&volume["spec"]["name"])),
        ("SIZE", |volume| {
            Cell::new(render::bytes(&volume["spec"]["sizeBytes"]))
        }),
        ("USED", |volume| {
            Cell::new(render::bytes(&volume["usage"]["usedBytes"]))
        }),
        ("PLACEMENT", |volume| {
            Cell::of(&volume["spec"]["placement"]["kind"])
        }),
        ("STATE", state),
        ("ID", |volume| Cell::of(&volume["id"])),
    ],
    empty: "No volumes in this project.",
};

fn state(volume: &Value) -> Cell {
    let conditions = volume["conditions"].as_array();
    let conditions: Vec<_> = conditions
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let broken = ["unavailable", "engine_refused", "stale_copy"];
    if !conditions.is_empty() {
        let tone = if conditions.iter().any(|name| broken.contains(name)) {
            Tone::Bad
        } else {
            Tone::Waiting
        };
        Cell::toned(conditions.join(", ").replace('_', " "), tone)
    } else if volume["state"] == "deleting" {
        Cell::toned("deleting", Tone::Waiting)
    } else if volume["observed"]["attached"] == true {
        Cell::toned("in use", Tone::Good)
    } else {
        Cell::toned("ready", Tone::Good)
    }
}

impl Command {
    pub(super) fn listing(&self) -> Option<&'static Listing> {
        matches!(self, Self::List(_)).then_some(&VOLUMES)
    }

    pub(super) async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let edit = |id, version, body: Value| {
            client
                .edit_volume(org, project, id, version, Body::raw(body))
                .untyped()
        };
        let manage = |id, version, manager: PermanentWriteManager| {
            let body = json!({"manager": manager});
            client
                .manage_volume(org, project, id, version, Body::raw(body))
                .untyped()
        };
        let call = match self {
            Self::Create { id, spec, name } => {
                let mut spec: VolumeCreate = super::decode_known(&permanent::read_spec(&spec)?)
                    .filter(placement_known)
                    .ok_or_else(|| crate::local("invalid volume spec"))?;
                spec.name = name.or(spec.name);
                client
                    .create_volume(org, project, id, Body::raw(json!(spec)))
                    .untyped()
                    .untyped()
                    .untyped()
            }
            Self::List(page) => client
                .list_volumes(org, project, page.into())
                .untyped()
                .untyped()
                .untyped(),
            Self::Show { id } => client.get_volume(org, project, id).untyped(),
            Self::Grow {
                id,
                version,
                size_bytes,
            } => edit(id, version, json!({"sizeBytes": size_bytes})),
            Self::Rename { id, version, name } => edit(id, version, json!({"name": name})),
            Self::Adopt { id, version, stack } => manage(
                id,
                version,
                PermanentWriteManager::Stack(PermanentWriteManagerStack {
                    id: stack,
                    kind: "stack".into(),
                }),
            ),
            Self::Release { id, version } => manage(
                id,
                version,
                PermanentWriteManager::Direct(PermanentWriteManagerDirect {
                    kind: "direct".into(),
                }),
            ),
            Self::Delete { id, version } => client.delete_volume(org, project, id, version),
            Self::Recovery { id } => client.get_volume_recovery(org, project, id).untyped(),
            Self::ClearHold { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client
                    .clear_volume_hold(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::DiscardCopy { id, copy_id, epoch } => {
                let body = json!({"copyId": copy_id, "epoch": epoch});
                client
                    .discard_volume_copy(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::Watch { cursor } => {
                return permanent::watch(api, "volume", org, project, cursor).await
            }
        };
        api.send(call).await
    }
}

/// Whether the placement is one that the API defines, with a copy count that
/// fits the 16 bits the API keeps for it.
fn placement_known(spec: &VolumeCreate) -> bool {
    match &spec.placement {
        VolumePlacement::Local(local) => local.kind == "local",
        VolumePlacement::Scheduled(scheduled) => scheduled.kind == "scheduled",
        VolumePlacement::Replicated(replicated) => {
            replicated.kind == "replicated" && u16::try_from(replicated.copies).is_ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::{Format, Style, View};

    #[test]
    fn a_list_of_volumes_shows_names_use_and_a_full_machine() {
        let volume = |name: &str, usage: Value, conditions: Value| {
            json!({
                "id": "00000000-0000-0000-0000-000000000001",
                "state": "desired", "usage": usage, "conditions": conditions,
                "spec": {"name": name, "sizeBytes": 2_u64 << 30, "placement": {"kind": "scheduled"}},
            })
        };
        let list = json!({"items": [
            volume("orders", json!({"usedBytes": 1_u64 << 30}), json!([])),
            volume("logs", Value::Null, json!(["node_full"])),
        ]});
        let text = View::Listing(&VOLUMES).render(&list, Format::Person(Style::default()));
        let rows: Vec<Vec<_>> = text
            .lines()
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!(rows[0][..3], ["NAME", "SIZE", "USED"]);
        assert_eq!(rows[1][..5], ["orders", "2", "GiB", "1", "GiB"]);
        assert_eq!(rows[2][..4], ["logs", "2", "GiB", "-"]);
        assert!(text.contains("node full"));
    }
}
