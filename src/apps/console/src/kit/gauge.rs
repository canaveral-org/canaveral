//! A ring for what is in use, with a mark on it for what is reserved.

use super::measure;
use std::{
    f32::consts::TAU,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    Animation, AnimationExt as _, App, Bounds, Div, ElementId, Hsla, IntoElement, LineCap,
    ParentElement as _, PathBuilder, PathStyle, Pixels, RenderOnce, StrokeOptions, Styled as _,
    Window, canvas, component::ActiveTheme as _, div, ease_in_out, point, px,
};

use super::ring::moving;

/// A [`super::ring::ring`] of the part in `used`. The part in `reserved` is a
/// pale band under it that ends in a mark, which stays in sight when more is
/// in use. Each of them can be unknown while the other is not. When one of them
/// changes, the ring moves there; `id` says which ring it is.
pub fn gauge(
    id: impl Into<ElementId>,
    used: Option<f32>,
    reserved: Option<f32>,
    size: f32,
    color: Hsla,
) -> impl IntoElement {
    let part = |part: Option<f32>| part.map(|part| part.clamp(0., 1.));
    Moving {
        id: id.into(),
        used,
        to: [part(used), part(reserved)],
        size,
        color,
    }
}

#[derive(IntoElement)]
struct Moving {
    id: ElementId,
    used: Option<f32>,
    to: Parts,
    size: f32,
    color: Hsla,
}

/// What is in use and what is reserved.
type Parts = [Option<f32>; 2];

/// How long a ring is on its way.
const TIME: Duration = Duration::from_millis(400);

/// Where a ring comes from and goes to, since when, and how often it changed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Way {
    from: Parts,
    to: Parts,
    since: Instant,
    changes: usize,
}

impl Way {
    /// A ring that is new is where it should be.
    fn new(to: Parts, now: Instant) -> Self {
        Self {
            from: to,
            to,
            since: now,
            changes: 0,
        }
    }

    /// Goes to `to` from where the ring is now. What is in use and what is
    /// reserved come one after the other, so it can still be on its way.
    fn turn(&mut self, to: Parts, now: Instant) {
        if self.to != to {
            *self = Self {
                from: self.at(self.done(now)),
                to,
                since: now,
                changes: self.changes + 1,
            };
        }
    }

    /// As [`Self::turn`], or without a way when rings stay `still`. Then
    /// nothing is left to repeat when motion is wanted again.
    fn follow(&mut self, to: Parts, now: Instant, still: bool) {
        if still {
            *self = Self::new(to, now);
        } else {
            self.turn(to, now);
        }
    }

    /// How much of the way is done.
    fn done(&self, now: Instant) -> f32 {
        let passed = now.saturating_duration_since(self.since);
        ease_in_out((passed.as_secs_f32() / TIME.as_secs_f32()).min(1.))
    }

    /// Where the ring is when so much of the way is `done`. It does not grow
    /// out of what was not known, as if that had been nothing.
    fn at(&self, done: f32) -> Parts {
        let part = |index: usize| match (self.from[index], self.to[index]) {
            (Some(from), Some(to)) => Some(from + (to - from) * done),
            (_, to) => to,
        };
        [part(0), part(1)]
    }
}

impl RenderOnce for Moving {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let to = self.to;
        let now = Instant::now();
        let still = cx.reduce_motion();
        let way = window.use_keyed_state(self.id.clone(), cx, |_, _| Way::new(to, now));
        let way = way.update(cx, |way, _| {
            way.follow(to, now, still);
            *way
        });
        let color = self.color;
        let ink = cx.theme().foreground.opacity(measure::RESERVATION_MARK);
        let pale = color.opacity(super::system::contrast(cx).band(0.3));
        let ring = moving(self.used, self.size, color, cx);
        let draw = move |this: Div, done: f32| {
            let [used, reserved] = way.at(done);
            let reserved = reserved.filter(|part| *part > 0.);
            let band = move |bounds, window: &mut Window| {
                if let Some(part) = reserved {
                    arc(bounds, 0., part, pale, window);
                }
            };
            let mark = move |bounds: Bounds<Pixels>, window: &mut Window| {
                if let Some(part) = reserved {
                    // About as thick on a small ring as on a large one.
                    let half = 1. / f32::from(bounds.size.width) / 2.;
                    arc(bounds, part - half, part + half, ink, window);
                }
            };
            this.child(layer(band)).child(ring(used)).child(layer(mark))
        };
        let gauge = div().relative().flex_none().size(super::points(self.size));
        if way.changes == 0 {
            return draw(gauge, 1.).into_any_element();
        }
        let id = ElementId::NamedChild(Arc::new(self.id), format!("change-{}", way.changes).into());
        let change = Animation::new(TIME).with_easing(ease_in_out);
        gauge.with_animation(id, change, draw).into_any_element()
    }
}

fn layer(paint: impl FnOnce(Bounds<Pixels>, &mut Window) + 'static) -> Div {
    div().absolute().top_0().left_0().size_full().child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| paint(bounds, window),
        )
        .size_full(),
    )
}

/// From one part of the ring to another, clockwise from the top.
fn arc(bounds: Bounds<Pixels>, from: f32, to: f32, color: Hsla, window: &mut Window) {
    let outer = f32::from(bounds.size.width) / 2.;
    // As wide as the ring itself.
    let width = outer * 0.23;
    let radius = outer - width / 2.;
    let center = bounds.center();
    let at = |part: f32| {
        let angle = part * TAU - TAU / 4.;
        center + point(px(radius * angle.cos()), px(radius * angle.sin()))
    };
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Butt,
        ..StrokeOptions::default()
    }));
    path.move_to(at(from));
    // In quarters: an arc of a half or more has two ways round.
    let steps = ((to - from) * 4.).ceil().max(1.) as usize;
    for step in 1..=steps {
        let part = from + (to - from) * step as f32 / steps as f32;
        path.arc_to(
            point(px(radius), px(radius)),
            measure::ORIGIN,
            false,
            true,
            at(part),
        );
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_moves_from_where_it_was_to_where_it_is() {
        let now = Instant::now();
        let mut way = Way::new([Some(0.2), Some(0.4)], now);
        // The same numbers again are no change.
        way.turn([Some(0.2), Some(0.4)], now);
        assert_eq!(way.changes, 0);
        way.turn([Some(0.6), Some(0.4)], now);
        assert_eq!(way.changes, 1);
        assert_eq!(way.at(0.), [Some(0.2), Some(0.4)]);
        assert_eq!(way.at(1.), [Some(0.6), Some(0.4)]);
        let half = way.at(0.5)[0].unwrap();
        assert!((half - 0.4).abs() < 1e-6, "{half}");
    }

    #[test]
    fn a_ring_that_is_still_on_its_way_goes_on_from_there() {
        let start = Instant::now();
        let mut way = Way::new([Some(0.2), Some(0.4)], start);
        way.turn([Some(0.6), Some(0.4)], start);
        // What is reserved comes when half the time is over.
        way.turn([Some(0.6), Some(0.8)], start + TIME / 2);
        let [used, reserved] = way.at(0.);
        assert!((used.unwrap() - 0.4).abs() < 1e-3, "{used:?}");
        assert_eq!(reserved, Some(0.4));
        assert_eq!(way.at(1.), [Some(0.6), Some(0.8)]);
        // Once it has arrived, it starts from there.
        way.turn([Some(0.1), Some(0.8)], start + TIME * 3);
        assert_eq!(way.at(0.), [Some(0.6), Some(0.8)]);
    }

    #[test]
    fn a_ring_repeats_nothing_after_less_motion() {
        let now = Instant::now();
        let mut way = Way::new([Some(0.2), None], now);
        way.follow([Some(0.6), None], now, false);
        assert_eq!(way.changes, 1);
        way.follow([Some(0.8), None], now, true);
        assert_eq!((way.changes, way.at(0.)), (0, [Some(0.8), None]));
        way.follow([Some(0.8), None], now, false);
        assert_eq!(way.changes, 0);
    }

    #[test]
    fn a_ring_does_not_move_out_of_what_was_not_known() {
        let now = Instant::now();
        let mut way = Way::new([None, Some(0.4)], now);
        way.turn([Some(0.6), None], now);
        assert_eq!(way.at(0.), [Some(0.6), None]);
        way.turn([None, None], now);
        assert_eq!(way.at(0.), [None, None]);
    }
}
