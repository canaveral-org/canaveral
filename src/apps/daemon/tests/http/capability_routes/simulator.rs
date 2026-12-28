//! A project borrows a simulator that a Mac lends: over the API, with the
//! client's commands and as an agent.

use super::{rfb::mcp::Peer, *};
use canaverald::ephemeral_scheduler::Offers;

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
