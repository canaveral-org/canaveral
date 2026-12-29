use super::*;
use socket2::{Domain, Socket, Type};
use std::ffi::{c_int, c_ulong};
use std::fs::OpenOptions;
use std::net::TcpListener;
use std::os::fd::{AsFd, AsRawFd};

const TUNSETIFF: c_ulong = 0x4004_54ca;
const IFF_TAP_NO_PI: u16 = 0x1002;
const LINK: &str = "eth0";
const PATIENCE: Duration = Duration::from_secs(2);

extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

fn enter(guest: &str) {
    let namespace = File::open(Path::new("/run/netns").join(guest)).unwrap();
    rustix::thread::move_into_link_name_space(
        namespace.as_fd(),
        Some(rustix::thread::LinkNameSpaceType::Network),
    )
    .unwrap();
}

/// Runs `work` in the namespace. A socket stays in the one it was made in.
fn inside<T: Send + 'static>(guest: &Guest, work: impl FnOnce() -> T + Send + 'static) -> T {
    let guest = guest.0;
    std::thread::spawn(move || {
        enter(guest);
        work()
    })
    .join()
    .unwrap()
}

/// Opens a tap device of the thread's network namespace, or makes it.
fn open_tap(name: &str) -> File {
    #[repr(C)]
    struct Request {
        name: [u8; 16],
        flags: u16,
        rest: [u8; 22],
    }
    let mut request = Request {
        name: [0; 16],
        flags: IFF_TAP_NO_PI,
        rest: [0; 22],
    };
    request.name[..name.len()].copy_from_slice(name.as_bytes());
    let device = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/net/tun")
        .unwrap();
    // SAFETY: the kernel reads and writes one interface request of this size.
    let opened = unsafe { ioctl(device.as_raw_fd(), TUNSETIFF, &raw mut request) };
    assert_eq!(opened, 0, "{name}: {}", std::io::Error::last_os_error());
    device
}

/// Stands in for a hypervisor with a running guest. The kernel's stack in
/// the namespace `system` is the guest's own system: its only way out is the
/// tap device that the workload's namespace offers.
fn boot(workload: &Guest, system: &Guest, link: &GuestLink) {
    let (outside, inside, tap) = (workload.0, system.0, link.tap.clone());
    let (tap, card) = std::thread::spawn(move || {
        enter(outside);
        let tap = open_tap(&tap);
        enter(inside);
        (tap, open_tap(LINK))
    })
    .join()
    .unwrap();
    hardware_address(system, link.mac);
    let address = format!("{}/{}", link.address, link.prefix);
    ip(&["-n", system.0, "addr", "add", &address, "dev", LINK]);
    ip(&["-n", system.0, "link", "set", LINK, "up"]);
    for (mut from, mut to) in [
        (tap.try_clone().unwrap(), card.try_clone().unwrap()),
        (card, tap),
    ] {
        std::thread::spawn(move || {
            let mut frame = [0; 65_536];
            while let Ok(length) = from.read(&mut frame) {
                let _ = to.write(&frame[..length]);
            }
        });
    }
}

/// The host's end of the workload's port. A frame that shows up there got out
/// of the workload's namespace, whatever the host does with it next.
fn host_side(workload: &Guest) -> String {
    let links = |data: std::process::Output| -> Vec<serde_json::Value> {
        serde_json::from_slice(&data.stdout).unwrap()
    };
    let inside = links(ip(&["-n", workload.0, "-j", "link", "show"]));
    let port = inside
        .iter()
        .find_map(|link| link["link_index"].as_u64())
        .unwrap();
    links(ip(&["-j", "link", "show"]))
        .iter()
        .find(|link| link["ifindex"].as_u64() == Some(port))
        .and_then(|link| link["ifname"].as_str())
        .unwrap()
        .into()
}

fn hardware_address(system: &Guest, mac: [u8; 6]) {
    let mac = mac.map(|byte| format!("{byte:02x}")).join(":");
    ip(&["-n", system.0, "link", "set", LINK, "address", &mac]);
}

/// Runs `work` where the bridges are: here, or in the namespace of `host`.
fn beside_bridges<T: Send + 'static>(
    host: Option<&Guest>,
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    match host {
        Some(host) => inside(host, work),
        None => work(),
    }
}

/// The host reaches the SSH server of a machine, but no other port, and the
/// machine cannot use that way to its host.
fn enter_a_machine(host: Option<&Guest>, system: &Guest, link: &GuestLink) {
    let (address, gateway) = (link.address, link.gateway);
    let dial = move |port| TcpStream::connect_timeout(&SocketAddr::from((address, port)), PATIENCE);
    let doors = inside(system, move || {
        [SSH_PORT, 80].map(|port| TcpListener::bind((address, port)).unwrap())
    });
    beside_bridges(host, move || dial(SSH_PORT)).expect("this host reaches the SSH server");
    let other = beside_bridges(host, move || dial(80));
    assert!(other.is_err(), "this host reached another port");
    if host.is_some() {
        assert!(dial(SSH_PORT).is_err(), "the bridges are elsewhere");
    }
    drop(doors);
    // Not even from the port that the answers come from.
    let listener = beside_bridges(host, move || TcpListener::bind((gateway, 2222)).unwrap());
    let entered = inside(system, move || {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        socket.set_reuse_address(true).unwrap();
        let from = SocketAddr::from((address, SSH_PORT));
        socket.bind(&from.into()).unwrap();
        let to = SocketAddr::from((gateway, 2222));
        socket.connect_timeout(&to.into(), PATIENCE).is_ok()
    });
    assert!(!entered, "a machine opened a connection to its host");
    drop(listener);
}

/// The same on an installed host, whose bridges are in the mesh namespace.
fn enter_a_routed_machine() {
    let host = routed::host("fixture-vm-host");
    ip(&["link", "add", routed::TRANSIT, "type", "bridge"]);
    ip(&["link", "set", routed::TRANSIT, "up"]);
    routed::connect_transit(&host, "vm", "198.18.1.1/29");
    let (_journal, mut lab) = routed::controller(&host, None);
    let project = network(3);
    let subnet = Subnet {
        base: Ipv4Addr::new(10, 128, 0, 0),
        prefix: 26,
    };
    assert_eq!(
        lab.run(Command::EnsureRouted(project, subnet)),
        Outcome::Ensured(subnet)
    );
    let workload = Guest::new("fixture-vm-routed");
    let system = Guest::new("fixture-vm-inside");
    let address = Ipv4Addr::new(10, 128, 0, 2);
    let handle = routed::attach(&mut lab, project, &workload, 24, address, Egress::None);
    let link = lab.driver.link_guest(handle, &workload.ns()).unwrap();
    assert_eq!((link.address, link.gateway), (address, subnet.gateway()));
    boot(&workload, &system, &link);
    enter_a_machine(Some(&host), &system, &link);
    println!("native packet proof: an installed host enters a machine from its mesh namespace");
    lab.detach(handle);
    assert_eq!(lab.run(Command::Remove(project)), Outcome::Removed);
}

/// A machine with its own network stack takes the place of a container on a
/// project network. It reaches its project and is reached by it, finds names
/// there, stays out of other projects, and can only speak as itself.
pub(super) fn run() {
    let (_journal, mut lab) = open_lab(None);
    let (a, b) = (network(1), network(2));
    let subnet = probe(&mut lab, a);
    probe(&mut lab, b);
    let web = Guest::new("fixture-vm-web");
    let other = Guest::new("fixture-vm-other");
    let workload = Guest::new("fixture-vm-workload");
    let system = Guest::new("fixture-vm-system");
    let (web_handle, web_address) = lab.attach(attachment(a, 21, "web", Egress::None), &web);
    let (other_handle, other_address) =
        lab.attach(attachment(b, 22, "other", Egress::None), &other);
    let machine = attachment(a, 23, "machine", Egress::None);
    let assignment = machine.assignment;
    let (handle, address) = lab.attach(machine, &workload);
    assert_eq!(lab.run(Command::Ready(web_handle, true)), Outcome::Updated);

    assert!(lab.driver.link_guest(other_handle, &web.ns()).is_err());
    let links = ip(&["-n", web.0, "-j", "link", "show"]).stdout;
    let links: Vec<serde_json::Value> = serde_json::from_slice(&links).unwrap();
    assert_eq!(links.len(), 2, "a refused link left something: {links:?}");
    let link = lab.driver.link_guest(handle, &workload.ns()).unwrap();
    assert_eq!(
        (link.address, link.prefix, link.gateway),
        (address, subnet.prefix, subnet.gateway())
    );
    assert_eq!(link.routes, []);
    assert!(lab.driver.link_guest(handle, &workload.ns()).is_err());
    boot(&workload, &system, &link);

    assert!(system.ping(web_address), "the machine reaches a container");
    assert!(web.ping(address), "a container reaches the machine");
    assert_eq!(
        lab.dns(&system, link.gateway, "web.cvl"),
        web_address.to_string()
    );
    println!("native packet proof: a machine and a container reach each other");

    enter_a_machine(None, &system, &link);
    println!("native packet proof: this host enters a machine and not the reverse");

    // With a route everywhere, only the host keeps it in its project.
    let gateway = link.gateway.to_string();
    ip(&["-n", system.0, "route", "add", "default", "via", &gateway]);
    assert!(!system.ping(other_address), "another project was reached");

    let forged = Ipv4Addr::from(u32::from(subnet.base) + 29);
    assert!(![address, web_address, link.gateway].contains(&forged));
    let extra = format!("{forged}/{}", subnet.prefix);
    ip(&["-n", system.0, "addr", "add", &extra, "dev", LINK]);
    let port = host_side(&workload);
    let host = || Process::new("/usr/bin/timeout");
    assert_unseen(host(), &port, &format!("arp and src host {forged}"), || {
        arp_query(&system, forged, web_address);
    });
    let stranger = "02:00:00:00:00:01";
    hardware_address(&system, [2, 0, 0, 0, 0, 1]);
    assert_unseen(host(), &port, &format!("ether src {stranger}"), || {
        assert!(!system.ping(web_address));
    });
    hardware_address(&system, link.mac);
    assert!(
        system.ping(web_address),
        "the machine's own address works again"
    );
    println!("native packet proof: a machine speaks only as itself");

    assert_eq!(lab.run(Command::Fence(a, assignment)), Outcome::Fenced);
    assert!(!system.ping(web_address), "a fenced machine sent a packet");
    lab.detach(handle);
    lab.detach(web_handle);
    lab.detach(other_handle);
    for network in [a, b] {
        assert_eq!(lab.run(Command::Remove(network)), Outcome::Removed);
    }
    enter_a_routed_machine();
}
