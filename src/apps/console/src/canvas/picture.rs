//! One block as a still picture, for a place that is not a canvas.

use gpui_kit::{px, IntoElement, Styled as _};

use super::{paint::paint_alone, scene::alone, BlockKind, BlockVisual};
use crate::model::palette::Appearance;

/// Draws a block of `kind` as a canvas shows it at 100%, at its natural size
/// and without its ports. It is only a picture: what is around it names it
/// for a screen reader.
pub fn picture(
    kind: &BlockKind,
    visual: BlockVisual,
    appearance: Appearance,
) -> impl IntoElement + 'static {
    let node = alone(kind, visual);
    let (width, height) = (node.area.width, node.area.height);
    gpui_kit::canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| paint_alone(&node, appearance, bounds, window, cx),
    )
    .w(px(width))
    .h(px(height))
    .flex_none()
}
