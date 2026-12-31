use super::*;
use crate::{store::MemoryTransaction, tunnel::*};

const PROJECT: ProjectScope = ProjectScope {
    organisation_id: Uuid::from_u128(8),
    project_id: Uuid::from_u128(9),
};
const ROUTE: Object = Object {
    collection: Collection::Permanent {
        project: PROJECT,
        resource_kind: PermanentKind::Route,
    },
    id: Uuid::from_u128(10),
};
const INTENT: Uuid = Uuid::from_u128(11);
const FIRST: Uuid = Uuid::from_u128(12);
const SECOND: Uuid = Uuid::from_u128(13);
const NAME: &str = "app.example.com";
const TUNNEL: &str = "70ed9e4f-7215-4008-856d-b7d41abeb792";

fn key() -> WrappedHostnameKey {
    WrappedHostnameKey {
        version: 1,
        nonce: [1; 12],
        ciphertext: vec![2; 20],
    }
}

fn stored(seed: u64) -> MemoryTransaction {
    let mut tx = MemoryTransaction::default();
    let mut plan = Plan::new(Applied::Empty);
    organisation(&mut tx, PROJECT.organisation_id, OrganisationState::Active);
    hostname::create_tunnel(&tx, &mut plan, ROUTE, 1, NAME.into(), seed)
        .ok()
        .unwrap();
    plan.put(
        RecordKey::HostnameOwner(NAME.into()),
        Record::PermanentObject(ROUTE),
    );
    save(
        &mut plan,
        TunnelState {
            provider: Some(TunnelProvider {
                account: TunnelAccount {
                    account_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                    zone_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
                    zone_name: "example.com".into(),
                    key_kind: TunnelKeyKind::User,
                },
                credential: Uuid::from_u128(15),
                key_revision: 1,
                key: key(),
            }),
            tunnel: Some(TunnelHandle {
                intent: INTENT,
                id: None,
                token: None,
                token_revision: 0,
                empty_since: None,
                checked_absent: false,
            }),
            publications: vec![TunnelPublication {
                route: ROUTE,
                hostname: NAME.into(),
                generation: seed,
                intent: INTENT,
                dns_id: None,
                dns_target: None,
                issue: None,
                retry_at: 0,
                withdrawing_since: None,
                checked_absent: false,
                dns_conflict: false,
            }],
            ..TunnelState::default()
        },
    )
    .ok()
    .unwrap();
    write(&mut tx, plan);
    tx
}

fn organisation(tx: &mut MemoryTransaction, id: Uuid, state: OrganisationState) {
    tx.put(
        RecordKey::Subject(Subject::Object(obj(Collection::Organisations, id))),
        Record::Resource(Resource::Organisation(Organisation {
            id,
            name: "Fixture organisation".into(),
            state,
            created_at: 1,
            version: 1,
            member_count: 1,
            project_count: 1,
            owner_setup: OwnerSetup::Complete,
        })),
    )
    .unwrap();
}

fn write(tx: &mut MemoryTransaction, plan: Plan) {
    for (key, value) in plan.writes {
        tx.put(key, value).unwrap();
    }
}

fn roundtrip<T: serde::Serialize + serde::de::DeserializeOwned>(value: &T) -> T {
    serde_json::from_slice(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn step(
    tx: &mut MemoryTransaction,
    now: Timestamp,
    command: TunnelMutation,
    if_match: Option<Version>,
) -> Decision<()> {
    let body = CommandV2 {
        actor: Actor::Internal,
        at: now,
        if_match,
        operation: None,
        mutation: Mutation::Tunnel {
            command: command.clone(),
        },
    };
    let plan = prepare(tx, &body, &command, &ports::FakeEndpoints::default())?;
    // The effect and command must produce identical rows after restart and
    // decoding, including the earlier owner's dispatch and expiry.
    let mut replay = MemoryTransaction::from_rows(
        tx.rows()
            .iter()
            .map(|(key, value)| (roundtrip(key), roundtrip(value))),
    );
    let Mutation::Tunnel { command } = roundtrip(&body).mutation else {
        unreachable!()
    };
    let again = prepare(&replay, &body, &command, &ports::FakeEndpoints::default())?;
    write(&mut replay, again);
    write(tx, plan);
    assert_eq!(tx.rows(), replay.rows());
    Ok(())
}

#[derive(Default)]
struct StandIn {
    tunnel: Option<Uuid>,
    owned_cname: Option<Uuid>,
    foreign_cname: Option<&'static str>,
    configured: Vec<TunnelRoute>,
    creates: u8,
}

impl StandIn {
    fn perform(&mut self, pending: &TunnelState, effect: &TunnelEffect) -> TunnelEffectResult {
        use TunnelEffect::*;
        let handle = pending.tunnel.as_ref().unwrap();
        match effect {
            EnsureTunnel => {
                if self.tunnel.replace(handle.intent).is_none() {
                    self.creates += 1;
                }
                TunnelEffectResult::Tunnel { id: TUNNEL.into() }
            }
            FetchToken | RotateToken => TunnelEffectResult::Token { token: key() },
            SetRoutes { routes } => {
                self.configured.clone_from(routes);
                TunnelEffectResult::Done
            }
            EnsureDns { publication } => {
                self.owned_cname = Some(*publication);
                TunnelEffectResult::Dns {
                    id: "owned-cname".into(),
                }
            }
            RemoveDns { publication } => {
                if self.owned_cname == Some(*publication) {
                    self.owned_cname = None;
                }
                TunnelEffectResult::Done
            }
            RemoveTunnel => {
                assert!(self.owned_cname.is_none());
                assert!(self.configured.is_empty());
                assert!(pending.connectors.iter().all(|node| node.stopping));
                self.tunnel = None;
                TunnelEffectResult::Done
            }
        }
    }
}

#[test]
fn tunnel_replays_every_effect_after_a_lost_reply_and_rechecks_before_forgetting() {
    for cut in 0..9 {
        let seed = 41 + cut;
        let mut tx = stored(seed);
        let mut provider = StandIn {
            foreign_cname: Some("foreign.example.com"),
            ..StandIn::default()
        };
        let mut now = 100;
        let mut worker = FIRST;
        for index in 0..9 {
            let mut row = state(&tx).unwrap();
            if index == 3 {
                // Three machines existed. The first is away and the remaining
                // eligible pair have reported the current local origin ready.
                row.connectors = (20..23)
                    .map(|id| TunnelConnector {
                        node: NodeActor {
                            node_id: Uuid::from_u128(id),
                            incarnation: 1,
                        },
                        until: now + 18,
                        ready: id != 20,
                        stopping: id == 20,
                    })
                    .collect();
                row.origin_reports = row
                    .connectors
                    .iter()
                    .filter(|node| node.ready)
                    .map(|node| TunnelOriginReport {
                        node: node.node,
                        until: now + 18,
                        origins: vec![INTENT],
                    })
                    .collect();
                tx.put(
                    RecordKey::TunnelState,
                    Record::TunnelState(Box::new(row.clone())),
                )
                .unwrap();
            }
            if index == 4 {
                step(
                    &mut tx,
                    now,
                    TunnelMutation::Withdraw { route: ROUTE },
                    Some(seed),
                )
                .ok()
                .unwrap();
                row = state(&tx).unwrap();
                assert!(!serves(&row, ROUTE, row.connectors[1].node, now));
            }
            if index == 6 || index >= 7 {
                now += TUNNEL_CLEANUP_RECHECK + TUNNEL_STOP_GRACE;
            }
            let effect = row
                .next_effect(now)
                .unwrap_or_else(|| panic!("seed {seed}, effect {index}"));
            step(
                &mut tx,
                now,
                TunnelMutation::Begin {
                    expected_revision: row.revision,
                    effect: effect.clone(),
                    worker,
                },
                None,
            )
            .ok()
            .unwrap();
            let pending = state(&tx).unwrap();
            let mut result = provider.perform(&pending, &effect);
            if index == cut {
                let prior = worker;
                worker = SECOND;
                assert!(
                    step(
                        &mut tx,
                        now,
                        TunnelMutation::Resume {
                            expected_revision: pending.effect_number,
                            worker
                        },
                        None
                    )
                    .is_err()
                );
                now += TUNNEL_DISPATCH_SECONDS;
                step(
                    &mut tx,
                    now,
                    TunnelMutation::Resume {
                        expected_revision: pending.effect_number,
                        worker,
                    },
                    None,
                )
                .ok()
                .unwrap();
                assert!(
                    step(
                        &mut tx,
                        now,
                        TunnelMutation::Complete {
                            expected_revision: pending.effect_number,
                            worker: prior,
                            result: result.clone(),
                        },
                        None
                    )
                    .is_err()
                );
                result = provider.perform(&state(&tx).unwrap(), &effect);
            }
            step(
                &mut tx,
                now,
                TunnelMutation::Complete {
                    expected_revision: pending.effect_number,
                    worker,
                    result,
                },
                None,
            )
            .ok()
            .unwrap();
            now += 1;
        }
        let row = state(&tx).unwrap();
        assert_eq!(provider.creates, 1, "seed {seed}");
        assert_eq!(provider.foreign_cname, Some("foreign.example.com"));
        assert!(row.tunnel.is_none());
        assert!(row.publications.is_empty());
        assert!(row.connectors.is_empty());
        assert_eq!(
            tx.get(&RecordKey::HostnameOwner(NAME.into())).unwrap(),
            None
        );
    }
}

#[test]
fn tunnel_delegation_has_a_label_boundary_and_provider_scope_cannot_change() {
    let delegation = TunnelDelegation {
        project: PROJECT,
        name: "allowed.example.com".into(),
        suffix: true,
    };
    assert!(delegation.allows(PROJECT, "site.allowed.example.com"));
    assert!(!delegation.allows(PROJECT, "disallowed.example.com"));
    assert!(!delegation.allows(
        ProjectScope {
            project_id: Uuid::from_u128(27),
            ..PROJECT
        },
        "site.allowed.example.com"
    ));

    let mut tx = stored(50);
    let mut provider = state(&tx).unwrap().provider.unwrap();
    provider.key_revision = 2;
    provider.account.zone_id = "cccccccccccccccccccccccccccccccc".into();
    assert!(matches!(
        step(
            &mut tx,
            100,
            TunnelMutation::Configure {
                provider,
                expected_revision: 1
            },
            None
        ),
        Err(Failure::Rejected(ErrorCode::TunnelScopeChanged))
    ));
    assert!(matches!(
        step(&mut tx, 100, TunnelMutation::RemoveProvider, Some(1)),
        Err(Failure::Rejected(ErrorCode::TunnelProviderInUse))
    ));
}

#[test]
fn an_exact_delegation_reserves_the_hostname_for_its_project() {
    let mut tx = stored(41);
    let other = ProjectScope {
        project_id: Uuid::from_u128(27),
        ..PROJECT
    };
    for project in [PROJECT, other] {
        tx.put(
            RecordKey::Subject(Subject::Object(obj(
                Collection::Projects {
                    organisation_id: project.organisation_id,
                },
                project.project_id,
            ))),
            Record::Resource(Resource::Project(Project {
                id: project.project_id,
                project,
                name: "Fixture project".into(),
                created_at: 1,
                version: 1,
            })),
        )
        .unwrap();
    }
    let suffix = TunnelDelegation {
        project: PROJECT,
        name: "example.com".into(),
        suffix: true,
    };
    let exact = |name: &str| TunnelDelegation {
        project: other,
        name: name.into(),
        suffix: false,
    };
    let grant = |tx: &mut MemoryTransaction, delegation| {
        step(
            tx,
            100,
            TunnelMutation::Delegate {
                delegation,
                allowed: true,
            },
            None,
        )
    };
    assert!(grant(&mut tx, suffix).is_ok());
    assert!(matches!(
        grant(&mut tx, exact(NAME)),
        Err(Failure::Rejected(ErrorCode::TunnelDelegationConflict))
    ));
    let reserved = "reserved.example.com";
    assert!(grant(&mut tx, exact(reserved)).is_ok());
    assert!(matches!(
        grant(
            &mut tx,
            TunnelDelegation {
                project: PROJECT,
                ..exact(reserved)
            }
        ),
        Err(Failure::Rejected(ErrorCode::TunnelDelegationConflict))
    ));
    let row = state(&tx).unwrap();
    assert!(delegated(&row.delegations, other, reserved));
    assert!(!delegated(&row.delegations, PROJECT, reserved));
    assert!(delegated(&row.delegations, PROJECT, NAME));
}

#[test]
fn failed_dns_cleanup_does_not_delay_another_publication() {
    let tx = stored(41);
    let mut row = state(&tx).unwrap();
    let mut first = row.publications[0].clone();
    first.withdrawing_since = Some(100);
    first.dns_id = Some("previous".into());
    first.dns_target = Some(TUNNEL.into());
    let mut other = row.publications[0].clone();
    other.route.id = Uuid::from_u128(999);
    other.intent = Uuid::from_u128(998);
    other.hostname = "other.example.com".into();
    row.publications = vec![first.clone(), other.clone()];
    let handle = row.tunnel.as_mut().unwrap();
    handle.id = Some(TUNNEL.into());
    handle.token = Some(key());
    row.routes = row.desired_routes();
    row.connectors.push(TunnelConnector {
        node: NodeActor {
            node_id: FIRST,
            incarnation: 1,
        },
        until: 140,
        ready: true,
        stopping: false,
    });
    row.origin_reports.push(TunnelOriginReport {
        node: row.connectors[0].node,
        until: 140,
        origins: vec![other.intent],
    });
    let cleanup = TunnelEffect::RemoveDns {
        publication: first.intent,
    };
    assert_eq!(row.next_effect(101), Some(cleanup.clone()));
    row.effect = Some(cleanup.clone());
    complete(
        &tx,
        &mut row,
        &mut Plan::new(Applied::Empty),
        101,
        125,
        &TunnelEffectResult::Failed {
            reason: TunnelWait::ProviderOwnershipChanged,
            retry_at: 130,
        },
    )
    .ok()
    .unwrap();
    assert_eq!(row.publications[0].dns_id.as_deref(), Some("previous"));
    assert_eq!(
        row.next_effect(102),
        Some(TunnelEffect::EnsureDns {
            publication: other.intent
        }),
    );
    assert_eq!(row.next_effect(130), Some(cleanup.clone()));
    row.effect = Some(cleanup.clone());
    complete(
        &tx,
        &mut row,
        &mut Plan::new(Applied::Empty),
        130,
        154,
        &TunnelEffectResult::Failed {
            reason: TunnelWait::ProviderRateLimited,
            retry_at: u64::MAX,
        },
    )
    .ok()
    .unwrap();
    assert_eq!(row.issue, Some(TunnelWait::ProviderRateLimited));
    assert_eq!(row.next_effect(729), None);
    assert_eq!(row.next_effect(730), Some(cleanup));
}

#[test]
fn abandoning_a_provider_releases_the_hostname_and_discloses_possible_records() {
    let mut tx = stored(41);
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().id = Some(TUNNEL.into());
    row.publications[0].dns_target = Some(TUNNEL.into());
    row.effect = Some(TunnelEffect::EnsureDns {
        publication: INTENT,
    });
    tx.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)))
        .unwrap();
    assert!(matches!(
        step(&mut tx, 100, TunnelMutation::RemoveProvider, Some(1)),
        Err(Failure::Rejected(ErrorCode::TunnelProviderInUse))
    ));

    let command = TunnelMutation::AbandonProvider;
    assert!(matches!(
        step(&mut tx, 100, command.clone(), Some(2)),
        Err(Failure::Rejected(ErrorCode::VersionConflict))
    ));
    let body = CommandV2 {
        actor: Actor::Internal,
        at: 100,
        if_match: Some(1),
        operation: None,
        mutation: Mutation::Tunnel {
            command: command.clone(),
        },
    };
    let plan = prepare(&tx, &body, &command, &ports::FakeEndpoints::default())
        .ok()
        .unwrap();
    let Applied::AbandonedTunnel(receipt) = &plan.outcome else {
        panic!("missing cleanup receipt");
    };
    assert_eq!(receipt.tunnel_id.as_deref(), Some(TUNNEL));
    assert_eq!(
        receipt.records,
        [AbandonedTunnelRecord {
            hostname: NAME.into(),
            id: None,
            intent: INTENT,
        }]
    );
    write(&mut tx, plan);
    let row = state(&tx).unwrap();
    assert!(row.provider.is_none());
    assert!(row.publications.is_empty());
    assert!(row.next_effect(100).is_none());
    assert_eq!(
        tx.get(&RecordKey::HostnameOwner(NAME.into())).unwrap(),
        None
    );
    assert!(matches!(
        step(&mut tx, 100, TunnelMutation::RemoveProvider, Some(1)),
        Err(Failure::Rejected(ErrorCode::TunnelProviderMissing))
    ));
}

#[test]
fn a_missing_tunnel_is_recreated_and_its_dns_target_is_retained_for_cleanup() {
    let tx = stored(41);
    let mut row = state(&tx).unwrap();
    let handle = row.tunnel.as_mut().unwrap();
    handle.id = Some(TUNNEL.into());
    handle.token = Some(key());
    let item = &mut row.publications[0];
    item.dns_id = Some("old-record".into());
    row.effect = Some(TunnelEffect::SetRoutes {
        routes: row.desired_routes(),
    });
    complete(
        &tx,
        &mut row,
        &mut Plan::new(Applied::Empty),
        100,
        110,
        &TunnelEffectResult::MissingTunnel,
    )
    .ok()
    .unwrap();
    assert_eq!(row.next_effect(101), Some(TunnelEffect::EnsureTunnel));
    assert!(row.routes.is_empty());
    assert_eq!(row.publications[0].dns_target.as_deref(), Some(TUNNEL));
    assert_eq!(row.publications[0].dns_id.as_deref(), Some("old-record"));
}

#[test]
fn tunnel_claim_admission_distinguishes_inactive_ineligible_and_conflicting() {
    let assert_refusal = |outcome: Decision<()>, expected, title| {
        let Err(Failure::Rejected(code)) = outcome else {
            panic!("expected a tunnel publication refusal");
        };
        assert_eq!(code, expected);
        assert_eq!(code.title(), title);
    };
    let mut tx = stored(41);
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().token = Some(key());
    organisation(
        &mut tx,
        PROJECT.organisation_id,
        OrganisationState::Disabled,
    );
    assert_refusal(
        admit_claim(&tx, &row, PROJECT, 100),
        ErrorCode::TunnelOrganisationInactive,
        "The project's organisation is inactive. Ask an installation operator to reactivate it",
    );
    organisation(&mut tx, PROJECT.organisation_id, OrganisationState::Active);
    assert_refusal(
        admit_claim(&tx, &row, PROJECT, 100),
        ErrorCode::TunnelNoEligibleNode,
        "No eligible Linux ingress node can serve this organisation",
    );
    let actor = NodeActor {
        node_id: FIRST,
        incarnation: 1,
    };
    let mut node = crate::apply::cluster_tests::node(actor, false);
    node.inventory.platform = HostPlatform::Linux;
    node.cluster.state = NodeState::Active;
    node.cluster.roles.host.insert(HostRole::Ingress);
    node.cluster.tenancy = NodeTenancy::Dedicated {
        organisation_id: PROJECT.organisation_id,
    };
    tx.put(
        RecordKey::Subject(Subject::Object(obj(Collection::Nodes, FIRST))),
        Record::Resource(Resource::Node(node)),
    )
    .unwrap();
    row.connectors.push(TunnelConnector {
        node: actor,
        until: 150,
        ready: true,
        stopping: false,
    });
    let other = ProjectScope {
        organisation_id: SECOND,
        ..PROJECT
    };
    assert!(admit_claim(&tx, &row, PROJECT, 100).is_ok());
    organisation(&mut tx, other.organisation_id, OrganisationState::Active);
    let other_actor = NodeActor {
        node_id: Uuid::from_u128(22),
        incarnation: 1,
    };
    let mut node = crate::apply::cluster_tests::node(other_actor, false);
    node.inventory.platform = HostPlatform::Linux;
    node.cluster.state = NodeState::Active;
    node.cluster.roles.host.insert(HostRole::Ingress);
    node.cluster.tenancy = NodeTenancy::Dedicated {
        organisation_id: other.organisation_id,
    };
    tx.put(
        RecordKey::Subject(Subject::Object(obj(Collection::Nodes, other_actor.node_id))),
        Record::Resource(Resource::Node(node)),
    )
    .unwrap();
    assert!(admit_claim(&tx, &TunnelState::default(), other, 100).is_ok());
    assert_refusal(
        admit_claim(&tx, &row, other, 100),
        ErrorCode::TunnelConnectorConflict,
        "The connector nodes cannot serve this project alongside the published hostnames",
    );
    assert!(serves(&row, ROUTE, actor, 100));
}

#[test]
fn one_listening_node_cannot_cover_for_a_second_connector() {
    let tx = stored(41);
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().id = Some(TUNNEL.into());
    row.tunnel.as_mut().unwrap().token = Some(key());
    row.publications[0].dns_id = Some("owned".into());
    let mut other = row.publications[0].clone();
    other.intent = SECOND;
    other.hostname = "other.example.com".into();
    other.dns_id = None;
    row.publications.push(other);
    row.routes = row.desired_routes();
    row.connectors = [FIRST, SECOND]
        .map(|node_id| TunnelConnector {
            node: NodeActor {
                node_id,
                incarnation: 1,
            },
            until: 125,
            ready: true,
            stopping: false,
        })
        .to_vec();
    row.origin_reports = vec![
        TunnelOriginReport {
            node: row.connectors[0].node,
            until: 120,
            origins: vec![INTENT, SECOND],
        },
        TunnelOriginReport {
            node: row.connectors[1].node,
            until: 120,
            origins: vec![INTENT],
        },
    ];
    assert_eq!(
        route_status(&row, &row.publications[0], 102).reason,
        TunnelWait::Active
    );
    assert_eq!(
        row.next_effect(102),
        Some(TunnelEffect::EnsureDns {
            publication: SECOND
        })
    );
    row.origin_reports[0]
        .origins
        .retain(|origin| *origin != SECOND);
    assert_eq!(
        route_status(&row, &row.publications[1], 102).reason,
        TunnelWait::OriginPending
    );
    assert_eq!(row.next_effect(102), None);
    row.rotate_token = true;
    row.token_holders = vec![row.connectors[0].node];
    assert!(!row.can_deliver_token(row.connectors[1].node));
    assert_eq!(
        route_status(&row, &row.publications[0], 102).reason,
        TunnelWait::OnlyOneConnector
    );
    row.rotate_token = false;
    assert_eq!(
        route_status(&row, &row.publications[0], 120).reason,
        TunnelWait::OriginPending
    );
}

#[test]
fn a_removed_token_holder_schedules_rotation() {
    let mut tx = stored(41);
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().id = Some(TUNNEL.into());
    row.tunnel.as_mut().unwrap().token = Some(key());
    row.token_holders = vec![NodeActor {
        node_id: FIRST,
        incarnation: 1,
    }];
    tx.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)))
        .unwrap();
    maintain(&mut tx, 100).unwrap();
    let row = state(&tx).unwrap();
    assert!(row.rotate_token);
    assert_eq!(row.next_effect(100), Some(TunnelEffect::RotateToken));
    step(
        &mut tx,
        100,
        TunnelMutation::Begin {
            expected_revision: row.revision,
            effect: TunnelEffect::RotateToken,
            worker: SECOND,
        },
        None,
    )
    .ok()
    .unwrap();
    let revision = state(&tx).unwrap().effect_number;
    step(
        &mut tx,
        101,
        TunnelMutation::Complete {
            expected_revision: revision,
            worker: SECOND,
            result: TunnelEffectResult::Token { token: key() },
        },
        None,
    )
    .ok()
    .unwrap();
    assert_ne!(revision, 0);
    assert_eq!(state(&tx).unwrap().tunnel.unwrap().token_revision, revision);
}

fn attached_origins() -> (MemoryTransaction, IngressHost, ports::FakeEndpoints) {
    use crate::network::testing::{NetworkBuilder, candidate};

    let mut tx = stored(41);
    let node = NodeActor {
        node_id: FIRST,
        incarnation: 1,
    };
    let host = IngressHost {
        actor: node,
        identity_revision: 1,
        live: true,
        tenancy: NodeTenancy::Dedicated {
            organisation_id: PROJECT.organisation_id,
        },
        control: false,
        active: true,
        excluded: false,
    };
    let other_route = Object {
        id: SECOND,
        ..ROUTE
    };
    let other = "other.example.com";
    let mut plan = Plan::new(Applied::Empty);
    hostname::create_tunnel(&tx, &mut plan, other_route, 1, other.into(), 42)
        .ok()
        .unwrap();
    let service = Uuid::from_u128(14);
    let replica = Uuid::from_u128(15);
    let network = NetworkBuilder::new(0)
        .slice(0, node, 1)
        .member(node, ROUTE.id, 2)
        .member(node, other_route.id, 3)
        .member(node, replica, 4)
        .build();
    plan.stage(records::stage_project_network(
        PROJECT,
        Some(network.clone()),
    ));
    write(&mut tx, plan);
    for (route, name, generation) in [(ROUTE, NAME, 1), (other_route, other, 2)] {
        let mut claim = hostname::claim(&tx, route).unwrap().unwrap();
        claim.nodes.push(HostnameNode {
            node,
            ready: false,
            withdrawn: false,
            grant_deadline: None,
            attachment: Some(HostnameAttachment {
                assignment_id: route.id,
                address: network.address(node, route.id).unwrap(),
                slice_generation: 1,
            }),
            attachment_issue: None,
        });
        tx.put(
            RecordKey::HostnameClaim(route),
            Record::HostnameClaim(Box::new(claim)),
        )
        .unwrap();
        // The second route was edited after its claim. Its source is still
        // reserved but it has no usable replicas under that generation.
        tx.put(
            RecordKey::Subject(Subject::Object(route)),
            Record::Resource(Resource::Permanent(Box::new(PermanentResource {
                id: route.id,
                project: PROJECT,
                spec: PermanentSpec {
                    schema_version: 1,
                    name: name.into(),
                    workload: PermanentConfig::Route(RouteSpec {
                        listener: RouteListener::Https {
                            hostname: name.into(),
                            redirect_http: None,
                        },
                        backend: RouteBackend::Service {
                            service_id: service,
                            port: "http".into(),
                        },
                        audience: RouteAudience::Public,
                    }),
                },
                version: generation,
                generation,
                state: PermanentState::Desired,
                managed_by: PermanentManager::Direct,
                drift: None,
                observed: Vec::new(),
                conditions: Vec::new(),
                replica_steps: Vec::new(),
                ingress_routes: Vec::new(),
            }))),
        )
        .unwrap();
    }
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().token = Some(key());
    let mut publication = row.publications[0].clone();
    publication.route = other_route;
    publication.hostname = other.into();
    publication.generation = 42;
    publication.intent = SECOND;
    row.publications.push(publication);
    row.connectors.push(TunnelConnector {
        node,
        until: 125,
        ready: true,
        stopping: false,
    });
    tx.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)))
        .unwrap();
    let endpoints = ports::FakeEndpoints {
        port: Some(8080),
        ready: vec![candidate(node, replica, service, 0)],
    };
    (tx, host, endpoints)
}

#[test]
fn an_ineligible_connector_cannot_receive_attached_origins() {
    let (tx, mut host, endpoints) = attached_origins();
    let origins = |host: &IngressHost| {
        project(
            &tx,
            &mut Plan::new(Applied::Empty),
            host,
            90,
            115,
            Some(true),
            &[(41, IngressRuntimeState::Listening)].into(),
            &endpoints,
        )
        .ok()
        .flatten()
        .unwrap()
        .origins
    };
    assert_eq!(origins(&host).len(), 2);
    host.tenancy = NodeTenancy::Dedicated {
        organisation_id: Uuid::from_u128(999),
    };
    assert!(origins(&host).is_empty());
}

#[test]
fn one_unhealthy_hostname_does_not_stop_its_connectors_other_origin() {
    let (tx, host, endpoints) = attached_origins();
    let grant = |healthy, unhealthy| {
        project(
            &tx,
            &mut Plan::new(Applied::Empty),
            &host,
            90,
            115,
            Some(true),
            &[(41, healthy), (42, unhealthy)].into(),
            &endpoints,
        )
        .ok()
        .flatten()
        .unwrap()
    };
    use IngressRuntimeState::{ListenerPending, Listening, NoReadyReplica};
    let with_unhealthy_origin = grant(Listening, NoReadyReplica);
    let [healthy, unhealthy] = with_unhealthy_origin.origins.as_slice() else {
        panic!("one healthy origin and one unhealthy origin");
    };
    assert!(!healthy.upstream.backends.is_empty());
    assert!(unhealthy.upstream.backends.is_empty());
    assert!(with_unhealthy_origin.connect);
    assert!(grant(Listening, ListenerPending).connect);
    assert!(!grant(ListenerPending, ListenerPending).connect);
}

#[test]
fn a_fenced_connector_leaves_the_survivor_serving_until_its_lease_ends() {
    let mut tx = stored(41);
    tx.put(RecordKey::IngressSequence, Record::ExecutionRevision(41))
        .unwrap();
    let nodes = [FIRST, SECOND].map(|node_id| NodeActor {
        node_id,
        incarnation: 1,
    });
    for actor in nodes {
        let mut node = crate::apply::cluster_tests::node(actor, false);
        node.inventory.platform = HostPlatform::Linux;
        node.cluster.state = NodeState::Active;
        node.cluster.roles.host.insert(HostRole::Ingress);
        node.cluster.tenancy = NodeTenancy::Dedicated {
            organisation_id: PROJECT.organisation_id,
        };
        tx.put(
            RecordKey::Subject(Subject::Object(obj(Collection::Nodes, actor.node_id))),
            Record::Resource(Resource::Node(node)),
        )
        .unwrap();
        tx.put(
            RecordKey::TunnelPlatform(actor),
            Record::ExecutionRevision(130),
        )
        .unwrap();
    }
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().id = Some(TUNNEL.into());
    row.tunnel.as_mut().unwrap().token = Some(key());
    row.token_holders = nodes.to_vec();
    let revision = row.revision;
    tx.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)))
        .unwrap();
    step(
        &mut tx,
        100,
        TunnelMutation::Assign {
            expected_revision: revision,
            nodes: nodes.to_vec(),
        },
        None,
    )
    .ok()
    .unwrap();
    let [failed, survivor] = nodes;
    let survivor_host = ports::find_ingress_host(&tx, survivor.node_id)
        .unwrap()
        .unwrap();
    assert!(matches!(
        project(
            &tx,
            &mut Plan::new(Applied::Empty),
            &survivor_host,
            100 + TUNNEL_CONNECTOR_LEASE_SECONDS,
            200,
            Some(true),
            &[(41, IngressRuntimeState::Listening)].into(),
            &ports::FakeEndpoints::default(),
        ),
        Ok(None)
    ));
    let mut serving = Plan::new(Applied::Empty);
    hostname::https::authorize(&tx, &mut serving, ROUTE, failed, 100, 125)
        .ok()
        .unwrap();
    write(&mut tx, serving);
    let mut fence = Plan::new(Applied::Empty);
    crate::apply::network::fence_node(&mut fence, &tx, failed, CommandRules::CURRENT).unwrap();
    write(&mut tx, fence);
    assert!(matches!(
        tx.get(&RecordKey::TunnelPlatform(failed)).unwrap(),
        None | Some(Record::Pruned)
    ));
    assert!(tx.get(&RecordKey::IngressFence(failed)).unwrap().is_some());

    let host = ports::find_ingress_host(&tx, failed.node_id)
        .unwrap()
        .unwrap();
    assert!(matches!(
        project(
            &tx,
            &mut Plan::new(Applied::Empty),
            &host,
            101,
            125,
            Some(true),
            &Default::default(),
            &ports::FakeEndpoints::default(),
        ),
        Ok(None)
    ));
    maintain(&mut tx, 101).unwrap();
    let mut row = state(&tx).unwrap();
    assert!(row.rotate_token);
    assert!(assign(&tx, &mut row, 101, &nodes).is_err());
    assign(&tx, &mut row, 101, &[survivor]).ok().unwrap();
    assert!(row.can_deliver_token(survivor));
    assert!(!serves(&row, ROUTE, failed, 101));
    let until = 101 + TUNNEL_CONNECTOR_LEASE_SECONDS;
    assert!(serves(&row, ROUTE, survivor, until - 1));
    assert!(!serves(&row, ROUTE, survivor, until));
    let withdrawn = |tx: &MemoryTransaction| {
        hostname::claim(tx, ROUTE)
            .unwrap()
            .unwrap()
            .nodes
            .iter()
            .find(|binding| binding.node == failed)
            .is_none_or(|binding| binding.withdrawn)
    };
    assert!(!withdrawn(&tx));
    maintain(&mut tx, 124).unwrap();
    assert!(!withdrawn(&tx));
    maintain(&mut tx, 125).unwrap();
    assert!(withdrawn(&tx));
}

#[test]
fn an_inactive_organisation_releases_the_connector_from_serving_its_names() {
    let mut tx = stored(41);
    let mut row = state(&tx).unwrap();
    row.tunnel.as_mut().unwrap().token = Some(key());
    let node = NodeActor {
        node_id: FIRST,
        incarnation: 1,
    };
    row.connectors.push(TunnelConnector {
        node,
        until: 150,
        ready: true,
        stopping: false,
    });
    assert!(serves(&row, ROUTE, node, 100));
    tx.put(RecordKey::TunnelState, Record::TunnelState(Box::new(row)))
        .unwrap();
    organisation(
        &mut tx,
        PROJECT.organisation_id,
        OrganisationState::Disabled,
    );
    maintain(&mut tx, 101).unwrap();
    let row = state(&tx).unwrap();
    assert_eq!(row.publications[0].withdrawing_since, Some(101));
    assert!(!serves(&row, ROUTE, node, 101));
    assert!(row.desired_routes().is_empty());
}

#[test]
fn a_dns_conflict_drops_only_that_origin_and_retries_slowly() {
    let tx = stored(41);
    let mut row = state(&tx).unwrap();
    let handle = row.tunnel.as_mut().unwrap();
    handle.id = Some(TUNNEL.into());
    handle.token = Some(key());
    row.effect = Some(TunnelEffect::EnsureDns {
        publication: INTENT,
    });
    complete(
        &tx,
        &mut row,
        &mut Plan::new(Applied::Empty),
        100,
        130,
        &TunnelEffectResult::Failed {
            reason: TunnelWait::DnsOccupied,
            retry_at: 101,
        },
    )
    .ok()
    .unwrap();
    assert_eq!(
        route_status(&row, &row.publications[0], 102).reason,
        TunnelWait::DnsOccupied
    );
    assert!(row.desired_routes().is_empty());
    assert_eq!(row.next_effect(159), None);
    assert_eq!(
        row.next_effect(160),
        Some(TunnelEffect::EnsureDns {
            publication: INTENT
        })
    );
}
