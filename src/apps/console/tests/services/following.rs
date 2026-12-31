use std::{thread, time::Duration};

use canaveral_console::{api::Session, model::session};
use canaveral_sdk::testing::FakeStream;

use super::*;

#[track_caller]
fn until(cx: &mut TestAppContext, check: impl Fn() -> bool) {
    for _ in 0..2_000 {
        cx.run_until_parked();
        if check() {
            return;
        }
        thread::sleep(Duration::from_millis(1));
        // An event that the SDK hands over late still waits for the next batch.
        cx.executor().advance_clock(Duration::from_millis(1));
    }
    panic!("the follower did not reach the expected requests");
}

fn tick(cx: &mut TestAppContext, millis: u64) {
    // Let the SDK hand events to GPUI before moving the test clock.
    for _ in 0..10 {
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
    cx.executor().advance_clock(Duration::from_millis(millis));
    cx.run_until_parked();
}

fn checkpoint(stream: &FakeStream) {
    stream.send(json!({ "version": 1, "type": "checkpoint", "cursor": "before" }));
}

fn report(stream: &FakeStream, project: &str, service: &str, version: u64) {
    stream.send(json!({
        "version": 1, "type": "upsert", "cursor": version.to_string(),
        "subject": { "kind": "service", "id": service, "organisationId": LAB, "projectId": project },
        "resourceVersion": version, "resource": { "spec": "read from the API instead" },
    }));
}

fn repeated_reads(fixture: &Fixture) {
    fixture.api.reply_by("getService", |_| ok(healthy()));
    fixture.api.reply_by("listServiceVersions", |_| {
        ok(json!({ "generation": 3, "wasReady": true, "versions": [] }))
    });
    fixture
        .api
        .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
    fixture
        .api
        .reply_by("listServices", |_| ok(common::service_resources()));
    fixture
        .api
        .reply_by("listProjectMembers", |_| ok(common::project_members()));
    fixture.api.reply_by("getMe", |_| ok(common::me()));
    fixture
        .api
        .reply_by("listOrganisations", |_| ok(common::organisations()));
    fixture
        .api
        .reply_by("listProjects", |_| ok(common::projects()));
    fixture
        .api
        .reply_by("getServiceMetrics", |_| ok(common::no_use()));
    fixture
        .api
        .reply_by("listRoutes", |_| ok(json!({ "items": [] })));
    fixture
        .api
        .reply_by("listVolumes", |_| ok(json!({ "items": [] })));
    fixture
        .api
        .reply_by("listSecrets", |_| ok(json!({ "items": [] })));
}

async fn watching(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    stream: &FakeStream,
) -> (AnyWindowHandle, Entity<Shell>) {
    repeated_reads(fixture);
    let opened = on_service(cx, fixture, vec![ok(healthy())]).await;
    until(cx, || !sent(fixture, "watchResources").is_empty());
    checkpoint(stream);
    tick(cx, 1_000);
    until(cx, || reads(fixture) == 2);
    settle(cx);
    opened
}

#[gpui_kit::test]
async fn readers_share_an_organisation_watch_and_read_from_the_api(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let (window, _) = watching(cx, &fixture, &stream).await;
    let watches = sent(&fixture, "watchResources");
    assert_eq!(watches.len(), 1);
    assert!(
        watches[0]
            .query
            .contains(&("scope".into(), "organisation".into()))
    );
    assert!(
        watches[0]
            .query
            .contains(&("organisationId".into(), LAB.into()))
    );
    assert!(
        sent(&fixture, "listServices").len() >= 2,
        "relist reaches the list too"
    );

    let another_project = canaveral_sdk::Uuid::from_u128(77).to_string();
    report(&stream, &another_project, SERVICE, 7);
    tick(cx, 1_000);
    assert_eq!(reads(&fixture), 2);

    let mut changed = healthy();
    changed["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    fixture.api.reply("getService", ok(changed));
    report(&stream, PROJECT, SERVICE, 8);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == 3);
    settle(cx);
    expect(&spoken(cx, window), &[panel::INTERNET]);
}

#[gpui_kit::test]
async fn a_slow_service_answer_is_shown_while_reports_keep_it_due(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let (_, shell) = watching(cx, &fixture, &stream).await;
    let panel = screen(cx, &shell);
    let older = fixture.api.reply_later("getService");
    let read = cx.update(|cx| panel.read(cx).service().clone());
    read.update(cx, |live, cx| live.reload(cx));
    until(cx, || reads(&fixture) == 3);

    let current = fixture.api.reply_later("getService");
    let mut late = healthy();
    late["version"] = json!(8);
    late["spec"]["workload"]["config"]["internetAccess"] = json!(true);
    for version in 9..=10 {
        report(&stream, PROJECT, SERVICE, version);
        tick(cx, 300);
    }
    assert_eq!(reads(&fixture), 3);
    older.send(ok(late.clone()));
    settle(cx);
    let internet = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            panel.read(cx).shown(cx).is_some_and(|service| {
                service.spec["workload"]["config"]["internetAccess"] == json!(true)
            })
        })
    };
    assert!(internet(cx), "the late answer reached the service panel");
    tick(cx, 1_399);
    assert_eq!(reads(&fixture), 3);
    tick(cx, 1);
    until(cx, || reads(&fixture) == 4);
    late["version"] = json!(10);
    late["spec"]["workload"]["config"]["internetAccess"] = json!(false);
    current.send(ok(late));
    settle(cx);
    assert!(!internet(cx));
    assert_eq!(reads(&fixture), 4);
}

#[gpui_kit::test]
async fn a_burst_leads_with_one_read_and_leaves_one_after_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let held = fixture.api.reply_later("getService");
    for version in 7..=40 {
        report(&stream, PROJECT, SERVICE, version);
    }
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == 3);
    for version in 41..=60 {
        report(&stream, PROJECT, SERVICE, version);
        tick(cx, 100);
    }
    assert_eq!(reads(&fixture), 3);
    held.send(ok(healthy()));
    until(cx, || reads(&fixture) == 4);
    settle(cx);
    tick(cx, 5_000);
    assert_eq!(reads(&fixture), 4, "the burst left just one further read");
}

#[gpui_kit::test]
async fn a_busy_service_page_stays_below_polling_every_five_seconds(cx: &mut TestAppContext) {
    watch_busy_project(cx, service_route(), 48).await;
}

#[gpui_kit::test]
async fn a_busy_service_list_stays_below_polling_every_five_seconds(cx: &mut TestAppContext) {
    watch_busy_project(cx, Route::Services, 32).await;
}

#[gpui_kit::test]
async fn a_copy_waiting_for_placement_is_read_again_without_a_report(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let mut pending = healthy();
    pending["observed"] = json!([]);
    pending["replicaSteps"] = json!([]);
    let reply = fixture.api.reply_later("getService");
    report(&stream, PROJECT, SERVICE, 7);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == 3);
    // Measure the placement interval from an answer received after the clock
    // stops, even if the watch triggered the read during the advance.
    reply.send(ok(pending));
    settle(cx);

    tick(cx, 4_999);
    assert_eq!(reads(&fixture), 3);
    tick(cx, 1);
    until(cx, || reads(&fixture) == 4);
    settle(cx);
    tick(cx, 15_000);
    assert_eq!(
        reads(&fixture),
        4,
        "a placed copy returns to the safety interval"
    );
}

#[gpui_kit::test]
async fn a_quiet_watch_has_a_safety_read_and_resumes_once_after_an_hour(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let opened = fixture.api.requests().len();
    tick(cx, 58_000);
    assert_eq!(reads(&fixture), 2);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == 3);
    settle(cx);
    let at_rest = fixture.api.requests().len() - opened;

    let before_sleep = fixture.api.requests().len();
    // GPUI runs every intervening timer when its test clock advances. Hold the
    // first reply until the jump ends, as it would be while the UI is asleep.
    let waking = fixture.api.reply_later("getService");
    tick(cx, 3_600_000);
    until(cx, || reads(&fixture) == 4);
    waking.send(ok(healthy()));
    settle(cx);
    assert_eq!(reads(&fixture), 4, "a wake has one safety read");
    assert_eq!(sent(&fixture, "watchResources").len(), 1);
    eprintln!(
        "Service page: {opened} requests at opening, {at_rest} in a quiet minute, {} after an hour asleep",
        fixture.api.requests().len() - before_sleep
    );
}

async fn watch_busy_project(cx: &mut TestAppContext, route: Route, five_second_polling: usize) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    repeated_reads(&fixture);
    let (window, shell) = open(cx, fixture.connection()).await;
    visit(cx, window, &shell, route);
    until(cx, || !sent(&fixture, "watchResources").is_empty());
    checkpoint(&stream);
    tick(cx, 1_000);
    settle(cx);
    let opened = fixture.api.requests().len();
    let services: Vec<_> = std::iter::once(SERVICE.to_owned())
        .chain((1..100).map(|id| canaveral_sdk::Uuid::from_u128(id).to_string()))
        .collect();
    let read = if route == Route::Services {
        "listServices"
    } else {
        "getService"
    };
    for second in 0..40 {
        for (index, service) in services.iter().enumerate() {
            report(
                &stream,
                PROJECT,
                service,
                (second * 100 + index + 10) as u64,
            );
        }
        tick(cx, 1_000);
        // A report may leave a shared read waiting for its two-second slot.
        // Move the test clock in the next loop while that work is pending.
    }
    let requests = fixture.api.requests();
    let during = &requests[opened..];
    assert!(during.iter().any(|request| request.operation == read));
    let mut by_operation = std::collections::BTreeMap::new();
    for request in during {
        *by_operation.entry(request.operation.as_str()).or_insert(0) += 1;
    }
    assert!(
        by_operation[read] <= 20,
        "{read} exceeded its two-second budget"
    );
    eprintln!(
        "{route:?}: {} requests with a watch for 40 seconds, {five_second_polling} at five seconds. {by_operation:?}",
        during.len(),
    );
    assert!(during.len() <= five_second_polling);
}

#[gpui_kit::test]
async fn a_report_recovers_a_slow_read_after_a_server_failure(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let (_, shell) = watching(cx, &fixture, &stream).await;
    let before = reads(&fixture);
    let failure = fixture.api.reply_later("getService");
    report(&stream, PROJECT, SERVICE, 7);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == before + 1);
    tick(cx, 500);
    failure.send(FakeResponse::problem(503, "internal"));
    settle(cx);

    let recovery = fixture.api.reply_later("getService");
    report(&stream, PROJECT, SERVICE, 8);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == before + 2);
    tick(cx, 500);
    recovery.send(ok(healthy()));
    settle(cx);
    let service = screen(cx, &shell);
    cx.update(|cx| {
        let read = service.read(cx).service().read(cx);
        assert!(
            read.last_read()
                .is_some_and(|answer| answer.failed.is_none())
        );
    });
}

#[gpui_kit::test]
async fn a_report_does_not_shorten_the_wait_of_the_server(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let before = reads(&fixture);
    fixture.api.reply(
        "getService",
        FakeResponse::problem(503, "unavailable").header("Retry-After", "20"),
    );
    report(&stream, PROJECT, SERVICE, 7);
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == before + 1);
    settle(cx);
    for version in 8..=16 {
        report(&stream, PROJECT, SERVICE, version);
        tick(cx, 2_000);
        settle(cx);
        assert_eq!(reads(&fixture), before + 1, "report {version}");
    }
    tick(cx, 2_000);
    until(cx, || reads(&fixture) == before + 2);
}

#[gpui_kit::test]
async fn a_stream_that_comes_back_reads_the_page_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let resumed = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let before = reads(&fixture);
    // The same cursor goes on, so the server does not ask for new lists.
    drop(stream);
    until(cx, || sent(&fixture, "watchResources").len() == 2);
    let request = sent(&fixture, "watchResources").pop().unwrap();
    assert!(request.query.iter().any(|(key, _)| key == "cursor"));
    assert_eq!(reads(&fixture), before);
    checkpoint(&resumed);
    tick(cx, 100);
    until(cx, || reads(&fixture) == before + 1);
}

#[gpui_kit::test]
async fn a_second_service_window_reads_again_after_a_refusal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    repeated_reads(&fixture);
    fixture
        .api
        .reply_by("getService", |_| FakeResponse::problem(403, "forbidden"));
    let (_, first_shell) = on_service(cx, &fixture, vec![]).await;
    let first = screen(cx, &first_shell);
    cx.update(|cx| assert!(first.read(cx).service().read(cx).refused()));
    let reads_before = reads(&fixture);

    let second = cx.update(|cx| {
        gpui_kit::open_window(
            canaveral_console::window_options(),
            cx,
            Shell::build_on_connection,
        )
    });
    let (window, shell) = second.await.unwrap();
    let restored = fixture.api.reply_later("getService");
    fixture.api.reply_by("getService", |_| ok(healthy()));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(service_route(), window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    until(cx, || reads(&fixture) == reads_before + 1);
    tick(cx, 500);
    let service = screen(cx, &shell);
    cx.update(|cx| assert!(!service.read(cx).service().read(cx).refused()));
    restored.send(ok(healthy()));
    settle(cx);
    cx.update(|cx| assert!(service.read(cx).shown(cx).is_some()));
}

#[gpui_kit::test]
async fn leaving_service_stops_its_members_secrets_and_organisations_reads(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let (window, shell) = watching(cx, &fixture, &stream).await;
    visit(cx, window, &shell, Route::Connection);
    let before = fixture.api.requests().len();
    tick(cx, 61_000);
    settle(cx);
    let after = fixture.api.requests();
    let remaining: Vec<_> = after[before..]
        .iter()
        .filter_map(|request| {
            let operation = request.operation.as_str();
            matches!(
                operation,
                "listProjectMembers" | "listSecrets" | "listOrganisations" | "getService"
            )
            .then_some((operation, request.path.as_str()))
        })
        .collect();
    assert!(
        remaining.is_empty(),
        "the hidden Service page still read {remaining:?}"
    );
}

#[gpui_kit::test]
async fn losing_watch_access_restores_polling_without_signing_out(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    tick(cx, 15_000);
    assert_eq!(reads(&fixture), 2, "a live watch uses the safety interval");
    stream.close(4403);
    tick(cx, 1);
    until(cx, || reads(&fixture) == 3);
    settle(cx);
    assert!(matches!(common::state(cx), session::Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn reconnecting_with_an_expired_cursor_relists_the_visible_project(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let resumed = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    stream.close(4409);
    until(cx, || sent(&fixture, "watchResources").len() == 2);
    let request = sent(&fixture, "watchResources").pop().unwrap();
    assert!(!request.query.iter().any(|(key, _)| key == "cursor"));
    checkpoint(&resumed);
    tick(cx, 1_000);
    until(cx, || reads(&fixture) == 3);
}

#[gpui_kit::test]
async fn switching_account_and_cluster_closes_the_old_watch(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let origin = fixture.save_profile("work", "http://127.0.0.1:9");
    fixture.sign_in_profile("work", &origin);
    let mut stream = fixture.api.accept("watchResources");
    let other = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;

    let mut person = common::me();
    let other_id = canaveral_sdk::Uuid::from_u128(94);
    person["account"]["id"] = json!(other_id);
    fixture.api.reply("getMe", ok(person));
    cx.update(|cx| {
        Session::global(cx).update(cx, |session, cx| session.choose_profile("work", cx));
    });
    settle(cx);
    closed(&mut stream);
    assert!(
        matches!(common::state(cx), session::Session::SignedIn(me) if me.account.id == other_id)
    );
    checkpoint(&other);
}

#[gpui_kit::test]
async fn departing_project_stops_its_watch_and_old_clusters_still_poll(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut stream = fixture.api.accept("watchResources");
    let (window, shell) = watching(cx, &fixture, &stream).await;
    visit(cx, window, &shell, Route::Connection);
    closed(&mut stream);
    let left = reads(&fixture);
    tick(cx, 61_000);
    settle(cx);
    assert_eq!(
        reads(&fixture),
        left,
        "leaving stops the safety poll as well"
    );
    visit(cx, window, &shell, service_route());
    until(cx, || sent(&fixture, "watchResources").len() == 2);
    let before = reads(&fixture);
    tick(cx, 15_001);
    until(cx, || reads(&fixture) > before);
}

#[gpui_kit::test]
async fn signing_out_cancels_the_watch_before_the_server_answers(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    let signing_out = fixture.api.reply_later("signOut");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.sign_out(cx)));
    until(cx, || sent(&fixture, "signOut").len() == 1);
    closed(&mut stream);
    signing_out.send(FakeResponse::new(204, Value::Null));
    settle(cx);
}

#[gpui_kit::test]
async fn an_expired_watch_expires_the_console_session(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let stream = fixture.api.accept("watchResources");
    let _ = watching(cx, &fixture, &stream).await;
    stream.close(4401);
    for _ in 0..100 {
        tick(cx, 1);
        if matches!(common::state(cx), session::Session::Expired) {
            return;
        }
    }
    panic!("the Console did not expire the session named by the watch");
}

fn closed(stream: &mut FakeStream) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let last = tokio::time::timeout(Duration::from_secs(2), stream.receive()).await;
        assert!(
            matches!(last, Ok(None)),
            "the API still holds the old watch"
        );
    });
}
