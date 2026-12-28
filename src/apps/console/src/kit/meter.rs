//! A bar that shows a part of a whole.

use gpui_kit::{
    component::ActiveTheme as _, div, px, relative, App, Div, Hsla, IntoElement,
    ParentElement as _, Styled as _,
};

use super::{hue, ring::HIGH};

/// As wide as the space it gets. The words beside it say what it is.
pub fn meter(part: f32, color: Hsla, cx: &App) -> impl IntoElement {
    track(4., cx).child(filled(part, color, cx).min_w(super::points(4.)))
}

/// A [`super::gauge::gauge`] as a bar: the part in `used`, over a pale band
/// for the part in `reserved` that ends in a mark. Each of them can be unknown
/// while the other is not.
pub fn gauge_bar(
    used: Option<f32>,
    reserved: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    let known = |part: Option<f32>| part.map(|part| part.clamp(0., 1.)).filter(|p| *p > 0.);
    let reserved = known(reserved);
    let layer = || div().absolute().top_0().left_0().size_full();
    let band = |part| {
        layer()
            .w(relative(part))
            .min_w(super::points(3.))
            .rounded_full()
    };
    track(6., cx)
        .relative()
        .children(reserved.map(|part| band(part).bg(color.opacity(0.35))))
        .children(
            known(used).map(|part| layer().child(filled(part, color, cx).min_w(super::points(3.)))),
        )
        .children(reserved.map(|part| {
            let ink = cx.theme().foreground.opacity(0.75);
            // Its end is where the band ends, and it stays inside the bar.
            let mark = div()
                .flex_none()
                .w(super::points(1.5))
                .h(super::points(10.))
                .mt(px(-2.))
                .bg(ink);
            band(part).flex().justify_end().child(mark)
        }))
}

fn track(height: f32, cx: &App) -> Div {
    div()
        .w_full()
        .h(super::points(height))
        .rounded_full()
        .bg(cx.theme().foreground.opacity(0.09))
}

fn filled(part: f32, color: Hsla, cx: &App) -> Div {
    let part = part.clamp(0., 1.);
    let color = if part >= HIGH { hue::full(cx) } else { color };
    div().h_full().w(relative(part)).rounded_full().bg(color)
}
