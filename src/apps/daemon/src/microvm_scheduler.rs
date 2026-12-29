//! Gives waiting sandbox requests to nodes that offer to run them.

use canaveral_domain::{
    Command, EphemeralOffer, ErrorCode, NodeActor, Outcome, Query, ReadResult, StorageResult,
    Store, View,
};
use canaveral_store::SqliteStore;
use canaverald::{
    ephemeral_scheduler::{Admission, Control, Failure, Offers, Scheduler},
    ChangeSignal,
};
use std::time::Duration;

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
            canaverald::control_features::require_ephemeral_clock(self.store)
                .await
                .is_ok()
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
        self.store.propose(command).await
    }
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
        // Requests keep waiting while this fails.
        let failure = loop {
            match scheduler.step(&control).await {
                Ok(step) => {
                    let admitted =
                        matches!(step.admission, Admission::Admitted | Admission::Resumed);
                    if admitted || step.expired > 0 {
                        if let Some(signal) = signal {
                            signal.notify();
                        }
                    }
                    if !admitted {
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
