use super::{
    permanent,
    render::{self, Cell, Format, Listing, Style, Tone, View},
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
    /// A scheduled volume waits until a service or VM uses it.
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
    /// Keep what a volume holds now, and see what is kept
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Make a new volume with the data of a snapshot. No volume is overwritten
    Restore {
        /// The new volume
        id: Uuid,
        #[arg(long)]
        snapshot: Uuid,
        /// Unique among the project's volumes
        #[arg(long)]
        name: Option<String>,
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

#[derive(Subcommand)]
pub(super) enum SnapshotCommand {
    /// Say what a snapshot of a volume would take, without making it
    Preview {
        volume: Uuid,
    },
    /// Make a snapshot on the volume's node. It says what that takes first.
    /// The snapshot does not survive the loss of that disk
    Create {
        id: Uuid,
        #[arg(long)]
        volume: Uuid,
    },
    List(Page),
    Show {
        id: Uuid,
    },
    Delete {
        id: Uuid,
        #[arg(long)]
        version: u64,
    },
    /// Make snapshots of a volume by itself. The first comes right away
    Schedule {
        volume: Uuid,
        /// The version of the volume
        #[arg(long)]
        version: u64,
        #[arg(long, default_value_t = 24)]
        every_hours: u16,
        /// How many of these stay. Older ones are deleted once a new one is
        /// ready, and snapshots that you made yourself always stay
        #[arg(long, default_value_t = 7)]
        keep: u16,
    },
    /// Stop the schedule of a volume. The snapshots that exist stay
    Unschedule {
        volume: Uuid,
        /// The version of the volume
        #[arg(long)]
        version: u64,
    },
}

impl SnapshotCommand {
    async fn run(self, api: &Api, org: Uuid, project: Uuid) -> Result<Value, Failure> {
        let client = &api.client;
        let preview = |volume| client.preview_volume_snapshot(org, project, volume);
        let call = match self {
            Self::Preview { volume } => preview(volume).untyped(),
            Self::Create { id, volume } => {
                // The result is the only thing on the standard output.
                if let Some(cost) = cost(&api.send(preview(volume)).await?) {
                    eprintln!("{cost}");
                }
                let body = json!({"volumeId": volume});
                client
                    .create_volume_snapshot(org, project, id, Body::raw(body))
                    .untyped()
            }
            Self::List(page) => client
                .list_volume_snapshots(org, project, page.into())
                .untyped(),
            Self::Show { id } => client.get_volume_snapshot(org, project, id).untyped(),
            Self::Delete { id, version } => {
                client.delete_volume_snapshot(org, project, id, version)
            }
            Self::Schedule {
                volume,
                version,
                every_hours,
                keep,
            } => {
                let body = json!({"everyHours": every_hours, "keep": keep});
                client
                    .set_volume_snapshot_schedule(org, project, volume, version, Body::raw(body))
                    .untyped()
            }
            Self::Unschedule { volume, version } => client
                .remove_volume_snapshot_schedule(org, project, volume, version)
                .untyped(),
        };
        api.send(call).await
    }
}

/// What a snapshot takes or why there can be none, in words.
fn cost(preview: &Value) -> Option<String> {
    let mebibytes = |field: &str| Some(preview[field].as_u64()?.div_ceil(1 << 20));
    let reserved = mebibytes("reservedBytes")?;
    if let Some(block) = preview["block"].as_str() {
        return Some(match block {
            "volume_not_ready" => "The volume is not ready.".into(),
            "volume_unused" => {
                "Nothing has used the volume yet, so there is no data to keep.".into()
            }
            "snapshot_in_progress" => "Another snapshot of the volume is being made.".into(),
            "move_in_progress" => "The volume is on its way to another machine.".into(),
            "node_unavailable" => "The machine that has the volume is not available.".into(),
            "node_outdated" => "The machine that has the volume needs newer software.".into(),
            "node_full" => format!("The machine has no room for {reserved} MiB more."),
            "over_quota" => format!("The project has no room for {reserved} MiB more."),
            _ => return None,
        });
    }
    let mebibytes = mebibytes("neededBytes")?;
    let seconds = preview["copySeconds"].as_u64()?;
    let waits = match preview["pauseSeconds"].as_u64() {
        Some(pause) => match preview["maxPauseSeconds"].as_u64() {
            Some(most) if pause > most => format!(
                "Writes to the volume would wait for {pause} s, and after {most} s the snapshot \
                 gives up. Stop the service first, then nothing has to wait."
            ),
            _ => format!("Writes to the volume can wait for {pause} s."),
        },
        None => "Nothing uses the volume.".into(),
    };
    Some(format!(
        "The snapshot can take {mebibytes} MiB and {seconds} s. {waits} \
         Until it is ready it counts for {reserved} MiB."
    ))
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
        let labels = conditions.iter().map(|condition| {
            if *condition == "allocation_pending"
                && volume["spec"]["placement"]["kind"] == "scheduled"
            {
                "waiting for a workload or placement".into()
            } else {
                condition.replace('_', " ")
            }
        });
        Cell::toned(labels.collect::<Vec<_>>().join(", "), tone)
    } else if volume["state"] == "deleting" {
        Cell::toned("deleting", Tone::Waiting)
    } else if volume["observed"]["attached"] == true {
        Cell::toned("in use", Tone::Good)
    } else {
        Cell::toned("ready", Tone::Good)
    }
}

fn work_detail(volume: &Value) -> Option<&'static str> {
    let conditions = volume["conditions"].as_array()?;
    let has = |condition: &str| conditions.iter().any(|value| value == condition);
    if has("engine_refused") {
        Some("The volume engine refused a step. See the volume host log for the reason.")
    } else if has("provision_pending") {
        Some("A host has the allocation and has yet to confirm provisioning.")
    } else if has("attachment_pending") {
        Some("The volume host has yet to confirm attachment to the workload.")
    } else if has("allocation_pending") {
        if volume["spec"]["placement"]["kind"] == "scheduled" {
            Some("The volume waits for a service or VM that uses it and a host that can run it.")
        } else {
            Some("Control has yet to commit a volume copy on its host.")
        }
    } else {
        None
    }
}

fn show(volume: &Value, style: Style) -> String {
    let mut text = View::Fields.render(volume, Format::Person(style));
    if let Some(detail) = work_detail(volume) {
        text.push('\n');
        text.push_str(detail);
        text.push('\n');
    }
    text
}

impl Command {
    pub(super) fn view(&self) -> View {
        match self {
            Self::List(_) => View::Listing(&VOLUMES),
            Self::Show { .. } => View::Text(show),
            _ => View::Fields,
        }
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
            Self::Snapshot { command } => return command.run(api, org, project).await,
            Self::Restore { id, snapshot, name } => {
                let source = client.get_volume_snapshot(org, project, snapshot);
                let mut body = json!({
                    "sizeBytes": api.send(source).await?["sizeBytes"],
                    "placement": {"kind": "scheduled"},
                    "snapshotId": snapshot,
                });
                if let Some(name) = name {
                    body["name"] = json!(name);
                }
                client
                    .create_volume(org, project, id, Body::raw(body))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_show_explains_pending_work_only_in_the_human_view() {
        let volume = json!({
            "conditions": ["allocation_pending"],
            "spec": {"placement": {"kind": "scheduled"}},
        });
        let view = Command::Show { id: Uuid::nil() }.view();
        let text = view.render(&volume, Format::Person(Style::default()));
        assert!(text.contains("The volume waits for a service or VM that uses it"));
        for format in [Format::Json, Format::Pretty] {
            let rendered: Value = serde_json::from_str(&view.render(&volume, format)).unwrap();
            assert_eq!(rendered, volume);
        }
    }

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

    #[test]
    fn a_snapshot_says_its_cost_before_it_is_made() {
        let mut preview = json!({
            "block": null, "neededBytes": 3_000_000, "reservedBytes": 8 << 20, "copySeconds": 41,
            "pauseSeconds": 3, "maxPauseSeconds": 30, "measured": false,
        });
        assert_eq!(
            cost(&preview).unwrap(),
            "The snapshot can take 3 MiB and 41 s. Writes to the volume can wait for 3 s. \
             Until it is ready it counts for 8 MiB."
        );
        preview["pauseSeconds"] = json!(31);
        let long = cost(&preview).unwrap();
        assert!(long.contains("after 30 s the snapshot gives up. Stop the service first"));
        preview["pauseSeconds"] = Value::Null;
        assert!(cost(&preview).unwrap().contains("Nothing uses the volume."));
        preview["block"] = json!("node_full");
        assert_eq!(
            cost(&preview).unwrap(),
            "The machine has no room for 8 MiB more."
        );
        preview["block"] = json!("volume_unused");
        assert!(cost(&preview).unwrap().starts_with("Nothing has used"));
        preview["block"] = json!("move_in_progress");
        assert!(cost(&preview).unwrap().contains("another machine"));
        preview["block"] = json!("something_new");
        assert_eq!(cost(&preview), None);
    }
}
