use super::*;
use crate::{
    ingress::{
        self, Certificates, Engine, GateWindow, Horizon, HttpWorker, PreparedPorts,
        TunnelDirectory, TunnelGrant,
    },
    tunnel::{
        cloudflare::tests::{Fixture as ProviderFixture, ACCOUNT, KEY, ZONE},
        reconcile::poll,
        Origin,
    },
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use canaveral_domain::{
    tunnel::{TunnelAccount, TunnelDelegation, TunnelKeyKind, TunnelMutation, TunnelProvider},
    IngressObservations, IngressRuntimeState, NodeBudgets, NodeTenancy, PermanentObservation,
    PermanentObservationState, PermanentRunUpdate, PermanentWork, PlacementTime, PublicControlCa,
    RegistryBlob, RegistryImageDescriptor, RegistryPlatform, RegistryRepository, RemotePlacement,
    ReplicaReport, ReplicaState, Resources, SERVICE_FEATURES,
};
use std::{io, net::Ipv4Addr, pin::Pin};
use tokio::net::{TcpListener, TcpStream, UnixStream};

struct FixedClock(Uuid);

impl ingress::Clock for FixedClock {
    fn sample(&self) -> Option<(Uuid, u64)> {
        Some((self.0, 0))
    }
}

struct LocalReplica;

impl ingress::Connector for LocalReplica {
    fn connect<'a>(
        &'a self,
        publication: &'a canaveral_domain::IngressPublication,
        backend: canaveral_domain::IngressBackend,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send + 'a>> {
        assert_eq!(publication.source, Ipv4Addr::LOCALHOST);
        assert_eq!(backend.address, Ipv4Addr::LOCALHOST);
        Box::pin(TcpStream::connect((backend.address, backend.port)))
    }
}

async fn project(
    fixture: &Fixture,
    identity_revision: u64,
    status: Option<(bool, u64)>,
) -> IngressProjection {
    let observations = IngressObservations(
        status
            .into_iter()
            .map(|(_, generation)| (IngressRuntimeState::Listening, vec![generation]))
            .collect(),
    );
    let applied = write(
        &fixture.store,
        Actor::Node(fixture.node),
        None,
        Mutation::IssueIngressProjection {
            node: fixture.node,
            identity_revision,
            observations,
            challenge_ack: None,
            serves_https: false,
            connector_ready: Some(status.is_some_and(|(ready, _)| ready)),
        },
    )
    .await;
    let Applied::IngressProjection(projection) = applied else {
        panic!("expected an ingress projection: {applied:?}");
    };
    *projection
}

fn placement_command(
    controller: NodeActor,
    time: PlacementTime,
    action: RemotePlacement,
) -> Command {
    Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::RemotePlacement {
            controller,
            time,
            secret_files: true,
            action: Box::new(action),
        },
    })
}

async fn backend(
    fixture: &Fixture,
    project: canaveral_domain::ProjectScope,
    time: PlacementTime,
) -> u64 {
    let node = fixture.node;
    let actor = Actor::Node(node);
    let mut params = rcgen::CertificateParams::default();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = params
        .self_signed(&rcgen::KeyPair::generate().unwrap())
        .unwrap();
    let result = write(
        &fixture.store,
        actor,
        None,
        Mutation::PublishControlCa {
            node,
            ca: PublicControlCa::from_der(ca.der()).unwrap(),
            enrolment_public_key: Some("fixture-public-key".into()),
        },
    )
    .await;
    let Applied::Resource(Resource::Node(host)) = result else {
        panic!("missing local identity: {result:?}")
    };
    let Applied::Resource(Resource::Node(host)) = write(
        &fixture.store,
        actor,
        None,
        Mutation::ReportInventory {
            node_id: node.node_id,
            incarnation: node.incarnation,
            inventory: NodeInventory {
                features: SERVICE_FEATURES.map(String::from).into(),
                memory_bytes: 1 << 30,
                reported_at: host.inventory.reported_at + 1,
                ..host.inventory
            },
        },
    )
    .await
    else {
        panic!("fixture inventory was refused")
    };
    let mut roles = host.cluster.roles.clone();
    roles.host.insert(HostRole::Container);
    let result = write(
        &fixture.store,
        fixture.operator,
        Some(host.version),
        Mutation::ConfigureNode {
            node,
            name: None,
            roles: Some(roles),
            budgets: Some(NodeBudgets {
                permanent: Resources {
                    cpu_millicores: 500,
                    memory_bytes: 1 << 20,
                    ..Resources::default()
                },
                ..NodeBudgets::default()
            }),
            tenancy: Some(NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            }),
        },
    )
    .await;
    let Applied::Resource(Resource::Node(host)) = result else {
        panic!("fixture host setup was refused: {result:?}")
    };
    let object = Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(701),
    };
    let mut identity = host.cluster.identity.clone();
    identity.mesh_public_key = STANDARD.encode([21_u8; 32]);
    identity.endpoints = vec!["wg://192.0.2.21:51820".into()];
    let Applied::Resource(Resource::Node(host)) = write(
        &fixture.store,
        actor,
        Some(host.version),
        Mutation::RotateNodeIdentity { node, identity },
    )
    .await
    else {
        panic!("fixture could not publish the mesh endpoint");
    };
    let identity_revision = host.cluster.identity.revision;
    let View::Clock(now) = fixture
        .store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::Clock,
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing committed clock");
    };
    let submit = async |action| {
        let result = crate::control_features::require_ephemeral_clock(&fixture.store)
            .await
            .unwrap()
            .propose(&fixture.store, placement_command(node, time, action))
            .await
            .unwrap();
        let Outcome::V1(applied) = result.outcome;
        applied
    };
    assert_eq!(
        submit(RemotePlacement::AttestMesh {
            node,
            identity_revision,
            expires_at: now + 5,
            observed: time,
        })
        .await,
        Applied::Empty
    );
    let manifest = RegistryBlob {
        digest: format!("sha256:{}", "bc".repeat(32)),
        size: 900,
        media_type: "application/vnd.oci.image.manifest.v1+json".into(),
    };
    assert!(matches!(
        submit(RemotePlacement::ResolveImages {
            object,
            generation: 1,
            failure: None,
            images: Some(
                [(
                    Uuid::from_u128(1),
                    RegistryImageDescriptor {
                        name: RegistryRepository {
                            registry: "registry.example.com".into(),
                            repository: "fixture/hello".into(),
                        },
                        root: manifest.clone(),
                        manifest,
                        platform: RegistryPlatform::Arm64,
                    },
                )]
                .into(),
            ),
        })
        .await,
        Applied::Resource(Resource::Permanent(_))
    ));
    // Reserve the service's address along with its placement. The legacy
    // AssignPermanent command only commits the placement.
    assert!(matches!(
        submit(RemotePlacement::Reserve {
            object,
            replica: 0,
            generation: 1,
            node,
            ledger_revision: host.cluster.ledger_revision,
        })
        .await,
        Applied::Resource(Resource::Node(_))
    ));
    let result = write(
        &fixture.store,
        actor,
        None,
        Mutation::PermitPermanentReport {
            object,
            replica: 0,
            generation: 1,
            node,
        },
    )
    .await;
    let Applied::PermanentPermit(permit) = result else {
        panic!("missing service permit: {result:?}")
    };
    let work = PermanentWork {
        object,
        replica: 0,
        permit,
    };
    for update in [
        PermanentRunUpdate::Track { retiring: false },
        PermanentRunUpdate::MarkDispatched {
            operation_id: Uuid::new_v4(),
            unstarted: true,
        },
        PermanentRunUpdate::Observe(PermanentObservation {
            sequence: 1,
            exits: 0,
            restarts: 0,
            uncertain_if_live: false,
            state: PermanentObservationState::Running { ready: true },
        }),
    ] {
        let result = write(
            &fixture.store,
            actor,
            None,
            Mutation::UpdatePermanentRun { work, update },
        )
        .await;
        assert!(!matches!(result, Applied::Rejected(_)), "{result:?}");
    }
    let result = write(
        &fixture.store,
        actor,
        None,
        Mutation::ReportPermanent {
            object,
            report: ReplicaReport {
                permit_id: permit.id,
                replica: 0,
                generation: 1,
                sequence: 2,
                exits: 0,
                restarts: 0,
                state: ReplicaState::Ready,
                stop_evidence: None,
            },
        },
    )
    .await;
    assert!(matches!(result, Applied::Resource(_)), "{result:?}");
    identity_revision
}

#[tokio::test]
async fn leader_worker_opens_custody_and_configures_a_live_unix_origin() {
    tokio::time::timeout(Duration::from_secs(30), async {
        const HOST: &str = "extra.example.com";
        let fixture = Fixture::start().await;
        let provider = ProviderFixture::up().await;
        let route = Object {
            id: Uuid::from_u128(703),
            ..fixture.route
        };
        let project_scope = route.collection.project().unwrap();
        let time = PlacementTime {
            boot: Uuid::new_v4(),
            elapsed_nanos: 1,
        };
        let identity_revision = backend(&fixture, project_scope, time).await;
        let credential = Uuid::new_v4();
        let origin = Uuid::new_v4();
        let account = TunnelAccount {
            account_id: ACCOUNT.into(),
            zone_id: ZONE.into(),
            zone_name: "example.com".into(),
            key_kind: TunnelKeyKind::Account,
        };
        let scheduler = fixture.scheduler().await;
        let sealed = scheduler
            .wrapping
            .as_ref()
            .unwrap()
            .seal_tunnel_secret(credential, false, KEY.as_bytes())
            .unwrap();
        let delegation = TunnelDelegation {
            project: project_scope,
            name: HOST.into(),
            suffix: false,
        };
        for (actor, command) in [
            (
                fixture.operator,
                TunnelMutation::Configure {
                    expected_revision: 0,
                    provider: TunnelProvider {
                        account,
                        key_revision: 1,
                        credential,
                        key: sealed,
                    },
                },
            ),
            (
                fixture.operator,
                TunnelMutation::Delegate {
                    delegation: delegation.clone(),
                    allowed: true,
                },
            ),
            (
                fixture.owner,
                TunnelMutation::Claim {
                    route,
                    route_generation: 1,
                    intent: origin,
                },
            ),
        ] {
            let applied = write(&fixture.store, actor, None, Mutation::Tunnel { command }).await;
            assert_eq!(applied, Applied::Empty);
        }
        let worker = Uuid::new_v4();
        let wrapping = || Ok(WrappingKey::from_bytes(&Zeroizing::new([2; 32])));
        assert!(project(&fixture, identity_revision, None)
            .await
            .tunnel
            .is_none());
        for _ in 0..7 {
            poll(&fixture.store, worker, &wrapping, |account, key| {
                provider.client(account, key)
            })
            .await
            .expect("leader advances a committed provider operation");
        }
        // The first refresh commits the origin's source attachment. The
        // following refresh can ask the node to install the committed slice.
        project(&fixture, identity_revision, None).await;
        let preparing = project(&fixture, identity_revision, None).await;
        let preparation = preparing
            .preparations
            .iter()
            .find(|prep| prep.listener.route == route)
            .expect("the connector host prepares a project network attachment");
        let activate = placement_command(
            fixture.node,
            time,
            RemotePlacement::ActivateNetwork {
                project: project_scope,
                node: fixture.node,
                generation: preparation.source_slice_generation,
                range_base: Ipv4Addr::new(10, 161, 0, 0),
                range_prefix: 24,
            },
        );
        assert_eq!(
            fixture.store.propose(activate.clone()).await.unwrap(),
            Outcome::V1(Applied::Rejected(ErrorCode::InvalidRequest)),
        );
        let activated = crate::control_features::require_ephemeral_clock(&fixture.store)
            .await
            .unwrap()
            .propose(&fixture.store, activate)
            .await
            .unwrap();
        assert_eq!(activated.outcome, Outcome::V1(Applied::Empty));
        let projection = project(&fixture, identity_revision, None).await;
        let grant = projection.tunnel.as_ref().unwrap();
        assert_eq!(grant.intent, origin);
        assert_eq!(grant.origins[0].hostname, HOST);
        assert_eq!(grant.origins[0].upstream.route, route);
        let generation = grant.origins[0].upstream.generation;
        let [backend] = grant.origins[0].upstream.backends.as_slice() else {
            panic!("the projection did not include the committed ready replica");
        };
        assert_eq!(backend.node, fixture.node);
        assert_eq!(backend.port, 8080);
        assert_eq!(grant.origins[0].upstream.source, preparation.source);
        assert_eq!(
            backend.slice_generation,
            preparation.source_slice_generation
        );
        assert_ne!(backend.address, preparation.source);
        let permit = backend.permit;
        assert!(
            !grant.connect,
            "the origin has yet to report that it is listening"
        );
        let (config, dns) = provider.names_at_provider();
        let provider_origin = Origin::new(origin).unwrap();
        assert_eq!(config["config"]["ingress"][0]["hostname"], HOST);
        assert_eq!(
            config["config"]["ingress"][0]["service"],
            format!("unix:{}", provider_origin.path().display())
        );
        assert!(dns.is_null());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Emulate the project network on loopback. Keep the committed claim
        // and permit so the ingress worker still checks the exact socket pair.
        let mut projection = projection;
        let upstream = &mut projection.tunnel.as_mut().unwrap().origins[0].upstream;
        upstream.source = Ipv4Addr::LOCALHOST;
        upstream.backends[0].address = Ipv4Addr::LOCALHOST;
        upstream.backends[0].port = port;
        let server = tokio::spawn(async move {
            use hyper::{
                body::{Bytes, Incoming},
                server::conn::http1,
                service::service_fn,
                Request, Response,
            };
            use std::convert::Infallible;
            let (stream, _) = listener.accept().await.unwrap();
            let serve = service_fn(|request: Request<Incoming>| async move {
                assert_eq!(request.headers()["host"], HOST);
                Ok::<_, Infallible>(Response::new(http_body_util::Full::new(
                    Bytes::from_static(b"ready replica"),
                )))
            });
            http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), serve)
                .await
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let directory = TunnelDirectory::fixture(dir.path().to_owned()).unwrap();
        let boot = Uuid::new_v4();
        let engine = Engine::spawn_with_tunnel(
            fixture.node,
            Arc::new(FixedClock(boot)),
            Arc::new(LocalReplica),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        let horizon = Horizon {
            boot,
            sent_nanos: 0,
            lease_deadline_nanos: 30_000_000_000,
        };
        let reconcile = async |projection| {
            let grants = TunnelGrant::from_projection(&projection);
            engine
                .reconcile_with_tunnels(
                    horizon,
                    projection,
                    PreparedPorts {
                        ports: vec![],
                        gates: [(
                            (route, permit),
                            GateWindow {
                                accept_until: horizon.lease_deadline_nanos,
                                flow_until: horizon.lease_deadline_nanos,
                            },
                        )]
                        .into(),
                        address_in_use: Default::default(),
                    },
                    grants,
                )
                .await
                .unwrap()
        };
        let report = reconcile(projection).await;
        assert_eq!(report.hostnames[0].1, IngressRuntimeState::Listening);
        let can_connect = project(&fixture, identity_revision, Some((false, generation))).await;
        assert!(can_connect.tunnel.unwrap().connect);
        let ready = project(&fixture, identity_revision, Some((true, generation))).await;
        assert!(ready.tunnel.unwrap().connect);
        for _ in 0..2 {
            poll(&fixture.store, worker, &wrapping, |account, key| {
                provider.client(account, key)
            })
            .await
            .expect("leader publishes DNS for the listening origin");
        }
        let (_, dns) = provider.names_at_provider();
        assert_eq!(dns["name"], HOST);
        assert_eq!(dns["proxied"], true);
        let path = dir.path().join(provider_origin.filename());
        let socket = UnixStream::connect(&path).await.unwrap();
        let (mut client, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(socket))
                .await
                .unwrap();
        let exchange = tokio::spawn(connection);
        let response = client
            .send_request(
                hyper::Request::builder()
                    .uri("/")
                    .header("Host", HOST)
                    .header("Connection", "close")
                    .body(http_body_util::Empty::<hyper::body::Bytes>::new())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), hyper::StatusCode::OK);
        use http_body_util::BodyExt as _;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body.as_ref(), b"ready replica");
        exchange.await.unwrap().unwrap();

        assert_eq!(
            write(
                &fixture.store,
                fixture.operator,
                None,
                Mutation::Tunnel {
                    command: TunnelMutation::Delegate {
                        delegation,
                        allowed: false
                    },
                }
            )
            .await,
            Applied::Empty
        );
        let withdrawn = project(&fixture, identity_revision, None).await;
        assert!(withdrawn
            .withdrawals
            .iter()
            .any(|listener| listener.route == route));
        reconcile(withdrawn).await;
        assert!(UnixStream::connect(path).await.is_err());
        server.abort();
        fixture.store.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}
