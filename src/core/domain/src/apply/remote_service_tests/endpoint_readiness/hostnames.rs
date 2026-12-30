//! How a verified hostname gets a path to the same replicas, who tells that
//! it is served, and how its source address goes back.

use super::*;
use crate::apps::{AppHistory, APP_START_SECONDS};
use IngressRuntimeState::*;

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
    resource_reply(propose(
        &mut published,
        owner,
        None,
        create(
            route,
            PermanentSpec {
                schema_version: 1,
                name: "named".into(),
                workload: PermanentConfig::Route(RouteSpec {
                    listener: RouteListener::Https {
                        hostname: "app.example.com".into(),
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
    let claim = Mutation::ClaimHostname {
        route,
        route_generation: 1,
        nodes: vec![HOST.node_id],
    };
    let Applied::HostnameStatus(claimed) = propose(&mut published, owner, None, claim) else {
        panic!("hostname not claimed")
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
    let applied = propose(&mut published, owner, Some(generation), verify);
    let Applied::HostnameStatus(verified) = applied else {
        panic!("hostname not verified: {applied:?}")
    };
    assert_eq!(verified.state, HostnameState::Verified);
    // The committed answer to a change keeps its earlier shape.
    assert!(verified.node_status.is_empty());
    Named {
        published,
        route,
        generation,
    }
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
            CommandRules::PausedSettings
        )
        .unwrap(),
        Outcome::V1(Applied::Empty)
    );
    previous.tick(last_grant + 2 - previous.now());
    assert!(previous.tx.get(&tcp_key).unwrap().is_some());
    ready_replacement(&mut previous);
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

    remove_address_source(&mut named.published, operator);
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
        ready_replacement(&mut named.published);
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

fn remove_address_source(published: &mut Published, operator: Actor) {
    let old = fixture_node(&published.tx, HOST);
    assert_eq!(
        propose(
            published,
            operator,
            Some(old.version),
            Mutation::RemoveNode {
                node: HOST,
                force: true
            }
        ),
        Applied::Empty
    );
}

fn ready_replacement(published: &mut Published) {
    let mut replacement = fixture_node(&published.tx, SECOND);
    replacement.cluster.roles.host.insert(HostRole::Ingress);
    put_node(&mut published.tx, replacement);
    let until = published.now() + 5;
    published
        .tx
        .put(
            RecordKey::IngressPlatform(SECOND),
            Record::ExecutionRevision(until),
        )
        .unwrap();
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
    remove_address_source(&mut named.published, operator);
    named.published.tick(HOSTNAME_CHALLENGE_WAIT_SECONDS - 1);
    ready_replacement(&mut named.published);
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
    assert!(network
        .retired_addresses(HOST)
        .any(|retired| retired.address == attachment.address));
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
