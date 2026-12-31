use super::*;
use crate::{
    ingress::{
        self, Certificates, Engine, GateWindow, Horizon, HttpWorker, PreparedPorts,
        TunnelDirectory, TunnelGrant,
    },
    tunnel::{
        Origin,
        cloudflare::tests::{ACCOUNT, Fixture as ProviderFixture, KEY, ZONE},
        credentials::{Custody, Installation, Seal},
        reconcile::poll,
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use canaveral_domain::{
    IngressObservations, IngressRuntimeState, NodeBudgets, NodeTenancy, PermanentObservation,
    PermanentObservationState, PermanentRunUpdate, PermanentWork, PlacementTime, PublicControlCa,
    RegistryBlob, RegistryImageDescriptor, RegistryPlatform, RegistryRepository, RemotePlacement,
    ReplicaReport, ReplicaState, Resources, SERVICE_FEATURES, Version,
    tunnel::{
        TunnelAccount, TunnelDelegation, TunnelEffect, TunnelEffectResult, TunnelKeyKind,
        TunnelMutation, TunnelProvider, TunnelQuery, TunnelState,
    },
};
use std::{io, net::Ipv4Addr, pin::Pin};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixStream},
};

struct FixedClock(Uuid);

impl ingress::Clock for FixedClock {
    fn sample(&self) -> Option<(Uuid, u64)> {
        Some((self.0, 0))
    }
}

struct LocalReplica;

fn fixture_wrapping() -> Result<WrappingKey, ErrorCode> {
    Ok(WrappingKey::from_bytes(&Zeroizing::new([2; 32])))
}

async fn tunnel_state(store: &SqliteStore) -> Box<TunnelState> {
    let view = store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::Tunnel(TunnelQuery::Work),
        })
        .await
        .unwrap()
        .unwrap();
    let View::TunnelState(row) = view.value else {
        panic!("expected committed tunnel state");
    };
    row
}

struct LoopbackCustody {
    installation: Installation<fn() -> Result<WrappingKey, ErrorCode>>,
    provider: ProviderFixture,
}

impl Custody for LoopbackCustody {
    fn verify<'a>(
        &'a self,
        account: TunnelAccount,
        key: Zeroizing<String>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ErrorCode>> + Send + 'a>> {
        Box::pin(async move {
            self.provider
                .client(&account, key)
                .map_err(|_| ErrorCode::TunnelProviderConfigurationInvalid)?
                .check_scope(&account.zone_name)
                .await
                .map_err(|_| ErrorCode::TunnelProviderKeyDenied)
        })
    }

    fn seal<'a>(
        &'a self,
        account: TunnelAccount,
        id: Uuid,
        revision: Version,
        secret: &'a [u8],
    ) -> Seal<'a> {
        self.installation.seal(account, id, revision, secret)
    }
}

#[tokio::test]
async fn configure_tunnel_through_http_seals_the_provider_key() {
    use crate::api::{ApiConfig, ApiPorts, CapabilityPorts};

    let Fixture {
        store,
        operator_token,
        node,
        wrapping,
        directory,
        ..
    } = Fixture::start().await;
    let store = Arc::new(store);
    let checked = wrapping
        .check_or_register(&store, leader(&store).await)
        .await
        .unwrap();
    let provider = ProviderFixture::up().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut diagnostics =
        crate::Diagnostics::sqlite(&store, false, std::time::Instant::now(), node.incarnation);
    diagnostics.tunnel_credentials = Some(Arc::new(LoopbackCustody {
        installation: Installation {
            store: store.clone(),
            key: fixture_wrapping,
        },
        provider,
    }));
    let (shutdown, watch) = tokio::sync::watch::channel(());
    let router = crate::api::build(
        ApiPorts {
            store: store.clone(),
            diagnostics: Some(diagnostics),
            capabilities: CapabilityPorts::Refusing,
        },
        ApiConfig {
            origin: origin.clone(),
            secure: false,
            limits: crate::Limits::default(),
            change_signal: crate::ChangeSignal::default(),
        },
        Some(watch),
    )
    .await
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let path = format!("{origin}/api/v1/installation/tunnel");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap();
    let operation = Uuid::new_v4();
    let response = client
        .put(&path)
        .bearer_auth(operator_token.as_str())
        .header("Operation-Id", operation.to_string())
        .json(&serde_json::json!({
            "account": {
                "accountId": ACCOUNT, "zoneId": ZONE, "zoneName": "example.com", "keyKind": "account"
            },
            "key": KEY,
            "expectedRevision": 0
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 204);
    let row = tunnel_state(&store).await;
    let provider = row.provider.unwrap();
    assert_eq!(provider.credential, operation);
    let restored = checked
        .open_tunnel_secret(operation, false, &provider.key)
        .unwrap();
    assert_eq!(restored.as_slice(), KEY.as_bytes());
    assert!(
        checked
            .open_tunnel_secret(operation, true, &provider.key)
            .is_err()
    );
    let status = client
        .get(&path)
        .bearer_auth(operator_token.as_str())
        .send()
        .await
        .unwrap();
    assert_eq!(status.status().as_u16(), 200);
    assert!(!status.text().await.unwrap().contains(KEY));

    drop(client);
    shutdown.send_replace(());
    server.abort();
    let _ = server.await;
    let store = tokio::time::timeout(Duration::from_secs(5), async move {
        let mut store = store;
        loop {
            match Arc::try_unwrap(store) {
                Ok(store) => break store,
                Err(shared) => store = shared,
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the API must release the replicated store on shutdown");
    store.shutdown().await.unwrap();
    drop(directory);
}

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
            service_steps: true,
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
        assert_eq!(
            write(
                &fixture.store,
                fixture.owner,
                None,
                Mutation::Tunnel {
                    command: TunnelMutation::Claim {
                        route,
                        route_generation: 1,
                        intent: Uuid::new_v4(),
                    },
                },
            )
            .await,
            Applied::Rejected(ErrorCode::HostnameAlreadyClaimed),
        );
        let worker = Uuid::new_v4();
        let wrapping = || Ok(WrappingKey::from_bytes(&Zeroizing::new([2; 32])));
        assert!(
            project(&fixture, identity_revision, None)
                .await
                .tunnel
                .is_none()
        );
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
                Request, Response,
                body::{Bytes, Incoming},
                server::conn::http1,
                service::service_fn,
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
        let revision = tunnel_state(&fixture.store).await.revision;
        assert!(
            project(&fixture, identity_revision, Some((true, generation)))
                .await
                .tunnel
                .unwrap()
                .connect
        );
        assert_eq!(tunnel_state(&fixture.store).await.revision, revision);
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
        let mut connection = UnixStream::connect(&path).await.unwrap();
        connection
            .write_all(
                format!("GET / HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut answer = String::new();
        connection.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").expect("an HTTP response");
        assert!(head.starts_with("HTTP/1.1 200 "), "{head:?}");
        assert_eq!(body, "ready replica");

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
        assert!(
            withdrawn
                .withdrawals
                .iter()
                .any(|listener| listener.route == route)
        );
        reconcile(withdrawn).await;
        assert!(UnixStream::connect(path).await.is_err());
        server.abort();
        let row = tunnel_state(&fixture.store).await;
        assert!(row.connectors.iter().any(|connector| !connector.stopping));
        let commit = async |command| {
            let receipt = fixture
                .store
                .propose_leader_command(
                    leader(&fixture.store).await,
                    Command::V2(CommandV2 {
                        actor: Actor::Internal,
                        at: 0,
                        operation: None,
                        if_match: None,
                        mutation: Mutation::Tunnel { command },
                    }),
                )
                .await
                .unwrap();
            assert_eq!(receipt.outcome, Outcome::V1(Applied::Empty));
        };
        commit(TunnelMutation::Begin {
            expected_revision: row.revision,
            effect: TunnelEffect::SetRoutes { routes: Vec::new() },
            worker,
        })
        .await;
        let dispatched = tunnel_state(&fixture.store).await;
        commit(TunnelMutation::Complete {
            expected_revision: dispatched.effect_number,
            worker,
            result: TunnelEffectResult::MissingTunnel,
        })
        .await;
        let missing = tunnel_state(&fixture.store).await;
        assert!(missing.connectors.iter().all(|node| node.stopping));
        assert!(missing.tunnel.as_ref().unwrap().token.is_none());
        assert!(
            project(&fixture, identity_revision, Some((true, generation)))
                .await
                .tunnel
                .is_none()
        );
        let fixture = fixture.restart().await;
        leader(&fixture.store).await;
        assert!(
            tunnel_state(&fixture.store)
                .await
                .tunnel
                .as_ref()
                .unwrap()
                .token
                .is_none()
        );
        fixture.store.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}
