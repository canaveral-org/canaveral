//! The Storage screen: a project's managed databases and volumes, a new
//! database, and the service each is connected to, against a fake API with
//! made-up data.

mod common;

use canaveral_console::{
    model::{
        errors,
        live::LiveState,
        route::Route,
        text::{databases as words, volumes as volume_words},
    },
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::{
    ErrorCode,
    testing::{FakeRequest, FakeResponse},
};
use common::{
    CACHE, Fixture, LAB, ORDERS, PROJECT, SERVICE, UPLOADS, WORKER, click, dialog_open, open,
    operations, retype, settle, spoken, visit,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext, px, size,
    test::TestWindowExt as _,
};
use serde_json::{Value, json};

/// Ada Example, signed in, on the Databases screen of Example Website, which
/// reads what `answer` queues.
async fn on_databases(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    answer: impl FnOnce(&Fixture),
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    answer(fixture);
    visit(cx, window, &shell, Route::Databases);
    (window, shell)
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().databases().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    })
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn requests(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == operation)
        .collect()
}

fn last(fixture: &Fixture, operation: &str) -> FakeRequest {
    requests(fixture, operation)
        .pop()
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn refused(code: ErrorCode) -> Stage {
    Stage::Editing(Some(errors::code(&code)))
}

/// Whether the control with this id is disabled.
fn disabled(cx: &mut TestAppContext, window: AnyWindowHandle, id: &str) -> Option<bool> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.find(id.to_owned()).disabled()
    })
    .unwrap()
}

/// What a change of a database reads again: the list, once.
fn answer_reload(fixture: &Fixture, databases: Value) {
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, databases));
}

/// The answer to a read of the volumes.
fn answer_volumes(fixture: &Fixture, volumes: &[Value]) {
    fixture.api.reply(
        "listVolumes",
        FakeResponse::new(
            200,
            json!({ "items": volumes, "nextCursor": null, "watchCursor": null }),
        ),
    );
}

#[gpui_kit::test]
async fn the_databases_of_a_project_are_listed_with_their_service_by_name(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    for operation in ["listDatabases", "listVolumes", "listServices"] {
        let list = last(&fixture, operation);
        assert!(
            list.path.contains(LAB) && list.path.contains(PROJECT),
            "{operation}: {}",
            list.path
        );
    }
    let tree = spoken(cx, window);
    for expected in [
        "orders, PostgreSQL, Connected to Example API",
        "cache, SQLite, Not connected",
        words::NEW,
        words::REFRESH_NAME,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    common::open_row_menu(cx, window, &format!("database-{ORDERS}"));
    let orders = spoken(cx, window);
    for expected in ["Change service orders", "Disconnect orders"] {
        assert!(orders.contains(expected), "lacks {expected}: {orders}");
    }
    assert!(!orders.contains("Stop orders"), "{orders}");
    common::press(cx, window, &["escape"]);
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    let tree = spoken(cx, window);
    for expected in ["Connect cache", "Delete cache"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A database that is not connected has nothing to disconnect.
    assert!(!tree.contains("Disconnect cache"), "{tree}");
    // A database without a server has nothing to stop, only PostgreSQL can get
    // one, and nothing claims that it runs or is healthy.
    for button in ["Stop orders", "Start cache", "Stop cache"] {
        assert!(!tree.contains(button), "offers {button}: {tree}");
    }
    for claim in ["Running", "Healthy", "Ready", "password"] {
        assert!(!tree.contains(claim), "claims {claim}: {tree}");
    }
}

#[gpui_kit::test]
async fn the_volumes_of_a_project_show_who_uses_them_and_how_they_do(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    let tree = spoken(cx, window);
    for expected in [
        "uploads, volume of 10 GB, In use, used by Example API".to_owned(),
        "index, volume of 2 GB, Being made, not used by a service".to_owned(),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }

    // One that goes says so once it is read again.
    answer_reload(&fixture, common::databases());
    let mut going = common::volumes()["items"][0].clone();
    going["state"] = json!("deleting");
    answer_volumes(&fixture, &[going]);
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, common::services()));
    click(cx, window, "refresh-databases");
    let tree = spoken(cx, window);
    assert!(tree.contains("volume of 10 GB, Being removed"), "{tree}");
    assert!(!tree.contains("index, volume"), "{tree}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find(format!("volume-{UPLOADS}")).visible());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_bar_above_stays_on_one_line_in_a_small_window(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    let mut context = VisualTestContext::from_window(window, cx);
    context.simulate_resize(size(px(720.), px(480.)));
    context.update(|window, cx| {
        window.render_frame(cx);
        let title = window.find("screen-title").bounds();
        assert!(title.size.height < px(40.), "{title:?}");
        // The main action is still inside the window.
        let action = window.find("new-database").bounds();
        assert!(action.right() <= px(720.), "{action:?}");
    });
}

#[gpui_kit::test]
async fn the_long_name_of_the_only_project_is_cut_off_in_a_small_window(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        let mut only = common::projects()["items"][0].clone();
        only["name"] = json!("Example ".repeat(12).trim());
        fixture.api.reply(
            "listProjects",
            FakeResponse::new(
                200,
                json!({ "items": [only], "nextCursor": null, "watchCursor": null }),
            ),
        );
        answer_reload(fixture, common::databases());
        fixture.answer_volumes();
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, common::services()));
    })
    .await;
    let mut context = VisualTestContext::from_window(window, cx);
    context.simulate_resize(size(px(720.), px(480.)));
    context.update(|window, cx| {
        window.render_frame(cx);
        let (title, name) = (
            window.find("screen-title").bounds(),
            window.find("project").bounds(),
        );
        // It keeps to one line of small text, beside a title that does too.
        assert!(name.size.height < px(24.), "{name:?}");
        assert!(name.size.width > px(24.), "{name:?}");
        assert!(title.size.height < px(40.), "{title:?}");
        let action = window.find("new-database").bounds();
        assert!(action.right() <= px(720.), "{action:?}");
    });
}

/// Example Website with its databases and volumes, and these services.
fn answer_services(fixture: &Fixture, services: &[Value]) {
    fixture.answer_projects();
    answer_reload(fixture, common::databases());
    fixture.answer_volumes();
    fixture.api.reply(
        "listServices",
        FakeResponse::new(
            200,
            json!({ "items": services, "nextCursor": null, "watchCursor": null }),
        ),
    );
}

#[gpui_kit::test]
async fn a_service_that_is_being_removed_keeps_its_volume_and_is_not_offered(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let mut leaving = common::services()["items"][0].clone();
    leaving["state"] = json!("deleting");
    // One that cannot be read does not hide the rest.
    let unreadable = json!({ "id": "?", "state": "deleting" });
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        answer_services(
            fixture,
            &[
                leaving,
                unreadable,
                common::service(WORKER, "Example Worker"),
            ],
        );
    })
    .await;
    let tree = spoken(cx, window);
    for expected in [
        "uploads, volume of 10 GB, In use, used by Example API (being removed)",
        "orders, PostgreSQL, Connected to Example API (being removed)",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    common::row_action(
        cx,
        window,
        &format!("database-{CACHE}"),
        &format!("connect-{CACHE}"),
    );
    let form = spoken(cx, window);
    assert!(form.contains("Example Worker"), "{form}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(format!("service-{WORKER}")).is_some());
        assert!(window.try_find(format!("service-{SERVICE}")).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_volume_that_no_service_holds_may_belong_to_a_virtual_machine(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        answer_services(fixture, &[common::service(WORKER, "Example Worker")]);
    })
    .await;
    let tree = spoken(cx, window);
    let held = "volume of 10 GB, Attached, a virtual machine may use it";
    assert!(tree.contains(held), "{tree}");
    // The service of this database is not in the list either.
    assert!(tree.contains("which this project does not list"), "{tree}");
}

#[gpui_kit::test]
async fn volumes_show_without_a_database_and_when_the_services_are_refused(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        fixture.answer_projects();
        answer_reload(
            fixture,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        );
        fixture.answer_volumes();
        fixture.api.reply(
            "listServices",
            FakeResponse::problem(403, "permission_denied"),
        );
    })
    .await;
    let tree = spoken(cx, window);
    assert!(tree.contains("volume of 10 GB, In use"), "{tree}");
    // Who uses it is not known, so nothing says that nobody does.
    assert!(!tree.contains(volume_words::UNUSED), "{tree}");
    assert!(!tree.contains(words::EMPTY), "{tree}");
    // It says why, and reads them again when asked.
    let denied = errors::code(&ErrorCode::PermissionDenied);
    assert!(tree.contains(denied.what.as_ref()), "{tree}");
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, common::services()));
    click(cx, window, "reload");
    let tree = spoken(cx, window);
    assert!(tree.contains("In use, used by Example API"), "{tree}");
    assert!(!tree.contains(denied.what.as_ref()), "{tree}");
}

#[gpui_kit::test]
async fn same_named_services_on_different_pages_include_their_ids(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        fixture.answer_projects();
        fixture.answer_volumes();
        fixture.api.reply(
            "listDatabases",
            FakeResponse::new(
                200,
                json!({ "items": [common::orders()], "nextCursor": "d2", "watchCursor": null }),
            ),
        );
        fixture.api.reply(
            "listDatabases",
            FakeResponse::new(
                200,
                json!({ "items": [common::cache()], "nextCursor": null, "watchCursor": "d3" }),
            ),
        );
        fixture.api.reply(
            "listServices",
            FakeResponse::new(
                200,
                json!({ "items": [common::service(WORKER, "Example API")],
                        "nextCursor": "s2", "watchCursor": null }),
            ),
        );
        fixture.api.reply(
            "listServices",
            FakeResponse::new(
                200,
                json!({ "items": [common::service(SERVICE, "Example API")],
                        "nextCursor": null, "watchCursor": null }),
            ),
        );
    })
    .await;
    for (operation, cursor) in [("listDatabases", "d2"), ("listServices", "s2")] {
        let pages = requests(&fixture, operation);
        assert_eq!(pages.len(), 2, "{operation}");
        assert!(
            !pages[0].query.iter().any(|(name, _)| name == "cursor"),
            "{operation}: {:?}",
            pages[0].query
        );
        assert!(
            pages[1]
                .query
                .contains(&("cursor".to_owned(), cursor.to_owned())),
            "{operation}: {:?}",
            pages[1].query
        );
    }
    let tree = spoken(cx, window);
    // A name collision is visible only after reading both pages.
    assert!(
        tree.contains(&format!(
            "orders, PostgreSQL, Connected to Example API ({SERVICE})"
        )),
        "{tree}"
    );
    assert!(tree.contains("cache, SQLite"), "{tree}");
    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("connect-{ORDERS}"),
    );
    let picker = spoken(cx, window);
    for id in [SERVICE, WORKER] {
        assert!(picker.contains(&format!("Example API ({id})")), "{picker}");
    }
}

#[gpui_kit::test]
async fn loading_empty_and_failed_reads_say_so_and_refresh_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    let databases = fixture.api.reply_later("listDatabases");
    answer_volumes(&fixture, &[]);
    fixture.api.reply(
        "listServices",
        FakeResponse::problem(403, "permission_denied"),
    );
    // The databases' answer is held back, so the screen is drawn without
    // waiting for every read to settle.
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Databases, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        if count(&fixture, "listServices") == 1 && count(&fixture, "listDatabases") == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Wait for the services' refusal, which is answered at once.
    for _ in 0..200 {
        cx.run_until_parked();
        let failed = cx.update(|cx| {
            let screen = shell.read(cx).screens().databases().unwrap().read(cx);
            matches!(
                screen.services().unwrap().read(cx).state(),
                LiveState::Failed(_)
            )
        });
        if failed {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let tree = spoken(cx, window);
    assert!(tree.contains(words::LOADING), "{tree}");
    // A refused read of the services is worded, with Try again, and nothing
    // can be connected without them.
    let denied = errors::code(&ErrorCode::PermissionDenied);
    assert!(tree.contains(denied.what.as_ref()), "{tree}");

    databases.send(FakeResponse::new(
        200,
        json!({ "items": [common::cache()], "nextCursor": null, "watchCursor": null }),
    ));
    settle(cx);
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    let menu = common::walk::Tree::read(cx, window);
    let unavailable = menu
        .nodes
        .iter()
        .find(|node| node.role == "MenuItem" && node.name.starts_with("Connect cache"));
    assert!(unavailable.is_some_and(|node| !node.is_enabled()));
    common::press(cx, window, &["escape"]);

    // Refresh reads all again; the project now keeps nothing, and its services
    // can be read.
    answer_volumes(&fixture, &[]);
    fixture.api.reply(
        "listDatabases",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, common::services()));
    click(cx, window, "refresh-databases");
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert_eq!(count(&fixture, "listServices"), 2);
    let tree = spoken(cx, window);
    for expected in [words::EMPTY, words::EMPTY_THEN] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    let state = cx.update(|cx| {
        let screen = shell.read(cx).screens().databases().unwrap().read(cx);
        screen.services().unwrap().read(cx).state().clone()
    });
    assert!(matches!(state, LiveState::Loaded(ref services) if services.len() == 2));

    // A project with only deleting services has no eligible choice.
    answer_volumes(&fixture, &[]);
    let mut retiring = common::service(WORKER, "Retiring");
    retiring["state"] = json!("deleting");
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    fixture.api.reply(
        "listServices",
        FakeResponse::new(
            200,
            json!({
                "items": [retiring], "nextCursor": null, "watchCursor": null
            }),
        ),
    );
    click(cx, window, "refresh-databases");
    assert!(spoken(cx, window).contains(words::NO_SERVICE));
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    let menu = common::walk::Tree::read(cx, window);
    let unavailable = menu
        .nodes
        .iter()
        .find(|node| node.role == "MenuItem" && node.name.starts_with("Connect cache"));
    assert!(unavailable.is_some_and(|node| !node.is_enabled()));
    common::press(cx, window, &["escape"]);

    // A project without services says so.
    answer_volumes(&fixture, &[]);
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    fixture.api.reply(
        "listServices",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    click(cx, window, "refresh-databases");
    assert!(spoken(cx, window).contains(words::NO_SERVICE));
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    let menu = common::walk::Tree::read(cx, window);
    let unavailable = menu
        .nodes
        .iter()
        .find(|node| node.role == "MenuItem" && node.name.starts_with("Connect cache"));
    assert!(unavailable.is_some_and(|node| !node.is_enabled()));
    common::press(cx, window, &["escape"]);
    // Disconnecting needs no service list.
    common::open_row_menu(cx, window, &format!("database-{ORDERS}"));
    let menu = common::walk::Tree::read(cx, window);
    assert!(
        menu.nodes
            .iter()
            .any(|node| node.name == "Disconnect orders" && node.is_enabled())
    );
}

#[gpui_kit::test]
async fn a_failed_read_of_the_databases_is_worded_and_tried_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, |fixture| {
        fixture.answer_projects();
        fixture.answer_volumes();
        fixture.api.reply(
            "listDatabases",
            FakeResponse::problem(403, "permission_denied"),
        );
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, common::services()));
    })
    .await;
    let denied = errors::code(&ErrorCode::PermissionDenied);
    let tree = spoken(cx, window);
    assert!(tree.contains(denied.what.as_ref()), "{tree}");
    assert!(!tree.contains(words::NEW_INTRO), "{tree}");
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, common::databases()));
    click(cx, window, "reload");
    assert!(spoken(cx, window).contains("orders, PostgreSQL"));
}

#[gpui_kit::test]
async fn a_database_is_created_from_the_form(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    click(cx, window, "new-database");
    let new = dialog(cx, &shell);
    // Before anything is created, the dialog says what it takes.
    let tree = spoken(cx, window);
    assert!(tree.contains(words::NEW_INTRO), "{tree}");
    assert!(
        tree.contains("A PostgreSQL database gets 10 GB of disk space"),
        "{tree}"
    );
    let name = cx.update(|cx| new.read(cx).fields()[0].clone());

    // A name that is not a DNS label is refused before anything is sent.
    retype(cx, window, &name, "Orders DB");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &new),
        Stage::Editing(Some(errors::DATABASE_NAME_INVALID))
    );
    assert_eq!(count(&fixture, "createDatabase"), 0);

    retype(cx, window, &name, "sessions");
    click(cx, window, "engine-sqlite");
    fixture.api.reply(
        "createDatabase",
        FakeResponse::problem(403, "permission_denied"),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "createDatabase");
    assert_eq!(sent.body, json!({ "name": "sessions", "engine": "sqlite" }));
    assert!(sent.path.contains(LAB) && sent.path.contains(PROJECT));
    assert!(sent.operation_id.is_some());
    // A viewer's refusal is worded in the dialog, which stays open.
    assert_eq!(stage(cx, &new), refused(ErrorCode::PermissionDenied));
    assert!(dialog_open(cx, window));

    let created = common::managed_database(
        "3d000000-0000-4000-8000-000000000003",
        "sessions",
        "sqlite",
        None,
    );
    fixture
        .api
        .reply("createDatabase", FakeResponse::new(201, created.clone()));
    answer_reload(
        &fixture,
        json!({ "items": [common::orders(), common::cache(), created],
                "nextCursor": null, "watchCursor": null }),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert!(spoken(cx, window).contains("sessions, SQLite, Not connected"));
}

#[gpui_kit::test]
async fn a_database_is_connected_to_a_chosen_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    common::row_action(
        cx,
        window,
        &format!("database-{CACHE}"),
        &format!("connect-{CACHE}"),
    );
    let _connect = dialog(cx, &shell);
    let tree = spoken(cx, window);
    for expected in [words::CONNECT_INTRO, "Example API", "Example Worker"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    click(cx, window, format!("service-{WORKER}"));
    let mut connected = common::cache();
    connected["serviceId"] = json!(WORKER);
    connected["version"] = json!(5);
    fixture
        .api
        .reply("bindDatabase", FakeResponse::new(200, connected.clone()));
    answer_reload(
        &fixture,
        json!({ "items": [common::orders(), connected], "nextCursor": null,
                "watchCursor": null }),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "bindDatabase");
    assert!(
        sent.path.ends_with(&format!("/databases/{CACHE}")),
        "{}",
        sent.path
    );
    assert_eq!(sent.body, json!({ "serviceId": WORKER }));
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(
        tree.contains("cache, SQLite, Connected to Example Worker"),
        "{tree}"
    );
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    let menu = spoken(cx, window);
    assert!(menu.contains("Disconnect cache"), "{menu}");
}

#[gpui_kit::test]
async fn a_binding_conflict_requires_reopening_on_the_refreshed_version(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("connect-{ORDERS}"),
    );
    let change = dialog(cx, &shell);
    // The service it is connected to is chosen first; sending it again
    // changes nothing.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &change),
        Stage::Editing(Some(errors::ALREADY_CONNECTED))
    );
    assert_eq!(count(&fixture, "bindDatabase"), 0);

    // Someone changed the database meanwhile: the dialog says so and the
    // list is read again.
    click(cx, window, format!("service-{WORKER}"));
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(412, "version_conflict"),
    );
    let mut latest = common::databases();
    latest["items"][0]["version"] = json!(5);
    answer_reload(&fixture, latest.clone());
    click(cx, window, "submit");
    assert_eq!(stage(cx, &change), Stage::Stale);
    assert_eq!(count(&fixture, "listDatabases"), 2);
    assert!(spoken(cx, window).contains(errors::REOPEN_CHANGED.then.as_ref()));
    assert_eq!(disabled(cx, window, "submit"), Some(true));
    assert_eq!(count(&fixture, "bindDatabase"), 1);
    click(cx, window, "cancel");

    // Reopening takes the current version. A second conflict must block
    // resubmission of Disconnect in exactly the same way.
    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("disconnect-{ORDERS}"),
    );
    let disconnect = dialog(cx, &shell);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(412, "version_conflict"),
    );
    answer_reload(&fixture, latest);
    click(cx, window, "submit");
    assert_eq!(last(&fixture, "bindDatabase").expected_version, Some(5));
    assert_eq!(stage(cx, &disconnect), Stage::Stale);
    assert_eq!(disabled(cx, window, "submit"), Some(true));
}

#[gpui_kit::test]
async fn a_database_is_disconnected_with_an_explicit_null(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("disconnect-{ORDERS}"),
    );
    let disconnect = dialog(cx, &shell);
    cx.update(|cx| {
        assert!(disconnect.read(cx).is_destructive());
        assert_eq!(disconnect.read(cx).note(), ["orders"]);
    });
    assert!(spoken(cx, window).contains(words::DISCONNECT_INTRO));
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::problem(403, "permission_denied"),
    );
    click(cx, window, "submit");
    assert_eq!(stage(cx, &disconnect), refused(ErrorCode::PermissionDenied));
    let mut disconnected = common::orders();
    disconnected["serviceId"] = Value::Null;
    disconnected["version"] = json!(5);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::new(200, json!({ "version": 5 })),
    );
    answer_reload(
        &fixture,
        json!({ "items": [disconnected, common::cache()], "nextCursor": null,
                "watchCursor": null }),
    );
    click(cx, window, "submit");
    let sent = last(&fixture, "bindDatabase");
    assert!(
        sent.path.ends_with(&format!("/databases/{ORDERS}")),
        "{}",
        sent.path
    );
    // Disconnecting sends the field, as null.
    assert_eq!(sent.body, json!({ "serviceId": null }));
    assert!(sent.body.as_object().unwrap().contains_key("serviceId"));
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("orders, PostgreSQL, Not connected"), "{tree}");
    assert!(!tree.contains("Disconnect orders"), "{tree}");
}

/// The databases of the project, when it has only `database`.
fn only(database: &Value) -> Value {
    json!({ "items": [database], "nextCursor": null, "watchCursor": null })
}

/// The Databases screen of a project that has only `database`.
async fn on_database(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    database: Value,
) -> (AnyWindowHandle, Entity<Shell>) {
    on_databases(cx, fixture, |fixture| {
        fixture.answer_projects();
        answer_reload(fixture, only(&database));
        answer_volumes(fixture, &[]);
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, common::services()));
    })
    .await
}

#[gpui_kit::test]
async fn a_database_is_stopped_and_started_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut running = common::served_orders("running", "running", Some(SERVICE));
    running["status"]["address"] = json!("orders-db.cvl");
    let (window, shell) = on_database(cx, &fixture, running).await;
    let tree = spoken(cx, window);
    let shown = "orders, PostgreSQL 18.7, Running at orders-db.cvl, Connected to Example API";
    assert!(tree.contains(shown), "{tree}");
    assert!(!tree.contains("Start orders"), "{tree}");

    let run = format!("run-{ORDERS}");
    common::row_action(cx, window, &format!("database-{ORDERS}"), &run);
    let stop = dialog(cx, &shell);
    cx.update(|cx| assert_eq!(stop.read(cx).note(), ["orders"]));
    assert!(spoken(cx, window).contains(words::STOP_INTRO));
    // Opening the dialog changes nothing, and a refusal keeps it open.
    assert_eq!(count(&fixture, "setDatabaseRunning"), 0);
    fixture.api.reply(
        "setDatabaseRunning",
        FakeResponse::problem(403, "permission_denied"),
    );
    click(cx, window, "submit");
    assert_eq!(stage(cx, &stop), refused(ErrorCode::PermissionDenied));

    let mut stopping = common::served_orders("stopped", "stopping", Some(SERVICE));
    stopping["version"] = json!(5);
    fixture.api.reply(
        "setDatabaseRunning",
        FakeResponse::new(200, stopping.clone()),
    );
    answer_reload(&fixture, only(&stopping));
    click(cx, window, "submit");
    let sent = last(&fixture, "setDatabaseRunning");
    let path = format!("/databases/{ORDERS}/running");
    assert!(sent.path.ends_with(&path), "{}", sent.path);
    assert_eq!(sent.body, json!({ "running": false }));
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(tree.contains("PostgreSQL 18.7, Stopping,"), "{tree}");
    assert!(!tree.contains("Stop orders"), "{tree}");

    // One that still stops can be started again, on its new version.
    let mut starting = common::served_orders("running", "starting", Some(SERVICE));
    starting["version"] = json!(6);
    fixture.api.reply(
        "setDatabaseRunning",
        FakeResponse::new(200, starting.clone()),
    );
    answer_reload(&fixture, only(&starting));
    common::row_action(cx, window, &format!("database-{ORDERS}"), &run);
    assert!(spoken(cx, window).contains(words::START_INTRO));
    click(cx, window, "submit");
    let sent = last(&fixture, "setDatabaseRunning");
    assert_eq!(sent.body, json!({ "running": true }));
    assert_eq!(sent.expected_version, Some(5));
    assert!(spoken(cx, window).contains("PostgreSQL 18.7, Starting,"));
}

/// Only PostgreSQL has a server, so only it can be started.
#[gpui_kit::test]
async fn a_database_from_before_servers_is_started_for_the_first_time(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_databases(cx, &fixture, Fixture::answer_databases).await;
    common::open_row_menu(cx, window, &format!("database-{ORDERS}"));
    let tree = spoken(cx, window);
    assert!(tree.contains("Start orders"), "{tree}");
    common::press(cx, window, &["escape"]);
    common::open_row_menu(cx, window, &format!("database-{CACHE}"));
    assert!(!spoken(cx, window).contains("Start cache"));
    common::press(cx, window, &["escape"]);

    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("run-{ORDERS}"),
    );
    let tree = spoken(cx, window);
    assert!(tree.contains(words::START_FIRST), "{tree}");
    assert!(tree.contains("It takes 10 GB of disk space."), "{tree}");
    let starting = common::served_orders("running", "starting", Some(SERVICE));
    fixture.api.reply(
        "setDatabaseRunning",
        FakeResponse::new(200, starting.clone()),
    );
    answer_reload(&fixture, only(&starting));
    click(cx, window, "submit");
    let sent = last(&fixture, "setDatabaseRunning");
    assert_eq!(sent.body, json!({ "running": true }));
    assert_eq!(sent.expected_version, Some(4));
    assert!(spoken(cx, window).contains("PostgreSQL 18.7, Starting,"));
}

#[gpui_kit::test]
async fn a_database_is_deleted_only_after_its_name_is_typed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let running = common::served_orders("running", "running", Some(SERVICE));
    let (window, shell) = on_database(cx, &fixture, running).await;
    common::row_action(
        cx,
        window,
        &format!("database-{ORDERS}"),
        &format!("delete-{ORDERS}"),
    );
    let delete = dialog(cx, &shell);
    cx.update(|cx| {
        assert!(delete.read(cx).is_destructive());
        assert_eq!(
            delete.read(cx).note(),
            [
                "orders".to_owned(),
                format!("Lost. {}", words::DELETE_INTRO),
                format!("Kept. {}", words::DELETE_KEPT)
            ]
        );
    });
    assert!(spoken(cx, window).contains(words::DELETE_INTRO));
    // Nothing is sent without the name, or with another one.
    let name = cx.update(|cx| delete.read(cx).fields()[0].clone());
    for typed in ["", "order", "Orders", "orders-2"] {
        retype(cx, window, &name, typed);
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &delete),
            Stage::Editing(Some(errors::REMOVAL_NAME_DIFFERS)),
            "{typed}"
        );
    }
    assert_eq!(count(&fixture, "deleteDatabase"), 0);

    // While a service uses it, the refusal says what to do first.
    retype(cx, window, &name, " orders ");
    fixture.api.reply(
        "deleteDatabase",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &delete),
        Stage::Editing(Some(errors::DATABASE_CONNECTED))
    );

    let mut deleting = common::served_orders("deleting", "deleting", None);
    deleting["version"] = json!(5);
    fixture
        .api
        .reply("deleteDatabase", FakeResponse::new(200, deleting.clone()));
    answer_reload(&fixture, only(&deleting));
    click(cx, window, "submit");
    let sent = last(&fixture, "deleteDatabase");
    let path = format!("/databases/{ORDERS}");
    assert!(sent.path.ends_with(&path), "{}", sent.path);
    assert_eq!(sent.expected_version, Some(4));
    assert!(!dialog_open(cx, window));
    // It stays listed until its data is gone, with nothing left to change.
    let tree = spoken(cx, window);
    assert!(tree.contains("PostgreSQL 18.7, Being deleted,"), "{tree}");
    for button in [
        "Connect orders",
        "Start orders",
        "Stop orders",
        "Delete orders",
    ] {
        assert!(!tree.contains(button), "offers {button}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_database_warns_that_its_disk_is_nearly_full(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut running = common::served_orders("running", "running", Some(SERVICE));
    running["status"]["disk"] =
        json!({ "usedBytes": 19_u64 << 30, "availableBytes": 1_u64 << 30, "nearlyFull": true });
    let (window, shell) = on_database(cx, &fixture, running).await;
    let tree = spoken(cx, window);
    let shown = "Connected to Example API, 19 GB of disk used, 1 GB free. ";
    for expected in [shown, words::DISK_NEARLY_FULL] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    click(cx, window, format!("database-{ORDERS}"));
    let expected = Route::Database(
        LAB.parse().unwrap(),
        PROJECT.parse().unwrap(),
        ORDERS.parse().unwrap(),
    );
    assert_eq!(cx.update(|cx| shell.read(cx).route()), expected);
    let details = spoken(cx, window);
    assert!(details.contains(words::NEARLY_FULL), "{details}");
    assert_eq!(common::screen_title(cx, window), "orders");
    assert!(!details.contains(r#""label": "Databases""#), "{details}");
}

#[gpui_kit::test]
async fn a_full_disk_does_not_hide_why_a_database_cannot_be_used(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut database = common::served_orders("stopped", "stopped", Some(SERVICE));
    database["status"]["disk"] = json!({
        "usedBytes": 19_u64 << 30, "availableBytes": 1_u64 << 30, "nearlyFull": true
    });
    let (window, _) = on_database(cx, &fixture, database.clone()).await;
    let check = |cx: &mut TestAppContext, state| {
        let tree = spoken(cx, window);
        assert!(tree.contains(state), "{tree}");
        assert!(!tree.contains(words::DISK_NEARLY_FULL), "{tree}");
        assert!(tree.contains("1 GB free"), "{tree}");
    };
    check(cx, "Stopped");
    for (state, phase, label) in [
        ("running", "not_ready", "Not ready"),
        ("deleting", "deleting", "Being deleted"),
    ] {
        database["runtime"]["state"] = json!(state);
        database["status"]["phase"] = json!(phase);
        answer_reload(&fixture, only(&database));
        answer_volumes(&fixture, &[]);
        fixture
            .api
            .reply("listServices", FakeResponse::new(200, common::services()));
        click(cx, window, "refresh-databases");
        check(cx, label);
    }
}

#[cfg(feature = "daemon-integration")]
#[path = "databases/installed.rs"]
mod installed;
