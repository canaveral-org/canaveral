//! A fair order for sockets that still have to say which hostname they want.

use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Weak},
};

/// Half of all places, so that one silent client leaves room for the others.
const PLACES_PER_CLIENT: usize = super::MAX_PENDING / 2;
/// Sockets of clients that already hold all their places.
pub(in crate::ingress) const MAX_WAITING: usize = 256;

/// A client holds a place until this is dropped.
pub(in crate::ingress) struct Place {
    _held: Arc<()>,
}

pub(super) struct Turns<T> {
    held: Vec<(IpAddr, Weak<()>)>,
    waiting: VecDeque<(IpAddr, T)>,
}

impl<T> Default for Turns<T> {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            waiting: VecDeque::new(),
        }
    }
}

/// An IPv6 client has a whole /64 to connect from.
fn client(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(address) => {
            IpAddr::V6(Ipv6Addr::from_bits(address.to_bits() & (u128::MAX << 64)))
        }
        address @ IpAddr::V4(_) => address,
    }
}

impl<T> Turns<T> {
    /// Returns false, and drops `item`, if too many wait.
    pub(super) fn push(&mut self, address: IpAddr, item: T) -> bool {
        let client = client(address);
        if self.waiting.len() >= MAX_WAITING && !self.has_place(client) {
            return false;
        }
        self.waiting.push_back((client, item));
        true
    }

    /// The first item whose client has a place left.
    pub(super) fn take(&mut self) -> Option<(T, Place)> {
        self.held.retain(|(_, place)| place.strong_count() > 0);
        let index = self
            .waiting
            .iter()
            .position(|(client, _)| self.has_place(*client))?;
        let (client, item) = self.waiting.remove(index)?;
        let place = Arc::new(());
        self.held.push((client, Arc::downgrade(&place)));
        Some((item, Place { _held: place }))
    }

    pub(super) fn clear(&mut self) {
        self.waiting.clear();
    }

    fn has_place(&self, client: IpAddr) -> bool {
        self.held
            .iter()
            .filter(|(holder, place)| *holder == client && place.strong_count() > 0)
            .count()
            < PLACES_PER_CLIENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_silent_client_leaves_places_for_others() {
        let mut turns = Turns::default();
        let silent = address("192.0.2.1");
        let mut held = Vec::new();
        for number in 0..PLACES_PER_CLIENT + MAX_WAITING {
            assert!(turns.push(silent, number));
            held.extend(turns.take());
        }
        assert_eq!(held.len(), PLACES_PER_CLIENT);
        // Its next socket is refused. Another client still gets in at once.
        assert!(!turns.push(silent, 0));
        assert!(turns.push(address("192.0.2.2"), 1000));
        let (visitor, _place) = turns.take().unwrap();
        assert_eq!(visitor, 1000);
        assert!(turns.take().is_none());
        // A freed place goes to the one that waited longest.
        held.remove(0);
        assert_eq!(turns.take().unwrap().0, PLACES_PER_CLIENT);
        turns.clear();
        held.clear();
        assert!(turns.take().is_none());
    }

    #[test]
    fn a_client_is_its_ipv4_address_or_its_ipv6_network() {
        assert_eq!(client(address("::ffff:192.0.2.1")), address("192.0.2.1"));
        assert_eq!(
            client(address("2001:db8:1:2:3:4:5:6")),
            client(address("2001:db8:1:2::1"))
        );
        assert_ne!(
            client(address("2001:db8:1:2::1")),
            client(address("2001:db8:1:3::1"))
        );
    }
}
