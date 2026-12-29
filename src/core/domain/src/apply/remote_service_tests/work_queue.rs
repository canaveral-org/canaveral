//! What the work queue shows about apps and virtual machines.

use super::*;
use crate::testing::compute::vm_spec;
use canaveral_domain_cluster::{WaitReason, WaitingWork, WorkKind, WorkQueue};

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
