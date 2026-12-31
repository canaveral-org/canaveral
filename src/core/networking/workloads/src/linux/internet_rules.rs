//! What may use the internet connection of a node, as pure decisions: the
//! rules on both ends of its link, the way out they are bound to, and
//! whether another firewall on the machine stops it.

use crate::Error;
use crate::link::Link;
use crate::policy::INTERNAL;
use crate::range::Prefix;
use serde_json::Value;
use std::net::Ipv4Addr;

/// The end of the link in the mesh namespace, beside the project bridges.
/// The mesh gate admits it by this name.
pub const LINK: &str = "cvl-wan";
/// Where the isolation probes go, over UDP. Workloads cannot send there, so
/// none can pass for a probe. Only a process of the machine can set the mark.
pub(crate) const PROBE_PORT: u16 = 266;
pub(crate) const PROBE_MARK: u32 = 0x2b;
/// The end of the link in the host's namespace.
pub(crate) const HOST_LINK: &str = "cvl-wan-host";
/// The nftables table in each namespace.
pub(crate) const TABLE: &str = "cvl_internet";
/// Connections one workload may have open to the internet. Every project and
/// the machine itself share the kernel's connection table, so one workload
/// must not be able to fill it.
const WORKLOAD_CONNECTIONS: usize = 1024;
/// Connections all workloads of a node may have open together.
const NODE_CONNECTIONS: usize = 8192;
/// Workloads that are counted. One that no longer fits gets no connection.
const COUNTED_WORKLOADS: usize = 4096;
/// Marks the exceptions in Docker's chain.
const MARK: &str = "canaveral-internet";

/// The /30 between the two ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Handoff(Ipv4Addr);

impl Handoff {
    /// The first /30 of 169.254.242.0/24 that no route of this machine
    /// overlaps. A link-local /16 on a network card is less specific and
    /// does not conflict.
    pub(crate) fn free(routes: &[u8]) -> Result<Self, Error> {
        #[derive(serde::Deserialize)]
        struct Route {
            dst: String,
        }
        let routes: Vec<Route> = serde_json::from_slice(routes).map_err(|_| Error::Engine)?;
        let mut taken = Vec::new();
        for route in routes.iter().filter(|route| route.dst != "default") {
            let prefix = Prefix::parse(&route.dst)?;
            if prefix.length > 16 {
                taken.push(prefix);
            }
        }
        for slot in 0..64 {
            let handoff = Self(Ipv4Addr::new(169, 254, 242, slot * 4));
            let own = Prefix {
                address: handoff.0,
                length: 30,
            };
            let mut free = true;
            for prefix in &taken {
                free &= !prefix.overlaps(own)?;
            }
            if free {
                return Ok(handoff);
            }
        }
        Err(Error::InvalidRange)
    }

    pub(crate) fn of_host(address: Ipv4Addr) -> Option<Self> {
        let [a, b, c, d] = address.octets();
        ([a, b, c] == [169, 254, 242] && d % 4 == 1).then(|| Self(Ipv4Addr::new(a, b, c, d - 1)))
    }

    pub(crate) fn host(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.0) + 1)
    }

    pub(crate) fn inside(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.0) + 2)
    }
}

/// Why a node cannot give internet access now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InternetBlock {
    /// The machine has no IPv4 route to the internet through a gateway.
    NoRoute,
    /// The route leaves through something other than a network card, such as
    /// a VPN or tailnet interface.
    UnsupportedLink,
    /// Another firewall on the machine drops forwarded traffic.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only Linux makes it")
    )]
    Firewall,
}

/// The one way out that was decided on: a network card and its gateway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Way {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) gateway: Ipv4Addr,
}

/// Decide from the kernel's own answers for traffic that arrives on the
/// link. Every answer has to leave through the same card and gateway.
/// `fixture` lets a veth stand in for a network card.
pub(crate) fn way(
    answers: &[Option<Vec<u8>>],
    links: &[Link],
    fixture: bool,
) -> Result<Way, InternetBlock> {
    #[derive(serde::Deserialize)]
    struct Answer {
        dev: Option<String>,
        gateway: Option<Ipv4Addr>,
    }
    let mut decided = None;
    for answer in answers {
        let answers: Vec<Answer> = answer
            .as_deref()
            .and_then(|answer| serde_json::from_slice(answer).ok())
            .ok_or(InternetBlock::NoRoute)?;
        let [
            Answer {
                dev: Some(dev),
                gateway,
            },
        ] = answers.as_slice()
        else {
            return Err(InternetBlock::NoRoute);
        };
        let link = links
            .iter()
            .find(|link| link.ifname == *dev && link.ifindex != 0)
            .ok_or(InternetBlock::NoRoute)?;
        if !network_card(links, link, fixture, 4) {
            return Err(InternetBlock::UnsupportedLink);
        }
        let next = Way {
            index: link.ifindex,
            name: dev.clone(),
            gateway: gateway.ok_or(InternetBlock::NoRoute)?,
        };
        if decided.as_ref().is_some_and(|way| *way != next) {
            return Err(InternetBlock::NoRoute);
        }
        decided = Some(next);
    }
    decided.ok_or(InternetBlock::NoRoute)
}

/// A physical Ethernet or Wi-Fi card, or a VLAN, bridge or bond on top of
/// one. Every other kind is refused: a tunnel leads to a private network.
fn network_card(links: &[Link], link: &Link, fixture: bool, depth: u8) -> bool {
    if depth == 0 || link.link_type.as_deref() != Some("ether") {
        return false;
    }
    let below = |link: &Link| network_card(links, link, fixture, depth - 1);
    match link.kind() {
        None => true,
        Some("veth") => fixture,
        Some("vlan") => links
            .iter()
            .any(|parent| link.link.as_ref() == Some(&parent.ifname) && below(parent)),
        Some("bridge" | "bond" | "team") => links
            .iter()
            .any(|member| member.master.as_ref() == Some(&link.ifname) && below(member)),
        Some(_) => false,
    }
}

/// `denied` as an nftables set, with the ranges no workload may reach.
fn denied_set(denied: &[Ipv4Addr]) -> String {
    let denied: String = denied
        .iter()
        .map(|address| format!(", {address}"))
        .collect();
    format!(
        "  set denied {{ type ipv4_addr; flags interval; auto-merge; elements = {{ {INTERNAL}{denied} }}; }}\n"
    )
}

/// The host's side. Without a `way` nothing is forwarded, and no rule makes
/// the kernel track the machine's connections.
///
/// The first chain runs before connection tracking and Docker's address
/// translation, so a published container port counts as the host itself. The
/// forward chain names the card by index and the gateway as the next hop:
/// when the default route changes, or a destination is directly connected,
/// the kernel's choice no longer matches and the packet drops until the way
/// is decided again. It denies the internal ranges once more, because the
/// machine's own rules may have changed the destination. The last chain
/// refuses an IPsec VPN, which takes traffic by policy and has no interface
/// of its own. `guard` keeps a card on which this module turned IPv4
/// forwarding on from forwarding anything else.
pub(crate) fn host_table(
    owner: &str,
    handoff: Handoff,
    way: Option<&Way>,
    denied: &[Ipv4Addr],
    guard: bool,
) -> String {
    let (host, inside) = (handoff.host(), handoff.inside());
    let mut denied = denied.to_vec();
    denied.extend(way.map(|way| way.gateway));
    let set = denied_set(&denied);
    let (mut open, mut guarded, mut nat) = (String::new(), String::new(), String::new());
    if let Some(Way { index, gateway, .. }) = way {
        open = format!(
            "    iifname \"{HOST_LINK}\" ip daddr @denied counter drop
    iifname \"{HOST_LINK}\" ct state new ct count over {NODE_CONNECTIONS} counter drop
    iifname \"{HOST_LINK}\" oif {index} rt ip nexthop {gateway} counter accept
    iif {index} oifname \"{HOST_LINK}\" ct state established,related counter accept\n"
        );
        if guard {
            guarded = format!("    meta nfproto ipv4 iif {index} oif != {index} counter drop\n");
        }
        nat = format!(
            "  chain translate {{
    type nat hook postrouting priority srcnat; policy accept;
    iifname \"{HOST_LINK}\" oif {index} ip saddr {inside} counter masquerade
  }}\n"
        );
    }
    format!(
        "table inet {TABLE} {{
  comment \"{owner}\"
{set}  chain arrive {{
    type filter hook prerouting priority raw; policy accept;
    iifname != \"{HOST_LINK}\" ip saddr {{ {host}, {inside} }} counter drop
    iifname != \"{HOST_LINK}\" ip daddr {{ {host}, {inside} }} counter drop
    iifname != \"{HOST_LINK}\" accept
    udp dport {PROBE_PORT} counter
    meta nfproto != ipv4 counter drop
    ip saddr != {inside} counter drop
    fib daddr type != unicast counter drop
    ip daddr @denied counter drop
    udp dport {PROBE_PORT} counter drop
  }}
  chain host_input {{
    type filter hook input priority raw; policy accept;
    iifname \"{HOST_LINK}\" counter drop
  }}
  chain forward {{
    type filter hook forward priority filter - 10; policy accept;
{open}    iifname \"{HOST_LINK}\" counter drop
    oifname \"{HOST_LINK}\" counter drop
{guarded}  }}
  chain host_output {{
    type filter hook output priority raw; policy accept;
    oifname \"{HOST_LINK}\" ip protocol icmp icmp type {{ destination-unreachable, time-exceeded }} counter accept
    oifname \"{HOST_LINK}\" counter drop
  }}
{nat}  chain leave {{
    type filter hook postrouting priority srcnat + 10; policy accept;
    iifname \"{HOST_LINK}\" rt ipsec exists counter drop
  }}
}}
"
    )
}

/// Lets the machine take what the link sends. The inner end addresses every
/// packet to a card the machine does not have, which the kernel drops before
/// any routing. So nothing gets in once someone flushes the machine's rules,
/// and with them this table. A routing rule cannot do this: a machine that
/// checks the way back to a sender would refuse every answer because of it.
pub(crate) fn take_table(owner: &str) -> String {
    format!(
        "table netdev {TABLE} {{
  comment \"{owner}\"
  chain take {{
    type filter hook ingress device \"{HOST_LINK}\" priority filter; policy accept;
    ether type != ip counter drop
    meta pkttype set host
  }}
}}
"
    )
}

/// The mesh namespace's side, beside each project's own table. Only project
/// bridges use the link, and only towards public addresses. Node and control
/// addresses are denied here, not in the project tables, so a change of node
/// addresses never touches a project that did not ask for the internet. The
/// namespace itself sends only queries to the public resolvers.
///
/// Without `resolvers` the link is closed. This side then refuses everything
/// by itself: the host's side is gone when someone flushes the host's rules.
/// It then does not make the kernel track connections either.
pub(crate) fn mesh_table(
    owner: &str,
    denied: &[Ipv4Addr],
    resolvers: Option<&[Ipv4Addr]>,
) -> String {
    let Some(resolvers) = resolvers else {
        return format!(
            "table inet {TABLE} {{
  comment \"{owner}\"
  chain forward {{
    type filter hook forward priority -105; policy accept;
    oifname \"{LINK}\" counter drop
    iifname \"{LINK}\" counter drop
  }}
  chain own_input {{
    type filter hook input priority -105; policy accept;
    iifname \"{LINK}\" counter drop
  }}
  chain own_output {{
    type filter hook output priority -105; policy accept;
    oifname \"{LINK}\" meta mark {PROBE_MARK} udp dport {PROBE_PORT} counter accept
    oifname \"{LINK}\" counter drop
  }}
}}
"
        );
    };
    let set = denied_set(denied);
    let (mut asked, mut answered) = (String::new(), String::new());
    for resolver in resolvers {
        asked += &format!(
            "    oifname \"{LINK}\" ip daddr {resolver} meta l4proto {{ udp, tcp }} th dport 53 counter accept\n"
        );
        answered += &format!(
            "    iifname \"{LINK}\" ip saddr {resolver} meta l4proto {{ udp, tcp }} th sport 53 ct state established counter accept\n"
        );
    }
    format!(
        "table inet {TABLE} {{
  comment \"{owner}\"
{set}  set workloads {{ type ipv4_addr; size {COUNTED_WORKLOADS}; flags dynamic; }}
  chain forward {{
    type filter hook forward priority -105; policy accept;
    oifname \"{LINK}\" iifname != \"cb*\" counter drop
    oifname \"{LINK}\" udp dport {PROBE_PORT} counter drop
    oifname \"{LINK}\" meta nfproto != ipv4 counter drop
    oifname \"{LINK}\" ip daddr @denied counter drop
    oifname \"{LINK}\" ct state new add @workloads {{ ip saddr ct count over {WORKLOAD_CONNECTIONS} }} counter drop
    oifname \"{LINK}\" ct state new ip saddr != @workloads counter drop
    iifname \"{LINK}\" oifname != \"cb*\" counter drop
  }}
  chain own_input {{
    type filter hook input priority -105; policy accept;
{answered}    iifname \"{LINK}\" counter drop
  }}
  chain own_output {{
    type filter hook output priority -105; policy accept;
    oifname \"{LINK}\" meta mark {PROBE_MARK} udp dport {PROBE_PORT} counter accept
{asked}    oifname \"{LINK}\" counter drop
  }}
}}
"
    )
}

/// Whether a chain on the forward hook of another firewall drops traffic it
/// has no rule for. A table that names the link was prepared by the
/// operator. The iptables chain is left to [`Iptables`] when `iptables` can be
/// asked about it.
pub(crate) fn firewall_blocks(ruleset: &Value, iptables: bool) -> Result<bool, Error> {
    let entries = ruleset["nftables"].as_array().ok_or(Error::Engine)?;
    for chain in entries.iter().filter_map(|entry| entry.get("chain")) {
        let family = chain["family"].as_str();
        if chain["hook"] != "forward"
            || !matches!(family, Some("ip" | "inet"))
            || chain["table"] == TABLE
            || (iptables && family == Some("ip") && chain["table"] == "filter")
        {
            continue;
        }
        let rules: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry.get("rule"))
            .filter(|rule| rule["family"] == chain["family"] && rule["table"] == chain["table"])
            .collect();
        if rules.iter().any(|rule| {
            rule["expr"]
                .to_string()
                .contains(&format!("\"{HOST_LINK}\""))
        }) {
            continue;
        }
        let last = rules.iter().rfind(|rule| rule["chain"] == chain["name"]);
        let refuses_rest = last
            .and_then(|rule| rule["expr"].as_array())
            .is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part.get("drop").is_some() || part.get("reject").is_some())
                    && parts.iter().all(|part| {
                        ["drop", "reject", "counter", "log"]
                            .iter()
                            .any(|name| part.get(name).is_some())
                    })
            });
        if chain["policy"] == "drop" || refuses_rest {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The iptables filter table, as `iptables -S` prints it.
pub(crate) struct Iptables<'a>(&'a str);

impl<'a> Iptables<'a> {
    pub(crate) fn new(rules: &'a [u8]) -> Result<Self, Error> {
        std::str::from_utf8(rules)
            .map(Self)
            .map_err(|_| Error::Engine)
    }

    fn forward(&self) -> impl DoubleEndedIterator<Item = &'a str> {
        self.0
            .lines()
            .filter_map(|line| line.strip_prefix("-A FORWARD "))
    }

    /// Whether forwarded traffic without a rule drops, and nobody made an
    /// exception for the link by hand.
    pub(crate) fn blocks(&self) -> bool {
        (self.0.lines().any(|line| line == "-P FORWARD DROP")
            || self.forward().next_back().is_some_and(|rule| {
                rule == "-j DROP" || rule == "-j REJECT" || rule.starts_with("-j REJECT ")
            }))
            && !self
                .0
                .lines()
                .any(|line| line.contains(HOST_LINK) && !line.contains(MARK))
    }

    /// Whether an exception in Docker's user chain is enough. Docker
    /// evaluates that chain before every rule of its own, and also before
    /// ufw, whose drop policy is the operator's decision and not Docker's.
    pub(crate) fn docker(&self) -> bool {
        let ufw = self.0.lines().any(|line| {
            line.starts_with("-A ufw-before-forward ") || line.starts_with("-A ufw-user-forward ")
        });
        self.forward().next() == Some("-j DOCKER-USER") && !ufw
    }

    /// The exceptions in place, each as the arguments after the chain name.
    pub(crate) fn exceptions(&self) -> Vec<Vec<String>> {
        self.0
            .lines()
            .filter_map(|line| line.strip_prefix("-A DOCKER-USER "))
            .filter(|rule| rule.contains(MARK))
            .map(|rule| {
                rule.split_whitespace()
                    .map(|word| word.trim_matches('"').to_owned())
                    .collect()
            })
            .collect()
    }
}

/// Docker's drop policy ends every packet its table has no rule for, also
/// those another table accepted. The two exceptions name the card, and this
/// module's own table still decides on every packet.
pub(crate) fn docker_exceptions(way: &Way) -> [Vec<String>; 2] {
    let rule = |input: &str, output: &str, state: &[&str]| {
        ["-i", input, "-o", output]
            .iter()
            .chain(["-m", "comment", "--comment", MARK].iter())
            .chain(state)
            .chain(["-j", "ACCEPT"].iter())
            .map(|word| (*word).to_owned())
            .collect()
    };
    [
        rule(HOST_LINK, &way.name, &[]),
        rule(
            &way.name,
            HOST_LINK,
            &["-m", "conntrack", "--ctstate", "RELATED,ESTABLISHED"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn links() -> Vec<Link> {
        serde_json::from_value(json!([
            {"ifindex":1,"ifname":"lo","flags":["UP"],"link_type":"loopback"},
            {"ifindex":2,"ifname":"eth0","flags":["UP"],"link_type":"ether"},
            {"ifindex":3,"ifname":"wlan0","flags":["UP"],"link_type":"ether"},
            {"ifindex":4,"ifname":"wg0","flags":["UP"],"link_type":"none",
             "linkinfo":{"info_kind":"wireguard"}},
            {"ifindex":5,"ifname":"tailnet0","flags":["UP"],"link_type":"none",
             "linkinfo":{"info_kind":"tun"}},
            {"ifindex":6,"ifname":"tap0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"tun"}},
            {"ifindex":7,"ifname":"veth0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"veth"}},
            {"ifindex":8,"ifname":"eth0.7","link":"eth0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"vlan"}},
            {"ifindex":9,"ifname":"tap0.7","link":"tap0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"vlan"}},
            {"ifindex":10,"ifname":"br0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"bridge"}},
            {"ifindex":11,"ifname":"eth1","master":"br0","flags":["UP"],"link_type":"ether"},
            {"ifindex":12,"ifname":"docker0","flags":["UP"],"link_type":"ether",
             "linkinfo":{"info_kind":"bridge"}},
            {"ifindex":13,"ifname":"wwan0","flags":["UP"],"link_type":"rawip"}
        ]))
        .unwrap()
    }

    fn answer(dev: &str, gateway: Option<&str>) -> Option<Vec<u8>> {
        let mut answer = json!({"dst":"192.0.2.53","from":"169.254.242.2","dev":dev});
        if let Some(gateway) = gateway {
            answer["gateway"] = gateway.into();
        }
        Some(json!([answer]).to_string().into_bytes())
    }

    #[test]
    fn only_a_network_card_with_a_gateway_is_a_way_out() {
        let links = links();
        let decide = |dev, gateway| way(&[answer(dev, gateway)], &links, false);
        let gateway = Some("192.168.1.1");
        for (dev, index) in [("eth0", 2), ("wlan0", 3), ("eth0.7", 8), ("br0", 10)] {
            let decided = decide(dev, gateway).unwrap();
            assert_eq!((decided.index, decided.name.as_str()), (index, dev));
        }
        // A VPN or tailnet that holds the default route, also as an Ethernet
        // tap, below a VLAN or without a gateway.
        for dev in [
            "wg0", "tailnet0", "tap0", "tap0.7", "veth0", "docker0", "wwan0", "lo",
        ] {
            for gateway in [gateway, None] {
                assert_eq!(
                    decide(dev, gateway),
                    Err(InternetBlock::UnsupportedLink),
                    "{dev}"
                );
            }
        }
        assert_eq!(decide("eth0", None), Err(InternetBlock::NoRoute));
        assert_eq!(decide("gone", gateway), Err(InternetBlock::NoRoute));
        assert!(way(&[answer("veth0", gateway)], &links, true).is_ok());
    }

    #[test]
    fn every_probe_has_to_leave_the_same_way() {
        let links = links();
        let first = || answer("eth0", Some("192.168.1.1"));
        assert!(way(&[first(), first()], &links, false).is_ok());
        for other in [
            answer("eth0", Some("192.168.1.2")),
            answer("wlan0", Some("192.168.1.1")),
            None,
            Some(b"[]".to_vec()),
        ] {
            assert_eq!(
                way(&[first(), other], &links, false),
                Err(InternetBlock::NoRoute)
            );
        }
        assert_eq!(way(&[], &links, false), Err(InternetBlock::NoRoute));
    }

    #[test]
    fn the_handoff_avoids_routes_of_the_machine() {
        let free = |routes: Value| Handoff::free(routes.to_string().as_bytes());
        let first = free(json!([
            {"dst":"default"}, {"dst":"169.254.0.0/16"}, {"dst":"192.168.1.0/24"}
        ]))
        .unwrap();
        assert_eq!(first.host(), Ipv4Addr::new(169, 254, 242, 1));
        assert_eq!(first.inside(), Ipv4Addr::new(169, 254, 242, 2));
        let next = free(json!([{"dst":"169.254.242.1"}, {"dst":"169.254.242.4/31"}])).unwrap();
        assert_eq!(next.host(), Ipv4Addr::new(169, 254, 242, 9));
        assert!(free(json!([{"dst":"169.254.240.0/20"}])).is_err());
        assert_eq!(Handoff::of_host(next.host()), Some(next));
        assert_eq!(Handoff::of_host(next.inside()), None);
        assert_eq!(Handoff::of_host(Ipv4Addr::new(169, 254, 241, 1)), None);
    }

    fn decided() -> Way {
        Way {
            index: 2,
            name: "eth0".into(),
            gateway: Ipv4Addr::new(192, 0, 2, 1),
        }
    }

    /// Any of these makes the kernel track every connection of the namespace.
    fn tracks_nothing(table: &str) {
        for stateful in [" ct ", " nat ", "masquerade"] {
            assert!(!table.contains(stateful), "{stateful} in {table}");
        }
    }

    #[test]
    fn the_machine_takes_only_ipv4_and_only_with_our_table() {
        let table = take_table("owner");
        assert!(table.starts_with("table netdev cvl_internet {\n  comment \"owner\"\n"));
        assert!(table.contains("hook ingress device \"cvl-wan-host\""));
        assert!(table.contains("ether type != ip counter drop\n    meta pkttype set host\n  }"));
    }

    #[test]
    fn a_closed_host_side_forwards_and_translates_nothing() {
        let handoff = Handoff(Ipv4Addr::new(169, 254, 242, 0));
        let closed = host_table("owner", handoff, None, &[], false);
        let forward = closed.split("chain forward {").nth(1).unwrap();
        let forward = forward.split("\n  }").next().unwrap();
        assert!(!forward.contains("accept\n") && !closed.contains("masquerade"));
        assert!(!closed.contains("meta mark"));
        tracks_nothing(&closed);
        let open = host_table("owner", handoff, Some(&decided()), &[], true);
        assert!(open.contains(concat!(
            "    iifname \"cvl-wan-host\" ip daddr @denied counter drop\n",
            "    iifname \"cvl-wan-host\" ct state new ct count over 8192 counter drop\n",
            "    iifname \"cvl-wan-host\" oif 2 rt ip nexthop 192.0.2.1 counter accept\n",
            "    iif 2 oifname \"cvl-wan-host\" ct state established,related counter accept\n",
            "    iifname \"cvl-wan-host\" counter drop\n",
            "    oifname \"cvl-wan-host\" counter drop\n",
            "    meta nfproto ipv4 iif 2 oif != 2 counter drop\n",
        )));
        // Next hop and destination are equal for the gateway itself.
        assert!(open.contains(", 192.0.2.1 }; }"));
        // Before connection tracking and any address translation.
        assert!(open.contains("type filter hook prerouting priority raw;"));
        assert!(open.contains("fib daddr type != unicast counter drop"));
        assert!(
            open.contains("ip daddr @denied counter drop\n    udp dport 266 counter drop\n  }")
        );
    }

    #[test]
    fn the_mesh_side_opens_the_link_only_for_project_bridges() {
        let table = mesh_table("owner", &[Ipv4Addr::new(203, 0, 113, 7)], Some(&[]));
        assert!(table.contains(", 203.0.113.7 }; }"));
        assert!(table.contains(concat!(
            "    type filter hook forward priority -105; policy accept;\n",
            "    oifname \"cvl-wan\" iifname != \"cb*\" counter drop\n",
            "    oifname \"cvl-wan\" udp dport 266 counter drop\n",
            "    oifname \"cvl-wan\" meta nfproto != ipv4 counter drop\n",
            "    oifname \"cvl-wan\" ip daddr @denied counter drop\n",
            "    oifname \"cvl-wan\" ct state new add @workloads { ip saddr ct count over 1024 } counter drop\n",
            "    oifname \"cvl-wan\" ct state new ip saddr != @workloads counter drop\n",
            "    iifname \"cvl-wan\" oifname != \"cb*\" counter drop\n  }",
        )));
        for own in [
            "input priority -105; policy accept;\n    iifname \"cvl-wan\" counter drop\n  }",
            "output priority -105; policy accept;\n    oifname \"cvl-wan\" meta mark 43 udp dport 266 counter accept\n    oifname \"cvl-wan\" counter drop\n  }",
        ] {
            assert!(table.contains(own), "{own}");
        }
        let table = mesh_table("owner", &[], Some(&[Ipv4Addr::new(203, 0, 113, 53)]));
        for own in [
            "accept;\n    iifname \"cvl-wan\" ip saddr 203.0.113.53 meta l4proto { udp, tcp } th sport 53 ct state established counter accept\n    iifname \"cvl-wan\" counter drop\n  }",
            "accept\n    oifname \"cvl-wan\" ip daddr 203.0.113.53 meta l4proto { udp, tcp } th dport 53 counter accept\n    oifname \"cvl-wan\" counter drop\n  }",
        ] {
            assert!(table.contains(own), "{own}");
        }
        let closed = mesh_table("owner", &[], None);
        tracks_nothing(&closed);
        assert!(closed.contains(
            "hook forward priority -105; policy accept;\n    oifname \"cvl-wan\" counter drop\n    iifname \"cvl-wan\" counter drop\n  }"
        ));
    }

    #[test]
    fn another_firewall_that_drops_forwarded_traffic_is_reported() {
        let chain = |table: &str, name: &str, policy: &str| {
            json!({"chain":{"family":if table == "filter" {"ip"} else {"inet"},"table":table,
                "name":name,"type":"filter","hook":"forward","prio":0,"policy":policy}})
        };
        let rule = |table: &str, name: &str, expr: Value| {
            json!({"rule":{"family":if table == "filter" {"ip"} else {"inet"},"table":table,
                "chain":name,"expr":expr}})
        };
        let blocks = |entries: Vec<Value>, iptables| {
            firewall_blocks(&json!({ "nftables": entries }), iptables).unwrap()
        };
        let matches = json!({"match":{"op":"==","left":{"meta":{"key":"iifname"}},"right":"eth0"}});
        assert!(!blocks(vec![], false));
        assert!(!blocks(vec![chain("own", "f", "accept")], false));
        assert!(blocks(vec![chain("own", "f", "drop")], false));
        assert!(!blocks(vec![chain(TABLE, "forward", "drop")], false));
        // firewalld accepts by policy and rejects in its last rule.
        let firewalld = |last: Value| {
            vec![
                chain("firewalld", "filter_FORWARD", "accept"),
                rule(
                    "firewalld",
                    "filter_FORWARD",
                    json!([matches, {"accept":null}]),
                ),
                rule("firewalld", "filter_FORWARD", last),
            ]
        };
        assert!(blocks(
            firewalld(json!([{"reject":{"type":"admin-prohibited"}}])),
            false
        ));
        assert!(!blocks(firewalld(json!([matches, {"drop":null}])), false));
        // The operator already made room for the link.
        let mut prepared = vec![chain("own", "f", "drop")];
        prepared.push(rule(
            "own",
            "zone",
            json!([{"match":{"op":"==","left":{"meta":{"key":"iifname"}},"right":HOST_LINK}}]),
        ));
        assert!(!blocks(prepared, false));
        // iptables answers for its own chain when it can be asked.
        let docker = || vec![chain("filter", "FORWARD", "drop")];
        assert!(blocks(docker(), false));
        assert!(!blocks(docker(), true));
    }

    #[test]
    fn docker_gets_two_narrow_exceptions_and_other_firewalls_none() {
        let docker = "-P INPUT ACCEPT\n-P FORWARD DROP\n-N DOCKER-USER\n\
            -A FORWARD -j DOCKER-USER\n-A FORWARD -j DOCKER-FORWARD\n";
        let rules = Iptables::new(docker.as_bytes()).unwrap();
        assert!(rules.docker() && rules.blocks() && rules.exceptions().is_empty());
        let wanted = docker_exceptions(&decided());
        assert_eq!(
            wanted[0].join(" "),
            "-i cvl-wan-host -o eth0 -m comment --comment canaveral-internet -j ACCEPT"
        );
        let with = format!(
            "{docker}-A DOCKER-USER {}\n-A DOCKER-USER {}\n-A DOCKER-USER -i eth0 -j RETURN\n",
            wanted[0].join(" "),
            wanted[1].join(" ").replace(MARK, &format!("\"{MARK}\"")),
        );
        let with = Iptables::new(with.as_bytes()).unwrap();
        assert_eq!(with.exceptions(), wanted);
        assert!(with.blocks(), "our own exception is not the operator's");

        // Docker comes first in the chain, but ufw refuses forwarded traffic.
        let both = format!(
            "{docker}-A FORWARD -j ufw-before-forward\n-A ufw-before-forward -j ufw-user-forward\n"
        );
        let both = Iptables::new(both.as_bytes()).unwrap();
        assert!(both.blocks() && !both.docker());

        for ufw in [
            "-P FORWARD DROP\n-A FORWARD -j ufw-before-forward\n",
            "-P FORWARD ACCEPT\n-A FORWARD -i eth1 -j ACCEPT\n-A FORWARD -j REJECT --reject-with icmp-port-unreachable\n",
        ] {
            let rules = Iptables::new(ufw.as_bytes()).unwrap();
            assert!(rules.blocks() && !rules.docker(), "{ufw}");
        }
        let opened = "-P FORWARD DROP\n-A ufw-user-forward -i cvl-wan-host -j ACCEPT\n";
        assert!(!Iptables::new(opened.as_bytes()).unwrap().blocks());
        assert!(!Iptables::new(b"-P FORWARD ACCEPT\n").unwrap().blocks());
    }
}
