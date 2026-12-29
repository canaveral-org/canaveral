//! The changes of a volume.

use canaveral_sdk::{
    types::{Id, VolumeCreate, VolumeEdit, VolumePlacement, VolumePlacementLocal},
    Uuid,
};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId, Place,
};
use crate::model::errors::Wording;

/// Makes a volume of this many bytes on a machine: `createVolume`, with a new
/// ID, which this returns. No service has it yet.
pub fn create_volume(
    (organisation, project): (Id, Id),
    bytes: u64,
    machine: Id,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Id), Wording> {
    let id = Uuid::new_v4();
    let spec = VolumeCreate {
        manager: None,
        name: None,
        placement: VolumePlacement::Local(VolumePlacementLocal {
            kind: "local".into(),
            node_id: machine,
        }),
        size_bytes: bytes,
        snapshot_id: None,
    };
    let call = client(cx)?.create_volume(organisation, project, id, spec);
    Ok((send(call, false, reload, cx), id))
}

/// Makes a volume larger, on the version that was read: `editVolume`.
pub fn grow_volume(
    (organisation, project, id): Place,
    version: u64,
    bytes: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let edit = VolumeEdit {
        manager: None,
        name: None,
        size_bytes: Some(bytes),
    };
    let call = client(cx)?.edit_volume(organisation, project, id, version, edit);
    Ok(send(call, true, reload, cx))
}
