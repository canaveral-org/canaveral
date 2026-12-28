use crate::resolver::failure;
use crate::ProjectId;
use std::collections::BTreeMap;
use std::io;
use std::sync::mpsc::{sync_channel, Receiver, TryRecvError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Queries that wait for a public resolver, for the host and for one client.
/// A client that floods its own share leaves the others theirs.
const MAX_PENDING: usize = 64;
const CLIENT_PENDING: usize = 16;
/// Exchanges that run at the same time, for the host and for one project, over
/// UDP and TCP together. One project never takes the public names away from
/// the others.
const MAX_RUNNING: usize = 96;
const PROJECT_RUNNING: usize = 32;
static RUNNING: Mutex<BTreeMap<ProjectId, usize>> = Mutex::new(BTreeMap::new());
/// Longer than [`crate::upstream`] takes for all resolvers together.
pub(crate) const FORWARD_WINDOW: Duration = Duration::from_millis(2500);

/// One of the exchanges that run, until its thread ends.
struct Running(ProjectId);

impl Running {
    fn count() -> MutexGuard<'static, BTreeMap<ProjectId, usize>> {
        RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(project: ProjectId) -> io::Result<Self> {
        let mut running = Self::count();
        let own = running.get(&project).copied().unwrap_or(0);
        if own >= PROJECT_RUNNING || running.values().sum::<usize>() >= MAX_RUNNING {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        running.insert(project, own + 1);
        Ok(Self(project))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut running = Self::count();
        match running.get_mut(&self.0) {
            Some(own) if *own > 1 => *own -= 1,
            _ => drop(running.remove(&self.0)),
        }
    }
}

/// The outcome of one exchange with the public resolvers, once it is there.
pub(crate) struct Pending(Receiver<Option<Vec<u8>>>);

impl Pending {
    /// Run `exchange` on a thread of its own: it may block, and it may enter
    /// another network namespace. It counts for `project` until it ends.
    pub(crate) fn start(
        project: ProjectId,
        exchange: impl FnOnce() -> Option<Vec<u8>> + Send + 'static,
    ) -> io::Result<Self> {
        let running = Running::start(project)?;
        let (done, answer) = sync_channel(1);
        std::thread::Builder::new()
            .name("project-dns-forward".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let _running = running;
                let _ = done.send(exchange());
            })?;
        Ok(Self(answer))
    }

    /// The reply to `query`, or `None` while the exchange still runs. An
    /// exchange without an answer is SERVFAIL, so the client need not wait
    /// for its own timeout.
    pub(crate) fn poll(&self, query: &[u8]) -> Option<Vec<u8>> {
        match self.0.try_recv() {
            Ok(Some(reply)) => Some(reply),
            Ok(None) | Err(TryRecvError::Disconnected) => Some(failure(query)),
            Err(TryRecvError::Empty) => None,
        }
    }
}

pub(crate) struct Forwarder<T> {
    pending: Vec<Request<T>>,
}

struct Request<T> {
    client: T,
    query: Vec<u8>,
    answer: Pending,
    end: Instant,
}

impl<T> Default for Forwarder<T> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
        }
    }
}

impl<T> Forwarder<T> {
    /// Whether the query was accepted. `same` tells the client's own.
    pub(crate) fn enqueue(
        &mut self,
        query: &[u8],
        client: T,
        same: impl Fn(&T) -> bool,
        now: Instant,
        start: impl FnOnce() -> io::Result<Pending>,
    ) -> bool {
        let own = self.pending.iter().filter(|request| same(&request.client));
        if self.pending.len() >= MAX_PENDING || own.count() >= CLIENT_PENDING {
            return false;
        }
        let Ok(answer) = start() else {
            return false;
        };
        self.pending.push(Request {
            client,
            query: query.to_vec(),
            answer,
            end: now + FORWARD_WINDOW,
        });
        true
    }

    pub(crate) fn poll(&mut self, now: Instant) -> Vec<(T, Vec<u8>)> {
        let mut replies = Vec::new();
        let mut index = 0;
        while index < self.pending.len() {
            let request = &self.pending[index];
            let reply = request
                .answer
                .poll(&request.query)
                .or_else(|| (now >= request.end).then(|| failure(&request.query)));
            match reply {
                Some(reply) => replies.push((self.pending.swap_remove(index).client, reply)),
                None => index += 1,
            }
        }
        replies
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::SyncSender;

    const REQUEST: [u8; 19] = [
        0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 0, 0, 1, 0, 1,
    ];

    /// Held by the tests that start exchanges: they share the host's number.
    static EXCHANGES: Mutex<()> = Mutex::new(());

    fn project(id: u128) -> ProjectId {
        uuid::Uuid::from_u128(id).try_into().unwrap()
    }

    fn pending() -> (SyncSender<Option<Vec<u8>>>, Pending) {
        let (done, answer) = sync_channel(1);
        (done, Pending(answer))
    }

    #[test]
    fn slow_upstream_does_not_block_replies_for_other_clients() {
        let now = Instant::now();
        let mut forwarder = Forwarder::default();
        let mut open = Vec::new();
        for query in 0..MAX_PENDING {
            let client = query / CLIENT_PENDING;
            let (done, answer) = pending();
            open.push(done);
            assert!(forwarder.enqueue(&REQUEST, client, |own| *own == client, now, || Ok(answer)));
        }
        assert!(!forwarder.enqueue(&REQUEST, 99, |own| *own == 99, now, || unreachable!()));
        assert!(forwarder.poll(now).is_empty());
        open[CLIENT_PENDING].send(Some(b"reply".to_vec())).unwrap();
        assert_eq!(forwarder.poll(now), [(1, b"reply".to_vec())]);
        // The first client still has its whole share waiting.
        assert!(!forwarder.enqueue(&REQUEST, 0, |own| *own == 0, now, || unreachable!()));
        let (_done, answer) = pending();
        assert!(forwarder.enqueue(&REQUEST, 1, |own| *own == 1, now, || Ok(answer)));
        assert_eq!(
            forwarder.poll(now + FORWARD_WINDOW).len(),
            MAX_PENDING,
            "every query is answered in the end"
        );
        assert!(forwarder.pending.is_empty());
    }

    #[test]
    fn a_query_without_an_answer_fails_at_once() {
        let _alone = EXCHANGES.lock();
        let now = Instant::now();
        let mut forwarder = Forwarder::default();
        let failed = Pending::start(project(1), || None).unwrap();
        assert!(forwarder.enqueue(&REQUEST, 1, |_| false, now, || Ok(failed)));
        let deadline = Instant::now() + Duration::from_secs(5);
        let replies = loop {
            let replies = forwarder.poll(now);
            if !replies.is_empty() || Instant::now() > deadline {
                break replies;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        let [(1, reply)] = replies.as_slice() else {
            panic!("no reply");
        };
        assert_eq!((reply[3] & 15, &reply[..2]), (2, &REQUEST[..2]));
        assert_eq!(reply[12..], REQUEST[12..]);
    }

    #[test]
    fn one_project_leaves_the_others_their_exchanges() {
        let _alone = EXCHANGES.lock();
        let fill =
            |id| -> Vec<_> { std::iter::from_fn(|| Running::start(project(id)).ok()).collect() };
        // Silent resolvers hold every exchange of the first project.
        let first = fill(11);
        assert_eq!(first.len(), PROJECT_RUNNING);
        assert!(Pending::start(project(11), || unreachable!()).is_err());
        assert!(Pending::start(project(12), || None).is_ok());
        // More than the host runs at once are not started for anyone.
        let others: Vec<_> = (13..17).map(fill).collect();
        assert!(Pending::start(project(17), || unreachable!()).is_err());
        drop((first, others));
        assert!(Pending::start(project(11), || None).is_ok());
    }
}
