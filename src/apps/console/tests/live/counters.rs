//! A hostname, a publication and the settings of a machine answer with an ETag
//! of a counter of their own. It says nothing about the version of the route
//! or the machine that they belong to.

use std::sync::{Arc, Mutex};

use canaveral_sdk::testing::{FakeRequest, FakeStream};
use common::{DATABASE, NODE_ONE, click, click_far_in_panel, dialog_open};
use gpui_kit::AnyWindowHandle;
use serde_json::Value;

use super::*;

/// Far above the version of every resource, as after many claims.
const CLAIM: u64 = 900;

struct World {
    routes: Vec<Value>,
    nodes: Vec<Value>,
    claim: u64,
    published: bool,
}

struct Daemon {
    fixture: Fixture,
    world: Arc<Mutex<World>>,
    streams: Vec<FakeStream>,
}

fn page(items: &[Value]) -> FakeResponse {
    FakeResponse::new(200, json!({ "items": items, "nextCursor": null }))
}

fn with_etag(body: Value, version: u64) -> FakeResponse {
    FakeResponse::new(200, body).header("etag", &format!("\"{version}\""))
}

fn resource(items: &[Value], request: &FakeRequest) -> FakeResponse {
    let found = items
        .iter()
        .find(|item| request.path.contains(item["id"].as_str().unwrap()));
    let found = found.expect("a resource of this world").clone();
    let version = found["version"].as_u64().unwrap();
    with_etag(found, version)
}

fn publication(world: &World) -> FakeResponse {
    if world.published {
        let mut body = common::publication();
        body["claimGeneration"] = json!(world.claim);
        return with_etag(body, world.claim);
    }
    FakeResponse::new(
        200,
        json!({ "routeId": DATABASE, "state": "inert", "reason": "publication_required",
                "port": null, "claimGeneration": null }),
    )
}

fn hostname(world: &World, request: &FakeRequest) -> FakeResponse {
    let route = world
        .routes
        .iter()
        .find(|route| request.path.contains(route["id"].as_str().unwrap()));
    let route = route.unwrap();
    let mut body = common::hostname();
    body["routeId"] = route["id"].clone();
    body["hostname"] = route["spec"]["workload"]["config"]["listener"]["hostname"].clone();
    body["generation"] = json!(world.claim);
    with_etag(body, world.claim)
}

impl Daemon {
    fn start() -> Self {
        let fixture = Fixture::signed_in();
        let routes = common::routes()["items"].as_array().unwrap().clone();
        let mut nodes = common::nodes()["items"].as_array().unwrap().clone();
        nodes[0]["version"] = json!(4);
        let world = Arc::new(Mutex::new(World {
            routes,
            nodes,
            claim: CLAIM,
            published: false,
        }));
        let api = &fixture.api;
        macro_rules! answer {
            ($operation:literal, |$world:ident, $request:ident| $answer:expr) => {{
                let world = world.clone();
                api.reply_by($operation, move |$request: &FakeRequest| {
                    #[allow(unused_mut, reason = "not every answer changes the world")]
                    let mut $world = world.lock().unwrap();
                    $answer
                });
            }};
        }
        answer!("listRoutes", |world, _request| page(&world.routes));
        answer!("getRoute", |world, request| resource(
            &world.routes,
            request
        ));
        answer!("listNodes", |world, _request| page(&world.nodes));
        answer!("getNode", |world, request| resource(&world.nodes, request));
        answer!("getHostname", |world, request| hostname(&world, request));
        answer!("verifyHostname", |world, request| {
            world.claim += 1;
            hostname(&world, request)
        });
        answer!("getIngressPublication", |world, _request| publication(
            &world
        ));
        answer!("publishIngress", |world, _request| {
            world.claim += 1;
            world.published = true;
            publication(&world)
        });
        let settings = || with_etag(common::settings(), CLAIM);
        api.reply_by("listNodeSettings", move |_| settings());
        api.reply_by("changeNodeSetting", move |_| settings());
        api.reply_by("getNodeSystem", |_| {
            let report = json!({ "nodeId": common::NODE_ONE, "now": 1, "state": "none" });
            FakeResponse::new(200, report)
        });

        let mut organisation = common::organisations()["items"][0].clone();
        organisation["projectCount"] = json!(1);
        for (operation, item) in [
            ("listOrganisations", organisation),
            ("listProjects", common::project()),
        ] {
            api.reply_by(operation, move |_| page(std::slice::from_ref(&item)));
        }
        for operation in [
            "listServices",
            "listVms",
            "listVolumes",
            "listDatabases",
            "listSecrets",
        ] {
            api.reply_by(operation, |_| page(&[]));
        }
        for (operation, body) in [
            ("getMe", common::operator()),
            ("getProject", common::project()),
            ("listProjectMembers", common::project_members()),
            ("getProjectCanvas", json!({ "places": [] })),
            ("listNodeMetrics", json!({ "nodes": [] })),
            ("getNodeUsage", common::node_usage()),
            ("getNodeDefaults", common::node_defaults()),
            ("listJoinTokens", common::join_tokens()),
            ("getJoinMaterial", common::join_material()),
            ("getControlSet", common::control_set(Value::Null)),
            (
                "getNodeMetrics",
                json!({ "nodeId": NODE_ONE, "now": 1_798_412_345, "state": "none",
                        "reason": "not_measured",
                        "capacity": { "cpuMillicores": 8000, "memoryBytes": 16_u64 << 30 } }),
            ),
            ("listShownApps", common::no_apps(&["Ada Example"])),
            (
                "listSettingChanges",
                json!({ "items": [], "nextCursor": null }),
            ),
        ] {
            api.reply_by(operation, move |_| FakeResponse::new(200, body.clone()));
        }
        let streams = (0..40)
            .map(|index| {
                let stream = api.accept("watchResources");
                stream.send(json!({
                    "version": 1, "type": "checkpoint", "cursor": format!("start-{index}"),
                }));
                stream
            })
            .collect();
        Self {
            fixture,
            world,
            streams,
        }
    }

    fn count(&self, operation: &str) -> usize {
        let requests = self.fixture.api.requests();
        let sent = requests
            .iter()
            .filter(|request| request.operation == operation);
        sent.count()
    }

    /// Someone else changes a resource, and the streams that are open say so.
    fn change(&self, kind: &str, id: &str, change: impl Fn(&mut Value)) {
        let mut world = self.world.lock().unwrap();
        let items = match kind {
            "route" => &mut world.routes,
            _ => &mut world.nodes,
        };
        let item = items.iter_mut().find(|item| item["id"] == id).unwrap();
        change(item);
        let version = item["version"].as_u64().unwrap() + 1;
        item["version"] = json!(version);
        let mut subject = json!({ "kind": kind, "id": id });
        if kind == "route" {
            subject["organisationId"] = json!(LAB);
            subject["projectId"] = json!(PROJECT);
        }
        for stream in self.streams.iter().take(self.count("watchResources")) {
            stream.send(json!({
                "version": 1, "type": "upsert", "cursor": format!("{kind}-{version}"),
                "subject": subject, "resourceVersion": version, "resource": {},
            }));
        }
    }

    /// The new name is on screen within ten seconds, and a list that shows it
    /// was asked no more often than a report allows.
    fn shows(
        &self,
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        (list, name): (&str, &str),
        case: &str,
    ) {
        let before = self.count(list);
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(5));
            advance(cx, 1);
            spoken(cx, window);
        }
        let tree = spoken(cx, window);
        let reads = self.count(list) - before;
        assert!(
            tree.contains(name),
            "{case} lacks {name} after {reads} reads and {} streams: {tree}",
            self.count("watchResources")
        );
        assert!(reads <= 3, "{case} asked {list} {reads} times");
    }
}

fn rename_address(route: &mut Value, name: &str) {
    route["spec"]["name"] = json!(name);
    route["spec"]["workload"]["config"]["listener"]["hostname"] =
        json!(format!("{name}.example.com"));
}

#[gpui_kit::test]
async fn a_claim_does_not_hide_changes_of_its_route(cx: &mut TestAppContext) {
    let daemon = Daemon::start();
    let (window, shell) = open(cx, daemon.fixture.connection()).await;
    settle(cx);
    let id = |text: &str| -> Id { text.parse().unwrap() };
    let (organisation, project) = (id(LAB), id(PROJECT));
    let detail = |route: &str| Route::RouteDetail(organisation, project, id(route));
    let mut round = 0;
    for write in ["nothing", "verifyHostname", "publishIngress"] {
        match write {
            "verifyHostname" => {
                visit(cx, window, &shell, detail(WEB));
                click(cx, window, "verify");
                click(cx, window, "submit");
            }
            "publishIngress" => {
                visit(cx, window, &shell, detail(DATABASE));
                click(cx, window, "publish");
                let binds = cx.update(|cx| {
                    let screens = shell.read(cx).screens();
                    let screen = screens.route(organisation, project, id(DATABASE)).unwrap();
                    let dialog = screen.read(cx).dialog().unwrap();
                    dialog.read(cx).fields()[0].clone()
                });
                retype(cx, window, &binds, &format!("{NODE_ONE}@192.0.2.1"));
                click(cx, window, "submit");
            }
            _ => {}
        }
        if write != "nothing" {
            settle(cx);
            assert_eq!(daemon.count(write), 1);
            assert!(!dialog_open(cx, window));
        }
        for screen in [
            Route::Routes,
            Route::ProjectCanvas(organisation, project),
            Route::Home,
        ] {
            visit(cx, window, &shell, screen);
            advance(cx, 9);
            round += 1;
            let name = format!("renamed-{round}");
            daemon.change("route", WEB, |route| rename_address(route, &name));
            let case = format!("{screen:?} after {write}");
            daemon.shows(cx, window, ("listRoutes", &name), &case);
        }
    }
}

#[gpui_kit::test]
async fn changed_settings_do_not_hide_changes_of_their_machine(cx: &mut TestAppContext) {
    let daemon = Daemon::start();
    let (window, shell) = open(cx, daemon.fixture.connection()).await;
    settle(cx);
    visit(cx, window, &shell, Route::Node(NODE_ONE.parse().unwrap()));
    click_far_in_panel(cx, window, "toggle");
    click_far_in_panel(cx, window, "actions-setting-example.days");
    click(cx, window, "reset-example.days");
    click(cx, window, "submit");
    settle(cx);
    assert_eq!(daemon.count("changeNodeSetting"), 1);
    assert!(!dialog_open(cx, window));
    for (round, screen) in [Route::Nodes, Route::Home].into_iter().enumerate() {
        visit(cx, window, &shell, screen);
        advance(cx, 9);
        let name = format!("Renamed {round}");
        daemon.change("node", NODE_ONE, |node| {
            node["name"] = json!(name);
            // Home names a machine that needs a look.
            node["inventory"]["health"]["healthy"] = json!(false);
        });
        daemon.shows(cx, window, ("listNodes", &name), &format!("{screen:?}"));
    }
}
