//! Service ports that the Console opens on this computer, with real local
//! connections and a fake API.

mod common;

use std::{
    cell::Cell,
    io::{ErrorKind, Read as _, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    rc::Rc,
    thread,
    time::Duration,
};

use canaveral_console::{
    api::{LocalPortState, LocalPorts, Place, close_local_port, open_local_port},
    model::{errors, session::Session},
};
use canaveral_sdk::{
    ErrorCode, Uuid,
    testing::{FakeNetworkStream, FakeResponse},
};
use common::{Fixture, open, settle, state};
use gpui_kit::TestAppContext;

const SERVICE: Place = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));

/// The Console with Ada Example signed in.
async fn signed_in(cx: &mut TestAppContext) -> Fixture {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    open(cx, fixture.connection()).await;
    settle(cx);
    assert!(matches!(state(cx), Session::SignedIn(_)));
    fixture
}

fn port(cx: &mut TestAppContext) -> Option<LocalPortState> {
    cx.update(|cx| {
        LocalPorts::global(cx)
            .read(cx)
            .state(SERVICE, "http")
            .cloned()
    })
}

/// The next connection to the service, which the API accepts.
fn accept(fixture: &Fixture) -> FakeNetworkStream {
    let stream = fixture.api.accept_service_connection();
    stream.open();
    stream.credit(1000);
    stream
}

fn refuse(fixture: &Fixture, status: u16, code: &str) {
    fixture
        .api
        .reply("connectService", FakeResponse::problem(status, code));
}

/// Opens the port, which the API lets the person use.
fn open_port(cx: &mut TestAppContext, fixture: &Fixture, number: u16) -> SocketAddr {
    let _checked = accept(fixture);
    cx.update(|cx| open_local_port(SERVICE, "http", number, cx))
        .unwrap();
    assert_eq!(port(cx), Some(LocalPortState::Opening));
    settle(cx);
    let Some(LocalPortState::Open {
        address,
        waiting: None,
    }) = port(cx)
    else {
        panic!("not open: {:?}", port(cx));
    };
    assert!(address.ip().is_loopback());
    address
}

/// Waits for what the port's own task reports: no request is out then, so
/// [`settle`] does not wait for it.
fn wait(cx: &mut TestAppContext, done: impl Fn(Option<LocalPortState>) -> bool) {
    for _ in 0..5_000 {
        cx.run_until_parked();
        if done(port(cx)) {
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("still {:?}", port(cx));
}

fn is_closed(address: SocketAddr) -> bool {
    (0..5_000).any(|_| {
        thread::sleep(Duration::from_millis(1));
        TcpStream::connect(address).is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
    })
}

/// Lets the Console look for changes by other programs.
fn poll(cx: &mut TestAppContext) {
    settle(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    settle(cx);
}

#[gpui_kit::test]
async fn an_open_port_reaches_the_service_until_it_is_closed(cx: &mut TestAppContext) {
    let fixture = signed_in(cx).await;
    // Another program has the service's own number.
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = other.local_addr().unwrap().port();
    let address = open_port(cx, &fixture, taken);
    assert_ne!(address.port(), taken);

    let mut service = accept(&fixture);
    let mut local = TcpStream::connect(address).unwrap();
    let limit = Some(Duration::from_secs(10));
    local.set_read_timeout(limit).unwrap();
    local.write_all(b"question").unwrap();
    assert_eq!(service.receive_binary().await.unwrap(), b"question");
    service.send_binary(b"answer".to_vec());
    let mut answer = [0; 6];
    local.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"answer");

    // Opening it once more changes nothing.
    cx.update(|cx| open_local_port(SERVICE, "http", taken, cx))
        .unwrap();
    assert!(matches!(
        port(cx),
        Some(LocalPortState::Open { address: same, .. }) if same == address
    ));

    cx.update(|cx| close_local_port(SERVICE, "http", cx));
    assert_eq!(port(cx), None);
    // The closed port goes away when GPUI runs next.
    cx.run_until_parked();
    let ended = local.read_exact(&mut [0]).unwrap_err();
    assert_eq!(ended.kind(), ErrorKind::ConnectionReset);
    assert!(is_closed(address));

    // Its own number is free now.
    drop(other);
    assert_eq!(open_port(cx, &fixture, taken).port(), taken);
}

#[gpui_kit::test]
async fn a_port_says_why_it_waits_and_why_it_closed(cx: &mut TestAppContext) {
    let fixture = signed_in(cx).await;
    refuse(&fixture, 403, "client_port_closed");
    cx.update(|cx| open_local_port(SERVICE, "http", 80, cx))
        .unwrap();
    settle(cx);
    let closed = LocalPortState::Closed(errors::code(&ErrorCode::ClientPortClosed));
    assert_eq!(port(cx), Some(closed.clone()));

    // Opening it again tries again.
    let address = open_port(cx, &fixture, 80);
    refuse(&fixture, 503, "client_no_healthy_copy");
    let service = accept(&fixture);
    // Both changes may come in one go, so every state is kept.
    let waited = Rc::new(Cell::new(false));
    let why = errors::code(&ErrorCode::ClientNoHealthyCopy);
    cx.update(|cx| {
        let waited = waited.clone();
        cx.observe(&LocalPorts::global(cx), move |ports, cx| {
            if let Some(LocalPortState::Open {
                waiting: Some(told),
                ..
            }) = ports.read(cx).state(SERVICE, "http")
            {
                assert_eq!(*told, why);
                waited.set(true);
            }
        })
        .detach();
    });
    let _local = TcpStream::connect(address).unwrap();
    wait(cx, |state| {
        waited.get() && matches!(state, Some(LocalPortState::Open { waiting: None, .. }))
    });

    service.problem(403, "client_port_closed");
    wait(cx, |state| state == Some(closed.clone()));
    assert!(is_closed(address));
    assert!(matches!(state(cx), Session::SignedIn(_)));
}

#[gpui_kit::test]
async fn ports_close_when_the_person_signs_out(cx: &mut TestAppContext) {
    let fixture = signed_in(cx).await;
    let address = open_port(cx, &fixture, 80);

    // Another program adds a profile. The same person goes on.
    fixture.answer_me();
    fixture.save_profile("lab", "https://lab.example");
    poll(cx);
    assert!(matches!(state(cx), Session::SignedIn(_)));
    assert!(matches!(port(cx), Some(LocalPortState::Open { .. })));
    let _again = accept(&fixture);
    assert!(TcpStream::connect(address).is_ok());

    // `canaveral logout` in a terminal.
    let origin = fixture.api.client().origin().clone();
    let credentials = fixture.store.load(&origin).unwrap();
    assert!(fixture.store.forget(&credentials).unwrap());
    poll(cx);
    assert!(matches!(state(cx), Session::SignedOut(_)));
    assert_eq!(port(cx), None);
    assert!(is_closed(address));
    let refused = cx.update(|cx| open_local_port(SERVICE, "http", 80, cx));
    assert_eq!(refused, Err(errors::NOT_SIGNED_IN));
}

#[gpui_kit::test]
async fn ports_close_with_the_sign_in_that_opened_them(cx: &mut TestAppContext) {
    let fixture = signed_in(cx).await;
    let address = open_port(cx, &fixture, 80);

    // The installation does not answer for a while. The same sign-in goes on.
    let away = || FakeResponse::problem(503, "unavailable");
    fixture.api.reply("getMe", away());
    cx.executor().advance_clock(Duration::from_secs(15));
    settle(cx);
    assert!(matches!(state(cx), Session::ConnectionLost(_)));
    assert!(matches!(port(cx), Some(LocalPortState::Open { .. })));

    // Somebody signs in, maybe somebody else. The port closes before the
    // installation says who.
    let answer = fixture.api.reply_later("getMe");
    fixture.save_session_for(fixture.api.client().origin());
    settle(cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |state| state.is_none());
    assert_eq!(state(cx), Session::Connecting);
    answer.send(away());
    settle(cx);
    assert!(matches!(state(cx), Session::ConnectionLost(_)));
    assert_eq!(port(cx), None);
    assert!(is_closed(address));
}

#[gpui_kit::test]
async fn a_port_that_hears_of_the_end_of_the_session_ends_it(cx: &mut TestAppContext) {
    let fixture = signed_in(cx).await;
    let address = open_port(cx, &fixture, 80);
    refuse(&fixture, 401, "unauthenticated");
    // The port may reset the connection before this returns.
    let _local = TcpStream::connect(address);
    wait(cx, |state| state.is_none());
    assert_eq!(state(cx), Session::Expired);
    assert!(is_closed(address));
}
