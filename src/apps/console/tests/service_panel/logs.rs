use super::*;
use canaveral_console::api::Session;
use common::{NODE_ONE, NODE_TWO, log_copy, log_line, log_page, log_run};
use gpui_kit::{
    Context, Entity, IntoElement, ParentElement as _, Pixels, Render, Styled as _, Window, div,
};

const AT: u64 = 1_798_500_000_000;

fn reply(fixture: &Fixture, body: Value) {
    fixture
        .api
        .reply("getServiceLogs", FakeResponse::new(200, body));
}

fn requests(fixture: &Fixture) -> Vec<Option<String>> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| request.operation == "getServiceLogs")
        .map(|request| {
            assert!(request.path.ends_with(&format!("/{SERVICE}/logs")));
            assert!(request.query.iter().all(|(name, _)| name == "cursor"));
            request.query.into_iter().next().map(|(_, cursor)| cursor)
        })
        .collect()
}

fn draw(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn open_logs(cx: &mut TestAppContext, window: AnyWindowHandle) {
    click(cx, window, "Logs");
    draw(cx, window);
    settle(cx);
}

fn advance(cx: &mut TestAppContext, window: AnyWindowHandle, seconds: u64) {
    draw(cx, window);
    cx.executor().advance_clock(Duration::from_secs(seconds));
    settle(cx);
}

fn copy_with(lines: Vec<Value>) -> Value {
    log_copy(0, NODE_ONE, "available", vec![log_run(1, lines)])
}

fn output(offset: u64, message: &str) -> Value {
    log_line(AT + offset, "web", "stdout", message)
}

fn focus(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let tree = common::walk::Tree::read(cx, window);
    let node = tree.nodes.iter().find(|node| node.name == name);
    let node = node.unwrap_or_else(|| panic!("no control named {name}"));
    assert!(
        common::walk::go_to(cx, window, node),
        "{name} cannot be reached"
    );
}

fn choose(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
    let items = common::walk::Tree::read(cx, window)
        .nodes
        .iter()
        .filter(|node| node.role == "MenuItem")
        .count();
    for _ in 0..=items {
        if common::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role == "MenuItem" && node.name == name && node.selected)
        {
            press(cx, window, &["enter"]);
            return;
        }
        press(cx, window, &["down"]);
    }
    panic!("{name} cannot be reached in the menu");
}

#[gpui_kit::test]
async fn service_log_gap_notices_wrap_in_the_smallest_window(cx: &mut TestAppContext) {
    use gpui_kit::{VisualTestContext, px, size};

    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    let mut copy = copy_with(vec![output(0, "First")]);
    copy["dropped"] = json!(true);
    reply(&fixture, log_page("next", false, vec![copy]));
    open_logs(cx, window);
    common::assert_log_notice_fits(
        cx,
        window,
        "log-lines",
        "Copy 1: The machine keeps only the latest lines",
    );
}

#[gpui_kit::test]
async fn logs_drain_pages_and_read_only_in_the_logs_view(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    assert!(requests(&fixture).is_empty());
    reply(
        &fixture,
        log_page(
            "first",
            true,
            vec![copy_with(vec![output(0, "First page")])],
        ),
    );
    reply(
        &fixture,
        log_page(
            "second",
            false,
            vec![copy_with(vec![output(1, "Second page")])],
        ),
    );
    open_logs(cx, window);
    let tree = said(cx, window);
    let first = tree.find("First page").expect("first page is shown");
    let last = tree.find("Second page").expect("second page is shown");
    assert!(first < last);
    assert_eq!(requests(&fixture), [None, Some("first".into())]);
    advance(cx, window, 1);
    assert_eq!(requests(&fixture).len(), 2);

    reply(
        &fixture,
        log_page(
            "third",
            false,
            vec![copy_with(vec![output(2, "Third page")])],
        ),
    );
    advance(cx, window, 1);
    expect(&said(cx, window), &["Third page"]);
    assert_eq!(
        requests(&fixture),
        [None, Some("first".into()), Some("second".into())]
    );

    click(cx, window, "Deployments");
    advance(cx, window, 2);
    assert_eq!(requests(&fixture).len(), 3);
    assert!(!said(cx, window).contains("Third page"));
}

#[gpui_kit::test]
async fn logs_follow_the_bottom_and_keep_the_anchor_when_scrolled_up(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    reply(
        &fixture,
        log_page(
            "first",
            false,
            vec![copy_with(
                (0..100)
                    .map(|i| output(i + 1, &format!("Message {i:05}")))
                    .collect(),
            )],
        ),
    );
    open_logs(cx, window);
    expect(&said(cx, window), &["Message 00099"]);
    assert!(!said(cx, window).contains("Message 00000"));

    focus(cx, window, "Log lines");
    press(cx, window, &["home", "pagedown"]);
    let before = first_visible_line(cx, window);
    assert!(
        !before.0.contains("Message 00000") && !before.0.contains("Message 00099"),
        "{before:?}"
    );

    reply(
        &fixture,
        log_page(
            "second",
            false,
            vec![
                copy_with(vec![]),
                log_copy(
                    1,
                    NODE_TWO,
                    "available",
                    vec![log_run(2, vec![output(10, "Earlier from another copy")])],
                ),
            ],
        ),
    );
    advance(cx, window, 2);
    assert_eq!(
        first_visible_line(cx, window),
        before,
        "inserting before the viewport moved the anchor"
    );

    for start in (100..20_000).step_by(2_000) {
        let end = (start + 2_000).min(20_000);
        let lines = (start..end)
            .map(|i| output(i + 1, &format!("Message {i:05}")))
            .collect();
        reply(
            &fixture,
            log_page("third", end < 20_000, vec![copy_with(lines)]),
        );
    }
    advance(cx, window, 2);
    expect(
        &said(cx, window),
        &[
            "Older lines were removed from this view",
            "New lines (19901)",
        ],
    );
    assert_eq!(
        first_visible_line(cx, window),
        before,
        "evicting before the viewport moved the anchor"
    );

    focus(cx, window, "New lines (19901)");
    press(cx, window, &["enter"]);
    expect(&said(cx, window), &["Message 19999"]);

    reply(
        &fixture,
        log_page(
            "fourth",
            false,
            vec![copy_with(vec![output(20_002, "Message 20000")])],
        ),
    );
    advance(cx, window, 2);
    let following = said(cx, window);
    expect(&following, &["Message 20000"]);
    assert!(!following.contains("New lines"));
}

fn first_visible_line(cx: &mut TestAppContext, window: AnyWindowHandle) -> (String, Pixels) {
    common::first_visible_log_line(cx, window, "log-lines")
}

#[gpui_kit::test]
async fn logs_filter_and_copy_the_shown_lines(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, asked) = beside(cx, &fixture, common::healthy_service()).await;
    reply(&fixture, common::sample_logs());
    open_logs(cx, window);
    expect(
        &said(cx, window),
        &[
            "Copy 1 started again",
            "Error output",
            "Health check passed",
        ],
    );

    click(cx, window, "log-copy");
    choose(cx, window, "Copy 1");
    let only_first = said(cx, window);
    assert!(!only_first.contains("Health check passed"));
    expect(&only_first, &["Listening on port 8080"]);

    click(cx, window, "log-container");
    choose(cx, window, "proxy");
    let only_proxy = said(cx, window);
    assert!(!only_proxy.contains("Listening on port 8080"));
    expect(&only_proxy, &["GET /status"]);

    focus(cx, window, "Search logs");
    cx.update_window(window, |_, window, cx| window.input("ReTuRnEd", cx))
        .unwrap();
    settle(cx);
    expect(&said(cx, window), &["1 matching line", "GET /status"]);
    click(cx, window, "copy-logs");
    let clipboard = cx
        .update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .unwrap();
    let (time, line) = clipboard.split_once(' ').unwrap();
    assert_eq!(
        time.parse::<jiff::Timestamp>().unwrap().as_millisecond(),
        AT as i64 + 9900
    );
    assert!(line.starts_with("Copy 1/proxy GET /status"), "{line}");
    assert_eq!(clipboard.lines().count(), 1);

    focus(cx, window, "Search logs");
    cx.update_window(window, |_, window, cx| window.input(" unmatched", cx))
        .unwrap();
    settle(cx);
    let empty = said(cx, window);
    expect(&empty, &["0 matching lines", "No matching lines."]);
    assert!(!empty.contains("GET /status"));
    press(cx, window, &["escape"]);
    assert_eq!(*asked.closed.borrow(), 0);
    expect(&said(cx, window), &["GET /status"]);
    press(cx, window, &["escape"]);
    assert_eq!(*asked.closed.borrow(), 1);
}

#[gpui_kit::test]
async fn logs_explain_each_copy_state_and_keep_lines_from_before(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    reply(
        &fixture,
        log_page(
            "first",
            false,
            vec![copy_with(vec![output(0, "Previously read")])],
        ),
    );
    open_logs(cx, window);

    let unreachable = log_copy(0, NODE_ONE, "host_unreachable", vec![]);
    let current = log_copy(
        5,
        NODE_TWO,
        "available",
        vec![log_run(2, vec![output(3, "Still running")])],
    );
    reply(
        &fixture,
        log_page(
            "second",
            false,
            vec![
                unreachable,
                log_copy(1, NODE_TWO, "no_output", vec![]),
                log_copy(2, NODE_TWO, "output_busy", vec![]),
                log_copy(3, NODE_TWO, "host_outdated", vec![]),
                log_copy(4, NODE_TWO, "future_state", vec![]),
                current,
            ],
        ),
    );
    advance(cx, window, 2);
    expect(
        &said(cx, window),
        &[
            "Node One does not answer",
            "can be read when it is back",
            "Copy 2 has no logs.",
            "Copy 3: Node Two is busy reading logs.",
            "Copy 4: Update Canaveral",
            "Copy 5: This version of Console cannot read its logs.",
            "From before. Previously read",
            "Still running",
        ],
    );
}

#[gpui_kit::test]
async fn logs_resume_after_a_failed_read_with_the_same_cursor(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    reply(
        &fixture,
        log_page(
            "kept",
            false,
            vec![copy_with(vec![output(0, "Already read")])],
        ),
    );
    open_logs(cx, window);
    fixture.api.disconnect("getServiceLogs");
    advance(cx, window, 2);
    expect(
        &said(cx, window),
        &["Already read", "Logs may be out of date since"],
    );
    reply(
        &fixture,
        log_page(
            "recovered",
            false,
            vec![copy_with(vec![output(1, "Read after recovery")])],
        ),
    );
    advance(cx, window, 2);
    let recovered = said(cx, window);
    expect(&recovered, &["Already read", "Read after recovery"]);
    assert!(!recovered.contains("Logs may be out of date since"));
    assert_eq!(
        requests(&fixture),
        [None, Some("kept".into()), Some("kept".into())]
    );
}

#[gpui_kit::test]
async fn logs_forget_the_lines_on_refusal_and_missing_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    // Returning to Deployments can refresh data that aged while Logs was open.
    fixture
        .api
        .reply_by("listNodes", |_| FakeResponse::new(200, common::nodes()));
    fixture
        .api
        .reply_by("listRoutes", |_| FakeResponse::new(200, common::routes()));
    fixture.api.reply_by("listServiceVersions", |_| {
        FakeResponse::new(
            200,
            json!({ "generation": 3, "wasReady": false, "versions": [] }),
        )
    });
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    for (status, code, message) in [
        (
            403,
            "forbidden",
            "The cluster did not allow these logs to be read.",
        ),
        (404, "not_found", "The cluster could not find these logs."),
    ] {
        reply(
            &fixture,
            log_page(
                "kept",
                false,
                vec![copy_with(vec![output(0, "Previously read")])],
            ),
        );
        open_logs(cx, window);
        expect(&said(cx, window), &["Previously read"]);
        fixture
            .api
            .reply("getServiceLogs", FakeResponse::problem(status, code));
        if status == 404 {
            fixture.api.reply(
                "getService",
                FakeResponse::new(200, common::healthy_service()),
            );
        }
        advance(cx, window, 2);
        let failed = said(cx, window);
        expect(&failed, &[message]);
        assert!(!failed.contains("Previously read"));
        let count = requests(&fixture).len();
        advance(cx, window, 2);
        assert_eq!(requests(&fixture).len(), count);
        click(cx, window, "Deployments");
    }
}

#[gpui_kit::test]
async fn logs_forget_the_lines_when_the_account_changes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    reply(
        &fixture,
        log_page(
            "first",
            false,
            vec![copy_with(vec![output(0, "Previous account output")])],
        ),
    );
    open_logs(cx, window);
    expect(&said(cx, window), &["Previous account output"]);

    let mut other = common::operator();
    other["account"]["id"] = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6".into();
    fixture.answer_no_choice();
    fixture.answer_secrets();
    for (operation, body) in [
        ("listNodes", common::nodes()),
        ("listRoutes", common::routes()),
        ("listVolumes", common::volumes()),
        ("listServices", common::service_resources()),
        ("getServiceMetrics", common::no_use()),
    ] {
        fixture.api.reply(operation, FakeResponse::new(200, body));
    }
    fixture.api.reply("getMe", FakeResponse::new(200, other));
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    settle(cx);
    assert!(!said(cx, window).contains("Previous account output"));
    advance(cx, window, 2);
    assert_eq!(requests(&fixture), [None]);
}

#[gpui_kit::test]
async fn logs_disappear_before_sign_out_finishes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    reply(
        &fixture,
        log_page(
            "first",
            false,
            vec![copy_with(vec![output(0, "Session output")])],
        ),
    );
    open_logs(cx, window);
    expect(&said(cx, window), &["Session output"]);

    let late = fixture.api.reply_later("getServiceLogs");
    draw(cx, window);
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let pending = fixture.api.reply_later("signOut");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.sign_out(cx)));
    assert!(!said(cx, window).contains("Session output"));
    late.send(FakeResponse::new(
        200,
        log_page(
            "late",
            false,
            vec![copy_with(vec![output(1, "Late output")])],
        ),
    ));
    pending.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    advance(cx, window, 2);
    assert!(!said(cx, window).contains("Late output"));
    assert!(requests(&fixture).len() <= 2);
}

struct PanelHost {
    panel: Entity<service_panel::ServicePanel>,
    shown: bool,
}

impl Render for PanelHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .children(self.shown.then(|| self.panel.clone()))
    }
}

#[gpui_kit::test]
async fn logs_wait_for_a_frame_before_following_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let first = fixture.api.reply_later("getServiceLogs");
    reply(
        &fixture,
        log_page(
            "second",
            false,
            vec![copy_with(vec![output(1, "Caught up")])],
        ),
    );
    fixture.answer_every_read(10);
    open(cx, fixture.connection()).await;
    settle(cx);
    let (window, host) = cx
        .update(|cx| {
            gpui_kit::open_window(window_options(), cx, |_, cx| {
                let place = (id(LAB), id(PROJECT), id(SERVICE));
                let panel =
                    service_panel::open(place, Rc::new(|_, _, _| {}), Rc::new(|_, _| {}), cx);
                cx.new(|_| PanelHost { panel, shown: true })
            })
        })
        .await
        .unwrap();
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("Logs", cx);
        window.render_frame(cx);
        host.update(cx, |host, cx| {
            host.shown = false;
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
    first.send(FakeResponse::new(
        200,
        log_page(
            "first",
            false,
            vec![copy_with(vec![output(0, "First page")])],
        ),
    ));
    settle(cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    settle(cx);
    assert_eq!(requests(&fixture), [None]);
    cx.update(|cx| {
        host.update(cx, |host, cx| {
            host.shown = true;
            cx.notify();
        });
    });
    draw(cx, window);
    settle(cx);
    assert_eq!(requests(&fixture), [None, Some("first".into())]);
    expect(&said(cx, window), &["First page", "Caught up"]);
}

#[gpui_kit::test]
async fn logs_only_say_they_are_empty_after_a_readable_copy_answers(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    fixture.api.disconnect("getServiceLogs");
    open_logs(cx, window);
    let failed = said(cx, window);
    expect(&failed, &["Reading logs failed"]);
    assert!(!failed.contains("There are no logs yet"));
    for (state, reason) in [
        ("host_unreachable", "does not answer"),
        ("output_busy", "is busy reading logs"),
        ("host_outdated", "Update Canaveral"),
        ("no_output", "Copy 1 has no logs"),
    ] {
        reply(
            &fixture,
            log_page("same", false, vec![log_copy(0, NODE_ONE, state, vec![])]),
        );
        advance(cx, window, 2);
        let text = said(cx, window);
        expect(&text, &[reason]);
        assert!(!text.contains("There are no logs yet"));
    }
    reply(
        &fixture,
        log_page("current", false, vec![copy_with(vec![])]),
    );
    advance(cx, window, 2);
    expect(
        &said(cx, window),
        &["There are no logs yet", "A machine loses its logs"],
    );
    let mut lost = copy_with(vec![]);
    lost["dropped"] = json!(true);
    reply(&fixture, log_page("current", false, vec![lost]));
    advance(cx, window, 2);
    let text = said(cx, window);
    expect(&text, &["Some lines are missing here"]);
    assert!(!text.contains("There are no logs yet"), "{text}");
}

#[gpui_kit::test]
async fn logs_recover_once_from_a_rejected_cursor_and_keep_other_errors(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    reply(
        &fixture,
        log_page(
            "stale",
            false,
            vec![
                copy_with(vec![output(0, "Long ago"), output(1, "Before reset")]),
                log_copy(
                    1,
                    NODE_TWO,
                    "available",
                    vec![log_run(2, vec![output(2, "Other copy")])],
                ),
            ],
        ),
    );
    open_logs(cx, window);
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::problem(400, "invalid_request"),
    );
    fixture
        .api
        .reply("getServiceLogs", FakeResponse::problem(410, "gone"));
    advance(cx, window, 2);
    let failed = said(cx, window);
    expect(&failed, &["Before reset", "Reading logs failed"]);
    assert!(!failed.contains("did not allow"));
    assert_eq!(requests(&fixture), [None, Some("stale".into()), None]);
    // A machine sends again what it still has. That is not there twice, and
    // what no machine can send any more stays.
    let mut again = copy_with(vec![output(1, "Before reset"), output(3, "After reset")]);
    again["dropped"] = json!(true);
    let away = log_copy(1, NODE_TWO, "host_unreachable", vec![]);
    reply(&fixture, log_page("reset", false, vec![again, away]));
    advance(cx, window, 9);
    assert_eq!(requests(&fixture).len(), 3);
    advance(cx, window, 1);
    assert_eq!(requests(&fixture), [None, Some("stale".into()), None, None]);
    let current = said(cx, window);
    for line in ["Long ago", "Before reset", "Other copy", "After reset"] {
        assert_eq!(current.matches(line).count(), 1, "{line}: {current}");
    }
    expect(&current, &["Copy 1: Some lines may be missing here"]);
    assert!(!current.contains("Reading logs failed"));
}

/// Answer the next read of logs with one line.
fn page(fixture: &Fixture, cursor: &str, more: bool) {
    let copy = copy_with(vec![output(0, "Only line")]);
    reply(fixture, log_page(cursor, more, vec![copy]));
}

/// Refuse the position of the next read of logs.
fn refuse(fixture: &Fixture) {
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::problem(400, "invalid_request"),
    );
}

async fn with_one_line(cx: &mut TestAppContext, fixture: &Fixture) -> AnyWindowHandle {
    let (window, _) = beside(cx, fixture, common::healthy_service()).await;
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    page(fixture, "first", false);
    open_logs(cx, window);
    window
}

fn shows_the_line_once(text: &str) {
    assert_eq!(text.matches("Only line").count(), 1, "{text}");
}

#[gpui_kit::test]
async fn logs_pause_while_every_position_is_refused(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_one_line(cx, &fixture).await;
    refuse(&fixture);
    page(&fixture, "second", true);
    refuse(&fixture);
    advance(cx, window, 2);
    // The next read starts once a frame showed the page before it.
    advance(cx, window, 0);
    let asked = [None, Some("first".into()), None, Some("second".into())];
    assert_eq!(requests(&fixture), asked);
    let failed = said(cx, window);
    shows_the_line_once(&failed);
    expect(&failed, &["Reading logs failed"]);
    page(&fixture, "third", false);
    advance(cx, window, 9);
    assert_eq!(requests(&fixture), asked);
    advance(cx, window, 1);
    assert_eq!(requests(&fixture)[4..], [None]);
    let text = said(cx, window);
    shows_the_line_once(&text);
    assert!(!text.contains("Reading logs failed"), "{text}");
}

#[gpui_kit::test]
async fn logs_start_again_at_once_after_a_position_was_accepted(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let window = with_one_line(cx, &fixture).await;
    refuse(&fixture);
    page(&fixture, "second", false);
    advance(cx, window, 2);
    reply(&fixture, log_page("third", false, vec![copy_with(vec![])]));
    advance(cx, window, 2);
    refuse(&fixture);
    page(&fixture, "fourth", false);
    advance(cx, window, 2);
    assert_eq!(
        requests(&fixture),
        [
            None,
            Some("first".into()),
            None,
            Some("second".into()),
            Some("third".into()),
            None,
        ]
    );
    let text = said(cx, window);
    shows_the_line_once(&text);
    assert!(!text.contains("Reading logs failed"), "{text}");
}

#[gpui_kit::test]
async fn another_service_starts_in_overview_and_cannot_show_a_late_answer(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let first = fixture.api.reply_later("getServiceLogs");
    fixture.answer_every_read(10);
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    common::visit(
        cx,
        window,
        &shell,
        Route::Service(id(LAB), id(PROJECT), id(SERVICE)),
    );
    cx.update_window(window, |_, window, cx| {
        window.click("Logs", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    common::visit(
        cx,
        window,
        &shell,
        Route::Service(id(LAB), id(PROJECT), id(NODE_TWO)),
    );
    first.send(FakeResponse::new(
        200,
        log_page(
            "late",
            false,
            vec![copy_with(vec![output(
                0,
                "Late answer from another service",
            )])],
        ),
    ));
    settle(cx);
    let overview = said(cx, window);
    expect(&overview, &["Deployments"]);
    assert!(!overview.contains("Log lines"));
    open_logs(cx, window);
    assert!(!said(cx, window).contains("Late answer from another service"));
    assert!(
        fixture
            .api
            .requests()
            .iter()
            .any(|it| it.path.ends_with(&format!("/{NODE_TWO}/logs")))
    );
}

#[gpui_kit::test]
async fn logs_of_one_copy_say_nothing_about_another(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    let off = || log_copy(1, NODE_TWO, "host_unreachable", vec![]);
    let nothing_claimed = |text: &str| {
        expect(text, &["Copy 2", "does not answer"]);
        for claim in [
            "There are no logs",
            "No matching lines",
            "No copy has reported",
        ] {
            assert!(!text.contains(claim), "{claim}: {text}");
        }
    };
    // Copy 1 can be read and wrote nothing, which says nothing about copy 2.
    reply(
        &fixture,
        log_page("one", false, vec![copy_with(vec![]), off()]),
    );
    open_logs(cx, window);
    nothing_claimed(&said(cx, window));

    let lines = copy_with(vec![output(0, "From copy 1")]);
    reply(&fixture, log_page("two", false, vec![lines, off()]));
    advance(cx, window, 2);
    expect(&said(cx, window), &["From copy 1"]);
    click(cx, window, "log-copy");
    choose(cx, window, "Copy 2");
    nothing_claimed(&said(cx, window));
    focus(cx, window, "Search logs");
    cx.update_window(window, |_, window, cx| window.input("copy", cx))
        .unwrap();
    settle(cx);
    nothing_claimed(&said(cx, window));

    // Lines that were read before can be searched while the machine is off.
    let before = log_copy(
        1,
        NODE_TWO,
        "available",
        vec![log_run(2, vec![output(1, "Kept")])],
    );
    reply(
        &fixture,
        log_page("three", false, vec![copy_with(vec![]), before]),
    );
    advance(cx, window, 2);
    reply(
        &fixture,
        log_page("four", false, vec![copy_with(vec![]), off()]),
    );
    advance(cx, window, 2);
    expect(
        &said(cx, window),
        &["does not answer", "No matching lines."],
    );
}
