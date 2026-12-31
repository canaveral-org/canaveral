//! Gives waiting sandbox requests to nodes that offer to run them.

use canaveral_domain::{
    Command, EphemeralOffer, ErrorCode, NodeActor, Outcome, Query, ReadResult, StorageResult,
    Store, View,
};
use canaveral_store::SqliteStore;
use canaverald::{
    ChangeSignal,
    ephemeral_scheduler::{Control, Failure, Offers, Scheduler},
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

const INTERVAL: Duration = Duration::from_secs(1);

struct Local<'a> {
    store: &'a SqliteStore,
    controller: NodeActor,
    replicated: bool,
    offers: &'a Offers,
}

impl Control for Local<'_> {
    fn actor(&self) -> NodeActor {
        self.controller
    }

    async fn check(&self) -> ReadResult<()> {
        let available = if self.replicated {
            match canaverald::control_features::require_ephemeral_clock(self.store).await {
                Ok(permit) => permit.authority(self.store).await.is_ok(),
                Err(_) => false,
            }
        } else {
            self.store.ephemeral_clock_available().await?
        };
        Ok(if available {
            Ok(())
        } else {
            Err(ErrorCode::EphemeralClockUnavailable)
        })
    }

    async fn read(&self, query: Query) -> ReadResult<View> {
        Ok(self.store.read(query).await?.map(|reply| reply.value))
    }

    fn offers(&self) -> Vec<EphemeralOffer> {
        self.offers.current()
    }

    fn admitted(&self, node_id: uuid::Uuid) {
        self.offers.spend(node_id);
    }

    async fn commit(&self, command: Command) -> StorageResult<Outcome> {
        if self.replicated {
            self.store
                .propose_local_with_index(command)
                .await
                .map(|(_, outcome)| outcome)
        } else {
            self.store.propose(command).await
        }
    }
}

fn sole_voter(local: Uuid, committed: &[BTreeSet<Uuid>], effective: &[BTreeSet<Uuid>]) -> bool {
    let only_local = |sets: &[BTreeSet<Uuid>]| matches!(sets, [voters] if voters.len() == 1 && voters.contains(&local));
    only_local(committed) && only_local(effective)
}

pub(crate) async fn run(
    store: &SqliteStore,
    controller: NodeActor,
    replicated: bool,
    offers: &Offers,
    signal: Option<&ChangeSignal>,
) {
    let control = Local {
        store,
        controller,
        replicated,
        offers,
    };
    let mut scheduler = Scheduler::default();
    let mut failing = None;
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        // Older workers only poll the first voter they can reach.
        let attending = store.view().await.is_ok_and(|view| {
            sole_voter(
                controller.node_id,
                &view.committed.voter_sets,
                &view.effective.voter_sets,
            )
        });
        offers.attend(attending, Instant::now());
        // Requests keep waiting while this fails.
        let failure = loop {
            match scheduler.step(&control).await {
                Ok(step) => {
                    if let Some(signal) = signal {
                        step.notify_changes(signal);
                    }
                    if !step.admitted() {
                        break None;
                    }
                }
                Err(failure) => break Some(failure),
            }
        };
        if failure != failing {
            match failure {
                // Usual while the control nodes or their leader change.
                Some(Failure::Rejected(ErrorCode::EphemeralClockUnavailable)) => tracing::info!(
                    condition = "microvm_scheduler_off",
                    "sandbox requests wait while the control nodes or their leader change"
                ),
                Some(failure) => tracing::warn!(
                    condition = "microvm_scheduler_waiting",
                    ?failure,
                    "sandbox requests are not given to nodes now"
                ),
                None => {}
            }
            failing = failure;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn check_follower(store: &SqliteStore, controller: NodeActor) {
        let control = Local {
            store,
            controller,
            replicated: true,
            offers: &Offers::default(),
        };
        let result = Scheduler::default().step(&control).await;
        assert!(
            matches!(
                result,
                Err(Failure::Rejected(ErrorCode::EphemeralClockUnavailable))
            ),
            "follower entered the scheduler: {result:?}"
        );
    }

    #[test]
    fn only_a_sole_committed_and_effective_voter_attends() {
        let local = Uuid::from_u128(1);
        let remote = Uuid::from_u128(2);
        let one = [BTreeSet::from([local])];
        let two = [BTreeSet::from([local, remote])];
        let joint = [one[0].clone(), two[0].clone()];
        assert!(sole_voter(local, &one, &one));
        assert!(!sole_voter(remote, &one, &one));
        assert!(!sole_voter(local, &two, &two));
        assert!(!sole_voter(local, &one, &joint));
        assert!(!sole_voter(local, &joint, &one));
    }
}
