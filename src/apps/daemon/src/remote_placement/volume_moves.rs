//! Drive volume moves: stop the services once the first copy is made, go
//! back when the last part takes too long, and remove what was kept.
//!
//! Every decision is one committed step that says itself whether it is due.
//! This loop only asks for it, so two controllers can do no more than one.
use super::propose_command;
use crate::local_cli::Failure;
use canaveral_domain::*;
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How far the last part may exceed its estimate before the services go
/// back to where they were. A new leader starts to count again.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(crate) struct Moves {
    /// When this controller first saw a move's last part.
    finishing: BTreeMap<Uuid, Instant>,
}

fn overdue(since: Instant, now: Instant, downtime_seconds: u64) -> bool {
    let expected = Duration::from_secs(downtime_seconds.saturating_mul(4));
    now.saturating_duration_since(since) >= expected.saturating_add(PATIENCE)
}

impl Moves {
    pub(crate) async fn step(
        &mut self,
        store: &SqliteStore,
        controller: NodeActor,
        replicated: bool,
        signal: Option<&ChangeSignal>,
    ) -> Result<(), Failure> {
        if replicated && store.leader_command_authority().await.is_err() {
            self.finishing.clear();
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        let mut after = None;
        loop {
            let View::VolumeMoves { items, next_after } = store
                .read(Query {
                    actor: Actor::Node(controller),
                    at: 0,
                    kind: QueryKind::VolumeMoves { after },
                })
                .await
                .map_err(|_| Failure::Api(ErrorCode::Unavailable))?
                .map_err(Failure::Api)?
                .value
            else {
                return Err(Failure::Api(ErrorCode::Unavailable));
            };
            for step in items {
                let give_up = step.phase == VolumeMovePhase::Finishing && {
                    let now = Instant::now();
                    seen.insert(step.id);
                    let since = *self.finishing.entry(step.id).or_insert(now);
                    overdue(since, now, step.downtime_seconds)
                };
                if step.due || give_up {
                    advance(store, controller, replicated, step, give_up, signal).await?;
                }
            }
            after = next_after;
            if after.is_none() {
                break;
            }
        }
        self.finishing.retain(|id, _| seen.contains(id));
        Ok(())
    }
}

async fn advance(
    store: &SqliteStore,
    controller: NodeActor,
    replicated: bool,
    step: VolumeMoveStep,
    give_up: bool,
    signal: Option<&ChangeSignal>,
) -> Result<(), Failure> {
    let attempt = Uuid::new_v4();
    let command = Command::V2(CommandV2 {
        actor: Actor::Node(controller),
        at: 0,
        operation: Some(Operation {
            id: attempt,
            fingerprint: Fingerprint::of(attempt.as_bytes()),
        }),
        if_match: None,
        mutation: Mutation::AdvanceVolumeMove {
            object: step.object,
            id: step.id,
            give_up,
        },
    });
    let Outcome::V1(applied) = propose_command(store, replicated, command).await?;
    match applied {
        // One move that cannot go on must not hold up the others.
        Applied::Rejected(code) => {
            tracing::debug!(?code, id = %step.id, "volume move did not advance");
        }
        _ => {
            if let Some(signal) = signal {
                signal.notify();
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_part_is_given_up_only_long_after_its_estimate() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        assert!(!overdue(start, after(0), 60));
        assert!(!overdue(start, after(839), 60));
        assert!(overdue(start, after(840), 60));
        assert!(!overdue(start, after(1 << 30), u64::MAX));
    }
}
