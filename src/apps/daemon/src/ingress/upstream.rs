//! A hostname's way to its ready replicas. The HTTPS worker receives one
//! with every admitted socket and has no other means to dial.

use super::*;
use std::{
    sync::atomic::AtomicUsize,
    task::{ready, Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Replicas tried for one request before it is refused.
const DIAL_ATTEMPTS: usize = 3;

#[derive(Clone)]
pub struct Upstream {
    pub(super) listener: IngressRetirement,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) connector: Arc<dyn Connector>,
    pub(super) policy: watch::Receiver<Option<Arc<Policy>>>,
    /// Shared by every connection of the hostname, so requests rotate.
    pub(super) next: Arc<AtomicUsize>,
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
        let policy = self.policy.borrow().clone();
        let publication = policy
            .as_ref()
            .and_then(|policy| policy.publications.get(&self.listener.route))
            .filter(|publication| publication.generation == self.listener.generation);
        let (Some(policy), Some(publication)) = (&policy, publication) else {
            return Err(DialError::NoReadyReplica);
        };
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let count = publication.backends.len();
        let ready: Vec<_> = (0..count)
            .map(|offset| StreamKey {
                route: publication.route,
                generation: publication.generation,
                backend: publication.backends[(start % count + offset) % count],
            })
            .filter(|key| {
                let clock = self.clock.as_ref();
                policy.permits(clock, *key)
                    && policy.gate_live(clock, key.route, key.backend.permit, true)
            })
            .take(DIAL_ATTEMPTS)
            .collect();
        if ready.is_empty() {
            return Err(DialError::NoReadyReplica);
        }
        for key in ready {
            if let Ok(stream) = dial(self.connector.as_ref(), publication, key.backend).await {
                let lease = Lease {
                    key,
                    clock: Arc::clone(&self.clock),
                    policy: self.policy.clone(),
                };
                return Ok((stream, lease));
            }
        }
        Err(DialError::Unreachable)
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
