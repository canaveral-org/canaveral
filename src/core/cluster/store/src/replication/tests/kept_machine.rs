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
