//! The changes of a volume.

use canaveral_sdk::{
    Uuid,
    types::{Id, VolumeCreate, VolumeEdit, VolumePlacement, VolumePlacementLocal},
};
use gpui_kit::App;

use super::{
    MutationId, Place, Revision,
    changes::{client, send, send_versioned},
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
    version: Revision,
    edit: VolumeEdit,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let client = client(cx)?;
    let read = client.get_volume(organisation, project, id).untyped();
    let write = move |version| {
        client
            .edit_volume(organisation, project, id, version, edit.clone())
            .untyped()
    };
    Ok(send_versioned(version, read, write, reload, cx))
}

pub(crate) fn manage_volume(
    (organisation, project, id): Place,
    version: Revision,
    manager: crate::model::specs::Manager,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let body = super::permanent::management(manager);
    let client = client(cx)?;
    let read = client.get_volume(organisation, project, id).untyped();
    let write = move |version| {
        client
            .manage_volume(organisation, project, id, version, body.clone())
            .untyped()
    };
    Ok(send_versioned(version, read, write, reload, cx))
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
