//! Draws a scene. Everything is drawn straight into the window, without an
//! element for each block, and only what shows is drawn. Straight parts and
//! corners of lines are rectangles, which cost far less than paths. Text is
//! shaped once at full size and its glyphs are placed for the zoom in use, so
//! zooming never shapes text again.

use gpui_kit::{
    fill, point, px, quad, rgb, App, BorderStyle, Bounds, ContentMask, Corners, FontWeight, Hsla,
    PathBuilder, Pixels, Rgba, ShapedLine, SharedString, TransformationMatrix, Window,
};

use super::{
    geometry::{runs, Camera, Guide, Place, Rect, Route, GRID},
    map::Map,
    scene::{row_height, Item, Node, Scene, Tip, FOOT, HEAD, LABEL, PAD, WIDTH},
    view::{CanvasView, Gesture},
    BlockRow, BlockVisual, ConnectionState, Direction, Side, Tone,
};
use crate::{
    kit::{self, card::RADIUS, mark, measure},
    model::palette::{Appearance, Contrast, Palette, Rgb},
};

/// Below this zoom a block shows only its name and state, larger.
pub(super) const OVERVIEW: f32 = 0.55;
/// Below this zoom a name would be too small to read.
pub(super) const NAMELESS: f32 = 0.3;

const BEND: f32 = 10.;
const MARGIN: f32 = GRID;
const ICON: f32 = measure::CANVAS_ICON;
const ICON_CENTRE: f32 = measure::CANVAS_ICON_CENTRE;
/// The side of the square for an indicator, and the space before the next.
const INDICATOR: f32 = 8.;
const INDICATOR_GAP: f32 = 4.;

#[derive(Clone)]
struct Colors {
    appearance: Appearance,
    contrast: Contrast,
    fade: f32,
    canvas: Rgba,
    card: Hsla,
    tile: Hsla,
    edge: Hsla,
    strong: Hsla,
    ink: Hsla,
    quiet: Hsla,
    line: Hsla,
    dot: Hsla,
    focus: Hsla,
    change: Hsla,
    palette: Palette,
    warning: Hsla,
    danger: Hsla,
    healthy: Hsla,
}

fn mix(from: Rgba, to: Rgba, share: f32) -> Rgba {
    let part = |a: f32, b: f32| a + (b - a) * share;
    Rgba {
        r: part(from.r, to.r),
        g: part(from.g, to.g),
        b: part(from.b, to.b),
        a: 1.,
    }
}

impl Colors {
    /// `fade` moves every colour towards the background, for blocks that do
    /// not take part.
    fn new(appearance: Appearance, cx: &App, fade: f32) -> Self {
        let contrast = kit::system::contrast(cx);
        let palette = *kit::theme::palette_for(appearance, cx);
        // With more contrast an edge and a line are as clear as the palette has
        // them, and what steps back can still be read.
        let more = contrast == Contrast::More;
        let softer = |share| if more { 0. } else { share };
        let fade = if more { fade / 3. } else { fade };
        let base = |Rgb(value)| rgb(value);
        let canvas = base(palette.canvas);
        let faded = |colour| mix(base(colour), canvas, fade).into();
        Self {
            appearance,
            contrast,
            fade,
            canvas,
            card: faded(palette.chrome),
            tile: faded(palette.tile),
            edge: mix(
                mix(base(palette.control_edge), base(palette.edge), softer(0.93)),
                canvas,
                fade,
            )
            .into(),
            strong: faded(palette.control_edge),
            ink: faded(palette.ink),
            quiet: faded(palette.quiet),
            line: mix(
                mix(base(palette.control_edge), base(palette.edge), softer(0.3)),
                canvas,
                fade,
            )
            .into(),
            dot: mix(base(palette.edge), canvas, 0.24).into(),
            focus: base(palette.focus).into(),
            change: base(palette.change).into(),
            palette,
            warning: faded(palette.warning),
            danger: faded(palette.danger),
            healthy: faded(palette.good),
        }
    }

    fn kind(&self, node: &Node) -> Hsla {
        let Some(color) = node.color else {
            return self.quiet;
        };
        let Rgb(color) = color.shown(self.appearance, self.contrast, &self.palette);
        mix(rgb(color), self.canvas, self.fade).into()
    }

    fn tone(&self, tone: Tone) -> Hsla {
        match tone {
            Tone::Idle | Tone::Busy => self.quiet,
            Tone::Active => self.healthy,
            Tone::Warning => self.warning,
            Tone::Danger => self.danger,
        }
    }
}

/// The text of a block, shaped at 100%.
pub(super) struct Texts {
    label: ShapedLine,
    small: ShapedLine,
    detail: Option<(ShapedLine, Option<ShapedLine>)>,
    /// The name and value of each row that has them.
    rows: Vec<Option<(ShapedLine, ShapedLine)>>,
    state: Option<StateLines>,
    footer: Vec<(ShapedLine, ShapedLine)>,
}

struct StateLines {
    name: Option<ShapedLine>,
    line: ShapedLine,
    rest: Option<ShapedLine>,
}

impl StateLines {
    fn one(line: ShapedLine) -> Self {
        Self {
            name: None,
            line,
            rest: None,
        }
    }

    fn part(name: &str, state: &str, room: f32, window: &Window) -> Self {
        let line = |text, room| {
            shape(
                text,
                measure::CANVAS_TEXT_SIZE,
                FontWeight::NORMAL,
                room,
                window,
            )
        };
        let reason = line(state, f32::INFINITY);
        let width = f32::from(reason.width);
        if width <= room {
            let space = f32::from(line(": ", f32::INFINITY).width);
            let name_room = room - width - space;
            if name_room < 8. {
                return Self::one(reason);
            }
            let short = line(name, name_room);
            let name = line(&format!("{}: ", short.text), f32::INFINITY);
            return Self {
                name: Some(name),
                line: reason,
                rest: None,
            };
        }
        let at = reason.index_for_x(px(room)).unwrap_or_default();
        let at = state[..at].rfind(' ').filter(|&at| at > 0).unwrap_or(at);
        let (first, rest) = state.split_at(at);
        Self {
            name: None,
            line: line(first.trim_end(), f32::INFINITY),
            rest: Some(line(rest.trim_start(), f32::INFINITY)),
        }
    }
}

const INNER: f32 = WIDTH - MARGIN * 2.;
const BESIDE_ICON: f32 = measure::CANVAS_TEXT_START;

/// How wide the squares of the indicators are, with the space before them.
fn indicators_width(indicators: usize) -> f32 {
    match indicators {
        1..=BlockVisual::MOST_INDICATORS => {
            8. + indicators as f32 * (INDICATOR + INDICATOR_GAP) - INDICATOR_GAP
        }
        _ => 0.,
    }
}

impl Texts {
    fn new(node: &Node, window: &Window) -> Self {
        let shape = |text: &str, size, weight, room| shape(text, size, weight, room, window);
        let beside = WIDTH - BESIDE_ICON - MARGIN;
        let row = |name: &str, value: &str| {
            let value = shape(
                value,
                measure::CANVAS_TEXT_SIZE,
                FontWeight::NORMAL,
                INNER * 0.6,
            );
            let room = INNER - f32::from(value.width) - 8.;
            (
                shape(name, measure::CANVAS_TEXT_SIZE, FontWeight::NORMAL, room),
                value,
            )
        };
        Self {
            label: shape(&node.visual.label, 14., FontWeight::SEMIBOLD, beside),
            small: shape(&node.overview, 22., FontWeight::SEMIBOLD, beside),
            detail: node.visual.detail.as_ref().map(|text| {
                let tail = node.visual.detail_tail().map(|tail| {
                    shape(
                        &format!(", {tail}"),
                        measure::CANVAS_TEXT_SIZE,
                        FontWeight::NORMAL,
                        beside * 0.6,
                    )
                });
                let room = beside - tail.as_ref().map_or(0., |text| f32::from(text.width));
                (
                    shape(text, measure::CANVAS_TEXT_SIZE, FontWeight::NORMAL, room),
                    tail,
                )
            }),
            rows: node
                .visual
                .rows
                .iter()
                .map(|content| match content {
                    BlockRow::Text { name, value } | BlockRow::Meter { name, value, .. } => {
                        Some(row(name, value))
                    }
                    BlockRow::Chart(_) => None,
                })
                .collect(),
            state: if let Some(change) = node.visual.change() {
                let alarm = node
                    .visual
                    .state
                    .as_ref()
                    .is_some_and(|state| matches!(state.tone, Tone::Warning | Tone::Danger));
                let room = if alarm { beside - 16. } else { beside };
                Some(StateLines::one(shape(
                    &change.label,
                    measure::CANVAS_TEXT_SIZE,
                    FontWeight::NORMAL,
                    room,
                )))
            } else {
                node.visual.state.as_ref().map(|state| {
                    let room = beside - indicators_width(node.visual.indicators.len());
                    if let Some((name, reason)) = node
                        .visual
                        .decoration
                        .as_ref()
                        .and_then(|part| part.part_state.as_ref())
                    {
                        StateLines::part(name, reason, room, window)
                    } else {
                        StateLines::one(shape(
                            &state.text,
                            measure::CANVAS_TEXT_SIZE,
                            FontWeight::NORMAL,
                            room,
                        ))
                    }
                })
            },
            footer: node
                .visual
                .footer()
                .iter()
                .map(|part| {
                    let value = shape(
                        &part.value,
                        measure::CANVAS_TEXT_SIZE,
                        FontWeight::NORMAL,
                        beside * 0.5,
                    );
                    let between = if part.value.is_empty() { 0. } else { 8. };
                    let label = shape(
                        &part.label,
                        measure::CANVAS_TEXT_SIZE,
                        FontWeight::NORMAL,
                        beside - f32::from(value.width) - between,
                    );
                    (label, value)
                })
                .collect(),
        }
    }
}

/// One line of text, cut off with an ellipsis when it is wider than `room`.
fn shape(text: &str, size: f32, weight: FontWeight, room: f32, window: &Window) -> ShapedLine {
    let mut style = window.text_style();
    style.font_weight = weight;
    let line = |text: String| {
        let run = style.to_run(text.len());
        window
            .text_system()
            .shape_line(SharedString::from(text), px(size), &[run], None)
    };
    let text = text.replace(['\n', '\r'], " ");
    let whole = line(text.clone());
    if f32::from(whole.width) <= room {
        return whole;
    }
    let ellipsis = f32::from(line("…".into()).width);
    let end = whole
        .index_for_x(px((room - ellipsis).max(0.)))
        .unwrap_or(0);
    line(format!("{}…", text[..end].trim_end()))
}

/// Draws the view into `bounds`.
pub(super) fn paint(view: &CanvasView, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
    let keyboard = window.last_input_was_keyboard();
    let camera = view.camera;
    let appearance = view.appearance(cx);
    let viewport = point(f32::from(bounds.size.width), f32::from(bounds.size.height));
    let shown = camera.shown(viewport);
    let colors = Colors::new(appearance, cx, 0.);
    let faded = Colors::new(appearance, cx, 0.6);
    let scene = &view.scene;
    let moved = |id| view.moved(id);
    let connecting = match &view.gesture {
        Gesture::Connect(connect) => Some(connect),
        _ => None,
    };
    let mut pen = Pen {
        scale: window.scale_factor(),
        window,
        cx,
        bounds,
        camera,
        colors: &colors,
    };

    pen.background(viewport);
    pen.layer(|pen| {
        for frame in &scene.frames {
            let area = scene.frame_area(frame, moved);
            if area.meets(&shown) {
                pen.frame(&frame.label, area);
            }
        }
    });

    // The line being examined comes last, over the others.
    let search_mark = view.search_mark();
    let mut routes = Vec::new();
    let mut marked = Vec::new();
    let moving: Vec<_> = if matches!(view.gesture, Gesture::Drag(_)) {
        scene
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                let by = moved(node.id);
                (by != Place::default()).then(|| (index, node.area.moved(by)))
            })
            .collect()
    } else {
        Vec::new()
    };
    for line in &scene.lines {
        let route = scene.route(line, &moving, moved);
        if !route.bounds.grown(4.).meets(&shown) {
            continue;
        }
        let ends = [line.start, line.end].map(|tip| scene.nodes[tip.node].id);
        let selected = view.selected_line == Some(line.id);
        let emphasized = selected
            || view.hovered_line == Some(line.id)
            || ends.into_iter().any(|id| Some(id) == search_mark);
        if connecting.is_none() && emphasized {
            marked.push((route, line, selected));
        } else {
            routes.push((route, line));
        }
    }
    pen.colors = if connecting.is_some() {
        &faded
    } else {
        &colors
    };
    pen.layer(|pen| {
        // Many lines close together would weigh more than the blocks.
        let near = ((0.5 - camera.zoom) * 1.2).clamp(0., 0.4);
        let color = pen
            .colors
            .line
            .blend(Hsla::from(pen.colors.canvas).opacity(near));
        for (route, line) in &routes {
            let color = match (&line.drawn, line.removal) {
                (ConnectionState::Draft, _) => pen.colors.change,
                (_, Some(_)) => pen.colors.tone(Tone::Danger),
                _ => color,
            };
            pen.line(&route.route, &line.drawn, color, 1.5, view.pulse);
            if !matches!(line.drawn, ConnectionState::Failed(_)) {
                pen.arrow(&route.route, color);
            }
        }
    });
    pen.colors = &colors;
    pen.layer(|pen| {
        for (route, line, selected) in &marked {
            let width = if *selected { 2.5 } else { 1.75 };
            let color = match (&line.drawn, line.removal) {
                (ConnectionState::Draft, _) => pen.colors.change,
                (_, Some(_)) => pen.colors.tone(Tone::Danger),
                _ => pen.colors.ink,
            };
            pen.line(&route.route, &line.drawn, color, width, view.pulse);
            if !matches!(line.drawn, ConnectionState::Failed(_)) {
                pen.arrow(&route.route, color);
            }
        }
    });

    // Blocks that are being moved are over the ones they pass.
    let visible: Vec<usize> = (0..scene.nodes.len())
        .filter(|&index| {
            let node = &scene.nodes[index];
            node.area.moved(moved(node.id)).grown(16.).meets(&shown)
        })
        .collect();
    let on_top = |index: &usize| view.selection.contains(&scene.nodes[*index].id);
    let (upper, lower): (Vec<_>, Vec<_>) = visible.into_iter().partition(on_top);
    let clipping = view.automatic_area();
    for index in lower.into_iter().chain(upper) {
        let node = &scene.nodes[index];
        let takes_part = view.matches(node.id)
            && connecting.is_none_or(|connect| {
                connect.from.node == index
                    || (0..node.dots.len()).any(|dot| connect.fits(Tip { node: index, dot }))
            });
        pen.colors = if takes_part { &colors } else { &faded };
        let area = node.area.moved(moved(node.id));
        let touch = Touch {
            selected: view.selection.contains(&node.id),
            current: view.current == Some(node.id),
            hovered: view.hovered == Some(node.id),
            focused: view.focused,
        };
        pen.clipped(clipping, |pen| {
            pen.layer(|pen| pen.node(touch, node, area));
            // The ports sit on the edge, over it, when they can be of use.
            pen.layer(|pen| {
                for dot in 0..node.dots.len() {
                    let tip = Tip { node: index, dot };
                    if shows_port(view, tip, keyboard) {
                        pen.port(view, tip, moved(node.id));
                    }
                }
            });
        });
    }
    pen.colors = &colors;

    pen.layer(|pen| match &view.gesture {
        Gesture::Drag(drag) => {
            for guide in &drag.guides {
                pen.guide(*guide);
            }
        }
        Gesture::Band { from, to, .. } => pen.band(Rect::between(*from, *to)),
        Gesture::Connect(connect) => {
            if let Some(route) = connect.route(scene) {
                // A line that can be dropped here uses the focus colour.
                let color = match view.refusal_of_target() {
                    Some(_) => pen.colors.strong,
                    None => pen.colors.focus,
                };
                pen.line(&route, &ConnectionState::Real, color, 2., 0.);
            }
        }
        _ => {}
    });
    if let Some(connect) = connecting {
        pen.layer(|pen| pen.port(view, connect.from, Place::default()));
    }
    if let Some(tip) = view.named_port() {
        pen.layer(|pen| pen.port_name(scene, tip));
    }
    if let Some(map) = view.map() {
        pen.layer(|pen| pen.map(view, &map));
    }
}

/// Draws one block at its natural size, as it is on a canvas at rest.
pub(super) fn paint_alone(
    node: &Node,
    appearance: Appearance,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &App,
) {
    let colors = Colors::new(appearance, cx, 0.);
    let mut pen = Pen {
        scale: window.scale_factor(),
        window,
        cx,
        bounds,
        camera: Camera::default(),
        colors: &colors,
    };
    pen.layer(|pen| pen.node(Touch::default(), node, node.area));
}

pub(super) fn shows_port(view: &CanvasView, tip: Tip, keyboard: bool) -> bool {
    if let Gesture::Connect(connect) = &view.gesture {
        return connect.from == tip || connect.fits(tip);
    }
    let node = view.scene.nodes[tip.node].id;
    let wanted =
        view.hovered == Some(node) || (keyboard && view.focused && view.current == Some(node));
    let port = view.scene.dot(tip);
    wanted && (port.starts || port.connected)
}

/// What a person does with a block right now.
#[derive(Clone, Copy, Default)]
struct Touch {
    selected: bool,
    /// The keys go on from this block, also when it was taken out of the
    /// selection.
    current: bool,
    hovered: bool,
    /// The canvas has the focus.
    focused: bool,
}

struct Pen<'a> {
    window: &'a mut Window,
    cx: &'a App,
    bounds: Bounds<Pixels>,
    camera: Camera,
    colors: &'a Colors,
    /// Device pixels for each point.
    scale: f32,
}

impl Pen<'_> {
    fn clipped(&mut self, area: Option<Rect>, draw: impl FnOnce(&mut Pen<'_>)) {
        let mask = area.map(|area| ContentMask {
            bounds: self.area(area),
        });
        let Pen {
            window,
            cx,
            bounds,
            camera,
            colors,
            scale,
        } = self;
        let (cx, bounds, camera, colors, scale) = (*cx, *bounds, *camera, *colors, *scale);
        window.with_content_mask(mask, |window| {
            draw(&mut Pen {
                window,
                cx,
                bounds,
                camera,
                colors,
                scale,
            });
        });
    }

    /// Everything in one layer is drawn by kind: shadows, areas, paths and
    /// then text. That order suits a block, and one layer is one step in the
    /// window's sorting.
    fn layer(&mut self, draw: impl FnOnce(&mut Pen<'_>)) {
        // The window lends itself to the closure of its own layer.
        let Pen {
            window,
            cx,
            bounds,
            camera,
            colors,
            scale,
        } = self;
        let (cx, bounds, camera, colors, scale) = (*cx, *bounds, *camera, *colors, *scale);
        window.paint_layer(|window| {
            draw(&mut Pen {
                window,
                cx,
                bounds,
                camera,
                colors,
                scale,
            });
        });
    }

    /// An area of the viewport in the window.
    fn area(&self, area: Rect) -> Bounds<Pixels> {
        area.in_window(self.bounds)
    }

    /// An area of the canvas in the viewport.
    fn project(&self, area: Rect) -> Rect {
        self.camera.project(area)
    }

    /// The nearest device pixel.
    fn snap(&self, value: f32) -> f32 {
        (value * self.scale).round() / self.scale
    }

    fn fill(&mut self, area: Rect, radius: f32, color: Hsla) {
        let bounds = self.area(area);
        self.window
            .paint_quad(fill(bounds, color).corner_radii(px(radius)));
    }

    fn circle(&mut self, at: Place, radius: f32, inside: Hsla, border: f32, color: Hsla) {
        let bounds = self.area(Rect {
            x: at.x - radius,
            y: at.y - radius,
            width: radius * 2.,
            height: radius * 2.,
        });
        self.window.paint_quad(quad(
            bounds,
            px(radius),
            inside,
            px(border),
            color,
            BorderStyle::Solid,
        ));
    }

    /// The background, with dots that keep their distance on screen: a level
    /// of them fades in as it gets room.
    fn background(&mut self, viewport: Place) {
        let bounds = self.bounds;
        self.window.paint_quad(fill(bounds, self.colors.canvas));
        let mut gap = GRID;
        let least = GRID * 0.75;
        while gap * self.camera.magnification() < least {
            gap *= 2.;
        }
        let apart = gap * self.camera.magnification();
        let fine = self
            .colors
            .dot
            .opacity(((apart - least) / (GRID - least)).clamp(0., 1.));
        let full = self.colors.dot;
        let start = self.camera.to_canvas(Place::default());
        // Between the grid lines, where blocks have their edges.
        let first = |from: f32| (from / gap - 0.5).ceil() as i64;
        let radius = self.camera.magnification().clamp(0.55, 1.);
        self.layer(|pen| {
            let mut row = first(start.y);
            loop {
                let y = ((row as f32 + 0.5) * gap - start.y) * pen.camera.magnification();
                if y > viewport.y {
                    break;
                }
                let mut column = first(start.x);
                loop {
                    let x = ((column as f32 + 0.5) * gap - start.x) * pen.camera.magnification();
                    if x > viewport.x {
                        break;
                    }
                    let color = if row % 2 == 0 && column % 2 == 0 {
                        full
                    } else {
                        fine
                    };
                    pen.circle(point(x, y), radius, color, 0., color);
                    column += 1;
                }
                row += 1;
            }
        });
    }

    fn line(
        &mut self,
        route: &Route,
        state: &ConnectionState,
        color: Hsla,
        width: f32,
        pulse: f32,
    ) {
        let zoom = self.camera.magnification();
        let width = width * zoom.clamp(0.5, 1.4);
        match state {
            ConnectionState::Real => self.solid(route, color, width),
            ConnectionState::Draft | ConnectionState::Busy => {
                self.dashed(route, color, width);
                if *state == ConnectionState::Busy {
                    let at = self.camera.to_view(route.along(pulse));
                    self.circle(at, width * 2., color, 0., color);
                }
            }
            ConnectionState::Failed(_) => {}
        }
    }

    fn arrow(&mut self, route: &Route, color: Hsla) {
        if self.camera.zoom < NAMELESS {
            return;
        }
        let Some([at, side, other]) = route.arrow(measure::CANVAS_ARROW) else {
            return;
        };
        let on = |place| {
            let place = self.camera.to_view(place);
            self.bounds.origin + point(px(place.x), px(place.y))
        };
        let mut path = PathBuilder::fill();
        path.move_to(on(at));
        path.line_to(on(side));
        path.line_to(on(other));
        path.close();
        if let Ok(path) = path.build() {
            self.window.paint_path(path, color);
        }
    }

    /// The corners on screen, on whole device pixels so that the straight
    /// parts and the bends meet exactly.
    fn corners(&self, route: &Route, half: f32) -> Vec<Place> {
        let snap = |value: f32| self.snap(value - half) + half;
        route
            .places()
            .iter()
            .map(|&place| {
                let at = self.camera.to_view(place);
                point(snap(at.x), snap(at.y))
            })
            .collect()
    }

    fn bend(&self, before: Place, at: Place, after: Place) -> f32 {
        let length = |a: Place, b: Place| (a.x - b.x).abs() + (a.y - b.y).abs();
        self.snap(
            (BEND * self.camera.magnification())
                .min(length(before, at) / 2.)
                .min(length(at, after) / 2.),
        )
    }

    fn solid(&mut self, route: &Route, color: Hsla, width: f32) {
        let width = self.snap(width).max(1. / self.scale);
        let half = width / 2.;
        let corners = self.corners(route, half);
        let last = corners.len() - 1;
        let mut start = corners[0];
        for index in 1..=last {
            let (before, at) = (corners[index - 1], corners[index]);
            if index == last {
                self.straight(start, at, half, color);
                break;
            }
            let after = corners[index + 1];
            let radius = self.bend(before, at, after);
            let sign = |to: f32, from: f32| if to == from { 0. } else { (to - from).signum() };
            let (into, out) = (
                point(sign(at.x, before.x), sign(at.y, before.y)),
                point(sign(after.x, at.x), sign(after.y, at.y)),
            );
            let enter = point(at.x - into.x * radius, at.y - into.y * radius);
            let leave = point(at.x + out.x * radius, at.y + out.y * radius);
            self.straight(start, enter, half, color);
            self.corner(enter, at, leave, half, color);
            start = leave;
        }
    }

    fn straight(&mut self, from: Place, to: Place, half: f32, color: Hsla) {
        let part = Rect::between(from, to);
        if part.width + part.height == 0. {
            return;
        }
        // Only as wide as the line: a bend starts right where this ends.
        let area = if part.width > 0. {
            Rect {
                y: part.y - half,
                height: half * 2.,
                ..part
            }
        } else {
            Rect {
                x: part.x - half,
                width: half * 2.,
                ..part
            }
        };
        self.fill(area, 0., color);
    }

    /// A quarter of a ring, cut out of a whole one: the window only rounds a
    /// corner within its own quarter of an area.
    fn corner(&mut self, enter: Place, at: Place, leave: Place, half: f32, color: Hsla) {
        let inner = Rect::between(enter, leave);
        let radius = inner.width + half;
        // The two sides of the bend that the line runs along.
        let left = at.x <= inner.center().x;
        let top = at.y <= inner.center().y;
        let center = point(
            if left { inner.right() } else { inner.x },
            if top { inner.bottom() } else { inner.y },
        );
        let ring = Rect {
            x: center.x - radius,
            y: center.y - radius,
            width: radius * 2.,
            height: radius * 2.,
        };
        let quarter = Rect {
            x: if left { ring.x } else { center.x },
            y: if top { ring.y } else { center.y },
            width: radius,
            height: radius,
        };
        let (ring, quarter) = (self.area(ring), self.area(quarter));
        self.window
            .with_content_mask(Some(ContentMask { bounds: quarter }), |window| {
                window.paint_quad(quad(
                    ring,
                    px(radius),
                    gpui_kit::transparent_black(),
                    px(half * 2.),
                    color,
                    BorderStyle::Solid,
                ));
            });
    }

    /// Only for drafts and changes on their way, of which there are few.
    fn dashed(&mut self, route: &Route, color: Hsla, width: f32) {
        let zoom = self.camera.magnification().max(0.4);
        let corners = self.corners(route, width / 2.);
        let at = |place: Place| self.bounds.origin + point(px(place.x), px(place.y));
        let mut path = PathBuilder::stroke(px(width)).dash_array(&[px(5. * zoom), px(4. * zoom)]);
        path.move_to(at(corners[0]));
        for index in 1..corners.len() - 1 {
            let (before, corner, after) = (corners[index - 1], corners[index], corners[index + 1]);
            let radius = self.bend(before, corner, after);
            let towards = |to: Place| {
                let (x, y) = (to.x - corner.x, to.y - corner.y);
                let long = (x.abs() + y.abs()).max(f32::EPSILON);
                point(corner.x + x / long * radius, corner.y + y / long * radius)
            };
            path.line_to(at(towards(before)));
            path.curve_to(at(towards(after)), at(corner));
        }
        path.line_to(at(corners[corners.len() - 1]));
        if let Ok(path) = path.build() {
            self.window.paint_path(path, color);
        }
    }

    /// Text at a place of the viewport, centred on the height of its line.
    fn text(&mut self, line: &ShapedLine, x: f32, middle: f32, color: Hsla) {
        let zoom = self.camera.magnification();
        // Half points keep the number of glyph images small while zooming.
        let size = (f32::from(line.font_size) * zoom * 2.).round().max(2.) / 2.;
        let height = f32::from(line.ascent + line.descent) * zoom;
        let baseline = middle - height / 2. + f32::from(line.ascent) * zoom;
        let origin = self.bounds.origin + point(px(x), px(self.snap(baseline)));
        #[cfg(test)]
        tests::record(tests::Painted::Text(
            line.text.to_string(),
            point(
                origin.x.into(),
                f32::from(origin.y) + height / 2. - f32::from(line.ascent) * zoom,
            ),
            color,
        ));
        for run in &line.runs {
            for glyph in &run.glyphs {
                let at = origin + point(glyph.position.x * zoom, glyph.position.y * zoom);
                // A glyph that cannot be drawn leaves a gap.
                let _ = if glyph.is_emoji {
                    self.window.paint_emoji(at, run.font_id, glyph.id, px(size))
                } else {
                    self.window
                        .paint_glyph(at, run.font_id, glyph.id, px(size), color)
                };
            }
        }
    }

    fn icon(&mut self, path: &'static str, center: Place, side: f32, color: Hsla) {
        let side = side.round().max(4.);
        let area = Rect {
            x: center.x - side / 2.,
            y: center.y - side / 2.,
            width: side,
            height: side,
        };
        let bounds = self.area(area);
        #[cfg(test)]
        tests::record(tests::Painted::Icon(
            path,
            point(bounds.center().x.into(), bounds.center().y.into()),
        ));
        let (transformation, cx) = (TransformationMatrix::unit(), self.cx);
        // An image that is missing leaves its tile empty.
        let _ = self
            .window
            .paint_svg(bounds, path.into(), None, transformation, color, cx);
    }

    /// The ground of a group, with its label.
    fn frame(&mut self, label: &str, area: Rect) {
        let zoom = self.camera.magnification();
        let area = self.project(area);
        let (ink, edge) = (self.colors.ink, self.colors.edge);
        let bounds = self.area(area);
        self.window.paint_quad(quad(
            bounds,
            px((RADIUS + 8.) * zoom),
            ink.opacity(0.03),
            px(1.),
            edge,
            BorderStyle::Solid,
        ));
        if self.camera.zoom < NAMELESS {
            return;
        }
        let room = area.width / zoom - 32.;
        let line = shape(label, 12., FontWeight::MEDIUM, room, self.window);
        let middle = area.y + (LABEL / 2. + 7.) * zoom;
        self.text(&line, area.x + 16. * zoom, middle, self.colors.quiet);
    }

    fn node(&mut self, touch: Touch, node: &Node, area: Rect) {
        let zoom = self.camera.magnification();
        let colors = self.colors;
        let area = {
            // Whole pixels keep the edges sharp and the content still.
            let area = self.project(area);
            Rect {
                x: self.snap(area.x),
                y: self.snap(area.y),
                ..area
            }
        };
        let radius = RADIUS * zoom;
        let selected = touch.selected;
        let state = node.visual.state.as_ref();
        let small = self.camera.zoom < OVERVIEW;

        let current = touch.focused && touch.current;
        // From far away, trouble shows on the edge as well.
        let alarm =
            state.filter(|state| small && matches!(state.tone, Tone::Warning | Tone::Danger));
        let changed = node.visual.change();
        if current && (node.visual.draft || changed.is_some()) {
            let outside = 2. * zoom;
            let ring = self.area(area.grown(outside));
            self.window.paint_quad(quad(
                ring,
                px(radius + outside),
                gpui_kit::transparent_black(),
                px(outside),
                colors.focus,
                BorderStyle::Solid,
            ));
        }
        let (width, edge) = if node.visual.draft || changed.is_some() {
            (1.5, colors.change)
        } else if current {
            (2. * zoom, colors.focus)
        } else if selected {
            (2. * zoom, colors.ink)
        } else if let Some(state) = alarm {
            (1.5, colors.tone(state.tone))
        } else if state.is_some_and(|state| state.tone == Tone::Danger) {
            let edge = mix(colors.edge.into(), colors.danger.into(), 0.32).into();
            (1., edge)
        } else if touch.hovered {
            (1., colors.strong)
        } else {
            (1., colors.edge)
        };
        if matches!(node.id, Item::Group(_)) {
            // The edge of another card below it, as there are more.
            let below = self.area(Rect {
                x: area.x + 8. * zoom,
                y: area.y + 5. * zoom,
                width: area.width - 16. * zoom,
                ..area
            });
            let card = quad(
                below,
                px(radius),
                colors.card,
                px(1.),
                colors.edge,
                BorderStyle::Solid,
            );
            self.window.paint_quad(card);
        }
        let bounds = self.area(area);
        #[cfg(test)]
        tests::record(tests::Painted::Card(point(
            bounds.left().into(),
            bounds.top().into(),
        )));
        self.window.paint_quad(quad(
            bounds,
            px(radius),
            colors.card,
            px(width),
            edge,
            if node.visual.draft
                || changed.is_some()
                || state.is_some_and(|state| state.tone == Tone::Busy)
            {
                BorderStyle::Dashed
            } else {
                BorderStyle::Solid
            },
        ));

        if node.visual.draft && changed.is_none() {
            let inset = 12. * zoom;
            let at = point(area.right() - inset, area.y + inset);
            let radius = (3. * zoom).max(1.5);
            self.circle(at, radius, colors.change, 0., colors.change);
        }

        let texts = node.texts.get_or_init(|| Texts::new(node, self.window));
        if small {
            self.small(node, area, texts);
            return;
        }
        let at = |x: f32, y: f32| point(area.x + x * zoom, area.y + y * zoom);
        self.icon(
            node.icon,
            at(ICON_CENTRE, ICON_CENTRE),
            ICON * zoom,
            colors.kind(node),
        );

        match &texts.detail {
            Some((detail, tail)) => {
                let place = at(BESIDE_ICON, ICON_CENTRE);
                self.text(&texts.label, place.x, place.y, colors.ink);
                let place = at(BESIDE_ICON, ICON_CENTRE + measure::CANVAS_DETAIL_STEP);
                self.text(detail, place.x, place.y, colors.quiet);
                if let Some(tail) = tail {
                    self.text(
                        tail,
                        place.x + f32::from(detail.width) * zoom,
                        place.y,
                        colors.quiet,
                    );
                }
            }
            None => {
                let place = at(BESIDE_ICON, ICON_CENTRE);
                self.text(&texts.label, place.x, place.y, colors.ink);
            }
        }

        let mut top = HEAD;
        for (row, shaped) in node.visual.rows.iter().zip(&texts.rows) {
            if let Some((name, value)) = shaped {
                let place = at(BESIDE_ICON, top + 8.);
                self.text(name, place.x, place.y, colors.quiet);
                let end = at(WIDTH - MARGIN, 0.).x - f32::from(value.width) * zoom;
                self.text(value, end, place.y, colors.ink);
            }
            match row {
                BlockRow::Text { .. } => {}
                BlockRow::Meter { share, .. } => {
                    self.meter(at(MARGIN, top + 19.), *share, colors.kind(node));
                }
                BlockRow::Chart(values) => {
                    let place = at(MARGIN, top);
                    self.chart(
                        Rect {
                            x: place.x,
                            y: place.y,
                            width: INNER * zoom,
                            height: (row_height(row) - 8.) * zoom,
                        },
                        values,
                        colors.kind(node),
                    );
                }
            }
            top += row_height(row);
        }
        if !node.visual.rows.is_empty() {
            top += PAD;
        }

        let middle = top + FOOT - GRID * 1.5;
        if let (Some(change), Some(text)) = (changed, &texts.state) {
            self.icon(
                change.icon,
                at(ICON_CENTRE, middle),
                measure::CANVAS_CHANGE_ICON * zoom,
                colors.change,
            );
            let place = at(BESIDE_ICON, middle);
            self.text(&text.line, place.x, place.y, colors.ink);
            if let Some(state) =
                state.filter(|state| matches!(state.tone, Tone::Warning | Tone::Danger))
            {
                self.mark(at(WIDTH - MARGIN, middle), 3.5 * zoom, state.tone);
            }
        } else if let (Some(state), Some(text)) = (state, &texts.state) {
            self.mark(at(ICON_CENTRE, middle), 3.5 * zoom, state.tone);
            let place = at(BESIDE_ICON, middle);
            let color = match state.tone {
                Tone::Active | Tone::Warning | Tone::Danger => colors.tone(state.tone),
                _ => colors.quiet,
            };
            self.state_text(text, place, color);
            self.indicators(node, at(WIDTH - MARGIN, middle));
        }

        top += FOOT;
        let rows = node.visual.footer();
        for (index, (part, (label, value))) in rows.iter().zip(&texts.footer).enumerate() {
            if let Some(share) = part.fill.filter(|&share| share > 0.) {
                let tint = part.tone.map_or(colors.quiet, |tone| colors.tone(tone));
                let row = Rect {
                    x: area.x + width,
                    y: at(0., top).y,
                    width: area.width - 2. * width,
                    height: measure::CANVAS_PART_ROW * zoom
                        - if index + 1 == rows.len() { width } else { 0. },
                };
                let corner = if index + 1 == rows.len() {
                    radius - width
                } else {
                    0.
                };
                let shape = quad(
                    self.area(row),
                    Corners {
                        bottom_left: px(corner.max(0.)),
                        bottom_right: px(corner.max(0.)),
                        ..Default::default()
                    },
                    tint.opacity(0.10),
                    px(0.),
                    colors.edge,
                    BorderStyle::Solid,
                );
                let clip = self.area(Rect {
                    width: row.width * share.min(1.),
                    ..row
                });
                self.window
                    .with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        window.paint_quad(shape);
                    });
            }
            self.fill(
                Rect {
                    x: area.x + width,
                    y: at(0., top).y,
                    width: area.width - 2. * width,
                    height: 1.,
                },
                0.,
                colors.edge,
            );
            let middle = top + measure::CANVAS_PART_ROW / 2.;
            let ink = part.tone.map_or(colors.quiet, |tone| colors.tone(tone));
            if let Some(icon) = part.icon {
                self.icon(icon, at(ICON_CENTRE, middle), 12. * zoom, ink);
            }
            let place = at(BESIDE_ICON, middle);
            self.text(label, place.x, place.y, ink);
            let end = at(WIDTH - MARGIN, middle);
            self.text(value, end.x - f32::from(value.width) * zoom, end.y, ink);
            top += measure::CANVAS_PART_ROW;
        }
    }

    fn state_text(&mut self, text: &StateLines, at: Place, color: Hsla) {
        let zoom = self.camera.magnification();
        let leading = text.name.as_ref().map_or(0., |name| {
            self.text(name, at.x, at.y, color);
            f32::from(name.width) * zoom
        });
        if let Some(rest) = &text.rest {
            let half = measure::CANVAS_TEXT_SIZE / 2. * zoom;
            self.text(&text.line, at.x, at.y - half, color);
            self.text(rest, at.x, at.y + half, color);
        } else {
            self.text(&text.line, at.x + leading, at.y, color);
        }
    }

    /// A square for each indicator, up to `end`. One that does not run is hollow.
    fn indicators(&mut self, node: &Node, end: Place) {
        let zoom = self.camera.magnification();
        let indicators = &node.visual.indicators;
        if indicators.len() > BlockVisual::MOST_INDICATORS {
            return;
        }
        let color = self.colors.kind(node);
        for (index, tone) in indicators.iter().rev().enumerate() {
            let side = INDICATOR * zoom;
            let area = self.area(Rect {
                x: end.x - side - index as f32 * (INDICATOR + INDICATOR_GAP) * zoom,
                y: end.y - side / 2.,
                width: side,
                height: side,
            });
            let inside = if *tone == Tone::Active {
                color
            } else {
                self.colors.card
            };
            self.window.paint_quad(quad(
                area,
                px(2. * zoom),
                inside,
                px(1.25 * zoom),
                color,
                BorderStyle::Solid,
            ));
        }
    }

    /// A block from far away: what it is, and how it is.
    fn small(&mut self, node: &Node, area: Rect, texts: &Texts) {
        let zoom = self.camera.magnification();
        let colors = self.colors;
        let tone = node.visual.state.as_ref().map(|state| state.tone);
        let middle = area.center();
        if self.camera.zoom < NAMELESS {
            let side = 40. * zoom;
            self.icon(node.icon, middle, side, colors.kind(node));
        } else {
            let center = point(area.x + ICON_CENTRE * zoom, middle.y);
            self.icon(node.icon, center, ICON * zoom, colors.kind(node));
            self.text(
                &texts.small,
                area.x + BESIDE_ICON * zoom,
                middle.y,
                colors.ink,
            );
        }
        if let Some(tone) = tone.filter(|tone| matches!(tone, Tone::Warning | Tone::Danger)) {
            let inset = 14. * zoom;
            let at = point(area.right() - inset, area.y + inset);
            self.mark(at, (6. * zoom).max(1.75), tone);
        } else if node.visual.change().is_some() {
            let inset = 14. * zoom;
            let at = point(area.right() - inset, area.y + inset);
            self.circle(at, (4. * zoom).max(1.5), colors.change, 0., colors.change);
        }
    }

    fn mark(&mut self, at: Place, radius: f32, tone: Tone) {
        let center = self.bounds.origin + point(px(at.x), px(at.y));
        #[cfg(test)]
        tests::record(tests::Painted::Mark(
            point(center.x.into(), center.y.into()),
            tone,
        ));
        mark::draw(tone, center, radius, self.colors.tone(tone), self.window);
    }

    fn meter(&mut self, at: Place, share: f32, color: Hsla) {
        let zoom = self.camera.magnification();
        let bar = Rect {
            x: at.x,
            y: at.y,
            width: INNER * zoom,
            height: 4. * zoom,
        };
        self.fill(bar, 2. * zoom, self.colors.tile);
        let share = if share.is_finite() {
            share.clamp(0., 1.)
        } else {
            0.
        };
        if share > 0. {
            let filled = Rect {
                width: (bar.width * share).max(bar.height),
                ..bar
            };
            self.fill(filled, 2. * zoom, color);
        }
    }

    fn chart(&mut self, area: Rect, values: &[f32], color: Hsla) {
        let finite = || values.iter().copied().filter(|value| value.is_finite());
        let low = finite().fold(f32::INFINITY, f32::min);
        let high = finite().fold(f32::NEG_INFINITY, f32::max);
        if values.len() < 2 || low > high {
            return;
        }
        let range = (high - low).max(f32::EPSILON);
        let place = |index: usize, value: f32| {
            point(
                area.x + area.width * index as f32 / (values.len() - 1) as f32,
                area.bottom() - (value - low) / range * area.height,
            )
        };
        let bottom = |at: Place| point(at.x, area.bottom());
        let origin = self.bounds.origin;
        let on = |at: Place| origin + point(px(at.x), px(at.y));
        let width = 1.5 * self.camera.magnification();
        let mut line = PathBuilder::stroke(px(width));
        let mut below = PathBuilder::fill();
        let mut lines = false;
        for (first, run) in runs(values) {
            let start = place(first, run[0]);
            if run.len() == 1 {
                self.circle(start, width, color, 0., color);
                continue;
            }
            lines = true;
            line.move_to(on(start));
            below.move_to(on(bottom(start)));
            below.line_to(on(start));
            let mut end = start;
            for (index, &value) in run.iter().enumerate().skip(1) {
                end = place(first + index, value);
                line.line_to(on(end));
                below.line_to(on(end));
            }
            below.line_to(on(bottom(end)));
            below.close();
        }
        if !lines {
            return;
        }
        if let (Ok(below), Ok(line)) = (below.build(), line.build()) {
            self.window.paint_path(below, color.opacity(0.16));
            self.window.paint_path(line, color);
        }
    }

    fn port(&mut self, view: &CanvasView, tip: Tip, moved: Place) {
        let dot = view.scene.dot(tip);
        let at = self
            .camera
            .to_view(point(dot.at.x + moved.x, dot.at.y + moved.y));
        let zoom = self.camera.magnification();
        let radius = (4.5 * zoom).clamp(1.25, 7.);
        let colors = self.colors;
        if let Gesture::Connect(connect) = &view.gesture {
            let target = connect.target == Some(tip);
            if connect.from == tip || connect.fits(tip) {
                let halo = if target { 2.6 } else { 1.9 };
                let strength = if target { 0.3 } else { 0.18 };
                let glow = colors.focus.opacity(strength);
                self.circle(at, radius * halo, glow, 0., glow);
                self.circle(at, radius * 1.15, colors.focus, 0., colors.focus);
                return;
            }
        }
        let hovered = view.hovered_port == Some(tip);
        let color = if dot.start_disabled {
            colors.quiet
        } else if hovered {
            colors.ink
        } else {
            colors.strong
        };
        // An output is filled once something is connected; an input keeps an
        // open middle, so the direction of a line can be read at its ends.
        let inside = match dot.port.direction {
            Direction::Output if dot.connected => color,
            _ => colors.card,
        };
        let radius = if hovered { radius * 1.3 } else { radius };
        self.circle(at, radius, inside, (1.5 * zoom).clamp(0.5, 2.), color);
        if dot.connected && dot.port.direction == Direction::Input {
            self.circle(at, radius * 0.38, color, 0., color);
        }
    }

    /// The name of a port beside it, outside its block. It keeps its size.
    fn port_name(&mut self, scene: &Scene, tip: Tip) {
        let dot = scene.dot(tip);
        let line = shape(dot.port.name, 11., FontWeight::MEDIUM, WIDTH, self.window);
        let at = self.camera.to_view(dot.at);
        let (width, height) = (f32::from(line.width) + 12., 20.);
        let away = 12.;
        let (x, y) = match dot.port.side {
            Side::Left => (at.x - away - width, at.y - height - 8.),
            Side::Right => (at.x + away, at.y - height - 8.),
            Side::Top => (at.x + 6., at.y - away - height),
            Side::Bottom => (at.x + 6., at.y + away),
        };
        let area = Rect {
            x,
            y,
            width,
            height,
        };
        let (card, edge, ink) = (self.colors.card, self.colors.edge, self.colors.ink);
        let bounds = self.area(area);
        self.window
            .paint_quad(quad(bounds, px(5.), card, px(1.), edge, BorderStyle::Solid));
        let zoom = self.camera.zoom;
        self.camera.zoom = self.camera.text_scale.recip();
        self.text(&line, x + 6., y + height / 2., ink);
        self.camera.zoom = zoom;
    }

    fn guide(&mut self, guide: Guide) {
        let (from, to) = (self.camera.to_view(guide.0), self.camera.to_view(guide.1));
        self.straight(from, to, 0.5, self.colors.strong);
    }

    /// Everything on the canvas in one corner, with the part that shows.
    fn map(&mut self, view: &CanvasView, map: &Map) {
        let colors = self.colors;
        let panel = |pen: &mut Self, area: Rect, radius, inside: Hsla, border, edge: Hsla| {
            let bounds = pen.area(area);
            let style = BorderStyle::Solid;
            pen.window
                .paint_quad(quad(bounds, px(radius), inside, px(border), edge, style));
        };
        panel(self, map.place, 10., colors.card, 1., colors.edge);
        for node in &view.scene.nodes {
            let area = map.project(node.area.moved(view.moved(node.id)));
            // One that is far away still is a dot.
            let area = Rect {
                width: area.width.max(2.),
                height: area.height.max(2.),
                ..area
            };
            let state = node.visual.state.as_ref().map(|state| state.tone);
            let color = match state {
                Some(tone @ (Tone::Warning | Tone::Danger)) => colors.tone(tone),
                _ => colors.line,
            };
            if view.selection.contains(&node.id) {
                self.fill(area.grown(1.5), 2.5, colors.ink);
            }
            let color = color.opacity(if view.matches(node.id) { 1. } else { 0.3 });
            // A round corner costs four more pieces to draw, and there can be
            // hundreds of blocks.
            let small = area.width.min(area.height) < 5.;
            self.fill(area, if small { 0. } else { 1.5 }, color);
        }
        let shown = map.project(self.camera.shown(view.viewport()));
        let place = map.place.grown(-2.);
        let within = |x: f32, y: f32| {
            point(
                x.clamp(place.x, place.right()),
                y.clamp(place.y, place.bottom()),
            )
        };
        let shown = Rect::between(
            within(shown.x, shown.y),
            within(shown.right(), shown.bottom()),
        );
        panel(
            self,
            shown,
            4.,
            colors.ink.opacity(0.06),
            1.5,
            colors.strong,
        );
    }

    fn band(&mut self, area: Rect) {
        let bounds = self.area(self.project(area));
        let ink = self.colors.ink;
        self.window.paint_quad(quad(
            bounds,
            px(3.),
            ink.opacity(0.06),
            px(1.),
            ink.opacity(0.45),
            BorderStyle::Solid,
        ));
    }
}

#[cfg(test)]
#[path = "tests/paint_grid.rs"]
mod tests;

impl CanvasView {
    /// How far a block is from its place while it is being moved.
    pub(super) fn moved(&self, id: Item) -> Place {
        match &self.gesture {
            Gesture::Drag(drag) if self.selection.contains(&id) => drag.by,
            _ => Place::default(),
        }
    }
}
