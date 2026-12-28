//! A project borrows a simulator that a Mac lends: over the API, with the
//! client's commands and as an agent.

use super::{rfb::mcp::Peer, *};
use canaverald::{
    capability_lines::{Answer, Ask, CarriedConnector, CarriedTargets, Carrier},
    ephemeral_scheduler::Offers,
};

const PHONE: &str = "iPhone-17e@iOS-27-3";

/// The fixture's node lends its simulators to one organisation.
async fn lend(f: &Fixture, organisation_id: Uuid, offers: &Offers) {
    let local = async || {
        let kind = QueryKind::LocalNode { node_id: f.node };
        let query = Query {
            actor: Actor::Internal,
            at: time(),
            kind,
        };
        match f.s.read(query).await.unwrap().unwrap().value {
            View::Resource(Resource::Node(local)) => local,
            _ => panic!("missing local node"),
        }
    };
    let mut inventory = local().await.inventory;
    // The fixture's own node is too small for a simulator.
    inventory.memory_bytes = 64 << 30;
    inventory.disk = Some(DiskInventory {
        total_bytes: 64 << 30,
        available_bytes: 64 << 30,
    });
    inventory.reported_at += 1;
    let node = NodeActor {
        node_id: f.node,
        incarnation: local().await.cluster.incarnation,
    };
    proposal(
        &f.s,
        Actor::Node(node),
        Mutation::ReportInventory {
            node_id: node.node_id,
            incarnation: node.incarnation,
            inventory,
        },
        None,
        time(),
    )
    .await;
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node,
            name: None,
            tenancy: Some(NodeTenancy::Dedicated { organisation_id }),
            roles: Some(NodeRoles {
                control: true,
                host: [HostRole::MobileDevice].into(),
            }),
            budgets: Some(NodeBudgets {
                ephemeral: SIMULATOR_RESOURCES,
                ..Default::default()
            }),
        },
        Some(local().await.version),
        time(),
    )
    .await;
    offers.record(EphemeralOffer {
        node,
        kind: EphemeralKind::MobileDevice,
        workload_kind: WorkloadKind::IosSimulator,
        access: [NetworkAccess::Internet].into(),
        // None can start now, so a request waits.
        largest: Resources::default(),
        images: [PHONE, "iPad-A16@iOS-27-2"]
            .map(|name| EphemeralImage {
                project: None,
                name: name.into(),
                architecture: "aarch64".into(),
            })
            .into(),
    });
}

#[tokio::test]
async fn a_project_borrows_a_simulator_with_the_api_the_client_and_an_agent() {
    let f = Fixture::build().await;
    let offers = Arc::new(Offers::default());
    lend(&f, f.org, &offers).await;
    let mut diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    diagnostics.offers = Arc::clone(&offers);
    let listener = BoundListener::bind(ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    })
    .await
    .unwrap();
    let server = Server::launch(listener, f.s.clone(), Some(diagnostics));

    let path = format!("{}/ephemeral-choices", f.project_path());
    let read = async |auth: &str| {
        server
            .send(Method::GET, &path, f.auth(auth), None, None)
            .await
    };
    let choices = read("project_key").await;
    choices.assert_status(200);
    assert_eq!(
        choices.json()["items"][1],
        json!({"kind": "mobile_device", "workloadKind": "ios_simulator", "image": PHONE,
            "architecture": "aarch64", "access": ["internet"],
            "minimum": {"cpuMillicores": 2000, "memoryBytes": 6_u64 << 30,
                "diskBytes": 8_u64 << 30, "gpuMemoryBytes": 0}})
    );
    for outsider in ["foreign_organisation_owner", "foreign_project_key"] {
        assert!(matches!(read(outsider).await.status, 403 | 404));
    }

    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session");
    let owner = f.auth("project_admin").0.as_deref().unwrap();
    let token = owner.strip_prefix("Bearer ").unwrap();
    private_test_file(
        &session,
        &json!({"token": token, "origin": server.base}).to_string(),
    );
    let (org, project) = (f.org.to_string(), f.project.project_id.to_string());
    let run = async |tail: &[&str]| {
        let mut args = vec!["simulator", "--organisation", &org, "--project", &project];
        args.extend_from_slice(tail);
        cli_output(&server, &session, &args).await
    };
    let answered = async |tail: &[&str]| -> Value {
        let output = run(tail).await;
        let problem = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{problem}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let list = answered(&["list"]).await;
    assert_eq!(
        list["items"][0],
        json!({"device": "iPhone 17e", "ios": "27.3", "image": PHONE})
    );
    let request = id(6101).to_string();
    let borrow = ["borrow", "iphone 17e", "--ios", "27", "--minutes", "30"];
    let borrow: Vec<_> = borrow
        .into_iter()
        .chain(["--wait", "0", "--id", &request])
        .collect();
    let borrowed = answered(&borrow).await;
    assert_eq!(borrowed["id"], json!(request));
    assert_eq!(borrowed["state"], "waiting");
    assert_eq!(borrowed["spec"]["image"], PHONE);
    assert_eq!(borrowed["spec"]["durationSeconds"], 1800);
    let returned = answered(&["return", &request]).await;
    assert_eq!(returned["state"], "cancelled");
    let absent = run(&["borrow", "iPhone 17e", "--ios", "26"]).await;
    assert_eq!(absent.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&absent.stderr).contains("It is there with iOS 27.3"));

    let scope = ["key", "--organisation", &org, "--project", &project];
    let create = ["create", "Agent", "--ephemeral-use"];
    let made = cli(&server, &session, &[&scope[..], &create[..]].concat()).await;
    let key = made["token"].as_str().unwrap();
    let mut agent = Peer::new(&server.base, f.project, key);
    let list = agent.success("simulator_list", json!({})).await;
    let items = &list["structuredContent"]["value"]["items"];
    assert_eq!(items[1]["device"], "iPad A16");
    let ask = |device: &str| json!({"requestId": id(6102), "operationId": id(6103), "device": device, "minutes": 5});
    let absent = agent.call("simulator_borrow", ask("iPhone 3G")).await;
    assert_eq!(absent["isError"], true);
    assert_eq!(
        absent["structuredContent"],
        json!({"code": "simulator_not_available",
            "message": "No Mac lends iPhone 3G. There is: iPad A16, iPhone 17e"})
    );
    let borrowed = agent.success("simulator_borrow", ask("iPad")).await;
    let borrowed = &borrowed["structuredContent"]["value"];
    assert_eq!(borrowed["state"], "waiting");
    assert_eq!(borrowed["spec"]["image"], "iPad-A16@iOS-27-2");
    agent.finish(&[key]).await;

    // A Mac that lends to another organisation is not there for this one.
    lend(&f, f.foreign_org, &offers).await;
    assert_eq!(read("project_key").await.json()["items"], json!([]));
    server.stop().await;
}

const APP: &str = "studio.example.hello";

/// The header of a picture, which is all that a client looks at.
fn picture(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(width.to_be_bytes());
    png.extend(height.to_be_bytes());
    png
}

/// Stands in for the Mac: it takes one app, refuses the second, and reports what it was
/// asked.
async fn serve_simulator(mut line: Carrier, asked: mpsc::UnboundedSender<(u64, String, Value)>) {
    use cap::Operation::*;
    let mut incoming = None;
    let mut installed = false;
    while let Some(job) = line.next().await {
        let request = match job.ask {
            Ask::Call { request, .. } => request,
            Ask::Picture { .. } => {
                let answer = Answer::Picture {
                    width: 591,
                    height: 1024,
                    bytes: picture(591, 1024),
                };
                let _ = job.answer.send(Ok(answer));
                continue;
            }
            Ask::Release => {
                let _ = job.answer.send(Ok(Answer::Released));
                continue;
            }
        };
        let number = request.mutation.unwrap_or(0);
        let reply = match request.operation {
            FilesUpload => {
                let (transfer, offset) = match request.args().unwrap() {
                    cap::Upload::Begin(begin) => {
                        incoming = Some(cap::Verifier::new(begin.manifest, 1 << 20).unwrap());
                        (number, 0)
                    }
                    cap::Upload::Chunk(chunk) => {
                        let check = incoming.as_mut().unwrap();
                        check.chunk(chunk.offset, &chunk.data).unwrap();
                        (chunk.transfer, check.offset())
                    }
                    cap::Upload::Finish(end) => {
                        let check = incoming.take().unwrap();
                        check.finish().unwrap();
                        (end.transfer, check.offset())
                    }
                    step => (number, format!("{step:?}").len() as u64),
                };
                cap::Reply::Ok(json!({"transfer": transfer, "offset": offset}))
            }
            AppsInstall if installed => cap::Reply::Error(cap::Error::InvalidRequest),
            AppsInstall => {
                installed = true;
                cap::Reply::Ok(json!({"app": APP}))
            }
            AppsList => {
                cap::Reply::Ok(json!({"entries": [{"app": APP}], "skipped": 0, "cursor": null}))
            }
            AccessibilityQuery => cap::Reply::Ok(json!({"entries": [
                {"id": "e1", "parent": null, "role": "Button", "name": "Sign in"}], "skipped": 0, "cursor": null})),
            _ => cap::Reply::Ok(json!({})),
        };
        let step = request.arguments["step"].as_str().unwrap_or_default();
        let name = format!("{} {step}", request.operation.wire_name().unwrap());
        let mut arguments = request.arguments.clone();
        arguments.as_object_mut().unwrap().remove("data");
        asked.send((number, name.trim().into(), arguments)).unwrap();
        let _ = job.answer.send(Ok(Answer::Reply(reply)));
    }
}

#[tokio::test]
async fn an_agent_controls_the_simulator_that_another_mac_lends_it() {
    use cap::Operation::*;
    let f = Fixture::build().await;
    let (request, lease) = (id(6200), id(6201));
    seed_ephemeral_matrix(&f, "submitEphemeral").await;
    reserve(&f, 6200, 6201, 1).await;
    let targets = Arc::new(CarriedTargets::default());
    // The API runs on a node that does not hold the lease.
    let connector = Arc::new(CarriedConnector(Arc::clone(&targets)));
    let changes = ChangeSignal::default();
    let server = start(f.s.clone(), id(6299), connector, changes).await;
    let mut agent = Peer::new(&server.base, f.project, &f.key);
    let scope = json!({"requestId": request, "leaseId": lease});
    let absent = agent.call("capabilities_list", scope.clone()).await;
    assert_eq!(absent["structuredContent"]["code"], "capability_remote");

    let offer = cap::Advertisement {
        managed_staging: false,
        version: cap::VERSION,
        operations: vec![
            DisplayOpen,
            DisplayFrames,
            DisplayClose,
            InputGestures,
            AccessibilityQuery,
            AccessibilityAct,
            FilesUpload,
            AppsInstall,
            AppsLaunch,
            AppsList,
        ],
        limits: cap::Limits::default(),
    };
    let holder = NodeActor {
        node_id: f.node,
        incarnation: 1,
    };
    let line = targets.carry(holder, lease, offer).unwrap();
    let (asked, mut asks) = mpsc::unbounded_channel();
    let mac = tokio::spawn(serve_simulator(line, asked));
    let found = agent.success("capabilities_list", scope.clone()).await;
    let found = &found["structuredContent"]["value"];
    let offered = found["advertisement"]["operations"].as_array().unwrap();
    assert!(offered.contains(&json!("apps.install")), "{found}");
    let with = |number: Option<u64>, fields: Value| {
        let mut args = scope.clone();
        args["channel"] = found["channel"].clone();
        if let Some(number) = number {
            args["mutation"] = json!(number);
            args["operationId"] = json!(id(6300 + u128::from(number)));
        }
        let fields = fields.as_object().unwrap().clone();
        args.as_object_mut().unwrap().extend(fields);
        args
    };

    let folder = tempfile::tempdir().unwrap();
    let app = folder.path().join("Hello.app");
    std::fs::create_dir(&app).unwrap();
    // Too random to become smaller than three parts.
    let noise: Vec<u8> = (0..2500u32)
        .flat_map(|part| cap::Manifest::of(&part.to_be_bytes()).sha256.into_bytes())
        .collect();
    std::fs::write(app.join("Hello"), noise).unwrap();
    let secret = folder.path().join("notes.txt");
    std::fs::write(&secret, "private").unwrap();
    let refused = agent
        .call("apps_install", with(Some(1), json!({"file": secret})))
        .await;
    assert_eq!(refused["structuredContent"]["code"], "not_an_app");
    let installed = agent
        .success("apps_install", with(Some(1), json!({"file": app})))
        .await;
    let installed = &installed["structuredContent"]["value"];
    assert_eq!(installed["app"], APP);
    let next = installed["nextMutation"].as_u64().unwrap();
    let mut steps = Vec::new();
    while let Ok(step) = asks.try_recv() {
        steps.push(step);
    }
    let numbers: Vec<_> = steps.iter().map(|(number, ..)| *number).collect();
    assert_eq!(numbers, (1..next - 1).collect::<Vec<_>>());
    let names: Vec<_> = steps.iter().map(|(_, name, _)| &**name).collect();
    assert_eq!(names[..2], ["files.upload begin", "files.upload chunk"]);
    assert!(names.len() > 5, "{names:?}");
    assert_eq!(
        names[names.len() - 2..],
        ["files.upload finish", "apps.install"]
    );
    // The Mac does not learn where the app was.
    assert!(steps
        .iter()
        .all(|step| !step.2.to_string().contains("Hello")));

    let launch = with(Some(next), json!({"app": APP}));
    agent.success("apps_launch", launch).await;
    let (.., launched) = asks.recv().await.unwrap();
    assert_eq!(launched, json!({"app": APP}));
    let apps = agent
        .success("apps_list", with(None, json!({"limit": 20})))
        .await;
    assert_eq!(apps["structuredContent"]["value"]["entries"][0]["app"], APP);
    let search = with(None, json!({"selector": "sign", "limit": 5}));
    let elements = agent.success("accessibility_query", search).await;
    assert_eq!(
        elements["structuredContent"]["source"],
        "Untrusted target output"
    );
    let node = &elements["structuredContent"]["value"]["entries"][0]["id"];
    let press = with(Some(next + 1), json!({"node": node, "action": "press"}));
    agent.success("accessibility_act", press).await;
    let shot = agent
        .success("display_screenshot", with(Some(next + 2), json!({})))
        .await;
    assert_eq!(
        shot["content"][1]["data"],
        json!(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            picture(591, 1024)
        ))
    );
    let point = json!({"touch": 0, "x": 295, "y": 900, "time_ms": 0});
    let swipe = with(Some(next + 4), json!({"points": [point]}));
    agent.success("input_gestures", swipe).await;

    // An app that the simulator refuses leaves no upload, and the numbers go on.
    while asks.try_recv().is_ok() {}
    let again = agent
        .call("apps_install", with(Some(next + 5), json!({"file": app})))
        .await;
    assert_eq!(again["isError"], true);
    assert_eq!(again["structuredContent"]["code"], "invalid_request");
    let after = &again["structuredContent"]["nextMutation"];
    let mut last = None;
    while let Ok(step) = asks.try_recv() {
        last = Some(step);
    }
    let (number, name, _) = last.unwrap();
    assert_eq!(name, "files.upload abort");
    assert_eq!(after, &json!(number + 1));

    // Once the Mac is gone its simulator cannot be reached.
    mac.abort();
    let _ = mac.await;
    let gone = agent
        .call("apps_list", with(None, json!({"limit": 20})))
        .await;
    assert_eq!(gone["isError"], true);
    agent.finish(&[&f.key]).await;
    server.stop().await;
}
