//! The node's internet connection for the services that ask for one: a link
//! between the mesh namespace and the host's, its rules on both sides, and
//! the few host settings it needs. Nothing here touches a project's own
//! rules or the mesh links.

use super::*;
use crate::internet_rules::{
    docker_exceptions, firewall_blocks, host_table, mesh_table, take_table, way, Handoff,
    InternetBlock, Iptables, Way, HOST_LINK, LINK, TABLE,
};
use serde_json::Value;

/// The mesh namespace's routing table for the default route. Its main table
/// never gets one, so mesh transport cannot leave through the link.
const ROUTES: &str = "4266";
/// The route protocol Canaveral marks its own routes with.
const ROUTE_PROTOCOL: &str = "99";
const RECORD: &str = "internet.json";
/// The families of the tables. Only the second can take a packet that is
/// addressed to another machine.
const INET: &str = "inet";
const NETDEV: &str = "netdev";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Internet {
    Open,
    /// Prepared but not open: there is a way out, and nothing uses it.
    Ready,
    Closed(InternetBlock),
}

pub struct InternetTools {
    pub ip: Tool,
    pub nft: Tool,
    pub nsenter: Tool,
    /// Present on machines with Docker, whose user chain needs an exception.
    pub iptables: Option<Tool>,
}

/// The cards on which this module turned forwarding on. The setting lasts
/// until a reboot, and so does the record's meaning.
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    boot: Uuid,
    forwarding: BTreeSet<String>,
}

/// A table as it was rendered and as the kernel listed it right after.
type Installed = Option<(String, String)>;

pub struct InternetPath {
    tools: InternetTools,
    mesh: routed::RoutedNamespace,
    owner: String,
    mac: String,
    inside_mac: String,
    record: PathBuf,
    boot: Uuid,
    host_rules: Installed,
    take_rules: Installed,
    mesh_rules: Installed,
}

impl InternetPath {
    /// `state` is a private directory that outlives a restart of the caller.
    pub fn new(
        tools: InternetTools,
        namespace: NetNamespace,
        owner: Uuid,
        state: &Path,
    ) -> Result<Self, Error> {
        Self::build(tools, namespace, owner, state, false)
    }

    #[cfg(feature = "native-fixture")]
    pub fn new_fixture(
        tools: InternetTools,
        namespace: NetNamespace,
        owner: Uuid,
        state: &Path,
    ) -> Result<Self, Error> {
        Self::build(tools, namespace, owner, state, true)
    }

    fn build(
        tools: InternetTools,
        namespace: NetNamespace,
        owner: Uuid,
        state: &Path,
        fixture: bool,
    ) -> Result<Self, Error> {
        for tool in [&tools.ip, &tools.nft, &tools.nsenter]
            .into_iter()
            .chain(&tools.iptables)
        {
            tool.verify()?;
        }
        Ok(Self {
            tools,
            mesh: routed::RoutedNamespace::new(namespace, LINK.into(), fixture)?,
            owner: format!("canaveral-internet:{owner}"),
            mac: creation_mac(&format!("{:x}", Sha256::digest(owner.as_bytes()))),
            inside_mac: creation_mac(&format!("{:x}", Sha256::digest(owner.to_string()))),
            record: state.join(RECORD),
            boot: boot_id()?,
            host_rules: None,
            take_rules: None,
            mesh_rules: None,
        })
    }

    /// Create or repair the connection and decide again where it may lead.
    /// `resolvers` are the public DNS resolvers, such as
    /// [`crate::PUBLIC_RESOLVERS`]: the way out is decided for their
    /// addresses, and the mesh namespace itself reaches nothing else.
    /// `denied` are the node and control addresses no workload may reach. A
    /// connection that is not open forwards nothing, also after an error
    /// other than [`Error::InternetNotClosed`].
    pub fn open(&mut self, resolvers: &[Ipv4Addr], denied: &[Ipv4Addr]) -> Result<Internet, Error> {
        self.checked(resolvers, denied, true)
    }

    /// Like [`Self::open`], for a machine on which no workload asks: decide
    /// the way out, and leave the link closed. Opening it makes the kernel
    /// track every connection of the machine, and can turn on forwarding and
    /// change Docker's rules. This changes nothing outside the link.
    pub fn prepare(
        &mut self,
        resolvers: &[Ipv4Addr],
        denied: &[Ipv4Addr],
    ) -> Result<Internet, Error> {
        self.checked(resolvers, denied, false)
    }

    fn checked(
        &mut self,
        resolvers: &[Ipv4Addr],
        denied: &[Ipv4Addr],
        asked: bool,
    ) -> Result<Internet, Error> {
        self.reconcile(resolvers, denied, asked)
            .map_err(|error| self.close().map_or(Error::InternetNotClosed, |()| error))
    }

    /// Docker and its iptables can come and go while the link stays.
    pub fn use_iptables(&mut self, iptables: Option<Tool>) {
        self.tools.iptables = iptables;
    }

    /// Stop all traffic at once and undo the changes outside the link.
    pub fn close(&mut self) -> Result<(), Error> {
        // The link goes first: it needs neither nftables nor a read-back.
        // A foreign link with its name is not ours to take down. It only
        // matters below, if rules of ours are still there.
        let down = self.host_links().and_then(|links| {
            if !self.owned(&links).unwrap_or(false) {
                return Ok(());
            }
            self.tools
                .ip
                .run(&["link", "set", "dev", HOST_LINK, "down"], None)
                .map(drop)
        });
        // The other side refuses the traffic by itself, also when the link
        // could not be taken down.
        let inside = self
            .mesh_ruleset()
            .and_then(|ruleset| self.owned_table(&ruleset, INET))
            .and_then(|present| {
                if present {
                    self.install_mesh(&[], None)
                } else {
                    Ok(())
                }
            });
        let exceptions = self.docker(None);
        // The guard goes last: only a card that no longer forwards for this
        // link can do without it. It would drop the traffic of whoever turns
        // forwarding on next.
        let rules = self
            .restore_forwarding(None)
            .and_then(|()| self.close_host_rules(down.is_ok()));
        down.and(inside).and(exceptions).and(rules)
    }

    /// Leave a host table that only refuses the link, or none without a link
    /// that could carry traffic.
    fn close_host_rules(&mut self, down: bool) -> Result<(), Error> {
        if !self.owned_table(&self.host_ruleset()?, INET)? {
            return Ok(());
        }
        let present = self.owned(&self.host_links()?)?;
        let handoff = if present { self.host_handoff()? } else { None };
        match handoff {
            Some(handoff) => self.install_host(handoff, None, &[], false),
            None if down || !present => self.delete_host_table(INET),
            None => Err(Error::Engine),
        }
    }

    fn delete_host_table(&mut self, family: &str) -> Result<(), Error> {
        self.host_rules = None;
        let script = format!("delete table {family} {TABLE}\n");
        self.tools
            .nft
            .run(&["-f", "-"], Some(script.as_bytes()))
            .map(drop)
    }

    /// Remove the connection and everything that belongs to it.
    pub fn remove(&mut self) -> Result<(), Error> {
        self.close()?;
        self.remove_link()?;
        self.mesh_rules = None;
        self.take_rules = None;
        let ruleset = self.host_ruleset()?;
        for family in [NETDEV, INET] {
            if self.owned_table(&ruleset, family)? {
                self.delete_host_table(family)?;
            }
        }
        let script = format!("delete table inet {TABLE}\n");
        if self.owned_table(&self.mesh_ruleset()?, INET)? {
            self.mesh_run(&self.tools.nft, &["-f", "-"], Some(script.as_bytes()))?;
        }
        Ok(())
    }

    fn reconcile(
        &mut self,
        resolvers: &[Ipv4Addr],
        denied: &[Ipv4Addr],
        asked: bool,
    ) -> Result<Internet, Error> {
        let ruleset = self.host_ruleset()?;
        self.owned_table(&ruleset, INET)?;
        self.owned_table(&ruleset, NETDEV)?;
        self.owned_table(&self.mesh_ruleset()?, INET)?;
        // The host's rules refuse its own addresses by their kind. The mesh
        // side names them as well, for when the host's rules are gone.
        let (own, broadcasts) = self.host_addresses()?;
        let named: BTreeSet<Ipv4Addr> = denied.iter().chain(&own).copied().collect();
        let denied = &named.into_iter().collect::<Vec<_>>()[..];
        let links = self.host_links()?;
        let handoff = match self.ready_handoff(&links)? {
            Some(handoff) => handoff,
            None => {
                self.remove_link()?;
                let routes = self.tools.ip.run(&crate::range::ROUTE_LIST, None)?;
                let handoff = Handoff::free(&routes)?;
                // Both sides drop everything before the link exists.
                self.install_mesh(denied, None)?;
                self.install_host(handoff, None, denied, false)?;
                self.create_link(handoff)?;
                handoff
            }
        };
        // Without this the kernel answers no route question for the link.
        write_setting(&forwarding(HOST_LINK), "1")?;
        let answers: Vec<_> = resolvers
            .iter()
            .map(|resolver| {
                let resolver = resolver.to_string();
                let from = handoff.inside().to_string();
                self.tools
                    .ip
                    .run(
                        &[
                            "-j", "-4", "route", "get", &resolver, "from", &from, "iif", HOST_LINK,
                        ],
                        None,
                    )
                    .ok()
            })
            .collect();
        let decided = way(&answers, &self.host_links()?, self.mesh.fixture);
        let decided = match decided {
            Ok(way) if self.firewall_admits(&ruleset, &way, asked)? => Ok(way),
            Ok(_) => Err(InternetBlock::Firewall),
            Err(block) => Err(block),
        };
        let way = decided.as_ref().ok().filter(|_| asked);
        if way.is_none() {
            self.install_mesh(denied, None)?;
            self.docker(None)?;
            // Before the guard goes, as in `close`.
            self.restore_forwarding(None)?;
        }
        // A card that forwarded before, or that someone else made forward
        // since, is not ours to guard or to restore.
        let guard = match way {
            Some(way) => {
                read_setting("/proc/sys/net/ipv4/ip_forward")? != "1"
                    && (read_setting(&forwarding(&way.name))? != "1"
                        || self.read_record()?.forwarding.contains(&way.name))
            }
            None => false,
        };
        // Also refused while the link is closed, because the probes ask for it.
        let refused: Vec<_> = denied
            .iter()
            .copied()
            .chain(decided.as_ref().ok().map(|way| way.gateway))
            .collect();
        self.install_host(handoff, way, &refused, guard)?;
        // Only now, with the rules above in place, the machine takes packets.
        self.install_take()?;
        self.restore_forwarding(way.filter(|_| guard).map(|way| way.name.as_str()))?;
        if let Some(way) = way {
            if guard {
                let mut record = self.read_record()?;
                if record.forwarding.insert(way.name.clone()) {
                    self.write_record(&record)?;
                }
            }
            write_setting(&forwarding(&way.name), "1")?;
        }
        if decided.is_ok() {
            // Before a new link carries anything, and before this machine is
            // offered to a workload. A link that fails this later is closed
            // by the caller.
            let arrivals = || {
                let list = ["-j", "list", "chain", "inet", TABLE, "arrive"];
                self.tools.nft.run(&list, None)
            };
            let targets: Vec<_> = refused.iter().chain(&broadcasts).copied().collect();
            internet_probe::isolated(&self.mesh, arrivals, &targets)?;
        }
        if way.is_some() {
            self.install_mesh(denied, Some(resolvers))?;
        }
        Ok(match decided {
            Ok(_) if asked => Internet::Open,
            Ok(_) => Internet::Ready,
            Err(block) => Internet::Closed(block),
        })
    }

    fn mesh_run(&self, tool: &Tool, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
        self.mesh.run_tool(&self.tools.nsenter, tool, args, input)
    }

    fn mesh_ip(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.mesh_run(&self.tools.ip, args, None)
    }

    fn host_links(&self) -> Result<Vec<Link>, Error> {
        parse(&self.tools.ip.run(&["-j", "-d", "link", "show"], None)?)
    }

    fn mesh_links(&self) -> Result<Vec<Link>, Error> {
        parse(&self.mesh_ip(&["-j", "-d", "link", "show"])?)
    }

    fn host_ruleset(&self) -> Result<Value, Error> {
        parse(&self.tools.nft.run(&["-j", "list", "ruleset"], None)?)
    }

    fn mesh_ruleset(&self) -> Result<Value, Error> {
        parse(&self.mesh_run(&self.tools.nft, &["-j", "list", "ruleset"], None)?)
    }

    /// Whether the table exists. A foreign table with its name is refused.
    fn owned_table(&self, ruleset: &Value, family: &str) -> Result<bool, Error> {
        let entries = ruleset["nftables"].as_array().ok_or(Error::Engine)?;
        let mut tables = entries
            .iter()
            .filter_map(|entry| entry.get("table"))
            .filter(|table| table["family"] == family && table["name"] == TABLE);
        match tables.next() {
            None => Ok(false),
            Some(table) if table["comment"] == self.owner.as_str() => Ok(true),
            Some(_) => Err(Error::Engine),
        }
    }

    /// Whether the host's end of the link exists. A foreign link with its
    /// name is refused.
    fn owned(&self, links: &[Link]) -> Result<bool, Error> {
        match links.iter().find(|link| link.ifname == HOST_LINK) {
            None => Ok(false),
            Some(link)
                if link.is_kind("veth")
                    && (link.ifalias.as_deref() == Some(&self.owner)
                        || link.matches_creation(HOST_LINK, "veth", &self.mac)) =>
            {
                Ok(true)
            }
            Some(_) => Err(Error::Engine),
        }
    }

    /// The addresses of a complete link. Anything less is built again.
    fn ready_handoff(&self, links: &[Link]) -> Result<Option<Handoff>, Error> {
        let ready = |links: &[Link], name: &str| {
            links.iter().any(|link| {
                link.ifname == name
                    && link.is_kind("veth")
                    && link.is_up()
                    && link.ifalias.as_deref() == Some(&self.owner)
            })
        };
        if !self.owned(links)?
            || !ready(links, HOST_LINK)
            || !ready(&self.mesh_links()?, LINK)
            || !self.host_routing()?.is_empty()
            || !self.takes_nothing_by_itself()?
        {
            return Ok(None);
        }
        let Some(handoff) = self.host_handoff()? else {
            return Ok(None);
        };
        let inside = only_address(&self.mesh_ip(&["-j", "-4", "addr", "show", "dev", LINK])?)?;
        Ok(
            (inside == Some(handoff.inside()) && self.mesh_routes_match(handoff)?)
                .then_some(handoff),
        )
    }

    /// Every IPv4 address of the machine but the loopback ones, and the
    /// broadcast addresses of their networks. A network of one or two
    /// addresses has none, and neither has a card that is off.
    fn host_addresses(&self) -> Result<(Vec<Ipv4Addr>, Vec<Ipv4Addr>), Error> {
        let interfaces: Vec<Value> =
            parse(&self.tools.ip.run(&["-j", "-4", "addr", "show"], None)?)?;
        let (mut own, mut broadcasts) = (Vec::new(), Vec::new());
        for interface in &interfaces {
            let up = interface["flags"]
                .as_array()
                .is_some_and(|flags| flags.iter().any(|flag| flag == "UP"));
            for entry in interface["addr_info"].as_array().into_iter().flatten() {
                let address = entry["local"].as_str().and_then(|text| text.parse().ok());
                let (Some(address), Some(prefix)) = (address, entry["prefixlen"].as_u64()) else {
                    continue;
                };
                if Ipv4Addr::is_loopback(&address) {
                    continue;
                }
                own.push(address);
                if up && prefix <= 30 {
                    broadcasts.push(Ipv4Addr::from(u32::from(address) | (u32::MAX >> prefix)));
                }
            }
        }
        Ok((own, broadcasts))
    }

    /// The /30 the host's end of the link has an address in.
    fn host_handoff(&self) -> Result<Option<Handoff>, Error> {
        let show = ["-j", "-4", "addr", "show", "dev", HOST_LINK];
        Ok(only_address(&self.tools.ip.run(&show, None)?)?.and_then(Handoff::of_host))
    }

    /// Whether the machine by itself refuses what the link sends: the inner
    /// end does not ask for the host's hardware address and sends to its own.
    /// The host then has to know the inner end's.
    fn takes_nothing_by_itself(&self) -> Result<bool, Error> {
        let silent = self.mesh_links()?.iter().any(|link| {
            link.ifname == LINK
                && link.address.as_deref() == Some(&self.inside_mac)
                && link.flags.iter().any(|flag| flag == "NOARP")
        });
        let known: Vec<Value> = parse(
            &self
                .tools
                .ip
                .run(&["-j", "-4", "neigh", "show", "dev", HOST_LINK], None)?,
        )?;
        Ok(silent
            && known.iter().any(|entry| {
                entry["lladdr"] == self.inside_mac.as_str()
                    && entry["state"]
                        .as_array()
                        .is_some_and(|state| state.iter().any(|state| state == "PERMANENT"))
            }))
    }

    /// The host's routing rules about packets from the link. An earlier
    /// version made some. They also refuse every answer on a machine that
    /// checks the way back to a sender, because the kernel then asks for a
    /// route as if the packet came from the link.
    fn host_routing(&self) -> Result<Vec<Value>, Error> {
        let rules: Vec<Value> = parse(&self.tools.ip.run(&["-j", "-4", "rule", "show"], None)?)?;
        Ok(rules
            .into_iter()
            .filter(|rule| rule["iif"] == HOST_LINK)
            .collect())
    }

    fn mesh_routes_match(&self, handoff: Handoff) -> Result<bool, Error> {
        // A table without routes does not exist, which `ip` reports as an
        // error.
        let Ok(routes) = self.mesh_ip(&["-N", "-j", "-4", "route", "show", "table", ROUTES]) else {
            return Ok(false);
        };
        let routes: Vec<Value> = parse(&routes)?;
        let default = matches!(routes.as_slice(), [route]
            if route["dst"] == "default"
                && route["gateway"] == handoff.host().to_string()
                && route["dev"] == LINK);
        let rules = self.mesh_rules()?;
        Ok(default
            && rules.len() == 3
            && rules
                .iter()
                .any(|rule| rule["src"] == "10.128.0.0" && rule["srclen"] == 12)
            && rules.iter().any(|rule| rule["oif"] == LINK)
            && rules
                .iter()
                .any(|rule| rule["src"] == handoff.inside().to_string()))
    }

    /// The mesh namespace's routing rules that lead to the link.
    fn mesh_rules(&self) -> Result<Vec<Value>, Error> {
        let rules: Vec<Value> = parse(&self.mesh_ip(&["-N", "-j", "-4", "rule", "show"])?)?;
        Ok(rules
            .into_iter()
            .filter(|rule| rule["table"] == ROUTES)
            .collect())
    }

    fn remove_link(&self) -> Result<(), Error> {
        if self.owned(&self.host_links()?)? {
            // Removes the other end and its routes as well.
            self.tools
                .ip
                .run(&["link", "delete", "dev", HOST_LINK], None)?;
        }
        for rule in self.host_routing()? {
            let priority = rule["priority"].to_string();
            self.tools.ip.run(
                &[
                    "-4", "rule", "delete", "priority", &priority, "iif", HOST_LINK,
                ],
                None,
            )?;
        }
        for _ in self.mesh_rules()? {
            self.mesh_ip(&["-4", "rule", "delete", "table", ROUTES])?;
        }
        if self.mesh_links()?.iter().any(|link| link.ifname == LINK) {
            return Err(Error::Engine);
        }
        Ok(())
    }

    fn create_link(&self, handoff: Handoff) -> Result<(), Error> {
        let (host, inside) = (handoff.host().to_string(), handoff.inside().to_string());
        let namespace = self.mesh.namespace.proc_path();
        let run = |args: &[&str]| self.tools.ip.run(args, None);
        run(&[
            "link",
            "add",
            "name",
            HOST_LINK,
            "address",
            &self.mac,
            "type",
            "veth",
            "peer",
            "name",
            LINK,
            "address",
            &self.inside_mac,
            "netns",
            &namespace,
        ])?;
        run(&["link", "set", "dev", HOST_LINK, "alias", &self.owner])?;
        self.mesh_ip(&["link", "set", "dev", LINK, "alias", &self.owner])?;
        write_optional(&ipv6_off(HOST_LINK), "1")?;
        self.mesh.enter(|| write_optional(&ipv6_off(LINK), "1"))?;
        run(&["-4", "addr", "add", &format!("{host}/30"), "dev", HOST_LINK])?;
        self.mesh_ip(&["-4", "addr", "add", &format!("{inside}/30"), "dev", LINK])?;
        // After the main table, which has no default route: everything the
        // mesh namespace knows a route for never reaches these rules. A
        // query to a resolver is bound to the link, and its answer is
        // checked against the route from the link's own address.
        let own = format!("{inside}/32");
        for (priority, selector) in [
            ("32800", ["from", "10.128.0.0/12"]),
            ("32801", ["oif", LINK]),
            ("32802", ["from", &own]),
        ] {
            let mut rule = vec!["-4", "rule", "add", "priority", priority];
            rule.extend(selector);
            rule.extend(["table", ROUTES]);
            self.mesh_ip(&rule)?;
        }
        self.mesh_ip(&["link", "set", "dev", LINK, "arp", "off"])?;
        run(&["link", "set", "dev", HOST_LINK, "up"])?;
        self.mesh_ip(&["link", "set", "dev", LINK, "up"])?;
        run(&[
            "neigh",
            "replace",
            &inside,
            "lladdr",
            &self.inside_mac,
            "dev",
            HOST_LINK,
            "nud",
            "permanent",
        ])?;
        self.mesh_ip(&[
            "-4",
            "route",
            "add",
            "default",
            "via",
            &host,
            "dev",
            LINK,
            "table",
            ROUTES,
            "proto",
            ROUTE_PROTOCOL,
        ])?;
        if self.ready_handoff(&self.host_links()?)? == Some(handoff) {
            Ok(())
        } else {
            fixture_note(format_args!("internet link read-back differs"));
            Err(Error::Engine)
        }
    }

    fn install_host(
        &mut self,
        handoff: Handoff,
        way: Option<&Way>,
        denied: &[Ipv4Addr],
        guard: bool,
    ) -> Result<(), Error> {
        let rules = host_table(&self.owner, handoff, way, denied, guard);
        let run = |args: &[&str], input: Option<&[u8]>| self.tools.nft.run(args, input);
        let installed = install(INET, rules, self.host_rules.take(), run)?;
        self.host_rules = Some(installed);
        Ok(())
    }

    /// Let the machine take what the link sends, for as long as someone does
    /// not flush its rules.
    fn install_take(&mut self) -> Result<(), Error> {
        let run = |args: &[&str], input: Option<&[u8]>| self.tools.nft.run(args, input);
        let rules = take_table(&self.owner);
        let installed = install(NETDEV, rules, self.take_rules.take(), run)?;
        self.take_rules = Some(installed);
        Ok(())
    }

    fn install_mesh(
        &mut self,
        denied: &[Ipv4Addr],
        resolvers: Option<&[Ipv4Addr]>,
    ) -> Result<(), Error> {
        let rules = mesh_table(&self.owner, denied, resolvers);
        let previous = self.mesh_rules.take();
        let run = |args: &[&str], input: Option<&[u8]>| self.mesh_run(&self.tools.nft, args, input);
        let installed = install(INET, rules, previous, run)?;
        self.mesh_rules = Some(installed);
        Ok(())
    }

    fn iptables(&self, args: &[&str]) -> Result<Option<Vec<u8>>, Error> {
        let Some(tool) = &self.tools.iptables else {
            return Ok(None);
        };
        // The distributions install one binary for all iptables commands.
        let shared = tool
            .path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"xtables-"));
        let mut command = if shared { vec!["iptables"] } else { Vec::new() };
        command.extend(["-w", "1"]);
        command.extend(args);
        tool.run(&command, None).map(Some)
    }

    /// Whether the machine's firewall lets the link through, for Docker's
    /// with an exception that is only made when the link opens.
    fn firewall_admits(&self, ruleset: &Value, way: &Way, asked: bool) -> Result<bool, Error> {
        let iptables = self.iptables(&["-S"])?;
        if firewall_blocks(ruleset, iptables.is_some())? {
            return Ok(false);
        }
        let Some(rules) = iptables else {
            return Ok(true);
        };
        let rules = Iptables::new(&rules)?;
        if rules.docker() && rules.blocks() {
            if asked {
                self.docker(Some(way))?;
            }
            return Ok(true);
        }
        Ok(!rules.blocks())
    }

    /// Bring the exceptions in Docker's chain in line with `way`.
    fn docker(&self, way: Option<&Way>) -> Result<(), Error> {
        let Some(rules) = self.iptables(&["-S"])? else {
            return Ok(());
        };
        let present = Iptables::new(&rules)?.exceptions();
        let wanted = way.map(docker_exceptions);
        let wanted = wanted.as_ref().map_or(&[][..], |rules| &rules[..]);
        let edit = |action: &str, rule: &[String]| {
            let mut args = vec![action, "DOCKER-USER"];
            args.extend(rule.iter().map(String::as_str));
            self.iptables(&args).map(drop)
        };
        for rule in present.iter().filter(|rule| !wanted.contains(rule)) {
            edit("-D", rule)?;
        }
        for rule in wanted.iter().filter(|rule| !present.contains(rule)) {
            edit("-I", rule)?;
        }
        Ok(())
    }

    fn read_record(&self) -> Result<Record, Error> {
        let fresh = Record {
            boot: self.boot,
            ..Record::default()
        };
        match std::fs::read(&self.record) {
            Ok(bytes) => {
                let record: Record = serde_json::from_slice(&bytes).map_err(|_| Error::Journal)?;
                Ok(if record.boot == self.boot {
                    record
                } else {
                    fresh
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(fresh),
            Err(error) => Err(error.into()),
        }
    }

    fn write_record(&self, record: &Record) -> Result<(), Error> {
        let directory = self.record.parent().ok_or(Error::PrivateRoot)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, record).map_err(|_| Error::Journal)?;
        file.as_file().sync_all()?;
        file.persist(&self.record).map_err(|error| error.error)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    /// Turn forwarding off again on every recorded card but `keep`. When the
    /// whole machine forwards by now, someone else relies on it.
    fn restore_forwarding(&self, keep: Option<&str>) -> Result<(), Error> {
        let mut record = self.read_record()?;
        let before = record.forwarding.len();
        let everywhere = read_setting("/proc/sys/net/ipv4/ip_forward")? == "1";
        for card in std::mem::take(&mut record.forwarding) {
            if keep == Some(card.as_str()) {
                record.forwarding.insert(card);
            } else if !everywhere {
                // The card can be gone.
                write_optional(&forwarding(&card), "0")?;
            }
        }
        if record.forwarding.len() != before {
            self.write_record(&record)?;
        }
        Ok(())
    }
}

/// Replace a table in one transaction, unless the kernel still lists exactly
/// what it listed after the same rules were installed.
fn install(
    family: &str,
    rules: String,
    previous: Installed,
    run: impl Fn(&[&str], Option<&[u8]>) -> Result<Vec<u8>, Error>,
) -> Result<(String, String), Error> {
    let list =
        || run(&["-j", "list", "table", family, TABLE], None).and_then(|json| listing(&json));
    if let Some((text, listed)) = previous {
        if text == rules && list().is_ok_and(|now| now == listed) {
            return Ok((text, listed));
        }
    }
    let script = format!("table {family} {TABLE}\ndelete table {family} {TABLE}\n{rules}");
    run(&["-f", "-"], Some(script.as_bytes()))?;
    let listed = list()?;
    Ok((rules, listed))
}

/// A table listing without what changes by itself: handles, counts and the
/// elements packets add to a set.
fn listing(json: &[u8]) -> Result<String, Error> {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                let filled_by_packets = fields
                    .get("flags")
                    .is_some_and(|flags| flags.to_string().contains("\"dynamic\""));
                fields.retain(|name, _| {
                    !matches!(name.as_str(), "handle" | "metainfo" | "packets" | "bytes")
                        && !(filled_by_packets && name == "elem")
                });
                fields.values_mut().for_each(strip);
            }
            Value::Array(values) => values.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value: Value = parse(json)?;
    strip(&mut value);
    Ok(value.to_string())
}

/// The address of a link that has exactly one, in a /30.
fn only_address(json: &[u8]) -> Result<Option<Ipv4Addr>, Error> {
    let interfaces: Vec<Value> = parse(json)?;
    let [interface] = interfaces.as_slice() else {
        return Ok(None);
    };
    Ok(match interface["addr_info"].as_array().map(Vec::as_slice) {
        Some([only]) if only["prefixlen"] == 30 => {
            only["local"].as_str().and_then(|local| local.parse().ok())
        }
        _ => None,
    })
}

fn parse<T: serde::de::DeserializeOwned>(json: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(json).map_err(|_| Error::Engine)
}

fn forwarding(link: &str) -> String {
    format!("/proc/sys/net/ipv4/conf/{link}/forwarding")
}

fn ipv6_off(link: &str) -> String {
    format!("/proc/sys/net/ipv6/conf/{link}/disable_ipv6")
}

fn read_setting(path: &str) -> Result<String, Error> {
    Ok(std::fs::read_to_string(path)?.trim().to_owned())
}

fn write_setting(path: &str, value: &str) -> Result<(), Error> {
    if read_setting(path)? != value {
        std::fs::write(path, value)?;
    }
    Ok(())
}

/// For a setting that may be absent, with its card or with IPv6.
fn write_optional(path: &str, value: &str) -> Result<(), Error> {
    match write_setting(path, value) {
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
