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
    let [why, then] = &compatibility::missing_screen(Route::Nodes)[..] else {
        panic!("two paragraphs");
    };
    assert!(said.contains(why) && said.contains(then), "{said}");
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
