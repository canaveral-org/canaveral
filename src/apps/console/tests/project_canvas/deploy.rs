//! Deploy against a fixture that applies writes to its own state.
use super::*;
use canaveral_console::canvas::CanvasEvent;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct World {
    shop: Shop,
    fail: Vec<(&'static str, u16, &'static str)>,
}
type Shared = Arc<Mutex<World>>;

fn page(items: &[Value]) -> FakeResponse {
    FakeResponse::new(
        200,
        json!({ "items": items, "nextCursor": null, "watchCursor": null }),
    )
}
fn last(path: &str) -> String {
    path.split('?')
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned()
}

fn serve(fixture: &Fixture, shop: &Shop) -> Shared {
    let world: Shared = Arc::new(Mutex::new(World {
        shop: shop.clone(),
        fail: vec![],
    }));
    macro_rules! read {
        ($op:literal, $f:ident) => {{
            let w = world.clone();
            fixture
                .api
                .reply_by($op, move |_| page(&w.lock().unwrap().shop.$f));
        }};
    }
    read!("listServices", services);
    read!("listDatabases", databases);
    read!("listVolumes", volumes);
    read!("listRoutes", routes);
    read!("listVms", vms);
    read!("listSecrets", secrets);
    let w = world.clone();
    fixture.api.reply_by("getService", move |r: &FakeRequest| {
        let id = last(&r.path);
        w.lock()
            .unwrap()
            .shop
            .services
            .iter()
            .find(|s| s["id"] == id)
            .map_or_else(
                || FakeResponse::problem(404, "not_found"),
                |s| FakeResponse::new(200, s.clone()),
            )
    });
    fixture.api.reply_by("getServiceMetrics", |_| {
        FakeResponse::problem(404, "not_found")
    });
    fixture
        .api
        .reply_by("getOpenApi", |_| FakeResponse::problem(404, "not_found"));
    fixture
        .api
        .reply_by("getHostname", |_| FakeResponse::problem(404, "not_found"));
    fixture.api.reply_by("listProjectMembers", |_| admin());
    fixture
        .api
        .reply_by("getProject", |_| FakeResponse::new(200, project()));
    let w = world.clone();
    fixture.api.reply_by("getProjectCanvas", move |_| {
        FakeResponse::new(200, json!({ "places": w.lock().unwrap().shop.places }))
    });
    for op in [
        "editService",
        "bindDatabase",
        "editRoute",
        "deleteService",
        "deleteDatabase",
        "deleteVolume",
        "deleteRoute",
        "deleteSecret",
    ] {
        let w = world.clone();
        fixture.api.reply_by(op, move |r: &FakeRequest| {
            let mut w = w.lock().unwrap();
            if let Some(at) = w.fail.iter().position(|(name, ..)| *name == op) {
                let (_, status, code) = w.fail.remove(at);
                return FakeResponse::problem(status, code);
            }
            let id = if op == "bindDatabase" {
                r.path
                    .split('/')
                    .rev()
                    .find(|p| p.len() == 36)
                    .unwrap()
                    .to_owned()
            } else {
                last(&r.path)
            };
            if op == "deleteService" && w.shop.databases.iter().any(|d| d["serviceId"] == id) {
                return FakeResponse::problem(409, "parent_not_empty");
            }
            let list = match op {
                "editService" | "deleteService" => &mut w.shop.services,
                "bindDatabase" | "deleteDatabase" => &mut w.shop.databases,
                "deleteVolume" => &mut w.shop.volumes,
                "deleteSecret" => &mut w.shop.secrets,
                _ => &mut w.shop.routes,
            };
            let Some(at) = list.iter().position(|i| i["id"] == id) else {
                return FakeResponse::problem(404, "not_found");
            };
            if r.expected_version != list[at]["version"].as_u64() {
                return FakeResponse::problem(409, "permanent_version_conflict");
            }
            if op.starts_with("delete") {
                if op == "deleteDatabase" && !list[at]["serviceId"].is_null() {
                    return FakeResponse::problem(409, "parent_not_empty");
                }
                list.remove(at);
                return FakeResponse::new(204, Value::Null);
            }
            let v = list[at]["version"].as_u64().unwrap() + 1;
            list[at]["version"] = json!(v);
            if op == "bindDatabase" {
                list[at]["serviceId"] = r.body["serviceId"].clone();
            } else {
                list[at]["spec"] = r.body["spec"].clone();
            }
            FakeResponse::new(200, list[at].clone())
        });
    }
    world
}

fn writes(fixture: &Fixture) -> Vec<FakeRequest> {
    fixture
        .api
        .requests()
        .into_iter()
        .filter(|request| {
            ["edit", "delete", "bind", "create"]
                .iter()
                .any(|prefix| request.operation.starts_with(prefix))
        })
        .collect()
}

fn operations(fixture: &Fixture) -> Vec<String> {
    writes(fixture)
        .into_iter()
        .map(|request| request.operation.to_string())
        .collect()
}

fn focus(cx: &mut TestAppContext, w: AnyWindowHandle, s: &Entity<ProjectCanvas>) {
    cx.update_window(w, |_, window, cx| {
        let v = s.read(cx).view().unwrap();
        window.focus(&v.focus_handle(cx), cx);
    })
    .unwrap();
}
fn select(
    cx: &mut TestAppContext,
    f: &Fixture,
    w: AnyWindowHandle,
    s: &Entity<ProjectCanvas>,
    thing: Thing,
) {
    f.answer_empty_history();
    choose(cx, w, s, thing);
    focus(cx, w, s);
}
fn remove(
    cx: &mut TestAppContext,
    f: &Fixture,
    w: AnyWindowHandle,
    s: &Entity<ProjectCanvas>,
    thing: Thing,
    name: &str,
) {
    select(cx, f, w, s, thing);
    cx.update(|cx| {
        let v = s.read(cx).view().unwrap().clone();
        v.update(cx, |v, cx| {
            let id = v.selection().next().unwrap();
            cx.emit(CanvasEvent::Remove(id));
        })
    });
    settle(cx);
    type_name_to_remove(cx, w, name);
    click(cx, w, "submit");
}
fn disconnect_orders(
    cx: &mut TestAppContext,
    f: &Fixture,
    w: AnyWindowHandle,
    s: &Entity<ProjectCanvas>,
) {
    let orders: Id = parsed(common::ORDERS);
    select(cx, f, w, s, Thing::Database(orders));
    click(cx, w, format!("disconnect-{orders}"));
    click(cx, w, "submit");
}
fn deploy_bar(cx: &mut TestAppContext, w: AnyWindowHandle) {
    cx.update_window(w, |_, window, cx| {
        window.render_frame(cx);
        window.click("canvas-deploy", cx);
    })
    .unwrap();
}
fn read_project(cx: &mut TestAppContext, screen: &Entity<ProjectCanvas>) {
    reload(cx, screen);
    cx.update(|cx| api::live::reload_databases(parsed(LAB), parsed(PROJECT), cx));
    settle(cx);
}
fn linked(names: &[&'static str]) -> Shop {
    let mut shop = Shop::new(0);
    for n in names {
        shop.service(n, 1);
    }
    shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([{ "name": "API_HOST", "value": "api.cvl" }, { "name": "REGION", "value": "west" }]);
    shop
}
fn service_in(shop: &Shop, i: usize) -> Thing {
    Thing::Service(parsed(shop.services[i]["id"].as_str().unwrap()))
}
fn unlink(
    cx: &mut TestAppContext,
    f: &Fixture,
    w: AnyWindowHandle,
    s: &Entity<ProjectCanvas>,
    source: Thing,
) {
    select(cx, f, w, s, source);
    press(cx, w, &["l", "backspace"]);
}

#[gpui_kit::test]
async fn removals_wait_until_every_service_has_let_go(cx: &mut TestAppContext) {
    for succeeds in [false, true] {
        let fixture = Fixture::signed_in();
        let shop = linked(&["web", "api"]);
        let world = serve(&fixture, &shop);
        let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
        unlink(cx, &fixture, window, &screen, service_in(&shop, 0));
        remove(cx, &fixture, window, &screen, service_in(&shop, 1), "api");
        if !succeeds {
            let held = fixture.api.reply_later("editService");
            deploy_bar(cx, window);
            wait_for_operation(cx, &fixture, "editService");
            assert_eq!(operations(&fixture), ["editService"]);
            held.send(FakeResponse::problem(409, "permanent_busy"));
        } else {
            deploy_bar(cx, window);
        }
        settle(cx);
        if succeeds {
            assert_eq!(operations(&fixture), ["editService", "deleteService"]);
            assert_eq!(world.lock().unwrap().shop.services.len(), 1);
        } else {
            assert_eq!(operations(&fixture), ["editService"]);
            let text = spoken(cx, window);
            assert!(text.contains("api stays: web still uses it"), "{text}");
        }
    }
}

async fn disconnect_and_remove(cx: &mut TestAppContext, removing_database: bool) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    let _world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    disconnect_orders(cx, &fixture, window, &screen);
    let (thing, name, operation) = if removing_database {
        (
            Thing::Database(parsed(common::ORDERS)),
            "orders",
            "deleteDatabase",
        )
    } else {
        (web(), "web", "deleteService")
    };
    remove(cx, &fixture, window, &screen, thing, name);
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["bindDatabase", operation]);
    let requests = writes(&fixture);
    if removing_database {
        assert_eq!(
            requests[1].expected_version,
            requests[0].expected_version.map(|version| version + 1)
        );
    }
}

#[gpui_kit::test]
async fn disconnect_releases_the_service(cx: &mut TestAppContext) {
    disconnect_and_remove(cx, false).await;
}

#[gpui_kit::test]
async fn disconnect_releases_the_database_and_carries_its_version(cx: &mut TestAppContext) {
    disconnect_and_remove(cx, true).await;
}

#[gpui_kit::test]
async fn taking_back_a_failed_deploy_cannot_dispatch_any_kind_of_removal(cx: &mut TestAppContext) {
    for take_all in [false, true] {
        for kind in ["database", "service", "volume", "address", "secret"] {
            let fixture = Fixture::signed_in();
            let mut shop = Shop::new(5).with_databases().with_secrets();
            let volume = shop.free_volume();
            shop.volumes.last_mut().unwrap()["spec"]["name"] = json!("spare-data");
            let address = parsed(shop.routes[0]["id"].as_str().unwrap());
            let mut spare = web();
            if kind == "service" {
                spare = Thing::Service(parsed(&shop.service("spare", 1)));
            }
            let world = serve(&fixture, &shop);
            let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
            let (thing, name, failed) = match kind {
                "database" => {
                    disconnect_orders(cx, &fixture, window, &screen);
                    (
                        Thing::Database(parsed(common::ORDERS)),
                        "orders",
                        "bindDatabase",
                    )
                }
                "service" => (spare, "spare", "deleteService"),
                "volume" => (Thing::Volume(parsed(&volume)), "spare-data", "deleteVolume"),
                "address" => (Thing::Route(address), "shop.example.com", "deleteRoute"),
                "secret" => (
                    Thing::Secret(parsed(common::MAIL_KEY)),
                    "mail-key",
                    "deleteSecret",
                ),
                _ => unreachable!(),
            };
            remove(cx, &fixture, window, &screen, thing, name);
            world.lock().unwrap().fail = vec![(failed, 409, "permanent_busy")];
            deploy_bar(cx, window);
            settle(cx);
            assert_eq!(operations(&fixture), [failed], "{kind}");
            click(cx, window, "review");
            let before_take_back = fixture.api.requests().len();
            if take_all {
                click(cx, window, "take-back");
            } else {
                click_within(
                    cx,
                    window,
                    ("review-group", 0usize),
                    ("take-back-draft", 0usize),
                );
            }
            settle(cx);
            assert_eq!(
                fixture.api.requests().len(),
                before_take_back,
                "{kind}, take all = {take_all}"
            );
            read_project(cx, &screen);
            assert_eq!(
                operations(&fixture),
                [failed],
                "{kind}, take all = {take_all}"
            );
        }
    }
}

#[gpui_kit::test]
async fn taking_back_a_removal_restores_its_paused_settings(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, service_in(&shop, 0));
    remove(cx, &fixture, window, &screen, service_in(&shop, 0), "web");
    world.lock().unwrap().fail = vec![("deleteService", 409, "permanent_busy")];
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService"]);
    click(cx, window, "review");
    click_within(
        cx,
        window,
        ("review-group", 0usize),
        ("take-back-draft", 1usize),
    );
    click(cx, window, "not-yet");
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService"]);
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService", "editService"]);
}

#[gpui_kit::test]
async fn after_a_partial_failure_only_the_named_failed_change_is_left_to_deploy(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    for name in ["worker", "api", "spare"] {
        shop.service(name, 1);
    }
    let count = shop.services.len();
    shop.services[count - 3]["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([{ "name": "API_HOST", "value": "api.cvl" }]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, service_in(&shop, count - 3));
    disconnect_orders(cx, &fixture, window, &screen);
    remove(
        cx,
        &fixture,
        window,
        &screen,
        Thing::Database(parsed(common::CACHE)),
        "cache",
    );
    remove(
        cx,
        &fixture,
        window,
        &screen,
        service_in(&shop, count - 1),
        "spare",
    );
    world.lock().unwrap().fail = vec![("bindDatabase", 409, "permanent_busy")];
    deploy_bar(cx, window);
    settle(cx);
    let bar = spoken(cx, window);
    assert!(bar.contains("3 of 4 changes are applied."), "{bar}");
    assert!(
        bar.contains("orders: Earlier work on this has not finished."),
        "{bar}"
    );
    assert!(bar.contains("Deploy again"), "{bar}");
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(
        review.contains("orders: Earlier work on this has not finished."),
        "{review}"
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("review-group", 1usize)).is_none());
    })
    .unwrap();
    click(cx, window, "not-yet");
    let before = operations(&fixture).len();
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(&operations(&fixture)[before..], ["bindDatabase"]);
}

#[gpui_kit::test]
async fn a_disappeared_service_keeps_its_name_in_the_waiting_reason(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, service_in(&shop, 0));
    world.lock().unwrap().shop.services.remove(0);
    read_project(cx, &screen);
    let text = spoken(cx, window);
    assert!(
        text.contains("web: What this change was for is not here any more."),
        "{text}"
    );
    assert!(operations(&fixture).is_empty());
}

#[gpui_kit::test]
async fn lost_removal_and_binding_answers_read_the_project_before_any_retry(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    let spare = Thing::Service(parsed(&shop.service("spare", 1)));
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    disconnect_orders(cx, &fixture, window, &screen);
    remove(cx, &fixture, window, &screen, spare, "spare");
    for operation in ["bindDatabase", "deleteService"] {
        fixture.api.disconnect(operation);
        fixture.api.disconnect(operation);
    }
    {
        let mut world = world.lock().unwrap();
        world.shop.databases[0]["serviceId"] = Value::Null;
        world.shop.databases[0]["version"] = json!(5);
        world.shop.services.pop();
    }
    deploy_bar(cx, window);
    settle(cx);
    assert!(operations(&fixture).iter().any(|op| op == "bindDatabase"));
    assert!(operations(&fixture).iter().any(|op| op == "deleteService"));
    let text = spoken(cx, window);
    assert!(!text.contains("Deploy again"), "{text}");
    let requests = fixture.api.requests();
    for resource in ["listDatabases", "listServices"] {
        let write = requests
            .iter()
            .position(|request| request.operation == "bindDatabase")
            .unwrap();
        assert!(requests
            .iter()
            .skip(write + 1)
            .any(|request| request.operation == resource));
    }
}

#[gpui_kit::test]
async fn all_canvas_details_share_the_same_width_at_the_normal_window_size(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{px, size, VisualTestContext};

    let fixture = Fixture::signed_in();
    let shop = Shop::new(12).with_databases().with_secrets();
    let _world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for width in [1058., 1440.] {
        VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(690.)));
        for thing in [
            Thing::Volume(parsed(&id(0x3c, 3))),
            Thing::Route(parsed(&id(0x6d, 1))),
            Thing::Secret(parsed(common::MAIL_KEY)),
            Thing::Database(parsed(common::ORDERS)),
            web(),
        ] {
            select(cx, &fixture, window, &screen, thing);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let panel = if thing == web() {
                    "service-panel"
                } else {
                    "details"
                };
                let width = window.find(panel).bounds().size.width;
                assert_eq!(width, px(520.), "{thing:?}");
            })
            .unwrap();
        }
    }
}

#[gpui_kit::test]
async fn a_volume_waits_for_its_mount_to_be_confirmed_gone(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.routes.clear();
    let volume = Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap()));
    let name = shop.volumes[0]["spec"]["name"].as_str().unwrap().to_owned();
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    select(cx, &fixture, window, &screen, volume);
    press(cx, window, &["l", "delete"]);
    assert!(spoken(cx, window).contains("1 change is not applied yet."));
    choose(cx, window, &screen, volume);
    click(cx, window, "remove");
    type_name_to_remove(cx, window, &name);
    click(cx, window, "submit");
    world.lock().unwrap().fail = vec![("editService", 409, "permanent_busy")];
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["editService"]);
    let text = spoken(cx, window);
    assert!(
        text.contains(&format!("{name} stays: web still uses it")),
        "{text}"
    );
}

#[gpui_kit::test]
async fn a_secret_waits_for_every_reader_even_if_another_is_removed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(5).with_secrets();
    shop.routes.clear();
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for index in 0..2 {
        let name = shop.services[index]["spec"]["name"].as_str().unwrap();
        remove(
            cx,
            &fixture,
            window,
            &screen,
            service_in(&shop, index),
            name,
        );
    }
    remove(
        cx,
        &fixture,
        window,
        &screen,
        Thing::Secret(parsed(common::DATABASE_PASSWORD)),
        "database-password",
    );
    world.lock().unwrap().fail = vec![("deleteService", 409, "permanent_busy")];
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService", "deleteService"]);
    assert_eq!(
        world.lock().unwrap().shop.services.len(),
        shop.services.len() - 1
    );
    let text = spoken(cx, window);
    assert!(text.contains("database-password stays:"), "{text}");
}
