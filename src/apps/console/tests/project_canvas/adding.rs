//! A new service from the canvas: where the form opens, and where the block
//! of the service goes.

use canaveral_console::screens::new_service::NewServiceScreen;
use gpui_kit::{
    point, px, InputEvent as _, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point,
    ScrollDelta, ScrollEvent,
};
use serde_json::json;

use super::{
    common::{found_image, retype, value},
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

/// Clicks a control at the end of the form, which scrolls in its panel.
fn click_at_end(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let size = window.viewport_size();
        let event = ScrollEvent {
            position: point(size.width - px(180.), size.height / 2.),
            delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
            ..Default::default()
        };
        window.dispatch_event(event.to_platform_input(), cx);
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    settle(cx);
}

/// The service is made, and everything that is read after that has it.
fn answer_created(fixture: &Fixture, shop: &mut Shop) {
    shop.create(fixture);
    shop.answer(fixture);
    shop.answer_panel(fixture, shop.services.len() - 1);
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

fn right_click(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>) {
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
        let zoom = f32::from(bounds.size.width) / 240.;
        let at = point(bounds.left(), bounds.bottom() + px(100.));
        let down = f32::from(at.y - bounds.top()) / zoom;
        let y = before[0].y + down;
        (at, BlockPosition { x: before[0].x, y })
    });
    right_click(cx, window, at);
    let tree = spoken(cx, window);
    assert!(tree.contains("New service"), "{tree}");
    press(cx, window, &["down", "enter"]);
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    let name = cx.update(|cx| form.read(cx).fields()[0].clone());
    retype(cx, window, &name, "blog");

    let answer = shop.services[0].clone();
    let api = &fixture.api;
    api.reply("createService", FakeResponse::new(201, answer));
    click_at_end(cx, window, "create");
    answer_created(&fixture, &mut shop);
    // Drawing the form once more leaves it.
    spoken(cx, window);
    settle(cx);

    // The person stays on the canvas, with the new service selected.
    assert_eq!(cx.update(|cx| shell.read(cx).route()), canvas_route());
    let after = positions(cx, &screen);
    assert_eq!(after[..3], before, "nothing else moves");
    let [_, _, _, new] = after[..] else {
        panic!("one block is new: {after:?}");
    };
    let off = (new.x - place.x).abs().max((new.y - place.y).abs());
    assert!(off < 1., "{new:?} is not at {place:?}");
    let selected: Vec<_> = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        view.selection().collect()
    });
    assert_eq!(selected, [BlockId(3)]);
    let tree = spoken(cx, window);
    for text in ["blog", "nginx:1.29"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    assert!(!tree.contains("Look up"), "the form is closed: {tree}");
    assert_eq!(
        cx.update(|cx| form.read(cx).fields()[0].value(cx)),
        "",
        "the form is empty for the next one"
    );
}

#[gpui_kit::test]
async fn closing_the_form_keeps_what_was_typed_and_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let open = |cx: &mut TestAppContext| spoken(cx, window).contains("Look up");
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
    click_at_end(cx, window, "cancel");
    assert!(!open(cx));
    assert_eq!(cx.update(|cx| shell.read(cx).route()), canvas_route());

    // The list has no room for it.
    click(cx, window, "add-service");
    click(cx, window, "List");
    assert!(!open(cx));
    click(cx, window, "Canvas");
    assert!(!open(cx));
}

#[gpui_kit::test]
async fn the_first_service_of_a_project_is_added_beside_the_empty_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::default(), admin()).await;
    click(cx, window, "add-service");
    let tree = spoken(cx, window);
    for text in ["This project is empty.", "Look up"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    let form = form(cx, &screen);
    name_image(cx, &fixture, window, &form);
    let mut shop = Shop::default();
    let answer = Shop::new(1).services[0].clone();
    let api = &fixture.api;
    api.reply("createService", FakeResponse::new(201, answer));
    click_at_end(cx, window, "create");
    answer_created(&fixture, &mut shop);
    spoken(cx, window);
    settle(cx);
    spoken(cx, window);
    settle(cx);
    assert_eq!(positions(cx, &screen).len(), 1);
    assert!(keys_on_canvas(cx, window, &screen));
}

#[gpui_kit::test]
async fn only_an_admin_can_add_a_service_here(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let refused = FakeResponse::problem(403, "forbidden");
    let (window, _, _) = on_canvas(cx, &fixture, &Shop::default(), refused).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("This project is empty."), "{tree}");
    assert!(!tree.contains("New service"), "{tree}");
}
