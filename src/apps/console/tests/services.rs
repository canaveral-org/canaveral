//! The Services screens, against a fake API with made-up data.

mod common;
#[path = "services/following.rs"]
mod following;

use std::time::Duration;

use canaveral_console::{
    bridge,
    model::{
        errors,
        live::LiveState,
        route::Route,
        text::{new_service as form, services as words},
    },
    screens::{
        change_dialog::{ChangeDialog, Stage},
        service::ServiceScreen,
    },
    service_panel::model::text as panel,
    shell::Shell,
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::Id,
};
use common::{
    blocked, click, click_far, copy_report, dialog_open, focused, open, operations, placed, press,
    retype, running_service, settle, spoken, value, visit, walk, Fixture, LAB, NODE_ONE, NODE_TWO,
    PROJECT, SERVICE,
};
use gpui_kit::{
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext,
};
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
    no_routes(fixture);
    answer_list(fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    for answer in answers {
        fixture.api.reply("getService", answer);
    }
    fixture.answer_empty_history();
    fixture
        .api
        .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
    fixture.answer_projects();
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

/// The project has no routes and no volumes, and nothing measures its services,
/// however often a screen reads them.
fn no_routes(fixture: &Fixture) {
    for _ in 0..3 {
        fixture.api.reply("getServiceMetrics", ok(common::no_use()));
        let none = json!({ "items": [], "nextCursor": null, "watchCursor": "r" });
        fixture.api.reply("listRoutes", ok(none.clone()));
        fixture.api.reply("listVolumes", ok(none));
        fixture.answer_secrets();
    }
}

/// The services of the project, for the panel of one or after a change.
fn answer_list(fixture: &Fixture) {
    let services = ok(common::service_resources());
    fixture.api.reply("listServices", services);
    fixture
        .api
        .reply("listProjectMembers", ok(common::project_members()));
}

fn settings(cx: &mut TestAppContext, window: AnyWindowHandle, section: usize) {
    click(cx, window, "Settings");
    click(
        cx,
        window,
        gpui_kit::ElementId::named_usize("setting-link", section),
    );
}

/// Brings a Settings control into view with a phased trackpad gesture.
fn scroll_settings_to(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    use gpui_kit::{point, Bounds, InputEvent as _, ScrollDelta, ScrollEvent, TouchPhase};
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let before = window.find(id).bounds().top();
        for _ in 0..14 {
            let viewport = window
                .find("settings-scroll")
                .bounds()
                .intersect(&Bounds::new(point(px(0.), px(0.)), window.viewport_size()));
            let button = window.find(id);
            if button.visible() && viewport.contains(&button.bounds().center()) {
                return;
            }
            for (delta, touch_phase) in [
                (0., TouchPhase::Started),
                (-100., TouchPhase::Moved),
                (-100., TouchPhase::Moved),
                (0., TouchPhase::Ended),
            ] {
                let event = ScrollEvent {
                    position: point(viewport.center().x, viewport.top() + px(12.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                    touch_phase,
                    ..Default::default()
                };
                window.dispatch_event(event.to_platform_input(), cx);
                window.render_frame(cx);
            }
        }
        let after = window.find(id).bounds().top();
        let viewport = window.find("settings-scroll").bounds();
        let size = window.viewport_size();
        panic!("trackpad did not reach {id} at {size:?}: its top moved from {before:?} to {after:?}, viewport {viewport:?}");
    })
    .unwrap();
}

fn click_technical_action(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    use gpui_kit::{point, InputEvent as _, ScrollDelta, ScrollEvent};
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let event = ScrollEvent {
            position: window.find("settings-scroll").bounds().center(),
            delta: ScrollDelta::Lines(point(0., -1000.)),
            ..Default::default()
        };
        window.dispatch_event(event.to_platform_input(), cx);
        window.render_frame(cx);
    })
    .unwrap();
    click(cx, window, id);
}

/// Opens what can be changed of the service, and picks `what` of it.
fn change(cx: &mut TestAppContext, window: AnyWindowHandle, what: &'static str) {
    settings(cx, window, 2);
    click(cx, window, "change");
    click(cx, window, what);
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
    no_routes(&fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_services();
    visit(cx, window, &shell, Route::Services);
    expect(
        &spoken(cx, window),
        &[
            "example-api, 1 of 4 copies healthy, 1 not healthy yet",
            "example-queue, 0 of 1 copy healthy, looking up its image",
            "Open service example-api",
        ],
    );

    // The row opens the service, and going back does not read the list again.
    fixture
        .api
        .reply("listProjectMembers", ok(common::project_members()));
    fixture.answer_no_choice();
    fixture.api.reply("getService", ok(common::api_service()));
    fixture
        .api
        .reply("getService", ok(common::api_service_output()));
    click(cx, window, format!("open-{SERVICE}"));
    settle(cx);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), service_route());

    assert_eq!(common::screen_title(cx, window), "example-api");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window
                .elements()
                .into_iter()
                .filter(|item| item.role() == Some(gpui_kit::Role::Heading)
                    && item.label() == Some("example-api")
                    && item.visible())
                .count(),
            1
        );
    })
    .unwrap();
    click(cx, window, "close");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Services);

    // A project without services says how to get one.
    fixture.api.reply(
        "listServices",
        ok(json!({ "items": [], "nextCursor": null, "watchCursor": "s" })),
    );
    visit(cx, window, &shell, Route::Services);
    common::choose(cx, window, "project-choice", "Example Docs");
    expect(&spoken(cx, window), &[words::EMPTY, words::EMPTY_THEN]);
}

#[gpui_kit::test]
async fn the_bar_above_the_services_stays_on_one_line_in_a_small_window(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    answer_list(&fixture);
    visit(cx, window, &shell, Route::Services);
    let mut context = VisualTestContext::from_window(window, cx);
    context.simulate_resize(size(px(720.), px(480.)));
    context.update(|window, cx| {
        window.render_frame(cx);
        let title = window.find("screen-title").bounds();
        assert!(title.size.height < px(40.), "{title:?}");
        // Both ways to make a service are inside the window, beside each other.
        let json = window.find("new-service-json").bounds();
        let form = window.find("new-service").bounds();
        assert!(json.right() <= form.left(), "{json:?} {form:?}");
        // The names before them keep room for a few letters and their arrow,
        // and stay out of each other's way.
        let organisation = window.find("organisation-choice").bounds();
        let project = window.find("project-choice").bounds();
        assert!(organisation.size.width > px(90.), "{organisation:?}");
        assert!(project.size.width > px(90.), "{project:?}");
        assert!(
            organisation.right() <= project.left(),
            "{organisation:?} {project:?}"
        );
        assert!(project.right() <= json.left(), "{project:?} {json:?}");
        assert!(form.right() <= px(720.), "{form:?}");
    });
}

#[gpui_kit::test]
async fn someone_who_is_not_an_admin_learns_who_sees_the_services(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    no_routes(&fixture);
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
    fixture.answer_no_choice();
    fixture.answer_projects();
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
    assert_eq!(common::screen_title(cx, window), "example-api");
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "1 of 4 copies healthy, 1 keeps stopping, 1 without a machine",
            // Ada is not an operator, who alone may list the nodes.
            &format!("Copy 1: healthy. On machine {NODE_ONE}."),
            &format!("Copy 2: starting. On machine {NODE_TWO}. Its machine is starting it."),
            "Copy 3: keeps stopping.",
            "It stopped and was started again, and does not pass its health check.",
            // The limit in the way, and what a copy asks for.
            "1 copy cannot be placed: no machine has enough room left.",
            "Each copy asks for 0.5 CPU, 512 MB memory, 1 GB disk.",
            "error: DATABASE_URL is not set",
        ],
    );
    // What few people need stays closed until it is asked for.
    assert!(!tree.contains("Image ID"), "{tree}");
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

    settings(cx, window, 6);
    click(cx, window, "toggle");
    expect(
        &spoken(cx, window),
        &[
            common::IMAGE,
            "8080 (http)",
            "Port http every 10 seconds. After 3 failures in a row it gets no traffic.",
        ],
    );
}

#[gpui_kit::test]
async fn an_operator_reads_the_names_of_the_nodes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    no_routes(&fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let healthy = vec![copy_report(0, "ready", 0, 0)];
    let steps = Some(vec![placed(0, NODE_ONE)]);
    answer_list(&fixture);
    fixture.answer_no_choice();
    fixture.api.reply(
        "getService",
        ok(running_service(SERVICE, "example-api", 1, healthy, steps)),
    );
    fixture.api.reply("listNodes", ok(common::nodes()));
    fixture.answer_projects();
    visit(cx, window, &shell, service_route());
    let tree = spoken(cx, window);
    expect(&tree, &["Copy 1: healthy. On Node One."]);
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
            "Copy 3: not healthy yet.",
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
            "0 of 3 copies healthy, 3 without a machine",
            "2 copies cannot be placed: no machine has the processor it needs.",
            "The service is made for Intel or AMD, 64-bit. It needs a machine with that processor.",
            "1 copy cannot be placed: the machine is being emptied.",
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

/// Reads the service again, as the refresh does.
fn read_again(cx: &mut TestAppContext, fixture: &Fixture, shell: &Entity<Shell>, service: Value) {
    fixture.answer_empty_history();
    fixture.api.reply("getService", ok(service));
    let service = screen(cx, shell);
    cx.update(|cx| {
        let live = service.read(cx).service().clone();
        live.update(cx, |live, cx| live.reload(cx));
    });
    settle(cx);
}

fn one_copy(state: &str, exits: u64) -> Value {
    running_service(
        SERVICE,
        "example-api",
        1,
        vec![copy_report(0, state, exits, 0)],
        Some(vec![placed(0, NODE_ONE)]),
    )
}

#[gpui_kit::test]
async fn a_copy_that_keeps_stopping_keeps_its_last_error(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut output = one_copy("stopped", 1);
    let tail = |text: &str| json!({ "text": text, "truncated": false });
    output["replicaOutput"] = json!([{ "replica": 0, "state": "exited",
        "members": [{ "member": "web", "stdout": tail(""), "stderr": tail("no port") }] }]);
    let answers = vec![ok(one_copy("stopped", 1)), ok(output)];
    let (window, shell) = on_service(cx, &fixture, answers).await;
    // It is still placed, so its node starts it again.
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "Copy 1: stopped.",
            "It stopped, and will be started again.",
            "no port",
        ],
    );
    assert!(!tree.contains("It is not started again."), "{tree}");

    // The next run knows nothing of the stop.
    read_again(cx, &fixture, &shell, one_copy("not_ready", 0));
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "0 of 1 copy healthy, 1 keeps stopping",
            "Copy 1: keeps stopping.",
            "no port",
        ],
    );
    assert!(!tree.contains("that is normal"), "{tree}");
    read_again(cx, &fixture, &shell, one_copy("ready", 0));
    expect(
        &spoken(cx, window),
        &["1 of 1 copy healthy", "It stopped before.", "no port"],
    );

    // Without a place, its restart policy leaves it as it is.
    let mut suppressed = one_copy("stopped", 1);
    suppressed["replicaSteps"][0]["remotePlacement"] = json!({ "state": "pending" });
    read_again(cx, &fixture, &shell, suppressed);
    expect(&spoken(cx, window), &["It is not started again."]);
}

#[gpui_kit::test]
async fn a_copy_that_starts_for_the_first_time_has_no_last_error(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut output = one_copy("starting", 0);
    output["replicaOutput"] = json!([{ "replica": 0, "state": "tail_gone" }]);
    let answers = vec![ok(one_copy("starting", 0)), ok(output)];
    let (window, _) = on_service(cx, &fixture, answers).await;
    let tree = spoken(cx, window);
    expect(&tree, &["Copy 1: starting.", "Its machine is starting it."]);
    assert!(!tree.contains(words::LAST_ERROR_SECTION), "{tree}");
}

#[gpui_kit::test]
async fn a_copy_that_its_node_lost_is_not_shown_as_healthy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let condition = |reason: &str, message: Option<&str>| {
        let mut condition = json!({ "type": "host_uncertain", "reason": reason });
        if let Some(message) = message {
            condition["message"] = json!(message);
        }
        json!([condition])
    };
    let mut lost = one_copy("ready", 0);
    lost["conditions"] = condition("execution_supervision_lost", Some("Replica 0, permit 1"));
    let (window, shell) = on_service(cx, &fixture, vec![ok(lost.clone()), ok(lost)]).await;
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "0 of 1 copy healthy, 1 not confirmed by its machine",
            "Copy 1: its machine does not answer.",
            "Its machine does not confirm whether it runs.",
        ],
    );
    assert!(!tree.contains("execution_supervision_lost"), "{tree}");

    // Its machine went silent. The API says since when.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut silent = one_copy("uncertain", 0);
    silent["conditions"] = condition("execution_unreported", Some("Replica 0, permit 1"));
    silent["conditions"][0]["since"] = json!(now - 12 * 60 - 5);
    read_again(cx, &fixture, &shell, silent);
    let tree = spoken(cx, window);
    expect(
        &tree,
        &[
            "Copy 1: its machine does not answer.",
            "Not known right now. Its machine last reported 12 minutes ago.",
        ],
    );
    assert!(!tree.contains("execution_unreported"), "{tree}");

    // A condition that no copy says is shown as it is.
    let mut other = one_copy("ready", 0);
    other["conditions"] = condition("later_reason", None);
    read_again(cx, &fixture, &shell, other);
    expect(&spoken(cx, window), &["later_reason"]);
    let mut unsure = one_copy("ready", 0);
    unsure["conditions"] = condition("later_reason", Some("Replica 0, permit 1"));
    read_again(cx, &fixture, &shell, unsure);
    expect(
        &spoken(cx, window),
        &["Its machine is not sure of copy 1 (later_reason)."],
    );
    let mut refused = one_copy("ready", 0);
    refused["conditions"] = condition("no_executor", Some("Replica 0, permit 1"));
    read_again(cx, &fixture, &shell, refused);
    expect(
        &spoken(cx, window),
        &["A machine refused to start copy 1. The log of canaverald on that machine says why."],
    );
}

#[gpui_kit::test]
async fn a_service_says_which_volumes_it_uses(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = one_copy("ready", 0);
    service["spec"]["workload"]["config"]["containers"][0]["volumes"] =
        json!([{ "id": NODE_TWO, "destination": "/data" }]);
    fixture
        .api
        .reply("listVolumes", FakeResponse::problem(403, "forbidden"));
    let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
    settings(cx, window, 4);
    // Where the service finds it, also when the volumes cannot be read.
    let tree = spoken(cx, window);
    expect(&tree, &["/data"]);
    assert!(!tree.contains(NODE_TWO), "{tree}");
    settings(cx, window, 6);
    click(cx, window, "toggle");
    expect(&spoken(cx, window), &[&format!("{NODE_TWO} at /data")]);
}

#[gpui_kit::test]
async fn a_service_shows_its_image_by_name_and_its_variables(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = one_copy("ready", 0);
    let container = &mut service["spec"]["workload"]["config"]["containers"][0];
    container["image"] = common::found_image(json!([]))["image"].clone();
    container["environment"] = json!([{ "name": "LOG_LEVEL", "value": "info" },
                                      { "name": "LONG", "value": "x".repeat(100) }]);
    let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
    settings(cx, window, 6);
    click(cx, window, "toggle");
    let long = format!("LOG_LEVEL=info, LONG={}…", "x".repeat(40));
    let image = "docker.io/library/nginx:1.29 (sha256:0123456789ab)";
    let tree = spoken(cx, window);
    expect(&tree, &[image, &long]);
    assert!(!tree.contains("Image ID"), "{tree}");
}

#[gpui_kit::test]
async fn an_image_that_cannot_be_fetched_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let steps = vec![blocked(0, "images_unresolved")];
    let mut service = running_service(SERVICE, "example-api", 1, Vec::new(), Some(steps));
    service["spec"]["workload"]["config"]["containers"][0]["image"] =
        common::found_image(json!([]))["image"].clone();
    let why = "docker.io/library/nginx: the registry says this image does not exist.";
    service["conditions"] = json!([{ "type": "reference_unresolved",
        "reason": "registry_resolution_unconfirmed", "message": why }]);
    let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
    let tree = spoken(cx, window);
    expect(&tree, &[why]);
    assert!(!tree.contains("registry_resolution_unconfirmed"), "{tree}");
}

#[gpui_kit::test]
async fn a_service_names_its_public_image(cx: &mut TestAppContext) {
    let digest = format!("sha256:{}", "a".repeat(64));
    for (tag, shown) in [(Some("1.29"), ":1.29"), (None, "")] {
        let fixture = Fixture::signed_in();
        let mut service = one_copy("ready", 0);
        let mut image =
            json!({ "registry": "docker.io", "repository": "library/nginx", "digest": digest });
        if let Some(tag) = tag {
            image["tag"] = json!(tag);
        }
        service["spec"]["workload"]["config"]["containers"][0]["image"] = image;
        let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
        settings(cx, window, 6);
        click(cx, window, "toggle");
        let tree = spoken(cx, window);
        expect(
            &tree,
            &[&format!(
                "docker.io/library/nginx{shown} (sha256:{})",
                "a".repeat(12)
            )],
        );
        assert!(!tree.contains("Image ID"), "{tree}");
    }
}

#[gpui_kit::test]
async fn a_service_that_waits_for_an_image_or_an_update_says_what_helps(cx: &mut TestAppContext) {
    let public = json!({ "registry": "docker.io", "repository": "library/nginx",
        "digest": format!("sha256:{}", "a".repeat(64)) });
    let imported = json!({ "id": common::IMAGE });
    for (reason, image, advice) in [
        (
            "images_unresolved",
            &public,
            "that everyone may download it",
        ),
        (
            "images_unresolved",
            &imported,
            "that the operator has added the image",
        ),
        (
            "host_outdated",
            &public,
            "Ask the operator to update Canaveral on the machines.",
        ),
        (
            "internet_access_unavailable",
            &public,
            "no machine has a checked internet connection now",
        ),
        (
            "internet_access_unavailable",
            &public,
            "choose Change and turn off its internet access",
        ),
    ] {
        let fixture = Fixture::signed_in();
        let steps = Some(vec![blocked(0, reason)]);
        let mut service = running_service(SERVICE, "example-api", 1, Vec::new(), steps);
        service["spec"]["workload"]["config"]["containers"][0]["image"] = image.clone();
        let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
        expect(&spoken(cx, window), &[advice]);
    }
}

/// A healthy service with one copy.
fn healthy() -> Value {
    one_copy("ready", 0)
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
async fn the_size_is_changed_on_the_version_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-size");
    let open = dialog(cx, &shell);
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::SERVICE_NOT_CHANGED))
    );
    // It starts at what the service has, which is no step.
    let own = |cx: &mut TestAppContext| {
        let fields = cx.update(|cx| open.read(cx).inside().to_vec());
        [0, 1].map(|field| value(cx, &fields[field]))
    };
    assert_eq!(own(cx), ["0.5", "512 MB"]);
    let fields = cx.update(|cx| open.read(cx).inside().to_vec());
    retype(cx, window, &fields[1], "much");
    cx.update_window(window, |_, window, cx| fields[0].focus(window, cx))
        .unwrap();
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::MEMORY_INVALID))
    );
    assert_eq!(focused(cx, window), form::MEMORY_FIELD);
    assert!(sent(&fixture, "editService").is_empty());
    click(cx, window, "medium");

    // The fields are gone, so a refusal cannot put the focus in one of them.
    fixture.api.reply(
        "editService",
        FakeResponse::problem(403, "permission_denied"),
    );
    cx.update_window(window, |_, window, cx| {
        assert!(!fields[0].is_drawn(window, cx));
    })
    .unwrap();
    let before = focused(cx, window);
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "editService").len(), 1);
    assert_eq!(focused(cx, window), before);

    // A node reported a copy meanwhile, which raises the version: the service
    // is read again, and the same form is sent on the new version.
    click(cx, window, "more");
    click(cx, window, "more");
    expect(&spoken(cx, window), &["Copies: 3"]);
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    let mut newer = healthy();
    newer["version"] = json!(7);
    fixture.api.reply("getService", ok(newer.clone()));
    fixture.api.reply("editService", ok(newer.clone()));
    fixture.api.reply("getService", ok(newer));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));

    let edits = sent(&fixture, "editService");
    let versions: Vec<_> = edits.iter().map(|edit| edit.expected_version).collect();
    assert_eq!(versions, [Some(6), Some(6), Some(7)]);
    assert_ne!(edits[1].operation_id, edits[2].operation_id);
    assert_eq!(edits[1].body, edits[2].body);
    let mut spec = healthy()["spec"].clone();
    spec["workload"]["config"]["replicas"] = json!(3);
    let resources = &mut spec["workload"]["config"]["containers"][0]["resources"];
    resources["cpuMillicores"] = json!(1000);
    resources["memoryBytes"] = json!(1_073_741_824);
    assert_eq!(edits[2].body, json!({ "spec": spec }));
}

#[gpui_kit::test]
async fn a_size_is_held_against_the_machines_only_when_it_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("getMe", ok(common::operator()));
    fixture.answer_no_choice();
    no_routes(&fixture);
    answer_list(&fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    // The machine became too small for what the service has.
    let mut machines = common::machines(1);
    machines["items"][0]["cluster"]["budgets"]["permanent"]["cpuMillicores"] = json!(400);
    fixture.api.reply("listNodes", ok(machines));
    fixture.api.reply("getService", ok(healthy()));
    fixture
        .api
        .reply("listOrganisations", ok(common::organisations()));
    fixture.answer_projects();
    visit(cx, window, &shell, service_route());
    settle(cx);
    change(cx, window, "change-size");
    let medium = format!("Medium, 1 CPU, 1 GB, {}", form::TOO_LARGE);
    expect(&spoken(cx, window), &["Small, 0.25 CPU, 256 MB", &medium]);
    let open = dialog(cx, &shell);
    click(cx, window, "more");
    let field = cx.update(|cx| open.read(cx).inside()[0].clone());
    retype(cx, window, &field, "0.6");
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::NO_MACHINE_FITS))
    );
    assert!(sent(&fixture, "editService").is_empty());

    // Another number of copies is no reason to refuse it.
    retype(cx, window, &field, "0.5");
    fixture.api.reply("editService", ok(healthy()));
    fixture.api.reply("getService", ok(healthy()));
    answer_list(&fixture);
    press(cx, window, &["enter"]);
    assert!(!dialog_open(cx, window));
    let mut spec = healthy()["spec"].clone();
    spec["workload"]["config"]["replicas"] = json!(2);
    assert_eq!(sent(&fixture, "editService")[0].body["spec"], spec);
}

#[gpui_kit::test]
async fn several_containers_are_held_against_the_machines_together(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply("getMe", ok(common::operator()));
    fixture.answer_no_choice();
    no_routes(&fixture);
    answer_list(&fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    // Each of the two is too large for the machine by itself. The first asks
    // for no memory, which is nothing that can be typed.
    let mut service = healthy();
    let containers = &mut service["spec"]["workload"]["config"]["containers"];
    containers[0]["resources"]["cpuMillicores"] = json!(3000);
    containers[0]["resources"]["memoryBytes"] = json!(0);
    let mut proxy = containers[0].clone();
    proxy["name"] = json!("proxy");
    proxy["ports"] = json!([]);
    proxy["healthCheck"] = Value::Null;
    containers.as_array_mut().unwrap().push(proxy);
    let mut machines = common::machines(1);
    machines["items"][0]["cluster"]["budgets"]["permanent"]["cpuMillicores"] = json!(2000);
    fixture.api.reply("listNodes", ok(machines));
    fixture.api.reply("getService", ok(service.clone()));
    fixture
        .api
        .reply("listOrganisations", ok(common::organisations()));
    fixture.answer_projects();
    visit(cx, window, &shell, service_route());
    settle(cx);
    change(cx, window, "change-size");
    // A size can be chosen for each all the same.
    let said = spoken(cx, window);
    assert!(!said.contains("Small, 0.25 CPU, 256 MB, "), "{said}");
    expect(&said, &["the largest machine a container takes"]);
    let open = dialog(cx, &shell);
    let fields = cx.update(|cx| open.read(cx).inside().to_vec());
    retype(cx, window, &fields[0], "0.5");
    press(cx, window, &["enter"]);
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::NO_MACHINE_FITS)),
        "the other is still too large"
    );
    retype(cx, window, &fields[2], "0.25");
    fixture.api.reply("editService", ok(service.clone()));
    fixture.api.reply("getService", ok(service.clone()));
    answer_list(&fixture);
    press(cx, window, &["enter"]);
    assert!(!dialog_open(cx, window));
    // The memory that nobody changed is still none.
    let mut spec = service["spec"].clone();
    let containers = &mut spec["workload"]["config"]["containers"];
    containers[0]["resources"]["cpuMillicores"] = json!(500);
    containers[1]["resources"]["cpuMillicores"] = json!(250);
    assert_eq!(sent(&fixture, "editService")[0].body["spec"], spec);
}

#[gpui_kit::test]
async fn a_size_that_cannot_be_read_comes_into_view(cx: &mut TestAppContext) {
    use gpui_kit::{px, size, VisualTestContext};

    let fixture = Fixture::signed_in();
    let mut service = healthy();
    let containers = &mut service["spec"]["workload"]["config"]["containers"];
    let mut proxy = containers[0].clone();
    proxy["name"] = json!("proxy");
    containers.as_array_mut().unwrap().push(proxy);
    let (window, shell) = on_service(cx, &fixture, vec![ok(service)]).await;
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    change(cx, window, "change-size");
    let open = dialog(cx, &shell);
    let fields = cx.update(|cx| open.read(cx).inside().to_vec());
    for (from, wrong) in [(0, 3), (3, 0)] {
        let kept = value(cx, &fields[wrong]);
        retype(cx, window, &fields[wrong], "much");
        cx.update_window(window, |_, window, cx| fields[from].focus(window, cx))
            .unwrap();
        press(cx, window, &["enter"]);
        cx.update_window(window, |_, window, cx| {
            assert!(fields[wrong].is_focused(window, cx));
        })
        .unwrap();
        assert_eq!(common::walk::hidden_focus(cx, window), None);
        retype(cx, window, &fields[wrong], &kept);
    }
}

#[gpui_kit::test]
async fn a_service_with_a_volume_stays_at_one_copy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = healthy();
    service["spec"]["workload"]["config"]["containers"][0]["volumes"] =
        json!([{ "id": NODE_TWO, "destination": "/data" }]);
    fixture.api.reply("listVolumes", ok(common::volumes()));
    let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
    change(cx, window, "change-size");
    expect(&spoken(cx, window), &[form::ONE_COPY]);
    click(cx, window, "more");
    expect(&spoken(cx, window), &["Copies: 1"]);
}

#[gpui_kit::test]
async fn stop_names_its_service_and_starts_at_cancel(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
    let running = healthy();
    let (window, shell) = on_service(cx, &fixture, vec![ok(running.clone())]).await;
    settings(cx, window, 7);
    // Someone reaches the button with the keyboard. A click leaves the focus.
    let buttons = walk::buttons(&walk::Tree::read(cx, window));
    let stop = buttons.iter().find(|button| button.name == words::STOP);
    assert!(walk::go_to(cx, window, stop.expect("it can be stopped")));
    press(cx, window, &["enter"]);
    let kept = "Kept: its settings, its number of copies, and its volumes with their data.";
    expect(&spoken(cx, window), &[words::STOP_INTRO, kept]);
    assert_eq!(focused(cx, window), "Cancel");
    let confirmation = dialog(cx, &shell);
    cx.update(|cx| assert_eq!(confirmation.read(cx).note()[0], "example-api"));
    assert!(!cx.update(|cx| confirmation.read(cx).is_destructive()));
    press(cx, window, &["enter"]);
    assert!(!dialog_open(cx, window));
    assert!(
        sent(&fixture, "editService").is_empty(),
        "repeating Enter cancels"
    );
    press(cx, window, &["enter"]);

    let mut stopping = running.clone();
    stopping["spec"]["workload"]["config"]["stopped"] = json!(true);
    stopping.as_object_mut().unwrap().remove("replicaSteps");
    stopping["conditions"] = common::stopping_service()["conditions"].clone();
    let why = "1 copy still has to stop. Waiting for contact with its node to confirm it.";
    fixture.api.reply("editService", ok(stopping.clone()));
    fixture.api.reply("getService", ok(stopping.clone()));
    answer_list(&fixture);
    click(cx, window, "submit");
    // What was there stays until the change is read, so the button that was
    // pressed is there still, and has the focus again.
    assert_eq!(focused(cx, window), words::START);
    let mut spec = running["spec"].clone();
    spec["workload"]["config"]["stopped"] = json!(true);
    let sent_spec = |edit: usize| sent(&fixture, "editService")[edit].body.clone();
    assert_eq!(sent_spec(0), json!({ "spec": spec }));
    fixture.answer_empty_history();
    click(cx, window, "Deployments");
    let tree = spoken(cx, window);
    expect(&tree, &[r#""Stopping""#, "Copy 1: stopping.", why]);
    assert!(!tree.contains("healthy"), "{tree}");

    // A node out of contact may still run it, so nobody knows that none runs.
    let mut stopped = stopping.clone();
    stopped["observed"] = json!([]);
    read_again(cx, &fixture, &shell, stopped.clone());
    let tree = spoken(cx, window);
    expect(&tree, &[r#""Stopping""#, words::NO_COPY_REPORTED, why]);
    assert!(!tree.contains(words::NO_COPY), "{tree}");

    stopped["conditions"] = common::stopped_service()["conditions"].clone();
    read_again(cx, &fixture, &shell, stopped.clone());
    let tree = spoken(cx, window);
    let since = "Stopped since 15 December 2025, 00:00 UTC";
    let said = "Stopped on request. Its settings and volumes are kept.";
    expect(&tree, &[since, words::NO_COPY, said]);
    assert!(!tree.contains("healthy"), "{tree}");

    // What is changed now waits for the start.
    for (what, intro) in [
        ("change-size", words::SIZE_LATER_INTRO),
        ("change-internet", words::INTERNET_LATER),
        ("change-container-0", words::CONTAINER_LATER_INTRO),
    ] {
        change(cx, window, what);
        expect(&spoken(cx, window), &[intro]);
        press(cx, window, &["escape"]);
    }

    // A start that the project has no room for says so, and can be sent again.
    settings(cx, window, 7);
    click(cx, window, "stop-or-start");
    expect(&spoken(cx, window), &["example-api gets 1 copy again."]);
    let full = FakeResponse::problem(409, "permanent_quota");
    fixture.api.reply("editService", full);
    click(cx, window, "submit");
    assert!(dialog_open(cx, window));
    fixture.api.reply("editService", ok(running.clone()));
    fixture.api.reply("getService", ok(running));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    spec["workload"]["config"]["stopped"] = json!(false);
    assert_eq!(sent_spec(2), json!({ "spec": spec }));
    expect(&spoken(cx, window), &["1 of 1 copy healthy"]);
}

#[gpui_kit::test]
async fn internet_access_is_turned_on_and_off_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let running = healthy();
    let (window, _) = on_service(cx, &fixture, vec![ok(running.clone())]).await;
    assert!(!spoken(cx, window).contains(panel::INTERNET));
    settings(cx, window, 2);
    click(cx, window, "change");
    let off = "Internet access. Off. It reaches only its own project.";
    expect(&spoken(cx, window), &[off]);
    click(cx, window, "change-internet");
    let intro = [
        words::INTERNET_ON_INTRO,
        form::INTERNET_HELP,
        // Without a machine that can take it, a healthy service goes down.
        "the service is down until one has",
    ];
    expect(&spoken(cx, window), &intro);
    assert!(sent(&fixture, "editService").is_empty(), "it asks first");

    let with = |service: &Value, on: bool| {
        let mut spec = service["spec"].clone();
        spec["workload"]["config"]["internetAccess"] = json!(on);
        spec
    };
    let mut before = running.clone();
    for (index, on) in [true, false].into_iter().enumerate() {
        let version = before["version"].as_u64().unwrap();
        let mut reported = before.clone();
        reported["version"] = json!(version + 1);
        fixture.api.reply(
            "editService",
            FakeResponse::problem(412, "version_conflict"),
        );
        fixture.api.reply("getService", ok(reported));
        let mut after = running.clone();
        // The API leaves it out when it is off.
        if on {
            after["spec"] = with(&running, true);
        }
        after["version"] = json!(version + 2);
        after["generation"] = json!(before["generation"].as_u64().unwrap() + 1);
        after["observed"][0]["generation"] = after["generation"].clone();
        fixture.api.reply("editService", ok(after.clone()));
        fixture.api.reply("getService", ok(after.clone()));
        answer_list(&fixture);
        click(cx, window, "submit");
        assert!(!dialog_open(cx, window));
        let body = json!({ "spec": with(&running, on) });
        let edits = sent(&fixture, "editService");
        let [first, retry] = &edits[index * 2..] else {
            panic!("each confirmation sends a write and one retry");
        };
        assert_eq!(first.expected_version, Some(version));
        assert_eq!(retry.expected_version, Some(version + 1));
        assert!(first.operation_id.is_some() && retry.operation_id.is_some());
        assert_ne!(first.operation_id, retry.operation_id);
        assert_eq!(first.body, body);
        assert_eq!(retry.body, body);
        assert_eq!(spoken(cx, window).contains(panel::INTERNET), on);
        before = after;
        if on {
            change(cx, window, "change-internet");
            let tree = spoken(cx, window);
            expect(
                &tree,
                &[words::INTERNET_OFF_INTRO, words::INTERNET_OFF_STOPS],
            );
            assert!(!tree.contains("the service is down"), "{tree}");
        }
    }
}

#[gpui_kit::test]
async fn an_edit_is_not_sent_again_on_different_settings(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-internet");
    let mut different = healthy();
    different["version"] = json!(7);
    different["spec"]["future"] = json!({ "kept": true });
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    for _ in 0..2 {
        fixture.api.reply("getService", ok(different.clone()));
    }
    answer_list(&fixture);
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "editService").len(), 1);
    assert!(dialog_open(cx, window));
    expect(&spoken(cx, window), &[errors::SERVICE_MOVED.what.as_ref()]);
}

#[gpui_kit::test]
async fn a_service_edit_stops_after_three_report_conflicts(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-internet");
    for version in 7..=9 {
        let mut reported = healthy();
        reported["version"] = json!(version);
        fixture.api.reply(
            "editService",
            FakeResponse::problem(412, "version_conflict"),
        );
        fixture.api.reply("getService", ok(reported));
    }
    answer_list(&fixture);
    click(cx, window, "submit");
    let edits = sent(&fixture, "editService");
    assert_eq!(
        edits
            .iter()
            .map(|edit| edit.expected_version)
            .collect::<Vec<_>>(),
        [Some(6), Some(7), Some(8)]
    );
    let operations = edits
        .iter()
        .map(|edit| edit.operation_id.expect("each write has an operation"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(operations.len(), 3);
    assert!(edits.iter().all(|edit| edit.body == edits[0].body));
    assert!(dialog_open(cx, window));
    expect(&spoken(cx, window), &[errors::SERVICE_MOVED.what.as_ref()]);
}

#[gpui_kit::test]
async fn a_lost_answer_to_a_service_edit_keeps_its_operation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-internet");
    fixture.api.disconnect("editService");
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    fixture.api.reply("getService", ok(healthy()));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(dialog_open(cx, window));
    assert_eq!(sent(&fixture, "getService").len(), 2);
    let edits = sent(&fixture, "editService");
    assert_eq!(edits.len(), 2);
    assert!(edits[0].operation_id.is_some());
    assert_eq!(edits[0].operation_id, edits[1].operation_id);
    assert_eq!(edits[0].expected_version, edits[1].expected_version);
    assert_eq!(edits[0].body, edits[1].body);
}

#[gpui_kit::test]
async fn a_lost_second_answer_retries_the_revised_operation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-internet");
    let mut newer = healthy();
    newer["version"] = json!(7);
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    fixture.api.reply("getService", ok(newer.clone()));
    fixture.api.reply("getService", ok(newer.clone()));
    fixture.api.disconnect("editService");
    fixture.api.disconnect("editService");
    answer_list(&fixture);
    click(cx, window, "submit");
    let open = dialog(cx, &shell);
    assert!(matches!(stage(cx, &open), Stage::Uncertain(_)));
    let edits = sent(&fixture, "editService");
    assert_eq!(edits.len(), 3);
    assert_ne!(edits[0].operation_id, edits[1].operation_id);
    assert_eq!(edits[1].operation_id, edits[2].operation_id);
    assert_eq!(edits[2].expected_version, Some(7));

    newer["version"] = json!(8);
    newer["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    fixture.api.reply("editService", ok(newer.clone()));
    fixture.api.reply("getService", ok(newer));
    answer_list(&fixture);
    click(cx, window, "retry");
    let edits = sent(&fixture, "editService");
    assert_eq!(edits.len(), 4);
    assert_eq!(edits[3].operation_id, edits[1].operation_id);
    assert_eq!(edits[3].expected_version, Some(7));
    assert_eq!(edits[3].body, edits[1].body);
}

#[gpui_kit::test]
async fn signing_out_during_the_version_read_prevents_resending(cx: &mut TestAppContext) {
    use canaveral_console::api::Session;

    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    change(cx, window, "change-internet");
    fixture.api.reply(
        "editService",
        FakeResponse::problem(412, "version_conflict"),
    );
    let reading = fixture.api.reply_later("getService");
    click_held(cx, window, "submit", (&fixture, 2));
    assert_eq!(sent(&fixture, "editService").len(), 1);

    let signing_out = fixture.api.reply_later("signOut");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.sign_out(cx)));
    let mut newer = healthy();
    newer["version"] = json!(7);
    fixture.api.reply("editService", ok(newer.clone()));
    reading.send(ok(newer));
    for _ in 0..2_000 {
        cx.run_until_parked();
        if !sent(&fixture, "signOut").is_empty() && cx.update(|cx| bridge::pending(cx)) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(sent(&fixture, "signOut").len(), 1);
    assert_eq!(sent(&fixture, "editService").len(), 1);
    signing_out.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    assert_eq!(sent(&fixture, "editService").len(), 1);
}

#[gpui_kit::test]
async fn a_service_is_restarted_in_one_step(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 7);
    click(cx, window, "restart");
    let kept = "Kept: its settings, and its volumes with their data.";
    expect(&spoken(cx, window), &[words::RESTART_INTRO, kept]);
    assert!(sent(&fixture, "restartService").is_empty(), "it asks first");
    // A failure says what helps, and leaves the dialog open. The service is
    // read again, because it may not be as it is shown.
    for (status, code, said) in [
        (404, "not_found", errors::NO_RESTART),
        (409, "permanent_busy", errors::RESTART_NOT_RUNNING),
        (412, "version_conflict", errors::RESTART_MOVED),
    ] {
        let refused = FakeResponse::problem(status, code);
        fixture.api.reply("restartService", refused);
        fixture.api.reply("getService", ok(healthy()));
        answer_list(&fixture);
        let before = reads(&fixture);
        click(cx, window, "submit");
        let open = dialog(cx, &shell);
        assert_eq!(stage(cx, &open), Stage::Editing(Some(said)));
        assert_eq!(reads(&fixture), before + 1, "{code}");
    }
    let answer = json!({ "version": 9 });
    fixture.api.reply("restartService", ok(answer));
    fixture.api.reply("getService", ok(healthy()));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    let restarts = sent(&fixture, "restartService");
    assert_eq!((restarts.len(), restarts[3].expected_version), (4, None));
    assert!(sent(&fixture, "editService").is_empty());
}

/// Opens the dialog of a restart, has it `refused` because the service is as in
/// `now`, and closes it. The screen then shows how the service is.
async fn restart_too_late(
    cx: &mut TestAppContext,
    refused: FakeResponse,
    now: FakeResponse,
) -> String {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 7);
    click(cx, window, "restart");
    fixture.api.reply("restartService", refused);
    fixture.api.reply("getService", now);
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(dialog_open(cx, window));
    press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
    // The button that had the focus is gone, and keys still work.
    assert_ne!(focused(cx, window), "");
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::RESTART), "{tree}");
    tree
}

#[gpui_kit::test]
async fn a_restart_of_a_service_that_was_stopped_shows_that(cx: &mut TestAppContext) {
    let mut stopped = healthy();
    stopped["spec"]["workload"]["config"]["stopped"] = json!(true);
    stopped["observed"] = json!([]);
    stopped["conditions"] = common::stopped_service()["conditions"].clone();
    let busy = FakeResponse::problem(409, "permanent_busy");
    let tree = restart_too_late(cx, busy, ok(stopped)).await;
    expect(&tree, &[words::START]);
}

#[gpui_kit::test]
async fn a_restart_of_a_service_that_was_removed_shows_that(cx: &mut TestAppContext) {
    let gone = || FakeResponse::problem(404, "not_found");
    let tree = restart_too_late(cx, gone(), gone()).await;
    expect(
        &tree,
        &["This no longer exists, or your account cannot see it."],
    );
}

#[gpui_kit::test]
async fn a_service_without_running_copies_has_no_restart(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut stopped = healthy();
    stopped["spec"]["workload"]["config"]["stopped"] = json!(true);
    stopped["observed"] = json!([]);
    stopped["conditions"] = common::stopped_service()["conditions"].clone();
    let (window, _) = on_service(cx, &fixture, vec![ok(stopped)]).await;
    settings(cx, window, 7);
    let tree = spoken(cx, window);
    expect(&tree, &[words::START]);
    assert!(!tree.contains(words::RESTART), "{tree}");
}

#[gpui_kit::test]
async fn a_service_that_cannot_be_read_after_a_change_is_not_shown_as_before(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 7);
    click(cx, window, "stop-or-start");
    fixture.api.reply("editService", ok(healthy()));
    let failed = FakeResponse::problem(403, "permission_denied");
    fixture.api.reply("getService", failed);
    answer_list(&fixture);
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    let tree = spoken(cx, window);
    assert!(!tree.contains("healthy"), "{tree}");
    let screen = screen(cx, &shell);
    cx.update(|cx| assert!(screen.read(cx).shown(cx).is_none()));
}

#[gpui_kit::test]
async fn stopping_a_service_does_not_restore_saved_settings_from_before_the_change(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    let other = cx
        .update(|cx| canaveral_console::api::live::service(id(LAB), id(PROJECT), id(SERVICE), cx));
    settle(cx);
    fixture.api.reply("getService", ok(healthy()));
    cx.update(|cx| other.update(cx, |live, cx| live.reload(cx)));
    settle(cx);
    let before = sent(&fixture, "getService").len();
    click(cx, window, "Settings");
    scroll_settings_to(cx, window, "stop-or-start");
    click(cx, window, "stop-or-start");
    let mut stopped = healthy();
    stopped["version"] = json!(9);
    stopped["spec"]["workload"]["config"]["stopped"] = json!(true);
    fixture.api.reply("editService", ok(stopped.clone()));
    fixture.api.reply("getService", ok(stopped));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "getService").len(), before + 1);
    expect(&spoken(cx, window), &[words::START]);
}

/// Clicks `id` and waits until the service was asked for `reads` times and only one
/// answer is still to come: the last of them, which the test holds back.
fn click_held(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: &'static str,
    (fixture, reads): (&Fixture, usize),
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    for _ in 0..5_000 {
        cx.run_until_parked();
        // A change that was just sent is an answer to come too.
        let asked = sent(fixture, "getService").len();
        if asked == reads && cx.update(|cx| bridge::pending(cx)) == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the service is not read again, or other answers are still to come");
}

#[gpui_kit::test]
async fn a_service_stays_on_screen_when_it_is_read_again_twice(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 7);
    // With the keyboard, which leaves the focus on the button.
    let buttons = walk::buttons(&walk::Tree::read(cx, window));
    let stop = buttons.iter().find(|button| button.name == words::STOP);
    assert!(walk::go_to(cx, window, stop.expect("it can be stopped")));
    press(cx, window, &["enter"]);
    // Another version is there meanwhile, so the service is read again. That
    // answer takes long, and the change is sent again before it comes.
    let conflict = FakeResponse::problem(412, "version_conflict");
    fixture.api.reply("editService", conflict);
    fixture.api.reply("getService", ok(healthy()));
    let first = fixture.api.reply_later("getService");
    answer_list(&fixture);
    click_held(cx, window, "submit", (&fixture, 3));
    assert!(dialog_open(cx, window));

    let mut stopping = healthy();
    stopping["version"] = json!(9);
    stopping["spec"]["workload"]["config"]["stopped"] = json!(true);
    fixture.api.reply("editService", ok(stopping.clone()));
    let second = fixture.api.reply_later("getService");
    answer_list(&fixture);
    click_held(cx, window, "submit", (&fixture, 3));
    assert!(!dialog_open(cx, window));
    assert_eq!(sent(&fixture, "editService").len(), 2);
    assert_eq!(
        focused(cx, window),
        format!("{}. {}", words::STOP, panel::CHANGE_LOADING)
    );
    let tree = spoken(cx, window);
    expect(&tree, &["1 of 1 copy healthy", words::STOP]);
    assert!(!tree.contains(panel::READING_AGAIN), "{tree}");

    // The change knows version 9. An older response still in flight cannot
    // put its different spec on screen when it completes.
    let mut previous = healthy();
    previous["version"] = json!(8);
    previous["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    first.send(ok(previous));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if sent(&fixture, "getService").len() == 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(sent(&fixture, "getService").len(), 4);
    assert!(!spoken(cx, window).contains(panel::INTERNET));
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    let tree = spoken(cx, window);
    expect(&tree, &["1 of 1 copy healthy", panel::READING_AGAIN]);
    // Nothing is changed on what is no longer known to be so.
    click_held(cx, window, "stop-or-start", (&fixture, 4));
    assert!(!dialog_open(cx, window));

    second.send(ok(stopping));
    settle(cx);
    let tree = spoken(cx, window);
    expect(&tree, &[words::START]);
    assert!(!tree.contains(panel::READING_AGAIN), "{tree}");
    settings(cx, window, 7);
    click(cx, window, "stop-or-start");
    assert!(dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_change_is_sent_on_the_newest_version_with_the_same_settings(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    // A copy restarts while the dialog is open.
    settings(cx, window, 8);
    click(cx, window, "remove");
    let mut newer = healthy();
    newer["version"] = json!(8);
    read_again(cx, &fixture, &shell, newer.clone());
    fixture.api.reply(
        "deleteService",
        FakeResponse::problem(409, "parent_not_empty"),
    );
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "deleteService")[0].expected_version, Some(8));
    press(cx, window, &["escape"]);

    // Someone changes the settings, or gives the service to a stack.
    let mut edited = newer.clone();
    edited["spec"]["workload"]["config"]["replicas"] = json!(2);
    let mut given = edited.clone();
    given["managedBy"] = json!({ "kind": "stack", "id": NODE_TWO });
    for other in [edited, given] {
        change(cx, window, "change-size");
        let open = dialog(cx, &shell);
        click(cx, window, "small");
        read_again(cx, &fixture, &shell, other);
        click(cx, window, "submit");
        assert_eq!(
            stage(cx, &open),
            Stage::Editing(Some(errors::REOPEN_CHANGED))
        );
        press(cx, window, &["escape"]);
    }
    assert!(sent(&fixture, "editService").is_empty());
}

#[gpui_kit::test]
async fn a_change_of_a_service_of_a_stack_says_what_it_does_to_the_stack(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = healthy();
    service["managedBy"] = json!({ "kind": "stack", "id": NODE_TWO });
    let (window, shell) = on_service(cx, &fixture, vec![ok(service)]).await;
    let warning = "After a change here it cannot change the service any more";
    settings(cx, window, 6);
    click(cx, window, "toggle");
    for button in ["change-size", "change-container-0", "edit-json"] {
        match button {
            "edit-json" => click_technical_action(cx, window, button),
            button => change(cx, window, button),
        }
        expect(
            &spoken(cx, window),
            &["A stack file manages this service.", warning],
        );
        press(cx, window, &["escape"]);
    }
    read_again(cx, &fixture, &shell, healthy());
    change(cx, window, "change-size");
    assert!(!spoken(cx, window).contains(warning));
}

#[gpui_kit::test]
async fn what_copies_with_other_settings_wrote_is_not_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let tail = |text: &str| json!({ "text": text, "truncated": false });
    let mut output = one_copy("stopped", 1);
    output["replicaOutput"] = json!([{ "replica": 0, "state": "exited",
        "members": [{ "member": "web", "stdout": tail(""), "stderr": tail("no port") }] }]);
    let answers = vec![ok(one_copy("stopped", 1)), ok(output)];
    let (window, shell) = on_service(cx, &fixture, answers).await;
    expect(&spoken(cx, window), &["no port"]);
    // Someone corrects the settings, and the first run with them starts.
    let mut fixed = one_copy("not_ready", 0);
    let generation = fixed["generation"].as_u64().unwrap() + 1;
    fixed["generation"] = json!(generation);
    fixed["observed"][0]["generation"] = json!(generation);
    read_again(cx, &fixture, &shell, fixed);
    let tree = spoken(cx, window);
    expect(&tree, &["Copy 1: not healthy yet."]);
    assert!(!tree.contains("no port"), "{tree}");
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
    let (window, shell) = on_service(cx, &fixture, vec![ok(service.clone())]).await;
    change(cx, window, "change-container-1");
    expect(&spoken(cx, window), &["Container proxy"]);
    let open = dialog(cx, &shell);
    // The other container has this port.
    fill(cx, window, &open, 0, "admin 8080");
    click(cx, window, "submit");
    assert_eq!(stage(cx, &open), Stage::Editing(Some(errors::PORTS_TWICE)));

    fill(cx, window, &open, 0, "admin 9001");
    fill(cx, window, &open, 1, "admin");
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
    changed["ports"][0]["port"] = json!(9001);
    changed["healthCheck"] = json!({ "port": "admin", "intervalSeconds": 10, "timeoutSeconds": 5,
                                     "failureThreshold": 3 });
    assert_eq!(edits[0].body, json!({ "spec": spec }));
    press(cx, window, &["escape"]);

    // Each has a size of its own, and Enter in a field sends the form.
    change(cx, window, "change-size");
    expect(
        &spoken(cx, window),
        &[
            "Container web gets in each copy",
            "Container proxy gets in each copy",
        ],
    );
    // The fields of one are told apart from those of the other.
    assert_eq!(walk::problems(cx, window), Vec::<String>::new());
    let open = dialog(cx, &shell);
    let field = cx.update(|cx| open.read(cx).inside()[2].clone());
    retype(cx, window, &field, "0.25");
    fixture.api.reply("editService", ok(service.clone()));
    fixture.api.reply("getService", ok(service.clone()));
    answer_list(&fixture);
    press(cx, window, &["enter"]);
    assert!(!dialog_open(cx, window));
    let mut spec = service["spec"].clone();
    spec["workload"]["config"]["containers"][1]["resources"]["cpuMillicores"] = json!(250);
    assert_eq!(sent(&fixture, "editService")[1].body["spec"], spec);
}

#[gpui_kit::test]
async fn a_removal_says_what_is_lost_and_goes_back_to_the_list(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 8);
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
    fixture.answer_no_choice();
    fixture.answer_projects();
    visit(cx, window, &shell, service_route());
    expect(&spoken(cx, window), &["Being removed, 1 copy left"]);
    settings(cx, window, 2);
    click(cx, window, "change");
    assert!(!spoken(cx, window).contains(panel::CHANGES));
    settings(cx, window, 8);
    click(cx, window, "remove");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_service_is_created_edited_and_managed_as_json(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_service(cx, &fixture, vec![ok(healthy())]).await;
    settings(cx, window, 6);
    click(cx, window, "toggle");
    click_technical_action(cx, window, "edit-json");
    let open = dialog(cx, &shell);
    let mut spec = healthy()["spec"].clone();
    let mut invalid = spec.clone();
    invalid["name"] = json!("name with a space");
    fill(cx, window, &open, 0, &invalid.to_string());
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &open),
        Stage::Editing(Some(errors::SERVICE_NAME_INVALID))
    );
    assert!(sent(&fixture, "editService").is_empty());
    assert_eq!(
        common::focused(cx, window),
        canaveral_console::model::text::permanent::SPEC_JSON
    );
    spec["later"] = json!({ "kept": true });
    // What is taken out has to go, and an edit keeps what it leaves out.
    spec.as_object_mut().unwrap().remove("future");
    fill(cx, window, &open, 0, &spec.to_string());
    spec["future"] = Value::Null;
    fixture.api.reply("editService", ok(healthy()));
    fixture.api.reply("getService", ok(healthy()));
    answer_list(&fixture);
    click(cx, window, "submit");
    assert_eq!(sent(&fixture, "editService")[0].body["spec"], spec);

    click_technical_action(cx, window, "manage");
    fixture.api.reply("manageService", ok(healthy()));
    fixture.api.reply("getService", ok(healthy()));
    answer_list(&fixture);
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
    answer_list(&fixture);
    let read = sent(&fixture, "listServices").len();
    click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "createService")[0].body,
        json!({ "spec": spec })
    );
    assert_eq!(sent(&fixture, "listServices").len(), read + 1);
}

#[gpui_kit::test]
async fn the_use_of_a_service_is_not_read_while_another_screen_is_open(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    visit(cx, window, &shell, service_route());
    click(cx, window, "Metrics");
    let reads = || sent(&fixture, "getServiceMetrics").len();
    let wait = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(10));
        settle(cx);
    };
    assert_eq!(reads(), 1);
    wait(cx);
    assert_eq!(reads(), 2);
    let number = "busiest copy";
    expect(&spoken(cx, window), &[number]);

    // Leaving the screen cancels its next read, even if it showed the last answer.
    visit(cx, window, &shell, Route::Connection);
    for _ in 0..4 {
        wait(cx);
        assert_eq!(reads(), 2);
    }
    // It catches up at once while it shows the last reading.
    let tree = cx
        .update_window(window, |_, window, cx| {
            shell.update(cx, |shell, cx| shell.go_to(service_route(), window, cx));
            window.render_frame(cx);
            window.debug_a11y_tree_json().unwrap()
        })
        .unwrap();
    assert!(
        tree.contains(number),
        "the last reading is available: {tree}"
    );
    settle(cx);
    expect(&spoken(cx, window), &[number]);
    assert_eq!(reads(), 3);
}

#[cfg(feature = "daemon-integration")]
#[path = "services/installed.rs"]
mod installed;

#[gpui_kit::test]
async fn the_settings_index_reveals_its_heading_on_the_own_screen(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(common::healthy_service())]).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    click_far(cx, window, "Settings");
    let tree = walk::Tree::read(cx, window);
    let index = walk::buttons(&tree)
        .into_iter()
        .find(|button| button.element.contains("settings-index"))
        .expect("the Settings index is offered");
    assert!(
        walk::go_to(cx, window, &index),
        "Tab reaches the Settings index"
    );
    assert_eq!(walk::hidden_focus(cx, window), None);
    press(cx, window, &["enter"]);
    let mut at_remove = false;
    for _ in 0..12 {
        let tree = walk::Tree::read(cx, window);
        if tree.nodes.iter().any(|node| {
            node.role == "MenuItem" && node.selected && node.name == panel::SETTING_NAMES[8]
        }) {
            at_remove = true;
            break;
        }
        press(cx, window, &["down"]);
    }
    assert!(
        at_remove,
        "the menu should reach Remove: {}",
        spoken(cx, window)
    );
    press(cx, window, &["enter"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let heading = window
            .find_all_by_role(gpui_kit::Role::Heading)
            .into_iter()
            .find(|heading| heading.focused() == Some(true))
            .expect("focus moved to a setting heading");
        assert_eq!(
            heading.label(),
            Some(canaveral_console::service_panel::model::text::SETTING_NAMES[8])
        );
        assert!(heading.visible());
    })
    .unwrap();
    press(cx, window, &["tab"]);
    assert_eq!(focused(cx, window), words::REMOVE);
    press(cx, window, &["enter"]);
    assert!(dialog_open(cx, window));
}

#[gpui_kit::test]
async fn standalone_logs_show_the_service_name_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(common::healthy_service())]).await;
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::sample_logs()),
    );
    click(cx, window, "Logs");
    assert!(spoken(cx, window).contains("Log lines"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let names = window
            .find_all_by_role(gpui_kit::Role::Heading)
            .into_iter()
            .filter(|heading| heading.visible() && heading.label() == Some("example-api"))
            .count();
        assert_eq!(names, 1);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_trackpad_scrolls_nested_service_settings_at_both_sizes(cx: &mut TestAppContext) {
    use gpui_kit::ElementId;

    for (width, height, section, action) in
        [(1536., 1080., 0, "remove"), (1240., 800., 6, "edit-json")]
    {
        let fixture = Fixture::signed_in();
        let (window, _) = on_service(cx, &fixture, vec![ok(common::healthy_service())]).await;
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        settings(cx, window, section);
        if action == "edit-json" {
            click(cx, window, "toggle");
        }
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(!window.find(action).visible());
        })
        .unwrap();
        scroll_settings_to(cx, window, action);
        cx.update_window(window, |_, window, cx| {
            use canaveral_console::service_panel::model::text::SETTING_NAMES;
            window.render_frame(cx);
            let area = window.find("settings-scroll").bounds();
            let last = SETTING_NAMES.len() - 1;
            let end = window
                .find(ElementId::named_usize("setting", last))
                .bounds();
            let first = (0..SETTING_NAMES.len())
                .find(|&index| {
                    window
                        .find(ElementId::named_usize("setting", index))
                        .bounds()
                        .bottom()
                        >= area.top()
                })
                .unwrap();
            if section == 0 {
                assert_ne!(first, section);
            }
            let shown = if end.bottom() <= area.bottom() + px(1.) {
                last
            } else {
                first
            };
            for index in 0..SETTING_NAMES.len() {
                let link = window.find(ElementId::named_usize("setting-link", index));
                assert_eq!(link.checked(), Some(index == shown), "{:?}", link.label());
            }
        })
        .unwrap();
        click(cx, window, action);
        assert!(dialog_open(cx, window));
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}

#[gpui_kit::test]
async fn the_keyboard_opens_both_technical_service_dialogs(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_service(cx, &fixture, vec![ok(common::healthy_service())]).await;
    settings(cx, window, 6);
    click(cx, window, "toggle");
    for id in ["edit-json", "manage"] {
        let tree = walk::Tree::read(cx, window);
        let button = walk::buttons(&tree)
            .into_iter()
            .find(|button| button.element.contains(id))
            .unwrap_or_else(|| panic!("no technical action {id}"));
        assert!(walk::go_to(cx, window, &button), "Tab did not reach {id}");
        press(cx, window, &["enter"]);
        assert!(dialog_open(cx, window));
        press(cx, window, &["escape"]);
    }
}

#[gpui_kit::test]
async fn standalone_short_logs_with_multiple_apps_show_two_full_lines(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = common::healthy_service();
    let containers = service["spec"]["workload"]["config"]["containers"]
        .as_array_mut()
        .unwrap();
    let mut other = containers[0].clone();
    other["name"] = json!("proxy");
    containers.push(other);
    let (window, _) = on_service(cx, &fixture, vec![ok(service)]).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    let logs = (0..8)
        .map(|index| {
            common::log_line(
                1_798_500_000_000 + index,
                if index % 2 == 0 { "web" } else { "proxy" },
                "stdout",
                "Ready",
            )
        })
        .collect();
    let answer = common::log_page(
        "page",
        false,
        vec![common::log_copy(
            0,
            common::NODE_ONE,
            "available",
            vec![common::log_run(1, logs)],
        )],
    );
    fixture
        .api
        .reply("getServiceLogs", FakeResponse::new(200, answer));
    click(cx, window, "Logs");
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let lines = window.find("log-lines").bounds();
        let whole = window
            .within("log-lines")
            .find_all_by_role(gpui_kit::Role::ListItem)
            .into_iter()
            .filter(|row| {
                row.visible()
                    && row.bounds().top() >= lines.top() - px(1.)
                    && row.bounds().bottom() <= lines.bottom() + px(1.)
            })
            .count();
        assert!(whole >= 2, "{whole} whole lines in {lines:?}");
        assert!(window.find("log-options").visible());
    })
    .unwrap();
}
