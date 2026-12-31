use super::*;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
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
    WebSocketStream, client_async,
    tungstenite::{Message, handshake::derive_accept_key},
};

const NAME: &str = "tunnel.example.com";

async fn replica(mut request: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    assert_eq!(request.headers()["host"], NAME);
    assert_eq!(request.headers()["x-forwarded-proto"], "https");
    assert!(!request.headers().contains_key("x-forwarded-for"));
    assert!(!request.headers().contains_key("cf-connecting-ip"));
    assert!(!request.headers().contains_key("true-client-ip"));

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
        let origin_id = Uuid::new_v4();
        let origin = crate::tunnel::Origin::new(origin_id).unwrap();
        let path = dir.path().join(origin.filename());
        projection.tunnel = Some(canaveral_domain::tunnel::TunnelNodeGrant {
            token_revision: 1,
            intent: Uuid::new_v4(),
            until: projection.grant_deadline,
            connect: true,
            origins: vec![canaveral_domain::tunnel::TunnelOriginGrant {
                hostname: NAME.into(), origin: origin_id, upstream, hostname_connections: 1,
            }],
        });
        let grants = TunnelGrant::from_projection(&projection);
        let engine = Engine::spawn_with_https(node, clock, Arc::new(TestConnector), Box::new(HttpWorker::new(Arc::new(Certificates::default())))).unwrap();
        engine.enable_tunnel(directory).await.unwrap();
        let activated = engine.reconcile_with_tunnels(horizon, projection.clone(), PreparedPorts {
            ports: Vec::new(), address_in_use: BTreeSet::new(),
            gates: [((route, 1), GateWindow { accept_until: horizon.lease_deadline_nanos, flow_until: horizon.lease_deadline_nanos })].into(),
        }, grants).await.unwrap();
        assert_eq!(activated.hostnames, [(IngressRetirement { route, generation: 1 }, IngressRuntimeState::Listening)]);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o660);

        for wrong in ["other.example.com", "tunnel.example.com:444"] {
            let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
            client.write_all(format!("GET / HTTP/1.1\r\nHost: {wrong}\r\n\r\n").as_bytes()).await.unwrap();
            assert!(header(&mut client).await.starts_with("HTTP/1.1 404 "));
            client.read_to_end(&mut Vec::new()).await.unwrap();
        }

        let bytes = vec![b'z'; 512 * 1024];
        let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
        client.write_all(format!("POST / HTTP/1.1\r\nHost: TUNNEL.example.com:443\r\nCF-Connecting-IP: 192.0.2.1\r\nTrue-Client-IP: 192.0.2.2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len()).as_bytes()).await.unwrap();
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
        projection.tunnel.as_mut().unwrap().origins.clear();
        projection.withdrawals.push(retired);
        let report = engine.restrict(horizon.boot, horizon.sent_nanos, projection).await.unwrap();
        assert_eq!(report.closed, [retired]);
        assert!(UnixStream::connect(&path).await.is_err());
        assert!(!matches!(socket.next().await, Some(Ok(_))));
        backend.abort();
    }).await.unwrap();
}

fn directory(path: &std::path::Path, uid: u32) -> TunnelDirectory {
    fs::set_permissions(path, fs::Permissions::from_mode(tunnel::DIRECTORY_MODE)).unwrap();
    let gid = fs::metadata(path).unwrap().gid();
    TunnelDirectory::open_at(path.to_owned(), uid, gid).unwrap()
}

fn grants_for(
    upstream: &IngressPublication,
    name: &str,
    id: u128,
    origin: &crate::tunnel::Origin,
) -> TunnelGrant {
    let mut upstream = upstream.clone();
    upstream.route.id = Uuid::from_u128(id);
    upstream.addresses.clear();
    upstream.port = 443;
    TunnelGrant {
        hostname: name.into(),
        origin: origin.clone(),
        upstream,
        hostname_connections: 1,
    }
}

fn gates(routes: &[Object], horizon: Horizon) -> BTreeMap<(Object, u64), GateWindow> {
    routes
        .iter()
        .map(|route| {
            (
                (*route, 1),
                GateWindow {
                    accept_until: horizon.lease_deadline_nanos,
                    flow_until: horizon.lease_deadline_nanos,
                },
            )
        })
        .collect()
}

#[tokio::test]
async fn broken_and_reserved_origins_preserve_direct_routes_and_retry_only_the_socket() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
        let direct = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = direct.local_addr().unwrap();
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (node, route, clock, horizon, mut projection) = fixture(address.port());
        projection.publications[0].backends[0].port = backend.local_addr().unwrap().port();
        projection.publications[0].project_connections = 1;
        let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let broken = dir.path().join(origin.filename());
        fs::write(&broken, "leftover file").unwrap();
        let reserved = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let original = projection.publications[0].clone();
        let grants = || {
            vec![
                grants_for(&original, NAME, 62, &origin),
                grants_for(&original, "service.cvl", 63, &reserved),
            ]
        };
        let ids = grants()
            .iter()
            .map(|grant| grant.upstream.route)
            .collect::<Vec<_>>();
        let mut routes = vec![route];
        routes.extend(ids.iter().copied());
        let engine = Engine::spawn_with_tunnel(
            node,
            clock,
            Arc::new(TestConnector),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        let first = engine
            .reconcile_with_tunnels(
                horizon,
                projection.clone(),
                PreparedPorts {
                    ports: vec![BoundPort {
                        route,
                        generation: 1,
                        listener: direct,
                    }],
                    gates: gates(&routes, horizon),
                    address_in_use: BTreeSet::new(),
                },
                grants(),
            )
            .await
            .unwrap();
        assert_eq!(first.listening.len(), 1);
        assert!(
            first
                .hostnames
                .iter()
                .all(|(_, state)| *state == IngressRuntimeState::ListenerPending)
        );
        assert_eq!(first.hostnames.len(), 2);

        let (mut client, mut direct_backend) = pair(address, &backend).await;
        fs::remove_file(&broken).unwrap();
        projection.revision += 1;
        let second = engine
            .reconcile_with_tunnels(
                horizon,
                projection,
                PreparedPorts {
                    ports: Vec::new(),
                    gates: gates(&routes, horizon),
                    address_in_use: BTreeSet::new(),
                },
                grants(),
            )
            .await
            .unwrap();
        for (route, state) in [
            (ids[0], IngressRuntimeState::Listening),
            (ids[1], IngressRuntimeState::ListenerPending),
        ] {
            assert!(second.hostnames.contains(&(
                IngressRetirement {
                    route,
                    generation: 1
                },
                state
            )));
        }
        let mut beyond_share = UnixStream::connect(&broken).await.unwrap();
        assert!(
            beyond_share.read_u8().await.is_err(),
            "direct and tunnel admissions share the project budget"
        );
        direct_backend.write_all(b"still serving").await.unwrap();
        let mut bytes = [0; 13];
        client.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"still serving");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tunnel_waits_for_the_next_snapshot_while_the_node_lease_lives() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (node, route, clock, mut horizon, mut projection) = fixture(443);
        horizon.lease_deadline_nanos = BEGIN + nanos(Duration::from_secs(10));
        let mut upstream = projection.publications.pop().unwrap();
        upstream.backends[0].port = backend.local_addr().unwrap().port();
        upstream.backends[0].valid_until = 44;
        upstream.addresses.clear();
        let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let path = dir.path().join(origin.filename());
        let grant = || TunnelGrant {
            hostname: NAME.into(),
            origin: origin.clone(),
            upstream: upstream.clone(),
            hostname_connections: 1,
        };
        let engine = Engine::spawn_with_tunnel(
            node,
            clock.clone(),
            Arc::new(TestConnector),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        let prepared = |horizon| PreparedPorts {
            ports: Vec::new(),
            gates: gates(&[route], horizon),
            address_in_use: BTreeSet::new(),
        };
        engine
            .reconcile_with_tunnels(
                horizon,
                projection.clone(),
                prepared(horizon),
                vec![grant()],
            )
            .await
            .unwrap();
        horizon.sent_nanos = BEGIN + nanos(MAX_SNAPSHOT_AGE);
        clock.time.store(horizon.sent_nanos, Ordering::Relaxed);
        let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
        client
            .write_all(
                format!("GET / HTTP/1.1\r\nHost: {NAME}\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), client.read_u8())
                .await
                .is_err()
        );
        projection.revision += 1;
        projection.clock += 1;
        engine
            .reconcile_with_tunnels(horizon, projection, prepared(horizon), vec![grant()])
            .await
            .unwrap();
        let (stream, _) = backend.accept().await.unwrap();
        let backend = tokio::spawn(async move {
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service_fn(replica))
                .await;
        });
        assert!(header(&mut client).await.starts_with("HTTP/1.1 200 "));
        backend.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_unready_origin_does_not_interrupt_an_existing_origin() {
    tokio::time::timeout(LIMIT, async {
        const UNREADY: &str = "unready.example.com";
        let dir = tempfile::tempdir().unwrap();
        let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (node, _, clock, horizon, mut projection) = fixture(443);
        let mut upstream = projection.publications.pop().unwrap();
        upstream.backends[0].port = backend.local_addr().unwrap().port();
        let backend = tokio::spawn(async move {
            while let Ok((stream, _)) = backend.accept().await {
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service_fn(replica))
                        .await;
                });
            }
        });
        let healthy_origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let unready_origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let healthy = || grants_for(&upstream, NAME, 301, &healthy_origin);
        let unready = || {
            let mut grant = grants_for(&upstream, UNREADY, 302, &unready_origin);
            grant.upstream.backends.clear();
            grant
        };
        let engine = Engine::spawn_with_tunnel(
            node,
            clock,
            Arc::new(TestConnector),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        let apply = async |projection, grants| {
            engine
                .reconcile_with_tunnels(
                    horizon,
                    projection,
                    PreparedPorts {
                        ports: Vec::new(),
                        gates: gates(
                            &[healthy().upstream.route, unready().upstream.route],
                            horizon,
                        ),
                        address_in_use: BTreeSet::new(),
                    },
                    grants,
                )
                .await
                .unwrap()
        };
        apply(projection.clone(), vec![healthy()]).await;
        let mut client = BufReader::new(
            UnixStream::connect(dir.path().join(healthy_origin.filename()))
                .await
                .unwrap(),
        );
        let visit = async |client: &mut BufReader<UnixStream>, name| {
            client
                .write_all(format!("GET / HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes())
                .await
                .unwrap();
            header(client).await
        };
        assert!(visit(&mut client, NAME).await.starts_with("HTTP/1.1 200 "));

        projection.revision += 1;
        let report = apply(projection.clone(), vec![healthy(), unready()]).await;
        assert!(
            report
                .hostnames
                .contains(&(healthy().listener(), IngressRuntimeState::Listening))
        );
        assert!(
            report
                .hostnames
                .contains(&(unready().listener(), IngressRuntimeState::NoReadyReplica))
        );
        let unready_path = dir.path().join(unready_origin.filename());
        let mut waiting = BufReader::new(UnixStream::connect(&unready_path).await.unwrap());
        assert!(
            visit(&mut waiting, UNREADY)
                .await
                .starts_with("HTTP/1.1 503 ")
        );
        assert!(visit(&mut client, NAME).await.starts_with("HTTP/1.1 200 "));

        projection.revision += 1;
        apply(projection, vec![healthy()]).await;
        assert!(UnixStream::connect(unready_path).await.is_err());
        assert!(visit(&mut client, NAME).await.starts_with("HTTP/1.1 200 "));
        backend.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn origin_rejects_a_socket_peer_with_the_wrong_user_id() {
    tokio::time::timeout(LIMIT, async {
        let dir = tempfile::tempdir().unwrap();
        let directory = directory(
            dir.path(),
            rustix::process::geteuid().as_raw().wrapping_add(1),
        );
        let (node, route, clock, horizon, mut projection) = fixture(443);
        let mut upstream = projection.publications.pop().unwrap();
        upstream.addresses.clear();
        let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
        let path = dir.path().join(origin.filename());
        let engine = Engine::spawn_with_tunnel(
            node,
            clock,
            Arc::new(TestConnector),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        engine
            .reconcile_with_tunnels(
                horizon,
                projection,
                PreparedPorts {
                    ports: Vec::new(),
                    gates: gates(&[route], horizon),
                    address_in_use: BTreeSet::new(),
                },
                vec![TunnelGrant {
                    hostname: NAME.into(),
                    origin,
                    upstream,
                    hostname_connections: 1,
                }],
            )
            .await
            .unwrap();
        let mut client = UnixStream::connect(path).await.unwrap();
        assert!(client.read_u8().await.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_origins_do_not_take_accept_queue_slots() {
    for count in [40, 64] {
        tokio::time::timeout(LIMIT, async {
            let dir = tempfile::tempdir().unwrap();
            let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
            let (node, _, clock, horizon, mut projection) = fixture(443);
            let upstream = projection.publications.pop().unwrap();
            let grants: Vec<_> = (0..count)
                .map(|index| {
                    let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
                    grants_for(
                        &upstream,
                        &format!("site-{index}.example.com"),
                        100 + index as u128,
                        &origin,
                    )
                })
                .collect();
            let path = dir.path().join(grants.last().unwrap().origin.filename());
            let routes: Vec<_> = grants.iter().map(|grant| grant.upstream.route).collect();
            let engine = Engine::spawn_with_tunnel(
                node,
                clock,
                Arc::new(TestConnector),
                Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
                directory,
            )
            .unwrap();
            let report = engine
                .reconcile_with_tunnels(
                    horizon,
                    projection,
                    PreparedPorts {
                        ports: Vec::new(),
                        gates: gates(&routes, horizon),
                        address_in_use: BTreeSet::new(),
                    },
                    grants,
                )
                .await
                .unwrap();
            assert_eq!(report.hostnames.len(), count);
            assert!(
                report
                    .hostnames
                    .iter()
                    .all(|(_, state)| *state == IngressRuntimeState::Listening)
            );

            let mut client = BufReader::new(UnixStream::connect(path).await.unwrap());
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: wrong.example.com\r\n\r\n")
                .await
                .unwrap();
            assert!(header(&mut client).await.starts_with("HTTP/1.1 404 "));
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn conflicting_tunnel_share_preserves_direct_https_without_an_upstream() {
    use canaveral_domain::{HostnameCertificate, HostnameCertificateLifetime, HostnameHttpsGrant};

    let dir = tempfile::tempdir().unwrap();
    let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
    let (node, route, clock, horizon, mut projection) = fixture(443);
    let upstream = projection.publications.pop().unwrap();
    let direct = IngressRetirement {
        route,
        generation: 1,
    };
    projection.hostname_https.push(HostnameHttpsGrant {
        listener: direct,
        hostname: "direct.example.com".into(),
        addresses: vec!["192.0.2.1".parse().unwrap()],
        certificate: HostnameCertificate {
            attempt_id: Uuid::from_u128(410),
            lifetime: HostnameCertificateLifetime {
                not_before: 10,
                expires_at: 300,
            },
        },
        hostname_connections: 1,
        project_connections: 1,
    });
    let origin = crate::tunnel::Origin::new(Uuid::new_v4()).unwrap();
    let path = dir.path().join(origin.filename());
    let grant = grants_for(&upstream, NAME, 415, &origin);
    let refused = grant.listener();
    let engine = Engine::spawn_with_tunnel(
        node,
        clock,
        Arc::new(TestConnector),
        Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
        directory,
    )
    .unwrap();
    let report = engine
        .reconcile_with_tunnels(
            horizon,
            projection,
            PreparedPorts {
                ports: Vec::new(),
                gates: gates(&[refused.route], horizon),
                address_in_use: BTreeSet::new(),
            },
            vec![grant],
        )
        .await
        .unwrap();
    assert!(
        report
            .hostnames
            .contains(&(direct, IngressRuntimeState::CertificatePending))
    );
    assert!(
        report
            .hostnames
            .contains(&(refused, IngressRuntimeState::ListenerPending))
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn withdrawing_one_origin_preserves_other_waiting_visitors() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = tempfile::tempdir().unwrap();
        let directory = directory(dir.path(), rustix::process::geteuid().as_raw());
        let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (node, _, clock, mut horizon, mut projection) = fixture(443);
        horizon.lease_deadline_nanos = BEGIN + nanos(Duration::from_secs(10));
        projection.limits.project_connections = 150;
        projection.limits.node_connections = 150;
        let mut upstream = projection.publications.pop().unwrap();
        upstream.backends[0].port = backend.local_addr().unwrap().port();
        upstream.backends[0].valid_until = 44;
        upstream.project_connections = 150;
        let backend = tokio::spawn(async move {
            while let Ok((stream, _)) = backend.accept().await {
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service_fn(replica))
                        .await;
                });
            }
        });
        let origin = |id| crate::tunnel::Origin::new(Uuid::from_u128(id)).unwrap();
        let kept = origin(707);
        let removed = origin(708);
        let keep = || {
            let mut grant = grants_for(&upstream, NAME, 907, &kept);
            grant.hostname_connections = 150;
            grant
        };
        let remove = grants_for(&upstream, "other.example.com", 908, &removed);
        let retirement = remove.listener();
        let path = dir.path().join(kept.filename());
        let withdrawn_path = dir.path().join(removed.filename());
        let engine = Engine::spawn_with_tunnel(
            node,
            clock.clone(),
            Arc::new(TestConnector),
            Box::new(HttpWorker::new(Arc::new(Certificates::default()))),
            directory,
        )
        .unwrap();
        let prepared = |horizon| PreparedPorts {
            ports: Vec::new(),
            gates: gates(&[keep().upstream.route, retirement.route], horizon),
            address_in_use: BTreeSet::new(),
        };
        engine
            .reconcile_with_tunnels(
                horizon,
                projection.clone(),
                prepared(horizon),
                vec![keep(), remove],
            )
            .await
            .unwrap();
        horizon.sent_nanos = BEGIN + nanos(MAX_SNAPSHOT_AGE);
        clock.time.store(horizon.sent_nanos, Ordering::Relaxed);

        let mut withdrawing = UnixStream::connect(&withdrawn_path).await.unwrap();
        withdrawing
            .write_all(b"GET / HTTP/1.1\r\nHost: other.example.com\r\n\r\n")
            .await
            .unwrap();
        let mut visitors = Vec::new();
        for _ in 0..100 {
            let mut client = BufReader::new(UnixStream::connect(&path).await.unwrap());
            client
                .write_all(
                    format!("GET / HTTP/1.1\r\nHost: {NAME}\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            visitors.push(client);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), visitors[0].read_u8())
                .await
                .is_err()
        );
        projection.revision += 1;
        projection.clock += 1;
        projection.withdrawals.push(retirement);
        let report = engine
            .restrict_with_tunnels(
                horizon.boot,
                horizon.sent_nanos,
                projection.clone(),
                vec![keep()],
            )
            .await
            .unwrap();
        assert_eq!(report.closed, [retirement]);
        assert!(withdrawing.read_u8().await.is_err());

        engine
            .reconcile_with_tunnels(horizon, projection, prepared(horizon), vec![keep()])
            .await
            .unwrap();
        for mut client in visitors {
            assert!(header(&mut client).await.starts_with("HTTP/1.1 200 "));
        }
        backend.abort();
    })
    .await
    .unwrap();
}
