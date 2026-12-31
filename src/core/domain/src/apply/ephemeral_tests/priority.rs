use super::*;
use crate::{EphemeralHoldGrant, LevelKind, PriorityLevels};
use canaveral_domain_cluster::{CRITICAL, HIGH, LOW, NORMAL, WaitReason};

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
    submit_spec(tx, owner, request, priority_spec(level, resources));
}

fn submit_spec(tx: &mut MemoryTransaction, owner: Actor, request: u64, spec: EphemeralSpec) {
    state(
        send(
            tx,
            owner,
            request,
            now(tx).max(10),
            submit(PROJECT, id(request.into()), spec),
        ),
        EphemeralState::Waiting,
    );
}

fn ready(tx: &mut MemoryTransaction, request: u64, offer: EphemeralOffer) -> Uuid {
    let expected = choose_offered(tx, &[offer]).unwrap();
    assert_eq!(expected.request_id, id(request.into()));
    let lease_id = id(u128::from(request) + 1_000);
    let at = now(tx).max(10);
    state(
        send(
            tx,
            CONTROL_ACTOR,
            request + 1_000,
            at,
            Mutation::AdmitOfferedEphemeral { expected, lease_id },
        ),
        EphemeralState::Admitted,
    );
    state(
        send(
            tx,
            Actor::Node(expected.node),
            request + 2_000,
            at,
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

fn paused(tx: &mut MemoryTransaction, op: u64, notice: &EphemeralNotice) {
    let at = now(tx);
    state(
        send(
            tx,
            Actor::Node(notice.node),
            op,
            at,
            Mutation::PausedEphemeral {
                project: PROJECT,
                request_id: notice.request_id,
                generation: notice.generation,
                lease_id: notice.lease_id,
                files_missing: false,
            },
        ),
        EphemeralState::Resuming,
    );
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
    assert_eq!(recorded_hold_id(&tx, HOST.node_id), Some(hold.hold_id));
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
    paused(&mut tx, 23, noticed);
    let admission = choose_offered(&tx, &[offer]).unwrap();
    assert_eq!(admission.request_id, id(3));
}

#[test]
fn low_sandboxes_pause_first_and_only_for_higher_work() {
    for (running, challenger, expected) in [
        ([NORMAL, LOW], HIGH, Some(id(2))),
        ([NORMAL, LOW], NORMAL, Some(id(2))),
        ([CRITICAL, HIGH], HIGH, None),
        ([CRITICAL, CRITICAL], CRITICAL, None),
    ] {
        let (mut tx, owner) = sandbox_world(2);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 3 * SANDBOX[2];
        put_node(&mut tx, host);
        let offer = offer(HOST, &[IMAGE]);
        let levels = PriorityLevels {
            project_maximum: CRITICAL,
            ..PriorityLevels::default()
        };
        tx.put(
            RecordKey::PriorityLevels,
            Record::Resource(Resource::PriorityLevels(Box::new(levels))),
        )
        .unwrap();
        let at_level = |level| EphemeralSpec {
            level: Some(level),
            ..priority_spec(LevelKind::Sandbox, amounts(SANDBOX))
        };
        for (request, level) in (1..=2).zip(running) {
            submit_spec(&mut tx, owner, request, at_level(level));
            ready(&mut tx, request, offer.clone());
        }
        submit_spec(&mut tx, owner, 3, at_level(challenger));
        let hold = schedule(&mut tx, 20, vec![offer]);
        if let Some(expected) = expected {
            let hold = hold.unwrap();
            let [notice] = hold.notices.as_slice() else {
                panic!("one Low sandbox should be noticed");
            };
            assert_eq!(notice.request_id, expected);
            tick_until(&mut tx, notice.deadline);
            assert_eq!(
                request_state(&tx, PROJECT, expected).state,
                EphemeralState::Pausing
            );
            assert_eq!(
                request_state(&tx, PROJECT, id(1)).state,
                EphemeralState::Ready
            );
        } else {
            assert!(hold.is_none());
            for request in [id(1), id(2)] {
                assert_eq!(
                    request_state(&tx, PROJECT, request).state,
                    EphemeralState::Ready
                );
            }
        }
    }
}

#[test]
fn a_machine_kept_for_older_work_does_not_avert_a_priority_pause() {
    let (mut tx, owner) = sandbox_world(1);
    let mut host = fixture_node(&tx, HOST);
    host.cluster.budgets.ephemeral.disk_bytes = 4 * SANDBOX[2];
    put_node(&mut tx, host);
    second_host(&mut tx);
    let mut second = fixture_node(&tx, SECOND);
    second.inventory = fixture_node(&tx, HOST).inventory;
    second.cluster.budgets.ephemeral.cpu_millicores *= 2;
    second.cluster.budgets.ephemeral.memory_bytes *= 2;
    put_node(&mut tx, second);

    let first = offer(HOST, &[IMAGE]);
    let mut second = offer(SECOND, &[IMAGE]);
    second.largest = amounts(SANDBOX.map(|part| part * 2));
    let offers = vec![first.clone(), second.clone()];
    let large = EphemeralSpec {
        queue_deadline: 1_000,
        ..priority_spec(LevelKind::App, second.largest)
    };
    submit_spec(&mut tx, owner, 1, large);
    tick_until(&mut tx, 10 + KEEP_ROOM_AFTER_SECONDS - 5);
    let small = |level| EphemeralSpec {
        queue_deadline: 1_000,
        ..priority_spec(level, amounts(SANDBOX))
    };
    // Keep the large one off the host just long enough to start the blocker.
    let mut small_offer = second.clone();
    small_offer.largest = amounts(SANDBOX);
    submit_spec(&mut tx, owner, 2, small(LevelKind::App));
    ready(&mut tx, 2, small_offer);
    submit_spec(&mut tx, owner, 3, small(LevelKind::Sandbox));
    ready(&mut tx, 3, first);
    submit_spec(&mut tx, owner, 4, small(LevelKind::App));
    tick_until(&mut tx, 10 + KEEP_ROOM_AFTER_SECONDS + 10);
    assert_eq!(
        environment::queue(&tx).unwrap().kept_for(),
        &[request_state(&tx, PROJECT, id(1)).sequence]
    );
    assert_eq!(
        environment::choose_offered(&tx, now(&tx), &offers).ok(),
        Some(None)
    );

    let hold = schedule(&mut tx, 20, offers.clone()).unwrap();
    let [notice] = hold.notices.as_slice() else {
        panic!("one sandbox should be noticed");
    };
    assert_eq!((hold.node_id, notice.request_id), (HOST.node_id, id(3)));
    tick_until(&mut tx, notice.deadline);
    assert_eq!(
        request_state(&tx, PROJECT, id(3)).state,
        EphemeralState::Pausing
    );
    paused(&mut tx, 21, notice);
    let next = environment::choose_offered(&tx, now(&tx), &offers)
        .ok()
        .unwrap()
        .unwrap();
    assert_eq!((next.request_id, next.node), (id(4), HOST));
}

#[test]
fn a_machine_kept_for_older_work_is_excluded_from_pause_selection() {
    let (mut tx, owner) = sandbox_world(2);
    let mut host = fixture_node(&tx, HOST);
    host.cluster.budgets.ephemeral.disk_bytes = 3 * SANDBOX[2];
    put_node(&mut tx, host);
    let mut host = offer(HOST, &[IMAGE]);
    let small_offer = host.clone();
    host.largest = amounts(SANDBOX.map(|part| 2 * part));
    submit_spec(
        &mut tx,
        owner,
        1,
        EphemeralSpec {
            queue_deadline: 1_000,
            ..priority_spec(LevelKind::App, host.largest)
        },
    );
    tick_until(&mut tx, 10 + KEEP_ROOM_AFTER_SECONDS - 5);
    for (request, level) in [(2, LevelKind::App), (3, LevelKind::Sandbox)] {
        submit_spec(
            &mut tx,
            owner,
            request,
            EphemeralSpec {
                queue_deadline: 1_000,
                ..priority_spec(level, amounts(SANDBOX))
            },
        );
        ready(&mut tx, request, small_offer.clone());
    }
    submit_spec(
        &mut tx,
        owner,
        4,
        EphemeralSpec {
            queue_deadline: 1_000,
            ..priority_spec(LevelKind::App, amounts(SANDBOX))
        },
    );
    // The older waiter cannot interrupt the running High sandbox.
    // Without a reservation for it, the newer waiter can use the Normal one.
    let hold = schedule(&mut tx.clone(), 20, vec![host.clone()]).unwrap();
    assert_eq!(hold.notices[0].request_id, id(3));
    tick_until(&mut tx, 10 + KEEP_ROOM_AFTER_SECONDS + 10);
    assert_eq!(
        environment::queue(&tx).unwrap().kept_for(),
        &[request_state(&tx, PROJECT, id(1)).sequence]
    );
    assert!(schedule(&mut tx, 20, vec![host]).is_none());
    assert_eq!(
        request_state(&tx, PROJECT, id(3)).state,
        EphemeralState::Ready
    );
}

#[test]
fn a_waiting_sandbox_replaces_its_fenced_hold_and_cancellation_withdraws_it() {
    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let mut rng = Rng(u64::from_le_bytes(random));
    for cancel in [None, Some(false), Some(true)] {
        let (mut tx, owner) = sandbox_world(1);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 2 * SANDBOX[2];
        put_node(&mut tx, host);
        second_host(&mut tx);
        let mut other = fixture_node(&tx, SECOND);
        other.inventory = fixture_node(&tx, HOST).inventory;
        put_node(&mut tx, other);
        let hosts = if rng.next(2) == 0 {
            [HOST, SECOND]
        } else {
            [SECOND, HOST]
        };
        let [first, second] = hosts.map(|node| offer(node, &[IMAGE]));
        for (request, offer) in [(1, &first), (2, &second)] {
            submit_priority(
                &mut tx,
                owner,
                request,
                LevelKind::Sandbox,
                amounts(SANDBOX),
            );
            ready(&mut tx, request, offer.clone());
        }
        submit_priority(&mut tx, owner, 3, LevelKind::App, amounts(SANDBOX));
        let original = schedule(&mut tx, 20, vec![first.clone()]).unwrap();
        assert_eq!(original.notices[0].request_id, id(1));
        let mut fenced = fixture_node(&tx, hosts[0]);
        fenced.cluster.placement.fenced = true;
        put_node(&mut tx, fenced.clone());
        let at = now(&tx);
        let cancel_waiter = |tx: &mut MemoryTransaction| {
            state(
                send(
                    tx,
                    owner,
                    22,
                    at,
                    Mutation::CancelEphemeral {
                        project: PROJECT,
                        request_id: id(3),
                        generation: LIVE,
                    },
                ),
                EphemeralState::Cancelled,
            );
        };
        let deadline = if cancel == Some(false) {
            cancel_waiter(&mut tx);
            original.notices[0].deadline
        } else {
            let mut offers = vec![first, second];
            if rng.next(2) == 0 {
                offers.reverse();
            }
            let replacement = schedule(&mut tx, 21, offers).unwrap();
            assert_ne!(replacement.hold_id, original.hold_id);
            assert_eq!(replacement.node_id, hosts[1].node_id);
            assert_eq!(replacement.notices[0].request_id, id(2));
            environment::check_invariants(&tx).unwrap();
            if cancel == Some(true) {
                cancel_waiter(&mut tx);
            }
            replacement.notices[0].deadline
        };
        assert_eq!(recorded_hold_id(&tx, hosts[0].node_id), None);
        assert_eq!(
            request_state(&tx, PROJECT, id(1)).state,
            EphemeralState::Ready
        );
        fenced.cluster.placement.fenced = false;
        put_node(&mut tx, fenced);
        tick_until(&mut tx, deadline);
        environment::check_invariants(&tx).unwrap();
        assert_eq!(
            request_state(&tx, PROJECT, id(1)).state,
            EphemeralState::Ready
        );
        assert_eq!(
            request_state(&tx, PROJECT, id(2)).state,
            if cancel.is_some() {
                EphemeralState::Ready
            } else {
                EphemeralState::Pausing
            }
        );
    }
}

#[test]
fn sandbox_admission_elsewhere_consumes_a_fenced_hold() {
    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let seed = u64::from_le_bytes(random);
    eprintln!("fenced hold admission seed {seed}");
    let mut rng = Rng(seed);
    for _ in 0..6 {
        let (mut tx, owner) = sandbox_world(1);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 2 * SANDBOX[2];
        put_node(&mut tx, host);
        second_host(&mut tx);
        let mut second = fixture_node(&tx, SECOND);
        second.inventory = fixture_node(&tx, HOST).inventory;
        put_node(&mut tx, second);
        let [first, other] = if rng.next(2) == 0 {
            [HOST, SECOND]
        } else {
            [SECOND, HOST]
        };
        let first_offer = offer(first, &[IMAGE]);
        let other_offer = offer(other, &[IMAGE]);
        submit_priority(&mut tx, owner, 1, LevelKind::Sandbox, amounts(SANDBOX));
        ready(&mut tx, 1, first_offer.clone());
        environment::check_invariants(&tx).unwrap();
        submit_priority(&mut tx, owner, 2, LevelKind::App, amounts(SANDBOX));
        let blocker = ready(&mut tx, 2, other_offer.clone());
        environment::check_invariants(&tx).unwrap();
        submit_priority(&mut tx, owner, 3, LevelKind::App, amounts(SANDBOX));
        environment::check_invariants(&tx).unwrap();
        let mut offers = vec![first_offer, other_offer];
        if rng.next(2) == 0 {
            offers.reverse();
        }
        let hold = schedule(&mut tx, 20, offers.clone()).unwrap();
        assert_eq!(hold.node_id, first.node_id);
        environment::check_invariants(&tx).unwrap();
        let mut fenced = fixture_node(&tx, first);
        fenced.cluster.placement.fenced = true;
        put_node(&mut tx, fenced.clone());
        environment::check_invariants(&tx).unwrap();
        let at = now(&tx);
        send(
            &mut tx,
            Actor::Node(other),
            21,
            at,
            Mutation::FailEphemeral {
                project: PROJECT,
                request_id: id(2),
                generation: LIVE,
                lease_id: blocker,
            },
        );
        environment::check_invariants(&tx).unwrap();
        let expected = choose_offered(&tx, &offers).unwrap();
        assert_eq!((expected.request_id, expected.node), (id(3), other));
        state(
            send(
                &mut tx,
                CONTROL_ACTOR,
                22,
                at,
                Mutation::AdmitOfferedEphemeral {
                    expected,
                    lease_id: id(1003),
                },
            ),
            EphemeralState::Admitted,
        );
        environment::check_invariants(&tx).unwrap();
        assert_eq!(recorded_hold_id(&tx, first.node_id), None);
        fenced.cluster.placement.fenced = false;
        put_node(&mut tx, fenced);
        environment::check_invariants(&tx).unwrap();
        tick_until(&mut tx, hold.notices[0].deadline);
        assert_eq!(
            request_state(&tx, PROJECT, id(1)).state,
            EphemeralState::Ready
        );
        environment::check_invariants(&tx).unwrap();
    }
}

#[test]
fn automatic_resume_yields_to_higher_sandboxes_that_can_make_room() {
    for possible in [true, false] {
        let (mut tx, owner) = sandbox_world(2);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 5 * SANDBOX[2];
        put_node(&mut tx, host);
        let mut offer = offer(HOST, &[IMAGE]);
        offer.largest = amounts(SANDBOX.map(|part| 3 * part));
        submit_priority(&mut tx, owner, 1, LevelKind::Sandbox, amounts(SANDBOX));
        ready(&mut tx, 1, offer.clone());
        submit_priority(&mut tx, owner, 2, LevelKind::Sandbox, amounts(SANDBOX));
        ready(&mut tx, 2, offer.clone());
        submit_priority(&mut tx, owner, 3, LevelKind::App, amounts(SANDBOX));
        let hold = schedule(&mut tx, 20, vec![offer.clone()]).unwrap();
        let [notice] = hold.notices.as_slice() else {
            panic!("one sandbox should be noticed");
        };
        let running = if notice.request_id == id(1) {
            id(2)
        } else {
            id(1)
        };
        tick_until(&mut tx, notice.deadline);
        paused(&mut tx, 21, notice);
        let higher = ready(&mut tx, 3, offer.clone());
        let at = now(&tx);
        send(
            &mut tx,
            HOST_ACTOR,
            22,
            at,
            Mutation::FailEphemeral {
                project: PROJECT,
                request_id: id(3),
                generation: LIVE,
                lease_id: higher,
            },
        );
        if !possible {
            second_host(&mut tx);
            let mut other = fixture_node(&tx, SECOND);
            other.inventory = fixture_node(&tx, HOST).inventory;
            other.cluster.budgets.ephemeral.cpu_millicores = 3 * SANDBOX[0];
            other.cluster.budgets.ephemeral.memory_bytes = 3 * SANDBOX[1];
            put_node(&mut tx, other);
        }
        submit_priority(
            &mut tx,
            owner,
            4,
            LevelKind::App,
            amounts(SANDBOX.map(|part| if possible { 2 * part } else { 3 * part })),
        );
        let View::EphemeralResume(planned) = read_as(
            &tx,
            CONTROL_ACTOR,
            QueryKind::PlanOfferedResume(vec![offer.clone()]),
        )
        .unwrap() else {
            panic!("missing resume decision");
        };
        assert_eq!(
            planned.map(|target| target.request_id),
            (!possible).then_some(notice.request_id)
        );
        let resumed = send(
            &mut tx,
            CONTROL_ACTOR,
            23,
            at,
            Mutation::AdmitResumedEphemeral {
                project: PROJECT,
                request_id: notice.request_id,
                generation: notice.generation,
                offers: vec![offer.clone()],
            },
        );
        if possible {
            assert_eq!(
                resumed,
                Applied::Rejected(ErrorCode::EphemeralAdmissionChanged)
            );
            let hold = schedule(&mut tx, 24, vec![offer]).unwrap();
            assert_eq!(hold.notices.len(), 1);
            assert_eq!(hold.notices[0].request_id, running);
        } else {
            state(resumed, EphemeralState::Admitted);
            assert!(schedule(&mut tx, 24, vec![offer]).is_none());
        }
    }
}

fn varied_sandboxes(
    count: u64,
    level: crate::LevelId,
) -> (MemoryTransaction, Actor, EphemeralOffer) {
    let mut random = [0; 8];
    getrandom::fill(&mut random).unwrap();
    let seed = u64::from_le_bytes(random);
    eprintln!("priority victim order seed {seed}");
    varied_sandboxes_from(count, level, Rng(seed).next(count))
}

fn varied_sandboxes_from(
    count: u64,
    level: crate::LevelId,
    offset: u64,
) -> (MemoryTransaction, Actor, EphemeralOffer) {
    let (mut tx, owner) = sandbox_world(count);
    let mut host = fixture_node(&tx, HOST);
    host.inventory = inventory([32, 1 << 30, 1 << 30, 0], AT);
    host.cluster.budgets.ephemeral = amounts([count * 1_000, 180 << 20, 32 * 512, 0]);
    put_node(&mut tx, host);
    let mut offer = offer(HOST, &[IMAGE]);
    offer.largest = amounts([8_000, 20 << 20, 8 * 512, 0]);
    for request in 1..=count {
        let memory = (request - 1 + offset) % count + 1;
        submit_spec(
            &mut tx,
            owner,
            request,
            EphemeralSpec {
                level: Some(level),
                ..priority_spec(LevelKind::Sandbox, amounts([1_000, memory << 20, 512, 0]))
            },
        );
        ready(&mut tx, request, offer.clone());
    }
    (tx, owner, offer)
}

#[test]
fn each_level_gets_a_search_past_a_full_higher_window() {
    let (mut tx, owner, mut offer) = varied_sandboxes_from(16, LOW, 0);
    for request in 17..=80 {
        submit_priority(
            &mut tx,
            owner,
            request,
            LevelKind::App,
            amounts([2_000, 1 << 20, 512, 0]),
        );
    }
    submit_priority(&mut tx, owner, 81, LevelKind::Sandbox, amounts(SANDBOX));
    offer.largest.cpu_millicores = SANDBOX[0];
    let hold = schedule(&mut tx, 200, vec![offer]).unwrap();
    assert_eq!(hold.notices.len(), 1);
}

#[test]
fn direct_higher_work_beyond_its_search_window_goes_before_a_lower_notice() {
    let (mut tx, owner, first) = varied_sandboxes_from(16, LOW, 0);
    second_host(&mut tx);
    let mut second = fixture_node(&tx, SECOND);
    second.inventory = fixture_node(&tx, HOST).inventory;
    put_node(&mut tx, second);
    let direct_image = "direct:1";
    let second = offer(SECOND, &[direct_image]);
    for request in 17..=81 {
        submit_spec(
            &mut tx,
            owner,
            request,
            EphemeralSpec {
                image: if request == 81 {
                    direct_image
                } else {
                    "unoffered:1"
                }
                .into(),
                ..priority_spec(LevelKind::App, amounts(SANDBOX))
            },
        );
    }
    submit_priority(&mut tx, owner, 82, LevelKind::Sandbox, amounts(SANDBOX));
    let offers = vec![first, second];
    let expected = choose_offered(&tx, &offers).unwrap();
    assert_eq!((expected.request_id, expected.node), (id(81), SECOND));
    assert!(schedule(&mut tx, 200, offers).is_none());
}

#[test]
fn lowest_and_quota_limited_requests_spend_no_search_trials() {
    for over_quota in [false, true] {
        let (mut tx, owner, mut offer) = varied_sandboxes_from(16, LOW, 0);
        // The six largest together free 81 MiB. The host already has
        // 44 MiB free, so every smaller set and every other set of six fails.
        submit_priority(
            &mut tx,
            owner,
            17,
            LevelKind::App,
            amounts([6_000, 125 << 20, 512, 0]),
        );
        submit_spec(
            &mut tx,
            owner,
            18,
            EphemeralSpec {
                level: Some(if over_quota { NORMAL } else { LOW }),
                ..priority_spec(LevelKind::Sandbox, amounts([7_000, 1 << 20, 512, 0]))
            },
        );
        if over_quota {
            let policy = EphemeralPolicy {
                held: EphemeralCapacity {
                    resources: amounts([22_000, 1 << 30, 1 << 30, 0]),
                    ..EphemeralPolicy::default().held
                },
                ..EphemeralPolicy::default()
            };
            assert!(matches!(
                send(
                    &mut tx,
                    owner,
                    19,
                    10,
                    Mutation::SetEphemeralPolicy {
                        scope: EphemeralScope::Project { project: PROJECT },
                        policy,
                    }
                ),
                Applied::EphemeralPolicyChanged { .. }
            ));
        }
        offer.largest.memory_bytes = 125 << 20;
        let hold = schedule(&mut tx, 20, vec![offer]).unwrap();
        assert_eq!(
            hold.notices
                .iter()
                .map(|notice| notice.request_id)
                .collect::<Vec<_>>(),
            (11..=16).map(id).collect::<Vec<_>>(),
        );
    }
}

#[test]
fn exhausting_a_high_search_leaves_trials_for_normal_work() {
    let (mut tx, owner, offer) = varied_sandboxes(16, LOW);
    submit_priority(
        &mut tx,
        owner,
        17,
        LevelKind::App,
        amounts([8_000, 8 << 20, 8 * 512, 0]),
    );
    submit_priority(&mut tx, owner, 18, LevelKind::Sandbox, amounts(SANDBOX));
    let hold = schedule(&mut tx, 20, vec![offer]).unwrap();
    assert_eq!(hold.notices.len(), 1);
    assert_eq!(
        request_state(&tx, PROJECT, id(18)).state,
        EphemeralState::Waiting
    );
    let View::WorkQueue(queue) =
        read_at_ten(&tx, owner, QueryKind::ProjectWorkQueue(PROJECT)).unwrap()
    else {
        panic!("missing work queue");
    };
    assert!(queue.waiting.iter().any(|entry| {
        entry.work.id == Some(id(17)) && entry.reason == WaitReason::InterruptionSearchLimit
    }));
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn an_exhausted_search_does_not_block_automatic_resume() {
    let (mut tx, owner, offer) = varied_sandboxes(17, NORMAL);
    submit_priority(&mut tx, owner, 18, LevelKind::App, amounts(SANDBOX));
    let hold = schedule(&mut tx, 30, vec![offer.clone()]).unwrap();
    let notice = &hold.notices[0];
    tick_until(&mut tx, notice.deadline);
    paused(&mut tx, 31, notice);
    let high = ready(&mut tx, 18, offer.clone());
    let at = now(&tx);
    send(
        &mut tx,
        HOST_ACTOR,
        32,
        at,
        Mutation::FailEphemeral {
            project: PROJECT,
            request_id: id(18),
            generation: LIVE,
            lease_id: high,
        },
    );

    // There is room for the paused sandbox. Each High request would need
    // seven more pauses, after trying every set of six or fewer victims.
    for request in 19..=21 {
        submit_priority(
            &mut tx,
            owner,
            request,
            LevelKind::App,
            amounts([8_000, 8 << 20, 8 * 512, 0]),
        );
    }
    assert!(schedule(&mut tx, 33, vec![offer.clone()]).is_none());
    let View::WorkQueue(queue) = read_as(&tx, owner, QueryKind::ProjectWorkQueue(PROJECT)).unwrap()
    else {
        panic!("missing work queue");
    };
    for request in 19..=21 {
        assert!(queue.waiting.iter().any(|entry| {
            entry.work.id == Some(id(request))
                && entry.reason == WaitReason::InterruptionSearchLimit
        }));
    }
    state(
        send(
            &mut tx,
            CONTROL_ACTOR,
            34,
            at,
            Mutation::AdmitResumedEphemeral {
                project: PROJECT,
                request_id: notice.request_id,
                generation: notice.generation,
                offers: vec![offer],
            },
        ),
        EphemeralState::Admitted,
    );
    assert_eq!(
        request_state(&tx, PROJECT, notice.request_id)
            .lease
            .unwrap()
            .id,
        notice.lease_id
    );
    environment::check_invariants(&tx).unwrap();
}

#[test]
fn an_older_committed_pause_counts_at_selection_and_at_the_notice_deadline() {
    for more_room_needed in [false, true] {
        let (mut tx, owner) = sandbox_world(2);
        let mut host = fixture_node(&tx, HOST);
        host.cluster.budgets.ephemeral.disk_bytes = 5 * SANDBOX[2];
        put_node(&mut tx, host);
        let mut offer = offer(HOST, &[IMAGE]);
        offer.largest = amounts(SANDBOX.map(|part| 2 * part));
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
        submit_priority(&mut tx, owner, 3, LevelKind::App, amounts(SANDBOX));
        let first = schedule(&mut tx, 20, vec![offer.clone()]).unwrap();
        let original = &first.notices[0];
        tick_until(&mut tx, original.deadline);
        let at = now(&tx);
        state(
            send(
                &mut tx,
                owner,
                21,
                at,
                Mutation::CancelEphemeral {
                    project: PROJECT,
                    request_id: id(3),
                    generation: LIVE,
                },
            ),
            EphemeralState::Cancelled,
        );
        assert_eq!(recorded_hold_id(&tx, HOST.node_id), None);
        submit_priority(
            &mut tx,
            owner,
            4,
            LevelKind::App,
            amounts(SANDBOX.map(|part| if more_room_needed { 2 * part } else { part })),
        );
        let second = schedule(&mut tx, 22, vec![offer.clone()]);
        if more_room_needed {
            let second = second.unwrap();
            let [notice] = second.notices.as_slice() else {
                panic!("only the other sandbox should get notice");
            };
            assert_ne!(notice.lease_id, original.lease_id);
            tick_until(&mut tx, notice.deadline);
            assert_eq!(
                request_state(&tx, PROJECT, notice.request_id).state,
                EphemeralState::Pausing
            );
        } else {
            assert!(second.is_none());
            assert_eq!(
                environment::choose_offered(&tx, at, &[offer]).ok(),
                Some(None)
            );
        }
        assert_eq!(
            request_state(&tx, PROJECT, original.request_id).state,
            EphemeralState::Pausing
        );
    }
}

#[test]
fn the_highest_level_gets_search_time_before_a_lower_backlog() {
    let (mut tx, owner) = sandbox_world(16);
    let mut host = fixture_node(&tx, HOST);
    host.inventory = inventory([32, 1 << 30, 1 << 30, 0], AT);
    host.cluster.budgets.ephemeral = amounts([16_000, 160 << 20, 128 * 512, 0]);
    put_node(&mut tx, host);
    let mut offer = offer(HOST, &[IMAGE]);
    offer.largest = amounts([3_000, 20 << 20, 3 * 512, 0]);
    for request in 1..=16 {
        submit_priority(
            &mut tx,
            owner,
            request,
            LevelKind::Sandbox,
            amounts([1000, request << 20, 512, 0]),
        );
        ready(&mut tx, request, offer.clone());
    }
    // Only the three largest can free 45 MiB with three pauses.
    submit_priority(
        &mut tx,
        owner,
        17,
        LevelKind::App,
        amounts([3_000, 69 << 20, 3 * 512, 0]),
    );
    // The host currently uses 136 MiB. The waiter needs 69 MiB to use
    // the 24 MiB already free and the 45 MiB freed by those three pauses.
    for request in 18..=80 {
        submit_priority(
            &mut tx,
            owner,
            request,
            LevelKind::Sandbox,
            amounts(SANDBOX),
        );
    }
    offer.largest.memory_bytes = 69 << 20;
    let hold = schedule(&mut tx, 200, vec![offer]).unwrap();
    assert_eq!(
        hold.notices
            .iter()
            .map(|notice| notice.request_id)
            .collect::<Vec<_>>(),
        [id(14), id(15), id(16)]
    );
}

#[test]
fn priority_notice_respects_the_paused_disk_budget() {
    use crate::settings::{PAUSED_MICROVM_DISK_BUDGET, SettingsPlace, edit};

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
