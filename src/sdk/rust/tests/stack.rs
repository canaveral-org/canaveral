//! Applying a stack: what is sent for a plan, and what a run does when the
//! project moves under it.

use canaveral_sdk::{
    Uuid,
    stack::{
        Action, ApplyFailure, Choices, Done, File, Finish, Kind, Reason, StackProject, read,
        resource_id, stack_id,
    },
    testing::{FakeApi, FakeRequest, FakeResponse},
};
use serde_json::{Value, json};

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
        for _ in &routes {
            let free = FakeResponse::new(200, json!({"state": "inert"}));
            self.api.reply("getIngressPublication", free);
        }
        self.project_with(services, routes).await
    }

    /// For a test that says itself whether the routes are published.
    async fn project_with(&self, services: Vec<Value>, routes: Vec<Value>) -> StackProject {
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

#[tokio::test(start_paused = true)]
async fn a_busy_replay_keeps_the_operation_and_a_version_conflict_stays_unknown() {
    let (service, route) = scaled().await;
    for (status, code, recovers) in [
        (409, "permanent_busy", true),
        (409, "permanent_busy", false),
        (412, "version_conflict", false),
    ] {
        let fixture = Fixture::new();
        let on = fixture
            .project(vec![service.clone()], vec![route.clone()])
            .await;
        fixture
            .api
            .reply("editService", FakeResponse::problem(503, "unavailable"));
        fixture
            .api
            .reply("editService", FakeResponse::problem(status, code));
        if recovers {
            fixture
                .api
                .reply("editService", FakeResponse::new(200, json!({"version": 4})));
        } else if status == 409 {
            fixture
                .api
                .reply("editService", FakeResponse::problem(status, code));
        }
        let (_, result) = apply(&on, &shop()).await;
        if recovers {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            let ApplyFailure::Api(canaveral_sdk::Error::UncertainMutation(unknown)) = error else {
                panic!("an earlier edit may have applied: {error:?}");
            };
            assert_eq!(
                unknown.cause.code().map(canaveral_sdk::ErrorCode::as_str),
                Some(code)
            );
            assert_eq!(unknown.operation_id, fixture.sent()[0].operation_id);
        }
        let sent = fixture.sent();
        assert_eq!(sent.len(), if status == 409 { 3 } else { 2 });
        assert!(sent[0].operation_id.is_some());
        assert!(sent.iter().all(|request| request == &sent[0]));
    }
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
    assert!(
        sent[1..]
            .iter()
            .all(|request| request.expected_version == Some(4))
    );
}

/// The next run cannot know why nobody manages it, so the error says that it
/// has to be named.
#[tokio::test(start_paused = true)]
async fn a_removal_that_was_begun_is_finished_when_it_is_named() {
    let fixture = Fixture::new();
    let on = with_leftover(&fixture).await;
    let released = FakeResponse::new(200, json!({"version": 4}));
    fixture.api.reply("manageService", released);
    fixture.api.disconnect("deleteService");
    fixture
        .api
        .reply("deleteService", FakeResponse::problem(503, "unavailable"));
    let plan = on.plan(&shop(), &Choices::default());
    let error = on.apply(&shop(), &plan, |_| ()).await.unwrap_err();
    assert_eq!(error.released, Some(Finish::ByName));

    let (service, route) = created().await;
    let mut old = service.clone();
    old["spec"]["name"] = json!("old");
    old["manager"] = json!({"kind": "direct"});
    let services = vec![
        resource(id(Kind::Service, "web", 0), 3, &service),
        resource(id(Kind::Service, "old", 0), 4, &old),
    ];
    let routes = vec![resource(id(Kind::Route, "site", 0), 3, &route)];
    let fixture = Fixture::new();
    let on = fixture.project(services, routes).await;
    assert!(on.plan(&shop(), &Choices::default()).matches());
    let choices = Choices {
        remove: ["service/old".parse().unwrap()].into(),
        ..Choices::default()
    };
    let plan = on.plan(&shop(), &choices);
    // It was nobody's before, so a refusal leaves it that way.
    let refused = FakeResponse::problem(409, "database_bound");
    fixture.api.reply("deleteService", refused);
    on.apply(&shop(), &plan, |_| ()).await.unwrap_err();
    let deleting = FakeResponse::new(200, json!({"version": 5}));
    fixture.api.reply("deleteService", deleting);
    on.apply(&shop(), &plan, |_| ()).await.unwrap();
    let sent = fixture.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|sent| sent.expected_version == Some(4)));
}

/// The stack runs with half the memory that the file has.
async fn small(fixture: &Fixture) -> (StackProject, Value, Value) {
    let (mut service, route) = created().await;
    let container = &mut service["spec"]["workload"]["config"]["containers"][0];
    container["resources"]["memoryBytes"] = json!(128 << 20);
    let service = resource(id(Kind::Service, "web", 0), 3, &service);
    let route = resource(id(Kind::Route, "site", 0), 3, &route);
    let on = fixture.project(vec![service.clone()], vec![route.clone()]);
    (on.await, service, route)
}

#[tokio::test(start_paused = true)]
async fn a_service_stops_changes_and_starts_when_its_size_changes() {
    let fixture = Fixture::new();
    let (on, mut service, route) = small(&fixture).await;
    let answer = |version: u64| FakeResponse::new(200, json!({"version": version}));
    fixture.api.reply("editService", answer(4));
    // Its replicas are still stopping, and say so.
    let busy = FakeResponse::problem(409, "permanent_busy");
    fixture.api.reply("editService", busy);
    let conflict = FakeResponse::problem(412, "version_conflict");
    fixture.api.reply("editService", conflict);
    service["version"] = json!(6);
    service["spec"]["workload"]["config"]["stopped"] = json!(true);
    fixture.lists(vec![service], vec![route]);
    fixture.api.reply("editService", answer(7));
    let (done, result) = apply(&on, &shop()).await;
    result.unwrap();
    assert_eq!(done.len(), 1);
    let sent = fixture.sent();
    let stop = &sent[0].body;
    assert_eq!(stop["manager"], owner());
    assert_eq!(stop["spec"]["workload"]["config"], json!({"stopped": true}));
    let versions: Vec<_> = sent.iter().map(|sent| sent.expected_version).collect();
    assert_eq!(versions, [Some(3), Some(4), Some(4), Some(6)]);
    let config = &sent[3].body["spec"]["workload"]["config"];
    assert_eq!(config["stopped"], Value::Null);
    let resources = &config["containers"][0]["resources"];
    assert_eq!(resources["memoryBytes"], 256 << 20);
}

#[tokio::test(start_paused = true)]
async fn a_service_that_cannot_change_runs_as_before_again() {
    let fixture = Fixture::new();
    let (on, ..) = small(&fixture).await;
    let answer = |version: u64| FakeResponse::new(200, json!({"version": version}));
    fixture.api.reply("editService", answer(4));
    let refused = FakeResponse::problem(409, "quota_exceeded");
    fixture.api.reply("editService", refused);
    fixture.api.reply("editService", answer(5));
    let (_, result) = apply(&on, &shop()).await;
    assert!(matches!(result, Err(ApplyFailure::Api(_))), "{result:?}");
    let sent = fixture.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[2].body["spec"],
        json!({"workload": {"config": {"stopped": null}}})
    );
}

/// Nobody should walk away from an app that is down without knowing it.
#[tokio::test(start_paused = true)]
async fn an_error_says_when_the_service_may_be_stopped() {
    let answer = |version: u64| FakeResponse::new(200, json!({"version": version}));
    let refused = || FakeResponse::problem(409, "quota_exceeded");
    // The stop, the change and the start of the old version.
    for (answers, stopped) in [
        (vec![refused()], false),
        (vec![answer(4), refused(), answer(5)], false),
        (vec![answer(4), refused(), refused()], true),
    ] {
        let fixture = Fixture::new();
        let (on, ..) = small(&fixture).await;
        for answer in answers {
            fixture.api.reply("editService", answer);
        }
        let plan = on.plan(&shop(), &Choices::default());
        let error = on.apply(&shop(), &plan, |_| ()).await.unwrap_err();
        assert_eq!(error.stopped, stopped, "{error:?}");
    }

    // A run before this one stopped it, so this one has nothing to undo.
    let (_, mut service, route) = small(&Fixture::new()).await;
    service["spec"]["workload"]["config"]["stopped"] = json!(true);
    // That is known also when a file cannot hold the other settings.
    let mut other = service.clone();
    other["spec"]["workload"]["config"]["newSetting"] = json!(1);
    for (service, replaces) in [(service, false), (other, true)] {
        let fixture = Fixture::new();
        let on = fixture.project(vec![service], vec![route.clone()]).await;
        fixture.api.reply("editService", refused());
        let plan = on.plan(&shop(), &Choices::default());
        assert_eq!(plan.steps[0].replaces.is_some(), replaces);
        assert!(!plan.steps[0].stops);
        let error = on.apply(&shop(), &plan, |_| ()).await.unwrap_err();
        assert!(error.stopped);
        assert_eq!(fixture.sent().len(), 1);
    }
}

/// An app with a volume, or without one, as its data is no longer wanted.
fn notes(size: Option<&str>) -> File {
    let mount = size.map_or("", |_| "        volumes: { uploads: /data }\n");
    let volumes = size.map_or(String::new(), |size| {
        format!("volumes:\n  uploads: {{ size: {size} }}\n")
    });
    read(&format!(
        "stack: shop\nservices:\n  web:\n    architecture: aarch64\n    containers:\n      web:\n        \
         image: ghcr.io/example/web:1.4@{DIGEST}\n        memory: 256MiB\n{mount}{volumes}"
    ))
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_volume_is_created_grown_and_adopted_and_its_data_deleted_only_by_name() {
    async fn project(fixture: &Fixture, volumes: Vec<Value>, services: Vec<Value>) -> StackProject {
        let contract = json!({"components": {"schemas": {
            "RegistryImageRef": {},
            "VolumeSpec": {"properties": {"name": {}}},
            "VolumeResource": {"properties": {"managedBy": {}}},
        }}});
        let api = &fixture.api;
        api.reply("getOpenApi", FakeResponse::new(200, contract));
        for (operation, items) in [
            ("listServices", services),
            ("listRoutes", vec![]),
            ("listVolumes", volumes),
        ] {
            let page = json!({"items": items, "nextCursor": null, "watchCursor": null});
            api.reply(operation, FakeResponse::new(200, page));
        }
        let client = api.client();
        client.stack_project(ORGANISATION, PROJECT).await.unwrap()
    }
    let answer = |status, version: u64| FakeResponse::new(status, json!({"version": version}));

    // The volume comes first, because the service refers to it.
    let fixture = Fixture::new();
    let on = project(&fixture, vec![], vec![]).await;
    fixture.api.reply("createVolume", answer(201, 1));
    fixture.api.reply("createService", answer(201, 1));
    let (_, result) = apply(&on, &notes(Some("1GiB"))).await;
    result.unwrap();
    let sent = fixture.sent();
    assert_eq!(
        sent[0].body,
        json!({
            "name": "uploads", "sizeBytes": 1 << 30, "placement": {"kind": "scheduled"},
            "manager": owner(),
        })
    );
    let uploads = id(Kind::Volume, "uploads", 0);
    let config = &sent[1].body["spec"]["workload"]["config"];
    assert_eq!(config["containers"][0]["volumes"][0]["id"], json!(uploads));

    let service = resource(id(Kind::Service, "web", 0), 3, &sent[1].body);
    let volume = |manager: Value| {
        let spec =
            json!({"name": "uploads", "sizeBytes": 1 << 30, "placement": {"kind": "scheduled"}});
        resource(uploads, 3, &json!({"spec": spec, "manager": manager}))
    };
    let fixture = Fixture::new();
    let on = project(&fixture, vec![volume(owner())], vec![service.clone()]).await;
    assert!(on.plan(&notes(Some("1GiB")), &Choices::default()).matches());
    // A host that works on it at that moment is waited for.
    let busy = FakeResponse::problem(409, "volume_writer_busy");
    fixture.api.reply("editVolume", busy);
    fixture.api.reply("editVolume", answer(200, 4));
    let (_, result) = apply(&on, &notes(Some("2GiB"))).await;
    result.unwrap();
    let sent = fixture.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].body,
        json!({"sizeBytes": 2_u64 << 30, "manager": owner()})
    );

    // One that a person made is taken over as it is.
    let fixture = Fixture::new();
    let direct = volume(json!({"kind": "direct"}));
    let on = project(&fixture, vec![direct], vec![service.clone()]).await;
    let choices = Choices {
        take_over: ["volume/uploads".parse().unwrap()].into(),
        ..Choices::default()
    };
    let plan = on.plan(&notes(Some("1GiB")), &choices);
    fixture.api.reply("manageVolume", answer(200, 4));
    on.apply(&notes(Some("1GiB")), &plan, |_| ()).await.unwrap();
    let sent = fixture.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, json!({"manager": owner()}));

    // It left the file. Its data stays, until somebody names it.
    let fixture = Fixture::new();
    let on = project(&fixture, vec![volume(owner())], vec![service]).await;
    let plan = on.plan(&notes(None), &Choices::default());
    assert_eq!((plan.steps.len(), plan.kept_volumes.len()), (1, 1));
    let choices = Choices {
        delete_volumes: ["uploads".to_owned()].into(),
        ..Choices::default()
    };
    let plan = on.plan(&notes(None), &choices);
    fixture.api.reply("editService", answer(200, 4));
    fixture.api.reply("manageVolume", answer(200, 4));
    fixture.api.reply("deleteVolume", answer(200, 5));
    let mut done = Vec::new();
    on.apply(&notes(None), &plan, |change| done.push(change.clone()))
        .await
        .unwrap();
    assert_eq!((done[1].action, done[1].id), (Action::Remove, uploads));
    let sent = fixture.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1].body, json!({"manager": {"kind": "direct"}}));

    // The next run cannot know one that was adopted, so the error has its ID.
    let fixture = Fixture::new();
    let mut adopted = volume(owner());
    adopted["id"] = json!(Uuid::from_u128(5));
    let on = project(&fixture, vec![adopted], vec![]).await;
    let plan = on.plan(&notes(None), &choices);
    fixture.api.reply("createService", answer(201, 1));
    fixture.api.reply("manageVolume", answer(200, 4));
    fixture.api.disconnect("deleteVolume");
    let failed = FakeResponse::problem(503, "unavailable");
    fixture.api.reply("deleteVolume", failed);
    let error = on.apply(&notes(None), &plan, |_| ()).await.unwrap_err();
    assert_eq!(error.released, Some(Finish::ById(Uuid::from_u128(5))));
}

#[tokio::test]
async fn whether_a_route_is_published_is_read_for_each_route() {
    let (service, route) = created().await;
    let service = resource(id(Kind::Service, "web", 0), 3, &service);
    let mut tcp = resource(id(Kind::Route, "site", 0), 3, &route);
    tcp["spec"]["workload"]["config"]["audience"] = json!("public");
    let mut https = tcp.clone();
    https["spec"]["workload"]["config"]["listener"] =
        json!({"kind": "https", "hostname": "shop.example.com"});
    let state = |state: &str| FakeResponse::new(200, json!({"state": state}));
    let missing = || FakeResponse::problem(404, "not_found");
    for (route, operation, answer, published) in [
        (&tcp, "getIngressPublication", state("pending"), true),
        (&tcp, "getIngressPublication", state("inert"), false),
        (&https, "getHostname", state("verified"), true),
        (&https, "getHostname", state("released"), false),
        (&https, "getHostname", missing(), false),
    ] {
        let fixture = Fixture::new();
        fixture.api.reply(operation, answer);
        let on = fixture
            .project_with(vec![service.clone()], vec![route.clone()])
            .await;
        assert_eq!(on.live.routes[0].published, published, "{operation}");
        assert_eq!(on.plan(&shop(), &Choices::default()).ready(), !published);
    }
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

fn mailer() -> File {
    let text = canaveral_sdk::stack::write(&shop().stack);
    read(&text.replacen("256MiB\n", "256MiB\n        secrets: [mail-password]\n", 1)).unwrap()
}

/// A project without services on a cluster that keeps secrets.
async fn with_secrets(fixture: &Fixture, answer: FakeResponse) -> StackProject {
    let contract = json!({"components": {"schemas": {
        "RegistryImageRef": {}, "SecretResource": {"properties": {"name": {}}},
    }}});
    let contract = FakeResponse::new(200, contract);
    fixture.api.reply("getOpenApi", contract);
    fixture.lists(vec![], vec![]);
    fixture.api.reply("listSecrets", answer);
    let client = fixture.api.client();
    client.stack_project(ORGANISATION, PROJECT).await.unwrap()
}

#[tokio::test]
async fn a_service_gets_the_secret_that_has_the_name_in_the_file() {
    let fixture = Fixture::new();
    let secret = |id: u128, name: &str| {
        json!({
            "id": Uuid::from_u128(id), "name": name, "version": 1,
            "project": {"organisationId": ORGANISATION, "projectId": PROJECT},
        })
    };
    let items = [secret(20, "api-key"), secret(21, "mail-password")];
    let page = json!({"items": items, "nextCursor": null, "watchCursor": null});
    let on = with_secrets(&fixture, FakeResponse::new(200, page)).await;
    for operation in ["createService", "createRoute"] {
        let answer = FakeResponse::new(201, json!({"version": 1}));
        fixture.api.reply(operation, answer);
    }
    apply(&on, &mailer()).await.1.unwrap();
    let containers = &fixture.sent()[0].body["spec"]["workload"]["config"]["containers"];
    assert_eq!(
        containers[0]["secrets"],
        json!([{"id": Uuid::from_u128(21)}])
    );
}

/// A viewer can plan everything that names no secret.
#[tokio::test]
async fn who_may_not_see_secrets_can_plan_the_rest() {
    for (status, code) in [(403, "forbidden"), (404, "not_found")] {
        let fixture = Fixture::new();
        let on = with_secrets(&fixture, FakeResponse::problem(status, code)).await;
        assert!(on.plan(&shop(), &Choices::default()).ready());
        let plan = on.plan(&mailer(), &Choices::default());
        let reasons: Vec<_> = plan.blockers.iter().map(|row| row.reason).collect();
        assert_eq!(reasons, [Reason::SecretsHidden]);
    }
}

#[tokio::test]
async fn retrying_a_stack_release_resumes_without_resubmitting_the_service() {
    let file = read(&format!(
        "stack: shop\nservices:\n  web:\n    architecture: aarch64\n    containers:\n      \
         web: {{ image: \"ghcr.io/example/web@{DIGEST}\", memory: 64MiB }}\n"
    ))
    .unwrap();
    let choices = Choices::default();
    let fixture = Fixture::new();
    let contract = json!({
        "components": {"schemas": {"RegistryImageRef": {}}},
        "paths": {"/organisations/{organisationId}/projects/{projectId}/stack-releases": {
            "post": {"operationId": "installStackRelease"}
        }}
    });
    let client = fixture.api.client();
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract.clone()));
    fixture.lists(Vec::new(), Vec::new());
    let on = client.stack_project(ORGANISATION, PROJECT).await.unwrap();
    fixture
        .api
        .reply("listStackReleases", FakeResponse::new(200, json!([])));
    let pending = json!({
        "number": 1, "services": [{"name": "web"}],
        "result": {"state": "installing", "position": 0}
    });
    fixture.api.reply(
        "installStackRelease",
        FakeResponse::new(200, pending.clone()),
    );
    fixture.api.hang("listStackReleases");
    let plan = on.plan(&file, &choices);
    let attempt = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        on.apply_release(&file, &plan, &choices, |_| {}),
    )
    .await;
    assert!(attempt.is_err());
    let sent = fixture.sent();
    assert_eq!(sent.len(), 1);
    let action = &sent[0].body["action"];
    assert_eq!(action["kind"], "apply");
    let known = resource(
        Uuid::parse_str(action["services"][0]["service"].as_str().unwrap()).unwrap(),
        1,
        &json!({
            "manager": owner(), "spec": action["services"][0]["spec"],
        }),
    );
    let mut pending = pending;
    pending["intent"] = action["intent"].clone();
    fixture
        .api
        .reply("getOpenApi", FakeResponse::new(200, contract));
    fixture.lists(vec![known.clone()], Vec::new());
    let on = client.stack_project(ORGANISATION, PROJECT).await.unwrap();
    fixture.api.reply(
        "listStackReleases",
        FakeResponse::new(200, json!([pending])),
    );
    fixture.api.reply(
        "listStackReleases",
        FakeResponse::new(
            200,
            json!([{
                "number": 1, "services": [{"name": "web"}], "result": {"state": "installed"}
            }]),
        ),
    );
    let plan = on.plan(&file, &choices);
    assert!(plan.matches());
    let release = on
        .apply_release(&file, &plan, &choices, |_| {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(release["number"], 1);
    assert_eq!(fixture.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn watch_retries_a_store_outage_without_restarting_the_release() {
    let fixture = Fixture::new();
    let client = fixture.api.client();
    fixture.api.reply(
        "listStackReleases",
        FakeResponse::new(
            503,
            json!({
                "code": "unavailable", "status": 503, "title": "Store unavailable",
                "type": "urn:canaveral:problem:unavailable",
            }),
        ),
    );
    fixture.api.reply(
        "listStackReleases",
        FakeResponse::new(
            200,
            json!([{
                "number": 7,
                "result": {"state": "installed"},
                "steps": [
                    {"service": "web", "action": "started"},
                    {"service": "web", "action": "waiting_for_room"},
                    {"service": "web", "action": "installed"}
                ],
            }]),
        ),
    );
    let mut actions = Vec::new();
    let release = client
        .watch_stack_release(ORGANISATION, PROJECT, "shop", 7, |event| match event {
            canaveral_sdk::stack::ReleaseEvent::Step(step) => {
                actions.push(step["action"].as_str().unwrap().to_owned())
            }
            canaveral_sdk::stack::ReleaseEvent::Waiting(_) => {
                panic!("a finished release has no pending step")
            }
            canaveral_sdk::stack::ReleaseEvent::Reconnecting { .. } => {
                panic!("a quick retry needs no warning")
            }
        })
        .await
        .unwrap();
    assert_eq!(release["number"], 7);
    assert_eq!(actions, ["started", "waiting_for_room", "installed"]);
    assert!(fixture.sent().is_empty());
}

#[tokio::test(start_paused = true)]
async fn watch_reports_each_sustained_wait_once() {
    let fixture = Fixture::new();
    let client = fixture.api.client();
    let pending = json!([{
        "number": 7,
        "result": {"state": "installing", "position": 0},
        "pending": {"reason": "extra_capacity", "name": "web"},
        "steps": [{"service": "web", "action": "started"}],
    }]);
    for _ in 0..8 {
        fixture
            .api
            .reply("listStackReleases", FakeResponse::new(200, pending.clone()));
    }
    fixture.api.reply(
        "listStackReleases",
        FakeResponse::new(
            200,
            json!([{
                "number": 7,
                "result": {"state": "installed"},
                "steps": [
                    {"service": "web", "action": "started"},
                    {"service": "web", "action": "installed"}
                ],
            }]),
        ),
    );
    let mut waits = Vec::new();
    client
        .watch_stack_release(ORGANISATION, PROJECT, "shop", 7, |event| {
            if let canaveral_sdk::stack::ReleaseEvent::Waiting(wait) = event {
                waits.push(wait.clone());
            }
        })
        .await
        .unwrap();
    assert_eq!(waits, [json!({"reason": "extra_capacity", "name": "web"})]);
}
