use super::routed::{LINK, TRANSIT, attach, connect_transit, controller, host};
use super::*;
use std::net::TcpListener;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// A home: this fixture's namespace is the machine, `card0` its network
/// card, and `ROUTER` both the home router and everything behind it.
const ROUTER: &str = "cvl-inet-home";
const OTHER_ROUTER: &str = "cvl-inet-other";
const CARD: &str = "card0";
const OTHER_CARD: &str = "card1";
const ON_LINK: &str = "198.51.100.9";
const HOST_PUBLIC: &str = "198.51.100.2";
const DOCKER_USER: &str = "DOCKER-USER";
/// The public resolvers, both behind the router.
pub(super) const RESOLVERS: [&str; 2] = [PUBLIC, "93.184.216.53"];
/// More records than one datagram carries.
const MANY: u8 = 100;
const TAKEOVERS: usize = 5;

/// Answers every TCP connection to any address of its namespace.
pub(super) fn serve() {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, UDP)).unwrap();
    println!("ready");
    for client in listener.incoming() {
        let _ = client.unwrap().write_all(b"cross-host");
    }
}

/// Opens `count` flows to `address`, one per port.
pub(super) fn flows(address: Ipv4Addr, count: u16) {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    for port in 0..count {
        // An ICMP answer to an earlier packet shows up here.
        let _ = socket.send_to(b"flow", (address, 20_000 + port));
    }
}

/// Both resolvers, over UDP and TCP. The first one says nothing about
/// `silent` names and fails for `broken` ones, the second only knows the
/// rest, and neither answers `lost`.
pub(super) fn resolve() {
    let mut threads = Vec::new();
    for (index, address) in RESOLVERS.into_iter().enumerate() {
        let index = u8::try_from(index).unwrap() + 1;
        let udp = std::net::UdpSocket::bind((address, 53)).unwrap();
        let tcp = TcpListener::bind((address, 53)).unwrap();
        threads.push(std::thread::spawn(move || {
            let mut query = [0; 512];
            loop {
                let (count, client) = udp.recv_from(&mut query).unwrap();
                if let Some(reply) = public_answer(index, &query[..count], false) {
                    udp.send_to(&reply, client).unwrap();
                }
            }
        }));
        threads.push(std::thread::spawn(move || {
            for client in tcp.incoming() {
                let mut client = client.unwrap();
                let mut length = [0; 2];
                client.read_exact(&mut length).unwrap();
                let mut query = vec![0; usize::from(u16::from_be_bytes(length))];
                client.read_exact(&mut query).unwrap();
                if let Some(reply) = public_answer(index, &query, true) {
                    let length = u16::try_from(reply.len()).unwrap().to_be_bytes();
                    client
                        .write_all(&[&length, reply.as_slice()].concat())
                        .unwrap();
                }
            }
        }));
    }
    println!("ready");
    for thread in threads {
        thread.join().unwrap();
    }
}

fn public_answer(resolver: u8, query: &[u8], tcp: bool) -> Option<Vec<u8>> {
    let label = &query[13..13 + usize::from(query[12])];
    let end = 12
        + query[12..]
            .windows(5)
            .position(|end| end == [0, 0, 1, 0, 1])?
        + 5;
    let mut reply = query[..end].to_vec();
    reply[2..4].copy_from_slice(&[0x81, 0x80]);
    reply[6..12].fill(0);
    let records = match (label, resolver) {
        (b"lost", _) | (b"silent", 1) => return None,
        (b"broken", 1) => {
            reply[3] = 0x82;
            return Some(reply);
        }
        (b"many", _) => MANY,
        _ => 1,
    };
    reply[7] = records;
    for _ in 0..records {
        reply.extend([0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        reply.extend([203, 0, 113, resolver * 10 + u8::from(tcp)]);
    }
    Some(reply)
}

/// Sends to `address` without a pause until it is stopped.
pub(super) fn flood(address: Ipv4Addr, ports: std::ops::Range<u16>) {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    println!("ready");
    loop {
        for port in ports.clone() {
            // An ICMP answer to an earlier packet shows up here.
            let _ = socket.send_to(b"flood", (address, port));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Server(Child);

impl Server {
    fn start(guest: Option<&Guest>) -> Self {
        Self::start_as(&["--serve"], guest)
    }

    fn start_as(mode: &[&str], guest: Option<&Guest>) -> Self {
        let here = std::env::current_exe().unwrap();
        let mut command = guest.map_or_else(|| Process::new(&here), |guest| guest.command(&here));
        let mut child = command.args(mode).stdout(Stdio::piped()).spawn().unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready.trim(), "ready");
        Self(child)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Which of `addresses` a client reaches, all tried at the same time.
fn reached<'a>(guest: Option<&Guest>, addresses: &[&'a str]) -> Vec<&'a str> {
    let here = std::env::current_exe().unwrap();
    let clients: Vec<_> = addresses
        .iter()
        .map(|address| {
            guest
                .map_or_else(|| Process::new(&here), |guest| guest.command(&here))
                .args(["--try-routed-tcp", address])
                .spawn()
                .unwrap()
        })
        .collect();
    addresses
        .iter()
        .zip(clients)
        .filter_map(|(address, mut client)| client.wait().unwrap().success().then_some(*address))
        .collect()
}

fn run_tool(program: &str, args: &[&str]) -> String {
    let output = Process::new(program).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn iptables(args: &[&str]) -> String {
    run_tool("/usr/sbin/iptables", args)
}

fn setting(name: &str) -> String {
    run_tool("/usr/sbin/sysctl", &["-n", name]).trim().into()
}

fn set(name: &str, value: &str) {
    run_tool("/usr/sbin/sysctl", &["-qw", &format!("{name}={value}")]);
}

/// Packets counted by the rules of one chain whose text contains `needle`.
fn counted(guest: Option<&Guest>, table: &str, chain: &str, needle: &str) -> u64 {
    let family = if chain == "take" { "netdev" } else { "inet" };
    let args = ["list", "chain", family, table, chain];
    let listing = match guest {
        Some(guest) => routed::nft(guest, &args),
        None => super::nft(&args).stdout,
    };
    String::from_utf8(listing)
        .unwrap()
        .lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| {
            line.split("packets ")
                .nth(1)?
                .split(' ')
                .next()?
                .parse::<u64>()
                .ok()
        })
        .sum()
}

fn wait_until(done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(2), "nothing sent");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Counts new connections that arrive for anything but a public address.
fn watch(guest: Option<&Guest>, public: &str) {
    let rules = format!(
        "add table inet seen; add chain inet seen arrivals {{ type filter hook input priority 300; policy accept; }}; add rule inet seen arrivals ip daddr != {{ {public} }} tcp dport {UDP} tcp flags syn counter"
    );
    match guest {
        Some(guest) => drop(routed::nft(guest, &[&rules])),
        None => drop(super::nft(&[&rules])),
    }
}

fn card(name: &str, router: &Guest, network: &str) {
    ip(&[
        "link", "add", name, "type", "veth", "peer", "name", "lan", "netns", router.0,
    ]);
    ip(&["addr", "add", &format!("{network}.2/24"), "dev", name]);
    ip(&["link", "set", name, "up"]);
    for address in [&format!("{network}.1/24"), &format!("{network}.9/24")] {
        ip(&["-n", router.0, "addr", "add", address, "dev", "lan"]);
    }
    for args in [["link", "set", "lan", "up"], ["link", "set", "lo", "up"]] {
        let mut all = vec!["-n", router.0];
        all.extend(args);
        ip(&all);
    }
}

fn default_route(via: &str, card: &str) {
    ip(&["route", "replace", "default", "via", via, "dev", card]);
}

fn open_path(mesh: &Guest, state: &Path, iptables: bool) -> InternetPath {
    InternetPath::new_fixture(
        InternetTools {
            ip: tool("/usr/sbin/ip"),
            nft: tool("/usr/sbin/nft"),
            nsenter: tool("/usr/bin/nsenter"),
            iptables: iptables.then(|| tool("/usr/sbin/iptables")),
        },
        mesh.ns(),
        Uuid::from_u128(7),
        state,
    )
    .unwrap()
}

fn mesh_gate_accepts(mesh: &Guest) -> bool {
    mesh.command(&std::env::current_exe().unwrap())
        .args(["--mesh-route-check", LINK])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn link_index() -> String {
    let link = ip(&["-j", "link", "show", "dev", "cvl-wan-host"]);
    let link: serde_json::Value = serde_json::from_slice(&link.stdout).unwrap();
    link[0]["ifindex"].to_string()
}

/// Public names over the link, for `ask` and not for `beside` in the same
/// project. `close` closes the link at the end.
/// A routing or firewall change on the machine triggers the check by itself,
/// and the check's own work does not trigger it for ever.
fn changes_trigger_the_check(path: &mut InternetPath, resolvers: &[Ipv4Addr], denied: &[Ipv4Addr]) {
    let changes = InternetChanges::listen().unwrap();
    let (checks, stop) = (Mutex::new(Vec::new()), AtomicBool::new(false));
    let mut slowest = Duration::ZERO;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                if changes.wait(Duration::from_millis(100)).unwrap() {
                    let result = path.open(resolvers, denied);
                    checks.lock().unwrap().push((Instant::now(), result.ok()));
                }
            }
        });
        let mut after = |wanted: Internet, change: &dyn Fn()| {
            let start = Instant::now();
            change();
            let end = loop {
                let last = checks.lock().unwrap().last().copied();
                match last {
                    Some((end, Some(result))) if end > start && result == wanted => break end,
                    _ => std::thread::sleep(Duration::from_millis(1)),
                }
                if start.elapsed() > Duration::from_secs(5) {
                    stop.store(true, Ordering::Relaxed);
                    panic!("no check came to {wanted:?}, the last was {last:?}");
                }
            };
            slowest = slowest.max(end - start);
        };
        let vpn_rule = |action: &str, priority: &[&str]| {
            let rule = ["not", "fwmark", "51820", "table", "51820"];
            ip(&[&["-4", "rule", action], &rule[..], priority].concat());
        };
        for _ in 0..5 {
            let vpn = Internet::Closed(InternetBlock::UnsupportedLink);
            after(vpn, &|| {
                ip(&["route", "replace", "default", "dev", "vpn0"]);
            });
            after(Internet::Open, &|| default_route("192.168.7.1", CARD));
            // Where the kernel puts it, and before the link's own rules.
            for priority in [&[][..], &["priority", "100"]] {
                after(vpn, &|| vpn_rule("add", priority));
                after(Internet::Open, &|| vpn_rule("del", priority));
            }
            after(Internet::Closed(InternetBlock::Firewall), &|| {
                super::nft(&[
                    "add table inet strict; add chain inet strict forward { type filter hook forward priority 0; policy drop; }",
                ]);
            });
            after(Internet::Open, &|| {
                super::nft(&["delete", "table", "inet", "strict"]);
            });
        }
        std::thread::sleep(Duration::from_millis(500));
        let settled = checks.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(500));
        let quiet = checks.lock().unwrap().len() == settled;
        stop.store(true, Ordering::Relaxed);
        assert!(quiet, "the check triggers itself");
    });
    println!(
        "native packet proof: 40 routing and firewall changes were each checked by themselves, the slowest within {} ms",
        slowest.as_millis()
    );
    assert!(slowest < Duration::from_secs(1), "{slowest:?}");
}

fn public_names(
    resolver: &DnsServer,
    router: &Guest,
    ask: &Guest,
    beside: &Guest,
    close: impl FnOnce(),
) {
    let _resolvers = Server::start_as(&["--resolvers"], Some(router));
    routed::nft(
        router,
        &[
            "add chain inet seen queries { type filter hook input priority 300; policy accept; }; add rule inet seen queries udp dport 53 counter; add rule inet seen queries tcp dport 53 tcp flags syn counter",
        ],
    );
    let queries = || counted(Some(router), "seen", "queries", "counter");
    let query = |guest: &Guest, mode: &str, name: &str| {
        routed::routed_client(guest, &[mode, "10.128.0.1", name], || {
            resolver.poll_project(|_, _, _| None).unwrap();
        })
    };
    let (udp, tcp) = ("--dns", "--routed-tcp-answer");
    assert_eq!(query(ask, udp, "www.example"), "203.0.113.10");
    assert_eq!(query(ask, tcp, "www.example"), "203.0.113.11");
    for name in ["broken.example", "silent.example"] {
        assert_eq!(query(ask, udp, name), "203.0.113.20", "{name}");
        assert_eq!(query(ask, tcp, name), "203.0.113.21", "{name}");
    }
    assert_eq!(query(ask, udp, "lost.example"), "rcode 2");
    // Cut over UDP, whole over TCP.
    assert_eq!(query(ask, udp, "many.example"), "rcode 0");
    assert_eq!(
        query(ask, tcp, "many.example"),
        vec!["203.0.113.11"; MANY.into()].join(" ")
    );
    // The first resolver got every question, the second one those of
    // `broken`, `silent` and `lost`.
    let asked = queries();
    assert_eq!(asked, 9 + 5, "queries at the resolvers");
    for mode in [udp, tcp] {
        for name in [
            "printer",
            "nas.local",
            "nas.home.arpa",
            "4.3.20.172.in-addr.arpa",
        ] {
            assert_eq!(query(ask, mode, name), "rcode 3", "{name}");
        }
        assert_eq!(query(ask, mode, "missing.cvl"), "rcode 2");
        assert_eq!(query(beside, mode, "www.example"), "rcode 5");
    }
    close();
    for mode in [udp, tcp] {
        assert_eq!(query(ask, mode, "www.example"), "rcode 2");
    }
    assert_eq!(queries(), asked, "a query left that had to stay");
    println!(
        "native packet proof: public names go to the configured resolvers over the link, only for the workload that asked, and fail when the link is closed"
    );
}

pub(super) fn run() {
    // The machine: a card at home, a second card, a tailnet-style tunnel, a
    // published container. Docker has turned forwarding on.
    ip(&["link", "set", "lo", "up"]);
    let router = Guest::new(ROUTER);
    let other_router = Guest::new(OTHER_ROUTER);
    card(CARD, &router, "192.168.7");
    card(OTHER_CARD, &other_router, "192.168.8");
    for (router, address) in [
        (&router, PUBLIC),
        (&router, RESOLVERS[1]),
        (&router, CONTROL),
        (&router, "169.254.169.254"),
        (&router, "100.100.100.100"),
        (&other_router, PUBLIC),
        (&other_router, RESOLVERS[1]),
    ] {
        let address = format!("{address}/32");
        ip(&["-n", router.0, "addr", "add", &address, "dev", "lo"]);
    }
    // A public prefix on the local network, for the machine and a neighbour.
    ip(&["addr", "add", &format!("{HOST_PUBLIC}/24"), "dev", CARD]);
    let neighbour = format!("{ON_LINK}/24");
    ip(&["-n", router.0, "addr", "add", &neighbour, "dev", "lan"]);
    // A card that is off has an address, and no broadcast address.
    ip(&["link", "add", "spare", "type", "dummy"]);
    ip(&["addr", "add", "203.0.113.2/24", "dev", "spare"]);
    default_route("192.168.7.1", CARD);
    ip(&["tuntap", "add", "dev", "vpn0", "mode", "tun"]);
    ip(&["addr", "add", "100.64.0.2/32", "dev", "vpn0"]);
    ip(&["link", "set", "vpn0", "up"]);
    let container = Guest::new("cvl-inet-container");
    ip(&["link", "add", "docker0", "type", "bridge"]);
    ip(&["addr", "add", "172.17.0.1/16", "dev", "docker0"]);
    ip(&["link", "set", "docker0", "up"]);
    ip(&[
        "link",
        "add",
        "ctr0",
        "type",
        "veth",
        "peer",
        "name",
        "eth0",
        "netns",
        container.0,
    ]);
    ip(&["link", "set", "ctr0", "master", "docker0", "up"]);
    ip(&[
        "-n",
        container.0,
        "addr",
        "add",
        "172.17.0.2/16",
        "dev",
        "eth0",
    ]);
    ip(&["-n", container.0, "link", "set", "eth0", "up"]);
    ip(&[
        "-n",
        container.0,
        "route",
        "add",
        "default",
        "via",
        "172.17.0.1",
    ]);

    // The mesh namespace with two projects, beside another node.
    let mesh = host("cvl-inet-mesh");
    let node = host("cvl-inet-node");
    for guest in [&mesh, &node] {
        ip(&["-n", guest.0, "link", "set", "lo", "up"]);
    }
    ip(&["link", "add", TRANSIT, "type", "bridge"]);
    ip(&["link", "set", TRANSIT, "up"]);
    connect_transit(&mesh, "a", "198.18.1.1/29");
    connect_transit(&node, "b", "198.18.1.2/29");
    let (_journal, mut lab) = controller(&mesh, Some("cvl-wan"));
    let slice = |third: u8| Subnet {
        base: Ipv4Addr::new(10, 128, third, 0),
        prefix: 26,
    };
    let (asking, plain) = (network(60), network(61));
    for (project, slice) in [(asking, slice(0)), (plain, slice(16))] {
        assert_eq!(
            lab.run(Command::EnsureRouted(project, slice)),
            Outcome::Ensured(slice)
        );
    }
    let ask = Guest::new("cvl-inet-ask");
    let beside = Guest::new("cvl-inet-beside");
    let elsewhere = Guest::new("cvl-inet-plain");
    let ask_address = Ipv4Addr::new(10, 128, 0, 2);
    let beside_handle = attach(
        &mut lab,
        asking,
        &beside,
        302,
        Ipv4Addr::new(10, 128, 0, 3),
        Egress::None,
    );
    let plain_handle = attach(
        &mut lab,
        plain,
        &elsewhere,
        303,
        Ipv4Addr::new(10, 128, 16, 2),
        Egress::None,
    );
    let mut refuse = |link: &str| {
        let mut refused = attachment(asking, 301, "routed", Egress::Outbound);
        refused.replica = "routed-301".to_owned().try_into().unwrap();
        let clock = lab.driver.clock().unwrap();
        refused.deadline = Some(Deadline {
            millis: n(clock.millis.get() + 60_000),
            ..clock
        });
        lab.id += 1;
        assert_eq!(
            lab.driver
                .execute(
                    n(lab.id),
                    Command::AttachRouted(refused, ask_address),
                    Some(&ask.ns()),
                    &lab.floors
                )
                .unwrap(),
            Outcome::Refused(Refusal::InvalidTarget),
            "attached a workload that asked beside {link}"
        );
    };
    refuse("no link");
    let project_rules =
        || String::from_utf8(routed::nft(&mesh, &["-s", "list", "ruleset"])).unwrap();
    // Every table but the link's own.
    let project_tables = || {
        project_rules()
            .split("\ntable ")
            .filter(|table| !table.contains("cvl_internet"))
            .map(|table| table.trim().to_owned())
            .collect::<Vec<_>>()
    };
    let before = project_tables();
    assert!(
        before.iter().all(|table| !table.contains("cvl-wan")),
        "a project that did not ask names the link"
    );

    // Preparing the link changes nothing for the machine: its table of
    // connections stays empty although it makes one. In the mesh the rules of
    // every project read connection state, and those of the link do not.
    let state = tempfile::tempdir().unwrap();
    let resolvers = RESOLVERS.map(|address| address.parse().unwrap());
    let denied = [CONTROL.parse().unwrap()];
    let tracked = || {
        std::fs::read_to_string("/proc/sys/net/netfilter/nf_conntrack_count")
            .map_or(0, |count| count.trim().parse::<u32>().unwrap())
    };
    let forwards = || setting(&format!("net.ipv4.conf.{CARD}.forwarding"));
    let forwarded = setting("net.ipv4.ip_forward");
    set("net.ipv4.ip_forward", "0");
    let mut path = open_path(&mesh, state.path(), false);
    let connect = || {
        let _router = Server::start(Some(&router));
        assert_eq!(reached(None, &["192.168.7.1"]), ["192.168.7.1"]);
        tracked()
    };
    assert_eq!(connect(), 0, "something else tracks connections");
    assert_eq!(path.prepare(&resolvers, &denied).unwrap(), Internet::Ready);
    assert_eq!(connect(), 0, "a prepared link tracks connections");
    assert_eq!(forwards(), "0");
    let mesh_side = || {
        let list = ["-s", "list", "table", "inet", "cvl_internet"];
        String::from_utf8(routed::nft(&mesh, &list)).unwrap()
    };
    assert!(!mesh_side().contains(" ct "), "{}", mesh_side());
    refuse("a prepared link");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(forwards(), "1");
    assert_ne!(connect(), 0, "the test sees no tracking");
    // Nobody asks any more.
    assert_eq!(path.prepare(&resolvers, &denied).unwrap(), Internet::Ready);
    assert_eq!(forwards(), "0");
    let host_rules = || String::from_utf8(super::nft(&["-s", "list", "ruleset"]).stdout).unwrap();
    for rules in [host_rules(), mesh_side()] {
        for stateful in [" ct ", " nat ", "masquerade"] {
            assert!(!rules.contains(stateful), "{stateful} in {rules}");
        }
    }
    path.remove().unwrap();
    set("net.ipv4.ip_forward", &forwarded);
    println!(
        "native packet proof: a prepared link tracks no connections, forwards nothing and is no way out for a workload"
    );

    // The link opens on a machine where Docker drops forwarded traffic.
    iptables(&["-N", DOCKER_USER]);
    iptables(&["-A", DOCKER_USER, "-j", "RETURN"]);
    iptables(&["-A", "FORWARD", "-j", DOCKER_USER]);
    iptables(&["-A", "FORWARD", "-i", "docker0", "-j", "ACCEPT"]);
    iptables(&["-A", "FORWARD", "-o", "docker0", "-j", "ACCEPT"]);
    iptables(&["-P", "FORWARD", "DROP"]);
    let publish = [
        "-t",
        "nat",
        "-A",
        "PREROUTING",
        "-p",
        "tcp",
        "--dport",
        "17423",
        "-d",
        HOST_PUBLIC,
        "-j",
        "DNAT",
        "--to-destination",
        "172.17.0.2:17423",
    ];
    iptables(&publish);
    let mut path = open_path(&mesh, state.path(), false);
    ip(&["link", "add", "cvl-wan-host", "type", "dummy"]);
    assert!(matches!(path.open(&resolvers, &denied), Err(Error::Engine)));
    // The link of someone else is still there.
    ip(&["link", "del", "cvl-wan-host"]);
    assert_eq!(
        path.open(&resolvers, &denied).unwrap(),
        Internet::Closed(InternetBlock::Firewall)
    );
    let mut path = open_path(&mesh, state.path(), true);
    let exceptions = || iptables(&["-S"]).matches("canaveral-internet").count();
    assert_eq!(path.prepare(&resolvers, &denied).unwrap(), Internet::Ready);
    assert_eq!(exceptions(), 0, "a prepared link changed Docker's rules");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(exceptions(), 2);
    assert_eq!(
        project_tables(),
        before,
        "opening the link changed a project's rules"
    );
    assert!(mesh_gate_accepts(&mesh));
    println!(
        "native packet proof: the link opens beside Docker's drop policy, passes the mesh gate and leaves every project's rules alone"
    );

    let ask_handle = attach(&mut lab, asking, &ask, 301, ask_address, Egress::Outbound);
    let _servers = [
        Server::start(None),
        Server::start(Some(&router)),
        Server::start(Some(&other_router)),
        Server::start(Some(&container)),
        Server::start(Some(&mesh)),
        Server::start(Some(&node)),
        Server::start(Some(&beside)),
        Server::start(Some(&elsewhere)),
    ];
    // Every target answers someone, so silence towards a workload is the
    // work of the rules.
    let behind_card = [
        "192.168.7.1",
        "192.168.7.9",
        CONTROL,
        "169.254.169.254",
        "100.100.100.100",
        ON_LINK,
    ];
    for address in ["169.254.169.254", "100.100.100.100"] {
        ip(&["route", "add", address, "via", "192.168.7.1", "dev", CARD]);
    }
    let on_machine = [
        "192.168.7.2",
        "192.168.8.2",
        "172.17.0.1",
        "172.17.0.2",
        "169.254.242.1",
        "100.64.0.2",
    ];
    assert_eq!(reached(None, &behind_card), behind_card);
    assert_eq!(reached(None, &on_machine[..4]), on_machine[..4]);
    assert_eq!(reached(Some(&router), &[HOST_PUBLIC]), [HOST_PUBLIC]);
    let in_mesh = ["198.18.1.1", "198.18.1.2"];
    assert_eq!(reached(Some(&node), &in_mesh), in_mesh);
    let projects = ["10.128.16.2"];
    assert_eq!(reached(Some(&elsewhere), &projects), projects);

    let denied_targets: Vec<&str> = behind_card
        .into_iter()
        .chain(on_machine)
        .chain([HOST_PUBLIC])
        .chain(in_mesh)
        .chain(projects)
        .chain(["169.254.242.2", "10.128.0.1"])
        .collect();
    watch(Some(&router), PUBLIC);
    watch(Some(&container), PUBLIC);
    watch(None, "192.0.2.254");
    let arrivals = || {
        counted(Some(&router), "seen", "arrivals", "counter")
            + counted(Some(&container), "seen", "arrivals", "counter")
            + counted(None, "seen", "arrivals", "counter")
    };
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    assert_eq!(reached(Some(&beside), &[PUBLIC]), [""; 0]);
    assert_eq!(reached(Some(&elsewhere), &[PUBLIC]), [""; 0]);
    for guest in [&ask, &beside, &elsewhere] {
        // A hostile workload routes everything to its gateway.
        if guest.0 != ask.0 {
            let gateway = if guest.0 == beside.0 {
                "10.128.0.1"
            } else {
                "10.128.16.1"
            };
            ip(&["-n", guest.0, "route", "add", "default", "via", gateway]);
            assert_eq!(reached(Some(guest), &[PUBLIC]), [""; 0], "{}", guest.0);
        }
        let own = if guest.0 == elsewhere.0 {
            "10.128.16.2"
        } else {
            ""
        };
        let targets: Vec<_> = denied_targets
            .iter()
            .copied()
            .filter(|target| *target != own)
            .collect();
        assert_eq!(reached(Some(guest), &targets), [""; 0], "{}", guest.0);
        assert_eq!(arrivals(), 0, "a refused packet of {} arrived", guest.0);
    }
    assert_eq!(reached(Some(&ask), &["10.128.0.3"]), ["10.128.0.3"]);
    // The mesh side refuses node and control addresses before the host's.
    let dropped = counted(None, "cvl_internet", "arrive", "drop");
    assert_eq!(reached(Some(&ask), &[CONTROL]), [""; 0]);
    assert_eq!(
        counted(None, "cvl_internet", "arrive", "drop"),
        dropped,
        "a control address crossed the link"
    );
    // Another node sends a packet of its own project part over the mesh. The
    // fence around the project pool refuses it before the link's own rules.
    let remote = "10.128.32.2";
    ip(&[
        "-n",
        node.0,
        "addr",
        "add",
        &format!("{remote}/32"),
        "dev",
        "lo",
    ]);
    ip(&[
        "-n",
        node.0,
        "route",
        "add",
        PUBLIC,
        "via",
        "198.18.1.1",
        "src",
        remote,
    ]);
    let back = ["10.128.32.0/26", "via", "198.18.1.2"];
    let mut args = vec!["-n", mesh.0, "route", "add"];
    args.extend(back);
    ip(&args);
    assert_eq!(reached(Some(&node), &[PUBLIC]), [""; 0]);
    assert_eq!(
        counted(None, "cvl_internet", "arrive", "drop"),
        dropped,
        "a packet of another node crossed the link"
    );
    args[3] = "del";
    ip(&args);
    println!(
        "native packet proof: only the workload that asked reaches the internet, and none reaches the machine, its networks, the mesh, metadata, control or another project"
    );

    // Many distributions drop an answer that has no route back.
    let strict = mesh
        .command(Path::new("/usr/sbin/sysctl"))
        .args(["-qw", "net.ipv4.conf.cvl-wan.rp_filter=1"])
        .status()
        .unwrap();
    assert!(strict.success());
    // So does the machine itself. The loose way is what most have, and stays
    // on for the rest of this test.
    for way_back in ["1", "2"] {
        set("net.ipv4.conf.all.rp_filter", way_back);
        assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
        assert_eq!(
            reached(Some(&ask), &[PUBLIC]),
            [PUBLIC],
            "an answer, with the way back checked: {way_back}"
        );
    }
    public_names(&lab.driver.dns_server(), &router, &ask, &beside, || {
        path.close().unwrap();
    });
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    // The mesh namespace itself sends nothing else over the link.
    let direct = [
        "-n",
        mesh.0,
        "route",
        "add",
        PUBLIC,
        "via",
        "169.254.242.1",
        "dev",
        "cvl-wan",
    ];
    ip(&direct);
    let own = || counted(Some(&mesh), "cvl_internet", "own_output", "drop");
    let dropped = own();
    assert_eq!(reached(Some(&mesh), &[PUBLIC]), [""; 0]);
    assert!(own() > dropped);
    ip(&["-n", mesh.0, "route", "del", PUBLIC]);

    // One workload cannot fill the connection table the machine shares.
    let over = || counted(Some(&mesh), "cvl_internet", "forward", "ct count over");
    let refused = over();
    let flows = ask
        .command(&std::env::current_exe().unwrap())
        .args(["--flows", PUBLIC, "1500"])
        .status()
        .unwrap();
    assert!(flows.success());
    let refused = over() - refused;
    assert!((476..=540).contains(&refused), "{refused} flows refused");
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "over its limit");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(
        reached(Some(&ask), &[PUBLIC]),
        [""; 0],
        "a check forgot the open connections"
    );
    let flushed = mesh
        .command(Path::new("/usr/sbin/conntrack"))
        .arg("-F")
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(flushed.success());
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);

    // A too large packet: the machine itself reports the smaller path MTU.
    ip(&["link", "set", "dev", CARD, "mtu", "1400"]);
    let ping = ask
        .command(Path::new("/usr/bin/ping"))
        .args(["-n", "-c", "1", "-W", "1", "-M", "do", "-s", "1420", PUBLIC])
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&ping.stdout).to_lowercase();
    assert!(report.contains("mtu = 1400"), "{report}");
    ip(&["link", "set", "dev", CARD, "mtu", "1500"]);

    // The host's side alone: without the mesh side's table, and from the
    // mesh namespace's own address.
    routed::nft(&mesh, &["delete", "table", "inet", "cvl_internet"]);
    let host_layer: Vec<&str> = behind_card
        .into_iter()
        .chain(on_machine)
        .chain([HOST_PUBLIC])
        .filter(|address| !address.starts_with("169.254.242."))
        .collect();
    let gate = ["via", "169.254.242.1", "dev", "cvl-wan"];
    for address in host_layer.iter().copied().chain([PUBLIC]) {
        let mut route = vec!["-n", mesh.0, "route", "add", address];
        route.extend(gate);
        ip(&route);
    }
    let dropped = counted(None, "cvl_internet", "arrive", "drop");
    assert_eq!(reached(Some(&mesh), &[PUBLIC]), [PUBLIC]);
    assert_eq!(reached(Some(&mesh), &host_layer), [""; 0]);
    assert_eq!(reached(Some(&mesh), &["169.254.242.1"]), [""; 0]);
    assert_eq!(arrivals(), 0, "a packet passed the host's side");
    assert!(
        counted(None, "cvl_internet", "arrive", "drop") >= dropped + 11
            && counted(None, "cvl_internet", "forward", "drop") > 0
    );
    for address in host_layer.iter().copied().chain([PUBLIC]) {
        ip(&["-n", mesh.0, "route", "del", address]);
    }
    // IPv6 is off on both ends, and refused if someone turns it on.
    set("net.ipv6.conf.cvl-wan-host.disable_ipv6", "0");
    ip(&[
        "-6",
        "addr",
        "add",
        "fd00:7::1/64",
        "dev",
        "cvl-wan-host",
        "nodad",
    ]);
    let on = mesh
        .command(Path::new("/usr/sbin/sysctl"))
        .args(["-qw", "net.ipv6.conf.cvl-wan.disable_ipv6=0"])
        .status()
        .unwrap();
    assert!(on.success());
    ip(&[
        "-n",
        mesh.0,
        "-6",
        "addr",
        "add",
        "fd00:7::2/64",
        "dev",
        "cvl-wan",
        "nodad",
    ]);
    let dropped = counted(None, "cvl_internet", "take", "drop");
    assert!(!mesh.ping("fd00:7::1"));
    assert!(counted(None, "cvl_internet", "take", "drop") > dropped);
    // The next reconcile restores the missing table and keeps the link.
    let index = link_index();
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    routed::nft(&mesh, &["list", "table", "inet", "cvl_internet"]);
    let mut path = open_path(&mesh, state.path(), true);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(link_index(), index, "a restart built the link again");
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    println!(
        "native packet proof: the host's side alone refuses every target, and a restart keeps the link"
    );

    // An incomplete link is built again.
    ip(&["-n", mesh.0, "addr", "flush", "dev", "cvl-wan"]);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_ne!(link_index(), index);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);

    // A link of the version before, which refused with a routing rule.
    let index = link_index();
    ip(&[
        "-4",
        "rule",
        "add",
        "priority",
        "1001",
        "iif",
        "cvl-wan-host",
        "unreachable",
    ]);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_ne!(link_index(), index, "an old link was kept");
    let rules = String::from_utf8(ip(&["rule", "show"]).stdout).unwrap();
    assert!(!rules.contains("cvl-wan-host"), "{rules}");
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);

    // Someone else's link in place of ours, while our rules are still there.
    ip(&["link", "del", "cvl-wan-host"]);
    ip(&["link", "add", "cvl-wan-host", "type", "dummy"]);
    assert!(matches!(
        path.open(&resolvers, &denied),
        Err(Error::InternetNotClosed)
    ));
    ip(&["link", "del", "cvl-wan-host"]);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);

    // The machine's own rules send a public address to a private one behind
    // the router. The router would deliver it.
    let redirect = "198.51.101.1";
    let public_prefix = format!("{PUBLIC}/32");
    iptables(&[
        "-t",
        "nat",
        "-A",
        "PREROUTING",
        "-d",
        redirect,
        "-j",
        "DNAT",
        "--to-destination",
        "100.100.100.100",
    ]);
    assert_eq!(reached(Some(&ask), &[redirect]), [""; 0]);
    assert_eq!(arrivals(), 0, "a rewritten destination passed");
    iptables(&["-t", "nat", "-F"]);
    // A port the machine publishes for something on the internet is still a
    // port of the machine.
    iptables(&[
        "-t",
        "nat",
        "-A",
        "PREROUTING",
        "-d",
        HOST_PUBLIC,
        "-j",
        "DNAT",
        "--to-destination",
        PUBLIC,
    ]);
    assert_eq!(reached(Some(&ask), &[HOST_PUBLIC]), [""; 0]);
    iptables(&["-t", "nat", "-F"]);

    // An IPsec VPN takes everything the card sends, without an interface.
    routed::nft(
        &router,
        &["add rule inet seen arrivals ip protocol esp counter"],
    );
    let selector = ["src", "192.168.7.2", "dst", "192.168.7.1", "proto", "esp"];
    let mut state_args = vec!["xfrm", "state", "add"];
    state_args.extend(selector);
    let null = ["enc", "ecb(cipher_null)", "", "auth", "digest_null", ""];
    state_args.extend(["spi", "0x100", "mode", "tunnel"]);
    state_args.extend(null);
    ip(&state_args);
    let mut policy = vec!["xfrm", "policy", "add", "dir", "out"];
    policy.extend(["src", "192.168.7.2/32", "dst", &public_prefix, "tmpl"]);
    policy.extend(selector);
    policy.extend(["mode", "tunnel"]);
    ip(&policy);
    reached(None, &[PUBLIC]);
    let esp = || counted(Some(&router), "seen", "arrivals", "esp");
    let own = esp();
    assert!(own > 0, "the VPN does not carry the machine's own traffic");
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0]);
    assert_eq!(esp(), own, "through an IPsec VPN");
    ip(&["xfrm", "policy", "flush"]);
    ip(&["xfrm", "state", "flush"]);

    // A machine that did not forward: only the card does now, and nothing
    // but the link uses it.
    path.close().unwrap();
    assert!(!iptables(&["-S"]).contains("canaveral-internet"));
    set("net.ipv4.ip_forward", "0");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(setting("net.ipv4.ip_forward"), "0");
    assert_eq!(setting(&format!("net.ipv4.conf.{CARD}.forwarding")), "1");
    assert_eq!(
        setting(&format!("net.ipv4.conf.{OTHER_CARD}.forwarding")),
        "0"
    );
    let to_container = ["route", "add", "172.17.0.0/16", "via", "192.168.7.2"];
    let mut args = vec!["-n", router.0];
    args.extend(to_container);
    ip(&args);
    // The answer could not return, so count what arrives.
    let earlier = arrivals();
    assert_eq!(reached(Some(&router), &["172.17.0.2"]), [""; 0]);
    assert_eq!(arrivals(), earlier, "the card forwards for others");
    // A machine that routes IPv6 keeps doing so.
    set("net.ipv6.conf.all.forwarding", "1");
    for (guest, link, address) in [
        (None, CARD, "fd00:7:1::2/64"),
        (Some(&router), "lan", "fd00:7:1::1/64"),
        (None, "docker0", "fd00:17::1/64"),
        (Some(&container), "eth0", "fd00:17::2/64"),
    ] {
        let name = format!("net.ipv6.conf.{link}.disable_ipv6");
        let mut args = Vec::new();
        match guest {
            None => set(&name, "0"),
            Some(guest) => {
                let on = guest
                    .command(Path::new("/usr/sbin/sysctl"))
                    .args(["-qw", &format!("{name}=0")])
                    .status()
                    .unwrap();
                assert!(on.success());
                args.extend(["-n", guest.0]);
            }
        }
        args.extend(["-6", "addr", "add", address, "dev", link, "nodad"]);
        ip(&args);
    }
    for (guest, network, via) in [
        (&router, "fd00:17::/64", "fd00:7:1::2"),
        (&container, "fd00:7:1::/64", "fd00:17::1"),
    ] {
        ip(&["-n", guest.0, "-6", "route", "add", network, "via", via]);
    }
    assert!(router.ping("fd00:17::2"), "IPv6 forwarding stopped");
    set("net.ipv6.conf.all.forwarding", "0");
    // A closed link leaves nothing in the way of whoever turns forwarding on
    // next, such as Docker.
    path.close().unwrap();
    set("net.ipv4.ip_forward", "1");
    assert_eq!(reached(Some(&router), &["172.17.0.2"]), ["172.17.0.2"]);
    set("net.ipv4.ip_forward", "0");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    let earlier = arrivals();
    assert_eq!(reached(Some(&router), &["172.17.0.2"]), [""; 0]);
    assert_eq!(arrivals(), earlier, "the guard did not return");

    // The default route moves. The kernel stops the traffic by itself, and
    // only a new decision lets it flow again. The machine announces its IPv6
    // groups on the VPN by itself, so of its own packets only IPv4 counts.
    super::nft(&[
        "add table inet left; add chain inet left out { type filter hook postrouting priority 300; policy accept; }; add rule inet left out oifname vpn0 meta nfproto ipv4 counter; add rule inet left out iifname cvl-wan-host oifname vpn0 counter; add chain inet left sent { type filter hook postrouting priority 301; policy accept; }; add rule inet left sent iifname cvl-wan-host oifname card1 counter",
    ]);
    default_route("192.168.8.1", OTHER_CARD);
    assert_eq!(reached(None, &[PUBLIC]), [PUBLIC]);
    assert_eq!(
        reached(Some(&ask), &[PUBLIC]),
        [""; 0],
        "traffic before a decision"
    );
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    assert_eq!(setting(&format!("net.ipv4.conf.{CARD}.forwarding")), "0");
    assert_eq!(
        setting(&format!("net.ipv4.conf.{OTHER_CARD}.forwarding")),
        "1"
    );
    let rules = iptables(&["-S", DOCKER_USER]);
    assert!(
        rules.contains(OTHER_CARD) && !rules.contains(CARD),
        "{rules}"
    );
    // Another gateway on the same card also needs a decision.
    default_route("192.168.8.9", OTHER_CARD);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "another gateway");
    // A VPN takes over again and again, as the default route and as the two
    // halves, while the workload never stops sending. The first time beside
    // Docker's drop policy, then without it, because it would hide a leak.
    let flood = Server::start_as(&["--flood", PUBLIC], Some(&ask));
    let sent = || counted(None, "left", "sent", OTHER_CARD);
    let takeovers = [&["default"][..], &["0.0.0.0/1", "128.0.0.0/1"]];
    let rounds = std::iter::repeat_n(takeovers, TAKEOVERS).flatten();
    for (round, routes) in rounds.enumerate() {
        if round == takeovers.len() {
            iptables(&["-P", "FORWARD", "ACCEPT"]);
        }
        default_route("192.168.8.1", OTHER_CARD);
        let before = sent();
        assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
        wait_until(|| sent() > before);
        for route in routes {
            ip(&["route", "replace", route, "dev", "vpn0"]);
        }
        if round < takeovers.len() {
            assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "through a VPN");
        }
        assert_eq!(
            path.open(&resolvers, &denied).unwrap(),
            Internet::Closed(InternetBlock::UnsupportedLink)
        );
        if round < takeovers.len() {
            assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "through a VPN");
        }
        assert_eq!(counted(None, "left", "out", "vpn0"), 0);
        assert!(!iptables(&["-S"]).contains("canaveral-internet"));
        for route in routes {
            ip(&["route", "del", route, "dev", "vpn0"]);
        }
    }
    drop(flood);
    iptables(&["-P", "FORWARD", "DROP"]);
    default_route("192.168.7.1", CARD);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    // Another card whose router has the same address, without Docker's policy.
    let twin = |action| {
        ip(&[
            "-n",
            other_router.0,
            "addr",
            action,
            "192.168.7.1/32",
            "dev",
            "lan",
        ]);
    };
    twin("add");
    iptables(&["-P", "FORWARD", "ACCEPT"]);
    super::nft(&[&format!(
        "add rule inet left out iifname cvl-wan-host oifname {OTHER_CARD} counter"
    )]);
    ip(&[
        "route",
        "replace",
        "default",
        "via",
        "192.168.7.1",
        "dev",
        OTHER_CARD,
        "onlink",
    ]);
    assert_eq!(reached(None, &[PUBLIC]), [PUBLIC]);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0]);
    assert_eq!(counted(None, "left", "out", OTHER_CARD), 0, "another card");
    default_route("192.168.7.1", CARD);
    iptables(&["-P", "FORWARD", "DROP"]);
    twin("del");
    println!(
        "native packet proof: a changed default route, gateway or VPN stops the traffic until the way out is decided again, and a VPN never is"
    );

    // The mesh gate still refuses every other way out.
    for (add, delete) in [
        (
            vec![
                "route",
                "add",
                "default",
                "via",
                "169.254.242.1",
                "dev",
                "cvl-wan",
                "proto",
                "99",
            ],
            vec!["route", "del", "default"],
        ),
        (
            vec!["rule", "add", "from", "198.18.0.0/15", "table", "4266"],
            vec!["rule", "del", "from", "198.18.0.0/15", "table", "4266"],
        ),
    ] {
        let within = |args: &[&str]| {
            let mut all = vec!["-n", mesh.0];
            all.extend(args);
            ip(&all);
        };
        within(&add);
        assert!(!mesh_gate_accepts(&mesh), "{add:?}");
        within(&delete);
        assert!(mesh_gate_accepts(&mesh));
    }

    // Another firewall that drops, and the machine's own reload.
    super::nft(&[
        "add table inet strict; add chain inet strict forward { type filter hook forward priority 0; policy drop; }",
    ]);
    assert_eq!(
        path.open(&resolvers, &denied).unwrap(),
        Internet::Closed(InternetBlock::Firewall)
    );
    super::nft(&["flush", "ruleset"]);
    watch(None, "192.0.2.254");
    let earlier = arrivals();
    assert_eq!(
        reached(
            Some(&ask),
            &["192.168.7.9", "192.168.7.2", "172.17.0.2", CONTROL]
        ),
        [""; 0],
        "after the machine's rules are gone"
    );
    assert_eq!(arrivals(), earlier, "after the machine's rules are gone");
    iptables(&["-P", "FORWARD", "ACCEPT"]);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    // Only the machine's rules go while the link is open, and it still takes
    // packets: the other side alone refuses the machine, its networks and
    // control. Others reach the machine at its public address.
    super::nft(&["delete", "table", "inet", "cvl_internet"]);
    assert_eq!(reached(Some(&router), &[HOST_PUBLIC]), [HOST_PUBLIC]);
    let earlier = arrivals();
    let refused = counted(Some(&mesh), "cvl_internet", "forward", "@denied");
    let internal = [
        HOST_PUBLIC,
        "192.168.7.9",
        "192.168.7.2",
        "172.17.0.2",
        CONTROL,
    ];
    assert_eq!(
        reached(Some(&ask), &internal),
        [""; 0],
        "without the machine's rules"
    );
    assert_eq!(arrivals(), earlier, "without the machine's rules");
    assert!(counted(Some(&mesh), "cvl_internet", "forward", "@denied") >= refused + 5);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    // Then all rules go.
    super::nft(&["flush", "ruleset"]);
    assert_eq!(reached(Some(&router), &[HOST_PUBLIC]), [HOST_PUBLIC]);
    assert_eq!(
        reached(Some(&ask), &[HOST_PUBLIC]),
        [""; 0],
        "the machine itself, after a flush"
    );
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    // Someone flushes everything while a VPN takes over and the workload
    // never stops sending: before the link noticed the VPN, and afterwards
    // after the link's inner end learned to address the machine.
    let flood = Server::start_as(&["--flood", PUBLIC], Some(&ask));
    let left = |link| counted(None, "left", "out", link);
    for noticed in [false, true] {
        ip(&["route", "replace", "default", "dev", "vpn0"]);
        if noticed {
            assert_eq!(
                path.open(&resolvers, &denied).unwrap(),
                Internet::Closed(InternetBlock::UnsupportedLink)
            );
            ip(&["-n", mesh.0, "link", "set", "cvl-wan", "arp", "on"]);
        }
        super::nft(&[
            "flush ruleset; add table inet left; add chain inet left out { type filter hook postrouting priority 300; policy accept; }; add rule inet left out iifname cvl-wan-host oifname vpn0 counter; add rule inet left out iifname cvl-wan-host oifname card0 counter",
        ]);
        // The one packet the machine was handling at that moment can get out,
        // unless the link was closed already.
        std::thread::sleep(Duration::from_millis(20));
        let handled = left("vpn0");
        assert!(
            handled <= u64::from(!noticed),
            "{handled} packets after a flush"
        );
        assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "through a VPN");
        default_route("192.168.7.1", CARD);
        assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "without rules");
        assert_eq!((left("vpn0"), left(CARD)), (handled, 0), "after a flush");
        assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
        wait_until(|| left(CARD) > 0);
        assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    }
    drop(flood);
    // A VPN that adds two routing rules without a priority and relies on
    // their order, as wg-quick does: the machine still reaches its own
    // network directly, and the workload never goes through the VPN.
    let flood = Server::start_as(&["--flood", PUBLIC], Some(&ask));
    let vpn = [
        &["not", "fwmark", "51820", "table", "51820"][..],
        &["table", "main", "suppress_prefixlength", "0"],
    ];
    ip(&["route", "add", "default", "dev", "vpn0", "table", "51820"]);
    for rule in vpn {
        ip(&[&["-4", "rule", "add"], rule].concat());
    }
    let route = |to| String::from_utf8(ip(&["route", "get", to]).stdout).unwrap();
    assert!(
        route("192.168.7.9").contains(CARD),
        "{}",
        route("192.168.7.9")
    );
    assert!(route(PUBLIC).contains("vpn0"), "{}", route(PUBLIC));
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "through a VPN");
    assert_eq!(
        path.open(&resolvers, &denied).unwrap(),
        Internet::Closed(InternetBlock::UnsupportedLink)
    );
    super::nft(&["delete", "table", "inet", "cvl_internet"]);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0], "through a VPN");
    assert_eq!(left("vpn0"), 0, "a VPN with rules of its own");
    for rule in vpn {
        ip(&[&["-4", "rule", "del"], rule].concat());
    }
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    drop(flood);
    super::nft(&["delete", "table", "inet", "left"]);
    println!(
        "native packet proof: another firewall is reported, and a reload of the machine's rules is repaired"
    );

    changes_trigger_the_check(&mut path, &resolvers, &denied);

    // Someone on the network keeps sending to the port of the probes.
    let stranger = Server::start_as(&["--flood", HOST_PUBLIC, "266"], Some(&router));
    for _ in 0..10 {
        assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    }
    drop(stranger);
    let taken = std::net::UdpSocket::bind("0.0.0.0:266").unwrap();
    assert!(matches!(
        path.open(&resolvers, &denied),
        Err(Error::InternetProbePort(_))
    ));
    drop(taken);

    // Probes that never arrive prove nothing: the link closes.
    super::nft(&[
        "add table inet early; add chain inet early arrive { type filter hook prerouting priority -400; policy accept; }; add rule inet early arrive iifname cvl-wan-host ip daddr 10.0.0.0/8 drop",
    ]);
    assert!(matches!(
        path.open(&resolvers, &denied),
        Err(Error::InternetNotIsolated { .. })
    ));
    assert_eq!(
        reached(Some(&ask), &[PUBLIC]),
        [""; 0],
        "not proven isolated"
    );
    assert!(matches!(
        path.prepare(&resolvers, &denied),
        Err(Error::InternetNotIsolated { .. })
    ));
    super::nft(&["delete", "table", "inet", "early"]);
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    println!(
        "native packet proof: the link opens only after every probe to a denied address was seen and refused"
    );

    // Closing affects only the workload that asked. The mesh side refuses by
    // itself, also when the link comes up again.
    path.close().unwrap();
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0]);
    ip(&["link", "set", "dev", "cvl-wan-host", "up"]);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [""; 0]);
    let refused = "oifname \"cvl-wan\" counter";
    assert!(counted(Some(&mesh), "cvl_internet", "forward", refused) > 0);
    assert_eq!(reached(Some(&ask), &["10.128.0.3"]), ["10.128.0.3"]);
    assert_eq!(setting(&format!("net.ipv4.conf.{CARD}.forwarding")), "0");
    assert!(mesh_gate_accepts(&mesh));
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&ask), &[PUBLIC]), [PUBLIC]);
    // Docker starts later and turns forwarding on for the whole machine.
    set("net.ipv4.ip_forward", "1");
    assert_eq!(path.open(&resolvers, &denied).unwrap(), Internet::Open);
    assert_eq!(reached(Some(&router), &["172.17.0.2"]), ["172.17.0.2"]);

    for handle in [ask_handle, beside_handle, plain_handle] {
        lab.detach(handle);
    }
    path.remove().unwrap();
    path.remove().unwrap();
    assert_eq!(setting(&format!("net.ipv4.conf.{CARD}.forwarding")), "1");
    let leftovers = String::from_utf8(super::nft(&["list", "ruleset"]).stdout).unwrap()
        + &project_rules()
        + &String::from_utf8(ip(&["-n", mesh.0, "rule", "show"]).stdout).unwrap()
        + &String::from_utf8(ip(&["rule", "show"]).stdout).unwrap()
        + &String::from_utf8(ip(&["link", "show"]).stdout).unwrap();
    assert!(
        !leftovers.contains("cvl_internet")
            && !leftovers.contains("cvl-wan-host")
            && !leftovers.contains("4266"),
        "{leftovers}"
    );
    for (project, slice, address) in [
        (asking, slice(0), ask_address),
        (plain, slice(16), Ipv4Addr::new(10, 128, 16, 2)),
    ] {
        lab.driver
            .cleanup_slice(project, slice, Some(address), &lab.floors)
            .unwrap();
    }
    for link in [TRANSIT, CARD, OTHER_CARD, "vpn0", "docker0"] {
        ip(&["link", "del", link]);
    }
    println!(
        "native packet proof: closing touches only the workload that asked, and removal leaves the machine as it was"
    );
}
