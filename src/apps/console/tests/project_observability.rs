//! Project-wide charts and logs through the narrow bar.

mod common;

use canaveral_console::{api::live, model::route::Route, shell::Shell};
use canaveral_sdk::testing::FakeResponse;
use common::{
    Fixture, LAB, NODE_ONE, NODE_TWO, PROJECT, click, click_within, open, press, settle, spoken,
    visit,
};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use serde_json::{Value, json};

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
async fn project_logs_update_the_service_name_after_a_report(cx: &mut TestAppContext) {
    view_updates_after_a_report(logs(), cx).await;
}

#[gpui_kit::test]
async fn project_charts_update_the_service_name_after_a_report(cx: &mut TestAppContext) {
    let route = Route::ProjectCharts(LAB.parse().unwrap(), PROJECT.parse().unwrap());
    view_updates_after_a_report(route, cx).await;
}

async fn view_updates_after_a_report(route: Route, cx: &mut TestAppContext) {
    use std::{thread, time::Duration};

    let fixture = Fixture::signed_in();
    let ids = listed(&fixture, 1);
    answer_logs(&fixture);
    fixture.api.reply_by("getServiceMetrics", |_| {
        FakeResponse::new(200, common::healthy_use())
    });
    let stream = fixture.api.accept("watchResources");
    stream.send(json!({ "version": 1, "type": "checkpoint", "cursor": "start" }));
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, route);
    assert!(spoken(cx, window).contains("worker-0"));

    let mut renamed = common::healthy_service();
    let charts = matches!(route, Route::ProjectCharts(..));
    let metrics_before = count(&fixture, "getServiceMetrics");
    if charts {
        renamed["generation"] = json!(renamed["generation"].as_u64().unwrap() + 1);
    }
    let version = renamed["version"].as_u64().unwrap() + 1;
    renamed["id"] = json!(ids[0]);
    renamed["version"] = json!(version);
    renamed["spec"]["name"] = json!("renamed-by-a-report");
    fixture.api.reply_by("listServices", move |_| {
        FakeResponse::new(200, json!({ "items": [renamed.clone()] }))
    });
    stream.send(json!({
        "version": 1, "type": "upsert", "cursor": "renamed",
        "resourceVersion": version, "resource": {},
        "subject": { "kind": "service", "id": ids[0], "organisationId": LAB, "projectId": PROJECT },
    }));
    for _ in 0..60 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if spoken(cx, window).contains("renamed-by-a-report")
            && (!charts || count(&fixture, "getServiceMetrics") > metrics_before)
        {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("{route:?} did not show the renamed service after its report");
}

fn many_lines(fixture: &Fixture, lines: usize, unreachable: bool) {
    fixture.api.reply_by("getServiceLogs", move |_| {
        let output = (0..lines)
            .map(|index| {
                common::log_line(
                    1_798_500_000_000 + index as u64,
                    "web",
                    "stdout",
                    &format!("Entry {index:03}"),
                )
            })
            .collect();
        let mut copies = vec![common::log_copy(
            0,
            NODE_ONE,
            "available",
            vec![common::log_run(1, output)],
        )];
        if unreachable {
            copies.push(common::log_copy(1, NODE_TWO, "host_unreachable", vec![]));
        }
        FakeResponse::new(200, common::log_page("next", false, copies))
    });
}

#[gpui_kit::test]
async fn a_short_project_log_can_receive_wheel_and_trackpad_input(cx: &mut TestAppContext) {
    use gpui_kit::{InputEvent as _, ScrollDelta, ScrollEvent, point};

    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    many_lines(&fixture, 5, false);
    let (window, shell) = sign_in(cx, &fixture).await;
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1058.), px(690.)));
    visit(cx, window, &shell, logs());
    for delta in [1., -1.] {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let event = ScrollEvent {
                position: window.find("project-log-lines").bounds().center(),
                delta: ScrollDelta::Lines(point(0., delta)),
                ..ScrollEvent::default()
            };
            window.dispatch_event(event.to_platform_input(), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    common::swipe_back_in_logs(cx, window, "project-log-lines");
    assert!(spoken(cx, window).contains("Entry 004"));
}

#[gpui_kit::test]
async fn an_unreachable_machine_is_visible_above_a_long_project_log(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    many_lines(&fixture, 100, true);
    let (window, shell) = sign_in(cx, &fixture).await;
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1058.), px(690.)));
    visit(cx, window, &shell, logs());
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let list = window.find("project-log-lines").bounds();
        for service in ["worker-0", "worker-1"] {
            let note = format!("{service}  Copy 2: Its machine does not answer");
            let shown = window.elements().into_iter().any(|item| {
                item.label().is_some_and(|label| label.starts_with(&note))
                    && item.visible()
                    && item.bounds().bottom() <= list.top()
            });
            assert!(shown, "the failure above the log is missing: {note}");
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_project_log_chooser_button_toggles_the_same_popup(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 2);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    for open in [true, false, true] {
        click(cx, window, "log-service-choices");
        let tree = common::walk::Tree::read(cx, window);
        assert_eq!(tree.dialog().is_some(), open);
    }
    press(cx, window, &["escape"]);
    let tree = common::walk::Tree::read(cx, window);
    let trigger = common::walk::buttons(&tree)
        .into_iter()
        .find(|button| button.element.contains("log-service-choices"))
        .unwrap();
    assert!(common::walk::go_to(cx, window, &trigger));
    press(cx, window, &["enter"]);
    assert!(common::walk::Tree::read(cx, window).dialog().is_some());
    // The trigger is outside the tab loop. Escape restores its focus.
    press(cx, window, &["escape"]);
    let tree = common::walk::Tree::read(cx, window);
    assert!(tree.dialog().is_none());
    assert_eq!(tree.focused().map(|node| &node.name), Some(&trigger.name));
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
async fn project_log_time_and_service_wrap_above_the_output(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());

    for (width, height, text_size) in [(1058., 690., 100), (720., 480., 200)] {
        cx.update(|cx| canaveral_console::kit::text_size::set(text_size, cx));
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let time = window.find("log-time").bounds();
            let service = window.find("log-service").bounds();
            let output = window.find("log-text").bounds();
            assert_eq!(time.top(), service.top());
            if text_size == 200 {
                assert!(output.top() >= service.bottom());
                assert_eq!(time.left(), output.left());
            } else {
                assert_eq!(time.top(), output.top());
                assert!(output.left() >= service.right());
            }
        })
        .unwrap();
    }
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
    assert!(
        tree.focused()
            .is_some_and(|node| node.element.contains("log-service-choices"))
    );
    assert_eq!(count(&fixture, "getServiceLogs"), 8);
    cx.update_window(window, |_, window, _| {
        assert!(window.find("project-log-lines").bounds().size.height >= px(100.));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_ninth_service_keeps_the_eight_logs_already_open(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 8);
    answer_logs(&fixture);
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, logs());
    assert_eq!(count(&fixture, "getServiceLogs"), 8);
    let all = listed(&fixture, 9);
    cx.update(|cx| {
        live::service_resources(LAB.parse().unwrap(), PROJECT.parse().unwrap(), cx)
            .update(cx, |services, cx| services.reload(cx));
    });
    settle(cx);
    assert_eq!(count(&fixture, "getServiceLogs"), 8);
    assert!(spoken(cx, window).contains("worker-0  Message from the first service"));
    click(cx, window, "log-service-choices");
    find_service(cx, window, "worker-8");
    let offered = common::walk::Tree::read(cx, window);
    let ninth = offered
        .nodes
        .iter()
        .find(|node| node.element.contains(&all[8]))
        .unwrap();
    assert!(ninth.name.contains("worker-8"), "{ninth:?}");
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
    press(cx, window, &["secondary-a"]);
    cx.update_window(window, |_, window, cx| window.input("No such line", cx))
        .unwrap();
    settle(cx);
    let tree = spoken(cx, window);
    assert!(
        tree.contains("No log lines match “No such line”."),
        "{tree}"
    );
    press(cx, window, &["tab"]);
    assert!(
        cx.update_window(window, |_, window, _| {
            window.find("clear-log-search").focused() == Some(true)
        })
        .unwrap()
    );
    press(cx, window, &["enter"]);
    let tree = spoken(cx, window);
    assert!(tree.contains("Message from the first service"), "{tree}");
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
    click(cx, window, "search");
    cx.update_window(window, |_, window, cx| window.input("not printed", cx))
        .unwrap();
    settle(cx);
    let filtered = spoken(cx, window);
    assert!(!filtered.contains("started again"), "{filtered}");
    assert!(
        !filtered.contains("keeps only the latest lines"),
        "{filtered}"
    );
    assert!(filtered.contains("not printed"), "{filtered}");
}

#[gpui_kit::test]
async fn project_log_gap_notices_wrap_in_the_smallest_window(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    let mut copy = common::log_copy(
        0,
        NODE_ONE,
        "available",
        vec![common::log_run(
            1,
            vec![common::log_line(
                1_798_500_000_000,
                "web",
                "stdout",
                "First",
            )],
        )],
    );
    copy["dropped"] = json!(true);
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::log_page("next", false, vec![copy])),
    );
    let (window, shell) = sign_in(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    visit(cx, window, &shell, logs());
    common::assert_log_notice_fits(
        cx,
        window,
        "project-log-lines",
        "worker-0  Copy 1: The machine keeps only the latest lines",
    );
}

async fn project_log_keeps_room_for_output(cx: &mut TestAppContext, silent: u64) {
    use gpui_kit::Role;
    use std::collections::BTreeSet;

    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    let at = 1_798_500_000_000;
    let earlier = if silent > 3 { 30 } else { 0 };
    let mut lines = (0..earlier)
        .map(|index| common::log_line(at + index, "web", "stdout", "Earlier output"))
        .collect::<Vec<_>>();
    lines.push(common::log_line(
        at + earlier,
        "web",
        "stdout",
        "A whole line in the project log",
    ));
    let mut copies = vec![common::log_copy(
        0,
        NODE_ONE,
        "available",
        vec![common::log_run(1, lines)],
    )];
    for copy in 1..=silent {
        let id = format!("cc000000-0000-4000-8000-{copy:012}");
        copies.push(common::log_copy(copy, &id, "host_unreachable", vec![]));
    }
    fixture.api.reply_by("getServiceLogs", move |_| {
        FakeResponse::new(200, common::log_page("short", false, copies.clone()))
    });
    let (window, shell) = sign_in(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    visit(cx, window, &shell, logs());
    cx.update_window(window, |_, window, cx| {
        for _ in 0..60 {
            window.render_frame(cx);
            if window.find("project-log-lines").focused() == Some(true) {
                return;
            }
            window.press("tab", cx);
        }
        panic!("the log must be in the Tab order");
    })
    .unwrap();
    press(cx, window, &["end"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.find("project-log-lines").bounds();
        let line = window
            .find_all_by_role(Role::ListItem)
            .into_iter()
            .find(|row| {
                row.label()
                    .is_some_and(|label| label.contains("A whole line in the project log"))
            })
            .expect("a log row is visible at the end");
        assert!(line.visible());
        if silent > 3 {
            let latest = window.find("latest-project-log-notice");
            assert!(latest.visible());
            assert!(latest.bounds().top() >= viewport.bottom());
            assert!(latest.label().is_some_and(|note| note.contains("Copy 6")));
        }
        assert!(viewport.size.height > px(0.));
        let id = line.path().last().expect("a log row has an id").clone();
        let row = window.within(id);
        assert!(
            row.find("log-service").bounds().bottom() <= row.find("log-text").bounds().top(),
            "the message uses the full width in a short log"
        );
        assert!(
            viewport.top() <= line.bounds().top() && line.bounds().bottom() <= viewport.bottom(),
            "{viewport:?} {:?}",
            line.bounds()
        );
    })
    .unwrap();
    if silent > 1 {
        let tree = spoken(cx, window);
        assert!(
            tree.contains(&format!(
                "{silent} machines send no lines for worker-0 copy 2"
            )),
            "{tree}"
        );
    }
    press(cx, window, &["home"]);
    let mut read = BTreeSet::new();
    for _ in 0..=silent * 4 {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let viewport = window.find("project-log-lines").bounds();
            for row in window.find_all_by_role(Role::ListItem) {
                let Some(label) = row.label() else { continue };
                if label.contains("Its machine does not answer")
                    && viewport.contains(&row.bounds().center())
                {
                    read.insert(label.to_owned());
                }
            }
        })
        .unwrap();
        if read.len() == silent as usize {
            break;
        }
        press(cx, window, &["down"]);
    }
    assert_eq!(read.len(), silent as usize, "read {read:?}");
}

#[gpui_kit::test]
async fn a_short_project_log_keeps_one_notice_and_a_whole_line_reachable(cx: &mut TestAppContext) {
    project_log_keeps_room_for_output(cx, 1).await;
}

#[gpui_kit::test]
async fn a_short_project_log_keeps_five_notices_and_a_whole_line_reachable(
    cx: &mut TestAppContext,
) {
    project_log_keeps_room_for_output(cx, 5).await;
}

fn charts() -> Route {
    Route::ProjectCharts(LAB.parse().unwrap(), PROJECT.parse().unwrap())
}

#[gpui_kit::test]
async fn unread_failed_and_refused_charts_do_not_describe_measurements(cx: &mut TestAppContext) {
    use canaveral_console::model::{errors, text::projects as words};
    use canaveral_sdk::ErrorCode;

    let fixture = Fixture::signed_in();
    let ids = listed(&fixture, 1);
    let reading = fixture.api.reply_later("getServiceMetrics");
    let (window, shell) = sign_in(cx, &fixture).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1000.), px(720.)));
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(charts(), window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..200 {
        cx.run_until_parked();
        if count(&fixture, "getServiceMetrics") > 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(count(&fixture, "getServiceMetrics"), 1);
    let check = |cx: &mut TestAppContext, expected: &str| {
        let tree = spoken(cx, window);
        assert!(
            tree.contains("worker-0") && tree.contains(expected),
            "{tree}"
        );
        for fake in [
            "Processor",
            "Memory",
            "Network received",
            "Network sent",
            "An hour ago",
        ] {
            assert!(!tree.contains(fake), "{fake}: {tree}");
        }
    };
    let id = format!("charts-{}", ids[0]);
    let height = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window
                .find(gpui_kit::ElementId::Name(id.clone().into()))
                .bounds()
                .size
                .height
        })
        .unwrap()
    };
    check(cx, words::USE_LOADING);
    let reserved = height(cx);
    assert!(reserved > px(150.));
    reading.send(FakeResponse::problem(503, "unavailable"));
    settle(cx);
    check(cx, "Try again");
    assert_eq!(height(cx), reserved);
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::problem(403, "permission_denied"),
    );
    common::click_far(cx, window, "reload");
    settle(cx);
    check(cx, errors::code(&ErrorCode::PermissionDenied).what.as_ref());
    assert_eq!(height(cx), reserved);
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
async fn the_retry_and_age_of_retained_metrics_are_above_the_charts(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    listed(&fixture, 1);
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::healthy_use()),
    );
    let (window, shell) = sign_in(cx, &fixture).await;
    visit(cx, window, &shell, charts());

    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::problem(503, "unavailable"),
    );
    cx.executor().advance_clock(std::time::Duration::from_secs(
        canaveral_console::model::usage::STEP.into(),
    ));
    settle(cx);

    assert_eq!(count(&fixture, "getServiceMetrics"), 2);

    let tree = spoken(cx, window);
    assert!(tree.contains("These numbers are not of now."), "{tree}");
    assert!(tree.contains("Processor"), "{tree}");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let age = window.find("last-measurements").bounds();
        let retry = window.find("reload").bounds();
        let chart = window.within("processor").find("axis-now").bounds();
        assert!(age.bottom() < chart.top(), "{age:?}, {chart:?}");
        assert!(retry.bottom() < chart.top(), "{retry:?}, {chart:?}");
    })
    .unwrap();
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
        worst["observed"][1]["exits"] = json!(1);
        worst["id"] = items[23]["id"].clone();
        worst["spec"]["name"] = json!("worker-23");
        items[23] = worst;
        let mut warning = common::api_service();
        warning["id"] = items[0]["id"].clone();
        warning["spec"]["name"] = json!("worker-00");
        items[0] = warning;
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
    assert!(
        tree.contains("worker-23, http 8080, 1 of 4 healthy. Keeps stopping"),
        "{tree}"
    );
    assert!(
        tree.contains("worker-00, http 8080, 1 of 4 healthy. No machine has enough room left"),
        "{tree}"
    );
    let reads = count(&fixture, "getServiceMetrics");
    assert!(
        (1..24).contains(&reads),
        "{reads} metric reads for a short window"
    );
    let last_rows = [22, 23].map(|index| format!("charts-5c000000-0000-4000-8000-{index:012}"));
    let heights = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            last_rows.each_ref().map(|id| {
                window
                    .find(gpui_kit::ElementId::Name(id.clone().into()))
                    .bounds()
                    .size
                    .height
            })
        })
        .unwrap();
    common::scroll_to_end(cx, window);
    settle(cx);
    assert!(
        count(&fixture, "getServiceMetrics") > reads,
        "scrolling brings more charts into view"
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for (id, before) in last_rows.iter().zip(heights) {
            let row = window.find(gpui_kit::ElementId::Name(id.clone().into()));
            assert!(row.visible(), "{id} stays visible after it is read");
            assert_eq!(row.bounds().size.height, before, "{id} keeps its height");
            assert!(
                row.bounds().bottom() <= window.viewport_size().height,
                "{id} stays in the viewport"
            );
        }
    })
    .unwrap();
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
