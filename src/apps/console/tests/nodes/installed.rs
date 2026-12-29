use canaveral_sdk::{types::NodeDefaultsPatch, ErrorCode, ListOptions};

use super::{click, common, retype, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn the_control_node_can_be_renamed_and_join_defaults_changed(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    let list = installation
        .read(client.list_nodes(ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert_eq!(list.items.len(), 1);
    let node = &list.items[0];
    shows(cx, window, &node.name);
    visit(cx, window, &shell, Route::Node(node.id));
    click(cx, window, "edit");
    let field = cx.update(|cx| {
        let detail = shell.read(cx).screens().node(node.id).unwrap().read(cx);
        detail.dialog().unwrap().read(cx).fields()[0].clone()
    });
    retype(cx, window, &field, "Renamed control node");
    click(cx, window, "submit");
    let renamed = installation
        .read(client.get_node(node.id))
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert_eq!(renamed.name, "Renamed control node");
    shows(cx, window, &renamed.name);
    click(cx, window, "edit");
    let roles = cx.update(|cx| {
        let detail = shell.read(cx).screens().node(node.id).unwrap().read(cx);
        detail.dialog().unwrap().read(cx).fields()[1].clone()
    });
    retype(cx, window, &roles, "vm");
    click(cx, window, "submit");
    shows(
        cx,
        window,
        canaveral_console::model::errors::code(&ErrorCode::LastControlNode)
            .what
            .as_ref(),
    );
    assert!(
        installation
            .read(client.get_node(node.id))
            .unwrap()
            .value()
            .unwrap()
            .value
            .cluster
            .roles
            .control
    );
    click(cx, window, "cancel");

    visit(cx, window, &shell, Route::Nodes);
    let read = || {
        installation
            .read(client.get_node_defaults())
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let original = read();
    common::click_far(cx, window, "cluster-settings");
    common::click_far(cx, window, "change-defaults");
    let field = cx.update(|cx| {
        let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
        screen.dialog().unwrap().read(cx).fields()[0].clone()
    });
    let role = if original.roles.control {
        "vm"
    } else {
        "control"
    };
    retype(cx, window, &field, role);
    click(cx, window, "submit");
    assert!(!common::dialog_open(cx, window));
    let changed = read();
    assert_ne!(changed.roles, original.roles);
    assert_eq!(changed.roles.control, role == "control");
    let current = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let screen = shell.read(cx).screens().nodes().unwrap().read(cx);
            screen
                .defaults()
                .unwrap()
                .read(cx)
                .state()
                .loaded()
                .unwrap()
                .clone()
        })
    };
    assert_eq!(current(cx), changed);
    installation
        .read(client.set_node_defaults(
            changed.version,
            NodeDefaultsPatch {
                roles: original.roles,
                budgets: original.budgets,
            },
        ))
        .unwrap();
    next_poll(cx);
    assert_eq!(current(cx), read());
}
