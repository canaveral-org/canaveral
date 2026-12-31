//! The panel of one service beside a canvas, against a fake API with made-up
//! data. The same panel as a screen of its own is in `services`.

mod common;
#[path = "service_panel/deployments.rs"]
mod deployments;
#[path = "service_panel/logs.rs"]
mod logs;
#[path = "service_panel/volumes.rs"]
mod volumes;

use std::{cell::RefCell, rc::Rc, time::Duration};

use canaveral_console::{
    api::live,
    model::{
        errors,
        route::Route,
        text::{
            TRY_AGAIN, secrets as secret_words, services::standing, volume_use as volume_words,
        },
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
    Fixture, LAB, PROJECT, SERVICE, click, click_within, dialog_open, open, operations, press,
    settle, spoken, window_options,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, InputEvent as _, TestAppContext,
    VisualTestContext, px, size, test::TestWindowExt as _,
};
use serde_json::{Value, json};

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
    fixture
        .api
        .reply_by("listVolumes", |_| FakeResponse::new(200, common::volumes()));
    fixture.answer_secrets();
    fixture.api.reply_by("listServices", |_| {
        FakeResponse::new(200, common::service_resources())
    });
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

fn settings(cx: &mut TestAppContext, window: AnyWindowHandle, section: usize) {
    click(cx, window, "Settings");
    click(cx, window, ElementId::named_usize("setting-link", section));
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
            // Each copy is on the card of its node.
            "Node One",
            "Copy 1: healthy. On Node One.",
            "Restarted once",
            // The route that leads to it, and its own name in the project.
            "https://app.example.com",
            "For everyone",
            "example-api:8080",
            "For this project",
        ],
    );
    // The other route of the project leads elsewhere, and what only a few
    // people need is closed.
    for hidden in ["5432", common::UPLOADS, common::NODE_TWO] {
        assert!(!tree.contains(hidden), "shows {hidden}: {tree}");
    }
    click(cx, window, "Metrics");
    expect(&said(cx, window), &["Processor: 0.5 CPU", "Memory: 512 MB"]);
    settings(cx, window, 4);
    expect(
        &said(cx, window),
        &[
            "/var/lib/uploads",
            "10 GB",
            "In use",
            "/var/lib/index",
            "Being made",
        ],
    );
    settings(cx, window, 6);
    click(cx, window, "toggle");
    expect(&said(cx, window), &[common::IMAGE, common::UPLOADS]);

    // They stay open over a moment in which the service cannot be read.
    for _ in 0..8 {
        let none = FakeResponse::new(200, common::no_use());
        fixture.api.reply("getServiceMetrics", none);
    }
    let failed = FakeResponse::problem(503, "unavailable");
    // The first of these reads still gets the answer from before.
    read_again_as(cx, &fixture, [failed], common::service_resources());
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
async fn the_head_keeps_its_buttons_in_place_and_its_words_whole_at_large_text(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.api.reply(
        "getService",
        FakeResponse::problem(503, "service_unavailable"),
    );
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    let place = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find(id).bounds()
        })
        .unwrap()
    };
    let (own_screen, close) = (place(cx, "own-screen"), place(cx, "close"));
    assert!(close.right() > px(660.), "{close:?}");

    assert!(!said(cx, window).contains("example-api"));
    click(cx, window, "reload");
    settle(cx);
    assert_eq!(place(cx, "own-screen"), own_screen);
    assert_eq!(place(cx, "close"), close);
    let (name, tabs) = (place(cx, "name"), place(cx, "service-views"));
    assert!(name.right() <= own_screen.left(), "{name:?}");
    // The tabs have the whole width, below the buttons.
    assert!(tabs.top() >= close.bottom(), "{tabs:?}");
    assert!(tabs.right() > own_screen.right(), "{tabs:?}");
}

#[gpui_kit::test]
async fn an_address_is_copied_with_one_click(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    for (row, address) in [
        (0_usize, "https://app.example.com"),
        (1, "example-api:8080"),
    ] {
        assert_eq!(copied(cx, window, row).as_deref(), Some(address));
    }
}

/// What the copy button of an address copies. The button shows under the mouse.
fn copied(cx: &mut TestAppContext, window: AnyWindowHandle, row: usize) -> Option<String> {
    let id = ElementId::named_usize("address", row);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let position = window.find(id.clone()).bounds().center();
        window.dispatch_event(
            gpui_kit::MouseMoveEvent {
                position,
                pressed_button: None,
                modifiers: gpui_kit::Modifiers::default(),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    click_within(cx, window, id, "copy");
    cx.read_from_clipboard().and_then(|item| item.text())
}

/// A port alone says too little, and an address that takes nobody in says so.
#[gpui_kit::test]
async fn a_published_port_says_when_it_takes_no_visitors(cx: &mut TestAppContext) {
    for (state, reason, closed) in [
        ("serving", "serving", None),
        ("pending", "listener_unavailable", Some("Not open now")),
        (
            "serving",
            "node_connection_limit_exhausted",
            Some("Full, new visitors are refused"),
        ),
    ] {
        let fixture = Fixture::signed_in();
        let mut routes = common::routes();
        let config = &mut routes["items"][1]["spec"]["workload"]["config"];
        config["backend"] = json!({ "kind": "service", "serviceId": SERVICE, "port": "http" });
        config["audience"] = json!("public");
        fixture
            .api
            .reply("listRoutes", FakeResponse::new(200, routes));
        let mut service = common::healthy_service();
        let mut published = common::publication();
        published["state"] = json!(state);
        published["reason"] = json!(reason);
        service["ingressRoutes"] = json!([published]);
        let (window, _) = beside(cx, &fixture, service).await;
        let tree = said(cx, window);
        let count = |text: &str| tree.lines().filter(|line| line.contains(text)).count();
        assert_eq!(count("TCP port 5432. For everyone"), 1, "{tree}");
        for text in ["Not open now", "Full, new visitors are refused"] {
            assert_eq!(count(text), usize::from(closed == Some(text)), "{tree}");
        }
        // The words stand below the port, so that neither pushes the other out.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let row = ElementId::named_usize("address", 1);
            if closed.is_some() {
                let value = window.within(row.clone()).find("address-value").bounds();
                let words = window.within(row).find("address-closed").bounds();
                assert!(words.top() >= value.bottom(), "{value:?} {words:?}");
                assert_eq!(words.left(), value.left());
            }
        })
        .unwrap();
        assert_eq!(copied(cx, window, 1).as_deref(), Some("5432"));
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
    settings(cx, window, 2);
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
    settings(cx, window, 8);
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
    settings(cx, window, 4);
    let tree = said(cx, window);
    expect(&tree, &[words::VOLUMES, volume_words::ONE_COPY]);
    assert!(!tree.contains(volume_words::NEW), "{tree}");
    assert!(
        !operations(&fixture)
            .iter()
            .any(|sent| sent == "listVolumes")
    );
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
    fixture.answer_secrets();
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
        // Each part that opens again asks again.
        fixture
            .api
            .reply_by(operation, |_| FakeResponse::problem(403, "forbidden"));
    }
    fixture.answer_secrets();
    let (window, _) = beside_project(cx, &fixture, common::healthy_service()).await;
    for (tab, text) in [
        ("Deployments", words::ROUTES_UNREAD),
        ("Deployments", words::NAME_UNREAD),
        ("Settings", words::VOLUMES_UNREAD),
        ("Metrics", words::USE_UNREAD),
    ] {
        click(cx, window, tab);
        expect(&said(cx, window), &[text]);
        assert!(
            common::said_aloud(cx, window)
                .iter()
                .any(|said| said == text)
        );
    }
    settings(cx, window, 4);
    expect(&said(cx, window), &["/var/lib/uploads"]);
    click(cx, window, "Deployments");
    let tree = said(cx, window);
    for wrong in ["example-api:8080", words::NO_ADDRESS] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }
    fixture.answer_secrets();
    for (tab, part, operation, body, read) in [
        (
            "Deployments",
            "routes-unread",
            "listRoutes",
            common::routes(),
            "https://app.example.com",
        ),
        (
            "Deployments",
            "name-unread",
            "listServices",
            common::service_resources(),
            "example-api:8080",
        ),
        (
            "Settings",
            "volumes-unread",
            "listVolumes",
            common::volumes(),
            "10 GB",
        ),
        (
            "Metrics",
            "use-unread",
            "getServiceMetrics",
            common::healthy_use(),
            "236 MB of 512 MB now",
        ),
    ] {
        click(cx, window, tab);
        if tab == "Settings" {
            settings(cx, window, 4);
        }
        assert!(!said(cx, window).contains(read), "{read} before Try again");
        fixture.api.reply(operation, FakeResponse::new(200, body));
        click_within(cx, window, ElementId::from(part), "again");
        expect(&said(cx, window), &[read]);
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
    fixture.answer_secrets();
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
    let place = |text| {
        tree.find(text)
            .unwrap_or_else(|| panic!("missing {text}: {tree}"))
    };
    assert!(
        place(words::VOLUME_WARNING) < place(words::ADDRESSES),
        "{tree}"
    );
    click(cx, window, "view-volume");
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
}

#[gpui_kit::test]
async fn a_volume_grows_while_its_machine_goes_on_reporting(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    let window = with_filling_volume(cx, &fixture, 500 << 20).await;
    settings(cx, window, 4);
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
    settings(cx, window, 4);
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
    settings(cx, window, 4);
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
    fixture.answer_secrets();
    answer("listServices", common::service_resources());
    answer("getServiceMetrics", used);
    let window = beside_project(cx, fixture, service).await.0;
    click(cx, window, "Metrics");
    window
}

/// Waits until everything that the panel reads each 15 seconds was read again.
fn read_again(cx: &mut TestAppContext, fixture: &Fixture, service: Value) {
    let list = listed(&service);
    let answers = [service.clone(), service].map(|service| FakeResponse::new(200, service));
    read_again_as(cx, fixture, answers, list);
}

/// The services of the project, with `service` as its own read gives it.
fn listed(service: &Value) -> Value {
    let mut services = common::service_resources();
    services["items"][0] = service.clone();
    let listed = services["items"][0].as_object_mut().unwrap();
    listed.remove("replicaSteps");
    services
}

/// The same, with these answers for the service.
fn read_again_as<const N: usize>(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    services: [FakeResponse; N],
    list: Value,
) {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    for service in services {
        fixture.answer_empty_history();
        fixture.answer_operator();
        answer("listRoutes", common::routes());
        answer("listVolumes", common::volumes());
        fixture.answer_secrets();
        answer("listServices", list.clone());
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
    fixture.api.reply_by("getService", |_| {
        FakeResponse::new(200, common::starting_service())
    });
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
    cx.update_window(window, |_, window, _| window.remove_window())
        .unwrap();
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
    fixture.answer_secrets();
    answer("listServices", common::service_resources());
    let missing = FakeResponse::problem(404, "not_found");
    fixture.api.reply("getServiceMetrics", missing);
    let (window, _) = beside_project(cx, &fixture, common::healthy_service()).await;
    click(cx, window, "Metrics");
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

/// The panel of `service` in a project with these secrets.
async fn with_secrets(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    service: Value,
    secrets: FakeResponse,
) -> AnyWindowHandle {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    let mut services = common::service_resources();
    let worker = services["items"][1].take();
    services["items"][1] =
        common::with_secrets(worker, &[common::DATABASE_PASSWORD, common::MAIL_KEY]);
    answer("listServices", services);
    // Read again and again while the panel is open.
    for _ in 0..8 {
        answer("getServiceMetrics", common::no_use());
    }
    fixture.api.reply("listSecrets", secrets);
    let window = beside_project(cx, fixture, service).await.0;
    for _ in 0..8 {
        fixture.answer_empty_history();
        fixture.api.reply(
            "listDatabases",
            FakeResponse::new(
                200,
                json!({
                    "items": [], "nextCursor": null, "watchCursor": null
                }),
            ),
        );
    }
    click(cx, window, "Variables");
    window
}

/// Types into the field that has the focus.
fn typed(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input(text, cx);
    })
    .unwrap();
}

fn sent(fixture: &Fixture, operation: &str) -> Vec<FakeRequest> {
    let requests = fixture.api.requests().into_iter();
    requests
        .filter(|sent| sent.operation == operation)
        .collect()
}

/// Sends the change in the dialog, which makes the service into this, and
/// waits until the panel has read it.
fn change(cx: &mut TestAppContext, window: AnyWindowHandle, fixture: &Fixture, service: Value) {
    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("editService", service.clone());
    answer("getService", service.clone());
    answer("listServices", listed(&service));
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    // The first read after it can still get an answer from before.
    for _ in 0..2 {
        fixture
            .api
            .reply("listSecrets", FakeResponse::new(200, common::secrets(3)));
    }
    read_again(cx, fixture, service);
}

/// Opens the actions of the first secret, which is far down in the panel.
fn secret_menu(cx: &mut TestAppContext, window: AnyWindowHandle) {
    common::click_far(
        cx,
        window,
        gpui_kit::ElementId::named_usize("secret-menu", 0),
    );
}

fn click_secret(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    secret_menu(cx, window);
    for _ in 0..4 {
        if common::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role == "MenuItem" && node.name == name && node.selected)
        {
            press(cx, window, &["enter"]);
            return;
        }
        press(cx, window, &["down"]);
    }
    panic!("secret menu did not offer {name}");
}

fn secrets_of(edit: &FakeRequest) -> &Value {
    &edit.body["spec"]["workload"]["config"]["containers"][0]["secrets"]
}

#[gpui_kit::test]
async fn a_new_secret_is_given_to_the_service_and_never_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let none = json!({ "items": [], "nextCursor": null, "watchCursor": "s1" });
    let none = FakeResponse::new(200, none);
    let window = with_secrets(cx, &fixture, service.clone(), none).await;
    let tree = said(cx, window);
    expect(&tree, &[secret_words::NONE, "Add a secret"]);

    common::click_far(cx, window, "add-secret");
    assert!(!said(cx, window).contains(secret_words::USE));
    common::choose_menu_item(cx, window, secret_words::NEW);
    typed(cx, window, "database-password");
    press(cx, window, &["enter"]);
    expect(&said(cx, window), &[&errors::SECRET_VALUE_MISSING.what]);
    assert_eq!(common::focused(cx, window), secret_words::VALUE_FIELD);
    press(cx, window, &["shift-tab", "secondary-a"]);
    typed(cx, window, "Database Password");
    press(cx, window, &["tab"]);
    typed(cx, window, "made up value ");
    click(cx, window, "submit");
    assert!(sent(&fixture, "createSecret").is_empty());
    expect(&said(cx, window), &[&errors::SECRET_NAME_INVALID.what]);

    // The value stays while the name is corrected.
    press(cx, window, &["secondary-a"]);
    typed(cx, window, "database-password");
    let made = common::secret(common::DATABASE_PASSWORD, "database-password", 1);
    let created = FakeResponse::new(201, made);
    fixture.api.reply("createSecret", created);
    let read = FakeResponse::new(200, common::secrets(1));
    fixture.api.reply("listSecrets", read);
    assert!(!spoken(cx, window).contains("made up value"));
    click(cx, window, "submit");
    let creates = sent(&fixture, "createSecret");
    assert_eq!(creates.len(), 1);
    assert_eq!(
        creates[0].body,
        // "made up value ", with its space.
        json!({ "name": "database-password", "valueBase64": "bWFkZSB1cCB2YWx1ZSA=" })
    );

    // It asks to give it to the service, which starts its copies again.
    let id = creates[0].path.rsplit('/').next().unwrap().to_owned();
    let tree = spoken(cx, window);
    let file = "database-password, in /run/secrets/database-password";
    expect(&tree, &[secret_words::GIVE_INTRO, file]);
    assert!(!tree.contains("made up value"), "{tree}");
    // A second Enter closes it instead of starting the copies again unread.
    assert_eq!(common::focused(cx, window), "Cancel");
    let given = common::with_secrets(service, &[common::DATABASE_PASSWORD]);
    change(cx, window, &fixture, given);
    let edits = sent(&fixture, "editService");
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].expected_version, Some(6));
    assert_eq!(*secrets_of(&edits[0]), json!([{ "id": id }]));
    let tree = said(cx, window);
    expect(&tree, &["database-password"]);
    assert!(!tree.contains("/run/secrets/database-password"), "{tree}");
    click_secret(cx, window, "Copy /run/secrets/database-password");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("/run/secrets/database-password"));
}

#[gpui_kit::test]
async fn a_new_value_keeps_the_lines_of_a_pasted_key(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let service = common::with_secrets(service, &[common::DATABASE_PASSWORD]);
    let secrets = FakeResponse::new(200, common::secrets(3));
    let window = with_secrets(cx, &fixture, service, secrets).await;
    let tree = said(cx, window);
    expect(&tree, &["database-password", "Also used by"]);

    assert!(!tree.contains("/run/secrets/database-password"), "{tree}");
    secret_menu(cx, window);
    expect(
        &said(cx, window),
        &[
            "/run/secrets/database-password",
            "New value: database-password",
            "Take away: database-password",
        ],
    );
    press(cx, window, &["escape"]);
    click_secret(cx, window, "New value: database-password");
    expect(&said(cx, window), &[secret_words::REPLACE_INTRO]);
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::SECRET_VALUE_MISSING.what]);
    let paste = |cx: &mut TestAppContext, text: &str| {
        let copied = gpui_kit::ClipboardItem::new_string(text.into());
        cx.write_to_clipboard(copied);
        press(cx, window, &["secondary-v"]);
    };
    paste(cx, "first line\nsecond line\n");
    let tree = spoken(cx, window);
    expect(&tree, &["2 lines pasted. The line breaks are kept."]);
    assert!(!tree.contains("second line"), "{tree}");
    let refused = FakeResponse::problem(403, "forbidden");
    fixture.api.reply("replaceSecret", refused);
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::SECRETS_FOR_ADMINS.what]);
    let first = &sent(&fixture, "replaceSecret")[0];
    assert_eq!(first.expected_version, Some(3));
    // "first line\nsecond line\n"
    let value = "Zmlyc3QgbGluZQpzZWNvbmQgbGluZQo=";
    assert_eq!(first.body, json!({ "valueBase64": value }));

    // The field itself leaves out tabs, which would break a settings file.
    for (text, note, value) in [
        (
            "{\n\t\"a\": 1\n}\n",
            "3 lines pasted. The line breaks and tabs are kept.",
            "ewoJImEiOiAxCn0K",
        ),
        ("a\tb\n", "Pasted with its tabs.", "YQli"),
    ] {
        press(cx, window, &["secondary-a"]);
        paste(cx, text);
        expect(&spoken(cx, window), &[note]);
        let refused = FakeResponse::problem(403, "forbidden");
        fixture.api.reply("replaceSecret", refused);
        click(cx, window, "submit");
        let sent = sent(&fixture, "replaceSecret");
        assert_eq!(sent.last().unwrap().body, json!({ "valueBase64": value }));
    }

    // An edit in the field would flatten it, which is said.
    press(cx, window, &["secondary-a"]);
    paste(cx, "first line\nsecond line\n");
    typed(cx, window, "x");
    let tree = spoken(cx, window);
    expect(&tree, &[canaveral_console::model::text::PASTE_LOST]);
    assert!(!tree.contains("second line"), "{tree}");

    // Another text is not that one any more. The line break after a password
    // was only copied with it.
    press(cx, window, &["secondary-a"]);
    paste(cx, "password\r\n");
    let tree = said(cx, window);
    assert!(
        !tree.contains("asted") && !tree.contains("line breaks"),
        "{tree}"
    );
    let replaced = common::secret(common::DATABASE_PASSWORD, "database-password", 4);
    let replaced = FakeResponse::new(200, replaced);
    fixture.api.reply("replaceSecret", replaced);
    let read = FakeResponse::new(200, common::secrets(4));
    fixture.api.reply("listSecrets", read);
    click(cx, window, "submit");
    let last = &sent(&fixture, "replaceSecret")[3];
    assert_eq!(last.body, json!({ "valueBase64": "cGFzc3dvcmQ=" }));
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn a_secret_of_the_project_is_given_and_taken_away(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let secrets = FakeResponse::new(200, common::secrets(3));
    let window = with_secrets(cx, &fixture, service.clone(), secrets).await;
    common::click_far(cx, window, "add-secret");
    common::choose_menu_item(cx, window, secret_words::USE);
    expect(&said(cx, window), &["database-password", "mail-key"]);
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::SECRET_MISSING.what]);
    click(cx, window, common::MAIL_KEY.to_owned());
    let given = common::with_secrets(service.clone(), &[common::MAIL_KEY]);
    change(cx, window, &fixture, given);
    let edits = sent(&fixture, "editService");
    assert_eq!(*secrets_of(&edits[0]), json!([{ "id": common::MAIL_KEY }]));

    click_secret(cx, window, "Take away: mail-key");
    expect(&said(cx, window), &[secret_words::TAKE_INTRO]);
    change(cx, window, &fixture, service.clone());
    // Answers from before are still on their way.
    read_again(cx, &fixture, service);
    let edits = sent(&fixture, "editService");
    assert_eq!(edits.len(), 2);
    assert_eq!(*secrets_of(&edits[1]), json!([]));
    expect(&said(cx, window), &[secret_words::NONE]);
}

#[gpui_kit::test]
async fn only_an_admin_sees_which_secrets_there_are(cx: &mut TestAppContext) {
    for (secrets, said_of_them) in [
        (
            &[common::DATABASE_PASSWORD][..],
            Some(secret_words::hidden(1)),
        ),
        (&[], None),
    ] {
        let fixture = Fixture::signed_in();
        let service = common::with_secrets(common::healthy_service(), secrets);
        let refused = FakeResponse::problem(404, "not_found");
        // Such an answer could also come from an older installation.
        let contract = common::contract(common::known(""));
        fixture
            .api
            .reply("getOpenApi", FakeResponse::new(200, contract));
        let window = with_secrets(cx, &fixture, service, refused).await;
        let tree = said(cx, window);
        match said_of_them {
            Some(hidden) => expect(&tree, &[&hidden]),
            None => assert!(!tree.contains(secret_words::SECTION), "{tree}"),
        }
        assert!(!tree.contains(secret_words::NEW), "{tree}");
    }
}
