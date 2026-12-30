//! Project-wide charts and logs through the narrow bar.

mod common;

use canaveral_console::{api::live, model::route::Route, shell::Shell};
use canaveral_sdk::testing::FakeResponse;
use common::{
    click, click_within, open, press, settle, spoken, visit, Fixture, LAB, NODE_ONE, NODE_TWO,
    PROJECT,
};
use gpui_kit::{
    px, size, test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
    VisualTestContext,
};
use serde_json::{json, Value};

fn listed(fixture: &Fixture, count: usize) -> Vec<String> {
    fixture.answer_quiet_health();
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
    let ids = listed(&fixture, 2);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    let tree = spoken(cx, window);
    let first = tree.find("worker-1  Earlier message").expect(&tree);
    let last = tree
        .find("worker-0  Message from the first service")
        .expect(&tree);
    assert!(first < last, "{tree}");
    let controls = common::walk::Tree::read(cx, window);
    let trigger = common::walk::buttons(&controls)
        .into_iter()
        .find(|button| button.element.contains("log-service-choices"))
        .expect("a service chooser button");
    assert!(common::walk::go_to(cx, window, &trigger));
    press(cx, window, &["enter"]);
    let problems = common::walk::problems(cx, window);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    press(cx, window, &["escape"]);
    let tree = common::walk::Tree::read(cx, window);
    assert!(tree.dialog().is_none());
    assert_eq!(tree.focused().map(|node| &node.name), Some(&trigger.name));
    press(cx, window, &["enter"]);
    click(cx, window, format!("read-logs-{}", ids[1]));
    press(cx, window, &["escape"]);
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
    let ids = listed(&fixture, 24);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    visit(cx, window, &shell, logs());
    assert_eq!(count(&fixture, "getServiceLogs"), 0);
    let tree = common::walk::Tree::read(cx, window);
    let trigger = common::walk::buttons(&tree)
        .into_iter()
        .find(|button| button.element.contains("log-service-choices"))
        .expect("a service chooser button");
    assert!(common::walk::go_to(cx, window, &trigger));
    press(cx, window, &["enter"]);
    let popup = common::walk::Tree::read(cx, window);
    assert!(popup.menu().is_none());
    assert_eq!(
        popup.dialog().map(|dialog| dialog.name.as_str()),
        Some("Choose services")
    );
    click_within(cx, window, "checklist-contents", "search");
    press(cx, window, &["tab"; 15]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let focused = ids
            .iter()
            .map(|id| window.find(gpui_kit::ElementId::Name(format!("read-logs-{id}").into())))
            .find(|control| control.focused() == Some(true))
            .expect("focus stays in the choice menu");
        assert!(focused.visible(), "the scroller reveals keyboard focus");
    })
    .unwrap();
    for (number, id) in ids.iter().enumerate().take(8) {
        find_service(cx, window, &format!("worker-{number}"));
        click(cx, window, format!("read-logs-{id}"));
    }
    assert_eq!(count(&fixture, "getServiceLogs"), 8);
    find_service(cx, window, "worker-23");
    cx.update_window(window, |_, window, _| {
        let control = window.find(gpui_kit::ElementId::Name(
            format!("read-logs-{}", ids[23]).into(),
        ));
        assert!(control.visible());
        assert_eq!(control.disabled(), Some(true));
    })
    .unwrap();
    click(cx, window, format!("read-logs-{}", ids[23]));
    press(cx, window, &["escape", "escape"]);
    let tree = common::walk::Tree::read(cx, window);
    assert!(tree.dialog().is_none());
    assert!(tree
        .focused()
        .is_some_and(|node| node.element.contains("log-service-choices")));
    assert_eq!(count(&fixture, "getServiceLogs"), 8);
    cx.update_window(window, |_, window, _| {
        assert!(window.find("project-log-lines").bounds().size.height >= px(100.));
    })
    .unwrap();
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

fn find_service(cx: &mut TestAppContext, window: AnyWindowHandle, query: &str) {
    click_within(cx, window, "checklist-contents", "search");
    press(cx, window, &["secondary-a"]);
    cx.update_window(window, |_, window, cx| window.input(query, cx))
        .unwrap();
    settle(cx);
}

#[gpui_kit::test]
async fn searching_the_project_log_hides_nonmatches_and_keeps_trailing_space_out_of_highlights(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    click(cx, window, "search");
    cx.update_window(window, |_, window, cx| window.input("Earlier ", cx))
        .unwrap();
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("worker-1  Earlier message"), "{tree}");
    assert!(!tree.contains("Message from the first service"), "{tree}");
}

#[gpui_kit::test]
async fn incomplete_project_logs_explain_the_gap_restart_and_unreachable_machine(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    let at = 1_798_500_000_000;
    let mut copy = common::log_copy(
        0,
        NODE_ONE,
        "available",
        vec![
            common::log_run(1, vec![common::log_line(at, "web", "stdout", "First")]),
            common::log_run(2, vec![common::log_line(at + 1, "web", "stdout", "Again")]),
        ],
    );
    copy["dropped"] = json!(true);
    let missing = common::log_copy(1, NODE_TWO, "host_unreachable", vec![]);
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::log_page("next", false, vec![copy, missing])),
    );
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    let tree = spoken(cx, window);
    assert!(
        tree.contains("worker-0  Copy 1: The machine keeps only the latest lines"),
        "{tree}"
    );
    assert!(tree.contains("worker-0  Copy 1 started again"), "{tree}");
    assert!(
        tree.contains("worker-0  Copy 2: Its machine does not answer"),
        "{tree}"
    );
}

fn charts() -> Route {
    Route::ProjectCharts(LAB.parse().unwrap(), PROJECT.parse().unwrap())
}

fn fail_services(fixture: &Fixture, cx: &mut TestAppContext) {
    fixture
        .api
        .reply("listServices", FakeResponse::problem(503, "unavailable"));
    cx.update(|cx| {
        live::service_resources(LAB.parse().unwrap(), PROJECT.parse().unwrap(), cx)
            .update(cx, |services, cx| services.reload(cx));
    });
    settle(cx);
}

#[gpui_kit::test]
async fn a_failed_services_refresh_keeps_project_logs_and_charts(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    answer_logs(&fixture);
    fixture.api.reply_by("getServiceMetrics", |_| {
        FakeResponse::new(200, common::healthy_use())
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    fail_services(&fixture, cx);
    let log = spoken(cx, window);
    assert!(log.contains("Try again"), "{log}");
    assert!(log.contains("Message from the first service"), "{log}");
    assert_eq!(count(&fixture, "getServiceLogs"), 1);
    click(cx, window, "reload");
    visit(cx, window, &shell, charts());
    fail_services(&fixture, cx);
    let chart = spoken(cx, window);
    assert!(chart.contains("Try again"), "{chart}");
    assert!(chart.contains("Processor"), "{chart}");
}

#[gpui_kit::test]
async fn the_worst_project_chart_is_first_and_only_visible_rows_are_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_quiet_health();
    fixture.api.reply_by("listServices", |_| {
        let mut items: Vec<_> = (0..24)
            .map(|index| {
                let mut item = common::healthy_service();
                item["id"] = json!(format!("5c000000-0000-4000-8000-{:012}", index + 1));
                item["spec"]["name"] = json!(format!("worker-{index:02}"));
                item
            })
            .collect();
        let mut worst = common::api_service();
        worst["id"] = items[23]["id"].clone();
        worst["spec"]["name"] = json!("worker-23");
        items[23] = worst;
        FakeResponse::new(
            200,
            json!({ "items": items, "nextCursor": null, "watchCursor": null }),
        )
    });
    fixture.api.reply_by("getServiceMetrics", |_| {
        FakeResponse::new(200, common::healthy_use())
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1058.), px(690.)));
    visit(cx, window, &shell, charts());
    let tree = spoken(cx, window);
    assert!(
        tree.find("worker-23").unwrap() < tree.find("worker-00").unwrap(),
        "{tree}"
    );
    let reads = count(&fixture, "getServiceMetrics");
    assert!(
        (1..24).contains(&reads),
        "{reads} metric reads for a short window"
    );
    common::scroll_to_end(cx, window);
    settle(cx);
    assert!(
        count(&fixture, "getServiceMetrics") > reads,
        "scrolling brings more charts into view"
    );
}

#[gpui_kit::test]
async fn paused_project_logs_count_new_lines_until_following_resumes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    let at = 1_798_500_000_000;
    for (number, cursor) in [(0, "first"), (1, "second")] {
        let copy = common::log_copy(
            0,
            NODE_ONE,
            "available",
            vec![common::log_run(
                1,
                vec![common::log_line(
                    at + number,
                    "web",
                    "stdout",
                    &format!("Message {number}"),
                )],
            )],
        );
        fixture.api.reply(
            "getServiceLogs",
            FakeResponse::new(200, common::log_page(cursor, false, vec![copy])),
        );
    }
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    click(cx, window, "follow-logs");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(3));
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("New lines (1)"), "{tree}");
    click(cx, window, "follow-logs");
    let tree = spoken(cx, window);
    assert!(!tree.contains("New lines (1)"), "{tree}");
    assert!(tree.contains("Message 1"), "{tree}");
}
