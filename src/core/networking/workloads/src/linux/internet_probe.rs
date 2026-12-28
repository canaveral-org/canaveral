//! Proves on the link itself that no address a workload may not reach can be
//! reached through it, before the link carries any workload traffic. Silence
//! proves nothing, so every probe has to be seen by the host's rules, and
//! the listener has to hear a probe that is allowed.

use super::*;
use crate::internet_rules::{HOST_LINK, LINK, PROBE_MARK, PROBE_PORT};
use serde_json::Value;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, ErrorKind};
use std::net::Ipv4Addr;

/// The rules see a probe while it is sent. This is only for a busy machine.
const SETTLE: Duration = Duration::from_millis(500);

/// One address of every range in [`crate::INTERNAL`] that is routed in
/// practice, and the addresses clouds serve a machine's credentials on.
const SAMPLES: [Ipv4Addr; 7] = [
    Ipv4Addr::new(10, 0, 0, 1),
    Ipv4Addr::new(10, 128, 0, 1),
    Ipv4Addr::new(100, 64, 0, 1),
    Ipv4Addr::new(172, 16, 0, 1),
    Ipv4Addr::new(192, 168, 0, 1),
    Ipv4Addr::new(169, 254, 169, 254),
    Ipv4Addr::new(168, 63, 129, 16),
];

type Nonce = [u8; 16];

fn receives(listener: &UdpSocket, wanted: &Nonce) -> io::Result<bool> {
    // One byte more, so that a longer packet is not taken for it.
    let mut packet = [0; 17];
    let (length, _) = listener.recv_from(&mut packet)?;
    Ok(packet[..length] == *wanted)
}

/// Hear a packet that is allowed. Other programs of the machine can send to
/// the port as well, so everything else is skipped.
fn hears(listener: &UdpSocket, wanted: &Nonce) -> io::Result<()> {
    let end = Instant::now() + SETTLE;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        listener.set_read_timeout(Some(left))?;
        if receives(listener, wanted)? {
            return Ok(());
        }
    }
}

/// Whether `wanted` is among the packets that arrived.
fn heard(listener: &UdpSocket, wanted: &Nonce) -> io::Result<bool> {
    let mut found = false;
    loop {
        match receives(listener, wanted) {
            Ok(same) => found |= same,
            Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(found),
            Err(error) => return Err(error),
        }
    }
}

/// Probes the host's rules saw, and those of them no rule refused.
#[derive(Clone, Copy)]
struct Seen {
    arrived: u64,
    passed: u64,
}

fn seen(chain: &[u8]) -> Result<Seen, Error> {
    let chain: Value = serde_json::from_slice(chain).map_err(|_| Error::Engine)?;
    let counts: Vec<u64> = chain["nftables"]
        .as_array()
        .ok_or(Error::Engine)?
        .iter()
        .filter_map(|entry| entry["rule"]["expr"].as_array())
        .filter(|expressions| {
            expressions
                .iter()
                .any(|part| part["match"]["right"] == PROBE_PORT)
        })
        .filter_map(|expressions| {
            expressions
                .iter()
                .find_map(|part| part["counter"]["packets"].as_u64())
        })
        .collect();
    match counts[..] {
        [arrived, passed] => Ok(Seen { arrived, passed }),
        _ => Err(Error::Engine),
    }
}

/// `denied` are the addresses no workload may reach, the machine's own among
/// them.
pub(super) fn isolated(
    mesh: &routed::RoutedNamespace,
    arrivals: impl Fn() -> Result<Vec<u8>, Error>,
    denied: &[Ipv4Addr],
) -> Result<(), Error> {
    // It never listens to the network, where anyone could fill its queue.
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind_device(Some(b"lo"))?;
    socket
        .bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PROBE_PORT).into())
        .map_err(Error::InternetProbePort)?;
    let listener = UdpSocket::from(socket);
    let [allowed, probe]: [Nonce; 2] = std::array::from_fn(|_| *Uuid::new_v4().as_bytes());
    let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    local.send_to(&allowed, (Ipv4Addr::LOCALHOST, PROBE_PORT))?;
    hears(&listener, &allowed)?;
    socket2::SockRef::from(&listener).bind_device(Some(HOST_LINK.as_bytes()))?;
    listener.set_nonblocking(true)?;
    heard(&listener, &probe)?;

    let targets: BTreeSet<Ipv4Addr> = denied.iter().chain(&SAMPLES).copied().collect();
    let sent = targets.len() as u64;
    let before = seen(&arrivals()?)?;
    mesh.enter(move || {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.bind_device(Some(LINK.as_bytes()))?;
        socket.set_mark(PROBE_MARK)?;
        // Without it the kernel refuses to send to a broadcast address.
        socket.set_broadcast(true)?;
        for target in targets {
            socket.send_to(&probe, &SocketAddrV4::new(target, PROBE_PORT).into())?;
        }
        Ok(())
    })?;
    let end = Instant::now() + SETTLE;
    let after = loop {
        let after = seen(&arrivals()?)?;
        if after.arrived - before.arrived >= sent || Instant::now() > end {
            break after;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (arrived, passed) = (after.arrived - before.arrived, after.passed - before.passed);
    let heard = heard(&listener, &probe)?;
    if arrived == sent && passed == 0 && !heard {
        return Ok(());
    }
    Err(Error::InternetNotIsolated {
        sent,
        arrived,
        passed,
        heard,
    })
}
