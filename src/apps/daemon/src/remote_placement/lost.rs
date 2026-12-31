//! A replica whose node was removed for good.
//!
//! Control lets go of a replica, to end it or to start it elsewhere, once its
//! host reports that the container has ended. A removed node never reports
//! again, so control settles the replica itself, after its lease has ended. A
//! container runs only under a lease of 90 seconds, and control grants none to
//! a removed node. Every lease is therefore over 90 seconds after the removal
//! was committed. Control counts them from the moment it first finds a replica
//! on that node, on its own CLOCK_BOOTTIME.
//!
//! The executor on the host enforces the lease, and one that starts again
//! first stops what it finds. An executor that was stopped for good on a
//! machine that stays on does neither: its containers run on, and control
//! cannot know. A replica with a volume attached there is not settled.
//!
//! A node that is only silent is not removed, so its replicas wait. A node
//! that enrols again gets a new incarnation, which no older permit names.

use super::{PlacementReconciler, Visit};
use canaveral_domain::*;
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;
use std::{collections::BTreeMap, ops::ControlFlow};

/// A replica was settled without a report, because its node was removed and its
/// lease has ended.
const LOST_REPLICA_SETTLED: &str = "control_lost_replica_settled";
/// The wait for a lost host: its lease, and 15 seconds for the stop itself and
/// for clocks that run apart. This does not cover a maintenance lease, which
/// can last an hour. No host gets one today, because that gate is closed.
const LEASE_END_NANOS: u64 = LEASE_DURATION_NS + 15_000_000_000;

/// The removed nodes this controller waited for, with the time it first read
/// each removal. Only in memory: a controller that starts again waits again.
#[derive(Default)]
pub(super) struct LostNodes(BTreeMap<NodeActor, PlacementTime>);

impl LostNodes {
    /// Whether every lease that `node` could hold when it was removed has
    /// ended by `now`. Time on another boot counts for nothing.
    fn lease_ended(&mut self, node: NodeActor, now: PlacementTime) -> bool {
        let first = self.0.entry(node).or_insert(now);
        let waited = now.elapsed_since(*first);
        if waited.is_none() {
            *first = now;
        }
        waited.is_some_and(|waited| waited >= LEASE_END_NANOS)
    }
}

/// Whether a refusal only means that the state has moved on or that another
/// slot goes first. A later pass reads it again.
fn try_later(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::PermanentBusy
            | ErrorCode::PermanentReportAuthority
            | ErrorCode::VersionConflict
            | ErrorCode::VolumeWriterBusy
            | ErrorCode::NotFound
    )
}

async fn read(store: &SqliteStore, kind: QueryKind) -> Result<View, ErrorCode> {
    let query = Query {
        actor: Actor::Internal,
        at: 0,
        kind,
    };
    let reply = store
        .read(query)
        .await
        .map_err(|_| ErrorCode::Unavailable)?;
    Ok(reply?.value)
}

impl PlacementReconciler {
    /// Settle a slot when the node of its permit was removed and the lease has
    /// ended. Any other slot keeps waiting for its host. Continues with
    /// the placement step for a permit that is settled and only has to be
    /// forgotten.
    pub(super) async fn settle_lost(
        &mut self,
        store: &SqliteStore,
        signal: Option<&ChangeSignal>,
        view: &PermanentExecution,
        object: Object,
        replica: u16,
        now: PlacementTime,
    ) -> Result<ControlFlow<Visit, RemotePlacement>, ErrorCode> {
        let View::LostPermit(lost) = read(store, QueryKind::LostPermit { object, replica }).await?
        else {
            return Err(ErrorCode::Internal);
        };
        let Some(lost) = lost else {
            return Ok(ControlFlow::Break(Visit::Done));
        };
        if !self.lost.lease_ended(lost.permit.node, now) {
            return Ok(ControlFlow::Break(Visit::Done));
        }
        let control = Actor::Node(self.controller);
        let steps = match plan_lost(view, &lost, replica) {
            LostAction::Wait => return Ok(ControlFlow::Break(Visit::Done)),
            LostAction::Release { node } => {
                let View::CapacityLedger(ledger) =
                    read(store, QueryKind::CapacityLedger { node }).await?
                else {
                    return Err(ErrorCode::Internal);
                };
                // The fence is the stop proof that the release asks for.
                let fence = Mutation::FencePermanentExecution {
                    object,
                    replica,
                    permit_id: lost.permit.id,
                };
                let retire = lost.execution.map(|execution_generation| {
                    let retire = Mutation::RetireProtectedExecution {
                        execution_generation,
                    };
                    (Actor::Internal, retire)
                });
                let release = Mutation::Unassign {
                    node,
                    expected_revision: ledger.revision,
                    workload_id: permanent_assignment(object, replica),
                };
                [Some((control, fence)), retire, Some((control, release))]
            }
            LostAction::Forget => {
                return Ok(ControlFlow::Continue(RemotePlacement::Release {
                    object,
                    replica,
                }));
            }
            LostAction::Replace => {
                return Ok(ControlFlow::Continue(RemotePlacement::Replace {
                    object,
                    replica,
                }));
            }
            LostAction::FinishScaleDown => {
                let finish = Mutation::FinishServiceScaleDown { object, replica };
                [Some((control, finish)), None, None]
            }
            LostAction::ConfirmRemoval => {
                let confirm = Mutation::ConfirmPermanentRemoval { object };
                [Some((control, confirm)), None, None]
            }
        };
        for (actor, mutation) in steps.into_iter().flatten() {
            if !commit(store, actor, mutation).await? {
                return Ok(ControlFlow::Break(Visit::Done));
            }
        }
        if let Some(signal) = signal {
            signal.notify();
        }
        if view.reservation.is_none() {
            return Ok(ControlFlow::Break(Visit::Done));
        }
        tracing::info!(
            condition = LOST_REPLICA_SETTLED,
            service = %object.id,
            replica,
            node = %lost.permit.node.node_id,
            "settled a replica of a removed node after its lease ended"
        );
        Ok(ControlFlow::Break(Visit::CleanedUp))
    }
}

/// Commit one step as an ordinary write, or return `false` when a later pass
/// has to look again. Every step can be repeated.
async fn commit(store: &SqliteStore, actor: Actor, mutation: Mutation) -> Result<bool, ErrorCode> {
    let id = uuid::Uuid::new_v4();
    let Outcome::V1(applied) = store
        .propose(Command::V2(CommandV2 {
            actor,
            at: 0,
            operation: Some(Operation {
                id,
                fingerprint: Fingerprint::of(id.as_bytes()),
            }),
            if_match: None,
            mutation,
        }))
        .await
        .map_err(|_| ErrorCode::Unavailable)?;
    match applied {
        Applied::Rejected(code) if try_later(code) => Ok(false),
        Applied::Rejected(code) => Err(code),
        _ => Ok(true),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ImageLookup, PlacementReconciler, propose_command,
        routes::tests::{fixture, replicated_fixture},
        submit_at,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use canaveral_domain::*;
    use canaveral_store::SqliteStore;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    /// The 90 s lease of a container and the 15 s the design waits after it.
    const WAIT: u64 = 105;

    const RESOURCES: Resources = Resources {
        cpu_millicores: 1,
        memory_bytes: 4096,
        disk_bytes: 0,
        gpu_memory_bytes: 0,
    };

    fn at(seconds: u64) -> PlacementTime {
        PlacementTime {
            boot: Uuid::from_u128(0xb007),
            elapsed_nanos: seconds * 1_000_000_000,
        }
    }

    fn images() -> ServiceImages {
        let blob = RegistryBlob {
            digest: format!("sha256:{}", "cd".repeat(32)),
            size: 900,
            media_type: "application/vnd.oci.image.manifest.v1+json".into(),
        };
        let image = RegistryImageDescriptor {
            name: RegistryRepository {
                registry: "registry.example".into(),
                repository: "fixture/lost".into(),
            },
            root: blob.clone(),
            manifest: blob,
            platform: RegistryPlatform::Arm64,
        };
        [(Uuid::from_u128(7), image)].into()
    }

    fn spec(replicas: u16) -> PermanentSpec {
        PermanentSpec {
            schema_version: 1,
            name: "lost".into(),
            workload: PermanentConfig::Service(ServiceSpec {
                architecture: "aarch64".into(),
                replicas,
                engine: None,
                containers: vec![ServiceContainer {
                    name: "web".into(),
                    image: ImageRef {
                        id: Uuid::from_u128(7),
                    }
                    .into(),
                    resources: RESOURCES,
                    ports: vec![],
                    health_check: None,
                    restart_policy: RestartPolicy::Always,
                    volumes: vec![],
                    temporary_folders: None,
                    secrets: vec![],
                    command: None,
                    args: None,
                    environment: None,
                    model: None,
                }],
                stopped: false,
                internet_access: false,
            }),
        }
    }

    /// A control node, `hosts` enrolled container hosts and a service that
    /// runs on them, driven by the real control scan at a chosen time.
    struct Cluster {
        _directory: tempfile::TempDir,
        store: SqliteStore,
        replicated: bool,
        operator: Actor,
        controller: NodeActor,
        hosts: Vec<NodeActor>,
        service: Object,
        /// When the hosts last reported, in seconds on the clock of control.
        reported: u64,
        reconciler: PlacementReconciler,
        /// The running executions and the lease granted to each.
        running: BTreeMap<u16, (PermanentWork, Uuid)>,
    }

    fn key(host: NodeActor) -> String {
        format!("fixture-host-key-{}", host.node_id)
    }

    impl Cluster {
        async fn running(replicated: bool, hosts: u8, replicas: u16) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let (store, operator, controller, route) = if replicated {
                replicated_fixture(directory.path()).await
            } else {
                fixture(directory.path()).await
            };
            let project = route.collection.project().unwrap();
            let mut cluster = Self {
                store,
                replicated,
                operator,
                controller,
                hosts: Vec::new(),
                service: Object {
                    collection: Collection::Permanent {
                        project,
                        resource_kind: PermanentKind::Service,
                    },
                    id: Uuid::from_u128(0x5e),
                },
                reported: 10,
                reconciler: PlacementReconciler::new_at(controller, at(10)),
                running: BTreeMap::new(),
                _directory: directory,
            };
            cluster.enrol_hosts(hosts, project).await;
            let created = Mutation::CreatePermanent {
                object: cluster.service,
                manager: PermanentManager::Direct,
                spec: Box::new(spec(replicas)),
            };
            cluster.change(operator, None, created).await;
            let resolve = RemotePlacement::ResolveImages {
                object: cluster.service,
                generation: 1,
                images: Some(images()),
                failure: None,
            };
            cluster.remote(resolve).await.unwrap();
            cluster.attest(10).await;
            for _ in 0..4 {
                cluster.pass(10).await;
            }
            for replica in 0..replicas {
                cluster.launch(replica).await;
            }
            cluster
        }

        async fn enrol_hosts(&mut self, hosts: u8, project: ProjectScope) {
            let control = Actor::Node(self.controller);
            let ca = PublicControlCa::from_base64(include_str!(
                "../../../../core/domain/tests/fixtures/control-ca-1.b64"
            ))
            .unwrap();
            let issuer = ControlCaIssuer {
                node_id: self.controller.node_id,
                ca_fingerprint: ca.fingerprint().to_owned(),
            };
            let publish = Mutation::PublishControlCa {
                node: self.controller,
                ca,
                enrolment_public_key: None,
            };
            self.change(control, None, publish).await;
            let mut inventory = canaverald::inventory(self._directory.path(), false)
                .await
                .unwrap();
            inventory.platform = HostPlatform::Linux;
            inventory.architecture = "aarch64".into();
            inventory.logical_cpus = 2;
            inventory.memory_bytes = 1 << 30;
            for index in 1..=hosts {
                let node = NodeActor {
                    node_id: Uuid::from_u128(0xa0 + u128::from(index)),
                    incarnation: 1,
                };
                let token = CredentialKind::Join
                    .verifier(&CredentialKind::Join.generate().unwrap())
                    .unwrap();
                let join = Mutation::CreateJoinToken {
                    id: Uuid::new_v4(),
                    verifier: token,
                    ttl_seconds: None,
                    name: None,
                    roles: Some(NodeRoles {
                        control: false,
                        host: [HostRole::Container].into(),
                    }),
                };
                self.change(self.operator, None, join).await;
                let enrol = Mutation::EnrolNode {
                    node_id: node.node_id,
                    previous_incarnation: None,
                    name: format!("Host {index}"),
                    inventory: inventory.clone(),
                    mesh_public_key: STANDARD.encode([index; 32]),
                    enrolment_public_key: Some(key(node)),
                    endpoints: vec![format!("wg://192.0.2.{index}:51820")],
                };
                self.change(Actor::Join(token), None, enrol).await;
                let activate = Mutation::ActivateNode {
                    node,
                    certificate_fingerprint: format!("fixture-host-{index}"),
                    certificate_issuer: issuer.clone(),
                    control_ca: None,
                };
                self.change(control, None, activate).await;
                let configure = Mutation::ConfigureNode {
                    node,
                    name: None,
                    roles: None,
                    budgets: Some(NodeBudgets {
                        permanent: Resources {
                            cpu_millicores: 4,
                            memory_bytes: 4 * 4096,
                            ..RESOURCES
                        },
                        ..NodeBudgets::default()
                    }),
                    tenancy: Some(NodeTenancy::Dedicated {
                        organisation_id: project.organisation_id,
                    }),
                };
                let version = self.node(node).await.version;
                self.change(self.operator, Some(version), configure).await;
                self.hosts.push(node);
            }
        }

        /// Every host is reachable for five seconds from `seconds` on.
        async fn attest(&mut self, seconds: u64) {
            self.reported = seconds;
            for &node in &self.hosts {
                let View::Clock(clock) = self.read(Actor::Internal, QueryKind::Clock).await else {
                    panic!("no clock")
                };
                let attest = RemotePlacement::AttestMesh {
                    node,
                    identity_revision: self.node(node).await.cluster.identity.revision,
                    expires_at: clock + 5,
                    observed: at(seconds),
                };
                self.remote(attest).await.unwrap();
            }
        }

        async fn change(&self, actor: Actor, if_match: Option<Version>, mutation: Mutation) {
            let id = Uuid::new_v4();
            let Outcome::V1(applied) = self
                .store
                .propose(Command::V2(CommandV2 {
                    actor,
                    at: crate::node_enrolment::now(),
                    operation: Some(Operation {
                        id,
                        fingerprint: Fingerprint::of(id.as_bytes()),
                    }),
                    if_match,
                    mutation,
                }))
                .await
                .unwrap();
            assert!(!matches!(applied, Applied::Rejected(_)), "{applied:?}");
        }

        async fn remote(&self, action: RemotePlacement) -> Result<Applied, crate::Failure> {
            submit_at(
                &self.store,
                self.replicated,
                self.controller,
                action,
                None,
                at(self.reported),
            )
            .await
        }

        async fn read(&self, actor: Actor, kind: QueryKind) -> View {
            let query = Query { actor, at: 0, kind };
            self.store.read(query).await.unwrap().unwrap().value
        }

        async fn node(&self, node: NodeActor) -> Node {
            let kind = QueryKind::LocalNode {
                node_id: node.node_id,
            };
            match self.read(Actor::Internal, kind).await {
                View::Resource(Resource::Node(node)) => node,
                view => panic!("no node: {view:?}"),
            }
        }

        /// The service, or `None` once it is gone.
        async fn service(&self) -> Option<PermanentResource> {
            let query = Query {
                actor: self.operator,
                at: 0,
                kind: QueryKind::Get(Subject::Object(self.service)),
            };
            match self.store.read(query).await.unwrap() {
                Ok(reply) => match reply.value {
                    View::Resource(Resource::Permanent(service)) => Some(*service),
                    view => panic!("no service: {view:?}"),
                },
                Err(ErrorCode::NotFound) => None,
                Err(code) => panic!("service read refused: {code:?}"),
            }
        }

        async fn execution(&self, replica: u16) -> PermanentExecution {
            let kind = QueryKind::PermanentExecution {
                object: self.service,
                replica,
            };
            match self.read(Actor::Node(self.controller), kind).await {
                View::PermanentExecution(view) => *view,
                view => panic!("no execution: {view:?}"),
            }
        }

        async fn report(
            &self,
            work: PermanentWork,
            sequence: Version,
            result: RemoteResult,
        ) -> Result<Applied, crate::Failure> {
            self.remote(RemotePlacement::Report {
                enrolment_key: key(work.node()),
                progress: RemoteProgress {
                    work,
                    sequence,
                    result,
                },
            })
            .await
        }

        /// The host takes the offered replica, gets its lease and runs it.
        async fn launch(&mut self, replica: u16) {
            let view = self.execution(replica).await;
            let work = PermanentWork {
                object: self.service,
                replica,
                permit: view.permit.expect("the replica was not offered"),
            };
            self.report(work, 1, RemoteResult::Accepted).await.unwrap();
            let position = LeasePosition {
                term: 1,
                index: 20,
                leader: self.controller.node_id,
            };
            let lease = Uuid::new_v4();
            let admission = LeaseAdmission {
                binding: LeaseBinding::Container {
                    work,
                    launch: container_launch_digest(&view.resource.spec, &images()),
                },
                execution: ProtectedExecution {
                    installation_id: self.store.identity().installation_id,
                    workload_id: permanent_assignment(self.service, replica),
                    node: work.node(),
                    generation: work.generation(),
                    execution_generation: lease,
                    epoch: LEASE_EPOCH,
                    boot_origin: Uuid::from_u128(34),
                    supervisor_origin: 1,
                },
                permit_id: work.permit.id,
                admission: position,
                required_revocation: 0,
                roster: position,
                voter_keys_digest: [8; 32],
            };
            let command = Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                operation: None,
                if_match: None,
                mutation: Mutation::AdmitProtectedExecution { admission },
            });
            let admitted = propose_command(&self.store, self.replicated, command)
                .await
                .unwrap();
            assert_eq!(admitted, Outcome::V1(Applied::Empty));
            self.report(work, 2, RemoteResult::Started).await.unwrap();
            assert!(self.leased(lease).await);
            self.running.insert(replica, (work, lease));
        }

        async fn leased(&self, execution_generation: Uuid) -> bool {
            let kind = QueryKind::LeaseAdmission {
                execution_generation,
            };
            match self.read(Actor::Internal, kind).await {
                View::LeaseAdmission(admission) => admission.is_some(),
                view => panic!("no lease admission: {view:?}"),
            }
        }

        async fn delete(&self) {
            let version = self.service().await.unwrap().version;
            let delete = Mutation::DeletePermanent {
                object: self.service,
            };
            self.change(self.operator, Some(version), delete).await;
        }

        async fn remove(&self, host: usize) {
            let node = self.hosts[host];
            let version = self.node(node).await.version;
            let remove = Mutation::RemoveNode { node, force: true };
            self.change(self.operator, Some(version), remove).await;
        }

        /// One tick of control at `seconds` on its own clock.
        async fn pass(&mut self, seconds: u64) {
            self.pass_at(at(seconds)).await;
        }

        async fn pass_at(&mut self, time: PlacementTime) {
            self.reconciler.test_time = Some(time);
            for _ in 0..64 {
                let more = self
                    .reconciler
                    .step_with_resolver(&self.store, self.replicated, None, |_, _| {
                        None::<std::future::Ready<ImageLookup>>
                    })
                    .await
                    .unwrap();
                if !more {
                    return;
                }
            }
            panic!("the scan did not end");
        }
    }

    /// The service of a container that still ran when its node was lost is
    /// gone once the lease of that container has certainly ended, and not a
    /// second earlier. A node that is only silent holds it for good.
    #[tokio::test]
    async fn a_deleted_service_leaves_a_removed_node_when_its_lease_has_ended() {
        for replicated in [false, true] {
            let mut cluster = Cluster::running(replicated, 1, 2).await;
            cluster.delete().await;
            for seconds in [20, 1_000, 100_000] {
                cluster.pass(seconds).await;
                let service = cluster.service().await.unwrap();
                assert_eq!(service.state, PermanentState::Deleting);
            }
            cluster.remove(0).await;
            for seconds in [0, 1, WAIT - 1] {
                cluster.pass(100_000 + seconds).await;
                assert!(cluster.service().await.is_some());
                for (_, lease) in cluster.running.values() {
                    assert!(cluster.leased(*lease).await);
                }
            }
            cluster.pass(100_000 + WAIT).await;
            assert!(cluster.service().await.is_none(), "{replicated}");
            for (work, lease) in cluster.running.values() {
                assert!(!cluster.leased(*lease).await);
                // The old container still answers for its permit.
                for result in [RemoteResult::Started, RemoteResult::Absent] {
                    assert!(cluster.report(*work, 3, result).await.is_err());
                }
            }
            assert!(cluster.service().await.is_none());
            let node = cluster.hosts[0];
            let kind = QueryKind::CapacityLedger { node };
            let View::CapacityLedger(ledger) = cluster.read(Actor::Internal, kind).await else {
                panic!("no ledger")
            };
            assert!(ledger.reservations.is_empty());
            cluster.store.shutdown().await.unwrap();
        }
    }

    /// A copy that the service still wants starts on another host once the
    /// lease of the old one has certainly ended, and not a second earlier.
    #[tokio::test]
    async fn a_wanted_copy_of_a_removed_node_starts_elsewhere_after_its_lease() {
        for replicated in [false, true] {
            let mut cluster = Cluster::running(replicated, 1, 2).await;
            let (old, lease) = cluster.running[&0];
            for seconds in [20, 1_000, 100_000] {
                cluster.pass(seconds).await;
                assert_eq!(cluster.execution(0).await.permit, Some(old.permit));
            }
            let host = cluster.hosts.iter().position(|host| *host == old.node());
            cluster.remove(host.unwrap()).await;
            for seconds in [0, 1, WAIT - 1] {
                cluster.pass(100_000 + seconds).await;
                assert_eq!(cluster.execution(0).await.permit, Some(old.permit));
                assert!(cluster.leased(lease).await);
            }
            // One step in each pass: end the old copy, forget its permit.
            for seconds in 0..3 {
                cluster.pass(100_000 + WAIT + seconds).await;
            }
            let view = cluster.execution(0).await;
            assert_ne!(view.permit, Some(old.permit), "{replicated}");
            assert!(!cluster.leased(lease).await);
            for held in [
                view.permit.map(|permit| permit.node),
                view.reservation.map(|held| held.node),
            ] {
                assert_ne!(held, Some(old.node()));
            }
            // The old container still answers for its permit.
            for result in [RemoteResult::Started, RemoteResult::Absent] {
                assert!(cluster.report(old, 3, result).await.is_err());
            }
            cluster.store.shutdown().await.unwrap();
        }
    }

    /// A copy that had ended before the removal has no lease to wait for.
    #[tokio::test]
    async fn a_copy_that_had_ended_on_a_removed_node_starts_elsewhere_at_once() {
        for replicated in [false, true] {
            let mut cluster = Cluster::running(replicated, 1, 2).await;
            let (old, _) = cluster.running[&0];
            cluster.report(old, 3, RemoteResult::Absent).await.unwrap();
            cluster.remove(0).await;
            for seconds in 20..23 {
                cluster.pass(seconds).await;
            }
            let view = cluster.execution(0).await;
            assert_eq!((view.permit, view.reservation), (None, None));
            cluster.store.shutdown().await.unwrap();
        }
    }

    /// The wait starts when this controller first reads the removal. A
    /// controller that starts again, or a machine that does, waits again.
    #[tokio::test]
    async fn a_controller_that_starts_again_waits_again_for_a_removed_node() {
        let mut cluster = Cluster::running(false, 1, 1).await;
        cluster.delete().await;
        cluster.remove(0).await;
        cluster.pass(100).await;
        cluster.reconciler = PlacementReconciler::new_at(cluster.controller, at(100 + WAIT));
        cluster.pass(100 + WAIT).await;
        cluster.pass(100 + 2 * WAIT - 1).await;
        assert!(cluster.service().await.is_some());
        let restarted = |seconds| PlacementTime {
            boot: Uuid::from_u128(0xb008),
            ..at(seconds)
        };
        for seconds in [1_000, 1_000 + WAIT - 1] {
            cluster.pass_at(restarted(seconds)).await;
            assert!(cluster.service().await.is_some());
        }
        cluster.pass_at(restarted(1_000 + WAIT)).await;
        assert!(cluster.service().await.is_none());
        cluster.store.shutdown().await.unwrap();
    }

    /// A service with a replica on each of two nodes, one of them lost: the
    /// other replica still waits for the report of its own host.
    #[tokio::test]
    async fn a_replica_on_a_live_node_still_waits_for_its_own_host() {
        for lost in [0, 1] {
            let mut cluster = Cluster::running(false, 2, 2).await;
            let (work, _) = cluster.running[&lost];
            let (live, lease) = cluster.running[&(1 - lost)];
            assert_ne!(work.node(), live.node());
            let host = cluster.hosts.iter().position(|host| *host == work.node());
            cluster.delete().await;
            cluster.remove(host.unwrap()).await;
            for seconds in [100, 100 + WAIT, 100_000] {
                cluster.pass(seconds).await;
            }
            assert!(cluster.execution(lost).await.reservation.is_none());
            let kept = cluster.execution(1 - lost).await;
            assert_eq!(kept.permit, Some(live.permit));
            assert!(kept.reservation.is_some());
            assert!(cluster.leased(lease).await);
            cluster.report(live, 3, RemoteResult::Absent).await.unwrap();
            // One step in each pass: hand the permit back, release the room,
            // remove the service.
            for seconds in 100_001..=100_003 {
                cluster.pass(seconds).await;
            }
            assert!(cluster.service().await.is_none(), "lost replica {lost}");
            cluster.store.shutdown().await.unwrap();
        }
    }

    /// A service leaves a draining host, and the machine of its extra copy is
    /// removed. Control forgets that copy when its lease has ended, and starts
    /// another one elsewhere. The first copy runs on all the time.
    #[tokio::test]
    async fn an_extra_copy_on_a_removed_node_makes_room_for_another() {
        const EXTRA: u16 = MAX_SERVICE_REPLICAS - 1;
        for replicated in [false, true] {
            let mut cluster = Cluster::running(replicated, 3, 1).await;
            let (first, _) = cluster.running[&0];
            let version = cluster.node(first.node()).await.version;
            let drain = Mutation::SetNodeDraining {
                node: first.node(),
                draining: true,
            };
            cluster.change(cluster.operator, Some(version), drain).await;
            cluster.attest(20).await;
            for _ in 0..4 {
                cluster.pass(20).await;
            }
            cluster.launch(EXTRA).await;
            let (extra, lease) = cluster.running[&EXTRA];
            let host = cluster.hosts.iter().position(|host| *host == extra.node());
            cluster.remove(host.unwrap()).await;
            cluster.hosts.remove(host.unwrap());
            for seconds in [100, 101, 100 + WAIT - 1] {
                cluster.pass(seconds).await;
                assert_eq!(cluster.execution(EXTRA).await.permit, Some(extra.permit));
                assert!(cluster.leased(lease).await);
            }
            cluster.attest(100 + WAIT).await;
            for _ in 0..6 {
                cluster.pass(100 + WAIT).await;
            }
            assert!(!cluster.leased(lease).await);
            let next = cluster.execution(EXTRA).await.permit;
            let next = next.expect("no other extra copy was started").node;
            assert!(next != extra.node() && next != first.node());
            assert_eq!(cluster.execution(0).await.permit, Some(first.permit));
            cluster.store.shutdown().await.unwrap();
        }
    }
}
