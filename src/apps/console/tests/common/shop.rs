//! A made-up shop in Example Website, small or large, for the canvas of a
//! project.

use std::{thread, time::Duration};

use canaveral_sdk::testing::{FakeReply, FakeRequest, FakeResponse};
use serde_json::{Value, json};

use super::fixture::{
    DATABASE_PASSWORD, Fixture, IMAGE, LAB, MAIL_KEY, NODE_ONE, NODE_TWO, PROJECT, app, no_use,
    secret, with_secrets,
};

/// What a service of the shop has besides itself.
struct Part {
    name: &'static str,
    copies: u64,
    hostname: Option<&'static str>,
    /// The folder it keeps in a volume, and the volume's size in GiB.
    folder: Option<(&'static str, u64)>,
    /// What one of its copies reports.
    state: &'static str,
}

const fn part(
    name: &'static str,
    copies: u64,
    hostname: Option<&'static str>,
    folder: Option<(&'static str, u64)>,
) -> Part {
    let state = "ready";
    Part {
        name,
        copies,
        hostname,
        folder,
        state,
    }
}

/// The first 3 blocks are one site, and the first 12 a small shop.
const PARTS: &[Part] = &[
    part(
        "web",
        3,
        Some("shop.example.com"),
        Some(("/var/uploads", 20)),
    ),
    part("api", 2, Some("api.example.com"), None),
    part("search", 1, None, Some(("/var/lib/index", 40))),
    Part {
        state: "stopping",
        ..part("mailer", 1, None, None)
    },
    part("admin", 1, Some("admin.example.com"), None),
    part("worker", 4, None, Some(("/var/spool", 5))),
    part("payments", 2, Some("pay.example.com"), None),
    part("catalogue", 2, None, Some(("/var/lib/catalogue", 80))),
    part(
        "images",
        2,
        Some("img.example.com"),
        Some(("/var/cache/images", 120)),
    ),
    part("reviews", 1, None, None),
    part("stock", 1, None, Some(("/var/lib/stock", 10))),
    part("shipping", 1, None, None),
    part("invoices", 1, None, Some(("/var/lib/invoices", 30))),
    part("support", 1, Some("help.example.com"), None),
    part("chat", 2, Some("chat.example.com"), Some(("/data", 15))),
    part("newsletter", 1, None, None),
    part("reports", 1, None, Some(("/var/lib/reports", 60))),
    part("coupons", 1, None, None),
    part("returns", 1, None, None),
    part("suppliers", 1, Some("partners.example.com"), None),
    part("docs", 1, Some("docs.example.com"), Some(("/srv/docs", 2))),
    part("status", 1, Some("status.example.com"), None),
    part("metrics", 1, None, Some(("/prometheus", 100))),
    part(
        "dashboards",
        1,
        Some("graphs.example.com"),
        Some(("/var/lib/grafana", 5)),
    ),
    part("logs", 1, None, Some(("/var/log/store", 200))),
    part("imports", 1, None, None),
    part("exports", 1, None, None),
    part("translate", 1, None, None),
    part("recommend", 1, None, Some(("/models", 25))),
    part("cron", 1, None, None),
    part("webhooks", 1, Some("hooks.example.com"), None),
    part("gateway", 2, None, None),
    part("billing", 1, None, Some(("/var/lib/billing", 20))),
    part("rates", 1, None, None),
];

pub(crate) fn id(kind: u8, number: usize) -> String {
    format!("{kind:02x}000000-0000-4000-8000-{number:012}")
}

/// The things of a shop, as each of them is read alone.
#[derive(Clone, Default)]
pub(crate) struct Shop {
    pub services: Vec<Value>,
    pub vms: Vec<Value>,
    pub volumes: Vec<Value>,
    pub databases: Vec<Value>,
    pub routes: Vec<Value>,
    pub secrets: Vec<Value>,
    /// Where the project keeps its blocks.
    pub places: Vec<Value>,
    /// What the project shows to its members, for someone who chooses that.
    pub apps: Option<Value>,
}

impl Shop {
    /// A shop of this many blocks.
    pub(crate) fn new(blocks: usize) -> Self {
        let mut shop = Self::default();
        for (index, part) in PARTS.iter().enumerate() {
            let room = blocks - shop.len();
            if room == 0 {
                break;
            }
            shop.add(index + 1, part, room);
        }
        while shop.len() < blocks {
            shop.service("worker", 1);
            let number = shop.services.len();
            shop.services.last_mut().unwrap()["spec"]["name"] = json!(format!("worker-{number}"));
        }
        shop
    }

    /// With a password that the first two services read, and a key that none
    /// does.
    pub(crate) fn with_secrets(mut self) -> Self {
        for service in self.services.iter_mut().take(2) {
            *service = with_secrets(service.take(), &[DATABASE_PASSWORD]);
        }
        self.secrets = vec![
            secret(DATABASE_PASSWORD, "database-password", 3),
            secret(MAIL_KEY, "mail-key", 1),
        ];
        self
    }

    pub(crate) fn with_databases(mut self) -> Self {
        let web = self.services[0]["id"].as_str().unwrap();
        let mut orders = super::fixture::served_orders("running", "running", Some(web));
        orders["status"]["address"] = json!("orders-primary.storage.example:5432");
        let mut storage = self.volumes[0].clone();
        storage["id"] = orders["id"].clone();
        storage["spec"]["name"] = json!("orders-data");
        self.volumes.push(storage);
        self.databases = vec![orders, super::fixture::cache()];
        self
    }

    /// Adds a service without a volume or an address. Answers its ID.
    pub(crate) fn service(&mut self, name: &'static str, copies: u64) -> String {
        let number = self.services.len() + 1;
        self.add(number, &part(name, copies, None, None), 1);
        id(0x2c, number)
    }

    /// Adds a volume that nothing uses, on the machine of the first service.
    /// Answers its ID.
    pub(crate) fn free_volume(&mut self) -> String {
        let mut volume = Self::new(3).volumes.remove(0);
        let id = id(0x3c, 100 + self.volumes.len());
        volume["id"] = json!(id);
        volume["observed"]["attached"] = json!(false);
        self.volumes.push(volume);
        id
    }

    /// Puts the first copy of a service on this machine.
    pub(crate) fn runs_on(&mut self, service: usize, node: &str) {
        let copy = &mut self.services[service]["replicaSteps"][0];
        copy["remotePlacement"]["nodeId"] = json!(node);
    }

    /// Puts a volume on this machine.
    pub(crate) fn keeps_on(&mut self, volume: usize, node: &str) {
        self.volumes[volume]["spec"]["placement"]["nodeId"] = json!(node);
    }

    /// Gives a service these volumes, as an edit of it does.
    pub(crate) fn attach(&mut self, service: usize, volumes: Value) {
        let service = &mut self.services[service];
        let version = service["version"].as_u64().unwrap();
        service["version"] = json!(version + 1);
        service["spec"]["workload"]["config"]["containers"][0]["volumes"] = volumes;
    }

    /// Adds a virtual machine in this state, with the volume of this number if
    /// it has one.
    pub(crate) fn vm(&mut self, name: &str, state: &str, volume: Option<usize>) {
        let number = self.vms.len() + 1;
        let volumes: Vec<_> = volume
            .iter()
            .map(|volume| json!({ "id": id(0x3c, *volume) }))
            .collect();
        self.vms.push(json!({
            "id": id(0x5d, number), "version": 1, "generation": 1, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
            "project": { "organisationId": LAB, "projectId": PROJECT },
            "observed": [{ "replica": 0, "state": state, "restarts": 0, "exits": 0,
                           "generation": 1, "permitId": 1, "sequence": 1,
                           "stopEvidence": null }],
            "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "vm",
                "config": { "architecture": "x86_64",
                    "boot": { "platform": "linux", "image": { "id": IMAGE } },
                    "resources": { "cpuMillicores": 2000, "memoryBytes": 4_294_967_296_u64,
                                   "diskBytes": 42_949_672_960_u64, "gpuMemoryBytes": 0 },
                    "secrets": [], "volumes": volumes } } },
        }));
    }

    fn len(&self) -> usize {
        self.services.len() + self.vms.len() + self.volumes.len() + self.routes.len()
    }

    fn add(&mut self, number: usize, part: &Part, room: usize) {
        let scope = json!({ "organisationId": LAB, "projectId": PROJECT });
        let (service, volume, route) = (id(0x2c, number), id(0x3c, number), id(0x6d, number));
        let node = |copy: u64| [NODE_ONE, NODE_TWO][(copy as usize + number) % 2];
        let hostname = part.hostname.filter(|_| room >= 2);
        let folder = part.folder.filter(|_| room >= 3);
        let volumes: Vec<_> = folder
            .iter()
            .map(|(folder, _)| json!({ "id": volume, "destination": folder }))
            .collect();
        let published: Vec<_> = hostname
            .iter()
            .map(|_| {
                json!({ "routeId": route, "state": "inert", "reason": "publication_required", "port": 443,
                        "claimGeneration": 1 })
            })
            .collect();
        let stops = part.state == "stopping";
        let observed: Vec<_> = (0..part.copies)
            .map(|copy| {
                json!({ "replica": copy, "state": if stops { "not_ready" } else { "ready" },
                        "exits": if stops { 6 } else { 0 }, "restarts": if stops { 6 } else { 0 },
                        "generation": 1, "permitId": copy + 1, "sequence": 1,
                        "stopEvidence": null })
            })
            .collect();
        let steps: Vec<_> = (0..part.copies)
            .map(|copy| {
                json!({ "replica": copy,
                        "remotePlacement": { "state": "placed", "nodeId": node(copy) } })
            })
            .collect();
        self.services.push(json!({
            "id": service, "version": 1, "generation": 1, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
            "project": scope, "observed": observed, "replicaSteps": steps,
            "ingressRoutes": published,
            "spec": { "name": part.name, "schemaVersion": 1, "workload": { "kind": "service",
                "config": { "architecture": "aarch64", "replicas": part.copies, "containers": [{
                    "name": "main", "image": { "id": IMAGE },
                    "ports": [{ "name": "http", "port": 8080 }],
                    "resources": { "cpuMillicores": 500, "memoryBytes": 536_870_912,
                                   "diskBytes": 0, "gpuMemoryBytes": 0 },
                    "restartPolicy": "always", "secrets": [], "volumes": volumes,
                }] } } },
        }));
        if let Some((_, size)) = folder {
            // The third is nearly full, and the others have room.
            let percent = if number == 3 {
                95
            } else {
                20 + number as u64 * 3 % 50
            };
            let used = (size << 30) / 100 * percent;
            self.volumes.push(json!({
                "id": volume, "version": 1, "generation": 1, "state": "desired",
                "project": scope,
                "managedBy": { "kind": "direct" }, "drift": null,
                "usage": { "totalBytes": size << 30, "usedBytes": used,
                           "availableBytes": (size << 30) - used },
                "spec": { "name": format!("{}-data", part.name), "sizeBytes": size << 30,
                          "placement": { "kind": "local", "nodeId": node(0) } },
                "observed": { "attached": true, "copyId": id(0x4c, number),
                              "sizeBytes": size << 30 },
                "conditions": if number == 3 { json!(["nearly_full"]) } else { json!([]) },
            }));
        }
        if let Some(hostname) = hostname {
            self.routes.push(json!({
                "id": route, "version": 1, "generation": 1, "state": "desired",
                "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
                "observed": [], "project": scope,
                "spec": { "name": part.name, "schemaVersion": 1,
                    "workload": { "kind": "route", "config": {
                        "listener": { "kind": "https", "hostname": hostname },
                        "backend": { "kind": "service", "serviceId": service, "port": "http" },
                        "audience": "public" } } },
            }));
        }
    }

    /// Answers one read of everything in the shop.
    pub(crate) fn answer(&self, fixture: &Fixture) {
        self.answer_without_places(fixture);
        let places = json!({ "places": self.places });
        fixture
            .api
            .reply("getProjectCanvas", FakeResponse::new(200, places));
    }

    /// Answers the shop's data when a test keeps the saved layout separately.
    pub(crate) fn answer_without_places(&self, fixture: &Fixture) {
        // Each hostname works, which only its claim says.
        let routes = self.routes.clone();
        fixture.api.reply_by("getHostname", move |request| {
            let id = request
                .path
                .rsplit('/')
                .nth(1)
                .expect("a route in the path");
            let route = routes.iter().find(|route| route["id"] == id);
            match route {
                Some(route) => FakeResponse::new(
                    200,
                    json!({
                        "routeId": route["id"],
                        "hostname": route["spec"]["workload"]["config"]["listener"]["hostname"],
                        "generation": 1, "state": "active", "verification": null,
                        "txtName": "_canaveral.example.com", "txtValue": "proof-example-1",
                        "nodes": [NODE_ONE, NODE_TWO], "readyNodes": [NODE_ONE, NODE_TWO],
                        "certificate": {
                            "state": "ready", "expiresAt": 1_796_515_200,
                            "failureReason": null, "lastAttemptAt": null, "wrappingKeyIssue": null,
                        },
                    }),
                ),
                None => FakeResponse::problem(404, "not_found"),
            }
        });
        let services = self.services.clone();
        fixture.api.reply_by("getService", move |request| {
            let id = request
                .path
                .rsplit('/')
                .next()
                .expect("a service in the path");
            match services.iter().find(|service| service["id"] == id) {
                Some(service) => FakeResponse::new(200, service.clone()),
                None => FakeResponse::problem(404, "not_found"),
            }
        });
        self.answer_lists(fixture);
        self.answer_apps(fixture);
    }

    fn answer_apps(&self, fixture: &Fixture) {
        if let Some(apps) = &self.apps {
            let apps = FakeResponse::new(200, apps.clone());
            fixture.api.reply("listShownApps", apps);
        } else {
            fixture.answer_empty_history();
            fixture
                .api
                .reply_by("listShownApps", |_| FakeResponse::problem(403, "forbidden"));
        }
    }

    /// Shows a service to the members, of whom one says that it does not work.
    pub(crate) fn report(&mut self, service: usize) {
        let id = self.services[service]["id"].as_str().expect("an ID");
        let mut app = app(id, "Lunch list", "works");
        app["reportedAt"] = json!(1_880);
        app["reportedBy"] = json!("Lin Example");
        self.apps = Some(json!({
            "items": [app], "manages": true, "admins": ["Ada Example"], "clock": 2_000,
        }));
    }

    /// Takes in the service that the Console asked for, healthy at once.
    /// Everything that is read after `answer` has the service.
    pub(crate) fn create(&mut self, fixture: &Fixture, answer: FakeReply) {
        let request = || {
            let mut requests = fixture.api.requests();
            requests.retain(|request| request.operation == "createService");
            assert!(requests.len() < 2, "only one service is created");
            requests.pop()
        };
        // The request goes out on a thread of the SDK.
        let request = (0..5_000).find_map(|_| {
            thread::sleep(Duration::from_millis(1));
            request()
        });
        let service = self.take_in(&request.expect("a service is created"));
        self.answer(fixture);
        self.answer_panel(fixture);
        answer.send(FakeResponse::new(201, service));
    }

    /// Takes in the service of this request, healthy at once.
    pub(crate) fn take_in(&mut self, request: &FakeRequest) -> Value {
        let id = request.path.rsplit('/').next().unwrap().to_owned();
        let asked = &request.body["spec"];
        let mut service = Self::new(1).services.remove(0);
        service["id"] = json!(id);
        service["spec"]["name"] = asked["name"].clone();
        for field in ["containers/0/image", "containers/0/resources", "replicas"] {
            let field = format!("/workload/config/{field}");
            let asked = asked.pointer(&field).unwrap().clone();
            *service["spec"].pointer_mut(&field).unwrap() = asked;
        }
        let copies = service["spec"]["workload"]["config"]["replicas"].as_u64();
        for field in ["observed", "replicaSteps"] {
            let all = service[field].as_array_mut().unwrap();
            all.truncate(copies.unwrap() as usize);
        }
        self.services.push(service.clone());
        service
    }

    /// Answers the reads of the panel of one service, which are its own.
    pub(crate) fn answer_panel(&self, fixture: &Fixture) {
        fixture.answer_empty_history();
        // While the panel stays open its use is read again and again.
        for _ in 0..3 {
            let used = FakeResponse::new(200, no_use());
            fixture.api.reply("getServiceMetrics", used);
        }
        self.answer_apps(fixture);
    }

    /// Answers the lists that the panel shares with other screens. The Console
    /// keeps them, so they are read again after the panel is gone.
    pub(crate) fn answer_lists(&self, fixture: &Fixture) {
        // The list leaves out where the copies are and what is published.
        let services: Vec<_> = self.services.iter().cloned().map(without_details).collect();
        for (operation, items) in [
            ("listServices", &services),
            ("listRoutes", &self.routes),
            ("listVms", &self.vms),
            ("listVolumes", &self.volumes),
            ("listDatabases", &self.databases),
            ("listSecrets", &self.secrets),
        ] {
            let page = json!({ "items": items, "nextCursor": null, "watchCursor": "c1" });
            fixture
                .api
                .reply_by(operation, move |_| FakeResponse::new(200, page.clone()));
        }
    }
}

fn without_details(mut service: Value) -> Value {
    let fields = service.as_object_mut().expect("a service is an object");
    fields.remove("replicaSteps");
    fields.remove("ingressRoutes");
    service
}
