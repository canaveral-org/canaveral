//! A service port on this computer: what a local program sees of it.

use canaveral_sdk::{
    Credentials, Error, ErrorCode, LocalPort, LocalPortError, LocalPortEvent, ServicePortAddress,
    TargetPortAddress, Uuid,
    testing::{FakeApi, FakeNetworkStream, FakeResponse},
};
use serde_json::json;
use std::{io::ErrorKind, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);

fn service() -> ServicePortAddress {
    ServicePortAddress {
        organisation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        service_id: Uuid::from_u128(3),
        port_name: "http".into(),
    }
}

/// The next connection to the service, which the API accepts.
fn accept(api: &FakeApi) -> FakeNetworkStream {
    let stream = api.accept_service_connection();
    stream.open();
    stream.credit(1000);
    stream
}

async fn open(api: &FakeApi) -> LocalPort {
    let _checked = accept(api);
    LocalPort::open(api.client(), service(), 0).await.unwrap()
}

async fn event(port: &mut LocalPort) -> Option<LocalPortEvent> {
    timeout(LIMIT, port.event()).await.expect("an event")
}

/// Gets the first half of an answer.
async fn half(service: &FakeNetworkStream, local: &mut TcpStream) {
    service.send_binary(b"half".to_vec());
    let mut part = [0; 4];
    timeout(LIMIT, local.read_exact(&mut part))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&part, b"half");
}

/// Not an ordinary end, which would make a part look like all of it.
async fn is_reset(local: &mut TcpStream) {
    let ended = timeout(LIMIT, local.read(&mut [0])).await.unwrap();
    assert_eq!(ended.unwrap_err().kind(), ErrorKind::ConnectionReset);
}

fn code(error: &Error) -> ErrorCode {
    let Error::Api(error) = error else {
        panic!("expected the API's reason, got {error:?}");
    };
    error.problem.code.clone()
}

#[tokio::test]
async fn bytes_and_ends_pass_between_a_local_program_and_the_service() {
    let api = FakeApi::new();
    let port = open(&api).await;
    assert!(port.address().ip().is_loopback());

    let mut service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    local.write_all(b"question").await.unwrap();
    assert_eq!(service.receive_binary().await.unwrap(), b"question");
    // Each side ends only its own direction.
    local.shutdown().await.unwrap();
    assert_eq!(service.receive().await, Some(json!({"type": "half_close"})));
    let answer = vec![7; 32768];
    for _ in 0..20 {
        service.send_binary(answer.clone());
    }
    service.half_close();
    service.finished();
    let mut read = Vec::new();
    timeout(LIMIT, local.read_to_end(&mut read))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read, answer.repeat(20));

    // Closing the port ends what still uses it.
    let service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    half(&service, &mut local).await;
    let address = port.address();
    drop(port);
    is_reset(&mut local).await;
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn a_lost_copy_resets_the_connection_and_the_next_one_works() {
    let api = FakeApi::new();
    let port = open(&api).await;
    let service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    half(&service, &mut local).await;
    service.problem(503, "client_copy_lost");
    is_reset(&mut local).await;

    // The API also ends a connection that was silent for too long, and then
    // the service has not sent its last.
    let service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    half(&service, &mut local).await;
    service.finished();
    is_reset(&mut local).await;

    let mut service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    local.write_all(b"again").await.unwrap();
    assert_eq!(service.receive_binary().await.unwrap(), b"again");
}

#[tokio::test]
async fn a_connection_waits_while_no_copy_can_take_it() {
    let api = FakeApi::new();
    let none = || {
        api.reply(
            "connectService",
            FakeResponse::problem(503, "client_no_healthy_copy"),
        );
    };
    // Nothing runs yet. That does not keep the port from opening.
    none();
    let mut port = LocalPort::open(api.client(), service(), 0).await.unwrap();
    let Some(LocalPortEvent::Waiting(error)) = event(&mut port).await else {
        panic!("expected to wait");
    };
    assert_eq!(code(&error), ErrorCode::ClientNoHealthyCopy);

    none();
    let mut service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    local.write_all(b"hello").await.unwrap();
    assert_eq!(service.receive_binary().await.unwrap(), b"hello");
    // The second refusal was not news.
    assert!(matches!(
        event(&mut port).await,
        Some(LocalPortEvent::Connected)
    ));
}

#[tokio::test]
async fn the_port_closes_when_the_caller_may_no_longer_use_it() {
    let api = FakeApi::new();
    let refuse = |status, code| api.reply("connectService", FakeResponse::problem(status, code));
    refuse(403, "client_port_closed");
    let Err(LocalPortError::Refused(error)) = LocalPort::open(api.client(), service(), 0).await
    else {
        panic!("expected a refusal");
    };
    assert_eq!(code(&error), ErrorCode::ClientPortClosed);

    let mut port = open(&api).await;
    let everywhere = TcpListener::bind("0.0.0.0:0").await.unwrap();
    for taken in [port.address(), everywhere.local_addr().unwrap()] {
        let opened = LocalPort::open(api.client(), service(), taken.port()).await;
        assert!(matches!(opened, Err(LocalPortError::Listen(_))), "{taken}");
    }

    // Access ends while connections are open. The API has told only one of
    // them so far, and all of them end with the port.
    let mut open = Vec::new();
    for _ in 0..2 {
        let stream = accept(&api);
        let mut local = TcpStream::connect(port.address()).await.unwrap();
        half(&stream, &mut local).await;
        open.push((stream, local));
    }
    open[0].0.problem(401, "unauthenticated");
    for (_, local) in &mut open {
        is_reset(local).await;
    }
    let Some(LocalPortEvent::Ended(error)) = event(&mut port).await else {
        panic!("expected the end");
    };
    assert_eq!(code(&error), ErrorCode::Unauthenticated);
    assert!(event(&mut port).await.is_none());
    assert!(TcpStream::connect(port.address()).await.is_err());
}

#[tokio::test]
async fn a_port_of_a_target_carries_a_few_connections_at_a_time_until_the_lease_ends() {
    let api = FakeApi::new();
    let ids = [1, 2, 3, 4].map(Uuid::from_u128);
    let key = Credentials::anonymous();
    let session = api
        .client()
        .capability_session(ids[0], ids[1], ids[2], ids[3], key);
    let channel = Uuid::from_u128(5);
    let target = || TargetPortAddress {
        session: session.clone(),
        channel,
        port: 3000,
        connections: Arc::new(Semaphore::new(1)),
    };
    let accept = || {
        let stream = api.accept_network();
        stream.open();
        stream.credit(1000);
        stream
    };
    let asked =
        json!({"channel": channel, "request": {"operation": "network.tunnel", "port": 3000}});

    // No program listens there yet.
    let checked = api.accept_network();
    checked.problem(502, "io");
    let mut port = LocalPort::open_target(target(), 0).await.unwrap();
    let waits = event(&mut port).await;
    assert!(matches!(waits, Some(LocalPortEvent::Waiting(_))));

    let mut first = accept();
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    local.write_all(b"one").await.unwrap();
    assert_eq!(first.receive().await, Some(asked.clone()));
    assert_eq!(first.receive_binary().await.unwrap(), b"one");
    // The second one waits until the first is done.
    let mut second = accept();
    let mut other = TcpStream::connect(port.address()).await.unwrap();
    other.write_all(b"two").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(second.try_receive(), None);
    // The target closes its side. The local program does not, and still the
    // place comes free.
    first.half_close();
    assert_eq!(local.read(&mut [0; 1]).await.unwrap(), 0);
    let closed = timeout(LIMIT, first.receive()).await.unwrap();
    assert_eq!(closed, Some(json!({"type": "close"})));
    assert_eq!(second.receive().await, Some(asked));
    assert_eq!(second.receive_binary().await.unwrap(), b"two");
    assert!(!port.ended());

    second.problem(410, "capability_lease_ended");
    is_reset(&mut other).await;
    loop {
        match event(&mut port).await {
            Some(LocalPortEvent::Connected) => {}
            Some(LocalPortEvent::Ended(error)) => {
                assert_eq!(code(&error), ErrorCode::CapabilityLeaseEnded);
                break;
            }
            other => panic!("expected the end, got {other:?}"),
        }
    }
    timeout(LIMIT, async {
        while !port.ended() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(TcpStream::connect(port.address()).await.is_err());

    // A port that was closed can be opened again at once.
    let mut wanted = 0;
    for _ in 0..3 {
        let _checked = accept();
        let port = LocalPort::open_target(target(), wanted).await.unwrap();
        wanted = port.address().port();
        port.close().await;
    }

    let lost = api.accept_network();
    lost.problem(503, "capability_channel_lost");
    let refused = LocalPort::open_target(target(), 0).await;
    let Err(LocalPortError::Refused(error)) = refused else {
        panic!("expected a refusal");
    };
    assert_eq!(code(&error), ErrorCode::CapabilityChannelLost);
}
