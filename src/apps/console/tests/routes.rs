//! The Routes screens, a route's hostname claim and its TCP publication,
//! against a fake API with made-up data.

mod common;

use std::time::Duration;

use canaveral_console::{
    model::{
        errors,
        route::Route,
        text::{permanent as shared, routes as words},
    },
    screens::{change_dialog::ChangeDialog, change_dialog::Stage, route::RouteScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id, ErrorCode};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, DATABASE, LAB,
    LEASED, NODE_ONE, PROJECT, SERVICE, WEB,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::{json, Value};

/// Ada Example, signed in, on the Routes screen, which shows the routes of
/// Example Website.
async fn on_routes(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_routes();
    visit(cx, window, &shell, Route::Routes);
    (window, shell)
}

/// Ada Example on the screen of a route, which reads `route` and then what it
/// publishes: `ingress` answers `operation`.
async fn on_route(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    (id, route): (&str, Value),
    (operation, ingress): (&str, FakeResponse),
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_routes(cx, fixture).await;
    fixture.api.reply("getRoute", FakeResponse::new(200, route));
    fixture.api.reply(operation, ingress);
    click(cx, window, format!("open-{id}"));
    settle(cx);
    (window, shell)
}

async fn on_web(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    hostname: FakeResponse,
) -> (AnyWindowHandle, Entity<Shell>) {
    on_route(cx, fixture, (WEB, common::web()), ("getHostname", hostname)).await
}

#[gpui_kit::test]
async fn a_pending_hostname_is_read_again_after_five_seconds(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let _ = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    let reads = || {
        operations(&fixture)
            .into_iter()
            .filter(|operation| operation == "getHostname")
            .count()
    };
    let before = reads();
    let mut active = common::hostname();
    active["state"] = json!("active");
    active["readyNodes"] = json!([NODE_ONE]);
    active["certificate"]["state"] = json!("ready");
    fixture
        .api
        .reply("getHostname", FakeResponse::new(200, active));
    cx.executor().advance_clock(Duration::from_secs(4));
    settle(cx);
    assert_eq!(reads(), before);
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
    assert_eq!(reads(), before + 1);
    cx.executor().advance_clock(Duration::from_secs(5));
    settle(cx);
    assert_eq!(
        reads(),
        before + 1,
        "an active hostname returns to ordinary polling"
    );
}

async fn on_database(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    publication: Value,
) -> (AnyWindowHandle, Entity<Shell>) {
    on_route(
        cx,
        fixture,
        (DATABASE, common::database()),
        ("getIngressPublication", FakeResponse::new(200, publication)),
    )
    .await
}

/// What a change of a route reads again, once each.
fn answer_reload(fixture: &Fixture, route: Value, (operation, ingress): (&str, FakeResponse)) {
    fixture.api.reply("getRoute", FakeResponse::new(200, route));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    fixture.api.reply(operation, ingress);
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn route_screen(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    route: &str,
) -> Entity<RouteScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .route(id(LAB), id(PROJECT), id(route))
            .expect("the route is on screen")
            .clone()
    })
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>, route: &str) -> Entity<ChangeDialog> {
    let screen = route_screen(cx, shell, route);
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn list_dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    cx.update(|cx| {
        let screen = shell.read(cx).screens().routes().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    })
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn field(
    cx: &mut TestAppContext,
    dialog: &Entity<ChangeDialog>,
    index: usize,
) -> canaveral_console::kit::Field {
    cx.update(|cx| dialog.read(cx).fields()[index].clone())
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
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

#[gpui_kit::test]
async fn the_routes_of_a_project_are_listed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_routes(cx, &fixture).await;
    let list = request(&fixture, "listRoutes");
    assert!(list.path.contains(LAB) && list.path.contains(PROJECT));
    let tree = spoken(cx, window);
    for expected in [
        "Open route example-web, HTTPS app.example.com, to Example API, port http, \
         Waiting for its DNS record, Anyone",
        "Open route Example Database, TCP port 5432, to Something on loan, port 5432, Published",
        words::NEW,
        shared::NEW_JSON,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // An ID says nothing to a person, and what it is of has no name.
    assert!(!tree.contains(LEASED), "{tree}");
}

/// What nobody could read is not called published, nor unpublished.
#[gpui_kit::test]
async fn a_route_whose_service_is_gone_says_so_and_one_unread_too(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    let nothing = json!({ "items": [], "nextCursor": null, "watchCursor": null });
    for (operation, answer) in [
        ("listRoutes", FakeResponse::new(200, common::routes())),
        ("listServices", FakeResponse::new(200, nothing)),
        ("getHostname", FakeResponse::new(200, common::hostname())),
        (
            "getIngressPublication",
            FakeResponse::problem(403, "forbidden"),
        ),
    ] {
        fixture.api.reply(operation, answer);
    }
    visit(cx, window, &shell, Route::Routes);
    settle(cx);
    let tree = spoken(cx, window);
    for expected in [
        "HTTPS app.example.com, No service, Its service no longer exists",
        "to Something on loan, port 5432, Could not be checked",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

/// The hostname can be in order while what is behind it is not.
#[gpui_kit::test]
async fn a_route_to_a_port_that_its_service_lacks_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let mut services = common::services();
    services["items"][0]["spec"]["workload"]["config"]["containers"][0]["ports"] =
        json!([{ "name": "metrics" }]);
    fixture.answer_projects();
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, services));
    fixture.answer_published();
    visit(cx, window, &shell, Route::Routes);
    settle(cx);
    let tree = spoken(cx, window);
    let expected = "HTTPS app.example.com, No such port, Example API has no port http";
    assert!(tree.contains(expected), "lacks {expected}: {tree}");
}

/// The claim of app.example.com with everything about it in order.
fn working_claim() -> Value {
    let mut claim = common::hostname();
    claim["state"] = json!("active");
    claim["certificate"]["state"] = json!("ready");
    claim["readyNodes"] = claim["nodes"].clone();
    claim
}

/// Example API after someone stopped it and its last copy went.
fn stopped_services() -> Value {
    let mut services = common::services();
    services["items"][0]["spec"]["workload"]["config"]["stopped"] = json!(true);
    services["items"][0]["conditions"] = json!([{ "type": "stopped" }]);
    services
}

/// How a route does on its card and on its page. `services` are those of the
/// project, and `published` answers `operation` for both. It is a Console of
/// its own, since the screens share the lists that they read.
async fn on_card_and_page(
    cx: &TestAppContext,
    (route_id, route): (&str, Value),
    services: Value,
    (operation, published): (&str, FakeResponse),
) -> (String, String, String) {
    let app = &mut cx.new_app();
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(app, fixture.connection()).await;
    settle(app);
    fixture.answer_projects();
    let routes = json!({ "items": [route.clone()], "nextCursor": null, "watchCursor": "r1" });
    for (operation, answer) in [
        ("listRoutes", FakeResponse::new(200, routes)),
        ("listServices", FakeResponse::new(200, services)),
        ("getRoute", FakeResponse::new(200, route)),
        (operation, published.clone()),
        (operation, published),
    ] {
        fixture.api.reply(operation, answer);
    }
    visit(app, window, &shell, Route::Routes);
    settle(app);
    let list = spoken(app, window);
    click(app, window, format!("open-{route_id}"));
    settle(app);
    let page = spoken(app, window);
    let state = app
        .update_window(window, |_, window, _| {
            let state = window.find("detail-state");
            state.label().expect("the page says how it does").to_owned()
        })
        .unwrap();
    app.quit();
    (list, page, state)
}

const RENEWS: &str = "The certificate renews itself.";

#[gpui_kit::test]
async fn an_address_without_a_ready_machine_is_not_said_to_work(cx: &mut TestAppContext) {
    let mut claim = working_claim();
    claim["readyNodes"] = json!([]);
    let answer = ("getHostname", FakeResponse::new(200, claim));
    let (_, page, state) =
        on_card_and_page(cx, (WEB, common::web()), common::services(), answer).await;
    assert_eq!(state, "No machine takes its traffic");
    for claimed in ["Works", "Published", RENEWS] {
        let claimed = format!(r#""{claimed}""#);
        assert!(!page.contains(&claimed), "claims {claimed}: {page}");
    }

    let answer = ("getHostname", FakeResponse::new(200, working_claim()));
    let (_, page, state) =
        on_card_and_page(cx, (WEB, common::web()), common::services(), answer).await;
    assert_eq!(state, "Published");
    assert!(page.contains(RENEWS), "{page}");
}

#[gpui_kit::test]
async fn an_address_of_a_stopped_service_is_not_said_to_work(cx: &mut TestAppContext) {
    let answer = ("getHostname", FakeResponse::new(200, working_claim()));
    let (_, page, state) =
        on_card_and_page(cx, (WEB, common::web()), stopped_services(), answer).await;
    assert_eq!(state, "Its service is stopped");
    assert!(!page.contains(RENEWS), "{page}");
}

#[gpui_kit::test]
async fn an_address_whose_claim_cannot_be_read_says_so(cx: &mut TestAppContext) {
    let answer = ("getHostname", FakeResponse::problem(403, "forbidden"));
    let (_, page, state) =
        on_card_and_page(cx, (WEB, common::web()), common::services(), answer).await;
    assert_eq!(state, words::STATE_UNREAD);
    assert!(!page.contains(RENEWS), "{page}");
}

/// The page of a route never says something else than its card.
#[gpui_kit::test]
async fn a_route_does_the_same_on_its_card_and_on_its_page(cx: &mut TestAppContext) {
    let claim = |change: &dyn Fn(&mut Value)| {
        let mut claim = working_claim();
        change(&mut claim);
        FakeResponse::new(200, claim)
    };
    let mut hostnames = vec![
        (claim(&|_| {}), "Published"),
        (
            claim(&|claim| claim["readyNodes"] = json!([])),
            "No machine takes its traffic",
        ),
        (
            claim(&|claim| claim["nodes"] = json!([NODE_ONE, common::NODE_TWO])),
            "1 of 2 machines take its traffic",
        ),
        (
            claim(&|claim| {
                claim["state"] = json!("verified");
                claim["readyNodes"] = json!([]);
            }),
            "Being opened",
        ),
        (
            claim(&|claim| {
                claim["state"] = json!("pending");
                claim["verification"] = json!({
                    "generation": 4, "observedAt": 1_765_756_000,
                    "result": "hostname_unavailable",
                    "verifier": { "nodeId": NODE_ONE, "incarnation": 1 },
                });
            }),
            "Another project has this name",
        ),
        (
            FakeResponse::new(200, common::hostname()),
            "Waiting for its DNS record",
        ),
        (FakeResponse::problem(404, "not_found"), "Not published"),
        (FakeResponse::problem(403, "forbidden"), words::STATE_UNREAD),
    ];
    for (state, expected) in [
        ("withdrawing", "Being closed"),
        ("released", "Not published"),
    ] {
        hostnames.push((claim(&|claim| claim["state"] = json!(state)), expected));
    }
    for (certificate, expected) in [
        ("not_requested", "Getting its certificate"),
        ("issuing", "Getting its certificate"),
        ("renewing", "Published"),
        ("expired", "Its certificate has expired"),
        ("failed", "It could not get a certificate"),
        ("withdrawing", "Being closed"),
    ] {
        let answer = claim(&|claim| claim["certificate"]["state"] = json!(certificate));
        hostnames.push((answer, expected));
    }
    let mut cases = Vec::new();
    for (answer, expected) in hostnames {
        let read = ("getHostname", answer);
        cases.push(((WEB, common::web()), common::services(), read, expected));
    }

    // What is behind it counts too.
    let nothing = json!({ "items": [], "nextCursor": null, "watchCursor": null });
    let mut elsewhere = common::services();
    elsewhere["items"][0]["spec"]["workload"]["config"]["containers"][0]["ports"] =
        json!([{ "name": "metrics" }]);
    for (services, expected) in [
        (stopped_services(), "Its service is stopped"),
        (nothing, words::SERVICE_GONE),
        (elsewhere, "Example API has no port http"),
    ] {
        let read = ("getHostname", claim(&|_| {}));
        cases.push(((WEB, common::web()), services, read, expected));
    }
    let mut leaving = common::web();
    leaving["state"] = json!("deleting");
    let read = ("getHostname", claim(&|_| {}));
    cases.push(((WEB, leaving), common::services(), read, "Being removed"));

    for (state, reason, expected) in [
        ("serving", "serving", "Published"),
        (
            "serving",
            "node_connection_limit_exhausted",
            "Full, new visitors are refused",
        ),
        ("inert", "publication_required", "Not published"),
        ("pending", "listener_pending", "Being opened"),
        ("pending", "no_ready_replica", "No healthy copy to send to"),
        ("pending", "node_unavailable", "Its machine does not answer"),
        (
            "pending",
            "listener_address_in_use",
            "Its port is already in use",
        ),
        ("withdrawing", "withdrawal_pending", "Being closed"),
    ] {
        let mut publication = common::publication();
        publication["state"] = json!(state);
        publication["reason"] = json!(reason);
        let read = ("getIngressPublication", FakeResponse::new(200, publication));
        let route = (DATABASE, common::database());
        cases.push((route, common::services(), read, expected));
    }

    for (route, services, read, expected) in cases {
        let audience = if route.0 == WEB { "Anyone" } else { "" };
        let (list, _, state) = on_card_and_page(cx, route, services, read).await;
        assert_eq!(state, expected);
        let card = format!(", {expected}, {audience}");
        assert!(list.contains(&card), "lacks {card}: {list}");
    }
}

/// What is read again on every screen, beside the lists on it.
fn answer_again(fixture: &Fixture) {
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    fixture.answer_projects();
}

#[gpui_kit::test]
async fn an_answer_that_cannot_be_read_leaves_the_other_routes_alone(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    for (operation, answer) in [
        ("listRoutes", common::routes()),
        ("listServices", common::services()),
        ("getHostname", json!({ "state": 7 })),
        ("getIngressPublication", common::publication()),
    ] {
        fixture.api.reply(operation, FakeResponse::new(200, answer));
    }
    visit(cx, window, &shell, Route::Routes);
    settle(cx);
    let tree = spoken(cx, window);
    for expected in [
        "to Example API, port http, Could not be checked",
        "to Something on loan, port 5432, Published",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    // It is asked for again, like the others.
    answer_again(&fixture);
    fixture.answer_routes();
    cx.executor().advance_clock(Duration::from_secs(15));
    settle(cx);
    let tree = spoken(cx, window);
    let expected = "to Example API, port http, Waiting for its DNS record";
    assert!(tree.contains(expected), "lacks {expected}: {tree}");
}

/// The other routes would meet it too, so nothing is asked for a while.
#[gpui_kit::test]
async fn an_overloaded_server_is_asked_for_routes_less_often(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let answer = || {
        for (operation, answer) in [
            ("listRoutes", common::routes()),
            ("listServices", common::services()),
            ("getIngressPublication", common::publication()),
        ] {
            fixture.api.reply(operation, FakeResponse::new(200, answer));
        }
        let busy = FakeResponse::problem(503, "unavailable");
        fixture.api.reply("getHostname", busy);
    };
    fixture.answer_projects();
    answer();
    visit(cx, window, &shell, Route::Routes);
    settle(cx);
    let tree = spoken(cx, window);
    let unread = "to Something on loan, port 5432, Could not be checked";
    assert!(tree.contains(unread), "lacks {unread}: {tree}");

    // After the first failure the wait is as usual, and then twice as long.
    for asked in [2, 2, 3] {
        answer_again(&fixture);
        answer();
        cx.executor().advance_clock(Duration::from_secs(15));
        settle(cx);
        assert_eq!(count(&fixture, "getHostname"), asked);
    }
}

#[gpui_kit::test]
async fn another_project_ends_the_questions_about_the_routes_of_the_last(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_routes(cx, &fixture).await;
    settle(cx);
    let nothing = || {
        let nothing = json!({ "items": [], "nextCursor": null, "watchCursor": null });
        for operation in ["listRoutes", "listServices"] {
            let answer = FakeResponse::new(200, nothing.clone());
            fixture.api.reply(operation, answer);
        }
    };
    nothing();
    common::choose(cx, window, "project-choice", "Example Docs");
    settle(cx);
    assert!(spoken(cx, window).contains(words::EMPTY));

    answer_again(&fixture);
    nothing();
    let lists = count(&fixture, "listRoutes");
    cx.executor().advance_clock(Duration::from_secs(15));
    settle(cx);
    assert_eq!(count(&fixture, "listRoutes"), lists + 1);
    for operation in ["getHostname", "getIngressPublication"] {
        assert_eq!(count(&fixture, operation), 1, "{operation}");
    }
}

/// The next person may not see what this one saw.
#[gpui_kit::test]
async fn signing_out_ends_the_questions_about_routes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_routes(cx, &fixture).await;
    settle(cx);
    assert_eq!(count(&fixture, "getHostname"), 1);

    // `canaveral logout` in a terminal, while the routes are on screen.
    let origin = fixture.api.client().origin().clone();
    let credentials = fixture.store.load(&origin).unwrap();
    assert!(fixture.store.forget(&credentials).unwrap());
    for seconds in [1, 15, 15] {
        cx.executor().advance_clock(Duration::from_secs(seconds));
        settle(cx);
    }
    assert!(!spoken(cx, window).contains("app.example.com"));
    for operation in ["getHostname", "getIngressPublication"] {
        assert_eq!(count(&fixture, operation), 1, "{operation}");
    }
}

#[gpui_kit::test]
async fn a_route_with_all_its_connections_is_full(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut full = common::publication();
    full["reason"] = json!("node_connection_limit_exhausted");
    let (window, _) = on_database(cx, &fixture, full).await;
    let tree = spoken(cx, window);
    for expected in [
        "Full, new visitors are refused",
        "The machine's connections are used up.",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn an_https_route_shows_its_claim_and_the_proof_it_needs(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::RouteDetail(id(LAB), id(PROJECT), id(WEB))
    );
    assert_eq!(common::screen_title(cx, window), "app.example.com");
    // An HTTPS route has no TCP publication to read.
    // The cards of the list asked for the one of the other route.
    assert_eq!(count(&fixture, "getIngressPublication"), 1);
    let tree = spoken(cx, window);
    assert!(!tree.contains("not published"), "{tree}");
    for expected in [
        r#""label": "Route""#,
        "Anyone",
        "Add this record where you manage DNS for app.example.com",
        "Waiting for its DNS record",
        "Copy record type",
        "Copy record name",
        "Copy record value",
        words::VERIFY,
        "More for app.example.com",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::CLAIM), "{tree}");
    assert!(!tree.contains(words::CLAIM_GENERATION), "{tree}");
    assert!(!tree.contains(words::SERVING_NODES), "{tree}");
    let tree = common::walk::Tree::read(cx, window);
    let technical = tree
        .nodes
        .iter()
        .find(|node| node.name == "Technical details")
        .expect("the address has a technical details control");
    assert_eq!(technical.expanded, Some(false));
    assert!(common::walk::go_to(cx, window, technical));
    common::press(cx, window, &["enter"]);
    let tree = spoken(cx, window);
    assert!(tree.contains(words::CLAIM_GENERATION), "{tree}");
    assert!(tree.contains(words::SERVING_NODES), "{tree}");
}

#[gpui_kit::test]
async fn a_hostname_is_claimed_verified_and_withdrawn(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    // A route without a claim reads as having none.
    let (window, shell) = on_web(cx, &fixture, FakeResponse::problem(404, "not_found")).await;
    assert!(spoken(cx, window).contains(words::NO_HOSTNAME));

    click(cx, window, "claim");
    let claim = dialog(cx, &shell, WEB);
    let nodes = field(cx, &claim, 0);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &claim),
        Stage::Editing(Some(errors::NODES_MISSING))
    );
    assert_eq!(common::focused(cx, window), words::NODES);
    retype(cx, window, &nodes, NODE_ONE);
    fixture.api.reply(
        "claimHostname",
        FakeResponse::problem(409, "hostname_unavailable"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "claimHostname").body,
        json!({ "nodes": [NODE_ONE], "routeGeneration": 3 })
    );
    assert_eq!(stage(cx, &claim), refused(ErrorCode::HostnameUnavailable));
    fixture
        .api
        .reply("claimHostname", FakeResponse::new(200, common::hostname()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, common::hostname())),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("_canaveral.app.example.com"));

    // Verify on the claim's generation; each is a new observation.
    click(cx, window, "verify");
    let verify = dialog(cx, &shell, WEB);
    fixture.api.reply(
        "verifyHostname",
        FakeResponse::problem(429, "hostname_verification_limited"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "verifyHostname").expected_version,
        Some(4)
    );
    assert_eq!(
        stage(cx, &verify),
        refused(ErrorCode::HostnameVerificationLimited)
    );
    // A check that finds no proof is accepted too. What is said is the result.
    let mut unproven = common::hostname();
    unproven["verification"] = json!({
        "generation": 4, "observedAt": 1_765_756_000, "result": "token_missing",
        "verifier": { "nodeId": NODE_ONE, "incarnation": 1 },
    });
    fixture
        .api
        .reply("verifyHostname", FakeResponse::new(200, unproven.clone()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, unproven)),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    let said = "Hostname check: the record was not found, or its value differs.";
    assert!(tree.contains(said), "{tree}");
    assert!(!tree.contains("Accepted: Verify"), "{tree}");
    click(cx, window, "verify");

    let mut verified = common::hostname();
    verified["state"] = json!("verified");
    verified["verification"] = json!({
        "generation": 4, "observedAt": 1_765_757_000, "result": "matched",
        "verifier": { "nodeId": NODE_ONE, "incarnation": 1 },
    });
    fixture
        .api
        .reply("verifyHostname", FakeResponse::new(200, verified.clone()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, verified)),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("the record matched"));

    common::choose(cx, window, "address-more", words::WITHDRAW);
    fixture
        .api
        .reply("withdrawHostname", FakeResponse::new(204, Value::Null));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::problem(404, "not_found")),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "withdrawHostname").expected_version,
        Some(4)
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains(words::NO_HOSTNAME));
}

#[gpui_kit::test]
async fn a_tcp_publication_is_withdrawn_and_published(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_database(cx, &fixture, common::publication()).await;
    // The cards of the list asked for the one of the other route.
    assert_eq!(count(&fixture, "getHostname"), 1);
    let tree = spoken(cx, window);
    for expected in ["Published", "It serves", "More for TCP port 5432"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }

    // Withdrawal is on the claim's generation, not the route's.
    common::choose(cx, window, "address-more", words::WITHDRAW);
    let inert = json!({ "routeId": DATABASE, "state": "inert", "reason": "publication_required",
                        "port": null, "claimGeneration": null });
    fixture
        .api
        .reply("withdrawIngress", FakeResponse::new(204, Value::Null));
    answer_reload(
        &fixture,
        common::database(),
        ("getIngressPublication", FakeResponse::new(200, inert)),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "withdrawIngress").expected_version,
        Some(6)
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("Not published"));

    // Publishing is on the route's generation, with binds grouped by node.
    click(cx, window, "publish");
    let publish = dialog(cx, &shell, DATABASE);
    let binds = field(cx, &publish, 0);
    retype(cx, window, &binds, "192.0.2.1");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &publish),
        Stage::Editing(Some(errors::BINDS_INVALID))
    );
    assert_eq!(common::focused(cx, window), words::BINDS);
    retype(
        cx,
        window,
        &binds,
        &format!("{NODE_ONE}@192.0.2.9, {NODE_ONE}@192.0.2.1"),
    );
    fixture.api.reply(
        "publishIngress",
        FakeResponse::problem(409, "ingress_port_taken"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "publishIngress").body,
        json!({ "binds": [ { "nodeId": NODE_ONE, "addresses": ["192.0.2.1", "192.0.2.9"] } ],
                "routeGeneration": 2 })
    );
    assert_eq!(stage(cx, &publish), refused(ErrorCode::IngressPortTaken));
    fixture.api.reply(
        "publishIngress",
        FakeResponse::new(200, common::publication()),
    );
    answer_reload(
        &fixture,
        common::database(),
        (
            "getIngressPublication",
            FakeResponse::new(200, common::publication()),
        ),
    );
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_route_is_created_from_the_form_and_from_json(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_routes(cx, &fixture).await;
    click(cx, window, "new-route");
    let dialog = list_dialog(cx, &shell);
    for (index, text) in ["example-shell", "2222", LEASED, "22"]
        .into_iter()
        .enumerate()
    {
        let field = field(cx, &dialog, index);
        retype(cx, window, &field, text);
    }
    click(cx, window, "listener-tcp");
    click(cx, window, "backend-environment");
    click(cx, window, "audience-project_members");
    let port = field(cx, &dialog, 3);
    retype(cx, window, &port, "unknown");
    click(cx, window, "submit");
    assert_eq!(common::focused(cx, window), words::PORT);
    retype(cx, window, &port, "22");
    fixture
        .api
        .reply("createRoute", FakeResponse::new(201, common::database()));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    click(cx, window, "submit");
    let create = request(&fixture, "createRoute");
    assert_eq!(
        create.body,
        json!({ "spec": {
            "name": "example-shell", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "listener": { "kind": "tcp", "port": 2222 },
                "backend": { "kind": "environment", "requestId": LEASED, "port": 22 },
                "audience": "project_members",
            } },
        } })
    );
    assert!(!dialog_open(cx, window));

    click(cx, window, "new-route-json");
    let dialog = list_dialog(cx, &shell);
    let spec = common::web()["spec"].clone();
    let json_field = field(cx, &dialog, 0);
    let mut invalid = spec.clone();
    invalid["name"] = json!("Example Web");
    retype(cx, window, &json_field, &invalid.to_string());
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SERVICE_NAME_INVALID))
    );
    // A spec of another kind is refused before sending.
    retype(
        cx,
        window,
        &json_field,
        &common::builder()["spec"].to_string(),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SPEC_UNKNOWN))
    );
    retype(cx, window, &json_field, &spec.to_string());
    fixture
        .api
        .reply("createRoute", FakeResponse::new(201, common::web()));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "createRoute").body,
        json!({ "spec": spec })
    );
    assert_eq!(count(&fixture, "createRoute"), 2);
}

#[gpui_kit::test]
async fn a_route_edited_meanwhile_is_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    click(cx, window, "edit");
    let edit = dialog(cx, &shell, WEB);
    let port = field(cx, &edit, 3);
    retype(cx, window, &port, "https");
    fixture
        .api
        .reply("editRoute", FakeResponse::problem(412, "version_conflict"));
    let mut newer = common::web();
    newer["version"] = json!(3);
    newer["spec"]["newSetting"] = json!("changed meanwhile");
    fixture
        .api
        .reply("getRoute", FakeResponse::new(200, newer.clone()));
    answer_reload(
        &fixture,
        newer,
        ("getHostname", FakeResponse::new(200, common::hostname())),
    );
    click(cx, window, "submit");
    let sent = request(&fixture, "editRoute");
    assert_eq!(sent.expected_version, Some(2));
    let config = &sent.body["spec"]["workload"]["config"];
    assert_eq!(config["backend"]["port"], "https");
    assert_eq!(config["listener"]["hostname"], "app.example.com");
    assert_eq!(
        stage(cx, &edit),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "getRoute"), 3);
    assert_eq!(count(&fixture, "editRoute"), 1);
}

#[gpui_kit::test]
async fn a_route_is_managed_and_its_deletion_refused_while_published(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_database(cx, &fixture, common::publication()).await;
    common::choose(
        cx,
        window,
        "address-more",
        canaveral_console::model::text::permanent::WHO_MANAGES,
    );
    let manage = dialog(cx, &shell, DATABASE);
    cx.update(|cx| {
        assert!(!manage.read(cx).is_destructive());
        assert_eq!(manage.read(cx).note()[0], "Example Database");
    });
    click(cx, window, "manager-stack");
    click(cx, window, "submit");
    assert_eq!(
        common::focused(cx, window),
        canaveral_console::model::text::permanent::STACK_ID
    );
    click(cx, window, "manager-direct");
    fixture
        .api
        .reply("manageRoute", FakeResponse::new(200, common::database()));
    answer_reload(
        &fixture,
        common::database(),
        (
            "getIngressPublication",
            FakeResponse::new(200, common::publication()),
        ),
    );
    click(cx, window, "submit");
    let manage = request(&fixture, "manageRoute");
    assert_eq!(manage.expected_version, Some(5));
    assert_eq!(manage.body, json!({ "manager": { "kind": "direct" } }));
    assert!(!dialog_open(cx, window));

    common::choose(
        cx,
        window,
        "address-more",
        canaveral_console::model::text::permanent::REMOVE,
    );
    let delete = dialog(cx, &shell, DATABASE);
    cx.update(|cx| {
        assert!(delete.read(cx).is_destructive());
        assert_eq!(
            delete.read(cx).note(),
            [
                "Example Database".to_owned(),
                format!("Lost. {}", words::DELETE_LOST),
                format!("Kept. {}", words::DELETE_KEPT)
            ]
        );
        assert!(delete.read(cx).fields().is_empty());
    });
    fixture.api.reply(
        "deleteRoute",
        FakeResponse::problem(409, "ingress_withdrawal_pending"),
    );
    click(cx, window, "submit");
    assert_eq!(request(&fixture, "deleteRoute").expected_version, Some(5));
    assert_eq!(
        stage(cx, &delete),
        refused(ErrorCode::IngressWithdrawalPending)
    );
    assert!(spoken(cx, window).contains(&*errors::code(&ErrorCode::IngressWithdrawalPending).what));
}

/// Edits only the port of the web route, after `services` answered the next
/// read of the services, and checks that the route keeps its service.
async fn edit_the_port_after(cx: &mut TestAppContext, services: FakeResponse) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_web(cx, &fixture, FakeResponse::new(200, common::hostname())).await;
    click(cx, window, "edit");
    let edit = dialog(cx, &shell, WEB);
    let target = field(cx, &edit, 2);
    assert_eq!(cx.update(|cx| target.value(cx)), "Example API");

    fixture.api.reply("listServices", services);
    let screen = route_screen(cx, &shell, WEB);
    cx.update(|cx| {
        let services = screen.read(cx).services().clone();
        services.update(cx, |services, cx| services.reload(cx));
    });
    settle(cx);
    assert_eq!(count(&fixture, "listServices"), 2);

    let port = field(cx, &edit, 3);
    retype(cx, window, &port, "https");
    fixture
        .api
        .reply("editRoute", FakeResponse::new(200, common::web()));
    answer_reload(
        &fixture,
        common::web(),
        ("getHostname", FakeResponse::new(200, common::hostname())),
    );
    click(cx, window, "submit");
    let sent = request(&fixture, "editRoute");
    assert_eq!(
        sent.body["spec"]["workload"]["config"]["backend"],
        json!({ "kind": "service", "serviceId": SERVICE, "port": "https" })
    );
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn an_edit_keeps_its_service_while_the_services_cannot_be_read(cx: &mut TestAppContext) {
    edit_the_port_after(cx, FakeResponse::problem(403, "permission_denied")).await;
}

#[gpui_kit::test]
async fn an_edit_keeps_its_service_when_another_takes_its_name(cx: &mut TestAppContext) {
    let mut services = common::services();
    services["items"][0]["spec"]["name"] = json!("Example API, old");
    services["items"][1]["spec"]["name"] = json!("Example API");
    edit_the_port_after(cx, FakeResponse::new(200, services)).await;
}

#[gpui_kit::test]
async fn a_target_is_looked_up_only_where_that_can_work(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    fixture.api.reply(
        "listServices",
        FakeResponse::problem(403, "permission_denied"),
    );
    fixture.answer_published();
    visit(cx, window, &shell, Route::Routes);
    click(cx, window, "new-route");
    let dialog = list_dialog(cx, &shell);
    for (index, text) in ["example-shop", "shop.example.com", "Example API", "80"]
        .into_iter()
        .enumerate()
    {
        let field = field(cx, &dialog, index);
        retype(cx, window, &field, text);
    }
    // The services could not be read, so nobody knows whether it is one.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SERVICES_UNREAD))
    );

    // A name that two services have says that, not that there is none.
    let screen = cx.update(|cx| shell.read(cx).screens().routes().unwrap().clone());
    let mut services = common::services();
    services["items"][1]["spec"]["name"] = json!("Example API");
    fixture
        .api
        .reply("listServices", FakeResponse::new(200, services));
    cx.update(|cx| {
        let services = screen.read(cx).services().unwrap().clone();
        services.update(cx, |services, cx| services.reload(cx));
    });
    settle(cx);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SERVICE_NAME_SHARED))
    );

    // An ephemeral request has no name, not even one of a service.
    click(cx, window, "backend-environment");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::REQUEST_ID_INVALID))
    );
    assert_eq!(count(&fixture, "createRoute"), 0);
}

#[gpui_kit::test]
async fn a_route_finds_its_service_by_name(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_routes(cx, &fixture).await;
    click(cx, window, "new-route");
    let dialog = list_dialog(cx, &shell);
    for (index, text) in ["example-route", "shop.example.com", "Example Shop", "http"]
        .into_iter()
        .enumerate()
    {
        let field = field(cx, &dialog, index);
        retype(cx, window, &field, text);
    }
    // No service has that name, so nothing is sent.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::SERVICE_UNKNOWN))
    );
    let target = field(cx, &dialog, 2);
    retype(cx, window, &target, "Example API");
    fixture
        .api
        .reply("createRoute", FakeResponse::new(201, common::web()));
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    click(cx, window, "submit");
    let create = request(&fixture, "createRoute");
    let backend = &create.body["spec"]["workload"]["config"]["backend"];
    assert_eq!(
        *backend,
        json!({ "kind": "service", "serviceId": SERVICE, "port": "http" })
    );
}

#[cfg(feature = "daemon-integration")]
#[path = "routes/installed.rs"]
mod installed;
