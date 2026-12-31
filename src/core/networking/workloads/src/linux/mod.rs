mod guest;
mod ingress;
mod internet;
mod internet_changes;
mod internet_probe;
mod routed;
mod upstream;

pub use guest::GuestLink;
pub use internet::{Internet, InternetPath, InternetTools};
pub use internet_changes::InternetChanges;

use crate::dns_tcp::Answer;
use crate::forwarder::Pending;
use crate::link::Link;
use crate::policy::{self, Filter, Port};
use crate::resolver::{Lookup, Rotation};
use crate::*;
use std::ffi::{c_int, c_ulong};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TOOL_BUDGET: Duration = Duration::from_secs(2);
const MAX_CAPTURES: u64 = 4 * 1024 * 1024;
const NSFS_MAGIC: u32 = 0x6e73_6673;
const NS_GET_NSTYPE: c_ulong = 0xb703;
const CLONE_NEWNET: c_int = 0x4000_0000;

fn fixture_diagnostics() -> bool {
    cfg!(feature = "native-fixture") && std::env::var_os("CNV_NETWORK_FIXTURE").is_some()
}

fn fixture_note(message: std::fmt::Arguments<'_>) {
    if fixture_diagnostics() {
        eprintln!("project network fixture: {message}");
    }
}

extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

/// An unnamed file in memory for what a tool reads or prints. The executor
/// lists what is installed many times a minute, and even an unnamed file in
/// `/tmp` costs an SD card a file system transaction.
fn scratch() -> Result<File, Error> {
    let file = rustix::fs::memfd_create("network-tool", rustix::fs::MemfdFlags::CLOEXEC)
        .map_err(std::io::Error::from)?;
    Ok(file.into())
}

/// Trusted root-owned executable verified against the installation receipt.
pub struct Tool {
    path: PathBuf,
    sha256: [u8; 32],
}

impl Tool {
    pub fn new(path: PathBuf, sha256: [u8; 32]) -> Result<Self, Error> {
        let tool = Self { path, sha256 };
        tool.verify()?;
        Ok(tool)
    }

    /// A tool that belongs to the distribution and changes with its updates,
    /// so no receipt names it. `None` when the machine does not have it.
    pub fn installed(name: &str) -> Result<Option<Self>, Error> {
        let path = match Path::new("/usr/sbin").join(name).canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(&path)?, &mut hash)?;
        Self::new(path, hash.finalize().into()).map(Some)
    }

    fn verify(&self) -> Result<(), Error> {
        if self.path.canonicalize()? != self.path {
            return Err(Error::PrivateRoot);
        }
        let info = self.path.metadata()?;
        if !info.is_file()
            || info.uid() != 0
            || info.mode() & 0o122 != 0o100
            || self.path.ancestors().skip(1).any(|ancestor| {
                ancestor.metadata().map_or(true, |info| {
                    !info.is_dir() || info.uid() != 0 || info.mode() & 0o022 != 0
                })
            })
        {
            return Err(Error::PrivateRoot);
        }
        let mut hash = Sha256::new();
        std::io::copy(&mut File::open(&self.path)?, &mut hash)?;
        if <[u8; 32]>::from(hash.finalize()) != self.sha256 {
            return Err(Error::Engine);
        }
        Ok(())
    }

    fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        let mut output = scratch()?;
        let stdin = match input {
            Some(bytes) => {
                let mut file = scratch()?;
                file.write_all(bytes)?;
                file.rewind()?;
                Stdio::from(file)
            }
            None => Stdio::null(),
        };
        let tool = self.path.file_name().unwrap_or_default();
        let mut child = Process::new(&self.path)
            .env_clear()
            .args(args)
            .stdin(stdin)
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(if fixture_diagnostics() {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .spawn()
            .inspect_err(|error| {
                fixture_note(format_args!("{tool:?} spawn failed: {:?}", error.kind()))
            })?;
        let until = Instant::now() + TOOL_BUDGET;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => {
                    fixture_note(format_args!("{tool:?} wait failed or expired: {result:?}"));
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(Error::Engine);
                }
            }
        };
        if !status.success() {
            fixture_note(format_args!("{tool:?} exited with {status}"));
            return Err(Error::Engine);
        }
        if output.metadata()?.len() > MAX_CAPTURES {
            fixture_note(format_args!("{tool:?} output exceeded capture bound"));
            return Err(Error::Engine);
        }
        output.rewind()?;
        let mut bytes = Vec::new();
        output.take(MAX_CAPTURES + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// A live file descriptor for a Linux network namespace. The adapter never
/// takes a caller-supplied path into ip or nsenter.
pub struct NetNamespace(File);

impl NetNamespace {
    pub fn new(descriptor: File) -> Result<Self, Error> {
        let namespace = Self(descriptor);
        namespace.identity()?;
        Ok(namespace)
    }

    fn proc_path(&self) -> String {
        format!("/proc/{}/fd/{}", std::process::id(), self.0.as_raw_fd())
    }

    fn identity(&self) -> Result<TargetIdentity, Error> {
        let info = self.0.metadata()?;
        let host = std::fs::metadata("/proc/self/ns/net")?;
        if rustix::fs::fstatfs(&self.0)
            .map_err(std::io::Error::from)?
            .f_type as u32
            != NSFS_MAGIC
            || (info.dev(), info.ino()) == (host.dev(), host.ino())
        {
            return Err(Error::Engine);
        }
        // NS_GET_NSTYPE operates on nsfs descriptors and returns the clone
        // type directly. The request has no argument or userspace buffer.
        if unsafe { ioctl(self.0.as_raw_fd(), NS_GET_NSTYPE) } != CLONE_NEWNET {
            return Err(Error::Engine);
        }
        Ok(TargetIdentity {
            device: info.dev(),
            inode: info.ino(),
        })
    }
}

/// In local mode the uplink is an operator-prepared WAN interface. Supply
/// all additional host, mesh and control IPv4 addresses that must be excluded
/// from that link. In routed mode the only uplink is the link of an
/// [`InternetPath`], which denies those addresses itself, and queries for
/// public names leave through that link as well.
pub struct LinuxConfig {
    pub ip: Tool,
    pub nft: Tool,
    pub nsenter: Tool,
    pub conntrack: Tool,
    pub uplink: Option<String>,
    pub denied: Vec<Ipv4Addr>,
    /// Public resolvers, asked in this order for workloads with
    /// [`Egress::Outbound`]. Without one, public names are refused.
    pub upstream: Vec<SocketAddrV4>,
    pub dns_port: u16,
}

pub struct Linux {
    config: LinuxConfig,
    boot: Uuid,
    sockets: Arc<Mutex<Sockets>>,
    upstream: upstream::Upstream,
    routed: Option<routed::RoutedNamespace>,
}

/// Resolver listeners and forwarded queries. The engine binds and drops
/// listeners; the resolver serves them without the controller.
#[derive(Default)]
struct Sockets {
    resolvers: BTreeMap<Network, Listener>,
    forwarder: crate::forwarder::Forwarder<DnsClient>,
}

struct DnsClient {
    handle: AttachmentHandle,
    address: SocketAddrV4,
}

struct Listener {
    socket: UdpSocket,
    tcp: crate::dns_tcp::Listener,
    rotation: Rotation,
    queries: BTreeMap<AttachmentId, (Instant, u8)>,
}

#[derive(Clone)]
struct Names {
    bridge: String,
    creation_mac: String,
    label: String,
    table_owner: String,
}

impl Names {
    fn new(root: Uuid, network: Network) -> Self {
        let mut hash = Sha256::new();
        hash.update(root.as_bytes());
        hash.update(network.project.0.as_bytes());
        hash.update(network.generation.get().to_be_bytes());
        let hash = format!("{:x}", hash.finalize());
        Self {
            bridge: format!("cb{}", &hash[..12]),
            creation_mac: creation_mac(&hash),
            label: format!("canaveral-network:{root}:{hash}"),
            table_owner: format!("cnvn:{}", &hash[..32]),
        }
    }

    fn port(&self, endpoint: &Endpoint) -> Port {
        let hash = format!("{:x}", Sha256::digest(endpoint.handle.token.as_bytes()));
        Port {
            endpoint: endpoint.clone(),
            name: format!("cv{}", &hash[..12]),
            mac: port_mac(endpoint.address),
        }
    }

    fn port_label(&self, port: &Port) -> String {
        format!("{}:{}", self.label, port.endpoint.handle.token)
    }
}

fn creation_mac(hash: &str) -> String {
    format!(
        "02:{}:{}:{}:{}:{}",
        &hash[12..14],
        &hash[14..16],
        &hash[16..18],
        &hash[18..20],
        &hash[20..22]
    )
}

/// The address of a container's own interface. It follows the IP address, so
/// a container that takes over an address is reachable at once: its callers
/// keep an ARP entry, and one for a different interface costs them about
/// eight seconds of dropped packets.
fn port_mac(address: Ipv4Addr) -> String {
    let [a, b, c, d] = address.octets();
    format!("02:63:{a:02x}:{b:02x}:{c:02x}:{d:02x}")
}

fn peer_name(port: &Port) -> String {
    format!("vp{}", &port.name[2..])
}

fn port_creation_mac(endpoint: &Endpoint) -> String {
    creation_mac(&format!(
        "{:x}",
        Sha256::digest(endpoint.handle.token.as_bytes())
    ))
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        && name.as_bytes()[0].is_ascii_alphanumeric()
}

enum PortReadBack {
    All,
    AllowAbsent,
    Require(AttachmentHandle),
}

/// Refuse a network namespace that sends bridged packets through its IP
/// filters, where they would meet rules meant for routed ones.
fn bridges_unfiltered() -> Result<(), Error> {
    let setting = Path::new("/proc/sys/net/bridge/bridge-nf-call-iptables");
    if setting.exists() && std::fs::read_to_string(setting)?.trim() != "0" {
        return Err(Error::Engine);
    }
    Ok(())
}

impl Linux {
    pub fn new(config: LinuxConfig) -> Result<Self, Error> {
        bridges_unfiltered()?;
        Self::open(config)
    }

    fn open(config: LinuxConfig) -> Result<Self, Error> {
        if config.dns_port == 0
            || config.denied.len() > 256
            || config.uplink.as_ref().is_some_and(|name| {
                !name_ok(name)
                    || name.starts_with("cb")
                    || name == "lo"
                    || policy::reserved_uplink(name)
            })
            || config.upstream.len() > upstream::MAX_RESOLVERS
            || config.upstream.iter().any(|address| {
                address.port() == 0
                    || !policy::public(*address.ip())
                    || config.denied.contains(address.ip())
            })
        {
            return Err(Error::Engine);
        }
        if config.uplink.is_some()
            && std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim() != "1"
        {
            return Err(Error::Engine);
        }
        config.ip.verify()?;
        config.nft.verify()?;
        config.nsenter.verify()?;
        config.conntrack.verify()?;
        let boot = boot_id()?;
        let upstream = upstream::Upstream {
            resolvers: Arc::new(std::sync::RwLock::new(config.upstream.clone())),
            link: None,
        };
        Ok(Self {
            config,
            boot,
            sockets: Arc::default(),
            upstream,
            routed: None,
        })
    }

    pub fn clock(&self) -> Result<Deadline, Error> {
        self.now()
    }

    pub fn new_routed(
        config: LinuxConfig,
        namespace: NetNamespace,
        interface: String,
    ) -> Result<Self, Error> {
        Self::open_routed(config, namespace, interface, false)
    }

    #[cfg(feature = "native-fixture")]
    pub fn new_routed_fixture(
        config: LinuxConfig,
        namespace: NetNamespace,
        interface: String,
    ) -> Result<Self, Error> {
        Self::open_routed(config, namespace, interface, true)
    }

    fn open_routed(
        mut config: LinuxConfig,
        namespace: NetNamespace,
        interface: String,
        fixture: bool,
    ) -> Result<Self, Error> {
        policy::check_routed_egress(config.uplink.as_deref(), &config.upstream)?;
        // The uplink and bridge checks for the host's namespace say nothing
        // about this one. Docker turns bridge filtering on for the host.
        let uplink = config.uplink.take();
        let mut engine = Self::open(config)?;
        engine.config.uplink = uplink;
        engine.upstream.link = Some((
            Arc::new(NetNamespace(namespace.0.try_clone()?)),
            internet_rules::LINK,
        ));
        let routed = routed::RoutedNamespace::new(namespace, interface, fixture)?;
        routed.enter(|| {
            if std::fs::read_to_string("/proc/sys/net/ipv4/ip_forward")?.trim() != "1" {
                return Err(Error::Engine);
            }
            bridges_unfiltered()
        })?;
        engine.routed = Some(routed);
        Ok(engine)
    }

    fn run_tool(&self, tool: &Tool, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        match &self.routed {
            Some(routed) => routed.run_tool(&self.config.nsenter, tool, args, input),
            None => tool.run(args, input),
        }
    }

    fn ip(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.run_tool(&self.config.ip, args, None)
    }

    fn nft(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        self.run_tool(&self.config.nft, args, input)
    }

    /// Turn off kernel IPv6 address generation on a project link, in
    /// `target` or in the engine's namespace (see [`policy::ipv4_only`]).
    /// A kernel without IPv6 has nothing to turn off.
    fn ipv4_only(&self, target: Option<&NetNamespace>, link: &str) -> Result<(), Error> {
        if !std::path::Path::new("/proc/net/if_inet6").exists() {
            return Ok(());
        }
        let args = policy::ipv4_only(link);
        match target {
            Some(target) => self.guest(target, &args),
            None => self.ip(&args),
        }
        .map(drop)
    }

    fn guest(&self, target: &NetNamespace, args: &[&str]) -> Result<Vec<u8>, Error> {
        target.identity()?;
        let access = format!("--net={}", target.proc_path());
        let executable = self.config.ip.path.to_str().ok_or(Error::Engine)?;
        let mut command = vec![access.as_str(), "--", executable];
        command.extend_from_slice(args);
        self.config.nsenter.run(&command, None)
    }

    fn links(&self) -> Result<Vec<Link>, Error> {
        serde_json::from_slice(&self.ip(&["-j", "-d", "link", "show"])?).map_err(|error| {
            fixture_note(format_args!("ip link read-back invalid JSON: {error}"));
            Error::Engine
        })
    }

    fn bridge(&self, names: &Names, links: &[Link]) -> Result<bool, Error> {
        let Some(link) = links.iter().find(|link| link.ifname == names.bridge) else {
            if links
                .iter()
                .any(|link| link.ifalias.as_deref() == Some(&names.label))
            {
                return Err(Error::Engine);
            }
            return Ok(false);
        };
        if link.ifalias.as_deref() != Some(&names.label) || !link.is_kind("bridge") {
            fixture_note(format_args!(
                "bridge {} read-back: expected bridge with matching alias; kind matches={}, alias present={}, alias matches={}",
                names.bridge,
                link.is_kind("bridge"),
                link.ifalias.is_some(),
                link.ifalias.as_deref() == Some(&names.label)
            ));
            return Err(Error::Engine);
        }
        Ok(true)
    }

    fn port(&self, names: &Names, port: &Port, links: &[Link]) -> Result<bool, Error> {
        let Some(link) = links.iter().find(|link| link.ifname == port.name) else {
            if links
                .iter()
                .any(|link| link.ifalias.as_deref() == Some(&names.port_label(port)))
            {
                return Err(Error::Engine);
            }
            return Ok(false);
        };
        if link.ifalias.as_deref() != Some(&names.port_label(port))
            || link.master.as_deref() != Some(&names.bridge)
            || !link.is_kind("veth")
        {
            fixture_note(format_args!(
                "port {} read-back: expected owned veth on {}; kind matches={}, alias present={}, alias matches={}, master matches={}",
                port.name,
                names.bridge,
                link.is_kind("veth"),
                link.ifalias.is_some(),
                link.ifalias.as_deref() == Some(&names.port_label(port)),
                link.master.as_deref() == Some(&names.bridge)
            ));
            return Err(Error::Engine);
        }
        Ok(true)
    }

    fn tables(&self, names: &Names) -> Result<BTreeMap<String, String>, Error> {
        let data = self.nft(&["-j", "list", "ruleset"], None)?;
        let json: serde_json::Value = serde_json::from_slice(&data).map_err(|error| {
            fixture_note(format_args!(
                "nft ruleset read-back invalid JSON ({} bytes): {error}",
                data.len()
            ));
            Error::Engine
        })?;
        let items = json["nftables"].as_array().ok_or_else(|| {
            fixture_note(format_args!("nft ruleset read-back missing nftables array"));
            Error::Engine
        })?;
        let mut tables = BTreeMap::new();
        for table in items.iter().filter_map(|item| item.get("table")) {
            if table["name"].as_str() == Some(&names.bridge) {
                let family = table["family"].as_str().ok_or_else(|| {
                    fixture_note(format_args!(
                        "nft read-back for {} missing table family",
                        names.bridge
                    ));
                    Error::Engine
                })?;
                let comment = table["comment"].as_str().ok_or_else(|| {
                    fixture_note(format_args!(
                        "nft read-back for {} missing ownership comment",
                        names.bridge
                    ));
                    Error::Engine
                })?;
                if !matches!(family, "bridge" | "inet")
                    || !comment
                        .strip_prefix(&names.table_owner)
                        .is_some_and(|suffix| suffix.starts_with(':'))
                {
                    fixture_note(format_args!(
                        "nft read-back for {} has unexpected family or ownership comment",
                        names.bridge
                    ));
                    return Err(Error::Engine);
                }
                tables.insert(family.to_owned(), comment.to_owned());
            }
        }
        Ok(tables)
    }

    fn signature(&self, names: &Names, inventory: &Inventory) -> Result<String, Error> {
        let projection: Vec<_> = inventory
            .endpoints
            .iter()
            .map(|endpoint| {
                (
                    endpoint.handle,
                    endpoint.address,
                    endpoint.spec.egress,
                    endpoint.spec.deadline,
                    endpoint.state == EndpointState::Fenced,
                )
            })
            .collect();
        let contents = serde_json::to_vec(&(
            inventory.subnet,
            projection,
            self.uplink(inventory),
            &self.config.denied,
            self.config.dns_port,
            self.mesh_interface(inventory.subnet)?,
        ))
        .map_err(|_| Error::Engine)?;
        Ok(format!(
            "{}:{:x}",
            names.table_owner,
            Sha256::digest(contents)
        ))
    }

    /// The uplink a project's rules name. On a routed host that is only a
    /// project with a workload that asked for the internet, so offering or
    /// losing internet access never changes the rules of any other project.
    fn uplink(&self, inventory: &Inventory) -> Option<&str> {
        let uplink = self.config.uplink.as_deref()?;
        let asked = inventory
            .endpoints
            .iter()
            .any(|endpoint| endpoint.spec.egress == Egress::Outbound);
        (self.routed.is_none() || asked).then_some(uplink)
    }

    /// Whether a workload that asked for the internet can be attached: the
    /// uplink exists and, on a routed host, both the link and the rules of an
    /// open one are in place. A closed link has no set of workloads.
    fn uplink_ready(&self) -> Result<bool, Error> {
        let Some(uplink) = &self.config.uplink else {
            return Ok(false);
        };
        if self.routed.is_none() {
            return Ok(true);
        }
        Ok(self.links()?.iter().any(|link| {
            link.ifname == *uplink
                && link.is_kind("veth")
                && link.is_up()
                && link
                    .ifalias
                    .as_ref()
                    .is_some_and(|alias| alias.starts_with("canaveral-internet:"))
        }) && self
            .nft(
                &["list", "set", "inet", internet_rules::TABLE, "workloads"],
                None,
            )
            .is_ok())
    }

    fn mesh_interface(&self, subnet: Subnet) -> Result<Option<&str>, Error> {
        if subnet.routed() {
            Ok(Some(
                &self.routed.as_ref().ok_or(Error::InvalidRange)?.interface,
            ))
        } else {
            Ok(None)
        }
    }

    fn rules(&self, names: &Names, inventory: &Inventory) -> Result<(), Error> {
        let tables = self.tables(names)?;

        let ports: Vec<_> = inventory
            .endpoints
            .iter()
            .map(|endpoint| names.port(endpoint))
            .collect();
        if !self.uplink_placeholder_free(inventory)? {
            return Err(Error::Engine);
        }
        let signature = self.signature(names, inventory)?;
        let mut content = String::new();
        for family in tables.keys() {
            content.push_str(&format!("delete table {family} {}\n", names.bridge));
        }
        content.push_str(
            &Filter {
                name: &names.bridge,
                owner: &signature,
                subnet: inventory.subnet,
                uplink: self.uplink(inventory).unwrap_or(policy::NO_UPLINK),
                denied: &self.config.denied,
                dns_port: self.config.dns_port,
                mesh: self.mesh_interface(inventory.subnet)?,
                ports: &ports,
                now: self.now()?,
                wall: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| Error::Engine)?
                    .as_secs(),
            }
            .render(false),
        );
        let install = self.nft(&["-f", "-"], Some(content.as_bytes()));
        let verified = install.and_then(|_| self.rules_match(names, inventory));
        if !matches!(verified, Ok(true)) && fixture_diagnostics() {
            // Generated syntax only. Never dump a foreign ruleset or the tool environment.
            let prefix = String::from_utf8_lossy(&content.as_bytes()[..content.len().min(8192)]);
            fixture_note(format_args!(
                "nft apply or verification failed for {}; rendered ({} bytes, up to 8192 shown):\n{prefix}",
                names.bridge,
                content.len()
            ));
        }
        if verified? {
            Ok(())
        } else {
            Err(Error::Engine)
        }
    }

    /// Whether no link carries a missing-uplink placeholder, or the project's
    /// rules name a real uplink (see [`policy::uplink_placeholder_taken`]).
    fn uplink_placeholder_free(&self, inventory: &Inventory) -> Result<bool, Error> {
        if self.uplink(inventory).is_some() {
            return Ok(true);
        }
        let links = self.links()?;
        if policy::uplink_placeholder_taken(links.iter().map(|link| link.ifname.as_str())) {
            fixture_note(format_args!(
                "a link carries a missing-uplink placeholder name; project filters are refused"
            ));
            return Ok(false);
        }
        Ok(true)
    }

    fn rules_match(&self, names: &Names, inventory: &Inventory) -> Result<bool, Error> {
        if !self.uplink_placeholder_free(inventory)? {
            return Ok(false);
        }
        let tables = self.tables(names)?;
        let signature = self.signature(names, inventory)?;
        let verified = tables.len() == 2 && tables.values().all(|actual| actual == &signature);
        if !verified && fixture_diagnostics() {
            let observed: Vec<_> = tables
                .iter()
                .map(|(family, actual)| {
                    let value = actual
                        .rsplit_once(':')
                        .map(|(_, digest)| digest)
                        .filter(|digest| {
                            digest.len() == 64
                                && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                        .unwrap_or("<invalid digest>");
                    (family, value)
                })
                .collect();
            fixture_note(format_args!(
                "nft {} read-back: expected bridge and inet signature {signature}; read family and digest {observed:?}",
                names.bridge
            ));
        }
        Ok(verified)
    }

    fn drop_resolver(&self, network: Network) {
        if let Ok(mut sockets) = self.sockets.lock() {
            sockets.resolvers.remove(&network);
        }
    }

    fn bind_resolver(&mut self, inventory: &Inventory) -> Result<(), Error> {
        let mut sockets = self.sockets.lock().map_err(|_| Error::Engine)?;
        if let std::collections::btree_map::Entry::Vacant(slot) =
            sockets.resolvers.entry(inventory.network)
        {
            let address = SocketAddrV4::new(inventory.subnet.gateway(), self.config.dns_port);
            let bind = move || {
                let socket = UdpSocket::bind(address).inspect_err(|error| {
                    fixture_note(format_args!("resolver bind failed: {:?}", error.kind()))
                })?;
                socket.set_nonblocking(true)?;
                Ok(Listener {
                    socket,
                    tcp: crate::dns_tcp::Listener::bind(address)?,
                    rotation: Rotation::default(),
                    queries: BTreeMap::new(),
                })
            };
            let listener = match &self.routed {
                Some(routed) => routed.enter(bind)?,
                None => bind()?,
            };
            slot.insert(listener);
        }
        Ok(())
    }

    fn add_bridge(&mut self, names: &Names, after: &Inventory) -> Result<(), Error> {
        let links = self.links()?;
        if self.bridge(names, &links)? || !self.tables(names)?.is_empty() {
            fixture_note(format_args!(
                "Ensure cannot create {}: bridge or tables already present",
                names.bridge
            ));
            return Err(Error::Engine);
        }
        let bridge = &names.bridge;
        self.ip(&[
            "link",
            "add",
            "name",
            bridge,
            "address",
            &names.creation_mac,
            "type",
            "bridge",
            "stp_state",
            "0",
        ])?;
        // RTM_NEWLINK creation accepts the address but does not apply IFLA_IFALIAS.
        self.ip(&["link", "set", "dev", bridge, "alias", &names.label])?;
        self.ipv4_only(None, bridge)?;
        if !self.bridge(names, &self.links()?)? {
            fixture_note(format_args!(
                "Ensure created {} but bridge read-back is absent",
                names.bridge
            ));
            return Err(Error::Engine);
        }
        self.ip(&[
            "-4",
            "addr",
            "add",
            &format!("{}/{}", after.subnet.gateway(), after.subnet.prefix),
            "dev",
            bridge,
        ])?;
        self.bind_resolver(after)?;
        self.rules(names, after)?;
        self.ip(&["link", "set", "dev", bridge, "up"])?;
        Ok(())
    }

    fn add_port(
        &mut self,
        names: &Names,
        after: &Inventory,
        endpoint: &Endpoint,
        target: &NetNamespace,
    ) -> Result<(), Error> {
        // Recheck after journalling. A target can change or run out of time
        // between planning and dispatch; recovery can prove the intent absent.
        self.admit(&endpoint.spec, target)
            .map_err(|_| Error::Engine)?;
        let port = names.port(endpoint);
        let peer = peer_name(&port);
        let links = self.links()?;
        if links
            .iter()
            .any(|link| link.ifname == port.name || link.ifname == peer)
        {
            return Err(Error::Engine);
        }
        self.ip(&[
            "link",
            "add",
            "name",
            &port.name,
            "address",
            &port_creation_mac(endpoint),
            "type",
            "veth",
            "peer",
            "name",
            &peer,
        ])?;
        self.ip(&[
            "link",
            "set",
            "dev",
            &port.name,
            "alias",
            &names.port_label(&port),
        ])?;
        self.ip(&[
            "link",
            "set",
            "dev",
            &peer,
            "alias",
            &names.port_label(&port),
            "address",
            &port.mac,
        ])?;
        self.ipv4_only(None, &port.name)?;
        self.ip(&["link", "set", "dev", &port.name, "master", &names.bridge])?;
        if !self.port(names, &port, &self.links()?)? {
            fixture_note(format_args!(
                "Attach created {} but port read-back is absent",
                port.name
            ));
            return Err(Error::Engine);
        }
        self.ip(&["link", "set", "dev", &peer, "netns", &target.proc_path()])?;
        let address = format!("{}/{}", endpoint.address, after.subnet.prefix);
        self.guest(target, &["-4", "addr", "add", &address, "dev", &peer])?;
        // Local delivery to the attachment address, including TCP health
        // checks from within this namespace, uses its loopback device.
        self.guest(target, &["link", "set", "dev", "lo", "up"])?;
        // A move to another namespace resets IPv6 settings, so the workload's
        // side is made IPv4-only there, before it comes up.
        self.ipv4_only(Some(target), &peer)?;
        // The guest needs an up interface for its connected route. The
        // host port stays down until the filtering transaction is installed.
        self.guest(target, &["link", "set", "dev", &peer, "up"])?;
        let gateway = after.subnet.gateway().to_string();
        for destination in policy::guest_routes(after.subnet, endpoint.spec.egress) {
            self.guest(
                target,
                &[
                    "-4",
                    "route",
                    "add",
                    &destination,
                    "via",
                    &gateway,
                    "dev",
                    &peer,
                ],
            )?;
        }
        self.rules(names, after)?;
        self.ip(&["link", "set", "dev", &port.name, "up"])?;
        Ok(())
    }

    fn drain_flows(&self, subnet: Subnet) -> Result<(), Error> {
        use crate::flows::DrainFailure;

        let tool = &self.config.conntrack;
        crate::flows::drain(
            subnet,
            || self.run_tool(tool, &["-L", "-f", "ipv4"], None),
            |field, address| {
                if self
                    .run_tool(
                        tool,
                        &["-D", "-f", "ipv4", field, &address.to_string()],
                        None,
                    )
                    .is_err()
                {
                    fixture_note(format_args!(
                        "conntrack exact delete refused for {field}; checking read-back"
                    ));
                }
            },
        )
        .map_err(|failure| {
            let (reason, error) = match failure {
                DrainFailure::ListRefused(error) => ("IPv4 listing refused", error),
                DrainFailure::ReadBackRefused(error) => ("IPv4 read-back refused", error),
                DrainFailure::InvalidListing => ("invalid IPv4 tuple listing", Error::Engine),
                DrainFailure::StillPresent => (
                    "matching IPv4 tuples remain after drain batch",
                    Error::Engine,
                ),
            };
            fixture_note(format_args!(
                "conntrack drain held for {}/{}: {reason} ({error})",
                subnet.base, subnet.prefix
            ));
            error
        })
    }

    fn remove_bridge(&mut self, names: &Names, pending_creation: bool) -> Result<(), Error> {
        let links = self.links()?;
        if links
            .iter()
            .any(|link| link.master.as_deref() == Some(&names.bridge))
        {
            return Err(Error::Engine);
        }
        let tables = self.tables(names)?;
        let partial = pending_creation
            && links
                .iter()
                .any(|link| link.matches_creation(&names.bridge, "bridge", &names.creation_mac));
        if partial || self.bridge(names, &links)? {
            self.ip(&["link", "delete", "dev", &names.bridge])?;
        }
        let mut commands = String::new();
        for family in tables.keys() {
            commands.push_str(&format!("delete table {family} {}\n", names.bridge));
        }
        if !commands.is_empty() {
            self.nft(&["-f", "-"], Some(commands.as_bytes()))?;
        }
        Ok(())
    }

    fn remove_partial_port(&self, names: &Names, endpoint: &Endpoint) -> Result<(), Error> {
        let port = names.port(endpoint);
        let label = names.port_label(&port);
        let links = self.links()?;
        if let Some(link) = links.iter().find(|link| link.ifname == port.name) {
            let labelled = link.ifalias.as_deref() == Some(&label)
                && link.is_kind("veth")
                && link
                    .master
                    .as_ref()
                    .is_none_or(|master| *master == names.bridge);
            if !labelled && !link.matches_creation(&port.name, "veth", &port_creation_mac(endpoint))
            {
                return Err(Error::Engine);
            }
            self.ip(&["link", "delete", "dev", &port.name])?;
        }
        let peer = peer_name(&port);
        if self.links()?.iter().any(|link| {
            link.ifname == port.name
                || link.ifname == peer
                || link.ifalias.as_deref() == Some(&label)
        }) {
            return Err(Error::Engine);
        }
        Ok(())
    }

    fn bridge_ready(&self, names: &Names, links: &[Link]) -> Result<bool, Error> {
        Ok(self.bridge(names, links)?
            && links
                .iter()
                .any(|link| link.ifname == names.bridge && link.is_up()))
    }

    fn ports_match(
        &self,
        names: &Names,
        inventory: &Inventory,
        links: &[Link],
        read_back: PortReadBack,
    ) -> Result<bool, Error> {
        let mut verified = BTreeSet::new();
        for endpoint in &inventory.endpoints {
            let port = names.port(endpoint);
            if self.port(names, &port, links)? {
                if !links
                    .iter()
                    .any(|link| link.ifname == port.name && link.is_up())
                    || !verified.insert(port.name)
                {
                    return Ok(false);
                }
            } else {
                let required = match read_back {
                    PortReadBack::All => true,
                    PortReadBack::AllowAbsent => false,
                    PortReadBack::Require(handle) => endpoint.handle == handle,
                };
                let peer = peer_name(&port);
                if required || links.iter().any(|link| link.ifname == peer) {
                    return Ok(false);
                }
            }
        }
        // Every remaining member has to be one of the verified owned links.
        Ok(links
            .iter()
            .filter(|link| link.master.as_deref() == Some(&names.bridge))
            .all(|link| verified.contains(&link.ifname)))
    }

    fn verified(
        &self,
        names: &Names,
        inventory: &Inventory,
        ports: PortReadBack,
    ) -> Result<bool, Error> {
        let links = self.links()?;
        Ok(self.bridge_ready(names, &links)?
            && self.rules_match(names, inventory)?
            && self.ports_match(names, inventory, &links, ports)?)
    }
}

impl Engine for Linux {
    fn drain_address(&self, address: Ipv4Addr) -> Result<(), Error> {
        self.drain_flows(Subnet {
            base: address,
            prefix: 32,
        })
    }

    type Target = NetNamespace;

    fn target_identity(&self, target: &NetNamespace) -> Result<TargetIdentity, Error> {
        target.identity()
    }

    fn now(&self) -> Result<Deadline, Error> {
        boottime(self.boot)
    }

    fn admit(&self, spec: &AttachmentSpec, target: &NetNamespace) -> Result<(), Refusal> {
        if spec.egress == Egress::Outbound && !matches!(self.uplink_ready(), Ok(true)) {
            return Err(Refusal::InvalidTarget);
        }
        if let Some(deadline) = spec.deadline {
            let now = self.now().map_err(|_| Refusal::InvalidTarget)?;
            if !deadline.valid_at(now) || deadline.millis.get() - now.millis.get() < 4_000 {
                return Err(Refusal::Expired);
            }
        }
        let guest = self
            .guest(target, &["-j", "link", "show"])
            .map_err(|_| Refusal::InvalidTarget)?;
        let guest: Vec<Link> =
            serde_json::from_slice(&guest).map_err(|_| Refusal::InvalidTarget)?;
        if guest.iter().any(|link| link.ifname != "lo") {
            return Err(Refusal::InvalidTarget);
        }
        Ok(())
    }

    fn apply(
        &mut self,
        root: Uuid,
        effect: &Effect,
        before: Option<&Inventory>,
        after: &Inventory,
        target: Option<&NetNamespace>,
    ) -> Result<Confirmation, Error> {
        let names = Names::new(root, after.network);
        match effect {
            Effect::Ensure(..) => self.add_bridge(&names, after).inspect_err(|error| {
                fixture_note(format_args!(
                    "Ensure {} held during bridge installation: {error}",
                    names.bridge
                ));
            })?,
            Effect::Attach(endpoint, _, identity) => {
                if !self.verified(
                    &names,
                    before.ok_or(Error::Engine)?,
                    PortReadBack::AllowAbsent,
                )? {
                    return Ok(Confirmation::Unknown);
                }
                let target = target.ok_or(Error::Engine)?;
                if target.identity()? != *identity {
                    return Err(Error::Engine);
                }
                self.add_port(&names, after, endpoint, target)
                    .inspect_err(|error| {
                        fixture_note(format_args!(
                            "Attach on {} held during port installation: {error}",
                            names.bridge
                        ));
                    })?;
            }
            Effect::Ready(..) => {}
            Effect::RenewDeadline(endpoint, previous) => {
                let now = self.now()?;
                if !previous.valid_at(now)
                    || previous.millis.get() - now.millis.get() < 4_000
                    || !self.verified(
                        &names,
                        before.ok_or(Error::Engine)?,
                        PortReadBack::Require(endpoint.handle),
                    )?
                {
                    return Ok(Confirmation::Unknown);
                }
                // Compare again immediately before the bounded nft dispatch.
                let now = self.now()?;
                if !previous.valid_at(now) || previous.millis.get() - now.millis.get() < 4_000 {
                    return Ok(Confirmation::Unknown);
                }
                self.rules(&names, after)?;
            }
            Effect::Fence(..) => {
                let links = self.links()?;
                // An Ensure interrupted before setting the alias cannot have
                // brought the bridge up or admitted a port.
                if links
                    .iter()
                    .any(|link| link.matches_creation(&names.bridge, "bridge", &names.creation_mac))
                    && !links
                        .iter()
                        .any(|link| link.master.as_deref() == Some(&names.bridge))
                {
                    return Ok(Confirmation::Confirmed);
                }
                if self.bridge(&names, &links)? {
                    let mut restricted = after.clone();
                    restricted.endpoints.retain(|endpoint| {
                        matches!(self.port(&names, &names.port(endpoint), &links), Ok(true))
                    });
                    self.rules(&names, &restricted)?;
                }
                // A fence is independent of unrelated missing ports. Do not
                // require the whole inventory to be present to tighten policy.
                return Ok(Confirmation::Confirmed);
            }
            Effect::Detach(endpoint) => {
                let port = names.port(endpoint);
                let links = self.links()?;
                if !self.bridge(&names, &links)? {
                    return Ok(Confirmation::Unknown);
                }
                for other in &after.endpoints {
                    self.port(&names, &names.port(other), &links)?;
                }
                self.port(&names, &port, &links)?;
                self.rules(&names, after)?;
                if self.port(&names, &port, &self.links()?)? {
                    self.ip(&["link", "delete", "dev", &port.name])?;
                }
            }
            Effect::Remove(..) => {
                if !after.endpoints.is_empty() {
                    return Err(Error::Engine);
                }
                self.remove_bridge(&names, false)?;
            }
        }
        let confirmation = self.confirm(root, effect, after);
        if matches!(effect, Effect::Ensure(..)) {
            match &confirmation {
                Ok(Confirmation::Confirmed) => (),
                Ok(_) => fixture_note(format_args!(
                    "Ensure {} held during final read-back",
                    names.bridge
                )),
                Err(error) => fixture_note(format_args!(
                    "Ensure {} held during final read-back: {error}",
                    names.bridge
                )),
            }
        }
        confirmation
    }

    fn confirm(
        &mut self,
        root: Uuid,
        effect: &Effect,
        after: &Inventory,
    ) -> Result<Confirmation, Error> {
        let names = Names::new(root, after.network);
        if matches!(effect, Effect::Remove(..)) {
            let links = self.links()?;
            if self.bridge(&names, &links)?
                || !self.tables(&names)?.is_empty()
                || links
                    .iter()
                    .any(|link| link.master.as_deref() == Some(&names.bridge))
            {
                return Ok(Confirmation::Unknown);
            }
            self.drain_flows(after.subnet)?;
            self.drop_resolver(after.network);
            return Ok(Confirmation::Confirmed);
        }
        if let Effect::Detach(endpoint) = effect {
            let links = self.links()?;
            if !self.bridge(&names, &links)?
                || !self.rules_match(&names, after)?
                || self.port(&names, &names.port(endpoint), &links)?
            {
                return Ok(Confirmation::Unknown);
            }
            self.drain_flows(Subnet {
                base: endpoint.address,
                prefix: 32,
            })?;
            return Ok(Confirmation::Confirmed);
        }
        let verified = match effect {
            // Readiness changes only the journal and the DNS projection.
            Effect::Ready(..) => {
                self.bridge_ready(&names, &self.links()?)? && self.rules_match(&names, after)?
            }
            Effect::Attach(endpoint, ..) | Effect::RenewDeadline(endpoint, _) => {
                self.verified(&names, after, PortReadBack::Require(endpoint.handle))?
            }
            _ => self.verified(&names, after, PortReadBack::All)?,
        };
        if !verified {
            fixture_note(format_args!(
                "{} held: expected an up, owned bridge, the intended nft tables, and {} up, owned ports",
                names.bridge,
                after.endpoints.len()
            ));
            return Ok(Confirmation::Unknown);
        }
        self.bind_resolver(after)?;
        Ok(Confirmation::Confirmed)
    }

    fn recover(
        &mut self,
        root: Uuid,
        effect: &Effect,
        before: Option<&Inventory>,
        after: &Inventory,
    ) -> Result<Confirmation, Error> {
        match self.confirm(root, effect, after) {
            Ok(Confirmation::Confirmed) => return Ok(Confirmation::Confirmed),
            // A failed read proves nothing. The longer deadline may be in
            // place, and going back to the old one would cut off a container
            // that runs. Leave the renewal unfinished until a read works.
            Err(error) if matches!(effect, Effect::RenewDeadline(..)) => return Err(error),
            _ => {}
        }
        let names = Names::new(root, after.network);
        match effect {
            Effect::Ensure(..) => {
                self.remove_bridge(&names, true)?;
                self.drop_resolver(after.network);
                self.apply(root, effect, before, after, None)
            }
            Effect::Attach(endpoint, ..) => {
                let before = before.ok_or(Error::Engine)?;
                let links = self.links()?;
                if !self.bridge(&names, &links)? || self.tables(&names)?.is_empty() {
                    return Ok(Confirmation::Unknown);
                }
                self.remove_partial_port(&names, endpoint)?;
                let links = self.links()?;
                if !self.bridge_ready(&names, &links)?
                    || !self.ports_match(&names, before, &links, PortReadBack::AllowAbsent)?
                {
                    return Ok(Confirmation::Unknown);
                }
                self.drain_flows(Subnet {
                    base: endpoint.address,
                    prefix: 32,
                })?;
                self.rules(&names, before)?;
                if self.verified(&names, before, PortReadBack::AllowAbsent)? {
                    self.bind_resolver(before)?;
                    Ok(Confirmation::Absent)
                } else {
                    Ok(Confirmation::Unknown)
                }
            }
            // Confirm an already installed certified deadline by read-back.
            // Recovery never dispatches an unresolved deadline extension. It
            // goes back to the old deadline instead. A container that ended
            // during its renewal has no port any more, and a fence since then
            // left that port out of the rules, so they can match neither side.
            Effect::RenewDeadline(endpoint, _) => {
                let before = before.ok_or(Error::Engine)?;
                let links = self.links()?;
                if !self.bridge_ready(&names, &links)?
                    || !self.ports_match(&names, before, &links, PortReadBack::AllowAbsent)?
                {
                    return Ok(Confirmation::Unknown);
                }
                // Never shorten a deadline that is in place for a live port.
                if self.port(&names, &names.port(endpoint), &links)?
                    && self.rules_match(&names, after)?
                {
                    return Ok(Confirmation::Unknown);
                }
                if !self.rules_match(&names, before)? {
                    self.rules(&names, before)?;
                }
                if self.verified(&names, before, PortReadBack::AllowAbsent)? {
                    self.bind_resolver(before)?;
                    Ok(Confirmation::Absent)
                } else {
                    Ok(Confirmation::Unknown)
                }
            }
            _ => self.apply(root, effect, before, after, None),
        }
    }

    fn gone(&mut self, root: Uuid, inventories: &[Inventory]) -> Result<bool, Error> {
        let first = inventories.first().ok_or(Error::Engine)?;
        let names = Names::new(root, first.network);
        let links = self.links()?;
        if self.bridge(&names, &links)?
            || links.iter().any(|link| {
                link.master.as_deref() == Some(&names.bridge)
                    || link
                        .ifalias
                        .as_ref()
                        .is_some_and(|alias| alias.starts_with(&names.label))
            })
        {
            return Ok(false);
        }
        for inventory in inventories {
            if inventory.network != first.network || inventory.subnet != first.subnet {
                return Err(Error::Engine);
            }
            for endpoint in &inventory.endpoints {
                let port = names.port(endpoint);
                if links.iter().any(|link| {
                    link.ifname == port.name || link.ifname == format!("vp{}", &port.name[2..])
                }) {
                    return Ok(false);
                }
            }
        }
        let routes = self.ip(&crate::range::ROUTE_LIST)?;
        crate::range::check(
            Range {
                base: first.subnet.base,
                prefix: first.subnet.prefix,
                project_prefix: first.subnet.prefix,
            },
            &[],
            &BTreeMap::new(),
            &routes,
            &self.ip(&["-j", "-4", "addr", "show"])?,
        )?;
        // Owned rules may outlive a vanished bridge. Sweep only after
        // checking every current and pending port name for this generation.
        self.remove_bridge(&names, false)?;
        Ok(
            self.confirm(root, &Effect::Remove(first.network, first.subnet), first)?
                == Confirmation::Confirmed,
        )
    }

    fn check_range(
        &self,
        root: Uuid,
        range: Range,
        inventories: &[Inventory],
    ) -> Result<(), Error> {
        let links = self.links()?;
        let mut known = BTreeMap::new();
        for inventory in inventories {
            let names = Names::new(root, inventory.network);
            if self.bridge(&names, &links)? {
                known.insert(names.bridge, inventory.subnet);
            }
        }
        let routes = self.ip(&crate::range::ROUTE_LIST)?;
        let addresses = self.ip(&["-j", "-4", "addr", "show"])?;
        crate::range::check(range, &self.config.denied, &known, &routes, &addresses)
    }

    fn routed(&self) -> bool {
        self.routed.is_some()
    }

    fn check_routed_range(
        &self,
        root: Uuid,
        subnet: Subnet,
        inventories: &[Inventory],
    ) -> Result<(), Error> {
        let routed = self.routed.as_ref().ok_or(Error::InvalidRange)?;
        if !subnet.routed() {
            return Err(Error::InvalidRange);
        }
        let links = self.links()?;
        let mut known = BTreeMap::new();
        for inventory in inventories {
            let names = Names::new(root, inventory.network);
            if self.bridge(&names, &links)? {
                known.insert(names.bridge, inventory.subnet);
            }
        }
        // The data-plane namespace must not shadow the host's own routes
        // or addresses, even though no project packets are routed there.
        crate::range::check_project_pool(
            subnet,
            "",
            &[],
            &BTreeMap::new(),
            &self.config.ip.run(&crate::range::ROUTE_LIST, None)?,
            &self.config.ip.run(&["-j", "-4", "addr", "show"], None)?,
        )?;
        crate::range::check_project_pool(
            subnet,
            &routed.interface,
            &self.config.denied,
            &known,
            &self.ip(&crate::range::ROUTE_LIST)?,
            &self.ip(&["-j", "-4", "addr", "show"])?,
        )?;
        routed.install_guard(self)
    }

    fn audit(&mut self, root: Uuid, inventory: &Inventory) -> Result<Confirmation, Error> {
        if !self.verified(
            &Names::new(root, inventory.network),
            inventory,
            PortReadBack::All,
        )? {
            return Ok(Confirmation::Unknown);
        }
        self.bind_resolver(inventory)?;
        Ok(Confirmation::Confirmed)
    }
}

fn boot_id() -> Result<Uuid, Error> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .parse()
        .map_err(|_| Error::Engine)
}

fn boottime(boot: Uuid) -> Result<Deadline, Error> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    let millis = (now.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add(now.tv_nsec as u64 / 1_000_000);
    Ok(Deadline {
        clock: boot,
        millis: NonZeroU64::new(millis.max(1)).ok_or(Error::Engine)?,
    })
}

impl ProjectNetworks<Linux> {
    pub fn clock(&self) -> Result<Deadline, Error> {
        self.engine.now()
    }

    /// Verify and refresh the containment guard even when reusing an existing
    /// bridge. Return authority bound to the exact kernel network namespace.
    pub fn routed_boundary(&self, subnet: Subnet) -> Result<(Uuid, TargetIdentity), Error> {
        let inventories = self
            .state
            .projects
            .values()
            .filter(|project| !project.removed)
            .map(Project::installed)
            .collect::<Vec<_>>();
        self.engine
            .check_routed_range(self.state.root, subnet, &inventories)?;
        let routed = self.engine.routed.as_ref().ok_or(Error::Engine)?;
        Ok((self.engine.boot, routed.namespace.identity()?))
    }

    /// A resolver for this controller's projects. It answers from the view
    /// the controller last published, so it never waits for a network
    /// operation, and it shares the controller's listeners.
    pub fn dns_server(&self) -> DnsServer {
        DnsServer {
            boot: self.engine.boot,
            upstream: self.engine.upstream.clone(),
            sockets: self.engine.sockets.clone(),
            snapshot: self.dns(),
        }
    }

    /// Refresh the floors and service at most one DNS datagram per bound
    /// project. Kernel fencing does not depend on it.
    pub fn poll_dns(&mut self, floors: &AuthorityFloors) -> Result<usize, Error> {
        self.refresh(floors)?;
        self.dns_server()
            .poll_using(|view, network, name, now| view.local_answer(network, name, now))
    }
}

/// The project resolver: listeners shared with the engine and the view the
/// controller publishes. Its owner polls it on a thread of its own.
#[derive(Clone)]
pub struct DnsServer {
    boot: Uuid,
    upstream: upstream::Upstream,
    sockets: Arc<Mutex<Sockets>>,
    snapshot: DnsSnapshot,
}

impl DnsServer {
    /// Switch all listeners to the public resolvers checked by the routed link.
    pub fn use_public_resolvers(&self, resolvers: &[Ipv4Addr]) -> Result<(), Error> {
        if self.upstream.link.is_none()
            || resolvers.len() > upstream::MAX_RESOLVERS
            || resolvers.iter().any(|address| !policy::public(*address))
        {
            return Err(Error::Engine);
        }
        *self.upstream.resolvers.write().map_err(|_| Error::Engine)? = resolvers
            .iter()
            .map(|&address| SocketAddrV4::new(address, 53))
            .collect();
        Ok(())
    }

    /// The view this resolver answers from, and its fenced set.
    pub fn snapshot(&self) -> &DnsSnapshot {
        &self.snapshot
    }

    /// Serve only current endpoints selected by the trusted committed
    /// projection. None means unavailable evidence and returns SERVFAIL.
    pub fn poll_committed(
        &self,
        mut published: impl FnMut(Network, &EndpointName, Deadline) -> Option<Vec<AttachmentHandle>>,
    ) -> Result<usize, Error> {
        self.poll_project(|network, name, now| Some((published(network, name, now)?, Vec::new())))
    }

    /// The caller supplies committed addresses in replica order. A local
    /// address requires its exact live attachment in the network view.
    /// Remote addresses must belong to another slice in the routed project.
    /// `None`, like an answer with nothing live, is SERVFAIL.
    pub fn poll_project(
        &self,
        mut published: impl FnMut(
            Network,
            &EndpointName,
            Deadline,
        ) -> Option<(Vec<AttachmentHandle>, Vec<Ipv4Addr>)>,
    ) -> Result<usize, Error> {
        self.poll_project_answers(|network, name, now| {
            if name.project.is_some() {
                return ProjectAnswer::Absent;
            }
            match published(network, &name.label, now) {
                Some((handles, remote)) => ProjectAnswer::Records(handles, remote),
                None => ProjectAnswer::Unavailable,
            }
        })
    }

    /// [`Self::poll_project`] for a caller that knows its project's label and
    /// readable names, and can prove a name absent:
    /// [`ProjectAnswer::Absent`] is NXDOMAIN.
    pub fn poll_project_answers(
        &self,
        mut published: impl FnMut(Network, &ProjectName, Deadline) -> ProjectAnswer,
    ) -> Result<usize, Error> {
        self.poll_using(|view, network, name, now| {
            view.committed_answer(network, name, now, published(network, name, now))
        })
    }

    fn exchange(
        &self,
        query: &[u8],
        tcp: bool,
    ) -> impl FnOnce() -> Option<Vec<u8>> + Send + 'static {
        let (upstream, query) = (self.upstream.clone(), query.to_vec());
        move || upstream.exchange(&query, tcp)
    }

    fn poll_using(
        &self,
        mut lookup: impl FnMut(&DnsView, Network, &ProjectName, Deadline) -> Lookup,
    ) -> Result<usize, Error> {
        let mut sockets = self.sockets.lock().map_err(|_| Error::Engine)?;
        let Sockets {
            resolvers,
            forwarder,
        } = &mut *sockets;
        let view = self.snapshot.view();
        let now = boottime(self.boot)?;
        let mut served = 0;
        for (client, reply) in forwarder.poll(Instant::now()) {
            if view.accepts_forwarded_reply(
                client.handle,
                *client.address.ip(),
                boottime(self.boot)?,
            ) && resolvers
                .get(&client.handle.network)
                .is_some_and(|listener| listener.socket.send_to(&reply, client.address).is_ok())
            {
                served += 1;
            }
        }
        for (network, listener) in resolvers.iter_mut() {
            let project = view.project(*network, now);
            let live = |id| project.is_some_and(|project| project.endpoints.contains_key(&id));
            listener.rotation.retain(live);
            listener.queries.retain(|id, _| live(*id));
            let rotation = &mut listener.rotation;
            served += listener.tcp.poll(
                |source| {
                    view.endpoint(*network, source, now)
                        .map(|endpoint| endpoint.handle)
                },
                |handle, source, query| {
                    let clock = boottime(self.boot).ok()?;
                    let endpoint = view.endpoint(*network, source, clock)?;
                    if endpoint.handle != handle {
                        return None;
                    }
                    let outbound =
                        endpoint.spec.egress == Egress::Outbound && self.upstream.available();
                    match crate::resolver::resolve_tcp(query, outbound, |name| {
                        rotation.answer(
                            handle.attachment(),
                            &name.label,
                            query,
                            lookup(&view, *network, name, clock),
                        )
                    }) {
                        DnsAction::Reply(reply) => Some(Answer::Reply(reply)),
                        DnsAction::Forward => Some(
                            match Pending::start(network.project, self.exchange(query, true)) {
                                Ok(pending) => Answer::Later(pending),
                                Err(_) => Answer::Reply(crate::resolver::failure(query)),
                            },
                        ),
                        DnsAction::Drop => None,
                    }
                },
            );
            // Each poll drains up to one datagram per admitted endpoint.
            // A datagram over its sender's budget is dropped without
            // costing another querier its turn.
            for _ in 0..crate::MAX_ENDPOINTS {
                let mut query = [0; 513];
                let (length, source) = match listener.socket.recv_from(&mut query) {
                    Ok(value) => value,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => return Err(error.into()),
                };
                let SocketAddr::V4(source) = source else {
                    continue;
                };
                let Some(client) = view.endpoint(*network, *source.ip(), now) else {
                    continue;
                };
                let client = client.handle.attachment();
                let counter = listener
                    .queries
                    .entry(client)
                    .or_insert((Instant::now(), 0));
                if counter.0.elapsed() >= Duration::from_secs(1) {
                    *counter = (Instant::now(), 0);
                }
                if counter.1 >= policy::DNS_QUERY_RATE {
                    continue;
                }
                counter.1 += 1;
                let query = &query[..length];
                match view.serve(
                    *network,
                    *source.ip(),
                    query,
                    now,
                    self.upstream.available(),
                    |view, network, name, clock| {
                        let found = lookup(view, network, name, clock);
                        rotation.answer(client, &name.label, query, found)
                    },
                ) {
                    DnsServe::Reply(reply, deadline) => {
                        if deadline.is_none_or(|deadline| {
                            boottime(self.boot).is_ok_and(|clock| deadline.valid_at(clock))
                        }) {
                            // UDP is lossy: a reply the socket refuses is
                            // dropped and the other queriers are still served.
                            if listener.socket.send_to(&reply, source).is_ok() {
                                served += 1;
                            }
                        }
                    }
                    DnsServe::Forward(handle) => {
                        let client = DnsClient {
                            handle,
                            address: source,
                        };
                        let accepted = forwarder.enqueue(
                            query,
                            client,
                            |other| other.handle == handle,
                            Instant::now(),
                            || Pending::start(network.project, self.exchange(query, false)),
                        );
                        if !accepted {
                            let _ = listener
                                .socket
                                .send_to(&crate::resolver::failure(query), source);
                        }
                    }
                    DnsServe::Drop => {}
                }
            }
        }
        Ok(served)
    }
}

#[cfg(test)]
#[test]
fn tool_output_stays_in_memory() {
    const TMPFS_MAGIC: u32 = 0x0102_1994;
    let mut file = scratch().unwrap();
    assert_eq!(
        rustix::fs::fstatfs(&file).unwrap().f_type as u32,
        TMPFS_MAGIC
    );
    file.write_all(b"table").unwrap();
    file.rewind().unwrap();
    let mut read = String::new();
    file.read_to_string(&mut read).unwrap();
    assert_eq!(read, "table");
}

#[test]
fn routed_dns_listeners_share_a_changed_public_resolver_list() {
    let namespace = NetNamespace(File::open("/proc/self/ns/net").unwrap());
    let server = DnsServer {
        boot: Uuid::nil(),
        upstream: upstream::Upstream {
            link: Some((Arc::new(namespace), crate::INTERNET_LINK)),
            ..Default::default()
        },
        sockets: Arc::default(),
        snapshot: DnsSnapshot::default(),
    };
    let listener = server.clone();
    let defaults = [[1, 1, 1, 1].into(), [9, 9, 9, 9].into()];
    let chosen = [
        [8, 8, 8, 8].into(),
        [1, 0, 0, 1].into(),
        [208, 67, 222, 222].into(),
    ];
    for list in [&defaults[..], &chosen, &defaults] {
        server.use_public_resolvers(list).unwrap();
        assert_eq!(
            *listener.upstream.resolvers.read().unwrap(),
            list.iter()
                .map(|&address| SocketAddrV4::new(address, 53))
                .collect::<Vec<_>>()
        );
    }
    assert!(
        server
            .use_public_resolvers(&[[127, 0, 0, 1].into()])
            .is_err()
    );
    assert_eq!(listener.upstream.resolvers.read().unwrap().len(), 2);
}
