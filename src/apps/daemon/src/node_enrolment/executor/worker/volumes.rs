//! Disk and writer effects run off the executor's supervision loop.
use super::*;
use canaverald::member_volumes::{MemberDisk, MoveNetwork, Moves, Reply, Request, ServiceWriters};
use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::AsFd;

/// TCP on the mesh address. The mesh encrypts it and proves the sender's
/// node. Projects cannot reach it: they have no route for that range.
const MOVE_PORT: u16 = 51822;
const CONNECT: Duration = Duration::from_secs(10);

#[cfg(all(test, feature = "native-host-fixture"))]
pub(crate) mod native;

/// The cluster network as moves use it.
struct Mesh {
    namespace: network::NetNamespace,
    installation: Uuid,
    node: Uuid,
}

impl Mesh {
    /// Run `open` where the mesh interface lives. Its sockets stay there.
    fn enter<T: Send + 'static>(
        &self,
        open: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let namespace = self.namespace.descriptor().map_err(io::Error::other)?;
        // Only this short thread changes its network namespace.
        std::thread::Builder::new()
            .name("volume-move-socket".into())
            .spawn(move || {
                move_into_link_name_space(namespace.as_fd(), Some(LinkNameSpaceType::Network))?;
                open()
            })?
            .join()
            .map_err(|_| io::Error::other("volume move socket failed"))?
    }

    fn socket(&self, node: Uuid) -> SocketAddr {
        let address = crate::node_enrolment::mesh::overlay_address(self.installation, node);
        SocketAddr::new(address, MOVE_PORT)
    }
}

impl MoveNetwork for Mesh {
    fn listen(&self) -> io::Result<TcpListener> {
        let address = self.socket(self.node);
        self.enter(move || TcpListener::bind(address))
    }

    fn connect(&self, peer: canaveral_domain::NodeActor) -> io::Result<TcpStream> {
        let address = self.socket(peer.node_id);
        self.enter(move || TcpStream::connect_timeout(&address, CONNECT))
    }

    fn address(&self, peer: canaveral_domain::NodeActor) -> IpAddr {
        self.socket(peer.node_id).ip()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mount {
    root: PathBuf,
    mkfs: Tool,
}

impl Mount {
    /// A mount root that is not usable must not keep the services of an
    /// earlier executor running, so this only reports it.
    pub(super) fn resume_left(&self) {
        if let Err(error) = ServiceWriters::resume_left(&self.root) {
            tracing::error!(
                condition = "host_executor_paused_volumes_unchecked",
                %error,
                "could not look for volumes that an earlier executor left paused"
            );
        }
    }

    pub(super) fn open(
        &self,
        host: canaveral_domain::NodeActor,
        disks: Option<&std::path::Path>,
    ) -> Result<Arc<ServiceWriters>, Failure> {
        let invalid = || local("host_executor_volume_mount_unavailable");
        ServiceWriters::new(
            host,
            disks.ok_or_else(invalid)?,
            self.root.clone(),
            self.mkfs.container()?,
        )
        .map(Arc::new)
        .map_err(|_| invalid())
    }
}

type DiskPass = (MemberDisk, Option<(&'static str, ErrorCode)>);

#[derive(Default)]
pub(super) struct Sweep {
    job: Option<std::thread::JoinHandle<Option<DiskPass>>>,
    disk: Option<MemberDisk>,
    next: Option<std::time::Instant>,
    held: Option<(&'static str, ErrorCode)>,
    /// Opens what ends machines, once a disk needs it.
    opening: Option<std::thread::JoinHandle<Option<()>>>,
}

impl Sweep {
    pub(super) fn idle(&self) -> bool {
        self.job.is_none() && self.opening.is_none()
    }

    pub(super) fn poll(&mut self, host: &Host, stopping: bool) -> Result<(), Failure> {
        let Some(root) = &host.settings.volume_root else {
            return Ok(());
        };
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            if let Some((disk, held)) = self.job.take().unwrap().join().ok().flatten() {
                self.disk = Some(disk);
                if self.held != held {
                    self.held = held;
                    if let Some((step, code)) = held {
                        tracing::warn!(
                            condition = "host_executor_local_volume_held",
                            step,
                            ?code,
                            "executor held or refused local volume work"
                        );
                    }
                }
            }
        }
        self.opening.take_if(|opening| opening.is_finished());
        if !stopping
            && self.opening.is_none()
            && host.machine_ends.wanted.swap(false, Ordering::Relaxed)
        {
            let host = host.clone();
            let opening = threads::spawn("host-executor-machine-ends", move || {
                if let Err(error) = host.machine_ends() {
                    tracing::debug!(condition = "host_executor_machine_held", %error,
                        "the disks of virtual machines wait");
                }
            });
            match opening {
                Ok(opening) => self.opening = Some(opening),
                // Only those disks wait for it, and the next sweep asks again.
                Err(error) => tracing::debug!(condition = "host_executor_machine_held", %error,
                    "the disks of virtual machines wait"),
            }
        }
        if stopping && self.job.is_none() {
            // Ends a snapshot that is being made, and its pause.
            self.disk = None;
        }
        let now = std::time::Instant::now();
        if stopping || self.job.is_some() {
            return Ok(());
        }
        let due = self.next.is_none_or(|next| now >= next);
        if !due && host.containers_ended.load(Ordering::Relaxed) == 0 {
            return Ok(());
        }
        let ended = host.containers_ended.swap(0, Ordering::Relaxed);
        let running = host.publications()?.len();
        let mut disk = match self.disk.take() {
            Some(disk) => disk,
            None => MemberDisk::new(root.clone()).with_moves(host.volume_moves()?),
        };
        if !disk.containers(running, ended) && !due {
            self.disk = Some(disk);
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(1));
        let host = host.clone();
        self.job = Some(
            threads::spawn("host-local-volumes", move || {
                let mut step = "local_disk";
                let result = host.io.block_on(disk.worker_step(
                    host.writers.as_deref(),
                    host.containers.get().map(|host| &*host.runtime),
                    // A host that lost QEMU still answers an attach that
                    // control asked for before it knew, so that the disk can
                    // leave again. This holds what every start with a volume
                    // needs, so it never waits for guests that do not answer.
                    &|| host.machine_ends.is_open(),
                    async |request| {
                        step = match &request {
                            Request::Floors { .. } => "floors",
                            Request::Next { .. } => "next",
                            Request::Writer { .. } => "writer",
                            Request::Report { .. } => "report",
                            Request::Move { .. } | Request::MoveReport { .. } => "move",
                            Request::Snapshot { .. } | Request::SnapshotReport { .. } => "snapshot",
                            Request::Usage { .. } => "usage",
                        };
                        host.volume_exchange(request).await
                    },
                ));
                (disk, result.err().map(|code| (step, code)))
            })
            .map_err(engine_unavailable)?,
        );
        Ok(())
    }
}

impl Drop for Sweep {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
        if let Some(opening) = self.opening.take() {
            let _ = opening.join();
        }
    }
}

impl Host {
    /// Moves need the cluster network. A node without it takes no part.
    fn volume_moves(&self) -> Result<Option<Moves>, Failure> {
        let Some(routed) = &self.settings.routed_network else {
            return Ok(None);
        };
        Ok(Some(Moves::new(Arc::new(Mesh {
            namespace: routed.namespace(self.daemon())?,
            installation: self.queue.subject.installation_id,
            node: self.queue.subject.node_id,
        }))))
    }

    async fn volume_exchange(&self, action: Request) -> Result<Reply, ErrorCode> {
        let member = self.member().map_err(|_| ErrorCode::Unavailable)?;
        let (subject, key) = member
            .local_identity()
            .map_err(|_| ErrorCode::InvalidCredentials)?;
        if subject != self.queue.subject {
            return Err(ErrorCode::InvalidCredentials);
        }
        let organisation = self.settings.organisation.ok_or(ErrorCode::Unavailable)?;
        member::volume_exchange(&member, &key, organisation, action).await
    }
}
