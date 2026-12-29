//! The process that runs microVMs on an enrolled Linux worker. It is separate
//! from the daemon, so a restart of either leaves running microVMs alone. Each
//! microVM's own watchdog ends it at its deadline whatever happens here.

use super::{
    member::MemberState,
    microvm::{
        exchange, Capacity, LeaseOutcome, Leases, Poll, Report, MAX_IMAGES, MAX_IMAGE_NAME,
        MAX_REPORTS,
    },
    microvm_agents::AgentRequest,
    *,
};
use canaveral_domain::{EphemeralImage, EphemeralRequest, EphemeralState};
use canaverald::compute::microvm::{
    host::{self, HostError},
    ContinuousInstant, InstallationImage, LeaseError, LeaseProgress, LinuxMicroVm,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::PathBuf,
};
use tokio::time::Instant;

/// How often the node asks for its leases, and how often while one changes.
const IDLE: Duration = Duration::from_secs(1);
const BUSY: Duration = Duration::from_millis(250);
/// How long to wait before looking again for KVM or the engine.
const RETRY: Duration = Duration::from_secs(60);
/// How many connections to agents the node opens at a time. Control takes few
/// handshakes from one address.
const CONNECTS: usize = 2;
const RECONNECT: Duration = Duration::from_millis(250);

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
                if image.name.is_empty()
                    || image.name.len() > MAX_IMAGE_NAME
                    || !names.insert((image.project, &image.name))
                {
                    return Err(local("microvm_host_image_name_invalid"));
                }
                host::image(image.project, image.name.clone(), &image.directory)
                    .map_err(host_failure)
            })
            .collect()
    }

    fn host(&self, installation: Uuid) -> Result<host::Host, Failure> {
        let last = self
            .max_microvms
            .checked_sub(1)
            .and_then(|others| self.first_user_id.checked_add(others))
            .ok_or_else(|| local("microvm_host_user_range_invalid"))?;
        Ok(host::Host {
            installation,
            root: self.root.clone(),
            cgroup: self.cgroup.clone(),
            vcpus: self.vcpus,
            memory_mib: self.memory_mib,
            users: self.first_user_id..=last,
        })
    }

    fn capacity(&self, images: &BTreeSet<EphemeralImage>) -> Capacity {
        Capacity {
            vcpus: self.vcpus,
            memory_mib: self.memory_mib,
            images: images.clone(),
        }
    }
}

fn host_failure(error: HostError) -> Failure {
    if let HostError::Engine(error) = &error {
        tracing::error!(?error, "microVM engine unavailable");
    }
    local(error.condition())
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
        let (_, subject) = enrolled(&self.state_dir)?;
        private_file::private_state_dir(&settings.root).map_err(engine_unavailable)?;
        let owner = File::create(settings.root.join("owner.lock")).map_err(engine_unavailable)?;
        owner
            .try_lock()
            .map_err(|_| local("microvm_host_already_running"))?;
        let host = settings.host(subject.installation_id)?;
        let mut condition = Condition::default();
        loop {
            let ready = if Path::new("/dev/kvm").exists() {
                host.install_engine(settings.engine_archive.as_deref())
                    .await
                    .map_err(host_failure)
            } else {
                Err(local("microvm_host_kvm_missing"))
            };
            match ready {
                Ok(new) => {
                    if new {
                        tracing::info!(
                            condition = "microvm_host_engine_installed",
                            "installed the pinned microVM engine"
                        );
                    }
                    break;
                }
                Err(error) => condition.failing(&error),
            }
            tokio::time::sleep(RETRY).await;
        }
        let runtime = host
            .open(subject.actor(), settings.installation_images()?)
            .map_err(host_failure)?;
        let runtime = Arc::new(runtime);
        let images = runtime.images();
        Worker {
            state_dir: self.state_dir,
            subject,
            settings,
            images,
            runtime,
            condition,
            connects: Arc::new(tokio::sync::Semaphore::new(CONNECTS)),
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
    connects: Arc<tokio::sync::Semaphore>,
}

/// One step of one lease, and what to report about it.
type Step = (Uuid, Option<Report>);

/// Wait for the next poll. A finished step with something to report is worth
/// one now, unless control just answered the same report: it may refuse one.
async fn wait_for_news(
    steps: &mut tokio::task::JoinSet<Step>,
    busy: &mut BTreeSet<Uuid>,
    reports: &mut BTreeMap<Uuid, Report>,
    answered: &[Report],
    next: Instant,
) -> Result<(), Failure> {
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
            if !answered.contains(&report) {
                break;
            }
        }
    }
    Ok(())
}

async fn poll_with_startup(
    poll: Poll,
    mut send: impl AsyncFnMut(Poll) -> Result<Leases, Failure>,
) -> Result<(Leases, bool), Failure> {
    if !poll
        .reports
        .iter()
        .any(|report| report.startup_millis.is_some())
    {
        return send(poll).await.map(|answer| (answer, true));
    }
    match send(poll.clone()).await {
        Ok(answer) => Ok((answer, true)),
        Err(_) => {
            // Earlier control rejects reports with fields it cannot read.
            let mut plain = poll;
            for report in &mut plain.reports {
                report.startup_millis = None;
                report.admitted_at = None;
            }
            send(plain).await.map(|answer| (answer, false))
        }
    }
}

fn still_needs_startup(report: &Report, leases: &[EphemeralRequest]) -> bool {
    report.startup_millis.is_some()
        && leases.iter().any(|request| {
            request.id == report.request_id
                && request.generation == report.generation
                && matches!(
                    request.state,
                    EphemeralState::Admitted | EphemeralState::Ready
                )
                && request.lease.is_some_and(|lease| {
                    lease.id == report.lease_id
                        && Some(lease.admitted_at) == report.admitted_at
                        && (request.state == EphemeralState::Admitted
                            || lease.startup_millis.is_none())
                })
        })
}

impl Worker {
    async fn run(mut self) -> Result<(), Failure> {
        let mut steps = tokio::task::JoinSet::<Step>::new();
        let mut busy = BTreeSet::new();
        let mut reports = BTreeMap::<Uuid, Report>::new();
        let mut measurements = BTreeMap::<Uuid, Report>::new();
        let mut held = 0;
        loop {
            let full = held >= self.settings.max_microvms as usize;
            let capacity = match self.runtime.probe() {
                // A full node still starts what it paused.
                Ok(_) if full => Some(self.settings.capacity(&BTreeSet::new())),
                Ok(_) => Some(self.settings.capacity(&self.images)),
                Err(_) => {
                    self.condition.failing(&local("microvm_host_kvm_missing"));
                    None
                }
            };
            let poll = Poll {
                capacity,
                reports: reports
                    .values()
                    .chain(
                        measurements
                            .values()
                            .filter(|report| !reports.contains_key(&report.lease_id)),
                    )
                    .take(MAX_REPORTS)
                    .copied()
                    .collect(),
            };
            let sent = poll.reports.clone();
            let member = enrolled(&self.state_dir);
            // Everything here belongs to the node this process started for.
            if matches!(&member, Ok((_, subject)) if *subject != self.subject) {
                return Err(local("microvm_host_node_changed"));
            }
            // The lease deadlines in the answer count from this sample.
            let sampled = self.runtime.clock_sample().map_err(engine_unavailable)?;
            let mut pause = IDLE;
            let mut answered = Vec::new();
            let answer = match member {
                Ok(member) => {
                    poll_with_startup(poll, async |poll| {
                        tokio::time::timeout(
                            DEADLINE,
                            exchange(Ok(member.clone()), Request::MicroVmV1 { poll }),
                        )
                        .await
                        .unwrap_or(Err(Failure::Network))
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            match answer {
                Ok((mut answer, took_measurements)) => {
                    self.join_agents(std::mem::take(&mut answer.agents));
                    if self.runtime.probe().is_ok() {
                        self.condition.working();
                    }
                    measurements.retain(|_, report| still_needs_startup(report, &answer.leases));
                    for report in &sent {
                        reports.remove(&report.lease_id);
                        measurements.remove(&report.lease_id);
                        if !took_measurements && still_needs_startup(report, &answer.leases) {
                            measurements.insert(report.lease_id, *report);
                        }
                    }
                    answered = sent;
                    held = answer.leases.len();
                    if answer.leases.iter().any(|request| {
                        request.state != EphemeralState::Ready && !request.state.paused()
                    }) {
                        pause = BUSY;
                    }
                    self.start_steps(answer, sampled, &mut steps, &mut busy);
                }
                Err(error) => self.condition.failing(&error),
            }
            let next = Instant::now() + pause;
            wait_for_news(&mut steps, &mut busy, &mut reports, &answered, next).await?;
        }
    }

    /// Join connections that control asked for to the agents in the guests.
    fn join_agents(&self, asked: Vec<AgentRequest>) {
        for request in asked {
            let runtime = Arc::clone(&self.runtime);
            let state_dir = self.state_dir.clone();
            let subject = self.subject;
            let connects = Arc::clone(&self.connects);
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
                    let _turn = connects.acquire().await.map_err(engine_unavailable)?;
                    loop {
                        match open_agent_channel(&state_dir, subject, request.ticket).await {
                            Ok(control) => break Ok((agent, control)),
                            // Nobody waits for it any more.
                            Err(error @ Failure::Api(ErrorCode::NotFound)) => break Err(error),
                            Err(_) => tokio::time::sleep(RECONNECT).await,
                        }
                    }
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
                    let report = step(&runtime, &request, at, sampled);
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
) -> Option<Report> {
    let lease = request.lease?;
    let admitted = request.state == EphemeralState::Admitted;
    let mut startup_millis = None;
    let outcome = match runtime.reconcile(request, at, sampled) {
        Ok(LeaseProgress::Ready { startup }) if admitted => {
            startup_millis = u64::try_from(startup.as_millis()).ok();
            Some(LeaseOutcome::Ready)
        }
        Ok(LeaseProgress::Ready { .. }) => None,
        Ok(LeaseProgress::Failed) => Some(LeaseOutcome::Failed),
        Ok(LeaseProgress::Removed) => Some(LeaseOutcome::Removed),
        Ok(LeaseProgress::Kept) => (!request.state.paused()).then_some(LeaseOutcome::Paused),
        Ok(LeaseProgress::Lost) => {
            if request.state.paused() {
                return None;
            }
            tracing::warn!(condition = "microvm_host_files_missing", request = %request.id, "this node does not find the disk of a paused microVM");
            Some(LeaseOutcome::PausedWithoutFiles)
        }
        Ok(LeaseProgress::Pending) => None,
        // Nothing of the lease is on this host after these.
        Err(
            error @ (LeaseError::Media(_)
            | LeaseError::EngineUnavailable
            | LeaseError::Unstartable(_)),
        ) if admitted => {
            tracing::warn!(condition = "microvm_host_request_refused", request = %request.id, ?error, "this node cannot run the requested microVM");
            Some(LeaseOutcome::Failed)
        }
        Err(error) => {
            tracing::warn!(condition = "microvm_host_step_failed", request = %request.id, ?error, "a microVM step failed and is retried");
            None
        }
    }?;
    Some(Report {
        project: request.project,
        request_id: request.id,
        generation: request.generation,
        lease_id: lease.id,
        outcome,
        startup_millis,
        admitted_at: startup_millis.map(|_| lease.admitted_at),
    })
}

async fn open_agent_channel(
    state_dir: &Path,
    expected: SubjectId,
    ticket: Uuid,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, Failure> {
    let (state, _) = enrolled(state_dir)?;
    let mut stream = member::connect_as(&state, expected).await?;
    let request = Request::MicroVmAgentV1 { ticket };
    write_frame(&mut stream, &request, REQUEST_LIMIT).await?;
    match read_frame(&mut stream, REPLY_LIMIT).await? {
        Reply::MicroVmAgentV1 {} => Ok(stream),
        Reply::Rejected { code } => Err(Failure::Api(code)),
        _ => Err(crypto_error()),
    }
}

/// The node enrolled in `state_dir`. The daemon usually runs under an account
/// of its own, and its files belong to the same account as the directory.
fn enrolled(state_dir: &Path) -> Result<(MemberState, SubjectId), Failure> {
    use std::os::unix::fs::MetadataExt;
    let missing = || local("microvm_host_enrolment_missing");
    let account = std::fs::metadata(state_dir).map_err(|_| missing())?.uid();
    let state = MemberState::read_from(state_dir, account)?.ok_or_else(missing)?;
    let (subject, _) = state.local_identity()?;
    Ok((state, subject))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_ready_poll_retries_without_its_measurement_then_offers_it_again() {
        let report = Report {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            },
            request_id: Uuid::from_u128(3),
            generation: 1,
            lease_id: Uuid::from_u128(4),
            outcome: LeaseOutcome::Ready,
            startup_millis: Some(412),
            admitted_at: Some(10),
        };
        let poll = Poll {
            capacity: None,
            reports: vec![report],
        };
        let mut sent = Vec::new();
        let reply = || Leases {
            at: 11,
            leases: vec![],
            agents: vec![],
        };
        for error in [Failure::Api(ErrorCode::InvalidRequest), Failure::Network] {
            let mut first_error = Some(error);
            let (_, took_measurements) = poll_with_startup(poll.clone(), async |poll| {
                sent.push(poll.reports[0]);
                first_error.take().map_or_else(|| Ok(reply()), Err)
            })
            .await
            .unwrap();
            assert!(!took_measurements);
        }
        let (_, took_measurements) = poll_with_startup(poll, async |poll| {
            sent.push(poll.reports[0]);
            Ok(reply())
        })
        .await
        .unwrap();
        assert!(took_measurements);
        let plain = Report {
            startup_millis: None,
            admitted_at: None,
            ..report
        };
        assert_eq!(sent, [report, plain, report, plain, report]);
        let old_wire = serde_json::to_value(plain).unwrap();
        assert!(old_wire.get("startupMillis").is_none());
        assert!(old_wire.get("admittedAt").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_that_control_refused_waits_for_the_next_poll() {
        let report = |outcome| Report {
            project: ProjectScope {
                organisation_id: Uuid::from_u128(1),
                project_id: Uuid::from_u128(2),
            },
            request_id: Uuid::from_u128(3),
            generation: 1,
            lease_id: Uuid::from_u128(4),
            outcome,
            startup_millis: None,
            admitted_at: None,
        };
        let paused = report(LeaseOutcome::Paused);
        for (answered, wait) in [
            (vec![], Duration::ZERO),
            (vec![report(LeaseOutcome::Ready)], Duration::ZERO),
            (vec![paused], IDLE),
        ] {
            let mut steps = tokio::task::JoinSet::<Step>::new();
            steps.spawn(async move { (paused.lease_id, Some(paused)) });
            let mut busy = BTreeSet::from([paused.lease_id]);
            let mut reports = BTreeMap::new();
            let from = Instant::now();
            let news = wait_for_news(&mut steps, &mut busy, &mut reports, &answered, from + IDLE);
            news.await.unwrap();
            assert_eq!(from.elapsed(), wait);
            // It goes along with the next poll in any case.
            assert_eq!(reports.get(&paused.lease_id), Some(&paused));
            assert!(busy.is_empty());
        }
    }
}
