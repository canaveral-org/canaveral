//! Shapes that the drawings of the kit are made of.

use gpui_kit::{
    App, BorderStyle, Bounds, Hsla, Pixels, Point, Window, component::ActiveTheme as _, fill, px,
    quad, size, transparent_black,
};

use super::system::contrast;

/// The part of a ring or a meter that is not filled.
pub(super) fn track(cx: &App) -> Hsla {
    cx.theme().foreground.opacity(contrast(cx).track())
}

fn around(center: Point<Pixels>, radius: f32) -> Bounds<Pixels> {
    Bounds::centered_at(center, size(px(radius * 2.), px(radius * 2.)))
}

pub(super) fn circle(center: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(around(center, radius), color).corner_radii(px(radius)));
}

/// A circle that is open inside. `width` is within `radius`.
pub(super) fn ring(
    center: Point<Pixels>,
    radius: f32,
    width: f32,
    color: Hsla,
    window: &mut Window,
) {
    window.paint_quad(quad(
        around(center, radius),
        px(radius),
        transparent_black(),
        px(width),
        color,
        BorderStyle::Solid,
    ));
}
