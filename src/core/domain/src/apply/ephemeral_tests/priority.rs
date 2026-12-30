use super::*;
use crate::{EphemeralHoldGrant, LevelKind, PriorityLevels};
use canaveral_domain_cluster::WaitReason;

const IMAGE: &str = "priority:1";

fn priority_spec(level: LevelKind, resources: Resources) -> EphemeralSpec {
    EphemeralSpec {
        priority: 0,
        level: Some(PriorityLevels::default().defaults[&level]),
        resources,
        ..sandbox(IMAGE)
    }
}

fn submit_priority(
    tx: &mut MemoryTransaction,
    owner: Actor,
    request: u64,
    level: LevelKind,
    resources: Resources,
) {
    state(
        send(
            tx,
            owner,
            request,
            10,
            submit(PROJECT, id(request.into()), priority_spec(level, resources)),
        ),
        EphemeralState::Waiting,
    );
}

fn ready(tx: &mut MemoryTransaction, request: u64, offer: EphemeralOffer) -> Uuid {
    let expected = choose_offered(tx, &[offer]).unwrap();
    assert_eq!(expected.request_id, id(request.into()));
    let lease_id = id(u128::from(request) + 1_000);
    state(
        send(
            tx,
            CONTROL_ACTOR,
            request + 1_000,
            10,
            Mutation::AdmitOfferedEphemeral { expected, lease_id },
        ),
        EphemeralState::Admitted,
    );
    state(
        send(
            tx,
            Actor::Node(expected.node),
            request + 2_000,
            10,
            Mutation::ReadyEphemeral {
                project: PROJECT,
                request_id: expected.request_id,
                generation: expected.generation,
                lease_id,
                startup_millis: None,
                admitted_at: None,
            },
        ),
        EphemeralState::Ready,
    );
    lease_id
}

fn schedule(
    tx: &mut MemoryTransaction,
    operation: u64,
    offers: Vec<EphemeralOffer>,
) -> Option<EphemeralHoldGrant> {
    let at = now(tx).max(10);
    let Applied::EphemeralHold(hold) = send(
        tx,
        CONTROL_ACTOR,
        operation,
        at,
        Mutation::SchedulePriorityPreemption { offers },
    ) else {
        panic!("priority scheduling did not return a hold");
    };
    hold
}

#[test]
fn priority_notice_keeps_one_hold_and_waits_for_a_slow_pause() {
    let (mut tx, owner) = sandbox_world(2);
    let mut host = fixture_node(&tx, HOST);
    host.cluster.budgets.ephemeral.disk_bytes = 3 * 512;
    put_node(&mut tx, host);
    let offer = offer(HOST, &[IMAGE]);
    for request in [1, 2] {
        submit_priority(
            &mut tx,
            owner,
            request,
            LevelKind::Sandbox,
            amounts(SANDBOX),
        );
        ready(&mut tx, request, offer.clone());
    }
    for request in [3, 4] {
        submit_priority(&mut tx, owner, request, LevelKind::App, amounts(SANDBOX));
    }
    let hold = schedule(&mut tx, 20, vec![offer.clone()]).unwrap();
    assert_eq!(hold.notices.len(), 1);
    let noticed = &hold.notices[0];
    assert!(schedule(&mut tx, 21, vec![offer.clone()]).is_none());
    tick_until(&mut tx, noticed.deadline);
    tick_until(&mut tx, hold.expires_at + 1);
    assert_eq!(
        request_state(&tx, PROJECT, noticed.request_id).state,
        EphemeralState::Pausing
    );
    assert!(schedule(&mut tx, 22, vec![offer.clone()]).is_none());
    let other = if noticed.request_id == id(1) {
        id(2)
    } else {
        id(1)
    };
    assert_eq!(
        request_state(&tx, PROJECT, other).state,
        EphemeralState::Ready
    );
    let at = now(&tx);
    state(
        send(
            &mut tx,
            HOST_ACTOR,
            23,
            at,
            Mutation::PausedEphemeral {
                project: PROJECT,
                request_id: noticed.request_id,
                generation: noticed.generation,
                lease_id: noticed.lease_id,
                files_missing: false,
            },
        ),
        EphemeralState::Resuming,
    );
    let admission = choose_offered(&tx, &[offer]).unwrap();
    assert_eq!(admission.request_id, id(3));
}

#[test]
fn priority_notice_respects_the_paused_disk_budget() {
    use crate::settings::{edit, SettingsPlace, PAUSED_MICROVM_DISK_BUDGET};

    let (mut tx, operator, owner, _) = world();
    let mut node = fixture_node(&tx, HOST);
    node.inventory = inventory([8, 1 << 30, 1 << 30, 0], AT);
    node.cluster.budgets = NodeBudgets {
        ephemeral: amounts([1000, 1 << 20, 1024, 0]),
        ..Default::default()
    };
    put_node(&mut tx, node);
    let offer = offer(HOST, &[IMAGE]);
    let place = SettingsPlace::Machine {
        node_id: HOST.node_id,
    };
    let key = PAUSED_MICROVM_DISK_BUDGET.key;
    let limit_disk = |tx: &mut MemoryTransaction, version, limit: u64| {
        let edit = edit(place, key, false, Some(limit.into()), None).unwrap();
        let mut change = command(
            operator,
            900 + version,
            Some(version),
            Mutation::ChangeSetting {
                place,
                key: key.into(),
                edit,
            },
        );
        change.at = 10;
        assert_eq!(run(tx, change), Applied::Empty);
    };
    limit_disk(&mut tx, 1, 0);
    submit_priority(&mut tx, owner, 1, LevelKind::Sandbox, amounts(SANDBOX));
    ready(&mut tx, 1, offer.clone());
    submit_priority(&mut tx, owner, 2, LevelKind::App, amounts(SANDBOX));
    assert!(schedule(&mut tx, 20, vec![offer.clone()]).is_none());
    assert_eq!(
        request_state(&tx, PROJECT, id(1)).state,
        EphemeralState::Ready
    );
    limit_disk(&mut tx, 2, 20);
    let hold = schedule(&mut tx, 21, vec![offer]).unwrap();
    assert_eq!(hold.notices.len(), 1);
    limit_disk(&mut tx, 3, 0);
    tick_until(&mut tx, hold.notices[0].deadline);
    assert_eq!(
        request_state(&tx, PROJECT, id(1)).state,
        EphemeralState::Ready
    );
}

#[test]
fn another_free_machine_averts_a_priority_pause() {
    for expire_first in [false, true] {
        let (mut tx, owner) = sandbox_world(1);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 1024;
        put_node(&mut tx, host);
        second_host(&mut tx);
        let mut second = fixture_node(&tx, SECOND);
        second.inventory = fixture_node(&tx, HOST).inventory;
        put_node(&mut tx, second);
        let first = offer(HOST, &[IMAGE]);
        let second = offer(SECOND, &[IMAGE]);
        submit_priority(&mut tx, owner, 1, LevelKind::Sandbox, amounts(SANDBOX));
        ready(&mut tx, 1, first.clone());
        submit_priority(&mut tx, owner, 2, LevelKind::App, amounts(SANDBOX));
        let blocker = ready(&mut tx, 2, second.clone());
        submit_priority(&mut tx, owner, 3, LevelKind::App, amounts(SANDBOX));
        let offers = vec![first, second];
        let hold = schedule(&mut tx, 20, offers.clone()).unwrap();
        assert_eq!(hold.node_id, HOST.node_id);
        let generation = generation_of(&tx, PROJECT, id(2)).unwrap();
        send(
            &mut tx,
            Actor::Node(SECOND),
            21,
            10,
            Mutation::FailEphemeral {
                project: PROJECT,
                request_id: id(2),
                generation,
                lease_id: blocker,
            },
        );
        if expire_first {
            tick_until(&mut tx, hold.notices[0].deadline);
        }
        let expected = choose_offered(&tx, &offers).unwrap();
        assert_eq!((expected.request_id, expected.node), (id(3), SECOND));
        let at = now(&tx);
        state(
            send(
                &mut tx,
                CONTROL_ACTOR,
                22,
                at,
                Mutation::AdmitOfferedEphemeral {
                    expected,
                    lease_id: id(1_003),
                },
            ),
            EphemeralState::Admitted,
        );
        let victim = request_state(&tx, PROJECT, id(1));
        assert_eq!(victim.state, EphemeralState::Ready);
        assert!(victim.lease.unwrap().notice_hold.is_none());
    }
}

#[test]
fn identical_victims_are_grouped_and_a_limited_search_does_not_block_the_next_request() {
    for varied in [false, true] {
        let (mut tx, owner) = sandbox_world(16);
        let mut host = fixture_node(&tx, HOST);
        host.inventory = inventory([32, 1 << 30, 1 << 30, 0], AT);
        host.cluster.budgets.ephemeral = amounts([16_000, 160 << 20, 32 * 512, 0]);
        put_node(&mut tx, host);
        let mut offer = offer(HOST, &[IMAGE]);
        offer.largest = amounts([8_000, 16 << 20, 8 * 512, 0]);
        for request in 1..=16 {
            let memory = if varied { request << 20 } else { 1 << 20 };
            submit_priority(
                &mut tx,
                owner,
                request,
                LevelKind::Sandbox,
                amounts([1000, memory, 512, 0]),
            );
            ready(&mut tx, request, offer.clone());
        }
        submit_priority(
            &mut tx,
            owner,
            17,
            LevelKind::App,
            amounts([8_000, 8 << 20, 8 * 512, 0]),
        );
        submit_priority(&mut tx, owner, 18, LevelKind::App, amounts(SANDBOX));
        let hold = schedule(&mut tx, 30, vec![offer]).unwrap();
        assert_eq!(hold.notices.len(), if varied { 1 } else { 8 });
        let View::WorkQueue(queue) =
            read_at_ten(&tx, owner, QueryKind::ProjectWorkQueue(PROJECT)).unwrap()
        else {
            panic!("missing work queue");
        };
        let row = queue
            .waiting
            .iter()
            .find(|row| row.work.id == Some(id(17)))
            .unwrap();
        assert_eq!(
            row.reason,
            if varied {
                WaitReason::InterruptionSearchLimit
            } else {
                WaitReason::Room
            }
        );
    }
}
