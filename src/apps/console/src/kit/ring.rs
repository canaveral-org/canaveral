//! A ring that shows a part of a whole, with the number inside.

use super::measure;
use std::f32::consts::TAU;

use gpui_kit::{
    App, Bounds, Div, FontWeight, Hsla, IntoElement, LineCap, ParentElement as _, PathBuilder,
    PathStyle, Pixels, SharedString, StrokeOptions, Styled as _, Window, canvas,
    component::ActiveTheme as _, div, point, prelude::FluentBuilder as _, px,
};

use super::{hue, paint};
use crate::model::look::{ALMOST_FULL, percent};

/// A ring `size` points wide. Without a `part` it is empty and has a dash
/// inside: nothing is known, which is not the same as zero. A ring under 40
/// points has no room for its number. The words beside it say what it is.
pub fn ring(part: Option<f32>, size: f32, color: Hsla, cx: &App) -> impl IntoElement {
    moving(part, size, color, cx)(part)
}

/// The same ring while it is filled to another part on its way to `part`. The
/// number inside and the colour are already those of `part`.
pub(super) fn moving(
    part: Option<f32>,
    size: f32,
    color: Hsla,
    cx: &App,
) -> impl Fn(Option<f32>) -> Div + 'static {
    let theme = cx.theme();
    let track = paint::track(cx);
    let color = match part {
        Some(part) if part >= ALMOST_FULL => hue::full(cx),
        _ => color,
    };
    let text: SharedString = match part {
        Some(part) => percent(part).into(),
        None => "–".into(),
    };
    let known = part.is_some();
    let size_of_text = super::points(size * 0.225);
    let unknown = theme.muted_foreground;
    move |drawn| {
        div()
            .relative()
            .flex_none()
            .size(super::points(size))
            .flex()
            .items_center()
            .justify_center()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| paint_ring(bounds, drawn, track, color, window),
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .when(size >= 40., |this| {
                this.child(
                    div()
                        .text_size(size_of_text)
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(!known, |this| this.text_color(unknown))
                        .child(text.clone()),
                )
            })
    }
}

fn paint_ring(
    bounds: Bounds<Pixels>,
    part: Option<f32>,
    track: Hsla,
    color: Hsla,
    window: &mut Window,
) {
    let outer = f32::from(bounds.size.width) / 2.;
    let width = outer * 0.23;
    let center = bounds.center();
    paint::ring(center, outer, width, track, window);
    let part = part.unwrap_or(0.).clamp(0., 1.);
    if part <= 0. {
        return;
    }
    let radius = outer - width / 2.;
    if part >= 0.995 {
        paint::ring(center, outer, width, color, window);
        return;
    }
    let at = |part: f32| {
        let angle = part * TAU - TAU / 4.;
        center + point(px(radius * angle.cos()), px(radius * angle.sin()))
    };
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        ..StrokeOptions::default()
    }));
    path.move_to(at(0.));
    // In quarters: an arc of a half or more has two ways round.
    let steps = (part * 4.).ceil() as usize;
    for step in 1..=steps {
        let radii = point(px(radius), px(radius));
        path.arc_to(
            radii,
            measure::ORIGIN,
            false,
            true,
            at(part * step as f32 / steps as f32),
        );
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
