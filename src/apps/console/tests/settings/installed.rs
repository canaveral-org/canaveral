use canaveral_sdk::{types::SettingPatch, ErrorCode};
use gpui_kit::{test::TestWindowExt as _, AppContext as _};
use serde_json::json;

use super::{common, errors, retype, screen, setting_action, visit, Route, TestAppContext};
use common::daemon::{shows, wait_for_screen, Installation};

#[gpui_kit::test]
async fn cluster_settings_reject_a_value_then_follow_changes_from_both_clients(
    cx: &mut TestAppContext,
) {
    const KEY: &str = "paused_microvm.retention";
    let installation = Installation::new();
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Settings);
    let list = || {
        installation
            .read(client.list_settings())
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let original = list();
    let read = |settings: canaveral_sdk::types::SettingList| {
        settings
            .items
            .into_iter()
            .find(|setting| setting.key == KEY)
            .unwrap()
    };

    setting_action(cx, window, KEY, "change");
    let settings = screen(cx, &shell);
    let field = cx.update(|cx| settings.read(cx).dialog().unwrap().read(cx).fields()[0].clone());
    retype(cx, window, &field, "366");
    common::click(cx, window, "submit");
    shows(
        cx,
        window,
        errors::code(&ErrorCode::SettingOutOfRange).what.as_ref(),
    );
    assert_eq!(list().version, original.version);

    retype(cx, window, &field, "25");
    common::click(cx, window, "submit");
    let changed = list();
    let version = changed.version;
    assert_eq!(
        serde_json::to_value(read(changed).value).unwrap(),
        json!(25)
    );
    let in_use_is = |cx: &mut TestAppContext, expected: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let value = format!(", {expected}, ");
            window
                .try_find(format!("setting-{KEY}"))
                .is_some_and(|row| row.label().is_some_and(|label| label.contains(&value)))
        })
        .unwrap()
    };
    wait_for_screen(cx, "25 days in use", |cx| in_use_is(cx, "25 days"));

    installation
        .read(client.change_setting(
            version,
            SettingPatch {
                key: KEY.into(),
                limits: None,
                reset: Some(true),
                value: None,
            },
        ))
        .unwrap();
    let reset = read(list());
    assert_eq!(reset.chosen, None);
    let value = format!("{} days", serde_json::to_value(reset.value).unwrap());
    wait_for_screen(cx, &format!("{value} in use"), |cx| in_use_is(cx, &value));
}
