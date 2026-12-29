//! The changes of a volume.

use canaveral_sdk::{
    types::{Id, VolumeCreate, VolumePlacement, VolumePlacementLocal},
    Uuid,
};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId,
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
