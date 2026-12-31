//! The map in a corner: everything on the canvas, and which part of it shows.
//! It is there only while something is out of sight.

use gpui_kit::point;

use super::geometry::{Camera, Place, Rect};
use crate::kit::measure;

const WIDTH: f32 = 180.;
const HEIGHT: f32 = 120.;
/// The space around it, and the space between its edge and the blocks.
const EDGE: f32 = 16.;
const INSET: f32 = 8.;
/// It would hide too much of a canvas that is smaller than this.
const LEAST: (f32, f32) = (560., 360.);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Map {
    /// Where it is in the viewport.
    pub place: Rect,
    /// The part of the canvas that it is about.
    area: Rect,
    scale: f32,
}

impl Map {
    /// None while `all` of the canvas is in the part that is `shown`.
    pub(super) fn new(
        all: Rect,
        shown: Rect,
        viewport: Place,
        overview: Option<f32>,
    ) -> Option<Self> {
        let in_sight = all.x >= shown.x
            && all.y >= shown.y
            && all.right() <= shown.right()
            && all.bottom() <= shown.bottom();
        let least = if overview.is_some() {
            (200., 260.)
        } else {
            LEAST
        };
        if in_sight || viewport.x < least.0 || viewport.y < least.1 {
            return None;
        }
        let (width, height, edge) = overview.map_or((WIDTH, HEIGHT, EDGE), |scale| {
            (
                measure::CANVAS_MAP_WIDTH,
                measure::CANVAS_MAP_HEIGHT,
                EDGE * scale,
            )
        });
        if viewport.x < width + 2. * edge || viewport.y < height + 2. * edge {
            return None;
        }
        let place = Rect {
            x: viewport.x - width - edge,
            y: viewport.y - height - edge,
            width,
            height,
        };
        let area = all.joined(&shown);
        let scale = ((width - INSET * 2.) / area.width).min((height - INSET * 2.) / area.height);
        Some(Self { place, area, scale })
    }

    /// This map where it does not lie over `seen`, an area of the viewport: in
    /// the other corner, or nowhere.
    pub(super) fn beside(self, seen: Rect) -> Option<Self> {
        let left = Self {
            place: Rect {
                x: EDGE,
                ..self.place
            },
            ..self
        };
        let clear = |map: &Self| !map.place.meets(&seen);
        [self, left].into_iter().find(clear)
    }

    /// An area of the canvas, on the map.
    pub(super) fn project(&self, area: Rect) -> Rect {
        let (middle, center) = (self.place.center(), self.area.center());
        Rect {
            x: middle.x + (area.x - center.x) * self.scale,
            y: middle.y + (area.y - center.y) * self.scale,
            width: area.width * self.scale,
            height: area.height * self.scale,
        }
    }

    /// The place on the canvas at a place on the map, or at the nearest one.
    pub(super) fn to_canvas(self, at: Place) -> Place {
        let within = self.place.grown(-INSET);
        let (middle, center) = (self.place.center(), self.area.center());
        point(
            center.x + (at.x.clamp(within.x, within.right()) - middle.x) / self.scale,
            center.y + (at.y.clamp(within.y, within.bottom()) - middle.y) / self.scale,
        )
    }

    /// Moves what shows so that the map does not cover this area, if there is
    /// room for that.
    pub(super) fn uncover(&self, area: Rect, camera: Camera) -> Camera {
        let seen = camera.project(area);
        let kept = self.place.grown(EDGE);
        if !seen.meets(&kept) {
            return camera;
        }
        let up = seen.bottom() - kept.y;
        let left = seen.right() - kept.x;
        let by = match (seen.y >= up, seen.x >= left) {
            (true, true) if left < up => point(-left, 0.),
            (true, _) => point(0., -up),
            (false, true) => point(-left, 0.),
            (false, false) => return camera,
        };
        camera.panned(by)
    }
}
