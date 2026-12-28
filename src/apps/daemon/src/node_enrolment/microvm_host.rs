//! The process that runs microVMs on an enrolled Linux worker. It is separate
//! from the daemon, so a restart of either leaves running microVMs alone. Each
//! microVM's own watchdog ends it at its deadline whatever happens here.

use super::{
    member::{self, MemberState},
    microvm::{
        Capacity, LeaseOutcome, Leases, Poll, Report, MAX_IMAGES, MAX_IMAGE_NAME, MAX_REPORTS,
        REPLY_BYTES,
    },
    microvm_agents::AgentRequest,
    *,
};
use axum::body::Bytes;
use canaveral_domain::{EphemeralImage, EphemeralRequest, EphemeralState};
use canaveral_vm::{firecracker, Architecture, Boot, BootDisk, ContinuousInstant, Limits};
use canaverald::compute::{
    microvm::{InstallationImage, LeaseError, LeaseProgress, LinuxMicroVm},
    ResolvedBoot,
};
use http_body_util::{BodyExt, Empty};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Seek, Write},
    path::PathBuf,
};
use tokio::time::Instant;

/// How often the node asks for its leases, and how often while one changes.
const IDLE: Duration = Duration::from_secs(1);
const BUSY: Duration = Duration::from_millis(250);
/// How long to wait before looking again for KVM or the engine.
const RETRY: Duration = Duration::from_secs(60);
const MAX_ARCHIVE_BYTES: u64 = 64 << 20;
const MAX_REDIRECTS: usize = 3;

/// Every field has a default except the images, so an empty file runs a node
/// that offers nothing yet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
struct Settings {
    root: PathBuf,
    cgroup: PathBuf,
    /// The largest microVM this node starts.
    vcpus: u16,
    memory_mib: u64,
    /// Each microVM gets a user and group of its own from this range.
    first_user_id: u32,
    max_microvms: u32,
    /// A local copy of the engine archive, for a node without internet access.
    engine_archive: Option<PathBuf>,
    images: Vec<Image>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            root: "/var/lib/canaveral-microvm".into(),
            cgroup: "/sys/fs/cgroup/canaveral-microvm".into(),
            vcpus: 4,
            memory_mib: 8192,
            first_user_id: 2_000_000_000,
            max_microvms: 32,
            engine_archive: None,
            images: Vec::new(),
        }
    }
}

/// An image an administrator put on this node for one project.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Image {
    project: ProjectScope,
    name: String,
    /// The output of `tools/build/microvm-image/build.sh`.
    directory: PathBuf,
}

/// `image.json` in an image directory.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    architecture: String,
    kernel: Artifact,
    disk: Artifact,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    path: String,
    sha256: String,
}

impl Artifact {
    /// The file and its digest, once its content has that digest.
    fn verified(&self, directory: &Path) -> Result<(PathBuf, [u8; 32]), Failure> {
        let invalid = || local("microvm_host_image_unverified");
        let name = Path::new(&self.path);
        if name.components().count() != 1 || name.file_name() != Some(name.as_os_str()) {
            return Err(invalid());
        }
        let path = directory.join(name);
        let file = File::open(&path).map_err(|_| invalid())?;
        firecracker::verify_engine(file, &self.sha256).map_err(|_| invalid())?;
        let mut digest = [0; 32];
        let (pairs, _) = self.sha256.as_bytes().as_chunks::<2>();
        for (byte, pair) in digest.iter_mut().zip(pairs) {
            let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
        }
        Ok((path, digest))
    }
}

impl Settings {
    /// The settings decide which files boot, so only root may change them.
    fn read(path: &Path) -> Result<Self, Failure> {
        use std::os::unix::fs::MetadataExt;
        let unreadable = |error| {
            tracing::error!(?error, path = %path.display(), "could not read the microVM settings");
            local("microvm_host_config_unreadable")
        };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(unreadable(error)),
        };
        let metadata = file.metadata().map_err(unreadable)?;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(local("microvm_host_config_not_private"));
        }
        let content = std::io::read_to_string(file).map_err(unreadable)?;
        serde_json::from_str(&content).map_err(|error| {
            tracing::error!(%error, path = %path.display(), "the microVM settings are not valid");
            local("microvm_host_config_invalid")
        })
    }

    fn installation_images(&self) -> Result<Vec<InstallationImage>, Failure> {
        let mut names = BTreeSet::new();
        if self.images.len() > MAX_IMAGES {
            return Err(local("microvm_host_too_many_images"));
        }
        self.images
            .iter()
            .map(|image| {
                let invalid = || local("microvm_host_image_unverified");
                let manifest =
                    fs::read(image.directory.join("image.json")).map_err(|_| invalid())?;
                let manifest: Manifest =
                    serde_json::from_slice(&manifest).map_err(|_| invalid())?;
                let architecture = match manifest.architecture.as_str() {
                    "x86_64" => Architecture::X86_64,
                    "aarch64" => Architecture::Aarch64,
                    _ => return Err(invalid()),
                };
                if image.name.is_empty()
                    || image.name.len() > MAX_IMAGE_NAME
                    || !names.insert((image.project, &image.name))
                {
                    return Err(local("microvm_host_image_name_invalid"));
                }
                let (kernel, _) = manifest.kernel.verified(&image.directory)?;
                let (base, sha256) = manifest.disk.verified(&image.directory)?;
                Ok(InstallationImage {
                    project: image.project,
                    name: image.name.clone(),
                    architecture,
                    media: ResolvedBoot {
                        disk: BootDisk { base, sha256 },
                        boot: Boot::Kernel {
                            kernel,
                            initrd: None,
                            command_line: String::new(),
                        },
                    },
                })
            })
            .collect()
    }

    fn runtime(&self, subject: SubjectId) -> Result<LinuxMicroVm, Failure> {
        let images = self.installation_images()?;
        match fs::create_dir(&self.cgroup) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(local("microvm_host_cgroup_unavailable"));
            }
            _ => {}
        }
        let last = self
            .max_microvms
            .checked_sub(1)
            .and_then(|others| self.first_user_id.checked_add(others))
            .ok_or_else(|| local("microvm_host_user_range_invalid"))?;
        LinuxMicroVm::firecracker(
            self.root.join("leases"),
            subject.actor(),
            images,
            firecracker::Config {
                installation: subject.installation_id,
                root: self.root.join("machines"),
                engine_store: self.engine_store(),
                helper: std::env::current_exe().map_err(engine_unavailable)?,
                cgroup_subtree: self.cgroup.clone(),
                limits: Limits {
                    vcpus: self.vcpus,
                    memory_mib: self.memory_mib,
                },
                jail_ids: self.first_user_id..=last,
            },
        )
        .map_err(engine_unavailable)
    }

    fn engine_store(&self) -> PathBuf {
        self.root.join("engine")
    }

    fn capacity(&self, images: &BTreeSet<EphemeralImage>) -> Capacity {
        Capacity {
            vcpus: self.vcpus,
            memory_mib: self.memory_mib,
            images: images.clone(),
        }
    }

    /// Install the engine this version pins, unless it is there already.
    async fn install_engine(&self) -> Result<(), Failure> {
        let store = self.engine_store();
        if firecracker::installed(&store).is_ok() {
            return Ok(());
        }
        let mut archive = match &self.engine_archive {
            Some(path) => File::open(path).map_err(|_| local("microvm_host_archive_missing"))?,
            None => {
                let architecture = match std::env::consts::ARCH {
                    "x86_64" => Architecture::X86_64,
                    "aarch64" => Architecture::Aarch64,
                    _ => return Err(local("microvm_host_architecture_unsupported")),
                };
                download(firecracker::engine_pin(architecture).archive).await?
            }
        };
        archive.rewind().map_err(engine_unavailable)?;
        firecracker::install(archive, &store)
            .map_err(|_| local("microvm_host_engine_unverified"))?;
        tracing::info!(
            condition = "microvm_host_engine_installed",
            "installed the pinned microVM engine"
        );
        Ok(())
    }
}

fn engine_unavailable(error: impl std::fmt::Debug) -> Failure {
    tracing::error!(?error, "microVM engine unavailable");
    local("microvm_host_engine_unavailable")
}

/// Usual when the lease ends while control asks for its agent.
fn guest_unreachable(error: impl std::fmt::Debug) -> Failure {
    tracing::debug!(?error, "microVM agent unreachable");
    local("microvm_host_guest_unreachable")
}

/// Download a pinned file. The caller checks its digest.
async fn download(address: &str) -> Result<File, Failure> {
    let failed = || local("microvm_host_engine_download_failed");
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_native_roots(rustls::crypto::ring::default_provider())
        .map_err(|_| failed())?
        .https_only()
        .enable_http1()
        .build();
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build::<_, Empty<Bytes>>(connector);
    let mut address: hyper::Uri = address.parse().map_err(|_| failed())?;
    for _ in 0..=MAX_REDIRECTS {
        let response = client.get(address).await.map_err(|_| failed())?;
        if response.status().is_redirection() {
            address = response
                .headers()
                .get(hyper::header::LOCATION)
                .and_then(|location| location.to_str().ok()?.parse().ok())
                .ok_or_else(failed)?;
            continue;
        }
        if response.status() != hyper::StatusCode::OK {
            return Err(failed());
        }
        let mut file = tempfile::tempfile().map_err(engine_unavailable)?;
        let mut body = response.into_body();
        let mut length = 0;
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.map_err(|_| failed())?.into_data() {
                length += data.len() as u64;
                if length > MAX_ARCHIVE_BYTES {
                    return Err(failed());
                }
                file.write_all(&data).map_err(engine_unavailable)?;
            }
        }
        return Ok(file);
    }
    Err(failed())
}

/// Logs a condition once until it changes.
#[derive(Default)]
struct Condition(Option<String>);

impl Condition {
    fn failing(&mut self, failure: &Failure) {
        let failure = failure.to_string();
        if self.0.as_ref() != Some(&failure) {
            tracing::warn!(condition = "microvm_host_waiting", %failure, "microVMs are unavailable on this node");
            self.0 = Some(failure);
        }
    }

    fn working(&mut self) {
        if self.0.take().is_some() {
            tracing::info!(
                condition = "microvm_host_ready",
                "microVMs are available again"
            );
        }
    }
}

impl super::microvm::Host {
    pub(crate) async fn run(self) -> Result<(), Failure> {
        if !rustix::process::geteuid().is_root() {
            return Err(local("microvm_host_requires_root"));
        }
        let settings = Settings::read(&self.config)?;
        let (subject, _) = MemberState::read(&self.state_dir)?
            .ok_or_else(|| local("microvm_host_enrolment_missing"))?
            .local_identity()?;
        private_file::private_state_dir(&settings.root).map_err(engine_unavailable)?;
        let owner = File::create(settings.root.join("owner.lock")).map_err(engine_unavailable)?;
        owner
            .try_lock()
            .map_err(|_| local("microvm_host_already_running"))?;
        let mut condition = Condition::default();
        loop {
            let ready = if Path::new("/dev/kvm").exists() {
                settings.install_engine().await
            } else {
                Err(local("microvm_host_kvm_missing"))
            };
            match ready {
                Ok(()) => break,
                Err(error) => condition.failing(&error),
            }
            tokio::time::sleep(RETRY).await;
        }
        let runtime = Arc::new(settings.runtime(subject)?);
        let images = runtime.images();
        Worker {
            state_dir: self.state_dir,
            subject,
            settings,
            images,
            runtime,
            condition,
        }
        .run()
        .await
    }
}

struct Worker {
    state_dir: PathBuf,
    subject: SubjectId,
    settings: Settings,
    images: BTreeSet<EphemeralImage>,
    runtime: Arc<LinuxMicroVm>,
    condition: Condition,
}

/// One step of one lease, and what to report about it.
type Step = (Uuid, Option<Report>);

impl Worker {
    async fn run(mut self) -> Result<(), Failure> {
        let mut steps = tokio::task::JoinSet::<Step>::new();
        let mut busy = BTreeSet::new();
        let mut reports = BTreeMap::<Uuid, Report>::new();
        let mut held = 0;
        loop {
            let full = held >= self.settings.max_microvms as usize;
            let capacity = match self.runtime.probe() {
                Ok(_) if full => None,
                Ok(_) => Some(self.settings.capacity(&self.images)),
                Err(_) => {
                    self.condition.failing(&local("microvm_host_kvm_missing"));
                    None
                }
            };
            let poll = Poll {
                capacity,
                reports: reports.values().take(MAX_REPORTS).copied().collect(),
            };
            let sent = poll.reports.clone();
            // The lease deadlines in the answer count from this sample.
            let sampled = self.runtime.clock_sample().map_err(engine_unavailable)?;
            let mut pause = IDLE;
            match tokio::time::timeout(DEADLINE, exchange(&self.state_dir, self.subject, poll))
                .await
                .unwrap_or(Err(Failure::Network))
            {
                Ok(mut answer) => {
                    self.join_agents(std::mem::take(&mut answer.agents));
                    if self.runtime.probe().is_ok() {
                        self.condition.working();
                    }
                    for report in sent {
                        reports.remove(&report.lease_id);
                    }
                    held = answer.leases.len();
                    if answer
                        .leases
                        .iter()
                        .any(|request| request.state != EphemeralState::Ready)
                    {
                        pause = BUSY;
                    }
                    self.start_steps(answer, sampled, &mut steps, &mut busy);
                }
                Err(error) => self.condition.failing(&error),
            }
            let next = Instant::now() + pause;
            // A finished step with something to report is worth a poll now.
            while let Ok(Some(done)) = tokio::time::timeout_at(next, async {
                match steps.join_next().await {
                    Some(done) => Some(done),
                    None => std::future::pending().await,
                }
            })
            .await
            {
                let (lease, report) = done.map_err(engine_unavailable)?;
                busy.remove(&lease);
                if let Some(report) = report {
                    reports.insert(lease, report);
                    break;
                }
            }
        }
    }

    /// Join connections that control asked for to the agents in the guests.
    fn join_agents(&self, asked: Vec<AgentRequest>) {
        for request in asked {
            let runtime = Arc::clone(&self.runtime);
            let state_dir = self.state_dir.clone();
            let subject = self.subject;
            tokio::spawn(async move {
                let opened = async {
                    let agent = tokio::task::spawn_blocking(move || {
                        runtime.connect_agent(request.lease_id)
                    })
                    .await
                    .map_err(engine_unavailable)?
                    .map_err(guest_unreachable)?;
                    agent.set_nonblocking(true).map_err(guest_unreachable)?;
                    let agent =
                        tokio::net::UnixStream::from_std(agent).map_err(guest_unreachable)?;
                    let control = open_agent_channel(&state_dir, subject, request.ticket).await?;
                    Ok::<_, Failure>((agent, control))
                };
                match tokio::time::timeout(DEADLINE, opened)
                    .await
                    .unwrap_or(Err(Failure::Network))
                {
                    // It ends when either side closes, at the latest with the
                    // guest.
                    Ok((mut agent, mut control)) => {
                        let _ = tokio::io::copy_bidirectional(&mut agent, &mut control).await;
                    }
                    Err(error) => {
                        tracing::warn!(condition = "microvm_host_agent_unreachable", lease = %request.lease_id, %error, "control could not reach a microVM");
                    }
                }
            });
        }
    }

    fn start_steps(
        &self,
        Leases { at, leases, .. }: Leases,
        sampled: ContinuousInstant,
        steps: &mut tokio::task::JoinSet<Step>,
        busy: &mut BTreeSet<Uuid>,
    ) {
        let held: BTreeSet<_> = leases
            .iter()
            .filter_map(|request| Some(request.lease?.id))
            .collect();
        // List these before any step below adds a lease that is newer than
        // this answer.
        let ended = self.runtime.leases().unwrap_or_else(|error| {
            tracing::warn!(
                condition = "microvm_host_sweep_failed",
                ?error,
                "could not list the microVMs on this node"
            );
            Vec::new()
        });
        for lease in ended.into_iter().filter(|lease| !held.contains(lease)) {
            if busy.insert(lease) {
                let runtime = Arc::clone(&self.runtime);
                steps.spawn_blocking(move || {
                    if let Err(error) = runtime.forget(lease) {
                        tracing::warn!(condition = "microvm_host_sweep_failed", %lease, ?error, "could not remove a microVM without a lease");
                    }
                    (lease, None)
                });
            }
        }
        for request in leases {
            let Some(lease) = request.lease else { continue };
            if busy.insert(lease.id) {
                let runtime = Arc::clone(&self.runtime);
                steps.spawn_blocking(move || {
                    let outcome = step(&runtime, &request, at, sampled);
                    let report = outcome.map(|outcome| Report {
                        project: request.project,
                        request_id: request.id,
                        generation: request.generation,
                        lease_id: lease.id,
                        outcome,
                    });
                    (lease.id, report)
                });
            }
        }
    }
}

fn step(
    runtime: &LinuxMicroVm,
    request: &EphemeralRequest,
    at: canaveral_domain::Timestamp,
    sampled: ContinuousInstant,
) -> Option<LeaseOutcome> {
    let admitted = request.state == EphemeralState::Admitted;
    match runtime.reconcile(request, at, sampled) {
        Ok(LeaseProgress::Ready { .. }) => admitted.then_some(LeaseOutcome::Ready),
        Ok(LeaseProgress::Failed) => Some(LeaseOutcome::Failed),
        Ok(LeaseProgress::Removed) => Some(LeaseOutcome::Removed),
        Ok(LeaseProgress::Pending) => None,
        // These come before anything is created for the lease.
        Err(error @ (LeaseError::Media(_) | LeaseError::EngineUnavailable)) if admitted => {
            tracing::warn!(condition = "microvm_host_request_refused", request = %request.id, ?error, "this node cannot run the requested microVM");
            Some(LeaseOutcome::Failed)
        }
        Err(error) => {
            tracing::warn!(condition = "microvm_host_step_failed", request = %request.id, ?error, "a microVM step failed and is retried");
            None
        }
    }
}

async fn open_agent_channel(
    state_dir: &Path,
    expected: SubjectId,
    ticket: Uuid,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, Failure> {
    let state = MemberState::read(state_dir)?.ok_or_else(crypto_error)?;
    let mut stream = member::connect_as(&state, expected).await?;
    let request = Request::MicroVmAgentV1 { ticket };
    write_frame(&mut stream, &request, REQUEST_LIMIT).await?;
    match read_frame(&mut stream, REPLY_LIMIT).await? {
        Reply::MicroVmAgentV1 {} => Ok(stream),
        Reply::Rejected { code } => Err(Failure::Api(code)),
        _ => Err(crypto_error()),
    }
}

/// Poll control over the node's own certificate.
async fn exchange(state_dir: &Path, expected: SubjectId, poll: Poll) -> Result<Leases, Failure> {
    let state = MemberState::read(state_dir)?.ok_or_else(crypto_error)?;
    let mut stream = member::connect_as(&state, expected).await?;
    write_frame(&mut stream, &Request::MicroVmV1 { poll }, REQUEST_LIMIT).await?;
    match read_frame(&mut stream, REPLY_BYTES).await? {
        Reply::MicroVmV1 { leases } => Ok(leases),
        Reply::Rejected { code } => Err(Failure::Api(code)),
        _ => Err(crypto_error()),
    }
}
