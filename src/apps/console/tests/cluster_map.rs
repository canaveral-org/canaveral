//! The map of the cluster on the Nodes screen, with a fake API.

mod common;

use std::time::Duration;

use canaveral_console::{
    api::Session,
    bridge,
    model::{
        route::Route,
        text::{map as words, nodes as nodes_words},
    },
    shell::Shell,
};
use canaveral_sdk::testing::FakeResponse;
use common::{
    click, contract, dialog_open, known, machine_id, no_use, node_usage, nodes, open, operations,
    press, settle, spoken, spread, visit, walk, Fixture, NODE_ONE,
};
use gpui_kit::{
    test::{TestQueryExt as _, TestWindowExt as _},
    AnyWindowHandle, AppContext as _, Entity, Pixels, Point, TestAppContext,
};
use serde_json::json;

async fn on_map(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    (window, shell)
}

fn assert_spoken(tree: &str, expected: &[&str]) {
    for expected in expected {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn the_map_says_how_full_each_machine_is_and_what_runs_there(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, shell) = on_map(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            "Birch. Runs the cluster · 8 CPUs · 16 GB. Healthy.",
            "Maple. 4 CPUs · 4 GB. Away for 2 hours.",
            // What is in use comes before what is reserved.
            "% in use, ",
            "% reserved",
            "Canaveral does not measure use on a Mac yet",
            "There is no contact with this machine. These are its last numbers",
            // More than its budget of nothing, and still not too full.
            "Willow. 64 CPUs · 256 GB. Healthy. Processor ",
            words::NO_ROOM_SET,
            "orders data, 10 GB, healthy",
            "render, 2 copies. No machine has enough room left.",
            // A virtual machine is on its machine too.
            "Runs api, has a problem; example-builder, virtual machine, healthy",
            "1 machine is away · 1 app needs attention · render: no machine has enough room left",
        ],
    );
    // A machine opens with the keyboard as well as with a click.
    fixture.answer_machine(5, &machine_id(0));
    click(cx, window, format!("open-{}", machine_id(0)));
    let id = machine_id(0).parse().unwrap();
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Node(id));
}

#[gpui_kit::test]
async fn a_machine_opens_beside_the_map_and_closes_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, shell) = on_map(cx, &fixture).await;
    let route = |cx: &mut TestAppContext| cx.update(|cx| shell.read(cx).route());
    let node = Route::Node(machine_id(1).parse().unwrap());
    let panel = r#""role": "Complementary""#;
    assert!(!spoken(cx, window).contains(panel));

    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    spoken(cx, window);
    settle(cx);
    assert_eq!(route(cx), node);
    let tree = spoken(cx, window);
    // A screen reader is at the panel now, by the name of the machine.
    let at: serde_json::Value = serde_json::from_str(&tree).unwrap();
    let focus = at["gpui_focus"].as_str().unwrap();
    assert_eq!(at["nodes"][focus]["aria"]["label"], "Cedar", "{tree}");
    // The other machines are still there.
    assert_spoken(&tree, &[panel, words::RUNS_HERE, "Birch. Runs the cluster"]);
    assert!(!tree.contains(words::REMOVE_AWAY), "{tree}");
    assert_spoken(&tree, &["Processor: ", " of 4 CPUs in use, ", "Debian 12"]);

    // The keyboard is in the panel, and goes back to the card.
    press(cx, window, &["escape"]);
    assert_eq!(route(cx), Route::Nodes);
    assert!(!spoken(cx, window).contains(panel));
    press(cx, window, &["enter"]);
    assert_eq!(route(cx), node);
    click(cx, window, "close-panel");
    assert_eq!(route(cx), Route::Nodes);

    // One that is away says so, and that its numbers are old.
    fixture.answer_machine(5, &machine_id(3));
    click(cx, window, format!("open-{}", machine_id(3)));
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            "Away for 2 hours. 4 CPUs",
            "Last heard from on 14 December 2025, 21:55 UTC.",
            words::REMOVE_AWAY,
        ],
    );

    // What runs there opens, and Back returns to the machine.
    assert_spoken(&tree, &["Open mailer of Example Website"]);
    fixture.answer_every_read(1);
    let mailer = "2c000000-0000-4000-8000-000000000103";
    click(cx, window, format!("open-tile-panel-{mailer}-App-0"));
    let opened = route(cx);
    assert!(matches!(opened, Route::Service(..)), "{opened:?}");
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_back(window, cx));
    })
    .unwrap();
    assert_eq!(route(cx), Route::Node(machine_id(3).parse().unwrap()));
    // The keyboard is in the panel again.
    spoken(cx, window);
    press(cx, window, &["escape"]);
    assert_eq!(route(cx), Route::Nodes);
}

#[gpui_kit::test]
async fn a_machine_says_how_much_of_it_each_app_takes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            "Processor 37% in use, 6% reserved. Memory ",
            "Processor 12% in use, 13% reserved. Memory ",
            &format!("{}. Processor 25% in use, ", words::REST),
        ],
    );
    assert!(!tree.contains(words::USES_FAILED), "{tree}");
}

/// The panel of a machine with one app, where the API gives `answer` about what
/// that uses.
async fn on_machine_where(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    answer: FakeResponse,
) -> AnyWindowHandle {
    fixture.api.reply("getServiceMetrics", answer);
    fixture.answer_cluster(2);
    let (window, _) = on_map(cx, fixture).await;
    fixture.answer_machine(2, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    window
}

#[gpui_kit::test]
async fn without_access_to_its_use_an_app_has_only_what_it_reserves(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = on_machine_where(cx, &fixture, FakeResponse::problem(403, "forbidden")).await;
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            "Processor 13% reserved. Memory ",
            &format!("{}. Processor ", words::REST),
        ],
    );
    let rest = format!("{}. Processor 30% in use", words::REST);
    assert!(!tree.contains(&rest), "{tree}");
    assert!(!tree.contains(words::USES_FAILED), "{tree}");
}

#[gpui_kit::test]
async fn a_failed_read_of_what_apps_use_can_be_repeated(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = on_machine_where(cx, &fixture, FakeResponse::problem(500, "internal")).await;
    assert_spoken(
        &spoken(cx, window),
        &["Processor 13% reserved. Memory ", words::USES_FAILED],
    );
    click(cx, window, "retry-uses");
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            "Processor 44% in use, 13% reserved. Memory ",
            &format!("{}. Processor 30% in use", words::REST),
        ],
    );
    assert!(!tree.contains(words::USES_FAILED), "{tree}");
}

#[gpui_kit::test]
async fn the_last_hour_of_a_machine_ends_where_it_went_silent(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(6);
    let (window, _) = on_map(cx, &fixture).await;
    let opened = |cx: &mut TestAppContext, index: usize| {
        fixture.answer_machine(6, &machine_id(index));
        click(cx, window, format!("open-{}", machine_id(index)));
        spoken(cx, window)
    };
    let tree = opened(cx, 1);
    assert_spoken(&tree, &["Memory in the last hour: at most "]);
    assert!(!tree.contains("nothing for the last"), "{tree}");
    let tree = opened(cx, 3);
    let silent = "Memory in the last hour: at most 97%, nothing for the last 12 minutes";
    assert_spoken(&tree, &["Away for 12 minutes", silent]);
    // Nothing is measured on a Mac.
    let tree = opened(cx, 4);
    assert!(!tree.contains("in the last hour"), "{tree}");
}

#[gpui_kit::test]
async fn a_machine_that_does_not_say_how_much_it_has_is_not_full(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let hour = json!({
        "nodeId": machine_id(1), "now": 1_765_756_800, "state": "current",
        "capacity": { "cpuMillicores": 4000, "memoryBytes": 0 },
        "points": { "start": 1_765_756_780, "stepSeconds": 10,
                    "cpuMillicores": [1000, 2000, 1000], "memoryBytes": [100, 200, 100],
                    "networkReceiveBytesPerSecond": [0, 0, 0],
                    "networkSendBytesPerSecond": [0, 0, 0] },
    });
    let reply = FakeResponse::new(200, hour);
    fixture.api.reply("getNodeMetrics", reply);
    fixture.answer_cluster(2);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(2, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["Processor in the last hour: at most 50%"]);
    assert!(!tree.contains("Memory in the last hour"), "{tree}");

    // The next look asks only for what is new.
    fixture.answer_cluster(2);
    fixture.answer_machine(2, &machine_id(1));
    next_look(cx, window);
    let queries: Vec<_> = fixture
        .api
        .requests()
        .into_iter()
        .filter(|sent| sent.operation == "getNodeMetrics")
        .map(|sent| format!("{:?}", sent.query))
        .collect();
    assert_eq!(queries.len(), 2);
    assert!(!queries[0].contains("since"), "{queries:?}");
    assert!(queries[1].contains("1765756800"), "{queries:?}");
}

#[gpui_kit::test]
async fn a_failed_read_of_the_last_hour_can_be_repeated(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let failed = FakeResponse::problem(500, "internal");
    fixture.api.reply("getNodeMetrics", failed);
    fixture.answer_cluster(2);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(2, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    assert_spoken(&spoken(cx, window), &[words::HOUR_FAILED]);
    click(cx, window, "retry-hour");
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["Memory in the last hour: at most "]);
    assert!(!tree.contains(words::HOUR_FAILED), "{tree}");
}

#[gpui_kit::test]
async fn emptying_a_machine_says_what_moves_and_what_stops(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    // Everything on this one moves.
    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    spoken(cx, window);
    click(cx, window, "empty");
    let tree = spoken(cx, window);
    assert_spoken(&tree, &[nodes_words::EMPTY_INTRO]);
    // The virtual machine on it is known by name.
    assert_eq!(listed(&tree, nodes_words::RESTARTS), ["example-builder"]);
    assert!(!tree.contains(nodes_words::VMS_STOP), "{tree}");
    assert!(!tree.contains(nodes_words::STOPS), "{tree}");
    assert!(!tree.contains(nodes_words::ADDRESSES_STAY), "{tree}");
    assert_eq!(listed(&tree, nodes_words::MOVES), ["web"]);
    // Nothing promises that an app that is down keeps running.
    assert_eq!(listed(&tree, nodes_words::MOVES_UNWELL), ["api"]);
    click(cx, window, "cancel");
    cx.executor().advance_clock(Duration::from_secs(1));

    // The data of one app is on this one, so that app cannot go. This one has
    // public addresses too.
    fixture.answer_machine(5, &machine_id(2));
    click(cx, window, format!("open-{}", machine_id(2)));
    spoken(cx, window);
    click(cx, window, "empty");
    let tree = spoken(cx, window);
    assert_eq!(listed(&tree, nodes_words::MOVES), ["mailer"]);
    assert_eq!(listed(&tree, nodes_words::STOPS), ["orders"]);
    assert_spoken(&tree, &[nodes_words::ADDRESSES_STAY]);
}

#[gpui_kit::test]
async fn a_virtual_machine_with_a_disk_is_not_promised_another_machine(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(40, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    spoken(cx, window);
    click(cx, window, "empty");
    let tree = spoken(cx, window);
    assert_spoken(&tree, &[nodes_words::VMS_WITH_DISKS_STOP]);
    assert!(!tree.contains(nodes_words::VMS_STOP), "{tree}");
}

/// The first word of each item in the list `name`.
fn listed(tree: &str, name: &str) -> Vec<String> {
    let tree: serde_json::Value = serde_json::from_str(tree).unwrap();
    let nodes = tree["nodes"].as_object().unwrap();
    let is =
        |node: &&serde_json::Value| node["aria"]["label"] == name && node["aria"]["role"] == "List";
    let list = nodes
        .values()
        .find(is)
        .unwrap_or_else(|| panic!("no {name}: {tree}"));
    let items = list["children"].as_array().unwrap().iter();
    items
        .filter_map(|id| nodes[id.as_str()?]["aria"]["label"].as_str())
        .map(|label| label.split([' ', ',']).next().unwrap().to_owned())
        .collect()
}

#[gpui_kit::test]
async fn a_machine_that_the_map_lacks_has_no_state(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_metrics(Vec::new());
    fixture
        .api
        .reply("listNodes", FakeResponse::problem(500, "internal"));
    fixture.answer_one_project();
    fixture
        .api
        .reply("listServices", FakeResponse::problem(403, "forbidden"));
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_node();
    visit(cx, window, &shell, Route::Node(NODE_ONE.parse().unwrap()));
    let tree = spoken(cx, window);
    // It can still be changed, by its own read.
    assert_spoken(&tree, &[words::STATE_UNKNOWN, "Debian 12"]);
    assert!(!tree.contains(words::HEALTHY), "{tree}");
}

#[gpui_kit::test]
async fn an_app_lights_up_on_every_machine_that_has_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, _) = on_map(cx, &fixture).await;
    assert_spoken(&spoken(cx, window), &[words::RINGS, "Light up web"]);
    // Its button keeps it lit up, with how many machines have it.
    let light = "light-2c000000-0000-4000-8000-000000000100";
    click(cx, window, light);
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["web is on 10 machines", "Stop lighting up web"]);
    assert!(!tree.contains(words::RINGS), "{tree}");
    click(cx, window, light);
    let tree = spoken(cx, window);
    assert_spoken(&tree, &[words::RINGS]);
    assert!(!tree.contains("web is on"), "{tree}");
}

#[gpui_kit::test]
async fn an_app_in_the_panel_lights_up_under_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    assert_spoken(&spoken(cx, window), &[words::RINGS]);
    // Past the button that closes the panel, to the first app.
    press(cx, window, &["tab", "tab"]);
    spoken(cx, window);
    settle(cx);
    assert_spoken(&spoken(cx, window), &["api is on 1 machine"]);
    press(cx, window, &["escape"]);
    assert_spoken(&spoken(cx, window), &[words::RINGS]);
}

/// Where the card with the focus is, and the name of its machine.
fn focused_card(cx: &mut TestAppContext, window: AnyWindowHandle) -> (Point<Pixels>, String) {
    assert_eq!(walk::hidden_focus(cx, window), None);
    cx.update_window(window, |_, window, _| {
        let elements = window.elements().into_iter();
        let focused = elements
            .filter(|element| element.focused() == Some(true))
            .max_by_key(|element| element.path().len())
            .unwrap();
        let name = focused.label().unwrap_or_default();
        let name = name.split('.').next().unwrap().to_owned();
        (focused.bounds().origin, name)
    })
    .unwrap()
}

/// Goes past all that is above the map with the keyboard.
fn to_the_first_machine(cx: &mut TestAppContext, window: AnyWindowHandle) {
    for _ in 0..60 {
        press(cx, window, &["tab"]);
        if common::focused(cx, window).starts_with("Birch.") {
            return;
        }
    }
    panic!("the keyboard does not come to the first machine");
}

#[gpui_kit::test]
async fn the_arrow_keys_go_from_machine_to_machine(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, shell) = on_map(cx, &fixture).await;
    to_the_first_machine(cx, window);
    let (first, name) = focused_card(cx, window);
    assert_eq!(name, "Birch");
    press(cx, window, &["right"]);
    let (beside, name) = focused_card(cx, window);
    assert_eq!(name, "Alder");
    assert!(beside.x > first.x && beside.y == first.y);
    // Straight down and up again, however many are in a row.
    press(cx, window, &["down"]);
    let (_, below) = focused_card(cx, window);
    assert_ne!(below, "Alder");
    press(cx, window, &["up"]);
    assert_eq!(focused_card(cx, window).1, "Alder");
    press(cx, window, &["left", "down"]);
    let (under, _) = focused_card(cx, window);
    assert!(under.x == first.x && under.y > first.y);
    // The last one comes into view, and it is the one that adds a machine.
    press(cx, window, &["end"]);
    assert_eq!(focused_card(cx, window).1, words::ADD);
    press(cx, window, &["right"]);
    assert_eq!(focused_card(cx, window).1, words::ADD);
    press(cx, window, &["home"]);
    assert_eq!(focused_card(cx, window).1, "Birch");

    // It opens as with a click.
    fixture.answer_machine(40, NODE_ONE);
    press(cx, window, &["enter"]);
    let open = Route::Node(NODE_ONE.parse().unwrap());
    assert_eq!(cx.update(|cx| shell.read(cx).route()), open);
}

#[gpui_kit::test]
async fn a_row_of_cards_does_not_break_early_with_larger_text(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, _) = on_map(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(110, cx));
    to_the_first_machine(cx, window);
    // At these widths the cards leave next to nothing of the row.
    for width in [866., 899., 1_524., 1_579.] {
        let size = gpui_kit::size(gpui_kit::px(width), gpui_kit::px(800.));
        gpui_kit::VisualTestContext::from_window(window, cx).simulate_resize(size);
        settle(cx);
        spoken(cx, window);
        settle(cx);
        press(cx, window, &["home"]);
        let (first, name) = focused_card(cx, window);
        assert_eq!(name, "Birch");
        press(cx, window, &["down"]);
        let (under, name) = focused_card(cx, window);
        assert_ne!(name, "Birch");
        assert_eq!(under.x, first.x, "{name} at {width}");
    }
}

#[gpui_kit::test]
async fn an_app_that_was_opened_is_not_lit_up_any_more(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, shell) = on_map(cx, &fixture).await;
    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    press(cx, window, &["tab", "tab"]);
    spoken(cx, window);
    settle(cx);
    assert_spoken(&spoken(cx, window), &["api is on 1 machine"]);

    // The button goes with the whole screen, and cannot say that it did.
    fixture.answer_every_read(1);
    press(cx, window, &["enter"]);
    let opened = cx.update(|cx| shell.read(cx).route());
    assert!(matches!(opened, Route::Service(..)), "{opened:?}");
    fixture.answer_cluster(5);
    visit(cx, window, &shell, Route::Nodes);
    let tree = spoken(cx, window);
    assert_spoken(&tree, &[words::RINGS]);
    assert!(!tree.contains("api is on"), "{tree}");
}

/// Answers the next look at the cluster of `count` machines without its apps,
/// and the one after that with them.
fn answer_without_apps(fixture: &Fixture, count: usize) {
    let none = json!({ "items": [], "nextCursor": null });
    let reply = FakeResponse::new(200, none);
    fixture.api.reply("listServices", reply);
    fixture.answer_cluster(count);
    fixture.answer_cluster(count);
}

/// Waits until all but one of the answers were taken in.
fn until_only_one_is_out(cx: &mut TestAppContext) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if cx.update(|cx| bridge::pending(cx)) == 1 {
            cx.run_until_parked();
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("not one answer is still out");
}

fn next_look(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    cx.executor().advance_clock(Duration::from_secs(15));
    settle(cx);
    spoken(cx, window)
}

/// What the keyboard is on, by its name.
fn focused(tree: &str) -> String {
    let at: serde_json::Value = serde_json::from_str(tree).unwrap();
    let focus = at["gpui_focus"].as_str().unwrap();
    let label = at["nodes"][focus]["aria"]["label"].as_str();
    label.unwrap_or_default().to_owned()
}

/// Answers the next look at the cluster of `count` machines with `web` as its
/// only app.
fn answer_only_web(fixture: &Fixture, count: usize) {
    let mut web = spread(0, "web", &[0, 1]);
    web.as_object_mut().unwrap().remove("replicaSteps");
    let only = json!({ "items": [web], "nextCursor": null });
    let reply = FakeResponse::new(200, only);
    fixture.api.reply("listServices", reply);
    fixture.answer_cluster(count);
}

#[gpui_kit::test]
async fn the_keyboard_stays_on_an_app_while_others_go(cx: &mut TestAppContext) {
    // Above the map of many machines.
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, _) = on_map(cx, &fixture).await;
    click(cx, window, "light-2c000000-0000-4000-8000-000000000100");
    assert_eq!(focused(&spoken(cx, window)), "Stop lighting up web");
    answer_only_web(&fixture, 40);
    let tree = next_look(cx, window);
    assert_spoken(&tree, &["web is on 10 machines"]);
    assert!(!tree.contains("Light up api"), "{tree}");
    assert_eq!(focused(&tree), "Stop lighting up web");
}

#[gpui_kit::test]
async fn the_keyboard_stays_on_an_app_in_the_panel_while_others_go(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    fixture.answer_machine(5, &machine_id(0));
    click(cx, window, format!("open-{}", machine_id(0)));
    spoken(cx, window);
    // Past the button that closes the panel and past the first app.
    press(cx, window, &["tab", "tab", "tab"]);
    spoken(cx, window);
    settle(cx);
    let tree = spoken(cx, window);
    assert_eq!(focused(&tree), "Open web of Example Website");
    assert_spoken(&tree, &["Open blog of Example Website", "web is on "]);

    fixture.answer_machine(5, &machine_id(0));
    answer_only_web(&fixture, 5);
    // What web uses is read once more, now that it is the only one.
    fixture
        .api
        .reply("getServiceMetrics", FakeResponse::new(200, no_use()));
    let tree = next_look(cx, window);
    assert!(!tree.contains("Open blog"), "{tree}");
    assert_eq!(focused(&tree), "Open web of Example Website");
    press(cx, window, &["escape"]);
    assert_spoken(&spoken(cx, window), &[words::RINGS]);
}

/// Moves the pointer to the corner of the window, where nothing is.
fn point_at_nothing(cx: &mut TestAppContext, window: AnyWindowHandle) {
    use gpui_kit::InputEvent as _;
    cx.update_window(window, |_, window, cx| {
        let event = gpui_kit::MouseMoveEvent {
            position: gpui_kit::point(gpui_kit::px(1.), gpui_kit::px(1.)),
            ..Default::default()
        };
        window.dispatch_event(event.to_platform_input(), cx);
        window.render_frame(cx);
    })
    .unwrap();
    settle(cx);
}

#[gpui_kit::test]
async fn an_app_that_is_gone_does_not_stay_lit_up(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(40);
    let (window, _) = on_map(cx, &fixture).await;
    let web = "2c000000-0000-4000-8000-000000000100";
    click(cx, window, format!("light-{web}"));
    assert_spoken(&spoken(cx, window), &["Stop lighting up web"]);

    answer_without_apps(&fixture, 40);
    let tree = next_look(cx, window);
    assert!(!tree.contains("lighting up web"), "{tree}");
    point_at_nothing(cx, window);
    // Nothing remembers it when it is back.
    let tree = next_look(cx, window);
    assert_spoken(&tree, &[words::RINGS, "Light up web"]);
    assert!(!tree.contains("Stop lighting up"), "{tree}");
}

#[gpui_kit::test]
async fn a_tile_that_goes_from_under_the_pointer_is_not_lit_up(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    let web = "2c000000-0000-4000-8000-000000000100";
    let tile = format!("tile-{}-{web}-App-0", machine_id(0));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.hover(gpui_kit::ElementId::Name(tile.into()), cx);
    })
    .unwrap();
    settle(cx);
    assert_spoken(&spoken(cx, window), &["web is on "]);

    answer_without_apps(&fixture, 5);
    next_look(cx, window);
    // The tile is not there to say that the pointer leaves.
    point_at_nothing(cx, window);
    let tree = next_look(cx, window);
    assert_spoken(&tree, &[words::RINGS, "web"]);
    assert!(!tree.contains("web is on "), "{tree}");
}

#[gpui_kit::test]
async fn an_app_does_not_stay_lit_up_without_its_button(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, _) = on_map(cx, &fixture).await;
    let resize = |cx: &mut TestAppContext, width: f32| {
        let size = gpui_kit::size(gpui_kit::px(width), gpui_kit::px(800.));
        gpui_kit::VisualTestContext::from_window(window, cx).simulate_resize(size);
        settle(cx);
        spoken(cx, window);
        settle(cx);
        spoken(cx, window)
    };
    // Five machines have small cards and the buttons only beside a panel that
    // leaves them little room.
    assert!(!resize(cx, 720.).contains("Light up web"));
    fixture.answer_machine(5, &machine_id(1));
    click(cx, window, format!("open-{}", machine_id(1)));
    assert_spoken(&resize(cx, 720.), &["Light up web"]);
    click(cx, window, "light-2c000000-0000-4000-8000-000000000100");
    assert_spoken(&spoken(cx, window), &["Stop lighting up web"]);
    click(cx, window, "close-panel");
    let tree = resize(cx, 720.);
    assert!(!tree.contains("ight up web"), "{tree}");
    assert_spoken(&tree, &[words::RINGS]);
    assert!(!tree.contains("web is on"), "{tree}");
}

#[gpui_kit::test]
async fn a_machine_that_only_runs_the_cluster_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(4);
    let (window, _) = on_map(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(!tree.contains("does not say how it is"), "{tree}");
    // It reported ten hours before the others, and it is what answered.
    let whole = "Birch. Runs the cluster · 8 CPUs · 16 GB. Takes no apps. Processor 21% in use. Memory 44% in use";
    assert_spoken(
        &tree,
        &[
            &format!(r#""label": "{whole}""#),
            "Volume, 5 GB, being removed",
        ],
    );
    fixture.answer_machine(4, &machine_id(0));
    click(cx, window, format!("open-{}", machine_id(0)));
    let tree = spoken(cx, window);
    assert_spoken(&tree, &[r#""label": "Runs the cluster. 8 CPUs · 16 GB""#]);
}

#[gpui_kit::test]
async fn projects_without_access_are_said_and_not_guessed_at(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_machines();
    fixture.answer_one_project();
    fixture
        .api
        .reply("listServices", FakeResponse::problem(403, "forbidden"));
    let (window, _) = on_map(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &["Every machine is healthy", &words::hidden(6).unwrap()],
    );
    assert!(!tree.contains("Everything is healthy"), "{tree}");
    assert!(!tree.contains(words::NOTHING_HERE), "{tree}");
}

#[gpui_kit::test]
async fn a_failed_read_of_the_work_leaves_the_machines_and_can_be_repeated(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, nodes()));
    fixture.answer_metrics(Vec::new());
    let mut usage = node_usage();
    for amount in ["cpuMillicores", "memoryBytes"] {
        usage["permanent"]["reserved"][amount] = json!(0);
    }
    for _ in 0..2 {
        fixture
            .api
            .reply("getNodeUsage", FakeResponse::new(200, usage.clone()));
    }
    fixture.answer_one_project();
    let (window, _) = {
        let failed = FakeResponse::problem(500, "internal");
        fixture.api.reply("listServices", failed.clone());
        fixture.api.reply("listServices", failed);
        on_map(cx, &fixture).await
    };
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["Node One. Runs the cluster", words::WORK_FAILED]);
    assert!(!tree.contains(words::NOTHING_HERE), "{tree}");

    let empty = json!({ "items": [], "nextCursor": null });
    fixture
        .api
        .reply("listOrganisations", FakeResponse::new(200, empty));
    click(cx, window, "retry-work");
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::WORK_FAILED), "{tree}");
    assert_spoken(&tree, &[words::NOTHING_HERE, "Everything is healthy"]);
}

#[gpui_kit::test]
async fn a_machine_without_measurements_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(5);
    let (window, shell) = on_map(cx, &fixture).await;
    let id = machine_id(4);
    fixture.answer_machine(5, &id);
    visit(cx, window, &shell, Route::Node(id.parse().unwrap()));
    let tree = spoken(cx, window);
    assert_spoken(
        &tree,
        &[
            &format!("Processor: {}, ", words::USE_UNKNOWN),
            " of 12 CPUs reserved",
            r#""label": "Canaveral does not measure use on a Mac yet.""#,
        ],
    );
}

#[gpui_kit::test]
async fn a_failed_read_of_the_use_leaves_what_is_reserved(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let failed = FakeResponse::problem(500, "internal");
    fixture.api.reply("listNodeMetrics", failed);
    fixture.answer_cluster(2);
    let (window, _) = on_map(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["% reserved", words::METRICS_FAILED]);
    assert!(!tree.contains("% in use"), "{tree}");
    // The answer of the cluster is the next in line.
    click(cx, window, "retry-metrics");
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["% in use"]);
    assert!(!tree.contains(words::METRICS_FAILED), "{tree}");
}

#[gpui_kit::test]
async fn an_older_installation_without_measurements_is_noticed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let missing = FakeResponse::problem(404, "not_found");
    fixture.api.reply("listNodeMetrics", missing);
    fixture.answer_cluster(2);
    let contract = contract(known("listNodeMetrics"));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    let (window, _) = on_map(cx, &fixture).await;
    settle(cx);
    // Only the measurements are missing, so the map stays.
    assert_spoken(&spoken(cx, window), &["% reserved"]);
    let older = cx.update(|cx| {
        let session = Session::global(cx).read(cx);
        session.compatibility().is_some_and(|found| found.older())
    });
    assert!(older);
}

#[gpui_kit::test]
async fn a_failed_read_of_what_is_reserved_says_so_and_can_be_repeated(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::problem(500, "internal"));
    fixture.answer_cluster(1);
    let (window, _) = on_map(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["Birch. Runs the cluster", words::USAGE_FAILED]);
    assert!(!tree.contains("% reserved"), "{tree}");

    click(cx, window, "retry-usage");
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["% reserved"]);
    assert!(!tree.contains(words::USAGE_FAILED), "{tree}");
}

#[gpui_kit::test]
async fn the_map_rests_while_another_screen_is_open(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(1);
    let (window, shell) = on_map(cx, &fixture).await;
    let reads = || {
        let of = |name: &str| {
            let all = operations(&fixture);
            all.iter().filter(|operation| *operation == name).count()
        };
        (of("getNodeUsage"), of("listServices"))
    };
    let wait = |cx: &mut TestAppContext| {
        fixture.answer_cluster(1);
        cx.executor().advance_clock(Duration::from_secs(15));
        settle(cx);
    };
    assert_eq!(reads(), (1, 1));
    wait(cx);
    assert_eq!(reads(), (2, 2));
    assert_spoken(&spoken(cx, window), &["Everything is healthy"]);

    // Both reads stop as soon as the map leaves the screen.
    visit(cx, window, &shell, Route::Connection);
    for _ in 0..4 {
        fixture
            .api
            .reply("getMe", FakeResponse::new(200, common::operator()));
        cx.executor().advance_clock(Duration::from_secs(15));
        settle(cx);
        assert_eq!(reads(), (2, 2));
    }
    // It catches up at once. What it said before may be hours old, so the map
    // says that it looks again until the new answer is there.
    let old = ["Everything is healthy", "% reserved", "orders"];
    let work = fixture.api.reply_later("listServices");
    fixture.answer_cluster(1);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Nodes, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    until_only_one_is_out(cx);
    let tree = spoken(cx, window);
    assert_spoken(&tree, &old);
    assert_spoken(&tree, &[words::CATCHING_UP]);
    let none = json!({ "items": [], "nextCursor": null });
    work.send(FakeResponse::new(200, none));
    settle(cx);
    let tree = spoken(cx, window);
    for gone in ["orders", words::CATCHING_UP] {
        assert!(!tree.contains(gone), "{gone}: {tree}");
    }
    assert_eq!(reads(), (3, 3));
    wait(cx);
    assert_eq!(reads(), (4, 4));
}

#[gpui_kit::test]
async fn a_ring_on_its_way_already_says_the_new_number(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(2);
    let (window, _) = on_map(cx, &fixture).await;
    assert_spoken(&spoken(cx, window), &["Processor 74% in use"]);
    let now = 1_765_756_800;
    let looks = [(false, 75), (true, 90)];
    for (_, used) in looks {
        fixture.answer_metrics(vec![json!({
            "nodeId": machine_id(1), "now": now, "state": "current",
            "capacity": { "cpuMillicores": 100, "memoryBytes": 100 },
            "latest": { "at": now, "cpuMillicores": used, "memoryBytes": 50 },
        })]);
    }
    for (less, used) in looks {
        cx.update(|cx| cx.set_reduce_motion(less));
        fixture.answer_cluster(2);
        let tree = next_look(cx, window);
        assert_spoken(&tree, &[&format!("Processor {used}% in use")]);
    }
}

#[gpui_kit::test]
async fn a_machine_that_was_out_of_sight_says_that_its_numbers_are_old(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(2);
    let (window, shell) = on_map(cx, &fixture).await;
    let machine = Route::Node(machine_id(1).parse().unwrap());
    let answer = || fixture.answer_machine(2, &machine_id(1));
    answer();
    click(cx, window, format!("open-{}", machine_id(1)));
    let used = "Processor 44% in use, 13% reserved. Memory ";
    assert_spoken(&spoken(cx, window), &[used]);

    visit(cx, window, &shell, Route::Connection);
    for _ in 0..4 {
        fixture
            .api
            .reply("getMe", FakeResponse::new(200, common::operator()));
        cx.executor().advance_clock(Duration::from_secs(15));
        settle(cx);
    }
    let measured = fixture.api.reply_later("listNodeMetrics");
    fixture.answer_cluster(2);
    answer();
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(machine, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    until_only_one_is_out(cx);
    assert_spoken(
        &spoken(cx, window),
        &[r#""role": "Complementary""#, used, words::CATCHING_UP],
    );
    let now = 1_765_756_800;
    let newer = json!({ "nodes": [{
        "nodeId": machine_id(1), "now": now, "state": "current",
        "capacity": { "cpuMillicores": 100, "memoryBytes": 100 },
        "latest": { "at": now, "cpuMillicores": 75, "memoryBytes": 50 },
    }] });
    measured.send(FakeResponse::new(200, newer));
    settle(cx);
    let tree = spoken(cx, window);
    assert_spoken(&tree, &["Processor 75% in use"]);
    for gone in [used, words::CATCHING_UP] {
        assert!(!tree.contains(gone), "{gone}: {tree}");
    }
}

#[gpui_kit::test]
async fn coming_back_to_the_map_retries_a_read_that_failed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getNodeUsage", FakeResponse::problem(503, "unavailable"));
    fixture.answer_cluster(1);
    let (window, shell) = on_map(cx, &fixture).await;
    let reads = || {
        let all = operations(&fixture);
        all.iter().filter(|name| *name == "getNodeUsage").count()
    };
    visit(cx, window, &shell, Route::Connection);
    cx.executor().advance_clock(Duration::from_secs(5));
    fixture.answer_cluster(1);
    visit(cx, window, &shell, Route::Nodes);
    assert_eq!(reads(), 2);
    fixture.answer_cluster(1);
    cx.executor().advance_clock(Duration::from_secs(10));
    settle(cx);
    assert_eq!(reads(), 2);
}

#[gpui_kit::test]
async fn the_empty_place_adds_a_machine(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_cluster(1);
    let (window, _) = on_map(cx, &fixture).await;
    let asked = operations(&fixture).len();
    click(cx, window, "add-machine");
    assert!(dialog_open(cx, window));
    assert_eq!(operations(&fixture).len(), asked);
}

#[cfg(feature = "daemon-integration")]
#[path = "cluster_map/installed.rs"]
mod installed;
