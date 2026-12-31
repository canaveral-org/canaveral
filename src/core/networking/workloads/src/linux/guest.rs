//! The link of a virtual machine to its project network.
//!
//! An attachment gives a network namespace an interface with an address. A
//! machine has a network stack of its own, so the namespace steps aside: it
//! gives up the address and passes frames between the interface and a tap
//! device, which the hypervisor opens. The guest then holds the attachment's
//! address, and every rule of the host applies to it as to a container.
use super::{Linux, Names, NetNamespace, peer_name};
use crate::{AttachmentHandle, Error, ProjectNetworks, policy};
use std::net::Ipv4Addr;

const TAP: &str = "guest0";
const TABLE: &str = "guest";

/// What a guest has to be told to use its attachment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestLink {
    /// The tap device in the attachment's namespace.
    pub tap: String,
    pub mac: [u8; 6],
    pub address: Ipv4Addr,
    pub prefix: u8,
    /// The resolver, and the next hop for `routes`.
    pub gateway: Ipv4Addr,
    pub routes: Vec<(Ipv4Addr, u8)>,
}

impl ProjectNetworks<Linux> {
    /// Hand the attachment in `target` to a virtual machine. Call it once,
    /// before the hypervisor starts. It fails when the link exists.
    ///
    /// A guest can send any frame, which a container cannot. Only frames
    /// from its own two addresses leave the namespace.
    pub fn link_guest(
        &self,
        handle: AttachmentHandle,
        target: &NetNamespace,
    ) -> Result<GuestLink, Error> {
        let project = self
            .state
            .projects
            .get(&handle.network.project)
            .filter(|project| project.network == handle.network && !project.removed)
            .ok_or(Error::Engine)?;
        let endpoint = project
            .endpoints
            .get(&handle.attachment)
            .filter(|endpoint| endpoint.handle == handle)
            .ok_or(Error::Engine)?;
        let port = Names::new(self.state.root, handle.network).port(endpoint);
        let peer = peer_name(&port);
        let link = GuestLink {
            tap: TAP.into(),
            mac: mac(&port.mac)?,
            address: endpoint.address,
            prefix: project.subnet.prefix,
            gateway: project.subnet.gateway(),
            routes: policy::guest_routes(project.subnet, endpoint.spec.egress)
                .iter()
                .map(|route| destination(route))
                .collect::<Result<_, _>>()?,
        };
        let engine = &self.engine;
        // First, because it leaves a namespace without this attachment alone.
        engine.guest(target, &["-4", "addr", "flush", "dev", &peer])?;
        engine.guest(target, &["tuntap", "add", "dev", TAP, "mode", "tap"])?;
        engine.ipv4_only(Some(target), TAP)?;
        engine.guest_nft(target, &rules(&peer, &port.mac, endpoint.address))?;
        engine.guest(target, &["link", "set", "dev", TAP, "up"])?;
        Ok(link)
    }
}

impl Linux {
    fn guest_nft(&self, target: &NetNamespace, rules: &str) -> Result<(), Error> {
        target.identity()?;
        let access = format!("--net={}", target.proc_path());
        let nft = self.config.nft.path.to_str().ok_or(Error::Engine)?;
        self.config.nft.verify()?;
        self.config
            .nsenter
            .run(&[&access, "--", nft, "-f", "-"], Some(rules.as_bytes()))
            .map(drop)
    }
}

fn rules(peer: &str, mac: &str, address: Ipv4Addr) -> String {
    format!(
        r#"table netdev {TABLE} {{
  chain out {{
    type filter hook ingress device "{TAP}" priority 0; policy drop;
    ether saddr {mac} ip saddr {address} fwd to "{peer}"
    ether saddr {mac} arp saddr ether {mac} arp saddr ip {address} fwd to "{peer}"
  }}
  chain in {{
    type filter hook ingress device "{peer}" priority 0; policy drop;
    ether type {{ ip, arp }} fwd to "{TAP}"
  }}
}}
"#
    )
}

fn mac(text: &str) -> Result<[u8; 6], Error> {
    let bytes: Vec<u8> = text
        .split(':')
        .map(|byte| u8::from_str_radix(byte, 16))
        .collect::<Result<_, _>>()
        .map_err(|_| Error::Engine)?;
    bytes.try_into().map_err(|_| Error::Engine)
}

/// A route in the words of `ip`: a range, or `default`.
fn destination(route: &str) -> Result<(Ipv4Addr, u8), Error> {
    if route == "default" {
        return Ok((Ipv4Addr::UNSPECIFIED, 0));
    }
    let (base, prefix) = route.split_once('/').ok_or(Error::Engine)?;
    Ok((
        base.parse().map_err(|_| Error::Engine)?,
        prefix.parse().map_err(|_| Error::Engine)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_gets_the_routes_and_the_hardware_address_of_its_port() {
        assert_eq!(mac("02:0a:ff:00:10:9c").unwrap(), [2, 10, 255, 0, 16, 156]);
        assert!(mac("02:0a:ff:00:10").is_err());
        assert_eq!(
            destination("10.128.0.0/20").unwrap(),
            (Ipv4Addr::new(10, 128, 0, 0), 20)
        );
        assert_eq!(destination("default").unwrap(), (Ipv4Addr::UNSPECIFIED, 0));
        assert!(destination("10.128.0.0").is_err());
    }
}
