//! One port of a private service or of a lease's target on this computer. Each
//! connection to the local port is one connection to a healthy copy of the
//! service, or to the target, through the API.

use crate::{CanaveralClient, CapabilitySession, Error, ErrorCode, NetworkStream};
use std::{
    fmt, io,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::{Instant, timeout},
};
use uuid::Uuid;

/// How long a new local connection waits while no copy can take it, such as
/// when the service moves to another machine.
const PATIENCE: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_millis(500);
/// How long a connection to a target stays after the target sent its last and
/// nothing moves any more. Its place is then free for another one.
const QUIET: Duration = Duration::from_secs(5);
/// How long a program that has the port already may take to answer.
const PROBE: Duration = Duration::from_secs(1);

/// A named port of a service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServicePortAddress {
    pub organisation_id: Uuid,
    pub project_id: Uuid,
    pub service_id: Uuid,
    pub port_name: String,
}

/// A TCP port on the loopback address of a lease's target.
#[derive(Clone, Debug)]
pub struct TargetPortAddress {
    pub session: CapabilitySession,
    /// The channel from discovery. The local port ends with it.
    pub channel: Uuid,
    pub port: u16,
    /// How many connections may be open at a time; more of them wait. The API
    /// accepts twelve at a time for one lease, so share this between its ports.
    /// Opening a port needs one more for a moment.
    pub connections: Arc<Semaphore>,
}

/// What a program can tell the person who uses a [`LocalPort`].
#[derive(Clone, Debug)]
pub enum LocalPortEvent {
    /// No copy can be reached now. New connections keep trying.
    Waiting(Error),
    /// Connections work again.
    Connected,
    /// The caller may no longer use the port, or it is gone. The local port
    /// is closed.
    Ended(Error),
}

/// Why a [`LocalPort`] did not open.
#[derive(Debug)]
pub enum LocalPortError {
    /// The port on this computer is taken or not allowed.
    Listen(io::Error),
    /// The caller may not use the port of the service or the target, or it is
    /// not there.
    Refused(Error),
}

impl fmt::Display for LocalPortError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Listen(error) => error.fmt(out),
            Self::Refused(error) => error.fmt(out),
        }
    }
}

impl std::error::Error for LocalPortError {}

/// A port on this computer that reaches a service or a target. Only programs on this
/// computer can connect to it. Dropping it closes the port and its
/// connections.
#[derive(Debug)]
pub struct LocalPort {
    address: SocketAddr,
    events: mpsc::UnboundedReceiver<LocalPortEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl LocalPort {
    /// Listens on `port` of the loopback address, or on a free port for 0.
    ///
    /// One connection to the service is opened and closed first, so that a
    /// refusal shows here. When only no copy can be reached now, the port
    /// opens and its first event is [`LocalPortEvent::Waiting`].
    pub async fn open(
        client: CanaveralClient,
        service: ServicePortAddress,
        port: u16,
    ) -> Result<Self, LocalPortError> {
        Self::listen(Place::Service(client, service), port).await
    }

    /// Like [`LocalPort::open`], for a port of a lease's target. It opens too
    /// when no program listens there yet.
    pub async fn open_target(target: TargetPortAddress, port: u16) -> Result<Self, LocalPortError> {
        Self::listen(Place::Target(target), port).await
    }

    async fn listen(place: Place, port: u16) -> Result<Self, LocalPortError> {
        // macOS lets this port open beside a program that listens on every
        // address, and would then take that program's connections away.
        if port != 0 {
            let other = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
            if !matches!(timeout(PROBE, other).await, Ok(Err(_))) {
                let taken = io::ErrorKind::AddrInUse.into();
                return Err(LocalPortError::Listen(taken));
            }
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(LocalPortError::Listen)?;
        let address = listener.local_addr().map_err(LocalPortError::Listen)?;
        let (sender, events) = mpsc::unbounded_channel();
        let target = Arc::new(Target {
            place,
            events: sender,
            waiting: AtomicBool::new(false),
        });
        match target.try_connect().await {
            Ok(stream) => drop(stream.close().await),
            Err(error) if target.place.is_final(&error) => {
                return Err(LocalPortError::Refused(error));
            }
            Err(_) => {}
        }
        Ok(Self {
            address,
            events,
            task: tokio::spawn(serve(target, listener)),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Closes the port. When this returns, another program can use it.
    pub async fn close(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    /// Whether the port has closed by itself.
    pub fn ended(&self) -> bool {
        self.task.is_finished()
    }

    /// The next event, or `None` after [`LocalPortEvent::Ended`].
    pub async fn event(&mut self) -> Option<LocalPortEvent> {
        self.events.recv().await
    }

    /// Takes an event that has already arrived, such as a failed initial
    /// probe that was reported before the listener started serving.
    pub fn try_event(&mut self) -> Option<LocalPortEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for LocalPort {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum Place {
    Service(CanaveralClient, ServicePortAddress),
    Target(TargetPortAddress),
}

impl Place {
    async fn connect(&self) -> Result<NetworkStream, Error> {
        match self {
            Self::Service(client, service) => {
                client
                    .connect_service(
                        service.organisation_id,
                        service.project_id,
                        service.service_id,
                        &service.port_name,
                    )
                    .await
            }
            Self::Target(target) => {
                let session = &target.session;
                session.network_tunnel(target.channel, target.port).await
            }
        }
    }

    /// Whether the next connection gets the same refusal.
    fn is_final(&self, error: &Error) -> bool {
        let Error::Api(error) = error else {
            return matches!(error, Error::InvalidRequest { .. });
        };
        match error.problem.code {
            ErrorCode::Unauthenticated
            | ErrorCode::Forbidden
            | ErrorCode::ClientPortClosed
            | ErrorCode::ClientDeviceLimit
            | ErrorCode::ClientDeviceRequired
            | ErrorCode::ClientDeviceSignIn
            | ErrorCode::ClientDeviceRevoked
            | ErrorCode::NotFound => true,
            ErrorCode::CapabilityLeaseEnded
            | ErrorCode::CapabilityChannelLost
            | ErrorCode::CapabilityUnsupported => matches!(self, Self::Target(_)),
            _ => false,
        }
    }
}

struct Target {
    place: Place,
    events: mpsc::UnboundedSender<LocalPortEvent>,
    /// The last event was `Waiting`.
    waiting: AtomicBool,
}

// The listener comes last, so that it is closed before anyone sees the end.
async fn serve(target: Arc<Target>, listener: TcpListener) {
    // Its connections end with it.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((local, _)) => {
                    // However this ends, the program must not take half an
                    // answer for a whole one. A clean end lifts this.
                    let _ = local.set_zero_linger();
                    let target = Arc::clone(&target);
                    connections.spawn(async move { target.carry(local).await });
                }
                // Out of descriptors, most likely. Some will come free.
                Err(_) => tokio::time::sleep(RETRY).await,
            },
            Some(ended) = connections.join_next() => {
                if let Ok(Err(error)) = ended {
                    let _ = target.events.send(LocalPortEvent::Ended(error));
                    return;
                }
            }
        }
    }
}

impl Target {
    /// Carries one local connection. An error ends the local port.
    async fn carry(&self, mut local: TcpStream) -> Result<(), Error> {
        let _ = local.set_nodelay(true);
        let (_turn, quiet) = match &self.place {
            Place::Service(..) => (None, None),
            Place::Target(target) => (target.connections.acquire().await.ok(), Some(QUIET)),
        };
        let end = match self.connect().await {
            Ok(stream) => stream.relay_until_quiet(&mut local, quiet).await,
            Err(error) => Err(error),
        };
        let Err(error) = end else {
            // Without a time to linger, closing does not block.
            #[allow(
                deprecated,
                reason = "without a time to linger, closing does not block"
            )]
            let _ = local.set_linger(None);
            return Ok(());
        };
        if self.place.is_final(&error) {
            Err(error)
        } else {
            Ok(())
        }
    }

    /// Connects, and tries again for a while when no copy can take it.
    async fn connect(&self) -> Result<NetworkStream, Error> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match self.try_connect().await {
                Err(error) if !self.place.is_final(&error) && Instant::now() < deadline => {}
                end => return end,
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Connects once, and tells when that starts or stops working.
    async fn try_connect(&self) -> Result<NetworkStream, Error> {
        let connected = self.place.connect().await;
        let event = match &connected {
            Ok(_) if self.waiting.swap(false, Ordering::Relaxed) => LocalPortEvent::Connected,
            Err(error)
                if !self.place.is_final(error) && !self.waiting.swap(true, Ordering::Relaxed) =>
            {
                LocalPortEvent::Waiting(error.clone())
            }
            _ => return connected,
        };
        let _ = self.events.send(event);
        connected
    }
}
