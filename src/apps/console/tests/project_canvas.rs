//! A project on its canvas, against a fake API with a made-up shop.

mod common;

use std::time::Duration;

use canaveral_console::{
    api::Session,
    canvas::{BlockId, BlockPosition},
    model::route::Route,
    project_canvas::{map::Thing, screen::ProjectCanvas},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id};
use common::{
    click, open, press, project, project_members, settle,
    shop::{id, Shop},
    spoken, visit, Fixture, LAB, PROJECT,
};
use serde_json::json;

use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, Focusable as _,
    TestAppContext,
};

fn parsed(text: &str) -> Id {
    text.parse().unwrap()
}

fn canvas_route() -> Route {
    Route::ProjectCanvas(parsed(LAB), parsed(PROJECT))
}

fn web() -> Thing {
    Thing::Service(parsed(&id(0x2c, 1)))
}

/// Ada Example, signed in, on Example Website with `shop` in it. The project
/// answers who its members are with `members`.
async fn on_canvas(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    shop: &Shop,
    members: FakeResponse,
) -> (AnyWindowHandle, Entity<Shell>, Entity<ProjectCanvas>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    shop.answer(fixture);
    // Opening a project makes it the choice of the other screens.
    fixture.answer_projects();
    let api = &fixture.api;
    api.reply("getProject", FakeResponse::new(200, project()));
    api.reply("listProjectMembers", members);
    visit(cx, window, &shell, canvas_route());
    let screen = cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.project_canvas(parsed(LAB), parsed(PROJECT));
        screen.expect("the project is on screen").clone()
    });
    (window, shell, screen)
}

fn admin() -> FakeResponse {
    FakeResponse::new(200, project_members())
}

fn reload(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) {
    cx.update(|cx| {
        let things = screen.read(cx).things().clone();
        things.update(cx, |things, cx| things.reload(cx));
    });
    settle(cx);
}

/// Answers everything that is read again after a while, once each.
fn answer_again(fixture: &Fixture, shop: &Shop) {
    fixture.answer_me();
    fixture.answer_projects();
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, project()));
    fixture.api.reply("listProjectMembers", admin());
    shop.answer(fixture);
}

/// Lets the time pass after which everything is read again.
fn wait(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(16));
    settle(cx);
}

/// Asks the API again who is signed in, without waiting for the time to pass.
fn ask_who(cx: &mut TestAppContext) {
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    settle(cx);
}

/// Where the canvas has a block, by the order they were added.
fn positions(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) -> Vec<BlockPosition> {
    cx.update(|cx| {
        let view = screen.read(cx).view().expect("the canvas is drawn");
        let canvas = view.read(cx).canvas();
        (0..)
            .map_while(|block| canvas.block_position(BlockId(block)))
            .collect()
    })
}

#[gpui_kit::test]
async fn an_admin_sees_the_canvas_first_and_the_list_one_click_away(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    assert_eq!(positions(cx, &screen).len(), 12);
    let tree = spoken(cx, window);
    for text in ["Example Website", "Canvas, shown now", "Show all"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }

    click(cx, window, "List");
    let tree = spoken(cx, window);
    for text in [
        "shop.example.com. Published",
        "web. 3 of 3 healthy.",
        "mailer. Keeps stopping.",
        "Open web",
    ] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
}

#[gpui_kit::test]
async fn only_an_admin_gets_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let refused = FakeResponse::problem(403, "forbidden");
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(3), refused).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("web. 3 of 3 healthy."), "{tree}");
    assert!(!tree.contains("Show all"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

/// Selects a thing, as a click on its block does, and waits for what its
/// details read.
fn choose(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
    thing: Thing,
) -> String {
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(thing, cx)));
    spoken(cx, window);
    settle(cx);
    spoken(cx, window)
}

#[gpui_kit::test]
async fn a_selected_service_has_its_panel_beside_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture, 0);
    let tree = choose(cx, window, &screen, web());
    for text in [
        "Copy 1: healthy",
        "Copy 3: healthy",
        "https://shop.example.com",
    ] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    let reads = common::operations(&fixture).len();
    spoken(cx, window);
    settle(cx);
    assert_eq!(
        common::operations(&fixture).len(),
        reads,
        "the panel is kept"
    );

    click(cx, window, "close");
    let tree = spoken(cx, window);
    assert!(!tree.contains("Copy 1: healthy"), "{tree}");
    cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        assert_eq!(view.selection().count(), 0);
    });

    shop.answer_panel(&fixture, 0);
    choose(cx, window, &screen, web());
    shop.answer_panel(&fixture, 0);
    click(cx, window, "own-screen");
    let route = Route::Service(parsed(LAB), parsed(PROJECT), parsed(&id(0x2c, 1)));
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
}

#[gpui_kit::test]
async fn a_selected_address_is_there_to_copy_and_opens(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let address = parsed(&id(0x6d, 1));
    let tree = choose(cx, window, &screen, Thing::Route(address));
    for text in ["Copy https://shop.example.com", "Joined to", "Show web"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    let route = shop.routes[0].clone();
    fixture.api.reply("getRoute", FakeResponse::new(200, route));
    let status = FakeResponse::problem(404, "not_found");
    fixture.api.reply("getHostname", status);
    click(cx, window, format!("open-{address}"));
    let route = Route::RouteDetail(parsed(LAB), parsed(PROJECT), address);
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
}

#[gpui_kit::test]
async fn a_block_chosen_without_a_click_stays_clear_of_its_details(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    // How far to the right the selected blocks reach, or all blocks.
    let right = |cx: &mut TestAppContext, selected: bool| {
        cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            let blocks: Vec<_> = if selected {
                view.selection().collect()
            } else {
                (0..12).map(BlockId).collect()
            };
            let ends = blocks.into_iter().map(|block| view.block_bounds(block));
            ends.map(|bounds| f32::from(bounds.unwrap().right()))
                .fold(f32::MIN, f32::max)
        })
    };
    let width = cx
        .update_window(window, |_, window, _| {
            f32::from(window.viewport_size().width)
        })
        .unwrap();
    let edge = width - 360.;
    assert!(right(cx, false) > edge, "the details would hide nothing");

    let volume = Thing::Volume(parsed(&id(0x3c, 3)));
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(volume, cx)));
    let frame = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    // The details open in one frame, and the canvas glides from there.
    frame(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    frame(cx);
    assert_eq!(
        cx.update(|cx| screen.read(cx).view().unwrap().read(cx).selection().count()),
        1
    );
    let end = right(cx, true);
    assert!(end <= edge, "{end} is past {edge}");
}

#[gpui_kit::test]
async fn a_selected_volume_says_how_full_it_is_and_grows(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let index = Thing::Volume(parsed(&id(0x3c, 3)));
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(index, cx)));
    let tree = spoken(cx, window);
    for text in [
        "search-data",
        "Nearly full",
        "38 GB used, 2 GB free",
        "/var/lib/index",
    ] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }

    click(cx, window, "grow");
    let volume = &mut shop.volumes[1];
    volume["spec"]["sizeBytes"] = json!(80_u64 << 30);
    volume["conditions"] = json!(["growth_pending"]);
    let grown = FakeResponse::new(200, volume.clone());
    fixture.api.reply("editVolume", grown);
    shop.answer(&fixture);
    click(cx, window, "submit");
    let requests = fixture.api.requests().into_iter();
    let edits: Vec<_> = requests
        .filter(|sent| sent.operation == "editVolume")
        .collect();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].body, json!({ "sizeBytes": 80_u64 << 30 }));
    let tree = spoken(cx, window);
    for text in ["Volume, 80 GiB", "Growing"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }

    // A stack changes its own volumes: a change here would shut it out.
    assert!(tree.contains("Make search-data larger"), "{tree}");
    let stack = json!({ "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" });
    shop.volumes[1]["managedBy"] = stack;
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(!tree.contains("Make search-data larger"), "{tree}");
}

#[gpui_kit::test]
async fn what_was_seen_stays_when_the_api_stops_answering(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let before = positions(cx, &screen);
    let failure = FakeResponse::problem(503, "unavailable");
    fixture.api.reply("listRoutes", failure);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(tree.contains("This is how the project was on"), "{tree}");
    assert_eq!(positions(cx, &screen), before);

    shop.answer(&fixture);
    click(cx, window, "read-again");
    let tree = spoken(cx, window);
    assert!(!tree.contains("This is how the project was on"), "{tree}");
    assert_eq!(positions(cx, &screen), before);
}

#[gpui_kit::test]
async fn a_block_that_was_moved_stays_there_while_the_project_grows(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    let before = positions(cx, &screen);
    Shop::new(12).answer_panel(&fixture, 0);
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(web(), cx)));
    press(cx, window, &["alt-shift-up", "alt-shift-up"]);
    let moved = positions(cx, &screen);
    assert_ne!(moved, before);

    Shop::new(16).answer(&fixture);
    reload(cx, &screen);
    let after = positions(cx, &screen);
    assert_eq!(after[..12], moved);
    assert_eq!(after.len(), 16);
}

#[gpui_kit::test]
async fn a_lost_connection_leaves_everything_where_it_was(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let before = positions(cx, &screen);
    shop.answer_panel(&fixture, 0);
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    choose(cx, window, &screen, web());
    press(cx, window, &["alt-shift-up"]);
    click(cx, window, "close");
    let moved = positions(cx, &screen);
    assert_ne!(moved, before);

    // Not even who is signed in is known any more.
    fixture.api.disconnect("getMe");
    ask_who(cx);
    let tree = spoken(cx, window);
    for text in [
        "Example Website",
        "This is how the project was on",
        "The Console could not reach the installation.",
        "Show all",
    ] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    assert_eq!(positions(cx, &screen), moved);

    answer_again(&fixture, &shop);
    shop.answer_lists(&fixture);
    click(cx, window, "read-again");
    let tree = spoken(cx, window);
    assert!(!tree.contains("This is how the project was on"), "{tree}");
    assert_eq!(positions(cx, &screen), moved);
}

#[gpui_kit::test]
async fn a_session_that_ends_leaves_nothing_of_the_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(3), admin()).await;
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    ask_who(cx);
    let tree = spoken(cx, window);
    for text in ["Example Website", "shop.example.com", "web-data"] {
        assert!(!tree.contains(text), "still has {text}: {tree}");
    }
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn an_admin_who_is_one_no_more_gets_the_list(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("listProjectMembers", refused);
    answer_again(&fixture, &shop);
    wait(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("web. 3 of 3 healthy."), "{tree}");
    assert!(!tree.contains("Show all"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn someone_removed_from_the_project_sees_nothing_of_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for operation in ["getProject", "listProjectMembers", "listRoutes"] {
        let gone = FakeResponse::problem(404, "not_found");
        fixture.api.reply(operation, gone);
    }
    fixture.answer_me();
    fixture.answer_projects();
    wait(cx);
    let tree = spoken(cx, window);
    for text in ["Example Website", "shop.example.com", "web-data"] {
        assert!(!tree.contains(text), "still has {text}: {tree}");
    }
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));

    // Once let in again, one press brings everything back.
    answer_again(&fixture, &shop);
    click(cx, window, "reload");
    let tree = spoken(cx, window);
    for text in ["Example Website", "Show all"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    assert_eq!(positions(cx, &screen).len(), 3);
}

#[gpui_kit::test]
async fn the_panel_stops_reading_when_the_list_is_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture, 0);
    choose(cx, window, &screen, web());
    click(cx, window, "List");
    spoken(cx, window);
    let reads = |fixture: &Fixture| {
        let reads = common::operations(fixture).into_iter();
        reads.filter(|read| read == "getService").count()
    };
    let before = reads(&fixture);
    answer_again(&fixture, &shop);
    shop.answer_lists(&fixture);
    wait(cx);
    // Only the project reads its services again.
    assert_eq!(reads(&fixture) - before, shop.services.len());
}

#[gpui_kit::test]
async fn an_empty_project_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::default(), admin()).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("empty"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}
