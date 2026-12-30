use super::*;
use canaveral_domain::ProjectScope;
use canaveral_domain::{
    testing::{
        advance_memory_fixture_clock,
        journal::{first_release_journal, operator_session, INSTALLATION_ID, NODE_ID, START},
        tick_to,
    },
    Collection, DiskInventory, EphemeralAdmission, EphemeralImage, EphemeralKind, EphemeralLease,
    EphemeralRequest, EphemeralSpec, HostPlatform, HostRole, ImageSource, MemoryStore, NodeBudgets,
    NodeRoles, NodeTenancy, Object, Resources, Store, Subject, WorkloadKind, SIMULATOR_RESOURCES,
};
use canaveral_store::{OpenOptions, SqliteStore};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

const NODE: NodeActor = NodeActor {
    node_id: NODE_ID,
    incarnation: 1,
};
const SLOT: Resources = Resources {
    cpu_millicores: 1000,
    memory_bytes: 1 << 20,
    disk_bytes: 1 << 20,
    gpu_memory_bytes: 0,
};
const IMAGE: &str = "fixture:1";

struct Fixture<S = MemoryStore> {
    store: S,
    actor: NodeActor,
    /// What one request asks for.
    slot: Resources,
    gate: Result<(), ErrorCode>,
    offers: Vec<EphemeralOffer>,
    before_commit: Mutex<Option<Command>>,
    lose_commit_reply: AtomicBool,
    proposals: Mutex<Vec<Mutation>>,
}

impl<S: Store> Control for Fixture<S> {
    fn actor(&self) -> NodeActor {
        self.actor
    }

    async fn check(&self) -> ReadResult<()> {
        Ok(self.gate)
    }

    async fn read(&self, query: Query) -> ReadResult<View> {
        Ok(self.store.read(query).await?.map(|reply| reply.value))
    }

    fn offers(&self) -> Vec<EphemeralOffer> {
        self.offers.clone()
    }

    fn admitted(&self, _: Uuid) {}

    async fn commit(&self, command: Command) -> StorageResult<Outcome> {
        let Command::V2(body) = &command;
        assert_eq!(body.actor, Actor::Node(self.actor));
        self.proposals.lock().unwrap().push(body.mutation.clone());
        let race = self.before_commit.lock().unwrap().take();
        if let Some(race) = race {
            assert!(matches!(
                self.store.propose(race).await?,
                Outcome::V1(Applied::Resource(_))
            ));
        }
        let outcome = self.store.propose(command).await?;
        if self.lose_commit_reply.swap(false, Ordering::Relaxed) {
            return Err(StoreError::Unavailable);
        }
        Ok(outcome)
    }
}

impl Fixture {
    async fn new(slots: u64) -> Self {
        Self::new_on(slots, HostPlatform::Linux).await
    }

    async fn new_on(slots: u64, platform: HostPlatform) -> Self {
        Self::seed(MemoryStore::default(), slots, platform).await
    }
}

impl<S: Store> Fixture<S> {
    fn with_store(store: S) -> Self {
        Self {
            store,
            actor: NODE,
            slot: SLOT,
            gate: Ok(()),
            offers: Vec::new(),
            before_commit: Mutex::default(),
            lose_commit_reply: AtomicBool::default(),
            proposals: Mutex::default(),
        }
    }

    async fn seed(store: S, slots: u64, platform: HostPlatform) -> Self {
        let mut fixture = Self::with_store(store);
        if platform == HostPlatform::Macos {
            fixture.slot = SIMULATOR_RESOURCES;
        }
        let slot = fixture.slot;
        for mut entry in first_release_journal().into_iter().take(3) {
            let Command::V2(body) = &mut entry.command;
            if let Mutation::Initialise { inventory, .. } = &mut body.mutation {
                inventory.platform = platform;
                inventory.logical_cpus = 16;
                inventory.memory_bytes = slot.memory_bytes * 16;
                inventory.disk = Some(DiskInventory {
                    total_bytes: slot.disk_bytes * 16,
                    available_bytes: slot.disk_bytes * 16,
                });
            }
            assert!(matches!(
                fixture.store.propose(entry.command).await.unwrap(),
                Outcome::V1(Applied::Resource(_) | Applied::Session(_))
            ));
        }
        fixture
            .write(
                operator_session(),
                Some(1),
                Mutation::ConfigureNode {
                    node: NODE,
                    name: None,
                    tenancy: None,
                    roles: Some(NodeRoles {
                        control: true,
                        host: [HostRole::Vm].into(),
                    }),
                    budgets: Some(NodeBudgets {
                        ephemeral: Resources {
                            cpu_millicores: slot.cpu_millicores * slots,
                            memory_bytes: slot.memory_bytes * slots,
                            disk_bytes: slot.disk_bytes * slots,
                            gpu_memory_bytes: 0,
                        },
                        ..Default::default()
                    }),
                },
            )
            .await;
        fixture
    }

    async fn project(&self, id: u128) -> ProjectScope {
        let project = ProjectScope {
            organisation_id: Uuid::from_u128(id),
            project_id: Uuid::from_u128(id + 1),
        };
        self.write(
            operator_session(),
            None,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Fixture organisation".into(),
                first_owner_id: Uuid::new_v4(),
                setup: None,
            },
        )
        .await;
        self.write(
            operator_session(),
            None,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: Uuid::new_v4(),
            },
        )
        .await;
        project
    }

    async fn enqueue(&self, project: ProjectScope, id: u128) -> EphemeralExpiryTarget {
        self.enqueue_kind(
            project,
            id,
            EphemeralKind::LinuxSandbox,
            WorkloadKind::General,
        )
        .await
    }

    async fn enqueue_kind(
        &self,
        project: ProjectScope,
        id: u128,
        kind: EphemeralKind,
        workload_kind: WorkloadKind,
    ) -> EphemeralExpiryTarget {
        self.enqueue_image(project, id, kind, workload_kind, IMAGE)
            .await
    }

    async fn enqueue_image(
        &self,
        project: ProjectScope,
        id: u128,
        kind: EphemeralKind,
        workload_kind: WorkloadKind,
        image: &str,
    ) -> EphemeralExpiryTarget {
        let spec = EphemeralSpec {
            kind,
            image: image.into(),
            image_source: ImageSource::Installation,
            architecture: "aarch64".into(),
            workload_kind,
            resources: self.slot,
            duration_seconds: 10,
            access: Default::default(),
            priority: 1,
            level: None,
            preemptible: true,
            pause_at_end: false,
            queue_deadline: START + 100,
        };
        self.enqueue_spec(project, id, spec).await
    }

    async fn enqueue_spec(
        &self,
        project: ProjectScope,
        id: u128,
        spec: EphemeralSpec,
    ) -> EphemeralExpiryTarget {
        let request_id = Uuid::from_u128(id);
        let Resource::Ephemeral(request) = self
            .write(
                operator_session(),
                None,
                Mutation::SubmitEphemeral {
                    project,
                    request_id,
                    spec,
                },
            )
            .await
        else {
            panic!("submit did not return a request");
        };
        assert_eq!(request.state, EphemeralState::Waiting);
        EphemeralExpiryTarget {
            project,
            request_id,
            generation: request.generation,
        }
    }

    async fn pause(&self, target: EphemeralExpiryTarget, lease_id: Uuid) {
        let EphemeralExpiryTarget {
            project,
            request_id,
            generation,
        } = target;
        for (actor, mutation) in [
            (
                Actor::Node(NODE),
                Mutation::ReadyEphemeral {
                    project,
                    request_id,
                    generation,
                    lease_id,
                    startup_millis: None,
                    admitted_at: None,
                },
            ),
            (
                operator_session(),
                Mutation::PauseEphemeral {
                    project,
                    request_id,
                    generation,
                },
            ),
            (
                Actor::Node(NODE),
                Mutation::PausedEphemeral {
                    project,
                    request_id,
                    generation,
                    lease_id,
                    files_missing: false,
                },
            ),
        ] {
            self.write(actor, None, mutation).await;
        }
    }

    /// Runs an admitted request, pauses it and asks for it back.
    async fn pause_and_resume(&self, target: EphemeralExpiryTarget, lease_id: Uuid) {
        self.pause(target, lease_id).await;
        self.write(
            operator_session(),
            None,
            Mutation::ResumeEphemeral {
                project: target.project,
                request_id: target.request_id,
                generation: target.generation,
            },
        )
        .await;
    }

    async fn write(&self, actor: Actor, if_match: Option<u64>, mutation: Mutation) -> Resource {
        let outcome = self
            .store
            .propose(command(actor, if_match, mutation))
            .await
            .unwrap();
        let Outcome::V1(Applied::Resource(value)) = outcome else {
            panic!("expected resource, got {outcome:?}");
        };
        value
    }

    async fn request(
        &self,
        target: EphemeralExpiryTarget,
    ) -> (EphemeralState, Option<EphemeralLease>) {
        let request = self.committed_request(target).await;
        (request.state, request.lease)
    }

    async fn committed_request(&self, target: EphemeralExpiryTarget) -> EphemeralRequest {
        let subject = Subject::Object(Object {
            collection: Collection::Ephemeral {
                project: target.project,
            },
            id: target.request_id,
        });
        let View::Resource(Resource::Ephemeral(request)) =
            read(self, operator_session(), QueryKind::Get(subject))
                .await
                .unwrap()
        else {
            panic!("missing request");
        };
        *request
    }

    /// Let the node offer the image to the target's project, and check that
    /// the target is next.
    async fn offer_for(&mut self, target: EphemeralExpiryTarget) -> EphemeralAdmission {
        let spec = self.committed_request(target).await.spec;
        if self.offers.is_empty() {
            self.offers.push(EphemeralOffer {
                node: NODE,
                kind: spec.kind,
                workload_kind: spec.workload_kind,
                access: Default::default(),
                largest: self.slot,
                images: Default::default(),
            });
        }
        self.offers[0].images.insert(EphemeralImage {
            project: Some(target.project),
            name: spec.image,
            architecture: spec.architecture,
        });
        let View::EphemeralAdmission(Some(plan)) = read(
            self,
            Actor::Node(NODE),
            QueryKind::PlanOfferedEphemeral(self.offers.clone()),
        )
        .await
        .unwrap() else {
            panic!("missing admission plan");
        };
        assert_eq!(
            (plan.project, plan.request_id, plan.generation, plan.node),
            (target.project, target.request_id, target.generation, NODE)
        );
        plan
    }
}

fn command(actor: Actor, if_match: Option<u64>, mutation: Mutation) -> Command {
    let id = Uuid::new_v4();
    Command::V2(CommandV2 {
        actor,
        at: 0,
        operation: Some(Operation {
            id,
            fingerprint: Fingerprint::of(id.as_bytes()),
        }),
        if_match,
        mutation,
    })
}

#[tokio::test]
async fn one_admission_per_step_follows_the_committed_fair_order() {
    let mut scheduler = Scheduler::default();
    use EphemeralState::{Admitted, Waiting};
    let mut fixture = Fixture::new(4).await;
    let a = fixture.project(100).await;
    let b = fixture.project(200).await;
    let first = fixture.enqueue(a, 50).await;
    let second = fixture.enqueue(a, 51).await;
    let third = fixture.enqueue(b, 52).await;

    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoOffer
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(first).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.request(third).await.0, Waiting);

    // The other organisation gets its turn before the first organisation's
    // older second request.
    fixture.offer_for(third).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(third).await.0, Admitted);
    assert_eq!(fixture.request(second).await.0, Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn changed_candidate_is_replanned_on_the_next_step() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    let second = fixture.enqueue(project, 51).await;
    fixture.offer_for(first).await;
    *fixture.before_commit.get_mut().unwrap() = Some(command(
        operator_session(),
        None,
        Mutation::CancelEphemeral {
            project,
            request_id: first.request_id,
            generation: first.generation,
        },
    ));
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::CandidateChanged
    );
    assert_eq!(fixture.request(first).await.0, EphemeralState::Cancelled);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 1);
    fixture.offer_for(second).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expiry_is_bounded_and_capacity_waits_for_confirmed_cleanup() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    let second = fixture.enqueue(project, 51).await;
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let lease = fixture.request(first).await.1.unwrap();
    tick_to(&fixture.store, lease.deadline - 1).await;
    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.expired, 0);
    assert_eq!(result.admission, Admission::NoCandidate);
    assert_eq!(fixture.request(second).await.0, EphemeralState::Waiting);

    tick_to(&fixture.store, lease.deadline).await;
    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.examined, 2);
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoCandidate);
    let expired = fixture.request(first).await;
    assert_eq!(expired.0, EphemeralState::Expired);
    assert_eq!(expired.1.unwrap().id, lease.id);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 2);

    let destroyed = fixture
        .store
        .propose(command(
            Actor::Node(NODE),
            None,
            Mutation::DestroyEphemeral {
                project,
                request_id: first.request_id,
                generation: first.generation,
                lease_id: lease.id,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(destroyed, Outcome::V1(Applied::Recorded { .. })));
    assert_eq!(fixture.request(first).await.0, EphemeralState::Destroyed);
    fixture.offer_for(second).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn expiry_pages_resume_and_rescan_committed_leases_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = SqliteStore::create(
        &path,
        OpenOptions {
            installation_id: Some(INSTALLATION_ID),
            node_id: Some(NODE_ID),
        },
    )
    .await
    .unwrap();
    let mut fixture = Fixture::seed(store, 9, HostPlatform::Linux).await;
    let project = fixture.project(100).await;
    let mut requests = Vec::new();
    let later = START + 60;
    for id in 1..=9 {
        let target = fixture.enqueue(project, 50 + id).await;
        let expected = fixture.offer_for(target).await;
        fixture
            .write(
                Actor::Node(NODE),
                None,
                Mutation::AdmitOfferedEphemeral {
                    expected,
                    lease_id: Uuid::from_u128(id),
                },
            )
            .await;
        if id <= 7 {
            fixture
                .write(
                    operator_session(),
                    None,
                    Mutation::RenewEphemeral {
                        project,
                        request_id: target.request_id,
                        generation: target.generation,
                        deadline: later,
                    },
                )
                .await;
        } else if id == 8 {
            fixture
                .write(
                    operator_session(),
                    None,
                    Mutation::ReleaseEphemeral {
                        project,
                        request_id: target.request_id,
                        generation: target.generation,
                    },
                )
                .await;
        }
        requests.push(target);
    }
    for id in 70..79 {
        fixture.enqueue(project, id).await;
    }
    let due = requests[8];
    let deadline = fixture.request(due).await.1.unwrap().deadline;
    tick_to(&fixture.store, deadline).await;

    let mut scheduler = Scheduler::default();
    let first = scheduler.step(&fixture).await.unwrap();
    assert_eq!((first.examined, first.expired), (16, 0));
    assert_eq!(fixture.request(due).await.0, EphemeralState::Admitted);
    fixture.store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, OpenOptions::default())
        .await
        .unwrap();
    let mut reopened = Fixture::with_store(store);
    reopened.offers = fixture.offers;
    let fixture = reopened;
    let mut scheduler = Scheduler::default();
    assert_eq!(scheduler.step(&fixture).await.unwrap(), first);
    fixture.lose_commit_reply.store(true, Ordering::Relaxed);
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Store(StoreError::Unavailable))
    );
    let second = scheduler.step(&fixture).await.unwrap();
    assert_eq!((second.examined, second.expired), (2, 0));
    assert_eq!(fixture.request(due).await.0, EphemeralState::Expired);
    assert_eq!(
        fixture.request(requests[7]).await.0,
        EphemeralState::Released
    );

    tick_to(&fixture.store, later).await;
    let wrapped = scheduler.step(&fixture).await.unwrap();
    assert_eq!((wrapped.examined, wrapped.expired), (16, 7));
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 0);
    assert_eq!(fixture.proposals.lock().unwrap().len(), 8);
    fixture.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn extending_retention_counts_as_a_change_and_wakes_watchers() {
    use canaveral_domain::settings::{edit, SettingsPlace, PAUSED_MICROVM_RETENTION};

    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    let target = fixture.enqueue(project, 50).await;
    fixture.offer_for(target).await;
    assert!(scheduler.step(&fixture).await.unwrap().admitted());
    let lease = fixture.committed_request(target).await.lease.unwrap();
    fixture.pause(target, lease.id).await;
    let before = fixture
        .committed_request(target)
        .await
        .lease
        .unwrap()
        .kept_until
        .unwrap();
    let place = SettingsPlace::Project { project };
    let key = PAUSED_MICROVM_RETENTION.key;
    let edit = edit(place, key, false, Some(21_u64.into()), None).unwrap();
    assert_eq!(
        fixture
            .store
            .propose(command(
                operator_session(),
                Some(1),
                Mutation::ChangeSetting {
                    place,
                    key: key.into(),
                    edit,
                }
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );

    let signal = crate::ChangeSignal::default();
    let mut watcher = signal.subscribe();
    let step = scheduler.step(&fixture).await.unwrap();
    assert_eq!(
        (step.expired, step.retention_extended, step.admitted()),
        (0, 1, false)
    );
    step.notify_changes(&signal);
    assert!(watcher.has_changed().unwrap());
    watcher.borrow_and_update();
    let request = fixture.committed_request(target).await;
    assert_eq!(request.state, EphemeralState::Paused);
    assert_eq!(request.lease.unwrap().kept_until, Some(before + 7 * 86_400));
    let idle = scheduler.step(&fixture).await.unwrap();
    assert_eq!((idle.expired, idle.retention_extended), (0, 0));
    idle.notify_changes(&signal);
    assert!(!watcher.has_changed().unwrap());
}

#[tokio::test]
async fn expires_a_waiting_generation_beyond_clock_maintenance_batch() {
    let mut scheduler = Scheduler::default();
    let fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    for id in 1..=32 {
        fixture.enqueue(project, id).await;
    }
    let waiting = fixture.enqueue(project, 33).await;
    let deadline = fixture.committed_request(waiting).await.spec.queue_deadline;
    advance_memory_fixture_clock(&fixture.store, deadline);
    assert_eq!(fixture.request(waiting).await.0, EphemeralState::Waiting);

    // Expiry does not depend on a node that offers to run something.
    let result = scheduler.step(&fixture).await.unwrap();
    assert_eq!(result.expired, 1);
    assert_eq!(result.admission, Admission::NoOffer);
    assert_eq!(
        fixture.request(waiting).await.0,
        EphemeralState::DeadlinePassed
    );
}

#[tokio::test]
async fn unavailable_clock_or_stale_control_refuses_scheduler_writes() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let first = fixture.enqueue(project, 50).await;
    fixture.offer_for(first).await;
    fixture.gate = Err(ErrorCode::EphemeralClockUnavailable);
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Rejected(ErrorCode::EphemeralClockUnavailable))
    );
    fixture.gate = Ok(());
    assert_eq!(
        read(
            &fixture,
            Actor::Internal,
            QueryKind::ScanEphemeralExpiry(EphemeralExpiryCursor::default()),
        )
        .await,
        Err(Failure::Rejected(ErrorCode::Unauthenticated))
    );
    fixture.actor.incarnation += 1;
    assert_eq!(
        scheduler.step(&fixture).await,
        Err(Failure::Rejected(ErrorCode::StaleIncarnation))
    );
    assert!(fixture.proposals.lock().unwrap().is_empty());
    assert_eq!(fixture.request(first).await.0, EphemeralState::Waiting);
}

#[tokio::test]
async fn expired_ios_lease_holds_capacity_until_native_removal_is_confirmed() {
    use crate::compute::ios::{assignment_context, remove_ended, remove_with};
    use canaveral_mobile::{
        Arch, Assignment, Code, Ended, IosConfig, IosDevice, IosDriver, MobileError,
    };

    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new_on(1, HostPlatform::Macos).await;
    let project = fixture.project(100).await;
    let View::Resource(Resource::Node(node)) = read(
        &fixture,
        operator_session(),
        QueryKind::Get(Subject::Object(Object {
            collection: Collection::Nodes,
            id: NODE.node_id,
        })),
    )
    .await
    .unwrap() else {
        panic!("missing host node");
    };
    fixture
        .write(
            operator_session(),
            Some(node.version),
            Mutation::ConfigureNode {
                node: NODE,
                name: None,
                tenancy: Some(NodeTenancy::Dedicated {
                    organisation_id: project.organisation_id,
                }),
                roles: Some(NodeRoles {
                    control: true,
                    host: [HostRole::MobileDevice].into(),
                }),
                budgets: None,
            },
        )
        .await;
    let first = fixture
        .enqueue_kind(
            project,
            50,
            EphemeralKind::MobileDevice,
            WorkloadKind::IosSimulator,
        )
        .await;
    let next = fixture
        .enqueue_kind(
            project,
            51,
            EphemeralKind::MobileDevice,
            WorkloadKind::IosSimulator,
        )
        .await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoOffer
    );
    fixture.offer_for(first).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let admitted = fixture.committed_request(first).await;
    let lease = admitted.lease.unwrap();
    let assignment = Assignment {
        machine_id: lease.id,
        lease: lease.id,
        context: assignment_context(&admitted),
        arch: Arch::Arm64,
        device: IosDevice {
            runtime: "com.apple.CoreSimulator.SimRuntime.iOS-27-2".into(),
            device_type: "com.apple.CoreSimulator.SimDeviceType.iPhone-17e".into(),
        },
        resources: canaveral_mobile::Resources {
            cpu: 1,
            memory_mib: 2048,
            disk_gib: 16,
        },
    };
    let untouched = |_: &Assignment<IosDevice>, _, _| panic!("the driver must stay untouched");
    assert!(remove_with(NODE, &admitted, &assignment, untouched)
        .unwrap()
        .is_none());
    tick_to(&fixture.store, lease.deadline).await;
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 1);
    let expired = fixture.committed_request(first).await;
    assert_eq!(expired.state, EphemeralState::Expired);
    let different_node = NodeActor {
        incarnation: NODE.incarnation + 1,
        ..NODE
    };
    assert_eq!(
        remove_with(different_node, &expired, &assignment, untouched)
            .unwrap_err()
            .code,
        Code::Ownership
    );
    let mut different_assignment = assignment.clone();
    different_assignment.context = assignment_context(&fixture.committed_request(next).await);
    assert_eq!(
        remove_with(NODE, &expired, &different_assignment, untouched)
            .unwrap_err()
            .code,
        Code::Ownership
    );

    let pending = remove_with(NODE, &expired, &assignment, |device, id, ended| {
        assert_eq!((device, id, ended), (&assignment, lease.id, Ended::Expired));
        Err(MobileError::new(
            Code::RemovalIncomplete,
            "native deletion uncertain",
        ))
    });
    assert_eq!(pending.unwrap_err().code, Code::RemovalIncomplete);
    assert_eq!(fixture.request(first).await.0, EphemeralState::Expired);
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );

    // A lease that expired before starting still needs a durable receipt.
    // All tool paths are missing and this driver has no opted-in images.
    let root = tempfile::tempdir_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
    let missing_tool = root.path().join("missing");
    let config = IosConfig {
        storage: root.path().join("devices"),
        journals: root.path().join("receipts"),
        xcrun: missing_tool.clone(),
        idb: missing_tool.clone(),
        idb_companion: missing_tool.clone(),
        environment: Default::default(),
        images: Vec::new(),
    };
    let first_driver = IosDriver::native(config.clone(), missing_tool.clone()).unwrap();
    assert!(first_driver.offers().unwrap().is_empty());
    let destroy = remove_ended(&first_driver, NODE, &expired, &assignment)
        .unwrap()
        .unwrap();
    assert!(config.journals.join(lease.id.to_string()).is_dir());
    drop(first_driver);
    let restarted_driver = IosDriver::native(config, missing_tool).unwrap();
    let reopened_request = fixture.committed_request(first).await;
    let retry = remove_ended(&restarted_driver, NODE, &reopened_request, &assignment)
        .unwrap()
        .unwrap();
    assert_eq!(retry, destroy);
    assert!(matches!(
        fixture
            .commit(command(Actor::Node(NODE), None, destroy))
            .await
            .unwrap(),
        Outcome::V1(Applied::Recorded { .. })
    ));
    let destroyed = fixture.committed_request(first).await;
    assert_eq!(destroyed.state, EphemeralState::Destroyed);
    assert!(remove_with(NODE, &destroyed, &assignment, untouched)
        .unwrap()
        .is_none());
    fixture.offer_for(next).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn a_request_that_no_node_offers_to_run_does_not_hold_up_the_next() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let missing = fixture
        .enqueue_image(
            project,
            50,
            EphemeralKind::LinuxSandbox,
            WorkloadKind::General,
            "elsewhere:1",
        )
        .await;
    let next = fixture.enqueue(project, 51).await;
    fixture.offer_for(next).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(next).await.0, EphemeralState::Admitted);
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert_eq!(fixture.request(missing).await.0, EphemeralState::Waiting);
}

#[tokio::test]
async fn only_an_offer_of_the_current_node_that_is_large_enough_counts() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let target = fixture.enqueue(project, 50).await;
    fixture.offer_for(target).await;
    let good = fixture.offers[0].clone();

    let mut small = good.clone();
    small.largest.memory_bytes -= 1;
    let mut replaced = good.clone();
    replaced.node.incarnation += 1;
    let mut other_project = good.clone();
    other_project.images = good
        .images
        .iter()
        .map(|image| EphemeralImage {
            project: Some(ProjectScope {
                project_id: Uuid::from_u128(999),
                ..target.project
            }),
            ..image.clone()
        })
        .collect();
    for offer in [small, replaced, other_project] {
        fixture.offers = vec![offer];
        assert_eq!(
            scheduler.step(&fixture).await.unwrap().admission,
            Admission::NoCandidate
        );
    }
    assert!(fixture.proposals.lock().unwrap().is_empty());

    fixture.offers = vec![good];
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
}

#[tokio::test]
async fn a_resumed_environment_that_never_starts_is_paused_again_at_its_deadline() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(1).await;
    let project = fixture.project(100).await;
    let target = fixture.enqueue(project, 50).await;
    fixture.offer_for(target).await;
    scheduler.step(&fixture).await.unwrap();
    let lease_id = fixture.request(target).await.1.unwrap().id;
    fixture.pause_and_resume(target, lease_id).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Resumed
    );
    let lease = fixture.request(target).await.1.unwrap();
    tick_to(&fixture.store, lease.deadline).await;
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 1);
    let (state, kept) = fixture.request(target).await;
    assert_eq!(state, EphemeralState::Pausing);
    assert_eq!(kept.unwrap().resumed_until, lease.resumed_until);
}

#[tokio::test(start_paused = true)]
async fn a_refused_resume_waits_before_proposing_the_same_request_again() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let target = fixture.enqueue(project, 50).await;
    fixture.offer_for(target).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let lease_id = fixture.request(target).await.1.unwrap().id;
    fixture.pause_and_resume(target, lease_id).await;

    // Let another request take both CPUs after the expiry read, while there
    // is still disk for the paused environment.
    fixture.slot.cpu_millicores *= 2;
    let other = fixture.enqueue(project, 51).await;
    fixture.offer_for(other).await;
    let actor = Actor::Node(NODE);
    let View::EphemeralAdmission(Some(expected)) = read(
        &fixture,
        actor,
        QueryKind::PlanOfferedEphemeral(fixture.offers()),
    )
    .await
    .unwrap() else {
        panic!("no competing admission");
    };
    assert_eq!(expected.request_id, other.request_id);
    let competing_lease = Uuid::new_v4();
    *fixture.before_commit.get_mut().unwrap() = Some(command(
        actor,
        None,
        Mutation::AdmitOfferedEphemeral {
            expected,
            lease_id: competing_lease,
        },
    ));
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert!(matches!(
        fixture.proposals.get_mut().unwrap().pop(),
        Some(Mutation::AdmitResumedEphemeral { request_id, .. }) if request_id == target.request_id
    ));
    let failed = fixture
        .store
        .propose(command(
            actor,
            None,
            Mutation::FailEphemeral {
                project,
                request_id: other.request_id,
                generation: other.generation,
                lease_id: competing_lease,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(
        failed,
        Outcome::V1(Applied::Resource(_) | Applied::Recorded { .. })
    ));

    tokio::time::advance(Duration::from_secs(1)).await;
    let proposals = fixture.proposals.get_mut().unwrap().len();
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert_eq!(fixture.proposals.get_mut().unwrap().len(), proposals);
    tokio::time::advance(RESUME_BACKOFF).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Resumed
    );
    assert_eq!(fixture.request(target).await.1.unwrap().id, lease_id);
}

/// A node that has no place for a new microVM still offers to start its paused
/// ones: they already have a place.
#[tokio::test]
async fn a_paused_environment_starts_again_before_new_requests_and_only_on_its_node() {
    let mut scheduler = Scheduler::default();
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let paused = fixture.enqueue(project, 50).await;
    fixture.offer_for(paused).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let lease_id = fixture.request(paused).await.1.unwrap().id;
    fixture.pause_and_resume(paused, lease_id).await;
    let next = fixture.enqueue(project, 51).await;

    let offer = fixture.offers[0].clone();
    let mut replaced = offer.clone();
    replaced.node.incarnation += 1;
    fixture.offers = Vec::new();
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoOffer
    );
    fixture.offers = vec![replaced];
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert_eq!(fixture.request(paused).await.0, EphemeralState::Resuming);

    fixture.offers = vec![EphemeralOffer {
        images: Default::default(),
        ..offer.clone()
    }];
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Resumed
    );
    let (state, lease) = fixture.request(paused).await;
    assert_eq!(state, EphemeralState::Admitted);
    assert_eq!(lease.unwrap().id, lease_id);
    assert_eq!(fixture.request(next).await.0, EphemeralState::Waiting);

    fixture.offers = vec![offer];
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(next).await.0, EphemeralState::Admitted);
}

#[test]
fn an_offer_counts_until_it_is_withdrawn_or_old() {
    let offer = EphemeralOffer {
        node: NODE,
        kind: EphemeralKind::LinuxSandbox,
        workload_kind: WorkloadKind::General,
        access: Default::default(),
        largest: SLOT,
        images: Default::default(),
    };
    let offers = Offers::default();
    offers.record(offer.clone());
    assert_eq!(offers.for_explanation(), None);
    let now = Instant::now();
    offers.attend(true, now);
    assert_eq!(offers.for_explanation(), None, "others may still offer");
    offers.attend(false, now);
    for ago in [21, 12, 3] {
        offers.attend(true, now - Duration::from_secs(ago));
    }
    assert_eq!(
        offers.for_explanation().as_deref(),
        Some(std::slice::from_ref(&offer))
    );
    assert_eq!(offers.current(), std::slice::from_ref(&offer));
    offers.withdraw(NODE_ID);
    assert_eq!(offers.current(), []);
    offers.record(offer);
    assert_eq!(offers.lock().current(Instant::now() + OFFER_LIFETIME), []);
}

#[test]
fn silence_starts_after_fifteen_seconds_of_attending_and_tracks_incarnations() {
    let offers = Offers::default();
    let now = Instant::now();
    let earlier = now - (SILENCE + SILENCE);
    let next = NodeActor {
        incarnation: NODE.incarnation + 1,
        ..NODE
    };
    offers.attend(true, earlier);
    assert_eq!(
        offers.silence(next, now),
        None,
        "control was stopped itself"
    );
    for ago in [30, 21, 12, 3] {
        offers.attend(true, now - Duration::from_secs(ago));
    }
    offers.polled(NODE);
    assert_eq!(offers.silence(NODE, now), None);
    assert_eq!(offers.silence(next, now), Some(SILENCE + SILENCE));
    offers.attend(false, now);
    assert_eq!(offers.silence(next, now), None);
    assert_eq!(offers.for_explanation(), None);

    let restarted = Offers::default();
    assert_eq!(restarted.silence(NODE, now), None);
    restarted.attend(true, now);
    assert_eq!(restarted.for_explanation(), None);
    assert_eq!(restarted.silence(NODE, now + SILENCE), None);
    let elapsed = SILENCE + Duration::from_nanos(1);
    restarted.attend(true, now + SILENCE / 2);
    restarted.attend(true, now + SILENCE);
    assert_eq!(restarted.silence(NODE, now + SILENCE), None);
    assert_eq!(restarted.silence(NODE, now + elapsed), Some(elapsed));
    // After a stop of its own, control listens again before it says anything.
    let woken = now + SILENCE + STALLED;
    restarted.attend(true, woken);
    assert_eq!(restarted.silence(NODE, woken + SILENCE / 2), None);
}

#[tokio::test]
async fn priority_pause_keeps_the_lease_and_resumes_it_after_the_waiter() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::create(
        &directory.path().join("store.db"),
        OpenOptions {
            installation_id: Some(INSTALLATION_ID),
            node_id: Some(NODE_ID),
        },
    )
    .await
    .unwrap();
    let mut fixture = Fixture::seed(store, 2, HostPlatform::Linux).await;
    let project = fixture.project(100).await;
    let mut scheduler = Scheduler::default();
    let high_level =
        canaveral_domain::PriorityLevels::default().defaults[&canaveral_domain::LevelKind::App];
    let borrowed = EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: IMAGE.into(),
        image_source: ImageSource::Installation,
        architecture: "aarch64".into(),
        workload_kind: WorkloadKind::General,
        resources: Resources {
            cpu_millicores: 2000,
            ..SLOT
        },
        duration_seconds: 300,
        access: Default::default(),
        priority: 0,
        level: Some(0),
        preemptible: false,
        pause_at_end: false,
        queue_deadline: START + 100,
    };
    let low = fixture.enqueue_spec(project, 50, borrowed.clone()).await;
    fixture.slot.cpu_millicores = 3000;
    fixture.offer_for(low).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    let id = fixture.request(low).await.1.unwrap().id;
    let high_spec = EphemeralSpec {
        resources: SLOT,
        level: Some(high_level),
        ..borrowed.clone()
    };
    let high = fixture.enqueue_spec(project, 52, high_spec.clone()).await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert_eq!(fixture.request(low).await.0, EphemeralState::Admitted);
    fixture
        .write(
            operator_session(),
            None,
            Mutation::CancelEphemeral {
                project,
                request_id: high.request_id,
                generation: high.generation,
            },
        )
        .await;
    fixture
        .write(
            Actor::Node(NODE),
            None,
            Mutation::ReadyEphemeral {
                project,
                request_id: low.request_id,
                generation: low.generation,
                lease_id: id,
                startup_millis: None,
                admitted_at: None,
            },
        )
        .await;

    // Even giving away the sandbox's processor would still leave its disk.
    let too_large = fixture
        .enqueue_spec(
            project,
            51,
            EphemeralSpec {
                resources: Resources {
                    disk_bytes: 2 * SLOT.disk_bytes,
                    ..SLOT
                },
                level: Some(high_level),
                ..borrowed.clone()
            },
        )
        .await;
    fixture.offers[0].largest.disk_bytes = 2 * SLOT.disk_bytes;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    assert_eq!(fixture.request(low).await.0, EphemeralState::Ready);
    fixture
        .write(
            operator_session(),
            None,
            Mutation::CancelEphemeral {
                project,
                request_id: too_large.request_id,
                generation: too_large.generation,
            },
        )
        .await;

    let high = fixture.enqueue_spec(project, 53, high_spec.clone()).await;
    let next = fixture.enqueue_spec(project, 54, high_spec).await;
    let step = scheduler.step(&fixture).await.unwrap();
    assert_eq!(step.admission, Admission::Noticed);
    let signal = crate::ChangeSignal::default();
    let watcher = signal.subscribe();
    step.notify_changes(&signal);
    assert!(watcher.has_changed().unwrap());
    let (state, lease) = fixture.request(low).await;
    let lease = lease.unwrap();
    assert_eq!(state, EphemeralState::PreemptionNotice);
    assert!(lease.priority_interrupted);
    assert!(lease.notice_hold.is_some());
    let notice = lease.notice_deadline.unwrap();
    tick_to(&fixture.store, notice - 1).await;
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 0);
    assert_eq!(
        fixture.request(low).await.0,
        EphemeralState::PreemptionNotice
    );
    tick_to(&fixture.store, notice).await;
    assert_eq!(fixture.request(low).await.0, EphemeralState::Pausing);
    assert_eq!(scheduler.step(&fixture).await.unwrap().expired, 0);
    assert_eq!(fixture.request(high).await.0, EphemeralState::Waiting);
    // The host acknowledges the pause after the original hold expires.
    tick_to(&fixture.store, notice + 50).await;
    assert_eq!(fixture.request(low).await.0, EphemeralState::Pausing);
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::NoCandidate
    );
    fixture
        .write(
            Actor::Node(NODE),
            None,
            Mutation::PausedEphemeral {
                project,
                request_id: low.request_id,
                generation: low.generation,
                lease_id: id,
                files_missing: false,
            },
        )
        .await;
    let (state, lease) = fixture.request(low).await;
    assert_eq!(state, EphemeralState::Resuming);
    let lease = lease.unwrap();
    assert_eq!(lease.id, id);
    assert!(lease.kept_until.is_some());
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(high).await.0, EphemeralState::Admitted);
    assert_eq!(fixture.request(low).await.0, EphemeralState::Resuming);

    for target in [high, next] {
        assert_eq!(fixture.request(target).await.0, EphemeralState::Admitted);
        assert_eq!(fixture.request(low).await.0, EphemeralState::Resuming);
        let id = fixture.request(target).await.1.unwrap().id;
        let result = fixture
            .store
            .propose(command(
                Actor::Node(NODE),
                None,
                Mutation::FailEphemeral {
                    project,
                    request_id: target.request_id,
                    generation: target.generation,
                    lease_id: id,
                },
            ))
            .await
            .unwrap();
        assert!(matches!(
            result,
            Outcome::V1(Applied::Resource(_) | Applied::Recorded { .. })
        ));
        assert_eq!(
            scheduler.step(&fixture).await.unwrap().admission,
            if target == high {
                Admission::Admitted
            } else {
                Admission::Resumed
            }
        );
    }
    let (state, lease) = fixture.request(low).await;
    assert_eq!(state, EphemeralState::Admitted);
    let lease = lease.unwrap();
    assert_eq!(lease.id, id);
    assert!(lease.resumed_until.is_some());
    fixture.store.shutdown().await.unwrap();
}

#[tokio::test]
async fn priority_notice_is_withdrawn_when_an_unrelated_lease_frees_room() {
    let mut fixture = Fixture::new(2).await;
    let project = fixture.project(100).await;
    let mut scheduler = Scheduler::default();
    let high_level =
        canaveral_domain::PriorityLevels::default().defaults[&canaveral_domain::LevelKind::App];
    let spec = EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        image: IMAGE.into(),
        image_source: ImageSource::Installation,
        architecture: "aarch64".into(),
        workload_kind: WorkloadKind::General,
        resources: Resources {
            disk_bytes: SLOT.disk_bytes / 2,
            ..SLOT
        },
        duration_seconds: 300,
        access: Default::default(),
        priority: 0,
        level: Some(0),
        preemptible: false,
        pause_at_end: false,
        queue_deadline: START + 100,
    };
    let mut admitted = Vec::new();
    for (id, level) in [(50, 0), (51, high_level)] {
        let target = fixture
            .enqueue_spec(
                project,
                id,
                EphemeralSpec {
                    level: Some(level),
                    ..spec.clone()
                },
            )
            .await;
        fixture.offer_for(target).await;
        assert_eq!(
            scheduler.step(&fixture).await.unwrap().admission,
            Admission::Admitted
        );
        let id = fixture.request(target).await.1.unwrap().id;
        fixture
            .write(
                Actor::Node(NODE),
                None,
                Mutation::ReadyEphemeral {
                    project,
                    request_id: target.request_id,
                    generation: target.generation,
                    lease_id: id,
                    startup_millis: None,
                    admitted_at: None,
                },
            )
            .await;
        admitted.push(target);
    }
    let [low, blocker]: [_; 2] = admitted.try_into().unwrap();

    let high = fixture
        .enqueue_spec(
            project,
            52,
            EphemeralSpec {
                level: Some(high_level),
                ..spec
            },
        )
        .await;
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Noticed
    );
    let (state, lease) = fixture.request(low).await;
    assert_eq!(state, EphemeralState::PreemptionNotice);
    let deadline = lease.unwrap().notice_deadline.unwrap();
    let id = fixture.request(blocker).await.1.unwrap().id;
    let outcome = fixture
        .store
        .propose(command(
            Actor::Node(NODE),
            None,
            Mutation::FailEphemeral {
                project,
                request_id: blocker.request_id,
                generation: blocker.generation,
                lease_id: id,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        Outcome::V1(Applied::Resource(_) | Applied::Recorded { .. })
    ));

    tick_to(&fixture.store, deadline).await;
    let (state, lease) = fixture.request(low).await;
    assert_eq!(state, EphemeralState::Ready);
    assert!(!lease.unwrap().priority_interrupted);
    assert_eq!(
        scheduler.step(&fixture).await.unwrap().admission,
        Admission::Admitted
    );
    assert_eq!(fixture.request(high).await.0, EphemeralState::Admitted);
}
