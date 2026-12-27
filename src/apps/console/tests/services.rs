//! The Services screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, live::LiveState, route::Route, text::services as words},
    screens::service::ServiceScreen,
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, types::Id};
use common::{
    blocked, click, copy_report, open, operations, placed, running_service, settle, spoken, visit,
    Fixture, LAB, NODE_ONE, NODE_TWO, PROJECT, SERVICE,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{json, Value};

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn service_route() -> Route {
    Route::Service(id(LAB), id(PROJECT), id(SERVICE))
}

/// Ada Example, signed in, on the screen of a service that `answers` gives in
/// order, the first to the screen and the next to its read of the last exit.
async fn on_service(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    answers: Vec<FakeResponse>,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    for answer in answers {
        fixture.api.reply("getService", answer);
    }
    visit(cx, window, &shell, service_route());
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ServiceScreen> {
    cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.service(id(LAB), id(PROJECT), id(SERVICE));
        screen.expect("the service is on screen").clone()
    })
}

fn expect(tree: &str, texts: &[&str]) {
    for expected in texts {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

fn reads(fixture: &Fixture) -> usize {
    let sent = operations(fixture);
    sent.iter().filter(|sent| *sent == "getService").count()
}

fn ok(service: Value) -> FakeResponse {
    FakeResponse::new(200, service)
}

#[gpui_kit::test]
async fn the_services_of_a_project_are_listed_with_how_their_copies_do(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_services();
    visit(cx, window, &shell, Route::Services);
    expect(
        &spoken(cx, window),
        &[
            "example-api, 1 of 4 copies healthy, 1 broken",
            "example-queue, 0 of 1 copy healthy, its images are not resolved yet",
            "Open service example-api",
        ],
    );

    // The row opens the service, and going back does not read the list again.
    fixture.api.reply("getService", ok(common::api_service()));
    fixture
        .api
        .reply("getService", ok(common::api_service_output()));
    click(cx, window, format!("open-{SERVICE}"));
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), service_route());

    // A project without services says how to get one.
    fixture.api.reply(
        "listServices",
        ok(json!({ "items": [], "nextCursor": null, "watchCursor": "s" })),
    );
    visit(cx, window, &shell, Route::Services);
    click(
        cx,
        window,
        "project-9b000000-0000-4000-8000-000000000002".to_owned(),
    );
    expect(&spoken(cx, window), &[words::EMPTY, words::EMPTY_THEN]);
}

#[gpui_kit::test]
async fn someone_who_is_not_an_admin_learns_who_sees_the_services(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    fixture
        .api
        .reply("listServices", FakeResponse::problem(403, "forbidden"));
    visit(cx, window, &shell, Route::Services);
    let services = cx.update(|cx| {
        let screen = shell.read(cx).screens().services().unwrap().read(cx);
        screen.services().unwrap().read(cx).state().clone()
    });
    assert_eq!(services, LiveState::Failed(errors::SERVICES_FOR_ADMINS));
    expect(
        &spoken(cx, window),
        &["Only admins of this project see its services."],
    );

    fixture
        .api
        .reply("getService", FakeResponse::problem(403, "forbidden"));
    visit(cx, window, &shell, service_route());
    let service = screen(cx, &shell);
    let state = cx.update(|cx| service.read(cx).service().read(cx).state().clone());
    assert_eq!(state, LiveState::Failed(errors::SERVICES_FOR_ADMINS));
}

#[gpui_kit::test]
async fn a_service_shows_each_copy_and_the_last_error(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answers = vec![ok(common::api_service()), ok(common::api_service_output())];
    let (window, _) = on_service(cx, &fixture, answers).await;
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "1 of 4 copies healthy, 1 broken, 1 without a node",
            common::IMAGE,
            "8080 (http)",
            "Port http every 10 seconds. After 3 failures in a row it gets no traffic.",
            // Ada is not an operator, who alone may list the nodes.
            &format!("Copy 0: healthy. On node {NODE_ONE}."),
            &format!("Copy 1: starting. On node {NODE_TWO}. Its node is starting it."),
            "Copy 2: broken.",
            "It stopped 5 times and was started again 4 times.",
            "Copy 3: waiting. Not placed: no node has enough of its budget free.",
            // The limit in the way, and what a copy asks for.
            "1 copy cannot be placed: no node has enough of its budget free.",
            "Each copy asks for 0.5 CPUs, 512.0 MiB memory, 1.0 GiB disk.",
            "error: DATABASE_URL is not set",
            words::LOGS_LATER,
        ],
    );
    assert!(!operations(&fixture).iter().any(|sent| sent == "listNodes"));
    // Only the read of the last error asks the nodes.
    let queries: Vec<_> = fixture
        .api
        .requests()
        .into_iter()
        .filter(|sent| sent.operation == "getService")
        .map(|sent| sent.query)
        .collect();
    let last_exit = vec![("output".to_owned(), "last_exit".to_owned())];
    assert_eq!(queries, [Vec::new(), last_exit]);
}

#[gpui_kit::test]
async fn an_operator_reads_the_names_of_the_nodes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let healthy = vec![copy_report(0, "ready", 0, 0)];
    let steps = Some(vec![placed(0, NODE_ONE)]);
    fixture.api.reply(
        "getService",
        ok(running_service(SERVICE, "example-api", 1, healthy, steps)),
    );
    fixture.api.reply("listNodes", ok(common::nodes()));
    visit(cx, window, &shell, service_route());
    let tree = spoken(cx, window);
    expect(&tree, &["Copy 0: healthy. On Node One."]);
    // Nothing stopped, so no node is asked what the service wrote.
    assert_eq!(reads(&fixture), 1);
    assert!(!tree.contains(words::LAST_ERROR_SECTION), "{tree}");
}

#[gpui_kit::test]
async fn a_member_sees_the_copies_and_who_reads_what_they_wrote(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answers = vec![
        ok(common::api_service()),
        FakeResponse::problem(403, "forbidden"),
    ];
    let (window, _) = on_service(cx, &fixture, answers).await;
    expect(
        &spoken(cx, window),
        &[
            "Copy 2: broken.",
            "Only admins of this project read what a service wrote.",
        ],
    );
}

#[gpui_kit::test]
async fn copies_that_wait_for_different_reasons_are_told_apart(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let steps = vec![
        blocked(0, "architecture_mismatch"),
        blocked(1, "architecture_mismatch"),
        blocked(2, "host_draining"),
    ];
    let service = running_service(SERVICE, "example-api", 3, Vec::new(), Some(steps));
    let (window, shell) = on_service(cx, &fixture, vec![ok(service)]).await;
    expect(
        &spoken(cx, window),
        &[
            "0 of 3 copies healthy, 3 without a node",
            "2 copies cannot be placed: no node has its architecture.",
            "The service is made for x86-64. It needs a node with that processor.",
            "1 copy cannot be placed: the node is draining.",
        ],
    );

    // Trying again reads it as it is now.
    let healthy = (0..3)
        .map(|copy| copy_report(copy, "ready", 0, 0))
        .collect();
    let steps = (0..3).map(|copy| placed(copy, NODE_ONE)).collect();
    fixture.api.reply(
        "getService",
        ok(running_service(
            SERVICE,
            "example-api",
            3,
            healthy,
            Some(steps),
        )),
    );
    let service = screen(cx, &shell);
    cx.update(|cx| {
        let live = service.read(cx).service().clone();
        live.update(cx, |live, cx| live.reload(cx));
    });
    settle(cx);
    let tree = spoken(cx, window);
    expect(&tree, &["3 of 3 copies healthy"]);
    assert!(!tree.contains("cannot be placed"), "{tree}");
}
