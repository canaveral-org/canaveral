//! The surface that the blocks of the canvas and the cards of the map share.

use gpui_kit::{
    component::ActiveTheme as _, div, prelude::FluentBuilder as _, px, App, Div, Hsla, Styled as _,
};

use super::system::is_lined;

/// The corners of a card, and of a block of the canvas at its full size.
pub const RADIUS: f32 = 10.;

/// The line around a card. In the dark a plain edge would be lost.
pub fn edge(cx: &App) -> Hsla {
    let theme = cx.theme();
    if is_lined(cx) {
        theme.border
    } else if theme.is_dark() {
        theme.border.blend(theme.input.opacity(0.22))
    } else {
        theme.sidebar_accent
    }
}

pub fn surface(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(edge(cx))
        .bg(theme.popover)
        .when(theme.shadow, |this| this.shadow_sm())
}

/// The outline of what is not there yet, or not there now.
pub fn outline(cx: &App) -> Div {
    div()
        .rounded(px(RADIUS))
        .border_1()
        .border_dashed()
        .border_color(cx.theme().input.opacity(super::system::faded(0.7, cx)))
}
