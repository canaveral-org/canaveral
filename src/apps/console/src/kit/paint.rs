//! Shapes that the drawings of the kit are made of.

use gpui_kit::{
    fill, px, quad, size, transparent_black, BorderStyle, Bounds, Hsla, Pixels, Point, Window,
};

fn around(center: Point<Pixels>, radius: f32) -> Bounds<Pixels> {
    Bounds::centered_at(center, size(px(radius * 2.), px(radius * 2.)))
}

pub fn circle(center: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(around(center, radius), color).corner_radii(px(radius)));
}

/// A circle that is open inside. `width` is within `radius`.
pub fn ring(center: Point<Pixels>, radius: f32, width: f32, color: Hsla, window: &mut Window) {
    window.paint_quad(quad(
        around(center, radius),
        px(radius),
        transparent_black(),
        px(width),
        color,
        BorderStyle::Solid,
    ));
}
