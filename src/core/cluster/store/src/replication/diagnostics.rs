use super::{Configuration, LogPosition, PeerProgress, PromotionBlocker, Replication};
use crate::raft::{LogId, Node};
use openraft::async_runtime::WatchReceiver;
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A node that usually takes this long for a write gets no vote. A leader waits
/// 200 ms for an answer (`RPC_DEADLINE_MS`) and then sends the write again. A
/// write takes a node two to three flushes. On slowed disks that was 134 ms at
/// 64 ms a flush. At 83 ms it was 197 ms, so one in ten answers was about to
/// come too late.
pub const WRITE_TIME_LIMIT: Duration = Duration::from_millis(150);
/// From here on a node is slow: once its vote is needed, a change takes twice
/// as long as with a fast disk. In the same trial that was at 26 ms a flush.
pub const WRITE_TIME_SLOW: Duration = Duration::from_millis(50);

/// How long a peer took for each of its latest writes, and when.
#[derive(Default)]
pub(super) struct WriteTimes(VecDeque<(Instant, Duration)>);

impl WriteTimes {
    /// The clock alone writes once a second, so this is half a minute.
    const KEPT: usize = 32;
    /// Fewer say too little.
    const ENOUGH: usize = 10;
    /// Older ones are from an earlier time as leader.
    const FRESH: Duration = Duration::from_secs(120);

    pub(super) fn push(&mut self, at: Instant, took: Duration) {
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back((at, took));
    }

    /// Nine of ten recent writes took no longer than this.
    fn usual(&self, now: Instant) -> Option<Duration> {
        let mut recent: Vec<_> = self
            .0
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= Self::FRESH)
            .map(|(_, took)| *took)
            .collect();
        recent.sort_unstable();
        (recent.len() >= Self::ENOUGH).then(|| recent[(recent.len() * 9).div_ceil(10) - 1])
    }
}

// Metrics are for operator diagnostics. Admission and promotion perform
// their own live Raft and authenticated applied-position checks.
pub(super) fn applied_position(node: &Node) -> Option<LogId> {
    let metrics = node.metrics();
    let state = metrics.borrow_watched();
    state.last_applied
}

impl Replication {
    pub(crate) fn peer_progress(
        &self,
        configuration: &Configuration,
        changing: bool,
    ) -> BTreeMap<Uuid, PeerProgress> {
        let Ok(node) = self.node() else {
            return BTreeMap::new();
        };
        let metrics = node.metrics();
        let metrics = metrics.borrow_watched();
        let seen = self.contacts.lock().unwrap();
        let now = self.clock().now();
        configuration
            .peers
            .iter()
            .map(|(id, peer)| {
                let contact = seen
                    .get(id)
                    .filter(|contact| contact.identity == peer.identity);
                let local = *id == self.local.node_id;
                let matched = if local {
                    None
                } else {
                    metrics
                        .replication
                        .as_ref()
                        .and_then(|replication| replication.get(id))
                        .and_then(|matched| matched.as_ref())
                        .map(LogPosition::from_log_id)
                };
                let applied = if local {
                    metrics.last_applied.as_ref().map(LogPosition::from_log_id)
                } else {
                    contact.and_then(|contact| contact.applied)
                };
                let leads = metrics.current_leader == Some(self.local.node_id);
                let write_time = contact
                    .filter(|_| leads && !local)
                    .and_then(|contact| contact.writes.usual(now));
                let promotion_blocker = configuration.learners.get(id).and_then(|_| {
                    if changing || configuration.voter_sets.len() != 1 {
                        Some(PromotionBlocker::ConfigurationChanging)
                    } else if let (Some(applied), Some(tail), Some(revision)) =
                        (applied, metrics.last_log_index, configuration.revision)
                    {
                        if !local && !leads {
                            Some(PromotionBlocker::UnknownProgress)
                        } else if applied.index < revision.index {
                            Some(PromotionBlocker::EnrollmentNotApplied)
                        } else if applied.index.saturating_add(64) < tail {
                            Some(PromotionBlocker::BehindLeader)
                        } else if write_time.is_some_and(|time| time >= WRITE_TIME_LIMIT) {
                            Some(PromotionBlocker::SlowWrites)
                        } else {
                            None
                        }
                    } else {
                        Some(PromotionBlocker::UnknownProgress)
                    }
                });
                (
                    *id,
                    PeerProgress {
                        matched,
                        applied,
                        last_contact_age: contact
                            .map(|contact| now.saturating_duration_since(contact.at)),
                        write_time,
                        promotion_blocker,
                    },
                )
            })
            .collect()
    }
}
