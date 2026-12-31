//! What a screen reader says by itself when something changes or goes wrong.

mod common;

use canaveral_console::model::{errors, route::Route, text};
use canaveral_sdk::{ErrorCode, testing::FakeResponse};
use common::{
    Fixture, click, dialog_open, installation, open, operator, said_aloud, settle, visit,
};
use gpui_kit::TestAppContext;

#[gpui_kit::test]
async fn a_failed_read_is_said_with_what_to_do(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let failure = || FakeResponse::problem(503, "unavailable");
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, operator()));
    fixture.api.reply("getInstallation", failure());
    fixture.api.reply("getInstallationDiagnostics", failure());
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
    let wording = errors::code(&ErrorCode::Unavailable);
    let expected = format!("{} {}", wording.what, wording.then);
    let said = said_aloud(cx, window);
    assert!(said.contains(&expected), "{said:?}");
}

#[gpui_kit::test]
async fn a_change_is_said_each_time_it_is_made(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
    let mut before = said_aloud(cx, window);
    for _ in 0..2 {
        for operation in ["editInstallation", "getInstallation"] {
            let answer = FakeResponse::new(200, installation());
            fixture.api.reply(operation, answer);
        }
        click(cx, window, "rename");
        click(cx, window, "submit");
        assert!(!dialog_open(cx, window));
        let after = said_aloud(cx, window);
        let new: Vec<_> = after.iter().filter(|text| !before.contains(text)).collect();
        // Text that stays the same is not read out again.
        assert_eq!(new.len(), 1, "{new:?}");
        assert!(new[0].starts_with("Accepted: "), "{new:?}");
        before = after;
    }
}

#[gpui_kit::test]
async fn a_lost_connection_is_said(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    let (window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    let status = cx.update(|cx| {
        let session = canaveral_console::api::Session::global(cx).read(cx);
        text::session_status(session.state(), session.profile())
    });
    assert_eq!(status, "Connection lost");
    assert!(said_aloud(cx, window).contains(&status));
}
