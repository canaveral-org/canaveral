//! An installation that is older or newer than the Console says so, instead
//! of failing without a reason.

mod common;

use canaveral_console::{
    api::Session,
    model::{route::Route, text::compatibility},
};
use canaveral_sdk::testing::FakeResponse;
use common::{open, operations, settle, spoken, visit, Fixture};
use gpui_kit::TestAppContext;
use serde_json::{json, Map, Value};

/// The contract of an installation with these operations.
fn contract(operations: impl IntoIterator<Item = String>) -> Value {
    let paths: Map<_, _> = operations
        .into_iter()
        .map(|id| (format!("/{id}"), json!({ "get": { "operationId": id } })))
        .collect();
    json!({ "openapi": "3.1.0", "paths": paths })
}

/// Every operation of this Console but `without`.
fn known(without: &str) -> impl Iterator<Item = String> + '_ {
    canaveral_sdk::routes()
        .map(|route| route.operation_id.to_owned())
        .filter(move |operation| operation != without)
}

#[gpui_kit::test]
async fn a_screen_that_an_older_installation_lacks_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    // This answer comes before the ones for the rest of the screen.
    fixture
        .api
        .reply("listNodes", FakeResponse::problem(404, "not_found"));
    fixture.answer_nodes();
    let contract = contract(known("listNodes"));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    let said = spoken(cx, window);
    let texts = cx.update(|cx| {
        let session = Session::global(cx).read(cx);
        compatibility::missing_screen(Route::Nodes, session.compatibility().unwrap())
    });
    assert!(texts[0].contains("is older than the Console"));
    assert!(texts.iter().all(|text| said.contains(text)), "{said}");
    // The Connection screen names it, and the other screens are as they were.
    visit(cx, window, &shell, Route::Connection);
    let said = spoken(cx, window);
    let named = format!(
        "These screens do not work with it: {}.",
        Route::Nodes.title()
    );
    assert!(said.contains(&named), "{said}");
    // The map read the organisations before, and the account reads them again.
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    visit(cx, window, &shell, Route::Account);
    assert!(spoken(cx, window).contains("Ada Example"));
    let asked = operations(&fixture);
    assert_eq!(asked.iter().filter(|one| *one == "getOpenApi").count(), 1);
}

#[gpui_kit::test]
async fn an_answer_of_a_newer_installation_says_to_update_the_console(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    // A shape that this Console does not know.
    let answer = json!({ "items": [{ "future": true }], "nextCursor": null, "watchCursor": "c" });
    fixture
        .api
        .reply("listNodes", FakeResponse::new(200, answer));
    fixture.answer_nodes();
    let contract = contract(known("").chain(["listFuture".to_owned()]));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    visit(cx, window, &shell, Route::Connection);
    let said = spoken(cx, window);
    assert!(
        said.contains("Update the Console to see all of it."),
        "{said}"
    );
    cx.update(|cx| {
        let session = Session::global(cx).read(cx);
        assert!(session.compatibility().unwrap().newer);
    });
}

#[gpui_kit::test]
async fn an_installation_that_answers_as_expected_is_not_compared(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (_window, _shell) = open(cx, fixture.connection()).await;
    settle(cx);
    assert!(!operations(&fixture).contains(&"getOpenApi".to_owned()));
}

/// Everything that some minutes on the Cluster screen can read. Each read comes
/// back every 15 seconds at most, and what is left over is fine: how many fit in
/// depends on how fast the answers arrive.
fn answer_minutes(fixture: &Fixture, minutes: usize) {
    for _ in 0..4 * (minutes + 1) {
        fixture.answer_operator();
        fixture.answer_nodes();
    }
}

fn offers(fixture: &Fixture, without: &str) {
    let contract = contract(known(without));
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
}

fn compared(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| Session::global(cx).read(cx).compatibility().is_some())
}

#[gpui_kit::test]
async fn a_screen_comes_back_once_the_installation_is_updated(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("listNodes", FakeResponse::problem(404, "not_found"));
    answer_minutes(&fixture, 2);
    // The first read of the contract finds the installation restarting.
    fixture.api.disconnect("getOpenApi");
    offers(&fixture, "listNodes");
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    assert!(!compared(cx));
    let minute = std::time::Duration::from_secs(60);
    cx.executor().advance_clock(minute);
    settle(cx);
    assert!(compared(cx));
    assert!(spoken(cx, window).contains("does not have Cluster yet."));

    offers(&fixture, "");
    cx.executor().advance_clock(minute);
    settle(cx);
    assert!(!compared(cx));
    // Nobody had to ask for the screen again.
    let said = spoken(cx, window);
    assert!(said.contains("Node One"), "{said}");
}

#[gpui_kit::test]
async fn another_profile_does_not_get_the_difference_of_the_last_one(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.save_profile("work", "http://127.0.0.1:9");
    fixture
        .api
        .reply("listNodes", FakeResponse::problem(404, "not_found"));
    answer_minutes(&fixture, 2);
    offers(&fixture, "listNodes");
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    assert!(compared(cx));
    // Nobody is signed in there.
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx));
    });
    settle(cx);
    assert!(!compared(cx));
    visit(cx, window, &shell, Route::Connection);
    let said = spoken(cx, window);
    assert!(!said.contains("older than the Console"), "{said}");
}

#[gpui_kit::test]
async fn a_lasting_difference_is_looked_at_less_and_less(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("listNodes", FakeResponse::problem(404, "not_found"));
    answer_minutes(&fixture, 5);
    for _ in 0..4 {
        offers(&fixture, "listNodes");
    }
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    // At once, after a minute, and then only after two more.
    for reads in [1, 2, 2, 3] {
        let looked = common::operations(&fixture)
            .iter()
            .filter(|operation| *operation == "getOpenApi")
            .count();
        assert_eq!(looked, reads);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(60));
        settle(cx);
    }
}
