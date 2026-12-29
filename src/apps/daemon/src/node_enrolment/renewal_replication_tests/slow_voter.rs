//! A node that stores changes too slowly gets no vote.

use super::*;
use canaveral_store::replication::{PromotionBlocker, WRITE_TIME_LIMIT};
use canaverald::{control_membership::execute, ControlMembershipRequest};

/// A voter became a learner and was cut off for a moment, so the leader
/// waited in vain for its answers. A request for its vote is refused, and the
/// refusal names the machine and its time. It gets the vote once its last
/// answers came in time again.
#[tokio::test]
async fn a_slow_learner_is_refused_a_vote_until_it_answers_in_time_again() {
    let _cluster = CLUSTER.lock().await;
    let (voters, stores, network, _checkpoint, operator) = fixed_voters_with_clock(
        VoterFixture::Membership,
        Arc::new(TokioClock),
        tempfile::tempdir,
    )
    .await;
    let leader = elected(&voters, &stores, None).await;
    let learner = voters[(leader + 1) % voters.len()].subject.node_id;
    let all = voters
        .iter()
        .map(|voter| voter.subject.node_id)
        .collect::<BTreeSet<_>>();
    let store: &SqliteStore = &stores[leader];
    commit_membership(
        store,
        MembershipChange::Transition {
            voters: all.iter().copied().filter(|id| *id != learner).collect(),
            departing: [(learner, DepartingVoter::RetainLearner { keep_ca: true })].into(),
        },
        300,
        &voters,
    )
    .await;
    // Control refuses this change, but every node stores it first.
    let write = async || {
        let change = Mutation::RemoveModel { id: Uuid::nil() };
        let refused = propose(store, None, operator, change, None).await;
        assert!(refused.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let write_until = async |blocker| {
        let reported = async {
            while store.view().await.unwrap().progress[&learner].promotion_blocker != blocker {
                write().await;
            }
        };
        tokio::time::timeout(DEADLINE * 2, reported)
            .await
            .unwrap_or_else(|_| panic!("seed {SEED}: the leader never reported {blocker:?}"));
    };
    let promote = async |operation| {
        let request = ControlMembershipRequest::Prepare {
            expected_revision: store.view().await.unwrap().committed.revision.unwrap(),
            change: MembershipChange::Transition {
                voters: all.clone(),
                departing: BTreeMap::new(),
            },
        };
        let archive = async |_| panic!("a prepared change needs no signature yet");
        execute(store, Uuid::from_u128(operation), request, None, archive).await
    };

    let local = store.marker().node_id;
    network.cut(local, learner, true);
    for _ in 0..60 {
        write().await;
    }
    network.cut(local, learner, false);
    write_until(Some(PromotionBlocker::SlowWrites)).await;
    let refusal = promote(301).await.err().unwrap();
    assert_eq!(refusal.code, ErrorCode::OperationConflict);
    let slow = refusal.slow.unwrap();
    assert!(
        slow.machine.contains(&learner.to_string()),
        "{}",
        slow.machine
    );
    assert!(slow.write_time >= WRITE_TIME_LIMIT);

    write_until(None).await;
    assert!(promote(302).await.is_ok());
    for store in stores {
        Arc::try_unwrap(store)
            .ok()
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
