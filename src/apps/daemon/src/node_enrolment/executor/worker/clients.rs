//! Client connections to the copies on this host. Control asks for one, and
//! the host connects to the copy from inside the copy's own network
//! namespace, as its health checks do, so no network rule has to allow it. The
//! namespace of a virtual machine has no address of its own, so the host
//! reaches the machine from its side of the project network, which on an
//! installed host is in the mesh namespace. The screen is a socket on this
//! host.

use super::*;
use canaverald::client_stream::{Answer, DIAL_WAIT, Duplex, Offer, Tunnel};
use futures_util::StreamExt;
use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
use std::{
    net::{SocketAddr, TcpStream as StdStream},
    os::fd::AsFd,
};
use tokio::{
    net::{TcpStream, UnixStream},
    sync::Semaphore,
    task::JoinSet,
    time::interval,
};

/// The most connections this host carries at once.
const CONNECTIONS: usize = 256;
/// How soon a connection to a withdrawn copy ends.
const RECHECK: Duration = Duration::from_millis(250);
/// The wait before re-reading missing or changed member trust.
const RETRY: Duration = Duration::from_secs(1);

type Publications = Arc<Mutex<BTreeMap<Uuid, Publication>>>;

/// Where a copy can be reached from this host.
#[derive(Clone)]
pub(super) struct Entrance {
    /// Where its address answers, if not in this program's own namespace.
    namespace: Option<Arc<File>>,
    address: Ipv4Addr,
    /// The ports its containers declare, or the SSH port of a machine.
    ports: Vec<u16>,
    screen: Option<PathBuf>,
}

impl Entrance {
    /// `namespace` is the copy's own. `bridges` is where this host's side of
    /// the project networks is, if not in this program's own namespace.
    pub(super) fn of(
        workload: &PermanentConfig,
        namespace: Arc<File>,
        bridges: Option<Arc<File>>,
        address: Ipv4Addr,
        screen: Option<PathBuf>,
    ) -> Self {
        let (namespace, ports) = match workload {
            PermanentConfig::Service(service) => {
                let ports = service
                    .containers
                    .iter()
                    .flat_map(|container| container.ports.iter().map(|port| port.port))
                    .collect();
                (Some(namespace), ports)
            }
            PermanentConfig::Vm(_) => (bridges, vec![network::SSH_PORT]),
            PermanentConfig::Route(_) => (Some(namespace), Vec::new()),
        };
        Self {
            namespace,
            address,
            ports,
            screen,
        }
    }

    fn has(&self, door: ClientDoor) -> bool {
        match door {
            ClientDoor::Port(port) => self.ports.contains(&port),
            ClientDoor::Screen {} => self.screen.is_some(),
        }
    }
}

/// Serves client connections until it is dropped.
pub(super) async fn serve(
    identity: member::host_trust::Identity,
    subject: SubjectId,
    publications: Publications,
    queue: Queue,
) {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut connections = JoinSet::new();
    loop {
        while connections.try_join_next().is_some() {}
        let trust = identity.member().and_then(|state| {
            let (current, key) = state.local_identity()?;
            if current != subject || state.endpoints().is_empty() {
                return Err(crypto_error());
            }
            Ok((state, key))
        });
        let Ok((state, key)) = trust else {
            tokio::time::sleep(RETRY).await;
            continue;
        };
        let mut polls = std::pin::pin!(member::poll_clients(&state, subject, &key));
        while let Some(response) = polls.next().await {
            use member::ClientPollTrust::{Changed, Current};
            let trust = identity.member().map_or(Changed, |current| {
                member::client_poll_trust(&state, &current)
            });
            if trust == Changed {
                // Close before polling again so control releases this offer.
                drop(response);
                break;
            }
            while connections.try_join_next().is_some() {}
            if let Ok(Some((offer, stream))) = response {
                let slot = Arc::clone(&slots).try_acquire_owned();
                let publications = Arc::clone(&publications);
                let queue = queue.clone();
                connections.spawn(async move {
                    carry(stream, offer, slot.is_ok(), &publications, &queue).await;
                    drop(slot);
                });
            }
            if trust != Current {
                break;
            }
        }
    }
}

/// Connects to the copy, answers control and passes the bytes on for as long
/// as the copy is published here.
async fn carry(
    mut stream: member::Connection,
    offer: Offer,
    has_slot: bool,
    publications: &Publications,
    queue: &Queue,
) {
    let entrance = entrance(publications, queue, offer);
    let (answer, copy) = match entrance {
        _ if !has_slot => (Answer::Busy, None),
        None => (Answer::Gone, None),
        Some(entrance) => match dial(entrance, offer.door).await {
            Some(copy) => (Answer::Ready, Some(copy)),
            None => (Answer::Refused, None),
        },
    };
    let answered = write_frame(
        &mut stream,
        &answer,
        crate::node_enrolment::client_stream::ANSWER_BYTES,
    );
    let answered = tokio::time::timeout(DIAL_WAIT, answered).await;
    let (Ok(Ok(())), Some(mut copy)) = (answered, copy) else {
        return;
    };
    // Control's machine can vanish without a word.
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10))
        .with_retries(3);
    let _ = socket2::SockRef::from(stream.get_ref().0).set_tcp_keepalive(&keepalive);
    let withdrawn = async {
        let mut recheck = interval(RECHECK);
        while published(publications, queue, offer) {
            recheck.tick().await;
        }
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut stream, &mut copy) => {}
        () = withdrawn => {}
    }
}

/// The way into the offered copy, if this host runs exactly that copy, its
/// own checks pass and it has the door.
fn entrance(publications: &Publications, queue: &Queue, offer: Offer) -> Option<Entrance> {
    let (_, now) = queue.sample()?;
    let publications = publications.lock().ok()?;
    let found = publications.values().find(|one| one.work == offer.work)?;
    (!found.consumer_refused
        && found.local_until.is_some_and(|until| now < until)
        && found.entrance.has(offer.door))
    .then(|| found.entrance.clone())
}

/// Whether the copy still runs here with its network. Control watches its
/// health and the caller's access.
fn published(publications: &Publications, queue: &Queue, offer: Offer) -> bool {
    let Some((_, now)) = queue.sample() else {
        return false;
    };
    publications.lock().is_ok_and(|publications| {
        publications
            .values()
            .any(|one| one.work == offer.work && one.deadline.is_none_or(|deadline| now < deadline))
    })
}

async fn dial(entrance: Entrance, door: ClientDoor) -> Option<Tunnel> {
    fn boxed(stream: impl Duplex + 'static) -> Tunnel {
        Box::new(stream)
    }
    match door {
        ClientDoor::Port(port) => dial_port(entrance, port).await.map(boxed),
        ClientDoor::Screen {} => {
            let opened = UnixStream::connect(entrance.screen?);
            match tokio::time::timeout(DIAL_WAIT, opened).await {
                Ok(Ok(stream)) => Some(boxed(stream)),
                _ => None,
            }
        }
    }
}

async fn dial_port(entrance: Entrance, port: u16) -> Option<TcpStream> {
    let (connected, result) = tokio::sync::oneshot::channel();
    let target = SocketAddr::from((entrance.address, port));
    // Only this short-lived thread enters the namespace. The socket belongs
    // to the namespace it was made in, whichever thread uses it later.
    std::thread::Builder::new()
        .name("client-dial".into())
        .spawn(move || {
            let connect = || {
                if let Some(namespace) = &entrance.namespace {
                    move_into_link_name_space(namespace.as_fd(), Some(LinkNameSpaceType::Network))?;
                }
                let stream = StdStream::connect_timeout(&target, DIAL_WAIT)?;
                stream.set_nodelay(true)?;
                stream.set_nonblocking(true)?;
                Ok::<_, std::io::Error>(stream)
            };
            let _ = connected.send(connect());
        })
        .ok()?;
    match result.await.ok()? {
        Ok(stream) => TcpStream::from_std(stream).ok(),
        Err(error) => {
            tracing::debug!(
                port,
                errno = error.raw_os_error(),
                "client connection to a copy failed"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{ImageRef, VmBoot, VmSpec};

    /// An installed host has its bridges in the mesh namespace. From its own
    /// one it would reach whatever has that address in the network around it.
    #[test]
    fn a_machine_is_reached_from_where_the_bridges_are() {
        let machine = PermanentConfig::Vm(VmSpec {
            architecture: std::env::consts::ARCH.into(),
            resources: Default::default(),
            boot: VmBoot::Linux {
                image: ImageRef { id: Uuid::nil() },
            },
            volumes: Vec::new(),
            secrets: Vec::new(),
            stopped: false,
            ssh_keys: Vec::new(),
        });
        let open = || Arc::new(File::open("/proc/self/ns/net").unwrap());
        let (own, bridges) = (open(), open());
        let address = Ipv4Addr::new(10, 128, 0, 2);
        let entrance = |bridges| Entrance::of(&machine, own.clone(), bridges, address, None);
        let routed = entrance(Some(bridges.clone())).namespace.unwrap();
        assert!(Arc::ptr_eq(&routed, &bridges));
        assert!(entrance(None).namespace.is_none());
    }
}
