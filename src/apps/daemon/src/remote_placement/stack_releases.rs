use canaveral_domain::{
    Actor, Applied, Command, CommandV2, Mutation, Outcome, Query, QueryKind, StackReleaseAction,
    Store, StoreError, View,
};
use canaveral_store::SqliteStore;
use canaverald::ChangeSignal;
use uuid::Uuid;

pub(super) async fn run(store: &SqliteStore, replicated: bool, signal: Option<&ChangeSignal>) {
    let mut releases = Releases::default();
    let mut turns = super::ScanTurns::new();
    loop {
        turns.next(signal).await;
        if let Err(error) = releases.step(store, replicated, signal).await {
            tracing::debug!(?error, "stack releases are held");
        }
    }
}

#[derive(Default)]
struct Releases {
    after: Option<Uuid>,
}

impl Releases {
    async fn step(
        &mut self,
        store: &SqliteStore,
        replicated: bool,
        signal: Option<&ChangeSignal>,
    ) -> Result<(), StoreError> {
        fn unavailable<E>(_: E) -> StoreError {
            StoreError::Unavailable
        }
        let authority = if replicated {
            let permit = canaverald::control_features::require_ephemeral_clock(store)
                .await
                .map_err(unavailable)?;
            Some(permit.authority(store).await.map_err(unavailable)?)
        } else {
            None
        };
        let View::ActiveStackReleases { items, next_after } = store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::ActiveStackReleases { after: self.after },
            })
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?
            .value
        else {
            return Err(StoreError::Unavailable);
        };
        for release in items {
            let command = Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: 0,
                operation: None,
                if_match: None,
                mutation: Mutation::StackRelease {
                    project: release.project,
                    name: release.name,
                    action: StackReleaseAction::Advance {
                        number: release.number,
                        position: release.position,
                        epoch: authority.map_or(0, |authority| authority.term),
                    },
                },
            });
            let Outcome::V1(applied) = match authority {
                Some(authority) => {
                    store
                        .propose_leader_command(authority, command)
                        .await
                        .map_err(unavailable)?
                        .outcome
                }
                None => store.propose(command).await.map_err(unavailable)?,
            };
            match applied {
                Applied::Rejected(code) => tracing::debug!(?code, "stack release did not advance"),
                Applied::StackRelease(_) => {
                    if let Some(signal) = signal {
                        signal.notify();
                    }
                }
                _ => {}
            }
        }
        self.after = next_after;
        Ok(())
    }
}
