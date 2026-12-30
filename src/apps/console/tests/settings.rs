//! The settings of the cluster, a machine and a project, with a fake API.

mod common;

use canaveral_console::{
    model::{
        errors,
        route::Route,
        text::{installation, settings as words},
    },
    screens::{change_dialog::Stage, settings::SettingsScreen},
    shell::Shell,
};
use canaveral_sdk::{testing::FakeResponse, ErrorCode};
use common::{
    click_far, click_far_in_panel, dialog_open, open, operations, retype, settle, spoken, visit,
    Fixture, LAB, NODE_ONE, PROJECT,
};
use gpui_kit::{
    test::TestWindowExt as _, AnyWindowHandle, AppContext as _, Entity, TestAppContext,
};
use serde_json::{json, Value};

const CLUSTER: (&str, Option<&str>) = ("listSettings", Some("listSettingChanges"));

fn setting_menu(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
    click_far(cx, window, format!("actions-setting-{key}"));
}

fn setting_action(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str, action: &str) {
    if action == "reset" {
        setting_menu(cx, window, key);
        common::click(cx, window, format!("{action}-{key}"));
    } else {
        click_far(cx, window, format!("{action}-{key}"));
    }
}

async fn on_settings(
    cx: &mut TestAppContext,
    fixture: &Fixture,
) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Settings);
    (window, shell)
}

/// A signed-in operator on the settings of the cluster.
async fn as_operator(cx: &mut TestAppContext) -> (Fixture, AnyWindowHandle, Entity<Shell>) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_settings(CLUSTER.0, CLUSTER.1);
    let (window, shell) = on_settings(cx, &fixture).await;
    (fixture, window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Entity<SettingsScreen> {
    cx.update(|cx| shell.read(cx).screens().settings().unwrap().clone())
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = screen(cx, shell);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("the dialog is open");
        dialog.read(cx).stage().clone()
    })
}

/// The body and version of the change that was sent.
fn sent(fixture: &Fixture, operation: &str) -> (Value, Option<u64>) {
    let requests = fixture.api.requests();
    let change = requests
        .iter()
        .rfind(|request| request.operation == operation)
        .expect("a change was sent");
    assert!(change.operation_id.is_some());
    (change.body.clone(), change.expected_version)
}

/// The Console has no code for these settings: they are only in the answer.
#[gpui_kit::test]
async fn a_setting_shows_up_with_only_what_the_api_says_of_it(cx: &mut TestAppContext) {
    let (_fixture, window, _) = as_operator(cx).await;
    let tree = spoken(cx, window);
    for expected in [
        "Example time",
        "How long an example is kept.",
        "30 days",
        "Chosen here",
        words::NOT_USED_YET,
        "Example servers",
        "1.1.1.1, 9.9.9.9",
        "Our default",
        "Ada Example changed Example time from our default to 30 days",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    assert!(tree.contains("Change Example servers"), "{tree}");
    assert!(!tree.contains("actions-setting-example.servers"), "{tree}");
    setting_menu(cx, window, "example.days");
    assert!(spoken(cx, window).contains("Use our default: Example time"));
    common::press(cx, window, &["escape"]);
    click_far(cx, window, "change-example.days");
    let tree = spoken(cx, window);
    for expected in ["14 days", "1 to 365 days", "At most 60 days"] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
}

#[gpui_kit::test]
async fn settings_say_when_they_are_loading_failed_or_empty(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let reading = fixture.api.reply_later("listSettings");
    fixture.api.reply(
        "listSettingChanges",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(Route::Settings, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    assert!(spoken(cx, window).contains(words::LOADING));

    reading.send(FakeResponse::problem(503, "unavailable"));
    settle(cx);
    assert!(spoken(cx, window).contains("Try again"));

    fixture.api.reply(
        "listSettings",
        FakeResponse::new(200, json!({ "version": 7, "items": [] })),
    );
    common::click(cx, window, "reload");
    let tree = spoken(cx, window);
    assert!(tree.contains(words::EMPTY), "{tree}");
    assert!(tree.contains(words::HISTORY_EMPTY), "{tree}");
    assert!(!tree.contains("Try again"), "{tree}");
    assert_eq!(
        operations(&fixture)
            .iter()
            .filter(|operation| **operation == "listSettings")
            .count(),
        2
    );
}

#[gpui_kit::test]
async fn a_change_sends_only_what_changed_and_reads_again(cx: &mut TestAppContext) {
    let (fixture, window, shell) = as_operator(cx).await;
    setting_action(cx, window, "example.days", "change");
    let screen = screen(cx, &shell);
    let fields = cx.update(|cx| screen.read(cx).dialog().unwrap().read(cx).fields().to_vec());
    let [field, smallest, largest] = fields.as_slice() else {
        panic!("expected value and limits")
    };
    retype(cx, window, largest, "x");
    cx.update_window(window, |_, window, cx| smallest.focus(window, cx))
        .unwrap();
    common::press(cx, window, &["enter"]);
    assert_eq!(common::focused(cx, window), words::PROJECT_MAXIMUM);
    retype(cx, window, largest, "61");
    let mut refusal = FakeResponse::problem(422, "setting_out_of_range");
    refusal.body["field"] = json!("/limits/maximum");
    fixture.api.reply("changeSetting", refusal);
    common::click(cx, window, "submit");
    assert_eq!(common::focused(cx, window), words::PROJECT_MAXIMUM);
    retype(cx, window, largest, "60");
    assert_eq!(common::value(cx, field), "30");
    assert!(spoken(cx, window).contains("Allowed: 1 to 365 days."));

    retype(cx, window, field, "a month");
    common::click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::SETTING_NUMBER_INVALID))
    );

    fixture.api.reply(
        "changeSetting",
        FakeResponse::problem(422, "setting_out_of_range"),
    );
    retype(cx, window, field, "900");
    common::click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::code(&ErrorCode::SettingOutOfRange)))
    );

    assert_eq!(common::focused(cx, window), words::DAYS);
    let mut after = common::settings();
    after["version"] = json!(8);
    after["items"][0]["value"] = json!(45);
    after["items"][0]["chosen"] = json!(45);
    fixture
        .api
        .reply("changeSetting", FakeResponse::new(200, after.clone()));
    fixture
        .api
        .reply("listSettings", FakeResponse::new(200, after));
    fixture.api.reply(
        "listSettingChanges",
        FakeResponse::new(200, common::setting_changes()),
    );
    retype(cx, window, field, "45");
    common::click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "changeSetting"),
        (json!({ "key": "example.days", "value": 45 }), Some(7))
    );
    assert!(!dialog_open(cx, window));
    assert!(spoken(cx, window).contains("45 days"));
}

#[gpui_kit::test]
async fn setting_a_budget_keeps_exact_amounts_and_names_bad_fields(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let mut setting = common::budget_setting();
    setting["value"]["permanent"]["diskBytes"] = json!(9_007_199_254_740_991_u64);
    let before = json!({ "version": 7, "items": [setting] });
    fixture
        .api
        .reply(CLUSTER.0, FakeResponse::new(200, before.clone()));
    fixture.api.reply(
        "listSettingChanges",
        FakeResponse::new(200, common::setting_changes()),
    );
    let (window, shell) = on_settings(cx, &fixture).await;
    let values = spoken(cx, window);
    for name in [
        "Permanent budget",
        "Ephemeral budget",
        "Headroom",
        "GPU memory",
        "No limit",
        "None",
    ] {
        assert!(values.contains(name), "{name} missing from {values}");
    }
    setting_action(cx, window, "example.budgets", "change");
    let screen = screen(cx, &shell);
    let fields = cx.update(|cx| {
        let dialog = screen.read(cx).dialog().unwrap();
        dialog.read(cx).fields().to_vec()
    });
    assert_eq!(fields.len(), 12);
    assert_eq!(common::value(cx, &fields[1]), "8589934593 bytes");
    retype(cx, window, &fields[11], "many");
    common::press(cx, window, &["enter"]);
    assert!(spoken(cx, window).contains("Type the GPU memory for headroom as a size"));
    assert!(!operations(&fixture).contains(&"changeSetting".to_owned()));

    retype(cx, window, &fields[11], "0");
    let mut after = before.clone();
    after["version"] = json!(8);
    after["items"][0]["chosen"] = before["items"][0]["value"].clone();
    fixture
        .api
        .reply("changeSetting", FakeResponse::new(200, after.clone()));
    fixture.api.reply(CLUSTER.0, FakeResponse::new(200, after));
    fixture.api.reply(
        "listSettingChanges",
        FakeResponse::new(200, common::setting_changes()),
    );
    common::press(cx, window, &["enter"]);
    assert_eq!(
        sent(&fixture, "changeSetting"),
        (
            json!({ "key": "example.budgets", "value": before["items"][0]["value"] }),
            Some(7)
        ),
    );
}

#[gpui_kit::test]
async fn one_action_goes_back_to_our_default(cx: &mut TestAppContext) {
    let (fixture, window, _) = as_operator(cx).await;
    setting_action(cx, window, "example.days", "reset");
    let intro = "Limits that you set are removed too.";
    assert!(spoken(cx, window).contains(intro));
    fixture
        .api
        .reply("changeSetting", FakeResponse::new(200, common::settings()));
    fixture.answer_settings(CLUSTER.0, CLUSTER.1);
    common::click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "changeSetting"),
        (json!({ "key": "example.days", "reset": true }), Some(7))
    );
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn only_an_operator_reads_the_settings_of_the_cluster(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_settings(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(tree.contains(&installation::operator_only()[0]), "{tree}");
    assert_eq!(operations(&fixture), ["getMe"]);
}

#[gpui_kit::test]
async fn a_machine_changes_only_itself(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_nodes();
    fixture.answer_node();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Node(NODE_ONE.parse().unwrap()));
    // The part is closed at first, and reads nothing until it is opened.
    let has_read = || {
        operations(&fixture)
            .iter()
            .any(|it| it == "listNodeSettings")
    };
    assert!(!has_read());
    click_far_in_panel(cx, window, "toggle");
    assert!(has_read());
    click_far_in_panel(cx, window, "actions-setting-example.days");
    common::click(cx, window, "reset-example.days");
    fixture.api.reply(
        "changeNodeSetting",
        FakeResponse::new(200, common::settings()),
    );
    fixture.answer_settings("listNodeSettings", None);
    common::click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "changeNodeSetting"),
        (json!({ "key": "example.days", "reset": true }), Some(7))
    );
}

#[gpui_kit::test]
async fn a_project_changes_only_itself(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    fixture.answer_projects();
    fixture.answer_project();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
    visit(cx, window, &shell, Route::Project(lab, project));
    setting_action(cx, window, "example.days", "reset");
    fixture.api.reply(
        "changeProjectSetting",
        FakeResponse::new(200, common::settings()),
    );
    fixture.answer_settings("listProjectSettings", Some("listProjectSettingChanges"));
    common::click(cx, window, "submit");
    assert_eq!(
        sent(&fixture, "changeProjectSetting"),
        (json!({ "key": "example.days", "reset": true }), Some(7))
    );
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn who_may_only_see_a_project_gets_no_buttons_and_no_history(cx: &mut TestAppContext) {
    for refusal in [None, Some((403, "forbidden")), Some((503, "unavailable"))] {
        // A history that fails for a moment takes no buttons away.
        let admin = refusal != Some((403, "forbidden"));
        let fixture = Fixture::signed_in();
        fixture.answer_me();
        fixture.answer_projects();
        if let Some((status, code)) = refusal {
            fixture.api.reply(
                "listProjectSettings",
                FakeResponse::new(200, common::settings()),
            );
            fixture.api.reply(
                "listProjectSettingChanges",
                FakeResponse::problem(status, code),
            );
        }
        fixture.answer_project();
        let (window, shell) = open(cx, fixture.connection()).await;
        settle(cx);
        let (lab, project) = (LAB.parse().unwrap(), PROJECT.parse().unwrap());
        visit(cx, window, &shell, Route::Project(lab, project));
        let tree = spoken(cx, window);
        assert!(tree.contains("How long an example is kept."), "{tree}");
        assert_eq!(
            tree.contains("actions-setting-example.days"),
            admin,
            "{tree}"
        );
        if admin {
            assert!(tree.contains("Change Example time"));
        }
        assert_eq!(tree.contains(words::HISTORY), admin, "{tree}");
    }
}

#[gpui_kit::test]
async fn a_read_only_setting_wraps_its_explanation_and_opens_its_details(cx: &mut TestAppContext) {
    use gpui_kit::{
        px, size,
        test::{TestQueryExt as _, TestWindowExt as _},
        Role, VisualTestContext,
    };

    // Both explanations are the text of the daemon catalogue.
    let dns = "Public DNS servers that answer internet names for services with internet access. Canaveral never uses the machine's own DNS server instead.";
    let retention = "A microVM that stays paused longer than this is removed with its files.";
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    fixture.answer_projects();
    let mut settings = common::settings();
    settings["items"][0]["explanation"] = json!(retention);
    settings["items"][0]["key"] = json!("paused_microvm.retention");
    settings["items"][0]["name"] = json!("How long a paused microVM is kept");
    let mut cluster = settings.clone();
    settings["items"].as_array_mut().unwrap().truncate(1);
    cluster["items"][1]["explanation"] = json!(dns);
    cluster["items"][1]["key"] = json!("internet_access.dns_resolvers");
    cluster["items"][1]["name"] = json!("Public DNS resolvers");
    fixture
        .api
        .reply("listSettings", FakeResponse::new(200, cluster));
    fixture.api.reply(
        "listSettingChanges",
        FakeResponse::new(200, common::setting_changes()),
    );
    fixture
        .api
        .reply("listProjectSettings", FakeResponse::new(200, settings));
    fixture.api.reply(
        "listProjectSettingChanges",
        FakeResponse::problem(403, "forbidden"),
    );
    fixture.answer_project();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(720.), px(720.)));
    visit(
        cx,
        window,
        &shell,
        Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap()),
    );
    let tree = spoken(cx, window);
    assert!(tree.contains(retention), "{tree}");
    assert!(
        !tree.contains("actions-setting-paused_microvm.retention"),
        "{tree}"
    );
    click_far(cx, window, "details-paused_microvm.retention");
    assert!(dialog_open(cx, window));
    let details = spoken(cx, window);
    for text in [retention, "14 days", "1 to 365 days", "At most 60 days"] {
        assert!(details.contains(text), "missing {text}: {details}");
    }
    assert!(!details.contains("Name(\"submit\")"), "{details}");
    cx.update_window(window, |_, window, _| {
        let close_buttons = window
            .find_all_by_role(Role::Button)
            .into_iter()
            .filter(|button| button.label() == Some("Close") && button.visible())
            .count();
        assert_eq!(close_buttons, 1, "one control closes the details");
    })
    .unwrap();
    common::press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
    visit(cx, window, &shell, Route::Settings);
    assert!(spoken(cx, window).contains(dns));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let detail = window
            .within("setting-internet_access.dns_resolvers")
            .find("setting-note");
        assert!(
            detail.bounds().size.height >= px(28.),
            "{:?}",
            detail.bounds()
        );
    })
    .unwrap();
}

#[cfg(feature = "daemon-integration")]
#[path = "settings/installed.rs"]
mod installed;
