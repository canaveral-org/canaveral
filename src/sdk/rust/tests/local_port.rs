//! A service port on this computer: what a local program sees of it.

use canaveral_sdk::{
    testing::{FakeApi, FakeNetworkStream, FakeResponse},
    Error, ErrorCode, LocalPort, LocalPortError, LocalPortEvent, ServicePortAddress, Uuid,
};
use serde_json::json;
use std::{io::ErrorKind, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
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

    // Closing the port closes what still uses it.
    let _service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    let address = port.address();
    drop(port);
    let ended = timeout(LIMIT, local.read(&mut [0])).await.unwrap();
    assert!(matches!(ended, Ok(0) | Err(_)), "{ended:?}");
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn a_lost_copy_resets_the_connection_and_the_next_one_works() {
    let api = FakeApi::new();
    let port = open(&api).await;
    let service = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    service.send_binary(b"half an ans".to_vec());
    let mut part = [0; 11];
    timeout(LIMIT, local.read_exact(&mut part))
        .await
        .unwrap()
        .unwrap();
    service.problem(503, "client_copy_lost");
    // Not an ordinary end, which would make the part look like all of it.
    let ended = timeout(LIMIT, local.read(&mut part)).await.unwrap();
    assert_eq!(ended.unwrap_err().kind(), ErrorKind::ConnectionReset);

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
        )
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
    let taken = LocalPort::open(api.client(), service(), port.address().port()).await;
    assert!(matches!(taken, Err(LocalPortError::Listen(_))));

    // Access ends while a connection is open: that one and the port end.
    let stream = accept(&api);
    let mut local = TcpStream::connect(port.address()).await.unwrap();
    stream.problem(401, "unauthenticated");
    let ended = timeout(LIMIT, local.read(&mut [0])).await.unwrap();
    assert_eq!(ended.unwrap_err().kind(), ErrorKind::ConnectionReset);
    let Some(LocalPortEvent::Ended(error)) = event(&mut port).await else {
        panic!("expected the end");
    };
    assert_eq!(code(&error), ErrorCode::Unauthenticated);
    assert!(event(&mut port).await.is_none());
    assert!(TcpStream::connect(port.address()).await.is_err());
}
