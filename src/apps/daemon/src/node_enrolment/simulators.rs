//! iPhone and iPad simulators that a worker lends. The worker opens every
//! connection: it says which devices its owner lends, how much memory a new
//! one may take and what became of its leases. Control answers with every
//! lease the node still holds.
//!
//! Each simulator has a supervisor of its own that ends it at its deadline,
//! also while this daemon is down.

mod command;
mod host;
pub(super) mod line;

use super::{
    member::MemberState,
    microvm::{self, exchange, LeaseOutcome, Leases, Report, MAX_IMAGE_NAME, MAX_REPORTS},
    *,
};
use canaveral_domain::{
    EphemeralImage, EphemeralKind, EphemeralOffer, EphemeralState, NetworkAccess, Resources,
    WorkloadKind,
};
use canaverald::ephemeral_scheduler::Offers;
pub(crate) use command::Command;
use host::{Host, Settings};
use std::collections::{BTreeMap, BTreeSet};
use tokio::{task::JoinSet, time::Instant};

/// Keeps a poll within one request frame.
const MAX_DEVICES: usize = 256;
const MAX_ARCHITECTURE: usize = 32;

/// How often the worker asks for its leases, and how often while one changes.
const IDLE: Duration = Duration::from_secs(2);
const BUSY: Duration = Duration::from_millis(500);
/// How long a listing of the installed devices is trusted. A start checks its
/// own device again.
const LISTING: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Poll {
    pub(super) architecture: String,
    /// Every device the owner lends, also while none can start.
    pub(super) devices: BTreeSet<String>,
    /// The memory a new simulator may take now.
    pub(super) memory_mib: u64,
    pub(super) reports: Vec<Report>,
}

/// Answer one poll of an authenticated node.
pub(super) async fn answer(
    store: &canaveral_store::SqliteStore,
    signal: Option<&canaverald::ChangeSignal>,
    offers: &Offers,
    controller: NodeActor,
    node: NodeActor,
    poll: Poll,
) -> Result<Leases, Failure> {
    if poll.devices.len() > MAX_DEVICES
        || poll.architecture.len() > MAX_ARCHITECTURE
        || poll.devices.iter().any(|name| name.len() > MAX_IMAGE_NAME)
    {
        return Err(Failure::Api(ErrorCode::InvalidRequest));
    }
    microvm::commit(store, signal, node, poll.reports).await?;
    // The last offer must not be used while this one is made: a lease that is
    // admitted now takes memory that the worker counted as free.
    offers.spend(node.node_id);
    let leases = microvm::held(store, controller, node).await?;
    let starting = leases
        .leases
        .iter()
        .any(|request| request.state == EphemeralState::Admitted);
    if poll.devices.is_empty() {
        offers.withdraw(node.node_id);
    } else {
        let free = if starting { 0 } else { poll.memory_mib };
        offers.record(offer(node, poll.architecture, poll.devices, free));
    }
    Ok(leases)
}

fn offer(
    node: NodeActor,
    architecture: String,
    devices: BTreeSet<String>,
    memory_mib: u64,
) -> EphemeralOffer {
    EphemeralOffer {
        node,
        kind: EphemeralKind::MobileDevice,
        workload_kind: WorkloadKind::IosSimulator,
        // A simulator uses the Mac's own network. A request has to say so, and
        // a project that may not use the internet gets none.
        access: [NetworkAccess::Internet].into(),
        largest: Resources {
            memory_bytes: memory_mib.saturating_mul(1 << 20),
            // The node's budgets bound these.
            cpu_millicores: u64::MAX,
            disk_bytes: u64::MAX,
            gpu_memory_bytes: 0,
        },
        images: devices
            .into_iter()
            .map(|name| EphemeralImage {
                project: None,
                name,
                architecture: architecture.clone(),
            })
            .collect(),
    }
}

/// Lends simulators for as long as this worker runs. Does nothing until the
/// Mac's owner has turned them on once.
pub(super) async fn drive(state_dir: &Path, subject: SubjectId) {
    if !cfg!(target_os = "macos") {
        return std::future::pending().await;
    }
    let mut worker = Worker {
        state_dir,
        subject,
        host: None,
        listed: None,
        steps: JoinSet::new(),
        busy: BTreeSet::new(),
        lines: BTreeMap::new(),
        reports: BTreeMap::new(),
        failing: None,
    };
    loop {
        if let Err(error) = worker.turn().await {
            worker.failing(&error.to_string());
            tokio::time::sleep(IDLE).await;
        }
    }
}

/// One step of one lease, and what to report about it.
type Step = (Uuid, Option<Report>);
/// The devices this Mac lends, or none and the reason.
type Listing = (BTreeSet<String>, Option<String>);

/// Ends its line when it goes.
struct Line(tokio::task::AbortHandle);

impl Drop for Line {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Worker<'a> {
    state_dir: &'a Path,
    subject: SubjectId,
    host: Option<(Settings, Arc<Host>)>,
    listed: Option<(Instant, Listing)>,
    steps: JoinSet<Step>,
    busy: BTreeSet<Uuid>,
    /// The open line of each simulator that its borrower can use.
    lines: BTreeMap<Uuid, Line>,
    reports: BTreeMap<Uuid, Report>,
    failing: Option<String>,
}

impl Worker<'_> {
    async fn turn(&mut self) -> Result<(), Failure> {
        // Read each time, so that turning simulators off works at once.
        let Some(settings) = Settings::read(self.state_dir)? else {
            tokio::time::sleep(IDLE).await;
            return Ok(());
        };
        let host = self.host(settings)?;
        let (devices, problem) = self.devices(&host).await?;
        let measured = Arc::clone(&host);
        let memory_mib = blocking(move || measured.free_memory()).await?;
        let reports: Vec<_> = self.reports.values().take(MAX_REPORTS).copied().collect();
        let poll = Poll {
            architecture: std::env::consts::ARCH.into(),
            devices,
            memory_mib,
            reports: reports.clone(),
        };
        // The deadlines in the answer count from this sample.
        let sampled = host::continuous();
        let request = Request::SimulatorsV1 { poll };
        let state = MemberState::read(self.state_dir)?.ok_or_else(crypto_error)?;
        let member = Ok((state, self.subject));
        let answer = tokio::time::timeout(DEADLINE, exchange(member, request))
            .await
            .unwrap_or(Err(Failure::Network))?;
        if let Some(problem) = problem {
            self.failing(&problem);
        } else if self.failing.take().is_some() {
            tracing::info!(
                condition = "simulators_ready",
                "simulators are available again"
            );
        }
        for report in reports {
            self.reports.remove(&report.lease_id);
        }
        let settled = answer
            .leases
            .iter()
            .all(|request| request.state == EphemeralState::Ready);
        self.hold_lines(&host, &answer);
        self.start_steps(&host, answer, sampled);
        let next = Instant::now() + if settled { IDLE } else { BUSY };
        // A finished step with something to report is worth a poll now.
        while let Ok(done) = tokio::time::timeout_at(next, async {
            match self.steps.join_next().await {
                Some(done) => done,
                None => std::future::pending().await,
            }
        })
        .await
        {
            let (lease, report) = done.map_err(stopped)?;
            self.busy.remove(&lease);
            if let Some(report) = report {
                self.reports.insert(lease, report);
                break;
            }
        }
        Ok(())
    }

    /// The driver for the owner's current settings.
    fn host(&mut self, settings: Settings) -> Result<Arc<Host>, Failure> {
        if let Some((known, host)) = &self.host {
            if *known == settings {
                return Ok(Arc::clone(host));
            }
        }
        let host = Arc::new(Host::native(
            self.state_dir,
            self.subject.actor(),
            &settings,
        )?);
        self.listed = None;
        // Each line asks the driver of the settings it was opened under.
        self.lines.clear();
        self.host = Some((settings, Arc::clone(&host)));
        Ok(host)
    }

    /// What this Mac lends now. A listing that fails lends nothing, and the
    /// polls go on: leases that end still have to be cleaned up.
    async fn devices(&mut self, host: &Arc<Host>) -> Result<Listing, Failure> {
        if let Some((at, listing)) = &self.listed {
            if at.elapsed() < LISTING {
                return Ok(listing.clone());
            }
        }
        let host = Arc::clone(host);
        let listing = match blocking(move || host.devices()).await? {
            Ok(devices) => (devices, None),
            Err(error) => (BTreeSet::new(), Some(error.to_string())),
        };
        self.listed = Some((Instant::now(), listing.clone()));
        Ok(listing)
    }

    /// Keeps one line to control for every ready simulator, and for no other.
    fn hold_lines(&mut self, host: &Arc<Host>, answer: &Leases) {
        let ready: BTreeSet<_> = answer
            .leases
            .iter()
            .filter(|request| request.state == EphemeralState::Ready)
            .filter_map(|request| Some(request.lease?.id))
            .collect();
        self.lines.retain(|lease, _| ready.contains(lease));
        for lease in ready {
            self.lines.entry(lease).or_insert_with(|| {
                let line = line::hold(
                    self.state_dir.to_owned(),
                    self.subject,
                    Arc::clone(host),
                    lease,
                );
                Line(tokio::spawn(line).abort_handle())
            });
        }
    }

    fn start_steps(&mut self, host: &Arc<Host>, answer: Leases, sampled: Duration) {
        let Leases { at, leases } = answer;
        let held: BTreeSet<_> = leases
            .iter()
            .filter_map(|request| Some(request.lease?.id))
            .collect();
        // Listed before any step below starts a lease that is newer than this
        // answer.
        for lease in host.leases() {
            if !held.contains(&lease) && self.busy.insert(lease) {
                let host = Arc::clone(host);
                self.steps.spawn_blocking(move || {
                    host.forget(lease);
                    (lease, None)
                });
            }
        }
        for request in leases {
            let Some(lease) = request.lease else { continue };
            if self.busy.insert(lease.id) {
                let host = Arc::clone(host);
                self.steps.spawn_blocking(move || {
                    let outcome = host.step(&request, at, sampled);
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

    /// Logs a condition once until it changes.
    fn failing(&mut self, failure: &str) {
        if self.failing.as_deref() != Some(failure) {
            tracing::warn!(
                condition = "simulators_waiting",
                failure,
                "this Mac cannot lend simulators now"
            );
            self.failing = Some(failure.to_owned());
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work).await.map_err(stopped)
}

fn stopped(error: tokio::task::JoinError) -> Failure {
    tracing::error!(%error, "a simulator step stopped");
    local("simulator_step_stopped")
}

#[cfg(test)]
mod tests;
