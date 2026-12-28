//! Saves where the blocks of a project's canvas stand.

use canaveral_sdk::types::{CanvasPlace, Id, ProjectCanvas};
use gpui_kit::App;

use super::{
    changes::{client, send},
    MutationId,
};
use crate::model::errors::Wording;

/// Puts these blocks where they are said to be: `placeCanvasBlocks`. Every
/// other block stays where it is.
pub fn place_blocks(
    organisation: Id,
    project: Id,
    places: Vec<CanvasPlace>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.place_canvas_blocks(organisation, project, ProjectCanvas { places });
    Ok(send(call, false, reload, cx))
}
