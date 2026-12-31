//! How a verified hostname gets a path to the same replicas, who tells that
//! it is served, and how its source address goes back.

use super::*;
use crate::apps::{APP_START_SECONDS, AppHistory};
use IngressRuntimeState::*;
use std::net::IpAddr;

const ADDRESS: &str = "192.0.2.11";

/// An HTTPS route on the published service, claimed and verified on HOST.
struct Named {
    published: Published,
    route: Object,
    generation: Version,
}

fn propose(
    published: &mut Published,
    actor: Actor,
    version: Option<Version>,
    m: Mutation,
) -> Applied {
    let seq = published.next();
    at_committed_clock(&mut published.tx, command(actor, seq, version, m))
}

fn named(redirect_http: Option<bool>) -> Named {
    let mut published = published();
    let owner = published.owner;
    let service_id = published.service.id;
    let route = Object {
        id: Uuid::from_u128(10_800),
        ..published.route
    };
    published
        .tx
        .put(
            RecordKey::SharedWebListeners(HOST.node_id),
            Record::SharedWebListeners(
                HOST,
                SharedWebListeners {
                    addresses: vec![ADDRESS.parse().unwrap()],
                    ports: vec![80, 443],
                },
            ),
        )
        .unwrap();
    let generation = add_hostname(
        &mut published,
        owner,
        route,
        "app.example.com",
        service_id,
        HOST,
        redirect_http,
    );
    Named {
        published,
        route,
        generation,
    }
}

fn add_hostname(
    published: &mut Published,
    owner: Actor,
    route: Object,
    hostname: &str,
    service_id: Uuid,
    node: NodeActor,
    redirect_http: Option<bool>,
) -> Version {
    resource_reply(propose(
        published,
        owner,
        None,
        create(
            route,
            PermanentSpec {
                schema_version: 1,
                name: hostname.split('.').next().unwrap_or(hostname).into(),
                workload: PermanentConfig::Route(RouteSpec {
                    listener: RouteListener::Https {
                        hostname: hostname.into(),
                        redirect_http,
                    },
                    backend: RouteBackend::Service {
                        service_id,
                        port: "http".into(),
                    },
                    audience: RouteAudience::Public,
                }),
            },
            PermanentManager::Direct,
        ),
    ));
    let claim = Mutation::ClaimHostname {
        route,
        route_generation: 1,
        nodes: vec![node.node_id],
    };
    let applied = propose(published, owner, None, claim);
    let Applied::HostnameStatus(claimed) = applied else {
        panic!("hostname not claimed: {applied:?}")
    };
    let generation = claimed.generation;
    let verify = Mutation::VerifyHostname {
        route,
        ownership_epoch: 0,
        verification: Some(HostnameVerification {
            generation,
            result: HostnameProofResult::Matched,
            observed_at: published.now(),
            verifier: CONTROL,
        }),
    };
    let applied = propose(published, owner, Some(generation), verify);
    let Applied::HostnameStatus(verified) = applied else {
        panic!("hostname not verified: {applied:?}")
    };
    assert_eq!(verified.state, HostnameState::Verified);
    // The committed answer to a change keeps its earlier shape.
    assert!(verified.node_status.is_empty());
    generation
}

impl Named {
    fn certify(&mut self) {
        let now = self.published.now();
        self.published
            .tx
            .put(
                RecordKey::HostnameCertificate(self.route, self.generation),
                Record::HostnameCertificate(HostnameCertificate {
                    attempt_id: Uuid::from_u128(1),
                    lifetime: HostnameCertificateLifetime {
                        not_before: now,
                        expires_at: now + 10_000,
                    },
                }),
            )
            .unwrap();
    }

    /// One refresh of a node that serves HTTPS and reports `state`.
    fn refresh(&mut self, state: Option<IngressRuntimeState>) -> IngressProjection {
        self.published.projection_of(
            true,
            IngressObservations(
                state
                    .map(|state| (state, vec![self.generation]))
                    .into_iter()
                    .collect(),
            ),
        )
    }

    fn status(&self) -> HostnameStatus {
        let View::HostnameStatus(status) = read_as(
            &self.published.tx,
            self.published.owner,
            QueryKind::Hostname(HostnameQuery::Status { route: self.route }),
        )
        .unwrap() else {
            panic!("expected hostname status")
        };
        *status
    }

    fn reason(&self) -> HostnameNodeReason {
        let status = self.status();
        let [node] = status.node_status.as_slice() else {
            panic!("one chosen node")
        };
        assert_eq!(node.node_id, HOST.node_id);
        node.reason
    }

    fn attachment(&self) -> Option<HostnameAttachment> {
        let Some(Record::HostnameClaim(claim)) = self
            .published
            .tx
            .get(&RecordKey::HostnameClaim(self.route))
            .unwrap()
        else {
            panic!("hostname claim")
        };
        claim.nodes[0].attachment
    }

    fn members(&self) -> Vec<Uuid> {
        let project = self.route.collection.project().unwrap();
        committed_project_network(&self.published.tx, project)
            .unwrap()
            .unwrap()
            .assignments()
            .filter(|(node, _)| *node == HOST)
            .map(|(_, assignment)| assignment)
            .collect()
    }

    fn withdraw(&mut self) {
        let owner = self.published.owner;
        let withdraw = Mutation::WithdrawHostname { route: self.route };
        let generation = Some(self.generation);
        assert_eq!(
            propose(&mut self.published, owner, generation, withdraw),
            Applied::Empty
        );
    }
}

#[test]
fn hostname_address_moves_only_after_confirmation_and_the_last_grant() {
    let mut named = named(None);
    let (_, operator) = fixture();
    let project_owner = named.published.owner;
    let route = named.route;
    let expected = Some(named.generation);
    let address = "198.51.100.27".parse().unwrap();
    let moving = Mutation::MoveHostnameAddress {
        route,
        source_node_id: HOST.node_id,
        target_node_id: SECOND.node_id,
        address,
    };
    let mut replacement = fixture_node(&named.published.tx, SECOND);
    replacement.cluster.roles.host.insert(HostRole::Ingress);
    put_node(&mut named.published.tx, replacement.clone());
    for (key, value) in [
        (
            RecordKey::IngressAddresses(HOST),
            Record::IngressAddresses(vec![ADDRESS.parse().unwrap(), address]),
        ),
        (
            RecordKey::SharedWebListeners(HOST.node_id),
            Record::SharedWebListeners(
                HOST,
                SharedWebListeners {
                    addresses: vec![address],
                    ports: vec![80, 443],
                },
            ),
        ),
    ] {
        named.published.tx.put(key, value).unwrap();
    }

    named.certify();
    let before = named.refresh(None);
    assert_eq!(before.hostname_https[0].addresses, [address]);
    let certificate = before.hostname_https[0].certificate;
    assert_eq!(
        propose(
            &mut named.published,
            project_owner,
            expected,
            moving.clone()
        ),
        Applied::Rejected(ErrorCode::NotFound)
    );
    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Rejected(ErrorCode::HostnameAddressSourceUnconfirmed)
    );
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(named.generation + 1),
            Mutation::MoveHostnameAddress {
                route,
                source_node_id: HOST.node_id,
                target_node_id: id(3_001),
                address,
            }
        ),
        Applied::Rejected(ErrorCode::HostnameAddressSourceUnconfirmed)
    );

    let old = fixture_node(&named.published.tx, HOST);
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(old.version),
            Mutation::RemoveNode {
                node: HOST,
                force: true
            },
        ),
        Applied::Empty
    );
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            expected,
            Mutation::MoveHostnameAddress {
                route,
                source_node_id: HOST.node_id,
                target_node_id: SECOND.node_id,
                address: ADDRESS.parse().unwrap(),
            }
        ),
        Applied::Rejected(ErrorCode::HostnameAddressSourceMismatch)
    );
    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Rejected(ErrorCode::IngressWithdrawalPending)
    );
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(named.generation + 1),
            moving.clone()
        ),
        Applied::Rejected(ErrorCode::VersionConflict)
    );
    named
        .published
        .tick(before.grant_deadline - named.published.now());

    let mut wrong_tenant = replacement.clone();
    wrong_tenant.cluster.tenancy = NodeTenancy::Dedicated {
        organisation_id: id(3_000),
    };
    put_node(&mut named.published.tx, wrong_tenant);
    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Rejected(ErrorCode::HostnameAddressTargetUnavailable)
    );
    put_node(&mut named.published.tx, replacement.clone());
    named
        .published
        .tx
        .put(
            RecordKey::IngressAddresses(CONTROL),
            Record::IngressAddresses(vec![address]),
        )
        .unwrap();
    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Rejected(ErrorCode::HostnameAddressInUse)
    );
    named
        .published
        .tx
        .put(RecordKey::IngressAddresses(CONTROL), Record::Pruned)
        .unwrap();
    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Rejected(ErrorCode::IngressPlatformUnavailable)
    );
    let live_until = named.published.now() + 5;
    named
        .published
        .tx
        .put(
            RecordKey::IngressPlatform(SECOND),
            Record::ExecutionRevision(live_until),
        )
        .unwrap();
    named
        .published
        .tx
        .put(
            RecordKey::IngressAddresses(SECOND),
            Record::IngressAddresses(vec![address]),
        )
        .unwrap();

    assert_eq!(
        propose(&mut named.published, operator, expected, moving.clone()),
        Applied::Empty
    );
    let claim_key = RecordKey::HostnameClaim(route);
    let after = named.published.tx.get(&claim_key).unwrap();
    assert_eq!(named.status().nodes, [SECOND.node_id]);
    assert_eq!(named.status().generation, named.generation);
    let mut down = replacement.clone();
    down.cluster.state = NodeState::Removed;
    put_node(&mut named.published.tx, down);
    assert_eq!(
        propose(&mut named.published, operator, expected, moving),
        Applied::Empty
    );
    assert_eq!(named.published.tx.get(&claim_key).unwrap(), after);
    put_node(&mut named.published.tx, replacement.clone());

    let refresh = |published: &mut Published, node, revision| {
        let applied = propose(
            published,
            Actor::Node(node),
            None,
            Mutation::IssueIngressProjection {
                node,
                identity_revision: revision,
                observations: IngressObservations::default(),
                challenge_ack: None,
                serves_https: true,
                connector_ready: None,
            },
        );
        let Applied::IngressProjection(projection) = applied else {
            panic!("expected projection: {applied:?}");
        };
        projection
    };
    let current = refresh(
        &mut named.published,
        SECOND,
        replacement.cluster.identity.revision,
    );
    assert_eq!(current.hostname_https[0].addresses, [address]);
    assert_eq!(current.hostname_https[0].certificate, certificate);

    // Even if the source is accepted again with the same identity, the old
    // allowlist and binding cannot authorize its previous public address.
    let mut old = fixture_node(&named.published.tx, HOST);
    old.cluster.state = NodeState::Active;
    let old_revision = old.cluster.identity.revision;
    put_node(&mut named.published.tx, old);
    let returned = refresh(&mut named.published, HOST, old_revision);
    assert!(returned.hostname_https.is_empty());
    assert!(returned.hostname_http.is_empty());
    assert!(returned.hostname_upstreams.is_empty());
}

#[test]
fn hostname_address_moves_two_projects_and_retires_the_removed_sources_tcp_route() {
    let mut named = named(None);
    let (_, operator) = fixture();
    named.certify();
    let projection = named.refresh(None);
    assert!(!projection.publications.is_empty());
    let address = ADDRESS.parse().unwrap();
    let first = named.route;
    let other_project = ProjectScope {
        project_id: id(3_100),
        ..first.collection.project().unwrap()
    };
    let second = object(other_project, PermanentKind::Route, 10_801);
    let mut other = hostname_claim(&named.published, first);
    other.route = second;
    other.hostname = "other.example.com".into();
    other.generation += 1;
    other.nodes[0].attachment = None;
    let last_grant = projection.grant_deadline;
    other.nodes[0].grant_deadline = Some(last_grant + 1);
    let mut current = vec![first, second];
    current.sort_unstable();
    for (key, value) in [
        (
            RecordKey::HostnameOwner(other.hostname.clone()),
            Record::PermanentObject(second),
        ),
        (
            RecordKey::HostnameClaim(second),
            Record::HostnameClaim(Box::new(other.clone())),
        ),
        (
            RecordKey::NodeHostnameRoutes(HOST),
            Record::IngressRoutes(current),
        ),
        (RecordKey::NodeHostnames(HOST), Record::ExecutionRevision(2)),
        (RecordKey::SharedWebPort(80), Record::ExecutionRevision(1)),
        (RecordKey::SharedWebPort(443), Record::ExecutionRevision(1)),
        (
            RecordKey::IngressSequence,
            Record::ExecutionRevision(other.generation),
        ),
    ] {
        named.published.tx.put(key, value).unwrap();
    }

    let tcp = named.published.route;
    let tcp_key = RecordKey::IngressClaim(tcp);
    let Some(Record::IngressClaim(mut tcp_claim)) = named.published.tx.get(&tcp_key).unwrap()
    else {
        panic!("TCP claim missing");
    };
    tcp_claim.attachments[0].grant_deadline = Some(last_grant + 2);
    named
        .published
        .tx
        .put(tcp_key.clone(), Record::IngressClaim(tcp_claim.clone()))
        .unwrap();
    let tcp_generation = named.published.generation;
    let move_to_second = |route| Mutation::MoveHostnameAddress {
        route,
        source_node_id: HOST.node_id,
        target_node_id: SECOND.node_id,
        address,
    };

    let mut previous = named.published.fork();
    let version = fixture_node(&previous.tx, HOST).version;
    let mut removal = command(
        operator,
        previous.next(),
        Some(version),
        Mutation::RemoveNode {
            node: HOST,
            force: true,
        },
    );
    removal.at = previous.now();
    assert_eq!(
        apply_under(
            &mut previous.tx,
            Command::V2(removal),
            CommandRules::ServiceRollouts
        )
        .unwrap(),
        Outcome::V1(Applied::Empty)
    );
    previous.tick(last_grant + 2 - previous.now());
    assert!(previous.tx.get(&tcp_key).unwrap().is_some());
    ready_ingress(&mut previous, SECOND);
    assert_eq!(
        propose(
            &mut previous,
            operator,
            Some(named.generation),
            move_to_second(first)
        ),
        Applied::Empty
    );
    previous.tick(1);
    assert_eq!(previous.tx.get(&tcp_key).unwrap(), None);

    remove_ingress_node(&mut named.published, operator, HOST);
    let owner = named.published.owner;
    assert_eq!(
        propose(
            &mut named.published,
            owner,
            Some(tcp_generation),
            Mutation::WithdrawIngress { route: tcp }
        ),
        Applied::Empty
    );
    assert!(named.published.tx.get(&tcp_key).unwrap().is_some());
    named.published.tick(last_grant - named.published.now());
    for _ in 0..2 {
        ready_ingress(&mut named.published, SECOND);
        assert_eq!(
            propose(
                &mut named.published,
                operator,
                Some(named.generation),
                move_to_second(first)
            ),
            Applied::Rejected(ErrorCode::IngressWithdrawalPending)
        );
        named.published.tick(1);
    }
    assert_eq!(named.published.tx.get(&tcp_key).unwrap(), None);
    assert_eq!(
        named
            .published
            .tx
            .get(&RecordKey::IngressPort(ROUTE_PORT))
            .unwrap(),
        None
    );

    // Independent third-host conflicts. In both cases the third allowlist
    // lacks the address, so it cannot hide a bypass of either claim check.
    let prior = NodeActor {
        node_id: id(3_102),
        incarnation: 1,
    };
    let third = NodeActor {
        incarnation: 2,
        ..prior
    };
    let mut third_node = node(third, false);
    third_node.cluster.incarnation = third.incarnation;
    put_node(&mut named.published.tx, third_node);
    let third_reservation = RecordKey::SharedWebListeners(third.node_id);
    let third_hostname = object(other_project, PermanentKind::Route, 10_803);
    let mut serving = other.clone();
    serving.route = third_hostname;
    serving.nodes[0].node = prior;
    serving.nodes[0].grant_deadline = Some(named.published.now() + 1);
    for (key, value) in [
        (
            RecordKey::HostnameClaim(third_hostname),
            Record::HostnameClaim(Box::new(serving)),
        ),
        (
            RecordKey::NodeHostnameRoutes(prior),
            Record::IngressRoutes(vec![third_hostname]),
        ),
    ] {
        named.published.tx.put(key, value).unwrap();
    }
    named
        .published
        .tx
        .put(
            third_reservation.clone(),
            Record::SharedWebListeners(
                prior,
                SharedWebListeners {
                    addresses: vec![address],
                    ports: vec![80, 443],
                },
            ),
        )
        .unwrap();
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(named.generation),
            move_to_second(first)
        ),
        Applied::Rejected(ErrorCode::HostnameAddressInUse)
    );
    named
        .published
        .tx
        .put(third_reservation, Record::Pruned)
        .unwrap();

    let foreign_project = ProjectScope {
        organisation_id: id(3_101),
        ..other_project
    };
    let foreign_tcp = object(foreign_project, PermanentKind::Route, 10_802);
    let foreign_key = RecordKey::IngressClaim(foreign_tcp);
    let third_tcp = RecordKey::IngressNode(third);
    tcp_claim.route = foreign_tcp;
    tcp_claim.attachments[0].node = third;
    named
        .published
        .tx
        .put(foreign_key.clone(), Record::IngressClaim(tcp_claim))
        .unwrap();
    named
        .published
        .tx
        .put(third_tcp.clone(), Record::IngressRoutes(vec![foreign_tcp]))
        .unwrap();
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(named.generation),
            move_to_second(first)
        ),
        Applied::Rejected(ErrorCode::HostnameAddressInUse)
    );
    named.published.tx.put(third_tcp, Record::Pruned).unwrap();
    named.published.tx.put(foreign_key, Record::Pruned).unwrap();

    for (route, generation) in [(first, named.generation), (second, other.generation)] {
        assert_eq!(
            propose(
                &mut named.published,
                operator,
                Some(generation),
                move_to_second(route)
            ),
            Applied::Empty
        );
        let claim = hostname_claim(&named.published, route);
        assert_eq!(claim.nodes.len(), 1);
        assert_eq!(claim.nodes[0].node, SECOND);
        assert_eq!(claim.generation, generation);
    }
    assert_eq!(
        named
            .published
            .tx
            .get(&RecordKey::SharedWebListeners(HOST.node_id))
            .unwrap(),
        None
    );
    assert_eq!(
        named
            .published
            .tx
            .get(&RecordKey::SharedWebPort(443))
            .unwrap(),
        Some(Record::ExecutionRevision(1))
    );
    assert!(matches!(
        propose(
            &mut named.published,
            owner,
            None,
            Mutation::PublishIngress {
                route: tcp,
                route_generation: 1,
                binds: vec![IngressBind {
                    node_id: SECOND.node_id,
                    addresses: vec![address]
                }],
            }
        ),
        Applied::IngressStatus(_)
    ));
}

fn hostname_claim(published: &Published, route: Object) -> HostnameClaim {
    let Some(Record::HostnameClaim(claim)) =
        published.tx.get(&RecordKey::HostnameClaim(route)).unwrap()
    else {
        panic!("expected hostname claim");
    };
    *claim
}

fn remove_ingress_node(published: &mut Published, operator: Actor, node: NodeActor) {
    let old = fixture_node(&published.tx, node);
    assert_eq!(
        propose(
            published,
            operator,
            Some(old.version),
            Mutation::RemoveNode { node, force: true }
        ),
        Applied::Empty
    );
}

fn ready_ingress(published: &mut Published, node: NodeActor) {
    let mut replacement = fixture_node(&published.tx, node);
    replacement.cluster.roles.host.insert(HostRole::Ingress);
    put_node(&mut published.tx, replacement);
    let until = published.now() + 5;
    published
        .tx
        .put(
            RecordKey::IngressPlatform(node),
            Record::ExecutionRevision(until),
        )
        .unwrap();
}

fn move_address(route: Object, source: NodeActor, target: NodeActor, address: IpAddr) -> Mutation {
    Mutation::MoveHostnameAddress {
        route,
        source_node_id: source.node_id,
        target_node_id: target.node_id,
        address,
    }
}

fn web_port_counts(published: &Published, expected: Version) {
    for port in [80, 443] {
        assert_eq!(
            published.tx.get(&RecordKey::SharedWebPort(port)).unwrap(),
            Some(Record::ExecutionRevision(expected))
        );
    }
}

fn seed_shared_web_ports(published: &mut Published) {
    for port in [80, 443] {
        published
            .tx
            .put(RecordKey::SharedWebPort(port), Record::ExecutionRevision(1))
            .unwrap();
    }
}

fn refresh_ingress(
    published: &mut Published,
    node: NodeActor,
    serves_https: bool,
) -> IngressProjection {
    let revision = fixture_node(&published.tx, node).cluster.identity.revision;
    let applied = propose(
        published,
        Actor::Node(node),
        None,
        Mutation::IssueIngressProjection {
            node,
            identity_revision: revision,
            observations: IngressObservations::default(),
            challenge_ack: None,
            serves_https,
            connector_ready: None,
        },
    );
    let Applied::IngressProjection(projection) = applied else {
        panic!("expected projection: {applied:?}");
    };
    *projection
}

#[test]
fn hostname_address_moves_again_with_a_reservation_left_on_the_first_source() {
    let (_, operator) = fixture();
    let address = ADDRESS.parse().unwrap();
    for withdraw in [false, true] {
        let mut named = named(None);
        let published = &mut named.published;
        let owner = published.owner;
        let service_id = published.service.id;
        let route = named.route;
        let second = Object {
            id: id(10_821),
            ..route
        };
        let second_generation = add_hostname(
            published,
            owner,
            second,
            "second.example.com",
            service_id,
            HOST,
            None,
        );
        seed_shared_web_ports(published);
        put_node(&mut published.tx, node(THIRD, false));
        remove_ingress_node(published, operator, HOST);
        published.tick(1);
        ready_ingress(published, SECOND);
        assert_eq!(
            propose(
                published,
                operator,
                Some(named.generation),
                move_address(route, HOST, SECOND, address)
            ),
            Applied::Empty
        );
        web_port_counts(published, 2);
        if withdraw {
            assert_eq!(
                propose(
                    published,
                    owner,
                    Some(second_generation),
                    Mutation::WithdrawHostname { route: second }
                ),
                Applied::Empty
            );
            assert_eq!(
                hostname_claim(published, second).state,
                HostnameState::Released
            );
        }

        assert!(
            published
                .tx
                .get(&RecordKey::SharedWebListeners(HOST.node_id))
                .unwrap()
                .is_some()
        );
        remove_ingress_node(published, operator, SECOND);
        ready_ingress(published, THIRD);
        assert_eq!(
            propose(
                published,
                operator,
                Some(named.generation),
                move_address(route, SECOND, THIRD, address)
            ),
            Applied::Empty
        );
        assert_eq!(hostname_claim(published, route).nodes[0].node, THIRD);
        web_port_counts(published, 2);

        if withdraw {
            assert_eq!(
                propose(
                    published,
                    operator,
                    None,
                    Mutation::SetSharedWebListeners {
                        node_id: HOST.node_id,
                        listeners: SharedWebListeners {
                            addresses: Vec::new(),
                            ports: Vec::new()
                        },
                    }
                ),
                Applied::Empty
            );
        } else {
            assert_eq!(
                propose(
                    published,
                    operator,
                    Some(second_generation),
                    move_address(second, HOST, THIRD, address)
                ),
                Applied::Empty
            );
            assert_eq!(hostname_claim(published, second).nodes[0].node, THIRD);
        }
        web_port_counts(published, 1);
    }
}

#[test]
fn hostname_address_loss_retires_an_http_grant_without_an_attachment() {
    let (_, operator) = fixture();
    let mut named = named(None);
    let alternate = ProjectScope {
        project_id: id(3_201),
        ..named.route.collection.project().unwrap()
    };
    let other_owner = named.published.owner;
    let grant = id(3_202);
    assert!(matches!(
        propose(
            &mut named.published,
            other_owner,
            None,
            Mutation::CreateProject {
                project: alternate,
                name: "Alternate".into(),
                first_owner_id: grant,
            }
        ),
        Applied::Resource(Resource::Project(_))
    ));
    let service = permanent::row(&named.published.tx, named.published.service)
        .ok()
        .unwrap();
    let other_service = object(alternate, PermanentKind::Service, 10_826);
    resource_reply(propose(
        &mut named.published,
        other_owner,
        None,
        create(other_service, service.spec, PermanentManager::Direct),
    ));
    let member = obj(Collection::ProjectMembers { project: alternate }, grant);
    assert_eq!(
        propose(
            &mut named.published,
            other_owner,
            None,
            Mutation::SetIngressPermission {
                member,
                allowed: true
            }
        ),
        Applied::Empty
    );
    let other_route = object(alternate, PermanentKind::Route, 10_822);
    let generation = add_hostname(
        &mut named.published,
        other_owner,
        other_route,
        "alternate.example.com",
        other_service.id,
        HOST,
        None,
    );
    seed_shared_web_ports(&mut named.published);
    let projection = named.refresh(None);
    assert!(
        projection
            .hostname_http
            .iter()
            .any(|grant| grant.listener.route == other_route)
    );
    let claim = hostname_claim(&named.published, other_route);
    assert_eq!(claim.nodes[0].attachment, None);
    assert_eq!(
        claim.nodes[0].attachment_issue,
        Some(ErrorCode::IngressAttachmentUnavailable)
    );
    assert!(
        hostname_claim(&named.published, named.route).nodes[0]
            .attachment
            .is_some()
    );
    let deadline = claim.nodes[0].grant_deadline.unwrap();

    let mut previous_fence = named.published.fork();
    let revision =
        mutation::cluster_view::ledger(&OwnerView::reader(&previous_fence.tx), HOST.node_id)
            .unwrap()
            .revision;
    let mut fence = command(
        Actor::Node(CONTROL),
        previous_fence.next(),
        None,
        Mutation::SetPlacementHold {
            node: HOST,
            expected_revision: revision,
            hold: PlacementHold {
                fenced: true,
                draining: false,
            },
        },
    );
    fence.at = previous_fence.now();
    assert!(matches!(
        apply_under(
            &mut previous_fence.tx,
            Command::V2(fence),
            CommandRules::ServiceRollouts
        )
        .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    previous_fence.tick(deadline - previous_fence.now());
    assert_eq!(
        hostname_claim(&previous_fence, other_route).nodes[0].grant_deadline,
        Some(deadline)
    );
    let withdrawal = Mutation::WithdrawHostname { route: other_route };
    let mut previous_withdrawal = command(
        other_owner,
        previous_fence.next(),
        Some(generation),
        withdrawal.clone(),
    );
    previous_withdrawal.at = previous_fence.now();
    assert_eq!(
        apply_under(
            &mut previous_fence.tx,
            Command::V2(previous_withdrawal),
            CommandRules::ServiceRollouts
        )
        .unwrap(),
        Outcome::V1(Applied::Empty)
    );
    assert_eq!(
        hostname_claim(&previous_fence, other_route).state,
        HostnameState::Withdrawing
    );
    assert_eq!(
        propose(
            &mut previous_fence,
            other_owner,
            Some(generation),
            withdrawal
        ),
        Applied::Empty
    );
    assert_eq!(
        hostname_claim(&previous_fence, other_route).state,
        HostnameState::Released
    );

    let mut still_claimed = named.published.fork();
    remove_ingress_node(&mut still_claimed, operator, HOST);
    // The replicated leader clock uses the original leader command rules.
    while still_claimed.now() < deadline {
        let expected_at = still_claimed.now();
        let tick = Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::AdvanceClock {
                expected_at,
                elapsed_seconds: 1,
            },
        });
        assert_eq!(
            apply_under(&mut still_claimed.tx, tick, CommandRules::OwnersBuild).unwrap(),
            Outcome::V1(Applied::Empty)
        );
    }
    let expired = hostname_claim(&still_claimed, other_route);
    assert_eq!(expired.state, HostnameState::Verified);
    assert!(!expired.nodes[0].withdrawn);
    assert_eq!(expired.nodes[0].grant_deadline, None);

    for (fence_only, previous_rules) in [(false, false), (true, false), (false, true)] {
        let mut lost = named.published.fork();
        if fence_only {
            lost.fence(HOST);
        } else if previous_rules {
            let version = fixture_node(&lost.tx, HOST).version;
            let mut removal = command(
                operator,
                lost.next(),
                Some(version),
                Mutation::RemoveNode {
                    node: HOST,
                    force: true,
                },
            );
            removal.at = lost.now();
            assert_eq!(
                apply_under(
                    &mut lost.tx,
                    Command::V2(removal),
                    CommandRules::ServiceRollouts
                )
                .unwrap(),
                Outcome::V1(Applied::Empty)
            );
        } else {
            remove_ingress_node(&mut lost, operator, HOST);
        }
        assert_eq!(
            propose(
                &mut lost,
                other_owner,
                Some(generation),
                Mutation::WithdrawHostname { route: other_route }
            ),
            Applied::Empty
        );
        assert_eq!(
            hostname_claim(&lost, other_route).state,
            HostnameState::Withdrawing
        );
        lost.tick(deadline - lost.now());
        assert_eq!(
            hostname_claim(&lost, other_route).state,
            HostnameState::Released
        );
        assert_eq!(
            lost.tx
                .get(&RecordKey::HostnameOwner(claim.hostname.clone()))
                .unwrap(),
            None
        );
        assert_eq!(
            propose(
                &mut lost,
                operator,
                None,
                Mutation::SetSharedWebListeners {
                    node_id: HOST.node_id,
                    listeners: SharedWebListeners {
                        addresses: Vec::new(),
                        ports: Vec::new()
                    },
                }
            ),
            Applied::Empty
        );
    }
}

#[test]
fn hostname_address_withdrawal_queues_an_attachment_after_an_old_removal() {
    let (_, operator) = fixture();
    let mut named = named(None);
    named.refresh(None);
    let original = hostname_claim(&named.published, named.route);
    let attachment = original.nodes[0].attachment.unwrap();
    let deadline = original.nodes[0].grant_deadline.unwrap();
    let owner = named.published.owner;
    let route = named.route;
    let generation = named.generation;
    for (expired, previous_withdrawal) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut lost = named.published.fork();
        let mut removal = command(
            operator,
            lost.next(),
            Some(fixture_node(&lost.tx, HOST).version),
            Mutation::RemoveNode {
                node: HOST,
                force: true,
            },
        );
        removal.at = lost.now();
        assert_eq!(
            apply_under(
                &mut lost.tx,
                Command::V2(removal),
                CommandRules::ServiceRollouts
            )
            .unwrap(),
            Outcome::V1(Applied::Empty)
        );
        if expired {
            lost.tick(deadline - lost.now());
        }
        if previous_withdrawal {
            let mut withdrawal = command(
                owner,
                lost.next(),
                Some(generation),
                Mutation::WithdrawHostname { route },
            );
            withdrawal.at = lost.now();
            assert_eq!(
                apply_under(
                    &mut lost.tx,
                    Command::V2(withdrawal),
                    CommandRules::ServiceRollouts
                )
                .unwrap(),
                Outcome::V1(Applied::Empty)
            );
            lost.tick(3);
            let old = hostname_claim(&lost, route);
            assert_eq!(old.state, HostnameState::Withdrawing);
            assert_eq!(old.nodes[0].attachment, Some(attachment));
            assert_eq!(lost.tx.get(&RecordKey::IngressFence(HOST)).unwrap(), None);
        }

        assert_eq!(
            propose(
                &mut lost,
                owner,
                Some(generation),
                Mutation::WithdrawHostname { route }
            ),
            Applied::Empty
        );
        assert_eq!(
            hostname_claim(&lost, route).nodes[0].attachment,
            Some(attachment)
        );
        if !expired {
            lost.tick(deadline - lost.now() - 1);
            assert_eq!(
                hostname_claim(&lost, route).state,
                HostnameState::Withdrawing
            );
        }
        lost.tick(1);
        let released = hostname_claim(&lost, route);
        assert_eq!(released.state, HostnameState::Released);
        assert_eq!(released.nodes[0].attachment, None);
        assert_eq!(
            lost.tx
                .get(&RecordKey::HostnameOwner(original.hostname.clone()))
                .unwrap(),
            None
        );
        let project = route.collection.project().unwrap();
        let network = committed_project_network(&lost.tx, project)
            .unwrap()
            .unwrap();
        assert_eq!(network.address(HOST, attachment.assignment_id), None);
    }
}

#[test]
fn hostname_address_moves_from_an_earlier_enrolment_after_its_lease() {
    let (_, operator) = fixture();
    let mut named = named(None);
    let published = &mut named.published;
    let owner = published.owner;
    let service_id = published.service.id;
    let mut ingress = node(THIRD, false);
    ingress.cluster.roles.host.insert(HostRole::Ingress);
    put_node(&mut published.tx, ingress);
    // The usual fixture reserves the ports on HOST without setting the counts.
    seed_shared_web_ports(published);
    let address = "198.51.100.27".parse().unwrap();
    for mutation in [
        Mutation::SetIngressAddresses {
            node_id: THIRD.node_id,
            addresses: vec![address],
        },
        Mutation::SetSharedWebListeners {
            node_id: THIRD.node_id,
            listeners: SharedWebListeners {
                addresses: vec![address],
                ports: vec![80, 443],
            },
        },
    ] {
        assert_eq!(propose(published, operator, None, mutation), Applied::Empty);
    }
    let route = Object {
        id: id(10_825),
        ..named.route
    };
    let generation = add_hostname(
        published,
        owner,
        route,
        "enrolled.example.com",
        service_id,
        THIRD,
        None,
    );
    let projection = refresh_ingress(published, THIRD, false);
    assert!(
        projection
            .hostname_http
            .iter()
            .any(|grant| grant.listener.route == route)
    );
    assert_eq!(hostname_claim(published, route).nodes[0].attachment, None);
    remove_ingress_node(published, operator, THIRD);

    // No project network was assigned to this HTTP-only ingress node, so
    // Cluster can accept a new incarnation while the old grant still exists.
    let expires = published.now() + 300;
    let join = token(&mut published.tx, 77, JoinTokenState::Available, expires);
    let mut request = join_claim(THIRD.node_id, "new-ingress-mesh-key");
    let Mutation::EnrolNode {
        previous_incarnation,
        ..
    } = &mut request
    else {
        unreachable!();
    };
    *previous_incarnation = Some(THIRD.incarnation);
    let applied = propose(published, join, None, request);
    let Applied::Resource(Resource::Node(joined)) = applied else {
        panic!("expected the new incarnation: {applied:?}");
    };
    assert_eq!(joined.cluster.incarnation, THIRD.incarnation + 1);
    let returned = NodeActor {
        incarnation: joined.cluster.incarnation,
        ..THIRD
    };
    assert!(matches!(
        propose(
            published,
            Actor::Node(CONTROL),
            None,
            Mutation::ActivateNode {
                node: returned,
                certificate_fingerprint: "returned-ingress".into(),
                certificate_issuer: fixture_issuer(),
                control_ca: None,
            }
        ),
        Applied::Resource(Resource::Node(_))
    ));
    let moving = move_address(route, THIRD, SECOND, address);
    ready_ingress(published, SECOND);
    assert_eq!(
        propose(published, operator, Some(generation), moving.clone()),
        Applied::Rejected(ErrorCode::IngressWithdrawalPending)
    );
    published.tick(projection.grant_deadline - published.now());
    ready_ingress(published, SECOND);

    let mut reconfigured = published.fork();
    ready_ingress(&mut reconfigured, returned);
    let new_address = "198.51.100.28".parse().unwrap();
    for mutation in [
        Mutation::SetIngressAddresses {
            node_id: returned.node_id,
            addresses: vec![new_address],
        },
        Mutation::SetSharedWebListeners {
            node_id: returned.node_id,
            listeners: SharedWebListeners {
                addresses: vec![new_address],
                ports: vec![80, 443],
            },
        },
    ] {
        assert_eq!(
            propose(&mut reconfigured, operator, None, mutation),
            Applied::Empty
        );
    }
    assert_eq!(
        propose(
            &mut reconfigured,
            operator,
            Some(generation),
            moving.clone()
        ),
        Applied::Rejected(ErrorCode::HostnameAddressSourceMismatch)
    );
    assert_eq!(
        propose(
            &mut reconfigured,
            owner,
            Some(generation),
            Mutation::WithdrawHostname { route },
        ),
        Applied::Empty
    );
    assert_eq!(
        hostname_claim(&reconfigured, route).state,
        HostnameState::Released
    );

    assert_eq!(
        propose(published, operator, Some(generation), moving.clone()),
        Applied::Empty
    );
    let moved = hostname_claim(published, route);
    assert_eq!(moved.nodes[0].node, SECOND);
    assert_eq!(
        propose(published, operator, Some(generation), moving),
        Applied::Empty
    );
    assert_eq!(hostname_claim(published, route), moved);
}

#[test]
fn hostname_address_moves_a_published_challenge_to_the_replacement() {
    let (_, operator) = fixture();
    let mut named = named(None);
    let attempt = id(3_205);
    let route = named.route;
    let generation = named.generation;
    let authority_order = "https://authority.example/orders/fixture".to_owned();
    let token = "c".repeat(22);
    let response =
        HostnameChallengeResponse::new(token.clone(), format!("{token}.{}", "d".repeat(43)))
            .unwrap();
    assert_eq!(
        propose(
            &mut named.published,
            Actor::Internal,
            None,
            Mutation::BeginHostnameOrder {
                route,
                generation,
                attempt_id: attempt,
            }
        ),
        Applied::Empty
    );
    let update_order = |published: &mut Published, expected_revision, update| {
        propose(
            published,
            Actor::Internal,
            None,
            Mutation::UpdateHostnameOrder {
                route,
                generation,
                attempt_id: attempt,
                expected_revision,
                update,
            },
        )
    };
    assert_eq!(
        update_order(&mut named.published, 1, HostnameOrderUpdate::DispatchCreate),
        Applied::Empty
    );
    assert_eq!(
        update_order(
            &mut named.published,
            2,
            HostnameOrderUpdate::RecordAuthorityOrder {
                authority_order: authority_order.clone(),
            }
        ),
        Applied::Empty
    );
    // The order was in flight before its HTTP challenge was published.
    named.published.tick(50);
    assert_eq!(
        update_order(
            &mut named.published,
            3,
            HostnameOrderUpdate::PublishChallenge {
                authority_order: authority_order.clone(),
                response: response.clone(),
            }
        ),
        Applied::Empty
    );
    let before = named.refresh(None);
    assert!(
        before
            .hostname_challenges
            .iter()
            .any(|grant| grant.attempt_id == attempt)
    );
    remove_ingress_node(&mut named.published, operator, HOST);
    named
        .published
        .tick(before.grant_deadline - named.published.now());
    ready_ingress(&mut named.published, SECOND);
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(generation),
            move_address(route, HOST, SECOND, ADDRESS.parse().unwrap())
        ),
        Applied::Empty
    );
    assert_eq!(
        named
            .published
            .tx
            .get(&RecordKey::NodeHostnameChallenges(HOST))
            .unwrap(),
        None
    );
    let after = refresh_ingress(&mut named.published, SECOND, true);
    let [challenge] = after.hostname_challenges.as_slice() else {
        panic!("expected one challenge on the replacement");
    };
    assert_eq!(challenge.attempt_id, attempt);
    assert_eq!(challenge.response, response);
    let Some(Record::HostnameOrder(order)) = named
        .published
        .tx
        .get(&RecordKey::HostnameOrder(route, generation))
        .unwrap()
    else {
        panic!("expected the same authority order");
    };
    assert_eq!(
        order.authority_order.as_deref(),
        Some(authority_order.as_str())
    );
    assert_eq!(
        order
            .challenge
            .unwrap()
            .grants
            .iter()
            .map(|grant| grant.node)
            .collect::<Vec<_>>(),
        [SECOND]
    );
}

#[test]
fn hostname_address_waits_for_a_recent_renewal_and_preserves_a_stalled_attempt() {
    use canaveral_domain_network::HOSTNAME_CHALLENGE_WAIT_SECONDS;

    let mut named = named(None);
    let (_, operator) = fixture();
    named.certify();
    let route = named.route;
    let generation = named.generation;
    let address = ADDRESS.parse().unwrap();
    let attempt = id(3_120);
    let at = named.published.now();
    let order_key = RecordKey::HostnameOrder(route, generation);
    let renewal = HostnameOrder {
        attempt_id: attempt,
        revision: 2,
        state: HostnameOrderState::Creating,
        started_at: at,
        authority_order: None,
        challenge_deadline: None,
        challenge: None,
        pending_key: None,
        failure: None,
        retry_at: Some(at + HOSTNAME_ORDER_RETRY_SECONDS),
    };
    let mut claim = hostname_claim(&named.published, route);
    claim.order_attempt = Some(attempt);
    named
        .published
        .tx
        .put(
            RecordKey::HostnameClaim(route),
            Record::HostnameClaim(Box::new(claim)),
        )
        .unwrap();
    named
        .published
        .tx
        .put(
            order_key.clone(),
            Record::HostnameOrder(Box::new(renewal.clone())),
        )
        .unwrap();
    remove_ingress_node(&mut named.published, operator, HOST);
    named.published.tick(HOSTNAME_CHALLENGE_WAIT_SECONDS - 1);
    ready_ingress(&mut named.published, SECOND);
    let moving = Mutation::MoveHostnameAddress {
        route,
        source_node_id: HOST.node_id,
        target_node_id: SECOND.node_id,
        address,
    };
    assert_eq!(
        propose(
            &mut named.published,
            operator,
            Some(generation),
            moving.clone()
        ),
        Applied::Rejected(ErrorCode::HostnameOrderPending)
    );
    named.published.tick(1);
    assert_eq!(
        propose(&mut named.published, operator, Some(generation), moving),
        Applied::Empty
    );
    assert_eq!(
        hostname_claim(&named.published, route).order_attempt,
        Some(attempt)
    );
    assert_eq!(
        named.published.tx.get(&order_key).unwrap(),
        Some(Record::HostnameOrder(Box::new(renewal)))
    );
}

#[test]
fn a_verified_hostname_reaches_ready_replicas_and_becomes_active() {
    let mut named = named(None);
    let permits = named.published.permits();
    assert_eq!(named.reason(), HostnameNodeReason::NetworkPending);

    // A node from before HTTPS gets what it always got.
    let earlier = named.published.projection();
    assert!(earlier.hostname_http[0].redirect);
    let wire = serde_json::to_string(&earlier).unwrap();
    assert!(
        !wire.contains("pstreams") && !wire.contains("redirect"),
        "{wire}"
    );
    assert_eq!(named.attachment(), None);
    assert_eq!(named.reason(), HostnameNodeReason::NodeUpgradeRequired);

    let dns = named.published.seen().dns;
    let first = named.refresh(None);
    assert!(first.hostname_upstreams.is_empty());
    // Port 80 does not send anyone to a port that cannot answer yet.
    assert!(!first.hostname_http[0].redirect);
    let attachment = named.attachment().expect("a reserved source address");
    assert!(named.members().contains(&attachment.assignment_id));
    assert_eq!(named.reason(), HostnameNodeReason::CertificateRequired);
    // The source address is not a replica that DNS could answer with.
    assert_eq!(named.published.seen().dns, dns);

    named.certify();
    let served = named.refresh(None);
    assert!(served.hostname_http[0].redirect);
    let [grant] = served.hostname_https.as_slice() else {
        panic!("one HTTPS grant")
    };
    let [upstream] = served.hostname_upstreams.as_slice() else {
        panic!("one hostname with backend access")
    };
    assert_eq!(
        (upstream.route, upstream.generation, upstream.source),
        (named.route, named.generation, attachment.address)
    );
    assert!(upstream.addresses.is_empty());
    assert_eq!(upstream.project_connections, grant.project_connections);
    assert_eq!(
        upstream
            .backends
            .iter()
            .map(|backend| (backend.permit, backend.port))
            .collect::<Vec<_>>(),
        permits.map(|permit| (permit, SERVICE_PORT))
    );
    assert_eq!(named.attachment(), Some(attachment));

    for (state, reason) in [
        (CertificatePending, HostnameNodeReason::CertificatePending),
        (ListenerPending, HostnameNodeReason::ListenerPending),
        (
            ListenerAddressInUse,
            HostnameNodeReason::ListenerAddressInUse,
        ),
        (
            DescriptorLimitInsufficient,
            HostnameNodeReason::DescriptorLimitInsufficient,
        ),
    ] {
        named.refresh(Some(state));
        let status = named.status();
        assert_eq!(status.state, HostnameState::Verified);
        assert!(status.ready_nodes.is_empty());
        assert_eq!(named.reason(), reason);
    }
    named.refresh(Some(Listening));
    let status = named.status();
    assert_eq!(status.state, HostnameState::Active);
    assert_eq!(status.ready_nodes, [HOST.node_id]);
    assert_eq!(named.reason(), HostnameNodeReason::Serving);
    // Silence keeps the last answer. A stated problem replaces it.
    named.refresh(None);
    assert_eq!(named.status().state, HostnameState::Active);
    named.refresh(Some(CertificatePending));
    assert_eq!(named.status().state, HostnameState::Verified);

    // The service's own health is a reason, not a change of the claim.
    named.refresh(Some(Listening));
    for work in named.published.works {
        report(&mut named.published.tx, work, 4, probe(false, 2));
    }
    let empty = named.refresh(Some(Listening));
    assert!(empty.hostname_upstreams[0].backends.is_empty());
    assert_eq!(named.reason(), HostnameNodeReason::NoReadyReplica);
    assert_eq!(named.status().state, HostnameState::Active);
}

/// Members are told about the address, not about the machines behind it.
#[test]
fn an_app_at_a_hostname_works_while_one_of_its_nodes_serves_it() {
    let mut named = named(None);
    named.published.show_app(named.route);
    let app = |named: &Named| {
        let app = named.published.app();
        assert_eq!(app.url.as_deref(), Some("https://app.example.com"));
        (app.state, app.since)
    };

    // A second node has the name too, and does not serve it yet.
    let key = RecordKey::HostnameClaim(named.route);
    let Some(Record::HostnameClaim(mut claim)) = named.published.tx.get(&key).unwrap() else {
        panic!("hostname claim")
    };
    claim.nodes.push(HostnameNode {
        node: SECOND,
        ..claim.nodes[0].clone()
    });
    let tx = &mut named.published.tx;
    tx.put(key, Record::HostnameClaim(claim)).unwrap();
    named.refresh(None);
    named.certify();
    named.refresh(None);
    assert_eq!(app(&named), (AppState::Starting, None));

    named.refresh(Some(Listening));
    let status = named.status();
    assert_eq!(status.state, HostnameState::Verified);
    assert_eq!(status.ready_nodes, [HOST.node_id]);
    assert_eq!(app(&named), (AppState::Works, None));

    // The service still runs, and nobody can reach it. That is a start for a
    // while, and then it does not work.
    named.refresh(Some(CertificatePending));
    assert_eq!(app(&named), (AppState::Starting, None));
    let history = AppHistory::default();
    assert_eq!(
        history.unreachable(APP_START_SECONDS - 1),
        AppState::Starting
    );
    assert_eq!(history.unreachable(APP_START_SECONDS), AppState::Broken);
}

/// The service clock stands still while control is off, so the node learns the
/// committed time of day and expiry follows it.
#[test]
fn a_certificate_is_served_until_the_committed_date() {
    let mut named = named(None);
    named.refresh(None);
    named.certify();
    let now = named.published.now();
    let set = |named: &mut Named, time_of_day| {
        let date = Mutation::SetCertificateClock { time_of_day };
        assert_eq!(
            propose(&mut named.published, Actor::Internal, None, date),
            Applied::Empty
        );
    };
    for (time_of_day, served) in [
        (now + 9_999, true),
        (now + 10_000, false),
        // A date before the start does not stop a name that serves.
        (now.saturating_sub(9_000), true),
    ] {
        set(&mut named, time_of_day);
        let projection = named.refresh(None);
        assert_eq!(projection.certificate_clock, Some(time_of_day));
        assert_eq!(projection.clock, now);
        assert_eq!(projection.hostname_https.len(), usize::from(served));
        let earlier = serde_json::to_string(&named.published.projection()).unwrap();
        assert!(!earlier.contains("certificateClock"), "{earlier}");
    }

    // A node that does not announce HTTPS checks the dates against the service
    // clock and refuses all its routes over one row that does not fit.
    let days = 3 * 86_400;
    for (not_before, expires_at, time_of_day) in [
        // Control was off for days when the certificate came.
        (now + days - 3_600, now + 90 * days, now + days),
        // The leader's date is in the past.
        (now - 9, now, now - 5),
    ] {
        let key = RecordKey::HostnameCertificate(named.route, named.generation);
        let certificate = Record::HostnameCertificate(HostnameCertificate {
            attempt_id: Uuid::from_u128(1),
            lifetime: HostnameCertificateLifetime {
                not_before,
                expires_at,
            },
        });
        named.published.tx.put(key, certificate).unwrap();
        set(&mut named, time_of_day);
        let earlier = named.published.projection();
        assert_eq!(earlier.publications.len(), 1);
        assert!(earlier.hostname_https.is_empty());
        assert_eq!(named.refresh(None).hostname_https.len(), 1);
    }

    let date = Mutation::SetCertificateClock { time_of_day: now };
    let owner = named.published.owner;
    assert_eq!(
        propose(&mut named.published, owner, None, date),
        Applied::Rejected(ErrorCode::Forbidden)
    );
}

#[test]
fn a_node_that_returns_to_an_earlier_version_no_longer_counts_as_serving() {
    let mut named = named(None);
    named.certify();
    named.refresh(None);
    named.refresh(Some(Listening));
    let attachment = named.attachment();
    assert_eq!(named.status().state, HostnameState::Active);
    let earlier = named.published.projection();
    assert!(earlier.hostname_upstreams.is_empty());
    let status = named.status();
    assert_eq!(status.state, HostnameState::Verified);
    assert!(status.ready_nodes.is_empty());
    // It keeps the address, which the next upgrade uses again.
    assert_eq!(named.attachment(), attachment);
}

#[test]
fn a_route_can_refuse_the_redirect() {
    let mut named = named(Some(false));
    named.certify();
    assert!(!named.refresh(None).hostname_http[0].redirect);
    // An earlier node cannot be told, so it is not.
    assert!(named.published.projection().hostname_http[0].redirect);
}

#[test]
fn a_withdrawn_hostname_returns_its_address_after_the_exact_acknowledgement() {
    let mut named = named(None);
    named.certify();
    named.refresh(None);
    named.refresh(Some(Listening));
    let attachment = named.attachment().unwrap();
    let listener = IngressRetirement {
        route: named.route,
        generation: named.generation,
    };

    named.withdraw();
    let withdrawn = named.refresh(Some(Listening));
    assert!(withdrawn.withdrawals.contains(&listener));
    assert!(withdrawn.hostname_https.is_empty() && withdrawn.hostname_upstreams.is_empty());
    // Until the node says that it closed, the name and address stay held.
    named.published.tick(60);
    assert_eq!(named.status().state, HostnameState::Withdrawing);
    assert_eq!(named.reason(), HostnameNodeReason::WithdrawalPending);
    assert!(named.members().contains(&attachment.assignment_id));

    let identity_revision = fixture_node(&named.published.tx, HOST)
        .cluster
        .identity
        .revision;
    let confirm = |generation| Mutation::ConfirmIngressWithdrawal {
        route: listener.route,
        node: HOST,
        generation,
        identity_revision: Some(identity_revision),
    };
    let stale = confirm(named.generation - 1);
    assert_eq!(
        propose(&mut named.published, Actor::Node(HOST), None, stale),
        Applied::Rejected(ErrorCode::IngressClaimStale)
    );
    let exact = confirm(named.generation);
    for _ in 0..2 {
        // A repeated acknowledgement changes nothing.
        assert_eq!(
            propose(&mut named.published, Actor::Node(HOST), None, exact.clone()),
            Applied::Empty
        );
        assert_eq!(named.status().state, HostnameState::Released);
        assert!(!named.members().contains(&attachment.assignment_id));
    }
    // The address itself waits for the network worker's cleanup.
    let project = named.route.collection.project().unwrap();
    let network = committed_project_network(&named.published.tx, project)
        .unwrap()
        .unwrap();
    assert!(
        network
            .retired_addresses(HOST)
            .any(|retired| retired.address == attachment.address)
    );
}

#[test]
fn a_fenced_node_gives_the_address_back_only_after_its_last_grant() {
    for withdraw_first in [false, true] {
        let mut named = named(None);
        named.certify();
        named.refresh(None);
        let granted = named.refresh(Some(Listening)).grant_deadline;
        let attachment = named.attachment().unwrap();
        if withdraw_first {
            named.withdraw();
        }
        named.published.fence(HOST);
        assert!(named.members().contains(&attachment.assignment_id));
        let remaining = granted - named.published.now();
        named.published.tick(remaining - 1);
        assert_eq!(named.attachment(), Some(attachment));
        named.published.tick(1);
        assert_eq!(named.attachment(), None);
        if !withdraw_first {
            // The project keeps its name. Withdrawing it needs no answer
            // from the lost node.
            assert_eq!(named.status().state, HostnameState::Verified);
            assert_eq!(named.reason(), HostnameNodeReason::NodeUnavailable);
            named.withdraw();
        }
        assert_eq!(named.status().state, HostnameState::Released);
    }
}

#[test]
fn an_unrouted_source_slice_is_prepared_and_may_be_activated() {
    let mut named = named(None);
    named.refresh(None);
    let attachment = named.attachment().unwrap();
    let project = named.route.collection.project().unwrap();
    let mut network = committed_project_network(&named.published.tx, project)
        .unwrap()
        .unwrap();
    for slice in network
        .slices
        .values_mut()
        .filter(|slice| slice.node == HOST)
    {
        slice.routed = false;
    }
    let tx = &mut named.published.tx;
    tx.put(
        RecordKey::ProjectNetwork(project),
        Record::ProjectNetwork(network),
    )
    .unwrap();
    // Without the TCP publication, only the hostname needs the slice.
    tx.put(RecordKey::IngressNode(HOST), Record::Pruned)
        .unwrap();
    let host = fixture_node(tx, HOST);
    let may = |tx: &MemoryTransaction, generation| {
        network::may_activate_slice(tx, &host, project, generation).unwrap()
    };
    assert!(may(tx, attachment.slice_generation));
    assert!(!may(tx, attachment.slice_generation + 1));

    let projection = named.refresh(None);
    assert_eq!(
        projection.preparations,
        [IngressPreparation {
            listener: IngressRetirement {
                route: named.route,
                generation: named.generation,
            },
            assignment_id: attachment.assignment_id,
            source: attachment.address,
            source_slice_generation: attachment.slice_generation,
        }]
    );
    assert_eq!(named.reason(), HostnameNodeReason::NetworkPending);
}

#[test]
fn a_used_up_daily_limit_is_shown_with_the_next_attempt() {
    let mut named = named(None);
    let project = named.route.collection.project().unwrap();
    assert_eq!(named.status().certificate.failure_reason, None);
    let now = named.published.now();
    named
        .published
        .tx
        .put(
            RecordKey::HostnameOrders(Some(project)),
            Record::HostnameOrderTimes(vec![now, now, now, now]),
        )
        .unwrap();
    let certificate = named.status().certificate;
    assert_eq!(
        certificate.failure_reason,
        Some(HostnameOrderFailure::OrderLimitReached)
    );
    assert_eq!(certificate.next_attempt_at, Some(now + 86_400));
}

#[test]
fn a_name_without_its_dns_record_has_no_failed_certificate() {
    let mut named = named(None);
    let tx = &mut named.published.tx;
    let key = RecordKey::HostnameClaim(named.route);
    let Some(Record::HostnameClaim(mut claim)) = tx.get(&key).unwrap() else {
        panic!("hostname claim")
    };
    claim.state = HostnameState::Pending;
    let proof = claim.verification.as_mut().unwrap();
    proof.result = HostnameProofResult::TokenMissing;
    tx.put(key, Record::HostnameClaim(claim)).unwrap();
    let status = named.status();
    let proof = status.verification.unwrap();
    assert_eq!(proof.result, HostnameProofResult::TokenMissing);
    assert_eq!(
        status.certificate.state,
        HostnameCertificateState::NotRequested
    );
    assert_eq!(status.certificate.failure_reason, None);
}

fn named_tunnel() -> (Named, Uuid) {
    use crate::tunnel::*;

    let mut name = named(None);
    let intent = Uuid::from_u128(10_820);
    let route = name.route;
    let generation = name.generation;
    let now = name.published.now();
    name.published
        .tx
        .put(
            RecordKey::TunnelState,
            Record::TunnelState(Box::new(TunnelState {
                tunnel: Some(TunnelHandle {
                    token_revision: 1,
                    intent,
                    id: Some("ee74bb5d-d5a8-4573-b9a0-81d819709132".into()),
                    token: Some(WrappedHostnameKey {
                        version: 1,
                        nonce: [1; 12],
                        ciphertext: vec![2; 20],
                    }),
                    empty_since: None,
                    checked_absent: false,
                }),
                publications: vec![TunnelPublication {
                    route,
                    hostname: "app.example.com".into(),
                    generation,
                    intent,
                    dns_id: None,
                    dns_target: None,
                    issue: None,
                    retry_at: 0,
                    withdrawing_since: None,
                    checked_absent: false,
                    dns_conflict: false,
                }],
                connectors: vec![TunnelConnector {
                    node: HOST,
                    until: now + 20,
                    ready: true,
                    stopping: false,
                }],
                ..TunnelState::default()
            })),
        )
        .unwrap();

    (name, intent)
}

fn refresh_tunnel(
    published: &mut Published,
    generation: Version,
    state: Option<IngressRuntimeState>,
) -> Box<IngressProjection> {
    let identity_revision = fixture_node(&published.tx, HOST).cluster.identity.revision;
    let Applied::IngressProjection(projection) = propose(
        published,
        Actor::Node(HOST),
        None,
        Mutation::IssueIngressProjection {
            node: HOST,
            identity_revision,
            observations: IngressObservations(
                state
                    .into_iter()
                    .map(|state| (state, vec![generation]))
                    .collect(),
            ),
            challenge_ack: None,
            serves_https: true,
            connector_ready: Some(true),
        },
    ) else {
        panic!("no projection for the assigned connector")
    };
    projection
}

fn release_behind_hostname(mut named: Named, tunnel: Option<Uuid>) {
    use super::super::{moves::Cluster, stack_releases as stack};
    use crate::StackReleaseResult;

    let route = named.route;
    let generation = named.generation;
    let service = named.published.service;
    let attachment = if tunnel.is_some() {
        // This fixture drives service placement, not the tunnel reconciler.
        let Some(Record::TunnelState(mut state)) =
            named.published.tx.get(&RecordKey::TunnelState).unwrap()
        else {
            panic!("expected a configured tunnel");
        };
        state.connectors[0].until = named.published.now() + 300;
        named
            .published
            .tx
            .put(RecordKey::TunnelState, Record::TunnelState(state))
            .unwrap();
        refresh_tunnel(&mut named.published, generation, None);
        None
    } else {
        named.refresh(None);
        named.certify();
        Some(named.attachment().unwrap())
    };
    let verify_path = |named: &mut Named| {
        if let Some(intent) = tunnel {
            let projection = refresh_tunnel(&mut named.published, generation, Some(Listening));
            let tunnel = projection.tunnel.as_ref().unwrap();
            let [origin] = tunnel.origins.as_slice() else {
                panic!("expected one tunnel origin")
            };
            assert_eq!(origin.origin, intent);
            assert_eq!(
                (origin.upstream.route, origin.upstream.generation),
                (route, generation)
            );
            assert!(!origin.upstream.backends.is_empty());
        } else {
            let projection = named.refresh(Some(Listening));
            assert_eq!(named.attachment(), attachment);
            let [upstream] = projection.hostname_upstreams.as_slice() else {
                panic!("expected an upstream for the public address")
            };
            assert_eq!((upstream.route, upstream.generation), (route, generation));
            assert_eq!(upstream.source, attachment.unwrap().address);
            assert!(!upstream.backends.is_empty());
        }
    };
    verify_path(&mut named);

    let mut cluster = Cluster::pending(&[HOST, SECOND], 2);
    assert_eq!(cluster.service(), service);
    cluster.tx = named.published.tx.clone();
    for host in [HOST, SECOND] {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 96);
    }
    let before = permanent::row(&cluster.tx, service).ok().unwrap();
    let (version, _) = stack::release_spec(before.spec, "changed-behind-a-hostname", false);
    let began = stack::release(stack::send(
        &mut cluster,
        stack::apply_target(service.id, version.clone(), 32_040),
    ));
    let installed = stack::drive_release_with(
        &mut cluster,
        began,
        |cluster, _| {
            std::mem::swap(&mut cluster.tx, &mut named.published.tx);
            verify_path(&mut named);
            std::mem::swap(&mut cluster.tx, &mut named.published.tx);
        },
        |_| {},
    );
    assert_eq!(installed.result, StackReleaseResult::Installed);
    assert_eq!(cluster.serving(service).len(), 2);
    assert_eq!(
        permanent::row(&cluster.tx, service).ok().unwrap().spec,
        version
    );
}

#[test]
fn a_stack_release_keeps_the_public_hostname_address() {
    release_behind_hostname(named(None), None);
}

#[test]
fn a_stack_release_keeps_the_tunnel_origin() {
    let (named, origin) = named_tunnel();
    release_behind_hostname(named, Some(origin));
}

#[test]
fn tunnel_origin_uses_the_same_healthy_replica_grants_and_withdrawal() {
    use crate::tunnel::*;

    let (mut name, intent) = named_tunnel();
    let route = name.route;
    let generation = name.generation;
    let now = name.published.now();
    let host = name.published.owner;
    let refresh = |published: &mut Published, state| refresh_tunnel(published, generation, state);
    refresh(&mut name.published, None);
    let projection = refresh(&mut name.published, None);
    assert!(projection.hostname_http.is_empty());
    assert!(projection.hostname_https.is_empty());
    let tunnel = projection.tunnel.as_ref().unwrap();
    let [origin] = tunnel.origins.as_slice() else {
        panic!("one private origin")
    };
    assert_eq!(origin.origin, intent);
    assert_eq!(origin.upstream.route, route);
    assert!(origin.upstream.addresses.is_empty());
    assert_eq!(
        origin
            .upstream
            .backends
            .iter()
            .map(|backend| (backend.permit, backend.port))
            .collect::<Vec<_>>(),
        name.published
            .permits()
            .map(|permit| (permit, SERVICE_PORT))
    );
    assert!(
        projection
            .backend_routes()
            .any(|grant| grant.route == route)
    );
    let no_replica = refresh(&mut name.published, Some(NoReadyReplica));
    assert!(no_replica.tunnel.unwrap().connect);
    let Some(Record::TunnelState(row)) = name.published.tx.get(&RecordKey::TunnelState).unwrap()
    else {
        panic!("no tunnel state");
    };
    assert!(row.origins_listening(HOST, now));
    assert!(!row.origin_ready(HOST, intent, now));

    let listening = refresh(&mut name.published, Some(Listening));
    assert!(listening.tunnel.unwrap().connect);
    let Some(Record::TunnelState(row)) = name.published.tx.get(&RecordKey::TunnelState).unwrap()
    else {
        panic!("no tunnel state");
    };
    assert!(row.origin_ready(HOST, intent, now));

    assert_eq!(
        propose(
            &mut name.published,
            host,
            Some(generation),
            Mutation::Tunnel {
                command: TunnelMutation::Withdraw { route }
            }
        ),
        Applied::Empty
    );
    let projection = refresh(&mut name.published, Some(NoReadyReplica));
    assert!(
        projection
            .tunnel
            .as_ref()
            .is_none_or(|tunnel| tunnel.origins.is_empty())
    );
    assert!(
        projection
            .withdrawals
            .contains(&IngressRetirement { route, generation })
    );
}

#[test]
fn the_previous_command_rules_do_not_admit_address_moves() {
    let mut name = named(None);
    let (_, operator) = fixture();
    let mut moving = command(
        operator,
        name.published.next(),
        Some(name.generation),
        move_address(name.route, HOST, SECOND, ADDRESS.parse().unwrap()),
    );
    moving.at = name.published.now();
    assert_eq!(
        apply_under(
            &mut name.published.tx,
            Command::V2(moving),
            CommandRules::ServiceRollouts,
        )
        .unwrap(),
        Outcome::V1(Applied::Rejected(ErrorCode::InvalidRequest))
    );
}

#[test]
fn tunnel_hostname_has_no_address_to_move() {
    let (mut name, _) = named_tunnel();
    let (_, operator) = fixture();
    let moving = move_address(name.route, HOST, SECOND, ADDRESS.parse().unwrap());
    assert_eq!(
        propose(&mut name.published, operator, Some(name.generation), moving),
        Applied::Rejected(ErrorCode::HostnameAddressTunnel)
    );
}

#[test]
fn removed_tunnel_connector_retires_its_hostname_binding() {
    use crate::tunnel::TunnelMutation;

    let (mut name, _) = named_tunnel();
    let generation = name.generation;
    refresh_tunnel(&mut name.published, generation, None);
    refresh_tunnel(&mut name.published, generation, Some(Listening));
    let claim = hostname_claim(&name.published, name.route);
    let deadline = claim.nodes[0].grant_deadline.expect("tunnel serving grant");

    let (_, operator) = fixture();
    remove_ingress_node(&mut name.published, operator, HOST);
    assert!(!hostname_claim(&name.published, name.route).nodes[0].withdrawn);

    let owner = name.published.owner;
    assert_eq!(
        propose(
            &mut name.published,
            owner,
            Some(generation),
            Mutation::Tunnel {
                command: TunnelMutation::Withdraw { route: name.route }
            }
        ),
        Applied::Empty
    );
    assert_eq!(
        hostname_claim(&name.published, name.route).state,
        HostnameState::Withdrawing
    );
    let elapsed = deadline - name.published.now();
    name.published.tick(elapsed);
    let claim = hostname_claim(&name.published, name.route);
    assert!(claim.nodes.iter().all(|node| node.withdrawn));
    assert_eq!(claim.state, HostnameState::Released);
}

#[test]
fn tunnel_observations_cannot_report_replicas_missing_for_direct_ingress() {
    let mut published = published();
    let generation = published.generation;
    let projection = published.projection();
    assert!(
        projection
            .publications
            .iter()
            .any(|route| { route.generation == generation && !route.backends.is_empty() })
    );
    let identity_revision = fixture_node(&published.tx, HOST).cluster.identity.revision;
    let outcome = propose(
        &mut published,
        Actor::Node(HOST),
        None,
        Mutation::IssueIngressProjection {
            node: HOST,
            identity_revision,
            observations: IngressObservations([(NoReadyReplica, vec![generation])].into()),
            challenge_ack: None,
            serves_https: true,
            connector_ready: Some(false),
        },
    );
    assert!(matches!(outcome, Applied::IngressProjection(_)));
    assert!(matches!(
        published.tx.get(&RecordKey::IngressReportedStates(HOST)).unwrap(),
        Some(Record::IngressReportedStates(states)) if states.is_empty()
    ));
}
