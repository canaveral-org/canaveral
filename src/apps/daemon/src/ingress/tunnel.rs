//! Private origins for the system connector. The engine admits these sockets
//! against the same node and project limits as the other ingress fronts.

use super::{Rotation, Upstream, https, project, reactor};
use crate::tunnel::Origin;
use canaveral_domain::{
    IngressPublication, IngressRetirement, IngressRuntimeState, ProjectScope, projected_hostname,
};
#[cfg(any(target_os = "linux", test))]
use rustix::fs::{FlockOperation, flock};
#[cfg(any(target_os = "linux", test))]
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    future::pending,
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinHandle,
};

const QUEUE: usize = 32;
// Each listener can hold one accepted connection while the queue is full.
pub(super) fn waiting(listeners: u16) -> usize {
    // The reactor can hold one extra socket while it waits for fresh policy.
    QUEUE + 1 + usize::from(listeners)
}
#[cfg(any(target_os = "linux", test))]
pub(in crate::ingress) const DIRECTORY_MODE: u32 = if cfg!(target_os = "linux") {
    0o2710
} else {
    0o710
};

/// A complete authenticated hostname grant in the same revision as the
/// ingress projection. No certificate or public bind is needed on this node.
pub struct TunnelGrant {
    pub hostname: String,
    pub origin: Origin,
    pub upstream: IngressPublication,
    pub hostname_connections: u16,
}

impl TunnelGrant {
    /// Convert the connector origins from the same revision as the direct
    /// projection passed to the ingress engine.
    pub fn from_projection(projection: &canaveral_domain::IngressProjection) -> Vec<Self> {
        projection
            .tunnel
            .iter()
            .flat_map(|grant| &grant.origins)
            .filter_map(|origin| {
                Some(Self {
                    hostname: origin.hostname.clone(),
                    origin: Origin::new(origin.origin)?,
                    upstream: origin.upstream.clone(),
                    hostname_connections: origin.hostname_connections,
                })
            })
            .collect()
    }

    pub(super) fn listener(&self) -> IngressRetirement {
        IngressRetirement {
            route: self.upstream.route,
            generation: self.upstream.generation,
        }
    }
}

pub struct TunnelDirectory {
    path: PathBuf,
    uid: u32,
    gid: u32,
    _lock: File,
}

impl TunnelDirectory {
    #[cfg(test)]
    pub(crate) fn fixture(path: PathBuf) -> io::Result<Self> {
        fs::set_permissions(&path, fs::Permissions::from_mode(DIRECTORY_MODE))?;
        let gid = fs::metadata(&path)?.gid();
        Self::open_at(path, rustix::process::geteuid().as_raw(), gid)
    }

    /// The installer grants the dedicated connector group traversal and owns
    /// the parent directories. The ingress daemon alone creates sockets here.
    #[cfg(target_os = "linux")]
    pub fn open(connector_uid: u32, connector_gid: u32) -> io::Result<Self> {
        if connector_uid == 0 || connector_gid == 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Self::open_at(
            PathBuf::from("/run/canaveral-tunnel/origin"),
            connector_uid,
            connector_gid,
        )
    }

    #[cfg(any(target_os = "linux", test))]
    pub(in crate::ingress) fn open_at(path: PathBuf, uid: u32, gid: u32) -> io::Result<Self> {
        let stat = fs::symlink_metadata(&path)?;
        if !stat.is_dir()
            || stat.uid() != rustix::process::geteuid().as_raw()
            || stat.gid() != gid
            || stat.mode() & 0o7777 != DIRECTORY_MODE
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join("lock"))?;
        flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
        // A terminated reactor may have left these names. A replacement has
        // the lock and can discard only entries in the reserved socket format.
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_socket()
                && name
                    .to_str()
                    .and_then(|name| name.strip_suffix(".sock"))
                    .is_some_and(|id| {
                        id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(Self {
            path,
            uid,
            gid,
            _lock: lock,
        })
    }

    fn bind(&self, origin: &Origin) -> io::Result<Socket> {
        let path = self.path.join(origin.filename());
        let listener = UnixListener::bind(&path)?;
        if let Err(error) =
            fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).and_then(|()| {
                if fs::symlink_metadata(&path)?.gid() != self.gid {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            })
        {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(Socket { listener, path })
    }
}

struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Admit only unambiguous grants that fit alongside the validated direct
/// routes. A bad tunnel grant has no bearing on the direct projection.
pub(super) fn admit_grants(
    policy: &mut super::Policy,
    projection: &canaveral_domain::IngressProjection,
    mut grants: Vec<TunnelGrant>,
) -> Vec<TunnelGrant> {
    let mut names = BTreeMap::new();
    let mut origins = BTreeMap::new();
    let mut routes = BTreeMap::new();
    for grant in &grants {
        *names.entry(grant.hostname.clone()).or_insert(0) += 1;
        *origins.entry(grant.origin.clone()).or_insert(0) += 1;
        *routes.entry(grant.upstream.route).or_insert(0) += 1;
    }
    let direct = policy.publications.len();
    let binds: usize = policy
        .publications
        .values()
        .map(|publication| publication.addresses.len())
        .sum();
    let mut project_shares: BTreeMap<_, _> = policy
        .publications
        .values()
        .filter_map(|publication| {
            Some((project(publication.route)?, publication.project_connections))
        })
        .collect();
    for grant in &projection.hostname_https {
        if let Some(scope) = project(grant.listener.route) {
            project_shares
                .entry(scope)
                .or_insert(grant.project_connections);
        }
    }
    let mut admitted = 0;
    grants.retain(|grant| {
        let publication = &grant.upstream;
        let Some(scope) = project(publication.route) else {
            return false;
        };
        if projected_hostname(&grant.hostname) != Some(true)
            || names[&grant.hostname] != 1
            || origins[&grant.origin] != 1
            || routes[&publication.route] != 1
            || policy.publications.contains_key(&publication.route)
            || projection.withdrawals.contains(&grant.listener())
            || projection
                .hostname_https
                .iter()
                .any(|other| other.hostname == grant.hostname)
            || !super::valid_publication(projection, publication)
            || !publication.addresses.is_empty()
            || publication.port != https::PORT
            || grant.hostname_connections == 0
            || publication.project_connections == 0
            || project_shares
                .get(&scope)
                .map_or(project_shares.len() >= 8, |share| {
                    *share != publication.project_connections
                })
            || direct + admitted >= usize::from(canaveral_domain::MAX_INGRESS_LISTENERS_PER_NODE)
            || binds + admitted >= usize::from(projection.limits.node_listeners)
        {
            return false;
        }
        project_shares.insert(scope, publication.project_connections);
        policy
            .publications
            .insert(publication.route, publication.clone());
        admitted += 1;
        true
    });
    grants
}

pub(super) struct Accepted(Origin, UnixStream, OwnedSemaphorePermit);

struct Host {
    grant: TunnelGrant,
    rotation: Arc<Rotation>,
    accept: JoinHandle<()>,
}

struct Flow {
    origin: Origin,
    project: ProjectScope,
    task: JoinHandle<()>,
}

pub(super) struct Front {
    directory: Option<TunnelDirectory>,
    hosts: BTreeMap<Origin, Host>,
    flows: Vec<Flow>,
    sender: mpsc::Sender<Accepted>,
    receiver: mpsc::Receiver<Accepted>,
    held: Option<Accepted>,
    retained: VecDeque<Accepted>,
    waiting: Arc<Semaphore>,
}

impl Front {
    pub(super) fn enable(&mut self, directory: TunnelDirectory) {
        self.directory.get_or_insert(directory);
    }

    pub(super) fn new(directory: Option<TunnelDirectory>) -> Self {
        let (sender, receiver) = mpsc::channel(QUEUE);
        Self {
            directory,
            hosts: BTreeMap::new(),
            flows: Vec::new(),
            sender,
            receiver,
            held: None,
            retained: VecDeque::new(),
            waiting: Arc::new(Semaphore::new(QUEUE + 1)),
        }
    }

    pub(super) async fn next(&mut self, fresh: bool) -> Accepted {
        if !fresh || self.hosts.is_empty() {
            return pending().await;
        }
        if let Some(socket) = self.held.take().or_else(|| self.retained.pop_front()) {
            return socket;
        }
        self.receiver.recv().await.expect("the front owns a sender")
    }

    pub(super) fn hold(&mut self, socket: Accepted) {
        self.held = Some(socket);
    }

    pub(super) fn enabled(&self) -> bool {
        self.directory.is_some()
    }

    pub(super) fn prepare(&self, grants: &[TunnelGrant]) -> Prepared {
        let mut ready = BTreeMap::new();
        if let Some(directory) = &self.directory {
            for grant in grants {
                if !self.hosts.contains_key(&grant.origin) {
                    if let Ok(socket) = directory.bind(&grant.origin) {
                        ready.insert(grant.origin.clone(), socket);
                    }
                }
            }
        }
        Prepared(ready)
    }

    pub(super) async fn restrict(&mut self, grants: &[TunnelGrant]) {
        let mut removed = false;
        let allowed: BTreeMap<_, _> = grants.iter().map(|grant| (&grant.origin, grant)).collect();
        for (origin, mut host) in std::mem::take(&mut self.hosts) {
            if let Some(grant) = allowed
                .get(&origin)
                .filter(|grant| same_grant(&host.grant, grant))
            {
                host.grant.hostname_connections = host
                    .grant
                    .hostname_connections
                    .min(grant.hostname_connections);
                host.grant.upstream.project_connections = host
                    .grant
                    .upstream
                    .project_connections
                    .min(grant.upstream.project_connections);
                self.hosts.insert(origin, host);
            } else {
                removed = true;
                reactor::finish(host.accept).await;
            }
        }
        self.trim(usize::MAX, |_| 0).await;
        // Keep the relative order and the capacity permits for the surviving
        // origins. Removed listeners have already stopped sending sockets.
        if removed {
            self.held = self
                .held
                .take()
                .filter(|socket| self.hosts.contains_key(&socket.0));
            self.retained
                .retain(|socket| self.hosts.contains_key(&socket.0));
            for _ in 0..self.receiver.len() {
                let Ok(socket) = self.receiver.try_recv() else {
                    break;
                };
                if self.hosts.contains_key(&socket.0) {
                    self.retained.push_back(socket);
                }
            }
        }
    }

    pub(super) async fn install(&mut self, grants: Vec<TunnelGrant>, mut prepared: Prepared) {
        self.restrict(&grants).await;
        for grant in grants {
            if let Some(host) = self.hosts.get_mut(&grant.origin) {
                host.grant = grant;
                continue;
            }
            let Some(socket) = prepared.0.remove(&grant.origin) else {
                continue;
            };
            let origin = grant.origin.clone();
            let sender = self.sender.clone();
            let waiting = Arc::clone(&self.waiting);
            let uid = self
                .directory
                .as_ref()
                .expect("prepared origin directory")
                .uid;
            let accept = tokio::spawn(async move {
                loop {
                    let (stream, _) =
                        reactor::accept_with_backoff(|| socket.listener.accept()).await;
                    if !connector_peer(&stream, uid) {
                        continue;
                    }
                    let Ok(slot) = Arc::clone(&waiting).acquire_owned().await else {
                        break;
                    };
                    if sender
                        .send(Accepted(origin.clone(), stream, slot))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.hosts.insert(
                grant.origin.clone(),
                Host {
                    grant,
                    accept,
                    rotation: Arc::new(Rotation::default()),
                },
            );
        }
    }

    pub(super) fn states(&self) -> Vec<(IngressRetirement, IngressRuntimeState)> {
        self.hosts
            .values()
            .map(|host| (host.grant.listener(), IngressRuntimeState::Listening))
            .collect()
    }

    pub(super) fn sweep(&mut self) {
        self.flows.retain(|flow| !flow.task.is_finished());
    }

    pub(super) fn add_project_counts(&self, projects: &mut BTreeMap<ProjectScope, usize>) {
        for flow in self.flows.iter().filter(|flow| !flow.task.is_finished()) {
            *projects.entry(flow.project).or_default() += 1;
        }
    }

    pub(super) fn connections(&self) -> usize {
        self.flows
            .iter()
            .filter(|flow| !flow.task.is_finished())
            .count()
    }

    pub(super) fn project_connections(&self, scope: ProjectScope) -> usize {
        self.flows
            .iter()
            .filter(|flow| flow.project == scope && !flow.task.is_finished())
            .count()
    }

    pub(super) fn accept(
        &mut self,
        Accepted(origin, stream, _slot): Accepted,
        dial: https::Dial,
        clock: Arc<dyn super::Clock>,
        budget: usize,
        other: impl FnOnce(ProjectScope) -> usize,
    ) {
        let Some(host) = self.hosts.get(&origin) else {
            return;
        };
        let grant = &host.grant;
        let listener = grant.listener();
        let Some(project) = project(listener.route) else {
            return;
        };
        if self.connections() >= budget
            || other(project) + self.project_connections(project)
                >= usize::from(grant.upstream.project_connections)
            || self
                .flows
                .iter()
                .filter(|flow| flow.origin == origin && !flow.task.is_finished())
                .count()
                >= usize::from(grant.hostname_connections)
        {
            return;
        }
        let upstream = Upstream {
            listener,
            clock,
            connector: dial.connector,
            policy: dial.policy,
            rotation: Arc::clone(&host.rotation),
        };
        let hostname = grant.hostname.clone();
        let task = tokio::spawn(async move {
            let _ = https::serve_tunnel(stream, hostname, upstream).await;
        });
        self.flows.push(Flow {
            origin,
            project,
            task,
        });
    }

    pub(super) async fn trim(&mut self, budget: usize, other: impl Fn(ProjectScope) -> usize) {
        let mut hosts = BTreeMap::new();
        let mut projects = BTreeMap::new();
        let mut keep = Vec::new();
        for flow in self.flows.drain(..) {
            let total = projects
                .entry(flow.project)
                .or_insert_with(|| other(flow.project));
            let count = hosts.entry(flow.origin.clone()).or_insert(0);
            if !flow.task.is_finished()
                && keep.len() < budget
                && self.hosts.get(&flow.origin).is_some_and(|host| {
                    *count < host.grant.hostname_connections
                        && *total < usize::from(host.grant.upstream.project_connections)
                })
            {
                *count += 1;
                *total += 1;
                keep.push(flow);
            } else {
                reactor::finish(flow.task).await;
            }
        }
        self.flows = keep;
    }
}

pub(super) struct Prepared(BTreeMap<Origin, Socket>);

fn same_grant(left: &TunnelGrant, right: &TunnelGrant) -> bool {
    left.listener() == right.listener()
        && left.hostname == right.hostname
        && left.upstream.assignment_id == right.upstream.assignment_id
        && left.upstream.source == right.upstream.source
        && left.upstream.source_slice_generation == right.upstream.source_slice_generation
}

fn connector_peer(stream: &UnixStream, uid: u32) -> bool {
    stream.peer_cred().is_ok_and(|peer| peer.uid() == uid)
}
