//! Applying a stack: what is sent for a plan, and what a run does when the
//! project moves under it.

use canaveral_sdk::{
    stack::{
        read, resource_id, stack_id, Action, ApplyFailure, Choices, Done, File, Kind, StackProject,
    },
    testing::{FakeApi, FakeRequest, FakeResponse},
    Uuid,
};
use serde_json::{json, Value};

const ORGANISATION: Uuid = Uuid::from_u128(1);
const PROJECT: Uuid = Uuid::from_u128(2);
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn shop() -> File {
    read(&format!(
        r#"stack: shop
services:
  web:
    architecture: aarch64
    containers:
      web:
        image: ghcr.io/example/web:1.4@{DIGEST}
        memory: 256MiB
        ports: {{ http: 8080 }}
routes:
  site: {{ tcp: 8443, to: web/http, audience: mesh-only }}
"#
    ))
    .unwrap()
}

fn owner() -> Value {
    json!({"kind": "stack", "id": stack_id(PROJECT, "shop")})
}

fn id(kind: Kind, name: &str, attempt: u32) -> Uuid {
    resource_id(stack_id(PROJECT, "shop"), kind, name, attempt)
}

/// A resource as the API lists it, from the body that creates it.
fn resource(id: Uuid, version: u64, body: &Value) -> Value {
    json!({
        "id": id, "version": version, "generation": 1, "state": "desired",
        "managedBy": body["manager"], "drift": null, "conditions": [], "spec": body["spec"],
    })
}

struct Fixture {
    api: FakeApi,
}

impl Fixture {
    fn new() -> Self {
        Self {
            api: FakeApi::new(),
        }
    }

    fn lists(&self, services: Vec<Value>, routes: Vec<Value>) {
        for (operation, items) in [
            ("listServices", services),
            ("listRoutes", routes),
            ("listVolumes", Vec::new()),
        ] {
            let page = json!({"items": items, "nextCursor": null, "watchCursor": null});
            self.api.reply(operation, FakeResponse::new(200, page));
        }
    }

    async fn project(&self, services: Vec<Value>, routes: Vec<Value>) -> StackProject {
        let contract = json!({"components": {"schemas": {"RegistryImageRef": {}}}});
        self.api
            .reply("getOpenApi", FakeResponse::new(200, contract));
        self.lists(services, routes);
        let client = self.api.client();
        client.stack_project(ORGANISATION, PROJECT).await.unwrap()
    }

    /// The changes that were sent, without the reads.
    fn sent(&self) -> Vec<FakeRequest> {
        let mut requests = self.api.requests();
        requests.retain(|request| request.operation_id.is_some());
        requests
    }
}

async fn apply(on: &StackProject, file: &File) -> (Vec<Done>, Result<(), ApplyFailure>) {
    let plan = on.plan(file, &Choices::default());
    assert!(plan.ready(), "{:#?}", plan.blockers);
    let mut done = Vec::new();
    let result = on
        .apply(file, &plan, |change| done.push(change.clone()))
        .await;
    (done, result.map_err(|error| error.cause))
}

/// The bodies that create the stack, as a first run sends them.
async fn created() -> (Value, Value) {
    let fixture = Fixture::new();
    let on = fixture.project(vec![], vec![]).await;
    for operation in ["createService", "createRoute"] {
        let answer = FakeResponse::new(201, json!({"version": 1}));
        fixture.api.reply(operation, answer);
    }
    let (done, result) = apply(&on, &shop()).await;
    result.unwrap();
    assert_eq!(done.len(), 2);
    let sent = fixture.sent();
    (sent[0].body.clone(), sent[1].body.clone())
}

#[tokio::test]
async fn a_new_stack_is_created_in_the_order_of_its_references() {
    let (service, route) = created().await;
    assert_eq!(service["manager"], owner());
    assert_eq!(service["spec"]["name"], "web");
    assert_eq!(
        service["spec"]["workload"]["config"]["containers"][0]["image"],
        json!({
            "registry": "ghcr.io", "repository": "example/web", "tag": "1.4", "digest": DIGEST,
        })
    );
    assert_eq!(
        route["spec"]["workload"]["config"],
        json!({
            "listener": {"kind": "tcp", "port": 8443},
            "backend": {
                "kind": "service", "serviceId": id(Kind::Service, "web", 0), "port": "http",
            },
            "audience": "mesh_only",
        })
    );

    // What was sent reads back as what the file says.
    let fixture = Fixture::new();
    let services = vec![resource(id(Kind::Service, "web", 0), 1, &service)];
    let routes = vec![resource(id(Kind::Route, "site", 0), 1, &route)];
    let on = fixture.project(services, routes).await;
    let plan = on.plan(&shop(), &Choices::default());
    assert!(plan.matches(), "{plan:#?}");
}

#[tokio::test]
async fn a_name_that_was_deleted_before_gets_the_next_id() {
    let fixture = Fixture::new();
    let on = fixture.project(vec![], vec![]).await;
    let taken = || FakeResponse::problem(409, "already_exists");
    fixture.api.reply("createService", taken());
    fixture
        .api
        .reply("getService", FakeResponse::problem(404, "not_found"));
    // The next one is in use, but a person gave it another name.
    fixture.api.reply("createService", taken());
    let other = json!({"spec": {"name": "old-web"}});
    fixture
        .api
        .reply("getService", FakeResponse::new(200, other));
    for operation in ["createService", "createRoute"] {
        let answer = FakeResponse::new(201, json!({"version": 1}));
        fixture.api.reply(operation, answer);
    }
    let (done, result) = apply(&on, &shop()).await;
    result.unwrap();
    assert_eq!(done[0].id, id(Kind::Service, "web", 2));
    let route = &fixture.sent()[3].body;
    assert_eq!(
        route["spec"]["workload"]["config"]["backend"]["serviceId"],
        json!(done[0].id)
    );
}

#[tokio::test]
async fn two_runs_at_once_do_not_create_a_service_twice() {
    let fixture = Fixture::new();
    let on = fixture.project(vec![], vec![]).await;
    fixture.api.reply(
        "createService",
        FakeResponse::problem(409, "already_exists"),
    );
    let same = json!({"spec": {"name": "web"}});
    fixture
        .api
        .reply("getService", FakeResponse::new(200, same));
    let (done, result) = apply(&on, &shop()).await;
    assert!(matches!(result, Err(ApplyFailure::Changed)), "{result:?}");
    assert!(done.is_empty() && fixture.sent().len() == 1);
}

/// A stack that runs with one replica more than the file has.
async fn scaled() -> (Value, Value) {
    let (mut service, route) = created().await;
    service["spec"]["workload"]["config"]["replicas"] = json!(2);
    (
        resource(id(Kind::Service, "web", 0), 3, &service),
        resource(id(Kind::Route, "site", 0), 3, &route),
    )
}

#[tokio::test]
async fn a_report_from_a_host_does_not_stop_a_run_and_a_person_does() {
    let (service, route) = scaled().await;
    let conflict = || FakeResponse::problem(412, "version_conflict");
    let at = |version: u64| {
        let mut service = service.clone();
        service["version"] = json!(version);
        service["conditions"] = json!([{"type": "not_ready"}]);
        service
    };

    let fixture = Fixture::new();
    let on = fixture.project(vec![at(3)], vec![route.clone()]).await;
    fixture.api.reply("editService", conflict());
    fixture.lists(vec![at(7)], vec![route.clone()]);
    fixture
        .api
        .reply("editService", FakeResponse::new(200, json!({"version": 8})));
    apply(&on, &shop()).await.1.unwrap();
    let versions: Vec<_> = fixture
        .sent()
        .iter()
        .map(|sent| sent.expected_version)
        .collect();
    assert_eq!(versions, [Some(3), Some(7)]);

    let fixture = Fixture::new();
    let on = fixture.project(vec![at(3)], vec![route.clone()]).await;
    fixture.api.reply("editService", conflict());
    let mut edited = at(7);
    edited["spec"]["workload"]["config"]["replicas"] = json!(5);
    edited["drift"] = json!({"kind": "direct"});
    fixture.lists(vec![edited], vec![route.clone()]);
    let (_, result) = apply(&on, &shop()).await;
    assert!(matches!(result, Err(ApplyFailure::Changed)), "{result:?}");
    assert_eq!(fixture.sent().len(), 1);
}

/// The project has a service that the file does not have.
async fn with_leftover(fixture: &Fixture) -> StackProject {
    let (mut service, route) = created().await;
    let kept = resource(id(Kind::Service, "web", 0), 3, &service);
    service["spec"]["name"] = json!("old");
    let old = resource(id(Kind::Service, "old", 0), 3, &service);
    let route = resource(id(Kind::Route, "site", 0), 3, &route);
    fixture.project(vec![kept, old], vec![route]).await
}

#[tokio::test(start_paused = true)]
async fn a_removal_releases_waits_and_deletes() {
    let fixture = Fixture::new();
    let on = with_leftover(&fixture).await;
    let released = FakeResponse::new(200, json!({"version": 4}));
    fixture.api.reply("manageService", released);
    for _ in 0..3 {
        let busy = FakeResponse::problem(409, "permanent_busy");
        fixture.api.reply("deleteService", busy);
    }
    let deleting = FakeResponse::new(200, json!({"version": 5}));
    fixture.api.reply("deleteService", deleting);
    let (done, result) = apply(&on, &shop()).await;
    result.unwrap();
    assert_eq!((done.len(), done[0].action), (1, Action::Remove));
    let sent = fixture.sent();
    assert_eq!(sent[0].body, json!({"manager": {"kind": "direct"}}));
    assert_eq!(sent.len(), 5);
    assert!(sent[1..]
        .iter()
        .all(|request| request.expected_version == Some(4)));
}

#[tokio::test]
async fn a_refused_deletion_leaves_the_resource_with_its_stack() {
    let fixture = Fixture::new();
    let on = with_leftover(&fixture).await;
    for version in [4, 5] {
        let answer = FakeResponse::new(200, json!({"version": version}));
        fixture.api.reply("manageService", answer);
    }
    let refused = FakeResponse::problem(409, "database_bound");
    fixture.api.reply("deleteService", refused);
    let (done, result) = apply(&on, &shop()).await;
    assert!(matches!(result, Err(ApplyFailure::Api(_))), "{result:?}");
    assert!(done.is_empty());
    let sent = fixture.sent();
    assert_eq!(sent[2].body, json!({"manager": owner()}));
    assert_eq!(sent[2].expected_version, Some(4));
}

#[tokio::test]
async fn a_plan_with_blockers_or_for_another_stack_changes_nothing() {
    let fixture = Fixture::new();
    let on = fixture.project(vec![], vec![]).await;
    let choices = Choices {
        delete_volumes: ["typo".to_owned()].into(),
        ..Choices::default()
    };
    let blocked = on.plan(&shop(), &choices);
    let mut other = shop();
    other.stack.name = "store".into();
    let foreign = on.plan(&other, &Choices::default());
    for plan in [blocked, foreign] {
        let error = on.apply(&shop(), &plan, |_| ()).await.unwrap_err();
        assert!(matches!(error.cause, ApplyFailure::Refused), "{error}");
    }
    assert!(fixture.sent().is_empty());
}
