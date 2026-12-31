use super::*;
use canaveral_domain::{HostnameHttpGrant, Version, canonical_hostname, projected_hostname};
use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{CONNECTION, CONTENT_TYPE, HOST, LOCATION},
    http::uri::Authority,
    rt::{Read, ReadBufCursor, Write},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    convert::Infallible,
    net::IpAddr,
    pin::pin,
    sync::atomic::AtomicBool,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[cfg(test)]
mod tests;

const PORT: u16 = 80;
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 32;
const MAX_REQUEST_LINE_BYTES: usize = 2 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CONNECTIONS: usize = 64;
pub(super) const ACCEPT_QUEUE: usize = 16;
/// Visitors held next to the queue when an address is withdrawn.
pub(super) const MAX_WAITING: usize = 2 * ACCEPT_QUEUE;
const BIND_RETRY: Duration = Duration::from_secs(1);
const CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";

pub(super) type Binder = Box<dyn Fn(IpAddr) -> io::Result<std::net::TcpListener> + Send>;

pub(super) fn bind(ip: IpAddr) -> io::Result<std::net::TcpListener> {
    bind_public(SocketAddr::new(ip, PORT))
}

#[derive(Clone)]
pub(super) struct Table {
    boot: Uuid,
    sent: u64,
    fresh_until: u64,
    lease_until: u64,
    names: BTreeMap<String, HostnameHttpGrant>,
    addresses: BTreeSet<IpAddr>,
    challenges: Option<ChallengeResponder>,
}

impl Table {
    pub(super) fn new(
        node: NodeActor,
        clock: &dyn Clock,
        horizon: Horizon,
        projection: &IngressProjection,
    ) -> io::Result<Self> {
        let lifetime = projection
            .grant_deadline
            .checked_sub(projection.clock)
            .and_then(|seconds| seconds.checked_sub(INGRESS_ACTIVATION_MARGIN_SECONDS))
            .ok_or_else(invalid)?;
        let lease_until = horizon
            .sent_nanos
            .checked_add(nanos(committed_seconds(lifetime)))
            .ok_or_else(invalid)?
            .min(horizon.lease_deadline_nanos);
        let fresh_until = horizon
            .sent_nanos
            .checked_add(nanos(MAX_SNAPSHOT_AGE))
            .ok_or_else(invalid)?
            .min(lease_until);
        // Every projected row, and the ones this node serves. A row committed
        // before its name was reserved, such as one under `cvl`, is accepted
        // and kept inert so that the other names keep their grants.
        let mut projected = BTreeMap::new();
        let mut names = BTreeMap::new();
        for grant in &projection.hostname_http {
            let Some(served) = projected_hostname(&grant.hostname) else {
                return Err(invalid());
            };
            if project(grant.listener.route).is_none()
                || grant.listener.generation == 0
                || projection.withdrawals.contains(&grant.listener)
                || grant.addresses.is_empty()
                || grant.addresses.len() > MAX_INGRESS_BINDS
                || projected
                    .insert(grant.hostname.clone(), grant.clone())
                    .is_some()
            {
                return Err(invalid());
            }
            if served {
                names.insert(grant.hostname.clone(), grant.clone());
            }
        }
        let challenges = projection
            .hostname_challenges
            .iter()
            .all(|challenge| {
                projected.get(&challenge.hostname).is_some_and(|grant| {
                    grant.listener == challenge.listener
                        && challenge
                            .addresses
                            .iter()
                            .all(|ip| grant.addresses.contains(ip))
                })
            })
            .then(|| ChallengeResponder::from_projection(node, clock, horizon, projection))
            .flatten();
        let addresses = listener_addresses(&names);
        Ok(Self {
            boot: horizon.boot,
            sent: horizon.sent_nanos,
            fresh_until,
            lease_until,
            names,
            addresses,
            challenges,
        })
    }

    fn before(&self, clock: &dyn Clock, until: u64) -> bool {
        clock
            .sample()
            .is_some_and(|(boot, now)| boot == self.boot && now >= self.sent && now < until)
    }

    /// Whether the port stays open.
    fn live(&self, clock: &dyn Clock) -> bool {
        self.before(clock, self.lease_until)
    }

    /// Whether a request may be answered from this table.
    fn fresh(&self, clock: &dyn Clock) -> bool {
        self.before(clock, self.fresh_until)
    }

    fn serves(&self, address: IpAddr) -> bool {
        self.addresses.contains(&address)
    }

    fn answer<B>(
        &self,
        clock: &dyn Clock,
        address: IpAddr,
        request: &Request<B>,
    ) -> Response<Full<Bytes>> {
        let target = request.uri();
        let Some(path) = target.path_and_query().map(|value| value.as_str()) else {
            return refused();
        };
        // Account for the method, two spaces, HTTP version and CRLF.
        if !self.fresh(clock)
            || target.scheme().is_some()
            || target.authority().is_some()
            || !path.starts_with('/')
            || path.as_bytes().iter().enumerate().any(|(index, byte)| {
                *byte == b'%'
                    && path
                        .as_bytes()
                        .get(index + 1..index + 3)
                        .is_none_or(|escape| !escape.iter().all(u8::is_ascii_hexdigit))
            })
            || request.method().as_str().len() + path.len() + 12 > MAX_REQUEST_LINE_BYTES
            || (path.starts_with(CHALLENGE_PATH) && request.method() != Method::GET)
        {
            return refused();
        }
        let mut hosts = request.headers().get_all(HOST).iter();
        let Some(host) = hosts
            .next()
            .and_then(|host| host.to_str().ok())
            .and_then(|host| host.parse::<Authority>().ok())
        else {
            return refused();
        };
        if hosts.next().is_some()
            || host.as_str().contains('@')
            || host
                .as_str()
                .split_once(':')
                .is_some_and(|(_, port)| port != "80")
        {
            return refused();
        }
        let Ok(name) = canonical_hostname(host.host()) else {
            return refused();
        };
        if !self
            .names
            .get(&name)
            .is_some_and(|grant| grant.addresses.contains(&address))
        {
            return refused();
        }
        if let Some(token) = self
            .challenges
            .as_ref()
            .and_then(|responder| responder.answer(clock, address, request.method(), &host, path))
        {
            return Response::builder()
                .status(StatusCode::OK)
                .header(CONNECTION, "close")
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(Full::new(Bytes::copy_from_slice(token.as_bytes())))
                .expect("fixed response headers");
        }
        if !self.names.get(&name).is_some_and(|grant| grant.redirect) {
            return refused();
        }
        Response::builder()
            .status(StatusCode::PERMANENT_REDIRECT)
            .header(CONNECTION, "close")
            .header(LOCATION, format!("https://{name}{path}"))
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| refused())
    }
}

fn listener_addresses(names: &BTreeMap<String, HostnameHttpGrant>) -> BTreeSet<IpAddr> {
    names
        .values()
        .flat_map(|grant| grant.addresses.iter().copied())
        .collect()
}

fn refused() -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(CONNECTION, "close")
        .body(Full::new(Bytes::new()))
        .expect("fixed response")
}

pub(super) struct Listeners {
    clock: Arc<dyn Clock>,
    bind: Binder,
    table: watch::Sender<Option<Arc<Table>>>,
    listeners: BTreeMap<IpAddr, JoinHandle<()>>,
    retry: BTreeMap<IpAddr, u64>,
    flows: Vec<JoinHandle<()>>,
    accepted: mpsc::Sender<(IpAddr, TcpStream)>,
    receiver: mpsc::Receiver<(IpAddr, TcpStream)>,
    /// Visitors taken from the queue who cannot be answered yet.
    waiting: VecDeque<(IpAddr, TcpStream)>,
}

impl Listeners {
    pub(super) fn new(clock: Arc<dyn Clock>, bind: Binder) -> Self {
        let (accepted, receiver) = mpsc::channel(ACCEPT_QUEUE);
        let (table, _) = watch::channel(None);
        Self {
            clock,
            bind,
            table,
            listeners: BTreeMap::new(),
            retry: BTreeMap::new(),
            flows: Vec::new(),
            accepted,
            receiver,
            waiting: VecDeque::new(),
        }
    }

    /// The next visitor. Nobody is answered from a table that is too old, so
    /// a visitor waits for the next one while the lease keeps the port open.
    pub(super) async fn next(&mut self) -> (IpAddr, TcpStream) {
        loop {
            if self.late() {
                return std::future::pending().await;
            }
            if let Some(visitor) = self.waiting.pop_front() {
                return visitor;
            }
            // The table can become too old while this waits, so look again.
            match self.receiver.recv().await {
                Some(visitor) => self.waiting.push_back(visitor),
                None => return std::future::pending().await,
            }
        }
    }

    fn late(&self) -> bool {
        self.table
            .borrow()
            .as_ref()
            .is_some_and(|table| !table.fresh(self.clock.as_ref()))
    }

    pub(super) fn acknowledgement(&self) -> Option<Version> {
        let snapshot = self.table.borrow();
        let table = snapshot.as_ref()?;
        let responder = table.challenges.as_ref()?;
        if table.fresh(self.clock.as_ref())
            && responder.all_addresses(|ip| {
                self.listeners
                    .get(ip)
                    .is_some_and(|task| !task.is_finished())
            })
        {
            responder.acknowledgement(self.clock.as_ref())
        } else {
            None
        }
    }

    pub(super) async fn restrict(&mut self, next: &Table) {
        let current = self.table.borrow().clone();
        let Some(current) = current else {
            return;
        };
        let mut retained = (*current).clone();
        retained
            .names
            .retain(|name, grant| next.names.get(name) == Some(grant));
        if retained.challenges.as_ref().is_some_and(|old| {
            next.challenges
                .as_ref()
                .is_none_or(|new| !old.same_grants(new))
        }) {
            retained.challenges = None;
        }
        if retained.names.len() != current.names.len()
            || retained.challenges.is_some() != current.challenges.is_some()
        {
            retained.addresses = listener_addresses(&retained.names);
            self.table.send_replace(Some(Arc::new(retained)));
            // A response selected under the old table might still be writing.
            self.trim(0).await;
            self.prune_sockets().await;
        }
    }

    pub(super) async fn install(&mut self, table: Table) {
        self.restrict(&table).await;
        if !table.live(self.clock.as_ref()) {
            self.stop().await;
            return;
        }
        let addresses = table.addresses.clone();
        self.table.send_replace(Some(Arc::new(table)));
        self.retry.retain(|ip, _| addresses.contains(ip));
        for ip in addresses {
            let Some((_, now)) = self.clock.sample() else {
                break;
            };
            if self.listeners.contains_key(&ip)
                || self.retry.get(&ip).is_some_and(|until| now < *until)
            {
                continue;
            }
            let bound = (self.bind)(ip).and_then(|socket| {
                socket.set_nonblocking(true)?;
                TcpListener::from_std(socket)
            });
            match bound {
                Ok(listener) => {
                    self.retry.remove(&ip);
                    let accepted = self.accepted.clone();
                    self.listeners.insert(
                        ip,
                        tokio::spawn(async move {
                            loop {
                                let (stream, _) =
                                    super::reactor::accept_with_backoff(|| listener.accept()).await;
                                // A burst waits in the socket's own queue.
                                if accepted.send((ip, stream)).await.is_err() {
                                    return;
                                }
                            }
                        }),
                    );
                }
                Err(error) => {
                    self.retry.insert(ip, now.saturating_add(nanos(BIND_RETRY)));
                    tracing::warn!(condition = "hostname_http_listener_bind_failed", %ip, error = ?error.kind(), "shared HTTP listener bind failed");
                }
            }
        }
    }

    pub(super) async fn sweep(&mut self) {
        let live = self
            .table
            .borrow()
            .as_ref()
            .is_some_and(|table| table.live(self.clock.as_ref()));
        if !live {
            self.stop().await;
        }
        self.flows.retain(|flow| !flow.is_finished());
        self.listeners.retain(|_, task| !task.is_finished());
    }

    async fn prune_sockets(&mut self) {
        let table = self.table.borrow().clone();
        let keep = |ip| table.as_ref().is_some_and(|table| table.serves(ip));
        let removed = self
            .listeners
            .keys()
            .copied()
            .filter(|ip| !keep(*ip))
            .collect::<Vec<_>>();
        if removed.is_empty() {
            return;
        }
        for ip in removed {
            if let Some(task) = self.listeners.remove(&ip) {
                super::reactor::finish(task).await;
            }
        }
        // Their visitors must not wait for an answer that cannot come. The
        // others keep their place.
        self.waiting.retain(|(address, _)| keep(*address));
        while let Ok((address, stream)) = self.receiver.try_recv() {
            if keep(address) && self.waiting.len() < MAX_WAITING {
                self.waiting.push_back((address, stream));
            }
        }
    }

    pub(super) async fn stop(&mut self) {
        self.table.send_replace(None);
        self.prune_sockets().await;
        self.trim(0).await;
    }

    pub(super) async fn trim(&mut self, budget: usize) {
        self.flows.retain(|flow| !flow.is_finished());
        let removed = self.flows.split_off(budget.min(self.flows.len()));
        for task in &removed {
            task.abort();
        }
        for task in removed {
            let _ = task.await;
        }
    }

    pub(super) fn connections(&self) -> usize {
        self.flows.iter().filter(|flow| !flow.is_finished()).count()
    }

    pub(super) fn accept(&mut self, address: IpAddr, stream: TcpStream, budget: usize) {
        self.flows.retain(|flow| !flow.is_finished());
        let access = Access {
            clock: Arc::clone(&self.clock),
            address,
            table: self.table.subscribe(),
        };
        if self.flows.len() >= budget.min(MAX_CONNECTIONS) || access.current().is_none() {
            return;
        }
        self.flows.push(tokio::spawn(serve(access, stream)));
    }
}

#[derive(Clone)]
struct Access {
    clock: Arc<dyn Clock>,
    address: IpAddr,
    table: watch::Receiver<Option<Arc<Table>>>,
}

impl Access {
    fn current(&self) -> Option<Arc<Table>> {
        self.table
            .borrow()
            .as_ref()
            .filter(|table| table.live(self.clock.as_ref()) && table.serves(self.address))
            .cloned()
    }

    /// The table to answer from, once control has confirmed it recently.
    async fn fresh(&mut self) -> Option<Arc<Table>> {
        loop {
            let table = self.current()?;
            if table.fresh(self.clock.as_ref()) {
                return Some(table);
            }
            self.table.changed().await.ok()?;
        }
    }
}

async fn serve<T: AsyncRead + AsyncWrite + Unpin>(access: Access, stream: T) {
    let service_access = access.clone();
    let held = AtomicBool::new(false);
    let service = service_fn(|request: Request<Incoming>| {
        let mut access = service_access.clone();
        let held = &held;
        async move {
            held.store(true, Ordering::Relaxed);
            let table = access.fresh().await;
            held.store(false, Ordering::Relaxed);
            let response = table.map_or_else(refused, |table| {
                table.answer(access.clock.as_ref(), access.address, &request)
            });
            // No body is polled. Each connection carries a single response.
            Ok::<_, Infallible>(response)
        }
    });
    let mut builder = http1::Builder::new();
    builder
        .keep_alive(false)
        .half_close(true)
        .max_buf_size(MAX_HEADER_BYTES)
        .max_headers(MAX_HEADERS)
        .auto_date_header(false)
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    let io = CutoffIo {
        stream: TokioIo::new(stream),
        access,
        head: RequestHead::default(),
    };
    let mut connection = pin!(builder.serve_connection(io, service));
    // The limit is for a slow visitor. One who waits for control stays until
    // the lease ends, which also ends the wait.
    while tokio::time::timeout(CONNECTION_TIMEOUT, connection.as_mut())
        .await
        .is_err()
        && held.load(Ordering::Relaxed)
    {}
}

struct CutoffIo<T> {
    stream: TokioIo<T>,
    access: Access,
    head: RequestHead,
}

#[derive(Default)]
struct RequestHead {
    line_bytes: usize,
    line_complete: bool,
    header_tail: u32,
    complete: bool,
}

impl RequestHead {
    fn scan(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for (index, &byte) in bytes.iter().enumerate() {
            let previous = self.header_tail as u8;
            if (previous == b'\r') != (byte == b'\n') {
                return Err(invalid());
            }
            if !self.line_complete {
                // Check the raw request line before URI parsing can strip a fragment.
                self.line_bytes += 1;
                if self.line_bytes > MAX_REQUEST_LINE_BYTES || byte == b'#' {
                    return Err(invalid());
                }
                if byte == b'\n' {
                    if self.line_bytes <= 2 {
                        return Err(invalid());
                    }
                    self.line_complete = true;
                }
            }
            self.header_tail = (self.header_tail << 8) | u32::from(byte);
            if self.header_tail == u32::from_be_bytes(*b"\r\n\r\n") {
                self.complete = true;
                return Ok(index + 1);
            }
        }
        Ok(bytes.len())
    }
}

impl<T: AsyncRead + Unpin> Read for CutoffIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        if self.access.current().is_none() {
            return Poll::Ready(Err(closed()));
        }
        if self.head.complete {
            return Poll::Ready(Ok(()));
        }
        // Feed only the header to Hyper, even when the last read coalesces
        // part of a body or a pipelined request.
        let mut bytes = [0; MAX_REQUEST_LINE_BYTES + 1];
        let len = bytes.len().min(buf.remaining());
        let mut read = ReadBuf::new(&mut bytes[..len]);
        std::task::ready!(Pin::new(self.stream.inner_mut()).poll_read(cx, &mut read))?;
        let bytes = read.filled();
        let used = self.head.scan(bytes)?;
        buf.put_slice(&bytes[..used]);
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncWrite + Unpin> Write for CutoffIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.access.current().is_none() {
            return Poll::Ready(Err(closed()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
