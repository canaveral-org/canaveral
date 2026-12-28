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
    Body, PreviewVolumeMoveOptions, RemoveVolumeMoveCopyOptions,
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
    /// Show what a move to another node would do: whether it can start,
    /// which services stop and for how long.
    MovePreview {
        id: Uuid,
        #[arg(long)]
        node: Uuid,
    },
    /// Move the volume to another node. Its services keep running for the
    /// first copy and stop for the last changes.
    Move {
        id: Uuid,
        #[arg(long)]
        node: Uuid,
        #[arg(long)]
        version: u64,
        /// How long to keep the previous copy. Seven days by default.
        #[arg(long)]
        keep_seconds: Option<u64>,
        /// The ID of the move, to repeat a request whose answer was lost.
        #[arg(long)]
        move_id: Option<Uuid>,
    },
    /// Stop a move that has not switched yet. The volume stays where it is.
    CancelMove {
        id: Uuid,
        #[arg(long)]
        move_id: Uuid,
    },
    /// Remove the copy that a move left on the other node.
    RemovePreviousCopy {
        id: Uuid,
        #[arg(long)]
        move_id: Uuid,
        /// Remove it even when the node with the volume is away or lost. The
        /// copy may then hold the only data that is left.
        #[arg(long)]
        even_if_last: bool,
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
        ("SIZE", |volume| {
            Cell::new(render::bytes(&volume["spec"]["sizeBytes"]))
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
            Self::MovePreview { id, node } => {
                let options = PreviewVolumeMoveOptions { node_id: node };
                client
                    .preview_volume_move(org, project, id, options)
                    .untyped()
            }
            Self::Move {
                id,
                node,
                version,
                keep_seconds,
                move_id,
            } => {
                let mut body = json!({"nodeId": node});
                if let Some(seconds) = keep_seconds {
                    body["keepSeconds"] = json!(seconds);
                }
                let move_id = move_id.unwrap_or_else(Uuid::new_v4);
                client
                    .start_volume_move(org, project, id, move_id, version, Body::raw(body))
                    .untyped()
            }
            Self::CancelMove { id, move_id } => client
                .cancel_volume_move(org, project, id, move_id)
                .untyped(),
            Self::RemovePreviousCopy {
                id,
                move_id,
                even_if_last,
            } => {
                let options = RemoveVolumeMoveCopyOptions {
                    even_if_last: Some(even_if_last),
                };
                client
                    .remove_volume_move_copy(org, project, id, move_id, options)
                    .untyped()
            }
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
