//! Disk and writer effects run off the executor's supervision loop.
use super::*;
use canaverald::member_volumes::{MemberDisk, Reply, Request, ServiceWriters};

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

#[derive(Default)]
pub(super) struct Sweep {
    job: Option<std::thread::JoinHandle<Option<MemberDisk>>>,
    disk: Option<MemberDisk>,
    next: Option<std::time::Instant>,
}

impl Sweep {
    pub(super) fn idle(&self) -> bool {
        self.job.is_none()
    }

    pub(super) fn poll(&mut self, host: &Host, stopping: bool) -> Result<(), Failure> {
        let Some(root) = &host.settings.volume_root else {
            return Ok(());
        };
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            self.disk = self.job.take().unwrap().join().ok().flatten();
        }
        if stopping && self.idle() {
            // Ends a snapshot that is being made, and its pause.
            self.disk = None;
        }
        let now = std::time::Instant::now();
        if stopping || !self.idle() {
            return Ok(());
        }
        let due = self.next.is_none_or(|next| now >= next);
        if !due && host.containers_ended.load(Ordering::Relaxed) == 0 {
            return Ok(());
        }
        let ended = host.containers_ended.swap(0, Ordering::Relaxed);
        let running = host.publications()?.len();
        let mut disk = self
            .disk
            .take()
            .unwrap_or_else(|| MemberDisk::new(root.clone()));
        if !disk.containers(running, ended) && !due {
            self.disk = Some(disk);
            return Ok(());
        }
        self.next = Some(now + Duration::from_secs(1));
        let host = host.clone();
        self.job = Some(
            threads::spawn("host-local-volumes", move || {
                if let Err(code) = host.io.block_on(disk.worker_step(
                    host.writers.as_deref(),
                    &host.runtime,
                    async |request| host.volume_exchange(request).await,
                )) {
                    tracing::debug!(?code, "local volume work is held");
                }
                disk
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
    }
}

impl Host {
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
