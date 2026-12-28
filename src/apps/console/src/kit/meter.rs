//! A bar that shows a part of a whole.

use gpui_kit::{
    component::ActiveTheme as _, div, px, relative, App, Hsla, IntoElement, ParentElement as _,
    Styled as _,
};

use super::{hue, ring::HIGH};

/// As wide as the space it gets. The words beside it say what it is.
pub fn meter(part: f32, color: Hsla, cx: &App) -> impl IntoElement {
    let part = part.clamp(0., 1.);
    let color = if part >= HIGH { hue::full(cx) } else { color };
    div()
        .w_full()
        .h(super::points(4.))
        .rounded_full()
        .bg(cx.theme().foreground.opacity(0.09))
        .child(
            div()
                .h_full()
                .w(relative(part))
                .min_w(super::points(4.))
                .rounded_full()
                .bg(color),
        )
}
