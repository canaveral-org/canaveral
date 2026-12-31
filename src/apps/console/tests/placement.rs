//! The Placement screen, against a fake API with made-up data.

mod common;

use canaveral_console::{
    api::{Session, live},
    model::{
        errors,
        route::Route,
        text::{cluster, compatibility},
    },
    screens::placement::PlacementScreen,
    shell::Shell,
};
use canaveral_sdk::{ErrorCode, testing::FakeResponse};
use common::{
    Fixture, NODE_ONE, NODE_TWO, choose, click, click_far, contract, known, open, operations,
    press, retype, settle, spoken, visit,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{Value, json};

async fn on_placement(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_operator();
    fixture.answer_nodes();
    // Once for the map that leads here, and once for the form.
    fixture.answer_organisations();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    // The settings of the cluster lead here.
    click(cx, window, "cluster-settings");
    click(cx, window, "explain-placement");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Placement);
    spoken(cx, window);
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<PlacementScreen> {
    cx.update(|cx| shell.read(cx).screens().placement().unwrap().clone())
}

/// Fills the form, field by field, in its order.
fn fill(cx: &mut TestAppContext, window: AnyWindowHandle, shell: &Entity<Shell>, values: &[&str]) {
    let screen = screen(cx, shell);
    let fields = cx.update(|cx| screen.read(cx).fields().to_vec());
    assert_eq!(fields.len(), 4);
    for (field, value) in fields.iter().zip(values) {
        retype(cx, window, field, value);
    }
}

fn last_field(cx: &mut TestAppContext, shell: &Entity<Shell>) -> canaveral_console::kit::Field {
    let screen = screen(cx, shell);
    cx.update(|cx| screen.read(cx).fields()[3].clone())
}

fn amounts(cpu: u64, memory: u64) -> Value {
    json!({ "cpuMillicores": cpu, "memoryBytes": memory, "diskBytes": 0, "gpuMemoryBytes": 0 })
}

fn place(node: &str) -> Value {
    json!({
        "kind": "place", "node": { "nodeId": node, "incarnation": 1 },
        "resources": amounts(2000, 4 << 30), "borrowed": amounts(0, 0),
        "expectedRevision": 12,
    })
}

fn blocked(reason: &str) -> Value {
    json!({ "kind": "blocked", "reason": reason })
}

#[gpui_kit::test]
async fn a_query_is_sent_as_the_contract_encodes_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(&cluster::placement_intro()[1]), "{tree}");
    let organisation = common::LAB;
    choose(cx, window, "role", "A virtual machine");
    choose(cx, window, "architecture", "ARM, 64-bit");
    choose(cx, window, "organisation", "Example Lab");
    choose(cx, window, "required-node", "Node Two");
    fill(cx, window, &shell, &["2", "4 GB", "20 GiB", "0"]);
    click_far(cx, window, "failover");
    fixture.api.reply(
        "explainPlacement",
        FakeResponse::new(
            200,
            json!({
                "decision": place(NODE_TWO),
                "nodes": [
                    { "node": { "nodeId": NODE_ONE, "incarnation": 1 },
                      "decision": blocked("node_affinity_mismatch") },
                    { "node": { "nodeId": NODE_TWO, "incarnation": 1 },
                      "decision": place(NODE_TWO) },
                ],
            }),
        ),
    );
    // Enter in a field asks, as Explain does.
    let last = last_field(cx, &shell);
    retype(cx, window, &last, "0");
    press(cx, window, &["enter"]);

    let asked = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "explainPlacement")
        .unwrap();
    let mut query = asked.query.clone();
    query.sort();
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let mut expected = vec![
        pair("architecture", "aarch64"),
        pair("role", "vm"),
        pair("bucket", "permanent"),
        pair("cpuMillicores", "2000"),
        pair("memoryBytes", "4294967296"),
        pair("diskBytes", "21474836480"),
        pair("gpuMemoryBytes", "0"),
        pair("organisationId", organisation),
        pair("failover", "true"),
        pair("requiredNode", NODE_TWO),
    ];
    expected.sort();
    assert_eq!(query, expected);

    let tree = spoken(cx, window);
    let mismatch = errors::code(&ErrorCode::NodeAffinityMismatch);
    for expected in [
        "The installation would place it on Node Two.".to_owned(),
        format!("Node One, Would not take it. {}", mismatch.what),
        "Node Two, Would take it: 2 CPUs, 4 GB memory.".to_owned(),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }
}

/// The query of the last question.
fn last_query(fixture: &Fixture) -> Vec<(String, String)> {
    let mut asked = fixture.api.requests().into_iter();
    asked
        .rfind(|request| request.operation == "explainPlacement")
        .expect("a question")
        .query
        .clone()
}

fn value_of<'a>(query: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = query.iter().find(|(key, _)| key == name);
    found.map(|(_, value)| value.as_str())
}

fn no_node(fixture: &Fixture) {
    fixture.api.reply(
        "explainPlacement",
        FakeResponse::new(
            200,
            json!({ "decision": blocked("no_eligible_node"), "nodes": [] }),
        ),
    );
}

#[gpui_kit::test]
async fn work_for_a_while_cannot_ask_for_the_failover_reserve(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    let words = cluster::FAILOVER;
    click_far(cx, window, "failover");
    assert!(spoken(cx, window).contains(words));
    choose(cx, window, "bucket", "For a while");
    // The API refuses the two together.
    assert!(!spoken(cx, window).contains(words));
    fill(cx, window, &shell, &["1", "1 GiB", "0", "0"]);
    no_node(&fixture);
    click_far(cx, window, "explain");
    let query = last_query(&fixture);
    assert_eq!(value_of(&query, "bucket"), Some("ephemeral"));
    assert_ne!(value_of(&query, "failover"), Some("true"));
}

#[gpui_kit::test]
async fn a_chosen_node_that_is_no_longer_listed_is_still_shown(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_placement(cx, &fixture).await;
    choose(cx, window, "required-node", "Node Two");
    // The next refresh lists no node.
    fixture.api.reply(
        "listNodes",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    cx.update(live::nodes)
        .update(cx, |nodes, cx| nodes.reload(cx));
    settle(cx);
    let tree = spoken(cx, window);
    let shown = format!("{}, {NODE_TWO}", cluster::REQUIRED_NODE);
    assert!(tree.contains(&shown), "{tree}");
    no_node(&fixture);
    click_far(cx, window, "explain");
    assert_eq!(
        value_of(&last_query(&fixture), "requiredNode"),
        Some(NODE_TWO)
    );
}

#[gpui_kit::test]
async fn a_short_disconnect_keeps_what_was_asked(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    choose(cx, window, "required-node", "Node Two");
    no_node(&fixture);
    click_far(cx, window, "explain");
    let session = cx.update(|cx| Session::global(cx));
    fixture.api.disconnect("getMe");
    session.update(cx, |session, cx| session.retry_connection(cx));
    settle(cx);
    assert!(cx.update(|cx| session.read(cx).is_reconnecting()));
    // The same person goes on, so what they chose and read is still there.
    fixture.answer_operator();
    fixture.answer_nodes();
    fixture.answer_organisations();
    no_node(&fixture);
    session.update(cx, |session, cx| session.retry_connection(cx));
    settle(cx);
    assert!(cx.update(|cx| session.read(cx).state().me().is_some()));
    let screen = screen(cx, &shell);
    assert!(cx.update(|cx| screen.read(cx).answer().is_some()));
    let tree = spoken(cx, window);
    let shown = format!("{}, Node Two", cluster::REQUIRED_NODE);
    assert!(tree.contains(&shown), "{tree}");
}

#[gpui_kit::test]
async fn another_installation_starts_without_the_choices_of_the_last(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, shell) = on_placement(cx, &fixture).await;
    choose(cx, window, "organisation", "Example Lab");
    choose(cx, window, "required-node", "Node Two");
    no_node(&fixture);
    click_far(cx, window, "explain");
    assert_eq!(
        value_of(&last_query(&fixture), "requiredNode"),
        Some(NODE_TWO)
    );

    fixture.answer_operator();
    fixture.answer_nodes();
    fixture.answer_organisations();
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx))
    });
    settle(cx);
    let screen = screen(cx, &shell);
    assert!(cx.update(|cx| screen.read(cx).answer().is_none()));
    let tree = spoken(cx, window);
    for any in [cluster::ANY_NODE, cluster::ANY_ORGANISATION] {
        assert!(tree.contains(any), "lacks {any}: {tree}");
    }
    // The old question was not asked there by itself.
    let asked = |fixture: &Fixture| {
        let all = operations(fixture).into_iter();
        all.filter(|name| name == "explainPlacement").count()
    };
    assert_eq!(asked(&fixture), 1);
    no_node(&fixture);
    click_far(cx, window, "explain");
    assert_eq!(asked(&fixture), 2);
    let query = last_query(&fixture);
    assert_eq!(value_of(&query, "requiredNode"), None);
    assert_eq!(value_of(&query, "organisationId"), None);
}

#[gpui_kit::test]
async fn no_node_selected_says_why(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    fill(cx, window, &shell, &["64", "1 TiB", "0", "0"]);
    fixture.api.reply(
        "explainPlacement",
        FakeResponse::new(
            200,
            json!({
                "decision": blocked("no_eligible_node"),
                "nodes": [
                    { "node": { "nodeId": NODE_ONE, "incarnation": 1 },
                      "decision": blocked("insufficient_cpu") },
                ],
            }),
        ),
    );
    click_far(cx, window, "explain");
    let tree = spoken(cx, window);
    for expected in [
        format!(
            "No machine would take it. {}",
            errors::code(&ErrorCode::NoEligibleNode).what
        ),
        format!(
            "Node One, Would not take it. {}",
            errors::code(&ErrorCode::InsufficientCpu).what
        ),
    ] {
        assert!(tree.contains(&expected), "lacks {expected}: {tree}");
    }
    let asked = fixture
        .api
        .requests()
        .into_iter()
        .find(|request| request.operation == "explainPlacement")
        .unwrap();
    // Without them, the optional parameters keep the API's defaults.
    assert!(
        asked
            .query
            .iter()
            .all(|(name, _)| !["organisationId", "requiredNode"].contains(&name.as_str()))
    );
}

#[gpui_kit::test]
async fn the_form_is_checked_before_anything_is_sent(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    for (values, wording, focused) in [
        (
            ["two", "0", "0", "0"],
            errors::invalid_amount(0, None),
            cluster::CPU,
        ),
        (
            ["1", "0", "0", "many"],
            errors::invalid_amount(3, None),
            cluster::GPU_MEMORY,
        ),
    ] {
        fill(cx, window, &shell, &values);
        click_far(cx, window, "explain");
        let screen = screen(cx, &shell);
        assert_eq!(
            cx.update(|cx| screen.read(cx).problem().cloned()),
            Some(wording.clone())
        );
        assert!(spoken(cx, window).contains(wording.what.as_ref()));
        assert_eq!(common::focused(cx, window), focused);
    }
    assert!(!operations(&fixture).contains(&"explainPlacement".to_owned()));
}

#[gpui_kit::test]
async fn an_older_installation_that_explains_no_placement_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_placement(cx, &fixture).await;
    fixture
        .api
        .reply("explainPlacement", FakeResponse::problem(404, "not_found"));
    let contract = contract(known("explainPlacement"));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    fill(cx, window, &shell, &["1", "0", "0", "0"]);
    click_far(cx, window, "explain");
    settle(cx);
    let said = spoken(cx, window);
    let texts = cx.update(|cx| {
        let session = Session::global(cx).read(cx);
        compatibility::missing_screen(Route::Placement, session.compatibility().unwrap())
    });
    assert!(texts[0].contains("is older than the Console"));
    assert!(texts.iter().all(|text| said.contains(text)), "{said}");
}

#[cfg(feature = "daemon-integration")]
#[path = "placement/installed.rs"]
mod installed;
