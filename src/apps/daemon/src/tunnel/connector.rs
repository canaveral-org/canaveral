//! Supervise the node's system connector separately from project workloads.

use super::ConnectorToken;
use std::{
    fs, io,
    io::Write,
    net::SocketAddrV4,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::{Child, Command},
    sync::watch,
    task::JoinHandle,
    time::{self, Instant},
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{install, prepare_local};
#[cfg(test)]
mod tests;

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(30);
const PROBE_PERIOD: Duration = Duration::from_millis(500);
const PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const START_PERIOD: Duration = Duration::from_secs(30);
const HEALTHY_PERIOD: Duration = Duration::from_secs(60);
const STOP_PERIOD: Duration = Duration::from_secs(6);
const TOKEN_PREFIX: &str = "token-";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Stopped,
    Connecting,
    Ready,
    Retrying,
    /// Free the loopback metrics port so the connector can start.
    RetryingMetricsPortInUse,
    CleanupPending,
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<io::Result<()>>,
}

pub struct Connector {
    driver: Driver,
    status: watch::Sender<Status>,
    running: Option<Running>,
}

impl Connector {
    /// From the privileged node service, after installing the pinned program
    /// and provisioning the dedicated connector account.
    #[cfg(target_os = "linux")]
    pub async fn open() -> io::Result<Self> {
        Self::open_driver(Driver::open()?).await
    }

    async fn open_driver(driver: Driver) -> io::Result<Self> {
        time::timeout(STOP_PERIOD, driver.clean()).await??;
        let (status, _) = watch::channel(Status::Stopped);
        Ok(Self {
            driver,
            status,
            running: None,
        })
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// Also detects a supervisor that exited before publishing its last status.
    pub fn supervision_status(&self) -> Status {
        if self
            .running
            .as_ref()
            .is_some_and(|run| run.task.is_finished())
        {
            Status::CleanupPending
        } else {
            *self.status.borrow()
        }
    }

    /// The new token is installed only after the previous instance has
    /// stopped. A timed-out stop keeps its task so a later call can join it.
    pub async fn start(&mut self, token: ConnectorToken, deadline: Instant) -> io::Result<()> {
        self.stop(deadline).await?;
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let token = self.driver.write_token(&token)?;
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let (stop, requested) = watch::channel(false);
        let status = self.status.clone();
        status.send_replace(Status::Connecting);
        let task = tokio::spawn(supervise(self.driver.clone(), token, status, requested));
        self.running = Some(Running { stop, task });
        Ok(())
    }

    pub async fn stop(&mut self, deadline: Instant) -> io::Result<()> {
        if let Some(Running { stop, task }) = &mut self.running {
            stop.send_replace(true);
            let stopped = time::timeout_at(deadline, task).await?;
            self.running = None;
            if stopped.is_ok_and(|result| result.is_ok()) {
                return Ok(());
            }
            self.status.send_replace(Status::CleanupPending);
        }
        if *self.status.borrow() == Status::CleanupPending {
            time::timeout_at(deadline, self.driver.clean()).await??;
            self.status.send_replace(Status::Stopped);
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Driver {
    #[cfg(target_os = "linux")]
    service: Option<linux::Service>,
    #[cfg(test)]
    fixture: Option<PathBuf>,
    #[cfg(test)]
    stopped_units: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    directory: PathBuf,
    metrics: SocketAddrV4,
    uid: rustix::process::Uid,
}

impl Driver {
    fn write_token(&self, token: &ConnectorToken) -> io::Result<TokenFile> {
        // The name is unique even across a replacement. A late start of a
        // stopped service can never read a replacement credential.
        let path = self
            .directory
            .join(format!("{TOKEN_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&path)?;
        let token_file = TokenFile(path);
        file.write_all(token.as_secret_bytes())?;
        if self.uid != rustix::process::geteuid() {
            rustix::fs::fchown(&file, Some(self.uid), None)?;
        }
        Ok(token_file)
    }

    async fn clean(&self) -> io::Result<()> {
        // Invalidate all old token paths before asking the manager to stop.
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|name| name.strip_prefix(TOKEN_PREFIX))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                remove(&entry.path())?;
            }
        }
        self.stop_unit().await
    }

    async fn stop_unit(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(stops) = &self.stopped_units {
            stops.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(target_os = "linux")]
        if let Some(service) = &self.service {
            return service.stop().await;
        }
        Ok(())
    }

    fn spawn(&self, token: &TokenFile) -> io::Result<Child> {
        // An existing listener cannot supply readiness for our instance.
        let guard = std::net::TcpListener::bind(self.metrics)?;
        #[cfg(target_os = "linux")]
        let command = self.service.as_ref().map(linux::Service::command);
        #[cfg(not(target_os = "linux"))]
        let command = None;
        #[cfg(test)]
        let command = command.or_else(|| self.fixture.as_ref().map(Command::new));
        let mut command = command.ok_or(io::ErrorKind::Unsupported)?;
        command
            .args(["tunnel", "--no-autoupdate", "--metrics"])
            .arg(self.metrics.to_string())
            .args(["run", "--token-file"])
            .arg(&token.0)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        drop(guard);
        command.spawn()
    }
}

struct TokenFile(PathBuf);

impl Drop for TokenFile {
    fn drop(&mut self) {
        let _ = remove(&self.0);
    }
}

async fn supervise(
    driver: Driver,
    token: TokenFile,
    status: watch::Sender<Status>,
    mut stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut delay = FIRST_RETRY;
    while !*stop.borrow() {
        status.send_replace(Status::Connecting);
        let started = Instant::now();
        let retry = match driver.spawn(&token) {
            Ok(mut child) => {
                tokio::select! {
                    _ = stop.changed() => {}
                    _ = child.wait() => {}
                    () = health(driver.metrics, &status, started) => {}
                }
                let ending = *stop.borrow() || stop.has_changed().is_err();
                if ending {
                    let _ = remove(&token.0);
                }
                // The unit is separate from the systemd-run process.
                let _ = child.start_kill();
                let stopped = time::timeout(STOP_PERIOD, driver.stop_unit())
                    .await
                    .map_err(io::Error::from)
                    .flatten();
                let joined = time::timeout(STOP_PERIOD, child.wait())
                    .await
                    .map_err(io::Error::from)
                    .flatten();
                if let Err(error) = stopped.and(joined.map(|_| ())) {
                    status.send_replace(Status::CleanupPending);
                    return Err(error);
                }
                Status::Retrying
            }
            Err(error) => {
                // A leftover unit can own the metrics port before a new
                // systemd-run waiter has even started.
                let stopped = time::timeout(STOP_PERIOD, driver.stop_unit())
                    .await
                    .map_err(io::Error::from)
                    .flatten();
                if let Err(error) = stopped {
                    status.send_replace(Status::CleanupPending);
                    return Err(error);
                }
                if error.kind() == io::ErrorKind::AddrInUse {
                    Status::RetryingMetricsPortInUse
                } else {
                    Status::Retrying
                }
            }
        };
        if *stop.borrow() || stop.has_changed().is_err() {
            break;
        }
        status.send_replace(retry);
        if started.elapsed() >= HEALTHY_PERIOD {
            delay = FIRST_RETRY;
        }
        tokio::select! {
            _ = stop.changed() => break,
            () = time::sleep(delay) => {}
        }
        delay = (delay * 2).min(MAX_RETRY);
    }
    let result = time::timeout(STOP_PERIOD, driver.clean())
        .await
        .map_err(io::Error::from)
        .flatten();
    status.send_replace(if result.is_ok() {
        Status::Stopped
    } else {
        Status::CleanupPending
    });
    result
}

async fn health(address: SocketAddrV4, status: &watch::Sender<Status>, started: Instant) {
    let mut last_ready = started;
    loop {
        if time::timeout(PROBE_TIMEOUT, ready(address))
            .await
            .is_ok_and(|result| result.unwrap_or(false))
        {
            status.send_replace(Status::Ready);
            last_ready = Instant::now();
        } else {
            status.send_replace(Status::Connecting);
            if last_ready.elapsed() >= START_PERIOD {
                return;
            }
        }
        time::sleep(PROBE_PERIOD).await;
    }
}

async fn ready(address: SocketAddrV4) -> io::Result<bool> {
    let mut stream = TcpStream::connect(address).await?;
    stream
        .write_all(b"GET /ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await?;
    let mut line = [0; 13];
    stream.read_exact(&mut line).await?;
    Ok(&line == b"HTTP/1.1 200 ")
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn directory(
    path: &Path,
    owner: rustix::process::Uid,
    group: rustix::process::Gid,
    permissions: u32,
) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(path)?;
    let stat = file.metadata()?;
    let expected_owner = stat.uid() == owner.as_raw() && stat.gid() == group.as_raw();
    let mode = stat.mode() & 0o7777;
    // Creation uses a private mode. After a crash the inode can still have
    // the installer's ownership, or have the new ownership but the old mode.
    let installer_owner = stat.uid() == rustix::process::geteuid().as_raw();
    if mode == 0o700 && (expected_owner || installer_owner) {
        if !expected_owner {
            rustix::fs::fchown(&file, Some(owner), Some(group))?;
        }
        file.set_permissions(fs::Permissions::from_mode(permissions))?;
    } else if !expected_owner || mode != permissions {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}
