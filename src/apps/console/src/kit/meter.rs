//! A bar that shows a part of a whole.

use super::measure;
use gpui_kit::{
    component::ActiveTheme as _, div, prelude::FluentBuilder as _, relative, App, Div, Hsla,
    IntoElement, ParentElement as _, Rems, Styled as _,
};

use super::{
    hue,
    look::{hsla, palette},
    paint,
};
use crate::model::look::ALMOST_FULL;

/// As wide as the space it gets. Without a `part` it is only a dashed outline:
/// nothing is known, which is not the same as zero. The words beside it say
/// what it is.
pub fn meter(part: Option<f32>, color: Hsla, cx: &App) -> impl IntoElement {
    let Some(part) = part else {
        return unknown(measure::METER_HEIGHT, cx);
    };
    bar(measure::METER_HEIGHT)
        .bg(paint::track(cx))
        .when(part > 0., |bar| {
            // Something is never drawn as nothing.
            bar.child(filled(part, color, cx).min_w(measure::METER_HEIGHT))
        })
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
    if used.is_none() && reserved.is_none() {
        return unknown(measure::RESERVATION_HEIGHT, cx);
    }
    let known = |part: Option<f32>| part.map(|part| part.clamp(0., 1.)).filter(|p| *p > 0.);
    let reserved = known(reserved);
    let layer = || div().absolute().top_0().left_0().size_full();
    let band = |part| {
        layer()
            .w(relative(part))
            .min_w(measure::GAUGE_MIN)
            .rounded_full()
    };
    bar(measure::RESERVATION_HEIGHT)
        .bg(paint::track(cx))
        .relative()
        .children(
            reserved
                .map(|part| band(part).bg(color.opacity(super::system::contrast(cx).band(0.35)))),
        )
        .children(
            known(used)
                .map(|part| layer().child(filled(part, color, cx).min_w(measure::GAUGE_MIN))),
        )
        .children(reserved.map(|part| {
            let ink = cx.theme().foreground.opacity(measure::RESERVATION_MARK);
            // Its end is where the band ends, and it stays inside the bar.
            let mark = div()
                .flex_none()
                .w(measure::GAUGE_MARK)
                .h(measure::TICK_HEIGHT)
                .mt(-measure::DOUBLE_EDGE)
                .bg(ink);
            band(part).flex().justify_end().child(mark)
        }))
}

fn unknown(height: Rems, cx: &App) -> Div {
    let edge = hsla(palette(cx).control_edge);
    bar(height).border_1().border_dashed().border_color(edge)
}

fn bar(height: Rems) -> Div {
    div().w_full().h(height).rounded_full()
}

fn filled(part: f32, color: Hsla, cx: &App) -> Div {
    let part = part.clamp(0., 1.);
    let color = if part >= ALMOST_FULL {
        hue::full(cx)
    } else {
        color
    };
    div().h_full().w(relative(part)).rounded_full().bg(color)
}
