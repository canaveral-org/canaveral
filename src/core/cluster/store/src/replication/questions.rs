//! One question to another control node, and its answer.
//!
//! The channel is authenticated like the one for replication, but shares
//! nothing else with it. This module carries bytes and says who is on the
//! other side. What they mean is up to the daemon.

use super::{Channel, PeerRole, RPC_TIMEOUT, Replication, Task, deadline, refused, unavailable};
use crate::SqliteStore;
use std::{io, sync::Weak, time::Duration};
use uuid::Uuid;

/// Far more than a key and its envelope need.
const MAX_BYTES: usize = 4096;
/// The other side may ask a majority and flush a file before it answers.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// Of the workers that accept channels, how many may answer at a time.
pub(super) const ANSWERING: usize = 4;

/// Answers the questions of other control nodes. An error closes the channel
/// without a word about its cause.
pub trait AnswerPeers: Send + Sync {
    fn answer<'a>(
        &'a self,
        peer: super::PeerIdentity,
        question: Vec<u8>,
    ) -> Task<'a, io::Result<Vec<u8>>>;
}

fn bounded(message: Vec<u8>) -> io::Result<Vec<u8>> {
    if message.is_empty() || message.len() > MAX_BYTES {
        return Err(super::invalid());
    }
    Ok(message)
}

impl Replication {
    /// The peer of `channel` is a voter or a learner of this configuration.
    /// Whether a majority still thinks so is for the answer to find out.
    pub(super) async fn answer(&self, mut channel: Channel) -> io::Result<()> {
        // Dropped last, so whoever has every turn knows that nothing is held.
        let _turn = self.answering.try_acquire().map_err(|_| unavailable())?;
        let mut silent = self.silent.subscribe();
        let answers = self
            .answers
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(unavailable)?;
        let answer = deadline(self.clock(), ANSWER_TIMEOUT, async {
            self.authorize_role(channel.peer, PeerRole::Member).await?;
            let question = bounded(channel.receive.receive().await?)?;
            let answer = bounded(answers.answer(channel.peer, question).await?)?;
            channel.send.send(answer).await
        });
        tokio::select! {
            biased;
            _ = silent.wait_for(|silent| *silent) => Err(unavailable()),
            result = answer => result,
        }
    }

    async fn ask(&self, node: Uuid, question: Vec<u8>) -> io::Result<Vec<u8>> {
        let question = bounded(question)?;
        let (committed, _) = self.memberships(true).await.map_err(|_| unavailable())?;
        let peer = committed
            .get_node(&node)
            .filter(|_| node != self.local.node_id)
            .ok_or_else(refused)?
            .peer(self.local);
        let peer = self.routed_peer(&peer);
        let mut channel = deadline(
            self.clock(),
            RPC_TIMEOUT,
            self.options.transport.open_question(&peer),
        )
        .await?;
        if channel.peer != peer.identity {
            return Err(refused());
        }
        deadline(self.clock(), ANSWER_TIMEOUT, async {
            channel.send.send(question).await?;
            bounded(channel.receive.receive().await?)
        })
        .await
    }
}

impl SqliteStore {
    /// Answer other control nodes from now on, for as long as `answers` lives.
    /// Only the first call has an effect.
    pub fn answer_peers(&self, answers: Weak<dyn AnswerPeers>) {
        if let Some(lane) = &self.replication {
            let _ = lane.answers.set(answers);
        }
    }

    /// Answer no more, and drop the answers that are under way. After this
    /// nothing here holds what `answer_peers` got.
    pub async fn stop_answering(&self) {
        if let Some(lane) = &self.replication {
            lane.silent.send_replace(true);
            let turns = u32::try_from(ANSWERING).unwrap_or(u32::MAX);
            let _all = lane.answering.acquire_many(turns).await;
            lane.answering.close();
        }
    }

    /// Ask one other member of the committed membership. A control node of an
    /// earlier version, or one that does not want to say, gives an error.
    pub async fn ask_peer(&self, node: Uuid, question: Vec<u8>) -> io::Result<Vec<u8>> {
        let lane = self.replication.as_ref().ok_or_else(unavailable)?;
        lane.ask(node, question).await
    }
}
