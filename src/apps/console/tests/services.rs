//! The Services screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, live::LiveState, route::Route, text::services as words},
    screens::{
        change_dialog::{ChangeDialog, Stage},
        service::ServiceScreen,
    },
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    blocked, click, copy_report, dialog_open, open, operations, placed, press, retype,
    running_service, settle, spoken, visit, Fixture, LAB, NODE_ONE, NODE_TWO, PROJECT, SERVICE,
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

/// Ada Example on the screen of a healthy service with one copy, and its
/// changes.
async fn on_healthy(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    service: Value,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_service(cx, fixture, vec![ok(service)]).await;
    settle(cx);
    (window, shell)
}

fn healthy() -> Value {
    running_service(
        SERVICE,
        "example-api",
        1,
        vec![copy_report(0, "ready", 0, 0)],
        Some(vec![placed(0, NODE_ONE)]),
    )
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<ChangeDialog> {
    let screen = screen(cx, shell);
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

/// Types `text` into field `index` of the dialog.
fn fill(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    dialog: &Entity<ChangeDialog>,
    index: usize,
    text: &str,
) {
    let field = cx.update(|cx| dialog.read(cx).fields()[index].clone());
    retype(cx, window, &field, text);
}

fn sent(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let requests = fixture.api.requests().into_iter();
    requests
        .filter(|request| request.operation == operation)
        .collect()
}

#[gpui_kit::test]
async fn the_number_of_copies_is_changed_on_the_version_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_healthy(cx, &fixture, healthy()).await;
    // The API stops no service, and the screen says so.
    expect(&spoken(cx, window), &[words::NO_STOP]);
    click(cx, window, "change-copies");
    let open = dialog(cx, &shell);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::SERVICE_NOT_CHANGED))
    );
    fill(cx, window, &open, 0, "0");
    click(cx, window, "submit");
    assert_eq!(stage(cx, &open), Stage::Editing(Some(errors::COPIES_ZERO)));
    assert!(sent(&fixture, "editService").is_empty());

    // Someone else changed it meanwhile: it is read again, and the next
    // change is made on the new version.
    fill(cx, window, &open, 0, "3");
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    let mut newer = healthy();
    newer["version"] = json!(7);
    fixture.api.reply("getService", ok(newer.clone()));
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    press(cx, window, &["escape"]);
    click(cx, window, "change-copies");
    let open = dialog(cx, &shell);
    fill(cx, window, &open, 0, "3");
    fixture.api.reply("editService", ok(newer.clone()));
    fixture.api.reply("getService", ok(newer));
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));

    let edits = sent(&fixture, "editService");
    let versions: Vec<_> = edits.iter().map(|edit| edit.expected_version).collect();
    assert_eq!(versions, [Some(6), Some(7)]);
    let mut spec = healthy()["spec"].clone();
    spec["workload"]["config"]["replicas"] = json!(3);
    assert_eq!(edits[1].body, json!({ "spec": spec }));
}

#[gpui_kit::test]
async fn one_of_several_containers_is_changed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = healthy();
    let containers = &mut service["spec"]["workload"]["config"]["containers"];
    let mut proxy = containers[0].clone();
    proxy["name"] = json!("proxy");
    proxy["ports"] = json!([{ "name": "admin", "port": 9000 }]);
    proxy["healthCheck"] = Value::Null;
    containers.as_array_mut().unwrap().push(proxy);
    let (window, shell) = on_healthy(cx, &fixture, service.clone()).await;
    click(cx, window, "change-container-1");
    expect(&spoken(cx, window), &["Container proxy"]);
    let open = dialog(cx, &shell);
    // The other container has this port.
    fill(cx, window, &open, 1, "admin 8080");
    click(cx, window, "submit");
    assert_eq!(stage(cx, &open), Stage::Editing(Some(errors::PORTS_TWICE)));

    fill(cx, window, &open, 0, "250, 128 MiB, 0, 0");
    fill(cx, window, &open, 1, "admin 9001");
    fill(cx, window, &open, 2, "admin");
    fixture
        .api
        .reply("editService", FakeResponse::problem(403, "forbidden"));
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::SERVICE_CHANGE_FOR_ADMINS))
    );
    let edits = sent(&fixture, "editService");
    let mut spec = service["spec"].clone();
    let changed = &mut spec["workload"]["config"]["containers"][1];
    changed["resources"] = json!({ "cpuMillicores": 250, "memoryBytes": 134_217_728,
                                   "diskBytes": 0, "gpuMemoryBytes": 0 });
    changed["ports"][0]["port"] = json!(9001);
    changed["healthCheck"] = json!({ "port": "admin", "intervalSeconds": 10, "timeoutSeconds": 5,
                                     "failureThreshold": 3 });
    assert_eq!(edits[0].body, json!({ "spec": spec }));
}

#[gpui_kit::test]
async fn a_removal_says_what_is_lost_and_goes_back_to_the_list(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_healthy(cx, &fixture, healthy()).await;
    click(cx, window, "remove");
    expect(
        &spoken(cx, window),
        &[
            words::REMOVE_INTRO,
            "example-api stops, with its copy.",
            "Lost: its settings, and everything its copies wrote outside a volume.",
            "Kept: its volumes with their data, and the routes to it.",
        ],
    );
    assert!(sent(&fixture, "deleteService").is_empty(), "it asks first");

    // A database that is connected to it stands in the way.
    fixture.api.reply(
        "deleteService",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    click(cx, window, "submit");
    let open = dialog(cx, &shell);
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::SERVICE_HAS_DATABASE))
    );

    let mut leaving = healthy();
    leaving["state"] = json!("deleting");
    fixture.api.reply("deleteService", ok(leaving.clone()));
    fixture.api.reply("getService", ok(leaving.clone()));
    fixture.answer_services();
    click(cx, window, "submit");
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Services);
    let removals = sent(&fixture, "deleteService");
    assert_eq!(removals.last().unwrap().expected_version, Some(6));

    // While it is being removed, nothing of it can be changed.
    fixture.api.reply("getService", ok(leaving));
    visit(cx, window, &shell, service_route());
    expect(&spoken(cx, window), &["Being removed, 1 copy left"]);
    click(cx, window, "change-copies");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_service_is_created_edited_and_managed_as_json(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_healthy(cx, &fixture, healthy()).await;
    click(cx, window, "edit-json");
    let open = dialog(cx, &shell);
    let mut spec = healthy()["spec"].clone();
    spec["later"] = json!({ "kept": true });
    fill(cx, window, &open, 0, &spec.to_string());
    fixture.api.reply("editService", ok(healthy()));
    fixture.api.reply("getService", ok(healthy()));
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "editService")[0].body["spec"], spec);

    click(cx, window, "manage");
    fixture.api.reply("manageService", ok(healthy()));
    fixture.api.reply("getService", ok(healthy()));
    click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "manageService")[0].body,
        json!({ "manager": { "kind": "direct" } })
    );

    // A new service needs a spec that this version knows in full.
    fixture.answer_services();
    visit(cx, window, &shell, Route::Services);
    click(cx, window, "new-service-json");
    let open = cx.update(|cx| {
        let screen = shell.read(cx).screens().services().unwrap().read(cx);
        screen.dialog().expect("a dialog is open")
    });
    fill(cx, window, &open, 0, &spec.to_string());
    click(cx, window, "submit");
    assert_eq!(stage(cx, &open), Stage::Editing(Some(errors::SPEC_UNKNOWN)));
    let new = spec.as_object_mut().unwrap();
    new.remove("later");
    new.remove("future");
    fill(cx, window, &open, 0, &spec.to_string());
    fixture
        .api
        .reply("createService", FakeResponse::new(201, healthy()));
    fixture
        .api
        .reply("listServices", ok(common::service_resources()));
    click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "createService")[0].body,
        json!({ "spec": spec })
    );
    assert_eq!(sent(&fixture, "listServices").len(), 2);
}
