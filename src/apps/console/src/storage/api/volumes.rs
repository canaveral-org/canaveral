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
/// ID, which this returns. The API makes up a name for one that has none. No
/// service has it yet.
pub fn create_volume(
    (organisation, project): (Id, Id),
    name: Option<String>,
    bytes: u64,
    machine: Id,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<(MutationId, Id), Wording> {
    let id = Uuid::new_v4();
    let spec = VolumeCreate {
        manager: None,
        name,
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

/// Makes a volume larger or gives it another name, on the version that was
/// read: `editVolume`.
pub fn edit_volume(
    (organisation, project, id): Place,
    version: u64,
    edit: VolumeEdit,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.edit_volume(organisation, project, id, version, edit);
    Ok(send(call, true, reload, cx))
}

pub(crate) fn manage_volume(
    (organisation, project, id): Place,
    version: u64,
    manager: crate::model::specs::Manager,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let body = super::permanent::management(manager);
    let call = client(cx)?.manage_volume(organisation, project, id, version, body);
    Ok(send(call, true, reload, cx))
}

/// Removes a volume with everything in it, on the version that was read:
/// `deleteVolume`. The API refuses it while something uses the volume.
pub fn delete_volume(
    (organisation, project, id): Place,
    version: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.delete_volume(organisation, project, id, version);
    Ok(send(call, true, reload, cx))
}
