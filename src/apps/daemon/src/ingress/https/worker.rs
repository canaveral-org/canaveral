//! Serves admitted HTTPS connections inside the ingress reactor: TLS with the
//! delivered certificate, then HTTP/1.1 to a ready replica of the service.
//! Everything a connection uses belongs to its hand-off future, so dropping
//! that future closes both sides.

use super::{AdmittedSocket, HostnameWorker};
use crate::ingress::upstream::{Activity, DialError, Lease, Upstream};
use canaveral_domain::{
    canonical_hostname, HostnameCertificate, HostnameHttpsGrant, IngressRetirement,
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use http_body_util::{Either, Full};
use hyper::{
    body::{Bytes, Incoming},
    client::conn::http1::{self as client, SendRequest},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    http::uri::Authority,
    server::conn::http1 as server,
    service::service_fn,
    upgrade::OnUpgrade,
    Method, Request, Response, StatusCode, Uri, Version,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName},
    ServerConfig,
};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    future::Future,
    io,
    net::IpAddr,
    pin::{pin, Pin},
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::mpsc,
};

#[cfg(test)]
mod tests;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounds slow request headers and an unused kept-alive connection.
const HEADER_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
const MAX_HEADER_BYTES: usize = 32 * 1024;
const TUNNEL_BUFFER: usize = 16 * 1024;
/// Time to deliver the timeout answer after a connection became idle.
const IDLE_GRACE: Duration = Duration::from_secs(1);

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// The certificates this node received, in memory only. A restart fetches
/// them again.
#[derive(Default)]
pub struct Certificates(Mutex<BTreeMap<IngressRetirement, Held>>);

struct Held {
    certificate: HostnameCertificate,
    config: Arc<ServerConfig>,
}

impl Certificates {
    pub fn holds(&self, grant: &HostnameHttpsGrant) -> bool {
        self.config(grant).is_some()
    }

    /// Accept a delivered chain and key for exactly this grant.
    pub fn deliver(
        &self,
        grant: &HostnameHttpsGrant,
        chain_pem: &str,
        private_key: &[u8],
    ) -> io::Result<()> {
        let held = Held {
            certificate: grant.certificate,
            config: Arc::new(server_config(&grant.hostname, chain_pem, private_key)?),
        };
        self.lock().insert(grant.listener, held);
        Ok(())
    }

    /// Forget every certificate that no current grant names.
    pub fn retain(&self, grants: &[HostnameHttpsGrant]) {
        self.lock()
            .retain(|listener, _| grants.iter().any(|grant| grant.listener == *listener));
    }

    fn config(&self, grant: &HostnameHttpsGrant) -> Option<Arc<ServerConfig>> {
        self.lock()
            .get(&grant.listener)
            .filter(|held| held.certificate == grant.certificate)
            .map(|held| Arc::clone(&held.config))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<IngressRetirement, Held>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn server_config(hostname: &str, chain_pem: &str, private_key: &[u8]) -> io::Result<ServerConfig> {
    let refused = |_| io::Error::from(io::ErrorKind::InvalidData);
    let chain = CertificateDer::pem_slice_iter(chain_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| io::ErrorKind::InvalidData)?;
    let leaf = chain.first().ok_or(io::ErrorKind::InvalidData)?;
    let name = ServerName::try_from(hostname).map_err(|_| io::ErrorKind::InvalidData)?;
    rustls::client::verify_server_name(
        &rustls::server::ParsedCertificate::try_from(leaf).map_err(refused)?,
        &name,
    )
    .map_err(refused)?;
    let key =
        PrivateKeyDer::try_from(private_key.to_vec()).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(refused)?
            .with_no_client_auth()
            // Refuses a key that does not belong to the leaf.
            .with_single_cert(chain, key)
            .map_err(refused)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// The worker for every hostname of this node.
pub struct HttpWorker {
    certificates: Arc<Certificates>,
    serving: BTreeMap<IngressRetirement, Arc<ServerConfig>>,
}

impl HttpWorker {
    pub fn new(certificates: Arc<Certificates>) -> Self {
        Self {
            certificates,
            serving: BTreeMap::new(),
        }
    }
}

impl HostnameWorker for HttpWorker {
    fn start(&mut self, grant: &HostnameHttpsGrant) -> io::Result<()> {
        let config = self
            .certificates
            .config(grant)
            .ok_or(io::ErrorKind::NotFound)?;
        self.serving.insert(grant.listener, config);
        Ok(())
    }

    fn reload(&mut self, grant: &HostnameHttpsGrant) -> io::Result<()> {
        // A failure leaves the previous certificate in place.
        self.start(grant)
    }

    fn handoff(
        &mut self,
        grant: &HostnameHttpsGrant,
        socket: AdmittedSocket,
        upstream: Upstream,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send>> {
        let config = self.serving.get(&grant.listener).cloned();
        let hostname = grant.hostname.clone();
        Box::pin(async move {
            let config = config.ok_or(io::ErrorKind::NotFound)?;
            serve(config, hostname, socket, upstream).await
        })
    }

    /// The front drops the hand-off futures, which own every connection.
    fn close_connections(&mut self, _: IngressRetirement) {}

    fn stop(&mut self, listener: IngressRetirement) {
        self.serving.remove(&listener);
    }
}

type Pending = Pin<Box<dyn Future<Output = ()> + Send>>;
type Answer = Response<Either<Full<Bytes>, Incoming>>;

async fn serve(
    config: Arc<ServerConfig>,
    hostname: String,
    AdmittedSocket { stream, prefix }: AdmittedSocket,
    upstream: Upstream,
) -> io::Result<()> {
    let peer = stream.peer_addr()?.ip().to_canonical();
    stream.set_nodelay(true)?;
    let activity = upstream.activity();
    let stream = activity.track(Prefixed {
        prefix: io::Cursor::new(prefix),
        stream,
    });
    let tls = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_rustls::TlsAcceptor::from(config).accept(stream),
    )
    .await
    .map_err(|_| io::ErrorKind::TimedOut)??;
    // The front admitted the first hello. A retried hello must keep its name.
    if !tls
        .get_ref()
        .1
        .server_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(&hostname))
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }

    serve_http(tls, hostname, Some(peer), upstream, activity).await
}

pub(in crate::ingress) async fn serve_tunnel(
    stream: tokio::net::UnixStream,
    hostname: String,
    upstream: Upstream,
) -> io::Result<()> {
    let activity = upstream.activity();
    serve_http(activity.track(stream), hostname, None, upstream, activity).await
}

async fn serve_http(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    hostname: String,
    peer: Option<IpAddr>,
    upstream: Upstream,
    activity: Activity,
) -> io::Result<()> {
    let (links, mut opened) = mpsc::unbounded_channel();
    let proxy = Arc::new(Proxy {
        host: HeaderValue::from_str(&hostname).map_err(|_| io::ErrorKind::InvalidData)?,
        hostname,
        peer,
        upstream,
        activity: activity.clone(),
        links,
        link: tokio::sync::Mutex::new(None),
        tunnel: Mutex::new(None),
    });
    let service = service_fn(|request| {
        let proxy = Arc::clone(&proxy);
        async move { Ok::<_, Infallible>(proxy.answer(request).await) }
    });
    let connection = server::Builder::new()
        .max_buf_size(MAX_HEADER_BYTES)
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    // Replica connections run here and not as tasks of their own, so none of
    // them can outlive this future.
    let mut running = FuturesUnordered::<Pending>::new();
    let work = async {
        // The client's own errors end its connection. They are not ours.
        let _ = connection.await;
        let tunnel = proxy.tunnel.lock().ok().and_then(|mut slot| slot.take());
        if let Some(tunnel) = tunnel {
            tunnel.run().await;
        }
    };
    let mut work = pin!(work);
    let mut idle = pin!(activity.idle(IDLE_GRACE));
    loop {
        tokio::select! {
            () = &mut work => return Ok(()),
            () = &mut idle => return Ok(()),
            Some(link) = opened.recv() => running.push(link),
            Some(()) = running.next() => {}
        }
    }
}

struct Proxy {
    hostname: String,
    host: HeaderValue,
    peer: Option<IpAddr>,
    upstream: Upstream,
    activity: Activity,
    links: mpsc::UnboundedSender<Pending>,
    /// The replica connection of the previous request. HTTP/1.1 answers in
    /// order, so one client connection never needs two.
    link: tokio::sync::Mutex<Option<Link>>,
    tunnel: Mutex<Option<Tunnel>>,
}

struct Link {
    sender: SendRequest<Incoming>,
    lease: Lease,
}

/// A WebSocket after both sides agreed to switch.
struct Tunnel {
    client: OnUpgrade,
    replica: OnUpgrade,
    lease: Lease,
}

impl Tunnel {
    async fn run(mut self) {
        let relay = async {
            let (client, replica) = tokio::try_join!(self.client, self.replica).ok()?;
            tokio::io::copy_bidirectional_with_sizes(
                &mut TokioIo::new(client),
                &mut TokioIo::new(replica),
                TUNNEL_BUFFER,
                TUNNEL_BUFFER,
            )
            .await
            .ok()
        };
        tokio::select! {
            _ = relay => {}
            () = self.lease.ended() => {}
        }
    }
}

enum Refusal {
    NoReadyReplica,
    ReplicaFailed,
    ReplicaSilent,
}

impl From<DialError> for Refusal {
    fn from(error: DialError) -> Self {
        match error {
            DialError::NoReadyReplica => Self::NoReadyReplica,
            DialError::Unreachable => Self::ReplicaFailed,
        }
    }
}

impl Proxy {
    async fn answer(&self, mut request: Request<Incoming>) -> Answer {
        if let Err((status, reason)) = self.accepts(&request) {
            return text(status, reason);
        }
        let websocket = asks_for_websocket(&request);
        let client = websocket.then(|| hyper::upgrade::on(&mut request));
        if let Err(status) = self.rewrite(&mut request, websocket) {
            return text(status, "This request is not valid.");
        }
        let forwarded = tokio::select! {
            forwarded = self.forward(request) => forwarded,
            () = self.activity.idle(Duration::ZERO) => Err(Refusal::ReplicaSilent),
        };
        let (mut response, lease) = match forwarded {
            Ok(forwarded) => forwarded,
            Err(Refusal::NoReadyReplica) => {
                let mut answer = text(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "No copy of this service is ready. Try again in a moment.",
                );
                answer
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                return answer;
            }
            Err(Refusal::ReplicaFailed) => {
                return text(StatusCode::BAD_GATEWAY, "This service did not answer.")
            }
            Err(Refusal::ReplicaSilent) => {
                return text(
                    StatusCode::GATEWAY_TIMEOUT,
                    "This service took too long to answer.",
                )
            }
        };
        *response.version_mut() = Version::HTTP_11;
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            let switched = response
                .headers()
                .get(header::UPGRADE)
                .is_some_and(is_websocket);
            let (Some(client), true) = (client, switched) else {
                return text(StatusCode::BAD_GATEWAY, "This service did not answer.");
            };
            let replica = hyper::upgrade::on(&mut response);
            strip_connection_headers(response.headers_mut());
            restore_websocket(response.headers_mut());
            if let Ok(mut slot) = self.tunnel.lock() {
                *slot = Some(Tunnel {
                    client,
                    replica,
                    lease,
                });
            }
            return response.map(|_| Either::Left(Full::default()));
        }
        strip_connection_headers(response.headers_mut());
        response.map(Either::Right)
    }

    /// Only this hostname may be asked for on its own connection.
    fn accepts(&self, request: &Request<Incoming>) -> Result<(), (StatusCode, &'static str)> {
        const OTHER: (StatusCode, &str) = (
            StatusCode::MISDIRECTED_REQUEST,
            "This address does not serve that name.",
        );
        const NOT_FOUND: (StatusCode, &str) = (
            StatusCode::NOT_FOUND,
            "This address does not serve that name.",
        );
        if self.peer.is_none() {
            let mut hosts = request.headers().get_all(header::HOST).iter();
            if hosts.next() != Some(&self.host)
                || hosts.next().is_some()
                || request
                    .uri()
                    .authority()
                    .is_some_and(|authority| authority.as_str() != self.hostname)
            {
                return Err(NOT_FOUND);
            }
        }
        let invalid = (StatusCode::BAD_REQUEST, "This request is not valid.");
        if request.method() == Method::CONNECT {
            return Err((
                StatusCode::METHOD_NOT_ALLOWED,
                "This method is not supported.",
            ));
        }
        let mut hosts = request.headers().get_all(header::HOST).iter();
        let host = hosts
            .next()
            .and_then(|host| host.to_str().ok())
            .and_then(|host| host.parse::<Authority>().ok())
            .ok_or(invalid)?;
        if hosts.next().is_some() {
            return Err(invalid);
        }
        if !self.names(&host)
            || request
                .uri()
                .authority()
                .is_some_and(|authority| !self.names(authority))
        {
            return Err(OTHER);
        }
        Ok(())
    }

    fn names(&self, authority: &Authority) -> bool {
        !authority.as_str().contains('@')
            && matches!(authority.port_u16(), None | Some(443))
            && canonical_hostname(authority.host()).as_deref() == Ok(self.hostname.as_str())
    }

    fn rewrite(&self, request: &mut Request<Incoming>, websocket: bool) -> Result<(), StatusCode> {
        // A replica reads a path, whichever form the client sent.
        let target = request
            .uri()
            .path_and_query()
            .cloned()
            .ok_or(StatusCode::BAD_REQUEST)?;
        *request.uri_mut() = Uri::from(target);
        *request.version_mut() = Version::HTTP_11;
        let length = hyper::body::Body::size_hint(request.body()).exact();
        let headers = request.headers_mut();
        strip_connection_headers(headers);
        // The server side already answers an expected 100 when the replica
        // starts to take the body.
        headers.remove(header::EXPECT);
        drop_claims_of_origin(headers);
        headers.insert(header::HOST, self.host.clone());
        if let Some(peer) = self.peer {
            let peer =
                HeaderValue::from_str(&peer.to_string()).map_err(|_| StatusCode::BAD_REQUEST)?;
            headers.insert(X_FORWARDED_FOR, peer);
        }
        headers.insert(X_FORWARDED_HOST, self.host.clone());
        headers.insert(X_FORWARDED_PROTO, HeaderValue::from_static("https"));
        if websocket {
            restore_websocket(headers);
        } else if length.is_none() {
            // Without this, a GET would leave its body of unknown length out.
            headers.insert(
                header::TRANSFER_ENCODING,
                HeaderValue::from_static("chunked"),
            );
        }
        Ok(())
    }

    async fn forward(
        &self,
        mut request: Request<Incoming>,
    ) -> Result<(Response<Incoming>, Lease), Refusal> {
        let mut slot = self.link.lock().await;
        if let Some(mut link) = slot.take() {
            if link.sender.ready().await.is_ok() {
                match link.sender.try_send_request(request).await {
                    Ok(response) => {
                        let lease = link.lease.clone();
                        *slot = Some(link);
                        return Ok((response, lease));
                    }
                    // Only a request that never left may go to another replica.
                    Err(mut error) => match error.take_message() {
                        Some(unsent) => request = unsent,
                        None => return Err(Refusal::ReplicaFailed),
                    },
                }
            }
        }
        let (stream, lease) = self.upstream.connect().await?;
        let _ = stream.set_nodelay(true);
        let (mut sender, connection) = client::Builder::new()
            .max_buf_size(MAX_HEADER_BYTES)
            .handshake(TokioIo::new(self.activity.track(stream)))
            .await
            .map_err(|_| Refusal::ReplicaFailed)?;
        let mut watched = lease.clone();
        let running = Box::pin(async move {
            tokio::select! {
                _ = connection.with_upgrades() => {}
                () = watched.ended() => {}
            }
        });
        self.links
            .send(running)
            .map_err(|_| Refusal::ReplicaFailed)?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Refusal::ReplicaFailed)?;
        *slot = Some(Link {
            sender,
            lease: lease.clone(),
        });
        Ok((response, lease))
    }
}

fn is_websocket(value: &HeaderValue) -> bool {
    value.as_bytes().eq_ignore_ascii_case(b"websocket")
}

fn asks_for_websocket(request: &Request<Incoming>) -> bool {
    request.method() == Method::GET
        && request.version() == Version::HTTP_11
        && request
            .headers()
            .get(header::UPGRADE)
            .is_some_and(is_websocket)
        && connection_options(request.headers())
            .any(|option| option.eq_ignore_ascii_case("upgrade"))
}

fn connection_options(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
}

/// Remove what describes one connection rather than the message.
fn strip_connection_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = connection_options(headers)
        .filter_map(|option| option.parse().ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers.remove("proxy-connection");
}

/// What a client claims about its own origin is not evidence. Some servers
/// read `_` in a name as `-`, so either form counts.
fn drop_claims_of_origin(headers: &mut HeaderMap) {
    let claims: Vec<HeaderName> = headers
        .keys()
        .filter(|name| {
            let name = name.as_str().replace('_', "-");
            name == "forwarded" || name == "x-real-ip" || name.starts_with("x-forwarded-")
        })
        .cloned()
        .collect();
    for name in claims {
        headers.remove(name);
    }
}

fn restore_websocket(headers: &mut HeaderMap) {
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
}

fn text(status: StatusCode, reason: &'static str) -> Answer {
    let mut answer = Response::new(Either::Left(Full::new(Bytes::from(format!("{reason}\n")))));
    *answer.status_mut() = status;
    let headers = answer.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    answer
}

/// The client's socket, starting with the hello the front already read.
struct Prefixed {
    prefix: io::Cursor<Vec<u8>>,
    stream: TcpStream,
}

impl AsyncRead for Prefixed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix.position() < self.prefix.get_ref().len() as u64 {
            return Pin::new(&mut self.prefix).poll_read(cx, buf);
        }
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Prefixed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
