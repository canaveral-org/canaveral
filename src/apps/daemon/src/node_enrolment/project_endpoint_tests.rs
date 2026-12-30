use super::*;
use crate::node_enrolment::{executor, member};
use crate::remote_placement::submit_at;
use canaveral_network::ProjectAnswer;
use canaveral_store::replication::MembershipChange;
use canaverald::{
    control_membership::{self, ServicesAtRisk},
    ControlMembershipRequest,
};

const RESOURCES: Resources = Resources {
    cpu_millicores: 100,
    memory_bytes: 4096,
    disk_bytes: 0,
    gpu_memory_bytes: 0,
};

/// Of the hosts here and of what they run. Control refuses a report that names
/// another one, and the daemon's own report names the machine's.
const ARCHITECTURE: &str = std::env::consts::ARCH;

/// The service that [`offer_service`] creates and the image it resolves.
pub(in crate::node_enrolment) fn fixture_service(name: &str) -> (PermanentSpec, ServiceImages) {
    let image = ImageRef {
        id: Uuid::from_u128(95),
    };
    let spec = PermanentSpec {
        schema_version: 1,
        name: name.into(),
        workload: PermanentConfig::Service(ServiceSpec {
            architecture: ARCHITECTURE.into(),
            replicas: 1,
            containers: vec![ServiceContainer {
                name: "fixture".into(),
                image: image.into(),
                resources: RESOURCES,
                ports: Vec::new(),
                health_check: None,
                restart_policy: RestartPolicy::Never,
                volumes: Vec::new(),
                secrets: Vec::new(),
                command: None,
                args: None,
                environment: None,
                model: None,
                temporary_folders: None,
            }],
            engine: None,
            stopped: false,
            internet_access: false,
        }),
    };
    let blob = RegistryBlob {
        digest: format!("sha256:{}", "bc".repeat(32)),
        size: 900,
        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
    };
    let images = [(
        image.id,
        RegistryImageDescriptor {
            name: RegistryRepository {
                registry: "registry.example".into(),
                repository: "fixture/hello".into(),
            },
            root: blob.clone(),
            manifest: blob,
            platform: if ARCHITECTURE == "x86_64" {
                RegistryPlatform::Amd64
            } else {
                RegistryPlatform::Arm64
            },
        },
    )]
    .into();
    (spec, images)
}

pub(in crate::node_enrolment) async fn offer_service(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    host: &Issued,
    time: PlacementTime,
    object: Object,
    name: &str,
) -> PermanentWork {
    let service = fixture_service(name);
    offer_spec(store, operator, controller, host, time, object, service).await
}

async fn offer_spec(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    host: &Issued,
    time: PlacementTime,
    object: Object,
    (spec, images): (PermanentSpec, ServiceImages),
) -> PermanentWork {
    let node = host.subject.actor();
    propose(
        store,
        None,
        operator,
        Mutation::CreatePermanent {
            object,
            spec: Box::new(spec),
            manager: PermanentManager::Direct,
        },
        Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(object.id.as_bytes()),
        }),
    )
    .await
    .unwrap();
    let submit = async |action| {
        submit_at(store, true, controller, action, None, time)
            .await
            .unwrap()
    };
    assert!(matches!(
        submit(RemotePlacement::ResolveImages {
            failure: None,
            object,
            generation: 1,
            images: Some(images)
        })
        .await,
        Applied::Resource(Resource::Permanent(_))
    ));
    let ledger_revision = fixture_node(store, node.node_id)
        .await
        .cluster
        .ledger_revision;
    assert!(matches!(
        submit(RemotePlacement::Reserve {
            object,
            replica: 0,
            generation: 1,
            node,
            ledger_revision
        })
        .await,
        Applied::Resource(Resource::Node(_))
    ));
    let Applied::PermanentPermit(permit) = submit(RemotePlacement::Offer {
        object,
        replica: 0,
        generation: 1,
        node,
    })
    .await
    else {
        panic!("no service permit");
    };
    PermanentWork {
        object,
        replica: 0,
        permit,
    }
}

/// What the host of [`container_host`] reports about itself.
pub(in crate::node_enrolment) fn container_inventory() -> NodeInventory {
    NodeInventory {
        features: SERVICE_FEATURES.map(String::from).into(),
        platform: HostPlatform::Linux,
        architecture: ARCHITECTURE.into(),
        logical_cpus: 2,
        memory_bytes: 1 << 30,
        gpu_memory_bytes: None,
        reported_at: 1,
        disk: None,
        os_name: None,
        os_version: None,
        virtualisation: None,
        health: None,
    }
}

/// The network key of the host that [`container_host`] enrols.
pub(in crate::node_enrolment) const MESH_KEY: [u8; 32] = [21; 32];

/// Enrols a container host that can take services of `projects`, all in one
/// organisation: with a budget, dedicated tenancy, and a published and
/// attested mesh key.
pub(in crate::node_enrolment) async fn container_host(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    (endpoint, ca): (SocketAddr, &PublicControlCa),
    projects: &[(ProjectScope, &str)],
    time: PlacementTime,
) -> (KeyPair, Issued) {
    let kind = (HostRole::Container, &container_inventory());
    dedicated_host(
        store,
        operator,
        controller,
        (endpoint, ca),
        projects,
        time,
        kind,
    )
    .await
}

/// The host of [`container_host`], with another role and its own report.
async fn dedicated_host(
    store: &SqliteStore,
    operator: Actor,
    controller: NodeActor,
    (endpoint, ca): (SocketAddr, &PublicControlCa),
    projects: &[(ProjectScope, &str)],
    time: PlacementTime,
    (role, inventory): (HostRole, &NodeInventory),
) -> (KeyPair, Issued) {
    let (key, host) = tests::enrol_host(
        store,
        operator,
        inventory,
        endpoint,
        std::slice::from_ref(ca),
        MESH_KEY,
        (role, None),
    )
    .await;
    let node = host.subject.actor();
    let organisation_id = projects[0].0.organisation_id;
    let version = fixture_node(store, node.node_id).await.version;
    let mut mutations = vec![
        (
            Mutation::CreateOrganisation {
                organisation_id,
                name: "Alias fixture".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
            None,
        ),
        (
            Mutation::ConfigureNode {
                node,
                name: None,
                roles: None,
                budgets: Some(NodeBudgets {
                    permanent: Resources {
                        cpu_millicores: 1000,
                        memory_bytes: 1 << 20,
                        ..RESOURCES
                    },
                    ..NodeBudgets::default()
                }),
                tenancy: Some(NodeTenancy::Dedicated { organisation_id }),
            },
            Some(version),
        ),
    ];
    mutations.extend(projects.iter().map(|&(project, name)| {
        (
            Mutation::CreateProject {
                project,
                name: name.into(),
                first_owner_id: Uuid::new_v4(),
            },
            None,
        )
    }));
    for (mutation, if_match) in mutations {
        let applied = settle(
            store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match,
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(&serde_json::to_vec(&mutation).unwrap()),
                }),
                mutation,
            }),
        )
        .await;
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    }

    // Commit synthetic placement evidence without starting a mesh or a container.
    publish_mesh(
        store,
        true,
        None,
        cluster_for(store, true).await.unwrap(),
        host.subject,
        &mesh::Request {
            nonce: Uuid::new_v4(),
            public_key: MESH_KEY,
            endpoint: "192.0.2.21:51820".parse().unwrap(),
            publish_new_key: true,
            previous_public: None,
            floor: None,
            applied: None,
        },
    )
    .await
    .unwrap();
    attest_host(store, controller, node, time).await;
    (key, host)
}

/// Commits that `controller` sees the published network key of `node`.
pub(in crate::node_enrolment) async fn attest_host(
    store: &SqliteStore,
    controller: NodeActor,
    node: NodeActor,
    time: PlacementTime,
) {
    let identity_revision = fixture_node(store, node.node_id)
        .await
        .cluster
        .identity
        .revision;
    let expires_at = placement::committed_clock(store).await.unwrap() + 5;
    let action = RemotePlacement::AttestMesh {
        node,
        identity_revision,
        expires_at,
        observed: time,
    };
    let attested = submit_at(store, true, controller, action, None, time).await;
    assert!(matches!(attested, Ok(Applied::Empty)));
}

/// Control as it was before readable names: it decodes only the version 1
/// request, and closes the connection on any other without a reply.
async fn serve_version_1(
    listener: TcpListener,
    store: Arc<SqliteStore>,
    authority: Authority,
    undecodable: Arc<AtomicU64>,
) {
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    enum Frame {
        PlacementV1 { request: Version1 },
    }
    #[derive(Deserialize)]
    #[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
    enum Version1 {
        ProjectEndpoints {
            nonce: Uuid,
            consumer: PermanentWork,
        },
    }
    let cluster = Arc::new(cluster_for(&store, true).await.unwrap());
    let acceptor = Authority::listener(cluster.clone(), authority.server_key().unwrap()).unwrap();
    loop {
        let (socket, _) = listener.accept().await.unwrap();
        let mut stream = acceptor.accept(socket).await.unwrap();
        let Ok(Frame::PlacementV1 {
            request: Version1::ProjectEndpoints { nonce, consumer },
        }) = read_frame(&mut stream, REQUEST_LIMIT).await
        else {
            undecodable.fetch_add(1, Ordering::AcqRel);
            continue;
        };
        let leaf = stream.get_ref().1.peer_certificates().unwrap()[0].clone();
        let (subject, _) = cluster.authenticate(&leaf).unwrap();
        let roster = store
            .applied_control_snapshot()
            .await
            .unwrap()
            .unwrap()
            .membership;
        let reply = endpoints_control::reply(
            &store,
            Some(roster),
            authority.node,
            subject,
            nonce,
            consumer,
            endpoints_control::Format::V1,
        )
        .await
        .unwrap();
        let reply = Reply::PlacementV1 { reply };
        let limit = placement::PROJECT_ENDPOINT_REPLY_BYTES;
        write_frame(&mut stream, &reply, limit).await.unwrap();
    }
}

#[tokio::test]
async fn authenticated_project_endpoint_aliases_match_ready_sqlite_rows() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let (stop, server) = serve_renewal_listener(
        listener,
        store.clone(),
        directory.path().to_owned(),
        Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch)),
    );
    let trusted = [authority.certificate.clone()];
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let other = ProjectScope {
        project_id: Uuid::from_u128(93),
        ..project
    };
    let controller = authority.node;
    let time = PlacementTime {
        boot: Uuid::from_u128(94),
        elapsed_nanos: 1,
    };
    let (key, host) = container_host(
        &store,
        operator,
        controller,
        (endpoint, &authority.certificate),
        &[(project, "Shop"), (other, "Other project")],
        time,
    )
    .await;
    let node = host.subject.actor();
    let submit = async |action| {
        submit_at(&store, true, controller, action, None, time)
            .await
            .unwrap()
    };
    let object = |project, id| Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(id),
    };
    let web = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(project, 96),
        "web",
    )
    .await;
    let waiting = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(project, 97),
        "waiting",
    )
    .await;
    let foreign = offer_service(
        &store,
        operator,
        controller,
        &host,
        time,
        object(other, 98),
        "web",
    )
    .await;
    for work in [web, foreign] {
        for (sequence, result) in [(1, RemoteResult::Accepted), (2, RemoteResult::Started)] {
            submit(RemotePlacement::Report {
                enrolment_key: public_key(&key),
                progress: RemoteProgress {
                    work,
                    sequence,
                    result,
                },
            })
            .await;
        }
    }

    let fetch = async |request| {
        tokio::time::timeout(DEADLINE, async {
            let mut connection = connect(&[endpoint], &trusted, Some((&key, &host)))
                .await
                .unwrap();
            write_frame(
                &mut connection,
                &Request::PlacementV1 { request },
                REQUEST_LIMIT,
            )
            .await
            .unwrap();
            read_frame::<Reply>(&mut connection, placement::PROJECT_ENDPOINT_REPLY_BYTES)
                .await
                .unwrap()
        })
        .await
        .expect("project endpoint exchange timed out")
    };
    for (consumer, ready) in [(waiting, web), (foreign, foreign)] {
        let nonce = Uuid::new_v4();
        let Reply::PlacementV1 {
            reply:
                placement::Reply::ProjectEndpointsV2 {
                    nonce: echoed,
                    controller: serving,
                    recipient,
                    snapshot,
                    aliases,
                    project_label,
                },
        } = fetch(placement::Request::ProjectEndpointsV2 { nonce, consumer }).await
        else {
            panic!("expected authenticated alias reply");
        };
        assert_eq!(
            (echoed, serving, recipient),
            (nonce, controller, host.subject)
        );
        assert_eq!(
            snapshot.project,
            consumer.object.collection.project().unwrap()
        );
        assert_eq!(aliases, BTreeMap::from([("web".into(), ready.object.id)]));
        // `Shop` is a label in lower case. `Other project` is none.
        assert_eq!(project_label.is_some(), consumer == waiting);
        assert_eq!(project_label.unwrap_or("shop".into()), "shop");
        let [row] = snapshot.endpoints.as_slice() else {
            panic!("expected one ready replica");
        };
        assert_eq!(
            (row.service_id, row.replica, row.permit),
            (ready.object.id, 0, ready.permit.id)
        );
        let (_, address) = store
            .host_project_networks(node, Some(ready))
            .await
            .unwrap();
        assert_eq!(Some(row.address), address);

        let nonce = Uuid::new_v4();
        let Reply::PlacementV1 {
            reply:
                placement::Reply::ProjectEndpoints {
                    nonce: echoed,
                    controller: serving,
                    recipient,
                    snapshot: legacy,
                },
        } = fetch(placement::Request::ProjectEndpoints { nonce, consumer }).await
        else {
            panic!("expected the existing v1 reply");
        };
        assert_eq!(
            (echoed, serving, recipient),
            (nonce, controller, host.subject)
        );
        assert_eq!(legacy, snapshot);
    }

    // This version's host, against this control and against one that knows
    // only the version 1 exchange. Every page after the first needs a newer
    // committed revision, or it proves no progress.
    let subject = host.subject;
    let checkpoint = control_proof::current(&store).await.unwrap();
    let member = |name: &str, endpoint| {
        let state_dir = directory.path().join(name);
        crate::private_file::private_state_dir(&state_dir).unwrap();
        member::MemberState::enrolled_fixture(
            &state_dir,
            &key,
            host.clone(),
            &checkpoint,
            vec![endpoint],
        )
    };
    let advance = async || {
        propose(
            store.as_ref(),
            None,
            operator,
            Mutation::CreateProject {
                project: ProjectScope {
                    project_id: Uuid::new_v4(),
                    ..project
                },
                name: "Unrelated".into(),
                first_owner_id: Uuid::new_v4(),
            },
            Some(Operation {
                id: Uuid::new_v4(),
                fingerprint: Fingerprint::of(b"advance the committed revision"),
            }),
        )
        .await
        .unwrap();
    };
    let address = async |work| {
        let (_, address) = store.host_project_networks(node, Some(work)).await.unwrap();
        vec![address.unwrap()]
    };
    let technical = |work: PermanentWork| format!("svc-{}", work.object.id);
    let alias = async |work| {
        let attached = technical(work).try_into().unwrap();
        ProjectAnswer::Alias(attached, Vec::new(), address(work).await)
    };
    let current = member("current", endpoint);
    let (mut shop, mut elsewhere) = (
        executor::ReadingHost::default(),
        executor::ReadingHost::default(),
    );
    for _ in 0..2 {
        shop.read(&current, subject, waiting).await.unwrap();
        elsewhere.read(&current, subject, foreign).await.unwrap();
        advance().await;
    }
    assert_eq!(shop.answer("web"), alias(web).await);
    assert_eq!(shop.answer("web.shop"), alias(web).await);
    // The other project has its own `web` and nothing of this one, by any name.
    assert_eq!(elsewhere.answer("web"), alias(foreign).await);
    assert_ne!(address(web).await, address(foreign).await);
    assert_eq!(shop.answer("web.other"), ProjectAnswer::Absent);
    for name in ["web.shop", "nothing.shop"] {
        assert_eq!(elsewhere.answer(name), ProjectAnswer::Unavailable);
    }
    assert_eq!(
        elsewhere.answer(&technical(web)),
        ProjectAnswer::Records(Vec::new(), Vec::new())
    );
    // The offered service is not ready, so its name is withheld.
    assert_eq!(shop.answer("waiting"), ProjectAnswer::Unavailable);

    // What the host may forget: control names the permits it still works on
    // and the last one it issued.
    let settled = async |state: &member::MemberState| {
        let request = placement::Request::SettledPermits {
            nonce: Uuid::new_v4(),
        };
        let (probe, _unused) = mesh::probe_channel();
        member::contact_placement(state, &key, request, probe).await
    };
    let Ok(placement::Reply::SettledPermits { through, open, .. }) = settled(&current).await else {
        panic!("expected the settled permits");
    };
    assert_eq!(through, foreign.permit.id);
    assert_eq!(open, [web, waiting, foreign]);

    // The label moves to the other project. While both have it neither
    // answers to it, and at no step does it lead from one to the other.
    let rename = async |project, name: &str| {
        let applied = settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match: Some(1),
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(name.as_bytes()),
                }),
                mutation: Mutation::EditProject {
                    project,
                    name: name.into(),
                },
            }),
        )
        .await;
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
    };
    rename(other, "SHOP").await;
    shop.read(&current, subject, waiting).await.unwrap();
    elsewhere.read(&current, subject, foreign).await.unwrap();
    for (host, own) in [(&shop, web), (&elsewhere, foreign)] {
        assert_eq!(host.answer("web.shop"), ProjectAnswer::Unavailable);
        assert_eq!(host.answer("web"), alias(own).await);
    }
    rename(project, "Store").await;
    elsewhere.read(&current, subject, foreign).await.unwrap();
    assert_eq!(elsewhere.answer("web.shop"), alias(foreign).await);
    assert_eq!(shop.answer("web.shop"), ProjectAnswer::Unavailable);
    shop.read(&current, subject, waiting).await.unwrap();
    assert_eq!(shop.answer("web.shop"), ProjectAnswer::Absent);
    assert_eq!(shop.answer("web.store"), alias(web).await);
    assert_eq!(elsewhere.answer("web.store"), ProjectAnswer::Absent);
    advance().await;

    let legacy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let legacy_endpoint = legacy_listener.local_addr().unwrap();
    let undecodable = Arc::new(AtomicU64::new(0));
    let legacy = tokio::spawn(serve_version_1(
        legacy_listener,
        store.clone(),
        authority,
        undecodable.clone(),
    ));
    let previous = member("previous", legacy_endpoint);
    let mut shop = executor::ReadingHost::default();
    for _ in 0..3 {
        shop.read(&previous, subject, waiting).await.unwrap();
        advance().await;
    }
    let records = ProjectAnswer::Records(Vec::new(), address(web).await);
    assert_eq!(shop.answer(&technical(web)), records);
    assert_eq!(shop.answer("web"), ProjectAnswer::Unavailable);
    // It was asked for names once, not on every read.
    assert_eq!(undecodable.load(Ordering::Acquire), 1);
    // It cannot say what the host may forget either, so the host keeps it all.
    assert!(settled(&previous).await.is_err());
    assert_eq!(undecodable.load(Ordering::Acquire), 2);
    // The upgraded control is noticed at the next retry.
    shop.retry_names();
    shop.read(&current, subject, waiting).await.unwrap();
    assert_eq!(shop.answer("web"), alias(web).await);
    // A control that published names and now closes one read may just have
    // stopped: the name keeps answering. The second one in a row settles it.
    let mut settled = executor::ReadingHost::default();
    for _ in 0..2 {
        settled.read(&current, subject, waiting).await.unwrap();
        advance().await;
    }
    assert!(matches!(
        settled.read(&previous, subject, waiting).await,
        Err(Failure::Network)
    ));
    assert_eq!(settled.answer("web"), alias(web).await);
    settled.read(&previous, subject, waiting).await.unwrap();
    assert_eq!(settled.answer("web"), ProjectAnswer::Unavailable);
    assert_eq!(settled.answer(&technical(web)), records);
    // A control that cannot be reached says nothing about its version.
    legacy.abort();
    let _ = legacy.await;
    assert!(matches!(
        shop.read(&previous, subject, waiting).await,
        Err(Failure::Network)
    ));
    advance().await;
    shop.read(&current, subject, waiting).await.unwrap();
    assert_eq!(shop.answer("web"), alias(web).await);

    stop.send(()).unwrap();
    server.await.unwrap();
    Arc::try_unwrap(store)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

/// What holds back a vote for `node`, which announced no address.
async fn vote_without_address(
    store: &Arc<SqliteStore>,
    node: Uuid,
    sequence: u128,
) -> Option<ServicesAtRisk> {
    let view = store.view().await.unwrap();
    let change = MembershipChange::Transition {
        voters: [store.identity().node_id, node].into(),
        departing: BTreeMap::new(),
    };
    let request = ControlMembershipRequest::Prepare {
        expected_revision: view.committed.revision.unwrap(),
        change,
    };
    let id = Uuid::from_u128(sequence);
    control_membership::execute(store, id, request, None, async |_| Ok(BTreeMap::new()))
        .await
        .unwrap_err()
        .services
}

/// The host of such a VM reports no `CONTROL_CHANGE_FEATURE`, and needs none:
/// it is not named as an earlier version.
#[tokio::test]
async fn a_vm_that_can_move_needs_the_address_of_a_new_voter() {
    let (_directory, store, host, _work) = placed_cluster_vm_store().await;
    assert!(matches!(
        vote_without_address(&store, host.node_id, 933).await,
        Some(ServicesAtRisk::NoAddress(_))
    ));
}

/// A host asks for this over the member connection, and control logs it as a
/// leader's command.
#[tokio::test]
async fn a_host_that_runs_only_vms_joins_a_project_network_through_the_log() {
    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let (stop, server) = serve_renewal_listener(
        listener,
        store.clone(),
        directory.path().to_owned(),
        Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch)),
    );
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let time = PlacementTime {
        boot: Uuid::from_u128(94),
        elapsed_nanos: 1,
    };
    let inventory = NodeInventory {
        features: [LINUX_VM_FEATURE, canaverald::CONTROL_CHANGE_FEATURE]
            .map(str::to_owned)
            .into(),
        ..container_inventory()
    };
    let (_key, host) = dedicated_host(
        &store,
        operator,
        authority.node,
        (endpoint, &authority.certificate),
        &[(project, "Shop")],
        time,
        (HostRole::Vm, &inventory),
    )
    .await;
    let node = host.subject.actor();
    let object = Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Vm,
        },
        id: Uuid::from_u128(99),
    };
    let mutation = Mutation::CreatePermanent {
        object,
        spec: Box::new(PermanentSpec {
            schema_version: 1,
            name: "build-box".into(),
            workload: PermanentConfig::Vm(VmSpec {
                architecture: ARCHITECTURE.into(),
                resources: RESOURCES,
                boot: VmBoot::Linux {
                    image: ImageRef {
                        id: Uuid::from_u128(95),
                    },
                },
                volumes: Vec::new(),
                secrets: Vec::new(),
                stopped: false,
                ssh_keys: vec![format!("ssh-ed25519 {}", "A".repeat(68))],
            }),
        }),
        manager: PermanentManager::Direct,
    };
    let operation = Operation {
        id: Uuid::new_v4(),
        fingerprint: Fingerprint::of(object.id.as_bytes()),
    };
    propose(store.as_ref(), None, operator, mutation, Some(operation))
        .await
        .unwrap();
    let submit = async |action| {
        submit_at(&store, true, authority.node, action, None, time)
            .await
            .unwrap()
    };
    // The host of the VM could not find a control node without an address.
    let vote = async |sequence| vote_without_address(&store, node.node_id, sequence).await;
    assert_eq!(vote(930).await, None, "the VM has no place yet");
    let ledger_revision = fixture_node(&store, node.node_id)
        .await
        .cluster
        .ledger_revision;
    submit(RemotePlacement::Reserve {
        object,
        replica: 0,
        generation: 1,
        node,
        ledger_revision,
    })
    .await;
    assert!(matches!(
        vote(931).await,
        Some(ServicesAtRisk::NoAddress(_))
    ));
    let slice = async || {
        let (networks, _) = store.host_project_networks(node, None).await.unwrap();
        let [network] = networks.as_slice() else {
            panic!("expected one project network");
        };
        network.slice
    };
    let before = slice().await;
    assert!(!before.routed);
    let joined = submit(RemotePlacement::ActivateNetwork {
        project,
        node,
        generation: before.generation,
        range_base: "10.161.0.0".parse().unwrap(),
        range_prefix: 24,
    })
    .await;
    assert_eq!(joined, Applied::Empty);
    assert!(slice().await.routed);
    // An earlier executor on that host cannot follow, and the VM still runs.
    let earlier = Mutation::ReportInventory {
        node_id: node.node_id,
        incarnation: node.incarnation,
        inventory: NodeInventory {
            reported_at: inventory.reported_at + 1,
            ..container_inventory()
        },
    };
    propose(store.as_ref(), None, Actor::Node(node), earlier, None)
        .await
        .unwrap();
    assert!(matches!(
        vote(932).await,
        Some(ServicesAtRisk::EarlierVersion(_))
    ));
    stop.send(()).unwrap();
    server.await.unwrap();
}

/// A host gets the values of a start it accepted, from the first request of
/// each container until it reports the start, and nobody else gets any.
#[tokio::test]
async fn an_accepted_start_receives_its_secrets_once_they_are_on_record() {
    use canaverald::SecretCustody as _;

    let RenewalFixture {
        directory,
        store,
        listener,
        authority,
        operator,
        ..
    } = RenewalFixture::start_with(CompactionOptions::default(), None, false).await;
    let endpoint = listener.local_addr().unwrap();
    let (stop, server) = serve_renewal_listener(
        listener,
        store.clone(),
        directory.path().to_owned(),
        Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch)),
    );
    let trusted = [authority.certificate.clone()];
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(91),
        project_id: Uuid::from_u128(92),
    };
    let controller = authority.node;
    let time = PlacementTime {
        boot: Uuid::from_u128(94),
        elapsed_nanos: 1,
    };
    let (key, host) = container_host(
        &store,
        operator,
        controller,
        (endpoint, &authority.certificate),
        &[(project, "Shop")],
        time,
    )
    .await;
    let node = host.subject.actor();
    let custody = crate::service_secrets::Custody::new(
        store.clone(),
        directory.path().join("service-secrets-key"),
    );
    let secret = secret_object(project, Uuid::from_u128(101));
    let write = async |value: &'static [u8], version: Option<Version>| {
        let operation_id = Uuid::new_v4();
        let (sealed, fingerprint) = custody
            .seal(canaverald::SecretIntent {
                project,
                secret_id: secret.id,
                operation_id,
                revision: version.unwrap_or(0) + 1,
                name: version.is_none().then_some("token"),
                value,
            })
            .await
            .unwrap();
        let mutation = match version {
            None => Mutation::CreateSecret {
                object: secret,
                name: "token".into(),
                sealed,
            },
            Some(current) => Mutation::ReplaceSecret {
                object: secret,
                revision: current + 1,
                sealed,
            },
        };
        let applied = settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match: version,
                operation: Some(Operation {
                    id: operation_id,
                    fingerprint,
                }),
                mutation,
            }),
        )
        .await;
        assert!(
            matches!(applied, Applied::Resource(Resource::Secret(_))),
            "{applied:?}"
        );
    };
    write(b"synthetic first value", None).await;
    let (mut spec, images) = fixture_service("web");
    let PermanentConfig::Service(service) = &mut spec.workload else {
        panic!("not a service");
    };
    service.containers[0].secrets = vec![SecretRef { id: secret.id }.into()];
    let work = offer_spec(
        &store,
        operator,
        controller,
        &host,
        time,
        Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(96),
        },
        (spec, images),
    )
    .await;
    let report = async |sequence, result| {
        let progress = RemoteProgress {
            work,
            sequence,
            result,
        };
        let report = RemotePlacement::Report {
            enrolment_key: public_key(&key),
            progress,
        };
        submit_at(&store, true, controller, report, None, time)
            .await
            .unwrap();
    };
    let state_dir = directory.path().join("member");
    crate::private_file::private_state_dir(&state_dir).unwrap();
    let member = member::MemberState::enrolled_fixture(
        &state_dir,
        &key,
        host.clone(),
        &control_proof::current(&store).await.unwrap(),
        vec![endpoint],
    );
    let (probe, _unused) = mesh::probe_channel();
    let ask = async |work, container| {
        let request = placement::Request::ServiceSecrets {
            nonce: Uuid::new_v4(),
            work,
            container,
        };
        match member::contact_placement(&member, &key, request, probe.clone()).await {
            Ok(placement::Reply::ServiceSecrets {
                revisions, files, ..
            }) => {
                let printed = format!("{files:?}");
                assert!(printed.contains("[redacted]") && !printed.contains("synthetic"));
                let [file] = files.as_slice() else {
                    panic!("expected one file");
                };
                assert_eq!(file.name, "token");
                Ok((revisions[&secret.id], file.value.expose().to_vec()))
            }
            Err(Failure::Api(code)) => Err(code),
            _ => panic!("no answer about the secrets"),
        }
    };

    let refused = Err(ErrorCode::PermanentReportAuthority);
    // Offered and not accepted, then another permit, then another node.
    assert_eq!(ask(work, 0).await, refused);
    report(1, RemoteResult::Accepted).await;
    let mut permit = work;
    permit.permit.id += 1;
    let mut elsewhere = work;
    elsewhere.permit.node.node_id = controller.node_id;
    for work in [permit, elsewhere] {
        assert_eq!(ask(work, 0).await, refused);
    }
    // A control node without the key cannot open the value, so it puts nothing
    // on record. This server never read the key.
    let file = directory.path().join("service-secrets-key");
    let away = directory.path().join("away");
    std::fs::rename(&file, &away).unwrap();
    let keyless = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let keyless_dir = directory.path().join("keyless-member");
    crate::private_file::private_state_dir(&keyless_dir).unwrap();
    let asks_keyless = member::MemberState::enrolled_fixture(
        &keyless_dir,
        &key,
        host.clone(),
        &control_proof::current(&store).await.unwrap(),
        vec![keyless.local_addr().unwrap()],
    );
    let (keyless_stop, keyless_server) = serve_renewal_listener(
        keyless,
        store.clone(),
        directory.path().to_owned(),
        Arc::new(renewal::Lane::new(OrdinaryRenewal::FixedEpoch)),
    );
    let request = placement::Request::ServiceSecrets {
        nonce: Uuid::new_v4(),
        work,
        container: 0,
    };
    let answer = member::contact_placement(&asks_keyless, &key, request, probe.clone()).await;
    assert!(matches!(
        answer,
        Err(Failure::Api(ErrorCode::SecretsKeyUnavailable))
    ));
    let recorded = store
        .read(Query {
            actor: Actor::Node(node),
            at: 0,
            kind: QueryKind::ServiceSecrets {
                work,
                container: 0,
                enrolment_key: public_key(&key),
            },
        })
        .await
        .unwrap();
    assert_eq!(recorded.err(), Some(ErrorCode::PermanentReportStale));
    drop(keyless_stop);
    keyless_server.await.unwrap();
    std::fs::rename(&away, &file).unwrap();
    assert_eq!(ask(work, 1).await, Err(ErrorCode::InvalidRequest));
    assert_eq!(
        ask(work, 0).await,
        Ok((1, b"synthetic first value".to_vec()))
    );
    // The accepted start can still receive the same revision after custody
    // opens and reseals it with the replacement key.
    let rotation_id = Uuid::new_v4();
    assert_eq!(
        settle(
            &store,
            Command::V2(CommandV2 {
                actor: operator,
                at: now(),
                if_match: None,
                operation: Some(Operation {
                    id: rotation_id,
                    fingerprint: Fingerprint::of(rotation_id.as_bytes()),
                }),
                mutation: Mutation::ReplaceSecretsKey,
            }),
        )
        .await,
        Applied::Empty,
    );
    for _ in 0..5 {
        custody.rotate_once().await.unwrap();
    }
    assert!(matches!(
        ask(work, 0).await,
        Ok((1, value)) if value.as_slice() == b"synthetic first value"
    ));
    // The host queued the start and knows no more. A replacement before the
    // start is what the next request returns.
    report(2, RemoteResult::Unknown).await;
    write(b"synthetic second value", Some(1)).await;
    assert_eq!(
        ask(work, 0).await,
        Ok((2, b"synthetic second value".to_vec()))
    );
    for (sequence, result) in [(3, RemoteResult::Started), (4, RemoteResult::Unknown)] {
        report(sequence, result).await;
        assert_eq!(ask(work, 0).await, refused);
    }

    // The host itself is known, but without a client certificate nobody is.
    let mut connection = connect(&[endpoint], &trusted, None).await.unwrap();
    let request = Request::PlacementV1 {
        request: placement::Request::ServiceSecrets {
            nonce: Uuid::new_v4(),
            work,
            container: 0,
        },
    };
    write_frame(&mut connection, &request, REQUEST_LIMIT)
        .await
        .unwrap();
    assert!(matches!(
        read_frame::<Reply>(&mut connection, placement::REPLY_BYTES).await,
        Ok(Reply::Rejected {
            code: ErrorCode::InvalidCredentials
        })
    ));
    assert_eq!(node, work.node());
    drop(stop);
    server.await.unwrap();
}
