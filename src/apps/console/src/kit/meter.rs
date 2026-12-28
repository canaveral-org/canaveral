//! A bar that shows a part of a whole.

use gpui_kit::{
    div, prelude::FluentBuilder as _, px, relative, App, Hsla, IntoElement, ParentElement as _,
    Styled as _,
};

use super::{
    hue,
    look::{hsla, palette},
    paint,
};
use crate::model::look::ALMOST_FULL;

const HEIGHT: f32 = 4.;

/// As wide as the space it gets. Without a `part` it is only a dashed outline:
/// nothing is known, which is not the same as zero. The words beside it say
/// what it is.
pub fn meter(part: Option<f32>, color: Hsla, cx: &App) -> impl IntoElement {
    let bar = div().w_full().h(px(HEIGHT)).rounded_full();
    let Some(part) = part else {
        let edge = hsla(palette(cx).control_edge);
        return bar.border_1().border_dashed().border_color(edge);
    };
    let part = part.clamp(0., 1.);
    let color = if part >= ALMOST_FULL {
        hue::full(cx)
    } else {
        color
    };
    bar.bg(paint::track(cx)).when(part > 0., |bar| {
        // Something is never drawn as nothing.
        let filled = div().h_full().w(relative(part)).min_w(px(HEIGHT));
        bar.child(filled.rounded_full().bg(color))
    })
}
