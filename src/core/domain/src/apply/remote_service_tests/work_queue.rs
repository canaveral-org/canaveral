//! What the work queue shows about apps and virtual machines.

use super::*;
use crate::testing::compute::vm_spec;
use crate::{StackReleaseAction, StackReleaseResult};
use canaveral_domain_cluster::{
    CRITICAL, HIGH, LOW, LevelId, LevelKind, NORMAL, WaitReason, WaitingWork, WorkKind, WorkQueue,
};

fn work(tx: &MemoryTransaction, actor: Actor, project: ProjectScope) -> WorkQueue {
    let View::WorkQueue(queue) = read_as(tx, actor, QueryKind::ProjectWorkQueue(project)).unwrap()
    else {
        panic!("not a work queue");
    };
    *queue
}

/// Creates a second app of one copy with these pinned images.
fn second_app(tx: &mut MemoryTransaction, owner: Actor, first: Object, cpu: u64) -> Object {
    let second = object(
        first.collection.project().unwrap(),
        PermanentKind::Service,
        1_402,
    );
    let mut desired = spec(PermanentKind::Service, cpu);
    desired.name = "second".into();
    if let PermanentConfig::Service(service) = &mut desired.workload {
        service.replicas = 1;
    }
    resource_reply(run(
        tx,
        command(
            owner,
            2,
            None,
            create(second, desired, PermanentManager::Direct),
        ),
    ));
    second
}

fn pin(tx: &mut MemoryTransaction, object: Object) {
    resource_reply(remote(
        tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            object,
            generation: 1,
            images: Some(images()),
            failure: None,
        },
    ));
}

fn budget(tx: &mut MemoryTransaction, cpu: u64) {
    let mut host = fixture_node(tx, HOST);
    host.cluster.budgets.permanent.cpu_millicores = cpu;
    put_node(tx, host);
}

fn sandbox_offer(tx: &mut MemoryTransaction, node: NodeActor, slots: u64) -> EphemeralOffer {
    let mut host = fixture_node(tx, node);
    host.inventory = inventory([slots, 1 << 30, 1 << 30, 0], AT);
    host.cluster.budgets = NodeBudgets {
        permanent: amounts([slots * 1000, 1 << 28, 1 << 28, 0]),
        ephemeral: amounts([slots * 1000, slots << 20, 4096, 0]),
        ..Default::default()
    };
    put_node(tx, host);
    EphemeralOffer {
        node,
        kind: EphemeralKind::LinuxSandbox,
        workload_kind: WorkloadKind::General,
        access: BTreeSet::new(),
        largest: amounts([slots * 1000, slots << 20, 4096, 0]),
        images: [EphemeralImage {
            project: None,
            name: "priority:1".into(),
            architecture: "aarch64".into(),
        }]
        .into(),
    }
}

fn start_sandbox(
    tx: &mut MemoryTransaction,
    owner: Actor,
    project: ProjectScope,
    op: u64,
    level: LevelId,
    offer: &EphemeralOffer,
) -> EphemeralRequest {
    let request_id = id(op.into());
    let spec = EphemeralSpec {
        kind: offer.kind,
        image: "priority:1".into(),
        image_source: ImageSource::Installation,
        architecture: "aarch64".into(),
        workload_kind: offer.workload_kind,
        resources: amounts([1000, 1 << 20, 512, 0]),
        duration_seconds: 300,
        access: BTreeSet::new(),
        priority: 0,
        level: Some(level),
        preemptible: false,
        pause_at_end: false,
        queue_deadline: AT + 300,
    };
    assert!(matches!(
        at_committed_clock(
            tx,
            command(
                owner,
                op,
                None,
                Mutation::SubmitEphemeral {
                    project,
                    request_id,
                    spec,
                }
            )
        ),
        Applied::Resource(Resource::Ephemeral(_))
    ));
    let expected = environment::choose_offered(
        tx,
        maintenance::clock(tx).unwrap().at,
        std::slice::from_ref(offer),
    )
    .ok()
    .unwrap()
    .unwrap();
    assert_eq!(expected.request_id, request_id);
    let lease_id = id(u128::from(op) + 1_000);
    assert!(matches!(
        at_committed_clock(
            tx,
            command(
                Actor::Node(CONTROL),
                op + 1,
                None,
                Mutation::AdmitOfferedEphemeral { expected, lease_id },
            )
        ),
        Applied::Resource(Resource::Ephemeral(_))
    ));
    let ready = at_committed_clock(
        tx,
        command(
            Actor::Node(offer.node),
            op + 2,
            None,
            Mutation::ReadyEphemeral {
                project,
                request_id,
                generation: expected.generation,
                lease_id,
                startup_millis: None,
                admitted_at: None,
            },
        ),
    );
    let Applied::Resource(Resource::Ephemeral(value)) = ready else {
        panic!("sandbox could not start: {ready:?}");
    };
    *value
}

fn sandbox_row(tx: &MemoryTransaction, value: &EphemeralRequest) -> EphemeralRequest {
    let object = obj(
        Collection::Ephemeral {
            project: value.project,
        },
        value.id,
    );
    let Resource::Ephemeral(value) = required(tx, object).ok().unwrap() else {
        panic!("missing sandbox");
    };
    *value
}

fn schedule_permanent(
    tx: &mut MemoryTransaction,
    object: Object,
    op: u64,
) -> Option<EphemeralHoldGrant> {
    schedule_permanent_slot(tx, object, 0, op)
}

fn schedule_permanent_slot(
    tx: &mut MemoryTransaction,
    object: Object,
    replica: u16,
    op: u64,
) -> Option<EphemeralHoldGrant> {
    let observed_at = maintenance::clock(tx).unwrap().at;
    let value = permanent::row(tx, object).ok().unwrap();
    let generation = permanent::slot_resource(tx, object, &value, replica)
        .unwrap()
        .generation;
    let outcome = at_committed_clock(
        tx,
        command(
            Actor::Node(CONTROL),
            op,
            None,
            Mutation::SchedulePermanentPreemption {
                object,
                replica,
                generation,
                time: SAMPLE,
                observed_at,
            },
        ),
    );
    let Applied::EphemeralHold(hold) = outcome else {
        panic!("could not schedule service preemption: {outcome:?}");
    };
    hold
}

/// Only the control node that asks looks at the runtime. The rule that every
/// voter applies stays as it was.
#[test]
fn control_makes_no_room_on_a_host_without_the_runtime() {
    let (mut tx, service, owner) = status_fixture(&[HOST], 1);
    let project = service.collection.project().unwrap();
    let offer = sandbox_offer(&mut tx, HOST, 1);
    start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
    let possible = |tx: &MemoryTransaction| {
        read_as(
            tx,
            Actor::Node(CONTROL),
            QueryKind::PlanPermanentPriorityPreemption {
                object: service,
                replica: 0,
                generation: 1,
                time: SAMPLE,
                observed_at: maintenance::clock(tx).unwrap().at,
            },
        )
        .unwrap()
    };
    assert_eq!(possible(&tx), View::PriorityPreemption(true));
    let NodeInventory { features, .. } = mutation::cluster_view::node_at(&tx, HOST)
        .ok()
        .unwrap()
        .inventory;
    for missing in [CONTAINER_RUNTIME_ABSENT, CONTAINER_RUNTIME_BROKEN] {
        let now: Vec<&str> = features
            .iter()
            .map(String::as_str)
            .chain([missing])
            .collect();
        report_features(&mut tx, HOST, &now);
        assert_eq!(possible(&tx), View::PriorityPreemption(false));
    }
    assert!(schedule_permanent(&mut tx, service, 120).is_some());
}

#[test]
fn a_full_executor_never_causes_a_sandbox_to_pause() {
    let (mut tx, service, owner) = status_fixture(&[HOST], 1);
    let project = service.collection.project().unwrap();
    let offer = sandbox_offer(&mut tx, HOST, 1);
    let sandbox = start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
    let mut full = tx.clone();
    occupy_executor_slots(&mut full, HOST, project);
    assert!(schedule_permanent(&mut full, service, 120).is_none());
    assert_eq!(sandbox_row(&full, &sandbox).state, EphemeralState::Ready);

    let hold = schedule_permanent(&mut tx, service, 120).unwrap();
    let deadline = hold.notices[0].deadline;
    occupy_executor_slots(&mut tx, HOST, project);
    maintenance::advance(&mut tx, deadline).unwrap();
    let mut earlier = tx.clone();
    environment::maintain(&mut earlier, deadline, false).unwrap();
    assert_eq!(
        sandbox_row(&earlier, &sandbox).state,
        EphemeralState::Pausing
    );
    environment::maintain(&mut tx, deadline, true).unwrap();
    assert_eq!(sandbox_row(&tx, &sandbox).state, EphemeralState::Ready);
}

#[test]
fn cpu_preemption_can_also_free_a_full_executors_place() {
    use canaveral_domain_cluster::{GivesWay, PriorityLevels};

    let copies = crate::HOST_EXECUTION_SLOTS as u16;
    let (mut tx, first, owner) = status_fixture(&[HOST], copies);
    let project = first.collection.project().unwrap();
    budget(&mut tx, 32 * u64::from(copies) + 10);
    for replica in 0..copies {
        reserve_replica(&mut tx, first, replica);
    }
    let second = second_app(&mut tx, owner, first, 20);
    pin(&mut tx, second);
    let low = choose(project, LevelKind::App, first.id, Some(NORMAL));
    assert_eq!(
        at_committed_clock(&mut tx, command(owner, 120, None, low)),
        Applied::Empty
    );
    let mut levels = PriorityLevels::default();
    let level = levels.rank(NORMAL).unwrap();
    levels.levels[level].gives_way = GivesWay::Stop;
    tx.put(
        RecordKey::PriorityLevels,
        Record::Resource(Resource::PriorityLevels(Box::new(levels))),
    )
    .unwrap();

    let mut cpu_available = tx.clone();
    budget(&mut cpu_available, 32 * u64::from(copies) + 40);
    assert!(schedule_permanent(&mut cpu_available, second, 123).is_none());
    let hold = schedule_permanent(&mut tx, second, 123).expect("a stop frees CPU and one place");
    assert_eq!(hold.node_id, HOST.node_id);
    let stopped = (0..copies)
        .filter(|&replica| {
            environment::priority_preemption::stopped(&tx, first, replica)
                .unwrap()
                .is_some()
        })
        .count();
    assert_eq!(stopped, 1);
}

#[test]
fn a_pause_notice_can_wait_for_a_stopping_apps_executor_place() {
    use canaveral_domain_cluster::{GivesWay, PriorityLevels};

    let copies = crate::HOST_EXECUTION_SLOTS as u16;
    let (mut tx, first, owner) = status_fixture(&[HOST], copies);
    let project = first.collection.project().unwrap();
    let offer = sandbox_offer(&mut tx, HOST, 2);
    let sandbox = start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
    // The permanent budget needs one copy to stop, and physical CPU also
    // needs the sandbox to pause. Only the stop returns an executor place.
    budget(&mut tx, 32 * u64::from(copies) + 1_090);
    for replica in 0..copies {
        reserve_replica(&mut tx, first, replica);
    }
    let second = second_app(&mut tx, owner, first, 550);
    pin(&mut tx, second);
    let low = choose(project, LevelKind::App, first.id, Some(NORMAL));
    assert_eq!(
        at_committed_clock(&mut tx, command(owner, 120, None, low)),
        Applied::Empty
    );
    let mut levels = PriorityLevels::default();
    let level = levels.rank(NORMAL).unwrap();
    levels.levels[level].gives_way = GivesWay::Stop;
    tx.put(
        RecordKey::PriorityLevels,
        Record::Resource(Resource::PriorityLevels(Box::new(levels))),
    )
    .unwrap();

    let hold = schedule_permanent(&mut tx, second, 123).unwrap();
    let [notice] = hold.notices.as_slice() else {
        panic!("one sandbox should pause: {hold:?}");
    };
    assert_eq!(notice.request_id, sandbox.id);
    assert!((0..copies).any(|replica| {
        environment::priority_preemption::stopped(&tx, first, replica)
            .unwrap()
            .is_some()
    }));
    maintenance::advance(&mut tx, notice.deadline).unwrap();
    environment::maintain(&mut tx, notice.deadline, true).unwrap();
    assert_eq!(sandbox_row(&tx, &sandbox).state, EphemeralState::Pausing);
}

#[test]
fn service_notice_is_withdrawn_at_the_deadline_when_another_host_has_room() {
    let (mut tx, service, owner) = status_fixture(&[HOST, SECOND], 1);
    let project = service.collection.project().unwrap();
    let first = sandbox_offer(&mut tx, HOST, 1);
    let second = sandbox_offer(&mut tx, SECOND, 1);
    let victim = start_sandbox(&mut tx, owner, project, 100, NORMAL, &first);
    let blocker = start_sandbox(&mut tx, owner, project, 110, HIGH, &second);
    let hold = schedule_permanent(&mut tx, service, 120).unwrap();
    let [notice] = hold.notices.as_slice() else {
        panic!("one sandbox should be noticed");
    };
    assert_eq!(notice.request_id, victim.id);
    assert_eq!(
        sandbox_row(&tx, &victim).state,
        EphemeralState::PreemptionNotice
    );
    at_committed_clock(
        &mut tx,
        command(
            Actor::Node(SECOND),
            121,
            None,
            Mutation::FailEphemeral {
                project,
                request_id: blocker.id,
                generation: blocker.generation,
                lease_id: blocker.lease.unwrap().id,
            },
        ),
    );

    maintenance::advance(&mut tx, notice.deadline - 1).unwrap();
    attest(&mut tx, SECOND);
    maintenance::advance(&mut tx, notice.deadline).unwrap();
    environment::maintain(&mut tx, notice.deadline, true).unwrap();
    // Test the deadline on its own. An assignment elsewhere also clears
    // the notice, and would mask a failure here.
    let victim = sandbox_row(&tx, &victim);
    assert_eq!(victim.state, EphemeralState::Ready);
    assert!(victim.lease.unwrap().notice_hold.is_none());
    assert_eq!(reserve_replica(&mut tx, service, 0), SECOND);
}

#[test]
fn waiting_service_can_make_room_again_after_its_held_machine_is_lost() {
    let (mut tx, service, owner) = status_fixture(&[HOST, SECOND], 1);
    let project = service.collection.project().unwrap();
    let first = sandbox_offer(&mut tx, HOST, 1);
    let second = sandbox_offer(&mut tx, SECOND, 1);
    let victim = start_sandbox(&mut tx, owner, project, 100, NORMAL, &first);
    let other = start_sandbox(&mut tx, owner, project, 110, NORMAL, &second);
    let hold = schedule_permanent(&mut tx, service, 120).unwrap();
    let [notice] = hold.notices.as_slice() else {
        panic!("one sandbox should be noticed");
    };
    assert_eq!(notice.request_id, victim.id);
    maintenance::advance(&mut tx, notice.deadline).unwrap();
    environment::maintain(&mut tx, notice.deadline, true).unwrap();
    assert_eq!(sandbox_row(&tx, &victim).state, EphemeralState::Pausing);

    let mut lost = fixture_node(&tx, HOST);
    lost.cluster.placement.fenced = true;
    put_node(&mut tx, lost);
    let mut before_expiry = tx.clone();
    attest(&mut before_expiry, SECOND);
    let replacement = schedule_permanent(&mut before_expiry, service, 121).unwrap();
    assert_eq!(replacement.node_id, SECOND.node_id);
    assert_eq!(replacement.notices[0].request_id, other.id);
    assert!(
        before_expiry
            .get(&RecordKey::EphemeralHold(HOST.node_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        sandbox_row(&before_expiry, &victim).state,
        EphemeralState::Pausing
    );
    environment::check_invariants(&before_expiry).unwrap();

    maintenance::advance(&mut tx, hold.expires_at).unwrap();
    environment::maintain(&mut tx, hold.expires_at, true).unwrap();
    assert!(
        tx.get(&RecordKey::EphemeralHold(HOST.node_id))
            .unwrap()
            .is_none()
    );
    attest(&mut tx, SECOND);
    let replacement = schedule_permanent(&mut tx, service, 122).unwrap();
    assert_eq!(replacement.node_id, SECOND.node_id);
}

#[test]
fn service_assignment_elsewhere_consumes_a_fenced_hold() {
    let (mut tx, service, owner) = status_fixture(&[HOST, SECOND], 1);
    let project = service.collection.project().unwrap();
    let first = sandbox_offer(&mut tx, HOST, 1);
    let second = sandbox_offer(&mut tx, SECOND, 1);
    let victim = start_sandbox(&mut tx, owner, project, 100, NORMAL, &first);
    let blocker = start_sandbox(&mut tx, owner, project, 110, HIGH, &second);
    let hold = schedule_permanent(&mut tx, service, 120).unwrap();
    assert_eq!(hold.node_id, HOST.node_id);
    let mut fenced = fixture_node(&tx, HOST);
    fenced.cluster.placement.fenced = true;
    put_node(&mut tx, fenced.clone());
    at_committed_clock(
        &mut tx,
        command(
            Actor::Node(SECOND),
            121,
            None,
            Mutation::FailEphemeral {
                project,
                request_id: blocker.id,
                generation: blocker.generation,
                lease_id: blocker.lease.unwrap().id,
            },
        ),
    );
    attest(&mut tx, SECOND);
    assert_eq!(reserve_replica(&mut tx, service, 0), SECOND);
    assert!(
        tx.get(&RecordKey::EphemeralHold(HOST.node_id))
            .unwrap()
            .is_none()
    );
    fenced.cluster.placement.fenced = false;
    put_node(&mut tx, fenced);
    assert_eq!(sandbox_row(&tx, &victim).state, EphemeralState::Ready);
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn deleting_a_waiting_service_withdraws_its_fenced_hold() {
    let (mut tx, service, owner) = status_fixture(&[HOST], 1);
    let project = service.collection.project().unwrap();
    let offer = sandbox_offer(&mut tx, HOST, 1);
    let victim = start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
    let hold = schedule_permanent(&mut tx, service, 120).unwrap();
    assert_eq!(hold.node_id, HOST.node_id);
    let mut fenced = fixture_node(&tx, HOST);
    fenced.cluster.placement.fenced = true;
    put_node(&mut tx, fenced);
    let version = permanent::row(&tx, service).ok().unwrap().version;
    let deleted = resource_reply(at_committed_clock(
        &mut tx,
        command(
            owner,
            121,
            Some(version),
            Mutation::DeletePermanent { object: service },
        ),
    ));
    assert_eq!(deleted.state, PermanentState::Deleting);
    assert!(
        tx.get(&RecordKey::EphemeralHold(HOST.node_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(sandbox_row(&tx, &victim).state, EphemeralState::Ready);
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn restoring_a_waiting_service_withdraws_its_old_generation_hold() {
    let (mut tx, service, owner) = status_fixture(&[HOST], 1);
    let project = service.collection.project().unwrap();
    let offer = sandbox_offer(&mut tx, HOST, 1);
    let victim = start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
    assert!(schedule_permanent(&mut tx, service, 120).is_some());

    let generation = permanent::row(&tx, service).ok().unwrap().generation;
    crate::persistence::supersede_predecessor(
        &mut tx,
        vec![RecordKey::Subject(Subject::Object(service))],
        100,
    )
    .unwrap();
    assert_eq!(
        permanent::row(&tx, service).ok().unwrap().generation,
        generation + 100
    );
    assert!(
        tx.get(&RecordKey::EphemeralHold(HOST.node_id))
            .unwrap()
            .is_none()
    );
    assert_eq!(sandbox_row(&tx, &victim).state, EphemeralState::Ready);
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn automatic_resume_yields_to_a_higher_service_or_vm_that_can_make_room() {
    for (vm, possible) in [(false, true), (true, true), (false, false), (true, false)] {
        let (mut tx, first, owner) = status_fixture(&[HOST], 1);
        let project = first.collection.project().unwrap();
        let offer = sandbox_offer(&mut tx, HOST, 2);
        let a = start_sandbox(&mut tx, owner, project, 100, NORMAL, &offer);
        start_sandbox(&mut tx, owner, project, 110, NORMAL, &offer);
        let hold = schedule_permanent(&mut tx, first, 120).unwrap();
        let [notice] = hold.notices.as_slice() else {
            panic!("one sandbox should be noticed");
        };
        assert_eq!(notice.request_id, a.id);
        maintenance::advance(&mut tx, notice.deadline).unwrap();
        environment::maintain(&mut tx, notice.deadline, true).unwrap();
        assert!(matches!(
            at_committed_clock(&mut tx, command(Actor::Node(HOST), 121, None,
                Mutation::PausedEphemeral {
                    project, request_id: notice.request_id, generation: notice.generation,
                    lease_id: notice.lease_id, files_missing: false,
                }
            )),
            Applied::Resource(Resource::Ephemeral(value)) if value.state == EphemeralState::Resuming
        ));
        // The pause has returned capacity and the first hold can expire.
        // Put the first service below the sandbox's level before adding the
        // higher waiter.
        maintenance::advance(&mut tx, hold.expires_at).unwrap();
        environment::maintain(&mut tx, hold.expires_at, true).unwrap();
        assert_eq!(
            at_committed_clock(
                &mut tx,
                command(
                    owner,
                    122,
                    None,
                    choose(project, LevelKind::App, first.id, Some(LOW)),
                )
            ),
            Applied::Empty
        );
        if vm {
            let vm = object(project, PermanentKind::Vm, 1_901);
            let mut spec = vm_spec("aarch64");
            let PermanentConfig::Vm(config) = &mut spec.workload else {
                unreachable!()
            };
            config.resources.cpu_millicores = if possible { 2_000 } else { 3_000 };
            resource_reply(at_committed_clock(
                &mut tx,
                command(
                    owner,
                    123,
                    None,
                    Mutation::CreateClusterVm {
                        object: vm,
                        spec: Box::new(spec),
                        manager: PermanentManager::Direct,
                    },
                ),
            ));
            let (key, record) =
                crate::cluster_records::protected::stage_host_contact(HostContact {
                    node: HOST,
                    revision: 1,
                    last_report_at: Some(maintenance::clock(&tx).unwrap().at),
                })
                .into_write();
            tx.put(key, record).unwrap();
        } else {
            let service = second_app(&mut tx, owner, first, if possible { 750 } else { 1_500 });
            pin(&mut tx, service);
            attest(&mut tx, HOST);
        }

        let result = at_committed_clock(
            &mut tx,
            command(
                Actor::Node(CONTROL),
                124,
                None,
                Mutation::AdmitResumedEphemeral {
                    project,
                    request_id: notice.request_id,
                    generation: notice.generation,
                    offers: vec![offer],
                },
            ),
        );
        if possible {
            assert_eq!(
                result,
                Applied::Rejected(ErrorCode::EphemeralAdmissionChanged),
                "vm={vm}"
            );
        } else {
            assert!(
                matches!(
                    result, Applied::Resource(Resource::Ephemeral(value)) if value.state == EphemeralState::Admitted
                ),
                "vm={vm}"
            );
        }
    }
}

#[test]
fn work_queue_says_what_runs_and_what_an_app_waits_for() {
    let (mut tx, first, owner) = status_fixture(&[HOST], 2);
    let project = first.collection.project().unwrap();
    // Each copy of the first app takes 32. The second app needs 40.
    budget(&mut tx, 70);
    let waiting = |tx: &MemoryTransaction| work(tx, owner, project).waiting;
    let turns = waiting(&tx);
    assert_eq!(turns.len(), 2);
    for (replica, copy) in turns.iter().enumerate() {
        assert_eq!(copy.reason, WaitReason::Turn);
        assert_eq!(usize::from(copy.work.replica), replica);
        assert_eq!((copy.position, copy.since), (None, None));
    }

    for replica in 0..2 {
        reserve_replica(&mut tx, first, replica);
    }
    let second = second_app(&mut tx, owner, first, 20);
    let only = |tx: &MemoryTransaction| -> WaitingWork {
        let mut waiting = waiting(tx);
        assert_eq!(waiting.len(), 1);
        waiting.remove(0)
    };
    assert_eq!(only(&tx).reason, WaitReason::NotReady);
    pin(&mut tx, second);

    // 6 are free, so 34 are short: both copies would have to go.
    let blocked = only(&tx);
    assert_eq!(blocked.work.id, Some(second.id));
    assert_eq!(blocked.work.name.as_deref(), Some("second"));
    assert_eq!(blocked.reason, WaitReason::Room);
    let copies = |blocked: &WaitingWork| {
        let room = blocked.room.as_ref().unwrap();
        assert!(room.held_by.iter().all(|work| work.id == Some(first.id)));
        room.held_by.len()
    };
    assert_eq!(copies(&blocked), 2);
    // With 10 free, either copy is enough and only one is named.
    budget(&mut tx, 74);
    assert_eq!(copies(&only(&tx)), 1);

    let running = work(&tx, owner, project).running;
    assert_eq!(running.len(), 2);
    for copy in running {
        assert_eq!(copy.work.kind, WorkKind::App);
        assert_eq!(copy.work.id, Some(first.id));
        assert_eq!((copy.node_id, copy.until), (Some(HOST.node_id), None));
    }

    budget(&mut tx, 39);
    assert_eq!(only(&tx).reason, WaitReason::TooLarge);
    budget(&mut tx, 200);
    assert_eq!(only(&tx).reason, WaitReason::Turn);
    let mut host = fixture_node(&tx, HOST);
    host.cluster.placement.draining = true;
    put_node(&mut tx, host);
    assert_eq!(only(&tx).reason, WaitReason::Machine);

    // A copy its restart policy holds back is not waiting for room.
    tx.put(
        RecordKey::PermanentRestart(second, 0),
        Record::PermanentRestart(PermanentRestart {
            generation: 1,
            attempts: 1,
            retry_at: None,
        }),
    )
    .unwrap();
    assert!(waiting(&tx).is_empty());
}

#[test]
fn work_queue_says_why_a_virtual_machine_waits() {
    let (mut tx, operator, owner, project) = fixture_with_project();
    let vm = object(project, PermanentKind::Vm, 1_003);
    let mut host = fixture_node(&tx, HOST);
    host.inventory.platform = HostPlatform::Linux;
    put_node(&mut tx, host.clone());
    resource_reply(run(
        &mut tx,
        command(
            owner,
            50,
            None,
            Mutation::CreateClusterVm {
                object: vm,
                spec: Box::new(vm_spec(&host.inventory.architecture)),
                manager: PermanentManager::Direct,
            },
        ),
    ));
    let reason = |tx: &MemoryTransaction| {
        let waiting = work(tx, owner, project).waiting;
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].work.kind, WorkKind::Vm);
        waiting[0].reason
    };
    // No machine has reported yet.
    assert_eq!(reason(&tx), WaitReason::Machine);
    let (key, record) = crate::cluster_records::protected::stage_host_contact(HostContact {
        node: HOST,
        revision: 1,
        last_report_at: Some(AT),
    })
    .into_write();
    tx.put(key, record).unwrap();
    assert_eq!(reason(&tx), WaitReason::Turn);
    host.cluster.budgets.permanent = Resources::default();
    put_node(&mut tx, host);
    assert_eq!(reason(&tx), WaitReason::TooLarge);

    // An operator without a role in the project sees that a virtual machine
    // waits, not which one.
    let View::WorkQueue(queue) = read_as(&tx, operator, QueryKind::WorkQueue).unwrap() else {
        panic!("not a work queue");
    };
    let [waiting] = queue.waiting.as_slice() else {
        panic!("one virtual machine waits: {queue:?}");
    };
    assert_eq!(waiting.work.kind, WorkKind::Vm);
    assert_eq!(waiting.work.organisation_id, project.organisation_id);
    assert_eq!(
        (waiting.work.project_id, waiting.work.id, &waiting.work.name),
        (None, None, &None)
    );
}

fn choose(project: ProjectScope, kind: LevelKind, id: Uuid, level: Option<LevelId>) -> Mutation {
    Mutation::SetWorkPriority {
        project,
        work_kind: kind,
        id,
        level,
    }
}

fn to_note(tx: &MemoryTransaction) -> Option<Vec<(Object, u16)>> {
    let kind = QueryKind::WaitingToNote { observed_at: AT };
    let View::WaitingToNote(slots) = read_as(tx, Actor::Node(CONTROL), kind).unwrap() else {
        panic!("not waiting work");
    };
    slots
}

/// Tells the store what waits, as the scheduler does, at this time.
fn note(tx: &mut MemoryTransaction, at: Timestamp) {
    tx.put(
        RecordKey::Maintenance,
        Record::Maintenance(Maintenance {
            at,
            ..maintenance::clock(tx).unwrap()
        }),
    )
    .unwrap();
    let slots = to_note(tx).expect("what waits changed");
    let node = CONTROL;
    let sent = run(
        tx,
        internal(Actor::Node(node), Mutation::NoteWaiting { node, slots }),
    );
    assert_eq!(sent, Applied::Empty);
    assert_eq!(to_note(tx), None);
}

fn internal(actor: Actor, mutation: Mutation) -> CommandV2 {
    CommandV2 {
        actor,
        at: 0,
        operation: None,
        if_match: None,
        mutation,
    }
}

#[test]
fn waiting_apps_are_listed_by_level_and_then_by_how_long_they_wait() {
    let (mut tx, first, owner) = status_fixture(&[HOST], 1);
    let project = first.collection.project().unwrap();
    // Room for neither: each needs more than is free, but less than all.
    budget(&mut tx, 1_000);
    let mut host = fixture_node(&tx, HOST);
    host.cluster.placement.draining = true;
    put_node(&mut tx, host);
    note(&mut tx, AT + 5);
    let second = second_app(&mut tx, owner, first, 20);
    pin(&mut tx, second);
    note(&mut tx, AT + 9);
    let listed = |tx: &MemoryTransaction| -> Vec<_> {
        work(tx, owner, project)
            .waiting
            .into_iter()
            .map(|work| (work.work.id.unwrap(), work.work.level.name, work.since))
            .collect()
    };
    let high = String::from("High");
    let (since_first, since_second) = (Some(AT + 5), Some(AT + 9));
    assert_eq!(
        listed(&tx),
        [
            (first.id, high.clone(), since_first),
            (second.id, high.clone(), since_second),
        ]
    );
    // The first moves down, and neither forgets how long it waited.
    let down = choose(project, LevelKind::App, first.id, Some(LOW));
    assert_eq!(run(&mut tx, command(owner, 60, None, down)), Applied::Empty);
    assert_eq!(
        listed(&tx),
        [
            (second.id, high, since_second),
            (first.id, "Low".into(), since_first),
        ]
    );
    // A service that runs a database counts as that database.
    let database = crate::database_object(project, Uuid::from_u128(1_500));
    put_resource(
        &mut tx,
        Subject::Object(database),
        Resource::Database(Box::new(crate::Database {
            id: database.id,
            project,
            version: 1,
            spec: crate::DatabaseSpec {
                name: "orders".into(),
                engine: crate::testing::engines::served(),
                server: None,
            },
            service_id: Some(first.id),
            runtime: None,
            status: None,
        })),
    );
    assert_eq!(listed(&tx)[0].1, "Critical");
    let normal = choose(project, LevelKind::Database, database.id, Some(NORMAL));
    assert_eq!(
        run(&mut tx, command(owner, 61, None, normal)),
        Applied::Empty
    );
    assert_eq!(listed(&tx)[1].1, "Normal");
    // Its own level would do nothing, so it can only be taken away.
    for (op, level, expected) in [
        (62, Some(LOW), Applied::Rejected(ErrorCode::InvalidRequest)),
        (63, None, Applied::Empty),
    ] {
        let app = choose(project, LevelKind::App, first.id, level);
        assert_eq!(run(&mut tx, command(owner, op, None, app)), expected);
    }

    // What has room again is no longer noted once it has a machine.
    let mut host = fixture_node(&tx, HOST);
    host.cluster.placement.draining = false;
    put_node(&mut tx, host);
    assert_eq!(to_note(&tx), None);
    attest(&mut tx, HOST);
    reserve_replica(&mut tx, first, 0);
    assert_eq!(to_note(&tx), Some(vec![(second, 0)]));
}

#[test]
fn only_a_project_admin_chooses_a_level_and_only_for_what_exists() {
    let (mut tx, first, owner) = status_fixture(&[HOST], 1);
    let project = first.collection.project().unwrap();
    let (member, member_id) = put_person(&mut tx, 71, false);
    let (stranger, _) = put_person(&mut tx, 72, false);
    put_tenant(
        &mut tx,
        project,
        &[(member_id, OrganisationRole::Member, ProjectRole::Member)],
    );
    let app = |level| choose(project, LevelKind::App, first.id, level);
    let mut op = 100;
    let mut sent = |tx: &mut MemoryTransaction, actor, mutation| {
        op += 1;
        run(tx, command(actor, op, None, mutation))
    };
    for (actor, mutation, code) in [
        (member, app(Some(LOW)), ErrorCode::Forbidden),
        (stranger, app(Some(LOW)), ErrorCode::NotFound),
        (
            owner,
            app(Some(CRITICAL)),
            ErrorCode::PriorityLevelNotAllowed,
        ),
        (owner, app(Some(77)), ErrorCode::InvalidRequest),
        (
            owner,
            choose(project, LevelKind::App, Uuid::from_u128(9), Some(LOW)),
            ErrorCode::NotFound,
        ),
        (
            owner,
            choose(project, LevelKind::Vm, first.id, Some(LOW)),
            ErrorCode::NotFound,
        ),
        // A sandbox names its level when it is asked for.
        (
            owner,
            choose(project, LevelKind::Sandbox, first.id, Some(LOW)),
            ErrorCode::InvalidRequest,
        ),
        // Only the scheduler says what waits.
        (
            owner,
            Mutation::NoteWaiting {
                node: CONTROL,
                slots: Vec::new(),
            },
            ErrorCode::Unauthenticated,
        ),
    ] {
        assert_eq!(sent(&mut tx, actor, mutation), Applied::Rejected(code));
    }
    let view = |tx: &MemoryTransaction, actor| {
        read_as(tx, actor, QueryKind::ProjectPriority(project)).map(|view| match view {
            View::ProjectPriority(priority) => *priority,
            view => panic!("not a project's levels: {view:?}"),
        })
    };
    assert_eq!(view(&tx, stranger), Err(ErrorCode::NotFound));
    // It names apps, which a member does not see.
    assert_eq!(view(&tx, member), Err(ErrorCode::Forbidden));
    let before = view(&tx, owner).unwrap();
    assert_eq!((before.maximum, before.work.len()), (HIGH, 0));
    let allowed = before.levels.iter().map(|option| option.allowed);
    assert!(allowed.eq([false, true, true, true]));

    let generation = shown(&tx, owner, first).generation;
    assert_eq!(sent(&mut tx, owner, app(Some(LOW))), Applied::Empty);
    assert_eq!(view(&tx, owner).unwrap().work[0].level, LOW);
    // Nothing about the app itself changed, so nothing restarts.
    assert_eq!(shown(&tx, owner, first).generation, generation);
    assert_eq!(sent(&mut tx, owner, app(None)), Applied::Empty);
    assert_eq!(view(&tx, owner).unwrap().work, []);
    assert_eq!(tx.get(&RecordKey::ProjectPriority(project)).unwrap(), None);
}

#[test]
fn work_queue_does_not_promise_a_turn_to_a_virtual_machine_the_cluster_cannot_run() {
    let (mut tx, _, owner, project) = fixture_with_project();
    let mut host = fixture_node(&tx, HOST);
    host.inventory.platform = HostPlatform::Linux;
    put_node(&mut tx, host.clone());
    let volume = Object {
        collection: Collection::Volumes { project },
        id: Uuid::from_u128(1_010),
    };
    let created = Mutation::CreateVolume {
        snapshot_id: None,
        manager: Default::default(),
        object: volume,
        spec: VolumeSpec {
            name: String::new(),
            size_bytes: 4_096,
            placement: VolumePlacement::Scheduled,
        },
    };
    run(&mut tx, command(owner, 60, None, created));
    let plain = vm_spec(&host.inventory.architecture);
    let mut stored = plain.clone();
    let mut accelerated = plain.clone();
    if let PermanentConfig::Vm(vm) = &mut stored.workload {
        vm.volumes = vec![VolumeRef { id: volume.id }];
    }
    if let PermanentConfig::Vm(vm) = &mut accelerated.workload {
        vm.resources.gpu_memory_bytes = 1;
    }
    for (number, spec) in [plain, stored, accelerated].into_iter().enumerate() {
        let vm = object(project, PermanentKind::Vm, 1_011 + number as u128);
        let created = create(vm, spec, PermanentManager::Direct);
        resource_reply(run(
            &mut tx,
            command(owner, 61 + number as u64, None, created),
        ));
    }

    // The machine is empty but does not run virtual machines, and the disk of
    // the second one is on no machine yet.
    let waiting = work(&tx, owner, project).waiting;
    assert_eq!(waiting.len(), 3);
    for vm in waiting {
        assert_eq!(vm.work.kind, WorkKind::Vm);
        let expected = if vm.work.id == Some(Uuid::from_u128(1_012)) {
            WaitReason::NotReady
        } else {
            WaitReason::Machine
        };
        assert_eq!((vm.reason, vm.room), (expected, None));
    }
}

/// What the scheduler starts before this app takes room.
fn goes_first(tx: &MemoryTransaction, object: Object, tried: &[Object]) -> Option<Object> {
    let kind = QueryKind::PlacementTurn {
        object,
        replica: 0,
        time: SAMPLE,
        observed_at: AT,
        tried: tried.iter().map(|object| (*object, 0)).collect(),
    };
    let View::PlacementTurn(first) = read_as(tx, Actor::Node(CONTROL), kind).unwrap() else {
        panic!("not a turn");
    };
    first.map(|(object, _)| object)
}

#[test]
fn room_goes_to_the_highest_level_and_then_to_what_waited_longest() {
    let (mut tx, first, owner) = status_fixture(&[HOST], 1);
    let project = first.collection.project().unwrap();
    let second = second_app(&mut tx, owner, first, 40);
    pin(&mut tx, second);
    budget(&mut tx, 200);
    let level = |tx: &mut MemoryTransaction, op, app: Object, level| {
        let chosen = choose(project, LevelKind::App, app.id, level);
        assert_eq!(run(tx, command(owner, op, None, chosen)), Applied::Empty);
        // The command moved the clock, and the scheduler gives room only on a
        // machine it has just heard from.
        attest(tx, HOST);
    };
    level(&mut tx, 60, first, Some(LOW));
    assert_eq!(goes_first(&tx, first, &[]), Some(second));
    assert_eq!(goes_first(&tx, second, &[]), None);
    // One that could not start after all keeps nothing from the rest.
    assert_eq!(goes_first(&tx, first, &[second]), None);
    // Nor does one that fits nowhere: the first app needs 32, the second 80.
    budget(&mut tx, 35);
    assert_eq!(goes_first(&tx, first, &[]), None);

    // On one level the one that waits longest goes first, also when its ID
    // sorts last.
    level(&mut tx, 61, first, None);
    note(&mut tx, AT + 1);
    budget(&mut tx, 200);
    assert_eq!(goes_first(&tx, first, &[]), Some(second));
    assert_eq!(goes_first(&tx, second, &[]), None);
    let refused = read_as(
        &tx,
        owner,
        QueryKind::PlacementTurn {
            object: first,
            replica: 0,
            time: SAMPLE,
            observed_at: AT,
            tried: Vec::new(),
        },
    );
    assert_eq!(refused.err(), Some(ErrorCode::Unauthenticated));
}

#[test]
fn priority_stop_frees_only_the_needed_copy_and_keeps_its_reason() {
    use canaveral_domain_cluster::{GivesWay, PriorityInterruption, PriorityLevels};

    let (mut tx, first, owner) = status_fixture(&[HOST], 2);
    let project = first.collection.project().unwrap();
    budget(&mut tx, 74);
    for replica in 0..2 {
        reserve_replica(&mut tx, first, replica);
    }
    let second = second_app(&mut tx, owner, first, 20);
    pin(&mut tx, second);
    let schedule = |op| {
        command(
            Actor::Node(CONTROL),
            op,
            None,
            Mutation::SchedulePermanentPreemption {
                object: second,
                replica: 0,
                generation: 1,
                time: SAMPLE,
                observed_at: AT,
            },
        )
    };

    assert_eq!(
        at_committed_clock(&mut tx, schedule(121)),
        Applied::EphemeralHold(None)
    );
    let low = choose(project, LevelKind::App, first.id, Some(NORMAL));
    assert_eq!(
        at_committed_clock(&mut tx, command(owner, 120, None, low)),
        Applied::Empty
    );
    // Normal gives way by pausing. An app requires Stop, even below the waiter.
    assert_eq!(
        at_committed_clock(&mut tx, schedule(122)),
        Applied::EphemeralHold(None)
    );
    assert!(
        work(&tx, owner, project)
            .running
            .iter()
            .all(|row| row.priority_interruption.is_none())
    );

    let mut levels = PriorityLevels::default();
    let level = levels.rank(NORMAL).unwrap();
    levels.levels[level].gives_way = GivesWay::Stop;
    tx.put(
        RecordKey::PriorityLevels,
        Record::Resource(Resource::PriorityLevels(Box::new(levels))),
    )
    .unwrap();
    let status = work(&tx, owner, project);
    assert!(
        status.running.iter().all(|row| row.work.level.id == NORMAL),
        "{status:?}"
    );
    assert!(
        status
            .waiting
            .iter()
            .any(|row| { row.work.id == Some(second.id) && row.reason == WaitReason::Room }),
        "{status:?}"
    );
    let outcome = at_committed_clock(&mut tx, schedule(123));
    let Applied::EphemeralHold(Some(hold)) = outcome else {
        panic!("no priority hold: {outcome:?}");
    };
    assert_eq!(hold.node_id, HOST.node_id);
    let queue = work(&tx, owner, project);
    let stopping: Vec<_> = queue
        .running
        .iter()
        .filter(|row| row.priority_interruption == Some(PriorityInterruption::Stopping))
        .collect();
    let [stopped] = stopping.as_slice() else {
        panic!("expected exactly one stop: {queue:?}");
    };
    let mut delayed = tx.clone();
    maintenance::advance(&mut delayed, hold.expires_at + 1).unwrap();
    environment::maintain(&mut delayed, hold.expires_at + 1, true).unwrap();
    assert_eq!(
        environment::permanent_hold_node(
            &delayed,
            permanent_assignment(second, 0),
            hold.expires_at + 1,
        )
        .unwrap(),
        Some(HOST.node_id)
    );
    assert_eq!(
        work(&delayed, owner, project)
            .running
            .iter()
            .filter(|row| row.priority_interruption == Some(PriorityInterruption::Stopping))
            .count(),
        1
    );
    let replica = stopped.work.replica;
    assert_eq!(stopped.work.id, Some(first.id));
    assert!(matches!(
        placement(&tx, second, 0),
        View::ServicePlacement {
            decision: PlacementDecision::Blocked { .. },
            ..
        }
    ));
    assert!(matches!(
        remote(
            &mut tx,
            CONTROL,
            RemotePlacement::Release {
                object: first,
                replica
            }
        ),
        Applied::Resource(Resource::Node(_))
    ));
    let queue = work(&tx, owner, project);
    assert!(queue.waiting.iter().any(|row| {
        row.work.id == Some(first.id)
            && row.work.replica == replica
            && row.priority_interruption == Some(PriorityInterruption::Stopped)
    }));
    reserve_replica(&mut tx, second, 0);
    assert!(
        work(&tx, owner, project)
            .running
            .iter()
            .any(|row| { row.work.id == Some(first.id) && row.work.replica != replica })
    );
}

#[test]
fn the_scheduler_keeps_default_app_database_and_vm_reservations() {
    let (mut tx, app, owner) = status_fixture(&[HOST], 1);
    let project = app.collection.project().unwrap();
    place_replica(&mut tx, app, 0);
    let db_service = second_app(&mut tx, owner, app, 16);
    pin(&mut tx, db_service);
    place_replica(&mut tx, db_service, 0);
    let database = crate::database_object(project, id(1_604));
    put_resource(
        &mut tx,
        Subject::Object(database),
        Resource::Database(Box::new(crate::Database {
            id: database.id,
            project,
            version: 1,
            spec: crate::DatabaseSpec {
                name: "orders".into(),
                engine: crate::testing::engines::served(),
                server: None,
            },
            service_id: Some(db_service.id),
            runtime: None,
            status: None,
        })),
    );
    let vm = object(project, PermanentKind::Vm, 1_605);
    let host = fixture_node(&tx, HOST);
    resource_reply(run(
        &mut tx,
        command(
            owner,
            131,
            None,
            Mutation::CreateClusterVm {
                object: vm,
                spec: Box::new(vm_spec(&host.inventory.architecture)),
                manager: PermanentManager::Direct,
            },
        ),
    ));
    let revision = mutation::cluster_view::ledger(&scope::OwnerView::reader(&tx), HOST.node_id)
        .unwrap()
        .revision;
    let assigned = run(
        &mut tx,
        command(
            Actor::Node(CONTROL),
            134,
            None,
            Mutation::AssignPermanent {
                object: vm,
                replica: 0,
                generation: 1,
                node: HOST,
                expected_revision: revision,
            },
        ),
    );
    assert!(
        matches!(assigned, Applied::Resource(Resource::Node(_))),
        "{assigned:?}"
    );

    let challenger = object(project, PermanentKind::Service, 1_606);
    let mut desired = spec(PermanentKind::Service, 16);
    desired.name = "challenger".into();
    if let PermanentConfig::Service(service) = &mut desired.workload {
        service.replicas = 1;
    }
    resource_reply(run(
        &mut tx,
        command(
            owner,
            132,
            None,
            create(challenger, desired, PermanentManager::Direct),
        ),
    ));
    pin(&mut tx, challenger);
    tx.put(
        RecordKey::ProjectPriority(project),
        Record::ProjectPriority(Box::new(crate::ProjectPriority {
            maximum: Some(CRITICAL),
            work: vec![canaveral_domain_cluster::WorkLevel {
                kind: LevelKind::App,
                id: challenger.id,
                level: CRITICAL,
            }],
        })),
    )
    .unwrap();
    let ledger =
        mutation::cluster_view::ledger(&scope::OwnerView::reader(&tx), HOST.node_id).unwrap();
    budget(&mut tx, ledger.usage().0.cpu_millicores);
    attest(&mut tx, HOST);
    let before = work(&tx, owner, project);
    assert_eq!(before.running.len(), 3);
    assert!(
        before
            .waiting
            .iter()
            .any(|row| { row.work.id == Some(challenger.id) && row.reason == WaitReason::Room }),
        "{before:?}"
    );
    assert!(
        before
            .running
            .iter()
            .any(|row| row.work.id == Some(app.id) && row.work.level.id == HIGH)
    );
    assert!(
        before
            .running
            .iter()
            .any(|row| row.work.id == Some(db_service.id) && row.work.level.id == CRITICAL)
    );
    assert!(
        before
            .running
            .iter()
            .any(|row| row.work.id == Some(vm.id) && row.work.level.id == HIGH)
    );
    let outcome = at_committed_clock(
        &mut tx,
        command(
            Actor::Node(CONTROL),
            133,
            None,
            Mutation::SchedulePermanentPreemption {
                object: challenger,
                replica: 0,
                generation: 1,
                time: SAMPLE,
                observed_at: AT,
            },
        ),
    );
    assert_eq!(outcome, Applied::EphemeralHold(None));
    assert_eq!(work(&tx, owner, project).running, before.running);
    assert_eq!(
        mutation::cluster_view::ledger(&scope::OwnerView::reader(&tx), HOST.node_id).unwrap(),
        ledger
    );
}

#[test]
fn an_extra_copy_of_a_change_waits_for_a_higher_priority_app() {
    let mut cluster = moves::Cluster::new(&[HOST], 2);
    let first = cluster.service();
    let project = first.collection.project().unwrap();
    let second = second_app(&mut cluster.tx, cluster.owner, first, 16);
    pin(&mut cluster.tx, second);
    // Both apps need the last 32 millicores on the host.
    budget(&mut cluster.tx, 96);
    let chosen = choose(project, LevelKind::App, first.id, Some(LOW));
    assert_eq!(cluster.command(cluster.owner, None, chosen), Applied::Empty);
    let edited = resource_reply(cluster.edit(serde_json::json!({"name": "new-settings"})));
    cluster.step(RemotePlacement::ResolveImages {
        object: first,
        generation: edited.generation,
        images: Some(images()),
        failure: None,
    });
    let next = cluster.next_move(first).unwrap();
    assert!(matches!(next, ServiceMove::StartNew { .. }));
    cluster.step(RemotePlacement::Move {
        object: first,
        next,
    });
    let replica = *cluster.moves().standins.keys().next().unwrap();
    let turn = QueryKind::PlacementTurn {
        object: first,
        replica,
        time: SAMPLE,
        observed_at: AT,
        tried: Vec::new(),
    };
    let next = read_as(&cluster.tx, Actor::Node(CONTROL), turn).unwrap();
    assert_eq!(next, View::PlacementTurn(Some((second, 0))));
}

#[test]
fn extras_for_one_service_slot_use_its_priority_once() {
    use crate::MoveReason::{Change, Drain};

    for (reasons, victim_level, expected) in [
        (&[Drain][..], NORMAL, Some(Drain)),
        (&[Change][..], NORMAL, Some(Change)),
        (&[Drain, Change][..], NORMAL, Some(Change)),
        (&[Drain, Change][..], HIGH, None),
    ] {
        let (mut tx, service, owner) = status_fixture(&[HOST, SECOND], 1);
        assert_eq!(reserve_replica(&mut tx, service, 0), HOST);
        let mut draining = fixture_node(&tx, HOST);
        draining.cluster.placement.draining = true;
        put_node(&mut tx, draining);

        let project = service.collection.project().unwrap();
        let offer = sandbox_offer(&mut tx, SECOND, 1);
        let victim = start_sandbox(&mut tx, owner, project, 100, victim_level, &offer);
        let value = permanent::row(&tx, service).ok().unwrap();
        let mut extras = Vec::new();
        for &reason in reasons {
            let mut plan = Plan::new(Applied::Empty);
            let replica = container::moves::cover(
                &mut plan,
                &tx,
                service,
                &value,
                0,
                value.generation,
                reason,
            )
            .ok()
            .unwrap();
            for (key, row) in plan.writes {
                tx.put(key, row).unwrap();
            }
            extras.push((replica, reason));
        }
        attest(&mut tx, SECOND);
        // Check each extra against the same committed state. A hold installed
        // by the first check would otherwise hide a second interruption.
        for (replica, reason) in extras {
            let mut attempt = tx.clone();
            let hold = schedule_permanent_slot(&mut attempt, service, replica, 120);
            if expected == Some(reason) {
                let hold = hold.unwrap();
                assert_eq!(hold.node_id, SECOND.node_id);
                assert_eq!(hold.notices.len(), 1);
                assert_eq!(hold.notices[0].request_id, victim.id);
                maintenance::advance(&mut attempt, hold.notices[0].deadline).unwrap();
                environment::maintain(&mut attempt, hold.notices[0].deadline, true).unwrap();
                assert_eq!(
                    sandbox_row(&attempt, &victim).state,
                    EphemeralState::Pausing
                );
            } else {
                assert!(hold.is_none());
                assert_eq!(sandbox_row(&attempt, &victim).state, EphemeralState::Ready);
            }
        }
    }
}

#[test]
fn a_stack_release_waits_for_a_priority_stopped_copy_to_have_room() {
    use super::stack_releases as stack;
    use canaveral_domain_cluster::{GivesWay, PriorityInterruption, PriorityLevels};

    for rolling_back in [false, true] {
        let mut cluster = moves::Cluster::new(&[HOST], 2);
        let service = cluster.service();
        let project = service.collection.project().unwrap();
        let owner = cluster.owner;
        report_features(&mut cluster.tx, HOST, &[SERVICE_IMAGE_FEATURE]);
        budget(&mut cluster.tx, 96);
        let base = permanent::row(&cluster.tx, service).ok().unwrap().spec;
        let (first, _) = stack::release_spec(base.clone(), "first", false);
        let (second, _) = stack::release_spec(base.clone(), "second", false);
        let (third, _) = stack::release_spec(base, "third", false);
        let install = |cluster: &mut moves::Cluster, spec, intent| {
            stack::release(stack::send(
                cluster,
                stack::apply_target(service.id, spec, intent),
            ))
        };
        for (spec, intent) in [(first.clone(), 32_000), (second, 32_001)] {
            let started = install(&mut cluster, spec, intent);
            assert_eq!(
                stack::drive_pinned_release(&mut cluster, started).result,
                StackReleaseResult::Installed
            );
        }

        let mut levels = PriorityLevels::default();
        let level = levels.rank(NORMAL).unwrap();
        levels.levels[level].gives_way = GivesWay::Stop;
        cluster
            .tx
            .put(
                RecordKey::PriorityLevels,
                Record::Resource(Resource::PriorityLevels(Box::new(levels))),
            )
            .unwrap();
        assert_eq!(
            cluster.command(
                owner,
                None,
                choose(project, LevelKind::App, service.id, Some(NORMAL))
            ),
            Applied::Empty
        );
        let challenger = second_app(&mut cluster.tx, owner, service, 20);
        pin(&mut cluster.tx, challenger);
        budget(&mut cluster.tx, 74);
        attest(&mut cluster.tx, HOST);
        let hold = schedule_permanent(&mut cluster.tx, challenger, 32_002).unwrap();
        assert_eq!(hold.node_id, HOST.node_id);
        for _ in 0..6 {
            cluster.tick(2);
            cluster.control();
            cluster.hosts();
        }
        assert_eq!(cluster.serving(service).len(), 1);
        assert_eq!(cluster.serving(challenger).len(), 1);
        assert!(
            work(&cluster.tx, owner, project)
                .waiting
                .iter()
                .any(|copy| {
                    copy.work.id == Some(service.id)
                        && copy.priority_interruption == Some(PriorityInterruption::Stopped)
                })
        );

        let wanted = if rolling_back { first } else { third };
        let mut release = if rolling_back {
            stack::release(stack::send(
                &mut cluster,
                StackReleaseAction::RollBack {
                    to: None,
                    remove: false,
                    preview: false,
                    confirm: true,
                },
            ))
        } else {
            install(&mut cluster, wanted.clone(), 32_003)
        };
        for _ in 0..12 {
            release = stack::step(&mut cluster, &release);
            assert!(
                matches!(release.result, StackReleaseResult::Installing { .. }),
                "{release:?}"
            );
            stack::resolve_fixture_images(&mut cluster);
            cluster.tick(4);
            cluster.control();
            cluster.hosts();
            assert_eq!(cluster.serving(service).len(), 1);
            assert_eq!(cluster.serving(challenger).len(), 1);
        }

        budget(&mut cluster.tx, 136);
        assert_eq!(
            stack::drive_pinned_release(&mut cluster, release).result,
            StackReleaseResult::Installed
        );
        assert_eq!(cluster.serving(service).len(), 2);
        assert_eq!(cluster.serving(challenger).len(), 1);
        assert_eq!(
            permanent::row(&cluster.tx, service).ok().unwrap().spec,
            wanted
        );
    }
}

#[test]
fn a_stack_replacement_copy_only_pauses_the_sandbox_it_needs() {
    use super::stack_releases as stack;

    let hosts = [HOST, SECOND, THIRD];
    let mut cluster = moves::Cluster::new(&hosts, 2);
    let owner = cluster.owner;
    let service = cluster.service();
    let project = service.collection.project().unwrap();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 96);
    }
    let base = permanent::row(&cluster.tx, service).ok().unwrap().spec;
    let (first, _) = stack::release_spec(base.clone(), "first", false);
    let began = stack::release(stack::send(
        &mut cluster,
        stack::apply_target(service.id, first, 32_010),
    ));
    assert_eq!(
        stack::drive_pinned_release(&mut cluster, began).result,
        StackReleaseResult::Installed
    );

    let placements = cluster.serving(service);
    let spare = hosts
        .into_iter()
        .find(|host| placements.iter().all(|(_, used)| used != host))
        .unwrap();
    for host in hosts.into_iter().filter(|host| *host != spare) {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let offer = sandbox_offer(&mut cluster.tx, spare, 2);
    report_features(&mut cluster.tx, spare, &[SERVICE_IMAGE_FEATURE]);
    attest(&mut cluster.tx, spare);
    let (target, _) = stack::release_spec(base, "next", false);
    let began = stack::release(stack::send(
        &mut cluster,
        stack::apply_target(service.id, target, 32_018),
    ));
    let waiting = stack::step(&mut cluster, &began);
    stack::resolve_fixture_images(&mut cluster);
    let next = cluster.next_move(service).unwrap();
    assert!(matches!(next, ServiceMove::StartNew { .. }));
    cluster.step(RemotePlacement::Move {
        object: service,
        next,
    });
    // Both sandbox admissions take the spare room before the replacement is placed.
    let first = start_sandbox(&mut cluster.tx, owner, project, 32_012, NORMAL, &offer);
    let second = start_sandbox(&mut cluster.tx, owner, project, 32_015, NORMAL, &offer);
    let replica = *cluster.moves().standins.keys().next().unwrap();
    attest(&mut cluster.tx, spare);
    let hold = schedule_permanent_slot(&mut cluster.tx, service, replica, 32_019).unwrap();
    let [notice] = hold.notices.as_slice() else {
        panic!("the replacement needs one returned slot: {hold:?}")
    };
    assert_eq!(hold.node_id, spare.node_id);
    let (paused, untouched) = if notice.request_id == first.id {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(notice.request_id, paused.id);
    assert_eq!(
        sandbox_row(&cluster.tx, &untouched).state,
        EphemeralState::Ready
    );
    loop {
        let clock = maintenance::clock(&cluster.tx).unwrap().at;
        if clock >= notice.deadline {
            break;
        }
        cluster.tick(u8::try_from((notice.deadline - clock).min(4)).unwrap());
        cluster.hosts();
    }
    environment::maintain(&mut cluster.tx, notice.deadline, true).unwrap();
    assert_eq!(
        sandbox_row(&cluster.tx, &paused).state,
        EphemeralState::Pausing
    );
    assert_eq!(
        sandbox_row(&cluster.tx, &untouched).state,
        EphemeralState::Ready
    );
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    assert_eq!(cluster.serving(service).len(), 2);
    let returned = at_committed_clock(
        &mut cluster.tx,
        command(
            Actor::Node(spare),
            32_020,
            None,
            Mutation::PausedEphemeral {
                project,
                request_id: notice.request_id,
                generation: notice.generation,
                lease_id: notice.lease_id,
                files_missing: false,
            },
        ),
    );
    assert!(
        matches!(returned, Applied::Resource(Resource::Ephemeral(value)) if value.state == EphemeralState::Resuming)
    );
    assert_eq!(
        stack::drive_pinned_release(&mut cluster, waiting).result,
        StackReleaseResult::Installed
    );
    let still_ready = sandbox_row(&cluster.tx, &untouched);
    assert_eq!(still_ready.state, EphemeralState::Ready);
    assert_eq!(still_ready.lease, untouched.lease);
}
