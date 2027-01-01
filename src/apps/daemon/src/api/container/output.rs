use crate::api::*;
use crate::container_output::{Read, Relay, RelayFailure, ReplicaOutput, Slot, Tail};
use std::collections::BTreeMap;
use tokio::sync::SemaphorePermit;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    LastExit,
    Running,
}

#[derive(Deserialize)]
struct Options {
    output: Option<Mode>,
}

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    object: Object,
    query: Option<&str>,
) -> ApiResult<Response> {
    let Options { output } = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let Some(output) = output else {
        let mut service = read(state, actor, QueryKind::Get(Subject::Object(object))).await?;
        explain_renewal(state, &mut service).await;
        return resource_response(StatusCode::OK, Resource::Permanent(service), None);
    };
    let service = read(state, actor, QueryKind::ServiceOutput(object)).await?;
    let (mut service, mut tails, _permit) = gather(state, actor, object, service, |slot| {
        Some(Read {
            slot,
            prefer_exit: matches!(output, Mode::LastExit),
            log: None,
        })
    })
    .await?;
    explain_renewal(state, &mut service).await;
    // Before the escaping, which leaves one line without any breaks.
    let unwritable = super::unwritable::folders(&tails);
    for entry in &mut tails {
        entry.tail.escape_controls();
    }
    let version = service.version;
    let mut body = Resource::Permanent(service)
        .api_body()
        .map_err(|_| ErrorCode::Internal)?;
    if !unwritable.is_empty() {
        body["unwritableFolders"] = unwritable.into();
    }
    body["replicaOutput"] = serde_json::to_value(tails).map_err(|_| ErrorCode::Internal)?;
    let mut response = Json(body).into_response();
    set_etag(&mut response, version);
    Ok(response)
}

pub(in crate::api) async fn explain_renewal<S: Store>(
    state: &State<S>,
    service: &mut PermanentResource,
) {
    if !waiting_for_renewal(service) && !has_running_renewable_work(service) {
        return;
    }
    if let Some(probe) = state.diagnostics.as_ref().and_then(|d| d.container_renewal) {
        if let Some(report) = probe(&state.store).await.ok().flatten() {
            mark_renewal_problem(service, report.status, report.leader);
        }
    }
}

fn running_replicas(service: &PermanentResource) -> usize {
    service
        .observed
        .iter()
        .filter(|copy| copy.generation == service.generation && copy.state == ReplicaState::Ready)
        .count()
}

fn changing_copies(service: &PermanentResource) -> bool {
    service
        .conditions
        .iter()
        .any(|condition| condition.kind == PermanentConditionType::Changing)
}

fn has_running_renewable_work(service: &PermanentResource) -> bool {
    service.state == PermanentState::Desired
        && matches!(
            service.spec.workload,
            PermanentConfig::Service(_) | PermanentConfig::Vm(_)
        )
        && !service.spec.stopped()
        && (running_replicas(service) != 0
            || (changing_copies(service)
                && service
                    .observed
                    .iter()
                    .any(|copy| copy.state == ReplicaState::Ready)))
}

fn waiting_for_renewal(service: &PermanentResource) -> bool {
    if service.state != PermanentState::Desired
        || service
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::PlacementBlocked)
    {
        return false;
    }
    let PermanentConfig::Service(config) = &service.spec.workload else {
        return false;
    };
    !config.stopped && running_replicas(service) < usize::from(config.replicas)
}

fn mark_renewal_problem(
    service: &mut PermanentResource,
    status: canaveral_store::replication::OrdinaryRenewalStatus,
    leader: Option<uuid::Uuid>,
) {
    use canaveral_store::replication::OrdinaryRenewalStatus;
    let Some((reason, message)) = crate::container_renewal_problem(status) else {
        return;
    };
    let waiting = waiting_for_renewal(service);
    // A rollout can be waiting for its first new copy while the older copies
    // still depend on renewal. Keep the live warning beside its change status.
    let kind = if status == OrdinaryRenewalStatus::Disabled
        && has_running_renewable_work(service)
        && (!waiting || changing_copies(service))
    {
        PermanentConditionType::RenewalUnavailable
    } else if waiting {
        PermanentConditionType::PlacementBlocked
    } else {
        return;
    };
    let mut condition = kind.condition();
    condition.reason = reason.into();
    condition.message = Some(crate::renewal_problem_message(reason, message, leader));
    service.conditions.insert(0, condition);
}

/// What the nodes of `service` answer to the reads that `request` makes for
/// its replicas, with the service as it is after they answered. Keep the
/// admission permit until the JSON response has been constructed.
pub(super) async fn gather<S: Store>(
    state: &State<S>,
    actor: Actor,
    object: Object,
    mut service: Box<PermanentResource>,
    request: impl Fn(Slot) -> Option<Read>,
) -> ApiResult<(
    Box<PermanentResource>,
    Vec<ReplicaOutput>,
    Option<SemaphorePermit<'_>>,
)> {
    let relay = state.diagnostics.as_ref().and_then(|d| d.output.as_deref());
    let mut tails = unavailable(&service);
    let permit = relay.and_then(|relay| relay.admission.try_acquire().ok());
    if relay.is_some() && permit.is_none() {
        for entry in &mut tails {
            if matches!(entry.tail, Tail::HostUnreachable) {
                entry.tail = Tail::OutputBusy;
            }
        }
    }
    if let (Some(relay), Some(_)) = (relay, &permit) {
        let (fetched, routes) = tokio::time::timeout(
            std::time::Duration::from_secs(6),
            fetch(state, relay, object, &service, request),
        )
        .await
        .unwrap_or_else(|_| (unavailable(&service), BTreeMap::new()));
        if fetched.iter().any(|entry| {
            matches!(
                entry.tail,
                Tail::Running { .. } | Tail::Exited { .. } | Tail::Log { .. }
            )
        }) {
            // A revocation or deletion while the host was answering must
            // take effect before any bytes are returned.
            let latest = read(state, actor, QueryKind::ServiceOutput(object)).await?;
            tails = if latest.state == service.state
                && latest.generation == service.generation
                && latest.replica_steps == service.replica_steps
                && placement_routes(state, object, &latest).await == routes
            {
                fetched
            } else {
                unavailable(&latest)
            };
            service = latest;
        } else {
            tails = fetched;
        }
    }
    Ok((service, tails, permit))
}

/// The service under `kind`, which names the access the caller needs.
pub(super) async fn read<S: Store>(
    state: &State<S>,
    actor: Actor,
    kind: QueryKind,
) -> ApiResult<Box<PermanentResource>> {
    match state.read(actor, kind).await?.value {
        View::Resource(Resource::Permanent(service)) => Ok(service),
        _ => Err(ErrorCode::Internal.into()),
    }
}

fn unavailable(service: &PermanentResource) -> Vec<ReplicaOutput> {
    service
        .replica_steps
        .iter()
        .map(|step| ReplicaOutput {
            replica: step.replica,
            tail: match step.remote_placement {
                RemotePlacementStep::Placed { .. } => Tail::HostUnreachable,
                _ => Tail::TailGone,
            },
        })
        .collect()
}

pub(super) type Routes = BTreeMap<u16, (NodeActor, Slot)>;

/// This node as it reads what control knows of a service. The caller has to
/// be allowed first.
pub(super) async fn control<S: Store>(state: &State<S>) -> Option<Actor> {
    let node_id = state.diagnostics.as_ref()?.node_id;
    let local = QueryKind::LocalNode { node_id };
    let View::Resource(Resource::Node(local)) =
        state.read(Actor::Internal, local).await.ok()?.value
    else {
        return None;
    };
    Some(Actor::Node(NodeActor {
        node_id,
        incarnation: local.cluster.incarnation,
    }))
}

pub(super) async fn placement_routes<S: Store>(
    state: &State<S>,
    object: Object,
    service: &PermanentResource,
) -> Routes {
    if service
        .replica_steps
        .iter()
        .all(|step| !matches!(step.remote_placement, RemotePlacementStep::Placed { .. }))
    {
        return BTreeMap::new();
    }
    let Some(control) = control(state).await else {
        return BTreeMap::new();
    };
    let mut routes = BTreeMap::new();
    for step in &service.replica_steps {
        let RemotePlacementStep::Placed { node_id } = step.remote_placement else {
            continue;
        };
        let Ok(current) = state
            .read(
                control,
                QueryKind::PermanentExecution {
                    object,
                    replica: step.replica,
                },
            )
            .await
        else {
            continue;
        };
        let View::PermanentExecution(view) = current.value else {
            continue;
        };
        let Some(held) = view.reservation.filter(|held| {
            held.node.node_id == node_id && held.generation == view.resource.generation
        }) else {
            continue;
        };
        let Some(reservation_revision) = view.reservation_revision else {
            continue;
        };
        routes.insert(
            step.replica,
            (
                held.node,
                Slot {
                    object,
                    generation: held.generation,
                    replica: step.replica,
                    reservation_revision,
                },
            ),
        );
    }
    routes
}

async fn fetch<S: Store>(
    state: &State<S>,
    relay: &Relay,
    object: Object,
    service: &PermanentResource,
    request: impl Fn(Slot) -> Option<Read>,
) -> (Vec<ReplicaOutput>, Routes) {
    let mut outputs = unavailable(service);
    let routes = placement_routes(state, object, service).await;
    let mut requests = BTreeMap::<NodeActor, Vec<Read>>::new();
    for &(node, slot) in routes.values() {
        if let Some(read) = request(slot) {
            requests.entry(node).or_default().push(read);
        }
    }
    let gathered =
        futures_util::future::join_all(requests.into_iter().map(|(node, reads)| async move {
            let replicas: Vec<_> = reads.iter().map(|read| read.slot.replica).collect();
            let tails = match relay.read(node, reads).await {
                Ok(tails) => tails,
                Err(RelayFailure::Busy) => replicas.iter().map(|_| Tail::OutputBusy).collect(),
                Err(RelayFailure::Outdated) => {
                    replicas.iter().map(|_| Tail::HostOutdated).collect()
                }
                Err(RelayFailure::Unreachable) => return None,
            };
            Some(replicas.into_iter().zip(tails))
        }))
        .await;
    for (replica, tail) in gathered.into_iter().flatten().flatten() {
        if let Some(output) = outputs.iter_mut().find(|output| output.replica == replica) {
            output.tail = tail;
        }
    }
    (outputs, routes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ForeignService {
        object: Object,
        reads: AtomicUsize,
    }

    impl Store for ForeignService {
        async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            assert!(matches!(query.actor, Actor::Anonymous));
            assert!(
                matches!(query.kind, QueryKind::Get(Subject::Object(object)) | QueryKind::ServiceOutput(object) if object == self.object)
            );
            Ok(Err(ErrorCode::Unauthenticated))
        }

        async fn propose(&self, _: Command) -> StorageResult<Outcome> {
            panic!("reading output must not propose a command")
        }

        async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
            panic!("reading output must not use the change log")
        }
    }

    #[tokio::test]
    async fn output_passes_the_callers_identity_and_exact_scope_to_service_authorization() {
        let object = Object {
            id: Uuid::from_u128(1),
            collection: Collection::Permanent {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                resource_kind: PermanentKind::Service,
            },
        };
        let state = build_state(
            Arc::new(ForeignService {
                object,
                reads: AtomicUsize::default(),
            }),
            ApiConfig {
                origin: "http://127.0.0.1".into(),
                secure: false,
                limits: Limits::default(),
                change_signal: ChangeSignal::default(),
            },
            None,
            None,
        )
        .await
        .unwrap();
        for query in [None, Some("output=running")] {
            let result = get(&state, Actor::Anonymous, object, query).await;
            assert_eq!(result.err().unwrap().0, ErrorCode::Unauthenticated);
        }
        assert_eq!(state.store.reads.load(Ordering::Relaxed), 2);
    }

    struct PlacedService {
        object: Object,
        service: PermanentResource,
        reader: Actor,
        controller: NodeActor,
        host: NodeActor,
        revoked: std::sync::atomic::AtomicBool,
        changed: AtomicUsize,
    }

    impl Store for PlacedService {
        async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
            let change = self.changed.load(Ordering::Relaxed);
            let mut service = self.service.clone();
            if change == 1 {
                service.generation += 1;
            }
            if change == 2 {
                service.replica_steps[0].remote_placement = RemotePlacementStep::Pending;
            }
            let resource = || Resource::Permanent(Box::new(service.clone()));
            let value = match query.kind {
                QueryKind::Get(Subject::Object(object)) | QueryKind::ServiceOutput(object) => {
                    assert_eq!((query.actor, object), (self.reader, self.object));
                    if self.revoked.load(Ordering::Relaxed) {
                        return Ok(Err(ErrorCode::NotFound));
                    }
                    View::Resource(resource())
                }
                QueryKind::LocalNode { node_id } => {
                    assert_eq!(
                        (query.actor, node_id),
                        (Actor::Internal, self.controller.node_id)
                    );
                    View::Resource(Resource::Node(Node {
                        id: node_id,
                        name: "controller".into(),
                        created_at: 0,
                        version: 1,
                        inventory: serde_json::from_value(json!({
                            "platform": "linux", "architecture": "aarch64",
                            "logicalCpus": 4, "memoryBytes": 1024, "reportedAt": 0
                        }))
                        .unwrap(),
                        cluster: Box::new(NodeCluster {
                            incarnation: self.controller.incarnation,
                            ..Default::default()
                        }),
                    }))
                }
                QueryKind::PermanentExecution { object, replica } => {
                    assert_eq!(
                        (query.actor, object, replica),
                        (Actor::Node(self.controller), self.object, 0)
                    );
                    View::PermanentExecution(Box::new(PermanentExecution {
                        resource: service.clone(),
                        permit: None,
                        runnable: false,
                        reservation: Some(PermanentReservation {
                            object,
                            replica,
                            generation: service.generation,
                            node: self.host,
                        }),
                        reservation_revision: Some(if change == 3 { 2 } else { 1 }),
                        protection: PermanentProtection::Local,
                        runs: Vec::new(),
                        restart_blocked: true,
                        stranded: false,
                        restart_reserved: true,
                        resolves_images: true,
                        refresh_service_readiness: false,
                        retiring_replica: None,
                        standin: false,
                        withdrawn: false,
                        restart_due: false,
                        drained: false,
                        runtime_missing: false,
                        granted_volumes: vec![],
                        volumes: VolumeRequirements {
                            node: None,
                            access: VolumeAccess::Ready,
                        },
                    }))
                }
                _ => panic!("unexpected output query"),
            };
            Ok(Ok(Versioned {
                cursor: Cursor(0),
                value,
            }))
        }

        async fn propose(&self, _: Command) -> StorageResult<Outcome> {
            panic!("reading output must not propose a command")
        }

        async fn changes(&self, _: Scope, _: Cursor) -> ReadResult<Batch> {
            panic!("reading output must not use the change log")
        }
    }

    struct Placed {
        store: Arc<PlacedService>,
        relay: Arc<Relay>,
        state: Arc<State<PlacedService>>,
    }

    #[tokio::test]
    async fn service_show_explains_disabled_container_renewal() {
        let fixture = placed(None).await;
        let mut service = fixture.state.store.service.clone();
        let original = service.conditions.clone();
        mark_renewal_problem(
            &mut service,
            canaveral_store::replication::OrdinaryRenewalStatus::Enabled,
            None,
        );
        assert_eq!(service.conditions, original);
        mark_renewal_problem(
            &mut service,
            canaveral_store::replication::OrdinaryRenewalStatus::Disabled,
            None,
        );
        assert_eq!(service.conditions[0].reason, "ordinary_renewal_disabled");
        assert_eq!(
            service.conditions[0].message.as_deref(),
            Some(crate::CONTAINER_RENEWAL_DISABLED)
        );
    }

    #[tokio::test]
    async fn a_running_service_names_the_leader_that_disabled_renewal() {
        let fixture = placed(None).await;
        let mut service = fixture.state.store.service.clone();
        let PermanentConfig::Service(config) = &service.spec.workload else {
            panic!("expected a service");
        };
        service.observed = (0..config.replicas)
            .map(|replica| ReplicaReport {
                permit_id: 1,
                replica,
                generation: service.generation,
                sequence: 1,
                state: ReplicaState::Ready,
                exits: 0,
                restarts: 0,
                stop_evidence: None,
            })
            .collect();
        let leader = Uuid::from_u128(42);
        mark_renewal_problem(
            &mut service,
            canaveral_store::replication::OrdinaryRenewalStatus::Disabled,
            Some(leader),
        );
        let condition = &service.conditions[0];
        assert_eq!(condition.kind, PermanentConditionType::RenewalUnavailable);
        assert!(
            condition
                .message
                .as_deref()
                .unwrap()
                .contains(&leader.to_string())
        );
    }

    #[tokio::test]
    async fn a_service_replacing_running_copies_keeps_its_renewal_warning() {
        let fixture = placed(None).await;
        let mut service = fixture.state.store.service.clone();
        service.observed = vec![ReplicaReport {
            permit_id: 1,
            replica: 0,
            generation: service.generation,
            sequence: 1,
            state: ReplicaState::Ready,
            exits: 0,
            restarts: 0,
            stop_evidence: None,
        }];
        service.generation += 1;
        let changing = PermanentConditionType::Changing.condition();
        service.conditions.push(changing.clone());
        mark_renewal_problem(
            &mut service,
            canaveral_store::replication::OrdinaryRenewalStatus::Disabled,
            Some(Uuid::from_u128(42)),
        );
        assert_eq!(
            service.conditions[0].kind,
            PermanentConditionType::RenewalUnavailable
        );
        assert!(service.conditions.contains(&changing));
    }

    #[tokio::test]
    async fn service_show_explains_standalone_control_and_the_automatic_rollout() {
        use canaveral_store::replication::OrdinaryRenewalStatus;
        for (status, reason) in [
            (
                OrdinaryRenewalStatus::RequiresReplication,
                "ordinary_renewal_requires_replication",
            ),
            (
                OrdinaryRenewalStatus::WaitingForVoters,
                "ordinary_renewal_waiting_for_voters",
            ),
        ] {
            let fixture = placed(None).await;
            let mut shown = fixture.state.store.service.clone();
            mark_renewal_problem(&mut shown, status, None);
            assert_eq!(shown.conditions[0].reason, reason);
            assert!(shown.conditions[0].message.is_some());
        }
    }

    #[tokio::test]
    async fn service_show_uses_the_leader_mode_without_hiding_capacity() {
        for existing_reason in [None, Some("no_eligible_host")] {
            let mut fixture = placed(existing_reason).await;
            let state = Arc::get_mut(&mut fixture.state).unwrap();
            state.diagnostics.as_mut().unwrap().container_renewal = Some(|_| {
                Box::pin(async {
                    Ok(Some(canaveral_store::replication::LeaderOrdinaryRenewal {
                        status: canaveral_store::replication::OrdinaryRenewalStatus::Disabled,
                        leader: Some(Uuid::from_u128(42)),
                    }))
                })
            });
            let response = get(state, state.store.reader, state.store.object, None)
                .await
                .unwrap();
            let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let reason = existing_reason.unwrap_or("ordinary_renewal_disabled");
            assert_eq!(body["conditions"][0]["reason"], reason);
            assert_eq!(body["conditions"].as_array().unwrap().len(), 1);
        }
    }

    async fn placed(block_reason: Option<&str>) -> Placed {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
        };
        let object = Object {
            collection: Collection::Permanent {
                project,
                resource_kind: PermanentKind::Service,
            },
            id: Uuid::from_u128(3),
        };
        let controller = NodeActor {
            node_id: Uuid::from_u128(4),
            incarnation: 2,
        };
        let host = NodeActor {
            node_id: Uuid::from_u128(5),
            incarnation: 3,
        };
        let reader = Actor::ProjectKey(
            serde_json::from_value(serde_json::to_value([12; 32]).unwrap()).unwrap(),
        );
        let store = Arc::new(PlacedService {
            object,
            reader,
            controller,
            host,
            revoked: false.into(),
            changed: AtomicUsize::default(),
            service: PermanentResource {
                ingress_routes: vec![],
                id: object.id,
                project,
                version: 1,
                generation: 1,
                state: PermanentState::Desired,
                managed_by: PermanentManager::Direct,
                drift: None,
                observed: vec![],
                conditions: block_reason
                    .into_iter()
                    .map(|reason| {
                        let mut condition = PermanentConditionType::PlacementBlocked.condition();
                        condition.reason = reason.into();
                        condition
                    })
                    .collect(),
                spec: PermanentSpec {
                    schema_version: 1,
                    name: "service".into(),
                    workload: PermanentConfig::Service(ServiceSpec {
                        architecture: "aarch64".into(),
                        replicas: 1,
                        containers: vec![],
                        engine: None,
                        stopped: false,
                        internet_access: false,
                    }),
                },
                replica_steps: vec![ReplicaSteps {
                    replica: 0,
                    remote_placement: RemotePlacementStep::Placed {
                        node_id: host.node_id,
                    },
                }],
            },
        });
        let relay = Arc::<Relay>::default();
        let state = build_state(
            store.clone(),
            ApiConfig {
                origin: "http://127.0.0.1".into(),
                secure: false,
                limits: Limits::default(),
                change_signal: ChangeSignal::default(),
            },
            None,
            Some(Diagnostics {
                container_renewal: None,
                incarnation: controller.incarnation,
                hostname_resolver: Arc::new(crate::api::hostname::SystemResolver),
                tunnel_credentials: None,
                acme_directory: crate::acme::Directory::default(),
                enrolment_address: None,
                node_id: controller.node_id,
                started: std::time::Instant::now(),
                host_enabled: false,
                health: |_| Box::pin(async { Err(StoreError::Unavailable) }),
                join_material: None,
                control_set: None,
                membership: None,
                output: Some(relay.clone()),
                clients: None,
                client_history: None,
                secrets: None,
                metrics: Arc::default(),
                systems: Arc::default(),
                offers: Arc::default(),
                images: None,
                models: None,
            }),
        )
        .await
        .unwrap();
        Placed {
            store,
            relay,
            state,
        }
    }

    /// Also the proof that no tail bytes reach state (D44): the handler runs
    /// against a store that panics on any proposal or change-log use, while a
    /// tail crosses the relay and comes back to the reader.
    #[tokio::test(start_paused = true)]
    async fn relay_returns_only_scoped_tail_after_rechecking_the_grant() {
        let Placed {
            store,
            relay,
            state,
        } = placed(None).await;
        let (object, reader, host) = (store.object, store.reader, store.host);
        for (revoke, change) in [(false, 0), (true, 0), (false, 1), (false, 2), (false, 3)] {
            store.changed.store(0, Ordering::Relaxed);
            store.revoked.store(false, Ordering::Relaxed);
            let (response, ()) =
                tokio::join!(get(&state, reader, object, Some("output=running")), async {
                    let job = relay
                        .take(host, true, crate::container_output::POLL_WAIT)
                        .await
                        .expect("routed host read");
                    assert!(!job.reads[0].prefer_exit);
                    assert_eq!(
                        job.reads[0].slot,
                        Slot {
                            object,
                            replica: 0,
                            reservation_revision: 1,
                            generation: 1
                        }
                    );
                    store.revoked.store(revoke, Ordering::Relaxed);
                    store.changed.store(change, Ordering::Relaxed);
                    job.answer
                        .send(Ok(vec![Tail::Running {
                            members: vec![canaveral_container::MemberOutput {
                                member: "web".into(),
                                stdout: canaveral_container::StreamTail {
                                    text: String::new(),
                                    truncated: false,
                                },
                                stderr: canaveral_container::StreamTail {
                                    text: "\x1b[2Jruntime error".into(),
                                    truncated: false,
                                },
                            }],
                        }]))
                        .ok()
                        .unwrap();
                });
            if revoke {
                assert_eq!(response.err().unwrap().0, ErrorCode::NotFound);
            } else {
                let response = response.unwrap();
                let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if change != 0 {
                    assert_eq!(
                        value["replicaOutput"][0]["state"],
                        if change == 2 {
                            "tail_gone"
                        } else {
                            "host_unreachable"
                        }
                    );
                    assert!(value["replicaOutput"][0].get("members").is_none());
                    continue;
                }
                assert_eq!(value["replicaOutput"][0]["state"], "running");
                assert_eq!(
                    value["replicaOutput"][0]["members"][0]["stderr"]["text"],
                    "\\u{1b}[2Jruntime error"
                );
            }
        }
        store.revoked.store(false, Ordering::Relaxed);
        store.changed.store(0, Ordering::Relaxed);
        let response = get(&state, reader, object, None).await.unwrap();
        let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value.get("replicaOutput").is_none());
        let response = get(&state, reader, object, Some("output=last_exit"))
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["replicaOutput"][0]["state"], "host_unreachable");
        let _admission = relay.admission.acquire_many(4).await.unwrap();
        let response = get(&state, reader, object, Some("output=last_exit"))
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["replicaOutput"][0]["state"], "output_busy");
    }

    /// Only the line with the message names the folder, however many paths the
    /// lines around it have.
    #[tokio::test(start_paused = true)]
    async fn the_last_exit_names_the_folder_from_the_line_with_the_message() {
        let Placed {
            store,
            relay,
            state,
        } = placed(None).await;
        let (object, reader, host) = (store.object, store.reader, store.host);
        let printed = [
            (
                "Traceback (most recent call last):\n  File \"/usr/local/lib/app/main.py\", line 3\nOSError: [Errno 30] Read-only file system: '/srv/state/db.sqlite'\n",
                Some("/srv/state"),
            ),
            (
                "open /one/a: read-only file system\r\nopen /two/b: read-only file system\r\nstopped",
                Some("/two"),
            ),
            (
                "using the directory /srv/app\nopen /etc/passwd: read-only file system",
                None,
            ),
        ];
        for (text, folder) in printed {
            let (response, ()) = tokio::join!(
                get(&state, reader, object, Some("output=last_exit")),
                async {
                    let job = relay
                        .take(host, true, crate::container_output::POLL_WAIT)
                        .await
                        .expect("routed host read");
                    assert!(job.reads[0].prefer_exit);
                    let stream = |text: &str| canaveral_container::StreamTail {
                        text: text.into(),
                        truncated: false,
                    };
                    job.answer
                        .send(Ok(vec![Tail::Exited {
                            members: vec![canaveral_container::MemberOutput {
                                member: "web".into(),
                                stdout: stream(""),
                                stderr: stream(text),
                            }],
                        }]))
                        .ok()
                        .unwrap();
                }
            );
            let bytes = to_bytes(response.unwrap().into_body(), 16 * 1024)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["replicaOutput"][0]["state"], "exited", "{text}");
            let expected = folder.map(
                |folder| serde_json::json!([{"replica": 0, "member": "web", "folder": folder}]),
            );
            assert_eq!(value.get("unwritableFolders"), expected.as_ref(), "{text}");
        }
    }

    /// The same proof for lines, and the polling contract: the cursor of one
    /// response is what the node gets asked for next, also after a response
    /// without lines.
    #[tokio::test(start_paused = true)]
    async fn lines_continue_from_the_cursor_under_the_same_checks() {
        use crate::container_output::POLL_WAIT;
        use canaveral_domain::container_output::{
            LogLine, LogPage, LogPosition, LogRun, LogStream,
        };
        let Placed {
            store,
            relay,
            state,
        } = placed(None).await;
        let (object, reader, host) = (store.object, store.reader, store.host);
        let run = Uuid::from_u128(70);
        let page = |next, text: &str| Tail::Log {
            page: LogPage {
                runs: vec![LogRun {
                    id: run,
                    exited: false,
                    lines: vec![LogLine {
                        at: 5,
                        container: "web".into(),
                        stream: LogStream::Stderr,
                        partial: false,
                        text: text.into(),
                    }],
                }],
                next: LogPosition { run, next },
                more: true,
                dropped: next == 9,
            },
        };
        let body = |response: ApiResult<Response>| async {
            let bytes = to_bytes(response.unwrap().into_body(), 16 * 1024).await;
            serde_json::from_slice::<serde_json::Value>(&bytes.unwrap()).unwrap()
        };
        let logs = |query: String| {
            let state = &state;
            async move { super::super::logs::get(state, reader, object, Some(&query)).await }
        };

        let (first, ()) = tokio::join!(logs(String::new()), async {
            let job = relay.take(host, true, POLL_WAIT).await.unwrap();
            assert!(job.reads[0].log.unwrap().from.is_none());
            let answer = vec![page(4, "\x1b[2Jboom")];
            job.answer.send(Ok(answer)).ok().unwrap();
        });
        let first = body(first).await;
        assert_eq!(first["more"], true);
        assert_eq!(
            first["replicas"],
            json!([{"replica": 0, "nodeId": host.node_id, "state": "available", "dropped": false,
                "runs": [{"id": run, "state": "running", "lines": [{"atMillis": 5,
                    "container": "web", "stream": "stderr", "partial": false,
                    "text": "\\u{1b}[2Jboom"}]}]}])
        );
        let cursor = format!("cursor={}", first["cursor"].as_str().unwrap());

        // An older node, a silent node and another replica keep the place.
        let (outdated, _) = tokio::join!(logs(cursor.clone()), relay.take(host, false, POLL_WAIT));
        let outdated = body(outdated).await;
        assert_eq!(outdated["replicas"][0]["state"], "host_outdated");
        let silent = body(logs(cursor.clone()).await).await;
        assert_eq!(silent["replicas"][0]["state"], "host_unreachable");
        let other = body(logs(format!("{cursor}&replica=1")).await).await;
        assert_eq!(other["replicas"], json!([]));
        for kept in [&outdated, &silent, &other] {
            assert_eq!(
                (&kept["cursor"], &kept["more"]),
                (&first["cursor"], &json!(false))
            );
        }

        for (revoke, change) in [(false, 0), (true, 0), (false, 1), (false, 2), (false, 3)] {
            store.changed.store(0, Ordering::Relaxed);
            store.revoked.store(false, Ordering::Relaxed);
            let (response, ()) = tokio::join!(logs(cursor.clone()), async {
                let job = relay.take(host, true, POLL_WAIT).await.unwrap();
                let from = job.reads[0].log.unwrap().from;
                assert_eq!(from, Some(LogPosition { run, next: 4 }));
                store.revoked.store(revoke, Ordering::Relaxed);
                store.changed.store(change, Ordering::Relaxed);
                job.answer.send(Ok(vec![page(9, "secret")])).ok().unwrap();
            });
            if revoke {
                assert_eq!(response.err().unwrap().0, ErrorCode::NotFound);
                continue;
            }
            let value = body(response).await;
            let replica = &value["replicas"][0];
            if change == 0 {
                assert_eq!(
                    (&replica["state"], &replica["dropped"]),
                    (&json!("available"), &json!(true))
                );
            } else {
                assert_ne!(replica["state"], "available");
                assert!(!value.to_string().contains("secret"));
                assert_eq!(value["cursor"], first["cursor"]);
            }
        }
        for bad in [
            "cursor=",
            "cursor=%20",
            "cursor=Ag",
            "cursor=AQA",
            "replica=32",
            "replica=x",
        ] {
            let refused = logs(bad.into()).await.err().unwrap();
            assert_eq!(refused.0, ErrorCode::InvalidRequest, "{bad}");
        }
    }
}
