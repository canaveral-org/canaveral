//! Whether the mesh worker of this host works, also without control.
use super::*;

/// Fails unless the mesh worker has the mesh open for the daemon and answers it. It
/// changes nothing, and control can be unreachable. Run it as root.
#[derive(clap::Args)]
pub(crate) struct Check {
    /// Where the daemon says what its worker answered last.
    #[arg(long)]
    runtime_dir: PathBuf,
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: PathBuf,
    /// The account of the daemon that owns both directories.
    #[arg(long)]
    daemon_account: String,
    /// Seconds to wait. The daemon can need several to open the mesh again.
    #[arg(long, default_value_t = 20)]
    within: u64,
}

#[cfg(not(target_os = "linux"))]
impl Check {
    pub(crate) async fn run(self) -> Result<serde_json::Value, Failure> {
        let _ = (
            self.runtime_dir,
            self.state_dir,
            self.daemon_account,
            self.within,
        );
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
        if self
            .answers(account.uid.as_raw(), Duration::from_secs(self.within))
            .await
        {
            Ok(serde_json::json!({"answers": true}))
        } else {
            Err(local("mesh_unavailable: the mesh worker does not answer"))
        }
    }

    /// The daemon asks its worker twice a second and writes down when. It opens the
    /// mesh without control too, and only a worker that could do that answers.
    async fn answers(&self, daemon: u32, patience: Duration) -> bool {
        let first = self.told(daemon);
        let found = async {
            while self.told(daemon) <= first {
                tokio::time::sleep(Duration::from_millis(250)).await;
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
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    fn check(directory: &Path) -> Check {
        Check {
            runtime_dir: directory.to_owned(),
            state_dir: directory.to_owned(),
            daemon_account: String::new(),
            within: 0,
        }
    }

    #[tokio::test]
    async fn only_new_answers_of_the_mesh_worker_count() {
        let directory = tempfile::tempdir().unwrap();
        let own = rustix::process::geteuid().as_raw();
        let check = check(directory.path());
        let answers = || check.answers(own, Duration::from_secs(1));
        assert!(!answers().await, "the daemon said nothing");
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
        assert!(!answers().await, "the worker hung just after an answer");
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
    }

    /// Before this node finds a way to control, as after a power cut that also
    /// took the network, the daemon still says whether its worker works.
    #[tokio::test]
    async fn a_worker_is_known_without_a_way_to_control() {
        for works in [true, false] {
            let directory = tempfile::Builder::new()
                .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .tempdir()
                .unwrap();
            let socket = directory.path().join("mesh.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let worker = async {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    while let Ok(call) =
                        read_frame::<serde_json::Value>(&mut stream, REPLY_BYTES).await
                    {
                        assert!(call["type"] == "open" || call["type"] == "status");
                        // One that cannot set up its adapter says so, and hangs up.
                        let answer = if works {
                            serde_json::json!({"type": "status", "status": Status::unavailable()})
                        } else {
                            serde_json::json!({"type": "unavailable"})
                        };
                        write_frame(&mut stream, &answer, REPLY_BYTES)
                            .await
                            .unwrap();
                        if !works {
                            break;
                        }
                    }
                }
            };
            let config = Config {
                advertise: Some(Advertise::Auto),
                listen_port: 51820,
                interface: "cnvwg0".into(),
                socket,
            };
            let daemon = drive_pinned(
                config,
                directory.path(),
                directory.path(),
                crate::node_enrolment::mesh::tests::subject(),
                AuthorityEpoch::BOOTSTRAP,
                None,
                Vec::new,
                |_| async { unreachable!("it knows no control node") },
            );
            let check = check(directory.path());
            let own = rustix::process::geteuid().as_raw();
            tokio::select! {
                answered = check.answers(own, Duration::from_secs(3)) => assert_eq!(answered, works),
                () = daemon => unreachable!(),
                () = worker => unreachable!(),
            }
        }
    }
}
