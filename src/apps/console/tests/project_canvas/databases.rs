use canaveral_console::canvas::{ConnectionState, DisplayNode, Endpoint};

use super::*;

fn block(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>, name: &str) -> BlockId {
    cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        view.canvas()
            .display_nodes(Zoom::Normal)
            .find_map(|block| match block {
                DisplayNode::Block {
                    id,
                    view: BlockView::Known(visual),
                    ..
                } if visual.label == name => Some(id),
                _ => None,
            })
            .expect("block is shown")
    })
}

#[gpui_kit::test]
async fn database_blocks_show_only_saved_connections_and_reuse_storage(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3).with_databases();
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let (web, orders, cache, storage) = (
        block(cx, &screen, "web"),
        block(cx, &screen, "orders"),
        block(cx, &screen, "cache"),
        block(cx, &screen, "orders-data"),
    );
    cx.update(|cx| {
        let canvas = screen.read(cx).view().unwrap().read(cx).canvas();
        let lines: Vec<_> = canvas
            .visible_connections()
            .map(|(_, line)| {
                assert_eq!(line.state, ConnectionState::Real);
                (line.start.block, line.end.block)
            })
            .collect();
        assert!(lines.contains(&(web, orders)));
        assert!(lines.contains(&(orders, storage)));
        assert!(lines
            .iter()
            .all(|(from, to)| *from != cache && *to != cache));
        let from = Endpoint {
            block: web,
            port: "connects to".into(),
        };
        let to = Endpoint {
            block: cache,
            port: "connected to".into(),
        };
        assert!(canvas
            .check_connection(&from, &to)
            .unwrap_err()
            .reason
            .contains("Open Storage"));
    });
    let tree = spoken(cx, window);
    for text in ["PostgreSQL", "Running", "SQLite", "Holds data for: orders"] {
        assert!(tree.contains(text), "{text}: {tree}");
    }
    // Reading another project cannot replace the shared read of this one.
    let other = id(0x9b, 2);
    fixture.api.reply(
        "listDatabases",
        FakeResponse::new(200, json!({ "items": [], "nextCursor": null })),
    );
    let _other = cx.update(|cx| api::live::databases(parsed(LAB), parsed(&other), cx));
    settle(cx);
    let orders_id = parsed(common::ORDERS);
    shop.answer_lists(&fixture);
    let details = choose(cx, window, &screen, Thing::Database(orders_id));
    for text in [
        "Change service",
        "Disconnect",
        "Stop",
        "Delete",
        "Open orders in Storage",
    ] {
        assert!(details.contains(text), "{text}: {details}");
    }
    click(cx, window, format!("disconnect-{orders_id}"));
    assert!(spoken(cx, window).contains("Disconnect the service"));
    click(cx, window, "cancel");
    click(cx, window, format!("open-{orders_id}"));
    let route = Route::Database(parsed(LAB), parsed(PROJECT), orders_id);
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
    assert!(spoken(cx, window).contains("Disconnect"));
    let reads = volume_changes(&fixture, "listDatabases");
    assert_eq!(
        reads
            .iter()
            .filter(|read| read.path.contains(PROJECT))
            .count(),
        1
    );
    assert_eq!(
        reads
            .iter()
            .filter(|read| read.path.contains(&other))
            .count(),
        1
    );
}

#[gpui_kit::test]
async fn only_blocks_with_a_project_arrangement_can_be_new(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    assert!(!spoken(cx, window).contains("New: No saved place"));

    shop.places
        .push(json!({ "kind": "service", "id": shop.services[0]["id"], "x": 20, "y": 30 }));
    answer_again(&fixture, &shop);
    wait(cx);
    let cache_id = parsed(common::CACHE);
    assert!(spoken(cx, window).contains("New: No saved place"));
    shop.answer_lists(&fixture);
    choose(cx, window, &screen, Thing::Database(cache_id));
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["alt-shift-up"]);
    for _ in 0..2 {
        answer_places(&fixture, &Value::Array(shop.places.clone()));
    }
    fixture
        .api
        .reply("placeCanvasBlocks", FakeResponse::new(204, Value::Null));
    stop_moving(cx);
    assert!(saves(&fixture)[0]["places"]
        .as_array()
        .unwrap()
        .iter()
        .any(|place| { place["id"] == json!(common::CACHE) && place["kind"] == "database" }));
    let saved = saves(&fixture).remove(0);
    shop.places
        .extend(saved["places"].as_array().unwrap().clone());
    shop.answer_lists(&fixture);
    answer_again(&fixture, &shop);
    wait(cx);
    assert!(!spoken(cx, window).contains("New: No saved place"));
}
