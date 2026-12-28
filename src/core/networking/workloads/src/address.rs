use std::net::Ipv4Addr;

/// Ranges no workload reaches through an uplink.
pub(crate) const INTERNAL: &str = "0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.0.0.0/24, 192.168.0.0/16, 198.18.0.0/15, 224.0.0.0/3";

pub(crate) fn public(address: Ipv4Addr) -> bool {
    !INTERNAL.split(", ").any(|entry| {
        let (network, prefix) = entry.split_once('/').expect("CIDR");
        let network = u32::from(network.parse::<Ipv4Addr>().expect("IPv4"));
        let prefix: u32 = prefix.parse().expect("prefix length");
        (u32::from(address) ^ network) >> (32 - prefix) == 0
    })
}
