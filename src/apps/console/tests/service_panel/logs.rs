use super::*;
use canaveral_console::api::Session;
use common::{log_copy, log_line, log_page, log_run, NODE_ONE, NODE_TWO};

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

fn advance(cx: &mut TestAppContext, seconds: u64) {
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
    click(cx, window, "Logs");
    let tree = said(cx, window);
    let first = tree.find("First page").expect("first page is shown");
    let last = tree.find("Second page").expect("second page is shown");
    assert!(first < last);
    assert_eq!(requests(&fixture), [None, Some("first".into())]);
    advance(cx, 1);
    assert_eq!(requests(&fixture).len(), 2);

    reply(
        &fixture,
        log_page(
            "third",
            false,
            vec![copy_with(vec![output(2, "Third page")])],
        ),
    );
    advance(cx, 1);
    expect(&said(cx, window), &["Third page"]);
    assert_eq!(
        requests(&fixture),
        [None, Some("first".into()), Some("second".into())]
    );

    click(cx, window, "Overview");
    advance(cx, 2);
    assert_eq!(requests(&fixture).len(), 3);
    assert!(!said(cx, window).contains("Third page"));
}

#[gpui_kit::test]
async fn logs_follow_the_bottom_and_keep_the_anchor_when_scrolled_up(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    let lines = (0..100)
        .map(|i| output(i + 1, &format!("Message {i:03}")))
        .collect();
    reply(&fixture, log_page("first", false, vec![copy_with(lines)]));
    click(cx, window, "Logs");
    expect(&said(cx, window), &["Message 099"]);
    assert!(!said(cx, window).contains("Message 000"));

    focus(cx, window, "Log lines");
    press(cx, window, &["home", "pagedown", "pageup"]);
    let before = said(cx, window);
    expect(&before, &["Message 000"]);
    assert!(!before.contains("Message 099"));

    reply(
        &fixture,
        log_page(
            "second",
            false,
            vec![copy_with(vec![output(101, "Message 100")])],
        ),
    );
    advance(cx, 2);
    let paused = said(cx, window);
    expect(&paused, &["Message 000", "New lines (1)"]);
    assert!(!paused.contains("Message 100"));

    focus(cx, window, "New lines (1)");
    press(cx, window, &["enter"]);
    expect(&said(cx, window), &["Message 100"]);
    assert!(!said(cx, window).contains("New lines (1)"));

    reply(
        &fixture,
        log_page(
            "third",
            false,
            vec![copy_with(vec![output(102, "Message 101")])],
        ),
    );
    advance(cx, 2);
    let following = said(cx, window);
    expect(&following, &["Message 101"]);
    assert!(!following.contains("New lines"));
}

#[gpui_kit::test]
async fn logs_filter_and_copy_the_shown_lines(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, asked) = beside(cx, &fixture, common::healthy_service()).await;
    reply(&fixture, common::sample_logs());
    click(cx, window, "Logs");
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
    click(cx, window, "Logs");

    let mut unreachable = log_copy(0, NODE_ONE, "host_unreachable", vec![]);
    unreachable["dropped"] = true.into();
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
    advance(cx, 2);
    expect(
        &said(cx, window),
        &[
            "Node One does not answer",
            "can be read when it is back",
            "The machine keeps only the last ones.",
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
    click(cx, window, "Logs");
    fixture.api.disconnect("getServiceLogs");
    advance(cx, 2);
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
    advance(cx, 2);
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
        click(cx, window, "Logs");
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
        advance(cx, 2);
        let failed = said(cx, window);
        expect(&failed, &[message]);
        assert!(!failed.contains("Previously read"));
        let count = requests(&fixture).len();
        advance(cx, 2);
        assert_eq!(requests(&fixture).len(), count);
        click(cx, window, "Overview");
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
    click(cx, window, "Logs");
    expect(&said(cx, window), &["Previous account output"]);

    let mut other = common::operator();
    other["account"]["id"] = "0b7d6c1e-3f2a-4c5d-8e9f-a0b1c2d3e4f6".into();
    fixture.api.reply("getMe", FakeResponse::new(200, other));
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.refresh_me(cx)));
    settle(cx);
    assert!(!said(cx, window).contains("Previous account output"));
    advance(cx, 2);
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
    click(cx, window, "Logs");
    expect(&said(cx, window), &["Session output"]);

    let pending = fixture.api.reply_later("signOut");
    cx.update(|cx| Session::global(cx).update(cx, |session, cx| session.sign_out(cx)));
    assert!(!said(cx, window).contains("Session output"));
    pending.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    advance(cx, 2);
    assert_eq!(requests(&fixture), [None]);
}
