use gpui_kit::{TestAppContext, point, px, test::TestWindowExt as _};

use super::super::{
    BlockRow, Side,
    geometry::{Camera, End, Guide, Rect, Route, runs, snap},
};

const BLOCK: Rect = Rect {
    x: 0.,
    y: 0.,
    width: 240.,
    height: 100.,
};

fn end(block: Rect, side: Side) -> End {
    let at = match side {
        Side::Left => point(block.x, block.center().y),
        Side::Right => point(block.right(), block.center().y),
        Side::Top => point(block.center().x, block.y),
        Side::Bottom => point(block.center().x, block.bottom()),
    };
    End { at, side, block }
}

#[test]
fn lines_leave_both_ports_straight_and_turn_square() {
    let sides = [Side::Left, Side::Right, Side::Top, Side::Bottom];
    let places = [
        point(400., 0.),
        point(400., 300.),
        point(-400., 37.),
        point(10., 300.),
        point(-90., -260.),
        point(250., 20.),
        point(-400., 0.),
        point(0., 400.),
    ];
    for from in sides {
        for to in sides {
            for place in places {
                let (start, end) = (end(BLOCK, from), end(BLOCK.moved(place), to));
                let route = Route::new(start, end, 5.);
                let corners = route.places();
                let context = format!("{from:?} to {to:?} at {place:?}: {corners:?}");
                assert_eq!(corners[0], start.at, "{context}");
                assert_eq!(corners[corners.len() - 1], end.at, "{context}");
                for part in corners.windows(2) {
                    assert!(
                        part[0].x == part[1].x || part[0].y == part[1].y,
                        "{context}"
                    );
                }
                // The first and last parts go away from their block.
                for (end, next) in [(start, corners[1]), (end, corners[corners.len() - 2])] {
                    let away = match end.side {
                        Side::Left => end.at.x - next.x,
                        Side::Right => next.x - end.at.x,
                        Side::Top => end.at.y - next.y,
                        Side::Bottom => next.y - end.at.y,
                    };
                    assert!(away > 0., "{:?} in {context}", end.side);
                }
                assert_eq!(route.along(0.), start.at, "{context}");
                assert_eq!(route.along(1.), end.at, "{context}");
            }
        }
    }
}

#[test]
fn a_line_bends_around_obstacles_and_follows_a_moved_end() {
    let start = end(BLOCK, Side::Right);
    let barriers = [BLOCK.moved(point(304., 0.)), BLOCK.moved(point(576., 64.))];
    for y in [0., 192.] {
        let end = end(BLOCK.moved(point(880., y)), Side::Left);
        let route = super::super::routing::route(start, end, 0., barriers.into_iter());
        assert_eq!(route.places().first(), Some(&start.at));
        assert_eq!(route.places().last(), Some(&end.at));
        assert!(route.places().len() >= 4);
        for leg in route.places().windows(2) {
            assert!(leg[0].x == leg[1].x || leg[0].y == leg[1].y);
            assert!(
                !barriers
                    .iter()
                    .any(|block| block.meets(&Rect::between(leg[0], leg[1])))
            );
        }
    }
}

#[gpui_kit::test]
async fn adjacent_blocks_share_their_wire_height_even_with_different_ports(
    cx: &mut TestAppContext,
) {
    use super::super::{BlockPosition, geometry::Place};
    use super::{COUNTER, READOUT, endpoint, readout, view::stage};

    stage(cx, |stage, window, cx| {
        let start = endpoint(COUNTER, super::counter::OUTPUT);
        let end = endpoint(READOUT, readout::MULTIPLE_INPUT);
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas
                    .observe_connection(start.clone(), end.clone())
                    .unwrap();
            });
        });
        for offset in [0., -8.] {
            stage.view.update(cx, |view, cx| {
                view.update(cx, |canvas| {
                    canvas
                        .place_block(READOUT, BlockPosition { x: 400., y: offset })
                        .unwrap();
                });
            });
            for scale in [1., 1.5, 2.] {
                stage.view.update(cx, |view, cx| {
                    view.camera.text_scale = scale;
                    cx.notify();
                });
                window.render_frame(cx);
                let view = stage.view.read(cx);
                let from = stage.port(COUNTER, &start.port, cx);
                let to = stage.port(READOUT, &end.port, cx);
                assert_eq!(from.x, view.block_bounds(COUNTER).unwrap().right());
                assert_eq!(to.x, view.block_bounds(READOUT).unwrap().left());
                assert_eq!(from.y, to.y, "offset {offset}, scale {scale}");
                let line = &view.scene.lines[0];
                let route = view.scene.route(line, &[], |_| Place::default());
                assert_eq!(route.route.places().len(), 2);
                assert!(to.x - from.x > px(16. * scale));
                let [tip, upper, lower] = route.route.arrow(8.).unwrap().map(|world| {
                    let at = view.camera.to_view(world);
                    view.bounds.origin + point(px(at.x), px(at.y))
                });
                assert_eq!(tip, to);
                assert_eq!(tip.x - upper.x, px(8. * scale));
                assert_eq!((upper.y - lower.y).abs(), px(8. * scale));
            }
        }
        let visible =
            |view: &super::super::CanvasView, endpoint: &super::super::Endpoint, keyboard| {
                let tip = view.scene.tip(endpoint).unwrap();
                super::super::paint::shows_port(view, tip, keyboard)
            };
        stage.view.update(cx, |view, cx| {
            assert!(!visible(view, &start, false));
            assert!(!visible(view, &end, false));
            view.hovered = Some(COUNTER.into());
            assert!(visible(view, &start, false));
            assert!(!visible(view, &end, false));
            view.hovered = None;
            view.select(Some(READOUT), cx);
            assert!(!visible(view, &end, false));
            view.selection.clear();
            view.focused = true;
            assert!(visible(view, &end, true));
            view.select(Some(COUNTER), cx);
            view.start_with_keys(cx);
            view.ask_where(|_| true);
            assert!(visible(view, &start, false));
            assert!(visible(view, &endpoint(READOUT, readout::INPUT), false));
            assert!(!visible(view, &end, false));
            assert!(!visible(
                view,
                &endpoint(COUNTER, super::counter::OTHER_OUTPUT),
                false,
            ));
        });
    });
}

#[test]
fn zooming_keeps_the_place_under_the_pointer_within_the_limits() {
    let camera = Camera {
        origin: point(-120., 45.),
        zoom: 0.8,
        ..Default::default()
    };
    let pointer = point(333., 217.);
    let fixed = camera.to_canvas(pointer);
    for (zoom, reached) in [(1.7, 1.7), (0.3, 0.3), (50., 2.), (0., 0.1)] {
        let zoomed = camera.zoomed(zoom, pointer);
        assert_eq!(zoomed.zoom, reached);
        let now = zoomed.to_canvas(pointer);
        assert!((now.x - fixed.x).abs() < 0.01 && (now.y - fixed.y).abs() < 0.01);
    }
}

#[test]
fn a_value_that_was_not_measured_leaves_a_gap() {
    let values = [f32::NAN, 1., 2., f32::NAN, f32::INFINITY, 0., f32::NAN];
    let parts: Vec<_> = runs(&values).collect();
    assert_eq!(parts, [(1, &[1., 2.][..]), (5, &[0.][..])]);
    assert_eq!(runs(&[f32::NAN; 3]).count(), 0);

    // Its text is only shaped again when something changed.
    let chart = |values: &[f32]| BlockRow::Chart(values.to_vec());
    assert_eq!(chart(&values), chart(&values));
    assert_ne!(chart(&values), chart(&[f32::NAN; 7]));
    assert_ne!(chart(&values), chart(&values[..6]));
}

#[test]
fn a_moved_block_settles_in_line_with_others_before_the_grid() {
    let other = BLOCK.moved(point(403., 0.));
    // Its left edge is 4 from the other's, and nothing is near its height.
    let moving = BLOCK.moved(point(399., 333.));
    let (shift, guides) = snap(moving, [other].into_iter(), 6.);
    assert_eq!((shift.x, shift.y), (4., 3.));
    assert_eq!(guides, [Guide(point(403., 0.), point(403., 436.))]);

    let (shift, guides) = snap(moving, [other].into_iter(), 3.);
    assert_eq!((shift.x, shift.y), (1., 3.));
    assert!(guides.is_empty());
}

#[test]
fn the_camera_moves_no_further_than_needed_to_show_a_block() {
    let camera = Camera::default();
    let viewport = point(1000., 800.);
    let inside = BLOCK.moved(point(300., 300.));
    assert_eq!(camera.revealing(inside, viewport), camera);
    let outside = camera.revealing(BLOCK.moved(point(900., 300.)), viewport);
    assert_eq!((outside.origin.x, outside.origin.y), (172., 0.));

    let fitted = camera.fitting(
        BLOCK.moved(point(5000., 5000.)),
        Rect::between(point(0., 0.), viewport),
    );
    assert_eq!(fitted.zoom, 1.);
    assert_eq!(fitted.shown(viewport).center(), point(5120., 5050.));
}
