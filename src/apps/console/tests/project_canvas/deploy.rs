//! Deploy against a fixture that applies writes to its own state.
use super::*;
use canaveral_console::canvas::CanvasEvent;
use std::sync::{Arc, Mutex};

#[path = "generated.rs"]
mod generated;

type AfterWrite = (&'static str, fn(&mut Shop));

#[derive(Default)]
struct World {
    shop: Shop,
    fail: Vec<(&'static str, u16, &'static str)>,
    after: Vec<AfterWrite>,
    slow: bool,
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
        ..World::default()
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
    let w = world.clone();
    fixture.api.reply_by("getHostname", move |request| {
        let id = last(&request.path);
        let world = w.lock().unwrap();
        let route = world.shop.routes.iter().find(|route| route["id"] == id);
        let Some(route) = route else { return FakeResponse::problem(404, "not_found") };
        FakeResponse::new(200, json!({
            "routeId": route["id"], "hostname": route["spec"]["workload"]["config"]["listener"]["hostname"],
            "generation": 1, "state": "active", "verification": null,
            "txtName": "_canaveral.example.com", "txtValue": "proof-example-1",
            "nodes": [NODE_ONE], "readyNodes": [NODE_ONE],
            "certificate": { "state": "ready", "expiresAt": 1_796_515_200,
                             "failureReason": null, "lastAttemptAt": null,
                             "wrappingKeyIssue": null },
        }))
    });
    fixture.api.reply_by("listProjectMembers", |_| admin());
    // The panel of a service reads this again while it is on screen.
    fixture.api.reply_by("listServiceVersions", |_| {
        FakeResponse::new(
            200,
            json!({ "generation": 3, "wasReady": false, "versions": [] }),
        )
    });
    fixture.api.reply_by("listShownApps", |_| {
        FakeResponse::new(200, common::no_apps(&["Ada Example"]))
    });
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
            respond(&mut w.lock().unwrap(), op, r)
        });
    }
    world
}

/// Opens the canvas on what [`serve`] answers, so every read sees the writes.
async fn on_canvas(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    _: &Shop,
    members: FakeResponse,
) -> (AnyWindowHandle, Entity<Shell>, Entity<ProjectCanvas>) {
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    show_canvas(cx, fixture, members, window, shell)
}

/// Apply the API's own rules even if a test delays delivery of the answer.
fn respond(w: &mut World, op: &str, r: &FakeRequest) -> FakeResponse {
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
    if op == "deleteService"
        && (w.shop.databases.iter().any(|d| d["serviceId"] == id)
            || w.shop
                .routes
                .iter()
                .any(|route| route["spec"]["workload"]["config"]["backend"]["serviceId"] == id))
    {
        return FakeResponse::problem(409, "parent_not_empty");
    }
    if op == "deleteVolume"
        && w.shop.services.iter().any(|service| {
            service["spec"]["workload"]["config"]["containers"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|container| container["volumes"].as_array().into_iter().flatten())
                .any(|mount| mount["id"] == id)
        })
    {
        return FakeResponse::problem(409, "volume_writer_busy");
    }
    let slow = w.slow;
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
    assert!(!is_leaving(&list[at]), "{op} was sent twice for {id}");
    if r.expected_version != list[at]["version"].as_u64() {
        return FakeResponse::problem(412, "version_conflict");
    }
    if op.starts_with("delete") {
        if op == "deleteDatabase" && !list[at]["serviceId"].is_null() {
            return FakeResponse::problem(409, "parent_not_empty");
        }
        if op == "deleteVolume" && list[at]["observed"]["attached"] == true {
            return FakeResponse::problem(409, "volume_writer_busy");
        }
        // Only a database with a server of its own takes time to go.
        let server = op == "deleteDatabase" && list[at]["runtime"].is_object();
        if slow && (server || matches!(op, "deleteService" | "deleteVolume")) {
            leave(&mut list[at]);
        } else {
            list.remove(at);
        }
        return FakeResponse::new(204, Value::Null);
    }
    let v = list[at]["version"].as_u64().unwrap() + 1;
    list[at]["version"] = json!(v);
    if op == "bindDatabase" {
        list[at]["serviceId"] = r.body["serviceId"].clone();
    } else {
        list[at]["spec"] = r.body["spec"].clone();
    }
    let result = list[at].clone();
    if let Some(at) = w.after.iter().position(|(name, _)| *name == op) {
        let (_, after) = w.after.remove(at);
        after(&mut w.shop);
    }
    FakeResponse::new(200, result)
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
/// Marks what a machine still has to remove. The runtime of a database says so.
fn leave(one: &mut Value) {
    one["version"] = json!(one["version"].as_u64().unwrap() + 1);
    let part = match one["runtime"].is_object() {
        true => &mut one["runtime"],
        false => one,
    };
    part["state"] = json!("deleting");
}

pub(crate) fn is_leaving(one: &Value) -> bool {
    one["state"] == "deleting" || one["runtime"]["state"] == "deleting"
}

fn remove(
    cx: &mut TestAppContext,
    f: &Fixture,
    w: AnyWindowHandle,
    s: &Entity<ProjectCanvas>,
    thing: Thing,
    name: &str,
) {
    name_to_remove(cx, f, w, s, thing, name);
    click(cx, w, "submit");
}
/// Asks to remove `thing` and types its name, without confirming it.
fn name_to_remove(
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
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let title = window.find("canvas-changes-title").bounds();
        let details = window.find("review").bounds();
        assert!(
            title.right() < details.left(),
            "{title:?} overlaps {details:?}"
        );
    })
    .unwrap();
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
async fn two_things_with_one_reason_share_a_line(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let volumes = ["first-data", "second-data"].map(|name| {
        let id = shop.free_volume();
        shop.volumes.last_mut().unwrap()["spec"]["name"] = json!(name);
        (Thing::Volume(parsed(&id)), name)
    });
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for (volume, name) in volumes {
        remove(cx, &fixture, window, &screen, volume, name);
    }
    world.lock().unwrap().fail = vec![("deleteVolume", 409, "permanent_busy"); 2];
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteVolume", "deleteVolume"]);
    let text = spoken(cx, window);
    assert!(text.contains("first-data, second-data: "), "{text}");
    assert!(!text.contains("first-data: "), "{text}");
    assert!(!text.contains("finished. second-data: "), "{text}");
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
        assert!(
            requests
                .iter()
                .skip(write + 1)
                .any(|request| request.operation == resource)
        );
    }
}

#[gpui_kit::test]
async fn all_canvas_details_share_the_same_width_at_the_normal_window_size(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{VisualTestContext, px, size};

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

fn waiting_text(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    common::said_aloud(cx, window).join(" ")
}

fn circular_shop(names: &[&'static str]) -> Shop {
    let mut shop = Shop::new(0);
    for name in names {
        shop.service(name, 1);
    }
    for (index, service) in shop.services.iter_mut().enumerate() {
        let host = format!("{}.cvl", names[(index + 1) % names.len()]);
        service["spec"]["workload"]["config"]["containers"][0]["environment"] =
            json!([{ "name": "PEER", "value": host }]);
    }
    shop
}

#[gpui_kit::test]
async fn a_three_service_cycle_is_removed_in_one_deploy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let names = ["web", "api", "mailer"];
    let shop = circular_shop(&names);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for (index, name) in names.into_iter().enumerate() {
        remove(
            cx,
            &fixture,
            window,
            &screen,
            service_in(&shop, index),
            name,
        );
    }
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(
        operations(&fixture),
        ["deleteService", "deleteService", "deleteService"]
    );
    assert!(world.lock().unwrap().shop.services.is_empty());
    assert!(!waiting_text(cx, window).contains("not applied yet"));
}

#[gpui_kit::test]
async fn a_refusal_in_a_cycle_leaves_only_the_named_refused_removal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let names = ["web", "api"];
    let shop = circular_shop(&names);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for (index, name) in names.into_iter().enumerate() {
        remove(
            cx,
            &fixture,
            window,
            &screen,
            service_in(&shop, index),
            name,
        );
    }
    world.lock().unwrap().fail = vec![("deleteService", 409, "permanent_busy")];
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService", "deleteService"]);
    let kept = world.lock().unwrap().shop.services[0]["spec"]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let bar = waiting_text(cx, window);
    assert!(bar.contains("1 of 2 changes are applied."), "{bar}");
    assert!(bar.contains(&format!("{kept}:")), "{bar}");
}

async fn late_volume(cx: &mut TestAppContext, with_service: bool, unrelated_change: bool) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.routes.clear();
    let volume = Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap()));
    let name = shop.volumes[0]["spec"]["name"].as_str().unwrap().to_owned();
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    gpui_kit::VisualTestContext::from_window(window, cx)
        .simulate_resize(gpui_kit::size(gpui_kit::px(1058.), gpui_kit::px(690.)));
    select(cx, &fixture, window, &screen, volume);
    press(cx, window, &["l", "delete"]);
    if with_service {
        remove(cx, &fixture, window, &screen, web(), "web");
    }
    choose(cx, window, &screen, volume);
    click(cx, window, "remove");
    type_name_to_remove(cx, window, &name);
    click(cx, window, "submit");
    let draft = spoken(cx, window);
    assert!(draft.contains("Waiting for you"), "{draft}");
    let draft_bar = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find("canvas-changes").bounds()
        })
        .unwrap();
    deploy_bar(cx, window);
    settle(cx);
    let first = if with_service {
        "deleteService"
    } else {
        "editService"
    };
    assert_eq!(operations(&fixture), [first]);
    let bar = waiting_text(cx, window);
    assert!(
        bar.contains(&format!("Waiting until the machine lets go of {name}.")),
        "{bar}"
    );
    assert!(spoken(cx, window).contains("Waiting for machine"));
    cx.update_window(window, |_, window, cx| {
        use gpui_kit::px;

        window.render_frame(cx);
        let changes = window.find("canvas-changes").bounds();
        let title = window.find("canvas-changes-title").bounds();
        let pencil = window.find("canvas-change-icon").bounds();
        let actions = window.find("canvas-actions").bounds();
        let details = window.find("review").bounds();
        assert!(
            changes.size.width > draft_bar.size.width,
            "{changes:?} did not grow from {draft_bar:?}"
        );
        assert!(
            changes.right() <= actions.left() || changes.bottom() <= actions.top(),
            "{changes:?} overlaps {actions:?}"
        );
        assert!(title.size.height <= px(40.5), "{title:?} exceeds two lines");
        assert!(
            (pencil.top() - title.top()).abs() <= px(4.),
            "{pencil:?} does not align with {title:?}"
        );
        assert!((changes.center().y - details.center().y).abs() <= px(0.5));
    })
    .unwrap();
    {
        let mut world = world.lock().unwrap();
        let volume = &mut world.shop.volumes[0];
        volume["observed"]["attached"] = json!(false);
        volume["version"] = json!(2);
        if unrelated_change {
            volume["spec"]["name"] = json!("renamed-by-someone-else");
        }
    }
    read_project(cx, &screen);
    if unrelated_change {
        assert_eq!(operations(&fixture), [first]);
        let bar = waiting_text(cx, window);
        assert!(bar.contains("Someone else changed this"), "{bar}");
        assert!(spoken(cx, window).contains("Needs your choice"));
        assert!(!bar.contains("Waiting until the machine"), "{bar}");
    } else {
        assert_eq!(operations(&fixture), [first, "deleteVolume"]);
        assert_eq!(writes(&fixture)[1].expected_version, Some(2));
        let bar = waiting_text(cx, window);
        assert!(!bar.contains("not applied yet"), "{bar}");
    }
}

#[gpui_kit::test]
async fn a_late_volume_release_uses_the_reported_version(cx: &mut TestAppContext) {
    late_volume(cx, false, false).await;
}

#[gpui_kit::test]
async fn a_service_and_its_volume_are_removed_in_one_deploy(cx: &mut TestAppContext) {
    late_volume(cx, true, false).await;
}

#[gpui_kit::test]
async fn a_late_volume_with_an_unrelated_change_stays_in_conflict(cx: &mut TestAppContext) {
    late_volume(cx, false, true).await;
}

#[gpui_kit::test]
async fn a_volume_can_be_taken_back_after_the_machine_wait_expires(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    shop.routes.clear();
    let volume = Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap()));
    let name = shop.volumes[0]["spec"]["name"].as_str().unwrap().to_owned();
    let _world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    select(cx, &fixture, window, &screen, volume);
    press(cx, window, &["l", "delete"]);
    choose(cx, window, &screen, volume);
    click(cx, window, "remove");
    type_name_to_remove(cx, window, &name);
    click(cx, window, "submit");
    deploy_bar(cx, window);
    settle(cx);
    assert!(waiting_text(cx, window).contains("Waiting until the machine lets go"));
    for _ in 0..3 {
        fixture.answer_me();
        fixture.answer_projects();
        fixture.answer_organisations();
    }
    cx.executor().advance_clock(Duration::from_secs(31));
    settle(cx);
    let text = waiting_text(cx, window);
    assert!(
        text.contains("The machine is still holding this volume"),
        "{text}"
    );
    assert!(!text.contains("changes are being applied"), "{text}");
    click(cx, window, "review");
    click(cx, window, "take-back");
    assert_eq!(operations(&fixture), ["editService"]);
    assert!(!waiting_text(cx, window).contains("not applied yet"));
}

fn restore_database_binding(shop: &mut Shop) {
    shop.databases[0]["serviceId"] = shop.services[0]["id"].clone();
    shop.databases[0]["version"] = json!(6);
}

fn change_database_binding(shop: &mut Shop) {
    shop.databases[0]["serviceId"] = shop.services.last().unwrap()["id"].clone();
    shop.databases[0]["version"] = json!(6);
}

async fn binding_reversed(cx: &mut TestAppContext, after: fn(&mut Shop)) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    shop.service("api", 1);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    disconnect_orders(cx, &fixture, window, &screen);
    remove(
        cx,
        &fixture,
        window,
        &screen,
        Thing::Database(parsed(common::ORDERS)),
        "orders",
    );
    world.lock().unwrap().after.push(("bindDatabase", after));
    deploy_bar(cx, window);
    settle(cx);
    let bar = waiting_text(cx, window);
    assert!(bar.contains("orders: Someone else changed this"), "{bar}");
    assert!(
        !bar.contains("being applied") && !bar.contains("Waiting to confirm"),
        "{bar}"
    );
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(review.contains("Keep my draft"), "{review}");
    click(cx, window, "take-back");
    assert_eq!(operations(&fixture), ["bindDatabase"]);
    assert!(!waiting_text(cx, window).contains("not applied yet"));
}

#[gpui_kit::test]
async fn the_same_database_binding_can_be_restored_by_someone_else(cx: &mut TestAppContext) {
    binding_reversed(cx, restore_database_binding).await;
}

#[gpui_kit::test]
async fn a_different_database_binding_can_arrive_before_the_read(cx: &mut TestAppContext) {
    binding_reversed(cx, change_database_binding).await;
}

#[gpui_kit::test]
async fn an_undone_variable_is_a_conflict_before_its_target_can_be_removed(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, web());
    remove(cx, &fixture, window, &screen, service_in(&shop, 1), "api");
    world.lock().unwrap().after.push(("editService", |shop| {
        shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] =
            json!([{ "name": "API_HOST", "value": "api.cvl" }]);
        shop.services[0]["version"] = json!(9);
    }));
    deploy_bar(cx, window);
    settle(cx);
    let bar = waiting_text(cx, window);
    assert!(bar.contains("web: Someone else changed this"), "{bar}");
    assert!(!bar.contains("Waiting to confirm"), "{bar}");
    assert_eq!(operations(&fixture), ["editService"]);
    click(cx, window, "review");
    let review = spoken(cx, window);
    assert!(
        review.contains("Keep mine") && review.contains("API_HOST"),
        "{review}"
    );
    click(cx, window, "take-back");
    assert!(!waiting_text(cx, window).contains("not applied yet"));
}

#[gpui_kit::test]
async fn an_address_reset_before_the_read_can_be_taken_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3);
    let address = parsed(shop.routes[0]["id"].as_str().unwrap());
    shop.routes[0]["spec"]["workload"]["config"]["backend"] =
        json!({ "kind": "environment", "requestId": PROJECT, "port": 8000 });
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    select(cx, &fixture, window, &screen, Thing::Route(address));
    press(cx, window, &["c", "right", "enter"]);
    click(cx, window, "submit");
    world.lock().unwrap().after.push(("editRoute", |shop| {
        shop.routes[0]["spec"]["workload"]["config"]["backend"] =
            json!({ "kind": "environment", "requestId": PROJECT, "port": 8000 });
        shop.routes[0]["version"] = json!(8);
    }));
    deploy_bar(cx, window);
    settle(cx);
    let bar = waiting_text(cx, window);
    assert!(
        bar.contains("shop.example.com: Someone else changed this"),
        "{bar}"
    );
    assert!(!bar.contains("Waiting to confirm"), "{bar}");
    click(cx, window, "review");
    click(cx, window, "take-back");
    assert_eq!(operations(&fixture), ["editRoute"]);
}

#[gpui_kit::test]
async fn our_own_removal_clears_the_drafts_of_that_service(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, web());
    remove(cx, &fixture, window, &screen, web(), "web");
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService"]);
    assert_eq!(world.lock().unwrap().shop.services.len(), 1);
    let text = waiting_text(cx, window);
    assert!(
        !text.contains("not applied yet") && !text.contains("not here any more"),
        "{text}"
    );
}

#[gpui_kit::test]
async fn filling_the_missing_named_variable_replaces_the_incomplete_draft(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let record = json!({
        "organisation": LAB, "project": PROJECT, "service": shop.services[0]["id"],
        "fields": [], "byName": true, "missingFields": ["/workload/config/containers/main/environment/REGION"],
    });
    let profile = fixture.folder().join("profiles/default");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(
        profile.join(format!("console-drafts-{}-{PROJECT}", common::ADA)),
        format!("service-edit {record}\n"),
    )
    .unwrap();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    settle(cx);
    fixture.answer_projects();
    visit(cx, window, &shell, canvas_route());
    settle(cx);
    let screen = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(parsed(LAB), parsed(PROJECT))
            .unwrap()
            .clone()
    });
    assert!(waiting_text(cx, window).contains("The value was not kept. Fill it in again."));
    select(cx, &fixture, window, &screen, web());
    click(cx, window, "Variables");
    common::click_far_in_panel(cx, window, "edit-variables");
    let mut spec = shop.services[0]["spec"].clone();
    spec["workload"]["config"]["containers"][0]["environment"][1]["value"] = json!("north");
    press(cx, window, &["secondary-a"]);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input(&spec.to_string(), cx);
    })
    .unwrap();
    click(cx, window, "submit");
    let bar = waiting_text(cx, window);
    assert!(bar.contains("1 change is not applied yet"), "{bar}");
    assert!(!bar.contains("Fill it in again"), "{bar}");
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["editService"]);
    assert_eq!(
        world.lock().unwrap().shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"]
            [1]["value"],
        "north"
    );
}

fn stage_removal_while_sending(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    screen: &Entity<ProjectCanvas>,
) {
    fixture.answer_empty_history();
    cx.update(|cx| screen.update(cx, |screen, cx| screen.select(web(), cx)));
    cx.update_window(window, |_, window, cx| {
        let view = screen.read(cx).view().unwrap().clone();
        window.focus(&view.focus_handle(cx), cx);
        view.update(cx, |view, cx| {
            let id = view.selection().next().unwrap();
            cx.emit(CanvasEvent::Remove(id));
        });
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..4 {
        cx.run_until_parked();
        if common::focused(cx, window) == "Type the name to confirm" {
            break;
        }
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press("tab", cx);
        })
        .unwrap();
    }
    assert_eq!(common::focused(cx, window), "Type the name to confirm");
    cx.update_window(window, |_, window, cx| {
        window.input("web", cx);
        window.render_frame(cx);
        window.click("submit", cx);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn an_edit_already_on_its_way_rebases_our_own_removal_even_after_a_new_canvas(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    unlink(cx, &fixture, window, &screen, web());
    let hold = fixture.api.reply_later("editService");
    deploy_bar(cx, window);
    wait_for_operation(cx, &fixture, "editService");
    stage_removal_while_sending(cx, &fixture, window, &screen);

    // Replacing the Canvas entity drops the view observer, but the SDK still
    // receives the answer for this account.
    drop(screen);
    fixture.answer_me();
    fixture.answer_projects();
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.go_to(
                Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2))),
                window,
                cx,
            );
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let mut done = shop.services[0].clone();
    done["version"] = json!(2);
    done["spec"]["workload"]["config"]["containers"][0]["environment"] =
        json!([{ "name": "REGION", "value": "west" }]);
    world.lock().unwrap().shop.services[0] = done.clone();
    hold.send(FakeResponse::new(200, done));
    settle(cx);
    fixture.answer_me();
    fixture.answer_projects();
    visit(cx, window, &shell, canvas_route());
    settle(cx);
    let text = waiting_text(cx, window);
    assert!(!text.contains("Someone else changed this"), "{text}");
    assert_eq!(operations(&fixture), ["editService"]);
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["editService", "deleteService"]);
    assert_eq!(writes(&fixture)[1].expected_version, Some(2));
}

#[gpui_kit::test]
async fn a_read_after_the_deadline_can_still_reveal_an_undone_binding(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    disconnect_orders(cx, &fixture, window, &screen);
    let write = fixture.api.reply_later("bindDatabase");
    deploy_bar(cx, window);
    wait_for_operation(cx, &fixture, "bindDatabase");
    let read = fixture.api.reply_later("listDatabases");
    let mut confirmed = shop.databases[0].clone();
    confirmed["version"] = json!(5);
    confirmed["serviceId"] = Value::Null;
    write.send(FakeResponse::new(200, confirmed));
    for _ in 0..50 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(1));
    }
    for _ in 0..3 {
        fixture.answer_me();
        fixture.answer_projects();
        fixture.answer_organisations();
    }
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    let bar = waiting_text(cx, window);
    assert!(
        bar.contains("The change was not confirmed in a read"),
        "{bar}"
    );
    assert!(!bar.contains("Waiting to confirm"), "{bar}");
    shop.databases[0]["version"] = json!(6);
    world.lock().unwrap().shop.databases = shop.databases.clone();
    read.send(page(&shop.databases));
    settle(cx);
    let bar = waiting_text(cx, window);
    assert!(bar.contains("orders: Someone else changed this"), "{bar}");
    assert_eq!(operations(&fixture), ["bindDatabase"]);
}

fn pass_time(cx: &mut TestAppContext, fixture: &Fixture, seconds: u64) {
    for _ in 0..4 {
        fixture.answer_me();
        fixture.answer_projects();
        fixture.answer_organisations();
    }
    cx.executor().advance_clock(Duration::from_secs(seconds));
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn each_removal_in_a_chain_gets_time_to_finish(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = circular_shop(&["web", "api", "front"]);
    shop.services[0]["spec"]["workload"]["config"]["containers"][0]["environment"] = json!([]);
    let world = serve(&fixture, &shop);
    world.lock().unwrap().slow = true;
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    for (index, name) in ["web", "api", "front"].into_iter().enumerate() {
        remove(
            cx,
            &fixture,
            window,
            &screen,
            service_in(&shop, index),
            name,
        );
    }
    deploy_bar(cx, window);
    settle(cx);
    for (index, name) in ["api", "front", "web"].into_iter().enumerate() {
        assert_eq!(operations(&fixture), vec!["deleteService"; index + 1]);
        assert!(world.lock().unwrap().shop.services.iter().any(|resource| {
            resource["spec"]["name"] == name && resource["state"] == "deleting"
        }));
        pass_time(cx, &fixture, 20);
        world
            .lock()
            .unwrap()
            .shop
            .services
            .retain(|one| one["state"] != "deleting");
        read_project(cx, &screen);
    }
    assert!(world.lock().unwrap().shop.services.is_empty());
    assert!(!spoken(cx, window).contains("Still being removed"));
}

#[gpui_kit::test]
async fn our_slow_removal_cannot_be_retried_or_taken_back(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    world.lock().unwrap().slow = true;
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    remove(cx, &fixture, window, &screen, web(), "web");
    deploy_bar(cx, window);
    settle(cx);
    pass_time(cx, &fixture, 31);
    read_project(cx, &screen);
    let status = waiting_text(cx, window);
    assert!(status.contains("Still being removed"), "{status}");
    assert!(!status.contains("Someone else changed this"), "{status}");
    let canvas = spoken(cx, window);
    assert!(canvas.contains("Being applied"), "{canvas}");
    assert!(!canvas.contains("Could not be applied"), "{canvas}");
    click(cx, window, "review");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("take-back-draft", 0_usize)).is_none());
        assert_eq!(window.find("apply").disabled(), Some(true));
        assert_eq!(window.find("take-back").disabled(), Some(true));
    })
    .unwrap();
    click(cx, window, "not-yet");
    let prior = screen.downgrade();
    drop(screen);
    fixture.answer_me();
    fixture.answer_projects();
    visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2))),
    );
    fixture.answer_me();
    fixture.answer_projects();
    visit(cx, window, &shell, canvas_route());
    let screen = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(parsed(LAB), parsed(PROJECT))
            .unwrap()
            .clone()
    });
    assert!(prior.upgrade().is_none());
    let status = waiting_text(cx, window);
    assert!(status.contains("Still being removed"), "{status}");
    assert!(!status.contains("Someone else changed this"), "{status}");
    assert_eq!(operations(&fixture), ["deleteService"]);
    world
        .lock()
        .unwrap()
        .shop
        .services
        .retain(|one| one["state"] != "deleting");
    read_project(cx, &screen);
    assert!(!spoken(cx, window).contains("Still being removed"));
    assert_eq!(operations(&fixture), ["deleteService"]);
}

/// Goes to another screen while an answer is still on its way.
fn go_while_waiting(
    cx: &mut TestAppContext,
    fixture: &Fixture,
    window: AnyWindowHandle,
    shell: &Entity<Shell>,
    route: Route,
) {
    fixture.answer_me();
    fixture.answer_projects();
    cx.update_window(window, |_, window, cx| {
        shell.update(cx, |shell, cx| shell.go_to(route, window, cx));
        window.render_frame(cx);
    })
    .unwrap();
    for _ in 0..50 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn other_canvas() -> Route {
    Route::ProjectCanvas(parsed(LAB), parsed(&id(0x9b, 2)))
}

fn is_still_being_removed(cx: &mut TestAppContext, window: AnyWindowHandle) {
    let status = waiting_text(cx, window);
    assert!(status.contains("Still being removed"), "{status}");
    assert!(!status.contains("Someone else changed this"), "{status}");
}

#[gpui_kit::test]
async fn our_removal_of_a_database_stays_ours_when_its_list_comes_late(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(3).with_databases();
    shop.routes.clear();
    shop.databases[0]["serviceId"] = Value::Null;
    let world = serve(&fixture, &shop);
    world.lock().unwrap().slow = true;
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    let orders = Thing::Database(parsed(common::ORDERS));
    remove(cx, &fixture, window, &screen, orders, "orders");
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteDatabase"]);
    drop(screen);
    go_while_waiting(cx, &fixture, window, &shell, other_canvas());
    settle(cx);

    let late = fixture.api.reply_later("listDatabases");
    go_while_waiting(cx, &fixture, window, &shell, canvas_route());
    let databases = world.lock().unwrap().shop.databases.clone();
    assert!(databases.iter().any(is_leaving));
    late.send(page(&databases));
    settle(cx);
    is_still_being_removed(cx, window);
    assert_eq!(operations(&fixture), ["deleteDatabase"]);
}

#[gpui_kit::test]
async fn our_removal_stays_ours_when_its_answer_comes_after_we_left(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, shell, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    cx.update(|cx| Session::global(cx).update(cx, |session, _| session.follow_places()));
    remove(cx, &fixture, window, &screen, web(), "web");
    let answer = fixture.api.reply_later("deleteService");
    deploy_bar(cx, window);
    wait_for_operation(cx, &fixture, "deleteService");
    drop(screen);
    go_while_waiting(cx, &fixture, window, &shell, other_canvas());

    // Back before the answer, when the list knows of the removal already.
    leave(&mut world.lock().unwrap().shop.services[0]);
    go_while_waiting(cx, &fixture, window, &shell, canvas_route());
    answer.send(FakeResponse::new(204, Value::Null));
    settle(cx);
    let screen = cx.update(|cx| {
        let screens = shell.read(cx).screens();
        let screen = screens.project_canvas(parsed(LAB), parsed(PROJECT));
        screen.unwrap().clone()
    });
    read_project(cx, &screen);
    is_still_being_removed(cx, window);
    assert_eq!(operations(&fixture), ["deleteService"]);
}

#[gpui_kit::test]
async fn a_volume_report_does_not_invalidate_a_confirmed_removal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let mut shop = Shop::new(0);
    let id = shop.free_volume();
    let volume = &mut shop.volumes[0];
    volume["spec"]["name"] = json!("spare-data");
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    remove(
        cx,
        &fixture,
        window,
        &screen,
        Thing::Volume(parsed(&id)),
        "spare-data",
    );
    {
        let volume = &mut world.lock().unwrap().shop.volumes[0];
        volume["version"] = json!(volume["version"].as_u64().unwrap() + 1);
        volume["usage"] = common::filling_volumes(96 << 20, 1)["items"][0]["usage"].clone();
    }
    read_project(cx, &screen);
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteVolume"]);
    assert!(world.lock().unwrap().shop.volumes.is_empty());
}

#[gpui_kit::test]
async fn a_connection_added_during_deploy_prevents_the_removal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api", "front"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, web());
    remove(cx, &fixture, window, &screen, service_in(&shop, 1), "api");
    world.lock().unwrap().after.push(("editService", |shop| {
        let front = &mut shop.services[2];
        front["version"] = json!(front["version"].as_u64().unwrap() + 1);
        front["spec"]["workload"]["config"]["containers"][0]["environment"] =
            json!([{ "name": "PEER", "value": "api.cvl" }]);
    }));
    deploy_bar(cx, window);
    settle(cx);
    read_project(cx, &screen);
    assert_eq!(operations(&fixture), ["editService"]);
    let status = waiting_text(cx, window);
    assert!(
        status.contains("api stays: front still uses it"),
        "{status}"
    );
}

#[gpui_kit::test]
async fn a_removal_by_someone_else_during_deploy_is_not_sent_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, web());
    remove(cx, &fixture, window, &screen, service_in(&shop, 1), "api");
    world.lock().unwrap().after.push(("editService", |shop| {
        shop.services
            .retain(|service| service["spec"]["name"] != "api");
    }));
    deploy_bar(cx, window);
    settle(cx);
    read_project(cx, &screen);
    assert_eq!(operations(&fixture), ["editService"]);
    assert!(!waiting_text(cx, window).contains("api was removed"));
}

#[gpui_kit::test]
async fn a_late_undone_volume_edit_keeps_a_conflict_after_timeout_or_take_back(
    cx: &mut TestAppContext,
) {
    for take_back in [false, true] {
        let fixture = Fixture::signed_in();
        let mut shop = Shop::new(3);
        shop.routes.clear();
        let volume = Thing::Volume(parsed(shop.volumes[0]["id"].as_str().unwrap()));
        let world = serve(&fixture, &shop);
        let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
        select(cx, &fixture, window, &screen, volume);
        press(cx, window, &["l", "delete"]);
        remove(cx, &fixture, window, &screen, volume, "web-data");
        let reply = fixture.api.reply_later("editService");
        deploy_bar(cx, window);
        wait_for_operation(cx, &fixture, "editService");
        if take_back {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("review", cx);
                window.render_frame(cx);
                window.click("take-back", cx);
            })
            .unwrap();
            cx.run_until_parked();
        } else {
            pass_time(cx, &fixture, 35);
        }
        let answer = {
            let mut world = world.lock().unwrap();
            let saved = respond(&mut world, "editService", &writes(&fixture)[0]);
            let current = &mut world.shop.services[0];
            current["version"] = json!(current["version"].as_u64().unwrap() + 1);
            current["spec"] = shop.services[0]["spec"].clone();
            saved
        };
        reply.send(answer);
        settle(cx);
        read_project(cx, &screen);
        assert_eq!(
            operations(&fixture),
            ["editService"],
            "take back {take_back}"
        );
        let status = waiting_text(cx, window);
        assert!(status.contains("Someone else changed this"), "{status}");
        assert!(!status.contains("Waiting to confirm"), "{status}");
    }
}

#[gpui_kit::test]
async fn only_a_change_that_someone_made_questions_a_confirmed_removal(cx: &mut TestAppContext) {
    for (while_confirming, changed) in [(true, false), (false, false), (true, true), (false, true)]
    {
        let fixture = Fixture::signed_in();
        let shop = linked(&["web", "api"]);
        let world = serve(&fixture, &shop);
        let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
        let report = || {
            let web = &mut world.lock().unwrap().shop.services[0];
            web["version"] = json!(web["version"].as_u64().unwrap() + 1);
            web["observed"][0]["restarts"] = json!(1);
            if changed {
                web["generation"] = json!(2);
                web["spec"]["workload"]["config"]["replicas"] = json!(2);
            }
        };
        if while_confirming {
            name_to_remove(cx, &fixture, window, &screen, web(), "web");
            report();
            read_project(cx, &screen);
            click(cx, window, "submit");
        } else {
            remove(cx, &fixture, window, &screen, web(), "web");
            report();
            read_project(cx, &screen);
        }
        let case = format!("while confirming {while_confirming}, changed {changed}");
        if changed {
            assert!(operations(&fixture).is_empty(), "{case}");
            if !while_confirming {
                let text = waiting_text(cx, window);
                assert!(text.contains("Someone else changed this"), "{case}: {text}");
            }
            continue;
        }
        let text = waiting_text(cx, window);
        assert!(
            !text.contains("Someone else changed this"),
            "{case}: {text}"
        );
        deploy_bar(cx, window);
        settle(cx);
        assert_eq!(operations(&fixture), ["deleteService"], "{case}");
        assert_eq!(writes(&fixture)[0].expected_version, Some(2), "{case}");
    }
}

#[gpui_kit::test]
async fn a_report_on_the_way_does_not_refuse_a_removal(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    remove(cx, &fixture, window, &screen, web(), "web");
    world.lock().unwrap().shop.services[0]["version"] = json!(2);
    deploy_bar(cx, window);
    settle(cx);
    assert_eq!(operations(&fixture), ["deleteService", "deleteService"]);
    assert_eq!(writes(&fixture)[1].expected_version, Some(2));
    assert_eq!(world.lock().unwrap().shop.services.len(), 1);
}

fn wait_for_lists(cx: &mut TestAppContext, fixture: &Fixture, count: usize) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        let requests = fixture.api.requests();
        let lists = requests
            .iter()
            .filter(|request| request.operation == "listServices");
        if lists.count() >= count {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the services were not listed {count} times");
}

#[gpui_kit::test]
async fn a_list_from_before_a_lost_answer_does_not_end_the_deploy(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    let shop = linked(&["web", "api"]);
    let _world = serve(&fixture, &shop);
    let (window, _, screen) = on_canvas(cx, &fixture, &shop, admin()).await;
    unlink(cx, &fixture, window, &screen, web());
    let lists = |fixture: &Fixture| {
        let requests = fixture.api.requests();
        let lists = requests
            .iter()
            .filter(|request| request.operation == "listServices");
        lists.count()
    };
    let before = lists(&fixture);
    let early = fixture.api.reply_later("listServices");
    let asked = fixture.api.reply_later("listServices");
    cx.update(|cx| {
        let things = screen.read(cx).things().clone();
        things.update(cx, |things, cx| things.reload(cx));
    });
    wait_for_lists(cx, &fixture, before + 1);
    fixture.api.disconnect("editService");
    fixture.api.disconnect("editService");
    deploy_bar(cx, window);
    for _ in 0..5_000 {
        cx.run_until_parked();
        if operations(&fixture).len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(operations(&fixture), ["editService", "editService"]);
    std::thread::sleep(Duration::from_millis(50));
    cx.run_until_parked();

    early.send(page(&shop.services));
    wait_for_lists(cx, &fixture, before + 2);
    let text = waiting_text(cx, window);
    assert!(!text.contains("changes are applied"), "{text}");
    asked.send(page(&shop.services));
    settle(cx);
    let text = waiting_text(cx, window);
    assert!(text.contains("0 of 1 changes are applied"), "{text}");
}
