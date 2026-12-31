use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Mutex;

// Stay below the default ephemeral port ranges on Linux and macOS.
const FIRST_PORT: u16 = 20_000;
const END_PORT: u16 = 30_000;
const MAX_ATTEMPTS: usize = 128;
// Two processes with neighbouring ids start in different blocks.
const BLOCK: u32 = 64;

// The daemon must bind its own socket and reuse the endpoint on restart.
// Keep sibling fixtures off that port even while no listener is open. The
// UDP socket on the same number keeps other test processes off it too: they
// can run this suite at the same moment, and the daemon only uses TCP there.
static ISSUED: Mutex<BTreeMap<u16, UdpSocket>> = Mutex::new(BTreeMap::new());

pub(super) fn reserve<const N: usize>() -> [TcpListener; N] {
    let offset = std::process::id().wrapping_mul(BLOCK) % u32::from(END_PORT - FIRST_PORT);
    reserve_from(FIRST_PORT + offset as u16)
}

fn free<T>(bound: io::Result<T>, port: u16) -> Option<T> {
    match bound {
        Ok(socket) => Some(socket),
        Err(error) if error.kind() == ErrorKind::AddrInUse => None,
        Err(error) => panic!("could not reserve voter port 127.0.0.1:{port}: {error}"),
    }
}

fn reserve_from<const N: usize>(start: u16) -> [TcpListener; N] {
    let mut issued = ISSUED.lock().unwrap();
    // This process's own ports say nothing about how busy the range is.
    let mut candidates = (start..END_PORT)
        .chain(FIRST_PORT..start)
        .filter(|port| !issued.contains_key(port))
        .collect::<Vec<_>>()
        .into_iter()
        .take(MAX_ATTEMPTS);

    std::array::from_fn(|_| {
        candidates
            .find_map(|port| {
                let address = (Ipv4Addr::LOCALHOST, port);
                let mark = free(UdpSocket::bind(address), port)?;
                let listener = free(TcpListener::bind(address), port)?;
                issued.insert(port, mark);
                Some(listener)
            })
            .expect("could not reserve voter ports within 128 attempts")
    })
}

/// Binds `address` as a daemon does. A program that does not know the marks
/// can hold it; then the caller needs another port.
fn bind_as_daemon(address: SocketAddr) -> Option<TcpListener> {
    free(TcpListener::bind(address), address.port())
}

#[test]
fn replication_bindings_stay_reserved_across_daemon_restarts() {
    let restarted = (0..MAX_ATTEMPTS).any(|_| {
        let address = super::replication_address();
        assert!(address.ip().is_loopback());
        assert!((FIRST_PORT..END_PORT).contains(&address.port()));

        // Both the probe and the first daemon have released the socket. The
        // restarted daemon still needs the exact endpoint it persisted.
        let Some(first) = bind_as_daemon(address) else {
            return false;
        };
        drop(first);
        let others = reserve_from::<3>(address.port());
        assert!(
            others
                .iter()
                .all(|other| other.local_addr().unwrap() != address)
        );
        bind_as_daemon(address).is_some()
    });
    assert!(restarted, "other programs held every reserved port");
}

#[test]
fn reservations_skip_busy_ports() {
    let [busy] = reserve_from(FIRST_PORT);
    let busy_addr = busy.local_addr().unwrap();
    // Simulate an unrelated listener. Only bind can report that it is busy.
    assert!(ISSUED.lock().unwrap().remove(&busy_addr.port()).is_some());

    let listeners = reserve_from(busy_addr.port());
    let [first, second, third] = listeners.map(|listener| listener.local_addr().unwrap());

    assert!(![first, second, third].contains(&busy_addr));
    assert_ne!(first, second);
    assert_ne!(first, third);
    assert_ne!(second, third);
}

#[test]
fn reservations_skip_ports_of_other_test_processes() {
    let [listener] = reserve_from(FIRST_PORT);
    let address = listener.local_addr().unwrap();
    // Another process issued this port and its daemon is between two starts:
    // nothing listens there, and only its mark says that the port is taken.
    let mark = ISSUED.lock().unwrap().remove(&address.port()).unwrap();
    drop(listener);

    let [other] = reserve_from(address.port());
    assert_ne!(other.local_addr().unwrap(), address);
    drop(mark);
}
