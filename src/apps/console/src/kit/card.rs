//! The surface that the blocks of the canvas and the cards of the map share.

use gpui_kit::{div, App, Div, Hsla, Styled as _};

use super::{look::hsla, measure, palette};

/// The corners of a card, and of a block of the canvas at its full size.
pub const RADIUS: f32 = measure::BLOCK_RADIUS;

/// The thin line around a raised surface.
pub fn edge(cx: &App) -> Hsla {
    hsla(palette(cx).edge)
}

pub(crate) fn surface(cx: &App) -> Div {
    div()
        .rounded(measure::CARD_CORNER)
        .border_1()
        .border_color(edge(cx))
        .bg(hsla(palette(cx).raised))
}

/// A card with room around all of its content.
pub(crate) fn padded(cx: &App) -> Div {
    surface(cx).p(measure::CARD_PADDING)
}

/// The outline of what is not there yet, or not there now.
pub(crate) fn outline(cx: &App) -> Div {
    div()
        .rounded(measure::CARD_CORNER)
        .border_1()
        .border_dashed()
        .border_color(hsla(palette(cx).control_edge))
}
