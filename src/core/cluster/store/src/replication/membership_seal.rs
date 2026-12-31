//! Durable promise retirement and its certificate at an applied joint cut.
use super::{
    Configuration, MembershipError, PeerIdentity, PromiseScope, RPC_TIMEOUT, Replication, Revision,
    archive::verify_control_signature, control, promises,
};
use crate::{
    Database,
    database::{decode, raft_state, save_raft_state, sql_error, sql_index},
    raft::{Entry, LogId, MEMBERSHIP, Membership, Payload, VOTE, Vote},
};
use canaveral_domain::{StorageResult, StoreError};
use futures_util::{StreamExt, stream::FuturesUnordered};
use openraft::ReadPolicy;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, sync::Arc};
use uuid::Uuid;

const SEALED: &str = "sealed_promise_activation";
const CONTEXT: &[u8] = b"canaveral/membership-seal/1\0";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Cut {
    installation: Uuid,
    epoch: u64,
    pub(super) revision: Revision,
    retiring: PromiseScope,
    incoming: PromiseScope,
}

impl Cut {
    fn current(tx: &Connection, local: PeerIdentity) -> StorageResult<Option<Self>> {
        let Some(membership) = raft_state::<Membership>(tx, MEMBERSHIP)? else {
            return Ok(None);
        };
        let state = control::control_state(tx)?;
        let configuration = control::trust_configuration(local, &membership, &state);
        Ok(Self::at(local, &membership, &configuration, &state))
    }

    fn at(
        local: PeerIdentity,
        membership: &Membership,
        configuration: &Configuration,
        state: &control::ControlState,
    ) -> Option<Self> {
        let [retiring, incoming] = promises::scopes(membership, state, configuration)?
            .try_into()
            .ok()?;
        Some(Self {
            installation: local.installation_id,
            epoch: local.epoch,
            revision: configuration.revision?,
            retiring,
            incoming,
        })
    }

    pub(super) fn message(&self) -> StorageResult<Vec<u8>> {
        // Keep the term out of the signed cut so a successor can reuse its
        // signature. The durable seal and `refuses` close the scope in every term.
        let mut bytes = CONTEXT.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| StoreError::Corrupt)?;
        Ok(bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SealCertificate {
    cut: Cut,
    term: u64,
    signatures: BTreeMap<Uuid, Vec<u8>>,
}

impl SealCertificate {
    pub(super) fn term(&self) -> u64 {
        self.term
    }

    fn valid(&self, membership: &Membership) -> StorageResult<bool> {
        let voters = self.cut.retiring.voters();
        if self.signatures.len() <= voters.len() / 2 || self.signatures.len() > voters.len() {
            return Ok(false);
        }
        let bytes = self.cut.message()?;
        Ok(self.signatures.iter().all(|(id, signature)| {
            voters.iter().any(|voter| voter.node_id == *id)
                && membership
                    .get_node(id)
                    .and_then(|member| member.ca.as_ref())
                    .is_some_and(|authority| verify_control_signature(authority, &bytes, signature))
        }))
    }
}

/// The latest local seal fences every earlier activation. Configuration
/// indices are monotone within an epoch, including across snapshot installs.
pub(super) fn refuses(tx: &Connection, scope: &PromiseScope) -> StorageResult<bool> {
    let Some(cut) = raft_state::<Cut>(tx, SEALED)? else {
        return Ok(false);
    };
    let PromiseScope::Activation {
        activation: sealed, ..
    } = cut.retiring
    else {
        return Err(StoreError::Corrupt);
    };
    Ok(match scope {
        PromiseScope::Legacy(_) => true,
        PromiseScope::Activation { activation, .. } => activation.index <= sealed.index,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Admission {
    Allowed,
    Refused,
    Hold,
}

fn log_hold(target: super::LossSubject) {
    tracing::debug!(target_host = %target.node_id, incarnation = target.incarnation,
        "membership change awaits durable promise drain");
}

fn refused(held: Option<super::LossSubject>) -> Admission {
    if let Some(target) = held {
        log_hold(target);
        Admission::Hold
    } else {
        Admission::Refused
    }
}

pub(crate) fn admits(
    db: &Database,
    tx: &Connection,
    entries: &[Entry],
) -> StorageResult<Admission> {
    let opted_in = db
        .gate()
        .is_some_and(|(_, gate)| gate.requires_membership_seal());
    for entry in entries {
        let (proposed, effect) = match &entry.payload {
            Payload::Membership(proposed) => (proposed, None),
            Payload::Control(proposed, effect) => (proposed, Some(effect)),
            _ => continue,
        };
        let state = control::control_state(tx)?;
        let current = raft_state::<Membership>(tx, MEMBERSHIP)?;
        // A restart can change the local opt-in while a host still relies on
        // a promise. Only a durable drain can remove that obligation.
        let held = promises::activation_hold(tx)?;
        let sealed_change = state.seal_required || held.is_some();
        if effect.is_none()
            && (held.is_some()
                || ((opted_in || sealed_change) && current.as_ref().is_some_and(control::trusted)))
        {
            return Ok(refused(held));
        }
        let Some(effect) = effect else { continue };
        let reduces_joint = matches!(proposed.get_joint_config().as_slice(), [_])
            && current
                .as_ref()
                .is_some_and(|membership| membership.get_joint_config().len() == 2);
        if ((opted_in || sealed_change)
            && effect.step == super::MembershipStep::Joint
            && !effect.seal_required)
            || (sealed_change && reduces_joint && effect.step != super::MembershipStep::Final)
        {
            return Ok(refused(held));
        }
        let Some(seal) = &effect.lease_seal else {
            if effect.step == super::MembershipStep::Final && sealed_change {
                return Ok(refused(held));
            }
            continue;
        };
        let local = PeerIdentity::from_marker(db.marker(), 1);
        if effect.step != super::MembershipStep::Final
            || seal.cut.revision != effect.previous
            || seal.term != entry.log_id.committed_leader_id().term
            || Cut::current(tx, local)?.as_ref() != Some(&seal.cut)
        {
            return Ok(Admission::Refused);
        }
        let membership = current.ok_or(StoreError::Corrupt)?;
        if !seal.valid(&membership)? {
            return Ok(Admission::Refused);
        }
    }
    Ok(Admission::Allowed)
}

/// How many leading entries of an append the applied state can judge.
///
/// A sealed final step waits for its joint step to apply. A later step to one
/// voter list waits for that final step: judged against the joint state, it
/// looks like a way around the seal, and a new node that replays a finished
/// change would refuse the same append for ever. The final step can also be
/// in the log already, when this node went down before it applied.
pub(super) fn judged(
    tx: &Connection,
    entries: &[Entry],
    applied: Option<LogId>,
) -> StorageResult<usize> {
    let mut finishes = false;
    for (offset, entry) in entries.iter().enumerate() {
        let Payload::Control(proposed, effect) = &entry.payload else {
            continue;
        };
        let waits = if effect.lease_seal.is_some() {
            finishes = true;
            applied.is_none_or(|through| through.index < effect.previous.index)
        } else {
            proposed.get_joint_config().len() == 1
                && (finishes || stores_final(tx, applied, entries[0].log_id.index)?)
        };
        if waits {
            return Ok(offset);
        }
    }
    Ok(entries.len())
}

/// Whether the log before `end` holds a sealed final step that has not applied.
fn stores_final(tx: &Connection, applied: Option<LogId>, end: u64) -> StorageResult<bool> {
    let after = applied.map_or(Ok(-1), |id| sql_index(id.index))?;
    let mut query = tx
        .prepare(
            "SELECT entry FROM raft_log WHERE position > ?1 AND position < ?2
             AND instr(entry, '\"lease_seal\":') > 0",
        )
        .map_err(sql_error)?;
    let mut rows = query.query([after, sql_index(end)?]).map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let entry: Entry = decode(&row.get::<_, Vec<u8>>(0).map_err(sql_error)?)?;
        if matches!(&entry.payload, Payload::Control(_, effect) if effect.lease_seal.is_some()) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Replication {
    /// Acknowledge only from the same SQLite transaction that checks the
    /// exact retiring scope and closes it to future local promises.
    pub(super) async fn seal_local(
        &self,
        leader: PeerIdentity,
        term: u64,
        cut: Cut,
    ) -> io::Result<Option<Vec<u8>>> {
        let local = self.local;
        let gate = self.options.gate.clone();
        let database = self.database.clone();
        self.database
            .run(move |handle| {
                promises::refresh(&mut handle.connection, &database, gate.as_ref())?;
                let tx = handle.connection.transaction().map_err(sql_error)?;
                let vote = raft_state::<Vote>(&tx, VOTE)?;
                if !(control::control_state(&tx)?.seal_required || gate.requires_membership_seal())
                    || !cut.retiring.voters().contains(&local)
                    || !vote.is_some_and(|vote| {
                        vote.is_committed()
                            && vote.leader_id().term == term
                            && vote.leader_id().node_id == leader.node_id
                    })
                    || Cut::current(&tx, local)?.as_ref() != Some(&cut)
                {
                    return Ok(None);
                }
                if let Some(target) = promises::scope_hold(&tx, &cut.retiring)? {
                    log_hold(target);
                    return Ok(None);
                }
                if refuses(&tx, &cut.retiring)?
                    && raft_state::<Cut>(&tx, SEALED)?.as_ref() != Some(&cut)
                {
                    return Ok(None);
                }
                let Some(signature) = gate.sign_membership_seal(&cut.message()?) else {
                    return Ok(None);
                };
                save_raft_state(&tx, SEALED, &cut)?;
                tx.commit().map_err(sql_error)?;
                Ok(Some(signature))
            })
            .await
            .map_err(crate::raft::io_error)
    }

    pub(super) async fn collect_membership_seal(
        self: &Arc<Self>,
        joint: &Membership,
    ) -> Result<SealCertificate, MembershipError> {
        use super::{
            unavailable,
            wire::{Request, Response},
        };
        let local = self.local;
        let revision = joint
            .log_id()
            .map(Revision::from_log_id)
            .ok_or(MembershipError::Unavailable)?;
        let cut = self
            .database
            .read_connection(move |connection| Cut::current(connection, local))
            .await
            .map_err(|_| MembershipError::Unavailable)?
            .filter(|cut| cut.revision == revision)
            .ok_or(MembershipError::InProgress)?;
        let certificate = super::transport::deadline(self.clock(), RPC_TIMEOUT, async {
            let node = self.node()?;
            let (boundary, _) = node
                .get_read_log_id(ReadPolicy::ReadIndex)
                .await
                .map_err(|_| unavailable())?;
            node.wait(None)
                .applied_index_at_least(Some(boundary.index()), "membership seal boundary")
                .await
                .map_err(|_| unavailable())?;
            let term = boundary.log_id().committed_leader_id().term;
            if boundary.log_id().committed_leader_id().node_id != local.node_id {
                return Err(unavailable());
            }
            let mut proof = SealCertificate {
                cut: cut.clone(),
                term,
                signatures: BTreeMap::new(),
            };
            let mut pending = FuturesUnordered::new();
            for &voter in cut.retiring.voters() {
                let peer = joint
                    .get_node(&voter.node_id)
                    .ok_or_else(unavailable)?
                    .peer(local);
                let peer = self.routed_peer(&peer);
                let cut = cut.clone();
                pending.push(async move {
                    let signature = if voter == local {
                        let _guard = self.authority.lock().await;
                        self.seal_local(local, term, cut).await.ok().flatten()
                    } else {
                        match self
                            .rpc(
                                &peer,
                                Request::SealMembership {
                                    term,
                                    cut: Box::new(cut),
                                },
                                RPC_TIMEOUT,
                            )
                            .await
                        {
                            Ok(Response::MembershipSeal(signature)) => Some(signature),
                            _ => None,
                        }
                    };
                    (voter.node_id, signature)
                });
            }
            let bytes = proof.cut.message().map_err(crate::raft::io_error)?;
            while let Some((id, signature)) = pending.next().await {
                if let Some(signature) = signature {
                    if joint
                        .get_node(&id)
                        .and_then(|member| member.ca.as_ref())
                        .is_some_and(|ca| verify_control_signature(ca, &bytes, &signature))
                    {
                        proof.signatures.insert(id, signature);
                        if proof.signatures.len() > cut.retiring.voters().len() / 2 {
                            return Ok(Some(proof));
                        }
                    }
                }
            }
            Ok(None)
        })
        .await
        .map_err(|_| MembershipError::Unavailable)?;
        certificate.ok_or(MembershipError::InProgress)
    }
}
