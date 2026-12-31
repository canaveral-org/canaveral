use crate::Error;
use http_body_util::{BodyExt, Full};
use hyper::{Request, body::Bytes, client::conn::http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;
use tokio::net::UnixStream;

const MAX_MESSAGE: usize = 8 * 1024 * 1024;

pub(super) struct Socket<'a> {
    pub path: &'a std::path::Path,
    pub uid: u32,
    pub cgroups: &'a super::cgroup::Cgroups,
}

impl Socket<'_> {
    pub(super) async fn invoke<T: Message + Default>(
        &self,
        namespace: &str,
        service: &str,
        method: &str,
        message: impl Message,
    ) -> Result<Option<T>, Error> {
        single(
            self.invoke_stream(namespace, service, method, message)
                .await?,
        )
    }

    pub(super) async fn invoke_stream<T: Message + Default>(
        &self,
        namespace: &str,
        service: &str,
        method: &str,
        message: impl Message,
    ) -> Result<Option<Vec<T>>, Error> {
        let run = async {
            let (client, _driver) = self.connect().await?;
            exchange(client, namespace, service, method, message).await
        };
        bounded(run).await
    }

    /// One verified connection for several calls. A new connection costs the
    /// engine and this process more than a call on it, so a look at a running
    /// replica, which happens several times a second, opens only one.
    pub(super) async fn open(&self) -> Result<Connection, Error> {
        let (client, driver) = bounded(self.connect()).await?;
        Ok(Connection {
            client,
            _driver: driver,
        })
    }

    pub(super) async fn watch_exit(&self, namespace: &str, id: &str) -> Result<ExitWatch, Error> {
        use super::wire as w;
        let (mut client, driver) = bounded(self.connect()).await?;
        let request = request(namespace, w::TASKS, "Wait", w::Name::from(id), None)?;
        // Queue the Wait before the caller can send Start. Hyper dispatches
        // synchronously here and returns a future for the eventual response.
        let reply = client.send_request(request);
        let (sender, receiver) = tokio::sync::watch::channel(None);
        let worker = tokio::spawn(async move {
            let _driver = driver;
            let _client = client;
            if let Ok(Some(outcomes)) = decode::<w::WaitReply>(reply.await, w::TASKS, "Wait").await
            {
                if let [outcome] = outcomes.as_slice() {
                    if outcome.exited_at.as_ref().is_some_and(|time| {
                        time.seconds > 0 && (0..1_000_000_000).contains(&time.nanos)
                    }) {
                        let _ = sender.send(Some(outcome.exit_status));
                    }
                }
            }
        });
        Ok(ExitWatch {
            receiver,
            _worker: AbortOnDrop(worker.abort_handle()),
        })
    }

    async fn connect(&self) -> Result<(http2::SendRequest<Full<Bytes>>, AbortOnDrop), Error> {
        let stream = UnixStream::connect(self.path)
            .await
            .map_err(|_| Error::EngineUnavailable)?;
        let peer = stream.peer_cred().map_err(|_| Error::EngineUnavailable)?;
        let pid = peer
            .pid()
            .filter(|pid| *pid > 0)
            .ok_or(Error::EngineUnavailable)?;
        if peer.uid() != self.uid
            || std::fs::read_link(format!("/proc/{pid}/ns/cgroup"))?
                != std::fs::read_link("/proc/self/ns/cgroup")?
        {
            return Err(Error::EngineUnavailable);
        }
        let hierarchy = std::fs::metadata(format!("/proc/{pid}/root/sys/fs/cgroup"))?;
        let expected = self.cgroups.hierarchy.metadata()?;
        if (hierarchy.dev(), hierarchy.ino()) != (expected.dev(), expected.ino()) {
            return Err(Error::EngineUnavailable);
        }
        self.cgroups.require_outside(&pid.to_string())?;
        self.cgroups.require_outside("self")?;
        handshake(stream).await
    }
}

async fn handshake(
    stream: UnixStream,
) -> Result<(http2::SendRequest<Full<Bytes>>, AbortOnDrop), Error> {
    let (client, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .map_err(|_| Error::EngineUnavailable)?;
    let driver = AbortOnDrop(tokio::spawn(connection).abort_handle());
    Ok((client, driver))
}

/// A connection whose peer was verified when it opened. It ends with that peer:
/// later calls fail and never reach another engine.
pub(super) struct Connection {
    client: http2::SendRequest<Full<Bytes>>,
    _driver: AbortOnDrop,
}

impl Connection {
    pub(super) async fn invoke<T: Message + Default>(
        &self,
        namespace: &str,
        service: &str,
        method: &str,
        message: impl Message,
    ) -> Result<Option<T>, Error> {
        single(
            self.invoke_stream(namespace, service, method, message)
                .await?,
        )
    }

    pub(super) async fn invoke_stream<T: Message + Default>(
        &self,
        namespace: &str,
        service: &str,
        method: &str,
        message: impl Message,
    ) -> Result<Option<Vec<T>>, Error> {
        let client = self.client.clone();
        bounded(exchange(client, namespace, service, method, message)).await
    }
}

async fn bounded<T>(work: impl std::future::Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(Duration::from_secs(8), work)
        .await
        .map_err(|_| Error::EngineUnavailable)?
}

async fn exchange<T: Message + Default>(
    mut client: http2::SendRequest<Full<Bytes>>,
    namespace: &str,
    service: &str,
    method: &str,
    message: impl Message,
) -> Result<Option<Vec<T>>, Error> {
    let request = request(namespace, service, method, message, Some("8S"))?;
    decode(client.send_request(request).await, service, method).await
}

fn single<T>(records: Option<Vec<T>>) -> Result<Option<T>, Error> {
    match records {
        None => Ok(None),
        Some(mut records) if records.len() == 1 => Ok(records.pop()),
        _ => Err(Error::EngineUnavailable),
    }
}

pub(super) struct ExitWatch {
    pub receiver: tokio::sync::watch::Receiver<Option<u32>>,
    _worker: AbortOnDrop,
}

struct AbortOnDrop(tokio::task::AbortHandle);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn request(
    namespace: &str,
    service: &str,
    method: &str,
    message: impl Message,
    timeout: Option<&str>,
) -> Result<Request<Full<Bytes>>, Error> {
    let length = message.encoded_len();
    if length > MAX_MESSAGE {
        return Err(Error::EngineUnavailable);
    }
    let mut body = Vec::with_capacity(length + 5);
    body.push(0);
    body.extend((length as u32).to_be_bytes());
    message
        .encode(&mut body)
        .map_err(|_| Error::EngineUnavailable)?;
    let mut request = Request::post(format!(
        "http://localhost/containerd.services.{service}/{method}"
    ))
    .header("content-type", "application/grpc")
    .header("te", "trailers")
    .header("containerd-namespace", namespace);
    if let Some(timeout) = timeout {
        request = request.header("grpc-timeout", timeout);
    }
    request
        .body(Full::new(Bytes::from(body)))
        .map_err(|_| Error::EngineUnavailable)
}

async fn decode<T: Message + Default>(
    response: Result<hyper::Response<hyper::body::Incoming>, hyper::Error>,
    _service: &str,
    _method: &str,
) -> Result<Option<Vec<T>>, Error> {
    let response = response.map_err(|_| Error::EngineUnavailable)?;
    if !response.status().is_success()
        || !response
            .headers()
            .get("content-type")
            .is_some_and(|header| header.as_bytes().starts_with(b"application/grpc"))
    {
        return Err(Error::EngineUnavailable);
    }
    let mut status = response.headers().get("grpc-status").cloned();
    #[cfg(feature = "native-fixture")]
    let mut diagnostic = response.headers().get("grpc-message").cloned();
    let mut stream = response.into_body();
    let mut received = Vec::new();
    while let Some(frame) = stream.frame().await {
        let frame = frame.map_err(|_| Error::EngineUnavailable)?;
        if let Some(data) = frame.data_ref() {
            if received.len() + data.len() > MAX_MESSAGE + 5 {
                return Err(Error::EngineUnavailable);
            }
            received.extend(data);
        }
        if let Some(trailers) = frame.trailers_ref() {
            status = trailers.get("grpc-status").cloned();
            #[cfg(feature = "native-fixture")]
            {
                diagnostic = trailers.get("grpc-message").cloned();
            }
        }
    }
    match status.as_ref().map(|status| status.as_bytes()) {
        Some(b"5") if received.is_empty() => Ok(None),
        Some(b"0") => {
            let mut messages = Vec::new();
            let mut remaining = received.as_slice();
            while !remaining.is_empty() {
                let [0, a, b, c, d, payload @ ..] = remaining else {
                    return Err(Error::EngineUnavailable);
                };
                if messages.len() == 16384 {
                    return Err(Error::EngineUnavailable);
                }
                let length = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
                let (message, rest) = payload
                    .split_at_checked(length)
                    .ok_or(Error::EngineUnavailable)?;
                messages.push(T::decode(message).map_err(|_| Error::EngineUnavailable)?);
                remaining = rest;
            }
            Ok(Some(messages))
        }
        _ => {
            #[cfg(feature = "native-fixture")]
            if std::env::var_os("CNV_CONTAINER_FIXTURE").is_some() {
                let message = diagnostic
                    .as_ref()
                    .map_or(&[][..], hyper::header::HeaderValue::as_bytes);
                let message = String::from_utf8_lossy(&message[..message.len().min(4096)]);
                eprintln!("{_service}/{_method} failed with {status:?}: {message:?}");
            }
            if status.as_ref().is_some_and(|code| {
                matches!(
                    code.as_bytes(),
                    b"2" | b"3" | b"7" | b"9" | b"11" | b"12" | b"13"
                )
            }) {
                Err(Error::EngineRejected)
            } else {
                Err(Error::EngineUnavailable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::wire as w;
    use hyper::{Response, body::Incoming, service::service_fn};
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};

    /// Answers a namespace listing and a missing container on one stream.
    async fn engine(stream: UnixStream, asked: Arc<Mutex<Vec<String>>>) {
        let answer = service_fn(move |request: Request<Incoming>| {
            let path = request.uri().path().to_owned();
            asked.lock().unwrap().push(path.clone());
            async move {
                let reply = Response::builder().header("content-type", "application/grpc");
                let (status, body) = if path.ends_with("Namespaces/List") {
                    // A message of 9 bytes: one namespace with the name "org-1".
                    let mut body = vec![0, 0, 0, 0, 9, 0x0a, 7, 0x0a, 5];
                    body.extend(b"org-1");
                    ("0", body)
                } else {
                    ("5", Vec::new())
                };
                let reply = reply.header("grpc-status", status);
                Ok::<_, Infallible>(reply.body(Full::new(Bytes::from(body))).unwrap())
            }
        });
        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(stream), answer)
            .await;
    }

    #[tokio::test]
    async fn a_look_asks_everything_on_one_connection_and_never_reaches_another_engine() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(engine(theirs, Arc::clone(&asked)));
        let (client, driver) = handshake(ours).await.unwrap();
        let connection = Connection {
            client,
            _driver: driver,
        };
        let list = || connection.invoke::<w::Namespaces>("o", w::NAMESPACES, "List", w::Empty {});
        let get = || {
            let name = w::Name::from("web");
            connection.invoke::<w::ContainerReply>("o", w::CONTAINERS, "Get", name)
        };
        // Answers and refusals both leave the connection usable.
        for _ in 0..3 {
            let listing = list().await.unwrap().unwrap();
            assert_eq!(listing.namespaces[0].name, "org-1");
            assert!(get().await.unwrap().is_none());
        }
        assert_eq!(asked.lock().unwrap().len(), 6);
        // Once that engine is gone, a call fails. It is not asked elsewhere.
        server.abort();
        let _ = server.await;
        assert!(matches!(list().await, Err(Error::EngineUnavailable)));
        assert_eq!(asked.lock().unwrap().len(), 6);
    }

    #[test]
    fn a_call_with_one_answer_refuses_several() {
        assert_eq!(single::<u8>(None).unwrap(), None);
        assert_eq!(single(Some(vec![7])).unwrap(), Some(7));
        for records in [vec![], vec![1, 2]] {
            assert!(matches!(
                single(Some(records)),
                Err(Error::EngineUnavailable)
            ));
        }
    }
}
