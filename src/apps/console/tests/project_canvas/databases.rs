use canaveral_console::{
    canvas::{ConnectionState, DisplayNode, Endpoint},
    model::text::databases as database_words,
};

use super::*;

fn confirm_delete(cx: &mut TestAppContext, window: AnyWindowHandle, database: Id, name: &str) {
    click(cx, window, format!("delete-{database}"));
    type_name_to_remove(cx, window, name);
    click(cx, window, "submit");
}

fn block(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>, name: &str) -> BlockId {
    cx.update(|cx| {
        let view = screen.read(cx).view().unwrap().read(cx);
        (0..100)
            .map(BlockId)
            .find(|&id| {
                matches!(view.canvas().view(id, Zoom::Normal), Some(BlockView::Known(visual)) if visual.label == name)
            })
            .expect("resource is present on the canvas")
    })
}

#[gpui_kit::test]
async fn the_canvas_draws_known_blocks_while_waiting_for_databases(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let shop = Shop::new(3).with_databases();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let databases = fixture.api.reply_later("listDatabases");
    shop.answer(&fixture);
    fixture.answer_projects();
    fixture
        .api
        .reply("getProject", FakeResponse::new(200, project()));
    fixture.api.reply("listProjectMembers", admin());
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(canvas_route(), window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    wait_for_operation(cx, &fixture, "listDatabases");
    let mut before = String::new();
    for _ in 0..5_000 {
        cx.run_until_parked();
        before = spoken(cx, window);
        if before.contains("web") && before.contains("Loading databases") {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        before.contains("web") && before.contains("Loading databases"),
        "{before}"
    );
    assert!(!before.contains("PostgreSQL"), "{before}");
    databases.send(FakeResponse::new(
        200,
        json!({ "items": shop.databases, "nextCursor": null, "watchCursor": "c1" }),
    ));
    settle(cx);
    let after = spoken(cx, window);
    assert!(
        after.contains("web") && after.contains("PostgreSQL"),
        "{after}"
    );
    assert!(!after.contains("Loading databases"), "{after}");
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
        assert!(
            canvas
                .display_nodes(Zoom::Normal)
                .all(|node| { !matches!(node, DisplayNode::Block { id, .. } if id == storage) })
        );
        assert!(
            lines
                .iter()
                .all(|(from, to)| *from != cache && *to != cache)
        );
        let from = Endpoint {
            block: web,
            port: "connects to".into(),
        };
        let to = Endpoint {
            block: cache,
            port: "connected to".into(),
        };
        assert!(canvas.check_connection(&from, &to).is_ok());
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
    assert!(!spoken(cx, window).contains("orders-primary.storage.example"));
    let details = choose(cx, window, &screen, Thing::Database(orders_id));
    for text in [
        "Running at orders-primary.storage.example:5432",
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
    click(cx, window, "database-more");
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
async fn deleting_from_database_details_stages_only_on_the_canvas(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    let services = FakeResponse::new(200, json!({ "items": shop.services, "nextCursor": null }));
    fixture
        .api
        .reply_by("listServices", move |_| services.clone());
    let databases = FakeResponse::new(200, json!({ "items": shop.databases, "nextCursor": null }));
    fixture
        .api
        .reply_by("listDatabases", move |_| databases.clone());
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let cache = parsed(common::CACHE);
    choose(cx, window, &screen, Thing::Database(cache));
    confirm_delete(cx, window, cache, "cache");
    assert!(volume_changes(&fixture, "deleteDatabase").is_empty());
    assert!(spoken(cx, window).contains("1 change is not applied yet"));
    click(cx, window, "review");
    let details = spoken(cx, window);
    assert!(
        details.contains("The database and its data will be removed."),
        "{details}"
    );
    click(cx, window, ("take-back-draft", 0_usize));
    assert!(!common::dialog_open(cx, window));

    shop.answer_lists(&fixture);
    click(cx, window, format!("open-{cache}"));
    let route = Route::Database(parsed(LAB), parsed(PROJECT), cache);
    cx.update(|cx| assert_eq!(shell.read(cx).route(), route));
    let mut deleting = shop.databases.remove(1);
    deleting["state"] = json!("deleting");
    fixture
        .api
        .reply("deleteDatabase", FakeResponse::new(200, deleting));
    shop.answer_lists(&fixture);
    common::choose(cx, window, "database-more", database_words::DELETE);
    type_name_to_remove(cx, window, "cache");
    click(cx, window, "submit");
    let requests = volume_changes(&fixture, "deleteDatabase");
    assert_eq!(requests.len(), 1);
    assert!(requests[0].path.ends_with(common::CACHE));
    assert!(!spoken(cx, window).contains("change is not applied yet"));
}

#[gpui_kit::test]
async fn deleting_a_database_waits_for_the_confirmed_disconnection(cx: &mut TestAppContext) {
    deploy_disconnect_then_delete(cx, false).await;
}

#[gpui_kit::test]
async fn a_concurrent_database_change_needs_a_choice_before_deletion(cx: &mut TestAppContext) {
    deploy_disconnect_then_delete(cx, true).await;
}

async fn deploy_disconnect_then_delete(cx: &mut TestAppContext, concurrent_change: bool) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    let services = FakeResponse::new(200, json!({ "items": shop.services, "nextCursor": null }));
    fixture
        .api
        .reply_by("listServices", move |_| services.clone());
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let orders = parsed(common::ORDERS);
    choose(cx, window, &screen, Thing::Database(orders));
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["l", "delete"]);
    click(cx, window, format!("disconnect-{orders}"));
    click(cx, window, "submit");
    assert!(spoken(cx, window).contains("1 change is not applied yet"));
    confirm_delete(cx, window, orders, "orders");
    assert!(spoken(cx, window).contains("2 changes are not applied yet"));
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());
    assert!(volume_changes(&fixture, "deleteDatabase").is_empty());

    let disconnect = fixture.api.reply_later("bindDatabase");
    let next_read = fixture.api.reply_later("listDatabases");
    let delete = (!concurrent_change).then(|| fixture.api.reply_later("deleteDatabase"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("canvas-deploy", cx);
    })
    .unwrap();
    wait_for_operation(cx, &fixture, "bindDatabase");
    let initial_version = shop.databases[0]["version"].as_u64().unwrap();
    let binding = volume_changes(&fixture, "bindDatabase");
    assert_eq!(binding.len(), 1);
    assert_eq!(binding[0].expected_version, Some(initial_version));
    assert_eq!(binding[0].body["serviceId"], Value::Null);
    assert!(volume_changes(&fixture, "deleteDatabase").is_empty());

    let written = initial_version + 1;
    shop.answer_lists(&fixture);
    for service in &shop.services {
        fixture
            .api
            .reply("getService", FakeResponse::new(200, service.clone()));
    }
    let mut items = shop.databases;
    items[0]["version"] = json!(written + u64::from(concurrent_change));
    items[0]["serviceId"] = Value::Null;
    disconnect.send(FakeResponse::new(200, json!({ "version": written })));
    next_read.send(FakeResponse::new(
        200,
        json!({ "items": items, "nextCursor": null, "watchCursor": null }),
    ));
    let Some(delete) = delete else {
        settle(cx);
        assert!(volume_changes(&fixture, "deleteDatabase").is_empty());
        click(cx, window, "review");
        let review = spoken(cx, window);
        assert!(
            review.contains("Someone else changed this") && review.contains("Keep my draft"),
            "{review}"
        );
        return;
    };
    wait_for_operation(cx, &fixture, "deleteDatabase");
    let requests = volume_changes(&fixture, "deleteDatabase");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].expected_version, Some(written));
    fixture.api.reply(
        "listDatabases",
        FakeResponse::new(
            200,
            json!({
                "items": [items[1]], "nextCursor": null, "watchCursor": null
            }),
        ),
    );
    delete.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    assert!(!spoken(cx, window).contains("not applied yet"));
}

#[gpui_kit::test]
async fn a_database_line_waits_for_deploy_and_can_be_taken_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    let mut cache = common::served_orders("running", "running", None);
    cache["id"] = json!(common::CACHE);
    cache["spec"]["name"] = json!("cache");
    shop.databases[1] = cache;
    let listed = FakeResponse::new(200, json!({ "items": shop.services, "nextCursor": null }));
    fixture
        .api
        .reply_by("listServices", move |_| listed.clone());
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let database = Thing::Database(parsed(common::CACHE));
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            let view = screen.read(cx).view().unwrap();
            window.focus(&view.focus_handle(cx), cx);
        })
        .unwrap();
        choose(cx, window, &screen, database);
        press(cx, window, &["c", "left", "enter"]);
        assert!(spoken(cx, window).contains("1 change is not applied yet."));
    };
    draw(cx);
    let connect = |cx: &mut TestAppContext| {
        click(cx, window, format!("connect-{}", common::CACHE));
        click(
            cx,
            window,
            format!("service-{}", shop.services[0]["id"].as_str().unwrap()),
        );
        click(cx, window, "submit");
        assert!(spoken(cx, window).contains("1 change is not applied yet."));
    };
    connect(cx);
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());
    click(cx, window, "review");
    let tree = spoken(cx, window);
    assert!(tree.contains("Connects to cache."), "{tree}");
    click(cx, window, ("take-back-draft", 0_usize));
    assert!(!spoken(cx, window).contains("not applied yet"));
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());

    connect(cx);
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap();
        window.focus(&view.focus_handle(cx), cx);
    })
    .unwrap();
    press(cx, window, &["l", "delete"]);
    assert!(!spoken(cx, window).contains("not applied yet"));
    assert!(volume_changes(&fixture, "bindDatabase").is_empty());

    draw(cx);
    let service = shop.services[0]["id"].clone();
    let version = shop.databases[1]["version"].as_u64().unwrap();
    shop.databases[1]["version"] = json!(version + 1);
    shop.databases[1]["serviceId"] = service.clone();
    shop.answer(&fixture);
    shop.answer(&fixture);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::new(200, shop.databases[1].clone()),
    );
    click(cx, window, "canvas-deploy");
    let requests = volume_changes(&fixture, "bindDatabase");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].expected_version, Some(version));
    assert_eq!(requests[0].body["serviceId"], service);
    let view = cx.update(|cx| screen.read(cx).view().unwrap().clone());
    cx.update(|cx| {
        assert!(
            view.read(cx)
                .canvas()
                .visible_connections()
                .all(|(_, line)| line.state == ConnectionState::Real)
        );
    });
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
    assert!(
        saves(&fixture)[0]["places"]
            .as_array()
            .unwrap()
            .iter()
            .any(|place| { place["id"] == json!(common::CACHE) && place["kind"] == "database" })
    );
    let saved = saves(&fixture).remove(0);
    shop.places
        .extend(saved["places"].as_array().unwrap().clone());
    shop.answer_lists(&fixture);
    answer_again(&fixture, &shop);
    wait(cx);
    assert!(!spoken(cx, window).contains("New: No saved place"));
}

#[gpui_kit::test]
async fn a_failed_database_read_keeps_the_blocks_and_protects_volumes(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    let free = parsed(&shop.free_volume());
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let orders = block(cx, &screen, "orders");
    let storage = block(cx, &screen, "orders-data");
    let databases = cx.update(|cx| api::live::databases(parsed(LAB), parsed(PROJECT), cx));
    fixture.api.reply(
        "getOpenApi",
        FakeResponse::new(200, common::contract(common::known(""))),
    );
    fixture.api.reply(
        "listDatabases",
        FakeResponse::problem(503, "service_unavailable"),
    );
    cx.update(|cx| databases.update(cx, |databases, cx| databases.reload(cx)));
    settle(cx);

    assert_eq!(block(cx, &screen, "orders"), orders);
    assert_eq!(block(cx, &screen, "orders-data"), storage);
    assert!(spoken(cx, window).contains("Showing the last known databases"));
    let details = choose(cx, window, &screen, Thing::Volume(free));
    assert!(
        details.contains("unknown whether a database uses this volume"),
        "{details}"
    );
    cx.update_window(window, |_, window, _| {
        for action in ["grow", "rename", "remove"] {
            assert_eq!(window.find(action).disabled(), Some(true), "{action}");
        }
    })
    .unwrap();
}

#[gpui_kit::test]
async fn databases_stay_on_the_canvas_when_the_connection_is_lost(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.services.clear();
    shop.volumes.clear();
    shop.routes.clear();
    shop.secrets.clear();
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let orders = block(cx, &screen, "orders");
    fixture.api.disconnect("getMe");
    ask_who(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Showing the last known databases"), "{tree}");
    assert_eq!(block(cx, &screen, "orders"), orders);
}

#[gpui_kit::test]
async fn disconnecting_in_storage_applies_at_once_and_keeps_its_details_open(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let shop = Shop::new(3).with_databases();
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    let orders = parsed(common::ORDERS);
    shop.answer_lists(&fixture);
    choose(cx, window, &screen, Thing::Database(orders));
    shop.answer_lists(&fixture);
    click(cx, window, format!("open-{orders}"));
    cx.update(|cx| {
        assert_eq!(
            shell.read(cx).route(),
            Route::Database(parsed(LAB), parsed(PROJECT), orders)
        );
    });
    let before = volume_changes(&fixture, "listDatabases").len();
    common::choose(cx, window, "database-more", database_words::DISCONNECT);
    fixture.api.reply(
        "bindDatabase",
        FakeResponse::new(200, json!({ "version": 5 })),
    );
    let later = fixture.api.reply_later("listDatabases");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("submit", cx);
    })
    .unwrap();
    for _ in 0..5_000 {
        cx.run_until_parked();
        if volume_changes(&fixture, "listDatabases").len() == before + 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(volume_changes(&fixture, "listDatabases").len(), before + 1);
    let pending = spoken(cx, window);
    assert!(pending.contains("orders"), "{pending}");
    let mut items = shop.databases;
    items[0]["version"] = json!(5);
    items[0]["serviceId"] = Value::Null;
    later.send(FakeResponse::new(
        200,
        json!({ "items": items, "nextCursor": null, "watchCursor": null }),
    ));
    settle(cx);
    assert_eq!(volume_changes(&fixture, "bindDatabase").len(), 1);
    let finished = spoken(cx, window);
    assert!(finished.contains("orders"), "{finished}");
    assert!(finished.contains("Not connected"), "{finished}");
    click(cx, window, "database-more");
    let menu = spoken(cx, window);
    assert!(menu.contains(database_words::DELETE), "{menu}");
    let disconnect = format!(r#""label": "{}""#, database_words::DISCONNECT);
    assert!(!menu.contains(&disconnect), "{menu}");
}
