use canaveral_console::model::text::dialogs;
use canaveral_sdk::{
    Body, CredentialKind, ListOptions, Uuid, generate_credential, types::JoinTokenState,
};

use super::{Route, TestAppContext, click, click_far, common, retype, visit};
use common::daemon::{Installation, next_poll, shows};

#[gpui_kit::test]
async fn an_operator_issues_and_withdraws_a_real_join_token(cx: &mut TestAppContext) {
    let installation = Installation::with_enrolment();
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    click_far(cx, window, "cluster-settings");
    click_far(cx, window, "new-token");
    let fields = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().unwrap().read(cx).fields().to_vec()
    });
    for (field, text) in fields.iter().zip(["Fixture token", "vm", "3600"]) {
        retype(cx, window, field, text);
    }
    click(cx, window, "submit");
    assert!(
        cx.update(|cx| {
            let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
            screen
                .secret()
                .is_some_and(|secret| secret.read(cx).holds_secret())
        }),
        "the one-time join string should be shown"
    );

    let tokens = || {
        installation
            .read(client.list_join_tokens(ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
    };
    let active = tokens();
    assert_eq!(active.len(), 1);
    let token = &active[0];
    assert_eq!(token.name.as_deref(), Some("Fixture token"));
    assert_eq!(token.state, JoinTokenState::Available);
    // A real join string is long, so the button is below the fold of the dialog.
    for _ in 0..8 {
        if common::focused(cx, window) == dialogs::SAVED_IT {
            break;
        }
        common::press(cx, window, &["tab"]);
    }
    assert_eq!(common::walk::hidden_focus(cx, window), None);
    click(cx, window, "saved");
    shows(cx, window, token.name.as_deref().unwrap());
    click_far(cx, window, format!("actions-token-{}", token.id));
    click(cx, window, format!("revoke-{}", token.id));
    click(cx, window, "submit");
    let revoked = tokens();
    assert_eq!(revoked[0].id, token.id);
    assert_eq!(revoked[0].state, JoinTokenState::Revoked);
    shows(cx, window, "Fixture token, Revoked");
    let token = generate_credential(CredentialKind::Join).unwrap();
    let id = Uuid::new_v4();
    assert!(
        installation
            .read(client.create_join_token(
                id,
                Body::raw(serde_json::json!({
                    "token": token.expose(),
                    "name": "Token from SDK",
                    "roles": { "control": false, "host": ["vm"] },
                    "ttlSeconds": 3600,
                }))
            ))
            .is_ok(),
        "create another token through the SDK"
    );
    next_poll(cx);
    assert!(
        tokens()
            .iter()
            .any(|token| token.id == id && token.state == JoinTokenState::Available)
    );
    shows(cx, window, "Token from SDK");
}
