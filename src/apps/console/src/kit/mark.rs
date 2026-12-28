//! The mark of how something does. Each tone has a shape of its own, the same
//! as on the canvas, so that it does not depend on its colour.

use gpui_kit::{
    canvas, component::ActiveTheme as _, point, px, App, Bounds, Hsla, IntoElement, PathBuilder,
    Pixels, Styled as _, Window,
};

use super::{hue, paint};
use crate::model::tone::Tone;

pub fn color(tone: Tone, cx: &App) -> Hsla {
    match tone {
        Tone::Good => hue::good(cx),
        Tone::Idle | Tone::Busy => cx.theme().muted_foreground,
        Tone::Warning => cx.theme().warning,
        Tone::Danger => cx.theme().danger,
    }
}

/// A mark `size` points wide. What it means is said beside it.
pub fn mark(tone: Tone, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| paint_mark(tone, bounds, window, cx),
    )
    .flex_none()
    .size(super::points(size))
}

fn paint_mark(tone: Tone, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
    let color = color(tone, cx);
    let radius = f32::from(bounds.size.width) / 2.;
    let center = bounds.center();
    match tone {
        Tone::Good => paint::circle(center, radius, color, window),
        Tone::Idle => paint::ring(center, radius, radius * 0.4, color, window),
        Tone::Busy => {
            paint::ring(center, radius, radius * 0.4, color, window);
            paint::circle(center, radius * 0.35, color, window);
        }
        Tone::Warning | Tone::Danger => {
            let corners: &[(f32, f32)] = if tone == Tone::Warning {
                &[(0., -1.1), (1.2, 1.), (-1.2, 1.)]
            } else {
                &[(0., -1.25), (1.25, 0.), (0., 1.25), (-1.25, 0.)]
            };
            let corners: Vec<_> = corners
                .iter()
                .map(|(x, y)| center + point(px(x * radius), px(y * radius)))
                .collect();
            let mut path = PathBuilder::fill();
            path.add_polygon(&corners, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
    }
}
