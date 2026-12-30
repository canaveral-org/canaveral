//! A replicated store logs its clock ticks as leader commands. They have to
//! keep a machine free for a request that waited too long, as the ticks of a
//! standalone store do.
use super::*;
use crate::tests::{command, next_admission, operator, seed_ephemeral_queue};
use canaveral_domain::{
    Actor, Applied, EphemeralSpec, Mutation, NodeBudgets, Outcome, Resource, Resources,
    CLOCK_TICK_CAP,
};

/// Longer than a request waits before a machine is kept free for it.
const WAIT_SECONDS: u64 = 11 * 60;

fn cpu(cpu_millicores: u64) -> Resources {
    Resources {
        cpu_millicores,
        ..Resources::default()
    }
}

async fn done(store: &SqliteStore, actor: Actor, seq: u64, version: Option<u64>, what: Mutation) {
    let outcome = store
        .propose(command(actor, seq, version, what))
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::V1(Applied::Resource(_) | Applied::Recorded { .. })
        ),
        "{outcome:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn leader_ticks_keep_a_machine_free_for_a_request_that_waited_too_long() {
    let group = Group::start_group(9_312, 1, GateMode::Test, true).await;
    let store = group.node(0);
    let (node, project, first, spec) = seed_ephemeral_queue(store).await;
    let host = Actor::Node(node);
    let budgets = NodeBudgets {
        ephemeral: cpu(200),
        ..NodeBudgets::default()
    };
    let configure = Mutation::ConfigureNode {
        node,
        name: None,
        roles: None,
        tenancy: None,
        budgets: Some(budgets),
    };
    done(store, operator(), 40, Some(2), configure).await;

    // A small one runs on half of the only machine.
    let expected = next_admission(store, node).await.unwrap();
    assert_eq!(expected.request_id, first);
    let lease_id = Uuid::from_u128(200);
    let admit = Mutation::AdmitEphemeral { expected, lease_id };
    done(store, host, 41, None, admit).await;

    // The large one needs all of it, and another small one came later.
    let at = committed_clock(store).await;
    let [large, small] = [201, 202].map(Uuid::from_u128);
    for (seq, request_id, size) in [(42, large, 200), (43, small, 100)] {
        let submit = Mutation::SubmitEphemeral {
            project,
            request_id,
            spec: EphemeralSpec {
                resources: cpu(size),
                queue_deadline: at + 3_600,
                ..spec.clone()
            },
        };
        done(store, operator(), seq, None, submit).await;
    }
    let next = next_admission(store, node).await.unwrap();
    assert_eq!(next.request_id, small);

    let authority = store.leader_command_authority().await.unwrap();
    let step = u64::from(CLOCK_TICK_CAP);
    for turn in 0..WAIT_SECONDS / step {
        let ticked = store
            .propose_leader_command(authority, tick(at + turn * step, CLOCK_TICK_CAP))
            .await
            .unwrap();
        assert_eq!(ticked.outcome, Outcome::V1(Applied::Empty));
    }
    assert_eq!(committed_clock(store).await, at + WAIT_SECONDS);
    // The small one still fits, but the machine is kept free now.
    assert_eq!(next_admission(store, node).await, None);

    // It empties, and the large one gets it.
    let failed = Mutation::FailEphemeral {
        project,
        request_id: first,
        generation: expected.generation,
        lease_id,
    };
    done(store, host, 44, None, failed).await;
    let expected = next_admission(store, node).await.unwrap();
    assert_eq!(expected.request_id, large);
    let admit = Mutation::AdmitEphemeral {
        expected,
        lease_id: Uuid::from_u128(203),
    };
    let outcome = store.propose(command(host, 45, None, admit)).await.unwrap();
    assert!(
        matches!(&outcome, Outcome::V1(Applied::Resource(Resource::Ephemeral(value)))
            if value.id == large && value.lease.is_some()),
        "{outcome:?}"
    );
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn the_replicated_scheduler_extends_an_earlier_pause_using_the_chosen_setting() {
    use canaveral_domain::{
        settings::{edit, SettingsPlace, PAUSED_MICROVM_RETENTION},
        CommandRules, EphemeralState, Query, QueryKind, View,
    };

    let group = Group::start_group(9_313, 1, GateMode::Test, true).await;
    let store = group.node(0);
    let (node, project, request_id, _) = seed_ephemeral_queue(store).await;
    let host = Actor::Node(node);
    let expected = next_admission(store, node).await.unwrap();
    let generation = expected.generation;
    let lease_id = Uuid::from_u128(200);
    done(
        store,
        host,
        40,
        None,
        Mutation::AdmitEphemeral { expected, lease_id },
    )
    .await;
    done(
        store,
        host,
        41,
        None,
        Mutation::ReadyEphemeral {
            project,
            request_id,
            generation,
            lease_id,
            startup_millis: None,
            admitted_at: None,
        },
    )
    .await;
    let place = SettingsPlace::Project { project };
    let key = PAUSED_MICROVM_RETENTION.key;
    let set = Mutation::ChangeSetting {
        place,
        key: key.into(),
        edit: edit(place, key, false, Some(21_u64.into()), None).unwrap(),
    };
    assert_eq!(
        store
            .propose(command(operator(), 42, Some(1), set))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let pause = Mutation::PauseEphemeral {
        project,
        request_id,
        generation,
    };
    done(store, operator(), 43, None, pause).await;

    // Replay a host report admitted by the old leader after the setting
    // existed. Its committed deadline is still based on 14 days.
    let report = Mutation::PausedEphemeral {
        project,
        request_id,
        generation,
        lease_id,
        files_missing: false,
    };
    let entry = Prepared::Command {
        command: Box::new(command(host, 44, None, report)),
        forwarded_by: None,
        rules: CommandRules::FenceRemovedEphemerals,
    };
    let old = store.raft.client_write(entry).await.unwrap().data.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Ephemeral(old))) = old else {
        panic!("old report failed: {old:?}");
    };
    let old_lease = old.lease.unwrap();
    assert_eq!(old.state, EphemeralState::Paused);
    assert_eq!(old_lease.paused_since, None);
    let at = committed_clock(store).await;
    assert_eq!(
        old_lease.kept_until,
        canaveral_domain::issuer_deadline(at, 14 * 86_400)
    );

    let View::EphemeralExpiry(page) = store
        .read(Query {
            actor: host,
            at,
            kind: QueryKind::ScanEphemeralExpiry(Default::default()),
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("missing scheduler scan");
    };
    assert_eq!(page.due.len(), 1);
    let target = page.due[0];
    assert_eq!(
        (target.project, target.request_id, target.generation),
        (project, request_id, generation)
    );
    // The daemon scheduler calls Store::propose even when ticking the clock
    // requires an intent and a confirmation.
    let expiry = command(
        host,
        45,
        None,
        Mutation::ExpireEphemeral {
            project,
            request_id,
            generation,
        },
    );
    let applied = store.propose(expiry.clone()).await.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Ephemeral(ref paused))) = applied else {
        panic!("reconciliation failed: {applied:?}");
    };
    assert_eq!(paused.state, EphemeralState::Paused);
    let lease = paused.lease.unwrap();
    assert_eq!(lease.paused_since, Some(at));
    assert_eq!(
        lease.kept_until,
        canaveral_domain::issuer_deadline(at, 21 * 86_400)
    );
    assert_eq!(store.propose(expiry).await.unwrap(), applied);
    group.close().await;
}

#[tokio::test(start_paused = true)]
async fn the_replicated_scheduler_applies_priority_holds_under_the_new_rule() {
    use canaveral_domain::{
        Collection, CommandRules, DiskInventory, EphemeralImage, EphemeralOffer, EphemeralState,
        ErrorCode, LevelKind, Object, PriorityLevels, Query, QueryKind, Subject, View,
    };

    let group = Group::start_group(9_314, 1, GateMode::Test, true).await;
    let store = group.node(0);
    let (node, project, legacy, mut spec) = seed_ephemeral_queue(store).await;
    let host = Actor::Node(node);
    // The older fixture chose a numeric low level that cannot pause. Queue a
    // fresh request on the shipped sandbox level to test the default policy.
    let pending = next_admission(store, node).await.unwrap();
    assert_eq!(pending.request_id, legacy);
    done(
        store,
        operator(),
        38,
        None,
        Mutation::CancelEphemeral {
            project,
            request_id: legacy,
            generation: pending.generation,
        },
    )
    .await;
    let low = Uuid::from_u128(299);
    spec.priority = 0;
    spec.level = Some(0);
    done(
        store,
        operator(),
        39,
        None,
        Mutation::SubmitEphemeral {
            project,
            request_id: low,
            spec: spec.clone(),
        },
    )
    .await;
    let at = committed_clock(store).await;
    let View::Resource(Resource::Node(record)) = store
        .read(Query {
            actor: operator(),
            at,
            kind: QueryKind::Get(Subject::Object(Object {
                collection: Collection::Nodes,
                id: node.node_id,
            })),
        })
        .await
        .unwrap()
        .unwrap()
        .value
    else {
        panic!("no host");
    };
    let mut inventory = record.inventory;
    inventory.reported_at += 1;
    inventory.memory_bytes = 64 << 20;
    inventory.disk = Some(DiskInventory {
        total_bytes: 64 << 20,
        available_bytes: 64 << 20,
    });
    done(
        store,
        host,
        40,
        None,
        Mutation::ReportInventory {
            node_id: node.node_id,
            incarnation: node.incarnation,
            inventory,
        },
    )
    .await;
    let resources = Resources {
        cpu_millicores: 1000,
        memory_bytes: 1 << 20,
        disk_bytes: 1024,
        gpu_memory_bytes: 0,
    };
    done(
        store,
        operator(),
        41,
        Some(record.version + 1),
        Mutation::ConfigureNode {
            node,
            name: None,
            roles: None,
            tenancy: None,
            budgets: Some(NodeBudgets {
                ephemeral: resources,
                ..NodeBudgets::default()
            }),
        },
    )
    .await;
    let expected = next_admission(store, node).await.unwrap();
    let lease_id = Uuid::from_u128(300);
    let generation = expected.generation;
    assert_eq!(low, expected.request_id);
    done(
        store,
        host,
        42,
        None,
        Mutation::AdmitEphemeral { expected, lease_id },
    )
    .await;
    done(
        store,
        host,
        43,
        None,
        Mutation::ReadyEphemeral {
            project,
            request_id: low,
            generation,
            lease_id,
            startup_millis: None,
            admitted_at: None,
        },
    )
    .await;
    done(
        store,
        operator(),
        44,
        None,
        Mutation::RenewEphemeral {
            project,
            request_id: low,
            generation,
            deadline: at + 60,
        },
    )
    .await;
    let high = Uuid::from_u128(301);
    let image = EphemeralImage {
        project: Some(project),
        name: spec.image.clone(),
        architecture: spec.architecture.clone(),
    };
    let offer = EphemeralOffer {
        node,
        kind: spec.kind,
        workload_kind: spec.workload_kind,
        access: spec.access.clone(),
        largest: resources,
        images: [image].into(),
    };
    done(
        store,
        operator(),
        45,
        None,
        Mutation::SubmitEphemeral {
            project,
            request_id: high,
            spec: EphemeralSpec {
                level: Some(PriorityLevels::default().defaults[&LevelKind::App]),
                resources,
                queue_deadline: at + 100,
                ..spec
            },
        },
    )
    .await;
    let schedule = Mutation::SchedulePriorityPreemption {
        offers: vec![offer.clone()],
    };

    // A caller on the current rule cannot pick victims with the old numbers.
    let old_notice = Mutation::NoticeEphemeralPreemption {
        trigger: canaveral_domain::EphemeralPreemption::HigherPriority {
            project,
            request_id: high,
            generation: generation + 1,
        },
    };
    assert_eq!(
        store
            .propose(command(host, 50, None, old_notice))
            .await
            .unwrap(),
        Applied::Rejected(ErrorCode::Unavailable).into()
    );

    // An entry from the preceding rules cannot create the new hold.
    let old = Prepared::Command {
        command: Box::new(command(host, 46, None, schedule.clone())),
        forwarded_by: None,
        rules: CommandRules::PausedSettings,
    };
    let old = store.raft.client_write(old).await.unwrap().data.unwrap();
    assert_eq!(old, Applied::Rejected(ErrorCode::Unavailable).into());

    // These are the real proposal paths for scheduling and the clock.
    let outcome = store
        .propose(command(host, 47, None, schedule))
        .await
        .unwrap();
    let Outcome::V1(Applied::EphemeralHold(Some(hold))) = outcome else {
        panic!("leader did not make a hold: {outcome:?}");
    };
    let [notice] = hold.notices.as_slice() else {
        panic!("expected exactly one notice")
    };
    assert_eq!((notice.request_id, notice.lease_id), (low, lease_id));
    let authority = store.leader_command_authority().await.unwrap();
    while committed_clock(store).await < notice.deadline {
        let now = committed_clock(store).await;
        let elapsed = (notice.deadline - now).min(u64::from(CLOCK_TICK_CAP)) as u8;
        assert_eq!(
            store
                .propose_leader_command(authority, tick(now, elapsed))
                .await
                .unwrap()
                .outcome,
            Outcome::V1(Applied::Empty)
        );
    }
    let paused = store
        .read(Query {
            actor: operator(),
            at,
            kind: QueryKind::Get(Subject::Object(Object {
                collection: Collection::Ephemeral { project },
                id: low,
            })),
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    assert!(matches!(paused, View::Resource(Resource::Ephemeral(value))
        if value.state == EphemeralState::Pausing));
    done(
        store,
        host,
        49,
        None,
        Mutation::PausedEphemeral {
            project,
            request_id: low,
            generation,
            lease_id,
            files_missing: false,
        },
    )
    .await;
    let answer = store
        .read(Query {
            actor: host,
            at,
            kind: QueryKind::PlanOfferedEphemeral(vec![offer]),
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    assert!(matches!(answer, View::EphemeralAdmission(Some(next)) if next.request_id == high));
    group.close().await;
}
