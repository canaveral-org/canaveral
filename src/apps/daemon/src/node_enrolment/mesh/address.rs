//! The address this node gives its peers for WireGuard.
use super::*;
use std::net::{Ipv4Addr, UdpSocket};

/// `mesh_advertise`: an address, or `auto` for the one this node has on its
/// path to control. Only `auto` follows a change of address.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Advertise {
    Fixed(SocketAddr),
    Auto,
}

impl std::str::FromStr for Advertise {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == "auto" {
            return Ok(Self::Auto);
        }
        text.parse()
            .map(Self::Fixed)
            .map_err(|_| "expected auto or an address and port")
    }
}

impl<'de> Deserialize<'de> for Advertise {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Finds this node's endpoint for each contact round and keeps the last one
/// while the node has no usable address, as during a DHCP renewal.
pub(super) struct Locator<F> {
    advertise: Advertise,
    port: u16,
    control: F,
    last: Option<SocketAddr>,
}

impl<F: Fn() -> Vec<SocketAddr>> Locator<F> {
    pub(super) fn new(advertise: Advertise, port: u16, control: F) -> Self {
        Self {
            advertise,
            port,
            control,
            last: None,
        }
    }

    pub(super) fn locate(&mut self) -> Option<SocketAddr> {
        let found = match self.advertise {
            Advertise::Fixed(endpoint) => Some(endpoint),
            Advertise::Auto => {
                local_address(&(self.control)()).map(|address| SocketAddr::new(address, self.port))
            }
        };
        if let Some(found) = found.filter(|found| Some(*found) != self.last) {
            if let Some(previous) = self.last {
                tracing::info!(
                    condition = "mesh_address_changed",
                    %previous,
                    address = %found,
                    "this node's address changed; telling its mesh peers"
                );
            }
            self.last = Some(found);
        }
        self.last
    }
}

/// The source address the kernel picks towards the first control node it has
/// a usable one for. Connecting a UDP socket sends nothing.
fn local_address(control: &[SocketAddr]) -> Option<IpAddr> {
    control.iter().find_map(|&control| {
        let any: IpAddr = match control {
            SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect(control).ok()?;
        let local = socket.local_addr().ok()?;
        valid_mesh_endpoint(local).then(|| local.ip())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn an_address_is_fixed_or_followed() {
        let fixed = "192.0.2.1:51820".parse().unwrap();
        assert_eq!("192.0.2.1:51820".parse(), Ok(Advertise::Fixed(fixed)));
        assert_eq!("auto".parse(), Ok(Advertise::Auto));
        assert!("192.0.2.1".parse::<Advertise>().is_err());
        assert_eq!(
            serde_json::from_str::<Advertise>("\"auto\"").unwrap(),
            Advertise::Auto
        );

        let mut locator = Locator::new(Advertise::Fixed(fixed), 1, Vec::new);
        assert_eq!(locator.locate(), Some(fixed));
    }

    #[test]
    fn a_control_node_takes_its_enrolment_address() {
        let config = |advertise| Config {
            advertise: Some(advertise),
            listen_port: 51830,
            interface: "cnvwg0".into(),
            socket: "mesh.sock".into(),
        };
        let enrolment = "192.0.2.1:9443".parse().unwrap();
        let resolved = config(Advertise::Auto).on_control(enrolment).unwrap();
        let expected = Advertise::Fixed("192.0.2.1:51830".parse().unwrap());
        assert_eq!(resolved.advertise, Some(expected));
        let unusable = "0.0.0.0:9443".parse().unwrap();
        let kept = config(expected).on_control(unusable).unwrap();
        assert_eq!(kept.advertise, Some(expected));
        for unusable in [unusable, "127.0.0.1:9443".parse().unwrap()] {
            assert!(config(Advertise::Auto).on_control(unusable).is_err());
        }
    }

    #[test]
    fn a_node_without_a_usable_address_keeps_its_last_one() {
        // Loopback is the one route every test machine has, and no peer can
        // use it. The last address stands in for one found earlier.
        let control = RefCell::new(vec!["127.0.0.1:9443".parse().unwrap()]);
        let mut locator = Locator::new(Advertise::Auto, 51820, || control.borrow().clone());
        assert_eq!(locator.locate(), None);
        let found = "192.0.2.7:51820".parse().ok();
        locator.last = found;
        assert_eq!(locator.locate(), found);
        control.borrow_mut().clear();
        assert_eq!(locator.locate(), found);
    }
}
