//! How the control nodes of one installation come to hold the same key.
//!
//! A control node that has the key asks the others whether they have it, and
//! hands it to those that do not. Only the two of them can read it on the way:
//! it is sealed for a key that the receiver makes for this one time.

use super::{Custody, KEY_LEN, KeyBytes, WrappingKey, unavailable};
use canaveral_domain::{ErrorCode, SecretsKeyChange, SecretsKeyId};
use canaveral_store::replication::{AnswerPeers, Configuration, PeerIdentity, Task};
use futures_util::future::join_all;
use ring::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey},
    agreement,
    hkdf::{HKDF_SHA256, Salt},
    rand::SystemRandom,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

const PURPOSE: &[u8] = b"canaveral-service-secrets-handover-v1";
/// How often a control node looks whether another one lacks the key.
const INTERVAL: Duration = Duration::from_secs(60);
/// How long one control node waits for another. A follower waits longer for the
/// leader that makes the first key.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case", deny_unknown_fields)]
enum Question {
    /// Do you have this key?
    Have { key_id: SecretsKeyId },
    /// Keep this key, sealed for the public key of your last `No`.
    Keep {
        key_id: SecretsKeyId,
        public: [u8; 32],
        sealed: Vec<u8>,
        #[serde(default)]
        versioned: bool,
    },
    /// Retire the earlier key after the reseal has committed.
    Retire {
        from: SecretsKeyId,
        to: SecretsKeyId,
    },
    /// Make the first key of the installation. Only the leader does.
    Make,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
enum Answer {
    Yes,
    No { public: [u8; 32] },
}

/// What a receiver keeps between its `No` and the key: one for each node.
#[derive(Default)]
pub(super) struct Receiving(Mutex<BTreeMap<Uuid, Receiver>>);

struct Receiver {
    private: agreement::EphemeralPrivateKey,
    public: [u8; 32],
}

/// Everything that a sealed key is bound to.
struct Route {
    giver: PeerIdentity,
    receiver: PeerIdentity,
    key_id: SecretsKeyId,
    giver_public: [u8; 32],
    receiver_public: [u8; 32],
}

impl Route {
    fn context(&self) -> Vec<u8> {
        let mut context = PURPOSE.to_vec();
        for peer in [self.giver, self.receiver] {
            context.extend_from_slice(peer.installation_id.as_bytes());
            context.extend_from_slice(peer.node_id.as_bytes());
            context.extend_from_slice(&peer.incarnation.to_be_bytes());
            context.extend_from_slice(&peer.epoch.to_be_bytes());
        }
        context.extend_from_slice(&self.key_id.0);
        context.extend_from_slice(&self.giver_public);
        context.extend_from_slice(&self.receiver_public);
        context
    }

    /// Both ends made their key for this one message, so the cipher key is
    /// never used twice and the nonce can be fixed.
    fn cipher(
        &self,
        private: agreement::EphemeralPrivateKey,
        peer: [u8; 32],
    ) -> Option<LessSafeKey> {
        let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, peer);
        agreement::agree_ephemeral(private, &peer, |shared| {
            let key = Salt::new(HKDF_SHA256, PURPOSE).extract(shared);
            let key = key.expand(&[b"aead"], &CHACHA20_POLY1305).ok()?;
            Some(LessSafeKey::new(UnboundKey::from(key)))
        })
        .ok()?
    }

    fn seal(&self, private: agreement::EphemeralPrivateKey, key: &KeyBytes) -> Option<Vec<u8>> {
        let cipher = self.cipher(private, self.receiver_public)?;
        let mut sealed = Zeroizing::new(key.to_vec());
        let tag = cipher
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key([0; 12]),
                Aad::from(self.context()),
                &mut sealed,
            )
            .ok()?;
        Some([&sealed[..], tag.as_ref()].concat())
    }

    fn open(&self, private: agreement::EphemeralPrivateKey, sealed: &[u8]) -> Option<KeyBytes> {
        let cipher = self.cipher(private, self.giver_public)?;
        let mut bytes = Zeroizing::new(sealed.to_vec());
        let key = cipher
            .open_in_place(
                Nonce::assume_unique_for_key([0; 12]),
                Aad::from(self.context()),
                &mut bytes,
            )
            .ok()?;
        let mut opened = Zeroizing::new([0; KEY_LEN]);
        (key.len() == KEY_LEN).then(|| opened.copy_from_slice(key))?;
        Some(opened)
    }
}

fn fresh() -> io::Result<(agreement::EphemeralPrivateKey, [u8; 32])> {
    let failed = |_| io::Error::other("no fresh key");
    let private =
        agreement::EphemeralPrivateKey::generate(&agreement::X25519, &SystemRandom::new())
            .map_err(failed)?;
    let public = private.compute_public_key().map_err(failed)?;
    let public = public
        .as_ref()
        .try_into()
        .map_err(|_| io::Error::other("no fresh key"))?;
    Ok((private, public))
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn votes(configuration: &Configuration, node: Uuid) -> bool {
    configuration
        .voter_sets
        .iter()
        .any(|voters| voters.contains(&node))
}

fn member(configuration: &Configuration, node: Uuid) -> Option<PeerIdentity> {
    configuration
        .peers
        .get(&node)
        .or_else(|| configuration.learners.get(&node))
        .map(|peer| peer.identity)
}

/// Whether `ready` holds more than half of every set of voters.
fn is_majority(voter_sets: &[BTreeSet<Uuid>], ready: &BTreeSet<Uuid>) -> bool {
    !voter_sets.is_empty()
        && voter_sets
            .iter()
            .all(|voters| 2 * voters.intersection(ready).count() > voters.len())
}

/// Whether the voters `after` a change can still read every secret, when
/// `holders` say that they have the key. If no voter has it, it is lost, and
/// the change must not wait for it.
fn keeps_the_key(
    before: &BTreeSet<Uuid>,
    after: &BTreeSet<Uuid>,
    holders: &BTreeSet<Uuid>,
    change: Option<SecretsKeyChange>,
) -> bool {
    if matches!(change, Some(SecretsKeyChange::Sealing { .. })) {
        return after.is_subset(holders);
    }
    before.is_disjoint(holders)
        || (after.difference(before).all(|node| holders.contains(node))
            && !after.is_disjoint(holders))
}

impl Custody {
    pub(super) async fn clean_completed(&self) -> Result<(), ErrorCode> {
        // A newly received candidate may be needed for the next replacement.
        // Keep its receive lock across the applied-state read and cleanup.
        let _receiving = self.receiving.0.lock().await;
        if let Some(state) = self
            .store
            .applied_secrets_key()
            .await
            .map_err(unavailable)?
            .filter(|state| state.change() == Some(SecretsKeyChange::Complete))
        {
            self.files
                .prune_completed(state)
                .map_err(|_| ErrorCode::SecretsKeyUnavailable)?;
        }
        Ok(())
    }
    /// Answer the other control nodes, and give them the key when they lack
    /// it. Runs for as long as the daemon does.
    pub(crate) async fn share(self: &Arc<Self>) {
        self.listen();
        tokio::join!(self.share_periodically(), self.rotate());
    }

    async fn share_periodically(&self) {
        let mut without = BTreeSet::new();
        loop {
            match self.share_once().await {
                Ok(now) => {
                    for node in now.difference(&without) {
                        tracing::warn!(
                            condition = "secrets_key_not_shared",
                            %node,
                            "a control node does not have the key of this installation's secrets yet"
                        );
                    }
                    without = now;
                }
                Err(error) => {
                    tracing::debug!(?error, "the secrets key was not offered to anybody");
                }
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }

    pub(crate) fn listen(self: &Arc<Self>) {
        let answers: Weak<Self> = Arc::downgrade(self);
        self.store.answer_peers(answers);
    }

    /// Hand the committed key to every member without it. Gives the members
    /// that still lack it.
    pub(crate) async fn share_once(&self) -> Result<BTreeSet<Uuid>, ErrorCode> {
        let _turn = self.sharing.lock().await;
        if self.store.local_raft_role_term().is_none() {
            return Ok(BTreeSet::new());
        }
        let Some(state) = self.key_state().await.map_err(unavailable)? else {
            return Ok(BTreeSet::new());
        };
        self.store
            .leader_barrier()
            .await
            .map_err(|_| ErrorCode::Unavailable)?;
        let configuration = self.membership().await?;
        if !votes(&configuration, self.store.identity().node_id) {
            return Ok(BTreeSet::new());
        }
        let others = configuration
            .peers
            .keys()
            .chain(configuration.learners.keys())
            .copied()
            .filter(|node| *node != self.store.identity().node_id)
            .collect::<BTreeSet<_>>();
        let mut missing = BTreeSet::new();
        for id in std::iter::once(state.key_id).chain(state.next_key()) {
            if let Ok(key) = self.files.committed_key(id) {
                missing.extend(self.missing(&others, id, Some(&key.secret)).await);
            }
        }
        Ok(missing)
    }

    /// The nodes that do not say they have the key, after it was offered to
    /// them when `key` is given.
    pub(super) async fn missing(
        &self,
        nodes: &BTreeSet<Uuid>,
        key_id: SecretsKeyId,
        key: Option<&KeyBytes>,
    ) -> BTreeSet<Uuid> {
        join_all(nodes.iter().map(|node| async move {
            let asked = async {
                match key {
                    Some(key) => self.hand_over(*node, key_id, key).await,
                    None => self
                        .ask(*node, &Question::Have { key_id })
                        .await
                        .map(|answer| answer == Answer::Yes),
                }
            };
            // Without an answer in time it may have the key, but nothing
            // counts on that.
            let has = tokio::time::timeout(PATIENCE, asked).await;
            match has.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
                Ok(true) => None,
                Ok(false) => Some(*node),
                Err(error) => {
                    tracing::debug!(%node, %error, "a control node did not take the secrets key");
                    Some(*node)
                }
            }
        }))
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    /// A timeout is not evidence that a key is gone.
    pub(super) async fn all_missing(&self, nodes: &BTreeSet<Uuid>, key_id: SecretsKeyId) -> bool {
        !self.files.has(key_id)
            && join_all(nodes.iter().map(|node| async move {
                confirms_absence(self.ask(*node, &Question::Have { key_id })).await
            }))
            .await
            .into_iter()
            .all(|missing| missing)
    }

    pub(super) async fn membership(&self) -> Result<Configuration, ErrorCode> {
        self.store
            .view()
            .await
            .map(|view| view.committed)
            .map_err(|_| ErrorCode::Unavailable)
    }

    async fn ask(&self, node: Uuid, question: &Question) -> io::Result<Answer> {
        let question = serde_json::to_vec(question).map_err(io::Error::other)?;
        let answer = self.store.ask_peer(node, question).await?;
        serde_json::from_slice(&answer).map_err(io::Error::other)
    }

    async fn hand_over(
        &self,
        node: Uuid,
        key_id: SecretsKeyId,
        key: &KeyBytes,
    ) -> io::Result<bool> {
        let Answer::No { public } = self.ask(node, &Question::Have { key_id }).await? else {
            return Ok(true);
        };
        // A majority confirms, right before the key leaves this machine, that
        // both are still control nodes. A node that was removed gets nothing.
        self.store
            .leader_barrier()
            .await
            .map_err(|_| denied("no majority confirms the control nodes"))?;
        let configuration = self
            .membership()
            .await
            .map_err(|_| denied("the control nodes are not known"))?;
        let local = self.store.identity().node_id;
        let (Some(giver), Some(receiver)) =
            (member(&configuration, local), member(&configuration, node))
        else {
            return Err(denied("not a control node"));
        };
        let state = self
            .key_state()
            .await
            .map_err(|_| denied("no committed key"))?;
        if state.as_ref().is_some_and(|state| !state.allows(key_id)) {
            return Err(denied("this is not a key of the installation"));
        }
        let (private, giver_public) = fresh()?;
        let route = Route {
            giver,
            receiver,
            key_id,
            giver_public,
            receiver_public: public,
        };
        let sealed = route
            .seal(private, key)
            .ok_or_else(|| denied("the key could not be sealed"))?;
        let keep = Question::Keep {
            key_id,
            public: giver_public,
            sealed,
            versioned: state.is_some_and(|state| state.rotation.is_some()),
        };
        let kept = self.ask(node, &keep).await? == Answer::Yes;
        if kept {
            tracing::info!(%node, "gave a control node the key of this installation's secrets");
        }
        Ok(kept)
    }

    async fn reply(&self, peer: PeerIdentity, question: Question) -> io::Result<Answer> {
        match question {
            Question::Have { key_id } => {
                let state = self
                    .store
                    .applied_secrets_key()
                    .await
                    .map_err(|_| denied("no committed key"))?;
                let allowed = state.as_ref().is_none_or(|state| state.allows(key_id));
                if allowed && self.files.has(key_id) {
                    if let Some(state) = state
                        .as_ref()
                        .filter(|state| state.next_key() == Some(key_id))
                    {
                        let rotation = state
                            .rotation
                            .as_ref()
                            .ok_or_else(|| denied("no requested replacement"))?;
                        self.files.named(rotation.request, key_id)?;
                    }
                    self.files.promote_if_current(key_id, &state)?;
                    return Ok(Answer::Yes);
                }
                let (private, public) = fresh()?;
                let receiver = Receiver { private, public };
                self.receiving.0.lock().await.insert(peer.node_id, receiver);
                Ok(Answer::No { public })
            }
            Question::Keep {
                key_id,
                public,
                sealed,
                versioned,
            } => {
                // Gone after one use, whatever comes of it. The lock is kept
                // until the key is on disk: a key that the leader before this
                // one offered can then not take the place of a newer one.
                let mut receiving = self.receiving.0.lock().await;
                let receiver = receiving
                    .remove(&peer.node_id)
                    .ok_or_else(|| denied("no key was asked for"))?;
                let local = self.may_give(peer, key_id).await?;
                let route = Route {
                    giver: peer,
                    receiver: local,
                    key_id,
                    giver_public: public,
                    receiver_public: receiver.public,
                };
                let key = route
                    .open(receiver.private, &sealed)
                    .ok_or_else(|| denied("the offered key does not open"))?;
                let kept = if versioned {
                    self.files.keep_version(key_id, &key)?;
                    self.files.promote_if_current(
                        key_id,
                        &self
                            .store
                            .applied_secrets_key()
                            .await
                            .map_err(|_| denied("no committed key"))?,
                    )
                } else {
                    self.files.keep_offered(key_id, &key)
                };
                kept.inspect_err(|error| {
                    tracing::warn!(
                        condition = "secrets_key_not_kept",
                        path = %self.files.path().display(),
                        giver = %peer.node_id,
                        %error,
                        "this control node could not keep the key of this installation's secrets"
                    );
                })?;
                tracing::info!(giver = %peer.node_id, "received the key of this installation's secrets");
                Ok(Answer::Yes)
            }
            Question::Retire { from, to } => {
                self.may_give(peer, to).await?;
                self.retire_local(from, to)
                    .await
                    .map_err(|_| denied("the earlier key could not be retired"))?;
                Ok(Answer::Yes)
            }
            Question::Make => {
                let mut ready = self.ready.lock().await;
                self.make_first(&mut ready)
                    .await
                    .map_err(|code| io::Error::other(format!("{code:?}")))?;
                Ok(Answer::Yes)
            }
        }
    }

    /// Whether `peer` may give this node that key: the committed one from any
    /// voter, and before there is one only from the leader.
    async fn may_give(&self, peer: PeerIdentity, key_id: SecretsKeyId) -> io::Result<PeerIdentity> {
        let unknown = |_| denied("the control nodes are not known");
        let configuration = self.membership().await.map_err(unknown)?;
        let local = self.store.identity().node_id;
        let this = member(&configuration, local).ok_or_else(|| denied("not a control node"))?;
        if !votes(&configuration, peer.node_id)
            || member(&configuration, peer.node_id) != Some(peer)
        {
            return Err(denied("only a voter gives the key"));
        }
        // A node without a vote cannot ask a majority what is committed. A
        // wrong key does no harm there: it is only used once it is.
        if !votes(&configuration, local) {
            return Ok(this);
        }
        let barrier = self
            .store
            .leader_barrier()
            .await
            .map_err(|_| denied("no majority confirms the control nodes"))?;
        // The barrier may have installed a more recent membership.
        let configuration = self.membership().await.map_err(unknown)?;
        if member(&configuration, local) != Some(this)
            || !votes(&configuration, peer.node_id)
            || member(&configuration, peer.node_id) != Some(peer)
        {
            return Err(denied("not a control node"));
        }
        let allowed = match self
            .key_state()
            .await
            .map_err(|_| denied("no committed key"))?
        {
            Some(committed) => committed.allows(key_id),
            None => barrier.leader == peer,
        };
        allowed
            .then_some(this)
            .ok_or_else(|| denied("this is not the key of the installation"))
    }

    /// Commit the installation's first key, if there is none yet. Other
    /// control nodes have it on disk before that, so losing one machine
    /// cannot lose every secret. The caller holds `ready`.
    pub(super) async fn make_first(
        &self,
        _ready: &mut Option<WrappingKey>,
    ) -> Result<SecretsKeyId, ErrorCode> {
        if let Some(key_id) = self.committed().await.map_err(unavailable)? {
            return Ok(key_id);
        }
        // Without replication there is no other control node.
        if self.store.local_raft_role_term().is_none() {
            let key = self.files.first_key().map_err(|error| {
                self.key_unavailable(&error, "could not create or read the secrets key file")
            })?;
            return self.commit(None, key.id).await;
        }
        // A key that the leader before this one gives is either kept before
        // this, and used, or refused after it.
        let receiving = self.receiving.0.lock().await;
        let leader = self
            .store
            .leader_command_authority()
            .await
            .map_err(unavailable)?;
        let configuration = self.membership().await?;
        // The voters of a change that is not committed yet were not asked.
        if configuration.revision != Some(leader.membership) {
            return Err(ErrorCode::Unavailable);
        }
        let local = self.store.identity().node_id;
        let voters = configuration.voter_sets.iter().flatten().copied();
        let mut ready = voters.collect::<BTreeSet<_>>();
        let key = self.files.first_key().map_err(|error| {
            self.key_unavailable(&error, "could not create or read the secrets key file")
        })?;
        drop(receiving);
        ready.remove(&local);
        let missing = self.missing(&ready, key.id, Some(&key.secret)).await;
        ready.retain(|node| !missing.contains(node));
        ready.insert(local);
        if !is_majority(&configuration.voter_sets, &ready) {
            return Err(ErrorCode::SecretsSingleControl);
        }
        self.commit(Some(leader), key.id).await
    }

    /// Ask the leader to make the first key, then use what is committed.
    pub(super) async fn have_first_made(
        &self,
        ready: &mut Option<WrappingKey>,
    ) -> Result<SecretsKeyId, ErrorCode> {
        if self.store.local_raft_role_term().is_none() {
            return self.make_first(ready).await;
        }
        let barrier = self
            .store
            .leader_barrier()
            .await
            .map_err(|_| ErrorCode::Unavailable)?;
        if barrier.leader.node_id == self.store.identity().node_id {
            return self.make_first(ready).await;
        }
        let made = self.ask(barrier.leader.node_id, &Question::Make).await;
        self.committed().await.map_err(unavailable)?.ok_or_else(|| {
            tracing::warn!(
                ?made,
                "the leading control node did not make the secrets key"
            );
            ErrorCode::SecretsSingleControl
        })
    }

    /// Whether a change of the voters leaves the secrets readable.
    pub(super) async fn allows(
        &self,
        before: &BTreeSet<Uuid>,
        after: &BTreeSet<Uuid>,
    ) -> Result<(), ErrorCode> {
        let Some(state) = self.key_state().await.map_err(unavailable)? else {
            return Ok(());
        };
        let local = self.store.identity().node_id;
        let everyone = before | after;
        let others = everyone
            .iter()
            .copied()
            .filter(|node| *node != local)
            .collect();
        let current = (!state.rotation.as_ref().is_some_and(|rotation| {
            rotation.old_key_lost && matches!(rotation.change, SecretsKeyChange::Sealing { .. })
        }))
        .then_some(state.key_id);
        for key_id in current.into_iter().chain(state.next_key()) {
            let mut missing = self.missing(&others, key_id, None).await;
            if !self.files.has(key_id) {
                missing.insert(local);
            }
            let holders = &everyone - &missing;
            if !keeps_the_key(before, after, &holders, state.change()) {
                tracing::warn!(
                    condition = "secrets_key_not_shared",
                    ?missing,
                    "the proposed voter set lacks the project secrets key; restore it on the proposed voters or remove the absent voters together in one membership change"
                );
                return Err(ErrorCode::SecretsKeyUnavailable);
            }
        }
        Ok(())
    }

    pub(super) async fn waiting_to_retire(
        &self,
        nodes: &BTreeSet<Uuid>,
        from: SecretsKeyId,
        to: SecretsKeyId,
    ) -> BTreeSet<Uuid> {
        join_all(nodes.iter().map(|node| async move {
            (!confirms_retirement(self.ask(*node, &Question::Retire { from, to })).await)
                .then_some(*node)
        }))
        .await
        .into_iter()
        .flatten()
        .collect()
    }
}

async fn confirms_retirement(reply: impl std::future::Future<Output = io::Result<Answer>>) -> bool {
    matches!(
        tokio::time::timeout(PATIENCE, reply).await,
        Ok(Ok(Answer::Yes))
    )
}

async fn confirms_absence(reply: impl std::future::Future<Output = io::Result<Answer>>) -> bool {
    matches!(
        tokio::time::timeout(PATIENCE, reply).await,
        Ok(Ok(Answer::No { .. }))
    )
}

impl AnswerPeers for Custody {
    fn answer<'a>(
        &'a self,
        peer: PeerIdentity,
        question: Vec<u8>,
    ) -> Task<'a, io::Result<Vec<u8>>> {
        Box::pin(async move {
            let question = serde_json::from_slice(&question).map_err(io::Error::other)?;
            let answer = self.reply(peer, question).await.inspect_err(|error| {
                tracing::debug!(peer = %peer.node_id, %error, "a question about the secrets key was refused");
            })?;
            serde_json::to_vec(&answer).map_err(io::Error::other)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_secrets::files::KeyFiles;

    #[tokio::test(start_paused = true)]
    async fn a_voter_that_does_not_reply_has_not_retired_its_key() {
        assert!(!confirms_retirement(std::future::pending()).await);
        assert!(confirms_retirement(async { Ok(Answer::Yes) }).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_voter_must_explicitly_report_that_it_has_lost_a_key() {
        assert!(!confirms_absence(std::future::pending()).await);
        assert!(!confirms_absence(async { Err(io::ErrorKind::ConnectionReset.into()) }).await);
        assert!(!confirms_absence(async { Ok(Answer::Yes) }).await);
        assert!(confirms_absence(async { Ok(Answer::No { public: [1; 32] }) }).await);
    }

    /// What the receiver believes, against what was sealed.
    type Change = dyn Fn(&mut Route, &mut Vec<u8>);

    fn peer(node: u128, incarnation: u64) -> PeerIdentity {
        PeerIdentity {
            installation_id: Uuid::from_u128(1),
            node_id: Uuid::from_u128(node),
            incarnation,
            epoch: 1,
        }
    }

    #[test]
    fn a_key_opens_only_for_the_node_it_was_sealed_for() {
        let key = Zeroizing::new([7; KEY_LEN]);
        let opened = |change: &Change| {
            let (giving, giver_public) = fresh().unwrap();
            let (receiving, receiver_public) = fresh().unwrap();
            let route = || Route {
                giver: peer(1, 1),
                receiver: peer(2, 1),
                key_id: SecretsKeyId([3; 32]),
                giver_public,
                receiver_public,
            };
            let mut sealed = route().seal(giving, &key).unwrap();
            assert_eq!(sealed.len(), KEY_LEN + 16);
            assert!(!sealed.windows(8).any(|part| part == [7; 8]));
            let mut believed = route();
            change(&mut believed, &mut sealed);
            believed.open(receiving, &sealed)
        };
        assert_eq!(opened(&|_, _| {}).as_deref(), Some(&*key));
        let changes: [&Change; 8] = [
            &|route, _| route.giver = peer(3, 1),
            &|route, _| route.giver = peer(1, 2),
            &|route, _| route.receiver = peer(3, 1),
            &|route, _| route.key_id = SecretsKeyId([4; 32]),
            &|route, _| route.giver_public = fresh().unwrap().1,
            &|route, _| route.receiver_public = fresh().unwrap().1,
            &|_, sealed| sealed[0] ^= 1,
            &|_, sealed| sealed.clear(),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            assert!(opened(change).is_none(), "change {index}");
        }
    }

    #[test]
    fn voters_change_only_while_the_key_stays_with_them() {
        let set = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        for (before, after, holders, kept) in [
            // A new voter needs the key.
            (&[1][..], &[1, 2][..], &[1, 2][..], true),
            (&[1], &[1, 2], &[1], false),
            // One that already votes does not hold back another change.
            (&[1, 2, 3], &[1, 2], &[1], true),
            // The last one with the key does not leave.
            (&[1, 2, 3], &[2, 3], &[1], false),
            (&[1, 2, 3], &[2, 3], &[1, 3], true),
            // Lost everywhere, or its last owner is: the cluster goes on.
            (&[1, 2, 3], &[2, 3], &[], true),
            (&[1], &[1, 2], &[], true),
            // A learner alone with the key says nothing about the voters.
            (&[1], &[1, 2], &[2], true),
        ] {
            assert_eq!(
                keeps_the_key(&set(before), &set(after), &set(holders), None),
                kept,
                "{before:?} {after:?} {holders:?}"
            );
        }
    }

    #[test]
    fn resealing_requires_the_key_on_every_proposed_voter() {
        let set = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let before = set(&[1, 2, 3]);
        let after = set(&[1, 2]);
        let only_one = set(&[1]);
        let sealing = Some(SecretsKeyChange::Sealing {
            to: SecretsKeyId([3; 32]),
            left: 1,
        });
        assert!(keeps_the_key(&before, &after, &only_one, None));
        assert!(!keeps_the_key(&before, &after, &only_one, sealing));
        assert!(keeps_the_key(&before, &after, &after, sealing));
    }

    #[test]
    fn most_of_every_set_of_voters_has_the_first_key() {
        let set = |ids: &[u128]| ids.iter().copied().map(Uuid::from_u128).collect();
        let majority = |sets: &[&[u128]], ready: &[u128]| {
            is_majority(
                &sets.iter().map(|ids| set(ids)).collect::<Vec<_>>(),
                &set(ready),
            )
        };
        assert!(majority(&[&[1]], &[1]));
        assert!(!majority(&[&[1, 2]], &[1]));
        assert!(majority(&[&[1, 2, 3]], &[1, 3]));
        assert!(!majority(&[&[1, 2, 3], &[3, 4, 5]], &[1, 2, 3]));
        assert!(majority(&[&[1, 2, 3], &[3, 4, 5]], &[1, 3, 4]));
        assert!(!majority(&[], &[1]));
    }

    #[test]
    fn an_offered_key_waits_for_its_identifier_and_replaces_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key");
        let offered = directory.path().join("key.offered");
        let files = KeyFiles::new(path.clone());
        let key = |byte| {
            let bytes = Zeroizing::new([byte; KEY_LEN]);
            (WrappingKey::derive(&bytes[..]).unwrap().id, bytes)
        };
        let ((one, one_bytes), (two, two_bytes)) = (key(1), key(2));

        assert!(files.keep_offered(two, &one_bytes).is_err());
        files.keep_offered(one, &one_bytes).unwrap();
        assert!(files.has(one) && !path.exists());
        // The next attempt has another key, and that one is committed.
        files.keep_offered(two, &two_bytes).unwrap();
        assert!(!files.has(one));
        assert!(files.committed_key(one).is_err());
        assert!(!path.exists());
        assert!(files.committed_key(two).unwrap().id == two);
        assert!(path.exists() && !offered.exists());
        // Killed between the two halves of the move.
        std::fs::hard_link(&path, &offered).unwrap();
        assert!(files.committed_key(two).is_ok());
        assert!(path.exists() && !offered.exists());

        assert!(files.keep_offered(one, &one_bytes).is_err());
        files.keep_offered(two, &two_bytes).unwrap();
        assert!(files.committed_key(one).is_err());
        assert!(files.has(two) && !offered.exists());
    }
}
