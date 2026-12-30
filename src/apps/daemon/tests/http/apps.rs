//! The apps a project shows to its members (CVRL-309), over the API: who may
//! see, choose and change what, and what a member can learn besides.

use super::*;

const SHOWN: u128 = 1301;
const HIDDEN: u128 = 1302;

fn tile(name: &str) -> Value {
    json!({
        "name": name,
        "icon": "chat",
        "description": "Talk to each other.",
        "opens": {"kind": "port", "port": "http"},
    })
}

fn service(name: &str) -> PermanentSpec {
    let mut service = PermanentSpec {
        name: name.into(),
        ..permanent_spec(PermanentKind::Service)
    };
    let PermanentConfig::Service(config) = &mut service.workload else {
        unreachable!()
    };
    config.containers[0].ports[0].clients = Some(true);
    config.containers[0].ports.push(ServicePort {
        name: "maintenance".into(),
        port: 9090,
        clients: None,
    });
    service
}

/// A project with a service that members see and one that they do not.
async fn seed(f: &Fixture, server: &Server) -> String {
    let base = f.project_path();
    let admin = f.auth("project_admin");
    for (n, name) in [(SHOWN, "team-chat"), (HIDDEN, "payroll")] {
        server
            .send(
                Method::PUT,
                &format!("{base}/services/{}", id(n)),
                admin,
                Some(json!({"spec": service(name)})),
                None,
            )
            .await
            .assert_status(201);
    }
    server
        .send(
            Method::PUT,
            &format!("{base}/apps/{}", id(SHOWN)),
            admin,
            Some(tile("Team chat")),
            None,
        )
        .await
        .assert_status(204);
    base
}

async fn apps(server: &Server, base: &str, auth: &Auth) -> Value {
    let reply = server
        .send(Method::GET, &format!("{base}/apps"), auth, None, None)
        .await;
    reply.assert_status(200);
    reply.json()
}

/// Each line of "Who may do what", for a member and for an admin.
#[tokio::test]
async fn members_use_shown_apps_and_only_admins_choose_them() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let base = seed(&f, &server).await;
    let (admin, member) = (f.auth("project_admin"), f.auth("member"));
    let app = |n| format!("{base}/apps/{}", id(n));

    // See and open the shown apps: both. A member learns the tile, its state
    // and whom to ask, and nothing that only an admin needs.
    let seen = apps(&server, &base, member).await;
    let clock = seen["clock"].as_u64().unwrap();
    assert!(clock > 0);
    assert_eq!(
        seen,
        json!({
            "items": [{
                "id": id(SHOWN), "name": "Team chat", "icon": "chat",
                "description": "Talk to each other.", "state": "starting",
                "since": null, "url": null, "port": "http", "favourite": false, "reportedAt": null,
            }],
            "manages": false,
            "admins": ["Test account"],
            "clock": clock,
        })
    );
    let managed = apps(&server, &base, admin).await;
    assert_eq!(managed["manages"], true);
    assert_eq!(managed["items"][0]["port"], "http");
    assert_eq!(
        managed["items"][0]["opens"],
        json!({"kind": "port", "port": "http"})
    );

    // See that other services and databases exist: only an admin.
    for kind in [
        "services",
        "vms",
        "routes",
        "volumes",
        "databases",
        "work-queue",
    ] {
        let list = format!("{base}/{kind}");
        server
            .send(Method::GET, &list, member, None, None)
            .await
            .code(ErrorCode::Forbidden);
        server
            .send(Method::GET, &list, admin, None, None)
            .await
            .assert_status(200);
    }

    // Choose what is shown, its name and its icon: only an admin.
    for (method, path, body) in [
        (Method::PUT, app(HIDDEN), Some(tile("Payroll"))),
        (Method::PUT, app(SHOWN), Some(tile("Renamed"))),
        (Method::DELETE, app(SHOWN), None),
        (Method::DELETE, format!("{}/report", app(SHOWN)), None),
    ] {
        server
            .send(method, &path, member, body, None)
            .await
            .code(ErrorCode::Forbidden);
    }
    server
        .send(Method::PUT, &app(SHOWN), admin, Some(tile("Chat")), None)
        .await
        .assert_status(204);
    assert_eq!(
        apps(&server, &base, member).await["items"][0]["name"],
        "Chat"
    );

    // Choose favourites: each for themselves.
    let favourite = format!("{}/favourite", app(SHOWN));
    for (auth, chosen) in [(member, true), (admin, false)] {
        server
            .send(
                Method::PUT,
                &favourite,
                auth,
                Some(json!({"favourite": chosen})),
                None,
            )
            .await
            .assert_status(204);
    }
    for (auth, chosen) in [(member, true), (admin, false)] {
        assert_eq!(
            apps(&server, &base, auth).await["items"][0]["favourite"],
            chosen
        );
    }

    // Restart or change an app: only an admin.
    let path = format!("{base}/services/{}", id(SHOWN));
    let edit = json!({"spec": {"replicas": 2}});
    server
        .send(Method::PATCH, &path, member, Some(edit), Some(1))
        .await
        .code(ErrorCode::NotFound);

    // Another project's people and keys have no part in it.
    for (actor, code) in [
        ("organisation_owner", ErrorCode::Forbidden),
        ("project_key", ErrorCode::Forbidden),
        ("foreign_organisation_owner", ErrorCode::NotFound),
        ("foreign_project_key", ErrorCode::NotFound),
        ("operator", ErrorCode::NotFound),
        ("unauthenticated", ErrorCode::Unauthenticated),
    ] {
        for (method, path, body) in [
            (Method::GET, format!("{base}/apps"), None),
            (Method::PUT, app(HIDDEN), Some(tile("Payroll"))),
            (Method::PUT, format!("{}/report", app(SHOWN)), None),
        ] {
            let reply = server.send(method, &path, f.auth(actor), body, None).await;
            assert_eq!(reply.status, code.status(), "{actor} {path}");
            reply.code(code);
        }
    }

    // Hiding takes the tile away at once, with everything it held.
    server
        .send(Method::DELETE, &app(SHOWN), admin, None, None)
        .await
        .assert_status(204);
    assert_eq!(apps(&server, &base, member).await["items"], json!([]));
    server
        .send(Method::PUT, &app(SHOWN), admin, Some(tile("Chat")), None)
        .await
        .assert_status(204);
    assert_eq!(
        apps(&server, &base, member).await["items"][0]["favourite"],
        false
    );
    server.stop().await;
}

/// A tile opens only what its service has, and a project shows at most 50.
#[tokio::test]
async fn an_app_opens_a_port_or_public_address_of_its_own_service() {
    let f = Fixture::build_with_ingress(true).await;
    let server = f.serve().await;
    let base = seed(&f, &server).await;
    let admin = f.auth("project_admin");
    let route = |n: u128, service: u128, audience: RouteAudience| {
        let path = format!("{base}/routes/{}", id(n));
        let spec = PermanentSpec {
            name: format!("route-{n}"),
            workload: PermanentConfig::Route(RouteSpec {
                listener: RouteListener::Https {
                    hostname: format!("app-{n}.example.com"),
                    redirect_http: None,
                },
                backend: RouteBackend::Service {
                    service_id: id(service),
                    port: "http".into(),
                },
                audience,
            }),
            ..permanent_spec(PermanentKind::Route)
        };
        let body = json!({"spec": spec});
        let server = &server;
        async move {
            server
                .send(Method::PUT, &path, admin, Some(body), None)
                .await
                .assert_status(201);
        }
    };
    route(1310, SHOWN, RouteAudience::Public).await;
    route(1311, HIDDEN, RouteAudience::Public).await;
    route(1312, SHOWN, RouteAudience::MeshOnly).await;
    let put = |n: u128, body: Value| {
        let path = format!("{base}/apps/{}", id(n));
        let server = &server;
        async move {
            server
                .send(Method::PUT, &path, admin, Some(body), None)
                .await
        }
    };
    let opening = |opens: Value| {
        let mut body = tile("Chat");
        body["opens"] = opens;
        body
    };
    for refused in [
        json!({"kind": "port", "port": "admin"}),
        json!({"kind": "address", "routeId": id(1311)}),
        json!({"kind": "address", "routeId": id(1312)}),
        json!({"kind": "address", "routeId": id(1399)}),
    ] {
        put(SHOWN, opening(refused))
            .await
            .code(ErrorCode::AppTargetInvalid);
    }
    put(
        SHOWN,
        opening(json!({"kind": "address", "routeId": id(1310)})),
    )
    .await
    .assert_status(204);
    // The address is not published yet, so there is nothing to open.
    for auth in [f.auth("member"), admin] {
        let shown = apps(&server, &base, auth).await;
        assert_eq!(shown["items"][0]["url"], Value::Null);
        assert_eq!(shown["items"][0]["state"], "starting");
        assert!(shown["items"][0].get("port").is_none());
    }

    let closed = json!({"kind": "port", "port": "maintenance"});
    put(SHOWN, opening(closed.clone())).await.assert_status(204);
    let member = f.auth("member");
    let shown = apps(&server, &base, member).await;
    assert!(!shown.to_string().contains("maintenance"));
    assert!(shown["items"][0].get("port").is_none());
    let shown = apps(&server, &base, admin).await;
    assert_eq!(shown["items"][0]["opens"], closed);
    assert!(shown["items"][0].get("port").is_none());
    server
        .connect_request(
            &format!("{base}/services/{}/ports/maintenance/connect", id(SHOWN)),
            member,
        )
        .await
        .code(ErrorCode::ClientPortClosed);

    put(SHOWN, tile("Chat")).await.assert_status(204);
    let PermanentConfig::Service(mut spec) = service("team-chat").workload else {
        unreachable!()
    };
    spec.containers[0].ports[0].name = "replacement".into();
    server
        .send(
            Method::PATCH,
            &format!("{base}/services/{}", id(SHOWN)),
            admin,
            Some(json!({"spec": {"workload": {"config": {"containers": spec.containers}}}})),
            Some(1),
        )
        .await
        .assert_status(200);
    for auth in [f.auth("member"), admin] {
        let shown = apps(&server, &base, auth).await;
        assert_eq!(shown["items"][0]["id"], json!(id(SHOWN)));
        assert!(shown["items"][0].get("port").is_none());
        assert!(!shown.to_string().contains("replacement"));
    }

    ingress_cases::seed_hostnames(&f, true).await;
    put(991, opening(json!({"kind": "address", "routeId": id(995)})))
        .await
        .assert_status(204);
    for auth in [f.auth("member"), admin] {
        let shown = apps(&server, &base, auth).await;
        let addressed = shown["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["id"] == json!(id(991)))
            .unwrap();
        assert_eq!(addressed["url"], "https://app-995.example.com");
        assert!(addressed.get("port").is_none());
    }
    server
        .send(
            Method::DELETE,
            &format!("{base}/apps/{}", id(991)),
            admin,
            None,
            None,
        )
        .await
        .assert_status(204);

    put(1398, tile("Nothing")).await.code(ErrorCode::NotFound);
    for (field, value) in [
        ("name", json!("  ")),
        ("name", json!("a".repeat(65))),
        ("description", json!("a".repeat(161))),
        ("description", json!("two\nlines")),
        ("icon", json!("https://example.test/icon.png")),
    ] {
        let mut body = tile("Chat");
        body[field] = value;
        put(SHOWN, body).await.code(ErrorCode::InvalidRequest);
    }
    server.stop().await;
}

/// The real store decides who may connect. A test host supplies a copy for
/// the authorised target so the daemon can carry bytes without a container.
struct AppHost {
    store: Arc<MemoryStore>,
    copy: PermanentWork,
}

impl Store for AppHost {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.store.ephemeral_clock_available().await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        let for_app = matches!(&query.kind,
            QueryKind::ClientTarget { object, .. } | QueryKind::ClientDeviceTarget { object, .. }
                if *object == self.copy.object);
        let mut answer = self.store.read(query).await?;
        if for_app {
            if let Ok(Versioned {
                value: View::ClientTarget(target),
                ..
            }) = &mut answer
            {
                assert!(target.copies.is_empty());
                target.copies.push(self.copy);
            }
            if let Ok(Versioned {
                value: View::ClientDeviceTarget { target, .. },
                ..
            }) = &mut answer
            {
                assert!(target.copies.is_empty());
                target.copies.push(self.copy);
            }
        }
        Ok(answer)
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.store.propose(command).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

#[tokio::test]
async fn hiding_an_app_or_removing_a_member_closes_a_live_connection() {
    use canaverald::client_stream::Relay;
    use tokio::io::AsyncReadExt as _;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message;

    let f = Fixture::build().await;
    let node = NodeActor {
        node_id: id(1325),
        incarnation: 1,
    };
    let copy = PermanentWork {
        object: Object {
            collection: Collection::Permanent {
                project: f.project,
                resource_kind: PermanentKind::Service,
            },
            id: id(SHOWN),
        },
        replica: 0,
        permit: ReportPermit {
            id: 1,
            reservation_revision: Some(1),
            protection: PermanentProtection::Local,
            node,
            generation: 1,
        },
    };
    let store = Arc::new(AppHost {
        store: Arc::clone(&f.s),
        copy,
    });
    let relay = Arc::<Relay>::default();
    let mut diagnostics = Server::fixture_diagnostics::<AppHost, false>(
        &store,
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    diagnostics.clients = Some(relay.clone());
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let server = Server::launch(listener, store, Some(diagnostics));
    let base = seed(&f, &server).await;
    let (admin, member) = (f.auth("project_admin"), f.auth("member"));
    let device = server.enrol_device(member, Uuid::new_v4()).await;

    let service = format!("{base}/services/{}/ports/http/connect", id(SHOWN));
    let app = format!("{base}/apps/{}", id(SHOWN));
    for (path, version) in [
        (&app, None),
        (&format!("{base}/members/{}", id(53)), Some(1)),
    ] {
        let mut request = format!("ws{}/api/v1{service}", &server.base[4..])
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "sec-websocket-protocol",
            "canaveral.connect.device.v1".parse().unwrap(),
        );
        request
            .headers_mut()
            .insert("authorization", member.0.as_ref().unwrap().parse().unwrap());
        request
            .headers_mut()
            .insert("canaveral-client-device", device.parse().unwrap());
        let (client, mut host) = tokio::join!(connect_async(request), async {
            let job = timeout(Duration::from_secs(3), relay.take(node))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.offer.work, copy);
            let (daemon, host) = tokio::io::duplex(128);
            assert!(job.ready(daemon));
            host
        });
        let (mut client, _) = client.unwrap();
        let event =
            |message: Message| serde_json::from_str::<Value>(message.to_text().unwrap()).unwrap();
        let first = timeout(Duration::from_secs(3), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(event(first)["type"], "open");
        server
            .send(Method::DELETE, path, admin, None, version)
            .await
            .assert_status(204);
        timeout(Duration::from_millis(900), async {
            while let Some(message) = client.next().await {
                let message = message.unwrap();
                if message.is_text() {
                    let frame = event(message);
                    if frame["type"] == "problem" {
                        assert_eq!(frame["problem"]["code"], "not_found");
                        break;
                    }
                    assert_eq!(frame["type"], "credit");
                } else {
                    panic!("unexpected frame: {message:?}");
                }
            }
            let Message::Close(Some(closed)) = client.next().await.unwrap().unwrap() else {
                panic!("no close frame");
            };
            assert_eq!(u16::from(closed.code), 4404);
            assert_eq!(host.read(&mut [0]).await.unwrap(), 0);
        })
        .await
        .expect("the committed change closes the stream before the next periodic check");
        drop(client);
        server
            .connect_request(&service, member)
            .await
            .code(ErrorCode::NotFound);
        if version.is_none() {
            server
                .send(Method::PUT, &app, admin, Some(tile("Chat")), None)
                .await
                .assert_status(204);
        }
    }
    server.stop().await;
}

/// Telling the admins takes one request, and a second one changes nothing.
#[tokio::test]
async fn a_member_tells_the_admins_that_an_app_does_not_work() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let base = seed(&f, &server).await;
    let (admin, member) = (f.auth("project_admin"), f.auth("member"));
    let report = format!("{base}/apps/{}/report", id(SHOWN));
    let tell = |auth| server.send(Method::PUT, &report, auth, None, None);

    tell(member).await.assert_status(204);
    let told = apps(&server, &base, member).await["items"][0].clone();
    let at = told["reportedAt"].as_u64().unwrap();
    assert!(told.get("reportedBy").is_none(), "{told}");
    let seen = apps(&server, &base, admin).await["items"][0].clone();
    assert_eq!(seen["reportedAt"], at);
    assert_eq!(seen["reportedBy"], "Test account");

    testing::advance_memory_fixture_clock(&f.s, at + 60);
    tell(f.auth("multi_org_member")).await.assert_status(204);
    assert_eq!(
        apps(&server, &base, member).await["items"][0]["reportedAt"],
        at
    );

    server
        .send(Method::DELETE, &report, admin, None, None)
        .await
        .assert_status(204);
    assert_eq!(
        apps(&server, &base, member).await["items"][0]["reportedAt"],
        Value::Null
    );
    server.stop().await;
}

/// The tiles follow the grant: someone who is an admin in one project and a
/// member in another builds in the first and gets tiles in the second, and
/// loses them with their access.
#[tokio::test]
async fn tiles_follow_a_persons_role_in_each_project() {
    let f = Fixture::build().await;
    project_member(
        &f.s,
        session_actor(f.auth("organisation_owner")),
        f.empty_project,
        3,
        ProjectRole::Admin,
    )
    .await;
    let server = f.serve().await;
    let base = seed(&f, &server).await;
    let person = f.auth("member");
    let own = format!(
        "/organisations/{}/projects/{}",
        f.org, f.empty_project.project_id
    );
    server
        .send(Method::GET, &format!("{own}/services"), person, None, None)
        .await
        .assert_status(200);
    server
        .send(Method::GET, &format!("{base}/services"), person, None, None)
        .await
        .code(ErrorCode::Forbidden);
    assert_eq!(apps(&server, &own, person).await["items"], json!([]));
    assert_eq!(
        apps(&server, &base, person).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    server
        .send(
            Method::DELETE,
            &format!("{base}/members/{}", id(53)),
            f.auth("project_admin"),
            None,
            Some(1),
        )
        .await
        .assert_status(204);
    server
        .send(Method::GET, &format!("{base}/apps"), person, None, None)
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

/// Every operation on a named service, database, volume, route, virtual
/// machine or app answers a member the same whether it exists or not.
#[tokio::test]
async fn a_member_cannot_tell_a_hidden_resource_from_a_missing_one() {
    let mut f = Fixture::build().await;
    for kind in [
        PermanentKind::Vm,
        PermanentKind::Service,
        PermanentKind::Route,
    ] {
        let object = Object {
            collection: Collection::Permanent {
                project: f.project,
                resource_kind: kind,
            },
            id: id(995),
        };
        proposal(
            &f.s,
            session_actor(f.auth("project_admin")),
            Mutation::CreatePermanent {
                object,
                spec: Box::new(permanent_spec(kind)),
                manager: PermanentManager::Direct,
            },
            None,
            time(),
        )
        .await;
    }
    let admin = session_actor(f.auth("project_admin"));
    for mutation in [
        Mutation::CreateDatabase {
            object: database_object(f.project, id(995)),
            spec: DatabaseSpec {
                name: "ledger".into(),
                engine: PluginName::new("sqlite").unwrap(),
                server: None,
            },
            launch: None,
        },
        Mutation::CreateVolume {
            snapshot_id: None,
            manager: Default::default(),
            object: volume_object(f.project, id(995)),
            spec: VolumeSpec {
                name: String::new(),
                size_bytes: 4096,
                placement: VolumePlacement::Scheduled,
            },
        },
    ] {
        proposal(&f.s, admin, mutation, None, time()).await;
    }
    f.auth.remove("viewer");
    let server = f.serve().await;
    let member = f.auth("member");
    let mut checked = 0;
    for (method, template, operation) in operations() {
        if !template.contains("{resourceId}") {
            continue;
        }
        let name = operation["operationId"].as_str().unwrap();
        let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap();
        let mut case = route_case(template, name, "member", &f);
        for query in operation["parameters"].as_array().into_iter().flatten() {
            if query["in"] == "query" && query["required"] == true {
                case.path.push_str(&match query["name"].as_str() {
                    Some("nodeId") => format!("?nodeId={}", id(996)),
                    _ => "?output=running".to_owned(),
                });
            }
        }
        // Some cases name another ID so that the operation could succeed.
        let named = case.path.split('/').nth(6).unwrap().to_owned();
        let version = (matches!(method, Method::PATCH | Method::DELETE)
            || name.starts_with("manage")
            || matches!(name, "verifyHostname" | "startVolumeMove"))
        .then_some(1);
        let real = case
            .path
            .replace(named.split('?').next().unwrap(), &id(995).to_string());
        let missing = real.replace(&id(995).to_string(), &id(4242).to_string());
        let ask = async |path: String| {
            if ["connectService", "openVmScreen", "openVmSsh"].contains(&name) {
                return server.connect_request(&path, member).await;
            }
            let body = case.body.clone();
            let method = method.clone();
            server.send(method, &path, member, body, version).await
        };
        let (real, missing) = (ask(real).await, ask(missing).await);
        assert!(
            matches!(real.status, 403 | 404),
            "{name}: {} {}",
            real.status,
            String::from_utf8_lossy(&real.bytes)
        );
        real.identical_problem(&missing);
        checked += 1;
    }
    assert!(checked >= 25, "only {checked} operations name a resource");
    let project = f.project.project_id;
    let history = format!("{}/client-connections", f.project_path());
    let missing = history.replace(&project.to_string(), &id(4242).to_string());
    let denied = server.send(Method::GET, &history, member, None, None).await;
    denied.assert_status(404);
    denied.identical_problem(&server.send(Method::GET, &missing, member, None, None).await);

    let operator = f.auth("operator");
    let device = Uuid::new_v4();
    server.enrol_device(operator, device).await;
    let account = f.operator_account;
    let remove = format!("/accounts/{account}/devices/{device}");
    let missing = format!("/accounts/{account}/devices/{}", id(4242));
    let denied = server
        .send(Method::DELETE, &remove, member, None, None)
        .await;
    denied.assert_status(404);
    denied.identical_problem(
        &server
            .send(Method::DELETE, &missing, member, None, None)
            .await,
    );

    server.stop().await;
}

/// The project's change stream says nothing to a member about a service, a
/// volume or an app.
#[tokio::test]
async fn a_members_watch_does_not_mention_services() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let mut stream = server
        .watch(&watch_path("project", &f), f.auth("member"))
        .await;
    assert_eq!(frame(&mut stream).await["type"], "checkpoint");
    let base = seed(&f, &server).await;
    server
        .send(
            Method::PUT,
            &format!("{base}/volumes/{}", id(1320)),
            f.auth("project_admin"),
            Some(json!({"sizeBytes": 4096, "placement": {"kind": "scheduled"}})),
            None,
        )
        .await
        .assert_status(201);
    server
        .send(
            Method::PATCH,
            &base,
            f.auth("organisation_owner"),
            Some(json!({"name": "Renamed"})),
            Some(1),
        )
        .await
        .assert_status(200);
    // The first change that reaches the member is the project's own.
    let update = frame(&mut stream).await;
    assert_eq!(update["subject"]["kind"], "project", "{update}");
    server.stop().await;
}

/// The CLI gives an admin and a member the same rights as the API.
#[tokio::test]
async fn the_cli_shows_lists_and_hides_an_app() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    seed(&f, &server).await;
    let work = tempfile::tempdir().unwrap();
    let session = |actor: &str| {
        let path = work.path().join(actor);
        let token = f.auth(actor).0.as_deref().unwrap();
        let token = token.strip_prefix("Bearer ").unwrap();
        private_test_file(
            &path,
            &json!({"token": token, "origin": server.base}).to_string(),
        );
        path
    };
    let (admin, member) = (session("project_admin"), session("member"));
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let run = |session: PathBuf, args: Vec<String>| {
        let scope = ["app", "--organisation", &org, "--project", &project];
        let args: Vec<String> = scope.into_iter().map(str::to_owned).chain(args).collect();
        let server = &server;
        async move {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            cli(server, &session, &args).await
        }
    };
    let args = |args: &[&str]| args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let service = id(HIDDEN).to_string();
    let shown = args(&[
        "show",
        &service,
        "--name",
        "Payslips",
        "--description",
        "See what you earned.",
        "--icon",
        "document",
        "--port",
        "http",
    ]);
    run(admin.clone(), shown).await;
    run(member.clone(), args(&["favourite", &service])).await;
    run(member.clone(), args(&["report", &service])).await;
    let seen = run(member.clone(), args(&["list"])).await;
    let tile = &seen["items"][0];
    assert_eq!(tile["name"], "Payslips");
    assert_eq!(tile["icon"], "document");
    assert_eq!(tile["port"], "http");
    assert_eq!(tile["favourite"], true);
    assert!(tile["reportedAt"].is_u64(), "{seen}");
    let table_args = ["app", "--organisation", &org, "--project", &project, "list"];
    let table = cli_output_as(&server, &member, &table_args, "table").await;
    assert!(
        table.status.success(),
        "{}",
        String::from_utf8_lossy(&table.stderr)
    );
    let table = String::from_utf8(table.stdout).unwrap();
    assert!(table.lines().next().unwrap().contains("PORT"), "{table}");
    assert!(
        table
            .lines()
            .any(|row| row.contains("Payslips") && row.contains("http") && row.contains(&service)),
        "{table}"
    );

    run(member.clone(), args(&["favourite", &service, "--remove"])).await;
    run(admin.clone(), args(&["clear-report", &service])).await;
    let seen = run(member.clone(), args(&["list"])).await;
    assert_eq!(seen["items"][0]["favourite"], false);
    assert_eq!(seen["items"][0]["reportedAt"], Value::Null);

    run(admin, args(&["hide", &service])).await;
    let seen = run(member, args(&["list"])).await;
    assert_eq!(seen["items"].as_array().unwrap().len(), 1);
    assert_eq!(seen["items"][0]["name"], "Team chat");
    server.stop().await;
}
