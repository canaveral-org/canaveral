//! Numbers, drawn. A number with a maximum is a meter or a ring, and a number
//! over time a sparkline. Each also has its value in words, which a screen
//! reader reads. What is not known is drawn as unknown, never as zero.

use gpui_kit::{
    component::StyledExt as _, div, point, px, relative, App, Bounds, ElementId, Hsla,
    InteractiveElement as _, IntoElement, LineCap, ParentElement as _, PathBuilder, PathStyle,
    Pixels, Point, Role, SharedString, StatefulInteractiveElement as _, StrokeOptions, Styled as _,
    Window,
};

use super::look::{dot, hsla, kind_color, palette, Symbol};
use crate::model::{
    look::{percent, Kind, Tone, ALMOST_FULL},
    text,
};

/// The colour of something this full: its own, until it asks for attention.
fn filling(share: f32, color: Hsla, cx: &App) -> Hsla {
    if share >= ALMOST_FULL {
        hsla(palette(cx).warning)
    } else {
        color
    }
}

/// How full something is, as a bar under its name and its value in words,
/// such as "3.8 of 10 GB". A share that is not known has only a dashed outline.
pub fn meter(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    value: impl Into<SharedString>,
    share: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    let (name, value) = (name.into(), value.into());
    let full = share.unwrap_or(0.).clamp(0., 1.);
    let bar = div().w_full().h(super::points(6.)).rounded_full();
    let bar = if share.is_some() {
        bar.bg(hsla(palette(cx).tile))
    } else {
        bar.border_1()
            .border_dashed()
            .border_color(hsla(palette(cx).control_edge))
    };
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(name.clone())
        .aria_value(value.clone())
        .flex()
        .flex_col()
        .gap_2()
        .w_full()
        .text_xs()
        .child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_color(hsla(palette(cx).quiet))
                        .child(name),
                )
                .child(div().min_w_0().truncate().child(value)),
        )
        .child(if full > 0. {
            bar.child(
                div()
                    .h_full()
                    // Something is never drawn as nothing.
                    .min_w(super::points(6.))
                    .w(relative(full))
                    .rounded_full()
                    .bg(filling(full, color, cx)),
            )
        } else {
            bar
        })
}

/// A share of a whole, with the percentage inside and its name below.
pub fn ring(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    share: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    let name = name.into();
    let share = share.map(|share| share.clamp(0., 1.));
    let value = share.map_or_else(|| text::NO_READING.to_owned(), percent);
    let shown = share.map_or_else(|| "–".to_owned(), percent);
    let track = hsla(palette(cx).tile);
    let color = filling(share.unwrap_or(0.), color, cx);
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(name.clone())
        .aria_value(value)
        .flex()
        .flex_none()
        .flex_col()
        .items_center()
        .gap_2()
        .text_xs()
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .size(super::points(56.))
                .font_semibold()
                .child(
                    gpui_kit::canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _| {
                            arc(bounds, 1., track, window);
                            if let Some(share) = share.filter(|share| *share > 0.) {
                                arc(bounds, share, color, window);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(shown),
        )
        .child(div().text_color(hsla(palette(cx).quiet)).child(name))
}

/// Part of a circle, clockwise from the top.
fn arc(bounds: Bounds<Pixels>, share: f32, color: Hsla, window: &mut Window) {
    const WIDTH: f32 = 6.;
    let radius = f32::from(bounds.size.width.min(bounds.size.height)) / 2. - WIDTH / 2.;
    let center = bounds.center();
    let at = |share: f32| {
        let angle = share * std::f32::consts::TAU;
        point(
            center.x + px(radius * angle.sin()),
            center.y - px(radius * angle.cos()),
        )
    };
    let mut path = PathBuilder::stroke(px(WIDTH)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: WIDTH,
        line_cap: LineCap::Round,
        ..Default::default()
    }));
    path.move_to(at(0.));
    // Half a circle at a time: the ends of a whole one are the same point.
    let half = share.min(0.5);
    for end in [half, share] {
        path.arc_to(point(px(radius), px(radius)), px(0.), false, true, at(end));
        if share <= 0.5 {
            break;
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// The last values of something, oldest first, each from 0 to 1, and `None`
/// where nothing was measured, which leaves a gap in the line. `name` says
/// what it shows and what the last one is, such as "Processor, last hour, now
/// 31%". Without two in a row there is no line to draw yet.
pub fn sparkline(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    points: Vec<Option<f32>>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    let empty = hsla(palette(cx).control_edge);
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(name)
        .w_full()
        .h_8()
        .child(
            gpui_kit::canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    if runs(&points).next().is_none() {
                        nothing_yet(bounds, empty, window);
                    } else {
                        line(bounds, &points, color, window);
                    }
                },
            )
            .size_full(),
        )
}

fn nothing_yet(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let y = bounds.bottom() - px(1.);
    let mut path = PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(4.)]);
    path.move_to(point(bounds.left(), y));
    path.line_to(point(bounds.right(), y));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn line(bounds: Bounds<Pixels>, points: &[Option<f32>], color: Hsla, window: &mut Window) {
    // Room for half the line, so its top and bottom are not cut off.
    let (top, height) = (bounds.top() + px(1.), bounds.size.height - px(2.));
    let step = bounds.size.width / (points.len() - 1) as f32;
    let mut area = PathBuilder::fill();
    let mut path = PathBuilder::stroke(px(1.5));
    for run in runs(points) {
        let places: Vec<Point<Pixels>> = run
            .map(|(at, value)| {
                point(
                    bounds.left() + step * at as f32,
                    top + height * (1. - value.clamp(0., 1.)),
                )
            })
            .collect();
        let (first, last) = (places[0], places[places.len() - 1]);
        area.move_to(point(first.x, bounds.bottom()));
        for place in &places {
            area.line_to(*place);
        }
        area.line_to(point(last.x, bounds.bottom()));
        area.close();
        path.move_to(first);
        for place in &places[1..] {
            path.line_to(*place);
        }
    }
    if let Ok(area) = area.build() {
        window.paint_path(area, color.opacity(0.14));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// The parts of a line without a gap in them, each value with its place. A
/// value on its own, with a gap at both sides, has no line to be part of.
fn runs(points: &[Option<f32>]) -> impl Iterator<Item = impl Iterator<Item = (usize, f32)> + '_> {
    let known = |value: &Option<f32>| value.is_some_and(f32::is_finite);
    let mut at = 0;
    points
        .chunk_by(move |a, b| known(a) == known(b))
        .filter_map(move |run| {
            let start = at;
            at += run.len();
            (run.len() > 1 && known(&run[0]))
                .then(|| (start..).zip(run.iter().filter_map(|value| *value)))
        })
}

/// One small square for each copy of something. A copy that does not run is
/// only an outline. `name` says it in words, such as "2 of 3 copies healthy".
pub fn copies(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    copies: &[Tone],
    kind: Kind,
    cx: &App,
) -> impl IntoElement {
    let color = kind_color(kind, cx);
    let quiet = hsla(palette(cx).control_edge);
    let squares = copies.iter().map(move |tone| {
        let square = div().size_2().rounded(px(2.));
        match tone {
            Tone::Active => square.bg(color),
            _ => square.border_1().border_color(quiet),
        }
    });
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(name)
        .flex()
        .flex_none()
        .flex_wrap()
        .gap_1()
        .children(squares)
}

/// How many there are of a kind, by its picture. What it is in says the same
/// in words.
pub fn count(kind: Kind, count: usize, cx: &App) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_1()
        .text_xs()
        .text_color(hsla(palette(cx).quiet))
        .child(
            Symbol::Kind(kind)
                .icon()
                .size_3p5()
                .text_color(kind_color(kind, cx)),
        )
        .child(count.to_string())
}

/// A line from the thing on a card to what it is joined to. When that is
/// nothing the line and its end are dashed, and `nothing` says so.
pub fn joined(
    kind: Kind,
    name: Option<String>,
    nothing: &'static str,
    cx: &App,
) -> impl IntoElement {
    let is_joined = name.is_some();
    let color = hsla(palette(cx).control_edge);
    let line = gpui_kit::canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let by = |n: f32| super::points(n).to_pixels(window.rem_size());
            // It leaves the middle of the symbol above.
            let from = point(bounds.left() + by(16.), bounds.top() - by(12.));
            let end = point(bounds.right(), bounds.center().y);
            let mut path = PathBuilder::stroke(px(1.5));
            if !is_joined {
                path = path.dash_array(&[px(3.), px(3.)]);
            }
            path.move_to(from);
            path.line_to(point(from.x, end.y - by(8.)));
            path.curve_to(point(from.x + by(8.), end.y), point(from.x, end.y));
            path.line_to(end);
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .flex_none()
    .w(super::points(36.))
    .h_8();
    let end = div()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .h_8()
        .px_3()
        .rounded(px(8.))
        .text_sm();
    div()
        .flex()
        .items_center()
        .min_w_0()
        .child(line)
        .child(match name {
            Some(name) => end
                .bg(hsla(palette(cx).tile))
                .child(
                    Symbol::Kind(kind)
                        .icon()
                        .flex_none()
                        .size_4()
                        .text_color(kind_color(kind, cx)),
                )
                .child(div().min_w_0().truncate().child(name)),
            None => end
                .border_1()
                .border_dashed()
                .border_color(color)
                .text_color(hsla(palette(cx).quiet))
                .child(div().min_w_0().truncate().child(nothing)),
        })
}

/// Something by its name, in the place where it is, such as a service on a
/// machine. `state` says how it is doing, for a screen reader.
pub fn chip(
    id: impl Into<ElementId>,
    kind: Kind,
    name: impl Into<SharedString>,
    tone: Tone,
    state: &str,
    cx: &App,
) -> impl IntoElement {
    let name = name.into();
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_label(format!("{name}, {}, {state}", kind.word()))
        .flex()
        .items_center()
        .gap_2()
        .max_w_full()
        .h_6()
        .pr_2()
        .rounded(px(8.))
        .overflow_hidden()
        .bg(hsla(palette(cx).tile))
        .text_xs()
        .child(
            div()
                .flex_none()
                .w(super::points(3.))
                .h_full()
                .bg(kind_color(kind, cx)),
        )
        .child(div().min_w_0().truncate().child(name))
        .child(dot(tone, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_a_gap_where_nothing_was_measured() {
        let read = |points: &[Option<f32>]| -> Vec<Vec<(usize, f32)>> {
            runs(points).map(Iterator::collect).collect()
        };
        let (low, high) = (Some(0.2), Some(0.8));
        assert_eq!(read(&[low, high]), [[(0, 0.2), (1, 0.8)]]);
        assert_eq!(
            read(&[None, low, high, None, Some(f32::NAN), high, low]),
            [[(1, 0.2), (2, 0.8)], [(5, 0.8), (6, 0.2)]]
        );
        assert!(read(&[low, None, high]).is_empty());
        assert!(read(&[]).is_empty());
    }
}
