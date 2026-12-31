use super::*;

fn versions(service: &Value) -> Value {
    let old = |generation, tag, missing: Value| {
        let mut spec = service["spec"].clone();
        let container = &mut spec["workload"]["config"]["containers"][0];
        container["image"] = json!({
            "registry": "docker.io", "repository": "example/web", "tag": tag,
            "digest": format!("sha256:{}", "a".repeat(64)),
        });
        container["volumes"] = json!([]);
        json!({
            "generation": generation, "missingVolumes": missing, "spec": spec, "wasReady": true,
        })
    };
    json!({
        "generation": service["generation"], "wasReady": true, "changedAt": 1_798_403_412,
        "changedBy": { "kind": "person", "accountId": common::ADA, "displayName": "Ada Example" },
        "versions": [old(1, "1.0", json!([common::UPLOADS])), old(2, "2.0", json!([]))]
    })
}

fn earlier(cx: &mut TestAppContext, window: AnyWindowHandle, generation: usize) {
    common::click_far(cx, window, ElementId::named_usize("roll-back", generation));
}

#[gpui_kit::test]
async fn a_rollback_uses_the_kept_generation_and_preserves_run_state(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let history = versions(&service);
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, history.clone()),
    );
    let (window, _) = beside(cx, &fixture, service.clone()).await;
    let tree = said(cx, window);
    expect(
        &tree,
        &["Active", "Ada Example", words::ROLLBACK_VOLUME_GONE],
    );
    assert!(tree.find("example/web:2.0") < tree.find("example/web:1.0"));
    assert!(
        !tree.contains("Time not known") && !tree.contains("Person not known"),
        "{tree}"
    );
    earlier(cx, window, 1);
    assert!(!dialog_open(cx, window));
    earlier(cx, window, 2);
    assert!(dialog_open(cx, window));
    expect(
        &said(cx, window),
        &[words::ROLLBACK_INTRO, words::ROLLBACK_KEPT],
    );
    assert!(sent(&fixture, "rollBackService").is_empty());

    let mut changed = service.clone();
    changed["generation"] = json!(4);
    changed["version"] = json!(7);
    changed["spec"] = history["versions"][1]["spec"].clone();
    changed["observed"] = json!([]);
    for (operation, result) in [
        ("rollBackService", changed.clone()),
        ("getService", changed.clone()),
        ("listServices", listed(&changed)),
        (
            "listServiceVersions",
            json!({ "generation": 4, "versions": [], "wasReady": false }),
        ),
    ] {
        fixture.api.reply(operation, FakeResponse::new(200, result));
    }
    for _ in 0..4 {
        fixture.api.reply(
            "getServiceMetrics",
            FakeResponse::new(200, common::no_use()),
        );
    }
    click(cx, window, "submit");
    let requests = sent(&fixture, "rollBackService");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].expected_version, Some(6));
    assert_eq!(requests[0].body, json!({ "generation": 2 }));
    assert!(!dialog_open(cx, window));
    read_again(cx, &fixture, changed);
    expect(&said(cx, window), &["Version 4", "example/web:2.0"]);
}

#[gpui_kit::test]
async fn rollback_refusals_are_explained_in_the_confirmation(cx: &mut TestAppContext) {
    for (status, code, words) in [
        (409, "service_version_not_kept", "no longer kept"),
        (409, "service_version_volume_missing", "no longer exists"),
        (412, "version_conflict", "changed just before this arrived"),
        (
            409,
            "permanent_management_conflict",
            "Who manages this service is not settled",
        ),
        (
            409,
            "permanent_busy",
            "Earlier work on this resource has not finished",
        ),
        (403, "forbidden", "Only admins"),
    ] {
        let fixture = Fixture::signed_in();
        let service = common::healthy_service();
        fixture.api.reply(
            "listServiceVersions",
            FakeResponse::new(200, versions(&service)),
        );
        let (window, _) = beside(cx, &fixture, service.clone()).await;
        earlier(cx, window, 2);
        fixture
            .api
            .reply("rollBackService", FakeResponse::problem(status, code));
        for _ in 0..3 {
            fixture.answer_empty_history();
            fixture.api.reply(
                "listServices",
                FakeResponse::new(200, common::service_resources()),
            );
        }
        if status == 412 {
            fixture
                .api
                .reply("getService", FakeResponse::new(200, service.clone()));
        }
        fixture
            .api
            .reply("getService", FakeResponse::new(200, service));
        click(cx, window, "submit");
        assert!(dialog_open(cx, window), "{code}");
        expect(&said(cx, window), &[words]);
    }
}

#[gpui_kit::test]
async fn trouble_is_open_in_the_active_deployment_after_addresses(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::broken_service_output()).await;
    let tree = said(cx, window);
    let at = |what: &str| {
        tree.find(what)
            .unwrap_or_else(|| panic!("missing {what}: {tree}"))
    };
    assert!(at(words::ADDRESSES) < at(words::VIEW_LOGS), "{tree}");
    assert!(at(words::VIEW_LOGS) < at(words::PLACED), "{tree}");
    assert!(at(words::PLACED) < at("connection refused"), "{tree}");
    assert_eq!(tree.matches(words::VIEW_LOGS).count(), 1, "{tree}");
    assert!(tree.contains("Keeps stopping"), "{tree}");
    assert!(!tree.contains("Copy 1: broken"), "{tree}");
    assert!(!tree.contains(words::HEALTH_PASSED), "{tree}");
}

#[gpui_kit::test]
async fn the_keyboard_can_reach_all_tabs_at_twice_the_text_size(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let (window, _) = beside(cx, &fixture, common::healthy_service()).await;
    cx.update(|cx| canaveral_console::kit::text_size::set(200, cx));
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(480.)));
    let tree = common::walk::Tree::read(cx, window);
    let first = tree
        .nodes
        .iter()
        .find(|node| node.role == "Tab" && node.name == "Deployments")
        .unwrap();
    assert!(common::walk::go_to(cx, window, first));
    let selected = |cx: &mut TestAppContext, expected| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let visible = window.find(expected);
            assert!(visible.visible());
            assert_eq!(visible.selected(), Some(true));
            assert_eq!(visible.focused(), Some(true), "{expected}");
        })
        .unwrap();
    };

    selected(cx, "Deployments");
    press(cx, window, &["end", "enter"]);
    selected(cx, "Settings");
    press(cx, window, &["tab"]);
    assert_eq!(common::walk::hidden_focus(cx, window), None);
    press(cx, window, &["shift-tab", "left", "left", "enter"]);
    selected(cx, "Metrics");
    fixture.answer_databases();
    press(cx, window, &["home", "right", "enter"]);
    selected(cx, "Variables");
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::sample_logs()),
    );
    press(cx, window, &["right", "right", "enter"]);
    selected(cx, "Logs");
}

#[gpui_kit::test]
async fn a_lost_rollback_answer_reuses_the_same_operation(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    let (window, _) = beside(cx, &fixture, service.clone()).await;
    earlier(cx, window, 2);

    // The SDK tries the same operation once before handing it back to the dialog.
    fixture.api.disconnect("rollBackService");
    fixture.api.disconnect("rollBackService");
    click(cx, window, "submit");
    assert!(dialog_open(cx, window));
    assert_eq!(sent(&fixture, "rollBackService").len(), 2);
    expect(&said(cx, window), &[TRY_AGAIN]);
    fixture
        .api
        .reply("rollBackService", FakeResponse::new(200, service));
    fixture.api.reply(
        "listServices",
        FakeResponse::new(200, common::service_resources()),
    );
    click(cx, window, "retry");
    assert!(!dialog_open(cx, window));
    let requests = sent(&fixture, "rollBackService");
    assert_eq!(requests.len(), 3);
    assert!(requests[0].operation_id.is_some());
    for retry in &requests[1..] {
        assert_eq!(requests[0].operation_id, retry.operation_id);
        assert_eq!(requests[0].expected_version, retry.expected_version);
        assert_eq!(requests[0].body, retry.body);
    }
}

#[gpui_kit::test]
async fn a_new_generation_stops_an_open_rollback(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = common::healthy_service();
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    let (window, _) = beside(cx, &fixture, service.clone()).await;
    earlier(cx, window, 2);
    for _ in 0..4 {
        fixture.api.reply(
            "getServiceMetrics",
            FakeResponse::new(200, common::no_use()),
        );
    }
    service["generation"] = json!(4);
    service["version"] = json!(7);
    read_again(cx, &fixture, service.clone());
    read_again(cx, &fixture, service);
    fixture.api.reply(
        "rollBackService",
        FakeResponse::problem(412, "version_conflict"),
    );
    click(cx, window, "submit");
    expect(&said(cx, window), &[&errors::REOPEN_CHANGED.what]);
    assert!(sent(&fixture, "rollBackService").is_empty());
}

#[gpui_kit::test]
async fn a_volume_from_an_older_version_requires_one_copy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    assert!(
        service["spec"]["workload"]["config"]["replicas"]
            .as_u64()
            .unwrap()
            > 1
    );
    let mut history = versions(&service);
    history["versions"][1]["spec"]["workload"]["config"]["containers"][0]["volumes"] =
        json!([{ "id": common::UPLOADS, "destination": "/data" }]);
    fixture
        .api
        .reply("listServiceVersions", FakeResponse::new(200, history));
    let (window, _) = beside(cx, &fixture, service).await;
    expect(&said(cx, window), &[words::ROLLBACK_ONE_COPY]);
    earlier(cx, window, 2);
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn restored_ports_and_restart_are_explained_for_one_copy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::single_service(json!([]));
    let mut history = versions(&service);
    history["versions"][1]["wasReady"] = json!(false);
    history["versions"][1]["spec"]["workload"]["config"]["containers"][0]["ports"] =
        json!([{ "name": "back", "port": 8765, "clients": false }]);
    fixture
        .api
        .reply("listServiceVersions", FakeResponse::new(200, history));
    let (window, _) = beside(cx, &fixture, service).await;
    expect(&said(cx, window), &[words::NEVER_WORKED]);
    earlier(cx, window, 2);
    expect(
        &said(cx, window),
        &[
            words::NEVER_READY,
            "example/web:2.0",
            words::ROLLBACK_PORTS,
            "Ports that come back: back.",
            words::ROLLBACK_RESTARTS,
            words::ROLLBACK_ONE_AWAY,
        ],
    );
}

#[gpui_kit::test]
async fn an_access_refusal_hides_previously_read_history(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::problem(403, "forbidden"),
    );
    let (window, _) = beside(cx, &fixture, service.clone()).await;
    assert!(said(cx, window).contains("example/web:2.0"));
    for _ in 0..4 {
        read_again(cx, &fixture, service.clone());
        spoken(cx, window);
    }
    assert_eq!(sent(&fixture, "listServiceVersions").len(), 2);
    let tree = said(cx, window);
    assert!(tree.contains(words::HISTORY), "{tree}");
    assert!(!tree.contains("example/web:2.0"), "{tree}");
}

#[gpui_kit::test]
async fn variable_text_quotes_values_and_discloses_only_secret_names(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_databases();
    fixture
        .api
        .reply("listSecrets", FakeResponse::new(200, common::secrets(1)));
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    let mut service = common::with_secrets(
        common::healthy_service(),
        &[common::DATABASE_PASSWORD, common::NODE_TWO],
    );
    service["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([{ "name": "CONFIG", "value": " a\n\"b\" " }]);
    let (window, _) = beside(cx, &fixture, service).await;
    click(cx, window, "Variables");
    click(cx, window, "variables-view");
    click(cx, window, "copy-variables");
    let copied = cx.update(|cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(
        copied.lines().any(|line| line == r#"CONFIG=" a\n\"b\" ""#),
        "{copied}"
    );
    assert!(
        copied.contains(&words::secret_text("database-password")),
        "{copied}"
    );
    assert!(copied.contains(words::SECRET_UNREAD), "{copied}");
    assert!(!copied.contains(common::NODE_TWO), "{copied}");
}

#[gpui_kit::test]
async fn losing_the_role_while_the_dialog_is_open_prevents_rollback(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::with_secrets(common::healthy_service(), &[common::DATABASE_PASSWORD]);
    let mut members = common::project_members();
    fixture.api.reply(
        "listProjectMembers",
        FakeResponse::new(200, members.clone()),
    );
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    fixture.answer_me();
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.answer_no_choice();
    fixture.answer_projects();
    fixture.answer_routes();
    for _ in 0..2 {
        fixture
            .api
            .reply("listSecrets", FakeResponse::new(200, common::secrets(1)));
    }
    for (operation, result) in [
        ("getService", service.clone()),
        ("getServiceMetrics", common::no_use()),
        ("listServices", common::service_resources()),
        ("listVolumes", common::volumes()),
    ] {
        fixture.api.reply(operation, FakeResponse::new(200, result));
    }
    common::visit(
        cx,
        window,
        &shell,
        Route::Service(id(LAB), id(PROJECT), id(SERVICE)),
    );
    settings(cx, window, 2);
    click(cx, window, "change");
    click(cx, window, "Deployments");
    earlier(cx, window, 2);
    assert!(dialog_open(cx, window));
    for member in members["items"].as_array_mut().unwrap() {
        member["role"] = json!("member");
    }
    // The panel's access read polls, independently of the dialog.
    fixture.api.reply_by("listProjectMembers", move |_| {
        FakeResponse::new(200, members.clone())
    });
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    fixture
        .api
        .reply_by("listVolumes", |_| FakeResponse::new(200, common::volumes()));
    fixture.answer_me();
    fixture
        .api
        .reply("listSecrets", FakeResponse::new(200, common::secrets(1)));
    read_again(cx, &fixture, service);
    fixture
        .api
        .reply("rollBackService", FakeResponse::problem(403, "forbidden"));
    click(cx, window, "submit");
    assert!(sent(&fixture, "rollBackService").is_empty());
    expect(
        &said(cx, window),
        &[&errors::SERVICE_CHANGE_FOR_ADMINS.what],
    );
    press(cx, window, &["escape"]);
    fixture.answer_databases();
    fixture.answer_databases();
    fixture.api.reply(
        "getServiceMetrics",
        FakeResponse::new(200, common::no_use()),
    );
    fixture.api.reply(
        "getServiceLogs",
        FakeResponse::new(200, common::sample_logs()),
    );
    click(cx, window, "Variables");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let buttons = window
            .within("secrets")
            .find_all_by_role(gpui_kit::Role::Button);
        let changes = buttons
            .iter()
            .filter(|button| {
                button.label().is_some_and(|label| {
                    !label.starts_with("Copy") && !label.starts_with("Actions for")
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(changes.len(), 1);
        assert!(changes.iter().all(|button| button.disabled() == Some(true)));
    })
    .unwrap();
    super::secret_menu(cx, window);
    let menu = common::walk::Tree::read(cx, window);
    for name in ["New value:", "Take away:"] {
        let item = menu
            .nodes
            .iter()
            .find(|node| node.role == "MenuItem" && node.name.starts_with(name))
            .unwrap_or_else(|| panic!("secret menu did not offer {name}"));
        assert!(!item.is_enabled());
        assert!(
            item.name
                .contains(errors::SERVICE_CHANGE_FOR_ADMINS.what.as_ref())
        );
    }
    press(cx, window, &["escape"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("edit-variables").disabled(), Some(true));
    })
    .unwrap();
    assert!(
        common::panel_disabled_reasons(
            cx,
            window,
            &[
                &errors::SERVICE_CHANGE_FOR_ADMINS.what,
                words::ROLLBACK_VOLUME_GONE
            ],
        ) >= 10
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for id in [
            ElementId::from("edit-image"),
            ElementId::named_usize("edit-health", 0),
            ElementId::from("remove"),
            ElementId::from("stop-or-start"),
            ElementId::from("restart"),
            ElementId::from("change-size"),
            ElementId::from("change-container-0"),
            ElementId::from("change-internet"),
            ElementId::from("change"),
            ElementId::from("edit-json"),
            ElementId::from("manage"),
        ] {
            assert_eq!(window.find(id.clone()).disabled(), Some(true), "{id:?}");
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn the_panel_chrome_and_first_address_share_the_content_edges(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    let (window, _) = beside(cx, &fixture, service).await;
    for percent in [100, 200] {
        let factor = f32::from(percent) / 100.;
        cx.update(|cx| canaveral_console::kit::text_size::set(percent, cx));
        VisualTestContext::from_window(window, cx)
            .simulate_resize(size(px(800. * factor), px(720. * factor)));
        settle(cx);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let panel = window.find("service-panel").bounds();
            let kind = window.find("panel-kind").bounds();
            let name = window.find("name").bounds();
            let tab = window.find("Deployments").bounds();
            let tabs = window.find("service-views").bounds();
            let address = window.find(ElementId::named_usize("address", 0)).bounds();
            let card = window.find("active-version").bounds();
            let badge = window
                .within("active-version")
                .find("version-badge")
                .bounds();
            let earlier = window.within(ElementId::named_usize("earlier-version", 2));
            let previous_badge = earlier.find("version-badge").bounds();
            let actions = window
                .within("active-version")
                .find("version-actions")
                .bounds();
            let summary = window.find("address-summary").bounds();
            let close = window.find("close").bounds();
            let spacing = |points| px(points * f32::from(percent) / 100.);
            let near = |a: gpui_kit::Pixels, b: gpui_kit::Pixels| {
                assert!((a - b).abs() <= px(1.), "{percent}%: {a:?} vs {b:?}");
            };
            near(kind.left(), panel.left() + spacing(24.));
            near(name.left(), kind.right() + spacing(12.));
            near(kind.center().y, name.center().y);
            near(kind.center().y, close.center().y);
            for left in [tab.left(), address.left(), card.left()] {
                near(left, kind.left());
            }
            near(address.top(), tabs.bottom() + spacing(16.));
            near(card.right(), panel.right() - spacing(24.));
            near(summary.right(), card.right());
            near(badge.left(), card.left() + spacing(12.));
            near(previous_badge.left(), badge.left());
            near(previous_badge.size.width, badge.size.width);
            near(actions.right(), card.right() - spacing(12.));
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn stale_history_offers_to_read_the_deployments_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    let fresh = versions(&service);
    let mut stale = fresh.clone();
    stale["generation"] = json!(4);
    fixture
        .api
        .reply("listServiceVersions", FakeResponse::new(200, stale));
    fixture
        .api
        .reply("listServiceVersions", FakeResponse::new(200, fresh));
    let (window, _) = beside(cx, &fixture, service).await;
    expect(&said(cx, window), &[words::ROLLBACK_REFRESH]);
    earlier(cx, window, 2);
    assert!(!dialog_open(cx, window));

    common::click_far(cx, window, ElementId::named_usize("refresh-deployments", 2));
    assert_eq!(sent(&fixture, "listServiceVersions").len(), 2);
    earlier(cx, window, 2);
    assert!(dialog_open(cx, window));
}

#[gpui_kit::test]
async fn variables_explains_the_database_read_and_releases_it(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    let answer = fixture.api.reply_later("listDatabases");
    let service = common::healthy_service();
    let (window, _) = beside(cx, &fixture, service.clone()).await;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("Variables", cx);
    })
    .unwrap();
    cx.run_until_parked();
    expect(&said(cx, window), &[words::DATABASE_LOADING]);
    let empty = json!({ "items": [], "nextCursor": null, "watchCursor": "db" });
    answer.send(FakeResponse::new(200, empty.clone()));
    settle(cx);
    expect(&said(cx, window), &[words::DATABASE_NONE]);

    click(cx, window, "Deployments");
    fixture
        .api
        .reply("listDatabases", FakeResponse::new(200, empty));
    read_again(cx, &fixture, service);
    assert_eq!(sent(&fixture, "listDatabases").len(), 1);
}

#[gpui_kit::test]
async fn rollback_does_not_restart_a_stopped_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut service = common::stopped_service();
    service["spec"]["workload"]["config"]["replicas"] = json!(1);
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    let (window, _) = beside(cx, &fixture, service).await;
    earlier(cx, window, 2);
    assert!(dialog_open(cx, window));
    let tree = said(cx, window);
    assert!(tree.contains("A stopped service stays stopped."), "{tree}");
    for message in [words::ROLLBACK_RESTARTS, words::ROLLBACK_ONE_AWAY] {
        assert!(!tree.contains(message), "{tree}");
    }
}

#[gpui_kit::test]
async fn an_open_rollback_reports_a_failed_service_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let service = common::healthy_service();
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    fixture.api.reply(
        "listServiceVersions",
        FakeResponse::new(200, versions(&service)),
    );
    let (window, _) = beside(cx, &fixture, service).await;
    earlier(cx, window, 2);
    assert!(dialog_open(cx, window));
    let failed = || FakeResponse::problem(403, "forbidden");
    read_again_as(cx, &fixture, [failed()], common::service_resources());
    read_again_as(cx, &fixture, [failed()], common::service_resources());
    fixture.api.reply(
        "rollBackService",
        FakeResponse::problem(412, "version_conflict"),
    );
    click(cx, window, "submit");
    assert!(sent(&fixture, "rollBackService").is_empty());
    let tree = common::walk::Tree::read(cx, window);
    assert!(tree.dialog().is_some());
    assert!(
        tree.usable().iter().any(|node| node
            .name
            .contains(errors::SERVICES_FOR_ADMINS.what.as_ref())),
        "{:?}",
        tree.usable()
    );
}

#[gpui_kit::test]
async fn each_service_tab_uses_the_same_content_edge_at_both_text_sizes(cx: &mut TestAppContext) {
    for percent in [100, 200] {
        let scale = f32::from(percent) / 100.;
        let fixture = Fixture::signed_in();
        fixture.api.reply_by("getOpenApi", |_| {
            FakeResponse::new(200, common::contract(common::known("")))
        });
        let mut service = common::healthy_service();
        service["spec"]["workload"]["config"]["containers"][0]["environment"] =
            json!([{ "name": "REGION", "value": "west" }]);
        fixture.api.reply(
            "listServiceVersions",
            FakeResponse::new(200, versions(&service)),
        );
        fixture.api.reply(
            "getServiceMetrics",
            FakeResponse::new(200, common::healthy_use()),
        );
        fixture.api.reply(
            "getServiceLogs",
            FakeResponse::new(200, common::sample_logs()),
        );
        fixture.answer_databases();
        let (window, _) = beside(cx, &fixture, service).await;
        cx.update(|cx| canaveral_console::kit::text_size::set(percent, cx));
        VisualTestContext::from_window(window, cx)
            .simulate_resize(size(px(860. * scale), px(845. * scale)));
        let near = |observed: gpui_kit::Pixels, expected: gpui_kit::Pixels| {
            assert!(
                (observed - expected).abs() <= px(1.),
                "{percent}%: {observed:?} vs {expected:?}"
            );
        };
        for (tab, first) in [
            ("Deployments", ElementId::named_usize("address", 0)),
            ("Variables", ElementId::from("environment-variables")),
            ("Metrics", ElementId::from("processor")),
            ("Logs", ElementId::from("log-controls")),
            ("Settings", ElementId::from("settings-index")),
        ] {
            click(cx, window, tab);
            settle(cx);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let panel = window.find("service-panel").bounds();
                let tabs = window.find("service-views").bounds();
                let first = if tab == "Metrics" {
                    window.within("service-charts").find(first.clone())
                } else {
                    window.find(first.clone())
                }
                .bounds();
                near(first.left(), panel.left() + px(24. * scale));
                near(first.top(), tabs.bottom() + px(16. * scale));
                if tab == "Settings" {
                    let content = window.find("settings-scroll").bounds();
                    near(content.left(), first.left() + px((128. + 24.) * scale));
                    near(content.top(), first.top());
                    let card = window.find("address-rows").bounds();
                    let row = window
                        .within("address-rows")
                        .find(ElementId::named_usize("address", 0))
                        .bounds();
                    near(card.left(), content.left());
                    near(row.left(), card.left() + px(12. * scale));
                    near(row.right(), card.right() - px(12. * scale));
                    near(row.top(), card.top() + px(12. * scale));
                }
            })
            .unwrap();
        }
    }
}
