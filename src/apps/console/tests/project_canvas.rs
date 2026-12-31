//! A project on its canvas, against a fake API with a made-up shop.

#[path = "project_canvas/adding.rs"]
mod adding;
#[path = "project_canvas/changing.rs"]
mod changing;
mod common;
#[path = "project_canvas/databases.rs"]
mod databases;
#[path = "project_canvas/deploy.rs"]
mod deploy;
#[path = "project_canvas/following.rs"]
mod following;
#[path = "project_canvas/movement.rs"]
mod movement;
#[path = "project_canvas/secrets.rs"]
mod secrets;
#[path = "project_canvas/service_links.rs"]
mod service_links;

use std::time::Duration;

use canaveral_console::{
    api::{self, Session},
    canvas::{BlockId, BlockPosition, BlockView, Zoom},
    model::{errors, route::Route, text::volumes as volume_words},
    project_canvas::{map::Thing, screen::ProjectCanvas},
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    Fixture, LAB, NODE_ONE, NODE_TWO, PROJECT, click, click_within, open, press, project,
    project_members, settle,
    shop::{Shop, id},
    spoken, visit,
};

use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Focusable as _, TestAppContext,
    test::TestWindowExt as _,
};
use serde_json::{Value, json};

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
    open_canvas(cx, fixture, shop, members).await
}

/// The same for someone whose account is answered already.
async fn open_canvas(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    shop: &Shop,
    members: FakeResponse,
) -> (AnyWindowHandle, Entity<Shell>, Entity<ProjectCanvas>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    shop.answer(fixture);
    show_canvas(cx, fixture, members, window, shell)
}

/// The same for a project whose reads are answered already.
fn show_canvas(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    members: FakeResponse,
    window: AnyWindowHandle,
    shell: Entity<Shell>,
) -> (AnyWindowHandle, Entity<Shell>, Entity<ProjectCanvas>) {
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

/// Waits for a specific request while its response is deliberately held.
fn wait_for_operation(cx: &mut TestAppContext, fixture: &Fixture, operation: &str) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if fixture
            .api
            .requests()
            .iter()
            .any(|request| request.operation == operation)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{operation} was not requested");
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

/// Moves the web service up with the keyboard.
fn move_web(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
) {
    Shop::new(12).answer_panel(fixture);
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    choose(cx, window, screen, web());
    press(cx, window, &["alt-shift-up"]);
}

/// Lets the moment pass after which moves are saved.
fn stop_moving(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(600));
    settle(cx);
}

/// Answers the next read of the places.
fn answer_places(fixture: &Fixture, places: &Value) {
    let places = FakeResponse::new(200, json!({ "places": places }));
    fixture.api.reply("getProjectCanvas", places);
}

/// What each save asked for.
fn saves(fixture: &Fixture) -> Vec<Value> {
    let requests = fixture.api.requests().into_iter();
    requests
        .filter(|request| request.operation == "placeCanvasBlocks")
        .map(|request| request.body)
        .collect()
}

/// Where the canvas has a block, by the order they were added.
fn positions(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) -> Vec<BlockPosition> {
    cx.update(|cx| {
        let view = screen.read(cx).view().expect("the canvas is drawn");
        let canvas = view.read(cx).canvas();
        (0..100)
            .filter_map(|block| canvas.block_position(BlockId(block)))
            .collect()
    })
}

fn visible_positions(
    cx: &mut TestAppContext,
    screen: &Entity<ProjectCanvas>,
) -> Vec<BlockPosition> {
    cx.update(|cx| {
        let canvas = screen.read(cx).view().unwrap().read(cx).canvas();
        canvas
            .display_nodes(Zoom::Normal)
            .filter_map(|node| match node {
                canaveral_console::canvas::DisplayNode::Block { id, .. } => {
                    canvas.block_position(id)
                }
                canaveral_console::canvas::DisplayNode::Group { .. } => None,
            })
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
    let mut shop = Shop::new(3);
    shop.apps = Some(common::no_apps(&["Casey Example"]));
    let mut members = project_members();
    members["items"][0]["role"] = json!("member");
    let (window, shell, screen) =
        on_canvas(cx, &fixture, &shop, FakeResponse::new(200, members)).await;
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Only project admins can open this project"),
        "{tree}"
    );
    assert!(tree.contains("Casey Example"), "{tree}");
    assert!(!tree.contains("web. 3 of 3 healthy."), "{tree}");
    assert!(!tree.contains("Show all"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
    fixture.answer_home();
    for _ in 0..8 {
        fixture.answer_no_choice();
    }
    click(cx, window, "go-to-apps");
    cx.update(|cx| assert_eq!(shell.read(cx).route(), Route::Dashboard));
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::problem(403, "forbidden"),
    );
    press(cx, window, &["secondary-["]);
    assert!(spoken(cx, window).contains("Only project admins"));
    press(cx, window, &["secondary-]"]);
    cx.update(|cx| assert_eq!(shell.read(cx).route(), Route::Dashboard));
}

#[gpui_kit::test]
async fn an_organisation_owner_without_a_project_role_cannot_open_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut members = project_members();
    members["items"][0]["organisationMemberId"] = json!(common::GRACE);
    let (window, _, screen) =
        on_canvas(cx, &fixture, &Shop::new(3), FakeResponse::new(200, members)).await;
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Only project admins can open this project"),
        "{tree}"
    );
    assert!(!tree.contains("web-data"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn a_failed_role_read_says_access_is_unknown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let failed = FakeResponse::problem(503, "unavailable");
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(3), failed).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("Could not check project access"), "{tree}");
    assert!(!tree.contains("Only project admins"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn managed_blocks_leave_changes_off_and_can_be_taken_over(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.vm("builder", "ready", None);
    let stack = json!({ "kind": "stack", "id": id(0x7c, 1) });
    let git = json!({ "kind": "gitops", "id": id(0x7c, 2) });
    shop.services[0]["managedBy"] = stack.clone();
    shop.vms[0]["managedBy"] = git.clone();
    shop.routes[0]["managedBy"] = git;
    shop.volumes[0]["managedBy"] = stack;
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let disabled = |cx: &mut TestAppContext, action| {
        cx.update_window(window, |_, window, _| window.find(action).disabled())
            .unwrap()
    };
    let service = parsed(shop.services[0]["id"].as_str().unwrap());
    for (thing, operation, buttons, resource) in [
        (
            Thing::Vm(parsed(shop.vms[0]["id"].as_str().unwrap())),
            "manageVm",
            &["edit-managed", "remove-managed"][..],
            shop.vms[0].clone(),
        ),
        (
            Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap())),
            "manageVolume",
            &["grow", "rename", "remove"],
            shop.volumes[0].clone(),
        ),
        (
            Thing::Route(parsed(shop.routes[0]["id"].as_str().unwrap())),
            "manageRoute",
            &["edit-managed", "remove-managed"],
            shop.routes[0].clone(),
        ),
        (
            Thing::Service(service),
            "manageService",
            &["change", "restart", "stop-or-start", "remove"],
            shop.services[0].clone(),
        ),
    ] {
        if matches!(thing, Thing::Service(_)) {
            shop.answer_panel(&fixture);
        }
        let selected = choose(cx, window, &screen, thing);
        assert!(selected.contains("manages this"), "{selected}");
        if matches!(thing, Thing::Service(_)) {
            click(cx, window, "Settings");
        }
        for action in buttons {
            assert_eq!(disabled(cx, *action), Some(true), "{operation} {action}");
        }
        if matches!(thing, Thing::Service(_)) {
            click(cx, window, "Deployments");
        }
        click(cx, window, "take-over");
        let dialog = spoken(cx, window);
        assert!(dialog.contains("The file no longer decides"), "{dialog}");
        assert!(dialog.contains("apply it again"), "{dialog}");
        let mut direct = resource.clone();
        direct["managedBy"] = json!({ "kind": "direct" });
        fixture
            .api
            .reply(operation, FakeResponse::new(200, direct.clone()));
        match thing {
            Thing::Service(_) => {
                shop.services[0] = direct;
                shop.answer_panel(&fixture);
            }
            Thing::Vm(_) => shop.vms[0] = direct,
            Thing::Volume(_) => shop.volumes[0] = direct,
            Thing::Route(_) => shop.routes[0] = direct,
            Thing::Database(_) | Thing::Secret(_) => unreachable!(),
        }
        shop.answer(&fixture);
        if matches!(thing, Thing::Service(_)) {
            shop.answer_lists(&fixture);
        }
        click(cx, window, "submit");
        let sent = volume_changes(&fixture, operation);
        assert_eq!(sent.len(), 1, "{operation}");
        assert_eq!(sent[0].body, json!({ "manager": { "kind": "direct" } }));
        assert_eq!(sent[0].expected_version, resource["version"].as_u64());
        let still_managed = cx
            .update_window(window, |_, window, _| {
                window.try_find("take-over").is_some()
            })
            .unwrap();
        assert!(!still_managed, "{operation}");
    }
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
    fixture.api.reply("listProjectMembers", admin());
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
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

    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    shop.answer_panel(&fixture);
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
    // The screen names the service that the address leads to.
    let services = FakeResponse::new(200, common::services());
    fixture.api.reply("listServices", services);
    click(cx, window, format!("open-{address}"));
    let route = Route::RouteDetail(parsed(LAB), parsed(PROJECT), address);
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
}

#[gpui_kit::test]
async fn a_public_address_waits_for_deploy_with_its_chosen_port(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let service = shop.services[0]["id"].clone();
    let route = &mut shop.routes[0];
    let id = parsed(route["id"].as_str().unwrap());
    route["spec"]["workload"]["config"]["backend"] = json!({
        "kind": "environment", "requestId": PROJECT, "port": 8000,
    });
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    choose(cx, window, &screen, Thing::Route(id));
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["c", "right", "enter"]);
    let dialog = spoken(cx, window);
    assert!(
        dialog.contains("Choose where this address sends traffic"),
        "{dialog}"
    );
    assert!(dialog.contains("http"), "{dialog}");
    click(cx, window, "submit");
    assert!(volume_changes(&fixture, "editRoute").is_empty());
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(review.contains("port http"), "{review}");
    assert!(review.contains("will send traffic"), "{review}");
    click(cx, window, "not-yet");

    shop.routes[0]["version"] = json!(2);
    let wanted = json!({ "kind": "service", "serviceId": service, "port": "http" });
    shop.routes[0]["spec"]["workload"]["config"]["backend"] = wanted.clone();
    fixture
        .api
        .reply("editRoute", FakeResponse::new(200, shop.routes[0].clone()));
    shop.answer(&fixture);
    deploy(cx, window);
    let writes = volume_changes(&fixture, "editRoute");
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].expected_version, Some(1));
    assert_eq!(
        writes[0].body["spec"]["workload"]["config"]["backend"],
        wanted
    );
    assert!(!spoken(cx, window).contains("change is not applied yet"));
}

#[gpui_kit::test]
async fn overlapping_saved_places_make_room_for_growing_blocks_without_a_write(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(0);
    for (index, name) in ["web", "api", "mailer"].into_iter().enumerate() {
        let service = shop.service(name, 1);
        shop.places.push(json!({ "kind": "service", "id": service,
            "x": 64, "y": ([64, 169, 281][index]) }));
    }
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    spoken(cx, window);
    let placed = |cx: &mut TestAppContext| {
        let mut shown = visible_positions(cx, &screen);
        shown.sort_by(|a, b| a.y.total_cmp(&b.y));
        shown
    };
    assert_eq!(
        placed(cx).iter().map(|one| one.y).collect::<Vec<_>>(),
        [64., 176., 288.]
    );
    let mut volumes = Vec::new();
    for count in 1..=3 {
        let id = shop.free_volume();
        volumes.push(json!({ "id": id, "destination": format!("/mount-{count}") }));
        shop.attach(0, json!(volumes));
        shop.answer(&fixture);
        reload(cx, &screen);
        let shown = placed(cx);
        assert_eq!(shown.len(), 3);
        let extra = 32. * count as f32;
        assert_eq!(
            (shown[0].y, shown[1].y, shown[2].y),
            (64., 176. + extra, 288. + extra)
        );
        assert!(shown.iter().all(|one| one.x == 64.));
        assert!(saves(&fixture).is_empty());
    }
}

#[gpui_kit::test]
async fn the_keyboard_and_volume_row_choose_parts_of_a_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    let active = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            let id = view.selection().next().unwrap();
            let Some(BlockView::Known(block)) = view.canvas().view(id, Zoom::Normal) else {
                panic!("the selected part is not known");
            };
            block.label
        })
    };
    press(cx, window, &["down"]);
    assert_eq!(active(cx), "shop.example.com");
    press(cx, window, &["down"]);
    assert_eq!(active(cx), "web-data");
    shop.answer_panel(&fixture);
    press(cx, window, &["up", "up"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let view = screen.read(cx).view().unwrap().read(cx);
        let block = view.block_bounds(view.selection().next().unwrap()).unwrap();
        let row = gpui_kit::point(block.center().x, block.bottom() - gpui_kit::px(10.));
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseDown(gpui_kit::MouseDownEvent {
                position: row,
                button: gpui_kit::MouseButton::Left,
                click_count: 1,
                modifiers: Default::default(),
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseUp(gpui_kit::MouseUpEvent {
                position: row,
                button: gpui_kit::MouseButton::Left,
                click_count: 1,
                modifiers: Default::default(),
            }),
            cx,
        );
    })
    .unwrap();
    assert_eq!(active(cx), "web-data");
}

#[gpui_kit::test]
async fn find_uses_the_project_parts_the_canvas_already_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3).with_secrets();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let count = |op| volume_changes(&fixture, op).len();
    let before = (count("listRoutes"), count("listSecrets"));
    fixture.answer_every_read(12);
    for name in ["shop.example.com", "mail-key"] {
        click(cx, window, "find-or-do");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.input(name, cx);
        })
        .unwrap();
        let results = spoken(cx, window);
        assert!(results.contains(name), "{results}");
        press(cx, window, &["enter"]);
        cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            let id = view.selection().next().unwrap();
            let Some(BlockView::Known(block)) = view.canvas().view(id, Zoom::Normal) else {
                panic!("Find did not select a project part");
            };
            assert_eq!(block.label, name);
        });
    }
    assert_eq!((count("listRoutes"), count("listSecrets")), before);
}

#[gpui_kit::test]
async fn the_menu_of_a_block_has_only_what_works(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("listProjectMembers", admin());
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let address = Thing::Route(parsed(&id(0x6d, 1)));
    let menu = |cx: &mut TestAppContext, thing| {
        choose(cx, window, &screen, thing);
        cx.update_window(window, |_, window, cx| {
            let view = screen.read(cx).view().unwrap().clone();
            window.focus(&view.focus_handle(cx), cx);
        })
        .unwrap();
        press(cx, window, &["m"]);
        spoken(cx, window)
    };
    let tree = menu(cx, address);
    assert!(!tree.contains("Change…"), "{tree}");
    assert!(tree.contains("Remove…"), "{tree}");
    // The entry after the one that opens it.
    press(cx, window, &["down", "down", "enter"]);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("https://shop.example.com"));

    shop.answer_panel(&fixture);
    menu(cx, web());
    shop.answer_panel(&fixture);
    press(cx, window, &["down", "enter"]);
    let route = Route::Service(parsed(LAB), parsed(PROJECT), parsed(&id(0x2c, 1)));
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
}

#[gpui_kit::test]
async fn a_block_chosen_without_a_click_stays_clear_of_its_details(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(12);
    shop.places.extend([
        json!({ "kind": "service", "id": shop.services[0]["id"], "x": 64, "y": 64 }),
        json!({ "kind": "service", "id": shop.services[2]["id"], "x": 768, "y": 64 }),
    ]);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    gpui_kit::VisualTestContext::from_window(window, cx)
        .simulate_resize(gpui_kit::size(gpui_kit::px(920.), gpui_kit::px(690.)));
    settle(cx);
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
    for text in ["Volume, 80 GB", "Growing"] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }

    // A stack changes its own volumes: a change here would shut it out.
    assert!(tree.contains("Make search-data larger"), "{tree}");
    let stack = json!({ "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" });
    shop.volumes[1]["managedBy"] = stack;
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Make search-data larger. A stack file manages this."),
        "{tree}"
    );
}

/// The changes of a volume that were sent.
fn volume_changes(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let mut requests = fixture.api.requests();
    requests.retain(|request| request.operation == operation);
    requests
}

#[gpui_kit::test]
async fn a_selected_volume_gets_another_name(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let index = Thing::Volume(parsed(&id(0x3c, 3)));
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(index, cx)));
    let write = |cx: &mut TestAppContext, text: &str| {
        press(cx, window, &["secondary-a"]);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.input(text, cx);
        })
        .unwrap();
        click(cx, window, "submit");
    };
    click(cx, window, "rename");
    write(cx, "Search index");
    let tree = spoken(cx, window);
    assert!(tree.contains(&*errors::VOLUME_NAME_INVALID.what), "{tree}");
    let taken = FakeResponse::problem(409, "volume_name_taken");
    fixture.api.reply("editVolume", taken);
    write(cx, "uploads");
    let tree = spoken(cx, window);
    let refused = "Another volume in this project has this name.";
    assert!(tree.contains(refused), "{tree}");

    shop.volumes[1]["spec"]["name"] = json!("index");
    let renamed = FakeResponse::new(200, shop.volumes[1].clone());
    fixture.api.reply("editVolume", renamed);
    shop.answer(&fixture);
    write(cx, "index");
    let edits = volume_changes(&fixture, "editVolume");
    // Only the name: a size here would undo a change of someone else.
    assert_eq!(edits[1].body, json!({ "name": "index" }));
    assert_eq!(edits[1].expected_version, Some(1));
    let tree = spoken(cx, window);
    assert!(tree.contains("Rename index"), "{tree}");
    assert!(!tree.contains("search-data"), "{tree}");
}

#[gpui_kit::test]
async fn a_volume_is_removed_only_while_nothing_uses_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let index = Thing::Volume(parsed(&id(0x3c, 3)));
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(index, cx)));
    let tree = spoken(cx, window);
    assert!(tree.contains(volume_words::IN_USE), "{tree}");
    assert!(!tree.contains("Remove search-data"), "{tree}");

    let in_use = shop.clone();
    shop.services[2]["spec"]["workload"]["config"]["containers"][0]["volumes"] = json!([]);
    shop.volumes[1]["observed"]["attached"] = json!(false);
    shop.answer(&fixture);
    reload(cx, &screen);
    let tree = spoken(cx, window);
    assert!(!tree.contains(volume_words::IN_USE), "{tree}");
    click(cx, window, "remove");
    let tree = spoken(cx, window);
    for text in [
        "search-data",
        "40 GB",
        "It had 38 GB in it when it was last used.",
        volume_words::SNAPSHOTS_STAY,
        volume_words::REMOVE_INTRO,
    ] {
        assert!(tree.contains(text), "lacks {text}: {tree}");
    }
    assert_eq!(common::focused(cx, window), "Cancel");
    click(cx, window, "submit");
    assert!(spoken(cx, window).contains(errors::REMOVAL_NAME_DIFFERS.what.as_ref()));
    assert!(volume_changes(&fixture, "deleteVolume").is_empty());
    type_name_to_remove(cx, window, "search-data");

    // Someone gives it to a service, which saves more in it, and takes it away
    // again. What the dialog says goes with it is no longer true.
    let refused = |cx: &mut TestAppContext| {
        let tree = spoken(cx, window);
        assert!(tree.contains(&*errors::REOPEN_CHANGED.what), "{tree}");
        assert!(volume_changes(&fixture, "deleteVolume").is_empty());
    };
    in_use.answer(&fixture);
    reload(cx, &screen);
    click(cx, window, "submit");
    refused(cx);
    shop.volumes[1]["version"] = json!(9);
    shop.volumes[1]["usage"]["usedBytes"] = json!(39_u64 << 30);
    shop.answer(&fixture);
    reload(cx, &screen);
    // This dialog removes nothing any more, and Enter closes it.
    click(cx, window, "submit");
    refused(cx);
    press(cx, window, &["enter"]);
    assert!(!common::dialog_open(cx, window), "{}", spoken(cx, window));
    assert!(volume_changes(&fixture, "deleteVolume").is_empty());

    click(cx, window, "remove");
    let tree = spoken(cx, window);
    assert!(tree.contains("It had 39 GB in it"), "{tree}");
    type_name_to_remove(cx, window, "search-data");
    // The same, unseen: only the version tells.
    shop.volumes[1]["version"] = json!(12);
    shop.answer(&fixture);
    reload(cx, &screen);
    click(cx, window, "submit");
    refused(cx);

    click(cx, window, "cancel");
    click(cx, window, "remove");
    type_name_to_remove(cx, window, "search-data");
    click(cx, window, "submit");
    assert!(!common::dialog_open(cx, window));
    assert!(volume_changes(&fixture, "deleteVolume").is_empty());
    let held = FakeResponse::problem(409, "volume_referenced");
    fixture.api.reply("deleteVolume", held);
    deploy(cx, window);
    let tree = spoken(cx, window);
    assert!(tree.contains("still has this volume"), "{tree}");
    let removed = shop.volumes.remove(1);
    let removed = FakeResponse::new(202, removed);
    fixture.api.reply("deleteVolume", removed);
    shop.answer(&fixture);
    deploy(cx, window);
    let removals = volume_changes(&fixture, "deleteVolume");
    assert_eq!(removals.len(), 2);
    assert_eq!(removals[1].expected_version, Some(12));
    let tree = spoken(cx, window);
    assert!(!tree.contains("search-data"), "{tree}");
}

fn type_name_to_remove(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    for _ in 0..4 {
        if common::focused(cx, window) == "Type the name to confirm" {
            cx.update_window(window, |_, window, cx| window.input(name, cx))
                .unwrap();
            return;
        }
        press(cx, window, &["tab"]);
    }
    panic!("the confirmation field is not reachable");
}

fn deploy(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "review");
    click(cx, window, "apply");
    settle(cx);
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

/// Its copies run, so nothing else on the canvas says that something is wrong.
#[gpui_kit::test]
async fn what_a_member_reports_is_on_the_block_and_beside_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.report(0);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let mark = "Reported: Does not work";
    assert!(spoken(cx, window).contains(mark));
    click(cx, window, "List");
    let tree = spoken(cx, window);
    assert!(tree.contains(mark), "{tree}");
    click(cx, window, "Canvas");

    // The panel says who, and an admin who solved it takes the mark away.
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    let tree = spoken(cx, window);
    let said = "Lin Example said 2 minutes ago that this app does not work.";
    assert!(tree.contains(said), "{tree}");
    // It comes before the rest of the panel, which can be long.
    assert!(tree.find(said) < tree.find("Addresses"), "{tree}");
    let api = &fixture.api;
    api.reply("clearAppReport", FakeResponse::problem(403, "forbidden"));
    click(cx, window, "clear-report");
    let tree = spoken(cx, window);
    assert!(tree.contains(said) && tree.contains(mark), "{tree}");

    api.reply("clearAppReport", FakeResponse::new(204, Value::Null));
    let mut solved = shop.apps.clone().unwrap();
    solved["items"][0]["reportedAt"] = Value::Null;
    solved["items"][0]["reportedBy"] = Value::Null;
    for _ in 0..3 {
        let solved = FakeResponse::new(200, solved.clone());
        api.reply("listShownApps", solved);
    }
    click(cx, window, "clear-report");
    let apps = cx.update(|cx| api::project_apps(parsed(LAB), parsed(PROJECT), cx));
    for _ in 0..2 {
        cx.update(|cx| apps.update(cx, |apps, cx| apps.reload(cx)));
        settle(cx);
    }
    let tree = spoken(cx, window);
    assert!(!tree.contains(said) && !tree.contains(mark), "{tree}");
}

#[gpui_kit::test]
async fn a_move_is_saved_and_stays_while_the_project_grows(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    let before = positions(cx, &screen);
    assert_eq!(
        saves(&fixture),
        Vec::<Value>::new(),
        "looking saves nothing"
    );
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("placeCanvasBlocks", refused);
    move_web(cx, &fixture, window, &screen);
    // They are read again before what nobody moved is saved.
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    let moved = positions(cx, &screen);
    assert_ne!(moved, before);
    let tree = spoken(cx, window);
    assert!(tree.contains("is not saved yet"), "{tree}");
    // The first move fixes every other block where it stands too.
    let [first] = &*saves(&fixture) else {
        panic!("one move is one save");
    };
    assert_eq!(first["places"].as_array().unwrap().len(), 7);

    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    answer_places(&fixture, &json!([]));
    answer_places(&fixture, &first["places"]);
    click(cx, window, "save-again");
    assert_eq!(saves(&fixture)[1..], *std::slice::from_ref(first));
    let tree = spoken(cx, window);
    assert!(!tree.contains("is not saved yet"), "{tree}");
    assert_eq!(positions(cx, &screen), moved);

    Shop::new(16).answer(&fixture);
    reload(cx, &screen);
    let after = positions(cx, &screen);
    assert_eq!(after[..12], moved);
    assert_eq!(after.len(), 16);
}

#[gpui_kit::test]
async fn both_keyboard_steps_can_move_a_block_past_the_one_above_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(15);
    shop.services.truncate(4);
    shop.routes.clear();
    shop.volumes.clear();
    for (index, service) in shop.services.iter().enumerate() {
        shop.places.push(json!({
            "kind": "service", "id": service["id"],
            "x": if index < 2 { 160 } else { 448 },
            "y": if index % 2 == 0 { 144 } else { 152 },
        }));
    }
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for (index, key) in [(1, "alt-up"), (3, "alt-shift-up")] {
        let service = shop.services[index]["id"].as_str().unwrap();
        let blocker = shop.services[index - 1]["id"].as_str().unwrap();
        let thing = Thing::Service(parsed(service));
        shop.answer_panel(&fixture);
        choose(cx, window, &screen, thing);
        let before = visible_positions(cx, &screen);
        cx.update_window(window, |_, window, cx| {
            let view = screen.read(cx).view().unwrap();
            window.focus(&view.focus_handle(cx), cx);
        })
        .unwrap();
        press(cx, window, &[key]);
        let block = cx.update(|cx| {
            let view = screen.read(cx).view().unwrap().read(cx);
            view.canvas()
                .block_position(view.selection().next().unwrap())
                .unwrap()
        });
        assert!(block.y < 144., "{key} leaves the block at {block:?}");
        let after = visible_positions(cx, &screen);
        assert_eq!(before.len(), after.len());
        assert_eq!(before.iter().filter(|at| !after.contains(at)).count(), 1);
        let tree = spoken(cx, window);
        assert!(
            tree.contains(&format!("Moved to {} across, {} down.", block.x, block.y)),
            "{tree}"
        );
        fixture
            .api
            .reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
        answer_places(&fixture, &json!(shop.places));
        let mut kept = shop.places.clone();
        kept[index]["x"] = json!(block.x as i64);
        kept[index]["y"] = json!(block.y as i64);
        answer_places(&fixture, &json!(kept));
        stop_moving(cx);
        let saved = saves(&fixture);
        let sent = saved.last().unwrap()["places"].as_array().unwrap();
        assert!(sent.iter().all(|entry| entry["id"] != blocker));
        assert_eq!(
            sent.iter().find(|entry| entry["id"] == service).unwrap(),
            &kept[index]
        );
        shop.places = kept;
    }
}

#[gpui_kit::test]
async fn moves_that_follow_each_other_are_saved_together(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    move_web(cx, &fixture, window, &screen);
    press(cx, window, &["alt-shift-up", "alt-shift-up"]);
    assert_eq!(saves(&fixture), Vec::<Value>::new());
    let shown = visible_positions(cx, &screen);
    let web = cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        let selected = view.selection().next().unwrap();
        view.canvas().block_position(selected).unwrap()
    });
    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    // They are read again before and after a save, here both times from
    // before it.
    answer_places(&fixture, &json!([]));
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    assert_eq!(visible_positions(cx, &screen), shown, "nothing jumps back");
    let [saved] = &*saves(&fixture) else {
        panic!("three quick moves are one save");
    };
    let saved = saved["places"].as_array().unwrap();
    assert_eq!(saved.len(), shown.len());
    let web_place = saved
        .iter()
        .find(|place| place["id"] == id(0x2c, 1))
        .expect("the move is saved");
    assert_eq!(web_place["x"], web.x.round() as i64, "the last move counts");
    assert_eq!(web_place["y"], web.y.round() as i64, "the last move counts");
}

#[gpui_kit::test]
async fn a_move_just_before_leaving_the_project_is_saved(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    move_web(cx, &fixture, window, &screen);
    let gone = screen.downgrade();
    drop(screen);
    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    // The canvas of another project takes its place.
    Shop::new(3).answer(&fixture);
    fixture.answer_projects();
    api.reply("getProject", FakeResponse::new(200, project()));
    api.reply("listProjectMembers", admin());
    let other = parsed(&id(0x1b, 9));
    visit(cx, window, &shell, Route::ProjectCanvas(parsed(LAB), other));
    assert!(gone.upgrade().is_none(), "the canvas is still there");
    let [saved] = &*saves(&fixture) else {
        panic!("one move is one save");
    };
    // Someone else may have moved the others, and nobody looks any more.
    let saved = saved["places"].as_array().unwrap();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(saved[0]["id"], id(0x2c, 1));
}

/// Two people open a project that nobody arranged, and both arrange it.
#[gpui_kit::test]
async fn a_first_move_leaves_what_someone_else_arranged_since(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    fixture.api.disconnect("placeCanvasBlocks");
    fixture.api.disconnect("placeCanvasBlocks");
    move_web(cx, &fixture, window, &screen);
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    let first = saves(&fixture)[0]["places"].clone();
    let sent = saves(&fixture).len();
    assert_eq!(first.as_array().unwrap().len(), 7);
    assert!(spoken(cx, window).contains("is not saved yet"));

    // The other person was not cut off, and moved everything but this service.
    let mut theirs = first.as_array().unwrap().clone();
    theirs.retain(|place| place["id"] != id(0x2c, 1));
    for place in &mut theirs {
        place["x"] = json!(place["x"].as_i64().unwrap() + 5_000);
    }
    answer_places(&fixture, &json!(theirs));
    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    let mut both = theirs.clone();
    let first = first.as_array().unwrap().iter();
    both.extend(first.filter(|place| place["id"] == id(0x2c, 1)).cloned());
    answer_places(&fixture, &json!(both));
    click(cx, window, "save-again");
    let saved = saves(&fixture)[sent..].to_vec();
    assert_eq!(saved, [json!({ "places": both[theirs.len()..] })]);
    let there = visible_positions(cx, &screen).into_iter();
    assert_eq!(there.filter(|at| at.x > 3_000.).count(), theirs.len());
    assert!(!spoken(cx, window).contains("is not saved yet"));
}

/// Someone else moves the same block while this person cannot save.
#[gpui_kit::test]
async fn a_move_that_was_not_saved_gives_way_to_a_later_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("placeCanvasBlocks", refused);
    move_web(cx, &fixture, window, &screen);
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    let [mine] = &*saves(&fixture) else {
        panic!("one move is one save");
    };
    let mut theirs = mine["places"].clone();
    for place in theirs.as_array_mut().unwrap() {
        place["y"] = json!(place["y"].as_i64().unwrap() + 5_000);
    }
    answer_places(&fixture, &theirs);
    click(cx, window, "save-again");
    assert_eq!(saves(&fixture).len(), 1, "nothing is left to save");
    assert!(positions(cx, &screen).iter().all(|at| at.y > 3_000.));
    assert!(!spoken(cx, window).contains("is not saved yet"));
}

#[gpui_kit::test]
async fn a_lost_connection_leaves_everything_where_it_was(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(12);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let before = positions(cx, &screen);
    // The move is not saved either when the connection goes.
    fixture.api.disconnect("placeCanvasBlocks");
    fixture.api.disconnect("placeCanvasBlocks");
    move_web(cx, &fixture, window, &screen);
    answer_places(&fixture, &json!([]));
    stop_moving(cx);
    click(cx, window, "close");
    let moved = positions(cx, &screen);
    assert_ne!(moved, before);
    let sent = saves(&fixture).len();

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
    let api = &fixture.api;
    api.reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    let places = saves(&fixture)[0].clone();
    api.reply("getProjectCanvas", FakeResponse::new(200, places));
    click(cx, window, "read-again");
    let tree = spoken(cx, window);
    for text in ["This is how the project was on", "is not saved yet"] {
        assert!(!tree.contains(text), "still has {text}: {tree}");
    }
    assert_eq!(positions(cx, &screen), moved);
    // It is saved as soon as the API answers again.
    assert_eq!(saves(&fixture).len(), sent + 1);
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
async fn a_lost_project_role_closes_both_views(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    click(cx, window, "List");
    assert!(spoken(cx, window).contains("web. 3 of 3 healthy."));
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("listProjectMembers", refused);
    answer_again(&fixture, &shop);
    wait(cx);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Only project admins can open this project"),
        "{tree}"
    );
    assert!(!tree.contains("web. 3 of 3 healthy."), "{tree}");
    assert!(!tree.contains("Show all"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn a_new_admin_gets_the_canvas_when_they_open_the_project_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let refused = FakeResponse::problem(403, "forbidden");
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, refused).await;
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
    fixture.answer_quiet_health();
    // Projects reads both projects at once, and the canvas shows the same lists.
    for (list, items) in [
        ("listRoutes", shop.routes),
        ("listServices", shop.services),
        ("listVms", shop.vms),
        ("listVolumes", shop.volumes),
    ] {
        fixture.api.reply_by(list, move |request| {
            let here = request.path.split('/').any(|part| part == PROJECT);
            let items: &[Value] = if here { &items } else { &[] };
            FakeResponse::new(200, json!({ "items": items, "nextCursor": null }))
        });
    }
    fixture.api.reply_by("getProjectCanvas", |_| {
        FakeResponse::new(200, json!({ "places": [] }))
    });
    visit(cx, window, &shell, Route::Projects);
    fixture.api.reply("listProjectMembers", admin());
    fixture.answer_no_choice();
    visit(cx, window, &shell, canvas_route());
    assert_eq!(positions(cx, &screen).len(), 3);
}

#[gpui_kit::test]
async fn someone_removed_from_the_project_sees_nothing_of_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for operation in [
        "getProject",
        "listProjectMembers",
        "listRoutes",
        "getProjectCanvas",
        "listDatabases",
    ] {
        let gone = FakeResponse::problem(404, "not_found");
        fixture.api.reply(operation, gone);
    }
    // A list that is gone could also mean an older installation. It is not one.
    let contract = common::contract(common::known(""));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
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
    click(cx, window, "check-access");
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
    shop.answer_panel(&fixture);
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
async fn every_admin_sees_the_blocks_where_they_were_put(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let place = |x: i64| json!({ "kind": "service", "id": id(0x2c, 1), "x": x, "y": 70 });
    let shop = Shop {
        places: vec![place(-1200)],
        ..Shop::new(3)
    };
    let (_, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let at = |x| BlockPosition { x, y: 70. };
    // The canvas has the address, the service and the volume in that order.
    assert_eq!(positions(cx, &screen)[1], at(-1200.));

    // Someone else moves it while this canvas is open.
    let answer = json!({ "places": [place(500)] });
    fixture
        .api
        .reply("getProjectCanvas", FakeResponse::new(200, answer));
    // The account, the projects and this one are read again at the same moment.
    fixture.answer_me();
    fixture.answer_projects();
    let api = &fixture.api;
    api.reply("getProject", FakeResponse::new(200, project()));
    api.reply("listProjectMembers", admin());
    cx.executor().advance_clock(Duration::from_secs(14));
    assert_eq!(positions(cx, &screen)[1], at(-1200.));
    shop.answer(&fixture);
    cx.executor().advance_clock(Duration::from_secs(2));
    settle(cx);
    assert_eq!(positions(cx, &screen)[1], at(500.));
}

#[gpui_kit::test]
async fn a_cluster_that_keeps_no_places_says_so_after_a_move(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let missing = FakeResponse::problem(404, "not_found");
    fixture.api.reply("getProjectCanvas", missing);
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::new(12), admin()).await;
    let tree = spoken(cx, window);
    assert!(!tree.contains("too old"), "{tree}");
    move_web(cx, &fixture, window, &screen);
    assert_eq!(saves(&fixture), Vec::<Value>::new());
    let tree = spoken(cx, window);
    assert!(
        tree.contains("too old to keep where you put the blocks"),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn an_empty_project_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _, screen) = on_canvas(cx, &fixture, &Shop::default(), admin()).await;
    let tree = spoken(cx, window);
    assert!(tree.contains("empty"), "{tree}");
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[gpui_kit::test]
async fn returning_to_the_project_keeps_the_selection_while_access_is_checked(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3).with_databases();
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_lists(&fixture);
    let orders = parsed(common::ORDERS);
    choose(cx, window, &screen, Thing::Database(orders));
    let before = positions(cx, &screen);
    let view = cx.update(|cx| screen.read(cx).view().unwrap().clone());
    fixture.answer_home();
    for _ in 0..8 {
        fixture.answer_no_choice();
    }
    visit(cx, window, &shell, Route::Dashboard);
    let access = fixture.api.reply_later("listProjectMembers");
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(canvas_route(), window, cx));
    })
    .unwrap();
    let tree = spoken(cx, window);
    assert!(tree.contains("Checking project access"), "{tree}");
    assert!(tree.contains("Open orders in Storage"), "{tree}");
    cx.update_window(window, |_, window, _| {
        assert_eq!(
            window.find(format!("disconnect-{orders}")).disabled(),
            Some(true)
        );
    })
    .unwrap();
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    access.send(FakeResponse::problem(503, "service_unavailable"));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Could not check project access"), "{tree}");
    assert!(tree.contains("Open orders in Storage"), "{tree}");
    assert_eq!(positions(cx, &screen), before);
    cx.update(|cx| assert_eq!(screen.read(cx).view(), Some(&view)));

    fixture.api.reply("listProjectMembers", admin());
    click(cx, window, "check-access");
    let tree = spoken(cx, window);
    assert!(!tree.contains("Could not check project access"), "{tree}");
    assert!(tree.contains("Open orders in Storage"), "{tree}");
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find(format!("disconnect-{orders}")).disabled(), None);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn an_open_takeover_waits_for_access_and_checks_the_latest_settings(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.services[0]["managedBy"] = json!({ "kind": "stack", "id": id(0x7c, 1) });
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "take-over");
    let access = fixture.api.reply_later("listProjectMembers");
    cx.update(|cx| screen.update(cx, |canvas, cx| canvas.reopened(cx)));
    let disabled = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find("submit").disabled()
        })
        .unwrap()
    };
    assert_eq!(disabled(cx), Some(true));
    assert!(common::dialog_open(cx, window));
    assert!(volume_changes(&fixture, "manageService").is_empty());
    access.send(admin());
    settle(cx);
    assert_eq!(disabled(cx), None);

    let old = shop.services[0]["version"].as_u64().unwrap();
    shop.services[0]["version"] = json!(old + 1);
    shop.services[0]["spec"]["workload"]["config"]["replicas"] = json!(1);
    shop.answer(&fixture);
    reload(cx, &screen);
    click(cx, window, "submit");
    assert_eq!(disabled(cx), Some(true));
    assert!(spoken(cx, window).contains(errors::REOPEN_CHANGED.then.as_ref()));
    assert!(volume_changes(&fixture, "manageService").is_empty());
}

#[gpui_kit::test]
async fn a_takeover_uses_the_version_from_a_new_machine_report(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.services[0]["managedBy"] = json!({ "kind": "stack", "id": id(0x7c, 1) });
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "take-over");
    let version = shop.services[0]["version"].as_u64().unwrap() + 1;
    shop.services[0]["version"] = json!(version);
    shop.services[0]["observed"][0]["sequence"] = json!(17);
    shop.answer(&fixture);
    reload(cx, &screen);

    shop.services[0]["managedBy"] = json!({ "kind": "direct" });
    fixture.api.reply(
        "manageService",
        FakeResponse::new(200, shop.services[0].clone()),
    );
    shop.answer(&fixture);
    click(cx, window, "submit");
    let sent = volume_changes(&fixture, "manageService");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].expected_version, Some(version));
    assert!(!common::dialog_open(cx, window));
}

#[gpui_kit::test]
async fn an_offline_move_returns_after_opening_another_project(cx: &mut TestAppContext) {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::signed_in();
    let shop = Shop::new(12);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    let place = |cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>| {
        cx.update(|cx| {
            let canvas = screen.read(cx).view().unwrap().read(cx).canvas();
            let block = canvas
                .display_nodes(Zoom::Normal)
                .find_map(|block| match block {
                    canaveral_console::canvas::DisplayNode::Block {
                        id,
                        view: BlockView::Known(visual),
                        ..
                    } if visual.label == "web" => Some(id),
                    _ => None,
                })
                .unwrap();
            canvas.block_position(block).unwrap()
        })
    };
    let before = place(cx, &screen);
    move_web(cx, &fixture, window, &screen);
    let moved = place(cx, &screen);
    assert_ne!(before, moved);
    fixture.api.disconnect("getMe");
    ask_who(cx);
    assert!(saves(&fixture).is_empty());
    drop(screen);

    let other = parsed(&id(0x1b, 9));
    visit(cx, window, &shell, Route::ProjectCanvas(parsed(LAB), other));
    visit(cx, window, &shell, canvas_route());
    for _ in 0..3 {
        fixture.answer_me();
        fixture.answer_projects();
        fixture
            .api
            .reply("getProject", FakeResponse::new(200, project()));
        fixture.api.reply("listProjectMembers", admin());
        shop.answer_without_places(&fixture);
    }
    let places = Arc::new(Mutex::new(json!(shop.places)));
    let saved = places.clone();
    fixture.api.reply_by("getProjectCanvas", move |request| {
        let places = if request.path.contains(PROJECT) {
            saved.lock().unwrap().clone()
        } else {
            json!([])
        };
        FakeResponse::new(200, json!({ "places": places }))
    });
    fixture.api.reply_by("placeCanvasBlocks", move |request| {
        assert!(request.path.contains(PROJECT));
        *places.lock().unwrap() = request.body["places"].clone();
        FakeResponse::new(204, Value::Null)
    });
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.retry_connection(cx)));
    settle(cx);
    let restored = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(parsed(LAB), parsed(PROJECT))
            .unwrap()
            .clone()
    });
    let _ = spoken(cx, window);
    assert_eq!(place(cx, &restored), moved);
    assert_eq!(saves(&fixture)[0]["places"][0]["id"], id(0x2c, 1));
}

#[gpui_kit::test]
async fn returning_to_a_project_keeps_logs_open_without_reading_before_access(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    let logs = || FakeResponse::new(200, common::log_page("sample", false, vec![]));
    fixture.api.reply("getServiceLogs", logs());
    click(cx, window, "Logs");
    assert!(spoken(cx, window).contains("Log lines"));
    fixture.answer_home();
    for _ in 0..8 {
        fixture.answer_no_choice();
    }
    visit(cx, window, &shell, Route::Dashboard);
    let access = fixture.api.reply_later("listProjectMembers");
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(canvas_route(), window, cx));
    })
    .unwrap();
    let pending = spoken(cx, window);
    assert!(pending.contains("Log lines"), "{pending}");
    assert!(pending.contains("Checking project access"), "{pending}");
    assert_eq!(volume_changes(&fixture, "getServiceLogs").len(), 1);
    fixture.api.reply("getServiceLogs", logs());
    access.send(admin());
    settle(cx);
    assert!(spoken(cx, window).contains("Log lines"));
    settle(cx);
    assert_eq!(volume_changes(&fixture, "getServiceLogs").len(), 2);
}

#[gpui_kit::test]
async fn internet_settings_from_the_panel_wait_for_canvas_deploy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "Settings");
    click(cx, window, ElementId::named_usize("setting-link", 2));
    click(cx, window, "change");
    click(cx, window, "change-internet");
    click(cx, window, "submit");
    assert!(volume_changes(&fixture, "editService").is_empty());
    let tree = spoken(cx, window);
    assert!(tree.contains("1 change is not applied yet."), "{tree}");
    click(cx, window, "review");
    assert!(spoken(cx, window).contains("Changes service settings."));

    shop.services[0]["version"] = json!(2);
    shop.services[0]["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    shop.answer(&fixture);
    shop.answer_panel(&fixture);
    fixture.api.reply(
        "editService",
        FakeResponse::new(200, shop.services[0].clone()),
    );
    click(cx, window, "apply");
    let sent = volume_changes(&fixture, "editService");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].expected_version, Some(1));
    assert_eq!(sent[0].body["spec"], shop.services[0]["spec"]);
}

#[gpui_kit::test]
async fn app_and_service_changes_wait_for_project_access(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.report(0);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "Settings");
    click(cx, window, ElementId::named_usize("setting-link", 2));
    click(cx, window, "change");
    let tile = ["show-app", "hide-app", "clear-report"];
    let choices = ["change-size", "change-container-0", "change-internet"];
    let controls = |cx: &mut TestAppContext, expected, reason: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            for id in tile.into_iter().chain(choices) {
                let action = window.find(id);
                assert_eq!(action.disabled(), expected, "{id}");
                if !reason.is_empty() {
                    let name = action.label().unwrap();
                    assert!(name.contains(reason), "{id}: {name}");
                }
            }
        })
        .unwrap();
    };

    let access = fixture.api.reply_later("listProjectMembers");
    cx.update(|cx| screen.update(cx, |canvas, cx| canvas.reopened(cx)));
    controls(cx, Some(true), "Checking project access");
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    access.send(FakeResponse::problem(503, "service_unavailable"));
    settle(cx);
    controls(cx, Some(true), "Could not check project access");
    assert!(
        common::disabled_panel_tab(cx, window, "Settings", &["Could not check project access"])
            >= tile.len() + choices.len()
    );
    click(cx, window, ElementId::named_usize("setting-link", 5));
    for id in tile {
        click(cx, window, id);
        assert!(!common::dialog_open(cx, window), "{id}");
    }
    click(cx, window, ElementId::named_usize("setting-link", 2));
    let focused = common::focused(cx, window);
    for id in choices {
        click(cx, window, id);
        assert!(!common::dialog_open(cx, window), "{id}");
        assert_eq!(common::focused(cx, window), focused, "{id}");
        let name = cx
            .update_window(window, |_, window, _| {
                window.find(id).label().unwrap().to_owned()
            })
            .unwrap();
        assert!(!name.contains(".."), "{name}");
    }
    for operation in ["showApp", "hideApp", "clearAppReport", "editService"] {
        assert!(
            volume_changes(&fixture, operation).is_empty(),
            "{operation}"
        );
    }

    fixture.api.reply("listProjectMembers", admin());
    click(cx, window, "check-access");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for id in tile.into_iter().chain(choices) {
            assert_ne!(window.find(id).disabled(), Some(true), "{id}");
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn an_unknown_project_role_closes_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let mut members = project_members();
    members["items"][0]["role"] = json!("future-role");
    fixture
        .api
        .reply("listProjectMembers", FakeResponse::new(200, members));
    cx.update(|cx| screen.update(cx, |canvas, cx| canvas.reopened(cx)));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Only project admins can open this project"),
        "{tree}"
    );
    cx.update(|cx| assert!(screen.read(cx).view().is_none()));
}

#[cfg(feature = "daemon-integration")]
#[path = "project_canvas/installed.rs"]
mod installed;

#[cfg(feature = "daemon-integration")]
#[path = "project_canvas/permissions.rs"]
mod permissions;

#[gpui_kit::test]
async fn choosing_another_service_keeps_the_tab_and_shows_that_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let next = shop.service("worker", 1);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "Metrics");
    let detail_reads = volume_changes(&fixture, "getService").len();
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, Thing::Service(parsed(&next)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("Metrics").selected(), Some(true));
        assert_eq!(window.find("name").label(), Some("worker"));
    })
    .unwrap();
    assert_eq!(
        volume_changes(&fixture, "getService").len(),
        detail_reads,
        "the panel uses the details the canvas already read"
    );
    click(cx, window, "List");
    shop.answer_panel(&fixture);
    click(cx, window, "Canvas");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("Metrics").selected(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_stack_service_cannot_roll_back_and_disabled_actions_say_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_secrets();
    shop.free_volume();
    let service = &mut shop.services[0];
    service["spec"]["workload"]["config"]["replicas"] = json!(1);
    for copies in ["observed", "replicaSteps"] {
        service[copies].as_array_mut().unwrap().truncate(1);
    }
    let mut nodes = common::nodes();
    for node in nodes["items"].as_array_mut().unwrap() {
        node["cluster"]["roles"]["host"] = json!(["container", "volume"]);
    }
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, nodes));
    shop.services[0]["managedBy"] = json!({ "kind": "stack", "id": id(0x7c, 1) });
    shop.services[0]["generation"] = json!(2);
    let mut earlier = shop.services[0]["spec"].clone();
    earlier["workload"]["config"]["containers"][0]["volumes"] = json!([]);
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(
            200,
            json!({
                "generation": 2, "wasReady": true,
                "versions": [{
                    "generation": 1, "wasReady": true, "missingVolumes": [],
                    "spec": earlier,
                }]
            }),
        ),
    );
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    fixture.api.reply(
        "getService",
        FakeResponse::new(200, shop.services[0].clone()),
    );
    fixture.answer_databases();
    choose(cx, window, &screen, web());
    let rollback = ElementId::named_usize("roll-back", 1);
    let disabled = |cx: &mut TestAppContext, id: ElementId, reason: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let button = window.find(id);
            assert_eq!(button.disabled(), Some(true));
            assert!(
                button.label().unwrap().to_lowercase().contains(reason),
                "{:?}",
                button.label()
            );
        })
        .unwrap();
    };
    disabled(cx, rollback.clone(), "manages the service");
    common::click_far(cx, window, rollback);
    assert!(!common::dialog_open(cx, window));

    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::sample_logs()),
    );
    assert!(common::panel_disabled_reasons(cx, window, &["stack", "manages the service"]) >= 10);
    disabled(cx, "new-volume".into(), "stack");
    disabled(cx, "use-volume".into(), "stack");
}

#[gpui_kit::test]
async fn the_open_panel_keeps_its_tab_and_focus_when_text_grows(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, px, size};
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "Metrics");
    assert_eq!(common::focused(cx, window), "Metrics");

    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    spoken(cx, window);
    assert_eq!(common::focused(cx, window), "Metrics");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("Metrics").selected(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_first_panels_tab_survives_showing_the_list(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());
    click(cx, window, "Metrics");
    click(cx, window, "List");

    shop.answer_panel(&fixture);
    click(cx, window, "Canvas");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("Metrics").selected(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn taking_over_a_deleting_service_explains_the_refusal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.services[0]["managedBy"] = json!({ "kind": "stack", "id": id(0x7c, 1) });
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    shop.services[0]["state"] = json!("deleting");
    shop.answer(&fixture);
    reload(cx, &screen);
    shop.answer_panel(&fixture);
    choose(cx, window, &screen, web());

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let action = window.find("take-over");
        assert_eq!(action.disabled(), Some(true));
        assert!(
            action
                .label()
                .unwrap()
                .contains(canaveral_console::service_panel::model::text::REMOVING)
        );
    })
    .unwrap();
    assert!(
        common::disabled_panel_tab(
            cx,
            window,
            "Deployments",
            &[
                canaveral_console::service_panel::model::text::REMOVING,
                "stack"
            ],
        ) > 0
    );
}
