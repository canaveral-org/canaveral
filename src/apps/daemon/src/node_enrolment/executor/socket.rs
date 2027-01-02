//! The local socket between the unprivileged daemon and the host executor.
//! It carries placement calls and optional tunnel control. The executor
//! keeps its queue to itself, so the daemon can ask for a launch but never
//! edit one, and names no path, account or command. The executor treats a
//! call as a request from a stranger: control still has to authorise the
//! exact launch before anything runs.
use super::*;
use std::collections::BTreeSet;
use std::io::Write as _;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::{UnixListener, UnixStream};

/// A launch must also fit in a queue file of this size.
const FRAME_LIMIT: usize = REPLY_LIMIT * 2;
/// How long a caller may take to send its call or to read the answer.
const FRAME_BOUND: Duration = Duration::from_secs(3);
/// Shorter than the placement deadline, so the caller names the failure.
const EXCHANGE_BOUND: Duration = Duration::from_secs(6);
/// The placement loop waits for this one call, so it is kept short.
const ACKNOWLEDGE_BOUND: Duration = Duration::from_secs(1);
/// Launches kept at once. One that ran and finished does not count.
/// Eight can run, so only a daemon that misbehaves reaches this.
const KEPT_LAUNCHES: usize = 64;
/// Confirmed launches the daemon remembers. Forgetting one costs a repeat.
const CONFIRMED_LAUNCHES: usize = 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case", deny_unknown_fields)]
enum Call {
    StartV1 {
        dispatch: Box<RemoteDispatch>,
    },
    ObserveV1 {
        dispatch: Box<RemoteDispatch>,
    },
    AcknowledgeTerminalV1 {
        progress: RemoteProgress,
    },
    #[cfg(target_os = "linux")]
    TunnelV1 {
        update: Option<super::tunnel::Update>,
    },
    /// Changes nothing, so the executor's own account may ask too.
    TurnsV1,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
enum Answer {
    Result {
        result: RemoteResult,
    },
    Acknowledged,
    Turns {
        passes: u64,
        looks: u64,
        containers: bool,
    },
    #[cfg(target_os = "linux")]
    Tunnel {
        ready: Option<bool>,
    },
    /// The executor did not take the call. The caller may repeat it.
    Held,
}

/// A daemon with an account of its own.
#[derive(Clone, Copy)]
pub(super) struct Daemon {
    pub(super) account: u32,
    pub(super) group: u32,
}

/// Where the executor listens, and for whom.
#[derive(Clone)]
pub(super) struct Served {
    pub(super) socket: PathBuf,
    pub(super) daemon: Daemon,
}

/// The directory of `path`, if only this account can change it. Nobody but
/// root may be able to replace a directory above it either, and the path may
/// not lead through a link.
pub(super) fn own_directory(path: &Path) -> std::io::Result<&Path> {
    use std::io::{Error, ErrorKind};
    let parent = path
        .parent()
        .filter(|_| path.is_absolute())
        .ok_or(ErrorKind::InvalidInput)?;
    let directory = std::fs::symlink_metadata(parent)?;
    if !directory.is_dir()
        || directory.uid() != rustix::process::geteuid().as_raw()
        || directory.mode() & 0o022 != 0
        || !parent.ancestors().skip(1).all(only_root_replaces)
    {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "the directory must be writable by the executor only",
        ));
    }
    Ok(parent)
}

fn only_root_replaces(directory: &Path) -> bool {
    std::fs::symlink_metadata(directory).is_ok_and(|entry| {
        let sticky = entry.uid() == 0 && entry.mode() & 0o1000 != 0;
        entry.is_dir()
            && (entry.uid() == 0 || entry.uid() == rustix::process::geteuid().as_raw())
            && (sticky || entry.mode() & 0o022 == 0)
    })
}

impl Served {
    #[cfg(target_os = "linux")]
    pub(super) fn new(socket: PathBuf, account: &str) -> Result<Self, Failure> {
        let user = daemon_account(account)?;
        Ok(Self {
            socket,
            daemon: Daemon {
                account: user.uid.as_raw(),
                group: user.gid.as_raw(),
            },
        })
    }

    /// Bind in a directory that only this account can change, then let the
    /// daemon's group connect. The caller's account is checked per call.
    fn bind(&self, offer: Offer) -> std::io::Result<UnixListener> {
        use std::io::ErrorKind;
        let own = rustix::process::geteuid().as_raw();
        own_directory(&self.socket)?;
        match std::fs::symlink_metadata(&self.socket) {
            Ok(old) if old.file_type().is_socket() && old.uid() == own => {
                std::fs::remove_file(&self.socket)?;
            }
            Ok(_) => return Err(ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let listener = UnixListener::bind(&self.socket)?;
        std::os::unix::fs::chown(&self.socket, None, Some(self.daemon.group))?;
        std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o660))?;
        // Running containers need this executor more than new ones need the
        // file. Without it the daemon reports no features.
        if let Err(error) = self.publish_features(offer) {
            tracing::warn!(condition = "host_executor_features_unpublished", %error,
                "executor could not tell its daemon which features it has");
        }
        Ok(listener)
    }

    /// Tell the daemon which features this executor carries out. The
    /// file gets the socket's time, which ties it to this run: an older
    /// executor leaves the file, but opens a socket with another time.
    pub(super) fn publish_features(&self, offer: Offer) -> std::io::Result<()> {
        let directory = own_directory(&self.socket)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, &features(offer))?;
        let opened = std::fs::symlink_metadata(&self.socket)?.modified()?;
        file.as_file().set_modified(opened)?;
        std::os::unix::fs::fchown(file.as_file(), None, Some(self.daemon.group))?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o640))?;
        file.persist(directory.join(canaverald::EXECUTOR_FEATURES_FILE))?;
        Ok(())
    }

    /// Answer the daemon until the returned door is dropped.
    pub(super) fn open(
        self,
        offer: Offer,
        io: &tokio::runtime::Runtime,
        queue: Queue,
    ) -> Result<Door, Failure> {
        let _io = io.enter();
        let listener = self.bind(offer).map_err(|error| {
            tracing::error!(condition = "host_executor_socket_unavailable", %error,
                "executor socket could not open");
            local("host_executor_socket_unavailable")
        })?;
        Ok(Door(io.spawn(serve(
            listener,
            self.daemon.account,
            queue,
            #[cfg(target_os = "linux")]
            async move {
                Some(super::tunnel::Local::open(self.daemon.account).await)
            },
        ))))
    }
}

/// The account of a daemon that is neither root nor the executor.
#[cfg(target_os = "linux")]
pub(super) fn daemon_account(name: &str) -> Result<nix::unistd::User, Failure> {
    nix::unistd::User::from_name(name)
        .ok()
        .flatten()
        .filter(|user| {
            !user.uid.is_root() && user.uid != nix::unistd::geteuid() && user.gid.as_raw() != 0
        })
        .ok_or_else(|| local("host_executor_daemon_account_invalid"))
}

/// Dropping this stops answering. Running containers are unaffected.
pub(super) struct Door(tokio::task::JoinHandle<()>);

impl Drop for Door {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One call at a time and in order: a later call sees every earlier launch,
/// and a slow or silent caller delays only the daemon itself.
async fn serve(
    listener: UnixListener,
    account: u32,
    queue: Queue,
    #[cfg(target_os = "linux")] open_tunnel: impl Future<Output = Option<super::tunnel::Local>>
    + Send
    + 'static,
) {
    // Probing the optional connector must not hold up placement calls.
    #[cfg(target_os = "linux")]
    let mut startup = tokio::task::JoinSet::new();
    #[cfg(target_os = "linux")]
    startup.spawn(open_tunnel);
    #[cfg(target_os = "linux")]
    let mut tunnel = None;
    loop {
        #[cfg(target_os = "linux")]
        let accepted = tokio::select! {
            result = startup.join_next(), if !startup.is_empty() => {
                tunnel = result.and_then(Result::ok).flatten();
                continue;
            }
            accepted = listener.accept() => accepted,
        };
        #[cfg(not(target_os = "linux"))]
        let accepted = listener.accept().await;
        match accepted {
            Ok((connection, _)) => {
                // A task of its own, so a panic ends one call only.
                let call = tokio::spawn(answer(
                    connection,
                    account,
                    queue.clone(),
                    #[cfg(target_os = "linux")]
                    tunnel.as_ref().map(super::tunnel::Local::port),
                ));
                let error = match call.await {
                    Ok(Ok(())) => continue,
                    Ok(Err(error)) => error.to_string(),
                    Err(error) => error.to_string(),
                };
                tracing::warn!(condition = "host_executor_call_refused", %error,
                    "executor refused a local call");
            }
            Err(error) => {
                tracing::warn!(condition = "host_executor_socket_accept_failed", %error,
                    "executor socket could not accept a call");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn answer(
    mut connection: UnixStream,
    account: u32,
    queue: Queue,
    #[cfg(target_os = "linux")] tunnel: Option<super::tunnel::Port>,
) -> Result<(), Failure> {
    let caller = connection.peer_cred().map_err(|_| Failure::Network)?.uid();
    let own = rustix::process::geteuid().as_raw();
    if caller != account && caller != own {
        return Err(local("host_executor_caller_refused"));
    }
    let call = tokio::time::timeout(FRAME_BOUND, read_frame(&mut connection, FRAME_LIMIT))
        .await
        .map_err(|_| Failure::Network)??;
    if caller != account && !matches!(call, Call::TurnsV1) {
        return Err(local("host_executor_caller_refused"));
    }
    let answer = match call {
        #[cfg(target_os = "linux")]
        Call::TunnelV1 { update } => Answer::Tunnel {
            ready: tunnel.and_then(|port| port.call(update)),
        },
        call => perform(&queue, call).await,
    };
    tokio::time::timeout(
        FRAME_BOUND,
        write_frame(&mut connection, &answer, FRAME_LIMIT),
    )
    .await
    .map_err(|_| Failure::Network)?
}

async fn perform(queue: &Queue, call: Call) -> Answer {
    use placement::Executor as _;
    match call {
        #[cfg(target_os = "linux")]
        Call::TunnelV1 { .. } => Answer::Held,
        Call::TurnsV1 => {
            let turns = &queue.turns;
            turns.asked.store(true, Ordering::SeqCst);
            Answer::Turns {
                passes: turns.passes.load(Ordering::SeqCst),
                looks: turns.looks.load(Ordering::SeqCst),
                containers: turns.containers.load(Ordering::SeqCst)
                    && turns.owns.load(Ordering::SeqCst),
            }
        }
        Call::StartV1 { dispatch } => {
            let (kept, permit) = (queue.clone(), dispatch.work.permit.id);
            let room = tokio::task::spawn_blocking(move || kept.has_room(permit)).await;
            if !matches!(room, Ok(true)) {
                tracing::warn!(
                    condition = "host_executor_queue_full",
                    permit,
                    "executor keeps too many launches to take another"
                );
                return Answer::Held;
            }
            Answer::Result {
                result: queue.start(&dispatch).await,
            }
        }
        Call::ObserveV1 { dispatch } => Answer::Result {
            result: queue.observe(&dispatch).await,
        },
        Call::AcknowledgeTerminalV1 { progress } => {
            let queue = queue.clone();
            match tokio::task::spawn_blocking(move || queue.acknowledge_terminal(progress)).await {
                Ok(Ok(())) => Answer::Acknowledged,
                _ => Answer::Held,
            }
        }
    }
}

impl Queue {
    fn has_room(&self, permit: u64) -> bool {
        let own = format!("{permit}-intent.json");
        std::fs::read_dir(&self.root).is_ok_and(|rows| {
            let mut kept = Vec::new();
            for row in rows.flatten() {
                let name = row.file_name();
                if name.to_str() == Some(own.as_str()) {
                    return true;
                }
                kept.extend(
                    name.to_str()
                        .and_then(|name| name.strip_suffix("-intent.json"))
                        .map(str::to_owned),
                );
            }
            // The execution records are read only when it matters.
            kept.len() < KEPT_LAUNCHES
                || kept.iter().filter(|permit| !self.finished(permit)).count() < KEPT_LAUNCHES
        })
    }

    /// Whether this launch ran and nothing of it is left. One that control
    /// replaced meanwhile can stay in the queue for good, because no report
    /// of it is asked for. A refused launch still counts: control admitted
    /// nothing, so the daemon could otherwise fill the disk with them.
    fn finished(&self, permit: &str) -> bool {
        load::<recovery::Cut<serde_json::Value>>(
            &self.root.join(format!("{permit}-execution.json")),
        )
        .is_ok_and(|cut| cut.is_some_and(|cut| cut.done && cut.may_have_started))
    }
}

/// Beside the socket, and new every second while the executor has no organisation
/// and so no socket.
#[cfg(target_os = "linux")]
const WAITS: &str = "waits";

/// Does `work`, and shows meanwhile that this executor waits.
#[cfg(target_os = "linux")]
pub(super) async fn waiting<T>(served: Option<&Served>, work: impl Future<Output = T>) -> T {
    let mut work = std::pin::pin!(work);
    loop {
        if let Some(directory) = served.and_then(|served| served.socket.parent()) {
            let sign = Uuid::new_v4().to_string();
            // In one step, so that nobody reads half of it.
            let new = directory.join(".waits");
            let written = std::fs::write(&new, sign)
                .and_then(|()| std::fs::rename(&new, directory.join(WAITS)));
            if let Err(error) = written {
                tracing::debug!(%error, "executor could not show that it waits");
            }
        }
        if let Ok(done) = tokio::time::timeout(Duration::from_secs(1), &mut work).await {
            return done;
        }
    }
}

/// Whether the executor of this socket goes on waiting for its organisation.
#[cfg(target_os = "linux")]
pub(super) async fn is_waiting(socket: &Path, patience: Duration) -> bool {
    let sign = || std::fs::read(socket.with_file_name(WAITS)).ok();
    let first = sign();
    let changes = async {
        // An earlier executor can have left one.
        while sign().is_none_or(|now| first.as_ref() == Some(&now)) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(patience, changes).await.is_ok()
}

#[cfg(target_os = "linux")]
/// Whether the executor behind this socket goes through its queue and can use
/// containerd. Only what it gets done from now on counts, so one that hung a
/// moment ago does not pass.
pub(super) async fn is_ready(socket: PathBuf, patience: Duration) -> bool {
    // It runs as the account that asks.
    let client = Client::new(socket, rustix::process::geteuid().as_raw());
    let mut first = None;
    let ready = async {
        loop {
            if let Some(Answer::Turns {
                passes,
                looks,
                containers,
            }) = client.exchange(Call::TurnsV1).await
            {
                let (mut old_passes, mut old_looks) = *first.get_or_insert((passes, looks));
                if passes < old_passes || looks < old_looks {
                    // Another executor answers now.
                    (old_passes, old_looks) = *first.insert((passes, looks));
                }
                if passes > old_passes && looks > old_looks && containers {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    tokio::time::timeout(patience, ready).await.is_ok()
}

/// The daemon's side: an executor behind the socket.
pub(super) struct Client {
    socket: PathBuf,
    /// The account the executor runs as.
    executor: u32,
    /// Permits whose launch the executor confirmed to this process. Any
    /// other launch may never have arrived, also one from before a restart
    /// of the daemon, and only a repeated start can hand it over. The
    /// executor keeps one launch per permit and control admits one execution
    /// per permit, so a repeat never runs twice.
    confirmed: Mutex<BTreeSet<u64>>,
    unreachable: AtomicBool,
}

impl Client {
    pub(super) fn new(socket: PathBuf, executor: u32) -> Self {
        Self {
            socket,
            executor,
            confirmed: Mutex::default(),
            unreachable: AtomicBool::new(false),
        }
    }

    async fn exchange(&self, call: Call) -> Option<Answer> {
        let exchanged = tokio::time::timeout(EXCHANGE_BOUND, async {
            let mut connection = UnixStream::connect(&self.socket)
                .await
                .map_err(|_| Failure::Network)?;
            let server = connection.peer_cred().map_err(|_| Failure::Network)?.uid();
            if server != self.executor {
                return Err(local("host_executor_socket_owner_unexpected"));
            }
            write_frame(&mut connection, &call, FRAME_LIMIT).await?;
            read_frame(&mut connection, FRAME_LIMIT).await
        })
        .await
        .unwrap_or(Err(Failure::Network));
        self.reached(exchanged)
    }

    /// The acknowledgement call of the placement loop cannot await.
    fn exchange_blocking(&self, call: &Call) -> Option<Answer> {
        let network = |_| Failure::Network;
        let exchanged = (|| {
            let bytes = serde_json::to_vec(call).map_err(|_| crypto_error())?;
            let mut connection =
                std::os::unix::net::UnixStream::connect(&self.socket).map_err(network)?;
            // Only root can bind in the executor's directory, and this call
            // carries nothing private, so the server's account is not read.
            let bound = Some(ACKNOWLEDGE_BOUND);
            connection.set_read_timeout(bound).map_err(network)?;
            connection.set_write_timeout(bound).map_err(network)?;
            connection
                .write_all(&(bytes.len() as u32).to_be_bytes())
                .and_then(|()| connection.write_all(&bytes))
                .map_err(network)?;
            let mut length = [0; 4];
            connection.read_exact(&mut length).map_err(network)?;
            let length = u32::from_be_bytes(length) as usize;
            if length > REQUEST_LIMIT {
                return Err(local("invalid node protocol message size"));
            }
            let mut answer = vec![0; length];
            connection.read_exact(&mut answer).map_err(network)?;
            serde_json::from_slice(&answer).map_err(|_| local("invalid node protocol message"))
        })();
        self.reached(exchanged)
    }

    fn reached(&self, exchanged: Result<Answer, Failure>) -> Option<Answer> {
        match exchanged {
            Ok(answer) => {
                if self.unreachable.swap(false, Ordering::Relaxed) {
                    tracing::info!(
                        condition = "host_executor_reachable",
                        "the container executor answers again"
                    );
                }
                Some(answer)
            }
            Err(error) => {
                if !self.unreachable.swap(true, Ordering::Relaxed) {
                    tracing::warn!(condition = "host_executor_unreachable", %error,
                        "the container executor does not answer; running containers are unaffected");
                }
                None
            }
        }
    }

    fn confirmed(&self) -> std::sync::MutexGuard<'_, BTreeSet<u64>> {
        self.confirmed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the executor may never have received this launch, because
    /// control has heard of no start.
    fn may_be_missing(&self, dispatch: &RemoteDispatch) -> bool {
        dispatch.progress.is_none_or(|progress| {
            matches!(
                progress.result,
                RemoteResult::Accepted | RemoteResult::Unknown
            )
        }) && !self.confirmed().contains(&dispatch.work.permit.id)
    }

    /// Hand a launch over, also one that control replaced before it arrived.
    /// Control then refuses it, and that answer frees the replaced permit.
    async fn hand_over(&self, dispatch: &RemoteDispatch) -> Option<RemoteResult> {
        let call = Call::StartV1 {
            dispatch: Box::new(RemoteDispatch {
                progress: None,
                ..dispatch.clone()
            }),
        };
        let Some(Answer::Result { result }) = self.exchange(call).await else {
            return None;
        };
        let mut confirmed = self.confirmed();
        confirmed.insert(dispatch.work.permit.id);
        if confirmed.len() > CONFIRMED_LAUNCHES {
            confirmed.pop_first();
        }
        Some(result)
    }
}

impl placement::Executor for Client {
    fn start<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        Box::pin(async move {
            self.hand_over(dispatch)
                .await
                .unwrap_or(RemoteResult::Unknown)
        })
    }

    fn observe<'a>(
        &'a self,
        dispatch: &'a RemoteDispatch,
    ) -> Pin<Box<dyn Future<Output = RemoteResult> + Send + 'a>> {
        Box::pin(async move {
            if self.may_be_missing(dispatch) {
                match self.hand_over(dispatch).await {
                    // Taken now or earlier, so the executor knows the result.
                    Some(RemoteResult::Unknown) => {}
                    Some(result) => return result,
                    None => return RemoteResult::Unknown,
                }
            }
            let call = Call::ObserveV1 {
                dispatch: Box::new(dispatch.clone()),
            };
            match self.exchange(call).await {
                Some(Answer::Result { result }) => result,
                _ => RemoteResult::Unknown,
            }
        })
    }

    fn acknowledge_terminal(&self, progress: RemoteProgress) -> Result<(), Failure> {
        match self.exchange_blocking(&Call::AcknowledgeTerminalV1 { progress }) {
            Some(Answer::Acknowledged) => Ok(()),
            _ => Err(local("host_executor_unreachable")),
        }
    }
}

/// How this daemon reaches the host executor: through the executor's
/// socket, or through a shared queue directory when both run as one account.
#[cfg(target_os = "linux")]
pub(in crate::node_enrolment) fn configured(
    subject: SubjectId,
) -> Option<Box<dyn placement::Executor>> {
    let opened = match (std::env::var_os(QUEUE), std::env::var_os(SOCKET)) {
        (None, None) => return None,
        (Some(_), Some(_)) => Err(local("host_executor_queue_and_socket_both_set")),
        (Some(queue), None) => {
            Queue::open(queue.into(), subject).map(|queue| Box::new(queue) as Box<_>)
        }
        (None, Some(socket)) if Path::new(&socket).is_absolute() => {
            Ok(Box::new(Client::new(socket.into(), 0)) as Box<_>)
        }
        (None, Some(_)) => Err(local("host_executor_socket_unavailable")),
    };
    opened
        .inspect_err(|error| tracing::error!(%error, "host executor unavailable"))
        .ok()
}

#[cfg(target_os = "linux")]
pub(in crate::node_enrolment) async fn tunnel_call(
    update: Option<super::tunnel::Update>,
) -> Option<bool> {
    let socket = PathBuf::from(std::env::var_os(SOCKET)?);
    if !socket.is_absolute() {
        return None;
    }
    match tokio::time::timeout(
        Duration::from_millis(250),
        Client::new(socket, 0).exchange(Call::TunnelV1 { update }),
    )
    .await
    .ok()?
    {
        Some(Answer::Tunnel { ready }) => ready,
        _ => None,
    }
}

#[cfg(test)]
mod tests;
