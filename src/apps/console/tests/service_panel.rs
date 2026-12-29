//! The panel of one service beside a canvas, against a fake API with made-up
//! data. The same panel as a screen of its own is in `services`.

mod common;
#[path = "service_panel/volumes.rs"]
mod volumes;

use std::{cell::RefCell, rc::Rc, time::Duration};

use canaveral_console::{
    api::live,
    model::{
        errors,
        route::Route,
        text::{services::standing, volume_use as volume_words, TRY_AGAIN},
    },
    service_panel::{
        self,
        model::{facts::NameUse, text as words},
    },
};
use canaveral_sdk::{
    testing::{FakeRequest, FakeResponse},
    types::{Id, ServiceResource},
};
use common::{
    click, click_far, click_within, dialog_open, open, operations, press, settle, spoken,
    window_options, Fixture, LAB, PROJECT, SERVICE,
};
use gpui_kit::{AnyWindowHandle, ElementId, TestAppContext};
use serde_json::{json, Value};

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

/// What the panel asked of the canvas.
#[derive(Clone, Default)]
struct Asked {
    closed: Rc<RefCell<usize>>,
    went_to: Rc<RefCell<Vec<Route>>>,
}

/// The panel of `service` in a window of its own, for Ada Example, who is an
/// operator.
async fn beside(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    service: Value,
) -> (AnyWindowHandle, Asked) {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    answer("listServices", common::service_resources());
    answer("getServiceMetrics", common::no_use());
    beside_project(cx, fixture, service).await
}

/// The same, in a project whose lists have their answers already.
async fn beside_project(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    service: Value,
) -> (AnyWindowHandle, Asked) {
    fixture.answer_operator();
    open(cx, fixture.connection()).await;
    settle(cx);
    for answer in [service.clone(), service] {
        fixture
            .api
            .reply("getService", FakeResponse::new(200, answer));
    }
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, common::nodes()));
    fixture.answer_no_choice();
    let asked = Asked::default();
    let (closed, went_to) = (asked.closed.clone(), asked.went_to.clone());
    let opened = cx.update(|cx| {
        gpui_kit::open_window(window_options(), cx, move |_, cx| {
            service_panel::open(
                (id(LAB), id(PROJECT), id(SERVICE)),
                Rc::new(move |route, _, _| went_to.borrow_mut().push(route)),
                Rc::new(move |_, _| *closed.borrow_mut() += 1),
                cx,
            )
        })
    });
    let (window, _) = opened.await.unwrap();
    settle(cx);
    (window, asked)
}

/// The names and values that a screen reader gets, without the numbers that
/// the tree makes up for each of its elements.
fn said(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    fn collect(part: &Value, said: &mut Vec<String>) {
        match part {
            Value::Object(fields) => {
                for (name, field) in fields {
                    match field {
                        Value::String(text) if name == "label" || name == "value" => {
                            said.push(text.clone());
                        }
                        _ => collect(field, said),
                    }
                }
            }
            Value::Array(parts) => parts.iter().for_each(|part| collect(part, said)),
            _ => {}
        }
    }
    let mut said = Vec::new();
    collect(
        &serde_json::from_str(&spoken(cx, window)).unwrap(),
        &mut said,
    );
    said.join("\n")
}

fn expect(tree: &str, texts: &[&str]) {
    for expected in texts {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn the_panel_shows_a_service_without_technical_words(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "example-api",
            "3 of 3 healthy",
            "Processor: 0.5 CPU",
            "Memory: 512 MB",
            // Each copy is on the card of its node.
            "Node One",
            "Copy 1: healthy. On Node One.",
            "Restarted once",
            // The route that leads to it, and its own name in the project.
            "https://app.example.com",
            "For everyone",
            "example-api:8080",
            "For this project",
            "/var/lib/uploads",
            "10 GB",
            "In use",
            "/var/lib/index",
            "Being made",
        ],
    );
    // The other route of the project leads elsewhere, and what only a few
    // people need is closed.
    for hidden in ["5432", common::IMAGE, common::UPLOADS, common::NODE_TWO] {
        assert!(!tree.contains(hidden), "shows {hidden}: {tree}");
    }
    click_far(cx, window, "toggle");
    expect(&said(cx, window), &[common::IMAGE, common::UPLOADS]);

    // They stay open over a moment in which the service cannot be read.
    for _ in 0..8 {
        let none = FakeResponse::new(200, common::no_use());
        fixture.api.reply("getServiceMetrics", none);
    }
    let failed = FakeResponse::problem(503, "unavailable");
    // The first of these reads still gets the answer from before.
    read_again_as(cx, &fixture, [failed]);
    read_again(cx, &fixture, common::healthy_service());
    let tree = said(cx, window);
    assert!(!tree.contains(common::IMAGE), "{tree}");
    read_again(cx, &fixture, common::healthy_service());
    expect(&said(cx, window), &[common::IMAGE, common::UPLOADS]);
}

#[gpui_kit::test]
async fn the_panel_says_of_a_service_what_its_block_says(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    // One of its copies works, and others do not.
    let service = common::api_service();
    let read: ServiceResource = serde_json::from_value(service.clone()).unwrap();
    let (_, words, _) = standing(&read);
    assert!(words.starts_with("1 of 4 healthy. "), "{words}");
    let (window, _) = beside(cx, &fixture, service).await;
    expect(&said(cx, window), &[&words]);
}

#[gpui_kit::test]
async fn an_address_is_copied_with_one_click(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    for (row, address) in [
        (0_usize, "https://app.example.com"),
        (1, "example-api:8080"),
    ] {
        click_within(cx, window, ElementId::named_usize("address", row), "copy");
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(address));
    }
}

#[gpui_kit::test]
async fn the_panel_closes_and_leads_to_the_screen_of_the_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, asked) = beside(cx, &fixture, common::healthy_service()).await;
    click(cx, window, "own-screen");
    let own = Route::Service(id(LAB), id(PROJECT), id(SERVICE));
    assert_eq!(*asked.went_to.borrow(), [own]);
    assert_eq!(*asked.closed.borrow(), 0);
    click(cx, window, "close");
    assert_eq!(*asked.closed.borrow(), 1);
    press(cx, window, &["tab", "escape"]);
    assert_eq!(*asked.closed.borrow(), 2);
}

#[gpui_kit::test]
async fn escape_closes_a_dialog_before_the_panel(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, asked) = beside(cx, &fixture, common::healthy_service()).await;
    click(cx, window, "change");
    expect(
        &said(cx, window),
        &[words::CHANGES, "Size. 3 copies, 0.5 CPU, 512 MB each"],
    );
    click(cx, window, "change-size");
    assert!(dialog_open(cx, window));
    press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
    assert_eq!(*asked.closed.borrow(), 0);
}

#[gpui_kit::test]
async fn removing_the_service_closes_the_panel(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, asked) = beside(cx, &fixture, common::healthy_service()).await;
    let mut leaving = common::healthy_service();
    leaving["state"] = json!("deleting");
    for operation in ["deleteService", "getService"] {
        fixture
            .api
            .reply(operation, FakeResponse::new(200, leaving.clone()));
    }
    fixture.api.reply(
        "listServices",
        FakeResponse::new(200, common::service_resources()),
    );
    click(cx, window, "remove");
    click(cx, window, "submit");
    assert_eq!(*asked.closed.borrow(), 1);
    assert!(asked.went_to.borrow().is_empty());
}

#[gpui_kit::test]
async fn a_service_with_several_copies_cannot_have_a_volume(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::stuck_service()).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "Without a machine",
            "2 copies cannot be placed: no machine has enough room left.",
            "1 copy cannot be placed: the machine is being emptied.",
        ],
    );
    // It has three copies, and says why it cannot have one.
    expect(&tree, &[words::VOLUMES, volume_words::ONE_COPY]);
    assert!(!tree.contains(volume_words::NEW), "{tree}");
    assert!(!operations(&fixture)
        .iter()
        .any(|sent| sent == "listVolumes"));
}

#[gpui_kit::test]
async fn a_name_that_two_services_have_is_no_address(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer(
        "listRoutes",
        json!({ "items": [], "nextCursor": null, "watchCursor": "r" }),
    );
    answer("listVolumes", common::volumes());
    let mut services = common::service_resources();
    services["items"][1]["spec"]["name"] = json!("example-api");
    answer("listServices", services);
    answer("getServiceMetrics", common::no_use());
    let (window, _) = beside_project(cx, &fixture, common::healthy_service()).await;
    let tree = said(cx, window);
    expect(&tree, &[words::no_name(NameUse::Shared).unwrap()]);
    for wrong in ["example-api:8080", words::NO_ADDRESS] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }
}

#[gpui_kit::test]
async fn what_could_not_be_read_is_said_and_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    for operation in [
        "listRoutes",
        "listVolumes",
        "listServices",
        "getServiceMetrics",
    ] {
        fixture
            .api
            .reply(operation, FakeResponse::problem(403, "forbidden"));
    }
    let (window, _) = beside_project(cx, &fixture, common::healthy_service()).await;
    let tree = said(cx, window);
    let unread = [
        words::ROUTES_UNREAD,
        words::NAME_UNREAD,
        words::VOLUMES_UNREAD,
        words::USE_UNREAD,
    ];
    expect(&tree, &unread);
    let aloud = common::said_aloud(cx, window);
    for text in unread {
        assert!(aloud.iter().any(|said| said == text), "{aloud:?}");
    }
    // The volumes are in what the service asks for, so they are shown.
    expect(&tree, &["/var/lib/uploads"]);
    for wrong in ["example-api:8080", words::NO_ADDRESS] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }

    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    answer("listServices", common::service_resources());
    answer("getServiceMetrics", common::healthy_use());
    for part in [
        "routes-unread",
        "name-unread",
        "volumes-unread",
        "use-unread",
    ] {
        click_within(cx, window, ElementId::from(part), "again");
    }
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "https://app.example.com",
            "example-api:8080",
            "10 GB",
            "236 MB of 512 MB now",
        ],
    );
    for gone in unread {
        assert!(!tree.contains(gone), "shows {gone}: {tree}");
    }
}

/// The changes of a volume that were sent.
fn volume_edits(fixture: &Fixture) -> Vec<FakeRequest> {
    let requests = fixture.api.requests().into_iter();
    requests
        .filter(|sent| sent.operation == "editVolume")
        .collect()
}

/// The panel of example-api, whose first volume has `free` bytes left.
async fn with_filling_volume(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    free: u64,
) -> AnyWindowHandle {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::filling_volumes(free, 2));
    answer("listServices", common::service_resources());
    answer("getServiceMetrics", common::no_use());
    let service = common::healthy_service();
    beside_project(cx, fixture, service).await.0
}

#[gpui_kit::test]
async fn a_volume_that_fills_up_is_said_first(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_filling_volume(cx, &fixture, 0).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "uploads",
            "/var/lib/uploads",
            "Full",
            "9.2 GB used, 0 bytes free",
            "Less than 1% is free, so new data may not be saved.",
            "Make uploads larger",
        ],
    );
    let place = |text: &str| tree.find(text).unwrap();
    assert!(
        place("/var/lib/uploads") < place(words::PROCESSOR),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_volume_grows_while_its_machine_goes_on_reporting(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    let window = with_filling_volume(cx, &fixture, 500 << 20).await;
    let grow = format!("grow-{}", common::UPLOADS);
    click(cx, window, grow.clone());
    expect(
        &said(cx, window),
        &[
            "uploads is 10 GB now: 8.8 GB used, 500 MB free.",
            "It cannot be made smaller later.",
        ],
    );
    // A report of its machine while the dialog is open is no other volume.
    answer("listVolumes", common::filling_volumes(400 << 20, 3));
    cx.update(|cx| live::reload_volumes(id(LAB), id(PROJECT), cx));
    settle(cx);
    let mut grown = common::filling_volumes(400 << 20, 4);
    grown["items"][0]["spec"]["sizeBytes"] = json!(20_u64 << 30);
    grown["items"][0]["conditions"] = json!(["growth_pending", "nearly_full"]);
    answer("editVolume", grown["items"][0].clone());
    answer("listVolumes", grown);
    click(cx, window, "submit");
    let edits = volume_edits(&fixture);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].body, json!({ "sizeBytes": 20_u64 << 30 }));
    assert_eq!(edits[0].expected_version, Some(3));
    assert!(!dialog_open(cx, window));
    expect(&said(cx, window), &["20 GB", "Growing"]);

    // Someone else made it larger since the dialog opened, so nothing is sent.
    click(cx, window, grow);
    let mut other = common::filling_volumes(400 << 20, 5);
    other["items"][0]["spec"]["sizeBytes"] = json!(30_u64 << 30);
    answer("listVolumes", other);
    cx.update(|cx| live::reload_volumes(id(LAB), id(PROJECT), cx));
    settle(cx);
    click(cx, window, "submit");
    assert_eq!(volume_edits(&fixture).len(), 1);
    expect(&said(cx, window), &[&errors::REOPEN_CHANGED.what]);
}

#[gpui_kit::test]
async fn a_volume_of_a_stack_is_made_larger_in_the_stack(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_filling_volume(cx, &fixture, 500 << 20).await;
    let mut volumes = common::filling_volumes(0, 3);
    let stack = json!({ "kind": "stack", "id": "3c000000-0000-4000-8000-000000000001" });
    volumes["items"][0]["managedBy"] = stack;
    let answer = FakeResponse::new(200, volumes);
    fixture.api.reply("listVolumes", answer);
    cx.update(|cx| live::reload_volumes(id(LAB), id(PROJECT), cx));
    settle(cx);
    let tree = said(cx, window);
    expect(
        &tree,
        &["Full", "Make it larger in the stack that manages it,"],
    );
    assert!(!tree.contains("Make uploads larger"), "{tree}");
}

#[gpui_kit::test]
async fn a_volume_that_may_not_grow_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_filling_volume(cx, &fixture, 500 << 20).await;
    click(cx, window, format!("grow-{}", common::UPLOADS));
    let refused = FakeResponse::problem(409, "volume_quota");
    fixture.api.reply("editVolume", refused);
    click(cx, window, "submit");
    assert!(dialog_open(cx, window));
    expect(
        &said(cx, window),
        &["This is more than the volumes of the project may have together."],
    );
}

/// The panel of `service`, whose copies used what `used` says.
async fn with_use(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    service: Value,
    used: Value,
) -> AnyWindowHandle {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    answer("listServices", common::service_resources());
    answer("getServiceMetrics", used);
    beside_project(cx, fixture, service).await.0
}

/// Waits until everything that the panel reads each 15 seconds was read again.
fn read_again(cx: &mut TestAppContext, fixture: &Fixture, service: Value) {
    let answers = [service.clone(), service].map(|service| FakeResponse::new(200, service));
    read_again_as(cx, fixture, answers);
}

/// The same, with these answers for the service.
fn read_again_as<const N: usize>(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    services: [FakeResponse; N],
) {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    for service in services {
        fixture.answer_operator();
        answer("listRoutes", common::routes());
        answer("listVolumes", common::volumes());
        answer("listServices", common::service_resources());
        answer("listNodes", common::nodes());
        fixture.api.reply("getService", service);
    }
    cx.executor().advance_clock(Duration::from_secs(16));
    settle(cx);
}

#[gpui_kit::test]
async fn the_panel_charts_what_the_copies_use(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_use(
        cx,
        &fixture,
        common::healthy_service(),
        common::healthy_use(),
    )
    .await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            // The copy that uses the most, against what it may use.
            "Processor, busiest copy: 38% of 0.5 CPU now. The most in the last hour was",
            "Memory, busiest copy: 236 MB of 512 MB now. The most in the last hour was",
        ],
    );
    assert!(!tree.contains(words::CLOSE_TO_LIMIT), "{tree}");

    // Ten seconds later only what is new is read, and shown.
    let mut later = common::healthy_use();
    later["now"] = json!(1_798_412_355_u64);
    for copy in later["copies"].as_array_mut().unwrap() {
        copy["latest"]["at"] = json!(1_798_412_350_u64);
        copy["latest"]["memoryBytes"] = json!(500_u64 << 20);
        copy["points"] = json!({
            "start": 1_798_412_350_u64, "stepSeconds": 10, "cpuMillicores": [100],
            "memoryBytes": [500_u64 << 20], "networkReceiveBytesPerSecond": [0],
            "networkSendBytesPerSecond": [0],
        });
    }
    fixture
        .api
        .reply("getServiceMetrics", FakeResponse::new(200, later));
    cx.executor().advance_clock(Duration::from_secs(10));
    settle(cx);
    expect(
        &said(cx, window),
        &[
            "Memory, busiest copy: 500 MB of 512 MB now. The most in the last hour was 500 MB of 512 MB.",
            words::CLOSE_TO_LIMIT,
        ],
    );
    let queries: Vec<_> = fixture
        .api
        .requests()
        .into_iter()
        .filter(|sent| sent.operation == "getServiceMetrics")
        .map(|sent| format!("{:?}", sent.query))
        .collect();
    assert_eq!(queries.len(), 2);
    assert!(!queries[0].contains("since"), "{queries:?}");
    assert!(queries[1].contains("1798412340"), "{queries:?}");
}

#[gpui_kit::test]
async fn use_that_is_not_measured_is_never_a_number(cx: &mut TestAppContext) {
    // One machine measures and the other does not.
    let fixture = Fixture::signed_in();
    let used = common::first_use();
    let window = with_use(cx, &fixture, common::starting_service(), used.clone()).await;
    let why = format!("Copy 2: {}", common::NOT_MEASURED);
    expect(&said(cx, window), &["Processor, busiest copy: 9%", &why]);

    // A read that fails leaves the numbers, and says that they are not of now.
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::problem(503, "unavailable"),
    );
    cx.executor().advance_clock(Duration::from_secs(10));
    settle(cx);
    expect(
        &said(cx, window),
        &[
            "Processor, busiest copy: 9%",
            "These numbers are not of now.",
        ],
    );

    // Someone who may not see them any more does not keep them either.
    fixture
        .api
        .reply("getServiceMetrics", FakeResponse::problem(403, "forbidden"));
    read_again(cx, &fixture, common::starting_service());
    let tree = said(cx, window);
    expect(&tree, &[words::USE_UNREAD, "Processor: 0.5 CPU"]);
    assert!(!tree.contains("9%"), "keeps numbers: {tree}");

    // Without any number there is no chart, only what a copy may use.
    let fixture = Fixture::signed_in();
    let mut nothing = used;
    nothing["copies"].as_array_mut().unwrap().remove(0);
    let window = with_use(cx, &fixture, common::starting_service(), nothing).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &["Processor: 0.5 CPU", "Memory: 512 MB", common::NOT_MEASURED],
    );
    for wrong in ["last hour", "0%"] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_copy_that_runs_no_more_has_no_use_of_now(cx: &mut TestAppContext) {
    // What it used before it stopped is still of the last hour, and is said to
    // be old.
    let fixture = Fixture::signed_in();
    let mut used = common::ended_use();
    let window = with_use(cx, &fixture, common::broken_service(), used.clone()).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "Memory: 469 MB of 512 MB when it was last measured. The most in the last hour was 469 MB of 512 MB.",
            common::ENDED,
        ],
    );
    for wrong in [words::CLOSE_TO_LIMIT, "MB now"] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }

    // After that hour, and for a service without copies, only the limits stay.
    let copy = used["copies"][0].as_object_mut().unwrap();
    copy.insert("state".into(), json!("none"));
    copy.remove("latest");
    copy.remove("points");
    for used in [used, common::no_use()] {
        let fixture = Fixture::signed_in();
        let window = with_use(cx, &fixture, common::broken_service(), used).await;
        let tree = said(cx, window);
        expect(&tree, &["Processor: 0.5 CPU", "Memory: 512 MB"]);
        for wrong in ["last hour", "0%", common::ENDED] {
            assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
        }
    }
}

#[gpui_kit::test]
async fn use_is_shown_only_for_its_own_settings_and_session(cx: &mut TestAppContext) {
    const NUMBER: &str = "236 MB of 512 MB now";
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let window = with_use(cx, &fixture, service.clone(), common::healthy_use()).await;
    expect(&said(cx, window), &[NUMBER]);

    // Other settings start other copies.
    let mut changed = service;
    changed["generation"] = json!(changed["generation"].as_u64().unwrap() + 1);
    let reply = |answer| fixture.api.reply("getServiceMetrics", answer);
    for _ in 0..2 {
        reply(FakeResponse::new(200, common::healthy_use()));
    }
    // What the new copies use is not known yet.
    for _ in 0..3 {
        reply(FakeResponse::problem(503, "unavailable"));
    }
    // The first of these reads still gets the settings from before.
    for _ in 0..2 {
        read_again(cx, &fixture, changed.clone());
    }
    let tree = said(cx, window);
    expect(&tree, &["Memory: 512 MB", words::USE_UNREAD]);
    assert!(!tree.contains(NUMBER), "keeps numbers: {tree}");

    // The numbers of someone go with their session.
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let window = with_use(cx, &fixture, service, common::healthy_use()).await;
    expect(&said(cx, window), &[NUMBER]);
    let ended = FakeResponse::problem(401, "invalid_credentials");
    fixture.api.reply("getServiceMetrics", ended);
    cx.executor().advance_clock(Duration::from_secs(10));
    settle(cx);
    let tree = said(cx, window);
    assert!(!tree.contains(NUMBER), "keeps numbers: {tree}");
}

#[gpui_kit::test]
async fn a_cluster_that_does_not_measure_use_yet_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    answer("listServices", common::service_resources());
    let missing = FakeResponse::problem(404, "not_found");
    fixture.api.reply("getServiceMetrics", missing);
    let (window, _) = beside_project(cx, &fixture, common::healthy_service()).await;
    let tree = said(cx, window);
    let why = "This cluster doesn't measure what services use yet. Update it to see charts.";
    expect(&tree, &["Memory: 512 MB", why]);
    for wrong in [words::USE_UNREAD, TRY_AGAIN] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }

    // One that answered before does measure, so the service is gone.
    let fixture = Fixture::signed_in();
    let used = common::healthy_use();
    let window = with_use(cx, &fixture, common::healthy_service(), used).await;
    let gone = FakeResponse::problem(404, "not_found");
    fixture.api.reply("getServiceMetrics", gone);
    cx.executor().advance_clock(Duration::from_secs(10));
    settle(cx);
    let tree = said(cx, window);
    expect(&tree, &[words::USE_UNREAD, "Memory: 512 MB"]);
    assert!(!tree.contains(why), "blames the cluster: {tree}");
}
