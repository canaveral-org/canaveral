//! The dashboard with the apps that projects show to their members, against a
//! fake API with made-up data.

mod common;

use std::{
    io::{ErrorKind, Read as _, Write as _},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use canaveral_console::{
    api::{self, LocalPortState, LocalPorts, Session},
    bridge,
    model::{errors, route::Route, session::Session as State, text, text::apps as words},
    screens::change_dialog::{ChangeDialog, Stage},
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    BOARD, Fixture, LAB, PROJECT, SERVICE, STOCK, api_service, app, click, contract, dialog_open,
    known, member, member_organisations, no_apps, operations, other_apps, press, private_apps,
    routes, said_aloud, settle, shown_apps, spoken, type_into, visit, walk::Tree,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, TestAppContext, test::TestWindowExt as _,
};
use serde_json::{Value, json};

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
            canaveral_console::init(connection, cx).unwrap();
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
            "Open: Board games",
        ],
    );

    // Neither a key nor a link gets there, and nothing is behind Back.
    press(
        cx,
        window,
        &[
            "secondary-1",
            "secondary-2",
            "secondary-3",
            "secondary-4",
            "secondary-[",
        ],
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
    // The tiles stay on screen while they are read again.
    let organisations = fixture.api.reply_later("listOrganisations");
    fixture.answer_projects();
    for apps in [shown_apps(false), no_apps(&[])] {
        fixture.api.reply("listShownApps", ok(apps));
    }
    hold(cx, &fixture, "listOrganisations", |cx| {
        press_button(cx, window, format!("favourite-{BOARD}"));
    });
    expect(&spoken(cx, window), &["Board games"]);
    organisations.send(ok(member_organisations()));
    settle(cx);
    let sent = request(&fixture, "setAppFavourite");
    assert_eq!(sent.body, json!({ "favourite": true }));
    // The dashboard is read again.
    let reads = operations(&fixture);
    let reads = reads.iter().filter(|sent| *sent == "listShownApps");
    assert_eq!(reads.count(), 4);
}

fn private_connection(cx: &mut TestAppContext) -> Option<LocalPortState> {
    cx.update(|cx| {
        LocalPorts::global(cx)
            .read(cx)
            .state((id(LAB), id(PROJECT), id(BOARD)), "web")
            .cloned()
    })
}

fn opened_address(cx: &mut TestAppContext) -> SocketAddr {
    let Some(LocalPortState::Open {
        address,
        waiting: None,
    }) = private_connection(cx)
    else {
        panic!("no connection for the app");
    };
    assert!(address.ip().is_loopback());
    assert_eq!(cx.opened_url(), Some(format!("http://{address}")));
    address
}

fn wait_for_private_connection(
    cx: &mut TestAppContext,
    changed: impl Fn(&LocalPortState) -> bool,
) -> LocalPortState {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if let Some(state) = private_connection(cx).filter(&changed) {
            return state;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("still {:?}", private_connection(cx));
}

fn assert_listener_closed(cx: &mut TestAppContext, address: SocketAddr) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if TcpStream::connect(address)
            .is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{address} is still listening");
}

fn tab_to(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    for _ in 0..30 {
        press(cx, window, &["tab"]);
        if let Some(node) = Tree::read(cx, window)
            .focused()
            .filter(|node| node.name == name)
        {
            assert!(matches!(node.role.as_str(), "Button" | "DefaultButton"));
            return;
        }
    }
    panic!("Tab did not reach {name}");
}

#[gpui_kit::test]
async fn a_private_app_connects_retries_reuses_and_closes_by_keyboard(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let failed = fixture.api.reply_later("connectService");
    tab_to(cx, window, "Open: Board games");
    hold(cx, &fixture, "connectService", |cx| {
        cx.update_window(window, |_, window, cx| window.press("enter", cx))
            .unwrap();
    });
    press_button(cx, window, format!("open-{BOARD}"));
    cx.run_until_parked();
    assert_eq!(
        operations(&fixture)
            .iter()
            .filter(|operation| *operation == "connectService")
            .count(),
        1,
    );
    let requests = fixture.api.requests();
    let bind = requests
        .iter()
        .position(|request| request.operation == "bindClientDevice")
        .unwrap();
    let connect = requests
        .iter()
        .position(|request| request.operation == "connectService")
        .unwrap();
    assert!(bind < connect);
    assert_eq!(requests[bind].body["newRegistration"], true);
    assert!(requests[bind].body.get("token").is_none());
    assert!(requests[connect].has_client_device);
    expect(&spoken(cx, window), &[words::CONNECTING]);
    assert!(
        said_aloud(cx, window)
            .iter()
            .any(|said| said.contains(words::CONNECTING))
    );
    assert!(cx.opened_url().is_none());
    failed.send(FakeResponse::problem(503, "client_no_healthy_copy"));
    settle(cx);
    let failed = spoken(cx, window);
    expect(
        &failed,
        &[
            "The Console could not connect just now.",
            "Try again: Board games",
        ],
    );
    lacks(&failed, &["client_no_healthy_copy", "tunnel"]);
    assert!(cx.opened_url().is_none());
    assert!(
        said_aloud(cx, window)
            .iter()
            .any(|said| said.contains("could not connect"))
    );

    let mut updating = private_apps();
    updating["items"][0]["state"] = json!("updating");
    fixture.answer_apps([updating, no_apps(&[])]);
    read_again(cx);
    let said = spoken(cx, window);
    expect(&said, &["Being updated."]);
    lacks(&said, &["Try again", "could not connect"]);
    fixture.answer_apps([private_apps(), no_apps(&[])]);
    read_again(cx);
    let said = spoken(cx, window);
    expect(&said, &["Open: Board games"]);
    lacks(&said, &["Try again", "could not connect"]);
    assert!(
        !said_aloud(cx, window)
            .iter()
            .any(|said| said.contains("could not connect"))
    );

    let accepted = fixture.api.accept_service_connection();
    accepted.open();
    tab_to(cx, window, "Open: Board games");
    press(cx, window, &["enter"]);
    let address = opened_address(cx);
    assert!(
        said_aloud(cx, window)
            .iter()
            .any(|said| said.contains(words::CONNECTED))
    );
    let requests = fixture.api.requests();
    let connections: Vec<_> = requests
        .iter()
        .filter(|request| request.operation == "connectService")
        .collect();
    assert_eq!(connections.len(), 2);
    assert!(connections.iter().all(|request| {
        request
            .path
            .contains(&format!("/{BOARD}/ports/web/connect"))
    }));

    click(cx, window, format!("open-{BOARD}"));
    assert_eq!(opened_address(cx), address);
    assert_eq!(fixture.api.requests().len(), requests.len());
    tab_to(cx, window, "Close connection: Board games");
    press(cx, window, &["enter"]);
    assert!(private_connection(cx).is_none());
    assert_listener_closed(cx, address);
    assert!(
        said_aloud(cx, window)
            .iter()
            .any(|said| said.contains(words::DISCONNECTED))
    );
}

#[gpui_kit::test]
async fn closing_or_hiding_a_private_app_cancels_the_connection_in_progress(
    cx: &mut TestAppContext,
) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    for hide in [false, true] {
        let probe = fixture.api.accept_service_connection();
        hold(cx, &fixture, "connectService", |cx| {
            press_button(cx, window, format!("open-{BOARD}"));
        });
        assert_eq!(private_connection(cx), Some(LocalPortState::Opening));
        if hide {
            fixture.answer_apps([no_apps(&[]), no_apps(&[])]);
            read_again(cx);
            let said = spoken(cx, window);
            lacks(
                &said,
                &["Open: Board games", "Close connection: Board games"],
            );
            expect(&said, &["Board games. Connection closed."]);
        } else {
            click(cx, window, format!("close-connection-{BOARD}"));
            expect(&spoken(cx, window), &["Open: Board games"]);
        }
        assert!(private_connection(cx).is_none());
        probe.open();
        settle(cx);
        assert!(cx.opened_url().is_none());
    }
}

#[gpui_kit::test]
async fn signing_out_cancels_a_private_app_connection_in_progress(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let probe = fixture.api.accept_service_connection();
    hold(cx, &fixture, "connectService", |cx| {
        press_button(cx, window, format!("open-{BOARD}"));
    });
    assert_eq!(private_connection(cx), Some(LocalPortState::Opening));
    let sign_out = fixture.api.reply_later("signOut");
    hold(cx, &fixture, "signOut", |cx| {
        cx.update(|cx| Session::global(cx).update(cx, Session::sign_out));
    });
    assert!(private_connection(cx).is_none());
    probe.open();
    sign_out.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    assert!(cx.opened_url().is_none());
}

#[gpui_kit::test]
async fn a_private_app_keeps_live_connections_when_a_new_one_waits(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let probe = fixture.api.accept_service_connection();
    probe.open();
    click(cx, window, format!("open-{BOARD}"));
    let address = opened_address(cx);
    let mut existing = fixture.api.accept_service_connection();
    existing.open();
    existing.credit(1_000);
    let mut live = TcpStream::connect(address).unwrap();
    live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    live.write_all(b"question").unwrap();
    assert_eq!(existing.receive_binary().await.unwrap(), b"question");

    for (status, code) in [
        (429, "client_connection_limit"),
        (503, "client_no_healthy_copy"),
    ] {
        let why = errors::describe_app_connection(&canaveral_sdk::Error::Api(Box::new(problem(
            status, code,
        ))))
        .what;
        fixture
            .api
            .reply("connectService", FakeResponse::problem(status, code));
        let retry = fixture.api.accept_service_connection();
        let _waiting = TcpStream::connect(address).unwrap();
        let state = wait_for_private_connection(cx, |state| {
            !matches!(state, LocalPortState::Open { waiting: None, .. })
        });
        existing.send_binary(b"answer".to_vec());
        let mut answer = [0; 6];
        live.read_exact(&mut answer)
            .expect("the existing connection still carries data");
        assert_eq!(&answer, b"answer");
        assert!(
            matches!(state, LocalPortState::Open { address: same, waiting: Some(_) } if same == address)
        );
        let said = spoken(cx, window);
        expect(
            &said,
            &[&why, "Open: Board games", "Close connection: Board games"],
        );
        assert_eq!(
            said_aloud(cx, window)
                .iter()
                .filter(|said| said.contains(why.as_ref()))
                .count(),
            1
        );

        cx.update(|cx| cx.open_url("https://example.test/"));
        click(cx, window, format!("open-{BOARD}"));
        assert_eq!(cx.opened_url(), Some(format!("http://{address}")));
        assert!(
            matches!(private_connection(cx), Some(LocalPortState::Open { address: same, waiting: Some(_) }) if same == address)
        );
        retry.open();
        wait_for_private_connection(cx, |state| {
            matches!(state, LocalPortState::Open { waiting: None, .. })
        });
    }
    click(cx, window, format!("close-connection-{BOARD}"));
    assert_listener_closed(cx, address);
}

#[gpui_kit::test]
async fn a_private_app_that_is_updating_says_when_its_connection_ends(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let probe = fixture.api.accept_service_connection();
    probe.open();
    click(cx, window, format!("open-{BOARD}"));
    let address = opened_address(cx);
    let mut updating = private_apps();
    updating["items"][0]["state"] = json!("updating");
    fixture.answer_apps([updating.clone(), no_apps(&[])]);
    read_again(cx);
    expect(
        &spoken(cx, window),
        &[words::CONNECTED, "Close connection: Board games"],
    );

    fixture
        .api
        .reply("connectService", FakeResponse::problem(404, "not_found"));
    // The listener may reset the connection before this returns.
    let _refused = TcpStream::connect(address);
    wait_for_private_connection(cx, |state| matches!(state, LocalPortState::Closed(_)));
    let said = spoken(cx, window);
    expect(&said, &["Board games. Connection closed."]);
    lacks(
        &said,
        &[
            words::CONNECTED,
            "Open: Board games",
            "Try again: Board games",
            "Close connection: Board games",
        ],
    );
    let aloud = said_aloud(cx, window);
    let about = aloud.iter().filter(|said| said.contains("Board games"));
    assert_eq!(
        about.collect::<Vec<_>>(),
        ["Board games. Connection closed."]
    );
    assert_listener_closed(cx, address);

    fixture.answer_apps([updating, no_apps(&[])]);
    read_again(cx);
    assert!(private_connection(cx).is_none());
    lacks(&spoken(cx, window), &[words::DISCONNECTED]);
}

#[gpui_kit::test]
async fn private_app_listeners_close_when_the_tile_or_project_goes(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    for hidden in [true, false] {
        let accepted = fixture.api.accept_service_connection();
        accepted.open();
        click(cx, window, format!("open-{BOARD}"));
        let address = opened_address(cx);

        if hidden {
            fixture.answer_apps([no_apps(&[]), no_apps(&[])]);
        } else {
            fixture
                .api
                .reply("listOrganisations", ok(member_organisations()));
            fixture.answer_projects();
            fixture
                .api
                .reply("listShownApps", FakeResponse::problem(403, "forbidden"));
            fixture.api.reply("listShownApps", ok(no_apps(&[])));
        }
        read_again(cx);
        assert!(private_connection(cx).is_none());
        assert_listener_closed(cx, address);
        lacks(
            &spoken(cx, window),
            &["Open: Board games", "Close connection: Board games"],
        );
        if hidden {
            fixture.answer_apps([private_apps(), no_apps(&[])]);
            read_again(cx);
        }
    }
}

#[gpui_kit::test]
async fn a_private_app_connection_ends_when_the_console_quits(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let accepted = fixture.api.accept_service_connection();
    accepted.open();
    click(cx, window, format!("open-{BOARD}"));
    let address = opened_address(cx);
    cx.quit();
    assert!(private_connection(cx).is_none());
    assert_listener_closed(cx, address);
}

#[gpui_kit::test]
async fn a_private_app_connection_ends_at_sign_out_and_account_switch(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_member(cx, [private_apps(), no_apps(&[])]).await;
    let accepted = fixture.api.accept_service_connection();
    accepted.open();
    click(cx, window, format!("open-{BOARD}"));
    let address = opened_address(cx);

    let sign_out = fixture.api.reply_later("signOut");
    hold(cx, &fixture, "signOut", |cx| {
        cx.update(|cx| Session::global(cx).update(cx, Session::sign_out));
    });
    assert!(private_connection(cx).is_none());
    assert_listener_closed(cx, address);
    sign_out.send(FakeResponse::new(204, Value::Null));
    settle(cx);

    fixture.save_session_for(fixture.api.client().origin());
    fixture.answer_member([private_apps(), no_apps(&[])]);
    session(cx, Session::connect);
    let accepted = fixture.api.accept_service_connection();
    accepted.open();
    click(cx, window, format!("open-{BOARD}"));
    let address = opened_address(cx);

    fixture.save_session_for(fixture.api.client().origin());
    let who = fixture.api.reply_later("getMe");
    fixture.answer_apps([private_apps(), no_apps(&[])]);
    hold(cx, &fixture, "getMe", |cx| {
        cx.update(|cx| Session::global(cx).update(cx, Session::connect));
    });
    assert!(private_connection(cx).is_none());
    assert_listener_closed(cx, address);
    who.send(ok(someone_else()));
    settle(cx);
    assert!(private_connection(cx).is_none());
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

/// What Home reads for Ben Example: everything that runs, and the projects.
fn answer_home(fixture: &Fixture) {
    // How often the screens ask is not what these tests are about.
    fixture
        .api
        .reply_by("listOrganisations", |_| ok(member_organisations()));
    for _ in 0..2 {
        fixture.answer_projects();
        fixture.answer_empty_projects();
    }
}

/// Ben Example as an admin of Example Website and a member of Example Docs,
/// where they start.
async fn as_project_admin(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_member([shown_apps(true), other_apps()]);
    answer_home(&fixture);
    let (window, shell) = launch(cx, &fixture).await;
    assert_eq!(route(cx, &shell), Route::Projects);
    (fixture, window, shell)
}

/// Reads the apps of every project again.
fn read_again(cx: &mut TestAppContext) {
    let live = cx.update(api::shown_apps);
    cx.update(|cx| live.update(cx, |live, cx| live.reload(cx)));
    settle(cx);
}

/// Does `act`, and waits until only the answer of `operation` is missing, which
/// the test holds back.
fn hold(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    operation: &str,
    act: impl FnOnce(&mut TestAppContext),
) {
    let asked = || {
        let sent = operations(fixture);
        sent.iter().filter(|sent| *sent == operation).count()
    };
    let before = asked();
    act(cx);
    for _ in 0..5_000 {
        cx.run_until_parked();
        if asked() > before && cx.update(|cx| bridge::pending(cx)) == 1 {
            cx.run_until_parked();
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{operation} was not asked for");
}

/// Presses a button without waiting for what it sends.
fn press_button(cx: &mut TestAppContext, window: AnyWindowHandle, id: String) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
}

fn session(cx: &mut TestAppContext, change: fn(&mut Session, &mut Context<Session>)) {
    cx.update(|cx| Session::global(cx).update(cx, change));
    settle(cx);
}

/// Someone else, who is only a member, signs in after Ben Example.
fn someone_else() -> Value {
    let mut other = member();
    let id = "a1000000-0000-4000-8000-0000000000ee";
    other["account"]["id"] = json!(id);
    other["memberships"][0]["accountId"] = json!(id);
    other
}

#[gpui_kit::test]
async fn a_lost_connection_moves_nobody(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_project_admin(cx).await;
    let services = |fixture: &Fixture| {
        let refused = FakeResponse::problem(403, "forbidden");
        fixture.api.reply("listServices", refused);
    };
    services(&fixture);
    visit(cx, window, &shell, Route::Services);

    fixture.api.disconnect("getMe");
    session(cx, |session, cx| session.refresh_me(cx));
    assert!(matches!(common::state(cx), State::ConnectionLost(_)));
    assert_eq!(route(cx, &shell), Route::Services);
    expect(&spoken(cx, window), &["\"Projects\"", "\"Storage\""]);

    // It comes back, and later another program changes the profiles. Until the
    // projects answer, nothing says what this person may do.
    for change in [Session::retry_connection, Session::connect] {
        services(&fixture);
        fixture.api.reply("getMe", ok(member()));
        fixture
            .api
            .reply("listOrganisations", ok(member_organisations()));
        fixture.answer_projects();
        answer_home(&fixture);
        let role = fixture.api.reply_later("listShownApps");
        fixture.api.reply("listShownApps", ok(other_apps()));
        hold(cx, &fixture, "listShownApps", |cx| {
            cx.update(|cx| Session::global(cx).update(cx, change));
        });
        assert_eq!(route(cx, &shell), Route::Services);
        expect(&spoken(cx, window), &["\"Projects\"", "\"Storage\""]);
        role.send(ok(shown_apps(true)));
        settle(cx);
        assert_eq!(route(cx, &shell), Route::Services);
        expect(&spoken(cx, window), &["\"Projects\"", "\"Storage\""]);
    }
    answer_home(&fixture);
    click(cx, window, "back");
    assert_eq!(route(cx, &shell), Route::Projects);
}

#[gpui_kit::test]
async fn a_role_that_ends_leaves_nothing_behind_back(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_project_admin(cx).await;
    click(cx, window, "Apps");
    click(cx, window, "view-as-member");
    expect(&spoken(cx, window), &[words::AS_MEMBER_NOTE]);

    fixture.answer_apps([shown_apps(false), other_apps()]);
    read_again(cx);
    let tree = spoken(cx, window);
    lacks(
        &tree,
        &["\"Projects\"", words::AS_MEMBER_NOTE, words::AS_ADMIN],
    );
    press(cx, window, &["secondary-["]);
    assert_eq!(route(cx, &shell), Route::Dashboard);

    // An admin again, with their own view.
    fixture.answer_apps([shown_apps(true), other_apps()]);
    read_again(cx);
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[words::AS_MEMBER, &words::on(words::CHANGE, "Stock")],
    );
    lacks(&tree, &[words::AS_MEMBER_NOTE]);
}

#[gpui_kit::test]
async fn the_next_person_gets_nothing_of_the_last_one(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_project_admin(cx).await;
    click(cx, window, "Apps");
    click(cx, window, "view-as-member");
    let expired = FakeResponse::problem(401, "unauthenticated");
    fixture.api.reply("getMe", expired);
    session(cx, |session, cx| session.refresh_me(cx));
    assert_eq!(common::state(cx), State::Expired);

    fixture.api.reply("getMe", ok(someone_else()));
    fixture.answer_apps([shown_apps(true), other_apps()]);
    // The list of projects is still there, and reads for them too.
    answer_home(&fixture);
    session(cx, Session::connect);
    // They manage a project too, and look at it as themselves.
    let tree = spoken(cx, window);
    expect(&tree, &[&words::on(words::CHANGE, "Stock")]);
    lacks(&tree, &[words::AS_MEMBER_NOTE]);

    fixture
        .api
        .reply("getMe", FakeResponse::problem(401, "unauthenticated"));
    session(cx, |session, cx| session.refresh_me(cx));
    fixture.api.reply("getMe", ok(member()));
    fixture.answer_apps([shown_apps(false), other_apps()]);
    answer_home(&fixture);
    session(cx, Session::connect);
    press(cx, window, &["secondary-["]);
    assert_eq!(route(cx, &shell), Route::Dashboard);
}

/// Nothing says yet what the next person may do, and the installation is busy.
#[gpui_kit::test]
async fn the_next_person_does_not_start_where_the_last_one_was(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_project_admin(cx).await;
    let refused = || FakeResponse::problem(403, "forbidden");
    fixture.api.reply("listServices", refused());
    visit(cx, window, &shell, Route::Services);
    let expired = FakeResponse::problem(401, "unauthenticated");
    fixture.api.reply("getMe", expired);
    session(cx, |session, cx| session.refresh_me(cx));
    assert_eq!(route(cx, &shell), Route::Services);

    fixture.api.reply("getMe", ok(someone_else()));
    for _ in 0..3 {
        let busy = FakeResponse::problem(503, "unavailable");
        fixture.api.reply("listOrganisations", busy);
        // The screens that the last person opened read for this one too.
        fixture.answer_projects();
        fixture.api.reply("listServices", refused());
    }
    fixture.answer_empty_projects();
    session(cx, Session::connect);
    assert_eq!(route(cx, &shell), Route::Dashboard);
    press(cx, window, &["secondary-["]);
    assert_eq!(route(cx, &shell), Route::Dashboard);
}

#[gpui_kit::test]
async fn a_member_whose_only_project_goes_stays_a_member(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_member(cx, [shown_apps(false), other_apps()]).await;
    // It is still in the list, and gone when its apps are read.
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    fixture.answer_projects();
    for _ in 0..2 {
        let gone = FakeResponse::problem(404, "not_found");
        fixture.api.reply("listShownApps", gone);
    }
    fixture.api.reply("getOpenApi", ok(contract(known(""))));
    read_again(cx);
    lacks(&spoken(cx, window), &["\"Projects\"", "\"Storage\""]);
    assert_eq!(route(cx, &shell), Route::Dashboard);

    // The same when the organisation is gone, which leaves nothing to show.
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    let gone = FakeResponse::problem(404, "not_found");
    fixture.api.reply("listProjects", gone);
    read_again(cx);
    let tree = spoken(cx, window);
    expect(&tree, &[words::NO_PROJECT]);
    lacks(&tree, &["\"Projects\"", "\"Storage\""]);
}

/// The installation is busy just when an admin of a project signs in.
#[gpui_kit::test]
async fn a_first_read_that_fails_leads_on_once_it_works(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("getMe", ok(member()));
    let busy = FakeResponse::problem(503, "unavailable");
    fixture.api.reply("listOrganisations", busy);
    let (window, shell) = launch(cx, &fixture).await;
    assert_eq!(route(cx, &shell), Route::Dashboard);
    expect(&spoken(cx, window), &[text::TRY_AGAIN]);

    fixture.answer_apps([shown_apps(true), other_apps()]);
    answer_home(&fixture);
    click(cx, window, "reload");
    assert_eq!(route(cx, &shell), Route::Projects);
}

/// It cannot say who only uses apps, so nobody loses a screen that they had.
#[gpui_kit::test]
async fn a_cluster_from_before_the_dashboard_keeps_every_screen(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("getMe", ok(member()));
    fixture
        .api
        .reply("listOrganisations", ok(member_organisations()));
    fixture.answer_projects();
    for _ in 0..2 {
        let unknown = FakeResponse::problem(404, "not_found");
        fixture.api.reply("listShownApps", unknown);
    }
    fixture
        .api
        .reply("getOpenApi", ok(contract(known("listShownApps"))));
    answer_home(&fixture);
    let (window, shell) = launch(cx, &fixture).await;
    assert_eq!(route(cx, &shell), Route::Projects);
    expect(&spoken(cx, window), &["\"Projects\"", "\"Storage\""]);
    assert!(cx.update(|cx| {
        Session::global(cx)
            .read(cx)
            .compatibility()
            .unwrap()
            .older()
    }));

    for _ in 0..5 {
        fixture.answer_member([private_apps(), no_apps(&[])]);
        answer_home(&fixture);
    }
    fixture.api.reply("getOpenApi", ok(contract(known(""))));
    cx.executor().advance_clock(Duration::from_secs(60));
    settle(cx);
    assert!(cx.update(|cx| Session::global(cx).read(cx).compatibility().is_none()));
    assert_eq!(route(cx, &shell), Route::Dashboard);
    expect(&spoken(cx, window), &["Open: Board games"]);
}

/// Answers what the dialog of a tile reads, after the service.
fn answer_targets(fixture: &Fixture) {
    fixture.api.reply("listRoutes", ok(routes()));
    fixture.api.reply("listShownApps", ok(shown_apps(true)));
}

/// The canvas of one project can stay behind the screen of another.
#[gpui_kit::test]
async fn a_change_is_read_again_in_every_project_that_is_kept(cx: &mut TestAppContext) {
    const DOCS: &str = "9b000000-0000-4000-8000-000000000002";
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_home();
    launch(cx, &fixture).await;
    let read = |cx: &mut TestAppContext, project: &str| {
        fixture.api.reply("listShownApps", ok(shown_apps(true)));
        let live = cx.update(|cx| api::project_apps(id(LAB), id(project), cx));
        settle(cx);
        live
    };
    let _kept = [read(cx, PROJECT), read(cx, DOCS)];
    let sent = || {
        let sent = operations(&fixture).into_iter();
        sent.filter(|sent| sent == "listShownApps").count()
    };
    let before = sent();
    for _ in 0..2 {
        fixture.api.reply("listShownApps", ok(shown_apps(false)));
    }
    let done = FakeResponse::new(204, Value::Null);
    fixture.api.reply("clearAppReport", done);
    let place = (id(LAB), id(PROJECT), id(STOCK));
    cx.update(|cx| api::clear_app_report(place, cx)).unwrap();
    settle(cx);
    assert_eq!(sent() - before, 2);
}

#[gpui_kit::test]
async fn a_tile_that_cannot_be_changed_now_says_so(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_project_admin(cx).await;
    click(cx, window, "Apps");
    let change = format!("change-{SERVICE}");
    let failure = FakeResponse::problem(503, "unavailable");
    fixture.api.reply("getService", failure);
    answer_targets(&fixture);
    click(cx, window, change.clone());
    let wording = errors::describe_services(&canaveral_sdk::Error::Api(Box::new(problem(
        503,
        "unavailable",
    ))));
    expect(&spoken(cx, window), &[&wording.what]);
    assert!(!dialog_open(cx, window));
    // Nobody waits for it any more, so only the button opens it.
    fixture.api.reply("getService", ok(api_service()));
    click(cx, window, change);
    assert!(dialog_open(cx, window));
    lacks(&spoken(cx, window), &[&wording.what]);
}

/// The service is read again after a while, which must not bring up a dialog.
#[gpui_kit::test]
async fn a_dialog_that_failed_to_open_does_not_come_up_later(cx: &mut TestAppContext) {
    let failure = FakeResponse::problem(503, "unavailable");
    let (fixture, window, _) = on_service(cx, failure).await;
    click(cx, window, "show-app");
    let problem = canaveral_sdk::Error::Api(Box::new(problem(503, "unavailable")));
    let wording = errors::describe_services(&problem);
    expect(&spoken(cx, window), &[&wording.what]);

    for _ in 0..5 {
        fixture.answer_me();
        fixture.answer_home();
        fixture.api.reply("getService", ok(api_service()));
        answer_service_panel(&fixture);
        fixture.api.reply("listRoutes", ok(routes()));
        // Home can be the one that gets this route, and asks for its address.
        fixture.api.reply("getHostname", ok(common::hostname()));
        fixture.api.reply("getServiceMetrics", ok(common::no_use()));
        fixture
            .api
            .reply("listServices", ok(common::service_resources()));
        fixture.api.reply("listShownApps", ok(nothing_shown()));
        fixture.answer_secrets();
    }
    cx.executor().advance_clock(Duration::from_secs(16));
    settle(cx);
    assert!(!dialog_open(cx, window));
    click(cx, window, "show-app");
    assert!(dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_dialog_that_still_waits_does_not_open_on_another_screen(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_project_admin(cx).await;
    click(cx, window, "Apps");
    let answer = fixture.api.reply_later("getService");
    answer_targets(&fixture);
    hold(cx, &fixture, "getService", |cx| {
        press_button(cx, window, format!("change-{SERVICE}"));
    });
    expect(&spoken(cx, window), &[words::READING_TARGETS]);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Connection, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    answer.send(ok(api_service()));
    settle(cx);
    assert!(!dialog_open(cx, window));
    visit(cx, window, &shell, Route::Dashboard);
    assert!(!dialog_open(cx, window));
    lacks(&spoken(cx, window), &[words::READING_TARGETS]);
}

#[gpui_kit::test]
async fn an_admin_can_expand_the_projects_that_have_no_apps(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut empty = no_apps(&[]);
    empty["manages"] = json!(true);
    fixture.answer_member([shown_apps(true), empty]);
    answer_home(&fixture);
    let (window, _) = launch(cx, &fixture).await;
    click(cx, window, "Apps");
    let group = "1 project shows no app to its members yet";
    let explains = "Members of this project see no app yet.";
    let tree = spoken(cx, window);
    expect(&tree, &[group, "Stock"]);
    lacks(&tree, &[explains]);

    let tree = common::walk::Tree::read(cx, window);
    let disclosure = tree.nodes.iter().find(|node| node.name == group).unwrap();
    assert_eq!(disclosure.expanded, Some(false));
    assert!(common::walk::go_to(cx, window, disclosure));
    common::press(cx, window, &["enter"]);
    expect(&spoken(cx, window), &[explains, "Example Docs"]);

    click(cx, window, "view-as-member");
    lacks(&spoken(cx, window), &[group]);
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
    answer_home(&fixture);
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

fn nothing_shown() -> Value {
    json!({ "items": [], "manages": true, "admins": ["Ada Example"], "clock": 2_000 })
}

fn answer_service_panel(fixture: &Fixture) {
    fixture.answer_empty_history();
    fixture
        .api
        .reply("listProjectMembers", ok(common::project_members()));
}

/// Ada Example at the Members setting of a service that members do not see
/// yet. The dialog about its tile gets `service` when it reads the service.
async fn on_service(
    cx: &mut TestAppContext,
    service: FakeResponse,
) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_organisations();
    for _ in 0..3 {
        fixture.answer_projects();
    }
    let empty = || json!({ "items": [], "nextCursor": null, "watchCursor": "empty" });
    for list in ["listVms", "listVolumes", "listDatabases", "listSecrets"] {
        fixture.api.reply_by(list, move |_| ok(empty()));
    }
    fixture.api.reply_by("listServices", move |request| {
        if request.path.contains(LAB) && request.path.contains(PROJECT) {
            ok(common::service_resources())
        } else {
            ok(empty())
        }
    });
    fixture.api.reply_by("listRoutes", move |request| {
        if request.path.contains(LAB) && request.path.contains(PROJECT) {
            ok(routes())
        } else {
            ok(empty())
        }
    });
    fixture
        .api
        .reply_by("getHostname", |_| ok(common::hostname()));
    fixture
        .api
        .reply_by("getProjectCanvas", |_| ok(json!({ "places": [] })));
    // Home asks where a service without a report has a place. Both the screen
    // and its last exit can stay active while opening the dialog.
    fixture.api.reply_by("getService", |request| {
        if request.query.iter().any(|(name, _)| name == "output") {
            ok(common::api_service_output())
        } else {
            ok(api_service())
        }
    });
    let (window, shell) = launch(cx, &fixture).await;
    answer_service_panel(&fixture);
    for _ in 0..3 {
        fixture.api.reply("getServiceMetrics", ok(common::no_use()));
    }
    fixture.api.reply("listShownApps", ok(nothing_shown()));
    fixture.answer_secrets();
    visit(
        cx,
        window,
        &shell,
        Route::Service(id(LAB), id(PROJECT), id(SERVICE)),
    );
    click(cx, window, "Settings");
    click(
        cx,
        window,
        gpui_kit::ElementId::named_usize("setting-link", 5),
    );
    fixture.api.reply("getService", service);
    (fixture, window, shell)
}

#[gpui_kit::test]
async fn a_tile_whose_address_is_gone_asks_for_another(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_project_admin(cx).await;
    click(cx, window, "Apps");
    fixture.api.reply("getService", ok(api_service()));
    let mut gone = shown_apps(true);
    gone["items"][0]["opens"] = json!({ "kind": "port", "port": "removed" });
    fixture.api.reply("listRoutes", ok(routes()));
    fixture.api.reply("listShownApps", ok(gone));
    click(cx, window, format!("change-{SERVICE}"));
    let tree = spoken(cx, window);
    expect(&tree, &[&errors::NOTHING_CHOSEN.what]);
    lacks(&tree, &[&errors::NOTHING_TO_OPEN.what]);
}

#[gpui_kit::test]
async fn an_admin_shows_a_service_with_a_preview(cx: &mut TestAppContext) {
    let (fixture, window, shell) = on_service(cx, ok(api_service())).await;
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
    assert_eq!(common::focused(cx, window), words::DESCRIPTION);

    // The preview follows what is typed and chosen.
    let fields = cx.update(|cx| dialog.read(cx).fields().to_vec());
    cx.update_window(window, |_, window, cx| fields[0].clear(window, cx))
        .unwrap();
    press(cx, window, &["enter"]);
    assert_eq!(common::focused(cx, window), words::TILE_NAME);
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
    let shown = json!({
        "items": [app(SERVICE, "Lunch list", "works")], "manages": true,
        "admins": ["Ada Example"], "clock": 2_000,
    });
    fixture.api.reply("listShownApps", ok(shown));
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
    fixture.api.reply("listShownApps", ok(nothing_shown()));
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
