//! A ring for what is in use, with a mark on it for what is reserved.

use std::f32::consts::TAU;

use gpui_kit::{
    canvas, component::ActiveTheme as _, div, point, px, App, Bounds, Div, Hsla, IntoElement,
    LineCap, ParentElement as _, PathBuilder, PathStyle, Pixels, StrokeOptions, Styled as _,
    Window,
};

use super::ring::ring;

/// A [`ring`] of the part in `used`. The part in `reserved` is a pale band
/// under it that ends in a mark, which stays in sight when more is in use.
/// Each of them can be unknown while the other is not.
pub fn gauge(
    used: Option<f32>,
    reserved: Option<f32>,
    size: f32,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    let reserved = reserved.map(|part| part.clamp(0., 1.)).filter(|p| *p > 0.);
    let ink = cx.theme().foreground.opacity(0.75);
    let reserved_part = super::system::contrast(cx).band(0.3);
    let band = move |bounds, window: &mut Window| {
        if let Some(part) = reserved {
            arc(bounds, 0., part, color.opacity(reserved_part), window);
        }
    };
    let mark = move |bounds: Bounds<Pixels>, window: &mut Window| {
        if let Some(part) = reserved {
            // About as thick on a small ring as on a large one.
            let half = 1. / f32::from(bounds.size.width) / 2.;
            arc(bounds, part - half, part + half, ink, window);
        }
    };
    div()
        .relative()
        .flex_none()
        .size(super::points(size))
        .child(layer(band))
        .child(ring(used, size, color, cx))
        .child(layer(mark))
}

fn layer(paint: impl FnOnce(Bounds<Pixels>, &mut Window) + 'static) -> Div {
    div().absolute().top_0().left_0().size_full().child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| paint(bounds, window),
        )
        .size_full(),
    )
}

/// From one part of the ring to another, clockwise from the top.
fn arc(bounds: Bounds<Pixels>, from: f32, to: f32, color: Hsla, window: &mut Window) {
    let outer = f32::from(bounds.size.width) / 2.;
    // As wide as the ring itself.
    let width = outer * 0.23;
    let radius = outer - width / 2.;
    let center = bounds.center();
    let at = |part: f32| {
        let angle = part * TAU - TAU / 4.;
        center + point(px(radius * angle.cos()), px(radius * angle.sin()))
    };
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Butt,
        ..StrokeOptions::default()
    }));
    path.move_to(at(from));
    // In quarters: an arc of a half or more has two ways round.
    let steps = ((to - from) * 4.).ceil().max(1.) as usize;
    for step in 1..=steps {
        let part = from + (to - from) * step as f32 / steps as f32;
        path.arc_to(point(px(radius), px(radius)), px(0.), false, true, at(part));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
