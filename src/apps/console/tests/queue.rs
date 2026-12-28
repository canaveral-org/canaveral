//! The Queue screens, against a fake API with made-up data.

mod common;

use canaveral_console::{
    api::SimulatorState,
    model::{errors, route::Route, session::Session, text::queue as words},
    screens::{
        change_dialog::{ChangeDialog, Stage},
        ephemeral::EphemeralScreen,
    },
    shell::Shell,
};
use canaveral_sdk::{
    generate_credential,
    testing::{FakeResponse, FakeStream},
    types::Id,
    CredentialKind, ErrorCode,
};
use common::{
    click, dialog_open, open, operations, retype, settle, spoken, visit, Fixture, LAB, LEASED,
    PROJECT, WAITING,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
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
async fn an_operator_sees_the_installation_queue_and_the_ceiling(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, true).await;
    assert_eq!(count(&fixture, "getEphemeralQueue"), 1);
    assert!(request(&fixture, "getOrganisationEphemeralCeiling")
        .path
        .contains(LAB));
    let tree = spoken(cx, window);
    for expected in [
        words::INSTALLATION_SECTION,
        &words::waiting(3),
        words::CEILING,
        words::ORGANISATION_POLICY,
        words::PROJECT_POLICY,
        words::POLICY_READ_ONLY,
        // The ceiling's own numbers, beside the policies'.
        "9 at most",
        "6 at most",
        "4 at most",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn a_project_lists_its_requests_and_its_policies(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, false).await;
    // Someone who is not an operator reads neither the installation's queue
    // nor the ceiling, and is not shown a place for them.
    assert_eq!(count(&fixture, "getEphemeralQueue"), 0);
    assert_eq!(count(&fixture, "getOrganisationEphemeralCeiling"), 0);
    let list = request(&fixture, "listEphemeral");
    assert!(list.path.contains(LAB) && list.path.contains(PROJECT));
    let tree = spoken(cx, window);
    assert!(!tree.contains(words::INSTALLATION_SECTION), "{tree}");
    for expected in [
        "Linux sandbox example/ci, Waiting",
        "Linux sandbox example/db, Ready",
        "lease until 15 December 2025, 01:03 UTC",
        "Open request Linux sandbox example/ci",
        words::PROJECT_POLICY,
        // Ada Example owns Example Lab, so she reads its policy too.
        words::ORGANISATION_POLICY,
        "2 hours",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::CEILING), "{tree}");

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

#[gpui_kit::test]
async fn a_member_of_an_organisation_does_not_read_its_policy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = on_queue(cx, &fixture, false).await;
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
        r#""label": "Ephemeral request""#,
        "It fits: nothing holds this request back.",
        words::LEASE_SECTION,
        "15 December 2025, 01:03 UTC",
        "example/db, from the installation",
        words::RENEW,
        words::RELEASE,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // A request that holds a lease no longer waits, so it cannot be
    // cancelled.
    assert!(!tree.contains(words::CANCEL), "{tree}");
}

#[gpui_kit::test]
async fn a_waiting_request_says_why_and_is_cancelled(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, WAITING, common::waiting_request(), false).await;
    let tree = spoken(cx, window);
    for expected in [words::NO_LEASE, "quota is used up", words::CANCEL] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(!tree.contains(words::RENEW), "{tree}");

    click(cx, window, "cancel-request");
    let dialog = dialog(cx, &shell, WAITING);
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
async fn a_lease_is_renewed_and_released(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, shell) = on_request(cx, &fixture, LEASED, common::leased_request(), true).await;
    click(cx, window, "renew");
    let renew = dialog(cx, &shell, LEASED);
    let lifetime = cx.update(|cx| renew.read(cx).fields()[0].clone());
    retype(cx, window, &lifetime, "soon");
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &renew),
        Stage::Editing(Some(errors::SECONDS_INVALID))
    );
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

fn answer_key(fixture: &Fixture) {
    let key = generate_credential(CredentialKind::LeaseKey).unwrap();
    fixture.api.reply(
        "issueLeaseKey",
        FakeResponse::new(201, json!({ "leaseKey": key.expose() })),
    );
}

/// What the simulator answers when its screen opens, and to `changes` after that.
fn answer_screen(fixture: &Fixture, reopened: bool, changes: usize) -> FakeStream {
    answer_open(fixture, reopened, changes);
    fixture.api.accept("streamCapabilities")
}

fn answer_open(fixture: &Fixture, reopened: bool, changes: usize) {
    let limits = [
        "list_entries",
        "list_bytes",
        "directory_scan_entries",
        "file_bytes",
        "transfer_bytes",
        "chunk_bytes",
        "concurrent_transfers",
        "concurrent_commands",
        "concurrent_terminals",
        "process_output_bytes",
        "terminal_replay_bytes",
        "timeout_ms",
        "idle_ms",
        "absolute_ms",
        "env_entries",
        "env_bytes",
        "stdin_bytes",
        "reconnect_ms",
        "receipts",
    ];
    let limits: serde_json::Map<_, _> = limits
        .map(|name| (name.to_owned(), json!(1)))
        .into_iter()
        .collect();
    let operations = [
        "display.open",
        "display.frames",
        "input.pointer",
        "device.press",
    ];
    fixture.api.reply(
        "getCapabilities",
        FakeResponse::new(
            200,
            json!({ "channel": WORKS, "advertisement": {
                "version": 1, "operations": operations, "limits": limits } }),
        ),
    );
    let answers = reopened.then(|| json!({})).into_iter().chain([
        json!({ "view": 1 }),
        json!({ "buttons": ["home", "lock"], "settings": [], "permissions": [] }),
    ]);
    for answer in answers.chain((0..changes).map(|_| json!({}))) {
        fixture
            .api
            .reply("invokeCapability", FakeResponse::new(200, answer));
    }
}

/// A picture of 4 by 2 red pixels.
fn picture(stream: &FakeStream, sequence: u64) {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 0]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let digest = ring::digest::digest(&ring::digest::SHA256, &png);
    let digest: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    stream.send(json!({ "type": "frame", "frame": {
        "sequence": sequence, "width": 4, "height": 2, "mime": "image/png",
        "manifest": { "bytes": png.len(), "sha256": digest } } }));
    stream.send_binary(png);
    stream.send(json!({ "type": "frame_end", "sequence": sequence }));
}

/// Every numbered change of the simulator so far, in the order of their numbers.
fn changes(fixture: &Fixture) -> Vec<(String, serde_json::Value)> {
    let sent = fixture.api.requests().into_iter();
    let mut last = 0;
    sent.filter(|sent| sent.operation == "invokeCapability")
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

    answer_key(&fixture);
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
    answer_open(&fixture, false, 0);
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

    answer_key(&fixture);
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
