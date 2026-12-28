//! The dashboard with the apps that projects show to their members, against a
//! fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, route::Route, text, text::apps as words},
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    api_service, app, click, dialog_open, member, member_organisations, no_apps, operations,
    other_apps, press, routes, settle, shown_apps, spoken, type_into, visit, Fixture, BOARD, LAB,
    PROJECT, SERVICE, STOCK,
};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use serde_json::{json, Value};

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn ok(body: Value) -> FakeResponse {
    FakeResponse::new(200, body)
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

fn expect(tree: &str, texts: &[&str]) {
    for expected in texts {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

fn lacks(tree: &str, texts: &[&str]) {
    for unexpected in texts {
        assert!(!tree.contains(unexpected), "has {unexpected}: {tree}");
    }
}

fn request(fixture: &Fixture, operation: &str) -> FakeRequest {
    let mut sent = fixture.api.requests().into_iter();
    sent.find(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("{operation} was not sent"))
}

/// The window as the application opens it, which follows a sign-in.
async fn launch(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    cx.executor().allow_parking();
    let connection = fixture.connection();
    let opened = cx
        .update(|cx| {
            canaveral_console::init(connection, cx);
            gpui_kit::open_window(canaveral_console::window_options(), cx, Shell::build)
        })
        .await
        .unwrap();
    settle(cx);
    opened
}

/// Ben Example, a member of two projects that answer with `apps`.
async fn as_member(
    cx: &mut TestAppContext,
    apps: [Value; 2],
) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_member(apps);
    let (window, shell) = launch(cx, &fixture).await;
    (fixture, window, shell)
}

#[gpui_kit::test]
async fn a_member_lands_on_the_dashboard_and_gets_no_technical_screen(cx: &mut TestAppContext) {
    let apps = [shown_apps(false), no_apps(&["Ada Example", "Lin Example"])];
    let (fixture, window, shell) = as_member(cx, apps).await;
    assert_eq!(route(cx, &shell), Route::Dashboard);
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "Example Website",
            "Lunch list, Example Website, Works",
            "Holiday photos, Being updated.",
            "Stock, Has not worked for 15 minutes",
            // The project without apps names whom to ask.
            "This project has no apps for you yet.",
            "Ask Ada Example or Lin Example to show you one.",
            words::NO_ADDRESS,
        ],
    );
    lacks(
        &tree,
        &[
            "\"Projects\"",
            "\"Cluster\"",
            "\"Storage\"",
            words::CHANGE,
            words::HIDE,
            words::AS_MEMBER,
        ],
    );

    // Neither a key nor a link gets there, and nothing is behind Back.
    press(
        cx,
        window,
        &["secondary-1", "secondary-2", "secondary-3", "secondary-["],
    );
    assert_eq!(route(cx, &shell), Route::Dashboard);
    let service = Route::Service(id(LAB), id(PROJECT), id(SERVICE));
    visit(cx, window, &shell, service);
    assert_eq!(route(cx, &shell), Route::Dashboard);
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    visit(cx, window, &shell, Route::Account);
    assert_eq!(route(cx, &shell), Route::Account);
}

#[gpui_kit::test]
async fn an_app_opens_at_its_address_and_becomes_a_favourite(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [shown_apps(false), no_apps(&[])]).await;
    click(cx, window, format!("open-{SERVICE}"));
    assert_eq!(cx.opened_url().as_deref(), Some("https://lunch.example"));

    fixture
        .api
        .reply("setAppFavourite", FakeResponse::new(204, Value::Null));
    fixture.answer_apps([shown_apps(false), no_apps(&[])]);
    click(cx, window, format!("favourite-{BOARD}"));
    let sent = request(&fixture, "setAppFavourite");
    assert_eq!(sent.body, json!({ "favourite": true }));
    // The dashboard is read again.
    let reads = operations(&fixture);
    let reads = reads.iter().filter(|sent| *sent == "listShownApps");
    assert_eq!(reads.count(), 4);
}

#[gpui_kit::test]
async fn a_member_tells_the_admins_that_an_app_does_not_work(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [shown_apps(false), no_apps(&[])]).await;
    expect(
        &spoken(cx, window),
        &["This project has no admin to ask for one."],
    );

    // A refusal is said in plain words, and it can be sent again.
    fixture
        .api
        .reply("reportApp", FakeResponse::problem(404, "not_found"));
    click(cx, window, format!("report-{STOCK}"));
    let wording = errors::describe_change(&canaveral_sdk::Error::Api(Box::new(problem(
        404,
        "not_found",
    ))));
    expect(&spoken(cx, window), &[&wording.what]);

    let mut told = shown_apps(false);
    told["items"][2]["reportedAt"] = json!(1_940);
    fixture
        .api
        .reply("reportApp", FakeResponse::new(204, Value::Null));
    fixture.answer_apps([told, no_apps(&[])]);
    click(cx, window, format!("report-{STOCK}"));
    let tree = spoken(cx, window);
    expect(&tree, &["The admins were told 1 minute ago."]);
    lacks(&tree, &[&words::on(words::REPORT, "Stock"), &wording.what]);
}

fn problem(status: u16, code: &str) -> canaveral_sdk::ApiError {
    canaveral_sdk::ApiError {
        status,
        problem: canaveral_sdk::Problem {
            code: code.into(),
            title: None,
            field: None,
            detail: None,
        },
        retry_after: None,
        version: None,
        leader: None,
    }
}

#[gpui_kit::test]
async fn someone_in_no_project_is_told_what_to_do(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("getMe", ok(member()));
    fixture.api.reply(
        "listOrganisations",
        ok(json!({ "items": [], "nextCursor": null, "watchCursor": "o" })),
    );
    let (window, shell) = launch(cx, &fixture).await;
    assert_eq!(route(cx, &shell), Route::Dashboard);
    expect(
        &spoken(cx, window),
        &[words::NO_PROJECT, words::NO_PROJECT_THEN],
    );
}

#[gpui_kit::test]
async fn an_admin_of_one_project_gets_the_canvas_and_the_tiles_of_the_other(
    cx: &mut TestAppContext,
) {
    let mut reported = shown_apps(true);
    reported["items"][2]["reportedAt"] = json!(1_880);
    reported["items"][2]["reportedBy"] = json!("Lin Example");
    let fixture = Fixture::signed_in();
    fixture.answer_member([reported, other_apps()]);
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    fixture.answer_projects();
    fixture.answer_empty_projects();
    let (window, shell) = launch(cx, &fixture).await;
    // Someone who builds starts where they build, once their projects say so.
    assert_eq!(route(cx, &shell), Route::Projects);
    click(cx, window, "Apps");
    assert_eq!(route(cx, &shell), Route::Dashboard);
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "\"Projects\"",
            "Time sheet, Starting.",
            "Lin Example said 2 minutes ago that this app does not work.",
            words::AS_MEMBER,
            &words::on(words::CHANGE, "Stock"),
        ],
    );

    // As a member sees it: without what only an admin gets.
    click(cx, window, "view-as-member");
    let tree = spoken(cx, window);
    expect(&tree, &[words::AS_MEMBER_NOTE, words::AS_ADMIN]);
    lacks(&tree, &["Lin Example", &words::on(words::CHANGE, "Stock")]);
    click(cx, window, "view-as-member");
    lacks(&spoken(cx, window), &[words::AS_MEMBER_NOTE]);

    // They visit a technical screen, and a read that fails takes nothing away.
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    fixture.answer_projects();
    fixture
        .api
        .reply("listServices", FakeResponse::problem(403, "forbidden"));
    visit(cx, window, &shell, Route::Services);
    assert_eq!(route(cx, &shell), Route::Services);
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(503, "unavailable"),
    );
    let live = cx.update(|cx| {
        let screen = shell.read(cx).screens().dashboard().unwrap().read(cx);
        screen.projects().clone()
    });
    cx.update(|cx| live.update(cx, |live, cx| live.reload(cx)));
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Services);

    // No longer an admin anywhere: the technical screen closes.
    fixture.answer_apps([shown_apps(false), other_apps()]);
    cx.update(|cx| live.update(cx, |live, cx| live.reload(cx)));
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Dashboard);
    lacks(&spoken(cx, window), &["\"Projects\""]);
}

/// The dialog that makes the tile of the service on screen.
fn tile_dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.service(id(LAB), id(PROJECT), id(SERVICE)).unwrap();
        let tile = screen.read(cx).tile().clone();
        tile.read(cx).dialog(cx).expect("the dialog is open")
    })
}

/// Ada Example on the screen of a service that members do not see yet.
async fn on_service(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_projects();
    fixture.answer_empty_projects();
    let (window, shell) = launch(cx, &fixture).await;
    let nothing =
        json!({ "items": [], "manages": true, "admins": ["Ada Example"], "clock": 2_000 });
    // The screen, its last exit and the dialog read the service.
    for _ in 0..3 {
        fixture.api.reply("getService", ok(api_service()));
    }
    for _ in 0..3 {
        fixture.api.reply("listRoutes", ok(routes()));
        fixture.api.reply("getServiceMetrics", ok(common::no_use()));
    }
    fixture
        .api
        .reply("listServices", ok(common::service_resources()));
    fixture.api.reply("listShownApps", ok(nothing));
    let service = Route::Service(id(LAB), id(PROJECT), id(SERVICE));
    visit(cx, window, &shell, service);
    (fixture, window, shell)
}

#[gpui_kit::test]
async fn an_admin_shows_a_service_with_a_preview(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_service(cx).await;
    expect(&spoken(cx, window), &[words::NOT_SHOWN]);
    click(cx, window, "show-app");
    settle(cx);
    assert!(dialog_open(cx, window));
    let dialog = tile_dialog(cx, &shell);

    // The public address comes first, with what that means.
    expect(
        &spoken(cx, window),
        &[
            "example-api, Works",
            "The public address app.example.com",
            words::PUBLIC_WARNING,
        ],
    );
    // A tile without a sentence is not sent.
    press(cx, window, &["enter"]);
    let stage = cx.update(|cx| dialog.read(cx).stage().clone());
    assert_eq!(stage, Stage::Editing(Some(errors::TILE_INCOMPLETE)));

    // The preview follows what is typed and chosen.
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    cx.update_window(window, |_, window, cx| fields[0].clear(window, cx))
        .unwrap();
    type_into(cx, window, &fields[0], "Lunch list");
    type_into(cx, window, &fields[1], "Who eats what today.");
    cx.update(|cx| {
        dialog.update(cx, |dialog, cx| {
            dialog.choose(0, 1, cx);
            dialog.choose(1, 1, cx);
        });
    });
    let tree = spoken(cx, window);
    expect(&tree, &["Lunch list, Works", words::PORT_NOTE]);
    lacks(&tree, &[words::PUBLIC_WARNING]);

    fixture
        .api
        .reply("showApp", FakeResponse::new(204, Value::Null));
    fixture.api.reply(
        "listShownApps",
        ok(json!({
            "items": [app(SERVICE, "Lunch list", "works")], "manages": true,
            "admins": ["Ada Example"], "clock": 2_000,
        })),
    );
    press(cx, window, &["enter"]);
    assert_eq!(
        request(&fixture, "showApp").body,
        json!({
            "name": "Lunch list", "description": "Who eats what today.", "icon": "book",
            "opens": { "kind": "port", "port": "http" },
        })
    );
    assert!(!dialog_open(cx, window));
    expect(
        &spoken(cx, window),
        &[&words::shown_as("Lunch list"), words::HIDE],
    );

    fixture
        .api
        .reply("hideApp", FakeResponse::new(204, Value::Null));
    fixture.api.reply(
        "listShownApps",
        ok(json!({
            "items": [], "manages": true, "admins": ["Ada Example"], "clock": 2_000,
        })),
    );
    // It asks first, because everyone's favourite goes with the tile.
    click(cx, window, "hide-app");
    expect(&spoken(cx, window), &[words::HIDE_INTRO]);
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "hideApp").path,
        format!("/organisations/{LAB}/projects/{PROJECT}/apps/{SERVICE}")
    );
    expect(&spoken(cx, window), &[words::NOT_SHOWN]);
}

#[gpui_kit::test]
async fn a_signed_out_window_shows_no_apps(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = launch(cx, &fixture).await;
    visit(cx, window, &shell, Route::Dashboard);
    let state = common::state(cx);
    let expected = text::unavailable(&state);
    let expected: Vec<_> = expected.iter().map(String::as_str).collect();
    expect(&spoken(cx, window), &expected);
    lacks(&spoken(cx, window), &[words::NO_PROJECT]);
}
