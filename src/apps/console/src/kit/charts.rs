//! Numbers, drawn. A number with a maximum is a meter or a ring, and a number
//! over time a sparkline. Each also has its value in words, which a screen
//! reader reads. What is not known is drawn as unknown, never as zero.

use gpui_kit::{
    AnyElement, App, Bounds, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, PathBuilder, Pixels, Point, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div, point,
};

use super::look::{Symbol, hsla, kind_color, palette};
use super::{Gap, measure};
use crate::model::{
    look::{Kind, Tone, percent},
    text,
};

/// Keeps the space for the plots when there is no measurement to show.
pub(crate) fn waiting_for_chart(count: usize, details: AnyElement) -> Div {
    div()
        .relative()
        .child(chart_grid(
            "chart-space",
            (0..count).map(|_| {
                chart_cell("chart-space-cell")
                    .p(measure::MD)
                    .border_1()
                    .border_color(gpui_kit::transparent_black())
                    .child(div().h(measure::CHART_HEIGHT))
                    .into_any_element()
            }),
        ))
        .child(div().absolute().top_0().left_0().right_0().child(details))
}

fn chart_cell(id: &'static str) -> gpui_kit::Stateful<Div> {
    super::column(id, Gap::Small)
        .flex_1()
        .flex_basis(measure::CHART_WIDTH)
        .max_w_full()
}

/// Two plots fit together when each has enough space to be read.
pub(crate) fn chart_grid(
    id: &'static str,
    charts: impl IntoIterator<Item = AnyElement>,
) -> impl IntoElement {
    let mut charts = charts.into_iter();
    let rows = std::iter::from_fn(move || {
        let first = charts.next()?;
        Some(
            super::line("chart-pair", Gap::Small)
                .items_start()
                .child(first)
                .children(charts.next()),
        )
    });
    super::column(id, Gap::Small).children(rows)
}

/// A chart and its scale. The value follows its name, and every chart reserves
/// the same room above the plot, so longer names leave the plots aligned.
pub fn chart(
    id: &'static str,
    title: String,
    value: String,
    plot: impl IntoElement,
    scale: (impl IntoElement, impl IntoElement),
    status: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    chart_cell(id)
        .test_support()
        .p(measure::MD)
        .rounded(measure::CARD_CORNER)
        .border_1()
        .border_color(super::card::edge(cx))
        .bg(hsla(palette(cx).raised))
        .child(
            super::column("chart-caption", Gap::None)
                .h(measure::CHART_CAPTION)
                .child(
                    super::quiet(title, cx)
                        .line_height(measure::CHART_LABEL_LINE)
                        .line_clamp(measure::CHART_LABEL_LINES),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(measure::BODY)
                        .h(measure::CHART_VALUE_LINE)
                        .line_height(measure::CHART_VALUE_LINE)
                        .child(value),
                ),
        )
        .children(status)
        .child(plot)
        .child(
            super::line("chart-scale", Gap::Small)
                .h(measure::CHART_SCALE_LINE)
                .justify_between()
                .child(scale.0)
                .child(scale.1),
        )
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
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(name.clone())
        .aria_value(value.clone())
        .flex()
        .flex_col()
        .gap(measure::SM)
        .w_full()
        .text_size(measure::DETAIL)
        .child(
            div()
                .flex()
                .justify_between()
                .gap(measure::SM)
                .child(
                    div()
                        .flex_none()
                        .text_color(hsla(palette(cx).quiet))
                        .child(name),
                )
                .child(div().min_w_0().truncate().child(value)),
        )
        .child(super::meter::meter(share, color, cx))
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
    div()
        .id(id)
        .role(Role::Meter)
        .aria_label(name.clone())
        .aria_value(value)
        .flex()
        .flex_none()
        .flex_col()
        .items_center()
        .gap(measure::SM)
        .text_size(measure::DETAIL)
        .child(super::ring::ring(share, 54., color, cx))
        .child(div().text_color(hsla(palette(cx).quiet)).child(name))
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
        .h(measure::BAR_BUTTON)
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
    let y = bounds.bottom() - measure::EDGE;
    let mut path =
        PathBuilder::stroke(measure::EDGE).dash_array(&[measure::DASH, measure::DASH_SPACE]);
    path.move_to(point(bounds.left(), y));
    path.line_to(point(bounds.right(), y));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn line(bounds: Bounds<Pixels>, points: &[Option<f32>], color: Hsla, window: &mut Window) {
    // Room for half the line, so its top and bottom are not cut off.
    let (top, height) = (
        bounds.top() + measure::EDGE,
        bounds.size.height - measure::DOUBLE_EDGE,
    );
    let step = bounds.size.width / (points.len() - 1) as f32;
    let mut area = PathBuilder::fill();
    let mut path = PathBuilder::stroke(measure::STROKE);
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
        window.paint_path(area, color.opacity(measure::CHART_FILL));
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
        let square = div().size(measure::SM).rounded(measure::DOUBLE_EDGE);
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
        .gap(measure::XS)
        .children(squares)
}

/// The same in `words`, for something that its picture alone does not tell.
pub(crate) fn counted(
    symbol: Symbol,
    words: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let quiet = hsla(palette(cx).quiet);
    let color = match symbol {
        Symbol::Kind(kind) => kind_color(kind, cx),
        _ => quiet,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(measure::XS)
        .text_size(measure::DETAIL)
        .text_color(quiet)
        .child(symbol.icon().size(measure::COUNT_ICON).text_color(color))
        .child(words.into())
}

/// What a line leads to: its name, which goes on below when there is no room, and
/// what stays whole beside it, such as a port.
pub(crate) struct End {
    name: String,
    detail: Option<String>,
}

impl From<String> for End {
    fn from(name: String) -> Self {
        Self { name, detail: None }
    }
}

impl From<(String, String)> for End {
    fn from((name, detail): (String, String)) -> Self {
        Self {
            name,
            detail: Some(detail),
        }
    }
}

/// A line from the thing on a card to what it is joined to. When that is
/// nothing the line and its end are dashed, and `nothing` says so.
pub(crate) fn joined(
    kind: Kind,
    to: Option<impl Into<End>>,
    nothing: &'static str,
    cx: &App,
) -> impl IntoElement {
    let is_joined = to.is_some();
    let color = hsla(palette(cx).control_edge);
    let line = gpui_kit::canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let by = |n: f32| super::points(n).to_pixels(window.rem_size());
            // It leaves the middle of the symbol above.
            let from = point(bounds.left() + by(16.), bounds.top() - by(12.));
            let end = point(bounds.right(), bounds.center().y);
            let mut path = PathBuilder::stroke(measure::STROKE);
            if !is_joined {
                path = path.dash_array(&[measure::DASH, measure::DASH]);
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
    .w(measure::HISTORY_MARK_WIDTH)
    .h(measure::BAR_BUTTON);
    let end = div()
        .flex()
        .items_center()
        .gap(measure::SM)
        .min_w_0()
        .min_h(measure::BAR_BUTTON)
        .py(measure::XS)
        .px(measure::MD)
        .rounded(measure::CARD_CORNER)
        .text_size(measure::BODY);
    div()
        .flex()
        .items_start()
        .min_w_0()
        .child(line)
        .child(match to.map(Into::into) {
            Some(End { name, detail }) => end
                .bg(hsla(palette(cx).tile))
                .child(
                    Symbol::Kind(kind)
                        .icon()
                        .flex_none()
                        .size(measure::LG)
                        .text_color(kind_color(kind, cx)),
                )
                .child(div().min_w_0().child(name))
                .children(detail.map(|detail| {
                    let quiet = hsla(palette(cx).quiet);
                    div().flex_none().text_color(quiet).child(detail)
                })),
            None => end
                .border_1()
                .border_dashed()
                .border_color(color)
                .text_color(hsla(palette(cx).quiet))
                .child(div().min_w_0().child(nothing)),
        })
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
