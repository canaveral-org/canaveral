//! The Queue screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    api::{self, SimulatorScreen, SimulatorState},
    model::{
        errors,
        route::Route,
        session::{self, Session},
        text::queue as words,
    },
    screens::{
        change_dialog::{ChangeDialog, Stage},
        ephemeral::EphemeralScreen,
    },
    shell::Shell,
};
use canaveral_sdk::{
    CredentialKind, ErrorCode, generate_credential,
    testing::{FakeResponse, FakeStream},
    types::{EphemeralRequest, Id},
};
use common::{
    Fixture, LAB, LEASED, PROJECT, WAITING, click, dialog_open, open, operations, retype, settle,
    spoken, visit,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, InputEvent as _, MouseButton, MouseDownEvent,
    ScrollDelta, TestAppContext, point, px, size, test::TestWindowExt as _,
};
use serde_json::json;

const DOCS: &str = "9b000000-0000-4000-8000-000000000002";
const WORKS: &str = "7e000000-0000-4000-8000-000000000002";

/// Ada Example, signed in, as an operator or not, on the Queue screen, which
/// shows the requests of Example Website.
async fn on_queue(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    operator: bool,
) -> (AnyWindowHandle, Entity<Shell>) {
    let me = if operator {
        common::operator()
    } else {
        common::me()
    };
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_queue(operator);
    visit(cx, window, &shell, Route::Queue);
    (window, shell)
}

/// Ada Example on the screen of one request of Example Website.
async fn on_request(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    request: &str,
    answer: serde_json::Value,
    fits: bool,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = on_queue(cx, fixture, false).await;
    answer_request(fixture, answer, fits);
    click(cx, window, format!("open-{request}"));
    settle(cx);
    (window, shell)
}

/// What the screen of a request reads, once each.
fn answer_request(fixture: &Fixture, answer: serde_json::Value, fits: bool) {
    fixture
        .api
        .reply("getEphemeral", FakeResponse::new(200, answer));
    let placement = if fits {
        json!({ "fits": true, "reason": null })
    } else {
        json!({ "fits": false, "reason": "ephemeral_quota" })
    };
    fixture
        .api
        .reply("explainEphemeral", FakeResponse::new(200, placement));
}

/// What a change of a request reads again, once each.
fn answer_reload(fixture: &Fixture, answer: serde_json::Value) {
    answer_request(fixture, answer, true);
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(200, common::ephemeral_requests()),
    );
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn dialog(cx: &mut TestAppContext, shell: &Entity<Shell>, request: &str) -> Entity<ChangeDialog> {
    let screen: Entity<EphemeralScreen> = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .ephemeral(id(LAB), id(PROJECT), id(request))
            .expect("the request is on screen")
            .clone()
    });
    cx.update(|cx| screen.read(cx).dialog().expect("a dialog is open"))
}

fn stage(cx: &mut TestAppContext, dialog: &Entity<ChangeDialog>) -> Stage {
    cx.update(|cx| dialog.read(cx).stage().clone())
}

fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

#[gpui_kit::test]
async fn a_refused_request_shows_the_refusal_before_any_placement(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, false).await;
    fixture
        .api
        .reply("getEphemeral", FakeResponse::problem(403, "forbidden"));
    fixture.api.reply(
        "explainEphemeral",
        FakeResponse::new(200, json!({ "fits": false, "reason": "ephemeral_quota" })),
    );
    click(cx, window, format!("open-{WAITING}"));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Your account may not do this."), "{tree}");
    assert!(!tree.contains("using all the capacity it may"), "{tree}");
    assert!(!tree.contains(words::CANCEL), "{tree}");
}

#[gpui_kit::test]
async fn an_operator_sees_the_installation_queue_and_the_ceiling(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_queue(cx, &fixture, true).await;
    assert_eq!(count(&fixture, "getEphemeralQueue"), 1);
    assert!(
        request(&fixture, "getOrganisationEphemeralCeiling")
            .path
            .contains(LAB)
    );
    assert!(spoken(cx, window).contains(&words::waiting(3)));
    visit(cx, window, &shell, Route::Limits);
    let tree = spoken(cx, window);
    for expected in [
        words::CEILING,
        words::ORGANISATION_POLICY,
        words::PROJECT_POLICY,
        // Each card has such a button, so their names say whose it is.
        &words::technical(words::CEILING),
        &words::technical(words::ORGANISATION_POLICY),
        &words::technical(words::PROJECT_POLICY),
        words::POLICY_READ_ONLY,
        // The ceiling's own numbers, beside the policies'.
        "Wait at once 9, Run at once 2",
        "Wait at once 6, Run at once 2",
        // Of the project it is known how many of them wait.
        "1 of 4",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_project_lists_its_requests_and_its_policies(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_queue(cx, &fixture, false).await;
    // Someone who is not an operator reads neither the installation's queue
    // nor the ceiling, and is not shown a place for them.
    assert_eq!(count(&fixture, "getEphemeralQueue"), 0);
    assert_eq!(count(&fixture, "getOrganisationEphemeralCeiling"), 0);
    let list = request(&fixture, "listEphemeral");
    assert!(list.path.contains(LAB) && list.path.contains(PROJECT));
    let tree = spoken(cx, window);
    assert!(!tree.contains("in the whole cluster"), "{tree}");
    for expected in [
        "Open request Linux sandbox example/ci, Waiting, Processor 1 CPU, Memory 2 GB, Waits until",
        "Open request Linux sandbox example/db, Ready",
        "Until 15 December 2025, 01:03 UTC",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    visit(cx, window, &shell, Route::Limits);
    let limits = spoken(cx, window);
    for policy in [words::PROJECT_POLICY, words::ORGANISATION_POLICY, "2 hours"] {
        assert!(limits.contains(policy), "lacks {policy}: {limits}");
    }
    assert!(!limits.contains(words::CEILING), "{limits}");
    visit(cx, window, &shell, Route::Queue);

    // A project without requests says so.
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    fixture.api.reply(
        "getProjectEphemeralPolicy",
        FakeResponse::new(200, common::ephemeral_policy(1)),
    );
    fixture.api.reply(
        "getOrganisationEphemeralPolicy",
        FakeResponse::new(200, common::ephemeral_policy(6)),
    );
    common::choose(cx, window, "project-choice", "Example Docs");
    settle(cx);
    assert!(request(&fixture, "listEphemeral").path.contains(DOCS));
    assert!(spoken(cx, window).contains(words::EMPTY));
}

/// It takes its room until its machine has stopped.
#[gpui_kit::test]
async fn a_request_that_is_cleaned_up_is_not_over_yet(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut released = common::waiting_request();
    released["state"] = json!("released");
    let list = json!({ "items": [released], "nextCursor": null, "watchCursor": null });
    fixture
        .api
        .reply("listEphemeral", FakeResponse::new(200, list));
    let (window, _) = on_queue(cx, &fixture, false).await;
    let tree = spoken(cx, window);
    let expected = "Released, being cleaned up, Processor 1 CPU, Memory 2 GB";
    assert!(tree.contains(expected), "lacks {expected}: {tree}");
    for wrong in [words::NOTHING_NOW, words::EARLIER] {
        assert!(!tree.contains(wrong), "{wrong}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_member_of_an_organisation_does_not_read_its_policy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_queue(cx, &fixture, false).await;
    assert_eq!(count(&fixture, "getOrganisationEphemeralPolicy"), 1);
    fixture.api.reply(
        "listProjects",
        FakeResponse::new(
            200,
            json!({ "items": [ { "id": DOCS, "name": "Example Tools", "createdAt": 1,
                                 "version": 1,
                                 "project": { "organisationId": WORKS, "projectId": DOCS } } ],
                    "nextCursor": null }),
        ),
    );
    fixture.api.reply(
        "listEphemeral",
        FakeResponse::new(
            200,
            json!({ "items": [], "nextCursor": null, "watchCursor": null }),
        ),
    );
    // Only a project admin may read the project's policy; the refusal is
    // worded where the policy would be.
    fixture.api.reply(
        "getProjectEphemeralPolicy",
        FakeResponse::problem(403, "forbidden"),
    );
    common::choose(cx, window, "organisation-choice", "Example Works");
    settle(cx);
    assert_eq!(count(&fixture, "getOrganisationEphemeralPolicy"), 1);
    visit(cx, window, &shell, Route::Limits);
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::ORGANISATION_POLICY), "{tree}");
    assert!(
        tree.contains(&*errors::code(&ErrorCode::Forbidden).what),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn a_request_shows_its_lease_and_what_holds_it_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::Ephemeral(id(LAB), id(PROJECT), id(LEASED))
    );
    assert!(request(&fixture, "explainEphemeral").path.contains(LEASED));
    let tree = spoken(cx, window);
    for expected in [
        r#""label": "Borrowed environment""#,
        "Linux sandbox · Ready",
        "Yours until 01:03 UTC on 15 December 2025.",
        "example/db",
        "Borrowed for",
        "The internet",
        words::RENEW,
        words::RELEASE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A request that holds a lease no longer waits, so it cannot be
    // cancelled.
    assert!(!tree.contains(words::CANCEL), "{tree}");
    let tree = common::walk::Tree::read(cx, window);
    let technical = tree
        .nodes
        .iter()
        .find(|node| node.name == "Technical details")
        .expect("the borrowed environment has a technical details control");
    assert_eq!(technical.expanded, Some(false));

    // The name stays while the request is read again. Then its machine is silent.
    let later = fixture.api.reply_later("getEphemeral");
    cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.ephemeral(id(LAB), id(PROJECT), id(LEASED));
        let request = screen.unwrap().read(cx).request().clone();
        request.update(cx, |live, cx| live.reload(cx));
    });
    assert_eq!(common::screen_title(cx, window), "example/db");
    let mut silent = common::leased_request();
    silent["lease"]["silentSince"] = json!(1_765_757_060);
    later.send(FakeResponse::new(200, silent));
    settle(cx);
    let tree = spoken(cx, window);
    let expected = "Linux sandbox · Control last heard from its machine";
    assert!(tree.contains(expected), "lacks {expected}: {tree}");
    assert!(tree.contains("the environment may be gone."), "{tree}");
}

#[gpui_kit::test]
async fn a_cancel_dialog_names_the_waiting_request(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, WAITING, common::waiting_request(), false).await;
    let tree = spoken(cx, window);
    for expected in ["using all the capacity it may", words::CANCEL] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::RENEW), "{tree}");

    click(cx, window, "cancel-request");
    let dialog = dialog(cx, &shell, WAITING);
    cx.update(|cx| assert_eq!(dialog.read(cx).note()[0], "Linux sandbox example/ci"));
    fixture.api.reply(
        "cancelEphemeral",
        FakeResponse::problem(409, "ephemeral_transition"),
    );
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &dialog),
        Stage::Editing(Some(errors::code(&ErrorCode::EphemeralTransition)))
    );
    let mut cancelled = common::waiting_request();
    cancelled["state"] = json!("cancelled");
    fixture
        .api
        .reply("cancelEphemeral", FakeResponse::new(200, cancelled.clone()));
    answer_reload(&fixture, cancelled);
    click(cx, window, "submit");
    let cancel = request(&fixture, "cancelEphemeral");
    assert!(cancel.path.ends_with(&format!("{WAITING}/cancel")));
    assert_eq!(cancel.body, json!({ "generation": 2 }));
    assert!(!dialog_open(cx, window));
    assert_eq!(count(&fixture, "getEphemeral"), 2);
    assert!(spoken(cx, window).contains("Cancelled"));
}

#[gpui_kit::test]
async fn a_paused_environment_says_first_why_it_does_not_come_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut paused = common::leased_request();
    paused["state"] = json!("paused");
    paused["lease"]["keptUntil"] = json!(1_765_771_400);
    paused["lease"]["pauseProblem"] = json!("files_missing");
    let (window, _) = on_request(cx, &fixture, LEASED, paused, false).await;
    let tree = spoken(cx, window);
    let problem = tree.find("Its machine does not find its files now.");
    let wiped = tree.find("Its files are wiped on");
    assert!(problem.is_some() && problem < wiped, "{tree}");
    // The technical details, which say it too, are still closed.
    assert!(!tree.contains(words::PAUSE_PROBLEM), "{tree}");
}

#[gpui_kit::test]
async fn a_lease_is_renewed_and_released(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    click(cx, window, "renew");
    let renew = dialog(cx, &shell, LEASED);
    assert!(spoken(cx, window).contains("The time counts from now."));
    let lifetime = cx.update(|cx| renew.read(cx).fields()[0].clone());
    retype(cx, window, &lifetime, "soon");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &renew),
        Stage::Editing(Some(errors::SECONDS_INVALID))
    );
    assert_eq!(common::focused(cx, window), words::LIFETIME);
    retype(cx, window, &lifetime, "600");
    fixture.api.reply(
        "renewEphemeral",
        FakeResponse::problem(409, "ephemeral_intent_conflict"),
    );
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "renewEphemeral").body,
        json!({ "generation": 2, "ttlSeconds": 600 })
    );
    assert_eq!(
        stage(cx, &renew),
        Stage::Editing(Some(errors::code(&ErrorCode::EphemeralIntentConflict)))
    );
    fixture.api.reply(
        "renewEphemeral",
        FakeResponse::new(200, common::leased_request()),
    );
    answer_reload(&fixture, common::leased_request());
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));

    click(cx, window, "release");
    fixture.api.reply(
        "releaseEphemeral",
        FakeResponse::new(200, common::leased_request()),
    );
    answer_reload(&fixture, common::leased_request());
    click(cx, window, "submit");
    let release = request(&fixture, "releaseEphemeral");
    assert!(release.path.ends_with(&format!("{LEASED}/release")));
    assert_eq!(release.body, json!({ "generation": 2 }));
    assert!(!dialog_open(cx, window));
}

/// What may be read of a project is known only once the account is.
#[gpui_kit::test]
async fn a_queue_opened_without_a_connection_is_complete_once_it_is_back(cx: &mut TestAppContext) {
    let advance = |cx: &mut TestAppContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(15));
        settle(cx);
    };
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_vms();
    visit(cx, window, &shell, Route::VirtualMachines);
    // The lists are read again too, before and after the connection is back.
    for _ in 0..2 {
        fixture.api.reply(
            "listOrganisations",
            FakeResponse::new(200, common::organisations()),
        );
        fixture.answer_vms();
    }
    fixture.api.disconnect("getMe");
    advance(cx);
    assert!(matches!(common::state(cx), Session::ConnectionLost(_)));
    visit(cx, window, &shell, Route::Queue);
    assert_eq!(count(&fixture, "listEphemeral"), 0);

    fixture.answer_queue(false);
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    advance(cx);
    assert!(matches!(common::state(cx), Session::SignedIn(_)));
    visit(cx, window, &shell, Route::Limits);
    let tree = spoken(cx, window);
    for expected in [words::PROJECT_POLICY, words::ORGANISATION_POLICY] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert_eq!(count(&fixture, "getOrganisationEphemeralPolicy"), 1);
}

fn screen_of(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<EphemeralScreen> {
    cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.ephemeral(id(LAB), id(PROJECT), id(LEASED));
        screen.expect("the request is on screen").clone()
    })
}

/// Waits until `done`, for what arrives without a request that ends.
#[track_caller]
fn until(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let began = std::time::Instant::now();
    while began.elapsed() < std::time::Duration::from_secs(20) {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("it did not happen");
}

fn answer_screen(fixture: &Fixture, reopened: bool, changes: usize) -> FakeStream {
    fixture.answer_screen(PROJECT, reopened, changes);
    fixture.api.accept("streamCapabilities")
}

/// Opens the screen of the page, which `stream` then shows.
fn open_screen(cx: &mut TestAppContext, window: AnyWindowHandle, stream: &FakeStream) {
    click(cx, window, "open-screen");
    stream.send(json!({ "type": "open" }));
    picture(stream, 1);
    until(cx, |cx| spoken(cx, window).contains(words::SCREEN_OPEN));
}

/// A picture of 4 by 2 red pixels.
fn picture(stream: &FakeStream, sequence: u64) {
    let red = image::RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 0]));
    common::send_picture(stream, sequence, &red);
}

/// Every numbered change of the simulator so far, in the order of their numbers.
fn changes(fixture: &Fixture) -> Vec<(String, serde_json::Value)> {
    changes_on(fixture, PROJECT)
}

fn changes_on(fixture: &Fixture, channel: &str) -> Vec<(String, serde_json::Value)> {
    let sent = fixture.api.requests().into_iter();
    let mut last = 0;
    sent.filter(|sent| sent.operation == "invokeCapability" && sent.body["channel"] == channel)
        .filter_map(|sent| {
            let request = &sent.body["request"];
            let number = request["mutation"].as_u64()?;
            assert!(number > last, "{number} came after {last}");
            last = number;
            let operation = request["operation"].as_str().unwrap().to_owned();
            Some((operation, request["arguments"].clone()))
        })
        .collect()
}

#[gpui_kit::test]
async fn a_borrower_watches_and_controls_their_simulator(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, shell) = on_request(cx, &fixture, LEASED, answer, true).await;
    let screen = screen_of(cx, &shell);
    assert!(spoken(cx, window).contains(words::SCREEN_INTRO));

    fixture.answer_lease_key();
    let stream = answer_screen(&fixture, false, 8);
    click(cx, window, "open-screen");
    stream.send(json!({ "type": "open" }));
    picture(&stream, 1);
    until(cx, |cx| {
        cx.update(|cx| {
            let connection = screen.read(cx).screen().expect("it is open");
            matches!(connection.read(cx).state(), SimulatorState::Shown(picture)
                if (picture.width, picture.height) == (4, 2)
                    && picture.pixels == [0, 0, 255, 255].repeat(8))
        })
    });
    assert_eq!(common::focused(cx, window), "Screen of iPhone 17e");
    assert!(spoken(cx, window).contains(words::SCREEN_OPEN));

    // A click is a tap, a key goes to the simulator, and it has the buttons it says.
    click(cx, window, "screen");
    common::press(cx, window, &["ctrl-alt-g"]);
    click(cx, window, "press-home");
    let expected = [
        (
            "display.open",
            json!({ "max_width": 1280, "max_height": 1024 }),
        ),
        ("input.pointer", json!({ "x": 2, "y": 1, "buttons": 1 })),
        ("input.pointer", json!({ "x": 2, "y": 1, "buttons": 0 })),
        ("device.press", json!({ "button": "home", "hold_ms": 0 })),
    ]
    .map(|(operation, arguments)| (operation.to_owned(), arguments));
    until(cx, |_| changes(&fixture) == expected);
    assert_ne!(common::focused(cx, window), "Screen of iPhone 17e");
    let tree = spoken(cx, window);
    assert!(tree.contains("Lock") && !tree.contains("Volume up"));

    click(cx, window, "screen");
    common::press(cx, window, &["a"]);
    until(cx, |_| changes(&fixture).len() == 8);
    click(cx, window, "close-screen");
    until(cx, |_| {
        let changes = changes(&fixture);
        changes.last() == Some(&("display.close".to_owned(), json!({ "view": 1 })))
    });
    let keys: Vec<_> = changes(&fixture)
        .into_iter()
        .filter(|(operation, _)| operation == "input.keys")
        .map(|(_, arguments)| arguments)
        .collect();
    assert_eq!(
        keys,
        [
            json!({ "codes": ["KeyA"], "pressed": true }),
            json!({ "codes": ["KeyA"], "pressed": false }),
        ]
    );

    // The key is given once, so the Console goes on with the one it has.
    let stream = answer_screen(&fixture, false, 1);
    click(cx, window, "open-screen");
    stream.send(json!({ "type": "open" }));
    picture(&stream, 1);
    until(cx, |cx| spoken(cx, window).contains(words::SCREEN_OPEN));
    assert_eq!(count(&fixture, "issueLeaseKey"), 1);
}

#[gpui_kit::test]
async fn a_key_that_arrives_after_the_screen_closed_is_kept(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, _) = on_request(cx, &fixture, LEASED, answer, true).await;
    let key = fixture.api.reply_later("issueLeaseKey");
    fixture.answer_screen(PROJECT, false, 0);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("open-screen", cx);
    })
    .unwrap();
    until(cx, |_| count(&fixture, "issueLeaseKey") == 1);
    click(cx, window, "close-screen");
    let issued = generate_credential(CredentialKind::LeaseKey).unwrap();
    key.send(FakeResponse::new(
        201,
        json!({ "leaseKey": issued.expose() }),
    ));
    until(cx, |_| changes(&fixture).len() == 1);

    let stream = answer_screen(&fixture, true, 1);
    click(cx, window, "open-screen");
    stream.send(json!({ "type": "open" }));
    picture(&stream, 1);
    until(cx, |cx| spoken(cx, window).contains(words::SCREEN_OPEN));
    assert_eq!(count(&fixture, "issueLeaseKey"), 1);
    // The simulator shows one screen, so the one that nobody saw goes first.
    let operations: Vec<_> = changes(&fixture)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        operations,
        ["display.open", "display.close", "display.open"]
    );
}

#[gpui_kit::test]
async fn a_short_outage_costs_nobody_their_simulator(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, _) = on_request(cx, &fixture, LEASED, answer.clone(), true).await;
    fixture.answer_lease_key();
    let stream = answer_screen(&fixture, false, 1);
    open_screen(cx, window, &stream);

    let ask_who = |cx: &mut TestAppContext| {
        cx.update(|cx| api::Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
        settle(cx);
    };
    fixture.api.disconnect("getMe");
    ask_who(cx);
    assert!(matches!(common::state(cx), Session::ConnectionLost(_)));
    until(cx, |_| changes(&fixture).len() == 2);
    drop(stream);

    // Every page that was open reads again.
    fixture.answer_me();
    fixture.answer_queue(false);
    answer_request(&fixture, answer, true);
    ask_who(cx);
    settle(cx);
    let stream = answer_screen(&fixture, false, 1);
    open_screen(cx, window, &stream);
    assert_eq!(count(&fixture, "issueLeaseKey"), 1);
}

#[gpui_kit::test]
async fn only_who_is_signed_in_uses_the_key_of_a_simulator(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::signed_in();
    let someone_else = {
        let mut me = common::me();
        me["account"]["id"] = json!(DOCS);
        me
    };
    // Each time: who is signed in after the Console read its session again, and how
    // many keys were claimed until then.
    let answer = |who| {
        fixture.api.reply("getMe", FakeResponse::new(200, who));
        fixture.answer_lease_key();
    };
    let request: EphemeralRequest = serde_json::from_value(common::borrowed_simulator()).unwrap();
    let lease = request.lease.as_ref().unwrap().id;
    let watch = |cx: &mut TestAppContext| {
        settle(cx);
        let stream = answer_screen(&fixture, false, 1);
        let screen = cx.update(|cx| SimulatorScreen::open(&request, lease, cx));
        stream.send(json!({ "type": "open" }));
        picture(&stream, 1);
        until(cx, |cx| {
            cx.update(|cx| matches!(screen.read(cx).state(), SimulatorState::Shown(_)))
        });
        let closed = |fixture: &Fixture| {
            let requests = fixture.api.requests().into_iter();
            requests
                .filter(|sent| sent.body["request"]["operation"] == "display.close")
                .count()
        };
        let before = closed(&fixture);
        cx.update(|_| drop(screen));
        until(cx, |_| closed(&fixture) == before + 1);
        count(&fixture, "issueLeaseKey")
    };
    let connect = |cx: &mut TestAppContext| {
        cx.update(|cx| api::Session::global(cx).update(cx, |session, cx| session.connect(cx)));
        settle(cx);
    };

    answer(common::me());
    cx.update(|cx| api::init(fixture.connection(), cx));
    assert_eq!(watch(cx), 1);
    // The same person goes on after the Console read its session again.
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    connect(cx);
    assert_eq!(watch(cx), 1);
    // Nor did they sign out when their session could not be read for a moment.
    let session = std::fs::read(fixture.store.path()).unwrap();
    std::fs::write(fixture.store.path(), "damaged").unwrap();
    connect(cx);
    assert!(matches!(
        common::state(cx),
        Session::SignedOut(session::SignedOut::Unusable(_))
    ));
    std::fs::write(fixture.store.path(), session).unwrap();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    connect(cx);
    assert_eq!(watch(cx), 1);
    answer(someone_else);
    connect(cx);
    assert_eq!(watch(cx), 2);
    // Nothing is left for the first person when they come back, nor after signing out.
    answer(common::me());
    connect(cx);
    assert_eq!(watch(cx), 3);
    let origin = fixture.api.client().origin().clone();
    std::fs::remove_file(fixture.store.path()).unwrap();
    connect(cx);
    let signed_out = session::SignedOut::NotSignedIn;
    assert_eq!(common::state(cx), Session::SignedOut(signed_out));
    fixture.save_session_for(&origin);
    answer(common::me());
    connect(cx);
    assert_eq!(watch(cx), 4);
}

#[gpui_kit::test]
async fn a_picture_that_breaks_during_a_drag_lets_go_of_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, _) = on_request(cx, &fixture, LEASED, answer, true).await;
    fixture.answer_lease_key();
    let stream = answer_screen(&fixture, false, 3);
    open_screen(cx, window, &stream);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let down = MouseDownEvent {
            button: MouseButton::Left,
            position: window.find("screen").bounds().center(),
            click_count: 1,
            ..Default::default()
        };
        window.dispatch_event(down.to_platform_input(), cx);
    })
    .unwrap();
    until(cx, |_| changes(&fixture).len() == 2);
    let problem = json!({ "type": "about:blank", "title": "Lost", "status": 409,
        "code": "capability_channel_lost" });
    stream.send(json!({ "type": "problem", "problem": problem }));
    until(cx, |cx| {
        spoken(cx, window).contains(&*errors::SIMULATOR_AWAY.what)
    });
    until(cx, |_| changes(&fixture).len() == 4);
    let expected = [
        ("input.pointer", json!({ "x": 2, "y": 1, "buttons": 1 })),
        ("input.pointer", json!({ "x": 2, "y": 1, "buttons": 0 })),
        ("display.close", json!({ "view": 1 })),
    ]
    .map(|(operation, arguments)| (operation.to_owned(), arguments));
    assert_eq!(changes(&fixture)[1..], expected);

    // The next screen has its own channel, and nothing comes from the one before.
    fixture.answer_screen(LEASED, false, 3);
    let stream = fixture.api.accept("streamCapabilities");
    open_screen(cx, window, &stream);
    click(cx, window, "screen");
    until(cx, |_| changes_on(&fixture, LEASED).len() == 3);
    let operations = changes_on(&fixture, LEASED).into_iter();
    let operations: Vec<_> = operations.map(|(name, _)| name).collect();
    assert_eq!(
        operations,
        ["display.open", "input.pointer", "input.pointer"]
    );
    assert_eq!(changes(&fixture).len(), 4);
}

#[gpui_kit::test]
async fn the_page_scrolls_past_a_screen_in_use(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, _) = on_request(cx, &fixture, LEASED, answer, true).await;
    fixture.answer_lease_key();
    let stream = answer_screen(&fixture, false, 3);
    open_screen(cx, window, &stream);
    click(cx, window, "screen");
    // Keep this a scroll test when the shared parts make the page shorter.
    gpui_kit::VisualTestContext::from_window(window, cx).simulate_resize(size(px(1058.), px(480.)));
    assert_eq!(common::focused(cx, window), "Screen of iPhone 17e");
    let moved = cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let before = window.find("screen").bounds().origin.y;
        window.scroll("screen", ScrollDelta::Pixels(point(px(0.), px(-40.))), cx);
        window.render_frame(cx);
        before - window.find("screen").bounds().origin.y
    });
    assert!(moved.unwrap() > px(0.));
}

#[gpui_kit::test]
async fn a_simulator_that_is_not_theirs_or_ends_says_so(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let answer = common::borrowed_simulator();
    let (window, _) = on_request(cx, &fixture, LEASED, answer, true).await;
    for (status, code, wording) in [
        (404, "not_found", errors::SIMULATOR_NOT_YOURS),
        (409, "lease_key_already_issued", errors::SIMULATOR_KEY_GONE),
    ] {
        fixture
            .api
            .reply("issueLeaseKey", FakeResponse::problem(status, code));
        click(cx, window, "open-screen");
        until(cx, |cx| spoken(cx, window).contains(&*wording.what));
    }

    fixture.answer_lease_key();
    let stream = answer_screen(&fixture, false, 1);
    click(cx, window, "open-screen");
    stream.send(json!({ "type": "open" }));
    picture(&stream, 1);
    until(cx, |cx| spoken(cx, window).contains(words::SCREEN_OPEN));
    let problem = json!({ "type": "about:blank", "title": "Ended", "status": 410,
        "code": "capability_lease_ended" });
    stream.send(json!({ "type": "problem", "problem": problem }));
    until(cx, |cx| {
        spoken(cx, window).contains(&*errors::SIMULATOR_ENDED.what)
    });
    assert!(!spoken(cx, window).contains("Screen of iPhone 17e"));
}

#[gpui_kit::test]
async fn only_a_simulator_that_runs_has_a_screen(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    assert!(!spoken(cx, window).contains(words::SCREEN_INTRO));
    let fixture = Fixture::signed_in();
    let mut ended = common::borrowed_simulator();
    ended["state"] = json!("released");
    ended["lease"]["endedAs"] = json!("released");
    let (window, _) = on_request(cx, &fixture, LEASED, ended, true).await;
    assert!(!spoken(cx, window).contains(words::SCREEN_INTRO));
}

#[cfg(feature = "daemon-integration")]
#[path = "queue/installed.rs"]
mod installed;

#[gpui_kit::test]
async fn the_queue_reads_again_when_a_request_is_reported(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let streams: Vec<FakeStream> = (0..8)
        .map(|index| {
            let stream = fixture.api.accept("watchResources");
            stream.send(json!({
                "version": 1, "type": "checkpoint", "cursor": format!("start-{index}"),
            }));
            stream
        })
        .collect();
    let mut requests = common::ephemeral_requests();
    let shown = requests.clone();
    fixture.api.reply_by("listEphemeral", move |_| {
        FakeResponse::new(200, shown.clone())
    });
    fixture
        .api
        .reply_by("getMe", |_| FakeResponse::new(200, common::me()));
    let projects = |request: &canaveral_sdk::testing::FakeRequest| {
        let body = if request.path.contains(LAB) {
            common::projects()
        } else {
            json!({ "items": [], "nextCursor": null })
        };
        FakeResponse::new(200, body)
    };
    fixture.api.reply_by("listProjects", projects);
    fixture.api.reply_by("listOrganisations", |_| {
        FakeResponse::new(200, common::organisations())
    });
    let (window, _) = on_queue(cx, &fixture, false).await;
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        settle(cx);
    }
    assert!(!spoken(cx, window).contains("example/reported"));

    let changed = requests["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|request| request["id"] == WAITING)
        .unwrap();
    changed["version"] = json!(4);
    changed["spec"]["image"] = json!("example/reported");
    fixture.api.reply_by("listEphemeral", move |_| {
        FakeResponse::new(200, requests.clone())
    });
    let before = count(&fixture, "listEphemeral");
    let followed = fixture.api.requests();
    let followed = followed
        .iter()
        .filter(|request| request.operation == "watchResources");
    for stream in streams.iter().take(followed.count()) {
        stream.send(json!({
            "version": 1, "type": "upsert", "cursor": "reported",
            "subject": {
                "kind": "ephemeral", "id": WAITING,
                "organisationId": LAB, "projectId": PROJECT,
            },
            "resourceVersion": 4, "resource": {},
        }));
    }
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        settle(cx);
    }
    assert_eq!(count(&fixture, "listEphemeral"), before + 1);
    let tree = spoken(cx, window);
    assert!(tree.contains("example/reported"), "{tree}");
}
