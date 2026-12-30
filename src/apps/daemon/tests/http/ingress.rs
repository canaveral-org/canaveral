use super::*;

pub(super) const ADDRESS: &str = "192.0.2.1";

pub(super) async fn initialise_linux(store: &MemoryStore) -> String {
    let setup = credential(CredentialKind::Setup);
    let at = time();
    proposal(
        store,
        Actor::Internal,
        Mutation::Initialise {
            control_only: false,
            lab_loss_timing: false,
            protected_host_failover: false,
            installation_id: id(1),
            node_id: canaverald::NodeIdentity::TRANSIENT_NODE_ID,
            installation_name: "Canaveral".into(),
            node_name: "Ingress node".into(),
            inventory: NodeInventory {
                features: Default::default(),
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 1,
                memory_bytes: 4096,
                disk: None,
                gpu_memory_bytes: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: at,
            },
            operator_setup: grant(1, &setup, at + 1800),
        },
        None,
        at,
    )
    .await;
    setup
}

pub(super) fn actor_route(actor: &str) -> Uuid {
    id(match actor {
        "member" => 996,
        "multi_org_member" => 997,
        _ => 995,
    })
}

pub(super) fn publish_body(node: Uuid) -> Value {
    json!({ "routeGeneration": 1, "binds": [{ "nodeId": node, "addresses": [ADDRESS] }] })
}

fn object(project: ProjectScope, resource_kind: PermanentKind, id: Uuid) -> Object {
    Object {
        collection: Collection::Permanent {
            project,
            resource_kind,
        },
        id,
    }
}

fn member(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: Collection::ProjectMembers { project },
        id,
    }
}

pub(super) async fn seed(f: &Fixture, withdraw: bool) {
    seed_routes(f, withdraw, false).await;
}

pub(super) async fn seed_hostnames(f: &Fixture, claim: bool) {
    seed_routes(f, false, true).await;
    proposal(
        &f.s,
        f.operator,
        Mutation::SetSharedWebListeners {
            node_id: f.node,
            listeners: SharedWebListeners {
                addresses: vec![ADDRESS.parse().unwrap()],
                ports: vec![80, 443],
            },
        },
        None,
        time(),
    )
    .await;
    if claim {
        let owner = session_actor(f.auth("project_admin"));
        for number in [995, 996, 997] {
            proposal(
                &f.s,
                owner,
                Mutation::ClaimHostname {
                    route: object(f.project, PermanentKind::Route, id(number)),
                    route_generation: 1,
                    nodes: vec![f.node],
                },
                None,
                time(),
            )
            .await;
        }
    }
}

pub(super) async fn refresh_platform(f: &Fixture, node: NodeActor, identity_revision: u64) {
    proposal(
        &f.s,
        Actor::Node(node),
        Mutation::IssueIngressProjection {
            node,
            identity_revision,
            observations: IngressObservations::default(),
            challenge_ack: None,
            serves_https: false,
            connector_ready: None,
        },
        None,
        time(),
    )
    .await;
}

async fn seed_routes(f: &Fixture, withdraw: bool, https: bool) {
    let owner = session_actor(f.auth("project_admin"));
    let View::Resource(Resource::Node(host)) =
        f.s.read(Query {
            actor: Actor::Internal,
            at: time(),
            kind: QueryKind::LocalNode { node_id: f.node },
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing local node")
    };
    let node = NodeActor {
        node_id: host.id,
        incarnation: host.cluster.incarnation,
    };
    let mut roles = host.cluster.roles.clone();
    roles.host.insert(HostRole::Ingress);
    proposal(
        &f.s,
        f.operator,
        Mutation::ConfigureNode {
            node,
            roles: Some(roles),
            name: None,
            budgets: None,
            tenancy: None,
        },
        Some(host.version),
        time(),
    )
    .await;
    refresh_platform(f, node, host.cluster.identity.revision).await;
    let address = ADDRESS.parse().unwrap();
    for mutation in [
        Mutation::SetIngressAddresses {
            node_id: f.node,
            addresses: vec![address],
        },
        Mutation::SetIngressDelegation {
            project: f.project,
            ranges: vec![IngressPortRange {
                first: 9000,
                last: 9100,
            }],
        },
    ] {
        proposal(&f.s, f.operator, mutation, None, time()).await;
    }
    // Only an owner can hold the permission to publish.
    proposal(
        &f.s,
        owner,
        Mutation::SetIngressPermission {
            member: member(f.project, super::id(52)),
            allowed: true,
        },
        None,
        time(),
    )
    .await;
    let service = object(f.project, PermanentKind::Service, id(991));
    proposal(
        &f.s,
        owner,
        Mutation::CreatePermanent {
            object: service,
            spec: Box::new(permanent_spec(PermanentKind::Service)),
            manager: PermanentManager::Direct,
        },
        None,
        time(),
    )
    .await;
    for (number, port) in [(995, 9000), (996, 9001), (997, 9002)] {
        let route = object(f.project, PermanentKind::Route, id(number));
        let mut spec = permanent_spec(PermanentKind::Route);
        spec.workload = PermanentConfig::Route(RouteSpec {
            listener: if https {
                RouteListener::Https {
                    hostname: format!("app-{number}.example.com"),
                    redirect_http: None,
                }
            } else {
                RouteListener::Tcp { port }
            },
            backend: RouteBackend::Service {
                service_id: service.id,
                port: "http".into(),
            },
            audience: RouteAudience::Public,
        });
        proposal(
            &f.s,
            owner,
            Mutation::CreatePermanent {
                object: route,
                spec: Box::new(spec),
                manager: PermanentManager::Direct,
            },
            None,
            time(),
        )
        .await;
    }
    if withdraw {
        proposal(
            &f.s,
            owner,
            Mutation::PublishIngress {
                route: object(f.project, PermanentKind::Route, id(995)),
                route_generation: 1,
                binds: vec![IngressBind {
                    node_id: f.node,
                    addresses: vec![address],
                }],
            },
            None,
            time(),
        )
        .await;
    }
}

#[tokio::test]
async fn publication_rechecks_permission_before_replay() {
    let f = Fixture::build_with_ingress(true).await;
    seed(&f, false).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let member = f.auth("member");
    let base = format!("/organisations/{}/projects/{}", f.org, f.project.project_id);
    let permission = format!("{base}/members/{}/ingress-permission", id(52));
    let route = format!("{base}/routes/{}/publication", actor_route("project_admin"));
    let request = publish_body(f.node);
    // A member can neither publish nor be given the permission to.
    server
        .send(
            Method::PUT,
            &format!("{base}/members/{}/ingress-permission", id(53)),
            owner,
            Some(json!({"allowed":true})),
            None,
        )
        .await
        .code(ErrorCode::IngressInvalid);
    server
        .send(Method::PUT, &route, member, Some(request.clone()), None)
        .await
        .code(ErrorCode::Forbidden);
    let operation = Uuid::new_v4();
    let accepted = server
        .send_id(
            Method::PUT,
            &route,
            owner,
            Some(request.clone()),
            None,
            operation,
        )
        .await;
    accepted.assert_status(200);
    assert_eq!(accepted.json()["reason"], "listener_pending");
    let replayed = server
        .send_id(
            Method::PUT,
            &route,
            owner,
            Some(request.clone()),
            None,
            operation,
        )
        .await;
    assert_eq!(replayed.bytes, accepted.bytes);
    assert_eq!(replayed.headers["etag"], accepted.headers["etag"]);

    server
        .send(
            Method::PUT,
            &permission,
            owner,
            Some(json!({"allowed":false})),
            None,
        )
        .await
        .assert_status(204);
    server
        .send_id(Method::PUT, &route, owner, Some(request), None, operation)
        .await
        .code(ErrorCode::Forbidden);
    let service = server
        .send(
            Method::GET,
            &format!("{base}/services/{}", id(991)),
            owner,
            None,
            None,
        )
        .await;
    service.assert_status(200);
    assert_eq!(service.json()["ingressRoutes"][0], accepted.json());
    server
        .send(Method::DELETE, &route, owner, None, None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(Method::DELETE, &route, owner, None, Some(1))
        .await
        .assert_status(204);
    let held = server.send(Method::GET, &route, owner, None, None).await;
    held.assert_status(200);
    assert_eq!(held.json()["reason"], "withdrawal_pending");
    server
        .send(Method::GET, &route, member, None, None)
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

/// D46: the ingress permission gates the publish and withdraw commands only.
/// Revoking it leaves a publication the owner already made in place, with
/// its status unchanged, until an owner withdraws it.
#[tokio::test]
async fn revoking_publication_permission_keeps_a_live_publication() {
    let f = Fixture::build_with_ingress(true).await;
    seed(&f, false).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let base = format!("/organisations/{}/projects/{}", f.org, f.project.project_id);
    let permission = format!("{base}/members/{}/ingress-permission", id(52));
    let route = format!("{base}/routes/{}/publication", actor_route("project_admin"));
    let request = publish_body(f.node);

    // The publisher must be a person with a membership of the project.
    server
        .send_id(
            Method::PUT,
            &route,
            f.auth("project_key"),
            Some(request.clone()),
            None,
            Uuid::new_v4(),
        )
        .await
        .code(ErrorCode::Forbidden);
    server
        .send_id(
            Method::PUT,
            &route,
            f.auth("foreign_organisation_owner"),
            Some(request.clone()),
            None,
            Uuid::new_v4(),
        )
        .await
        .code(ErrorCode::NotFound);

    let published = server
        .send_id(
            Method::PUT,
            &route,
            owner,
            Some(request),
            None,
            Uuid::new_v4(),
        )
        .await;
    published.assert_status(200);
    let before = server.send(Method::GET, &route, owner, None, None).await;
    before.assert_status(200);

    server
        .send(
            Method::PUT,
            &permission,
            owner,
            Some(json!({"allowed":false})),
            None,
        )
        .await
        .assert_status(204);
    let after = server.send(Method::GET, &route, owner, None, None).await;
    after.assert_status(200);
    assert_eq!(after.json(), before.json());
    assert_ne!(after.json()["reason"], "withdrawal_pending");
    server.stop().await;
}

#[tokio::test]
async fn tunnel_endpoints_enforce_installation_and_project_permissions() {
    let f = Fixture::build_with_ingress(true).await;
    seed_hostnames(&f, false).await;
    let server = f.serve().await;
    let operator = f.auth("operator_member");
    let owner = f.auth("project_admin");
    let member = f.auth("member");
    let provider_path = "/installation/tunnel";
    let name = "app-995.example.com";
    let route = format!(
        "{}/routes/{}/tunnel",
        f.project_path(),
        actor_route("project_admin")
    );
    let body = json!({"routeGeneration": 1});
    for (number, audience) in [
        (998, RouteAudience::ProjectMembers),
        (999, RouteAudience::Public),
    ] {
        let mut spec = permanent_spec(PermanentKind::Route);
        spec.workload = PermanentConfig::Route(RouteSpec {
            listener: RouteListener::Https {
                hostname: name.into(),
                redirect_http: None,
            },
            backend: RouteBackend::Service {
                service_id: id(991),
                port: "http".into(),
            },
            audience,
        });
        proposal(
            &f.s,
            session_actor(owner),
            Mutation::CreatePermanent {
                object: object(f.project, PermanentKind::Route, id(number)),
                spec: Box::new(spec),
                manager: PermanentManager::Direct,
            },
            None,
            time(),
        )
        .await;
    }

    server
        .send(Method::GET, provider_path, owner, None, None)
        .await
        .code(ErrorCode::NotFound);
    let status = server
        .send(Method::GET, provider_path, operator, None, None)
        .await;
    status.assert_status(200);
    assert_eq!(status.json()["httpsEndsAtProvider"], true);
    server
        .send(
            Method::PUT,
            provider_path,
            operator,
            Some(json!({
                "account": {
                    "accountId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "zoneId": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "zoneName": "example.com",
                    "keyKind": "user"
                },
                "expectedRevision": 0,
                "key": "fixture",
            })),
            None,
        )
        .await
        .code(ErrorCode::HostnameWrappingKeyUnavailable);

    seed_tunnel_provider(&f).await;

    server
        .send(
            Method::PUT,
            "/installation/tunnel/delegations",
            operator,
            Some(json!({
                "organisationId": f.org, "projectId": f.project.project_id,
                "name": "other.example.net", "suffix": false, "allowed": true,
            })),
            None,
        )
        .await
        .code(ErrorCode::HostnameInvalid);
    server
        .send(Method::PUT, &route, owner, Some(body.clone()), None)
        .await
        .code(ErrorCode::TunnelHostnameNotDelegated);
    server.send(Method::PUT, "/installation/tunnel/delegations", operator, Some(json!({
        "organisationId": f.org, "projectId": f.project.project_id, "name": name, "suffix": false, "allowed": true,
    })), None).await.assert_status(204);
    server
        .send(
            Method::PUT,
            &format!("{}/routes/{}/tunnel", f.project_path(), id(998)),
            owner,
            Some(body.clone()),
            None,
        )
        .await
        .code(ErrorCode::HostnameInvalid);
    server
        .send(Method::PUT, &route, member, Some(body.clone()), None)
        .await
        .code(ErrorCode::Forbidden);
    let operation = Uuid::new_v4();
    for _ in 0..2 {
        server
            .send_id(
                Method::PUT,
                &route,
                owner,
                Some(body.clone()),
                None,
                operation,
            )
            .await
            .assert_status(204);
    }
    let status = server.send(Method::GET, &route, owner, None, None).await;
    status.assert_status(200);
    let status = status.json();
    assert_eq!(status["hostnames"][0]["hostname"], name);
    assert_eq!(status["hostnames"][0]["reason"], "tunnel_pending");
    assert_eq!(status["account"], Value::Null);
    let generation = status["hostnames"][0]["generation"].as_u64().unwrap();
    server
        .send(
            Method::PUT,
            &format!("{}/routes/{}/tunnel", f.project_path(), id(999)),
            owner,
            Some(body),
            None,
        )
        .await
        .code(ErrorCode::HostnameUnavailable);
    server
        .send(Method::DELETE, provider_path, operator, None, None)
        .await
        .code(ErrorCode::PreconditionRequired);
    server
        .send(Method::DELETE, provider_path, operator, None, Some(2))
        .await
        .code(ErrorCode::VersionConflict);
    let refusal = collect(
        server
            .request(Method::DELETE, provider_path, operator)
            .header("Operation-Id", Uuid::new_v4().to_string())
            .header("If-Match", "\"1\"")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(refusal.json()["detail"].as_str().unwrap().contains(name));
    refusal.code(ErrorCode::TunnelProviderInUse);
    server
        .send(Method::DELETE, &route, owner, None, Some(generation + 1))
        .await
        .code(ErrorCode::VersionConflict);
    server
        .send(Method::DELETE, &route, owner, None, Some(generation))
        .await
        .assert_status(204);
    let abandoned = server
        .send(
            Method::DELETE,
            "/installation/tunnel?leaveProviderRecords=true",
            operator,
            None,
            Some(1),
        )
        .await;
    abandoned.assert_status(200);
    // The withdrawn name never reached the provider, so its receipt is empty.
    assert_eq!(abandoned.json(), json!({"records": [], "tunnelId": null}));
    server
        .send(Method::GET, &route, owner, None, None)
        .await
        .code(ErrorCode::NotFound);
    server.stop().await;
}

fn tunnel_account() -> canaveral_domain::tunnel::TunnelAccount {
    use canaveral_domain::tunnel::{TunnelAccount, TunnelKeyKind};
    TunnelAccount {
        account_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        zone_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
        zone_name: "example.com".into(),
        key_kind: TunnelKeyKind::User,
    }
}

pub(super) fn tunnel_config(expected_revision: Version) -> Value {
    json!({"account": tunnel_account(), "key": "fixture", "expectedRevision": expected_revision})
}

pub(super) fn tunnel_delegation(f: &Fixture) -> Value {
    json!({
        "organisationId": f.org,
        "projectId": f.project.project_id,
        "name": "example.com",
        "suffix": true,
        "allowed": true,
    })
}

pub(super) struct FixtureTunnelCustody;

impl canaverald::tunnel::credentials::Custody for FixtureTunnelCustody {
    fn verify<'a>(
        &'a self,
        _: canaveral_domain::tunnel::TunnelAccount,
        _: zeroize::Zeroizing<String>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ErrorCode>> + Send + 'a>>
    {
        Box::pin(async { Ok(()) })
    }

    fn seal<'a>(
        &'a self,
        account: canaveral_domain::tunnel::TunnelAccount,
        credential: Uuid,
        key_revision: Version,
        _: &'a [u8],
    ) -> canaverald::tunnel::credentials::Seal<'a> {
        Box::pin(async move {
            Ok((
                canaveral_domain::tunnel::TunnelProvider {
                    account,
                    credential,
                    key_revision,
                    key: WrappedHostnameKey {
                        version: 1,
                        nonce: [1; 12],
                        ciphertext: vec![2; 20],
                    },
                },
                Fingerprint::of(&key_revision.to_be_bytes()),
            ))
        })
    }
}

pub(super) async fn seed_tunnel_provider(f: &Fixture) {
    use canaveral_domain::tunnel::{TunnelMutation, TunnelProvider};
    proposal(
        &f.s,
        f.operator,
        Mutation::Tunnel {
            command: TunnelMutation::Configure {
                provider: TunnelProvider {
                    account: tunnel_account(),
                    credential: id(990),
                    key_revision: 1,
                    key: WrappedHostnameKey {
                        version: 1,
                        nonce: [1; 12],
                        ciphertext: vec![2; 20],
                    },
                },
                expected_revision: 0,
            },
        },
        None,
        time(),
    )
    .await;
}

pub(super) async fn seed_tunnel(f: &Fixture, claim: bool) {
    use canaveral_domain::tunnel::{TunnelDelegation, TunnelMutation};
    seed_tunnel_provider(f).await;
    proposal(
        &f.s,
        f.operator,
        Mutation::Tunnel {
            command: TunnelMutation::Delegate {
                delegation: TunnelDelegation {
                    project: f.project,
                    name: "example.com".into(),
                    suffix: true,
                },
                allowed: true,
            },
        },
        None,
        time(),
    )
    .await;
    if claim {
        proposal(
            &f.s,
            session_actor(f.auth("project_admin")),
            Mutation::Tunnel {
                command: TunnelMutation::Claim {
                    route: object(
                        f.project,
                        PermanentKind::Route,
                        actor_route("project_admin"),
                    ),
                    route_generation: 1,
                    intent: id(999),
                },
            },
            None,
            time(),
        )
        .await;
    }
}
