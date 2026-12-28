//! Tells at once when something on the machine changes that can lead the
//! internet link's packets elsewhere: a card, an address, a route, a routing
//! rule, forwarding or a firewall rule. It says that something changed, never
//! what: the check reads everything anew.

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{self, netlink, AddressFamily, RecvFlags, SocketFlags, SocketType};
use std::io;
use std::os::fd::OwnedFd;
use std::time::Duration;

/// The kernel numbers its multicast groups from one.
const fn group(number: u32) -> u32 {
    1 << (number - 1)
}
/// Cards, IPv4 addresses, routes and routing rules, and forwarding.
const ROUTING: u32 = group(1) | group(5) | group(7) | group(8) | group(24);
const NFTABLES: u32 = group(7);

pub struct InternetChanges([OwnedFd; 2]);

impl InternetChanges {
    /// Listen in the network namespace of the calling thread.
    pub fn listen() -> io::Result<Self> {
        let listen = |protocol, groups| -> io::Result<OwnedFd> {
            let socket = net::socket_with(
                AddressFamily::NETLINK,
                SocketType::RAW,
                SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
                protocol,
            )?;
            net::bind(&socket, &netlink::SocketAddrNetlink::new(0, groups))?;
            Ok(socket)
        };
        Ok(Self([
            // Routing has protocol number zero.
            listen(None, ROUTING)?,
            listen(Some(netlink::NETFILTER), NFTABLES)?,
        ]))
    }

    /// Whether something changed since the last call, waiting for it at most
    /// this long. A check that follows sees every change reported here, and a
    /// change during that check is reported by the next call.
    pub fn wait(&self, limit: Duration) -> io::Result<bool> {
        let mut ready = self.0.each_ref().map(|fd| PollFd::new(fd, PollFlags::IN));
        let limit = Timespec::try_from(limit).map_err(|_| io::ErrorKind::InvalidInput)?;
        match poll(&mut ready, Some(&limit)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => return Ok(false),
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
        for socket in &self.0 {
            loop {
                // What does not fit is cut off: only the arrival counts.
                match net::recv(socket, &mut [0; 64], RecvFlags::empty()) {
                    // The kernel dropped notices it had no room for.
                    Ok(_) | Err(rustix::io::Errno::NOBUFS | rustix::io::Errno::INTR) => {}
                    Err(rustix::io::Errno::AGAIN) => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(true)
    }
}
