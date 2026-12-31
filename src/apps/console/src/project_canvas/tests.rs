use std::collections::{BTreeMap, BTreeSet};

use canaveral_sdk::types::{
    CanvasPlace, HostnameStatus, Id, Node, RouteResource, SecretResource, ServiceResource,
    VmResource, VolumeResource,
};
use serde_json::{Value, json};

use super::{
    layout::arrange,
    map::{Answers, Line, Map, Thing, service_draft},
    outline::Outline,
    provider::ProjectBlocks,
    text,
};
use crate::{
    api::ProjectLists,
    canvas::{Action, BlockPosition, BlockRow, Canvas, ConnectionState, Tone},
    model::{look, text::volumes},
};

const NODE: &str = "4d000000-0000-4000-8000-000000000001";
const SCOPE: &str = "7e000000-0000-4000-8000-000000000001";

fn id(kind: u8, number: usize) -> Id {
    format!("{kind:02x}000000-0000-4000-8000-{number:012}")
        .parse()
        .unwrap()
}

#[test]
fn access_depends_on_this_persons_project_role() {
    let membership = id(7, 1);
    let mut member: canaveral_sdk::types::ProjectMember = serde_json::from_value(json!({
        "id": id(8, 1), "organisationMemberId": membership, "version": 1,
        "createdAt": 1, "displayName": "Casey Example", "role": "admin",
        "project": { "organisationId": SCOPE, "projectId": id(9, 1) }
    }))
    .unwrap();
    use super::screen::project_admin;
    use canaveral_sdk::types::ProjectRole;
    assert!(project_admin(
        std::slice::from_ref(&member),
        Some(membership)
    ));
    assert!(!project_admin(
        std::slice::from_ref(&member),
        Some(id(7, 2))
    ));
    member.role = ProjectRole::Member;
    assert!(!project_admin(
        std::slice::from_ref(&member),
        Some(membership)
    ));
    member.role = ProjectRole::Unknown("future-role".into());
    assert!(!project_admin(&[member], Some(membership)));
}

#[test]
fn database_lines_follow_the_saved_connection_and_backing_volume() {
    use canaveral_sdk::types::DatabaseResource;
    let mut project = Project::default();
    let service = project.service("web", &[]).id;
    let volume = project.volume(json!([])).id;
    let mut database: DatabaseResource = serde_json::from_value(json!({
        "id": volume, "version": 1,
        "project": { "organisationId": SCOPE, "projectId": id(9, 1) },
        "spec": { "name": "orders", "engine": "postgresql" },
        "serviceId": service,
        "runtime": { "engineVersion": "18", "state": "running", "serviceId": id(2, 8), "nodeId": NODE }
    })).unwrap();
    let make = |database: &DatabaseResource| {
        Map::new(Answers {
            databases: std::slice::from_ref(database),
            services: &project.services,
            volumes: &project.volumes,
            ..Answers::default()
        })
    };
    let db = Thing::Database(volume);
    let data = Thing::Volume(volume);
    let connected = Line {
        from: Thing::Service(service),
        to: db,
    };
    let stores = Line { from: db, to: data };
    let map = make(&database);
    assert_eq!(map.lines, BTreeSet::from([connected, stores]));
    assert_eq!(state(&map, db), (Tone::Idle, text::DATABASE_UNKNOWN));
    assert!(
        map.blocks[&data]
            .rows
            .iter()
            .any(|row| matches!(row, BlockRow::Text { value, .. } if value == "orders"))
    );
    database.service_id = Some(id(2, 9));
    let map = make(&database);
    assert_eq!(map.lines, BTreeSet::from([stores]));
    assert!(map.blocks[&db].rows.iter().any(
        |row| matches!(row, BlockRow::Text { value, .. } if value == text::DATABASE_SERVICE_UNKNOWN)
    ));
    database.service_id = None;
    database.runtime = None;
    assert!(make(&database).lines.is_empty());
}

#[test]
fn new_marks_follow_saved_places_only() {
    let mut project = Project::default();
    let service = Thing::Service(project.service("web", &[]).id);
    let volume = Thing::Volume(project.volume(json!([])).id);
    let mut map = project.map();
    let marked = |map: &Map, thing| {
        map.blocks[&thing]
            .rows
            .iter()
            .any(|row| matches!(row, BlockRow::Text { name, .. } if name == text::NEW_BLOCK))
    };
    map.mark_new([]);
    assert!(!marked(&map, service) && !marked(&map, volume));
    map.mark_new([service]);
    assert!(!marked(&map, service) && marked(&map, volume));
    let mut map = project.map();
    map.mark_new([service, volume]);
    assert!(!marked(&map, service) && !marked(&map, volume));
}

#[test]
fn managed_blocks_offer_but_refuse_every_change() {
    let mut project = Project::default();
    let manager: canaveral_sdk::types::PermanentManager = serde_json::from_value(json!({
        "kind": "gitops", "id": id(9, 2)
    }))
    .unwrap();
    project.service("web", &[]).managed_by = manager.clone();
    project.route("example.test", 1, "http").managed_by = manager.clone();
    project.vm("desktop", &[]).managed_by = manager.clone();
    project.volume(json!([])).managed_by = manager;
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks
        .show(project.map(), &BTreeMap::new(), &mut canvas)
        .unwrap();
    for (thing, block) in blocks.all() {
        for action in [Action::Look, Action::Move, Action::Open] {
            assert!(canvas.action(block, action).is_ok(), "{thing:?} {action:?}");
        }
        for action in [
            Action::Change,
            Action::Remove,
            Action::ConnectFrom,
            Action::ConnectTo,
            Action::Disconnect,
        ] {
            assert_eq!(
                canvas.action(block, action).unwrap_err().reason,
                text::changed_there("Git"),
                "{thing:?} {action:?}"
            );
        }
    }
}

/// What a test project holds.
#[derive(Default)]
struct Project {
    services: Vec<ServiceResource>,
    vms: Vec<VmResource>,
    volumes: Vec<VolumeResource>,
    routes: Vec<RouteResource>,
    secrets: Vec<SecretResource>,
    nodes: Vec<Node>,
    hostnames: Option<Vec<HostnameStatus>>,
}

impl Project {
    fn map(&self) -> Map {
        Map::new(Answers {
            services: &self.services,
            vms: &self.vms,
            volumes: &self.volumes,
            databases: &[],
            databases_unknown: false,
            plugins: &[],
            routes: &self.routes,
            secrets: &self.secrets,
            nodes: &self.nodes,
            hostnames: self.hostnames.as_deref(),
        })
    }

    /// A healthy service with these volumes, each in a folder of its own.
    fn service(&mut self, name: &str, volumes: &[usize]) -> &mut ServiceResource {
        let number = self.services.len() + 1;
        let volumes: Vec<_> = volumes
            .iter()
            .map(|volume| json!({ "id": id(3, *volume), "destination": format!("/data-{volume}") }))
            .collect();
        self.services.push(
            serde_json::from_value(json!({
                "id": id(2, number), "version": 1, "generation": 1, "state": "desired",
                "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
                "project": { "organisationId": SCOPE, "projectId": SCOPE },
                "observed": [report(0, "ready")],
                "replicaSteps": [placed(0, NODE)],
                "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "service",
                    "config": { "architecture": "aarch64", "replicas": 1, "containers": [{
                        "name": "main", "image": { "id": id(9, 1) },
                        "ports": [{ "name": "http", "port": 8080 }],
                        "resources": { "cpuMillicores": 100, "memoryBytes": 1024,
                                       "diskBytes": 0, "gpuMemoryBytes": 0 },
                        "restartPolicy": "always", "secrets": [], "volumes": volumes,
                    }] } } },
            }))
            .unwrap(),
        );
        self.services.last_mut().unwrap()
    }

    /// A virtual machine that runs, with these volumes.
    fn vm(&mut self, name: &str, volumes: &[usize]) -> &mut VmResource {
        let volumes: Vec<_> = volumes
            .iter()
            .map(|volume| json!({ "id": id(3, *volume) }))
            .collect();
        self.vms.push(
            serde_json::from_value(json!({
                "id": id(5, self.vms.len() + 1), "version": 1, "generation": 1,
                "state": "desired", "drift": null, "conditions": [],
                "managedBy": { "kind": "direct" },
                "project": { "organisationId": SCOPE, "projectId": SCOPE },
                "observed": [report(0, "ready")],
                "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "vm",
                    "config": { "architecture": "x86_64",
                        "boot": { "platform": "linux", "image": { "id": id(9, 2) } },
                        "resources": { "cpuMillicores": 2000, "memoryBytes": 4_u64 << 30,
                                       "diskBytes": 0, "gpuMemoryBytes": 0 },
                        "secrets": [], "volumes": volumes } } },
            }))
            .unwrap(),
        );
        self.vms.last_mut().unwrap()
    }

    fn volume(&mut self, conditions: Value) -> &mut VolumeResource {
        let number = self.volumes.len() + 1;
        self.volumes.push(
            serde_json::from_value(json!({
                "id": id(3, number), "version": 1, "generation": 1, "state": "desired",
                "project": { "organisationId": SCOPE, "projectId": SCOPE },
                "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
                "spec": { "name": format!("volume-{number}"), "sizeBytes": 10_u64 << 30,
                          "placement": { "kind": "local", "nodeId": NODE } },
                "observed": { "attached": true, "copyId": id(4, number),
                              "sizeBytes": 10_u64 << 30 },
                "conditions": conditions,
            }))
            .unwrap(),
        );
        self.volumes.last_mut().unwrap()
    }

    /// A secret that these services read, by their number.
    fn secret(&mut self, name: &str, services: &[usize]) {
        let secret = id(6, self.secrets.len() + 1);
        self.secrets.push(
            serde_json::from_value(json!({
                "id": secret, "name": name, "version": 1,
                "project": { "organisationId": SCOPE, "projectId": SCOPE },
            }))
            .unwrap(),
        );
        for service in services {
            let config = &mut self.services[service - 1].spec.workload.config;
            let secret = serde_json::from_value(json!({ "id": secret })).unwrap();
            config.containers[0].secrets.push(secret);
        }
    }

    /// An address of the service with this number, on this port of it.
    fn route(&mut self, hostname: &str, service: usize, port: &str) -> &mut RouteResource {
        let backend = json!({ "kind": "service", "serviceId": id(2, service), "port": port });
        self.route_to(hostname, backend)
    }

    fn route_to(&mut self, hostname: &str, backend: Value) -> &mut RouteResource {
        let number = self.routes.len() + 1;
        self.routes.push(
            serde_json::from_value(json!({
                "id": id(1, number), "version": 1, "generation": 1, "state": "desired",
                "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
                "observed": [], "project": { "organisationId": SCOPE, "projectId": SCOPE },
                "spec": { "name": format!("site-{number}"), "schemaVersion": 1,
                    "workload": { "kind": "route", "config": {
                        "listener": { "kind": "https", "hostname": hostname },
                        "backend": backend, "audience": "public" } } },
            }))
            .unwrap(),
        );
        self.routes.last_mut().unwrap()
    }
}

fn report(replica: usize, state: &str) -> Value {
    json!({ "replica": replica, "generation": 1, "state": state, "exits": 0, "restarts": 0,
            "permitId": 1, "sequence": 1, "stopEvidence": null })
}

fn placed(replica: usize, node: &str) -> Value {
    json!({ "replica": replica, "remotePlacement": { "state": "placed", "nodeId": node } })
}

fn state(map: &Map, thing: Thing) -> (Tone, &str) {
    let state = map.blocks[&thing].state.as_ref().expect("it has a state");
    (state.tone, &state.text)
}

fn value<'a>(map: &'a Map, thing: Thing, name: &str) -> Option<&'a str> {
    let rows = map.blocks[&thing].rows.iter().filter_map(|row| match row {
        BlockRow::Text { name, value } | BlockRow::Meter { name, value, .. } => {
            Some((name.as_str(), value))
        }
        BlockRow::Chart(_) => None,
    });
    let facts = map.facts[&thing].iter().map(|(name, value)| (*name, value));
    rows.chain(facts)
        .find_map(|(known, value)| (known == name).then_some(value.as_str()))
}

#[test]
fn a_project_becomes_blocks_with_the_lines_that_exist() {
    let mut project = Project::default();
    project.volume(json!([]));
    project.service("web", &[1]);
    project.route("shop.example", 1, "http");
    let map = project.map();
    let (route, web, volume) = (
        Thing::Route(id(1, 1)),
        Thing::Service(id(2, 1)),
        Thing::Volume(id(3, 1)),
    );
    assert_eq!(
        map.lines,
        BTreeSet::from([
            Line {
                from: route,
                to: web
            },
            Line {
                from: web,
                to: volume
            },
        ])
    );
    assert_eq!(map.blocks[&web].label, "web");
    assert_eq!(state(&map, web), (Tone::Active, "Healthy"));
    assert_eq!(map.blocks[&web].detail.as_deref(), Some("Image 09000000"));
    assert_eq!(map.blocks[&route].label, "shop.example");
    assert_eq!(value(&map, route, "Port"), Some("http"));
    assert_eq!(state(&map, volume), (Tone::Active, "In use"));
    let detail = map.blocks[&volume].detail.as_deref();
    assert_eq!(detail, Some("Volume, 10 GB"));
    assert_eq!(map.blocks[&volume].label, "volume-1");
    assert_eq!(value(&map, volume, "Folder"), Some("/data-1"));
    // Nobody measured it yet.
    assert!(map.blocks[&volume].rows.is_empty());
}

#[test]
fn a_secret_has_a_line_from_every_service_that_uses_it() {
    let mut project = Project::default();
    project.volume(json!([]));
    project.service("web", &[1]);
    project.service("worker", &[]);
    project.secret("database-password", &[1, 2]);
    project.secret("mail-key", &[]);
    let (web, worker) = (Thing::Service(id(2, 1)), Thing::Service(id(2, 2)));
    let (used, loose) = (Thing::Secret(id(6, 1)), Thing::Secret(id(6, 2)));
    let map = project.map();
    for from in [web, worker] {
        assert!(map.lines.contains(&Line { from, to: used }), "{from:?}");
    }
    assert_eq!(map.lines.len(), 3);
    assert_eq!(map.blocks[&used].label, "database-password");
    assert_eq!(state(&map, used), (Tone::Active, "In use"));
    assert_eq!(state(&map, loose), (Tone::Idle, "Not used by a service"));
    assert_eq!(
        value(&map, used, text::FILE),
        Some("/run/secrets/database-password")
    );
    // It stands on the side of what a service uses, and covers no volume.
    let places = arrange(&map, &BTreeMap::new());
    assert!(places[&used].x > places[&web].x);
    assert_eq!(overlaps(&map, &places), []);

    // Someone who may not see the secrets reads nothing wrong of the service.
    project.secrets.clear();
    let map = project.map();
    assert_eq!(map.lines.len(), 1);
    assert_eq!(state(&map, web), (Tone::Active, "Healthy"));
}

#[test]
fn what_is_gone_is_said_and_gets_no_line() {
    let mut project = Project::default();
    project.service("web", &[1]);
    project.route("gone.example", 2, "http");
    project.route("port.example", 1, "metrics");
    project.route_to(
        "loan.example",
        json!({ "kind": "environment", "requestId": id(5, 1), "port": 3000 }),
    );
    let map = project.map();
    assert_eq!(map.lines, BTreeSet::new());
    assert_eq!(
        state(&map, Thing::Service(id(2, 1))),
        (Tone::Danger, "Its volume no longer exists")
    );
    assert_eq!(
        state(&map, Thing::Route(id(1, 1))),
        (Tone::Danger, "Its service no longer exists")
    );
    assert_eq!(
        state(&map, Thing::Route(id(1, 2))),
        (Tone::Danger, "web has no port metrics")
    );
    let loan = Thing::Route(id(1, 3));
    assert_eq!(
        value(&map, loan, "Sends to"),
        Some("Something on loan, port 3000")
    );
    // Nothing said whether it is published, so the block does not either.
    assert_eq!(map.blocks[&loan].state, None);
}

#[test]
fn an_address_says_whether_it_takes_traffic() {
    let mut project = Project::default();
    project.service("web", &[]);
    let listener = json!({ "kind": "tcp", "port": 5432 });
    let route = project.route("", 1, "http");
    route.spec.workload.config.listener = serde_json::from_value(listener).unwrap();
    let thing = Thing::Route(id(1, 1));
    // Only the service says how its address does.
    let told = |project: &mut Project, state: &str, reason: &str| {
        project.services[0].ingress_routes = serde_json::from_value(json!([
            { "routeId": id(1, 1), "state": state, "reason": reason, "port": 5432,
              "claimGeneration": 1 },
        ]))
        .unwrap();
        let state = project.map().blocks[&thing].state.clone();
        state.map(|state| (state.tone, state.text))
    };
    for (state, reason, tone, text) in [
        ("serving", "serving", Tone::Active, "Published"),
        // At its limit it still serves, and refuses who comes next.
        (
            "serving",
            "node_connection_limit_exhausted",
            Tone::Danger,
            "Full, new visitors are refused",
        ),
        (
            "serving",
            "project_connection_share_exhausted",
            Tone::Danger,
            "Full, new visitors are refused",
        ),
        ("inert", "publication_required", Tone::Idle, "Not published"),
        (
            "pending",
            "no_ready_replica",
            Tone::Warning,
            "No healthy copy to send to",
        ),
    ] {
        let said = told(&mut project, state, reason);
        assert_eq!(said, Some((tone, text.into())), "{state} {reason}");
    }

    // A port that was never published is not in the answer at all.
    project.services[0].ingress_routes = None;
    assert_eq!(state(&project.map(), thing), (Tone::Idle, "Not published"));

    // A hostname is claimed, not published. What is said of a port is not how
    // it does.
    let listener = json!({ "kind": "https", "hostname": "shop.example" });
    project.routes[0].spec.workload.config.listener = serde_json::from_value(listener).unwrap();
    assert_eq!(told(&mut project, "inert", "publication_required"), None);
}

#[test]
fn the_canvas_shows_an_address_problem_on_its_service_block() {
    let mut project = Project::default();
    project.service("web", &[]);
    project.route("shop.example", 1, "http");
    let service = Thing::Service(id(2, 1));
    let address = Thing::Route(id(1, 1));
    let map = project.map();
    let (drawing, _) = super::presentation::drawing(&map);
    assert_eq!(
        state(&drawing, service),
        (Tone::Idle, "shop.example: Publication unknown"),
    );

    project.hostnames = Some(Vec::new());
    let (drawing, _) = super::presentation::drawing(&project.map());
    assert_eq!(
        state(&drawing, service),
        (Tone::Idle, "shop.example: Not published"),
    );

    project.routes.clear();
    project.route("shop.example", 1, "metrics");
    let map = project.map();
    assert!(map.lines.is_empty());
    let (drawing, parents) = super::presentation::drawing(&map);
    assert_eq!(parents.get(&address), Some(&service));
    assert_eq!(
        state(&drawing, service),
        (Tone::Danger, "shop.example: web has no port metrics"),
    );
}

#[test]
fn a_hostname_does_as_its_claim_says() {
    let mut project = Project::default();
    project.service("web", &[]);
    project.route("shop.example", 1, "http");
    let thing = Thing::Route(id(1, 1));
    // Not read yet, so nothing is said.
    assert_eq!(project.map().blocks[&thing].state, None);
    project.hostnames = Some(Vec::new());
    assert_eq!(state(&project.map(), thing), (Tone::Idle, "Not published"));

    let other = "4d000000-0000-4000-8000-000000000002";
    let both = [NODE, other];
    for (claim, certificate, ready, tone, text) in [
        ("active", "ready", 2, Tone::Active, "Published"),
        ("active", "renewing", 2, Tone::Active, "Published"),
        (
            "active",
            "ready",
            1,
            Tone::Warning,
            "1 of 2 machines take its traffic",
        ),
        (
            "active",
            "ready",
            0,
            Tone::Danger,
            "No machine takes its traffic",
        ),
        ("verified", "ready", 0, Tone::Busy, "Being opened"),
        (
            "verified",
            "issuing",
            0,
            Tone::Busy,
            "Getting its certificate",
        ),
        (
            "active",
            "expired",
            2,
            Tone::Danger,
            "Its certificate has expired",
        ),
        (
            "verified",
            "failed",
            0,
            Tone::Danger,
            "It could not get a certificate",
        ),
        (
            "pending",
            "not_requested",
            0,
            Tone::Busy,
            "Waiting for its DNS record",
        ),
        ("withdrawing", "withdrawing", 2, Tone::Busy, "Being closed"),
        ("released", "withdrawing", 0, Tone::Idle, "Not published"),
        ("lent", "ready", 2, Tone::Idle, "Other state (lent)"),
    ] {
        let status = json!({
            "routeId": id(1, 1), "hostname": "shop.example", "generation": 1, "state": claim,
            "verification": null, "txtName": "_canaveral.shop.example", "txtValue": "proof",
            "nodes": both, "readyNodes": both[..ready],
            "certificate": { "state": certificate, "expiresAt": null, "failureReason": null,
                             "lastAttemptAt": null, "wrappingKeyIssue": null },
        });
        project.hostnames = Some(vec![serde_json::from_value(status).unwrap()]);
        assert_eq!(
            state(&project.map(), thing),
            (tone, text),
            "{claim}, {certificate}, {ready} ready"
        );
    }
}

#[test]
fn an_address_of_a_stopped_service_is_not_shown_as_broken() {
    let stopped = json!([{ "type": "stopped", "reason": "stopped_on_request", "since": 9 }]);
    let mut project = Project::default();
    let web = project.service("web", &[]);
    web.spec.workload.config.stopped = Some(true);
    web.observed = Vec::new();
    web.conditions = serde_json::from_value(stopped).unwrap();
    let waits = json!([{ "routeId": id(1, 1), "state": "pending", "reason": "no_ready_replica",
                         "port": 5432, "claimGeneration": 1 }]);
    web.ingress_routes = serde_json::from_value(waits).unwrap();
    project.route("shop.example", 1, "http");
    let status = json!({
        "routeId": id(1, 1), "hostname": "shop.example", "generation": 1, "state": "active",
        "verification": null, "txtName": "_canaveral.shop.example", "txtValue": "proof",
        "nodes": [NODE], "readyNodes": [NODE],
        "certificate": { "state": "ready", "expiresAt": null, "failureReason": null,
                         "lastAttemptAt": null, "wrappingKeyIssue": null },
    });
    project.hostnames = Some(vec![serde_json::from_value(status).unwrap()]);
    let thing = Thing::Route(id(1, 1));
    let rests = (Tone::Idle, "Its service is stopped");
    assert_eq!(state(&project.map(), thing), rests);

    let listener = json!({ "kind": "tcp", "port": 5432 });
    project.routes[0].spec.workload.config.listener = serde_json::from_value(listener).unwrap();
    assert_eq!(state(&project.map(), thing), rests);

    // One that runs again has something wrong when no copy is healthy.
    project.services[0].spec.workload.config.stopped = None;
    let waits = (Tone::Warning, "No healthy copy to send to");
    assert_eq!(state(&project.map(), thing), waits);
}

#[test]
fn the_worst_copy_decides_how_a_service_does() {
    let mut project = Project::default();
    let web = project.service("web", &[]);
    web.spec.workload.config.replicas = 3;
    let mut stopped = report(1, "not_ready");
    stopped["exits"] = json!(4);
    stopped["restarts"] = json!(4);
    web.observed = serde_json::from_value(json!([report(0, "ready"), stopped])).unwrap();
    web.replica_steps = serde_json::from_value(json!([
        placed(0, NODE),
        placed(1, "4d000000-0000-4000-8000-000000000002"),
        { "replica": 2, "remotePlacement": { "state": "blocked", "reason": "insufficient_budget" } },
    ]))
    .unwrap();
    let thing = Thing::Service(id(2, 1));
    let map = project.map();
    assert_eq!(
        state(&map, thing),
        (Tone::Danger, "1 of 3 healthy. Keeps stopping")
    );
    assert_eq!(map.blocks[&thing].detail.as_deref(), Some("Image 09000000"));
    assert_eq!(
        map.blocks[&thing].indicators,
        [Tone::Active, Tone::Danger, Tone::Warning]
    );

    // Without the broken copy, the one that has no node is the worst.
    project.services[0].observed =
        serde_json::from_value(json!([report(0, "ready"), report(1, "ready")])).unwrap();
    assert_eq!(
        state(&project.map(), thing),
        (
            Tone::Warning,
            "2 of 3 healthy. No machine has enough room left"
        )
    );
}

#[test]
fn a_service_that_someone_stopped_is_not_shown_as_broken() {
    let mut project = Project::default();
    let web = project.service("web", &[]);
    web.spec.workload.config.stopped = Some(true);
    web.replica_steps = None;
    let thing = Thing::Service(id(2, 1));
    assert_eq!(state(&project.map(), thing), (Tone::Busy, "Stopping"));

    let web = &mut project.services[0];
    web.observed = Vec::new();
    let stopped = json!([{ "type": "stopped", "reason": "stopped_on_request", "since": 9 }]);
    web.conditions = serde_json::from_value(stopped).unwrap();
    let map = project.map();
    assert_eq!(state(&map, thing), (Tone::Idle, "Stopped"));
    // It keeps its number of copies for when it starts again, none of them on.
    assert_eq!(map.blocks[&thing].indicators, [Tone::Idle]);
}

#[test]
fn a_volume_shows_how_full_it_is() {
    let mut project = Project::default();
    for free in [12, 0] {
        let nearly_full = if free == 0 {
            json!(["nearly_full"])
        } else {
            json!([])
        };
        let volume = project.volume(nearly_full);
        let usage = json!({ "totalBytes": 100, "usedBytes": 36, "availableBytes": free });
        volume.usage = serde_json::from_value(usage).unwrap();
    }
    // One that nobody gave a name goes by the folder it is in.
    let unnamed = project.volume(json!([]));
    unnamed.spec.name = volumes::unnamed(unnamed.id);
    project.service("web", &[3]);
    let map = project.map();
    let (some, full) = (Thing::Volume(id(3, 1)), Thing::Volume(id(3, 2)));
    assert_eq!(value(&map, some, "Space"), Some("75% used"));
    assert_eq!(value(&map, full, "Space"), Some("100% used"));
    assert_eq!(state(&map, full), (Tone::Danger, "Full"));
    let unnamed = Thing::Volume(id(3, 3));
    assert_eq!(map.blocks[&unnamed].label, "/data-3");
    assert_eq!(value(&map, unnamed, "Folder"), None);
}

#[test]
fn a_volume_says_the_worst_of_what_is_wrong_with_it() {
    let mut project = Project::default();
    project.volume(json!(["growth_pending", "unavailable", "stale_copy"]));
    let unused = project.volume(json!([]));
    unused.observed.as_mut().unwrap().attached = false;
    // A newer cluster can say more than this Console knows.
    project.volume(json!(["being_mirrored"]));
    // Who manages it says nothing about how it does.
    project.volume(json!(["management_drift", "nearly_full"]));
    project.volume(json!(["provision_pending", "restore_pending"]));
    let map = project.map();
    assert_eq!(
        state(&map, Thing::Volume(id(3, 1))),
        (Tone::Danger, "Not available")
    );
    assert_eq!(
        state(&map, Thing::Volume(id(3, 2))),
        (Tone::Idle, "Not used by a service")
    );
    assert_eq!(
        state(&map, Thing::Volume(id(3, 3))),
        (Tone::Idle, "Other state (being_mirrored)")
    );
    assert_eq!(
        state(&map, Thing::Volume(id(3, 4))),
        (Tone::Warning, "Nearly full")
    );
    assert_eq!(
        state(&map, Thing::Volume(id(3, 5))),
        (Tone::Busy, "Being filled from a snapshot")
    );
}

/// A project of about this many blocks, some joined and some alone.
fn shop(services: usize) -> Project {
    let mut project = Project::default();
    for number in 1..=services {
        let volumes: Vec<_> = (number % 3 == 0)
            .then(|| {
                project.volume(json!([]));
                project.volumes.len()
            })
            .into_iter()
            .collect();
        project.service(&format!("service-{number:02}"), &volumes);
        if number % 4 == 0 {
            project.route(&format!("site-{number}.example"), number, "http");
        }
    }
    project
}

fn overlaps(map: &Map, places: &BTreeMap<Thing, BlockPosition>) -> Vec<(Thing, Thing)> {
    let places: Vec<_> = places.iter().collect();
    let tall = |thing: &Thing| map.blocks[thing].canvas_height();
    let mut found = Vec::new();
    for (index, (one, a)) in places.iter().enumerate() {
        for (other, b) in &places[index + 1..] {
            if (a.x - b.x).abs() < crate::kit::measure::CANVAS_BLOCK
                && a.y < b.y + tall(other)
                && b.y < a.y + tall(one)
            {
                found.push((**one, **other));
            }
        }
    }
    found
}

#[test]
fn the_layout_is_the_same_each_time_and_covers_no_block() {
    for services in [1, 7, 40, 200] {
        let project = shop(services);
        let map = project.map();
        let places = arrange(&map, &BTreeMap::new());
        assert_eq!(places.len(), map.blocks.len());
        assert_eq!(overlaps(&map, &places), []);
        // A line goes from left to right.
        for line in &map.lines {
            assert!(places[&line.from].x < places[&line.to].x, "{line:?}");
        }
        // The order of the API's answers says nothing about the project.
        let mut turned = shop(services);
        turned.services.reverse();
        turned.volumes.reverse();
        assert_eq!(arrange(&turned.map(), &BTreeMap::new()), places);
    }
}

#[test]
fn saved_places_stay_and_new_blocks_find_a_free_one() {
    let mut project = shop(8);
    let map = project.map();
    let mut saved = arrange(&map, &BTreeMap::new());
    let moved = Thing::Service(id(2, 5));
    saved.insert(moved, BlockPosition { x: -900., y: 40. });
    // Someone removes a service, and adds a joined and a separate one.
    let removed = Thing::Service(project.services.remove(0).id);
    project.route("new.example", 5, "http");
    project.volume(json!([]));
    let map = project.map();
    let places = arrange(&map, &saved);
    assert!(!places.contains_key(&removed));
    for (thing, place) in &saved {
        if *thing != removed {
            assert_eq!(places[thing], *place);
        }
    }
    assert_eq!(places.len(), map.blocks.len());
    assert_eq!(overlaps(&map, &places), []);
    let route = Thing::Route(id(1, project.routes.len()));
    let grid = crate::kit::measure::CANVAS_GRID;
    assert_eq!(places[&route].x % grid, 0.);
    assert!(places[&route].x + crate::kit::measure::CANVAS_BLOCK < places[&moved].x);
}

/// The lines on the canvas, by the things at their ends.
fn lines(blocks: &ProjectBlocks, canvas: &Canvas) -> BTreeSet<Line> {
    canvas
        .visible_connections()
        .map(|(_, line)| {
            assert_eq!(line.state, ConnectionState::Real);
            Line {
                from: blocks.thing(line.start.block).unwrap(),
                to: blocks.thing(line.end.block).unwrap(),
            }
        })
        .collect()
}

#[test]
fn the_canvas_follows_the_project() {
    let mut project = Project::default();
    project.volume(json!([]));
    project.service("web", &[1]);
    project.service("api", &[]);
    project.route("example.com", 1, "http");
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    let unmoved = BTreeMap::new();
    let map = project.map();
    blocks.show(map.clone(), &unmoved, &mut canvas).unwrap();
    assert_eq!(blocks.all().count(), 4);
    assert_eq!(lines(&blocks, &canvas), map.lines.iter().copied().collect());
    let known: BTreeMap<_, _> = blocks.all().collect();
    let places = |blocks: &ProjectBlocks, canvas: &Canvas| -> BTreeMap<_, _> {
        blocks
            .all()
            .filter(|(_, block)| {
                canvas.display_nodes(crate::canvas::Zoom::Normal).any(|node| {
                    matches!(node, crate::canvas::DisplayNode::Block { id, .. } if id == *block)
                })
            })
            .map(|(thing, block)| (thing, canvas.block_position(block).unwrap()))
            .collect()
    };

    // The same answer again leaves everything as it was.
    let before: Vec<_> = canvas.visible_connections().map(|(id, _)| id).collect();
    blocks.show(map, &unmoved, &mut canvas).unwrap();
    let after: Vec<_> = canvas.visible_connections().map(|(id, _)| id).collect();
    assert_eq!(before, after);

    // The address goes to the other service, and the volume is removed.
    project.routes.clear();
    project.route("example.com", 2, "http");
    project.volumes.clear();
    let map = project.map();
    blocks.show(map.clone(), &unmoved, &mut canvas).unwrap();
    let volume = Thing::Volume(id(3, 1));
    assert_eq!(blocks.block(volume), None);
    assert_eq!(canvas.block_position(known[&volume]), None);
    assert_eq!(lines(&blocks, &canvas), map.lines.iter().copied().collect());
    assert_eq!(map.lines.len(), 1);
    // Existing identities survive, and automatic places follow the new graph.
    let (drawing, _) = super::presentation::drawing(&map);
    assert_eq!(places(&blocks, &canvas), arrange(&drawing, &unmoved));
    for (thing, block) in blocks.all() {
        assert_eq!(known[&thing], block);
    }

    for add in [
        |project: &mut Project| {
            project.route("new.example", 1, "http");
        },
        |project: &mut Project| {
            project.service("alone", &[]);
        },
        |project: &mut Project| {
            project.service("also-alone", &[]);
        },
    ] {
        let before = blocks.all().count();
        add(&mut project);
        let map = project.map();
        blocks.show(map.clone(), &unmoved, &mut canvas).unwrap();
        let after = places(&blocks, &canvas);
        assert_eq!(blocks.all().count(), before + 1);
        let (drawing, _) = super::presentation::drawing(&map);
        assert_eq!(after, arrange(&drawing, &unmoved));
        assert_eq!(overlaps(&drawing, &after), []);
    }

    // A place that is saved later wins, and automatic places respect it.
    let web = Thing::Service(id(2, 1));
    let saved = BTreeMap::from([(web, BlockPosition { x: -2000., y: 60. })]);
    let map = project.map();
    blocks.show(map.clone(), &saved, &mut canvas).unwrap();
    let before = places(&blocks, &canvas);
    let (drawing, _) = super::presentation::drawing(&map);
    assert_eq!(before, arrange(&drawing, &saved));

    // When it lies on a block that nobody saved, that block makes room.
    let api = Thing::Service(id(2, 2));
    let saved = BTreeMap::from([(web, before[&api])]);
    let map = project.map();
    blocks.show(map, &saved, &mut canvas).unwrap();
    let after = places(&blocks, &canvas);
    assert_eq!(after[&web], before[&api]);
    assert_eq!(overlaps(&drawing, &after), []);
    assert_eq!(after, arrange(&drawing, &saved));
}

#[test]
fn only_what_works_may_be_done_with_a_block() {
    let mut project = Project::default();
    project.volume(json!([]));
    project.service("web", &[1]);
    project.route("example.com", 1, "http");
    project.secret("mail-key", &[1]);
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks
        .show(project.map(), &BTreeMap::new(), &mut canvas)
        .unwrap();
    let answer = |canvas: &Canvas, thing, action| {
        let block = blocks.block(thing).unwrap();
        canvas
            .action(block, action)
            .map_err(|refusal| refusal.reason)
    };
    let (service, volume) = (Thing::Service(id(2, 1)), Thing::Volume(id(3, 1)));
    let refused = |reason: &str| Err(reason.to_owned());
    assert_eq!(answer(&canvas, service, Action::Open), Ok(()));
    assert_eq!(
        answer(&canvas, volume, Action::Open),
        refused(text::VOLUME_NOT_OPENED)
    );
    assert_eq!(answer(&canvas, volume, Action::Move), Ok(()));
    let secret = Thing::Secret(id(6, 1));
    assert_eq!(
        answer(&canvas, secret, Action::Open),
        refused(text::SECRET_NOT_OPENED)
    );
    assert_eq!(answer(&canvas, secret, Action::Move), Ok(()));
    for thing in [service, volume, secret] {
        assert!(answer(&canvas, thing, Action::Change).is_err());
        assert_eq!(answer(&canvas, thing, Action::Remove), Ok(()));
    }
    // The line of an address stays, and the address says why.
    let route = Thing::Route(id(1, 1));
    let disconnect = |thing| answer(&canvas, thing, Action::Disconnect);
    assert_eq!(disconnect(route), refused(text::LINE_OF_ADDRESS));
    assert_eq!(disconnect(service), Ok(()));
    // Nor is a secret given or taken with a line: the panel does that.
    assert_eq!(disconnect(secret), refused(text::LINE_OF_SECRET));
    for action in [Action::ConnectFrom, Action::ConnectTo] {
        assert!(answer(&canvas, secret, action).is_err());
    }
    assert_eq!(disconnect(volume), Ok(()));

    // While Canaveral does not answer, a block can still be looked at.
    assert!(blocks.set_stale_reason(Some(text::STALE)));
    assert_eq!(answer(&canvas, service, Action::Look), Ok(()));
    assert_eq!(answer(&canvas, service, Action::Open), Ok(()));
    assert_eq!(answer(&canvas, service, Action::Move), refused(text::STALE));
}

#[test]
fn a_volume_comes_only_where_the_api_takes_one() {
    use canaveral_sdk::types::{PermanentManager, PermanentState};
    let mut project = Project::default();
    let (one, used) = (Thing::Service(id(2, 1)), Thing::Volume(id(3, 1)));
    let free = Thing::Volume(id(3, 2));
    project.service("api", &[1]);
    project.volume(json!([]));
    project.volume(json!([]));
    let refused = |reason: String| Some(Err(reason));
    let joins = |project: &Project, thing| project.map().joins.get(&thing).cloned();
    assert_eq!(joins(&project, one), Some(Ok(())));
    assert_eq!(joins(&project, free), Some(Ok(())));
    assert_eq!(
        joins(&project, used),
        refused("api already uses this volume, and only one can.".into())
    );

    // The volume of a virtual machine is taken as well, and it has no answer.
    project.vm("builder", &[2]);
    let taken = refused("builder already uses this volume, and only one can.".into());
    assert_eq!(joins(&project, free), taken);
    assert_eq!(joins(&project, Thing::Vm(id(5, 1))), None);

    project.services[0].spec.workload.config.replicas = 3;
    let copies =
        "It has 3 copies, and only one copy can write to a volume. Make it one copy first.";
    assert_eq!(joins(&project, one), refused(copies.into()));
    // More copies do not keep a line that is there.
    assert_eq!(project.map().fixed.get(&one), None);

    let stack = json!({ "kind": "stack", "id": id(9, 1) });
    let stack: PermanentManager = serde_json::from_value(stack).unwrap();
    project.services[0].managed_by = stack;
    let elsewhere = "A stack file manages this. Make changes there, or take over by hand.";
    assert_eq!(joins(&project, one), refused(elsewhere.into()));
    assert_eq!(project.map().fixed[&one], elsewhere);

    project.services[0].state = PermanentState::Deleting;
    assert_eq!(joins(&project, one), refused(text::BEING_REMOVED.into()));
}

#[test]
fn a_virtual_machine_is_a_block_with_a_line_to_its_volume() {
    let mut project = Project::default();
    project.volume(json!([]));
    project.vm("builder", &[1]);
    project.vm("tester", &[7]);
    let (builder, tester) = (Thing::Vm(id(5, 1)), Thing::Vm(id(5, 2)));
    let volume = Thing::Volume(id(3, 1));
    let map = project.map();
    assert_eq!(state(&map, builder), (Tone::Active, "Running"));
    let detail = map.blocks[&builder].detail.as_deref();
    assert_eq!(detail, Some("Virtual machine, Linux"));
    let line = Line {
        from: builder,
        to: volume,
    };
    assert_eq!(map.lines, BTreeSet::from([line]));
    assert_eq!(state(&map, volume), (Tone::Active, "In use"));
    // The other one names a volume that is gone.
    assert_eq!(state(&map, tester), (Tone::Danger, text::VOLUME_GONE));
    let facts = &map.facts[&builder];
    assert_eq!(facts.last().unwrap().1, "Intel or AMD, 64-bit");

    // All of it fits the canvas, in the same columns as services.
    let (mut blocks, mut canvas) = ProjectBlocks::canvas();
    blocks.show(map, &BTreeMap::new(), &mut canvas).unwrap();
    assert_eq!(lines(&blocks, &canvas), BTreeSet::from([line]));
    let block = blocks.block(builder).unwrap();
    assert_eq!(canvas.action(block, Action::Open), Ok(()));
}

#[test]
fn a_virtual_machine_says_how_it_does() {
    let mut project = Project::default();
    let vm = Thing::Vm(id(5, 1));
    project.vm("builder", &[]);
    for (reported, tone, words) in [
        ("starting", Tone::Busy, "Starting"),
        ("ready", Tone::Active, "Running"),
        ("not_ready", Tone::Warning, "Not ready yet"),
        ("stopped", Tone::Danger, "Stopped"),
        ("uncertain", Tone::Warning, "Its machine does not answer"),
        ("paused", Tone::Idle, "Other state (paused)"),
    ] {
        let report = serde_json::from_value(report(0, reported)).unwrap();
        project.vms[0].observed = vec![report];
        assert_eq!(state(&project.map(), vm), (tone, words));
    }
    // It was edited, and the report is of the version before that.
    project.vms[0].generation = 2;
    for (reported, tone, words) in [
        ("ready", Tone::Busy, "Replacing the old version"),
        ("stopped", Tone::Idle, "Not reported yet"),
    ] {
        let report = serde_json::from_value(report(0, reported)).unwrap();
        project.vms[0].observed = vec![report];
        assert_eq!(state(&project.map(), vm), (tone, words));
    }
    project.vms[0].observed.clear();
    let silent = (Tone::Idle, "Not reported yet");
    assert_eq!(state(&project.map(), vm), silent);
    let blocked = json!([{ "type": "placement_blocked", "reason": "no_eligible_host" }]);
    project.vms[0].conditions = serde_json::from_value(blocked).unwrap();
    let blocked = (Tone::Warning, "No machine can take it");
    assert_eq!(state(&project.map(), vm), blocked);
    project.vms[0].state = canaveral_sdk::types::PermanentState::Deleting;
    assert_eq!(state(&project.map(), vm), (Tone::Busy, "Being removed"));
}

#[test]
fn a_card_counts_virtual_machines() {
    let mut project = Project::default();
    project.vm("builder", &[]);
    let says = |project: &Project| outline(project).standing();
    let one = (look::Tone::Active, "Virtual machine running".to_owned());
    assert_eq!(says(&project), one);
    let starting = serde_json::from_value(report(0, "starting")).unwrap();
    project.vm("tester", &[]).observed = vec![starting];
    let some = "1 of 2 virtual machines running".to_owned();
    assert_eq!(says(&project), (look::Tone::Busy, some));
    let counts = outline(&project).counts();
    let expected = (look::Kind::Vm, 2, "2 virtual machines".to_owned());
    assert_eq!(counts, [expected]);
    // Beside services, those say how the project does.
    project.service("web", &[]);
    assert_eq!(says(&project).1, "Service healthy");
}

fn outline(project: &Project) -> Outline {
    outline_at(project, Vec::new())
}

fn outline_at(project: &Project, places: Vec<CanvasPlace>) -> Outline {
    Outline::new(&ProjectLists {
        places,
        services: project.services.clone(),
        vms: project.vms.clone(),
        volumes: project.volumes.clone(),
        routes: project.routes.clone(),
        secrets: project.secrets.clone(),
        ..Default::default()
    })
}

#[test]
fn a_card_says_how_a_project_does() {
    let says = |project: &Project| {
        let outline = outline(project);
        let (tone, words) = outline.standing();
        (tone, words, outline.health())
    };
    let mut project = Project::default();
    let idle = (look::Tone::Idle, "Nothing in it yet".to_owned(), None);
    assert_eq!(says(&project), idle);
    project.volume(json!([]));
    assert_eq!(says(&project).1, "No services");
    project.service("web", &[1]);
    assert_eq!(
        says(&project),
        (look::Tone::Active, "Service healthy".into(), None)
    );
    project.service("api", &[]);
    assert_eq!(says(&project).1, "2 services healthy");
    // The lists do not say whether an address takes traffic, so that is not
    // left to be guessed from healthy services.
    let mut published = Project::default();
    published.volume(json!([]));
    published.service("web", &[1]);
    published.route("shop.example", 1, "http");
    assert_eq!(
        says(&published),
        (
            look::Tone::Active,
            "Service healthy".into(),
            Some("Address unchecked".into())
        )
    );

    // On its way is no reason to look, so it comes without a name.
    project.services[1].observed = serde_json::from_value(json!([report(0, "starting")])).unwrap();
    assert_eq!(
        says(&project),
        (look::Tone::Busy, "1 of 2 services healthy".into(), None)
    );

    // What someone has to look at comes first, and the worst of it.
    project.services[1].observed = serde_json::from_value(json!([report(0, "not_ready")])).unwrap();
    assert_eq!(
        says(&project),
        (
            look::Tone::Warning,
            "api: Not healthy yet".into(),
            Some("1 of 2 healthy".into())
        )
    );
    project.route("gone.example", 9, "http");
    assert_eq!(
        says(&project).1,
        "gone.example: Its service no longer exists, and 1 more"
    );
    assert_eq!(says(&project).0, look::Tone::Danger);
}

#[test]
fn a_miniature_is_the_canvas_in_small() {
    let mut project = Project::default();
    for _ in 0..3 {
        project.volume(json!([]));
    }
    // Only the last one has a name that someone gave it.
    for volume in &mut project.volumes[..2] {
        volume.spec.name = volumes::unnamed(volume.id);
    }
    project.service("web", &[1]);
    project.route("shop.example", 1, "http");
    let outline = outline(&project);
    let counts: Vec<_> = outline
        .counts()
        .into_iter()
        .map(|(.., words)| words)
        .collect();
    assert_eq!(counts, ["1 service", "3 volumes", "1 address"]);

    let miniature = outline.miniature;
    let (drawing, _) = super::presentation::drawing(&project.map());
    let places = arrange(&drawing, &BTreeMap::new());
    assert_eq!(miniature.blocks.len(), places.len());
    let named = |name: &str| {
        let mut blocks = miniature.blocks.iter();
        blocks.position(|block| block.name == name).unwrap()
    };
    let web = named("web");
    assert!(miniature.lines.is_empty());
    assert!(
        !miniature
            .blocks
            .iter()
            .any(|block| matches!(block.name.as_str(), "shop.example" | "data-1"))
    );
    let place = places[&Thing::Service(id(2, 1))];
    let block = &miniature.blocks[web];
    assert_eq!((block.x, block.y), (place.x, place.y));
    // One without a name or a folder goes by its size.
    named("10 GB");
    named("volume-3");
}

/// The picture on the card of a project is of the canvas that opens from it.
#[test]
fn a_miniature_has_the_blocks_where_people_put_them() {
    let mut project = Project::default();
    project.service("web", &[]);
    project.service("api", &[]);
    project.route("shop.example", 1, "http");
    let place = |kind: &str, thing: Id, x: i64| {
        serde_json::from_value(json!({ "kind": kind, "id": thing, "x": x, "y": -40 })).unwrap()
    };
    // One of them is of a service that is gone.
    let gone = place("service", id(2, 9), 90_000);
    let outline = outline_at(&project, vec![place("service", id(2, 1), 2_000), gone]);
    let at = |name: &str| {
        let mut blocks = outline.miniature.blocks.iter();
        let block = blocks.find(|block| block.name == name).unwrap();
        (block.x, block.y)
    };
    assert_eq!(outline.miniature.blocks.len(), 2);
    assert_eq!(at("web"), (2_000., -40.));
    // What nobody put anywhere is where the canvas puts it then.
    let saved = [(
        Thing::Service(id(2, 1)),
        BlockPosition { x: 2_000., y: -40. },
    )];
    let (drawing, _) = super::presentation::drawing(&project.map());
    let places = arrange(&drawing, &saved.into());
    let api = places[&Thing::Service(id(2, 2))];
    assert_eq!(at("api"), (api.x, api.y));
}

#[test]
fn a_service_names_the_public_image_that_it_runs() {
    let public = |repository: &str, tag: Option<&str>| {
        let digest = format!("sha256:{}", "a".repeat(64));
        let mut image = json!({
            "registry": "registry.example.com:5000", "repository": repository, "digest": digest,
        });
        if let Some(tag) = tag {
            image["tag"] = json!(tag);
        }
        serde_json::from_value(image).unwrap()
    };
    let mut project = Project::default();
    let web = project.service("web", &[]);
    web.spec.workload.config.containers[0].image = public("library/nginx", Some("1.29"));
    let thing = Thing::Service(id(2, 1));
    let detail = |project: &Project| project.map().blocks[&thing].detail.clone().unwrap();
    assert_eq!(detail(&project), "nginx:1.29");
    project.services[0].spec.workload.config.containers[0].image =
        public("example/mailer", Some("4.1"));
    assert_eq!(detail(&project), "example/mailer:4.1");

    let containers = &mut project.services[0].spec.workload.config.containers;
    containers[0].image = public("shop", None);
    let beside = containers[0].clone();
    containers.push(beside);
    assert_eq!(detail(&project), "shop and 1 more");
}

#[test]
fn a_thing_is_described_in_one_line_without_repeating_it() {
    let (service, volume) = (Thing::Service(id(2, 1)), Thing::Volume(id(3, 1)));
    let about = [
        text::about(Thing::Route(id(1, 1)), Some("TCP port 5432")),
        text::about(service, Some("On 2 machines")),
        text::about(service, Some("Service")),
        text::about(volume, Some("Volume, 10 GB")),
        text::about(volume, None),
    ];
    assert_eq!(
        about,
        [
            "Address, TCP port 5432",
            "Service, on 2 machines",
            "Service",
            "Volume, 10 GB",
            "Volume"
        ]
    );
}

#[test]
fn a_service_that_is_not_made_yet_is_a_draft_that_counts_its_copies() {
    let draft = service_draft("shop", None, 2);
    assert!(draft.draft);
    assert_eq!(
        (draft.label.as_str(), draft.detail.as_deref()),
        ("shop", Some("Service"))
    );
    // None of them runs, so none is filled.
    assert_eq!(draft.indicators, [Tone::Idle; 2]);
    assert_eq!(draft.state.unwrap().text, "Not created yet");

    // More than a block can draw are counted in words.
    let draft = service_draft("shop", Some("nginx:1.29".into()), 9);
    assert_eq!(draft.detail.as_deref(), Some("nginx:1.29"));
    assert_eq!(draft.state.unwrap().text, "Not created yet, 9 copies");
}
