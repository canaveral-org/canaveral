//! Data that screens read, against a fake API: when it is read, cleared and
//! read again.

mod common;
#[path = "live/counters.rs"]
mod counters;

use std::time::{Duration, SystemTime};

use canaveral_console::{
    api::{Live, Session, live},
    bridge,
    model::{
        errors,
        live::LiveState,
        route::Route,
        session::{self as model, SignedOut},
    },
};
use canaveral_sdk::{ErrorCode, testing::FakeResponse, types::Id};
use common::{
    BUILDER, Fixture, LAB, PROJECT, SERVICE, WEB, click_within, open, operations,
    organisations_state, press, retype, screen_title, settle, spoken, state, visit,
};
use gpui_kit::TestAppContext;
use serde_json::json;

fn advance(cx: &mut TestAppContext, seconds: u64) {
    cx.executor().advance_clock(Duration::from_secs(seconds));
    settle(cx);
}

fn last_organisations(
    cx: &mut TestAppContext,
) -> Option<(usize, SystemTime, Option<errors::Wording>)> {
    cx.update(|cx| {
        let organisations = live::organisations(cx);
        let last = organisations.read(cx).last_read()?;
        Some((last.value.len(), last.at, last.failed.cloned()))
    })
}

fn reload_organisations(cx: &mut TestAppContext) {
    cx.update(|cx| live::organisations(cx).update(cx, |read, cx| read.reload(cx)));
}

#[gpui_kit::test]
async fn the_last_read_survives_waiting_and_transient_failures(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    let initial = last_organisations(cx).unwrap();
    assert_eq!(initial.0, 2);
    assert!(initial.2.is_none());

    let pending = fixture.api.reply_later("listOrganisations");
    reload_organisations(cx);
    assert_eq!(organisations_state(cx), LiveState::Loading);
    assert_eq!(last_organisations(cx), Some(initial.clone()));
    pending.send(FakeResponse::problem(503, "unavailable"));
    settle(cx);
    let (count, time, failed) = last_organisations(cx).unwrap();
    assert_eq!((count, time), (initial.0, initial.1));
    assert_eq!(failed, Some(errors::code(&ErrorCode::Unavailable)));

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, serde_json::json!({ "items": [], "nextCursor": null })),
    );
    reload_organisations(cx);
    settle(cx);
    assert_eq!(organisations_state(cx), LiveState::Empty);
    let empty = last_organisations(cx).unwrap();
    assert_eq!(empty.0, 0);
    assert!(empty.1 > initial.1);
    assert!(empty.2.is_none());

    fixture.api.disconnect("listOrganisations");
    reload_organisations(cx);
    settle(cx);
    let (count, time, failed) = last_organisations(cx).unwrap();
    assert_eq!((count, time), (empty.0, empty.1));
    assert!(failed.is_some());
}

#[gpui_kit::test]
async fn a_lasting_refusal_clears_the_last_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);

    for (status, code) in [
        (403, "forbidden"),
        (404, "not_found"),
        (400, "invalid_request"),
        (401, "unauthenticated"),
    ] {
        assert!(last_organisations(cx).is_some());
        fixture
            .api
            .reply("listOrganisations", FakeResponse::problem(status, code));
        reload_organisations(cx);
        settle(cx);
        assert!(
            last_organisations(cx).is_none(),
            "{status} must clear the answer"
        );
        if status != 401 {
            fixture.answer_organisations();
            reload_organisations(cx);
            settle(cx);
        }
    }
}

#[gpui_kit::test]
async fn reconnecting_keeps_the_last_read_while_the_same_account_reloads(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    let original = last_organisations(cx).unwrap();

    fixture.api.disconnect("getMe");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    settle(cx);
    let lost = last_organisations(cx).unwrap();
    assert_eq!((lost.0, lost.1), (original.0, original.1));
    assert!(lost.2.is_some());

    let pending = fixture.api.reply_later("listOrganisations");
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture).len() == 5 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(organisations_state(cx), LiveState::Loading);
    assert_eq!(last_organisations(cx), Some(original));
    pending.send(FakeResponse::new(
        200,
        serde_json::json!({ "items": [], "nextCursor": null }),
    ));
    settle(cx);
    assert_eq!(last_organisations(cx).unwrap().0, 0);
}

#[gpui_kit::test]
async fn shared_answers_are_cleared_when_the_same_accounts_access_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Connection);
    fixture.api.reply(
        "getService",
        FakeResponse::new(200, common::healthy_service()),
    );
    let service = cx.update(|cx| {
        live::service(
            LAB.parse().unwrap(),
            PROJECT.parse().unwrap(),
            SERVICE.parse().unwrap(),
            cx,
        )
    });
    settle(cx);
    cx.update(|cx| assert!(service.read(cx).last_read().is_some()));

    let mut me = common::me();
    me["memberships"] = serde_json::json!([]);
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    let pending = fixture.api.reply_later("getService");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture)
            .iter()
            .filter(|op| *op == "getService")
            .count()
            == 2
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    cx.update(|cx| {
        let service = service.read(cx);
        assert!(service.state().is_loading());
        assert!(service.last_read().is_none());
    });
    pending.send(FakeResponse::problem(403, "forbidden"));
    settle(cx);
    cx.update(|cx| {
        assert!(service.read(cx).refused());
        assert!(service.read(cx).last_read().is_none());
    });
}

#[gpui_kit::test]
async fn a_new_person_cannot_see_the_previous_last_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    assert!(last_organisations(cx).is_some());

    let pending = fixture.api.reply_later("listOrganisations");
    let mut me = common::me();
    me["account"]["id"] = serde_json::json!(Id::from_u128(17));
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture).len() == 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(operations(&fixture).len(), 4);
    assert!(last_organisations(cx).is_none());
    pending.send(FakeResponse::new(
        200,
        serde_json::json!({ "items": [], "nextCursor": null }),
    ));
    settle(cx);
    assert_eq!(last_organisations(cx).unwrap().0, 0);
}

#[gpui_kit::test]
async fn a_last_read_never_carries_over_to_a_different_project_or_record(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let _window = open(cx, fixture.connection()).await;
    settle(cx);
    let (organisation, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, common::project()));
    let original = cx.update(|cx| live::project(organisation, project, cx));
    settle(cx);
    cx.update(|cx| assert!(original.read(cx).last_read().is_some()));

    let pending = fixture.api.reply_later("getProject");
    let other = cx.update(|cx| live::project(organisation, Id::from_u128(42), cx));
    cx.update(|cx| assert!(other.read(cx).last_read().is_none()));
    pending.send(FakeResponse::problem(403, "forbidden"));
    settle(cx);
    cx.update(|cx| assert!(other.read(cx).last_read().is_none()));

    let pending = fixture.api.reply_later("getProject");
    let different_scope = cx.update(|cx| live::project(Id::from_u128(43), project, cx));
    cx.update(|cx| assert!(different_scope.read(cx).last_read().is_none()));
    pending.send(FakeResponse::problem(403, "forbidden"));
    settle(cx);
}

#[gpui_kit::test]
async fn visited_screens_share_a_read_and_refresh_remote_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    assert_eq!(operations(&fixture), ["getMe"]);
    visit(cx, window, &shell, Route::Account);
    visit(cx, window, &shell, Route::Organisations);
    visit(cx, window, &shell, Route::Account);
    // Both screens share one read, and navigating does not start another.
    assert!(matches!(organisations_state(cx), LiveState::Loaded(items) if items.len() == 2));
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);

    let mut me = common::me();
    me["account"]["displayName"] = "New Account Name".into();
    fixture.api.reply("getMe", FakeResponse::new(200, me));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, serde_json::json!({ "items": [], "nextCursor": null })),
    );
    advance(cx, 15);
    assert_eq!(organisations_state(cx), LiveState::Empty);
    assert!(spoken(cx, window).contains("New Account Name"));
    assert_eq!(operations(&fixture).len(), 4);
}

#[gpui_kit::test]
async fn a_read_stays_awake_until_the_last_window_leaves_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_every_read(12);
    let (first, shell) = open(cx, fixture.connection()).await;
    let second = cx.update(|cx| {
        gpui_kit::open_window(
            canaveral_console::window_options(),
            cx,
            canaveral_console::shell::Shell::build_on_connection,
        )
    });
    let (second, other_shell) = second.await.unwrap();
    settle(cx);
    let reads = || {
        operations(&fixture)
            .into_iter()
            .filter(|operation| operation == "listOrganisations")
            .count()
    };

    visit(cx, first, &shell, Route::Account);
    let opened = reads();
    visit(cx, second, &other_shell, Route::Account);
    assert_eq!(reads(), opened);

    visit(cx, first, &shell, Route::Connection);
    advance(cx, 15);
    assert_eq!(reads(), opened + 1);

    visit(cx, second, &other_shell, Route::Connection);
    advance(cx, 60);
    assert_eq!(reads(), opened + 1);

    visit(cx, first, &shell, Route::Account);
    advance(cx, 15);
    assert!(reads() > opened + 1);
}

fn displayed_reads(route: Route) -> &'static [&'static str] {
    match route {
        Route::Home => &["listNodes"],
        Route::Connection | Route::Appearance | Route::Invitations | Route::Limits => &[],
        Route::Account | Route::Organisations => &["listOrganisations"],
        Route::Installation => &["getInstallation", "getInstallationDiagnostics"],
        Route::Organisation(_) => &["getOrganisation"],
        Route::Nodes | Route::ClusterSummary => &["listNodes", "listServices"],
        Route::Node(_) => &["getNode", "getNodeUsage"],
        Route::Placement => &["listNodes", "listOrganisations"],
        Route::Settings => &["listSettings"],
        Route::Projects => &["listProjects", "listServices"],
        Route::ProjectCanvas(..) => &[
            "listNodes",
            "getProject",
            "listProjectMembers",
            "listRoutes",
            "listServices",
            "listVms",
            "listVolumes",
            "listSecrets",
            "listDatabases",
            "getProjectCanvas",
        ],
        Route::Project(..) => &["getProject", "listProjectMembers"],
        Route::ProjectLogs(..) => &["listServices"],
        Route::ProjectCharts(..) => &["listServices", "getServiceMetrics"],
        Route::Services => &["listServices"],
        Route::Service(..) => &["getService", "listServiceVersions", "listProjectMembers"],
        Route::NewService(..) => &["listNodes"],
        Route::VirtualMachines => &["listVms"],
        Route::Vm(..) => &["getVm"],
        Route::Queue => &["listEphemeral"],
        Route::Ephemeral(..) => &["getEphemeral"],
        Route::Routes => &["listRoutes", "getHostname"],
        Route::RouteDetail(..) => &["getRoute", "getHostname"],
        Route::Databases => &["listDatabases", "listVolumes", "listServices", "listNodes"],
        Route::Database(..) => &["listDatabases", "listServices"],
        Route::Dashboard => &["listShownApps"],
    }
}

async fn check_displayed_reads(cx: &mut TestAppContext, with_stream: bool) {
    let fixture = Fixture::signed_in();
    for _ in 0..150 {
        fixture.answer_volumes();
    }
    fixture.answer_every_read(150);
    let count = if with_stream { 50 } else { 0 };
    let _streams: Vec<_> = (0..count)
        .map(|index| {
            let stream = fixture.api.accept("watchResources");
            stream.send(serde_json::json!({
                "version": 1, "type": "checkpoint", "cursor": format!("watch-{index}"),
            }));
            stream
        })
        .collect();
    let (window, shell) = open(cx, fixture.connection()).await;
    let id = |text: &str| text.parse().unwrap();
    let (organisation, project) = (id(LAB), id(PROJECT));
    let details = [
        Route::Organisation(organisation),
        Route::Node(id(common::NODE_ONE)),
        Route::ProjectCanvas(organisation, project),
        Route::Project(organisation, project),
        Route::ProjectLogs(organisation, project),
        Route::ProjectCharts(organisation, project),
        Route::NewService(organisation, project),
        Route::Service(organisation, project, id(SERVICE)),
        Route::Vm(organisation, project, id(BUILDER)),
        Route::Ephemeral(organisation, project, id(common::WAITING)),
        Route::RouteDetail(organisation, project, id(WEB)),
        Route::Database(organisation, project, id(common::ORDERS)),
    ];
    let mut missing = Vec::new();
    for route in Route::all().chain(details) {
        let seconds = if with_stream {
            60
        } else if matches!(
            route,
            Route::Home | Route::Projects | Route::Nodes | Route::ClusterSummary
        ) {
            30
        } else {
            15
        };
        visit(cx, window, &shell, route);
        if let Route::NewService(organisation, project) = route {
            fixture
                .api
                .reply("lookupImage", FakeResponse::new(200, common::nginx()));
            let image = cx.update(|cx| {
                shell
                    .read(cx)
                    .screens()
                    .new_service(organisation, project)
                    .unwrap()
                    .read(cx)
                    .image()
                    .clone()
            });
            retype(cx, window, &image, "nginx:1.29");
            press(cx, window, &["enter"]);
        }
        advance(cx, 1);
        let before = fixture.api.requests().len();
        advance(cx, seconds);
        let requests = fixture.api.requests();
        for operation in displayed_reads(route) {
            if !requests[before..]
                .iter()
                .any(|request| request.operation == *operation)
            {
                missing.push(format!(
                    "{route:?} did not repeat {operation} in {seconds} seconds"
                ));
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join(", "));
}

#[gpui_kit::test]
async fn each_screen_refreshes_its_displayed_reads_without_a_stream(cx: &mut TestAppContext) {
    check_displayed_reads(cx, false).await;
}

#[gpui_kit::test]
async fn each_screen_refreshes_its_displayed_reads_with_a_stream(cx: &mut TestAppContext) {
    check_displayed_reads(cx, true).await;
}

#[gpui_kit::test]
async fn returning_to_an_old_or_failed_read_refreshes_it_at_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture
        .api
        .reply_by("getMe", |_| FakeResponse::new(200, common::me()));
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, Route::Account);

    fixture
        .api
        .reply("listOrganisations", FakeResponse::problem(503, "internal"));
    advance(cx, 15);
    assert!(matches!(organisations_state(cx), LiveState::Failed(_)));

    let reads = || {
        operations(&fixture)
            .into_iter()
            .filter(|operation| operation == "listOrganisations")
            .count()
    };
    for (since_leaving, expected) in [(0, 3), (16, 4)] {
        visit(cx, window, &shell, Route::Connection);
        advance(cx, since_leaving);
        assert_eq!(reads(), expected - 1);
        fixture.api.reply(
            "listOrganisations",
            FakeResponse::new(200, common::organisations()),
        );
        visit(cx, window, &shell, Route::Account);
        assert_eq!(reads(), expected);
        assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    }
}

#[gpui_kit::test]
async fn signing_out_clears_and_signing_in_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // `canaveral logout` in a terminal.
    let origin = fixture.api.client().origin().clone();
    let credentials = fixture.store.load(&origin).unwrap();
    assert!(fixture.store.forget(&credentials).unwrap());
    advance(cx, 1);
    assert_eq!(state(cx), model::Session::SignedOut(SignedOut::NotSignedIn));
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(last_organisations(cx).is_none());
    assert!(!spoken(cx, window).contains("Example Lab"));

    // `canaveral login`: the screen reads again by itself.
    fixture.answer_me();
    fixture.save_session_for(&origin);
    advance(cx, 1);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    assert_eq!(
        operations(&fixture),
        ["getMe", "listOrganisations", "getMe", "listOrganisations"]
    );
}

#[gpui_kit::test]
async fn a_failed_read_says_why_and_try_again_reads_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(503, "unavailable"),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    let wording = errors::code(&ErrorCode::Unavailable);
    assert_eq!(organisations_state(cx), LiveState::Failed(wording.clone()));
    let tree = spoken(cx, window);
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    // A failure is left visible during backoff.
    advance(cx, 5);
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    click_within(cx, window, "organisations-data", "reload");
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
    assert!(spoken(cx, window).contains("Example Works"));
}

#[gpui_kit::test]
async fn a_refresh_failure_clears_old_data_and_automatically_recovers(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Organisations);
    assert!(spoken(cx, window).contains("Example Works"));

    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(429, "rate_limited").header("Retry-After", "25"),
    );
    advance(cx, 15);
    assert!(matches!(organisations_state(cx), LiveState::Failed(_)));
    let tree = spoken(cx, window);
    assert!(!tree.contains("Example Works"));
    assert!(tree.contains("Try again in 25 seconds."), "{tree}");
    // The server asked to wait. A change waits for that, a person need not.
    reload_organisations(cx);
    settle(cx);
    assert_eq!(operations(&fixture).len(), 4);
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::problem(429, "rate_limited").header("Retry-After", "25"),
    );
    click_within(cx, window, "organisations-data", "reload");
    assert_eq!(operations(&fixture).len(), 5);

    fixture.answer_me();
    advance(cx, 24);
    assert!(matches!(organisations_state(cx), LiveState::Failed(_)));
    advance(cx, 1);
    assert!(spoken(cx, window).contains("Example Works"));
    assert_eq!(operations(&fixture).len(), 7);
}

#[gpui_kit::test]
async fn a_lost_connection_makes_what_was_read_due(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    for (operation, body) in [
        ("getMe", common::me()),
        ("listOrganisations", common::organisations()),
        ("listProjects", common::projects()),
        ("listServices", common::service_resources()),
        ("listRoutes", common::routes()),
        ("getHostname", common::hostname()),
        ("listVolumes", json!({ "items": [], "nextCursor": null })),
    ] {
        fixture
            .api
            .reply_by(operation, move |_| FakeResponse::new(200, body.clone()));
    }
    fixture
        .api
        .reply_by("getOpenApi", |_| FakeResponse::problem(404, "not_found"));
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let count = || {
        let operations = operations(&fixture);
        operations.iter().filter(|it| *it == "listServices").count()
    };
    for (lost, more) in [(false, 0), (true, 1)] {
        visit(cx, window, &shell, Route::Services);
        settle(cx);
        visit(cx, window, &shell, Route::Connection);
        let before = count();
        if lost {
            fixture.api.disconnect("getMe");
            for _ in 0..2 {
                cx.update(|cx| {
                    Session::global(cx).update(cx, |session, cx| session.refresh_me(cx));
                });
                settle(cx);
            }
        }
        advance(cx, 1);
        visit(cx, window, &shell, Route::Services);
        settle(cx);
        assert_eq!(count(), before + more, "lost: {lost}");
    }
}

#[gpui_kit::test]
async fn a_session_check_clears_old_data_and_reconnects(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    assert!(spoken(cx, window).contains("Ada Example"));

    fixture.api.disconnect("getMe");
    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, common::organisations()),
    );
    advance(cx, 15);
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(last_organisations(cx).unwrap().2.is_some());
    assert!(!spoken(cx, window).contains("Ada Example"));

    visit(cx, window, &shell, Route::Connection);
    fixture.api.disconnect("getMe");
    common::click(cx, window, "try-again");
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));
    let failed = operations(&fixture);
    fixture.answer_me();
    advance(cx, 29);
    assert_eq!(operations(&fixture), failed);
    advance(cx, 1);
    visit(cx, window, &shell, Route::Account);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert!(spoken(cx, window).contains("Ada Example"));
}

#[gpui_kit::test]
async fn a_saved_session_recovers_when_the_installation_is_down_at_startup(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    fixture.api.disconnect("getMe");
    let (_window, _) = open(cx, fixture.connection()).await;
    settle(cx);
    assert!(matches!(state(cx), model::Session::ConnectionLost(_)));

    fixture.answer_me();
    advance(cx, 15);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert_eq!(operations(&fixture), ["getMe", "getMe"]);
}

#[gpui_kit::test]
async fn an_expired_answer_ends_the_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture.api.reply(
        "getInstallation",
        FakeResponse::new(200, common::installation()),
    );
    fixture.api.reply(
        "getInstallationDiagnostics",
        FakeResponse::new(200, common::diagnostics()),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Installation);
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::operator()));
    fixture.api.reply(
        "getInstallation",
        FakeResponse::problem(401, "unauthenticated"),
    );
    fixture.api.reply(
        "getInstallationDiagnostics",
        FakeResponse::new(200, common::diagnostics()),
    );
    advance(cx, 15);
    assert_eq!(state(cx), model::Session::Expired);
    // Every read of the ended session is gone, also the one that succeeded.
    let installation = cx.update(|cx| {
        let screen = shell.read(cx).screens().installation().unwrap().read(cx);
        (
            screen.installation().unwrap().read(cx).state().clone(),
            screen.diagnostics().unwrap().read(cx).state().clone(),
        )
    });
    assert_eq!(installation, (LiveState::SignedOut, LiveState::SignedOut));
    let completed = operations(&fixture);
    advance(cx, 120);
    assert_eq!(operations(&fixture), completed);
}

#[gpui_kit::test]
async fn a_profile_switch_drops_the_old_result(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Account);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // Leave a refresh of the first profile in flight through the switch.
    let old = fixture.api.reply_later("listOrganisations");
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    cx.executor().advance_clock(Duration::from_secs(15));
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture).len() == 4 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(operations(&fixture).len(), 4);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));

    // The other profile's installation has not answered yet.
    let answer = fixture.api.reply_later("getMe");
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx));
    });
    cx.run_until_parked();
    assert_eq!(organisations_state(cx), LiveState::SignedOut);
    assert!(last_organisations(cx).is_none());
    assert!(!spoken(cx, window).contains("Example Lab"));

    fixture.api.reply(
        "listOrganisations",
        FakeResponse::new(200, serde_json::json!({ "items": [], "nextCursor": null })),
    );
    answer.send(FakeResponse::new(200, common::me()));
    settle(cx);
    // The other installation's account sees no organisation.
    assert_eq!(organisations_state(cx), LiveState::Empty);
    let last = last_organisations(cx);
    assert!(last.as_ref().is_some_and(|last| last.0 == 0));
    old.send(FakeResponse::problem(401, "unauthenticated"));
    settle(cx);
    assert!(matches!(state(cx), model::Session::SignedIn(_)));
    assert_eq!(organisations_state(cx), LiveState::Empty);
    assert_eq!(last_organisations(cx), last);
}

#[gpui_kit::test]
async fn detail_titles_keep_their_name_only_for_the_same_read_scope(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let work = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &work);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_projects();
    fixture.answer_owner_reads();
    fixture.answer_project();
    fixture.answer_services();
    fixture.api.reply(
        "getOrganisation",
        FakeResponse::new(200, common::organisation()),
    );
    fixture
        .api
        .reply("getVm", FakeResponse::new(200, common::builder()));
    fixture
        .api
        .reply("getRoute", FakeResponse::new(200, common::web()));
    fixture
        .api
        .reply("getHostname", FakeResponse::new(200, common::hostname()));
    let lab = LAB.parse().unwrap();
    let project = PROJECT.parse().unwrap();
    let builder = BUILDER.parse().unwrap();
    let web = WEB.parse().unwrap();
    let service = SERVICE.parse().unwrap();
    let healthy = common::healthy_service();
    fixture
        .api
        .reply("getService", FakeResponse::new(200, healthy.clone()));
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(
            200,
            serde_json::json!({ "generation": healthy["generation"], "wasReady": true, "versions": [] }),
        ),
    );
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::new(200, common::project_members()),
    );
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    fixture.api.reply_by("listProjectMembers", |_| {
        FakeResponse::new(200, common::project_members())
    });
    fixture.answer_empty_history();
    fixture
        .api
        .reply("listRoutes", FakeResponse::new(200, common::routes()));
    fixture.api.reply(
        "listShownApps",
        FakeResponse::new(200, common::shown_apps(true)),
    );
    fixture.answer_secrets();
    fixture.answer_volumes();
    fixture.answer_services();
    for (route, operation, label, body) in [
        (
            Route::Organisation(lab),
            "getOrganisation",
            "Example Lab",
            common::organisation(),
        ),
        (
            Route::Project(lab, project),
            "getProject",
            "Settings",
            common::project(),
        ),
        (
            Route::Vm(lab, project, builder),
            "getVm",
            "example-builder",
            common::builder(),
        ),
        (
            Route::Service(lab, project, service),
            "getService",
            "example-api",
            healthy,
        ),
        (
            Route::RouteDetail(lab, project, web),
            "getRoute",
            "app.example.com",
            common::web(),
        ),
    ] {
        visit(cx, window, &shell, route);
        assert_eq!(screen_title(cx, window), label);
        let response = fixture.api.reply_later(operation);
        cx.update(|cx| {
            fn reload<T: Send + 'static>(live: gpui_kit::Entity<Live<T>>, cx: &mut gpui_kit::App) {
                live.update(cx, |live, cx| {
                    live.reload(cx);
                    assert!(live.state().is_loading());
                });
            }
            let screens = shell.read(cx).screens();
            match route {
                Route::Organisation(id) => reload(
                    screens
                        .organisation(id)
                        .unwrap()
                        .read(cx)
                        .organisation()
                        .clone(),
                    cx,
                ),
                Route::Project(org, project) => reload(
                    screens
                        .project(org, project)
                        .unwrap()
                        .read(cx)
                        .project()
                        .clone(),
                    cx,
                ),
                Route::Service(org, project, id) => {
                    assert_eq!(
                        screens.name(Route::Service(org, project, Id::nil()), cx),
                        None
                    );
                    reload(
                        screens
                            .service(org, project, id)
                            .unwrap()
                            .read(cx)
                            .service()
                            .clone(),
                        cx,
                    );
                }
                Route::Vm(org, project, vm) => reload(
                    screens.vm(org, project, vm).unwrap().read(cx).vm().clone(),
                    cx,
                ),
                Route::RouteDetail(org, project, address) => {
                    let live = screens
                        .route(org, project, address)
                        .unwrap()
                        .read(cx)
                        .route()
                        .clone();
                    assert_eq!(
                        screens.name(Route::RouteDetail(org, project, Id::nil()), cx),
                        None
                    );
                    reload(live, cx);
                }
                _ => unreachable!(),
            }
        });
        assert_eq!(screen_title(cx, window), label);
        if operation == "getService" {
            response.send(FakeResponse::problem(503, "unavailable"));
            settle(cx);
            assert_eq!(screen_title(cx, window), label);
            continue;
        }
        if operation != "getRoute" {
            response.send(FakeResponse::new(200, body));
            settle(cx);
            continue;
        }
        let sign_in = fixture.api.reply_later("getMe");
        cx.update(|cx| {
            Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx));
        });
        assert_eq!(
            cx.update(|cx| shell.read(cx).screens().name(route, cx)),
            None
        );
        response.send(FakeResponse::new(200, body));
        sign_in.send(FakeResponse::problem(401, "unauthenticated"));
        settle(cx);
        assert_eq!(
            cx.update(|cx| shell.read(cx).screens().name(route, cx)),
            None
        );
    }
}

#[gpui_kit::test]
async fn detail_titles_survive_temporary_failures_but_clear_on_refusal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (_window, _shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let place = (
        LAB.parse().unwrap(),
        PROJECT.parse().unwrap(),
        SERVICE.parse().unwrap(),
    );
    fixture.api.reply(
        "getService",
        FakeResponse::new(200, common::healthy_service()),
    );
    let service = cx.update(|cx| live::service(place.0, place.1, place.2, cx));
    settle(cx);
    assert_eq!(
        cx.update(|cx| service.read(cx).detail_name(cx).map(str::to_owned)),
        Some("example-api".into())
    );
    fixture
        .api
        .reply("getService", FakeResponse::problem(503, "unavailable"));
    service.update(cx, |service, cx| service.reload(cx));
    settle(cx);
    assert_eq!(
        cx.update(|cx| service.read(cx).detail_name(cx).map(str::to_owned)),
        Some("example-api".into())
    );

    let id = LAB.parse().unwrap();
    for status in [429, 503, 403, 404, 401] {
        fixture.api.reply(
            "getOrganisation",
            FakeResponse::new(200, common::organisation()),
        );
        let read = cx.update(|cx| live::organisation(id, cx));
        settle(cx);
        assert_eq!(
            cx.update(|cx| read.read(cx).detail_name(cx).unwrap().to_owned()),
            "Example Lab"
        );

        fixture.api.reply(
            "getOrganisation",
            FakeResponse::problem(
                status,
                if status == 401 {
                    "unauthenticated"
                } else {
                    "unavailable"
                },
            ),
        );
        read.update(cx, |live, cx| live.reload(cx));
        settle(cx);
        assert_eq!(
            cx.update(|cx| read.read(cx).detail_name(cx).map(str::to_owned)),
            matches!(status, 429 | 503).then(|| "Example Lab".to_owned())
        );
        if matches!(status, 429 | 503) {
            let retry = fixture.api.reply_later("getOrganisation");
            read.update(cx, |live, cx| live.reload(cx));
            assert_eq!(
                cx.update(|cx| read.read(cx).detail_name(cx).map(str::to_owned)),
                Some("Example Lab".into())
            );
            retry.send(FakeResponse::new(200, common::organisation()));
            settle(cx);
        }
    }
}

#[gpui_kit::test]
async fn a_reload_waits_for_the_older_read_without_losing_the_new_round(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
    let (_window, _shell) = open(cx, fixture.connection()).await;
    settle(cx);
    // Sign-in is complete before starting the read that we leave pending.
    let old = fixture.api.reply_later("listOrganisations");
    let organisations = cx.update(live::organisations);
    wait_for_request(cx, &fixture, "listOrganisations");
    assert_eq!(organisations_state(cx), LiveState::Loading);

    let new = fixture.api.reply_later("listOrganisations");
    organisations.update(cx, |live, cx| live.reload(cx));
    cx.run_until_parked();
    assert_eq!(operations(&fixture), ["getMe", "listOrganisations"]);
    old.send(FakeResponse::new(200, json!({ "items": [] })));
    new.send(FakeResponse::new(200, common::organisations()));
    cx.condition(&organisations, |live, _| live.state().loaded().is_some())
        .await;
    settle(cx);
    assert_eq!(
        operations(&fixture),
        ["getMe", "listOrganisations", "listOrganisations"]
    );
    assert_eq!(cx.update(|cx| bridge::pending(cx)), 0);
    assert!(matches!(organisations_state(cx), LiveState::Loaded(_)));
}

/// Waits until the fake API has this request, whether or not it answers.
fn wait_for_request(cx: &mut TestAppContext, fixture: &Fixture, operation: &str) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(fixture).iter().any(|name| name == operation) {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("{operation} was not requested");
}
