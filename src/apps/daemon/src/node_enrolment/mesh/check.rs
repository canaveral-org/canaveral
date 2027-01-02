//! Whether the mesh worker of this host still answers, without control and
//! without a part in the mesh.
use super::*;
use tokio::{io::AsyncReadExt, net::UnixStream};

const PATIENCE: Duration = Duration::from_secs(8);
const PAUSE: Duration = Duration::from_millis(250);
/// A worker that is free ends such a connection at once.
const KNOCK: Duration = Duration::from_millis(500);

/// Fails unless the mesh worker answers. It changes nothing, and control can be
/// unreachable. Run it as root.
#[derive(clap::Args)]
pub(crate) struct Check {
    /// The worker's `--socket`.
    #[arg(long)]
    socket: PathBuf,
    /// Where the daemon says what its worker answered last.
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: PathBuf,
    /// The account of the daemon that owns both directories.
    #[arg(long)]
    daemon_account: String,
}

#[cfg(not(target_os = "linux"))]
impl Check {
    pub(crate) async fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (self.socket, self.runtime_dir, self.state_dir);
        let _ = self.daemon_account;
        Err(local(
            "mesh_unavailable: the native mesh worker requires Linux",
        ))
    }
}

#[cfg(target_os = "linux")]
impl Check {
    pub(crate) async fn run(self) -> Result<serde_json::Value, Failure> {
        let account = nix::unistd::User::from_name(&self.daemon_account)
            .ok()
            .flatten()
            .ok_or_else(|| local("the daemon account does not exist"))?;
        if self.answers(account.uid.as_raw(), PATIENCE).await {
            Ok(serde_json::json!({"answers": true}))
        } else {
            Err(local("mesh_unavailable: the mesh worker does not answer"))
        }
    }

    /// The worker serves one connection. While the daemon has it, the daemon asks
    /// twice a second and writes down when. Otherwise the worker is free.
    async fn answers(&self, daemon: u32, patience: Duration) -> bool {
        let first = self.told(daemon);
        let found = async {
            loop {
                if self.told(daemon) > first || self.knock().await {
                    return;
                }
                tokio::time::sleep(PAUSE).await;
            }
        };
        tokio::time::timeout(patience, found).await.is_ok()
    }

    /// Until when the last answer that the daemon got counts.
    fn told(&self, daemon: u32) -> Option<Duration> {
        let clock = canaveral_mesh::linux::LinuxClock::open().ok()?;
        let report = fresh_report(&self.runtime_dir, &self.state_dir, daemon, &clock)?;
        // Without an answer the daemon leaves this out.
        report.status.internet_link?;
        report.fresh_until.map(|(_, until)| until)
    }

    /// Whether the worker ends a connection that does not open the mesh: it
    /// refuses the call, or hangs up on an account that is not the daemon's.
    async fn knock(&self) -> bool {
        let Ok(mut stream) = UnixStream::connect(&self.socket).await else {
            return false;
        };
        let ended = async {
            let _ = write_frame(&mut stream, &serde_json::json!({"type": "status"}), 64).await;
            let _ = stream.read(&mut [0]).await;
        };
        tokio::time::timeout(KNOCK, ended).await.is_ok()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn a_mesh_worker_that_hangs_does_not_answer() {
        let directory = tempfile::tempdir().unwrap();
        let check = Check {
            socket: directory.path().join("mesh.sock"),
            runtime_dir: directory.path().to_owned(),
            state_dir: directory.path().to_owned(),
            daemon_account: String::new(),
        };
        let own = rustix::process::geteuid().as_raw();
        let answers = || check.answers(own, Duration::from_secs(1));
        assert!(!answers().await, "nothing listens");
        // The system takes the connection for a worker that hangs.
        let listener = UnixListener::bind(&check.socket).unwrap();
        assert!(!answers().await, "the worker hangs");
        // The daemon has the connection, and writes what the worker answers.
        let told = |internet_link| {
            let report = StatusReport {
                state_directory: directory.path().canonicalize().unwrap(),
                observed_at: now(),
                fresh_until: fresh_until(),
                status: Status {
                    internet_link,
                    ..Status::unavailable()
                },
            };
            let bytes = serde_json::to_vec(&report).unwrap();
            crate::private_file::write(&directory.path().join(STATUS_FILE), &bytes, true).unwrap();
        };
        told(Some(false));
        assert!(!answers().await, "it hung just after an answer");
        for (link, expected) in [(None, false), (Some(false), true)] {
            let writes = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    told(link);
                }
            };
            tokio::select! {
                answered = answers() => assert_eq!(answered, expected, "{link:?}"),
                () = writes => unreachable!(),
            }
        }
        // Without control the daemon may have no connection, and the worker is free.
        std::fs::remove_file(directory.path().join(STATUS_FILE)).unwrap();
        let serves = async {
            loop {
                drop(listener.accept().await.unwrap());
            }
        };
        tokio::select! {
            answered = answers() => assert!(answered, "the worker is free"),
            () = serves => unreachable!(),
        }
    }
}
