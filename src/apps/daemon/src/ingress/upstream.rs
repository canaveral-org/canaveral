//! A hostname's way to its ready replicas. The HTTPS worker receives one
//! with every admitted socket and has no other means to dial.

use super::*;
use canaveral_domain::Version;
use std::{
    sync::{atomic::AtomicUsize, Mutex},
    task::{ready, Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Replicas tried for one request before it is refused.
const DIAL_ATTEMPTS: usize = 3;
/// How long a replica may take to accept while a better one, or one as good, is
/// left to try. A machine that lost its power answers nothing at all.
const NEXT_DIAL: Duration = Duration::from_millis(500);
/// A replica that did not accept comes last for this long. By then its host
/// has reported it again, or control no longer names it.
const PASSED_OVER: Duration = Duration::from_secs(10);
/// A refresh that is a moment late leaves the replicas without an admission
/// window. A request waits this long for the next one.
const LATE_REFRESH: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 3 });

#[derive(Clone)]
pub struct Upstream {
    pub(super) listener: IngressRetirement,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) connector: Arc<dyn Connector>,
    pub(super) policy: watch::Receiver<Option<Arc<Policy>>>,
    pub(super) rotation: Arc<Rotation>,
}

/// Which replica comes next. Every connection of the hostname shares it, so
/// requests rotate and only the first ones wait for a replica that is gone.
#[derive(Default)]
pub(super) struct Rotation {
    next: AtomicUsize,
    /// When a replica did not accept, by its permit.
    missed: Mutex<BTreeMap<Version, u64>>,
}

impl Rotation {
    fn missed(&self) -> std::sync::MutexGuard<'_, BTreeMap<Version, u64>> {
        self.missed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Put the replicas that did not accept lately last. Returns how many come
    /// before them.
    fn sort(&self, now: u64, replicas: &mut [StreamKey]) -> usize {
        let mut missed = self.missed();
        missed.retain(|_, at| now.saturating_sub(*at) < nanos(PASSED_OVER));
        replicas.sort_by_key(|key| missed.contains_key(&key.backend.permit));
        replicas.partition_point(|key| !missed.contains_key(&key.backend.permit))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DialError {
    NoReadyReplica,
    Unreachable,
}

/// The authority to keep using one replica. It ends with the replica's
/// readiness, its permit, the hostname's claim or this node's grant.
#[derive(Clone)]
pub struct Lease {
    key: StreamKey,
    clock: Arc<dyn Clock>,
    policy: watch::Receiver<Option<Arc<Policy>>>,
}

impl Lease {
    fn open(&self) -> bool {
        self.policy
            .borrow()
            .as_ref()
            .is_some_and(|policy| policy.permits(self.clock.as_ref(), self.key))
    }

    /// Resolve once the replica may no longer be used.
    pub async fn ended(&mut self) {
        let mut tick = tokio::time::interval(WATCH_INTERVAL);
        while self.open() {
            tokio::select! {
                _ = tick.tick() => {}
                changed = self.policy.changed() => if changed.is_err() { return },
            }
        }
    }
}

impl Upstream {
    /// Dial the next ready replica from the hostname's own source address.
    pub async fn connect(&self) -> Result<(TcpStream, Lease), DialError> {
        let start = self.rotation.next.fetch_add(1, Ordering::Relaxed);
        let until = tokio::time::Instant::now() + LATE_REFRESH;
        let mut updates = self.policy.clone();
        let (policy, ready, good) = loop {
            let policy = updates.borrow_and_update().clone();
            let (policy, (ready, good)) = policy
                .and_then(|policy| self.ready(&policy, start).map(|ready| (policy, ready)))
                .ok_or(DialError::NoReadyReplica)?;
            if !ready.is_empty() {
                break (policy, ready, good);
            }
            match tokio::time::timeout_at(until, updates.changed()).await {
                Ok(Ok(())) => {}
                _ => return Err(DialError::NoReadyReplica),
            }
        };
        let publication = &policy.publications[&self.listener.route];
        let last = ready.len() - 1;
        for (at, key) in ready.into_iter().enumerate() {
            // A slow replica is not given up for one that was silent just now.
            let limit = if at == last || at + 1 == good {
                CONNECT_TIMEOUT
            } else {
                NEXT_DIAL
            };
            let dialled = dial(self.connector.as_ref(), publication, key.backend);
            if let Ok(Ok(stream)) = tokio::time::timeout(limit, dialled).await {
                self.rotation.missed().remove(&key.backend.permit);
                let lease = Lease {
                    key,
                    clock: Arc::clone(&self.clock),
                    policy: self.policy.clone(),
                };
                return Ok((stream, lease));
            }
            if let Some((_, now)) = self.clock.sample() {
                self.rotation.missed().insert(key.backend.permit, now);
            }
        }
        Err(DialError::Unreachable)
    }

    /// The replicas that admit a connection now, beginning at `start`. `None`
    /// means that the controller names no replica at all. The number says how many
    /// come before the ones that did not accept lately.
    fn ready(&self, policy: &Policy, start: usize) -> Option<(Vec<StreamKey>, usize)> {
        let publication = policy
            .publications
            .get(&self.listener.route)
            .filter(|publication| publication.generation == self.listener.generation)
            .filter(|publication| !publication.backends.is_empty())?;
        let count = publication.backends.len();
        let clock = self.clock.as_ref();
        let mut ready: Vec<_> = (0..count)
            .map(|offset| StreamKey {
                route: publication.route,
                generation: publication.generation,
                backend: publication.backends[(start % count + offset) % count],
            })
            .filter(|key| {
                policy.permits(clock, *key)
                    && policy.gate_live(clock, key.route, key.backend.permit, true)
            })
            .collect();
        let mut good = ready.len();
        if let Some((_, now)) = clock.sample() {
            good = self.rotation.sort(now, &mut ready);
        }
        ready.truncate(DIAL_ATTEMPTS);
        Some((ready, good))
    }

    pub fn activity(&self) -> Activity {
        let now = self.clock.sample().map_or(0, |(_, now)| now);
        Activity {
            clock: Arc::clone(&self.clock),
            policy: self.policy.clone(),
            last: Arc::new(AtomicU64::new(now)),
        }
    }
}

/// Connect to one exact replica and verify both ends of the connection.
pub(super) async fn dial(
    connector: &dyn Connector,
    publication: &IngressPublication,
    backend: IngressBackend,
) -> io::Result<TcpStream> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(publication, backend))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    if stream.peer_addr()? != SocketAddr::new(backend.address.into(), backend.port)
        || stream.local_addr()?.ip() != std::net::IpAddr::V4(publication.source)
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(stream)
}

/// When one client connection last moved a byte, in either direction and on
/// either side.
#[derive(Clone)]
pub struct Activity {
    clock: Arc<dyn Clock>,
    policy: watch::Receiver<Option<Arc<Policy>>>,
    last: Arc<AtomicU64>,
}

impl Activity {
    /// Resolve once nothing has moved for the idle limit and `grace`.
    pub async fn idle(&self, grace: Duration) {
        let mut tick = tokio::time::interval(WATCH_INTERVAL);
        loop {
            tick.tick().await;
            let limit = self
                .policy
                .borrow()
                .as_ref()
                .map_or(0, |policy| policy.idle_timeout.saturating_add(nanos(grace)));
            let Some((_, now)) = self.clock.sample() else {
                return;
            };
            if now.saturating_sub(self.last.load(Ordering::Relaxed)) >= limit {
                return;
            }
        }
    }

    pub fn track<T>(&self, stream: T) -> Tracked<T> {
        Tracked {
            stream,
            activity: self.clone(),
        }
    }

    fn moved(&self) {
        if let Some((_, now)) = self.clock.sample() {
            self.last.fetch_max(now, Ordering::Relaxed);
        }
    }
}

/// A socket that records when bytes move.
pub struct Tracked<T> {
    stream: T,
    activity: Activity,
}

impl<T: AsyncRead + Unpin> AsyncRead for Tracked<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
        if buf.filled().len() != before {
            self.activity.moved();
        }
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Tracked<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(Pin::new(&mut self.stream).poll_write(cx, bytes))?;
        if written != 0 {
            self.activity.moved();
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
