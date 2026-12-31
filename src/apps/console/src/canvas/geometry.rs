//! Places and shapes on the canvas. Plain arithmetic, without a window.
//!
//! Canvas space has its own units: one unit is one point on screen at 100%.
//! The camera turns it into viewport space, which starts at the top left of
//! the area the canvas is drawn in.

use std::rc::Rc;

use gpui_kit::{Bounds, Pixels, Point, point, px, size};

use super::Side;

pub(super) type Place = Point<f32>;

/// Blocks settle on multiples of this, and the dots of the background are
/// twice as far apart.
pub(super) const GRID: f32 = crate::kit::measure::CANVAS_GRID;

/// How far a line leaves its port before it may turn.
pub(super) const STUB: f32 = GRID;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    /// Positions a viewport rectangle inside its window.
    pub(super) fn in_window(self, viewport: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: viewport.origin + point(px(self.x), px(self.y)),
            size: size(px(self.width), px(self.height)),
        }
    }

    pub(super) fn between(a: Place, b: Place) -> Self {
        Self {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        }
    }

    pub(super) fn right(&self) -> f32 {
        self.x + self.width
    }

    pub(super) fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub(super) fn center(&self) -> Place {
        point(self.x + self.width / 2., self.y + self.height / 2.)
    }

    pub(super) fn contains(&self, at: Place) -> bool {
        at.x >= self.x && at.x <= self.right() && at.y >= self.y && at.y <= self.bottom()
    }

    /// Whether a level line at this height runs through this area.
    fn spans(&self, y: f32) -> bool {
        y >= self.y && y <= self.bottom()
    }

    pub(super) fn meets(&self, other: &Self) -> bool {
        self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }

    pub(super) fn moved(&self, by: Place) -> Self {
        Self {
            x: self.x + by.x,
            y: self.y + by.y,
            ..*self
        }
    }

    pub(super) fn grown(&self, by: f32) -> Self {
        Self {
            x: self.x - by,
            y: self.y - by,
            width: self.width + by * 2.,
            height: self.height + by * 2.,
        }
    }

    pub(super) fn joined(&self, other: &Self) -> Self {
        Self::between(
            point(self.x.min(other.x), self.y.min(other.y)),
            point(
                self.right().max(other.right()),
                self.bottom().max(other.bottom()),
            ),
        )
    }

    /// How far a place is from this area, or zero inside it.
    fn distance(&self, to: Place) -> f32 {
        let x = (self.x - to.x).max(to.x - self.right()).max(0.);
        let y = (self.y - to.y).max(to.y - self.bottom()).max(0.);
        x.hypot(y)
    }
}

/// When the layout would put an upward step back where it started, find
/// the first free grid position above what blocks the way.
pub(super) fn step_up(from: Rect, by: f32, obstacles: impl Iterator<Item = Rect> + Clone) -> f32 {
    let over = |area: Rect| {
        obstacles.clone().filter(move |other| {
            area.x < other.right()
                && other.x < area.right()
                && area.y < other.bottom()
                && other.y < area.bottom()
        })
    };
    let mut to = from.moved(point(0., by));
    if !over(to).any(|other| other.y < from.y && (other.bottom() / GRID).ceil() * GRID == from.y) {
        return by;
    }
    while let Some(top) = over(to).map(|other| other.y).min_by(f32::total_cmp) {
        to.y = ((top - from.height) / GRID).floor() * GRID;
    }
    to.y - from.y
}

/// Which part of the canvas shows, and how large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Camera {
    /// The place on the canvas at the top left of the viewport.
    pub origin: Place,
    pub zoom: f32,
    pub text_scale: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            origin: Place::default(),
            zoom: 1.,
            text_scale: 1.,
        }
    }
}

impl Camera {
    pub(super) const CLOSEST: f32 = 2.;
    pub(super) const FURTHEST: f32 = 0.1;

    pub(super) fn magnification(self) -> f32 {
        self.zoom * self.text_scale
    }

    pub(super) fn to_view(self, at: Place) -> Place {
        point(
            (at.x - self.origin.x) * self.magnification(),
            (at.y - self.origin.y) * self.magnification(),
        )
    }

    /// Where an area of the canvas is in the viewport.
    pub(super) fn project(self, area: Rect) -> Rect {
        let start = self.to_view(point(area.x, area.y));
        Rect {
            x: start.x,
            y: start.y,
            width: area.width * self.magnification(),
            height: area.height * self.magnification(),
        }
    }

    pub(super) fn to_canvas(self, at: Place) -> Place {
        point(
            at.x / self.magnification() + self.origin.x,
            at.y / self.magnification() + self.origin.y,
        )
    }

    /// Moves what is shown along with a pointer that moved this far.
    pub(super) fn panned(self, by: Place) -> Self {
        Self {
            origin: point(
                self.origin.x - by.x / self.magnification(),
                self.origin.y - by.y / self.magnification(),
            ),
            ..self
        }
    }

    /// Zooms while the place under `around` stays where it is.
    pub(super) fn zoomed(self, zoom: f32, around: Place) -> Self {
        let zoom = zoom.clamp(Self::FURTHEST, Self::CLOSEST);
        let fixed = self.to_canvas(around);
        let magnification = zoom * self.text_scale;
        Self {
            origin: point(
                fixed.x - around.x / magnification,
                fixed.y - around.y / magnification,
            ),
            zoom,
            ..self
        }
    }

    pub(super) fn shown(self, viewport: Place) -> Rect {
        Rect {
            x: self.origin.x,
            y: self.origin.y,
            width: viewport.x / self.magnification(),
            height: viewport.y / self.magnification(),
        }
    }

    /// Shows all of `area`, never larger than life.
    pub(super) fn fitting(self, area: Rect, viewport: Rect) -> Self {
        let zoom = (viewport.width / area.width / self.text_scale)
            .min(viewport.height / area.height / self.text_scale)
            .clamp(Self::FURTHEST, 1.);
        let middle = area.center();
        let display = viewport.center();
        let magnification = zoom * self.text_scale;
        Self {
            origin: point(
                middle.x - display.x / magnification,
                middle.y - display.y / magnification,
            ),
            zoom,
            ..self
        }
    }

    /// Shows this place in the middle.
    pub(super) fn centered(self, at: Place, viewport: Place) -> Self {
        let (x, y) = (
            viewport.x / self.magnification(),
            viewport.y / self.magnification(),
        );
        Self {
            origin: point(at.x - x / 2., at.y - y / 2.),
            ..self
        }
    }

    /// Moves no further than needed to show `area`.
    pub(super) fn revealing(self, area: Rect, viewport: Place) -> Self {
        self.revealing_with_margin(area, Rect::between(Place::default(), viewport), 32.)
    }

    pub(super) fn revealing_with_margin(self, area: Rect, viewport: Rect, margin: f32) -> Self {
        let area = area.grown(margin);
        let shown = Rect::between(
            self.to_canvas(point(viewport.x, viewport.y)),
            self.to_canvas(point(viewport.right(), viewport.bottom())),
        );
        let shift = |start: f32, end: f32, from: f32, to: f32| {
            if start < from || end - start > to - from {
                start - from
            } else {
                (end - to).max(0.)
            }
        };
        Self {
            origin: point(
                self.origin.x + shift(area.x, area.right(), shown.x, shown.right()),
                self.origin.y + shift(area.y, area.bottom(), shown.y, shown.bottom()),
            ),
            ..self
        }
    }

    /// A step on the way to another camera, from 0 to 1.
    pub(super) fn towards(self, other: Self, step: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * step;
        Self {
            origin: point(
                mix(self.origin.x, other.origin.x),
                mix(self.origin.y, other.origin.y),
            ),
            zoom: mix(self.zoom, other.zoom),
            text_scale: mix(self.text_scale, other.text_scale),
        }
    }
}

/// One end of a line, with the block it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct End {
    pub at: Place,
    pub side: Side,
    pub block: Rect,
}

/// The corners of a line, from port to port. Its parts run straight along
/// one axis.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Route {
    corners: [Place; 6],
    len: usize,
    detour: Option<Rc<[Place]>>,
}

impl Route {
    /// Leaves both ports straight, and passes around the two blocks when
    /// the ports face away from each other. `lane` sets lines that turn at
    /// the same place apart.
    pub(super) fn new(start: End, end: End, lane: f32) -> Self {
        let upright = |side| matches!(side, Side::Top | Side::Bottom);
        match (upright(start.side), upright(end.side)) {
            (false, false) => Self::level(start, end, lane),
            (true, true) => Self::level(turned(start), turned(end), lane).turned(),
            (false, true) => Self::bent(start, end),
            (true, false) => Self::bent(end, start).reversed(),
        }
    }

    /// Between two ports on the left or right of their blocks.
    fn level(start: End, end: End, lane: f32) -> Self {
        let (from, to) = (direction(start.side), direction(end.side));
        let (a, b) = (start.at, end.at);
        let (out, back) = (a.x + from * STUB, b.x + to * STUB);
        if from == to {
            let turn = if from > 0. {
                out.max(back) + lane.abs()
            } else {
                out.min(back) - lane.abs()
            };
            if (back - out) * from >= 0. && end.block.spans(a.y) {
                return Self::past(a, out, end, turn);
            }
            if (out - back) * from >= 0. && start.block.spans(b.y) {
                return Self::past(b, back, start, turn).reversed();
            }
            return Self::of(&[a, point(turn, a.y), point(turn, b.y), b]);
        }
        if (back - out) * from >= 0. {
            let room = (back - out).abs() / 2.;
            let turn = on_grid(
                f32::midpoint(out, back) + lane.clamp(-room, room),
                out,
                back,
            );
            return Self::of(&[a, point(turn, a.y), point(turn, b.y), b]);
        }
        // Back between the blocks when they leave room, else below both.
        let (upper, lower) = if start.block.y <= end.block.y {
            (start.block, end.block)
        } else {
            (end.block, start.block)
        };
        let between = if lower.y - upper.bottom() >= STUB {
            on_grid(
                f32::midpoint(lower.y, upper.bottom()),
                lower.y,
                upper.bottom(),
            )
        } else {
            upper.bottom().max(lower.bottom()) + STUB
        };
        Self::of(&[
            a,
            point(out, a.y),
            point(out, between),
            point(back, between),
            point(back, b.y),
            b,
        ])
    }

    /// Around the block of `end`, which is in the way of a line that leaves
    /// `from` towards `out` and turns back at `turn`.
    fn past(from: Place, out: f32, end: End, turn: f32) -> Self {
        let around = if from.y < end.block.center().y {
            end.block.y - STUB
        } else {
            end.block.bottom() + STUB
        };
        Self::of(&[
            from,
            point(out, from.y),
            point(out, around),
            point(turn, around),
            point(turn, end.at.y),
            end.at,
        ])
    }

    /// From a port on the left or right to one on the top or bottom.
    fn bent(start: End, end: End) -> Self {
        let (a, b) = (start.at, end.at);
        let (from, to) = (direction(start.side), direction(end.side));
        if (b.x - a.x) * from >= STUB && (a.y - b.y) * to >= STUB {
            return Self::of(&[a, point(b.x, a.y), b]);
        }
        let (out, back) = (a.x + from * STUB, b.y + to * STUB);
        Self::of(&[a, point(out, a.y), point(out, back), point(b.x, back), b])
    }

    /// Leaves out corners that do not turn.
    fn of(places: &[Place]) -> Self {
        let mut route = Self {
            corners: [Place::default(); 6],
            len: 0,
            detour: None,
        };
        for (index, &place) in places.iter().enumerate() {
            if let (Some(&last), Some(&next)) = (route.places().last(), places.get(index + 1)) {
                let level = last.y == place.y && place.y == next.y;
                let upright = last.x == place.x && place.x == next.x;
                if level || upright {
                    continue;
                }
            }
            route.corners[route.len] = place;
            route.len += 1;
        }
        route
    }

    pub(super) fn places(&self) -> &[Place] {
        self.detour.as_deref().unwrap_or(&self.corners[..self.len])
    }

    /// The tip and two rear corners of the arrow at the destination.
    pub(super) fn arrow(&self, size: f32) -> Option<[Place; 3]> {
        let [.., before, end] = self.places() else {
            return None;
        };
        let (x, y) = (end.x - before.x, end.y - before.y);
        let length = x.abs() + y.abs();
        if length == 0. {
            return None;
        }
        let scale = size.min(length) / length;
        let (x, y) = (x * scale, y * scale);
        let center = point(end.x - x, end.y - y);
        Some([
            *end,
            point(center.x - y * 0.5, center.y + x * 0.5),
            point(center.x + y * 0.5, center.y - x * 0.5),
        ])
    }

    pub(super) fn with_detour(mut self, places: Vec<Place>) -> Self {
        self.detour = Some(places.into());
        self
    }

    pub(super) fn bounds(&self) -> Rect {
        let first = self.places()[0];
        self.places()
            .iter()
            .fold(Rect::between(first, first), |area, &place| {
                area.joined(&Rect::between(place, place))
            })
    }

    pub(super) fn distance(&self, to: Place) -> f32 {
        self.places()
            .windows(2)
            .map(|part| Rect::between(part[0], part[1]).distance(to))
            .fold(f32::INFINITY, f32::min)
    }

    /// The place at a share of the way, from 0 to 1.
    pub(super) fn along(&self, share: f32) -> Place {
        let length = |part: &[Place]| (part[1].x - part[0].x).abs() + (part[1].y - part[0].y).abs();
        let mut left = self.places().windows(2).map(length).sum::<f32>() * share;
        for part in self.places().windows(2) {
            let long = length(part);
            if left <= long && long > 0. {
                let step = left / long;
                return point(
                    part[0].x + (part[1].x - part[0].x) * step,
                    part[0].y + (part[1].y - part[0].y) * step,
                );
            }
            left -= long;
        }
        *self.places().last().expect("a route has both endpoints")
    }

    fn turned(mut self) -> Self {
        for place in &mut self.corners {
            *place = point(place.y, place.x);
        }
        self
    }

    fn reversed(mut self) -> Self {
        self.corners[..self.len].reverse();
        self
    }
}

fn on_grid(near: f32, one: f32, other: f32) -> f32 {
    let left = (one.min(other) / GRID).ceil();
    let right = (one.max(other) / GRID).floor();
    if left <= right {
        (near / GRID).round().clamp(left, right) * GRID
    } else {
        near
    }
}

fn direction(side: Side) -> f32 {
    match side {
        Side::Right | Side::Bottom => 1.,
        Side::Left | Side::Top => -1.,
    }
}

/// Mirrors an end so that down becomes right.
fn turned(end: End) -> End {
    End {
        at: point(end.at.y, end.at.x),
        side: match end.side {
            Side::Left => Side::Top,
            Side::Right => Side::Bottom,
            Side::Top => Side::Left,
            Side::Bottom => Side::Right,
        },
        block: Rect {
            x: end.block.y,
            y: end.block.x,
            width: end.block.height,
            height: end.block.width,
        },
    }
}

/// The values that were measured one after another, each with the place of its
/// first in the whole.
pub(super) fn runs(values: &[f32]) -> impl Iterator<Item = (usize, &[f32])> {
    let mut start = 0;
    values
        .split(|value| !value.is_finite())
        .map(move |run| {
            let first = start;
            start += run.len() + 1;
            (first, run)
        })
        .filter(|(_, run)| !run.is_empty())
}

/// A line that shows what a moved block is in line with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Guide(pub Place, pub Place);

/// Where a moved area settles: in line with another block within `reach`,
/// else on the grid. Returns how much further to move it.
pub(super) fn snap(
    moving: Rect,
    others: impl Iterator<Item = Rect>,
    reach: f32,
) -> (Place, Vec<Guide>) {
    let columns = |area: Rect| [area.x, area.center().x, area.right()];
    let lines = |area: Rect| [area.y, area.center().y, area.bottom()];
    // The shortest way to be in line, and the block to be in line with.
    let mut across: Option<(f32, f32, Rect)> = None;
    let mut down: Option<(f32, f32, Rect)> = None;
    let nearer = |best: &mut Option<(f32, f32, Rect)>, own: [f32; 3], theirs: [f32; 3], other| {
        for from in own {
            for to in theirs {
                let gap = to - from;
                if gap.abs() <= reach && best.is_none_or(|(least, ..)| gap.abs() < least.abs()) {
                    *best = Some((gap, to, other));
                }
            }
        }
    };
    for other in others {
        nearer(&mut across, columns(moving), columns(other), other);
        nearer(&mut down, lines(moving), lines(other), other);
    }
    let to_grid = |value: f32| (value / GRID).round() * GRID - value;
    let shift = point(
        across.map_or_else(|| to_grid(moving.x), |(gap, ..)| gap),
        down.map_or_else(|| to_grid(moving.y), |(gap, ..)| gap),
    );
    let settled = moving.moved(shift);
    let mut guides = Vec::new();
    if let Some((_, x, other)) = across {
        let area = settled.joined(&other);
        guides.push(Guide(point(x, area.y), point(x, area.bottom())));
    }
    if let Some((_, y, other)) = down {
        let area = settled.joined(&other);
        guides.push(Guide(point(area.x, y), point(area.right(), y)));
    }
    (shift, guides)
}
