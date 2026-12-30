use canaveral_sdk::{types::NodePatch, ListOptions};

use super::{click, common, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn the_map_keeps_the_control_node_current_while_its_panel_is_open(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let client = &installation.client;
    let nodes = installation
        .read(client.list_nodes(ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value
        .items;
    assert_eq!(nodes.len(), 1);
    let node = &nodes[0];
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Nodes);
    shows(cx, window, &node.name);
    click(cx, window, format!("open-{}", node.id));
    shows(cx, window, "Takes no apps");
    let read = || {
        installation
            .read(client.get_node(node.id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    installation
        .read(client.edit_node(
            node.id,
            // Its reports have changed it since the list was read.
            read().version,
            NodePatch {
                name: Some("New name on the map".into()),
                roles: None,
                budgets: None,
                tenancy: None,
            },
        ))
        .unwrap();
    let changed = read();
    assert_eq!(changed.name, "New name on the map");
    next_poll(cx);
    shows(cx, window, &changed.name);
}
