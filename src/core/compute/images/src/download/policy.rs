//! Where a download may go, and how fast.

use super::DownloadError;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Url;
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

const MAX_REFUSED_HOSTS: usize = 16;

/// Limits that every download of one `Downloader` shares.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The only hosts to contact, also after a redirect. An entry that starts
    /// with a dot allows every name below it. `None` allows any host.
    pub hosts: Option<Vec<String>>,
    /// Refuse addresses that are not on the public internet, such as those of
    /// this machine and of the local network.
    pub public_only: bool,
    /// For all running downloads together.
    pub bytes_per_second: Option<NonZeroU64>,
}

/// Why an address was refused. It travels inside the client's error.
#[derive(Clone, Copy, Debug)]
pub(super) enum Refusal {
    Host,
    Address,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        DownloadError::from(*self).fmt(out)
    }
}

impl std::error::Error for Refusal {}

impl From<Refusal> for DownloadError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Host => Self::HostNotAllowed,
            Refusal::Address => Self::AddressNotAllowed,
        }
    }
}

impl Refusal {
    pub(super) fn find(error: &reqwest::Error) -> Option<Self> {
        let mut source = std::error::Error::source(error);
        while let Some(error) = source {
            if let Some(refusal) = error.downcast_ref::<Self>() {
                return Some(*refusal);
            }
            source = error.source();
        }
        None
    }
}

#[derive(Debug)]
pub(super) struct Policy {
    options: Options,
    /// The latest one is last.
    refused: Mutex<VecDeque<String>>,
}

impl Policy {
    pub(super) fn new(options: Options) -> Self {
        Self {
            options,
            refused: Mutex::default(),
        }
    }

    /// Checks the name and a literal address. `PublicOnly` checks the
    /// addresses that a name resolves to.
    pub(super) fn check(&self, url: &Url) -> Result<(), Refusal> {
        let host = url.host_str().unwrap_or_default();
        let hosts = self.options.hosts.as_ref();
        if hosts.is_some_and(|hosts| !listed(hosts, host)) {
            let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            refused.retain(|earlier| earlier != host);
            if refused.len() == MAX_REFUSED_HOSTS {
                refused.pop_front();
            }
            refused.push_back(host.into());
            return Err(Refusal::Host);
        }
        let literal = host.trim_start_matches('[').trim_end_matches(']').parse();
        if self.options.public_only && literal.is_ok_and(|address| !public(address)) {
            return Err(Refusal::Address);
        }
        Ok(())
    }

    pub(super) fn refused_hosts(&self) -> Vec<String> {
        let refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused.iter().cloned().collect()
    }
}

fn listed(hosts: &[String], host: &str) -> bool {
    hosts.iter().any(|entry| {
        if entry.starts_with('.') {
            host.len() > entry.len() && host.ends_with(entry.as_str())
        } else {
            host == *entry
        }
    })
}

/// Connects only to public addresses, whatever a name resolves to. The client
/// connects to exactly the addresses returned here, so a name cannot change
/// between the check and the connection.
pub(super) struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| public(address.ip()))
                .collect();
            if found.is_empty() {
                return Err(Refusal::Address.into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => public_v4(address),
        IpAddr::V6(address) => public_v6(address),
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || a == 0
        // Shared by providers, and by overlay networks.
        || (a == 100 && b & 0xc0 == 64)
        || (a, b, c) == (192, 0, 0)
        || (a == 198 && b & 0xfe == 18)
        // Multicast, reserved and broadcast.
        || a >= 224)
}

fn public_v6(address: Ipv6Addr) -> bool {
    let parts = address.segments();
    let [.., high, low] = parts;
    let [a, b] = high.to_be_bytes();
    let [c, d] = low.to_be_bytes();
    // Mapped and translated addresses reach the IPv4 address inside them.
    if address.to_ipv4_mapped().is_some() || parts[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(Ipv4Addr::new(a, b, c, d));
    }
    // Global unicast, without the blocks for tunnels, protocols and examples.
    parts[0] & 0xe000 == 0x2000
        && parts[0] != 0x2002
        && !(parts[0] == 0x2001 && (parts[1] < 0x200 || parts[1] == 0xdb8))
        && !(parts[0] == 0x3fff && parts[1] < 0x1000)
}

/// Shares one rate between all downloads that hold it.
#[derive(Debug)]
pub(super) struct Pace {
    bytes_per_second: NonZeroU64,
    free_at: Mutex<Option<Instant>>,
}

impl Pace {
    pub(super) fn new(bytes_per_second: NonZeroU64) -> Self {
        Self {
            bytes_per_second,
            free_at: Mutex::default(),
        }
    }

    /// Returns once the bytes that just arrived are paid for, with the part of
    /// the wait that was for these bytes and not for those of other downloads.
    pub(super) async fn pay(&self, bytes: usize) -> Duration {
        let cost = Duration::from_secs_f64(bytes as f64 / self.bytes_per_second.get() as f64);
        let until = {
            let mut free_at = self.free_at.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let until = free_at.map_or(now, |free_at| free_at.max(now)) + cost;
            *free_at = Some(until);
            until
        };
        tokio::time::sleep_until(until).await;
        cost
    }
}

/// The checks as the client needs them.
pub(super) fn guard(
    client: reqwest::ClientBuilder,
    policy: &Arc<Policy>,
) -> reqwest::ClientBuilder {
    if policy.options.public_only {
        client.dns_resolver(Arc::new(PublicOnly))
    } else {
        client
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_count_as_public() {
        for address in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.8",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:10.1.2.3",
            "64:ff9b::a01:203",
            "2001::1",
            "2001:db8::1",
            "2002:a01:203::1",
            "fc00::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(!public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "1.1.1.1",
            "100.63.0.1",
            "100.128.0.1",
            "172.32.0.1",
            "198.20.0.1",
            "::ffff:1.1.1.1",
            "64:ff9b::101:101",
            "2606:4700::1111",
            "2001:4860::8888",
        ] {
            assert!(public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn a_listed_name_does_not_allow_names_that_look_like_it() {
        let policy = Policy::new(Options {
            hosts: Some(vec!["models.example".into(), ".files.example".into()]),
            ..Options::default()
        });
        let check = |host: &str| policy.check(&format!("https://{host}/x").parse().unwrap());
        for host in ["models.example", "MODELS.example", "eu.files.example"] {
            assert!(check(host).is_ok(), "{host}");
        }
        for host in [
            "files.example",
            "a.models.example",
            "models.example.net",
            "badfiles.example",
            "models.example.",
        ] {
            assert!(matches!(check(host), Err(Refusal::Host)), "{host}");
        }
        assert_eq!(policy.refused_hosts().len(), 5);
        // The latest refusal is always known, however many came before.
        for index in 0..=MAX_REFUSED_HOSTS {
            assert!(check(&format!("host{index}.example")).is_err());
        }
        let refused = policy.refused_hosts();
        assert_eq!(refused.len(), MAX_REFUSED_HOSTS);
        assert_eq!(
            refused.last().unwrap(),
            &format!("host{MAX_REFUSED_HOSTS}.example")
        );
    }

    #[test]
    fn models_come_only_from_the_publisher_and_its_file_hosts() {
        let hosts = crate::models::hub::DOWNLOAD_HOSTS;
        let policy = Policy::new(Options {
            hosts: Some(hosts.iter().map(|&host| host.into()).collect()),
            ..Options::default()
        });
        let check = |host: &str| policy.check(&format!("https://{host}/x").parse().unwrap());
        for host in ["huggingface.co", "cdn.hf.co", "eu.files.hf.co"] {
            assert!(check(host).is_ok(), "{host}");
        }
        for host in [
            "hf.co",
            "nothf.co",
            "cdn-hf.co",
            "cdn.hf.co.example",
            "a.huggingface.co",
        ] {
            assert!(matches!(check(host), Err(Refusal::Host)), "{host}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_share_one_rate() {
        let pace = Pace::new(NonZeroU64::new(1000).unwrap());
        let start = Instant::now();
        tokio::join!(
            async {
                pace.pay(1000).await;
                pace.pay(1000).await;
            },
            pace.pay(2000),
        );
        assert!(start.elapsed().abs_diff(Duration::from_secs(4)) < Duration::from_millis(10));

        // Time without downloads is not saved up.
        tokio::time::advance(Duration::from_secs(60)).await;
        let start = Instant::now();
        pace.pay(1000).await;
        assert!(start.elapsed() >= Duration::from_secs(1));
    }
}
