//! Advance the committed replacement. A new leader reads the same phase and
//! uses that phase's keys from disk before submitting another command.

use super::{Custody, SecretContext, unavailable};
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, ErrorCode, Mutation, Outcome, Query, QueryKind,
    SecretsKeyChange, SecretsKeyId, SecretsKeyStep, SecretsRotation, SecretsRotationProblem,
    SecretsRotationReason, Store, View,
};
use canaveral_store::replication::LeaderCommandAuthority;
use std::{collections::BTreeSet, time::Duration};
use uuid::Uuid;

const INTERVAL: Duration = Duration::from_secs(2);
const BATCH: u16 = 16;

impl Custody {
    pub(super) async fn rotate(&self) {
        let mut last_error = None;
        loop {
            let error = self.rotate_once().await.err();
            if error != last_error {
                if let Some(code) = error {
                    tracing::warn!(?code, node = %self.store.identity().node_id, "secrets key replacement is waiting");
                }
                last_error = error;
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }

    pub(crate) async fn rotate_once(&self) -> Result<(), ErrorCode> {
        self.clean_completed().await?;
        let role = self.store.local_raft_role_term();
        if role.is_some_and(|(role, _)| role != "leader") {
            return Ok(());
        }
        let Some(state) = self.key_state().await.map_err(unavailable)? else {
            return Ok(());
        };
        let Some(rotation) = state.rotation.as_ref() else {
            return Ok(());
        };
        if rotation.change == SecretsKeyChange::Complete {
            return Ok(());
        }
        let authority = if role.is_some() {
            Some(
                self.store
                    .leader_command_authority()
                    .await
                    .map_err(unavailable)?,
            )
        } else {
            None
        };
        let next = match rotation.change {
            SecretsKeyChange::Asked => {
                let Ok(to) = self.files.candidate(rotation.request, state.key_id) else {
                    return self
                        .wait(
                            authority,
                            rotation,
                            SecretsRotationReason::KeyFileUnwritable,
                        )
                        .await;
                };
                SecretsKeyStep::Distribute {
                    from: state.key_id,
                    to,
                }
            }
            SecretsKeyChange::Distributing { to } => {
                let nodes = self.rotation_members(authority).await?;
                let others = self.other_controls(&nodes);
                if self.all_missing(&others, to).await {
                    SecretsKeyStep::RetryCandidate { to }
                } else {
                    let old_key_lost = self.all_missing(&others, state.key_id).await;
                    let (ready, waiting) = self
                        .prepare_rotation(
                            rotation,
                            (!old_key_lost).then_some(state.key_id),
                            to,
                            nodes,
                        )
                        .await?;
                    if ready == rotation.ready
                        && waiting == rotation.waiting
                        && old_key_lost == rotation.old_key_lost
                    {
                        return Ok(());
                    }
                    SecretsKeyStep::Prepared {
                        to,
                        ready,
                        waiting,
                        old_key_lost,
                    }
                }
            }
            SecretsKeyChange::Sealing { to, left: 0 } => {
                let nodes = self.rotation_members(authority).await?;
                let (ready, waiting) = self.prepare_rotation(rotation, None, to, nodes).await?;
                if waiting.is_empty() {
                    SecretsKeyStep::Finish { to }
                } else {
                    if ready == rotation.ready && waiting == rotation.waiting {
                        return Ok(());
                    }
                    SecretsKeyStep::Prepared {
                        to,
                        ready,
                        waiting,
                        old_key_lost: rotation.old_key_lost,
                    }
                }
            }
            SecretsKeyChange::Sealing { to, .. } => {
                if self.files.has(state.key_id) {
                    if rotation.old_key_lost {
                        self.commit_rotation(
                            authority,
                            SecretsKeyStep::ReportKeyLoss {
                                to,
                                old_key_lost: false,
                            },
                        )
                        .await?;
                    }
                    return match self.reseal_batch(authority, state.key_id, to).await {
                        Err(ErrorCode::SecretsKeyUnavailable) => {
                            self.wait(
                                authority,
                                rotation,
                                SecretsRotationReason::KeyUnavailableOnLeader,
                            )
                            .await
                        }
                        result => result,
                    };
                }
                let nodes = self.rotation_members(authority).await?;
                if rotation.old_key_lost {
                    return Ok(());
                }
                if !self
                    .all_missing(&self.other_controls(&nodes), state.key_id)
                    .await
                {
                    return self
                        .wait(
                            authority,
                            rotation,
                            SecretsRotationReason::KeyUnavailableOnLeader,
                        )
                        .await;
                }
                SecretsKeyStep::ReportKeyLoss {
                    to,
                    old_key_lost: true,
                }
            }
            SecretsKeyChange::Retiring { from } => {
                let mut nodes = self.rotation_members(authority).await?;
                let local = self.store.identity().node_id;
                nodes.remove(&local);
                let mut waiting = self.waiting_to_retire(&nodes, from, state.key_id).await;
                nodes.insert(local);
                if self.retire_local(from, state.key_id).await.is_err() {
                    waiting.insert(local);
                }
                let ready = nodes.difference(&waiting).copied().collect::<Vec<_>>();
                let waiting = waiting.into_iter().collect::<Vec<_>>();
                if !waiting.is_empty() && ready == rotation.ready && waiting == rotation.waiting {
                    return Ok(());
                }
                SecretsKeyStep::Retired {
                    to: state.key_id,
                    ready,
                    waiting,
                }
            }
            SecretsKeyChange::Complete => return Ok(()),
        };
        self.commit_rotation(authority, next).await
    }

    async fn wait(
        &self,
        authority: Option<LeaderCommandAuthority>,
        rotation: &SecretsRotation,
        reason: SecretsRotationReason,
    ) -> Result<(), ErrorCode> {
        let problem = SecretsRotationProblem {
            node: self.store.identity().node_id,
            reason,
        };
        if rotation.problem != Some(problem) {
            self.commit_rotation(
                authority,
                SecretsKeyStep::Waiting {
                    request: rotation.request,
                    problem,
                },
            )
            .await?;
            tracing::warn!(?reason, node = %problem.node, "secrets key replacement is waiting");
        }
        Ok(())
    }

    async fn rotation_members(
        &self,
        authority: Option<LeaderCommandAuthority>,
    ) -> Result<BTreeSet<Uuid>, ErrorCode> {
        let Some(authority) = authority else {
            return Ok(BTreeSet::from([self.store.identity().node_id]));
        };
        let configuration = self.membership().await?;
        if configuration.revision != Some(authority.membership) {
            return Err(ErrorCode::Unavailable);
        }
        Ok(configuration.voter_sets.iter().flatten().copied().collect())
    }

    fn other_controls(&self, nodes: &BTreeSet<Uuid>) -> BTreeSet<Uuid> {
        let local = self.store.identity().node_id;
        nodes
            .iter()
            .copied()
            .filter(|node| *node != local)
            .collect()
    }

    async fn prepare_rotation(
        &self,
        rotation: &SecretsRotation,
        from: Option<SecretsKeyId>,
        to: SecretsKeyId,
        mut nodes: BTreeSet<Uuid>,
    ) -> Result<(Vec<Uuid>, Vec<Uuid>), ErrorCode> {
        let _turn = self.sharing.lock().await;
        let local = self.store.identity().node_id;
        nodes.remove(&local);
        let mut waiting = BTreeSet::new();
        for id in from.into_iter().chain([to]) {
            let key = self.files.committed_key(id).ok();
            waiting.extend(
                self.missing(&nodes, id, key.as_ref().map(|key| &key.secret))
                    .await,
            );
            if key.is_none() {
                waiting.insert(local);
            }
        }
        nodes.insert(local);
        if self.files.named(rotation.request, to).is_err() {
            waiting.insert(local);
        }
        Ok((
            nodes.difference(&waiting).copied().collect(),
            waiting.into_iter().collect(),
        ))
    }

    async fn reseal_batch(
        &self,
        authority: Option<LeaderCommandAuthority>,
        from: SecretsKeyId,
        to: SecretsKeyId,
    ) -> Result<(), ErrorCode> {
        let old = self
            .files
            .committed_key(from)
            .map_err(|_| ErrorCode::SecretsKeyUnavailable)?;
        let new = self
            .files
            .committed_key(to)
            .map_err(|_| ErrorCode::SecretsKeyUnavailable)?;
        let reply = self
            .store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::OldSecretValues {
                    after: None,
                    limit: BATCH,
                },
            })
            .await
            .map_err(unavailable)??;
        let View::OldSecretValues(values) = reply.value else {
            return Err(ErrorCode::Internal);
        };
        for value in values {
            let context = SecretContext {
                installation_id: self.store.identity().installation_id,
                project_id: value
                    .object
                    .collection
                    .project()
                    .ok_or(ErrorCode::Internal)?
                    .project_id,
                secret_id: value.object.id,
                value_revision: value.revision,
            };
            let Ok(plaintext) = old.open(context, &value.sealed) else {
                self.commit_rotation(
                    authority,
                    SecretsKeyStep::Unreadable {
                        object: value.object,
                        revision: value.revision,
                    },
                )
                .await?;
                tracing::warn!(
                    project = %context.project_id, secret = %context.secret_id,
                    "a project secret could not be opened and needs re-entry"
                );
                continue;
            };
            let sealed = new
                .seal(context, plaintext.expose())
                .map_err(|_| ErrorCode::Internal)?;
            drop(plaintext);
            self.commit_rotation(
                authority,
                SecretsKeyStep::Reseal {
                    object: value.object,
                    revision: value.revision,
                    sealed,
                },
            )
            .await?;
        }
        Ok(())
    }

    async fn commit_rotation(
        &self,
        authority: Option<LeaderCommandAuthority>,
        step: SecretsKeyStep,
    ) -> Result<(), ErrorCode> {
        let waiting = match &step {
            SecretsKeyStep::Prepared { waiting, .. } | SecretsKeyStep::Retired { waiting, .. } => {
                waiting.clone()
            }
            _ => Vec::new(),
        };
        let lost = matches!(
            step,
            SecretsKeyStep::ReportKeyLoss {
                old_key_lost: true,
                ..
            }
        );
        let command = Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::ChangeSecretsKey { step },
        });
        let outcome = match authority {
            Some(authority) => {
                self.store
                    .propose_leader_command(authority, command)
                    .await
                    .map_err(unavailable)?
                    .outcome
            }
            None => self.store.propose(command).await.map_err(unavailable)?,
        };
        match outcome {
            Outcome::V1(Applied::Empty) => {
                if !waiting.is_empty() {
                    tracing::warn!(voters = ?waiting, "secrets key replacement is waiting for voters");
                }
                if lost {
                    tracing::warn!(
                        "the previous secrets key is unavailable on every voter; enter the listed values again"
                    );
                }
                Ok(())
            }
            Outcome::V1(Applied::Rejected(code)) => Err(code),
            Outcome::V1(_) => Err(ErrorCode::Internal),
        }
    }

    pub(super) async fn retire_local(
        &self,
        from: SecretsKeyId,
        to: SecretsKeyId,
    ) -> Result<(), ErrorCode> {
        let mut cache = self.ready.lock().await;
        let state = self
            .key_state()
            .await
            .map_err(unavailable)?
            .ok_or(ErrorCode::Unavailable)?;
        if state.key_id != to || state.change() != Some(SecretsKeyChange::Retiring { from }) {
            return Err(ErrorCode::SecretsKeyChanging);
        }
        self.files
            .retire(from, to)
            .map_err(|_| ErrorCode::SecretsKeyUnavailable)?;
        if cache.as_ref().is_some_and(|key| key.id == from) {
            *cache = None;
        }
        Ok(())
    }
}
