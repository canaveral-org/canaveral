//! Where the window starts, and where a sign-in leads, against a fake API
//! with made-up data.

mod common;
#[cfg(feature = "daemon-integration")]
#[path = "start/installed.rs"]
mod installed;

use canaveral_console::{
    api::Connection,
    model::{route::Route, text},
    shell::Shell,
};
use canaveral_sdk::testing::FakeResponse;
use common::{
    click, field, open, press, settle, spoken, type_into, visit, Fixture, ADA, GRACE, LAB, PROJECT,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, OwnedMenuItem,
    TestAppContext,
};
use serde_json::json;

/// The window as the application opens it, which follows a sign-in.
async fn launch(
    cx: &mut TestAppContext,
    connection: Connection,
) -> (AnyWindowHandle, Entity<Shell>) {
    cx.executor().allow_parking();
    let opened = cx
        .update(|cx| {
            canaveral_console::init(connection, cx).unwrap();
            gpui_kit::open_window(canaveral_console::window_options(), cx, Shell::build)
        })
        .await
        .unwrap();
    settle(cx);
    opened
}

/// Whether the application menu has an entry with this name.
fn in_menu(cx: &mut TestAppContext, name: &str) -> bool {
    let menus = cx.update(|cx| cx.get_menus()).unwrap();
    let mut items = menus.iter().flat_map(|menu| &menu.items);
    items.any(|item| matches!(item, OwnedMenuItem::Action { name: entry, .. } if entry == name))
}

fn route(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Route {
    cx.update(|cx| shell.read(cx).route())
}

#[gpui_kit::test]
async fn a_signed_in_person_starts_at_home(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    let (window, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Projects);
    let tree = spoken(cx, window);
    assert!(tree.contains("Open project Example Website"), "{tree}");
    // Only an operator can read these, so they are not offered.
    for hidden in ["Cluster", "Nodes", "Placement", "Installation"] {
        let row = format!(r#""label": "{hidden}""#);
        assert!(!tree.contains(&row), "{tree}");
    }
    // The start is not a step back to the Connection screen.
    let back = cx
        .update_window(window, |_, window, _| window.find("back").disabled())
        .unwrap();
    assert_eq!(back, Some(true));
    // Its key does nothing, and the others keep their places.
    press(cx, window, &["secondary-3"]);
    assert_eq!(route(cx, &shell), Route::Projects);
    press(cx, window, &["secondary-6"]);
    assert_eq!(route(cx, &shell), Route::Account);
}

#[gpui_kit::test]
async fn signing_in_leads_home_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Connection);
    fixture.answer_sign_in();
    fixture.answer_me();
    fixture.answer_home();
    let account = field(cx, &shell, |screen| screen.sign_in_fields()[0].clone());
    let password = field(cx, &shell, |screen| screen.sign_in_fields()[1].clone());
    type_into(cx, window, &account, ADA);
    type_into(cx, window, &password, "a made-up password");
    click(cx, window, "sign-in");
    assert_eq!(route(cx, &shell), Route::Projects);
    // The keyboard still works: the form that had the focus is gone.
    press(cx, window, &["secondary-6"]);
    assert_eq!(route(cx, &shell), Route::Account);
}

/// An operator keeps the whole cluster, by key and button.
#[gpui_kit::test]
async fn an_operator_is_offered_the_cluster(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_home();
    fixture.answer_machines();
    let (window, shell) = launch(cx, fixture.connection()).await;
    // The map reads the organisations for itself.
    fixture.answer_nodes();
    let organisations = FakeResponse::new(200, common::organisations());
    fixture.api.reply("listOrganisations", organisations);
    press(cx, window, &["secondary-3"]);
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Nodes);
    let tree = spoken(cx, window);
    for tab in ["Cluster health", "Installation"] {
        assert!(tree.contains(&format!(r#""label": "{tab}""#)), "{tree}");
    }
    fixture.answer_empty_projects();
    press(cx, window, &["secondary-2"]);
    click(cx, window, "Cluster");
    assert_eq!(route(cx, &shell), Route::Nodes);
    for entry in [
        "Cluster",
        "Cluster health",
        "Installation",
        "Use",
        "Limits",
        "Queue",
    ] {
        assert!(in_menu(cx, entry), "{entry}");
    }
}

#[gpui_kit::test]
async fn a_new_account_stays_where_its_id_is_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_out();
    let (window, shell) = launch(cx, fixture.connection()).await;
    let credential = common::setup_credential();
    let account_id = canaveral_sdk::setup_account_id(&credential)
        .unwrap()
        .to_string();
    fixture.api.reply(
        "redeemSetup",
        FakeResponse::new(
            201,
            json!({
                "id": account_id, "createdAt": 1_765_756_800, "version": 1,
                "displayName": "Ada Example", "operator": false,
            }),
        ),
    );
    fixture.answer_sign_in();
    fixture.answer_me();
    click(cx, window, "open-setup");
    let typed = [&credential, "Ada Example", "correct horse", "correct horse"];
    for (index, text) in typed.into_iter().enumerate() {
        let into = field(cx, &shell, |screen| screen.setup_fields()[index].clone());
        type_into(cx, window, &into, text);
    }
    click(cx, window, "set-up");
    assert_eq!(route(cx, &shell), Route::Connection);
    let tree = spoken(cx, window);
    assert!(tree.contains(&text::new_account(&account_id)[0]), "{tree}");
}

/// Ada Example, who is not an operator, comes back after a session that ended.
fn sign_in_again(cx: &mut TestAppContext, fixture: &Fixture) {
    fixture.answer_me();
    fixture.answer_home();
    cx.update(|cx| {
        let session = canaveral_console::api::Session::global(cx);
        session.update(cx, |session, cx| session.retry_connection(cx));
    });
    settle(cx);
}

/// The menu follows who is signed in, as the side bar does.
#[gpui_kit::test]
async fn the_menu_leaves_out_what_a_person_is_not_offered(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    launch(cx, fixture.connection()).await;
    let hidden = ["Cluster", "Cluster health", "Installation"];
    for entry in hidden {
        assert!(in_menu(cx, entry), "{entry}");
    }
    sign_in_again(cx, &fixture);
    for entry in hidden {
        assert!(!in_menu(cx, entry), "{entry}");
    }
    for entry in [
        "Projects", "Storage", "Services", "Use", "Limits", "Queue", "Account",
    ] {
        assert!(in_menu(cx, entry), "{entry}");
    }
}

/// Someone signs in while a place has the focus that they are not offered.
#[gpui_kit::test]
async fn keys_still_work_when_a_sign_in_hides_the_place_with_the_focus(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    let (window, shell) = launch(cx, fixture.connection()).await;
    press(
        cx,
        window,
        &[
            "shift-tab",
            "shift-tab",
            "shift-tab",
            "home",
            "down",
            "down",
        ],
    );
    assert_eq!(common::focused(cx, window), "Cluster");

    sign_in_again(cx, &fixture);
    let tree = spoken(cx, window);
    assert!(!tree.contains(r#""label": "Cluster""#), "{tree}");
    fixture.answer_projects();
    fixture.answer_empty_projects();
    press(cx, window, &["secondary-2"]);
    assert_eq!(route(cx, &shell), Route::Projects);
}

/// Someone signs in while a tab has the focus that they are not offered.
#[gpui_kit::test]
async fn keys_still_work_when_a_sign_in_hides_the_tab_with_the_focus(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    let (window, shell) = launch(cx, fixture.connection()).await;
    press(cx, window, &["secondary-3", "shift-tab", "right", "right"]);
    assert_eq!(common::focused(cx, window), Route::Installation.title());

    sign_in_again(cx, &fixture);
    let tree = spoken(cx, window);
    let tab = format!(r#""label": "{}""#, Route::Installation.title());
    assert!(!tree.contains(&tab), "{tree}");
    press(cx, window, &["secondary-2"]);
    assert_eq!(route(cx, &shell), Route::Projects);
    // Out of the place that they are not offered, there is no way back into it.
    let tree = spoken(cx, window);
    assert!(!tree.contains(r#""label": "Cluster""#), "{tree}");
}

const DOCS: &str = "9b000000-0000-4000-8000-000000000002";

/// The file that keeps the last screen, or the last project.
fn kept(fixture: &Fixture, file: &str) -> std::path::PathBuf {
    fixture.folder().join("profiles/default").join(file)
}

fn read(fixture: &Fixture, file: &str) -> Option<String> {
    std::fs::read_to_string(kept(fixture, file)).ok()
}

/// Where `account` was last: on a screen, and in a project of Example Lab.
fn left_at(fixture: &Fixture, account: &str, screen: &str, project: &str) {
    let screen = format!("{account} {screen}");
    std::fs::write(kept(fixture, "console-place"), screen).unwrap();
    let project = format!("{account} {LAB} {project}");
    std::fs::write(kept(fixture, "console-project"), project).unwrap();
}

#[gpui_kit::test]
async fn the_project_that_was_open_last_opens_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_no_choice();
    fixture.answer_project();
    fixture.answer_empty_projects();
    fixture.answer_secrets();
    fixture.api.reply(
        "listDatabases",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    left_at(&fixture, ADA, "Project", PROJECT);
    let (window, shell) = launch(cx, fixture.connection()).await;
    let website = Route::ProjectCanvas(LAB.parse().unwrap(), PROJECT.parse().unwrap());
    assert_eq!(route(cx, &shell), website);
    // All projects are one step back, and nothing is before them.
    fixture.answer_home();
    click(cx, window, "back");
    assert_eq!(route(cx, &shell), Route::Projects);
    assert_eq!(
        read(&fixture, "console-place").unwrap(),
        format!("{ADA} Projects")
    );
    let back = cx
        .update_window(window, |_, window, _| window.find("back").disabled())
        .unwrap();
    assert_eq!(back, Some(true));
}

#[gpui_kit::test]
async fn the_screen_and_the_project_chosen_last_open_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_services();
    left_at(&fixture, ADA, "Services", DOCS);
    let (window, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Services);
    let tree = spoken(cx, window);
    assert!(tree.contains("Project, Example Docs"), "{tree}");
    // Another project is kept as soon as it is chosen.
    let services = FakeResponse::new(200, common::service_resources());
    fixture.api.reply("listServices", services);
    common::choose(cx, window, "project-choice", "Example Website");
    assert_eq!(
        read(&fixture, "console-project").unwrap(),
        format!("{ADA} {LAB} {PROJECT}")
    );
    // The account is a place to visit, not one to start at.
    let services = Some(format!("{ADA} Services"));
    visit(cx, window, &shell, Route::Account);
    assert_eq!(read(&fixture, "console-place"), services);
    visit(cx, window, &shell, Route::Connection);
    assert_eq!(read(&fixture, "console-place"), services);
}

const GONE: &str = "9b000000-0000-4000-8000-000000000009";

/// Someone left off in a project that was deleted since, or that they were
/// removed from. They are still a member of its organisation.
#[gpui_kit::test]
async fn a_last_project_that_is_gone_is_a_start_at_all_projects(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    left_at(&fixture, ADA, "Project", GONE);
    for operation in [
        "getProject",
        "listProjectMembers",
        "listRoutes",
        "getProjectCanvas",
    ] {
        let gone = FakeResponse::problem(404, "not_found");
        fixture.api.reply(operation, gone);
    }
    fixture.answer_no_choice();
    // A list that is gone could also mean an older installation. It is not one.
    let contract = common::contract(common::known(""));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    fixture.answer_home();
    let (window, shell) = launch(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Projects);
    let tree = spoken(cx, window);
    assert!(tree.contains("Open project Example Website"), "{tree}");
    let back = cx
        .update_window(window, |_, window, _| window.find("back").disabled())
        .unwrap();
    assert_eq!(back, Some(true));
    // The next start does not try it again.
    let place = read(&fixture, "console-place").unwrap();
    assert_eq!(place, format!("{ADA} Projects"));
}

#[gpui_kit::test]
async fn a_remembered_project_with_lost_access_starts_at_apps(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    left_at(&fixture, ADA, "Project", PROJECT);
    fixture.answer_secrets();
    for _ in 0..8 {
        fixture.answer_no_choice();
    }
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, common::project()));
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::problem(403, "forbidden"),
    );
    fixture
        .api
        .reply("getProjectCanvas", FakeResponse::problem(403, "forbidden"));
    fixture
        .api
        .reply("listRoutes", FakeResponse::problem(403, "forbidden"));
    let (window, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Dashboard);
    let tree = spoken(cx, window);
    assert!(!tree.contains("Only project admins"), "{tree}");
    assert!(!tree.contains("Show all"), "{tree}");
    assert!(!tree.contains("Canvas, shown now"), "{tree}");
}

/// Two people can use one profile, one after the other.
#[gpui_kit::test]
async fn where_someone_else_was_is_no_place_to_start(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    left_at(&fixture, GRACE, "Services", DOCS);
    let (_, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Projects);
}

/// A project that is gone, and a file that this version cannot read.
#[gpui_kit::test]
async fn a_last_place_that_is_gone_is_a_start_at_home(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    left_at(&fixture, ADA, "Somewhere else", GONE);
    let (_, shell) = launch(cx, fixture.connection()).await;
    assert_eq!(route(cx, &shell), Route::Projects);
    // The first project is chosen instead.
    settle(cx);
    assert_eq!(
        read(&fixture, "console-project").unwrap(),
        format!("{ADA} {LAB} {PROJECT}")
    );
}

/// The window of a picture or a test is not a visit.
#[gpui_kit::test]
async fn only_the_window_of_the_application_keeps_the_place(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_services();
    visit(cx, window, &shell, Route::Services);
    for file in ["console-place", "console-project"] {
        assert_eq!(read(&fixture, file), None);
    }
}

#[gpui_kit::test]
async fn a_remembered_home_opens_projects(cx: &mut TestAppContext) {
    assert_eq!(Route::kept("Home", None), Some(Route::Projects));
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    left_at(&fixture, ADA, "Home", PROJECT);
    let (window, shell) = launch(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(route(cx, &shell), Route::Projects);
    let tree = spoken(cx, window);
    assert!(tree.contains("Open project Example Website"), "{tree}");
}
