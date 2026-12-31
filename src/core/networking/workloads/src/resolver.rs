use crate::{AttachmentHandle, EndpointName};
use std::net::Ipv4Addr;

/// The project DNS zone. Workloads find each other as `<name>.cvl`, and new
/// resolver files search it.
pub const PROJECT_ZONE: &str = "cvl";
/// The zone the previous release served. For one release the resolver
/// answers it exactly like [`PROJECT_ZONE`], so names in existing specs and
/// resolver files written before an upgrade keep resolving. Remove it in the
/// release after the one that introduced `cvl`.
pub const LEGACY_PROJECT_ZONE: &str = "cnv";

/// Whether a lowercased last label names the project zone in either spelling.
fn project_zone(label: &[u8]) -> bool {
    label == PROJECT_ZONE.as_bytes() || label == LEGACY_PROJECT_ZONE.as_bytes()
}

const HEADER: usize = 12;
pub(crate) const MAX_QUERY: usize = 512;
#[cfg(any(target_os = "linux", test))]
pub(crate) const MAX_TCP_REPLY: usize = 800;

/// A name in the project zone: `<label>.cvl`, or `<label>.<project>.cvl`
/// with the label of the project the name belongs to. The caller decides
/// whether that is the querier's own project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectName {
    pub label: EndpointName,
    pub project: Option<EndpointName>,
}

#[derive(Debug, Eq, PartialEq)]
pub struct DnsQuestion {
    end: usize,
    r#type: u16,
    name: Option<ProjectName>,
    project_zone: bool,
    local: bool,
}

impl DnsQuestion {
    /// Accept one uncompressed IN question and optionally one EDNS(0) OPT.
    pub fn parse(query: &[u8]) -> Option<Self> {
        if !(HEADER + 5..=MAX_QUERY).contains(&query.len())
            || query[2] & 0xfe != 0
            || query[3] & !0x30 != 0
            || query[4..11] != [0, 1, 0, 0, 0, 0, 0]
        {
            return None;
        }
        let mut labels = Vec::new();
        let mut position = HEADER;
        loop {
            let count = usize::from(*query.get(position)?);
            position += 1;
            if count == 0 {
                break;
            }
            if count > 63 || position + count > HEADER + 254 {
                return None;
            }
            let label = query.get(position..position + count)?;
            if !label
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                return None;
            }
            labels.push(label.to_ascii_lowercase());
            position += count;
        }
        if labels.is_empty() || query.get(position + 2..position + 4)? != [0, 1] {
            return None;
        }
        let end = position + 4;
        match (query[11], &query[end..]) {
            (0, []) => {}
            (1, opt) if valid_opt(opt) => {}
            _ => return None,
        }
        let r#type = u16::from_be_bytes(query[position..position + 2].try_into().ok()?);
        let project_zone = labels.last().is_some_and(|label| project_zone(label));
        let endpoint =
            |label: &Vec<u8>| EndpointName::try_from(String::from_utf8(label.clone()).ok()?).ok();
        let name = match labels.as_slice() {
            [label, _] if project_zone => endpoint(label).map(|label| ProjectName {
                label,
                project: None,
            }),
            [label, project, _] if project_zone => {
                endpoint(label)
                    .zip(endpoint(project))
                    .map(|(label, project)| ProjectName {
                        label,
                        project: Some(project),
                    })
            }
            _ => None,
        };
        Some(Self {
            end,
            r#type,
            name,
            project_zone,
            local: local_name(&labels),
        })
    }
}

/// Record types a workload may look up on the internet: addresses, aliases,
/// mail, text, services and certificates, zones and reverse names.
const PUBLIC_TYPES: [u16; 12] = [1, 2, 5, 6, 12, 15, 16, 28, 33, 64, 65, 257];

/// Names that only mean something on a local network. A public resolver
/// cannot know them, and must not learn them.
fn local_name(labels: &[Vec<u8>]) -> bool {
    let labels: Vec<&[u8]> = labels.iter().map(Vec::as_slice).collect();
    match labels.as_slice() {
        [_] => true,
        [
            ..,
            b"local" | b"localhost" | b"lan" | b"internal" | b"home" | b"corp" | b"intranet"
            | b"private" | b"onion",
        ]
        | [.., b"home", b"arpa"]
        | [.., b"ip6", b"arpa"] => true,
        [address @ .., b"in-addr", b"arpa"] => {
            reverse_address(address).is_none_or(|address| !crate::address::public(address))
        }
        _ => false,
    }
}

/// The address a full reverse name stands for.
fn reverse_address(labels: &[&[u8]]) -> Option<Ipv4Addr> {
    let [a, b, c, d] = labels else {
        return None;
    };
    let octet = |label: &[u8]| std::str::from_utf8(label).ok()?.parse::<u8>().ok();
    Some(Ipv4Addr::new(octet(d)?, octet(c)?, octet(b)?, octet(a)?))
}

fn valid_opt(opt: &[u8]) -> bool {
    if opt.len() < 11
        || opt[..3] != [0, 0, 41]
        || opt[5..7] != [0, 0]
        || usize::from(u16::from_be_bytes([opt[9], opt[10]])) != opt.len() - 11
    {
        return false;
    }
    let mut options = &opt[11..];
    while let [_, _, high, low, rest @ ..] = options {
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        let Some(next) = rest.get(length..) else {
            return false;
        };
        options = next;
    }
    options.is_empty()
}

/// What the caller of a project resolver knows about one name in the zone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectAnswer {
    /// Committed records: handles of this host's own replicas and addresses
    /// of other hosts' replicas, in replica order. When none of them is
    /// live and in scope the name is unavailable, and answers SERVFAIL.
    Records(Vec<AttachmentHandle>, Vec<Ipv4Addr>),
    /// [`Self::Records`] for a readable name of a service. The handles are
    /// attached under this name of the service, not under the queried one.
    Alias(EndpointName, Vec<AttachmentHandle>, Vec<Ipv4Addr>),
    /// Missing, expired or untrusted evidence: SERVFAIL, so the client
    /// retries a name that may recover within seconds.
    Unavailable,
    /// A name that can never have a record, whatever the evidence says:
    /// NXDOMAIN, which clients treat as final.
    Absent,
}

/// What the resolver answers for one project name.
#[cfg(any(target_os = "linux", test))]
pub(crate) enum Lookup {
    /// Records in canonical replica order. An empty set is NXDOMAIN and a
    /// question for its addresses still takes a rotation turn.
    Groups(AddressGroups),
    /// SERVFAIL.
    Unavailable,
    /// NXDOMAIN without a rotation turn, so a stream of impossible names
    /// cannot evict the turn of a name that exists.
    Absent,
}

#[derive(Debug, Eq, PartialEq)]
pub enum DnsAction {
    Reply(Vec<u8>),
    Forward,
    Drop,
}

/// Project answers have TTL zero so cached readiness does not extend an
/// attachment's lifetime. Outbound forwarding is separately authenticated.
/// `lookup` knows no project labels, so a name with one is NXDOMAIN.
pub fn resolve(
    query: &[u8],
    outbound: bool,
    lookup: impl FnOnce(&EndpointName) -> Vec<Ipv4Addr>,
) -> DnsAction {
    resolve_checked(query, outbound, |name| {
        Some(match name.project {
            None => lookup(&name.label),
            Some(_) => Vec::new(),
        })
    })
}

pub(crate) fn resolve_checked(
    query: &[u8],
    outbound: bool,
    lookup: impl FnOnce(&ProjectName) -> Option<Vec<Ipv4Addr>>,
) -> DnsAction {
    resolve_with_limit(query, outbound, MAX_QUERY, lookup)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn resolve_tcp(
    query: &[u8],
    outbound: bool,
    lookup: impl FnOnce(&ProjectName) -> Option<Vec<Ipv4Addr>>,
) -> DnsAction {
    resolve_with_limit(query, outbound, MAX_TCP_REPLY, lookup)
}

fn resolve_with_limit(
    query: &[u8],
    outbound: bool,
    max_reply: usize,
    lookup: impl FnOnce(&ProjectName) -> Option<Vec<Ipv4Addr>>,
) -> DnsAction {
    let Some(question) = DnsQuestion::parse(query) else {
        if query.len() < HEADER || query[2] & 0x80 != 0 {
            return DnsAction::Drop;
        }
        let mut reply = vec![0; HEADER];
        reply[..2].copy_from_slice(&query[..2]);
        reply[2] = 0x80 | (query[2] & 0x79);
        reply[3] = 1;
        return DnsAction::Reply(reply);
    };
    if !question.project_zone && outbound {
        if question.local {
            return DnsAction::Reply(short_reply(query, question.end, 3, false));
        }
        if PUBLIC_TYPES.contains(&question.r#type) {
            return DnsAction::Forward;
        }
    }
    let addresses = question
        .name
        .as_ref()
        .map_or_else(|| Some(Vec::new()), lookup);
    let code = if !question.project_zone {
        5
    } else if addresses.is_none() {
        2
    } else if addresses.as_ref().is_some_and(Vec::is_empty) {
        3
    } else {
        0
    };
    let mut answer = query[..question.end].to_vec();
    answer[2] = 0x80 | (query[2] & 1);
    answer[3] = code;
    answer[11] = 0;
    let mut count = 0u16;
    if question.r#type == 1 {
        if let Some(addresses) = addresses {
            if addresses.len() > (max_reply - answer.len()) / 16 {
                answer[2] |= 0x02; // TC: retry over TCP for the full set.
            } else {
                for address in addresses {
                    answer.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 0, 0, 4]);
                    answer.extend(address.octets());
                    count += 1;
                }
            }
        }
    }
    answer[6..8].copy_from_slice(&count.to_be_bytes());
    DnsAction::Reply(answer)
}

/// A reply that holds only the question.
fn short_reply(query: &[u8], end: usize, code: u8, truncated: bool) -> Vec<u8> {
    let mut reply = query[..end].to_vec();
    reply[2] = 0x80 | (query[2] & 1) | if truncated { 2 } else { 0 };
    reply[3] = code;
    reply[6..HEADER].fill(0);
    reply
}

/// SERVFAIL for a query that was accepted before.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn failure(query: &[u8]) -> Vec<u8> {
    let end = DnsQuestion::parse(query).map_or(HEADER, |question| question.end);
    let mut reply = short_reply(query, end, 2, false);
    if end == HEADER {
        reply[4..6].fill(0);
    }
    reply
}

/// The reply as the client can take it over UDP. One that is larger than the
/// client announced, or than fits a packet on any network, is cut to the
/// question, so the client asks again over TCP.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn fit(query: &[u8], reply: &[u8]) -> Vec<u8> {
    const MAX_DATAGRAM: usize = 1232;
    let Some(question) = DnsQuestion::parse(query) else {
        return failure(query);
    };
    let announced = match &query[question.end..] {
        [_, _, _, high, low, ..] => usize::from(u16::from_be_bytes([*high, *low])),
        _ => 0,
    };
    if reply.len() <= announced.clamp(MAX_QUERY, MAX_DATAGRAM) {
        reply.to_vec()
    } else {
        short_reply(query, question.end, 0, true)
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn matching_response(query: &[u8], reply: &[u8]) -> bool {
    let Some(question) = DnsQuestion::parse(query) else {
        return false;
    };
    reply.len() >= question.end
        && reply[..2] == query[..2]
        && reply[2] & 0xf8 == 0x80
        && reply[4..6] == [0, 1]
        && reply[HEADER..question.end] == query[HEADER..question.end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(labels: &[&str], kind: u16) -> Vec<u8> {
        let mut bytes = vec![1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in labels {
            bytes.push(label.len() as u8);
            bytes.extend(label.as_bytes());
        }
        bytes.push(0);
        bytes.extend(kind.to_be_bytes());
        bytes.extend([0, 1]);
        bytes
    }

    /// A client that asks for IPv4 and IPv6, in either order, before each
    /// connection reaches every replica equally often.
    #[test]
    fn a_client_that_asks_for_both_address_families_reaches_every_replica() {
        use std::collections::BTreeMap;
        const A: u16 = 1;
        const AAAA: u16 = 28;
        let name: EndpointName = String::from("web").try_into().unwrap();
        let client = uuid::Uuid::from_u128(1).try_into().unwrap();
        for replicas in 1..=4u8 {
            for (families, local) in [([A, AAAA], true), ([AAAA, A], false)] {
                let mut rotation = Rotation::default();
                let mut first = BTreeMap::<Ipv4Addr, usize>::new();
                for _ in 0..3 * replicas {
                    for family in families {
                        let query = query(&["web", "cvl"], family);
                        let reply = resolve_checked(&query, false, |_| {
                            let all = (1..=replicas).map(|last| Ipv4Addr::new(10, 128, 0, last));
                            let mut groups = AddressGroups::default();
                            if local {
                                groups.local.extend(all);
                            } else {
                                groups.remote.extend(all);
                            }
                            rotation.answer(client, &name, &query, Lookup::Groups(groups))
                        });
                        let DnsAction::Reply(reply) = reply else {
                            panic!("expected a reply");
                        };
                        assert_eq!(reply[3], 0, "the name exists for both families");
                        let records = reply[query.len()..].as_chunks::<16>().0;
                        if family == AAAA {
                            assert!(records.is_empty());
                            continue;
                        }
                        assert_eq!(records.len(), usize::from(replicas));
                        let address = <[u8; 4]>::try_from(&records[0][12..]).unwrap();
                        *first.entry(address.into()).or_default() += 1;
                    }
                }
                assert_eq!(first.len(), usize::from(replicas));
                assert!(first.values().all(|&count| count == 3), "{first:?}");
            }
        }
    }

    #[test]
    fn large_service_answers_use_tcp_for_all_32_addresses() {
        let query = query(&["svc-01234567-0123-4567-89ab-0123456789ab", "cvl"], 1);
        let addresses: Vec<_> = (2..34)
            .map(|host| Ipv4Addr::new(10, 128, 0, host))
            .collect();
        let DnsAction::Reply(udp) = resolve(&query, false, |_| addresses.clone()) else {
            panic!("expected truncation");
        };
        assert_eq!(udp[2] & 0x02, 0x02);
        assert_eq!(&udp[6..8], &[0, 0]);
        assert!(udp.len() <= MAX_QUERY);
        let DnsAction::Reply(tcp) = resolve_tcp(&query, false, |_| Some(addresses.clone())) else {
            panic!("expected TCP answer");
        };
        assert_eq!(tcp[2] & 0x02, 0);
        assert_eq!(&tcp[6..8], &[0, 32]);
        assert!(tcp.len() <= MAX_TCP_REPLY);
        for (record, address) in tcp[query.len()..].as_chunks::<16>().0.iter().zip(addresses) {
            assert_eq!(record[6..10], [0, 0, 0, 0]);
            assert_eq!(record[12..], address.octets());
        }
    }

    #[test]
    fn project_queries_are_scoped_authoritative_and_never_forwarded() {
        let request = query(&["WeB", "CvL"], 1);
        let address = Ipv4Addr::new(10, 1, 2, 3);
        let DnsAction::Reply(reply) = resolve(&request, true, |name| {
            assert_eq!(name.as_str(), "web");
            vec![address]
        }) else {
            panic!("expected answer")
        };
        assert_eq!(reply[6..8], [0, 1]);
        assert_eq!(reply[reply.len() - 4..], address.octets());
        assert_eq!(reply[reply.len() - 10..reply.len() - 6], [0; 4]);
        let DnsAction::Reply(missing) = resolve(&request, true, |_| Vec::new()) else {
            panic!("expected NXDOMAIN")
        };
        assert_eq!(missing[3], 3);
        let other = query(&["example", "invalid"], 1);
        assert_eq!(
            resolve(&other, true, |_| unreachable!()),
            DnsAction::Forward
        );
        let DnsAction::Reply(denied) = resolve(&other, false, |_| unreachable!()) else {
            panic!("expected REFUSED")
        };
        assert_eq!(denied[3], 5);
    }

    #[test]
    fn local_names_never_leave_the_host() {
        let refused = |labels: &[&str]| {
            let DnsAction::Reply(reply) = resolve(&query(labels, 1), true, |_| unreachable!())
            else {
                panic!("{labels:?} was forwarded");
            };
            assert_eq!(reply[3], 3, "{labels:?}");
            assert_eq!(reply[12..], query(labels, 1)[12..]);
        };
        refused(&["printer"]);
        for zone in [
            "local",
            "LAN",
            "internal",
            "home",
            "corp",
            "localhost",
            "onion",
        ] {
            refused(&["nas", zone]);
        }
        refused(&["nas", "home", "arpa"]);
        refused(&["1", "0", "ip6", "arpa"]);
        for reverse in [
            &["1", "1", "168", "192"][..],
            &["9", "0", "0", "10"],
            &["5", "0", "64", "100"],
            &["168", "192"],
            &["x", "1", "1", "1"],
        ] {
            refused(&[reverse, &["in-addr", "arpa"]].concat());
        }
        let forwarded = |labels: &[&str], kind| {
            assert_eq!(
                resolve(&query(labels, kind), true, |_| unreachable!()),
                DnsAction::Forward,
                "{labels:?}"
            );
        };
        forwarded(&["34", "216", "184", "93", "in-addr", "arpa"], 12);
        forwarded(&["_dmarc", "example", "com"], 16);
        forwarded(&["example", "com"], 65);
        // Any other type, such as ANY, is refused as before.
        let any = query(&["example", "com"], 255);
        let DnsAction::Reply(any) = resolve(&any, true, |_| unreachable!()) else {
            panic!("ANY was forwarded");
        };
        assert_eq!(any[3], 5);
    }

    #[test]
    fn a_public_answer_fits_what_the_client_announced() {
        let plain = query(&["example", "com"], 16);
        let mut edns = plain.clone();
        edns[11] = 1;
        edns.extend([0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        let reply = |length: usize| {
            let mut reply = plain.clone();
            reply[2] = 0x81;
            reply.resize(length, 7);
            reply
        };
        assert!(matching_response(&plain, &reply(4000)));
        for (query, largest) in [(&plain, 512), (&edns, 1232)] {
            assert_eq!(fit(query, &reply(largest)), reply(largest));
            let cut = fit(query, &reply(largest + 1));
            assert_eq!((cut.len(), cut[2] & 2, cut[3]), (plain.len(), 2, 0));
            assert!(matching_response(query, &cut));
        }
        assert_eq!(failure(&edns)[3], 2);
        assert_eq!(failure(&edns)[4..12], [0, 1, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn unavailable_project_evidence_is_distinct_from_an_empty_answer() {
        let request = query(&["web", "cvl"], 1);
        let DnsAction::Reply(stale) = resolve_checked(&request, false, |_| None) else {
            panic!("expected SERVFAIL");
        };
        let DnsAction::Reply(empty) = resolve_checked(&request, false, |_| Some(Vec::new())) else {
            panic!("expected NXDOMAIN");
        };
        assert_eq!((stale[3], empty[3]), (2, 3));
        assert_eq!(&stale[6..8], [0, 0]);
        assert_eq!(&empty[6..8], [0, 0]);
    }

    #[test]
    fn stub_flags_edns_and_format_errors() {
        let request = query(&["web", "cvl"], 1);
        let mut edns = request.clone();
        edns[3] = 0x30;
        edns[11] = 1;
        edns.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        let lookup = |_: &EndpointName| vec![Ipv4Addr::new(10, 1, 2, 3)];
        assert_eq!(
            resolve(&edns, true, lookup),
            resolve(&request, true, lookup)
        );
        edns.push(0);
        let DnsAction::Reply(error) = resolve(&edns, true, |_| unreachable!()) else {
            panic!("expected FORMERR");
        };
        assert_eq!(error, [1, 2, 0x81, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn rejects_non_query_flags() {
        let request = query(&["web", "cvl"], 1);
        for (byte, bit) in [(2, 0x02), (3, 0x80)] {
            let mut invalid = request.clone();
            invalid[byte] |= bit;
            assert_eq!(
                resolve(&invalid, true, |_| unreachable!()),
                DnsAction::Reply(vec![1, 2, 0x81, 1, 0, 0, 0, 0, 0, 0, 0, 0])
            );
        }
    }

    #[test]
    fn resolver_seeded_hostile_packets_are_bounded() {
        let mut state = 0xa43f_9b6c_1945_885d_u64;
        println!("network DNS seed {state:#x}");
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let valid = query(&["web", "cvl"], 1);
        for case in 0..10_000 {
            let input: Vec<u8> = if case % 2 == 0 {
                (0..random() % 600).map(|_| random() as u8).collect()
            } else {
                let mut packet = valid.clone();
                let offset = random() as usize % packet.len();
                packet[offset] = random() as u8;
                packet
            };
            if let DnsAction::Reply(reply) =
                resolve(&input, true, |_| vec![Ipv4Addr::LOCALHOST; 100])
            {
                assert!(reply.len() <= MAX_QUERY && reply[..2] == input[..2]);
            }
        }
        let mut compressed = valid.clone();
        compressed[12] = 0xc0;
        assert_eq!(
            resolve(&compressed, true, |_| unreachable!()),
            DnsAction::Reply(vec![1, 2, 0x81, 1, 0, 0, 0, 0, 0, 0, 0, 0])
        );
    }

    #[test]
    fn legacy_project_zone_answers_like_the_project_zone_for_one_release() {
        let address = Ipv4Addr::new(10, 1, 2, 3);
        // The reply after the echoed question: one A record for `address`.
        let answer = |zone: &str, outbound: bool| {
            let request = query(&["WeB", zone], 1);
            let DnsAction::Reply(reply) = resolve(&request, outbound, |name| {
                assert_eq!(name.as_str(), "web");
                vec![address]
            }) else {
                panic!("{zone} is a project zone and is never forwarded");
            };
            assert_eq!((reply[2], reply[3]), (0x81, 0), "{zone}");
            assert_eq!(reply[12..request.len()], request[12..], "{zone}");
            (reply[6..8].to_vec(), reply[request.len()..].to_vec())
        };
        for outbound in [false, true] {
            let canonical = answer(PROJECT_ZONE, outbound);
            assert_eq!(canonical.0, [0, 1]);
            assert_eq!(answer(LEGACY_PROJECT_ZONE, outbound), canonical);
            assert_eq!(answer("CNV", outbound), canonical);
            assert_eq!(answer("Cvl", outbound), canonical);
        }
        for zone in [PROJECT_ZONE, LEGACY_PROJECT_ZONE] {
            let missing = query(&["web", zone], 1);
            let DnsAction::Reply(missing) = resolve(&missing, true, |_| Vec::new()) else {
                panic!("expected NXDOMAIN in {zone}");
            };
            assert_eq!(missing[3], 3);
            // The zone apex, a project label nobody here knows and deeper
            // names are answered NXDOMAIN, never forwarded upstream.
            for labels in [&[zone][..], &["a", "web", zone], &["a", "b", "web", zone]] {
                let DnsAction::Reply(reply) = resolve(&query(labels, 1), true, |_| unreachable!())
                else {
                    panic!("expected NXDOMAIN for {labels:?}");
                };
                assert_eq!(reply[3], 3, "{labels:?}");
            }
        }
        // Neighbouring labels are ordinary public names.
        for zone in ["cv", "cvll", "xcvl", "cnvl", "cnv-", "cvl-"] {
            assert_eq!(
                resolve(&query(&["web", zone], 1), true, |_| unreachable!()),
                DnsAction::Forward,
                "{zone}"
            );
        }
    }
}

/// Whether a query asks for the IPv4 addresses that a project name has.
#[cfg(any(target_os = "linux", test))]
fn asks_for_addresses(query: &[u8]) -> bool {
    DnsQuestion::parse(query).is_some_and(|question| question.r#type == 1)
}

/// Records supplied in canonical replica order. Rotation never moves a
/// remote replica ahead of a local replica.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(crate) struct AddressGroups {
    pub local: Vec<Ipv4Addr>,
    pub remote: Vec<Ipv4Addr>,
}

#[cfg(any(target_os = "linux", test))]
mod rotation {
    use super::*;
    use crate::AttachmentId;
    use std::collections::BTreeMap;

    pub(crate) const NAMES_PER_CLIENT: usize = 64;

    #[derive(Default)]
    pub(crate) struct Rotation(BTreeMap<AttachmentId, BTreeMap<EndpointName, usize>>);

    impl Rotation {
        pub(crate) fn retain(&mut self, live: impl Fn(AttachmentId) -> bool) {
            self.0.retain(|client, _| live(*client));
        }

        pub(crate) fn order(
            &mut self,
            client: AttachmentId,
            name: &EndpointName,
            mut addresses: AddressGroups,
        ) -> Vec<Ipv4Addr> {
            let names = self.0.entry(client).or_default();
            if !names.contains_key(name) && names.len() == NAMES_PER_CLIENT {
                names.pop_first();
            }
            let turn = names.entry(name.clone()).or_default();
            for group in [&mut addresses.local, &mut addresses.remote] {
                if !group.is_empty() {
                    let offset = *turn % group.len();
                    group.rotate_left(offset);
                }
            }
            *turn = turn.wrapping_add(1);
            addresses.local.extend(addresses.remote);
            addresses.local
        }

        /// The ordered answer to `query` for `lookup`. `None` is SERVFAIL;
        /// an empty answer is NXDOMAIN.
        ///
        /// Only a question for IPv4 addresses takes a turn. Most clients ask
        /// for IPv4 and IPv6 before they connect. Two turns for each
        /// connection would skip half of an even number of replicas.
        pub(crate) fn answer(
            &mut self,
            client: AttachmentId,
            name: &EndpointName,
            query: &[u8],
            lookup: Lookup,
        ) -> Option<Vec<Ipv4Addr>> {
            match lookup {
                Lookup::Groups(groups) if asks_for_addresses(query) => {
                    Some(self.order(client, name, groups))
                }
                Lookup::Groups(mut groups) => {
                    groups.local.extend(groups.remote);
                    Some(groups.local)
                }
                Lookup::Absent => Some(Vec::new()),
                Lookup::Unavailable => None,
            }
        }
    }

    #[test]
    fn rotates_groups_independently_per_querier_and_name() {
        let mut rotation = Rotation::default();
        let name: EndpointName = String::from("svc-test").try_into().unwrap();
        let other: EndpointName = String::from("svc-other").try_into().unwrap();
        let first = uuid::Uuid::from_u128(1).try_into().unwrap();
        let second = uuid::Uuid::from_u128(2).try_into().unwrap();
        let addresses = |group: &[u8]| {
            group
                .iter()
                .map(|&last| Ipv4Addr::new(10, 128, 0, last))
                .collect::<Vec<_>>()
        };
        let mut order = |client, name: &EndpointName| {
            rotation.order(
                client,
                name,
                AddressGroups {
                    local: addresses(&[2, 3]),
                    remote: addresses(&[4, 5, 6]),
                },
            )
        };
        assert_eq!(order(first, &name), addresses(&[2, 3, 4, 5, 6]));
        assert_eq!(order(first, &name), addresses(&[3, 2, 5, 6, 4]));
        assert_eq!(order(first, &other), addresses(&[2, 3, 4, 5, 6]));
        assert_eq!(order(second, &name), addresses(&[2, 3, 4, 5, 6]));
        assert_eq!(order(first, &name), addresses(&[2, 3, 6, 4, 5]));
        for index in 0..=NAMES_PER_CLIENT {
            order(first, &format!("svc-{index}").try_into().unwrap());
        }
        assert_eq!(order(second, &name), addresses(&[3, 2, 5, 6, 4]));
        rotation.retain(|client| client != first);
        assert_eq!(rotation.0.len(), 1);
    }
}

#[cfg(test)]
pub(crate) use rotation::NAMES_PER_CLIENT;
#[cfg(any(target_os = "linux", test))]
pub(crate) use rotation::Rotation;
