use super::*;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
    Request, Response,
};
use hyper_util::rt::TokioIo;
use std::{
    convert::Infallible,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{handshake::derive_accept_key, Message},
    WebSocketStream,
};

const NAME: &str = "tunnel.example.com";

async fn replica(mut request: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    assert_eq!(request.headers()["host"], NAME);
    assert_eq!(request.headers()["x-forwarded-proto"], "https");
    assert!(!request.headers().contains_key("x-forwarded-for"));
    let answer = if request.uri() == "/ws" {
        let key = derive_accept_key(request.headers()["sec-websocket-key"].as_bytes());
        let upgrade = hyper::upgrade::on(&mut request);
        tokio::spawn(async move {
            use tokio_tungstenite::tungstenite::protocol::Role;
            let stream = upgrade.await.unwrap();
            let mut socket =
                WebSocketStream::from_raw_socket(TokioIo::new(stream), Role::Server, None).await;
            while let Some(Ok(message)) = socket.next().await {
                if socket.send(message).await.is_err() {
                    break;
                }
            }
        });
        Response::builder()
            .status(101)
            .header("upgrade", "websocket")
            .header("connection", "Upgrade")
            .header("sec-websocket-accept", key)
            .body(Full::default())
            .unwrap()
    } else {
        Response::new(Full::new(
            request.into_body().collect().await.unwrap().to_bytes(),
        ))
    };
    Ok(answer)
}

async fn header(reader: &mut BufReader<UnixStream>) -> String {
    let mut head = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(!line.is_empty(), "origin closed without an HTTP answer");
        head.push_str(&line);
        if line == "\r\n" {
            return head;
        }
    }
}

#[tokio::test]
async fn unix_origin_checks_host_streams_and_closes_upgrades_before_withdrawal_ack() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(tunnel::DIRECTORY_MODE)).unwrap();
        let gid = fs::metadata(dir.path()).unwrap().gid();
        let uid = rustix::process::geteuid().as_raw();
        let directory = TunnelDirectory::open_at(dir.path().to_owned(), uid, gid).unwrap();
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = backend.local_addr().unwrap().port();
        let backend = tokio::spawn(async move {
            while let Ok((stream, _)) = backend.accept().await {
                tokio::spawn(async move {
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service_fn(replica)).with_upgrades().await;
                });
            }
        });
        let (node, route, clock, horizon, mut projection) = fixture(443);
        let mut upstream = projection.publications.pop().unwrap();
        upstream.backends[0].port = port;
        upstream.addresses.clear();
        let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let path = dir.path().join(origin.filename());
        let engine = Engine::spawn_with_tunnel(node, clock, Arc::new(TestConnector), Box::new(HttpWorker::new(Arc::new(Certificates::default()))), directory).unwrap();
        let activated = engine.reconcile_with_tunnels(horizon, projection.clone(), PreparedPorts {
            ports: Vec::new(), address_in_use: BTreeSet::new(),
            gates: [((route, 1), GateWindow { accept_until: horizon.lease_deadline_nanos, flow_until: horizon.lease_deadline_nanos })].into(),
        }, vec![TunnelGrant { hostname: NAME.into(), origin, upstream, hostname_connections: 1 }]).await.unwrap();
        assert_eq!(activated.hostnames, [(IngressRetirement { route, generation: 1 }, IngressRuntimeState::Listening)]);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o660);

        for wrong in ["other.example.com", "TUNNEL.example.com", "tunnel.example.com:443"] {
            let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
            client.write_all(format!("GET / HTTP/1.1\r\nHost: {wrong}\r\n\r\n").as_bytes()).await.unwrap();
            assert!(header(&mut client).await.starts_with("HTTP/1.1 404 "));
            client.read_to_end(&mut Vec::new()).await.unwrap();
        }

        let bytes = vec![b'z'; 512 * 1024];
        let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
        client.write_all(format!("POST / HTTP/1.1\r\nHost: {NAME}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).as_bytes()).await.unwrap();
        client.write_all(&bytes).await.unwrap();
        assert!(header(&mut client).await.starts_with("HTTP/1.1 200 "));
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).await.unwrap();
        assert_eq!(bytes, answer);

        let stream = UnixStream::connect(&path).await.unwrap();
        let (mut socket, _) = client_async(format!("ws://{NAME}/ws"), stream).await.unwrap();
        socket.send(Message::text("hello")).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap(), Message::text("hello"));

        let mut excess = UnixStream::connect(&path).await.unwrap();
        assert!(excess.read_u8().await.is_err());

        let retired = IngressRetirement { route, generation: 1 };
        projection.revision += 1;
        projection.withdrawals.push(retired);
        let report = engine.restrict(horizon.boot, horizon.sent_nanos, projection).await.unwrap();
        assert_eq!(report.closed, [retired]);
        assert!(UnixStream::connect(&path).await.is_err());
        assert!(!matches!(socket.next().await, Some(Ok(_))));
        backend.abort();
    }).await.unwrap();
}
