//! Project-wide charts and logs through the narrow bar.

mod common;

use canaveral_console::{model::route::Route, shell::Shell};
use canaveral_sdk::testing::FakeResponse;
use common::{click, click_within, open, settle, spoken, visit, Fixture, LAB, NODE_ONE, PROJECT};
use gpui_kit::{px, size, AnyWindowHandle, Entity, TestAppContext, VisualTestContext};
use serde_json::{json, Value};

fn listed(fixture: &Fixture, count: usize) -> Vec<String> {
    let mut ids = Vec::new();
    let items = (0..count)
        .map(|index| {
            let mut service = common::healthy_service();
            let id = format!("5c000000-0000-4000-8000-{:012}", index + 1);
            service["id"] = json!(id);
            service["spec"]["name"] = json!(format!("worker-{index}"));
            ids.push(id);
            service
        })
        .collect::<Vec<_>>();
    fixture.api.reply_by("listServices", move |_| {
        FakeResponse::new(
            200,
            json!({
                "items": items, "nextCursor": null, "watchCursor": null
            }),
        )
    });
    ids
}

async fn sign_in(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    fixture.answer_me();
    fixture.answer_projects();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    (window, shell)
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    fixture
        .api
        .requests()
        .iter()
        .filter(|request| request.operation == operation)
        .count()
}

fn logs() -> Route {
    Route::ProjectLogs(LAB.parse().unwrap(), PROJECT.parse().unwrap())
}

fn answer_logs(fixture: &Fixture) {
    fixture.api.reply_by("getServiceLogs", |request| {
        let later = request.path.ends_with("000000000001/logs");
        let text = if later {
            "Message from the first service"
        } else {
            "Earlier message"
        };
        let at = 1_798_500_000_000 + u64::from(later);
        let line = common::log_line(at, "web", "stdout", text);
        let copy = common::log_copy(
            0,
            NODE_ONE,
            "available",
            vec![common::log_run(1, vec![line])],
        );
        FakeResponse::new(200, common::log_page("next", false, vec![copy]))
    });
}

#[gpui_kit::test]
async fn a_trackpad_scrolls_the_project_log_at_a_large_text_size(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    fixture.api.reply_by("getServiceLogs", |_| {
        let lines = (0..100)
            .map(|index| {
                common::log_line(
                    1_798_500_000_000 + index,
                    "web",
                    "stdout",
                    &format!("Message {index:05}"),
                )
            })
            .collect();
        let copy = common::log_copy(0, NODE_ONE, "available", vec![common::log_run(1, lines)]);
        FakeResponse::new(200, common::log_page("next", false, vec![copy]))
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(125, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    visit(cx, window, &shell, logs());
    let before = common::first_visible_log_line(cx, window, "project-log-lines").0;
    common::swipe_back_in_logs(cx, window, "project-log-lines");
    let after = common::first_visible_log_line(cx, window, "project-log-lines").0;
    assert!(
        after < before,
        "A swipe should reveal earlier lines: {before} -> {after}"
    );
}

#[gpui_kit::test]
async fn project_logs_put_the_service_first_and_merge_by_time(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    let tree = spoken(cx, window);
    let first = tree.find("worker-1  Earlier message").expect(&tree);
    let last = tree
        .find("worker-0  Message from the first service")
        .expect(&tree);
    assert!(first < last, "{tree}");
    common::choose(cx, window, "filter-project-logs", "worker-0");
    let filtered = spoken(cx, window);
    assert!(
        filtered.contains("worker-0  Message from the first service"),
        "{filtered}"
    );
    assert!(!filtered.contains("Earlier message"), "{filtered}");
    visit(cx, window, &shell, Route::Connection);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3));
    settle(cx);
    assert_eq!(count(&fixture, "getServiceLogs"), 2);
}

#[gpui_kit::test]
async fn more_than_eight_services_requires_a_choice_before_reading(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let ids = listed(&fixture, 9);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    assert_eq!(count(&fixture, "getServiceLogs"), 0);
    click_within(cx, window, "choose-project-log-services", "toggle");
    click(cx, window, format!("read-logs-{}", ids[0]));
    let tree = spoken(cx, window);
    assert!(tree.contains("Showing logs for worker-0"), "{tree}");
    assert_eq!(count(&fixture, "getServiceLogs"), 1);
}

#[gpui_kit::test]
async fn refused_project_logs_say_who_can_read_them(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    fixture.api.reply_by("getServiceLogs", |_| {
        FakeResponse::problem(403, "forbidden")
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    let tree = spoken(cx, window);
    assert!(
        tree.contains("worker-0  Only project admins can read these logs."),
        "{tree}"
    );
}

#[gpui_kit::test]
async fn project_charts_show_a_row_for_each_service_and_keep_refusals_local(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    fixture.api.reply_by("getServiceMetrics", |request| {
        if request.path.contains("000000000001/metrics") {
            FakeResponse::problem(403, "forbidden")
        } else {
            let metrics: Value = common::healthy_use();
            FakeResponse::new(200, metrics)
        }
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(
        cx,
        window,
        &shell,
        Route::ProjectCharts(LAB.parse().unwrap(), PROJECT.parse().unwrap()),
    );
    let tree = spoken(cx, window);
    for label in [
        "worker-0",
        "worker-1",
        "An hour ago",
        "Processor",
        "Memory",
        "Network received",
        "Network sent",
        "Try again",
    ] {
        assert!(tree.contains(label), "Missing {label}: {tree}");
    }
    assert_eq!(count(&fixture, "getServiceMetrics"), 2);
}
