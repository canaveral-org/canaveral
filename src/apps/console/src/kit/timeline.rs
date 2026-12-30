//! What something used over time, against the most that it may use.

use super::measure;
use gpui_kit::{
    canvas, component::ActiveTheme as _, div, point, px, App, Bounds, ElementId, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, Pixels, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};

/// One line of a chart, in parts where something was not measured. Its places
/// go from 0 to 1, from the left and from the bottom.
pub struct Line {
    pub parts: Vec<Vec<(f32, f32)>>,
    /// The line that the chart is about. Others are drawn behind it.
    pub first: bool,
}

const LIMIT: [f32; 2] = [4., 3.];

/// Lines over time. `limit` is the height of the most that may be used, drawn
/// as a dashed line. `name` says in words what the chart shows.
pub fn timeline(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    mut lines: Vec<Line>,
    limit: Option<f32>,
    color: Hsla,
    cx: &App,
) -> impl IntoElement {
    // The line that matters is painted last, over the others.
    lines.sort_by_key(|line| line.first);
    let quiet = cx.theme().muted_foreground;
    let pale = super::system::contrast(cx).line(0.4);
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(name)
        .w_full()
        .h(measure::PLOT_HEIGHT)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    across(bounds, 0., quiet.opacity(pale), &[], window);
                    if let Some(limit) = limit {
                        across(bounds, limit, quiet, &LIMIT, window);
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
}

/// A short piece of the line that shows a limit, for beside its name.
pub fn limit_mark(cx: &App) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let mark = move |bounds, (), window: &mut Window, _: &mut App| {
        across(bounds, 0.5, quiet, &LIMIT, window);
    };
    div()
        .flex_none()
        .w(measure::AXIS_TICK)
        .h(measure::SM)
        .child(canvas(|_, _, _| (), mark).size_full())
}

/// Half of the thickest line, which stays inside the chart at both ends.
const EDGE: Pixels = measure::EDGE;

fn height(bounds: Bounds<Pixels>, share: f32) -> Pixels {
    let room = bounds.size.height - EDGE * 2.;
    bounds.bottom() - EDGE - room * share.clamp(0., 1.)
}

fn across(bounds: Bounds<Pixels>, share: f32, color: Hsla, dashes: &[f32], window: &mut Window) {
    let mut path = PathBuilder::stroke(measure::EDGE);
    if !dashes.is_empty() {
        path = path.dash_array(&dashes.iter().map(|dash| px(*dash)).collect::<Vec<_>>());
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
