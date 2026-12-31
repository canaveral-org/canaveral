//! A new service from the canvas: where the form opens, and where the block
//! of the service goes.

use std::thread;

use canaveral_console::{canvas::DisplayNode, screens::new_service::NewServiceScreen};
use canaveral_sdk::testing::FakeRequest;
use gpui_kit::{
    InputEvent as _, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollDelta, ScrollEvent, VisualTestContext, point, px, size,
};
use serde_json::json;

use super::{
    common::{ADA, found_image, retype, value},
    *,
};

fn form(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) -> Entity<NewServiceScreen> {
    let form = cx.update(|cx| screen.read(cx).form().cloned());
    form.expect("the form was opened")
}

/// Names an image that the registry has.
fn name_image(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    form: &Entity<NewServiceScreen>,
) {
    let version = json!([{
        "architecture": "x86_64", "available": true, "downloadBytes": 1024,
        "command": ["nginx"], "args": [], "ports": [8080], "problems": [],
    }]);
    let answer = FakeResponse::new(200, found_image(version));
    fixture.api.reply("lookupImage", answer);
    let field = cx.update(|cx| form.read(cx).image().clone());
    retype(cx, window, &field, "nginx:1.29");
    press(cx, window, &["enter"]);
}

/// Clicks a control, and does not wait for what is asked of the API.
fn tap(cx: &mut TestAppContext, window: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Adds the service of the form to the changes that wait.
fn add(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "create");
    let tree = spoken(cx, window);
    assert!(!tree.contains("Look up"), "the form is still open: {tree}");
    assert!(tree.contains("not applied yet."), "{tree}");
}

/// Applies the changes that wait. Nothing is answered yet.
fn apply(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "review");
    tap(cx, window, "apply");
}

/// Adds the service of the form and applies it, and shows the canvas with it.
fn create(cx: &mut TestAppContext, window: AnyWindowHandle, fixture: &Fixture, shop: &mut Shop) {
    add(cx, window);
    let answer = fixture.api.reply_later("createService");
    apply(cx, window);
    shop.create(fixture, answer);
    for _ in 0..2 {
        settle(cx);
        spoken(cx, window);
    }
}

/// The services that were asked for, once there are this many requests.
fn asked(fixture: &Fixture, count: usize) -> Vec<FakeRequest> {
    let asked = (0..5_000).find_map(|_| {
        thread::sleep(Duration::from_millis(1));
        let mut requests = fixture.api.requests();
        requests.retain(|request| request.operation == "createService");
        (requests.len() >= count).then_some(requests)
    });
    asked.expect("services are asked for")
}

/// Opens an empty form with an image that is there, and this name.
fn plan(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
    called: &str,
) -> Entity<NewServiceScreen> {
    click(cx, window, "add-service");
    let form = form(cx, screen);
    name_image(cx, fixture, window, &form);
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, called);
    form
}

/// Selects a block, as a click on it does.
fn select(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
    block: u64,
) -> String {
    cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().clone();
        view.update(cx, |view, cx| view.select(Some(BlockId(block)), cx));
    });
    spoken(cx, window)
}

/// Whether the keyboard works on the canvas.
fn keys_on_canvas(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
) -> bool {
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().expect("a canvas is on screen");
        view.focus_handle(cx).is_focused(window)
    })
    .unwrap()
}

/// Moves the block of the form to a spot that it would not get by itself.
fn move_down(cx: &mut TestAppContext, window: AnyWindowHandle, screen: &Entity<ProjectCanvas>) {
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["alt-shift-down", "alt-shift-down"]);
}

/// How far apart two places are, along the axis where that is most.
fn apart(one: BlockPosition, other: BlockPosition) -> f32 {
    (one.x - other.x).abs().max((one.y - other.y).abs())
}

#[gpui_kit::test]
async fn canvas_blocks_controls_and_changes_share_the_window_grid(cx: &mut TestAppContext) {
    canvas_grid(cx, 5).await;
}

#[gpui_kit::test]
async fn thirty_blocks_fit_around_canvas_controls(cx: &mut TestAppContext) {
    canvas_grid(cx, 30).await;
}

#[gpui_kit::test]
async fn sixty_blocks_fit_around_canvas_controls(cx: &mut TestAppContext) {
    canvas_grid(cx, 60).await;
}

#[gpui_kit::test]
async fn a_hundred_blocks_fit_around_canvas_controls(cx: &mut TestAppContext) {
    canvas_grid(cx, 100).await;
}

#[gpui_kit::test]
async fn a_large_canvas_opens_centred_at_the_largest_text_size(cx: &mut TestAppContext) {
    use canaveral_console::{
        canvas::{DisplayNode, Zoom},
        kit,
    };
    use gpui_kit::{Bounds, VisualTestContext, point, px, size};

    let fixture = Fixture::signed_in();
    let shop = Shop::new(5);
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    cx.update(|cx| kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(2560.), px(1440.)));
    settle(cx);
    shop.answer(&fixture);
    fixture.answer_projects();
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, project()));
    fixture.api.reply("listProjectMembers", admin());
    visit(cx, window, &shell, canvas_route());

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let canvas = window.find("canvas").bounds();
        let screen = shell
            .read(cx)
            .screens()
            .project_canvas(parsed(LAB), parsed(PROJECT))
            .unwrap()
            .clone();
        let view = screen.read(cx).view().unwrap();
        let view = view.read(cx);
        let cards = view
            .canvas()
            .display_nodes(Zoom::Normal)
            .filter_map(|node| match node {
                DisplayNode::Block { id, .. } => view.block_bounds(id),
                DisplayNode::Group { .. } => None,
            });
        let overview = cards
            .reduce(|area, card| {
                Bounds::from_corners(
                    point(area.left().min(card.left()), area.top().min(card.top())),
                    point(
                        area.right().max(card.right()),
                        area.bottom().max(card.bottom()),
                    ),
                )
            })
            .unwrap();
        let offset = overview.center() - canvas.center();
        assert!(
            offset.x.abs() < px(144.) && offset.y.abs() < px(144.),
            "{overview:?} is not centred in {canvas:?}"
        );
        assert_eq!(
            view.block_bounds(canaveral_console::canvas::BlockId(0))
                .unwrap()
                .size
                .width,
            px(416.)
        );
    })
    .unwrap();
}

async fn canvas_grid(cx: &mut TestAppContext, count: usize) {
    use canaveral_console::kit;

    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    for _ in 1..count {
        shop.service("worker", 1);
    }
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let resize = |cx: &mut TestAppContext, scale: f32, width: f32| {
        VisualTestContext::from_window(window, cx)
            .simulate_resize(size(px(width * scale), px(690. * scale)));
    };
    resize(cx, 1., 1058.);
    cx.update(|cx| cx.set_reduce_motion(true));
    let saved = visible_positions(cx, &screen);
    assert_eq!(saved.len(), count);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let canvas = window.find("canvas").bounds();
        let frame = window.find("work-frame").bounds();
        let tools = window.find("canvas-tools").bounds();
        let first = screen
            .read(cx)
            .view()
            .unwrap()
            .read(cx)
            .block_bounds(BlockId(0))
            .unwrap();
        assert_eq!(
            (first.left() - frame.left(), first.top() - frame.top()),
            (px(64.), px(64.))
        );
        assert_eq!(
            (tools.left() - frame.left(), tools.size.width),
            (px(16.), px(32.))
        );
        assert_eq!(first.left() - tools.right(), px(16.));
        assert_eq!(canvas.top(), frame.top());
        assert_eq!(canvas.bottom(), frame.bottom());
        window.focus(&screen.read(cx).view().unwrap().focus_handle(cx), cx);
    })
    .unwrap();

    press(cx, window, &["q"]);
    for waiting in [false, true] {
        if waiting {
            resize(cx, 1., 1058.);
            cx.update(|cx| kit::text_size::set(100, cx));
            plan(cx, &fixture, window, &screen, "grid-check");
            add(cx, window);
        }
        for beside in [false, true] {
            if beside {
                shop.answer_panel(&fixture);
                choose(cx, window, &screen, web());
            }
            for percent in [100, 150, 200] {
                let context = (count, percent, waiting, beside);
                let scale = f32::from(percent) / 100.;
                cx.update(|cx| kit::text_size::set(percent, cx));
                resize(cx, scale, 1058.);
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let view = screen.read(cx).view().unwrap().clone();
                    let canvas = window.find("canvas").bounds();
                    let tools = window.find("canvas-tools").bounds();
                    assert_eq!(tools.left() - canvas.left(), px(16. * scale), "{context:?}");
                    assert_eq!(tools.size.width, px(32. * scale), "{context:?}");
                    assert_eq!(
                        canvas.bottom() - tools.bottom(),
                        px(16. * scale),
                        "{context:?}"
                    );
                    let actions = window.find("canvas-actions").bounds();
                    let views = window.find("views").bounds();
                    let new = window.find("add-service").bounds();
                    assert_eq!(new.left() - views.right(), px(8. * scale), "{context:?}");
                    assert_eq!(views.top(), new.top(), "{context:?}");
                    assert_eq!(views.size.height, px(32. * scale), "{context:?}");
                    assert_eq!(views.size.height, new.size.height, "{context:?}");
                    let bar = window.try_find("canvas-changes").map(|bar| bar.bounds());
                    let map = window.try_find("overview").map(|map| map.bounds());
                    assert_eq!(waiting, bar.is_some(), "{context:?}");
                    if let Some(bar) = bar {
                        assert_eq!(bar.top() - canvas.top(), px(16. * scale), "{context:?}");
                        assert_eq!(bar.center().x, canvas.center().x, "{context:?}");
                        for button in ["review", "canvas-deploy"] {
                            let size = window.find(button).bounds().size;
                            assert_eq!(size.height, px(28. * scale), "{button} {context:?}");
                        }
                        let pencil = window.find("canvas-change-icon").bounds();
                        assert_eq!(pencil.left() - bar.left(), px(16. * scale), "{context:?}");
                        if actions.top() == bar.top() {
                            assert!(actions.left() >= bar.right(), "{context:?}");
                        } else {
                            assert!(actions.top() >= bar.bottom(), "{context:?}");
                        }
                    }
                    assert_eq!(
                        canvas.right() - actions.right(),
                        px(16. * scale),
                        "{context:?}"
                    );

                    let fitted = view.read(cx);
                    let chosen = fitted.selection().next();
                    let draft = || {
                        fitted
                            .canvas()
                            .display_nodes(Zoom::Normal)
                            .find_map(|block| match block {
                                DisplayNode::Block {
                                    id,
                                    view: BlockView::Known(visual),
                                    ..
                                } if visual.draft => Some(id),
                                _ => None,
                            })
                    };
                    let held = chosen.or_else(|| waiting.then(draft).flatten());
                    if let Some(block) = fitted.block_bounds(held.unwrap_or(BlockId(0))) {
                        assert!(
                            block.left() >= tools.right() - px(0.5),
                            "{context:?}: {block:?}"
                        );
                        assert!(
                            block.right() <= canvas.right() + px(0.5),
                            "{context:?}: {block:?}"
                        );
                        assert!(
                            block.top() >= actions.bottom() - px(0.5),
                            "{context:?}: {block:?}"
                        );
                        assert!(
                            block.bottom() <= canvas.bottom() + px(0.5),
                            "{context:?}: {block:?}"
                        );
                        if let Some(map) = map {
                            assert!(block.bottom() <= map.top(), "{context:?}: {block:?}");
                        }
                    }
                    if count == 100 && !beside && !waiting && percent == 100 {
                        assert!(map.is_some(), "{context:?}");
                        let first = fitted.block_bounds(BlockId(0)).unwrap();
                        let magnification =
                            f32::from(first.size.width) / kit::measure::CANVAS_BLOCK;
                        assert!((magnification - 0.55).abs() <= 0.001, "{magnification}");
                    }
                    if beside {
                        assert!(window.try_find("canvas-focus").is_none(), "{context:?}");
                    } else if !waiting {
                        let ring = window.find("canvas-focus").bounds();
                        assert!(
                            ring.left() > canvas.left() && ring.right() < canvas.right(),
                            "{context:?}"
                        );
                        assert!(
                            ring.top() > canvas.top() && ring.bottom() < canvas.bottom(),
                            "{context:?}"
                        );
                    }
                    if let Some(map) = map {
                        assert_eq!(canvas.right() - map.right(), px(16. * scale), "{context:?}");
                        assert_eq!(
                            canvas.bottom() - map.bottom(),
                            px(16. * scale),
                            "{context:?}"
                        );
                    }
                })
                .unwrap();
                let after = visible_positions(cx, &screen);
                assert_eq!(&after[..count], &saved, "{context:?}");
                if count <= 60 {
                    cx.update_window(window, |_, window, cx| {
                        let view = screen.read(cx).view().unwrap().clone();
                        view.update(cx, |view, cx| view.fit(cx));
                        window.render_frame(cx);
                        let canvas = window.find("canvas").bounds();
                        let actions = window.find("canvas-actions").bounds();
                        let tools = window.find("canvas-tools").bounds();
                        let changes = window.try_find("canvas-changes").map(|bar| bar.bounds());
                        let map = window.try_find("overview").map(|map| map.bounds());
                        let view = view.read(cx);
                        let blocks = view.canvas().display_nodes(Zoom::Normal);
                        for item in blocks {
                            let DisplayNode::Block { id, .. } = item else {
                                continue;
                            };
                            let card = view.block_bounds(id).unwrap();
                            assert!(
                                canvas.contains(&card.origin)
                                    && canvas.contains(&card.bottom_right()),
                                "{context:?}, {id:?}: {card:?} in {canvas:?}"
                            );
                            for control in [Some(actions), Some(tools), changes, map]
                                .into_iter()
                                .flatten()
                            {
                                assert!(
                                    card.right() <= control.left()
                                        || control.right() <= card.left()
                                        || card.bottom() <= control.top()
                                        || control.bottom() <= card.top(),
                                    "{context:?}, {id:?}: {card:?} crosses {control:?}"
                                );
                            }
                        }
                    })
                    .unwrap();
                }
            }
            if count == 5 && waiting && !beside {
                for (width, second_row) in [(660., false), (580., true)] {
                    resize(cx, 2., width);
                    cx.update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        let canvas = window.find("canvas").bounds();
                        let bar = window.find("canvas-changes").bounds();
                        let actions = window.find("canvas-actions").bounds();
                        assert_eq!(bar.center().x, canvas.center().x);
                        let views = window.find("views").bounds();
                        let new = window.find("add-service").bounds();
                        assert_eq!(new.left() - views.right(), px(16.));
                        assert_eq!(views.size.height, new.size.height);
                        assert_eq!(canvas.right() - actions.right(), px(32.));
                        if second_row {
                            assert!(actions.top() >= bar.bottom());
                        } else {
                            assert_eq!(actions.top(), bar.top());
                            assert!(actions.left() >= bar.right());
                        }
                    })
                    .unwrap();
                }
                VisualTestContext::from_window(window, cx)
                    .simulate_resize(size(px(720.), px(480.)));
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let bar = window.find("canvas-changes").bounds();
                    let tools = window.find("canvas-tools").bounds();
                    let actions = window.find("canvas-actions").bounds();
                    assert!(bar.bottom() <= tools.top());
                    assert!(tools.right() <= actions.left());
                })
                .unwrap();
                resize(cx, 2., 1058.);
            }
            if beside {
                cx.update(|cx| {
                    let view = screen.read(cx).view().unwrap().clone();
                    view.update(cx, |view, cx| view.select(None, cx));
                });
            }
        }
    }
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        view.update(cx, |view, cx| view.zoom_to(1., cx));
        window.render_frame(cx);
        let first = view.read(cx).block_bounds(BlockId(0)).unwrap();
        assert_eq!(first.size.width, px(208. * 2.));
        view.update(cx, |view, cx| view.zoom_to(2., cx));
        window.render_frame(cx);
        let canvas = window.find("canvas").bounds();
        let map = window.find("overview").bounds();
        assert_eq!(canvas.right() - map.right(), px(32.));
        assert_eq!(canvas.bottom() - map.bottom(), px(32.));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_canvas_fills_a_short_window_at_the_largest_text_size(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(15);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| {
        canaveral_console::kit::text_size::set(200, cx);
        cx.set_reduce_motion(true);
    });
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let frame = window.find("work-frame").bounds();
        let canvas = window.find("canvas").bounds();
        assert_eq!(frame.top(), canvas.top());
        assert_eq!(frame.bottom(), canvas.bottom());
        let first = screen
            .read(cx)
            .view()
            .unwrap()
            .read(cx)
            .block_bounds(BlockId(0))
            .unwrap();
        let actions = window.find("canvas-actions").bounds();
        let account = window.find("initials").bounds();
        assert!(
            first.top() >= actions.bottom() || first.right() <= actions.left(),
            "{first:?} {actions:?}"
        );
        for id in [
            "Project canvas",
            "Project charts",
            "Project logs",
            "Project settings",
        ] {
            let button = window.find(id).bounds();
            let icon = window.within(id).find("navigation-icon").bounds();
            assert_eq!(icon.center(), button.center(), "{id}");
            assert_eq!(icon.center().x, account.center().x);
        }
        let settings = window.find("Project settings").bounds();
        assert!(
            settings.bottom() + px(8.) <= account.top(),
            "{settings:?} {account:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
async fn another_service_does_not_move_a_held_block(cx: &mut TestAppContext) {
    let shop = Shop::new(3);
    check_held_block(cx, shop, |shop| {
        shop.service("aaa", 1);
    })
    .await;
}

#[gpui_kit::test]
async fn a_growing_block_does_not_move_the_block_held_below_it(cx: &mut TestAppContext) {
    let mut shop = Shop::new(3);
    shop.service("upstairs", 1);
    shop.places = vec![
        json!({ "kind": "service", "id": shop.services[0]["id"], "x": 160, "y": 144 }),
        json!({ "kind": "service", "id": shop.services[1]["id"], "x": 160, "y": 128 }),
    ];
    check_held_block(cx, shop, |shop| {
        let volume = shop.free_volume();
        shop.attach(1, json!([{ "id": volume, "destination": "/first" }]));
    })
    .await;
}

async fn check_held_block(cx: &mut TestAppContext, mut shop: Shop, change: impl FnOnce(&mut Shop)) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    cx.update(|cx| cx.set_reduce_motion(true));
    let position = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let view = screen.read(cx).view().unwrap().read(cx);
            let selected = view.selection().next().unwrap();
            view.block_bounds(selected).unwrap().center()
        })
        .unwrap()
    };
    let start = position(cx);
    let held = start + point(px(240.), px(16.));
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position: start,
                click_count: 1,
                modifiers: Default::default(),
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_event(
            MouseMoveEvent {
                position: held,
                pressed_button: Some(MouseButton::Left),
                modifiers: Default::default(),
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    let before = position(cx);
    assert!(f32::from(before.x - start.x) > 16.);
    change(&mut shop);
    shop.answer(&fixture);
    reload(cx, &screen);
    assert_eq!(position(cx), before);
    assert!(saves(&fixture).is_empty());
    if let Some(upper) = shop
        .services
        .iter()
        .find(|it| it["spec"]["name"] == "upstairs")
    {
        assert_eq!(
            cx.update(|cx| {
                let view = screen.read(cx).view().unwrap().read(cx);
                let id = view.selection().next().unwrap();
                view.canvas().block_position(id).unwrap().y
            }),
            272.,
            "The volume grew the upstairs block {} by 32 on the grid",
            upper["id"]
        );
    }
    cx.update_window(window, |_, window, cx| {
        window.dispatch_event(
            MouseUpEvent {
                position: held,
                button: MouseButton::Left,
                modifiers: Default::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    assert_eq!(position(cx), before);
}

pub(crate) fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>) {
    cx.update_window(window, |_, window, cx| {
        let down = MouseDownEvent {
            button: MouseButton::Right,
            position: at,
            click_count: 1,
            ..Default::default()
        };
        let up = MouseUpEvent {
            button: MouseButton::Right,
            position: at,
            click_count: 1,
            ..Default::default()
        };
        window.dispatch_event(down.to_platform_input(), cx);
        window.render_frame(cx);
        window.dispatch_event(up.to_platform_input(), cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_new_service_goes_to_the_spot_that_was_chosen(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    spoken(cx, window);
    let before = positions(cx, &screen);
    // An empty spot below the first block, and which place that is.
    let (at, place) = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        let bounds = view.block_bounds(BlockId(0)).unwrap();
        let zoom = f32::from(bounds.size.width) / canaveral_console::kit::measure::CANVAS_BLOCK;
        let at = point(bounds.left(), bounds.bottom() + px(100.));
        let down = f32::from(at.y - bounds.top()) / zoom;
        let y = before[0].y + down;
        (at, BlockPosition { x: before[0].x, y })
    });
    right_click(cx, window, at);
    let tree = spoken(cx, window);
    assert!(tree.contains("New service"), "{tree}");
    press(cx, window, &["down", "enter"]);
    // Its block is there before anything is typed, and says what it is.
    assert!(spoken(cx, window).contains("New service, Service, New, Not created yet"));
    let coming = positions(cx, &screen);
    assert_eq!(coming.len(), 4);
    assert!(apart(coming[3], place) < 1., "{coming:?} lacks {place:?}");
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "blog");
    let tree = spoken(cx, window);
    assert!(!tree.contains("On the canvas"), "drawn twice: {tree}");
    // The block follows what is typed. A screen reader heard it when it was
    // selected, and hears the field now.
    let coming = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        view.canvas().view(BlockId(3), Zoom::Normal)
    });
    let Some(BlockView::Known(coming)) = coming else {
        panic!("the coming block is not known: {coming:?}");
    };
    assert_eq!(coming.label, "blog");
    assert_eq!(coming.detail.as_deref(), Some("nginx:1.29"));
    assert_eq!(coming.state.unwrap().text, "Not created yet");
    assert!(coming.draft);

    create(cx, window, &fixture, &mut shop);

    // The person stays on the canvas.
    assert_eq!(cx.update(|cx| shell.read(cx).route()), canvas_route());
    let after = positions(cx, &screen);
    assert_eq!(after[..3], before, "nothing else moves");
    let [_, _, _, new] = after[..] else {
        panic!("one block is new: {after:?}");
    };
    assert!(apart(new, place) < 1., "{new:?} is not at {place:?}");
    // It is the same block, which is a service like the others now.
    let block = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        view.canvas().view(BlockId(3), Zoom::Normal)
    });
    let Some(BlockView::Known(block)) = block else {
        panic!("the block is not known: {block:?}");
    };
    assert_eq!(block.label, "blog");
    assert!(!block.draft);
    let tree = spoken(cx, window);
    assert!(!tree.contains("not applied yet."), "{tree}");
    click(cx, window, "add-service");
    let next = self::form(cx, &screen);
    assert_ne!(next.entity_id(), form.entity_id());
    assert_eq!(cx.update(|cx| next.read(cx).fields()[0].value(cx)), "");
}

#[gpui_kit::test]
async fn a_planned_service_waits_with_the_other_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    let shown = positions(cx, &screen);
    // Something is missing, so it cannot be added.
    let form = form(cx, &screen);
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "");
    click(cx, window, "create");
    let tree = spoken(cx, window);
    assert!(tree.contains("Look up"), "{tree}");
    assert!(!tree.contains("not applied yet."), "{tree}");
    retype(cx, window, &name, "blog");
    add(cx, window);
    assert!(keys_on_canvas(cx, window, &screen));
    assert_eq!(positions(cx, &screen), shown, "its block stays");

    // The next form is another service.
    plan(cx, &fixture, window, &screen, "news");
    add(cx, window);
    let tree = spoken(cx, window);
    assert!(tree.contains("2 changes are not applied yet."), "{tree}");
    click(cx, window, "review");
    let tree = spoken(cx, window);
    let made = "This service is made from nginx:1.29.";
    for text in ["blog", "news", made] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    click(cx, window, "not-yet");
    let requests = fixture.api.requests();
    assert!(requests.iter().all(|one| one.operation != "createService"));

    // Both are made at once, and one of them is refused.
    let answers = [(); 2].map(|()| fixture.api.reply_later("createService"));
    apply(cx, window);
    let asked = asked(&fixture, 2);
    for (request, answer) in asked.iter().zip(answers) {
        if request.body["spec"]["name"] == "blog" {
            let service = shop.take_in(request);
            shop.answer(&fixture);
            answer.send(FakeResponse::new(201, service));
        } else {
            answer.send(FakeResponse::problem(403, "forbidden"));
        }
    }
    settle(cx);
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(tree.contains("news was not made."), "{tree}");
    assert!(!tree.contains("blog was not made."), "{tree}");
    assert!(tree.contains("1 change is not applied yet."), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 5);
    click(cx, window, "review");
    click(cx, window, "take-back");
    assert!(!spoken(cx, window).contains("not applied yet."));
    assert_eq!(positions(cx, &screen), shown, "only the one that is made");
}

#[gpui_kit::test]
async fn deploy_waits_for_a_planned_service_before_binding_its_database(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    let services = FakeResponse::new(200, json!({ "items": shop.services, "nextCursor": null }));
    fixture
        .api
        .reply_by("listServices", move |_| services.clone());
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "ledger");
    add(cx, window);
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        let id = view
            .read(cx)
            .canvas()
            .display_nodes(Zoom::Normal)
            .find_map(|block| match block {
                DisplayNode::Block {
                    id,
                    view: BlockView::Known(visual),
                    ..
                } if visual.label == "ledger" => Some(id),
                _ => None,
            })
            .expect("ledger is on the canvas");
        view.update(cx, |view, cx| view.select(Some(id), cx));
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["c"]);
    let start = spoken(cx, window);
    assert!(start.contains("Drawing a line from connects to"), "{start}");
    press(cx, window, &["right"]);
    for _ in 0..2 {
        if spoken(cx, window).contains("cache, connected to") {
            break;
        }
        press(cx, window, &["right"]);
    }
    let target = spoken(cx, window);
    assert!(target.contains("cache, connected to"), "{target}");
    press(cx, window, &["enter"]);
    assert!(spoken(cx, window).contains("2 changes are not applied yet."));

    let create = fixture.api.reply_later("createService");
    let bind = fixture.api.reply_later("bindDatabase");
    apply(cx, window);
    let request = asked(&fixture, 1).remove(0);
    let service = request.path.rsplit('/').next().unwrap();
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());

    // A change staged while this Deploy is waiting still needs its own Deploy.
    let orders = parsed(common::ORDERS);
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(Thing::Database(orders), cx)));
    tap(cx, window, format!("disconnect-{orders}"));
    tap(cx, window, "submit");
    tap(cx, window, "review");
    let review = spoken(cx, window);
    assert!(review.contains("Disconnects from orders."), "{review}");
    tap(cx, window, "not-yet");
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());

    let created = shop.take_in(&request);
    let services = shop.services.clone();
    fixture.api.reply_by("getService", move |read| {
        let service = services
            .iter()
            .find(|it| read.path.ends_with(it["id"].as_str().unwrap()));
        service.map_or_else(
            || FakeResponse::problem(404, "not_found"),
            |it| FakeResponse::new(200, it.clone()),
        )
    });
    shop.answer_lists(&fixture);
    fixture.answer_no_choice();
    create.send(FakeResponse::new(201, created));
    wait_for_operation(cx, &fixture, "bindDatabase");
    let requests = volume_changes(&fixture, "bindDatabase");
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with(common::CACHE));
    assert_eq!(requests[0].body["serviceId"], service);

    let cache = &mut shop.databases[1];
    cache["serviceId"] = json!(service);
    cache["version"] = json!(cache["version"].as_u64().unwrap() + 1);
    let bound = cache.clone();
    shop.answer(&fixture);
    bind.send(FakeResponse::new(200, bound));
    settle(cx);
    assert_eq!(volume_changes(&fixture, "bindDatabase").len(), 1);
    assert!(spoken(cx, window).contains("1 change is not applied yet."));
}

#[gpui_kit::test]
async fn a_planned_service_is_changed_and_taken_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(3), admin()).await;
    let form = plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    // Its block opens the same form again.
    let tree = select(cx, window, &screen, 3);
    assert!(tree.contains("Look up"), "{tree}");
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    assert_eq!(value(cx, &name), "blog");
    retype(cx, window, &name, "news");
    add(cx, window);
    let tree = spoken(cx, window);
    assert!(tree.contains("1 change is not applied yet."), "{tree}");
    click(cx, window, "review");
    let tree = spoken(cx, window);
    assert!(tree.contains("news"), "{tree}");
    click(cx, window, "not-yet");

    // Another block closes it, and Enter puts the keyboard in it.
    select(cx, window, &screen, 3);
    let tree = select(cx, window, &screen, 2);
    assert!(!tree.contains("Look up"), "{tree}");
    let tree = select(cx, window, &screen, 3);
    assert!(tree.contains("Look up"), "{tree}");
    assert!(keys_on_canvas(cx, window, &screen));
    press(cx, window, &["enter"]);
    assert!(!keys_on_canvas(cx, window, &screen));
    click(cx, window, "drop");
    let tree = spoken(cx, window);
    assert!(!tree.contains("Look up"), "{tree}");
    assert!(!tree.contains("not applied yet."), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 3);
}

#[gpui_kit::test]
async fn a_lost_answer_never_makes_a_planned_service_twice(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    // The SDK tries once more by itself. The project does not have it yet.
    fixture.api.disconnect("createService");
    fixture.api.disconnect("createService");
    shop.answer(&fixture);
    apply(cx, window);
    let first = asked(&fixture, 2);
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("blog may be made already"), "{tree}");
    assert!(tree.contains("1 change is not applied yet."), "{tree}");

    let answer = fixture.api.reply_later("createService");
    apply(cx, window);
    let again = asked(&fixture, 3).pop().unwrap();
    assert_eq!(again.path, first[0].path, "it has the same ID");
    let service = shop.take_in(&again);
    shop.answer(&fixture);
    answer.send(FakeResponse::new(201, service));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(!tree.contains("not applied yet."), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 4);
}

/// What the planned block says about its service.
fn said_on_block(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) -> String {
    cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        match view.canvas().view(BlockId(3), Zoom::Normal) {
            Some(BlockView::Known(block)) => block.state.unwrap().text,
            other => panic!("the block is not known: {other:?}"),
        }
    })
}

#[gpui_kit::test]
async fn what_changed_after_a_lost_answer_is_not_called_made(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let form = plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    fixture.api.disconnect("createService");
    fixture.api.disconnect("createService");
    shop.answer(&fixture);
    apply(cx, window);
    let first = asked(&fixture, 2).remove(0);
    settle(cx);
    assert_eq!(said_on_block(cx, &screen), "May be made already");
    let tree = select(cx, window, &screen, 3);
    let lost = "The service may be made already, because the answer was lost.";
    assert!(tree.contains(lost), "the form says it too: {tree}");

    // It is changed and refused, which says nothing of the first one.
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "news");
    add(cx, window);
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("createService", refused);
    shop.answer(&fixture);
    apply(cx, window);
    asked(&fixture, 3);
    settle(cx);
    assert_eq!(said_on_block(cx, &screen), "May be made already");
    let tree = spoken(cx, window);
    for text in ["news may be made already", "Only admins of this project"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    assert!(!tree.contains("was not made"), "{tree}");

    // Then the ID turns out to be taken by the first one.
    let taken = FakeResponse::problem(409, "already_exists");
    fixture.api.reply("createService", taken);
    shop.answer(&fixture);
    apply(cx, window);
    asked(&fixture, 4);
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("news may be made already"), "{tree}");
    assert!(!tree.contains("Use another name"), "{tree}");

    shop.take_in(&first);
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    let old = "blog may have been made before its last changes here, so they may be missing.";
    assert!(tree.contains(old), "{tree}");
    assert!(!tree.contains("Every change is made."), "{tree}");
    assert!(!tree.contains("not applied yet."), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 4);
}

#[gpui_kit::test]
async fn a_service_that_was_made_as_it_is_here_is_applied(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    fixture.api.disconnect("createService");
    fixture.api.disconnect("createService");
    shop.answer(&fixture);
    apply(cx, window);
    let first = asked(&fixture, 2).remove(0);
    settle(cx);
    shop.take_in(&first);
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(tree.contains("Every change is made."), "{tree}");
    assert!(!tree.contains("before its last changes"), "{tree}");
}

#[gpui_kit::test]
async fn a_refused_service_says_why_until_it_is_another(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let form = plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("createService", refused);
    apply(cx, window);
    asked(&fixture, 1);
    settle(cx);
    assert_eq!(said_on_block(cx, &screen), "Was not made");
    let tree = spoken(cx, window);
    assert!(tree.contains("blog was not made."), "{tree}");
    let tree = select(cx, window, &screen, 3);
    let why = "Only admins of this project change its services.";
    assert!(tree.contains(why), "the form says it too: {tree}");

    // Nothing is another, so it still counts.
    add(cx, window);
    let tree = spoken(cx, window);
    assert!(tree.contains("blog was not made."), "{tree}");
    select(cx, window, &screen, 3);
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "news");
    add(cx, window);
    let tree = spoken(cx, window);
    assert!(!tree.contains("was not made."), "{tree}");
    assert_eq!(said_on_block(cx, &screen), "Not created yet");
}

#[gpui_kit::test]
async fn a_planned_service_is_over_once_the_project_has_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    let answer = fixture.api.reply_later("createService");
    apply(cx, window);
    let request = asked(&fixture, 1).remove(0);
    let service = shop.take_in(&request);
    // The project is read before the answer comes.
    shop.answer(&fixture);
    cx.update(|cx| {
        let things = screen.read(cx).things().clone();
        things.update(cx, |things, cx| things.reload(cx));
    });
    let read = (0..5_000).any(|_| {
        thread::sleep(Duration::from_millis(1));
        cx.run_until_parked();
        !spoken(cx, window).contains("The changes are being applied.")
    });
    assert!(read, "the project has it");
    assert_eq!(positions(cx, &screen).len(), 4);
    shop.answer(&fixture);
    answer.send(FakeResponse::new(201, service));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(!tree.contains("not applied yet."), "{tree}");
    assert!(!tree.contains("Not created yet"), "{tree}");
    assert_eq!(positions(cx, &screen).len(), 4);
}

#[gpui_kit::test]
async fn a_service_that_is_gone_right_after_it_was_made_leaves_no_block(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    let made = FakeResponse::new(201, shop.services[0].clone());
    fixture.api.reply("createService", made);
    // The project is read again, and someone was faster.
    shop.answer(&fixture);
    apply(cx, window);
    settle(cx);
    // That reading may be from before it was made. The next one is not.
    assert_eq!(positions(cx, &screen).len(), 4);
    shop.answer(&fixture);
    reload(cx, &screen);
    assert_eq!(positions(cx, &screen).len(), 3);
}

/// Another service was made at the same moment, and the project was read for
/// that one first.
#[gpui_kit::test]
async fn a_made_service_keeps_its_spot_when_an_older_reading_comes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    move_down(cx, window, &screen);
    let shown = positions(cx, &screen);
    add(cx, window);
    let answer = fixture.api.reply_later("createService");
    apply(cx, window);
    let request = asked(&fixture, 1).remove(0);
    shop.answer(&fixture);
    let service = shop.take_in(&request);
    answer.send(FakeResponse::new(201, service));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(!tree.contains("not applied yet."), "{tree}");
    assert_eq!(positions(cx, &screen), shown);
    shop.answer(&fixture);
    reload(cx, &screen);
    assert_eq!(positions(cx, &screen), shown);
}

#[gpui_kit::test]
async fn a_safe_new_service_draft_is_restored_after_leaving_the_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    let file = fixture
        .folder()
        .join("profiles/default")
        .join(format!("console-drafts-{ADA}-{PROJECT}"));
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.starts_with("new-service "));
    assert!(saved.contains("blog"));
    assert!(volume_changes(&fixture, "createService").is_empty());

    let other = Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2)));
    for route in [other, canvas_route()] {
        answer_again(&fixture, &shop);
        visit(cx, window, &shell, route);
    }
    let fresh = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(parsed(LAB), parsed(PROJECT))
            .unwrap()
            .clone()
    });
    assert_ne!(screen.entity_id(), fresh.entity_id());
    assert!(spoken(cx, window).contains("not applied yet"));
    let answer = fixture.api.reply_later("createService");
    apply(cx, window);
    shop.create(&fixture, answer);
    settle(cx);
    assert_eq!(volume_changes(&fixture, "createService").len(), 1);
    assert!(!spoken(cx, window).contains("not applied yet"));
    assert!(!file.exists());
}

#[gpui_kit::test]
async fn closing_the_form_keeps_what_was_typed_and_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    spoken(cx, window);
    let before = positions(cx, &screen);
    // The block of the service is on the canvas for as long as its form is.
    let open = |cx: &mut TestAppContext| {
        let open = spoken(cx, window).contains("Look up");
        let blocks = before.len() + usize::from(open);
        assert_eq!(positions(cx, &screen).len(), blocks);
        open
    };
    click(cx, window, "add-service");
    assert!(open(cx));
    let form = form(cx, &screen);
    let field = cx.update(|cx| form.read(cx).image().clone());
    retype(cx, window, &field, "nginx");
    press(cx, window, &["escape"]);
    assert!(!open(cx));
    assert!(keys_on_canvas(cx, window, &screen));

    // A button of the form that leads elsewhere only closes it here.
    click(cx, window, "add-service");
    assert_eq!(value(cx, &field), "nginx");
    click(cx, window, "cancel");
    assert!(!open(cx));
    assert_eq!(cx.update(|cx| shell.read(cx).route()), canvas_route());

    // The list has no room for it.
    click(cx, window, "add-service");
    click(cx, window, "List");
    assert!(!open(cx));
    click(cx, window, "Canvas");
    assert!(!open(cx));
    assert_eq!(positions(cx, &screen), before);
}

#[gpui_kit::test]
async fn the_coming_block_can_be_moved_before_its_service_is_made(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    click(cx, window, "add-service");
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    let start = positions(cx, &screen);
    move_down(cx, window, &screen);
    let moved = positions(cx, &screen);
    assert_eq!(moved[..3], start[..3]);
    assert!(moved[3].y > start[3].y, "{moved:?} was {start:?}");
    // What is typed after that does not take it back.
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "blog");
    spoken(cx, window);
    assert_eq!(positions(cx, &screen), moved);
    stop_moving(cx);
    assert_eq!(saves(&fixture), Vec::<Value>::new(), "it is not made yet");

    create(cx, window, &fixture, &mut shop);
    assert_eq!(positions(cx, &screen), moved);
}

/// Whoever opens the project next sees the service where it was made, and
/// everything else where it was then.
#[gpui_kit::test]
async fn the_place_of_a_made_service_is_saved_with_the_others(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    click(cx, window, "add-service");
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    stop_moving(cx);
    assert_eq!(saves(&fixture), Vec::<Value>::new(), "it is not made yet");
    let shown = positions(cx, &screen);
    let visible = visible_positions(cx, &screen);

    create(cx, window, &fixture, &mut shop);
    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    // The places are read again before and after a save, here both times from
    // before it.
    answer_places(&fixture, &json!([]));
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    let [saved] = &*saves(&fixture) else {
        panic!("one service is one save: {:?}", saves(&fixture));
    };
    let saved = saved["places"].as_array().unwrap();
    let place = |place: &Value| [place["x"].as_i64().unwrap(), place["y"].as_i64().unwrap()];
    let mut all: Vec<_> = saved.iter().map(place).collect();
    let whole = |at: &BlockPosition| [at.x.round() as i64, at.y.round() as i64];
    let mut expected: Vec<_> = visible.iter().map(whole).collect();
    all.sort_unstable();
    expected.sort_unstable();
    assert_eq!(all, expected);
    let made = &shop.services.last().unwrap()["id"];
    let made = saved.iter().find(|place| place["id"] == *made);
    let made = made.expect("the service has its place");
    assert_eq!(made["kind"], "service");
    assert_eq!(place(made), whole(&shown[3]));
    assert_eq!(positions(cx, &screen), shown, "nothing jumps");
}

#[gpui_kit::test]
async fn the_coming_block_is_brought_into_sight_beside_the_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(3), admin()).await;
    let bounds = |cx: &mut TestAppContext, block| {
        cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            view.block_bounds(BlockId(block)).unwrap()
        })
    };
    // Someone looks at another part of the canvas, without any block.
    let width = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let width = window.viewport_size().width;
            let away = ScrollEvent {
                position: point(width / 2., px(400.)),
                delta: ScrollDelta::Pixels(point(width * 2., px(0.))),
                ..Default::default()
            };
            window.dispatch_event(away.to_platform_input(), cx);
            window.render_frame(cx);
            width
        })
        .unwrap();
    assert!(bounds(cx, 0).left() > width, "the blocks are out of sight");

    click(cx, window, "add-service");
    // The canvas glides there.
    for _ in 0..10 {
        cx.executor().advance_clock(Duration::from_millis(100));
        spoken(cx, window);
    }
    let coming = bounds(cx, 3);
    assert!(coming.left() > px(0.), "{coming:?}");
    let form = px(360.);
    assert!(coming.right() < width - form, "{coming:?} of {width:?}");
}

#[gpui_kit::test]
async fn the_first_service_of_a_project_has_the_canvas_to_itself(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::default(), admin()).await;
    click(cx, window, "add-service");
    let tree = spoken(cx, window);
    assert!(tree.contains("Not created yet"), "{tree}");
    assert!(!tree.contains("This project is empty."), "{tree}");
    // Without it the project is as empty as it was.
    press(cx, window, &["escape"]);
    let tree = spoken(cx, window);
    assert!(tree.contains("This project is empty."), "{tree}");
    assert!(cx.update(|cx| screen.read(cx).view().is_none()));

    click(cx, window, "add-service");
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    create(cx, window, &fixture, &mut Shop::default());
    assert_eq!(positions(cx, &screen).len(), 1);
    assert!(keys_on_canvas(cx, window, &screen));
}

#[gpui_kit::test]
async fn only_an_admin_can_add_a_service_here(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let refused = FakeResponse::problem(403, "forbidden");
    let (window, _, _) = on_canvas(cx, &fixture, &Shop::default(), refused).await;
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Only project admins can open this project"),
        "{tree}"
    );
    assert!(!tree.contains("New service"), "{tree}");
}

#[gpui_kit::test]
async fn planned_services_return_when_the_admin_role_returns(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    plan(cx, &fixture, window, &screen, "blog");
    add(cx, window);
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::problem(403, "forbidden"),
    );
    answer_again(&fixture, &shop);
    wait(cx);
    let refused = spoken(cx, window);
    assert!(refused.contains("Only project admins"), "{refused}");
    assert!(!refused.contains("blog"), "{refused}");
    assert!(volume_changes(&fixture, "createService").is_empty());

    answer_again(&fixture, &shop);
    click(cx, window, "check-access");
    let restored = spoken(cx, window);
    assert!(restored.contains("blog"), "{restored}");
    assert!(restored.contains("not applied yet."), "{restored}");
    assert!(volume_changes(&fixture, "createService").is_empty());
}
