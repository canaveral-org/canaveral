//! Two hosts joined by one cable, each with a mesh namespace that has no
//! other way out than its tunnel. No host forwards, translates or has a
//! route to the other mesh.
use super::*;
use crate::linux::{ownership_marker, LinuxAdapter, LinuxClock, LinuxConfig, Transport};
use crate::{
    ContinuousClock, FileRevisionStore, Gate, InterfaceConfig, Mesh, Path as MeshPath,
    PathEvidence, Peer, PeerIdentity, PeerPlan, PrivateKey, PublicKey, Scope,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use uuid::Uuid;

const LINK: &str = "mesh-wg";
const PORT: u16 = 51820;

type NativeMesh = Mesh<LinuxAdapter, LinuxClock, FileRevisionStore>;

fn run(command: &str) -> bool {
    let mut words = command.split_whitespace();
    Command::new(words.next().unwrap())
        .args(words)
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn must(command: &str) {
    assert!(run(command), "{command}");
}

fn in_namespace<T: Send>(name: &str, work: impl FnOnce() -> T + Send) -> T {
    inside(&open_namespace(&namespace(name)).unwrap(), || Ok(work())).unwrap()
}

fn namespace(name: &str) -> PathBuf {
    Path::new("/run/netns").join(name)
}

struct Lab {
    directory: tempfile::TempDir,
    id: u32,
}

impl Lab {
    fn new() -> Self {
        let lab = Self {
            directory: tempfile::tempdir().unwrap(),
            id: std::process::id(),
        };
        for name in lab.names() {
            must(&format!("ip netns add {name}"));
            must(&format!("ip -n {name} link set lo up"));
        }
        let (a, b) = (lab.host(1), lab.host(2));
        must(&format!(
            "ip -n {a} link add lan type veth peer name lan netns {b}"
        ));
        for (host, number) in [(&a, 1), (&b, 2)] {
            must(&format!(
                "ip -n {host} address add 192.0.2.{number}/24 dev lan"
            ));
            must(&format!("ip -n {host} link set lan up"));
        }
        let pins = lab.pins();
        std::fs::create_dir(&pins).unwrap();
        must(&format!("mount -t bpf -o mode=0700 bpf {}", pins.display()));
        lab
    }

    fn host(&self, number: u8) -> String {
        format!("cvl-link-host{number}-{}", self.id)
    }

    fn mesh(&self, number: u8) -> String {
        format!("cvl-link-mesh{number}-{}", self.id)
    }

    fn names(&self) -> [String; 4] {
        [self.host(1), self.host(2), self.mesh(1), self.mesh(2)]
    }

    fn pins(&self) -> PathBuf {
        self.directory.path().join("bpffs")
    }

    fn prepare(&self, number: u8) -> io::Result<bool> {
        let target = namespace(&self.mesh(number));
        in_namespace(&self.host(number), || {
            prepare_host_link(&target, LINK, &owner(number))
        })
    }

    /// Open the adapter as the worker does, inside the mesh namespace.
    fn open(&self, number: u8) -> io::Result<LinuxAdapter> {
        self.open_as(number, Transport::HostSocket)
    }

    fn open_as(&self, number: u8, transport: Transport) -> io::Result<LinuxAdapter> {
        LinuxAdapter::open(LinuxConfig {
            scope: scope(),
            node: node(number),
            wireguard: LINK.into(),
            transport,
            bpffs: self.pins(),
            runtime: self.directory.path().to_owned(),
        })
    }

    fn start(&self, number: u8, revision: u64) -> NativeMesh {
        let journal = self.directory.path().join(format!("journal-{number}"));
        let mut mesh = Mesh::new(
            self.open(number).unwrap(),
            LinuxClock::open().unwrap(),
            || {
                if journal.exists() {
                    return FileRevisionStore::open(&journal);
                }
                std::fs::create_dir(&journal)?;
                FileRevisionStore::initialize(&journal, scope(), node(number))
            },
            InterfaceConfig {
                scope: scope(),
                node: node(number),
                private_key: PrivateKey::new([number; 32]),
                overlay_addresses: BTreeSet::from([overlay(number)]),
                listen: SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), PORT),
            },
        )
        .unwrap();
        let remote = identity(3 - number);
        let endpoint = SocketAddr::from(([192, 0, 2, 3 - number], PORT));
        mesh.apply(PeerPlan {
            installation: scope().installation,
            epoch: scope().epoch,
            revision,
            project_prefixes: BTreeMap::new(),
            peers: BTreeMap::from([(
                remote.node,
                Peer {
                    identity: remote,
                    overlay_addresses: BTreeSet::from([overlay(3 - number)]),
                    candidate_endpoints: BTreeSet::from([endpoint]),
                    may_relay: false,
                    rotation: None,
                },
            )]),
        })
        .unwrap();
        mesh.observe_path(PathEvidence {
            scope: scope(),
            revision,
            peer: remote,
            path: MeshPath::Direct(endpoint),
            sent_at: LinuxClock::open().unwrap().now(),
        })
        .unwrap();
        mesh
    }

    /// Whether the cable between the hosts carries packets.
    fn cable(&self, connected: bool) {
        let state = if connected { "up" } else { "down" };
        must(&format!("ip -n {} link set lan {state}", self.host(2)));
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for name in self.names() {
            run(&format!("ip netns del {name}"));
        }
        run(&format!("umount {}", self.pins().display()));
    }
}

fn scope() -> Scope {
    Scope {
        installation: Uuid::from_u128(17),
        epoch: 1,
    }
}

fn node(number: u8) -> Uuid {
    Uuid::from_u128(number.into())
}

fn owner(number: u8) -> String {
    ownership_marker(scope().installation, node(number))
}

fn overlay(number: u8) -> IpAddr {
    format!("fd00:db8::{number}").parse().unwrap()
}

/// The public key the kernel derives for the private key `[number; 32]`.
fn identity(number: u8) -> PeerIdentity {
    let hex = match number {
        1 => "a4e09292b651c278b9772c569f5fa9bb13d906b46ab68c9df9dc2b4409f8a209",
        _ => "ce8d3ad1ccb633ec7b70c17814a5c76ecd029685050d344745ba05870e587d59",
    };
    let public_key: PublicKey =
        std::array::from_fn(|at| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).unwrap());
    PeerIdentity {
        node: node(number),
        incarnation: 1,
        public_key,
    }
}

fn admit(mesh: &mut NativeMesh, revision: u64, lifetime: Duration) {
    mesh.set_gate(Some(Gate {
        deadline: LinuxClock::open().unwrap().now() + lifetime,
        required_revision: revision,
        epoch: scope().epoch,
    }))
    .unwrap();
}

fn ping(number: u8) -> bool {
    run(&format!("ping -6 -n -c1 -W1 -w1 {}", overlay(number)))
}

fn wait_for_ping(number: u8) -> bool {
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until {
        if ping(number) {
            return true;
        }
    }
    false
}

/// Echo requests the calling thread's namespace received.
fn echoes() -> u64 {
    std::fs::read_to_string("/proc/thread-self/net/snmp6")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("Icmp6InEchos"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Whether the calling thread's namespace holds the WireGuard socket.
fn holds_socket() -> bool {
    std::fs::read_to_string("/proc/thread-self/net/udp")
        .unwrap()
        .contains(&format!(":{PORT:04X} "))
}

#[test]
#[ignore = "requires root, network namespaces, WireGuard and TCX"]
fn host_socket_mesh_reaches_its_peer_and_drops_what_an_ended_grant_left_queued() {
    let lab = Lab::new();

    // What the host refuses, and what it takes over.
    let own = in_namespace(&lab.host(1), || {
        prepare_host_link(&namespace(&lab.host(1)), LINK, &owner(1))
    });
    assert!(own.unwrap_err().to_string().contains("of its own"));
    let refused = in_namespace(&lab.mesh(1), || lab.open(1).err().unwrap());
    assert!(
        refused.to_string().contains("has not prepared"),
        "{refused}"
    );
    must(&format!(
        "ip -n {} link add {LINK} type wireguard",
        lab.mesh(1)
    ));
    let refused = lab.prepare(1).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
    must(&format!(
        "ip -n {} link set {LINK} alias {}",
        lab.mesh(1),
        owner(1)
    ));
    let refused = in_namespace(&lab.mesh(1), || lab.open(1).err().unwrap());
    assert!(refused.to_string().contains("created inside"), "{refused}");
    assert!(lab.prepare(1).unwrap());
    assert!(!lab.prepare(1).unwrap());
    assert!(lab.prepare(2).unwrap());
    // A worker that forwards would send past its own gate on this link.
    must(&format!("ip -n {} link set {LINK} up", lab.mesh(1)));
    let forwarded = Transport::Bridged {
        inside: "mesh-in".into(),
        outside: "mesh-out".into(),
        underlay: "mesh-br".into(),
    };
    let refused = in_namespace(&lab.mesh(1), || lab.open_as(1, forwarded).err().unwrap());
    assert!(refused.to_string().contains("--host-socket"), "{refused}");
    let up = in_namespace(&lab.mesh(1), || netlink::link(LINK).unwrap().unwrap().up);
    assert!(!up, "a refused link kept sending");

    std::thread::scope(|scope| {
        scope.spawn(|| {
            in_namespace(&lab.mesh(1), || {
                let mut a = lab.start(1, 1);
                let mut b = in_namespace(&lab.mesh(2), || lab.start(2, 1));
                assert!(!a.capabilities().deadline_in_kernel);
                assert!(!holds_socket());
                assert!(in_namespace(&lab.host(1), holds_socket));

                assert!(!ping(2), "a closed gate passed traffic");
                let long = Duration::from_secs(120);
                admit(&mut a, 1, long);
                in_namespace(&lab.mesh(2), || admit(&mut b, 1, long));
                assert!(wait_for_ping(2));

                let received = || in_namespace(&lab.mesh(2), echoes);
                // Start each case without a session, so WireGuard has to hold the packet.
                let strand = |a: &mut NativeMesh, lifetime| {
                    a.set_gate(None).unwrap();
                    lab.cable(false);
                    admit(a, 1, lifetime);
                    let before = received();
                    assert!(!ping(2));
                    before
                };
                // WireGuard tries a handshake every five seconds.
                let retried = || std::thread::sleep(Duration::from_secs(12));

                let before = strand(&mut a, long);
                lab.cable(true);
                retried();
                assert_eq!(received(), before + 1, "nothing was held in an open grant");

                let before = strand(&mut a, long);
                a.set_gate(None).unwrap();
                lab.cable(true);
                retried();
                assert_eq!(received(), before, "a closed grant's packet left later");

                let before = strand(&mut a, Duration::from_millis(1500));
                std::thread::sleep(Duration::from_secs(1));
                a.discard_expired().unwrap();
                lab.cable(true);
                retried();
                assert_eq!(received(), before, "an expired grant's packet left later");
                admit(&mut a, 1, long);
                assert!(wait_for_ping(2));

                // The worker restarts on the same link, and on one the host made anew.
                drop(a);
                let mut a = lab.start(1, 2);
                assert!(!ping(2));
                admit(&mut a, 2, long);
                assert!(wait_for_ping(2));
                assert!(!a.link_replaced());
                must(&format!("ip -n {} link del {LINK}", lab.mesh(1)));
                assert!(!a.link_replaced());
                assert!(lab.prepare(1).unwrap());
                assert!(a.link_replaced());
                drop(a);
                let mut a = lab.start(1, 3);
                admit(&mut a, 3, long);
                assert!(wait_for_ping(2));
                a.uninstall().unwrap();
                drop(b);
            });
        });
    });
    let target = namespace(&lab.mesh(2));
    let remove = || in_namespace(&lab.host(2), || remove_host_link(&target, LINK, &owner(2)));
    assert!(remove().unwrap());
    assert!(!remove().unwrap());
}

#[test]
#[ignore = "requires root, network namespaces and br_netfilter"]
fn a_bridge_filter_that_another_program_turned_on_goes_off_again() {
    use crate::linux::{prepare_namespace, remove_namespace, restore_bridge_filter};
    const FILTER: &str = "/proc/sys/net/bridge/bridge-nf-call-iptables";
    let name = format!("bridge-{}", std::process::id());
    let path = namespace(&name);
    std::fs::create_dir_all("/run/netns").unwrap();
    must("modprobe br_netfilter");
    let host = std::fs::read_to_string(FILTER).unwrap();
    assert!(prepare_namespace(&path).unwrap());
    let inside = || in_namespace(&name, || std::fs::read_to_string(FILTER).unwrap());
    assert_eq!(inside().trim(), "0");
    // What loading the module later does in every namespace, for Docker.
    in_namespace(&name, || std::fs::write(FILTER, "1").unwrap());
    let restored = [(); 2].map(|()| restore_bridge_filter(&path).unwrap());
    assert_eq!((inside().trim(), restored), ("0", [true, false]));
    assert_eq!(std::fs::read_to_string(FILTER).unwrap(), host);
    assert!(remove_namespace(&path).unwrap());
}
