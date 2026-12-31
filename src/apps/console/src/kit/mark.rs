//! The mark of how something does. Each tone has a shape of its own, so that it
//! does not depend on its colour.

use super::measure;
use gpui_kit::{
    App, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled as _, Window, canvas, point, px,
};

use super::{
    look::{hsla, palette},
    paint,
};
use crate::model::look::Tone;

pub fn color(tone: Tone, cx: &App) -> Hsla {
    hsla(tone.mark(palette(cx)))
}

/// A mark `size` points wide. What it means is said beside it.
pub fn mark(tone: Tone, size: f32) -> impl IntoElement {
    drawn(size, move |center, radius, window, cx| {
        draw(tone, center, radius, color(tone, cx), window);
    })
}

/// The same mark in the colour of another palette, such as in a preview.
pub(crate) fn mark_in(tone: Tone, size: f32, color: Hsla) -> impl IntoElement {
    drawn(size, move |center, radius, window, _| {
        draw(tone, center, radius, color, window);
    })
}

fn drawn(
    size: f32,
    mark: impl FnOnce(Point<Pixels>, f32, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            // Its box grows with the text, and the mark with it.
            let radius = f32::from(bounds.size.width) / 2.;
            mark(bounds.center(), radius, window, cx);
        },
    )
    .flex_none()
    .size(super::points(size))
}

/// Draws a mark: full for what does well, open at rest, half full on its way,
/// a triangle for a warning and a diamond for trouble.
pub fn draw(tone: Tone, center: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
    let at = |x: f32, y: f32| center + point(px(x * radius), px(y * radius));
    let mut path = PathBuilder::fill();
    match tone {
        Tone::Active => return paint::circle(center, radius, color, window),
        Tone::Idle => return paint::ring(center, radius, line(radius), color, window),
        Tone::Busy => {
            paint::ring(center, radius, line(radius), color, window);
            let round = point(px(radius), px(radius));
            path.move_to(at(0., -1.));
            path.arc_to(round, measure::ORIGIN, false, false, at(0., 1.));
            path.close();
        }
        Tone::Warning => path.add_polygon(&[at(0., -1.1), at(1.2, 1.), at(-1.2, 1.)], true),
        Tone::Danger => {
            let corners = [at(0., -1.25), at(1.25, 0.), at(0., 1.25), at(-1.25, 0.)];
            path.add_polygon(&corners, true);
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// The line around an open mark, which stays a thin one in a large mark.
fn line(radius: f32) -> f32 {
    (radius * 0.3).max(1.)
}
