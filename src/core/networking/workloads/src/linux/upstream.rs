//! The exchange with the public resolvers. On a routed host it happens in
//! the mesh namespace, on sockets bound to the internet link. There is no
//! other way to a resolver: without the link a query fails, and the
//! machine's own resolver is never asked.

use super::NetNamespace;
use crate::resolver::{fit, matching_response};
use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::fd::AsFd;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// One resolver gets this long before the next one is asked.
const ATTEMPT: Duration = Duration::from_secs(1);
/// All of them together stay within [`crate::forwarder::FORWARD_WINDOW`].
pub(crate) const MAX_RESOLVERS: usize = 3;
/// The longest answer over TCP. It has to fit a socket buffer in one write.
const MAX_ANSWER: usize = 16 * 1024;

#[derive(Clone, Default)]
pub(crate) struct Upstream {
    pub(crate) resolvers: Arc<RwLock<Vec<SocketAddrV4>>>,
    /// The namespace and link to use instead of the caller's own namespace.
    pub(crate) link: Option<(Arc<NetNamespace>, &'static str)>,
}

impl Upstream {
    pub(crate) fn available(&self) -> bool {
        self.resolvers
            .read()
            .is_ok_and(|resolvers| !resolvers.is_empty())
    }

    /// Ask the resolvers in order until one answers. Only on a thread that
    /// ends afterwards: it stays in the link's namespace.
    pub(crate) fn exchange(&self, query: &[u8], tcp: bool) -> Option<Vec<u8>> {
        let resolvers = self.resolvers.read().ok()?.clone();
        if let Some((namespace, _)) = &self.link {
            move_into_link_name_space(namespace.0.as_fd(), Some(LinkNameSpaceType::Network))
                .ok()?;
        }
        let mut refused = None;
        for resolver in resolvers {
            let answer = if tcp {
                self.ask_tcp(resolver, query)
            } else {
                self.ask_udp(resolver, query)
            };
            match answer {
                // SERVFAIL and REFUSED: another resolver may know better.
                Ok(answer) if matches!(answer[3] & 15, 2 | 5) => refused = Some(answer),
                Ok(answer) => return Some(answer),
                Err(_) => {}
            }
        }
        refused
    }

    fn socket(&self, kind: Type, protocol: Protocol) -> io::Result<Socket> {
        let socket = Socket::new(Domain::IPV4, kind, Some(protocol))?;
        if let Some((_, link)) = &self.link {
            socket.bind_device(Some(link.as_bytes()))?;
        }
        Ok(socket)
    }

    fn ask_udp(&self, resolver: SocketAddrV4, query: &[u8]) -> io::Result<Vec<u8>> {
        let socket = self.socket(Type::DGRAM, Protocol::UDP)?;
        // A port of its own for every query is part of what makes an answer
        // hard to forge.
        socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())?;
        socket.connect(&resolver.into())?;
        let socket = UdpSocket::from(socket);
        socket.send(query)?;
        let end = Instant::now() + ATTEMPT;
        let mut answer = [0; 4096];
        loop {
            socket.set_read_timeout(Some(remaining(end)?))?;
            let length = socket.recv(&mut answer)?;
            if matching_response(query, &answer[..length]) {
                return Ok(fit(query, &answer[..length]));
            }
        }
    }

    fn ask_tcp(&self, resolver: SocketAddrV4, query: &[u8]) -> io::Result<Vec<u8>> {
        let end = Instant::now() + ATTEMPT;
        let socket = self.socket(Type::STREAM, Protocol::TCP)?;
        socket.connect_timeout(&resolver.into(), ATTEMPT)?;
        let mut stream = TcpStream::from(socket);
        stream.set_write_timeout(Some(remaining(end)?))?;
        let length = u16::try_from(query.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        stream.write_all(&[&length.to_be_bytes(), query].concat())?;
        let mut length = [0; 2];
        receive(&mut stream, &mut length, end)?;
        let length = usize::from(u16::from_be_bytes(length));
        if length > MAX_ANSWER {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut answer = vec![0; length];
        receive(&mut stream, &mut answer, end)?;
        if matching_response(query, &answer) {
            Ok(answer)
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
}

/// `read_exact` with one deadline for all of it.
fn receive(stream: &mut TcpStream, mut buffer: &mut [u8], end: Instant) -> io::Result<()> {
    while !buffer.is_empty() {
        stream.set_read_timeout(Some(remaining(end)?))?;
        let read = stream.read(buffer)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer = &mut buffer[read..];
    }
    Ok(())
}

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}
