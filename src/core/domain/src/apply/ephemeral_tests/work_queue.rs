//! What the work queue shows about borrowed environments, and to whom.

use super::*;
use canaveral_domain_cluster::{MissingRoom, WaitReason, WorkKind, WorkQueue};

const OTHER: ProjectScope = ProjectScope {
    organisation_id: Uuid::from_u128(20_001),
    project_id: Uuid::from_u128(20_002),
};

fn work(tx: &impl Reader, actor: Actor, kind: QueryKind) -> WorkQueue {
    let View::WorkQueue(queue) = read_as(tx, actor, kind).unwrap() else {
        panic!("not a work queue");
    };
    *queue
}

fn all(tx: &impl Reader, operator: Actor) -> WorkQueue {
    work(tx, operator, QueryKind::WorkQueue)
}

fn wait(tx: &mut MemoryTransaction, actor: Actor, scope: ProjectScope, number: u64, cost: u64) {
    state(
        send(
            tx,
            actor,
            number,
            10,
            submit(scope, id(number.into()), spec(cost)),
        ),
        EphemeralState::Waiting,
    );
}

fn reasons(queue: &WorkQueue) -> Vec<WaitReason> {
    queue.waiting.iter().map(|work| work.reason).collect()
}

/// The IDs of the work that would make room for the first waiting work.
fn held_by(room: Option<&MissingRoom>) -> Vec<Option<Uuid>> {
    let room = room.as_ref().expect("waits for room");
    room.held_by.iter().map(|work| work.id).collect()
}

#[test]
fn work_queue_order_is_the_order_requests_are_admitted_in() {
    let (mut tx, operator, owner, account) = world();
    // Three organisations, one with two projects, with unequal costs and
    // priorities, and enough requests for the low ones to age.
    let projects = [
        project(100, 1),
        project(100, 2),
        project(200, 1),
        project(300, 1),
    ];
    let mut rng = Rng(312);
    let mut number = 0;
    for scope in projects {
        put_tenant(
            &mut tx,
            scope,
            &[(account, OrganisationRole::Owner, ProjectRole::Admin)],
        );
    }
    for _ in 0..15 {
        for scope in projects {
            number += 1;
            let wanted = EphemeralSpec {
                priority: rng.next(8) as u8,
                ..spec(50 + 50 * rng.next(8))
            };
            state(
                send(
                    &mut tx,
                    owner,
                    number,
                    10,
                    submit(scope, id(number.into()), wanted),
                ),
                EphemeralState::Waiting,
            );
        }
    }
    let admit = |tx: &mut MemoryTransaction, op| {
        let admission = admit_and_clear(tx, owner, op);
        admission.request_id
    };
    // Counters that differ between projects must not disturb the forecast.
    for turn in 0..7 {
        admit(&mut tx, 1_000 + turn * 3);
    }
    let waiting = all(&tx, operator).waiting;
    assert_eq!(waiting.len(), number as usize - 7);
    for (index, work) in waiting.iter().enumerate() {
        assert_eq!(work.position, Some(index as u32 + 1));
        assert_eq!(work.reason, WaitReason::Turn);
    }
    let own = projects.map(|scope| {
        let queue = work(&tx, owner, QueryKind::ProjectWorkQueue(scope));
        (
            scope,
            queue
                .waiting
                .iter()
                .map(|work| work.work.id.unwrap())
                .collect::<Vec<_>>(),
        )
    });
    let mut admitted = Vec::new();
    for turn in 0..waiting.len() as u64 {
        admitted.push(admit(&mut tx, 2_000 + turn * 3));
    }
    assert!(choose(&tx, 20).is_none());
    // The operator is no member, so the forecast names organisations and
    // sizes; those follow the admissions one by one.
    for (work, request) in waiting.iter().zip(&admitted) {
        assert_eq!(work.work.id, None);
        let request = projects
            .iter()
            .find_map(|&scope| {
                match object_resource(&tx, obj(Collection::Ephemeral { project: scope }, *request))
                {
                    Ok(Some(Resource::Ephemeral(value))) => Some(value),
                    _ => None,
                }
            })
            .unwrap();
        assert_eq!(work.work.organisation_id, request.project.organisation_id);
        assert_eq!(work.work.resources, request.spec.resources);
    }
    for (scope, forecast) in own {
        let served: Vec<_> = admitted
            .iter()
            .copied()
            .filter(|request| generation_of(&tx, scope, *request).is_some())
            .collect();
        assert_eq!(forecast, served, "{scope:?}");
    }
}

#[test]
fn work_queue_says_why_each_request_waits() {
    let (mut tx, operator, owner, _) = world();
    for (number, cost) in [(1, 500), (2, 300)] {
        wait(&mut tx, owner, PROJECT, number, cost);
        admit_live(&mut tx, number + 10, 10, id(u128::from(number) + 700));
    }
    // 50 of the 850 that ordinary work may use are left.
    wait(&mut tx, owner, PROJECT, 3, 300);
    wait(&mut tx, owner, PROJECT, 4, 50);
    wait(&mut tx, owner, PROJECT, 5, 850);
    let read = |tx: &MemoryTransaction| work(tx, owner, QueryKind::ProjectWorkQueue(PROJECT));
    let queue = read(&tx);
    assert_eq!(
        reasons(&queue),
        [WaitReason::Room, WaitReason::Turn, WaitReason::Room]
    );
    let running: BTreeSet<_> = queue.running.iter().map(|work| work.work.id).collect();
    assert_eq!(running, [Some(id(1)), Some(id(2))].into());
    assert!(
        queue
            .running
            .iter()
            .all(|work| work.node_id.is_none() && work.until.is_some())
    );
    // The second ends no sooner, but it alone is enough.
    assert_eq!(queue.waiting[0].since, Some(10));
    assert_eq!(held_by(queue.waiting[0].room.as_ref()).len(), 1);
    assert!(queue.waiting[1].room.is_none());
    assert_eq!(
        held_by(queue.waiting[2].room.as_ref()).len(),
        2,
        "the largest needs all of it"
    );
    // A project does not learn how full the machine is. The operator does.
    assert_eq!(queue.waiting[0].room.as_ref().unwrap().missing, None);
    let seen = all(&tx, operator);
    assert_eq!(
        seen.waiting[0].room.as_ref().unwrap().missing,
        Some(cpu(250))
    );
    assert!(
        seen.running
            .iter()
            .all(|work| work.node_id == Some(HOST.node_id))
    );

    // A smaller machine is full for the second too, and can never take the
    // third.
    let mut host = fixture_node(&tx, HOST);
    host.cluster.budgets.ephemeral = cpu(990);
    put_node(&mut tx, host);
    let queue = read(&tx);
    assert_eq!(
        reasons(&queue),
        [WaitReason::Room, WaitReason::Room, WaitReason::TooLarge]
    );
    assert!(queue.waiting[2].room.is_none());

    // A project at its limit waits for that, whatever room there is.
    let mut policy = EphemeralPolicy::default();
    policy.held.resources = cpu(800);
    let reduction = Mutation::SetEphemeralPolicy {
        scope: EphemeralScope::Project { project: PROJECT },
        policy,
    };
    assert!(matches!(
        send(&mut tx, owner, 30, 10, reduction),
        Applied::EphemeralPolicyChanged { .. }
    ));
    assert_eq!(reasons(&read(&tx)), [WaitReason::Limit; 3]);

    // Reading changed nothing, and no machine is left to run any of it.
    let mut host = fixture_node(&tx, HOST);
    host.cluster.placement.draining = true;
    put_node(&mut tx, host);
    let reset = Mutation::SetEphemeralPolicy {
        scope: EphemeralScope::Project { project: PROJECT },
        policy: EphemeralPolicy::default(),
    };
    send(&mut tx, owner, 31, 10, reset);
    let queue = read(&tx);
    assert_eq!(reasons(&queue), [WaitReason::Machine; 3]);
    assert_eq!(queue.running.len(), 2);
}

#[test]
fn work_queue_keeps_other_tenants_out_of_sight() {
    let (mut tx, operator, owner, _) = world();
    let (stranger, account) = put_person(&mut tx, 40, false);
    put_tenant(
        &mut tx,
        OTHER,
        &[(account, OrganisationRole::Owner, ProjectRole::Viewer)],
    );
    let (tenant, account) = put_person(&mut tx, 41, false);
    let grant = project(OTHER.organisation_id.as_u128(), 20_003);
    put_tenant(
        &mut tx,
        grant,
        &[(account, OrganisationRole::Owner, ProjectRole::Admin)],
    );
    // The machine is full of one tenant's work, and both wait.
    wait(&mut tx, owner, PROJECT, 1, 800);
    admit_live(&mut tx, 11, 10, id(701));
    wait(&mut tx, owner, PROJECT, 2, 400);
    wait(&mut tx, tenant, grant, 3, 500);

    let own = work(&tx, tenant, QueryKind::ProjectWorkQueue(grant));
    assert!(own.running.is_empty());
    assert_eq!(own.waiting.len(), 1);
    let waiting = &own.waiting[0];
    assert_eq!((waiting.work.id, waiting.position), (Some(id(3)), Some(1)));
    // It waits for room, and nothing says who has it or how much is short.
    assert_eq!((waiting.reason, &waiting.room), (WaitReason::Room, &None));

    // Without a role there, a project's queue does not exist.
    for (actor, scope) in [(stranger, PROJECT), (tenant, PROJECT), (operator, PROJECT)] {
        assert_eq!(
            read_as(&tx, actor, QueryKind::ProjectWorkQueue(scope)).unwrap_err(),
            read_as(
                &tx,
                actor,
                QueryKind::ProjectWorkQueue(project(77_001, 77_002))
            )
            .unwrap_err(),
        );
    }
    for actor in [owner, tenant, stranger, HOST_ACTOR] {
        assert!(read_as(&tx, actor, QueryKind::WorkQueue).is_err());
    }

    // The operator sees that work takes room and waits, not what it is.
    let queue = all(&tx, operator);
    assert_eq!((queue.running.len(), queue.waiting.len()), (1, 2));
    let shown = queue
        .running
        .iter()
        .map(|work| &work.work)
        .chain(queue.waiting.iter().map(|work| &work.work))
        .chain(
            queue
                .waiting
                .iter()
                .flat_map(|work| &work.room.as_ref().unwrap().held_by),
        )
        .collect::<Vec<_>>();
    assert_eq!(shown.len(), 5);
    for work in shown {
        assert_eq!(work.kind, WorkKind::Sandbox);
        assert_eq!((work.project_id, work.id, &work.name), (None, None, &None));
    }
}
