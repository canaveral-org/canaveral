//! The panel of one service beside a canvas, against a fake API with made-up
//! data. The same panel as a screen of its own is in `services`.

mod common;

use std::{cell::RefCell, rc::Rc};

use canaveral_console::{
    model::route::Route,
    service_panel::{
        self,
        model::{facts::NameUse, text as words},
    },
};
use canaveral_sdk::{testing::FakeResponse, types::Id};
use common::{
    click, click_within, dialog_open, open, operations, press, settle, spoken, window_options,
    Fixture, LAB, PROJECT, SERVICE,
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
            "Healthy. 3 of 3 copies healthy",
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
            "Being prepared",
        ],
    );
    // The other route of the project leads elsewhere, and what only a few
    // people need is closed.
    for hidden in ["5432", common::IMAGE, common::UPLOADS, common::NODE_TWO] {
        assert!(!tree.contains(hidden), "shows {hidden}: {tree}");
    }
    click(cx, window, "technical");
    expect(&said(cx, window), &[common::IMAGE, common::UPLOADS]);
}

#[gpui_kit::test]
async fn an_address_is_copied_with_one_click(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    for (row, address) in [(0, "https://app.example.com"), (1, "example-api:8080")] {
        click_within(cx, window, ElementId::from(row as usize), "copy");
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
async fn a_service_without_volumes_does_not_read_them(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::stuck_service()).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &[
            "Waiting for a node",
            "Without a node",
            "2 copies cannot be placed: no node has enough of its budget free.",
            "1 copy cannot be placed: the node is draining.",
        ],
    );
    assert!(!tree.contains(words::VOLUMES), "{tree}");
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
    for operation in ["listRoutes", "listVolumes", "listServices"] {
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
    ];
    expect(&tree, &unread);
    // The volumes are in what the service asks for, so they are shown.
    expect(&tree, &["/var/lib/uploads"]);
    for wrong in ["example-api:8080", words::NO_ADDRESS] {
        assert!(!tree.contains(wrong), "shows {wrong}: {tree}");
    }

    let answer = |operation: &str, body| fixture.api.reply(operation, FakeResponse::new(200, body));
    answer("listRoutes", common::routes());
    answer("listVolumes", common::volumes());
    answer("listServices", common::service_resources());
    for part in ["routes-unread", "name-unread", "volumes-unread"] {
        click_within(cx, window, ElementId::from(part), "again");
    }
    let tree = said(cx, window);
    expect(
        &tree,
        &["https://app.example.com", "example-api:8080", "10 GB"],
    );
    for gone in unread {
        assert!(!tree.contains(gone), "shows {gone}: {tree}");
    }
}
