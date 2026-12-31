//! Native-endian Linux Netlink UAPI. Socket addresses preserve network order.
use crate::{AppliedRevision, EnforcedPeer, Gate, PeerStats, ProjectPrefix, PublicKey, Tick};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) const REQUEST: u16 = 1;
pub(super) const ACK: u16 = 4;
pub(super) const DUMP: u16 = 0x300;
pub(super) const CREATE_EXCLUSIVE: u16 = 0x600;
pub(super) const ECHO: u16 = 8;
pub(super) const ERROR: u16 = 2;
pub(super) const DONE: u16 = 3;
pub(super) const INTERRUPTED: u16 = 0x10;
pub(super) const GENL_CONTROL: u16 = 0x10;
pub(super) const NEW_LINK: u16 = 16;
pub(super) const DEL_LINK: u16 = 17;
pub(super) const GET_LINK: u16 = 18;
pub(super) const NEW_ADDR: u16 = 20;
pub(super) const DEL_ADDR: u16 = 21;
pub(super) const GET_ADDR: u16 = 22;
pub(super) const NEW_ROUTE: u16 = 24;
pub(super) const DEL_ROUTE: u16 = 25;
pub(super) const GET_ROUTE: u16 = 26;
pub(super) const NEW_RULE: u16 = 32;
pub(super) const GET_RULE: u16 = 34;
const NESTED: u16 = 0x8000;
const INET: u16 = 2;
const INET6: u16 = 10;
const WG_REPLACE_PEERS: u32 = 1;
const WG_REMOVE_PEER: u32 = 1;
const WG_REPLACE_ALLOWED: u32 = 2;
const WG_UPDATE_ONLY: u32 = 4;

pub(super) fn live_renewal(
    now: Tick,
    stamp: Option<AppliedRevision>,
    previous: Gate,
    next: Gate,
) -> bool {
    crate::continuous_grant(now, stamp, Some(previous), Some(next))
}

pub(super) fn malformed() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Linux netlink response")
}

pub(super) fn u16_at(bytes: &[u8], offset: usize) -> io::Result<u16> {
    Ok(u16::from_ne_bytes(fixed(bytes, offset)?))
}

pub(super) fn u32_at(bytes: &[u8], offset: usize) -> io::Result<u32> {
    Ok(u32::from_ne_bytes(fixed(bytes, offset)?))
}

pub(super) fn u64_at(bytes: &[u8], offset: usize) -> io::Result<u64> {
    Ok(u64::from_ne_bytes(fixed(bytes, offset)?))
}

fn fixed<const N: usize>(bytes: &[u8], offset: usize) -> io::Result<[u8; N]> {
    bytes
        .get(offset..offset + N)
        .ok_or_else(malformed)?
        .try_into()
        .map_err(|_| malformed())
}

#[derive(Clone, Copy)]
pub(super) struct Attr<'a>(pub u16, pub &'a [u8]);

pub(super) fn attrs(mut bytes: &[u8]) -> io::Result<Vec<Attr<'_>>> {
    let mut result = Vec::new();
    while !bytes.is_empty() {
        let len = usize::from(u16_at(bytes, 0)?);
        if len < 4 || len.next_multiple_of(4) > bytes.len() {
            return Err(malformed());
        }
        result.push(Attr(u16_at(bytes, 2)? & 0x3fff, &bytes[4..len]));
        bytes = &bytes[len.next_multiple_of(4)..];
    }
    Ok(result)
}

pub(super) fn attr(out: &mut Vec<u8>, kind: u16, value: &[u8]) {
    let len = u16::try_from(value.len() + 4).expect("bounded netlink attribute");
    out.extend(len.to_ne_bytes());
    out.extend(kind.to_ne_bytes());
    out.extend(value);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn nested(out: &mut Vec<u8>, kind: u16, values: &[u8]) {
    attr(out, kind | NESTED, values);
}

fn string(out: &mut Vec<u8>, kind: u16, value: &str) {
    let mut value = value.as_bytes().to_vec();
    value.push(0);
    attr(out, kind, &value);
}

pub(super) fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes.strip_suffix(&[0]).ok_or_else(malformed)?).map_err(|_| malformed())
}

pub(super) struct Message<'a> {
    pub kind: u16,
    pub flags: u16,
    pub sequence: u32,
    pub data: &'a [u8],
}

pub(super) fn messages(mut data: &[u8]) -> io::Result<Vec<Message<'_>>> {
    let mut result = Vec::new();
    while !data.is_empty() {
        let len = u32_at(data, 0)? as usize;
        if len < 16 || len.next_multiple_of(4) > data.len() {
            return Err(malformed());
        }
        result.push(Message {
            kind: u16_at(data, 4)?,
            flags: u16_at(data, 6)?,
            sequence: u32_at(data, 8)?,
            data: &data[16..len],
        });
        data = &data[len.next_multiple_of(4)..];
    }
    Ok(result)
}

pub(super) fn ack<'a>(
    message: &Message<'a>,
    expected: &[u8; 16],
) -> io::Result<Option<(i32, Option<&'a str>)>> {
    let error = status(message.data)?;
    if message.data.get(4..16) != Some(&expected[..12]) || message.data.len() < 20 {
        return Err(malformed());
    }
    let payload = if error == 0 || message.flags & 0x100 != 0 {
        20 // NLM_F_CAPPED
    } else {
        4 + (u32_at(expected, 0)? as usize).next_multiple_of(4)
    };
    status_result(message, error, payload)
}

pub(super) fn done<'a>(message: &Message<'a>) -> io::Result<Option<(i32, Option<&'a str>)>> {
    status_result(message, status(message.data)?, 4)
}

fn status(data: &[u8]) -> io::Result<i32> {
    let error = u32_at(data, 0)? as i32;
    if error > 0 {
        return Err(malformed());
    }
    error.checked_neg().ok_or_else(malformed)
}

fn status_result<'a>(
    message: &Message<'a>,
    error: i32,
    offset: usize,
) -> io::Result<Option<(i32, Option<&'a str>)>> {
    let tail = message.data.get(offset..).ok_or_else(malformed)?;
    let mut detail = None;
    if message.flags & 0x200 != 0 {
        for Attr(kind, value) in attrs(tail)? {
            if kind == 1 {
                detail = Some(text(value)?);
            }
        }
    } else if !tail.is_empty() {
        return Err(malformed());
    }
    Ok((error != 0).then_some((error, detail)))
}

pub(super) fn request(kind: u16, flags: u16, sequence: u32, body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(16 + body.len());
    bytes.extend(((16 + body.len()) as u32).to_ne_bytes());
    bytes.extend(kind.to_ne_bytes());
    bytes.extend((REQUEST | flags).to_ne_bytes());
    bytes.extend(sequence.to_ne_bytes());
    bytes.extend([0; 4]);
    bytes.extend(body);
    bytes
}

#[derive(Default)]
pub(super) struct Link {
    pub index: u32,
    pub name: String,
    pub owner: String,
    pub kind: String,
    pub peer: Option<u32>,
    pub namespace: Option<u32>,
    pub master: Option<u32>,
    pub up: bool,
    pub qdisc: String,
    pub mtu: Option<u32>,
    /// IFLA_GROUP. The adapter sets its creation nonce here at registration.
    pub group: Option<u32>,
}

pub(super) fn link(data: &[u8]) -> io::Result<Link> {
    let mut result = Link {
        index: u32_at(data, 4)?,
        up: u32_at(data, 8)? & 1 != 0,
        ..Link::default()
    };
    for Attr(kind, value) in attrs(data.get(16..).ok_or_else(malformed)?)? {
        match kind {
            3 => result.name = text(value)?.to_owned(),
            4 => result.mtu = Some(u32_at(value, 0)?),
            5 => result.peer = Some(u32_at(value, 0)?),
            6 => result.qdisc = text(value)?.to_owned(),
            10 => result.master = Some(u32_at(value, 0)?),
            18 => {
                for Attr(kind, value) in attrs(value)? {
                    if kind == 1 {
                        result.kind = text(value)?.to_owned();
                    }
                }
            }
            20 => result.owner = text(value)?.to_owned(),
            27 => result.group = Some(u32_at(value, 0)?),
            37 => result.namespace = Some(u32_at(value, 0)?),
            _ => {}
        }
    }
    Ok(result)
}

pub(super) fn link_request(index: u32, up: Option<bool>) -> Vec<u8> {
    let mut bytes = vec![0; 16];
    bytes[4..8].copy_from_slice(&index.to_ne_bytes());
    if let Some(up) = up {
        bytes[8..12].copy_from_slice(&u32::from(up).to_ne_bytes());
        bytes[12..16].copy_from_slice(&1_u32.to_ne_bytes());
    }
    bytes
}

pub(super) fn named_link(name: &str) -> Vec<u8> {
    let mut bytes = link_request(0, None);
    string(&mut bytes, 3, name);
    bytes
}

pub(super) fn set_link_mtu(index: u32, mtu: u32) -> Vec<u8> {
    let mut bytes = link_request(index, None);
    attr(&mut bytes, 4, &mtu.to_ne_bytes());
    bytes
}

pub(super) fn disable_ipv6_autoconfiguration(index: u32) -> Vec<u8> {
    let mut bytes = link_request(index, None);
    let mut ipv6 = Vec::new();
    attr(&mut ipv6, 8, &[1]); // IFLA_INET6_ADDR_GEN_MODE = IN6_ADDR_GEN_MODE_NONE
    let mut families = Vec::new();
    nested(&mut families, INET6, &ipv6);
    nested(&mut bytes, 26, &families); // IFLA_AF_SPEC
    bytes
}

/// The kernel applies IFLA_GROUP before it registers the new device, so the
/// creation nonce is visible from the first moment the link exists.
pub(super) fn create_link(name: &str, nonce: u32) -> Vec<u8> {
    let mut bytes = named_link(name);
    attr(&mut bytes, 27, &nonce.to_ne_bytes());
    let mut info = Vec::new();
    string(&mut info, 1, "wireguard");
    nested(&mut bytes, 18, &info);
    bytes
}

/// A link of `kind` with the kernel's own choices for everything else.
pub(super) fn create_kind(name: &str, kind: &str) -> Vec<u8> {
    let mut bytes = named_link(name);
    let mut info = Vec::new();
    string(&mut info, 1, kind);
    nested(&mut bytes, 18, &info);
    bytes
}

/// The group of a link the host created for the mesh namespace. It tells such
/// a link from one the adapter created inside, whose group is a random nonce.
pub(super) const HOST_LINK_GROUP: u32 = 0x6376_6c68;

/// Create the link in the network namespace behind `namespace` while its
/// WireGuard sockets stay in the caller's.
pub(super) fn create_host_link(name: &str, namespace: i32) -> Vec<u8> {
    let mut bytes = create_link(name, HOST_LINK_GROUP);
    attr(&mut bytes, 28, &namespace.to_ne_bytes()); // IFLA_NET_NS_FD
    bytes
}

pub(super) fn set_link_alias(index: u32, owner: &str) -> Vec<u8> {
    let mut bytes = link_request(index, None);
    string(&mut bytes, 20, owner);
    bytes
}

pub(super) fn owned_wireguard(
    link: Option<Link>,
    name: &str,
    owner: &str,
) -> io::Result<Option<u32>> {
    let Some(link) = link.filter(|link| link.name == name) else {
        return Ok(None);
    };
    if link.index == 0 || link.kind != "wireguard" || link.owner != owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "foreign Linux mesh interface {name}; remove an abandoned unmarked link only after verifying ownership"
            ),
        ));
    }
    Ok(Some(link.index))
}

pub(super) const MAX_CREATION_NONCE: u32 = i32::MAX as u32;

/// Contents of the create intent persisted before the exclusive creation.
pub(super) fn creation_intent(boot: Uuid, name: &str, nonce: u32) -> String {
    format!("{boot}\n{name}\n{nonce:08x}\n")
}

/// The nonce of a create intent written in this boot for this interface.
/// Any other or older intent gives no ownership evidence.
pub(super) fn intent_nonce(intent: &str, boot: Uuid, name: &str) -> Option<u32> {
    let mut lines = intent.strip_suffix('\n')?.split('\n');
    let (intent_boot, intent_name, nonce) = (lines.next()?, lines.next()?, lines.next()?);
    if lines.next().is_some()
        || intent_boot != boot.to_string()
        || intent_name != name
        || nonce.len() != 8
        || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    u32::from_str_radix(nonce, 16)
        .ok()
        .filter(|nonce| (1..=MAX_CREATION_NONCE).contains(nonce))
}

/// An unmarked link is the adapter's own interrupted creation only when it
/// carries the nonce from the matching intent. A link created by anyone else
/// with the same name is left untouched.
pub(super) fn inert_unmarked(link: &Link, name: &str, nonce: Option<u32>, device: &Device) -> bool {
    nonce.is_some_and(|nonce| (1..=MAX_CREATION_NONCE).contains(&nonce))
        && link.group == nonce
        && link.name == name
        && link.index != 0
        && link.kind == "wireguard"
        && link.owner.is_empty()
        && !link.up
        && !device.has_key
        && device.port == Some(0)
        && device.mark == Some(0)
}

pub(super) fn outside_queue_free(outside: &Link, bridge: &Link, links: &[Link]) -> io::Result<u32> {
    let mut uplinks = links
        .iter()
        .filter(|link| link.master == Some(bridge.index) && link.index != outside.index);
    let uplink = uplinks
        .next()
        .ok_or_else(|| io::Error::other("mesh outside bridge has no uplink"))?;
    if uplinks.next().is_some() || uplink.owner != bridge.owner {
        return Err(io::Error::other(
            "mesh outside bridge must have one owned uplink",
        ));
    }
    for link in [outside, bridge, uplink] {
        #[cfg(all(test, target_os = "linux", feature = "linux-wire-tests"))]
        if link.index == uplink.index
            && std::env::var("MESH_FIXTURE_MUTATION").as_deref() == Ok("downstream-qdisc")
        {
            continue;
        }
        if !(link.qdisc == "noqueue" || (!link.up && link.qdisc == "noop")) {
            return Err(io::Error::other(format!(
                "mesh downstream interface {} requires noqueue, found {:?}",
                link.name, link.qdisc
            )));
        }
    }
    Ok(uplink.index)
}

pub(super) fn prefix(ip: IpAddr) -> (u16, u8, Vec<u8>) {
    match ip {
        IpAddr::V4(ip) => (INET, 32, ip.octets().to_vec()),
        IpAddr::V6(ip) => (INET6, 128, ip.octets().to_vec()),
    }
}

fn ip(family: u16, bytes: &[u8]) -> io::Result<IpAddr> {
    match family {
        INET if bytes.len() == 4 => Ok(Ipv4Addr::from(fixed(bytes, 0)?).into()),
        INET6 if bytes.len() == 16 => Ok(Ipv6Addr::from(fixed(bytes, 0)?).into()),
        _ => Err(malformed()),
    }
}

pub(super) fn address_request(index: u32, address: IpAddr, length: u8) -> Vec<u8> {
    let (family, _, value) = prefix(address);
    let mut bytes = vec![family as u8, length, 0, 0];
    bytes.extend(index.to_ne_bytes());
    attr(&mut bytes, 1, &value);
    attr(&mut bytes, 2, &value);
    bytes
}

pub(super) fn overlay_address_request(index: u32, address: IpAddr) -> Vec<u8> {
    let (_, length, _) = prefix(address);
    let mut bytes = address_request(index, address, length);
    if address.is_ipv6() {
        // IFA_FLAGS: no DAD on the isolated tunnel, and no kernel prefix
        // route. The reconciler owns all unicast routes through this link.
        attr(&mut bytes, 8, &0x202_u32.to_ne_bytes());
    }
    bytes
}

pub(super) fn address(data: &[u8], index: u32) -> io::Result<Option<(IpAddr, u8)>> {
    if u32_at(data, 4)? != index {
        return Ok(None);
    }
    let family = data[0].into();
    let raw = attrs(&data[8..])?;
    raw.iter()
        .find(|field| field.0 == 2)
        .or_else(|| raw.iter().find(|field| field.0 == 1))
        .map(|field| ip(family, field.1).map(|address| (address, data[1])))
        .transpose()
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum TunnelRoute {
    Host(IpAddr),
    Project(ProjectPrefix),
}

impl TunnelRoute {
    fn fields(self) -> (u16, u8, Vec<u8>) {
        match self {
            Self::Host(address) => prefix(address),
            Self::Project(project) => (
                INET,
                ProjectPrefix::LENGTH,
                Ipv4Addr::from(project).octets().to_vec(),
            ),
        }
    }

    fn from_wire(address: IpAddr, length: u8) -> io::Result<Self> {
        if let IpAddr::V4(address) = address {
            if length == ProjectPrefix::LENGTH {
                return ProjectPrefix::try_from(address)
                    .map(Self::Project)
                    .map_err(|_| malformed());
            }
        }
        crate::require_host_prefix(address, length)?;
        Ok(Self::Host(address))
    }

    pub(super) fn all<'a>(
        addresses: &'a BTreeSet<IpAddr>,
        projects: &'a BTreeSet<ProjectPrefix>,
    ) -> impl Iterator<Item = Self> + 'a {
        addresses
            .iter()
            .copied()
            .map(Self::Host)
            .chain(projects.iter().copied().map(Self::Project))
    }
}

pub(super) fn route_request(index: u32, route: TunnelRoute) -> Vec<u8> {
    let (family, length, value) = route.fields();
    // IPv4 uses link scope. Linux reports IPv6 routes with universe scope.
    let scope = if family == INET6 { 0 } else { 253 };
    let mut bytes = vec![family as u8, length, 0, 0, 254, 99, scope, 1, 0, 0, 0, 0];
    attr(&mut bytes, 1, &value);
    attr(&mut bytes, 4, &index.to_ne_bytes());
    bytes
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct KernelRoute {
    pub target: TunnelRoute,
    pub metric: u32,
}

impl KernelRoute {
    pub(super) fn expected(target: TunnelRoute) -> Self {
        let metric = match target {
            TunnelRoute::Host(IpAddr::V6(_)) => 1024, // IP6_RT_PRIO_USER
            _ => 0,
        };
        Self { target, metric }
    }

    pub(super) fn delete_request(self, index: u32) -> Vec<u8> {
        let mut body = route_request(index, self.target);
        attr(&mut body, 6, &self.metric.to_ne_bytes());
        body
    }
}

pub(super) fn route(data: &[u8], index: u32) -> io::Result<Option<KernelRoute>> {
    let header = data.get(..12).ok_or_else(malformed)?;
    let scope = match u16::from(header[0]) {
        INET => 253,
        INET6 => 0,
        _ => return Ok(None),
    };
    if header[2..8] != [0, 0, 254, 99, scope, 1] {
        return Ok(None);
    }
    let attrs = attrs(&data[12..])?;
    if !attrs
        .iter()
        .any(|field| field.0 == 4 && u32_at(field.1, 0).ok() == Some(index))
    {
        return Ok(None);
    }
    if attrs.iter().any(|field| {
        matches!(field.0, 5 | 9 | 18 | 30)
            || (field.0 == 15 && u32_at(field.1, 0).ok() != Some(254))
    }) {
        return Err(io::Error::other(
            "unexpected next hop or table for mesh host route",
        ));
    }
    attrs
        .iter()
        .find(|field| field.0 == 1)
        .map(|field| {
            let address = ip(header[0].into(), field.1)?;
            let target = TunnelRoute::from_wire(address, header[1])?;
            let metric = attrs.iter().find(|field| field.0 == 6).map_or_else(
                || Ok(KernelRoute::expected(target).metric),
                |field| u32_at(field.1, 0),
            )?;
            Ok(KernelRoute { target, metric })
        })
        .transpose()
}

/// Admit only the bridge address route that the project network engine
/// creates. An operator route, next hop or foreign interface still fails
/// the mesh transport check.
pub(super) fn project_bridge(link: &Link) -> bool {
    let Some((root, hash)) = link
        .owner
        .strip_prefix("canaveral-network:")
        .and_then(|owner| owner.split_once(':'))
    else {
        return false;
    };
    link.kind == "bridge"
        && root.parse::<uuid::Uuid>().is_ok()
        && hash.len() == 64
        && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        && link.name.strip_prefix("cb") == hash.get(..12)
}

pub(super) fn project_bridge_route(data: &[u8]) -> io::Result<bool> {
    let header = data.get(..12).ok_or_else(malformed)?;
    if header[..8] != [INET as u8, ProjectPrefix::LENGTH, 0, 0, 254, 2, 253, 1] {
        return Ok(false);
    }
    let fields = attrs(&data[12..])?;
    if fields.iter().any(|field| {
        matches!(field.0, 5 | 9 | 18 | 30)
            || (field.0 == 15 && u32_at(field.1, 0).ok() != Some(254))
    }) {
        return Ok(false);
    }
    let field = |key| {
        fields
            .iter()
            .find(|field| field.0 == key)
            .map(|field| field.1)
    };
    let Some(destination) = field(1) else {
        return Ok(false);
    };
    let destination = Ipv4Addr::from(<[u8; 4]>::try_from(destination).map_err(|_| malformed())?);
    Ok(ProjectPrefix::try_from(destination).is_ok()
        && field(7)
            .is_some_and(|source| source == Ipv4Addr::from(u32::from(destination) + 1).octets()))
}

/// The link that takes project traffic to the internet, created by the
/// project network engine. It never carries mesh traffic: only
/// [`internet_rule`] leads to its default route.
const INTERNET_LINK: &str = "cvl-wan";
/// The routing table that holds only the default route through that link.
const INTERNET_TABLE: u32 = 4266;

/// The owned internet link, whose other end is in the host's namespace.
pub(super) fn internet_link(link: &Link) -> bool {
    link.name == INTERNET_LINK
        && link.kind == "veth"
        && link.namespace.is_some()
        && link
            .owner
            .strip_prefix("canaveral-internet:")
            .is_some_and(|owner| owner.parse::<uuid::Uuid>().is_ok())
}

/// Admit only the two routes of the internet link: its own /30 in the main
/// table, and the default route in the table of its own. A default route in
/// any other table could carry mesh transport around the gate.
pub(super) fn internet_route(data: &[u8]) -> io::Result<bool> {
    let header = data.get(..12).ok_or_else(malformed)?;
    let fields = attrs(&data[12..])?;
    // Multipath, a gateway of another family and next-hop objects.
    if fields.iter().any(|field| matches!(field.0, 9 | 18 | 30)) {
        return Ok(false);
    }
    let address = |key| {
        fields
            .iter()
            .find(|field| field.0 == key)
            .and_then(|field| <[u8; 4]>::try_from(field.1).ok())
            .map(Ipv4Addr::from)
    };
    let table = fields
        .iter()
        .find(|field| field.0 == 15)
        .and_then(|field| u32_at(field.1, 0).ok());
    // The /30s of 169.254.242.0/24: the host's end first, then this one.
    let end = |address: Ipv4Addr, offset: u8| {
        let [a, b, c, d] = address.octets();
        [a, b, c] == [169, 254, 242] && d % 4 == offset
    };
    Ok(match header[..8] {
        [2, 30, 0, 0, 254, 2, 253, 1] => {
            table == Some(254)
                && address(5).is_none()
                && address(1).is_some_and(|base| {
                    end(base, 0) && address(7) == Some(Ipv4Addr::from(u32::from(base) + 2))
                })
        }
        [2, 0, 0, 0, _, OWNED_ROUTE_PROTOCOL, 0, 1] => {
            table == Some(INTERNET_TABLE)
                && address(1).is_none()
                && address(5).is_some_and(|gateway| end(gateway, 1))
        }
        _ => false,
    })
}

/// Whether a routing rule leaves the internet table to project traffic: it
/// leads elsewhere, or selects as the source the project pool or this end of
/// the link, or a socket bound to the link. Mesh transport has none of them.
pub(super) fn internet_rule(data: &[u8]) -> io::Result<bool> {
    const INVERT: u32 = 2;
    let header = data.get(..12).ok_or_else(malformed)?;
    let fields = attrs(&data[12..])?;
    let field = |key| {
        fields
            .iter()
            .find(|field| field.0 == key)
            .map(|field| field.1)
    };
    let table = field(15).map_or(Ok(u32::from(header[4])), |table| u32_at(table, 0))?;
    if table != INTERNET_TABLE {
        return Ok(true);
    }
    let project = header[2] == 12 && field(2) == Some(&[10, 128, 0, 0]);
    let bound = field(17).is_some_and(|name| text(name).is_ok_and(|name| name == INTERNET_LINK));
    let own = header[2] == 32
        && field(2).is_some_and(|source| matches!(source, [169, 254, 242, last] if last % 4 == 2));
    Ok(u32_at(header, 8)? & INVERT == 0 && (project || bound || own))
}

/// The route protocol Canaveral marks its own routes with: the worker's
/// tunnel routes and the provisioner's host routes to mesh endpoints.
pub const OWNED_ROUTE_PROTOCOL: u8 = 99;
const FIB_MATCH: u32 = 0x2000;

/// A lookup of the route the kernel would use for one IPv4 destination.
/// With `RTM_F_FIB_MATCH` the reply describes the matched route itself,
/// so its prefix length and protocol are those of the installed entry.
pub(super) fn fib_match_request(destination: Ipv4Addr) -> Vec<u8> {
    let mut body = vec![INET as u8, 32, 0, 0, 0, 0, 0, 0];
    body.extend_from_slice(&FIB_MATCH.to_ne_bytes());
    attr(&mut body, 1, &destination.octets());
    body
}

/// The matched route of a [`fib_match_request`] reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatchedRoute {
    pub prefix: u8,
    pub protocol: u8,
    pub unicast: bool,
}

pub(super) fn matched_route(data: &[u8]) -> io::Result<MatchedRoute> {
    let header = data.get(..12).ok_or_else(malformed)?;
    if u16::from(header[0]) != INET || header[1] > 32 {
        return Err(malformed());
    }
    Ok(MatchedRoute {
        prefix: header[1],
        protocol: header[5],
        unicast: header[7] == 1,
    })
}

pub(super) fn overlay_route(
    data: &[u8],
    index: u32,
    local_addresses: &std::collections::BTreeSet<IpAddr>,
) -> io::Result<Option<KernelRoute>> {
    let header = data.get(..12).ok_or_else(malformed)?;
    let fields = attrs(&data[12..])?;
    if !fields
        .iter()
        .any(|field| field.0 == 4 && u32_at(field.1, 0).ok() == Some(index))
    {
        return Ok(None);
    }
    let table = fields
        .iter()
        .find(|field| field.0 == 15)
        .map_or_else(|| Ok(u32::from(header[4])), |field| u32_at(field.1, 0))?;
    let destination = fields
        .iter()
        .find(|field| field.0 == 1)
        .map(|field| ip(header[0].into(), field.1))
        .transpose()?;
    let protocol = header[5];
    let scope = header[6];
    let kind = header[7];

    // The local table holds the address itself for local delivery. Linux
    // also installs the IPv6 multicast route there on interface startup.
    // Neither entry is a unicast path. Admit only those exact kernel forms.
    if table == 255
        && protocol == 2
        && header[2..4] == [0, 0]
        && !fields
            .iter()
            .any(|field| matches!(field.0, 5 | 9 | 18 | 21 | 22 | 30))
    {
        let local = kind == 2
            && destination.is_some_and(|address| {
                local_addresses.contains(&address)
                    && header[1] == prefix(address).1
                    && scope == if address.is_ipv6() { 0 } else { 254 }
            });
        let multicast = kind == 5
            && scope == 0
            && header[1] == 8
            && destination == Some(Ipv6Addr::from(0xff00_u128 << 112).into());
        if local || multicast {
            return Ok(None);
        }
    }

    let unexpected = || {
        let destination =
            destination.map_or_else(|| "default".into(), |address| address.to_string());
        format!(
            "unmanaged route through Linux WireGuard interface: destination={destination}/{} table={table} protocol={protocol} scope={scope} type={kind}",
            header[1]
        )
    };
    // The worker cannot remove a route it does not own, so this drift needs
    // an operator rather than another rewrite.
    match route(data, index) {
        Ok(Some(address)) => Ok(Some(address)),
        Ok(None) => Err(crate::NeedsOperator::error(
            io::ErrorKind::InvalidData,
            unexpected(),
        )),
        Err(error) => Err(crate::NeedsOperator::error(
            error.kind(),
            format!("{}: {error}", unexpected()),
        )),
    }
}

/// Whether one receive on the route notification socket may concern the
/// interface. Unreadable or truncated input counts as a change, since the
/// worker verifies by dump. A zero-byte receive means the socket closed.
pub(super) fn route_change(received: &[u8], truncated: bool, index: u32) -> io::Result<bool> {
    if truncated {
        return Ok(true);
    }
    if received.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "route notification socket closed",
        ));
    }
    Ok(messages(received).map_or(true, |messages| {
        messages.into_iter().any(|message| {
            matches!(message.kind, NEW_ROUTE | DEL_ROUTE)
                && attrs(message.data.get(12..).unwrap_or_default()).map_or(true, |fields| {
                    fields
                        .iter()
                        .any(|field| field.0 == 4 && u32_at(field.1, 0).ok() == Some(index))
                })
        })
    }))
}

pub(super) fn family_request() -> Vec<u8> {
    let mut bytes = vec![3, 2, 0, 0];
    string(&mut bytes, 2, "wireguard");
    bytes
}

pub(super) fn family(data: &[u8]) -> io::Result<u16> {
    for Attr(kind, value) in attrs(data.get(4..).ok_or_else(malformed)?)? {
        if kind == 1 {
            return u16_at(value, 0);
        }
    }
    Err(malformed())
}

fn wg_request(command: u8, index: u32) -> Vec<u8> {
    let mut bytes = vec![command, 1, 0, 0];
    attr(&mut bytes, 1, &index.to_ne_bytes());
    bytes
}

pub(super) fn get_peers(index: u32) -> Vec<u8> {
    wg_request(0, index)
}

/// Exact size, so the buffer holding the private key never reallocates.
const SET_DEVICE_BYTES: usize = 64;

pub(super) fn set_device(index: u32, private: &PublicKey, port: u16) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(SET_DEVICE_BYTES));
    bytes.extend(wg_request(1, index));
    attr(&mut bytes, 3, private);
    attr(&mut bytes, 6, &port.to_ne_bytes());
    attr(&mut bytes, 7, &0_u32.to_ne_bytes());
    debug_assert_eq!(bytes.len(), SET_DEVICE_BYTES);
    bytes
}

pub(super) fn clear_peers(index: u32) -> Vec<u8> {
    let mut bytes = wg_request(1, index);
    attr(&mut bytes, 5, &WG_REPLACE_PEERS.to_ne_bytes());
    bytes
}

pub(super) fn replace_peers<'a>(
    index: u32,
    peers: impl IntoIterator<
        Item = (
            &'a PublicKey,
            &'a BTreeSet<IpAddr>,
            &'a BTreeSet<ProjectPrefix>,
            Option<SocketAddr>,
        ),
    >,
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut header = clear_peers(index);
    let mut group = Vec::new();
    for (key, addresses, projects, endpoint) in peers {
        let fields = peer_fields(
            key,
            WG_REPLACE_ALLOWED,
            Some((addresses, projects)),
            endpoint,
        );
        if group.len() + fields.len() + 4 > 16 * 1024 {
            nested(&mut header, 8, &group);
            frames.push(header);
            header = wg_request(1, index);
            group.clear();
        }
        nested(&mut group, 0, &fields);
    }
    if !group.is_empty() {
        nested(&mut header, 8, &group);
    }
    frames.push(header);
    frames
}

pub(super) fn set_peer(
    index: u32,
    key: &PublicKey,
    addresses: &BTreeSet<IpAddr>,
    projects: &BTreeSet<ProjectPrefix>,
    endpoint: Option<SocketAddr>,
) -> Vec<u8> {
    peer_request(
        index,
        key,
        WG_REPLACE_ALLOWED,
        Some((addresses, projects)),
        endpoint,
    )
}

pub(super) fn remove_peer(index: u32, key: &PublicKey) -> Vec<u8> {
    peer_request(index, key, WG_REMOVE_PEER | WG_UPDATE_ONLY, None, None)
}

pub(super) fn set_endpoint(index: u32, key: &PublicKey, endpoint: SocketAddr) -> Vec<u8> {
    peer_request(index, key, WG_UPDATE_ONLY, None, Some(endpoint))
}

fn peer_request(
    index: u32,
    key: &PublicKey,
    flags: u32,
    addresses: Option<(&BTreeSet<IpAddr>, &BTreeSet<ProjectPrefix>)>,
    endpoint: Option<SocketAddr>,
) -> Vec<u8> {
    let mut bytes = wg_request(1, index);
    let fields = peer_fields(key, flags, addresses, endpoint);
    let mut peers = Vec::new();
    nested(&mut peers, 0, &fields);
    nested(&mut bytes, 8, &peers);
    bytes
}

fn peer_fields(
    key: &PublicKey,
    flags: u32,
    addresses: Option<(&BTreeSet<IpAddr>, &BTreeSet<ProjectPrefix>)>,
    endpoint: Option<SocketAddr>,
) -> Vec<u8> {
    let mut fields = Vec::new();
    attr(&mut fields, 1, key);
    attr(&mut fields, 3, &flags.to_ne_bytes());
    if let Some(endpoint) = endpoint {
        attr(&mut fields, 4, &socket_address(endpoint));
    }
    if let Some((addresses, projects)) = addresses {
        let mut allowed = Vec::new();
        for route in TunnelRoute::all(addresses, projects) {
            let (family, length, bytes) = route.fields();
            let mut field = Vec::new();
            attr(&mut field, 1, &family.to_ne_bytes());
            attr(&mut field, 2, &bytes);
            attr(&mut field, 3, &[length]);
            nested(&mut allowed, 0, &field);
        }
        nested(&mut fields, 9, &allowed);
    }
    fields
}

fn socket_address(address: SocketAddr) -> Vec<u8> {
    let mut bytes = Vec::new();
    match address {
        SocketAddr::V4(address) => {
            bytes.extend(INET.to_ne_bytes());
            bytes.extend(address.port().to_be_bytes());
            bytes.extend(address.ip().octets());
            bytes.extend([0; 8]);
        }
        SocketAddr::V6(address) => {
            bytes.extend(INET6.to_ne_bytes());
            bytes.extend(address.port().to_be_bytes());
            bytes.extend(address.flowinfo().to_be_bytes());
            bytes.extend(address.ip().octets());
            bytes.extend(address.scope_id().to_ne_bytes());
        }
    }
    bytes
}

fn endpoint(bytes: &[u8]) -> io::Result<SocketAddr> {
    let port = u16::from_be_bytes(fixed(bytes, 2)?);
    match u16_at(bytes, 0)? {
        INET if bytes.len() == 16 => Ok((Ipv4Addr::from(fixed(bytes, 4)?), port).into()),
        INET6 if bytes.len() == 28 => Ok(SocketAddrV6::new(
            Ipv6Addr::from(fixed(bytes, 8)?),
            port,
            u32::from_be_bytes(fixed(bytes, 4)?),
            u32_at(bytes, 24)?,
        )
        .into()),
        _ => Err(malformed()),
    }
}

#[derive(Default)]
pub(super) struct KernelPeer {
    pub addresses: BTreeSet<IpAddr>,
    pub projects: BTreeSet<ProjectPrefix>,
    pub endpoint: Option<SocketAddr>,
    pub stats: PeerStats,
    pub handshake_wall: Option<Duration>,
}

#[derive(Default)]
pub(super) struct Device {
    pub name: Option<String>,
    pub has_key: bool,
    pub public_key: Option<PublicKey>,
    pub port: Option<u16>,
    pub mark: Option<u32>,
}

pub(super) fn device(index: u32, fragments: &[Vec<u8>]) -> io::Result<Device> {
    let mut result = Device::default();
    let mut saw_index = false;
    for fragment in fragments {
        if fragment.get(..4) != Some(&[0, 1, 0, 0]) {
            return Err(malformed());
        }
        for Attr(kind, value) in attrs(&fragment[4..])? {
            match kind {
                1 if u32_at(value, 0)? == index => saw_index = true,
                1 => return Err(malformed()),
                2 => result.name = Some(text(value)?.to_owned()),
                // Inspect the private key in place without copying it.
                3 if value.len() == 32 => result.has_key |= value.iter().any(|byte| *byte != 0),
                3 => return Err(malformed()),
                4 => {
                    let key = PublicKey::try_from(value).map_err(|_| malformed())?;
                    result.has_key |= key != [0; 32];
                    result.public_key = Some(key);
                }
                6 => result.port = Some(u16_at(value, 0)?),
                7 => result.mark = Some(u32_at(value, 0)?),
                _ => {}
            }
        }
    }
    if !saw_index {
        return Err(malformed());
    }
    Ok(result)
}

impl KernelPeer {
    pub(super) fn projection(self) -> EnforcedPeer {
        EnforcedPeer {
            allowed_addresses: self.addresses,
            project_prefixes: self.projects,
            grace: None,
        }
    }
}

pub(super) fn peers(
    index: u32,
    fragments: impl IntoIterator<Item = impl AsRef<[u8]>>,
) -> io::Result<BTreeMap<PublicKey, KernelPeer>> {
    let mut peers = BTreeMap::<PublicKey, KernelPeer>::new();
    let mut saw_index = false;
    for fragment in fragments {
        let fragment = fragment.as_ref();
        for Attr(kind, value) in attrs(fragment.get(4..).ok_or_else(malformed)?)? {
            match kind {
                1 => {
                    if u32_at(value, 0)? != index {
                        return Err(malformed());
                    }
                    saw_index = true;
                }
                8 => {
                    for Attr(_, value) in attrs(value)? {
                        let fields = attrs(value)?;
                        let key = fields
                            .iter()
                            .find(|field| field.0 == 1)
                            .ok_or_else(malformed)?;
                        let key = PublicKey::try_from(key.1).map_err(|_| malformed())?;
                        let peer = peers.entry(key).or_default();
                        for Attr(kind, value) in fields {
                            match kind {
                                2 if value.len() != 32 || value.iter().any(|&byte| byte != 0) => {
                                    return Err(io::Error::other(
                                        "unexpected WireGuard preshared key",
                                    ));
                                }
                                5 if u16_at(value, 0)? != 0 => {
                                    return Err(io::Error::other(
                                        "unexpected WireGuard persistent keepalive",
                                    ));
                                }
                                4 => peer.endpoint = Some(endpoint(value)?),
                                6 => {
                                    let sec = u64_at(value, 0)?;
                                    let ns = u64_at(value, 8)?;
                                    if ns >= 1_000_000_000 {
                                        return Err(malformed());
                                    }
                                    peer.handshake_wall = (sec != 0 || ns != 0)
                                        .then(|| Duration::new(sec, ns as u32));
                                }
                                7 => peer.stats.received_bytes = u64_at(value, 0)?,
                                8 => peer.stats.sent_bytes = u64_at(value, 0)?,
                                9 => {
                                    for Attr(_, nested) in attrs(value)? {
                                        let fields = attrs(nested)?;
                                        let field = |id| {
                                            fields
                                                .iter()
                                                .find(|field| field.0 == id)
                                                .map(|field| field.1)
                                                .ok_or_else(malformed)
                                        };
                                        let address = ip(u16_at(field(1)?, 0)?, field(2)?)?;
                                        let length = <[u8; 1]>::try_from(field(3)?)
                                            .map_err(|_| malformed())?[0];
                                        let inserted =
                                            match TunnelRoute::from_wire(address, length)? {
                                                TunnelRoute::Host(address) => {
                                                    peer.addresses.insert(address)
                                                }
                                                TunnelRoute::Project(prefix) => {
                                                    peer.projects.insert(prefix)
                                                }
                                            };
                                        if !inserted {
                                            return Err(malformed());
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if !saw_index {
        return Err(malformed());
    }
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fib_match_reads_the_matched_route() {
        let request = fib_match_request(Ipv4Addr::new(198, 18, 124, 1));
        assert_eq!(request[..8], [2, 32, 0, 0, 0, 0, 0, 0]);
        assert_eq!(u32_at(&request, 8).unwrap(), FIB_MATCH);
        let fields = attrs(&request[12..]).unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!((fields[0].0, fields[0].1), (1, &[198, 18, 124, 1][..]));
        let mut reply = vec![2, 32, 0, 0, 254, OWNED_ROUTE_PROTOCOL, 0, 1, 0, 0, 0, 0];
        assert_eq!(
            matched_route(&reply).unwrap(),
            MatchedRoute {
                prefix: 32,
                protocol: OWNED_ROUTE_PROTOCOL,
                unicast: true
            }
        );
        // A default route reached after the host route is gone.
        reply[1] = 0;
        reply[5] = 16;
        assert_eq!(matched_route(&reply).unwrap().prefix, 0);
        reply[0] = 10;
        assert!(matched_route(&reply).is_err());
        assert!(matched_route(&reply[..8]).is_err());
    }

    #[test]
    fn renews_only_across_continuous_admission() {
        let stamp = Some(AppliedRevision {
            epoch: 8,
            revision: 5,
        });
        let prior = Gate {
            epoch: 8,
            required_revision: 4,
            deadline: Tick::from_secs(5),
        };
        let next = Gate {
            required_revision: 5,
            deadline: Tick::from_secs(10),
            ..prior
        };
        assert!(live_renewal(Tick::from_secs(4), stamp, prior, next));
        assert!(!live_renewal(Tick::from_secs(5), stamp, prior, next));
        assert!(!live_renewal(
            Tick::from_secs(4),
            stamp,
            prior,
            Gate {
                required_revision: 6,
                ..next
            }
        ));
        assert!(!live_renewal(
            Tick::from_secs(4),
            stamp,
            prior,
            Gate { epoch: 9, ..next }
        ));
        assert!(!live_renewal(Tick::from_secs(4), None, prior, next));
    }

    #[test]
    fn downstream_accepts_only_one_owned_queue_free_uplink() {
        let outside = Link {
            index: 2,
            master: Some(3),
            qdisc: "noqueue".into(),
            ..Link::default()
        };
        let outer = Link {
            index: 3,
            owner: "owner".into(),
            qdisc: "noqueue".into(),
            ..Link::default()
        };
        let mut ports = vec![Link {
            index: 4,
            master: Some(3),
            owner: "owner".into(),
            qdisc: "noqueue".into(),
            ..Link::default()
        }];
        assert_eq!(outside_queue_free(&outside, &outer, &ports).unwrap(), 4);
        ports[0].qdisc = "netem".into();
        assert!(outside_queue_free(&outside, &outer, &ports).is_err());
        ports[0].qdisc = "noqueue".into();
        ports.push(Link {
            index: 5,
            master: Some(3),
            ..Link::default()
        });
        assert!(outside_queue_free(&outside, &outer, &ports).is_err());
    }

    #[test]
    fn abandoned_link_requires_matching_intent_and_inert_native_state() {
        let nonce = Some(0x5eed_0001);
        let mut link = Link {
            index: 7,
            name: "mesh-wg".into(),
            kind: "wireguard".into(),
            group: nonce,
            ..Link::default()
        };
        let mut device = Device {
            port: Some(0),
            mark: Some(0),
            ..Device::default()
        };
        assert!(inert_unmarked(&link, "mesh-wg", nonce, &device));
        assert!(!inert_unmarked(&link, "mesh-wg", None, &device));
        assert!(!inert_unmarked(&link, "another", nonce, &device));
        // An inert link created by anyone else has the default group or a
        // different one, so a matching intent alone is not ownership evidence.
        for group in [None, Some(0), Some(0x5eed_0002)] {
            link.group = group;
            assert!(!inert_unmarked(&link, "mesh-wg", nonce, &device));
        }
        link.group = Some(0);
        assert!(!inert_unmarked(&link, "mesh-wg", Some(0), &device));
        link.group = nonce;
        link.up = true;
        assert!(!inert_unmarked(&link, "mesh-wg", nonce, &device));
        link.up = false;
        device.has_key = true;
        assert!(!inert_unmarked(&link, "mesh-wg", nonce, &device));
        device.has_key = false;
        device.port = Some(51820);
        assert!(!inert_unmarked(&link, "mesh-wg", nonce, &device));
    }

    #[test]
    fn creation_intent_binds_boot_interface_and_nonce() {
        let boot = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        let intent = creation_intent(boot, "mesh-wg", 0x5eed_0001);
        assert_eq!(
            intent,
            "01234567-89ab-cdef-0123-456789abcdef\nmesh-wg\n5eed0001\n"
        );
        assert_eq!(intent_nonce(&intent, boot, "mesh-wg"), Some(0x5eed_0001));
        assert_eq!(intent_nonce(&intent, Uuid::nil(), "mesh-wg"), None);
        assert_eq!(intent_nonce(&intent, boot, "other-wg"), None);
        // A two-line intent carries no creation identity.
        let without_nonce = format!("{boot}\nmesh-wg\n");
        assert_eq!(intent_nonce(&without_nonce, boot, "mesh-wg"), None);
        for broken in [
            creation_intent(boot, "mesh-wg", 0),
            format!("{boot}\nmesh-wg\n5eed0001"),
            format!("{boot}\nmesh-wg\n5eed0001\nextra\n"),
            format!("{boot}\nmesh-wg\n5eed01\n"),
            format!("{boot}\nmesh-wg\n+eed0001\n"),
            format!("{boot}\nmesh-wg\n80000000\n"),
        ] {
            assert_eq!(intent_nonce(&broken, boot, "mesh-wg"), None, "{broken:?}");
        }
    }

    #[test]
    fn device_key_buffer_is_exact_and_private_key_is_not_copied_out() {
        let key = [0x42; 32];
        let body = set_device(7, &key, 51820);
        assert_eq!(
            (body.len(), body.capacity()),
            (SET_DEVICE_BYTES, SET_DEVICE_BYTES)
        );
        assert_eq!(&body[16..48], &key);
        // A privileged device dump carries the private key: it is decoded in
        // place into presence only, and only the public key is kept.
        let mut fragment = wg_request(0, 7);
        attr(&mut fragment, 3, &key);
        attr(&mut fragment, 4, &[0x24; 32]);
        let decoded = device(7, &[fragment]).unwrap();
        assert!(decoded.has_key);
        assert_eq!(decoded.public_key, Some([0x24; 32]));
        let mut unset = wg_request(0, 7);
        attr(&mut unset, 3, &[0; 32]);
        assert!(!device(7, &[unset]).unwrap().has_key);
        let mut short = wg_request(0, 7);
        attr(&mut short, 3, &[1; 31]);
        assert!(device(7, &[short]).is_err());
    }

    #[test]
    fn capped_ack_validates_request_header_and_exposes_extended_error() {
        let request = request(
            NEW_LINK,
            ACK | CREATE_EXCLUSIVE,
            18,
            &create_link("mesh-wg", 1),
        );
        let mut body = (-22_i32).to_ne_bytes().to_vec();
        body.extend(&request[..16]);
        attr(&mut body, 1, b"invalid link attribute\0");
        let message = Message {
            kind: ERROR,
            flags: 0x300,
            sequence: 18,
            data: &body,
        };
        assert_eq!(
            ack(&message, request[..16].try_into().unwrap()).unwrap(),
            Some((22, Some("invalid link attribute")))
        );
        let mut wrong = <[u8; 16]>::try_from(&request[..16]).unwrap();
        wrong[8] ^= 1;
        assert!(ack(&message, &wrong).is_err());
        let short = Message {
            data: &body[..19],
            ..message
        };
        assert!(ack(&short, request[..16].try_into().unwrap()).is_err());
    }

    #[test]
    fn peer_batches_replace_once_and_preserve_every_host_route() {
        let addresses: BTreeSet<_> = (1..=32)
            .map(|host| IpAddr::from([10, 0, 0, host]))
            .collect();
        let keys: Vec<_> = (0..100_u32)
            .map(|id| {
                let mut key = [0; 32];
                key[..4].copy_from_slice(&id.to_ne_bytes());
                key
            })
            .collect();
        let projects = BTreeSet::new();
        let frames = replace_peers(7, keys.iter().map(|key| (key, &addresses, &projects, None)));
        assert!(frames.len() > 1);
        let mut peers = 0;
        for (index, frame) in frames.iter().enumerate() {
            let fields = attrs(&frame[4..]).unwrap();
            assert_eq!(fields.iter().any(|field| field.0 == 5), index == 0);
            let nested_peers = attrs(fields.iter().find(|field| field.0 == 8).unwrap().1).unwrap();
            peers += nested_peers.len();
            for peer in nested_peers {
                let fields = attrs(peer.1).unwrap();
                let routes = fields.iter().find(|field| field.0 == 9).unwrap();
                assert_eq!(attrs(routes.1).unwrap().len(), addresses.len());
            }
        }
        assert_eq!(peers, keys.len());
    }

    // Fixed little-endian fixture for WG_CMD_GET_DEVICE, including a scoped
    // IPv6 endpoint, a public-key fixture and one allowed IPv4 host address.
    // The privileged suite also validates live dumps through this decoder.
    #[test]
    #[cfg(target_endian = "little")]
    fn decodes_wireguard_dump_and_rejects_wider_native_prefix() {
        let mut reply = [
            0, 1, 0, 0, 8, 0, 1, 0, 7, 0, 0, 0, 108, 0, 8, 128, 104, 0, 0, 128, 36, 0, 1, 0, 2, 2,
            2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
            2, 32, 0, 4, 0, 10, 0, 202, 108, 0, 0, 0, 0, 0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 2, 4, 0, 0, 0, 32, 0, 9, 128, 28, 0, 0, 128, 6, 0, 1, 0, 2, 0, 0, 0, 8, 0, 2,
            0, 10, 0, 0, 2, 5, 0, 3, 0, 32, 0, 0, 0,
        ];
        let native = peers(7, [&reply]).unwrap();
        let peer = &native[&[2; 32]];
        assert_eq!(
            peer.addresses,
            BTreeSet::from(["10.0.0.2".parse().unwrap()])
        );
        assert_eq!(peer.endpoint.unwrap().to_string(), "[fe80::2%4]:51820");
        let length = reply.len();
        reply[length - 4] = 24;
        assert_eq!(
            peers(7, [&reply]).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(peers(7, [&reply[..reply.len() - 1]]).is_err());
    }

    #[test]
    fn encodes_exclusive_owned_link_and_validates_frames() {
        let body = create_link("cvl0", 0x5eed_0001);
        let frame = request(NEW_LINK, ACK | CREATE_EXCLUSIVE, 9, &body);
        let reply = messages(&frame).unwrap();
        assert_eq!(reply[0].kind, NEW_LINK);
        assert_eq!(reply[0].flags, REQUEST | ACK | CREATE_EXCLUSIVE);
        assert_eq!(reply[0].sequence, 9);
        let link = link(reply[0].data).unwrap();
        assert_eq!(
            (link.name.as_str(), link.kind.as_str(), link.owner.as_str()),
            ("cvl0", "wireguard", "")
        );
        assert_eq!(link.group, Some(0x5eed_0001));
        let alias = super::link(&set_link_alias(7, "canaveral/fixture")).unwrap();
        assert_eq!(
            (alias.index, alias.owner.as_str()),
            (7, "canaveral/fixture")
        );
        assert!(messages(&frame[..frame.len() - 1]).is_err());
    }

    #[test]
    fn sets_and_reads_back_the_mesh_mtu() {
        // RTM_NEWLINK without NLM_F_CREATE changes only the addressed link.
        let body = set_link_mtu(7, crate::MESH_MTU.into());
        let frame = request(NEW_LINK, ACK, 3, &body);
        let reply = messages(&frame).unwrap();
        assert_eq!(reply[0].flags & CREATE_EXCLUSIVE, 0);
        let link = link(reply[0].data).unwrap();
        assert_eq!((link.index, link.mtu), (7, Some(1280)));
        assert!(link.name.is_empty() && link.kind.is_empty());
        let mut reported = link_request(7, Some(true));
        attr(&mut reported, 4, &1420_u32.to_ne_bytes());
        assert_eq!(super::link(&reported).unwrap().mtu, Some(1420));
        assert_eq!(super::link(&link_request(7, None)).unwrap().mtu, None);
    }

    #[test]
    fn wireguard_ownership_distinguishes_existing_and_unmarked_links() {
        // Reduced RTM_NEWLINK reply fixtures. The live namespace suite also
        // reads the kernel's links after creation and when refusing adoption.
        let fixture = |name, owner| {
            let mut bytes = create_link(name, 0x5eed_0001);
            bytes[4..8].copy_from_slice(&7_u32.to_ne_bytes());
            if let Some(owner) = owner {
                string(&mut bytes, 20, owner);
            }
            link(&bytes).unwrap()
        };
        let owner = "canaveral/fixture";
        assert_eq!(owned_wireguard(None, "mesh-wg", owner).unwrap(), None);
        assert_eq!(
            owned_wireguard(Some(fixture("mesh-wg", Some(owner))), "mesh-wg", owner).unwrap(),
            Some(7)
        );
        for alias in [None, Some("another-vpn")] {
            assert_eq!(
                owned_wireguard(Some(fixture("mesh-wg", alias)), "mesh-wg", owner)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(
            owned_wireguard(
                Some(fixture("other-wg", Some("another-vpn"))),
                "mesh-wg",
                owner
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn reads_linux_ipv6_universe_scope_host_route() {
        let address: Ipv6Addr = "fd00::2".parse().unwrap();
        // RTM_NEWROUTE dump body: AF_INET6, /128, main, protocol 99,
        // universe scope, unicast, then RTA_DST, RTA_OIF and RTA_TABLE.
        let mut frame = vec![10, 128, 0, 0, 254, 99, 0, 1, 0, 0, 0, 0];
        attr(&mut frame, 1, &address.octets());
        attr(&mut frame, 4, &7_u32.to_ne_bytes());
        attr(&mut frame, 15, &254_u32.to_ne_bytes());
        assert_eq!(
            route(&frame, 7).unwrap(),
            Some(KernelRoute::expected(TunnelRoute::Host(address.into())))
        );
        assert_eq!(route(&frame, 8).unwrap(), None);

        let mut gateway = frame.clone();
        attr(&mut gateway, 5, &address.octets());
        assert!(route(&gateway, 7).is_err());
        frame[1] = 64;
        assert!(route(&frame, 7).is_err());
    }

    #[test]
    fn keeps_mutated_owned_route_metric_for_exact_removal() {
        for target in [
            TunnelRoute::Host("fd00::2".parse().unwrap()),
            TunnelRoute::Project(ProjectPrefix::try_from(Ipv4Addr::new(10, 128, 0, 64)).unwrap()),
        ] {
            let mut mutated = route_request(7, target);
            attr(&mut mutated, 6, &47_u32.to_ne_bytes());
            let reported = overlay_route(&mutated, 7, &BTreeSet::new())
                .unwrap()
                .unwrap();
            assert_ne!(reported, KernelRoute::expected(target));
            assert_eq!(reported.delete_request(7), mutated);
            mutated[5] = 4;
            assert!(crate::NeedsOperator::is(
                &overlay_route(&mutated, 7, &BTreeSet::new()).unwrap_err()
            ));
        }
    }

    #[test]
    fn configures_only_explicit_ipv6_overlay_addresses_and_routes() {
        let index = 7;
        let local: IpAddr = "fd00::7".parse().unwrap();
        let link = disable_ipv6_autoconfiguration(index);
        let families = attrs(&link[16..]).unwrap();
        assert_eq!(families[0].0, 26);
        let ipv6 = attrs(families[0].1).unwrap();
        assert_eq!(ipv6[0].0, 10);
        let mode = attrs(ipv6[0].1).unwrap();
        assert_eq!((mode[0].0, mode[0].1), (8, [1].as_slice()));

        let add = overlay_address_request(index, local);
        let flags = attrs(&add[8..])
            .unwrap()
            .into_iter()
            .find(|attribute| attribute.0 == 8)
            .unwrap();
        assert_eq!(u32_at(flags.1, 0).unwrap(), 0x202);

        let owned = [local].into();
        let mut kernel_local = route_request(index, TunnelRoute::Host(local));
        kernel_local[4..8].copy_from_slice(&[255, 2, 0, 2]);
        assert_eq!(overlay_route(&kernel_local, index, &owned).unwrap(), None);
        assert!(overlay_route(&kernel_local, index, &Default::default()).is_err());
        let mut multicast = route_request(index, TunnelRoute::Host("ff00::".parse().unwrap()));
        multicast[1] = 8;
        multicast[4..8].copy_from_slice(&[255, 2, 0, 5]);
        assert_eq!(overlay_route(&multicast, index, &owned).unwrap(), None);
        multicast[7] = 1;
        assert!(overlay_route(&multicast, index, &owned).is_err());

        let mut automatic_prefix =
            route_request(index, TunnelRoute::Host("fe80::".parse().unwrap()));
        automatic_prefix[1] = 64;
        automatic_prefix[5] = 2;
        let error = overlay_route(&automatic_prefix, index, &owned).unwrap_err();
        assert!(crate::NeedsOperator::is(&error));
        assert!(
            error
                .to_string()
                .contains("destination=fe80::/64 table=254 protocol=2 scope=0 type=1")
        );
    }

    #[test]
    fn route_notifications_close_on_an_empty_receive() {
        let message = |kind: u16, data: &[u8]| {
            let mut bytes = u32::try_from(16 + data.len())
                .unwrap()
                .to_ne_bytes()
                .to_vec();
            bytes.extend(kind.to_ne_bytes());
            bytes.extend([0; 10]);
            bytes.extend(data);
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes
        };
        let host = TunnelRoute::Host("fd00::2".parse().unwrap());
        let ours = message(NEW_ROUTE, &route_request(7, host));
        assert!(route_change(&ours, false, 7).unwrap());
        assert!(route_change(&message(DEL_ROUTE, &route_request(7, host)), false, 7).unwrap());
        assert!(!route_change(&ours, false, 8).unwrap());
        assert!(!route_change(&message(NEW_ADDR, &route_request(7, host)), false, 7).unwrap());
        // Unreadable or truncated input asks for a check by dump.
        assert!(route_change(&[1, 2, 3], false, 8).unwrap());
        assert!(route_change(&ours, true, 8).unwrap());
        let closed = route_change(&[], false, 7).unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn project_route_accepts_only_the_owned_bridge_gateway_and_wire_prefix() {
        let address: Ipv4Addr = "10.128.0.64".parse().unwrap();
        let prefix = ProjectPrefix::try_from(address).unwrap();
        let route = TunnelRoute::Project(prefix);
        let mut frame = route_request(7, route);
        assert_eq!(
            overlay_route(&frame, 7, &BTreeSet::new()).unwrap(),
            Some(KernelRoute::expected(route))
        );
        frame[5] = 2; // The bridge's connected route is installed by the kernel.
        assert!(!project_bridge_route(&frame).unwrap());
        attr(&mut frame, 7, &[10, 128, 0, 65]);
        assert!(project_bridge_route(&frame).unwrap());
        let mut foreign = frame.clone();
        attr(&mut foreign, 5, &[10, 128, 0, 2]);
        assert!(!project_bridge_route(&foreign).unwrap());
        foreign = frame.clone();
        foreign[1] = 25;
        assert!(!project_bridge_route(&foreign).unwrap());

        let mut link = Link {
            kind: "bridge".into(),
            name: "cb0123456789ab".into(),
            owner: format!(
                "canaveral-network:{}:{}{}",
                uuid::Uuid::from_u128(1),
                "0123456789ab",
                "0".repeat(52)
            ),
            ..Link::default()
        };
        assert!(project_bridge(&link));
        link.owner.clear();
        assert!(!project_bridge(&link));
    }

    /// The gate admits the internet link's own /30 and its default route in
    /// the separate table, and nothing that could carry mesh transport.
    #[test]
    fn internet_link_admits_only_its_own_routes_and_project_rules() {
        let mut connected = vec![2, 30, 0, 0, 254, 2, 253, 1, 0, 0, 0, 0];
        attr(&mut connected, 15, &254_u32.to_ne_bytes());
        attr(&mut connected, 1, &[169, 254, 242, 4]);
        attr(&mut connected, 7, &[169, 254, 242, 6]);
        attr(&mut connected, 4, &9_u32.to_ne_bytes());
        assert!(internet_route(&connected).unwrap());
        let mut via = connected.clone();
        attr(&mut via, 5, &[169, 254, 242, 5]);
        assert!(!internet_route(&via).unwrap());

        let default = |table: u32, gateway: [u8; 4]| {
            let byte = u8::try_from(table).unwrap_or(252);
            let mut frame = vec![2, 0, 0, 0, byte, 99, 0, 1, 0, 0, 0, 0];
            attr(&mut frame, 15, &table.to_ne_bytes());
            attr(&mut frame, 5, &gateway);
            attr(&mut frame, 4, &9_u32.to_ne_bytes());
            frame
        };
        let own = default(INTERNET_TABLE, [169, 254, 242, 5]);
        assert!(internet_route(&own).unwrap());
        for foreign in [
            // The main table would carry mesh transport.
            default(254, [169, 254, 242, 5]),
            default(INTERNET_TABLE, [169, 254, 242, 6]),
            default(INTERNET_TABLE, [192, 0, 2, 1]),
            {
                let mut specific = own.clone();
                attr(&mut specific, 1, &[192, 0, 2, 0]);
                specific
            },
            {
                let mut foreign = own;
                foreign[5] = 4;
                foreign
            },
        ] {
            assert!(!internet_route(&foreign).unwrap());
        }

        let rule = |source: Option<[u8; 4]>, output: Option<&str>, flags: u32, table: u32| {
            let length = if source.is_some() { 12 } else { 0 };
            let mut frame = vec![2, 0, length, 0, 0, 0, 0, 1];
            frame.extend(flags.to_ne_bytes());
            attr(&mut frame, 15, &table.to_ne_bytes());
            if let Some(source) = source {
                attr(&mut frame, 2, &source);
            }
            if let Some(output) = output {
                string(&mut frame, 17, output);
            }
            internet_rule(&frame).unwrap()
        };
        let pool = Some([10, 128, 0, 0]);
        assert!(rule(pool, None, 0, INTERNET_TABLE));
        assert!(rule(None, Some("cvl-wan"), 0, INTERNET_TABLE));
        let host = |source: [u8; 4]| {
            let mut frame = vec![2, 0, 32, 0, 0, 0, 0, 1, 0, 0, 0, 0];
            attr(&mut frame, 15, &INTERNET_TABLE.to_ne_bytes());
            attr(&mut frame, 2, &source);
            internet_rule(&frame).unwrap()
        };
        assert!(host([169, 254, 242, 6]));
        assert!(!host([169, 254, 242, 5]) && !host([198, 18, 0, 2]));
        assert!(rule(None, None, 0, 254), "other tables are not judged here");
        assert!(!rule(None, None, 0, INTERNET_TABLE));
        assert!(!rule(Some([198, 18, 0, 0]), None, 0, INTERNET_TABLE));
        assert!(!rule(None, Some("mesh-lan"), 0, INTERNET_TABLE));
        assert!(!rule(pool, None, 2, INTERNET_TABLE), "an inverted rule");

        let mut link = Link {
            kind: "veth".into(),
            name: "cvl-wan".into(),
            owner: format!("canaveral-internet:{}", uuid::Uuid::from_u128(1)),
            namespace: Some(0),
            ..Link::default()
        };
        assert!(internet_link(&link));
        link.namespace = None;
        assert!(!internet_link(&link), "both ends in the mesh namespace");
        link.namespace = Some(0);
        link.owner = "canaveral-internet:other".into();
        assert!(!internet_link(&link));
    }

    #[test]
    fn portable_endpoint_and_route_round_trips() {
        for endpoint_address in ["192.0.2.1:51820", "[fe80::2%9]:51820"] {
            let addr = endpoint_address.parse().unwrap();
            assert_eq!(endpoint(&socket_address(addr)).unwrap(), addr);
            assert_eq!(
                route(&route_request(2, TunnelRoute::Host(addr.ip())), 2).unwrap(),
                Some(KernelRoute::expected(TunnelRoute::Host(addr.ip())))
            );
        }
    }
}
