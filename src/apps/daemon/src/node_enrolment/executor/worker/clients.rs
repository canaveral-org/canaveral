//! Client connections to the copies on this host. Control asks for one, and
//! the host connects to the copy from inside the copy's own network
//! namespace, as its health checks do, so no network rule has to allow it.

use super::*;
use canaverald::client_stream::{Answer, Offer, DIAL_WAIT};
use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
use std::{
    net::{SocketAddr, TcpStream as StdStream},
    os::fd::AsFd,
};
use tokio::{net::TcpStream, sync::Semaphore, task::JoinSet, time::interval};

/// The most connections this host carries at once.
const CONNECTIONS: usize = 256;
/// How soon a connection to a withdrawn copy ends.
const RECHECK: Duration = Duration::from_millis(250);
/// The wait after a request that control did not answer, doubled up to
/// `RETRY_LIMIT`. An older control does not know the request.
const RETRY: Duration = Duration::from_secs(1);
const RETRY_LIMIT: Duration = Duration::from_secs(8);

type Publications = Arc<Mutex<BTreeMap<Uuid, Publication>>>;

/// Where a copy can be reached from this host.
#[derive(Clone)]
pub(super) struct Entrance {
    pub(super) namespace: Arc<File>,
    pub(super) address: Ipv4Addr,
    /// The ports its containers declare.
    pub(super) ports: Vec<u16>,
}

impl Entrance {
    pub(super) fn of(intent: &Intent, namespace: Arc<File>, address: Ipv4Addr) -> Self {
        let ports = match &intent.dispatch.spec.workload {
            PermanentConfig::Service(service) => service
                .containers
                .iter()
                .flat_map(|container| container.ports.iter().map(|port| port.port))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            namespace,
            address,
            ports,
        }
    }
}

/// Serves client connections until it is dropped.
pub(super) async fn serve(
    state_dir: PathBuf,
    subject: SubjectId,
    publications: Publications,
    queue: Queue,
) {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut connections = JoinSet::new();
    let mut retry = RETRY;
    loop {
        while connections.try_join_next().is_some() {}
        let polled = async {
            let state = member::MemberState::read(&state_dir)?.ok_or_else(crypto_error)?;
            let (current, key) = state.local_identity()?;
            if current != subject {
                return Err(crypto_error());
            }
            member::poll_client(&state, subject, &key).await
        };
        match tokio::time::timeout(DEADLINE, polled).await {
            Ok(Ok(Some((offer, stream)))) => {
                retry = RETRY;
                let slot = Arc::clone(&slots).try_acquire_owned();
                let publications = Arc::clone(&publications);
                let queue = queue.clone();
                connections.spawn(async move {
                    carry(stream, offer, slot.is_ok(), &publications, &queue).await;
                    drop(slot);
                });
            }
            Ok(Ok(None)) => {
                retry = RETRY;
                // Control already waited for work before it answered.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            _ => {
                tokio::time::sleep(retry).await;
                retry = (retry * 2).min(RETRY_LIMIT);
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
        Some(entrance) => match dial(entrance, offer.port).await {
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
/// own checks pass and it declares the port.
fn entrance(publications: &Publications, queue: &Queue, offer: Offer) -> Option<Entrance> {
    let (_, now) = queue.sample()?;
    let publications = publications.lock().ok()?;
    let found = publications.values().find(|one| one.work == offer.work)?;
    (!found.consumer_refused
        && found.local_until.is_some_and(|until| now < until)
        && found.entrance.ports.contains(&offer.port))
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

async fn dial(entrance: Entrance, port: u16) -> Option<TcpStream> {
    let (connected, result) = tokio::sync::oneshot::channel();
    let target = SocketAddr::from((entrance.address, port));
    // Only this short-lived thread enters the namespace. The socket belongs
    // to the namespace it was made in, whichever thread uses it later.
    std::thread::Builder::new()
        .name("client-dial".into())
        .spawn(move || {
            let connect = || {
                move_into_link_name_space(
                    entrance.namespace.as_fd(),
                    Some(LinkNameSpaceType::Network),
                )?;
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
