//! The changes of a volume.

use canaveral_sdk::types::VolumeEdit;
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId, Place,
};
use crate::model::errors::Wording;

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
