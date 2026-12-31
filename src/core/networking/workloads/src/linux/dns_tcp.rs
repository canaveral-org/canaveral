use crate::forwarder::{FORWARD_WINDOW, Pending};
use crate::{AttachmentHandle, resolver::MAX_QUERY};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Connections one attachment may hold: the number the kernel admits per
/// source, so a connection the kernel allowed is never discarded here.
const CLIENT_CONNECTIONS: usize = crate::policy::DNS_CONNECTIONS;
/// One in-flight frame per connection, with every attachment the controller
/// can admit able to hold its share. A single querier cannot occupy the
/// other queriers' slots.
const NETWORK_CONNECTIONS: usize = CLIENT_CONNECTIONS * crate::MAX_ENDPOINTS;
const ACCEPT_PER_POLL: usize = 8;
const TIMEOUT: Duration = Duration::from_millis(500);

/// What the resolver has for one query over TCP.
pub(crate) enum Answer {
    Reply(Vec<u8>),
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only Linux makes it")
    )]
    /// A public resolver was asked. The connection waits for its answer.
    Later(Pending),
}

pub(crate) struct Listener {
    socket: TcpListener,
    active: Vec<Connection>,
}

struct Connection {
    stream: TcpStream,
    source: Ipv4Addr,
    client: AttachmentHandle,
    since: Instant,
    buffer: [u8; 2 + MAX_QUERY],
    used: usize,
    pending: Option<Pending>,
}

impl Listener {
    pub(crate) fn bind(address: SocketAddrV4) -> io::Result<Self> {
        let socket = TcpListener::bind(address)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            active: Vec::new(),
        })
    }

    pub(crate) fn poll(
        &mut self,
        mut authenticate: impl FnMut(Ipv4Addr) -> Option<AttachmentHandle>,
        mut lookup: impl FnMut(AttachmentHandle, Ipv4Addr, &[u8]) -> Option<Answer>,
    ) -> usize {
        let now = Instant::now();
        let mut served = 0;
        self.active.retain_mut(|connection| {
            let timeout = match connection.pending {
                Some(_) => FORWARD_WINDOW,
                None => TIMEOUT,
            };
            if now.duration_since(connection.since) >= timeout
                || authenticate(connection.source) != Some(connection.client)
            {
                return false;
            }
            let (client, source) = (connection.client, connection.source);
            if let Some(pending) = &connection.pending {
                let Some(reply) = pending.poll(&connection.buffer[2..connection.used]) else {
                    return true;
                };
                served += usize::from(connection.send(&reply));
                return false;
            }
            match connection.receive() {
                Ok(Some(query)) => {
                    let reply = match lookup(client, source, query) {
                        Some(Answer::Reply(reply)) => reply,
                        Some(Answer::Later(pending)) => {
                            connection.pending = Some(pending);
                            connection.since = now;
                            return true;
                        }
                        None => return false,
                    };
                    served += usize::from(connection.send(&reply));
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        });
        for _ in 0..ACCEPT_PER_POLL {
            let Ok((stream, address)) = self.socket.accept() else {
                break;
            };
            let SocketAddr::V4(address) = address else {
                continue;
            };
            let source = *address.ip();
            let Some(client) = authenticate(source) else {
                continue;
            };
            if self.active.len() == NETWORK_CONNECTIONS
                || self
                    .active
                    .iter()
                    .filter(|entry| entry.client == client)
                    .count()
                    >= CLIENT_CONNECTIONS
                || stream.set_nonblocking(true).is_err()
            {
                continue;
            }
            self.active.push(Connection {
                stream,
                source,
                client,
                since: now,
                buffer: [0; 2 + MAX_QUERY],
                used: 0,
                pending: None,
            });
        }
        served
    }
}

impl Connection {
    /// A partial write closes the connection. A later poll never completes a
    /// response based on stale evidence.
    fn send(&mut self, reply: &[u8]) -> bool {
        let Ok(length) = u16::try_from(reply.len()) else {
            return false;
        };
        let frame = [&length.to_be_bytes(), reply].concat();
        self.stream
            .write(&frame)
            .is_ok_and(|written| written == frame.len())
    }

    fn receive(&mut self) -> io::Result<Option<&[u8]>> {
        match self.stream.read(&mut self.buffer[self.used..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => self.used += read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        }
        if self.used < 2 {
            return Ok(None);
        }
        let length = usize::from(u16::from_be_bytes([self.buffer[0], self.buffer[1]]));
        if length == 0 || length > MAX_QUERY || self.used > 2 + length {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((self.used == 2 + length).then(|| &self.buffer[2..2 + length]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Network;
    use std::num::NonZeroU64;
    use uuid::Uuid;

    fn handle(number: u128) -> AttachmentHandle {
        let id = Uuid::from_u128(number);
        AttachmentHandle {
            network: Network {
                project: Uuid::from_u128(1).try_into().unwrap(),
                generation: NonZeroU64::MIN,
            },
            attachment: id.try_into().unwrap(),
            assignment: id.try_into().unwrap(),
            token: id,
        }
    }

    /// Every connection the kernel admits from one source is served; the
    /// kernel refuses the next, so the resolver does too.
    #[test]
    fn serves_every_connection_the_kernel_admits_from_one_client() {
        let mut listener = Listener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.socket.local_addr().unwrap();
        let client = handle(2);
        let streams: Vec<_> = (0..=CLIENT_CONNECTIONS)
            .map(|index| {
                let mut stream = TcpStream::connect(address).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let query = [0xab, u8::try_from(index).unwrap(), 1, 0, 0, 1];
                let mut frame = (query.len() as u16).to_be_bytes().to_vec();
                frame.extend_from_slice(&query);
                stream.write_all(&frame).unwrap();
                stream
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut served = 0;
        while served < CLIENT_CONNECTIONS && Instant::now() < deadline {
            served += listener.poll(
                |source| (source == Ipv4Addr::LOCALHOST).then_some(client),
                |handle, _, query| (handle == client).then(|| Answer::Reply(query.to_vec())),
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(served, CLIENT_CONNECTIONS);
        let mut streams = streams.into_iter();
        for index in 0..CLIENT_CONNECTIONS {
            let mut reply = [0; 8];
            streams.next().unwrap().read_exact(&mut reply).unwrap();
            assert_eq!(reply[..4], [0, 6, 0xab, u8::try_from(index).unwrap()]);
        }
        // The connection over the client's share was closed unanswered.
        let mut extra = [0; 1];
        assert!(
            streams
                .next()
                .unwrap()
                .read(&mut extra)
                .map_or(true, |read| read == 0)
        );
    }
}
