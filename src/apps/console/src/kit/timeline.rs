//! What something used over time, against the most that it may use.

use super::measure;
use gpui_kit::{
    App, Bounds, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathBuilder, Pixels, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    canvas, component::ActiveTheme as _, div, point,
};

/// One line of a chart, in parts where something was not measured. Its places
/// go from 0 to 1, from the left and from the bottom.
pub struct Line {
    pub parts: Vec<Vec<(f32, f32)>>,
    /// The line that the chart is about. Others are drawn behind it.
    pub first: bool,
}

/// Lines over time. `limit` is the height of the most that may be used, drawn
/// as a dashed line. `name` says in words what the chart shows.
pub fn timeline(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    lines: Vec<Line>,
    limit: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    plot(id, name, lines, limit, color, false, cx)
}

/// A timeline that needs a full plot only when its values vary above zero.
pub(crate) fn compact_timeline(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    lines: Vec<Line>,
    limit: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    plot(id, name, lines, limit, color, true, cx)
}

fn plot(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    mut lines: Vec<Line>,
    limit: Option<f32>,
    color: Hsla,
    compact_flat: bool,
    cx: &App,
) -> impl IntoElement {
    // The line that matters is painted last, over the others.
    lines.sort_by_key(|line| line.first);
    let quiet = cx.theme().muted_foreground;
    let pale = super::system::contrast(cx).line(0.4);
    let name = name.into();
    let label = if limit.is_some() {
        format!("{name}. Dashed line: limit").into()
    } else {
        name
    };
    let flat = compact_flat
        && limit.is_none()
        && lines
            .iter()
            .flat_map(|line| line.parts.iter().flatten())
            .all(|(_, value)| *value == 0.);
    div()
        .id(id)
        .relative()
        .role(Role::Image)
        .aria_label(label)
        .w_full()
        .h(if flat {
            measure::SM
        } else {
            measure::PLOT_HEIGHT
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    across(bounds, 0., quiet.opacity(pale), &[], window);
                    if let Some(limit) = limit {
                        across(bounds, limit, quiet, &measure::LIMIT_DASHES, window);
                    }
                    for line in &lines {
                        let color = if line.first {
                            color
                        } else {
                            color.opacity(pale)
                        };
                        paint(bounds, line, color, window);
                    }
                },
            )
            .size_full(),
        )
        .children(limit.map(|limit| {
            div()
                .id("chart-limit")
                .absolute()
                .left_0()
                .right_0()
                .bottom(gpui_kit::relative(limit.clamp(0., 1.)))
                .h(measure::SM)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new("Limit").build(window, cx)
                })
        }))
}

/// Half of the thickest line, which stays inside the chart at both ends.
const EDGE: Pixels = measure::EDGE;

fn height(bounds: Bounds<Pixels>, share: f32) -> Pixels {
    let room = bounds.size.height - EDGE * 2.;
    bounds.bottom() - EDGE - room * share.clamp(0., 1.)
}

fn across(bounds: Bounds<Pixels>, share: f32, color: Hsla, dashes: &[Pixels], window: &mut Window) {
    let mut path = PathBuilder::stroke(measure::EDGE);
    if !dashes.is_empty() {
        path = path.dash_array(dashes);
    }
    let y = height(bounds, share);
    path.move_to(point(bounds.left(), y));
    path.line_to(point(bounds.right(), y));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint(bounds: Bounds<Pixels>, line: &Line, color: Hsla, window: &mut Window) {
    let mut stroke = PathBuilder::stroke(measure::STROKE);
    let mut area = PathBuilder::fill();
    for part in &line.parts {
        let mut places: Vec<_> = part
            .iter()
            .map(|(x, y)| {
                let x = bounds.left() + bounds.size.width * x.clamp(0., 1.);
                point(x, height(bounds, *y))
            })
            .collect();
        // One value alone is a short dash, so that it is seen.
        if let [alone] = places[..] {
            let left = (alone.x - measure::DOUBLE_EDGE).max(bounds.left());
            places = vec![
                point(left, alone.y),
                point(left + measure::DOUBLE_EDGE, alone.y),
            ];
        }
        let [start, rest @ ..] = &places[..] else {
            continue;
        };
        stroke.move_to(*start);
        area.move_to(point(start.x, bounds.bottom()));
        area.line_to(*start);
        for place in rest {
            stroke.line_to(*place);
            area.line_to(*place);
        }
        let end = rest.last().unwrap_or(start);
        area.line_to(point(end.x, bounds.bottom()));
        area.close();
    }
    if line.first {
        if let Ok(area) = area.build() {
            window.paint_path(area, color.opacity(measure::TIMELINE_FILL));
        }
    }
    if let Ok(stroke) = stroke.build() {
        window.paint_path(stroke, color);
    }
}
