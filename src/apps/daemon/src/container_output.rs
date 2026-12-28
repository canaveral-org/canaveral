//! Transient requests for output held by the container executor.
use canaveral_container::MemberOutput;
use canaveral_domain::{
    container_output::{LogPage, LogPosition, LOG_PAGE_BYTES},
    Collection, NodeActor, Object, PermanentKind, Version, MAX_SERVICE_CONTAINERS,
    MAX_SERVICE_REPLICAS,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::Duration,
};
use tokio::{
    sync::{oneshot, Notify, Semaphore},
    time::Instant,
};

pub const FRAME_BYTES: usize = 512 * 1024;
pub const POLL_WAIT: Duration = Duration::from_secs(3);
const PER_HOST: usize = 4;
const MAX_BUSY_HOSTS: usize = 512;
const READ_WAIT: Duration = Duration::from_secs(5);
/// A node that did not ask for work this long is off or cut off. Its longest
/// pause between two polls is shorter.
const SILENCE: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub object: Object,
    pub generation: Version,
    pub reservation_revision: Version,
    pub replica: u16,
}

impl Slot {
    pub fn valid(self) -> bool {
        matches!(
            self.object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Service,
                ..
            }
        ) && !self.object.id.is_nil()
            && self.generation != 0
            && self.reservation_revision != 0
            && self.replica < MAX_SERVICE_REPLICAS
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Read {
    pub slot: Slot,
    pub prefer_exit: bool,
    /// Ask for lines instead of tails. A node that polls with
    /// `OutputPollV1` does not know this field and is never sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<LogRead>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogRead {
    /// Continue here, or start at the oldest line that the node holds.
    pub from: Option<LogPosition>,
    pub bytes: u32,
}

impl Read {
    pub fn valid(&self) -> bool {
        self.slot.valid()
            && self
                .log
                .is_none_or(|log| (1..=LOG_PAGE_BYTES).contains(&log.bytes))
    }
}

#[derive(Serialize, Deserialize)]
pub struct ReplicaOutput {
    pub replica: u16,
    #[serde(flatten)]
    pub tail: Tail,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Tail {
    Running {
        members: Vec<MemberOutput>,
    },
    Exited {
        members: Vec<MemberOutput>,
    },
    /// The answer to a `LogRead`, never part of an API response.
    Log {
        page: LogPage,
    },
    TailGone,
    HostUnreachable,
    OutputBusy,
    /// The node must be updated before it can answer a `LogRead`.
    HostOutdated,
}

impl Tail {
    pub fn valid_host_reply(&self, read: &Read) -> bool {
        let members = match (self, read.log) {
            (Self::Running { members } | Self::Exited { members }, None) => members,
            (Self::Log { page }, Some(log)) => return page.within_limit(log.bytes),
            (Self::TailGone, _) => return true,
            _ => return false,
        };
        !members.is_empty()
            && members.len() <= MAX_SERVICE_CONTAINERS
            && members.iter().all(MemberOutput::within_limit)
            && members
                .windows(2)
                .all(|pair| pair[0].member < pair[1].member)
    }

    pub fn escape_controls(&mut self) {
        if let Self::Running { members } | Self::Exited { members } = self {
            for member in members {
                member.stdout.escape_controls();
                member.stderr.escape_controls();
            }
        }
    }
}

pub struct Job {
    pub reads: Vec<Read>,
    pub answer: oneshot::Sender<Result<Vec<Tail>, RelayFailure>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RelayFailure {
    Unreachable,
    Busy,
    /// The node runs a version that keeps no lines.
    Outdated,
}

#[derive(Default)]
struct Queue {
    pending: BTreeMap<NodeActor, VecDeque<Job>>,
    busy: BTreeMap<NodeActor, Instant>,
    seen: BTreeMap<NodeActor, Instant>,
    overload_until: Option<Instant>,
}

pub struct Relay {
    queue: Mutex<Queue>,
    wake: Notify,
    started: Instant,
    pub admission: Semaphore,
    pub polls: Semaphore,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            queue: Mutex::default(),
            wake: Notify::new(),
            started: Instant::now(),
            admission: Semaphore::new(4),
            polls: Semaphore::new(64),
        }
    }
}

struct Pending<'a> {
    relay: &'a Relay,
    node: NodeActor,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        // Remove a canceled request. A later API request may already have
        // replaced it after the host picked it up.
        let mut queue = self.relay.queue.lock().expect("output relay");
        if let Some(jobs) = queue.pending.get_mut(&self.node) {
            jobs.retain(|job| !job.answer.is_closed());
            if jobs.is_empty() {
                queue.pending.remove(&self.node);
            }
        }
    }
}

impl Relay {
    pub fn mark_busy(&self, node: NodeActor, duration: Duration) {
        let now = Instant::now();
        let mut queue = self.queue.lock().expect("output relay");
        queue.busy.retain(|_, deadline| *deadline > now);
        if queue.busy.len() < MAX_BUSY_HOSTS || queue.busy.contains_key(&node) {
            queue.busy.insert(node, now + duration);
        } else {
            queue.overload_until = Some(now + duration);
        }
        if let Some(jobs) = queue.pending.remove(&node) {
            for job in jobs {
                let _ = job.answer.send(Err(RelayFailure::Busy));
            }
        }
    }

    pub async fn read(&self, node: NodeActor, reads: Vec<Read>) -> Result<Vec<Tail>, RelayFailure> {
        if reads.is_empty() || reads.len() > usize::from(MAX_SERVICE_REPLICAS) {
            return Err(RelayFailure::Unreachable);
        }
        let _pending = Pending { relay: self, node };
        let (answer, receiver) = oneshot::channel();
        {
            let mut queue = self.queue.lock().expect("output relay");
            if queue
                .overload_until
                .is_some_and(|deadline| deadline > Instant::now())
                || queue
                    .busy
                    .get(&node)
                    .is_some_and(|deadline| *deadline > Instant::now())
            {
                return Err(RelayFailure::Busy);
            }
            // Answer at once instead of holding a reader until it times out.
            let seen = queue.seen.get(&node).copied().unwrap_or(self.started);
            if seen.elapsed() >= SILENCE {
                return Err(RelayFailure::Unreachable);
            }
            let jobs = queue.pending.entry(node).or_default();
            jobs.retain(|job| !job.answer.is_closed());
            if jobs.len() == PER_HOST {
                return Err(RelayFailure::Busy);
            }
            jobs.push_back(Job { reads, answer });
        }
        self.wake.notify_waiters();
        tokio::time::timeout(READ_WAIT, receiver)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(Err(RelayFailure::Unreachable))
    }

    /// The next read for `node`. One whose version keeps no lines (`logs`)
    /// answers a request for them here.
    pub async fn take(&self, node: NodeActor, logs: bool, wait: Duration) -> Option<Job> {
        {
            let mut queue = self.queue.lock().expect("output relay");
            queue.seen.retain(|_, seen| seen.elapsed() < SILENCE);
            queue.seen.insert(node, Instant::now());
        }
        tokio::time::timeout(wait, async {
            loop {
                // Capture notification before checking the queue.
                let wake = self.wake.notified();
                tokio::pin!(wake);
                wake.as_mut().enable();
                let job = {
                    let mut queue = self.queue.lock().expect("output relay");
                    queue.busy.remove(&node);
                    queue.pending.get_mut(&node).and_then(|jobs| {
                        jobs.retain(|job| !job.answer.is_closed());
                        while let Some(job) = jobs.pop_front() {
                            if logs || job.reads.iter().all(|read| read.log.is_none()) {
                                return Some(job);
                            }
                            let _ = job.answer.send(Err(RelayFailure::Outdated));
                        }
                        None
                    })
                };
                if let Some(job) = job.filter(|job| !job.answer.is_closed()) {
                    return job;
                }
                wake.await;
            }
        })
        .await
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::ProjectScope;
    use uuid::Uuid;

    #[tokio::test(start_paused = true)]
    async fn relay_binds_work_to_the_exact_host_incarnation() {
        let relay = Relay::default();
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let stale = NodeActor {
            incarnation: 1,
            ..node
        };
        let slot = fixture_slot();
        let reads = vec![Read {
            slot,
            prefer_exit: true,
            log: None,
        }];
        let (output, ()) = tokio::join!(relay.read(node, reads), async {
            assert!(relay.take(stale, true, POLL_WAIT).await.is_none());
            let job = relay.take(node, true, POLL_WAIT).await.unwrap();
            assert_eq!(job.reads[0].slot, slot);
            job.answer.send(Ok(vec![Tail::TailGone])).ok().unwrap();
        });
        assert!(matches!(output.unwrap().as_slice(), [Tail::TailGone]));
    }

    fn fixture_slot() -> Slot {
        Slot {
            object: Object {
                id: Uuid::from_u128(2),
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(3),
                        project_id: Uuid::from_u128(4),
                    },
                    resource_kind: PermanentKind::Service,
                },
            },
            generation: 1,
            reservation_revision: 1,
            replica: 0,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_node_on_the_previous_version_still_answers_tails_and_is_named_for_lines() {
        let relay = Relay::default();
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let read = |log| {
            vec![Read {
                slot: fixture_slot(),
                prefer_exit: false,
                log,
            }]
        };
        let lines = read(Some(LogRead {
            from: None,
            bytes: LOG_PAGE_BYTES,
        }));
        let (lines, tails, ()) = tokio::join!(
            relay.read(node, lines),
            relay.read(node, read(None)),
            async {
                let job = relay.take(node, false, POLL_WAIT).await.unwrap();
                // What it is sent is byte for byte the previous version's.
                let sent = serde_json::to_value(job.reads[0]).unwrap();
                assert_eq!(sent.as_object().unwrap().len(), 2);
                assert_eq!(sent["prefer_exit"], false);
                job.answer.send(Ok(vec![Tail::TailGone])).ok().unwrap();
            }
        );
        assert!(matches!(lines, Err(RelayFailure::Outdated)));
        assert!(matches!(tails.unwrap().as_slice(), [Tail::TailGone]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_node_is_unreachable_at_once() {
        let relay = Relay::default();
        let node = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let read = || {
            vec![Read {
                slot: fixture_slot(),
                prefer_exit: false,
                log: None,
            }]
        };
        let waited = |start: Instant| start.elapsed();
        assert!(relay.take(node, true, POLL_WAIT).await.is_none());
        tokio::time::advance(Duration::from_secs(5)).await;
        let start = Instant::now();
        assert_eq!(
            relay.read(node, read()).await.err(),
            Some(RelayFailure::Unreachable)
        );
        assert_eq!(waited(start), READ_WAIT);
        tokio::time::advance(SILENCE).await;
        let start = Instant::now();
        assert_eq!(
            relay.read(node, read()).await.err(),
            Some(RelayFailure::Unreachable)
        );
        assert_eq!(waited(start), Duration::ZERO);
        // It polls again, so a read waits for it again.
        assert!(relay.take(node, true, POLL_WAIT).await.is_none());
        let start = Instant::now();
        assert!(relay.read(node, read()).await.is_err());
        assert_eq!(waited(start), READ_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_host_reads_wait_fifo_and_report_busy_at_the_bound() {
        use futures_util::poll;
        let relay = Relay::default();
        let host = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 2,
        };
        let request = |replica| {
            vec![Read {
                slot: Slot {
                    replica,
                    ..fixture_slot()
                },
                prefer_exit: true,
                log: None,
            }]
        };
        let mut reads: Vec<_> = (0..PER_HOST as u16)
            .map(|replica| Box::pin(relay.read(host, request(replica))))
            .collect();
        for read in &mut reads {
            assert!(poll!(read.as_mut()).is_pending());
        }
        assert!(matches!(
            relay.read(host, request(5)).await,
            Err(RelayFailure::Busy)
        ));
        for (index, read) in reads.into_iter().enumerate() {
            let job = relay.take(host, true, POLL_WAIT).await.unwrap();
            assert_eq!(job.reads[0].slot.replica, index as u16);
            job.answer.send(Ok(vec![Tail::TailGone])).ok().unwrap();
            assert!(matches!(read.await.unwrap().as_slice(), [Tail::TailGone]));
        }
        let mut pending = Box::pin(relay.read(host, request(0)));
        assert!(poll!(pending.as_mut()).is_pending());
        relay.mark_busy(host, Duration::from_secs(5));
        assert!(matches!(pending.await, Err(RelayFailure::Busy)));
        assert!(matches!(
            relay.read(host, request(0)).await,
            Err(RelayFailure::Busy)
        ));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(matches!(
            relay.read(host, request(0)).await,
            Err(RelayFailure::Unreachable)
        ));
    }
}
