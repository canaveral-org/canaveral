//! Automatic renewal's local, roster-bound activation witness.

use super::{
    unavailable,
    wire::{Request, Response},
    LeaderCommandAuthority, Peer, RenewalMode, Replication, Revision, StateLock, RPC_TIMEOUT,
};
use crate::{database::Database, raft::Membership};
use canaveral_domain::{StorageResult, StoreError};
use futures_util::{stream::FuturesUnordered, StreamExt};
use openraft::vote::RaftLeaderId;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::sync::watch;
use uuid::Uuid;

const HISTORY: usize = 8;

type ProbeResult = Result<bool, io::ErrorKind>;

#[derive(Default)]
pub(super) struct ReadinessProbes(StateLock<Vec<Arc<Probe>>>);

struct Probe {
    authority: LeaderCommandAuthority,
    joining: StateLock<bool>,
    result: watch::Receiver<Option<ProbeResult>>,
    #[cfg(test)]
    joined: std::sync::atomic::AtomicUsize,
}

enum Readiness<'a> {
    Start(RunningProbe<'a>),
    Join(watch::Receiver<Option<ProbeResult>>),
    Wait(watch::Receiver<Option<ProbeResult>>),
}

struct RunningProbe<'a> {
    probes: &'a ReadinessProbes,
    probe: Arc<Probe>,
    result: watch::Sender<Option<ProbeResult>>,
}

impl Drop for RunningProbe<'_> {
    fn drop(&mut self) {
        self.probes
            .0
            .lock()
            .unwrap()
            .retain(|probe| !Arc::ptr_eq(probe, &self.probe));
    }
}

impl ReadinessProbes {
    fn enter(&self, authority: LeaderCommandAuthority) -> Readiness<'_> {
        let mut probes = self.0.lock().unwrap();
        if let Some(probe) = probes.iter().find(|probe| probe.authority == authority) {
            let result = probe.result.clone();
            return if *probe.joining.lock().unwrap() {
                #[cfg(test)]
                probe
                    .joined
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Readiness::Join(result)
            } else {
                Readiness::Wait(result)
            };
        }
        let (sender, receiver) = watch::channel(None);
        let probe = Arc::new(Probe {
            authority,
            joining: StateLock::new(true),
            result: receiver,
            #[cfg(test)]
            joined: Default::default(),
        });
        probes.push(probe.clone());
        Readiness::Start(RunningProbe {
            probes: self,
            probe,
            result: sender,
        })
    }

    #[cfg(test)]
    pub(super) fn joiners(&self, authority: LeaderCommandAuthority) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|probe| probe.authority == authority)
            .map_or(0, |probe| {
                probe.joined.load(std::sync::atomic::Ordering::Relaxed)
            })
    }
}

#[derive(Default)]
pub(super) struct WitnessRepairs {
    next: super::StateLock<Option<Repair>>,
    available: tokio::sync::Notify,
}

struct Repair {
    authority: LeaderCommandAuthority,
    roster: Membership,
    peers: Vec<Peer>,
    durable: BTreeSet<Uuid>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct DatabaseFile {
    device: u64,
    inode: u64,
    created: Option<SystemTime>,
}

impl DatabaseFile {
    #[cfg(unix)]
    fn read(database: &Database) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(database.path())?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            created: metadata.created().ok(),
        })
    }

    /// Without a stable file identity a witness cannot be bound to this
    /// database, so automatic renewal is unavailable.
    #[cfg(not(unix))]
    fn read(_: &Database) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn same_file(&self, current: &Self) -> bool {
        // Device numbers can change when the same filesystem is remounted.
        // Without creation time, keep the device check to distinguish
        // equal inode numbers on different filesystems.
        self.inode == current.inode
            && match (self.created, current.created) {
                (Some(previous), Some(now)) => previous == now,
                (None, None) => self.device == current.device,
                _ => false,
            }
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Witness {
    owner: super::PeerIdentity,
    database: DatabaseFile,
    revisions: Vec<Revision>,
}

pub(super) fn witness_path(db: &Database) -> PathBuf {
    let mut name = db.path().as_os_str().to_os_string();
    name.push("-renewal-activation");
    PathBuf::from(name)
}

fn read(db: &Database, owner: super::PeerIdentity) -> io::Result<Witness> {
    let database = DatabaseFile::read(db)?;
    let witness = File::open(witness_path(db))
        .ok()
        .and_then(|file| serde_json::from_reader::<_, Witness>(file.take(8 * 1024)).ok());
    if let Some(witness) =
        witness.filter(|witness| witness.owner == owner && witness.database.same_file(&database))
    {
        return Ok(witness);
    }
    Ok(Witness {
        owner,
        database,
        revisions: Vec::new(),
    })
}

pub(super) fn latest(db: &Database, owner: super::PeerIdentity) -> StorageResult<Option<Revision>> {
    Ok(read(db, owner)
        .map_err(|_| StoreError::Unavailable)?
        .revisions
        .last()
        .copied())
}

fn remember(db: &Database, owner: super::PeerIdentity, revision: Revision) -> io::Result<()> {
    let mut witness = read(db, owner)?;
    let path = witness_path(db);
    let parent = path.parent().ok_or_else(unavailable)?;
    if witness.revisions.contains(&revision) {
        return File::open(parent)?.sync_all();
    }
    witness
        .revisions
        .retain(|prior| prior.index < revision.index);
    if witness.revisions.len() == HISTORY {
        witness.revisions.remove(0);
    }
    witness.revisions.push(revision);
    // This sidecar is outside SQLite backups and snapshots. Its file identity
    // also excludes a copy of the entire directory. Older binaries ignore it.
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temporary, &witness)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path)?;
    File::open(parent)?.sync_all()
}

fn eligible(mode: RenewalMode, revision: Revision) -> bool {
    mode.enabled && mode.applied == Some(revision)
}

fn majority(roster: &Membership, voters: &BTreeSet<Uuid>) -> bool {
    roster
        .get_joint_config()
        .iter()
        .all(|set| set.intersection(voters).count() > set.len() / 2)
}

impl Replication {
    pub(super) async fn read_renewal_witness(
        &self,
        best_effort: bool,
    ) -> io::Result<Option<Revision>> {
        let database = self.database.clone();
        let owner = self.local;
        // A rename alone is not a durable witness. Do not report it while
        // remember_activation is still syncing the directory.
        let witness = if best_effort {
            database.try_lock_renewal_witness()
        } else {
            Some(database.lock_renewal_witness().await)
        };
        let Some(witness) = witness else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || {
            let _witness = witness;
            latest(&database, owner)
        })
        .await
        .map_err(io::Error::other)?
        .map_err(crate::raft::io_error)
    }

    /// A caller shares only a probe that has yet to count a peer reply.
    /// Late callers wait for a fresh probe within their original deadline.
    pub(super) async fn shared_automatic_renewal(
        self: &Arc<Self>,
        authority: LeaderCommandAuthority,
    ) -> io::Result<bool> {
        loop {
            match self.readiness_probes.enter(authority) {
                Readiness::Start(running) => {
                    let result = self
                        .qualify_automatic_renewal(authority, false, Some(&running.probe.joining))
                        .await;
                    *running.probe.joining.lock().unwrap() = false;
                    running
                        .result
                        .send_replace(Some(result.as_ref().copied().map_err(io::Error::kind)));
                    return result;
                }
                Readiness::Join(mut result) => {
                    let result = result.wait_for(Option::is_some).await.ok().and_then(|v| *v);
                    if let Some(result) = result {
                        let ready = result.map_err(io::Error::from)?;
                        return Ok(ready && self.command_authority().await? == authority);
                    }
                }
                Readiness::Wait(mut result) => {
                    let _ = result.wait_for(Option::is_some).await;
                }
            }
        }
    }

    /// All voters qualify the first activation. The leader records it locally
    /// and waits for durable witnesses in a majority of each committed voter
    /// set before issuing a grant. Any later quorum intersects those witnesses.
    /// The new leader still confirms an enabled majority and the usual Raft
    /// quorum before granting. Joint membership can inherit the old proof and
    /// must copy it to a majority of both electorates before finalization.
    pub(super) async fn qualify_automatic_renewal(
        self: &Arc<Self>,
        authority: LeaderCommandAuthority,
        continue_only: bool,
        joining: Option<&StateLock<bool>>,
    ) -> io::Result<bool> {
        if authority.leader != self.local || !self.options.gate.ordinary_renewal_enabled() {
            return Ok(false);
        }
        let revision = authority.membership;
        let (committed, effective) = self.memberships(false).await.map_err(|_| unavailable())?;
        if committed.log_id() != effective.log_id()
            || committed.log_id().map(Revision::from_log_id) != Some(revision)
        {
            return Ok(false);
        }
        let voters = committed.voter_ids().collect::<BTreeSet<_>>();
        if let Some(joining) = joining.filter(|_| voters.len() == 1) {
            *joining.lock().unwrap() = false;
        }
        let continuing = *self.renewal_activation.lock().unwrap() == Some(authority);
        // A continuing leader already has proof from this term and roster.
        // Never count a local copy still syncing toward a fresh proof.
        let local = self.renewal_mode(continuing && !continue_only).await?;
        if !eligible(local, revision) {
            return Ok(false);
        }
        let lineage = if continuing {
            Vec::new()
        } else {
            self.activation_lineage(revision).await?
        };
        let witnesses = |mode: RenewalMode| {
            mode.activated
                .is_some_and(|position| lineage.contains(&position))
        };
        let peers = voters
            .iter()
            .filter(|&&id| id != self.local.node_id)
            .map(|id| {
                committed
                    .get_node(id)
                    .map(|m| m.peer(self.local))
                    .ok_or_else(unavailable)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mut responses = peers
            .iter()
            .cloned()
            .map(|peer| async move {
                let id = peer.identity.node_id;
                (id, self.peer_renewal_mode(peer).await)
            })
            .collect::<FuturesUnordered<_>>();
        let mut enabled = BTreeSet::from([self.local.node_id]);
        let mut reachable = enabled.clone();
        let mut witnessed = continuing || witnesses(local);
        let mut durable = BTreeSet::new();
        if local.activated == Some(revision) {
            durable.insert(self.local.node_id);
        }
        while !(majority(&committed, &enabled) && witnessed) && (continue_only || enabled != voters)
        {
            let Some((id, response)) = responses.next().await else {
                break;
            };
            if let Some(joining) = joining {
                *joining.lock().unwrap() = false;
            }
            if let Ok(mode) = response {
                if mode.enabled {
                    reachable.insert(id);
                }
                if eligible(mode, revision) {
                    enabled.insert(id);
                    if mode.activated == Some(revision) {
                        durable.insert(id);
                    }
                }
                witnessed |= witnesses(mode);
            }
        }
        drop(responses);
        if !majority(&committed, &enabled) || (!witnessed && (continue_only || enabled != voters)) {
            // A live enabled majority can carry the old activation as soon
            // as it applies the joint entry. Finalization must retry in that
            // case. A change that repairs a disabled electorate can proceed.
            if continue_only && witnessed && majority(&committed, &reachable) {
                return Err(unavailable());
            }
            return Ok(false);
        }
        if self.command_authority().await? != authority {
            return Ok(false);
        }
        if !continuing || !majority(&committed, &durable) {
            if continuing && !continue_only {
                // A failed copy does not undo an activation this term. The
                // enabled Raft majority is still required for every grant.
                *self.witness_repairs.next.lock().unwrap() = Some(Repair {
                    authority,
                    roster: committed,
                    peers,
                    durable,
                });
                self.witness_repairs.available.notify_one();
                return Ok(true);
            }
            if self
                .copy_renewal_witnesses(authority, &committed, peers, durable)
                .await
                .is_err()
            {
                return if continue_only {
                    Err(unavailable())
                } else {
                    Ok(false)
                };
            }
            if self.command_authority().await? != authority {
                return Ok(false);
            }
            *self.renewal_activation.lock().unwrap() = Some(authority);
        }
        Ok(true)
    }

    pub(super) async fn repair_renewal_witnesses(self: Arc<Self>) {
        loop {
            self.witness_repairs.available.notified().await;
            let repair = self.witness_repairs.next.lock().unwrap().take();
            let Some(Repair {
                authority,
                roster,
                peers,
                mut durable,
            }) = repair
            else {
                continue;
            };
            let copy = async {
                if self.command_authority().await? != authority {
                    return Ok(());
                }
                // A skipped read during qualification says nothing about
                // durability. Check before syncing a supposedly missing copy.
                if !durable.contains(&self.local.node_id)
                    && self.read_renewal_witness(false).await? == Some(authority.membership)
                {
                    durable.insert(self.local.node_id);
                }
                self.copy_renewal_witnesses(authority, &roster, peers, durable)
                    .await
            };
            if let Err(error) = super::deadline(self.clock(), RPC_TIMEOUT, copy).await {
                tracing::warn!(
                    condition = "renewal_witness_repair", voter = %self.local.node_id,
                    membership = ?authority.membership, %error,
                    "could not restore a durable majority of renewal witnesses"
                );
            }
            self.clock().sleep(Duration::from_secs(2)).await;
        }
    }

    async fn copy_renewal_witnesses(
        self: &Arc<Self>,
        authority: LeaderCommandAuthority,
        roster: &Membership,
        peers: Vec<Peer>,
        mut durable: BTreeSet<Uuid>,
    ) -> io::Result<()> {
        if !durable.contains(&self.local.node_id) {
            if !self.remember_activation(self.local, authority).await? {
                return Err(unavailable());
            }
            durable.insert(self.local.node_id);
        }
        let mut replies = peers
            .into_iter()
            .map(|peer| async move {
                let request = Request::RememberRenewalActivation {
                    term: authority.term,
                    membership: authority.membership,
                };
                let id = peer.identity.node_id;
                matches!(
                    self.rpc(&self.routed_peer(&peer), request, RPC_TIMEOUT)
                        .await,
                    Ok(Response::RenewalActivationRemembered),
                )
                .then_some(id)
            })
            .collect::<FuturesUnordered<_>>();
        while !majority(roster, &durable) {
            let Some(reply) = replies.next().await else {
                return Err(io::Error::other("no durable witness majority answered"));
            };
            if let Some(id) = reply {
                durable.insert(id);
            }
        }
        Ok(())
    }

    pub(super) async fn hand_off_disabled_renewal(self: Arc<Self>) {
        loop {
            self.clock().sleep(Duration::from_secs(2)).await;
            let _ =
                super::deadline(self.clock(), RPC_TIMEOUT, self.transfer_to_enabled_voter()).await;
        }
    }

    pub(super) async fn transfer_to_enabled_voter(self: &Arc<Self>) -> io::Result<()> {
        let authority = self.command_authority().await?;
        let (committed, effective) = self.memberships(false).await.map_err(|_| unavailable())?;
        let [voters] = committed.get_joint_config().as_slice() else {
            return Ok(());
        };
        if committed.log_id() != effective.log_id()
            || committed.log_id().map(Revision::from_log_id) != Some(authority.membership)
        {
            return Ok(());
        }
        let mut responses = voters
            .iter()
            .copied()
            .filter(|&id| id != self.local.node_id)
            .filter_map(|id| {
                committed
                    .get_node(&id)
                    .map(|member| member.peer(self.local))
            })
            .map(|peer| async move {
                let id = peer.identity.node_id;
                self.peer_renewal_mode(peer)
                    .await
                    .ok()
                    .filter(|mode| eligible(*mode, authority.membership))
                    .map(|_| id)
            })
            .collect::<FuturesUnordered<_>>();
        let mut enabled = BTreeSet::new();
        while let Some(response) = responses.next().await {
            if let Some(id) = response {
                enabled.insert(id);
            }
            if majority(&committed, &enabled) {
                break;
            }
        }
        if !majority(&committed, &enabled) || self.command_authority().await? != authority {
            return Ok(());
        }
        let node = self.node()?;
        let committed_index = node
            .with_raft_state(move |state| {
                state.cluster_committed().and_then(|entry| {
                    (entry.committed_leader_id().term() == authority.term).then_some(entry.index)
                })
            })
            .await
            .map_err(|_| unavailable())?;
        let Some(index) = committed_index else {
            return Ok(());
        };
        let Some(lagging) =
            crate::raft::unmatched(node, self.local.node_id, authority.term, &enabled, index)
        else {
            return Ok(());
        };
        if let Some(successor) = enabled
            .into_iter()
            .find(|id| !lagging.contains(id) && self.answers(*id))
        {
            *self.renewal_handoff.lock().unwrap() = Some(self.clock().now());
            tracing::warn!(
                condition = "renewal_control_handoff", voter = %self.local.node_id,
                term = authority.term, successor = %successor,
                "ordinary renewal is off on the leader; transferring control to an enabled voter"
            );
            node.trigger()
                .transfer_leader(successor)
                .await
                .map_err(|_| unavailable())?;
        }
        Ok(())
    }

    pub(super) async fn activation_lineage(&self, revision: Revision) -> io::Result<Vec<Revision>> {
        let owner = self.local;
        self.database
            .snapshot(move |rows| {
                let state = rows.control_state()?;
                let mut revision = revision;
                let mut lineage = vec![revision];
                // Learner or endpoint changes can update the Raft revision with
                // the same voters. Across voter changes inherit at most one joint
                // step. Final must inherit the joint witnesses, not the old ones.
                let mut changed_voters = false;
                while let Some(evidence) = state.evidence.get(&revision.index) {
                    let Some(previous) = &evidence.predecessor else {
                        break;
                    };
                    let Some(prior) = previous.revision else {
                        break;
                    };
                    if evidence.configuration.revision != Some(revision)
                        || evidence.installation_id != owner.installation_id
                        || evidence.epoch != owner.epoch
                        || prior.index >= revision.index
                    {
                        break;
                    }
                    if previous.voter_sets != evidence.configuration.voter_sets {
                        if changed_voters {
                            break;
                        }
                        changed_voters = true;
                    }
                    lineage.push(prior);
                    revision = prior;
                }
                Ok(lineage)
            })
            .await
            .map_err(crate::raft::io_error)
    }

    pub(super) async fn remember_activation(
        &self,
        from: super::PeerIdentity,
        authority: LeaderCommandAuthority,
    ) -> io::Result<bool> {
        if !self.options.gate.ordinary_renewal_enabled() || from != authority.leader {
            return Ok(false);
        }
        // The atomic file replacement and fsync can wait for disk I/O. Use
        // a separate lock so local proposals and Raft appends can proceed.
        let witness = self.database.lock_renewal_witness().await;
        let local = self.local;
        let term = authority.term;
        let revision = authority.membership;
        let eligible = self
            .node()?
            .with_raft_state(move |state| {
                let (committed, effective) = super::memberships(state);
                let vote = state.vote_ref();
                vote.is_committed()
                    && vote.leader_id().term() == term
                    && *vote.leader_id().node_id() == from.node_id
                    && super::raft_voter(from, committed)
                    && super::raft_voter(local, committed)
                    && committed == effective
                    && committed.log_id().map(Revision::from_log_id) == Some(revision)
            })
            .await
            .map_err(|_| unavailable())?;
        if !eligible {
            return Ok(false);
        }
        let applied = self
            .database
            .snapshot(|rows| {
                Ok(rows
                    .applied_membership()?
                    .and_then(|(_, membership)| membership.log_id().map(Revision::from_log_id)))
            })
            .await
            .map_err(crate::raft::io_error)?;
        if applied != Some(revision) {
            return Ok(false);
        }
        // The witness is evidence for this applied revision. A later
        // revision can apply during the write. The leader rechecks the
        // term and membership after collecting acknowledgements.
        let db = self.database.clone();
        #[cfg(test)]
        let pause = self.pause_renewal_witness.lock().unwrap().take();
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            #[cfg(test)]
            if let Some(pause) = pause {
                pause.block();
            }
            let result = remember(&db, local, revision).map(|()| true);
            let elapsed = started.elapsed();
            drop(witness);
            if elapsed > Duration::from_millis(150) {
                tracing::warn!(
                    condition = "slow_renewal_witness", node_id = %local.node_id,
                    term = revision.term, index = revision.index,
                    elapsed_ms = %elapsed.as_millis(), saved = result.is_ok(),
                    "slow renewal witness write"
                );
            }
            result
        })
        .await
        .map_err(io::Error::other)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_probe_only_shares_with_current_callers_until_its_first_reply() {
        let probes = ReadinessProbes::default();
        let authority = LeaderCommandAuthority {
            leader: super::super::PeerIdentity {
                installation_id: Uuid::from_u128(1),
                node_id: Uuid::from_u128(2),
                incarnation: 1,
                epoch: 1,
            },
            term: 1,
            membership: Revision {
                term: 1,
                leader: Uuid::from_u128(2),
                index: 1,
            },
        };
        let Readiness::Start(first) = probes.enter(authority) else {
            panic!("expected a fresh probe");
        };
        let Readiness::Join(mut joined) = probes.enter(authority) else {
            panic!("callers should join before the first peer answer");
        };
        *first.probe.joining.lock().unwrap() = false;
        assert!(matches!(probes.enter(authority), Readiness::Wait(_)));
        let next = LeaderCommandAuthority {
            term: 2,
            ..authority
        };
        assert!(matches!(probes.enter(next), Readiness::Start(_)));
        drop(first);
        assert!(joined.wait_for(Option::is_some).await.is_err());

        let Readiness::Start(retry) = probes.enter(authority) else {
            panic!("cancellation must release the probe");
        };
        let Readiness::Join(mut joined) = probes.enter(authority) else {
            panic!("callers should join the retry");
        };
        *retry.probe.joining.lock().unwrap() = false;
        retry
            .result
            .send_replace(Some(Err(io::ErrorKind::TimedOut)));
        drop(retry);
        assert_eq!(
            *joined.wait_for(Option::is_some).await.unwrap(),
            Some(Err(io::ErrorKind::TimedOut))
        );
        assert!(matches!(probes.enter(authority), Readiness::Start(_)));
    }

    #[test]
    fn database_identity_accepts_a_remount_without_accepting_a_copy() {
        let saved = DatabaseFile {
            device: 1,
            inode: 23,
            created: Some(SystemTime::UNIX_EPOCH),
        };
        let mut current = saved.clone();
        current.device = 2;
        assert!(saved.same_file(&current));
        current.inode += 1;
        assert!(!saved.same_file(&current));
        current.inode = saved.inode;
        current.created = current
            .created
            .map(|old| old + std::time::Duration::from_secs(1));
        assert!(!saved.same_file(&current));

        let mut saved = saved;
        saved.created = None;
        current.created = None;
        assert!(!saved.same_file(&current));
        current.device = saved.device;
        assert!(saved.same_file(&current));
        current.inode += 1;
        assert!(!saved.same_file(&current));
    }
}
