//! Finding a block, and the map of what is out of sight.

use gpui_kit::{
    point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
    App, Modifiers, Role, TestAppContext, Window,
};

use super::{
    super::{
        geometry::{Camera, Rect},
        scene::Item,
        view::CanvasEvent,
    },
    view::{click, drag, keys, right_click, stage, Stage},
    *,
};
use crate::kit;

const FAR: BlockId = BlockId(9);
const SHELF: GroupId = GroupId(1);

impl Stage {
    /// Puts another counter far to the lower right, out of sight.
    fn far(&self, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |view, cx| {
            let position = BlockPosition { x: 4000., y: 2400. };
            view.update(cx, |canvas| {
                canvas.observe_block_at(FAR, counter::KIND, position)
            })
            .unwrap();
        });
        window.render_frame(cx);
    }

    fn map(&self, cx: &App) -> Option<Rect> {
        self.view.read(cx).map().map(|map| map.place)
    }

    /// A place in the viewport, in the window.
    fn at(&self, x: f32, y: f32, cx: &App) -> gpui_kit::Point<gpui_kit::Pixels> {
        self.view.read(cx).bounds.origin + point(px(x), px(y))
    }

    /// Where a block is on the map.
    fn mapped(&self, id: BlockId, cx: &App) -> gpui_kit::Point<gpui_kit::Pixels> {
        let view = self.view.read(cx);
        let area = view.scene.node(id).unwrap().area;
        let at = view.map().unwrap().project(area).center();
        self.at(at.x, at.y, cx)
    }

    /// Where a block is in the viewport.
    fn seen(&self, id: BlockId, cx: &App) -> Rect {
        let view = self.view.read(cx);
        let bounds = view.block_bounds(id).unwrap();
        let start = bounds.origin - view.bounds.origin;
        Rect {
            x: start.x.into(),
            y: start.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        }
    }

    fn found(&self, cx: &App) -> Vec<String> {
        self.view.read(cx).found()
    }

    fn searching(&self, cx: &App) -> bool {
        self.view.read(cx).search.is_some()
    }

    fn heard(&self, cx: &App) -> String {
        self.view.read(cx).spoken.to_string()
    }
}

fn write(text: &str, window: &mut Window, cx: &mut App) {
    window.input(text, cx);
    window.render_frame(cx);
}

#[gpui_kit::test]
fn the_map_shows_what_is_out_of_sight_and_goes_there(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        assert_eq!(stage.map(cx), None, "everything is in sight");
        stage.far(window, cx);
        let place = stage.map(cx).unwrap();
        keys(&["secondary-a"], window, cx);
        let selected = stage.selection(cx);

        let at = stage.mapped(FAR, cx);
        click(at, Modifiers::none(), window, cx);
        let viewport = stage.view.read(cx).viewport();
        let middle = stage.seen(FAR, cx).center();
        assert!((middle.x - viewport.x / 2.).abs() < 1., "{middle:?}");
        assert!((middle.y - viewport.y / 2.).abs() < 1., "{middle:?}");
        assert_eq!(stage.selection(cx), selected, "a look changes nothing");
        assert_eq!(stage.map(cx), Some(place));

        // It keeps hold of the part that shows, and the scale stays.
        let before = stage.view.read(cx).camera.origin;
        let from = stage.mapped(FAR, cx) + point(px(-4.), px(-2.));
        drag(from, from + point(px(-30.), px(-10.)), window, cx);
        let after = stage.view.read(cx).camera.origin;
        let ratio = (after.x - before.x) / (after.y - before.y);
        assert!(after.x < before.x && (ratio - 3.).abs() < 0.05, "{ratio}");

        // What is below the map is not there for the pointer.
        let nodes = stage.view.read(cx).scene.nodes.len();
        let at = stage.at(place.center().x, place.center().y, cx);
        right_click(at, window, cx);
        assert!(stage.view.read(cx).menu.is_none());
        assert_eq!(stage.view.read(cx).scene.nodes.len(), nodes);

        keys(&["f"], window, cx);
        assert_eq!(stage.map(cx), None);
    });
}

#[gpui_kit::test]
fn a_block_that_is_shown_is_not_below_the_map(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.far(window, cx);
        // The least it can move leaves the block in the lower right corner.
        stage.view.update(cx, |view, cx| view.select(Some(FAR), cx));
        window.render_frame(cx);
        let (map, seen) = (stage.map(cx).unwrap(), stage.seen(FAR, cx));
        assert!(!seen.meets(&map), "{seen:?} is below {map:?}");
        assert!(seen.x >= 0. && seen.y >= 0.);
    });
}

#[gpui_kit::test]
fn the_map_makes_way_for_the_one_selected_block(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        let height = window.viewport_size().height;
        window.resize(size(px(600.), height));
        window.bounds_changed(cx);
        stage.far(window, cx);
        // Puts this block in the lower right corner, at this zoom.
        let corner = |zoom: f32, window: &mut Window, cx: &mut App| {
            stage.view.update(cx, |view, cx| {
                let area = view.scene.node(OTHER_COUNTER).unwrap().area;
                let viewport = view.viewport();
                let origin = point(
                    area.right() + 20. - viewport.x / zoom,
                    area.bottom() + 20. - viewport.y / zoom,
                );
                view.look(
                    Camera {
                        origin,
                        zoom,
                        ..Default::default()
                    },
                    cx,
                );
            });
            window.render_frame(cx);
        };
        let named = |window: &Window| {
            let elements = window.elements();
            let map = elements.iter().find(|it| it.label() == Some("Overview"));
            map.map(|map| f32::from(map.bounds().left()))
        };
        let choose = |blocks: &[BlockId], window: &mut Window, cx: &mut App| {
            let blocks = blocks.iter().map(|&id| Item::Block(id)).collect();
            stage.view.update(cx, |view, _| view.selection = blocks);
            window.render_frame(cx);
        };

        corner(1., window, cx);
        let right = stage.map(cx).unwrap();
        assert!(stage.seen(OTHER_COUNTER, cx).meets(&right));
        assert_eq!(named(window), Some(right.x));
        choose(&[OTHER_COUNTER], window, cx);
        let left = stage.map(cx).unwrap();
        assert!(left.x < right.x && left.y == right.y);
        assert!(!stage.seen(OTHER_COUNTER, cx).meets(&left));
        assert_eq!(named(window), Some(left.x));
        // Another one, or more than one, is not in its way.
        choose(&[READOUT], window, cx);
        assert_eq!(stage.map(cx), Some(right));
        choose(&[READOUT, OTHER_COUNTER], window, cx);
        assert_eq!(stage.map(cx), Some(right));

        // So large that it is in both corners, there is no map.
        choose(&[OTHER_COUNTER], window, cx);
        corner(2., window, cx);
        assert_eq!(stage.map(cx), None);
        assert_eq!(named(window), None);
    });
}

#[gpui_kit::test]
fn a_block_is_found_with_the_keys(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        stage.far(window, cx);
        keys(&["secondary-f"], window, cx);
        assert!(stage.searching(cx));
        // These letters are keys of the canvas, but not in the field.
        write("clf", window, cx);
        assert_eq!(stage.heard(cx), "No block matches.");
        assert!(stage.view.read(cx).matches(READOUT.into()), "none fades");
        keys(&["enter", "down"], window, cx);
        assert!(stage.searching(cx), "there is nothing to choose");
        keys(&["backspace", "backspace", "backspace"], window, cx);
        assert_eq!(stage.found(cx), [""; 0]);

        write("COUNT", window, cx);
        let all = ["Counter 1", "Counter 3", "Counter 9"];
        assert_eq!(stage.found(cx), all);
        assert_eq!(stage.heard(cx), "3 blocks found. Counter 1, Counting");
        assert!(!stage.view.read(cx).matches(READOUT.into()));
        // The end of the name comes after its start, and every word counts.
        write(" 9", window, cx);
        assert_eq!(stage.found(cx), ["Counter 9"]);
        keys(&["backspace", "backspace"], window, cx);
        keys(&["down", "down", "down", "up"], window, cx);
        assert_eq!(stage.heard(cx), "Counter 9, Counting");
        keys(&["enter"], window, cx);
        assert!(!stage.searching(cx));
        assert_eq!(stage.selection(cx), [FAR]);
        let seen = stage.seen(FAR, cx);
        let viewport = stage.view.read(cx).viewport();
        assert!(seen.x >= 0. && seen.right() <= viewport.x);

        // The keys work on the canvas again.
        keys(&["/"], window, cx);
        assert!(stage.searching(cx));
        keys(&["escape"], window, cx);
        assert!(!stage.searching(cx));
        assert_eq!(stage.selection(cx), [FAR], "closing is not deselecting");
        keys(&["escape"], window, cx);
        assert!(stage.selection(cx).is_empty());
    });
    let selected = |event: &CanvasEvent| *event == CanvasEvent::Selected;
    assert!(events.iter().all(selected), "{events:?}");
}

/// With large text in a low window not all that was found fits.
#[gpui_kit::test]
fn what_was_found_grows_with_the_text_and_stays_in_sight(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.far(window, cx);
        window.resize(size(px(500.), px(240.)));
        keys(&["secondary-f"], window, cx);
        write("count", window, cx);
        let heights = |window: &Window| -> Vec<f32> {
            let rows = window.find_all_by_role(Role::ListBoxOption);
            let rows = rows.into_iter().map(|row| row.bounds().size.height.into());
            rows.collect()
        };
        assert_eq!(heights(window), [32.; 3]);
        kit::text_size::set(200, cx);
        // What the root of the application's window does.
        window.set_rem_size(px(32.));
        window.render_frame(cx);
        assert_eq!(heights(window), [64.; 3]);
        for name in ["Counter 3", "Counter 9", "Counter 1"] {
            keys(&["down"], window, cx);
            window.render_frame(cx);
            assert_eq!(stage.heard(cx), format!("{name}, Counting"));
            let rows = window.find_all_by_role(Role::ListBoxOption);
            let marked = rows
                .iter()
                .find(|row| row.label().unwrap().starts_with(name));
            let at = marked.unwrap().bounds();
            let floor = window.viewport_size().height;
            assert!(at.top() > px(0.) && at.bottom() < floor, "{name}: {at:?}");
        }
    });
}

#[gpui_kit::test]
fn a_block_is_found_in_a_collapsed_group(cx: &mut TestAppContext) {
    let events = stage(cx, |stage, window, cx| {
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| {
                canvas.create_group(SHELF, "Shelf").unwrap();
                for block in [COUNTER, OTHER_COUNTER] {
                    canvas.set_block_group(block, Some(SHELF)).unwrap();
                }
                canvas.set_group_collapsed(SHELF, true).unwrap();
            });
            view.zoom_to(0.2, cx);
        });
        window.render_frame(cx);
        keys(&["secondary-f"], window, cx);
        // By the name of its kind, which its own name does not have to have.
        write("counter 3", window, cx);
        assert_eq!(stage.found(cx), ["Counter 3"]);
        let words = "1 block found. Counter 3, Counting, in Shelf";
        assert_eq!(stage.heard(cx), words);
        assert!(stage.view.read(cx).matches(Item::Group(SHELF)));
        assert!(!stage.view.read(cx).matches(READOUT.into()));
        keys(&["enter"], window, cx);
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);
        assert_eq!(stage.view.read(cx).camera.zoom, 1., "it can be read");

        // The group itself has a name as well.
        stage.view.update(cx, |view, cx| view.fold(SHELF, true, cx));
        window.render_frame(cx);
        keys(&["/"], window, cx);
        write("shelf", window, cx);
        keys(&["enter"], window, cx);
        assert!(stage.view.read(cx).selection.contains(&Item::Group(SHELF)));
    });
    let group = SHELF;
    let collapsed = false;
    assert!(events.contains(&CanvasEvent::Folded { group, collapsed }));
}

#[gpui_kit::test]
fn a_click_chooses_what_was_found_but_never_a_hidden_block(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        keys(&["/"], window, cx);
        write("counter", window, cx);
        assert_eq!(stage.found(cx), ["Counter 1", "Counter 3"]);
        // The second row of the list, below the field.
        let middle = window.viewport_size().width / 2.;
        click(
            point(middle, px(16. + 6. + 38. + 4. + 48.)),
            Modifiers::none(),
            window,
            cx,
        );
        assert!(!stage.searching(cx));
        assert_eq!(stage.selection(cx), [OTHER_COUNTER]);

        let look = Some(Err(Refusal::new("Not for you.")));
        let hidden = Some((Action::Look, look));
        for shelf in [false, true] {
            stage.readout.action_override.replace(None);
            stage.view.update(cx, |view, cx| {
                view.refresh(cx);
                if shelf {
                    view.update(cx, |canvas| {
                        canvas.create_group(SHELF, "Shelf").unwrap();
                        canvas.set_block_group(READOUT, Some(SHELF)).unwrap();
                        canvas.set_group_collapsed(SHELF, true).unwrap();
                    });
                }
            });
            window.render_frame(cx);
            keys(&["/"], window, cx);
            write("readout", window, cx);
            assert_eq!(stage.found(cx), ["Readout"]);
            // It is hidden while the list is open.
            stage.readout.action_override.replace(hidden.clone());
            stage.refresh(cx);
            window.render_frame(cx);
            assert!(stage.found(cx).is_empty());
            assert!(!stage.heard(cx).contains("Readout"));
            keys(&["escape", "/"], window, cx);
            write("readout", window, cx);
            assert_eq!(stage.heard(cx), "No block matches.");
            keys(&["escape"], window, cx);
        }
    });
}

#[gpui_kit::test]
fn a_line_drawn_with_the_keys_needs_no_room_for_the_map(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.far(window, cx);
        let target = stage.view.read(cx).scene.node(READOUT).unwrap().area;
        let look = |view: &mut CanvasView, cx: &mut gpui_kit::Context<CanvasView>| {
            // The block is in the lower right corner, below the map.
            let viewport = view.viewport();
            let origin = point(
                target.right() + 60. - viewport.x,
                target.bottom() + 60. - viewport.y,
            );
            view.look(
                Camera {
                    origin,
                    ..Default::default()
                },
                cx,
            );
        };
        stage.view.update(cx, |view, cx| {
            view.select(Some(COUNTER), cx);
            look(view, cx);
        });
        window.render_frame(cx);
        keys(&["c"], window, cx);
        let before = stage.view.read(cx).camera;
        keys(&["right"], window, cx);
        assert!(stage.heard(cx).starts_with("Readout, "));
        assert_eq!(stage.view.read(cx).camera, before);
        keys(&["escape"], window, cx);
        assert_eq!(stage.heard(cx), "No line is drawn.");
        // Without a line there is a map, and it makes room.
        stage.view.update(cx, |view, cx| view.reveal(READOUT, cx));
        window.render_frame(cx);
        assert_ne!(stage.view.read(cx).camera, before);
    });
}

#[gpui_kit::test]
fn the_search_follows_the_blocks_and_the_pointer(cx: &mut TestAppContext) {
    stage(cx, |stage, window, cx| {
        stage.far(window, cx);
        let empty = stage.on(COUNTER, 300., 150., cx);
        right_click(empty, window, cx);
        keys(&["down", "enter"], window, cx);
        assert!(stage.searching(cx), "it is in the menu of an empty spot");
        write("counter", window, cx);
        keys(&["down", "down"], window, cx);
        // One that goes leaves the mark where it was.
        stage.view.update(cx, |view, cx| {
            view.update(cx, |canvas| canvas.forget_block(COUNTER))
                .unwrap();
        });
        window.render_frame(cx);
        assert_eq!(stage.found(cx), ["Counter 3", "Counter 9"]);
        assert_eq!(stage.heard(cx), "");
        keys(&["enter"], window, cx);
        assert_eq!(stage.selection(cx), [FAR]);

        // A press beside it closes it, and does what it does.
        stage.view.update(cx, |view, cx| view.find(window, cx));
        window.render_frame(cx);
        assert!(stage.searching(cx));
        click(stage.on(FAR, -60., 60., cx), Modifiers::none(), window, cx);
        assert!(!stage.searching(cx));
        assert!(stage.selection(cx).is_empty());
    });
}
