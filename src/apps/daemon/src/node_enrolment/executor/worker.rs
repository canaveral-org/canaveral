use super::{liveness, project_endpoints, recovery, *};
use crate::host_runtime::RuntimeSource;
use canaveral_container::{self as containers, ContainerRuntime, registry};
use canaveral_domain::network::{HostProjectNetwork, disjoint_workload_range};
use canaveral_network as network;
use canaveral_supervisor::{self as ss, renewal as wire};
use canaveral_vm::{InstanceHandle, SupervisorToken, VmState};
use canaverald::compute::engine;
use canaverald::control_renewal::HostRenewalTrust;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    net::Ipv4Addr,
    num::NonZeroU64,
    os::unix::fs::PermissionsExt,
    sync::{Mutex, OnceLock},
};

mod clients;
mod driver;
mod images;
mod ingress;
mod internet;
mod machine;
mod models;
mod routed;
mod secrets;
mod takeover;
mod volumes;
use driver::{Engine, ExecutionDriver, Phase};
use member::host_trust::Identity;
use recovery::{ArmedDeadline, NaturalExit};
use socket::Served;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A launch milestone: `taken` when the worker takes a queued intent (with
/// how long it was queued), then `authorized`, `images_pulled`,
/// `images_ready`, `secrets_ready` when it has any, `created`, `network_attached` and `task_started`, each
/// with the milliseconds since it was taken.
const LAUNCH_PHASE: &str = "host_executor_launch_phase";
/// How an execution's end was reported: `exited` for a natural exit, which
/// control counts toward the restart back-off, `absent` for a proven stop
/// such as containment after an executor restart, which it does not, or
/// `refused` when nothing started.
const EXIT_CLASSIFIED: &str = "host_executor_exit_classified";

/// What each container gets for its secrets, and the folder of its AI model,
/// by its name.
type Inputs = (secrets::Mounts, models::Mounts);

/// The milestones of one launch.
struct LaunchClock {
    permit: u64,
    taken: std::time::Instant,
}

impl LaunchClock {
    fn take(queue: &Queue, work: PermanentWork) -> Self {
        let queued_ms = fs::metadata(queue.path(work, "intent"))
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|queued| queued.elapsed().ok())
            .map(|queued| u64::try_from(queued.as_millis()).unwrap_or(u64::MAX));
        tracing::info!(
            condition = LAUNCH_PHASE,
            permit = work.permit.id,
            phase = "taken",
            queued_ms,
            "container launch milestone"
        );
        Self {
            permit: work.permit.id,
            taken: std::time::Instant::now(),
        }
    }

    fn reached(&self, phase: &'static str) {
        tracing::info!(
            condition = LAUNCH_PHASE,
            permit = self.permit,
            phase,
            since_taken_ms = u64::try_from(self.taken.elapsed().as_millis()).unwrap_or(u64::MAX),
            "container launch milestone"
        );
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Settings {
    // Absent where the host asks control which organisation it serves.
    organisation: Option<Uuid>,
    // Absent on workers without a separately provisioned private root.
    volume_root: Option<PathBuf>,
    volume_mount: Option<volumes::Mount>,
    runtime_root: PathBuf,
    network_root: PathBuf,
    registry_staging: PathBuf,
    containerd_socket: PathBuf,
    containerd_version: Option<String>,
    cgroup_parent: PathBuf,
    /// Absent on hosts that were set up before the keeper existed.
    keeper_socket: Option<PathBuf>,
    cpu_millis: u32,
    memory_bytes: u64,
    process_limit: u32,
    image_root: PathBuf,
    image_cache_bytes: u64,
    image_bytes: u64,
    range: network::Range,
    routed_network: Option<routed::Settings>,
    /// Absent on hosts that run no virtual machines.
    virtual_machines: Option<machine::Settings>,
    #[serde(default)]
    ingress: bool,
    ctr: Option<Tool>,
    shim: Option<Tool>,
    runc: Option<Tool>,
    ip: Tool,
    nsenter: Tool,
    nft: Tool,
    conntrack: Tool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    path: PathBuf,
    sha256: String,
}

impl Settings {
    /// A volume moves over the cluster network, from one root to another.
    fn moves_volumes(&self) -> bool {
        self.routed_network.is_some() && self.volume_root.is_some()
    }

    fn cgroups(&self) -> containers::CgroupBudget {
        containers::CgroupBudget {
            parent: self.cgroup_parent.clone(),
            limits: containers::Limits {
                cpu_millis: self.cpu_millis,
                memory_bytes: self.memory_bytes,
                processes: self.process_limit,
            },
        }
    }

    /// Ends every container that no keeper holds.
    fn contain(
        &self,
        left: &[containers::keeper::Registration],
    ) -> Result<containers::ExitCutoffs, Failure> {
        let missing = |error: std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
        // Nothing ran in this boot where nothing made the group.
        if self.cgroup_parent.symlink_metadata().is_err_and(missing) {
            return Ok(containers::ExitCutoffs::default());
        }
        self.cgroups()
            .contain_on_restart(&takeover::groups(left))
            .map_err(|_| local("host_executor_restart_containment_unconfirmed"))
    }

    /// The process that ends this host's containers when this one cannot.
    fn keeper(&self) -> Result<Option<Arc<containers::keeper::Client>>, Failure> {
        let Some(socket) = &self.keeper_socket else {
            tracing::warn!(
                condition = "host_executor_without_keeper",
                "no keeper is configured; containers outlive an executor that stops for good"
            );
            return Ok(None);
        };
        containers::keeper::Client::open(socket.clone())
            .map(|keeper| Some(Arc::new(keeper)))
            .map_err(|failure| {
                tracing::error!(
                    condition = "host_executor_keeper_unavailable",
                    ?failure,
                    "the keeper does not answer; no container can start"
                );
                local("host_executor_keeper_unavailable")
            })
    }

    fn container_config_from(
        &self,
        source: &RuntimeSource,
    ) -> Result<containers::ContainerdConfig, Failure> {
        let organisation = self
            .organisation
            .ok_or_else(|| local("host_executor_organisation_unknown"))?;
        let organisation = containers::Id::try_from(organisation).map_err(engine_unavailable)?;
        // Settings that name every tool can have any folder here.
        let state = || {
            self.runtime_root
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| local("host_executor_container_state_unavailable"))
        };
        let files = |error: std::io::Error| Failure::Startup(format!("its files: {error}"));
        let configured = (
            source,
            &self.containerd_version,
            &self.ctr,
            &self.shim,
            &self.runc,
        );
        let (version, ctr, shim, runc) =
            if let (RuntimeSource::Managed, Some(version), Some(ctr), Some(shim), Some(runc)) =
                configured
            {
                (
                    version.clone(),
                    ctr.container()?,
                    shim.container()?,
                    runc.container()?,
                )
            } else {
                let state = state()?;
                let runtime = source
                    .installed_containers(state)
                    .and_then(|runtime| runtime.ok_or(std::io::ErrorKind::NotFound.into()))
                    .map_err(files)?;
                let [ctr, shim, runc] =
                    crate::host_runtime::container_programs(state, &runtime).map_err(files)?;
                let tool = |(path, sha256)| Tool { path, sha256 }.container();
                (
                    runtime.version().to_owned(),
                    tool(ctr)?,
                    tool(shim)?,
                    tool(runc)?,
                )
            };
        // The settings are written before the runtime made its image storage
        // where that comes later than this executor.
        let (cache, image) = if self.image_cache_bytes == 0 {
            let bytes = fs::metadata(state()?.join("cache.ext4"))
                .map_err(files)?
                .len();
            (bytes, bytes / 2)
        } else {
            (self.image_cache_bytes, self.image_bytes)
        };
        Ok(containers::ContainerdConfig {
            organisation,
            supervisor_key: None,
            cgroups: self.cgroups(),
            image_disk: containers::ImageDiskBudget {
                root: self.image_root.clone(),
                max_cache_bytes: cache,
                max_image_bytes: image,
            },
            socket: self.containerd_socket.clone(),
            version,
            ctr,
            shim,
            runc,
            system_calls: |plugin| server(plugin).map_or(&[], |server| server.system_calls),
        })
    }

    fn container_runtime(&self) -> Result<containers::Runtime, Failure> {
        containers::Runtime::open(
            &self.runtime_root,
            self.container_config_from(&RuntimeSource::read().map_err(engine_unavailable)?)?,
            &container_floors(),
        )
        .map_err(|_| local("host_executor_containerd_unavailable"))
    }
}

impl ClearNamespace {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        let mut settings: Settings =
            load(&self.config)?.ok_or_else(|| local("host_executor_configuration_missing"))?;
        let _owner = own_queue(&self.queue)?;
        settings.organisation = organisation::known(&self.queue, settings.organisation)?;
        let mut runtime = settings.container_runtime()?;
        let previous = self.previous_journal;
        match runtime
            .clear_foreign_namespace(previous)
            .map_err(engine_unavailable)?
        {
            Ok(images) => {
                tracing::info!(
                    condition = "host_executor_namespace_cleared",
                    %previous,
                    images,
                    "removed the container namespace a previous executor journal left behind"
                );
                Ok(serde_json::json!({"previousJournal": previous, "imagesRemoved": images}))
            }
            Err(refusal) => {
                let condition = clear_refusal_condition(&refusal);
                tracing::warn!(
                    condition,
                    %previous,
                    ?refusal,
                    "refused to clear the container namespace; nothing was deleted"
                );
                Err(local(condition))
            }
        }
    }
}

impl Check {
    pub(crate) async fn run(self) -> Result<serde_json::Value, Failure> {
        let settings: Settings =
            load(&self.config)?.ok_or_else(|| local("host_executor_configuration_missing"))?;
        self.ask(settings.organisation).await
    }

    pub(super) async fn ask(self, configured: Option<Uuid>) -> Result<serde_json::Value, Failure> {
        let end = tokio::time::Instant::now() + Duration::from_secs(self.within);
        loop {
            let left = end.saturating_duration_since(tokio::time::Instant::now());
            // The executor opens its socket only once it knows this.
            if organisation::known(&self.queue, configured)?.is_some() {
                return if socket::is_ready(self.socket, left).await {
                    Ok(serde_json::json!({"ready": true}))
                } else {
                    Err(local("host_executor_not_ready"))
                };
            }
            // It can come to know it meanwhile, and waits no longer.
            if socket::is_waiting(&self.socket, left.min(Duration::from_secs(3))).await {
                // It can have ended just after it showed that it waits.
                if organisation::known(&self.queue, configured)?.is_some() {
                    continue;
                }
                return Ok(serde_json::json!({"ready": false, "waitsFor": "organisation"}));
            }
            if left.is_zero() {
                return Err(local("host_executor_not_waiting"));
            }
        }
    }
}

impl Tool {
    fn container(&self) -> Result<containers::VerifiedTool, Failure> {
        containers::VerifiedTool::new(self.path.clone(), self.sha256.clone())
            .map_err(|_| local("host_executor_container_tool_unverified"))
    }

    fn network(&self) -> Result<network::Tool, Failure> {
        let bytes = self.sha256.as_bytes();
        let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
        let mut digest = [0; 32];
        if bytes.len() != 64 {
            return Err(local("host_executor_network_tool_unverified"));
        }
        for (pair, output) in bytes.as_chunks::<2>().0.iter().zip(&mut digest) {
            let high =
                digit(pair[0]).ok_or_else(|| local("host_executor_network_tool_unverified"))?;
            let low =
                digit(pair[1]).ok_or_else(|| local("host_executor_network_tool_unverified"))?;
            *output = high << 4 | low;
        }
        network::Tool::new(self.path.clone(), digest)
            .map_err(|_| local("host_executor_network_tool_unverified"))
    }
}

struct Anonymous;
impl registry::RegistryCredentials for Anonymous {
    fn bearer_login(
        &self,
        _: registry::RegistryProject,
        _: &str,
        _: &str,
        _: &url::Url,
    ) -> Result<Option<registry::RegistryLogin>, registry::PullError> {
        Ok(None)
    }
}

type Cut = recovery::Cut<network::AttachmentHandle>;

/// A renewal submitted off the supervision loop: the reply, if any, and the
/// heartbeat worker handed back for the next one.
type RenewalThread =
    std::thread::JoinHandle<Option<(Option<wire::VerifiedEnvelope>, member::HeartbeatWorker)>>;

/// A fence-floor read on a thread of its own; `None` if it panicked.
type FloorRead = std::thread::JoinHandle<Option<Result<Vec<Uuid>, Failure>>>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FenceFloor {
    subject: SubjectId,
    fenced: BTreeSet<network::AssignmentId>,
}

/// Together longer than the five seconds in which control counts requests,
/// and shorter than the eight in which a start needs its authority.
const RATE_LIMIT_RETRIES: u32 = 11;
const RATE_LIMIT_PAUSE: Duration = Duration::from_millis(500);

#[derive(Clone)]
struct Host {
    state_dir: PathBuf,
    config: PathBuf,
    status_directory: Option<PathBuf>,
    identity: member::host_trust::Identity,
    offers: Arc<Offers>,
    queue: Queue,
    source: Arc<RuntimeSource>,
    /// Empty until this host could open its container runtime.
    containers: Arc<OnceLock<ContainerHost>>,
    /// Empty until the keeper has answered. Only containers need it.
    keeper: Arc<OnceLock<Option<Arc<containers::keeper::Client>>>>,
    contained: Arc<Mutex<Contained>>,
    writers: Option<Arc<canaverald::member_volumes::ServiceWriters>>,
    /// Empty while this host cannot run virtual machines.
    machines: Arc<OnceLock<machine::Machines>>,
    /// Empty until this host opened its machines, or had one to end.
    machine_ends: Arc<MachineEnds>,
    /// Executions cleaned up since the volume worker last looked.
    containers_ended: Arc<AtomicUsize>,
    network: Arc<Mutex<Networks>>,
    /// Serves project DNS on a thread of its own; it never takes `network`.
    dns: network::DnsServer,
    publications: Arc<Mutex<BTreeMap<Uuid, Publication>>>,
    project_reads: Arc<Mutex<project_endpoints::Projects>>,
    project_exchange: Arc<project_endpoints::Exchange>,
    mesh_prefixes: routed::Installed,
    internet: Arc<internet::Access>,
    settings: Arc<Settings>,
    io: Arc<tokio::runtime::Runtime>,
    #[cfg(all(test, feature = "native-host-fixture"))]
    registry_ca: Option<Vec<u8>>,
    #[cfg(all(test, feature = "native-host-fixture"))]
    fixture_control: Option<Arc<FixtureControl>>,
}

/// What ended because an earlier executor left it, and when that was done.
#[derive(Default)]
struct Contained {
    /// Whether nothing is left that no keeper holds.
    confirmed: bool,
    cutoffs: containers::ExitCutoffs,
    at: Option<(Uuid, Instant)>,
}

/// What this host needs to run containers. It stays open while the runtime
/// is out of order, so that what already runs can still be ended.
struct ContainerHost {
    /// The provided folder it was opened from.
    bundle: Option<PathBuf>,
    runtime: Arc<Mutex<containers::Runtime>>,
    health: containers::ContainerdHealth,
    output: Arc<super::output::HostOutput>,
    usage: containers::UsageReader,
    /// Containers of the previous executor that still need a thread.
    takeovers: Mutex<takeover::Takeovers>,
}

fn boot_time() -> Option<(Uuid, Instant)> {
    BootClock::open().and_then(|clock| clock.sample_non_decreasing())
}

struct Networks {
    controller: network::ProjectNetworks<network::Linux>,
    floors: network::AuthorityFloors,
}

struct Publication {
    network: network::Network,
    work: PermanentWork,
    handle: network::AttachmentHandle,
    /// How a client connection gets to this copy.
    entrance: clients::Entrance,
    local_until: Option<Instant>,
    consumer_refused: bool,
    /// Whether the resolver has answered for this replica yet, and why it
    /// stopped if it has, so each change is logged once.
    local_name: Option<Result<(), project_endpoints::Lapse>>,
    /// The attachment's kernel deadline the loop last installed.
    deadline: Option<Instant>,
}

const LOCAL_NAME_WITHDRAWN: &str = "host_executor_local_name_withdrawn";
const LOCAL_NAME_RESTORED: &str = "host_executor_local_name_restored";

impl Publication {
    /// Logs when the resolver stops or resumes answering for this replica
    /// while its own task still runs. Nothing is logged before the first
    /// answer. `row` is read only for `row_absent`, and logged with that
    /// cause's own line.
    fn record_local_name(
        &mut self,
        now: Result<(), project_endpoints::Lapse>,
        row: impl FnOnce() -> Option<&'static str>,
    ) {
        let permit = self.work.permit.id;
        let row = (now == Err(project_endpoints::Lapse::RowAbsent))
            .then(row)
            .flatten();
        match (self.local_name, now) {
            (Some(Err(_)), Ok(())) => {
                tracing::info!(
                    condition = LOCAL_NAME_RESTORED,
                    permit,
                    "local name answered again"
                );
            }
            (Some(Ok(())), Err(lapse)) => tracing::warn!(
                condition = LOCAL_NAME_WITHDRAWN,
                cause = lapse.cause(),
                row,
                permit,
                "local name withdrawn while the task runs"
            ),
            (Some(Err(before)), Err(lapse)) if before != lapse => tracing::warn!(
                condition = LOCAL_NAME_WITHDRAWN,
                cause = lapse.cause(),
                row,
                permit,
                "local name still withdrawn for another cause"
            ),
            _ => {}
        }
        if self.local_name.is_some() || now.is_ok() {
            self.local_name = Some(now);
        }
    }

    /// Names the end of the hold once the attachment's kernel deadline has
    /// passed. Nothing else in the loop runs after it.
    fn record_deadline(&mut self, now: Instant) {
        if let Some(lapse) = project_endpoints::past_deadline(self.deadline, now) {
            self.record_local_name(Err(lapse), || None);
        }
    }
}

/// The local fence floor, persisted beside the queue and held in the
/// controller.
struct LocalFloor<'a> {
    network: std::sync::MutexGuard<'a, Networks>,
    path: PathBuf,
    subject: SubjectId,
}

impl fence_floor::Floor for LocalFloor<'_> {
    fn fenced(&self) -> &BTreeSet<network::AssignmentId> {
        &self.network.floors.fenced_assignments
    }

    fn commit(&mut self, next: BTreeSet<network::AssignmentId>) -> Result<(), Failure> {
        save(
            &self.path,
            &FenceFloor {
                subject: self.subject,
                fenced: next.clone(),
            },
            true,
        )?;
        let mut floors = self.network.floors.clone();
        floors.fenced_assignments = next;
        self.network.set_floors(floors);
        Ok(())
    }
}

impl Networks {
    fn execute(
        &mut self,
        id: NonZeroU64,
        command: network::Command,
        target: Option<&network::NetNamespace>,
    ) -> Result<network::Outcome, Failure> {
        self.controller
            .execute(id, command, target, &self.floors)
            .map_err(|error| match error {
                network::Error::InvalidRange => {
                    local("host_executor_project_network_range_conflict")
                }
                other => engine_unavailable(other),
            })
    }

    /// Settle what is unfinished in one project, without touching the others.
    fn settle(&mut self, project: network::ProjectId) -> Result<(), Failure> {
        self.controller
            .settle(project, &self.floors)
            .map_err(engine_unavailable)
    }

    fn attachment_absent(
        &mut self,
        network: network::Network,
        assignment: network::AssignmentId,
    ) -> Result<bool, Failure> {
        self.controller
            .attachment_absent(network, assignment, &self.floors)
            .map_err(engine_unavailable)
    }

    /// Hand the controller a changed floor, so the view DNS answers from is
    /// republished with it.
    fn set_floors(&mut self, floors: network::AuthorityFloors) {
        self.floors = floors;
        if let Err(error) = self.controller.refresh_floors(&self.floors) {
            tracing::debug!(%error, "project network authority held");
        }
    }
}

/// What the querier's own project publishes under a name (see
/// [`project_endpoints::published`]). Local results also require a live
/// observation of their own task. `None` is SERVFAIL.
fn published_dns(
    publications: &BTreeMap<Uuid, Publication>,
    projects: &project_endpoints::Projects,
    installed: &BTreeSet<(NodeActor, canaveral_mesh::ProjectPrefix)>,
    node: NodeActor,
    network: network::Network,
    name: &network::ProjectName,
    clock: network::Deadline,
) -> Option<network::ProjectAnswer> {
    let now = Instant(clock.millis.get().saturating_mul(1_000_000));
    let project = publications
        .values()
        .find(|entry| entry.network == network)?
        .work
        .object
        .collection
        .project()?;
    let evidence = projects.by_project.get(&project)?;
    project_endpoints::published(
        evidence,
        now,
        node,
        name,
        |row| {
            publications
                .values()
                .find(|entry| {
                    entry.network == network
                        && entry.work.object.id == row.service_id
                        && entry.work.replica == row.replica
                        && entry.work.permit.id == row.permit
                        && entry.local_until.is_some_and(|until| now < until)
                })
                .map(|entry| entry.handle)
        },
        |slice| {
            slice.routed
                && canaveral_mesh::ProjectPrefix::try_from(slice.base)
                    .is_ok_and(|prefix| installed.contains(&(slice.node, prefix)))
        },
    )
}

/// Project DNS on a thread of its own. It reads the view the network
/// controller publishes and the publications, never the controller, so an
/// operation in flight there does not delay it. On a routed host it reads
/// the mesh prefixes another thread keeps current, and none once that read
/// is stale.
fn start_dns(
    dns: network::DnsServer,
    publications: Arc<Mutex<BTreeMap<Uuid, Publication>>>,
    project_reads: Arc<Mutex<project_endpoints::Projects>>,
    mesh_prefixes: routed::Installed,
    node: NodeActor,
) -> Result<threads::Polling, Failure> {
    let failing = std::sync::atomic::AtomicBool::new(false);
    threads::Polling::start(&threads::DNS, move || {
        use std::sync::atomic::Ordering;
        let served = dns.poll_project_answers(|network, name, clock| {
            project_endpoints::dns_answer(name, || {
                let publications = publications.lock().ok()?;
                let project_reads = project_reads.lock().ok()?;
                let none = routed::Prefixes::new();
                mesh_prefixes.read(std::time::Instant::now(), |installed| {
                    published_dns(
                        &publications,
                        &project_reads,
                        installed.unwrap_or(&none),
                        node,
                        network,
                        name,
                        clock,
                    )
                })
            })
        });
        match served {
            // Warn once when polling starts failing, and once when it recovers.
            Err(error) if !failing.swap(true, Ordering::AcqRel) => tracing::warn!(
                condition = "host_executor_dns_unavailable",
                %error,
                "project DNS unavailable"
            ),
            Err(error) => tracing::debug!(%error, "project DNS unavailable"),
            Ok(_) if failing.swap(false, Ordering::AcqRel) => {
                tracing::warn!("project DNS available again");
            }
            Ok(_) => {}
        }
    })
    .map_err(engine_unavailable)
}

pub(super) fn container_floors() -> containers::AuthorityFloors {
    containers::AuthorityFloors::new(
        None,
        Default::default(),
        Default::default(),
        Default::default(),
    )
}

fn network_floors() -> network::AuthorityFloors {
    network::AuthorityFloors::new(
        None,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
    )
}

fn engine_unavailable(_: impl std::fmt::Debug) -> Failure {
    local("host_executor_engine_unavailable")
}

/// The host executor error for a replica the container engine refuses to launch.
fn launch_refused(refusal: containers::launch::LaunchRefusal) -> Failure {
    use containers::launch::LaunchRefusal;
    match refusal {
        LaunchRefusal::AttachedInputs => local("host_executor_attached_inputs_unsupported"),
        LaunchRefusal::ImageMissing(_) => local("host_executor_committed_image_missing"),
        LaunchRefusal::ImageProcess(refusal) => {
            tracing::warn!(
                condition = "host_executor_image_process_unsupported",
                field = refusal.field(),
                "image process configuration refused"
            );
            local("host_executor_image_process_unsupported")
        }
        LaunchRefusal::ProcessInvalid => local("host_executor_process_invalid"),
        LaunchRefusal::InvalidMember => engine_unavailable(refusal),
    }
}

#[cfg(all(test, feature = "native-host-fixture"))]
pub(crate) use volumes::native::networks as move_networks;

#[cfg(all(test, feature = "native-host-fixture"))]
#[derive(Default)]
pub(crate) struct FixtureControl {
    pub(crate) opened: std::sync::atomic::AtomicBool,
    pub(crate) stop: std::sync::atomic::AtomicBool,
    pub(crate) park: std::sync::atomic::AtomicBool,
    pub(crate) parked: std::sync::atomic::AtomicBool,
    pub(crate) first_cutoff_ms: std::sync::atomic::AtomicU64,
    pub(crate) extended_leases: Mutex<BTreeMap<u64, u64>>,
    pub(crate) writers: std::sync::OnceLock<Arc<canaverald::member_volumes::ServiceWriters>>,
}

impl Worker {
    pub(crate) async fn run(self) -> Result<(), Failure> {
        tokio::task::spawn_blocking(move || self.run_separately())
            .await
            .map_err(engine_unavailable)?
    }

    fn run_separately(self) -> Result<(), Failure> {
        // This process handles the values of service secrets.
        crate::service_secrets::keep_out_of_dumps()
            .map_err(|_| local("host_executor_dumps_not_disabled"))?;
        let served = match (&self.socket, &self.daemon_account) {
            (Some(socket), Some(account)) => Some(Served::new(socket.clone(), account)?),
            _ => None,
        };
        let (host, _owner) = self.build_host(served)?;
        let _open = host.open_to_daemon()?;
        if let Some(routed) = &host.settings.routed_network {
            routed.keep_bridges_unfiltered()?;
        }
        host.run_loop(|| false)
    }

    #[cfg(all(test, feature = "native-host-fixture"))]
    pub(crate) fn run_fixture(
        state_dir: PathBuf,
        queue: PathBuf,
        config: PathBuf,
        socket: Option<PathBuf>,
        ca: Vec<u8>,
        control: Arc<FixtureControl>,
    ) -> Result<(), Failure> {
        // The fixture has one account, so it stands for both sides here.
        let own = socket::Daemon {
            account: nix::unistd::geteuid().as_raw(),
            group: nix::unistd::getegid().as_raw(),
        };
        if socket.is_some() {
            let _stopped = own_queue(&queue)?;
            member::host_trust::Pin::accept(&state_dir, own.account)?.store(
                &queue,
                &state_dir,
                own.account,
                false,
            )?;
        }
        let served = socket.map(|socket| Served {
            socket,
            daemon: own,
        });
        let (mut host, _owner) = Self {
            state_dir,
            queue,
            config,
            socket: None,
            daemon_account: None,
        }
        .build_host(served)?;
        let _open = host.open_to_daemon()?;
        host.registry_ca = Some(ca);
        host.fixture_control = Some(control.clone());
        if let Some(writers) = &host.writers {
            let _ = control.writers.set(writers.clone());
        }
        control
            .opened
            .store(true, std::sync::atomic::Ordering::Release);
        host.run_loop(|| control.stop.load(std::sync::atomic::Ordering::Acquire))
    }

    /// `served` is set when the daemon has an account of its own.
    fn build_host(self, served: Option<Served>) -> Result<(Host, File), Failure> {
        let daemon = served.as_ref().map(|served| served.daemon);
        let mut settings: Settings =
            load(&self.config)?.ok_or_else(|| local("host_executor_configuration_missing"))?;
        let owner = own_queue(&self.queue)?;
        // A service that waits to write to a paused volume cannot be killed.
        if let Some(mount) = &settings.volume_mount {
            mount.resume_left();
        }
        // The keeper goes on ending the ones it holds at their deadlines, so
        // only those wait until this process has read its records. This does
        // not need the container runtime, which can be gone.
        let keeper = settings.keeper();
        let left = match &keeper {
            Ok(Some(keeper)) => takeover::left(keeper, boot_time()),
            _ => Vec::new(),
        };
        // Virtual machines do not need this, nor the keeper, so the host goes on
        // without either. Containers wait for both.
        let contained = settings.contain(&left).map_or_else(
            |error| {
                tracing::error!(condition = "host_executor_containment_pending", %error,
                    "containers of the last executor may still run; none starts until they ended");
                Contained::default()
            },
            |cutoffs| Contained {
                confirmed: true,
                cutoffs,
                at: boot_time(),
            },
        );
        let answered = OnceLock::new();
        if let Ok(keeper) = keeper {
            let _ = answered.set(keeper);
        }

        let state = self.state_dir.clone();
        let identity = match daemon {
            Some(daemon) => Identity::pinned(state, daemon.account, &self.queue),
            None => Identity::Shared { state },
        };
        let (subject, _) = identity.member()?.local_identity()?;
        settings.organisation = Some(serving(
            &self.queue,
            settings.organisation,
            &identity,
            served.as_ref(),
        )?);
        let queue = Queue::open(self.queue, subject)?;
        let io = Arc::new(threads::io_runtime().map_err(engine_unavailable)?);
        let mut network_floors = network_floors();
        if let Some(record) = load::<FenceFloor>(&queue.root.join("fence-floor.json"))? {
            if record.subject != subject || record.fenced.len() > fence_floor::MAX_FENCED {
                return Err(local("host_executor_fence_floor_invalid"));
            }
            network_floors.fenced_assignments = record.fenced;
        }
        for dir in [
            &settings.runtime_root,
            &settings.network_root,
            &settings.registry_staging,
        ] {
            private_file::private_state_dir(dir).map_err(engine_unavailable)?;
        }
        if !disjoint_workload_range(settings.range.base, settings.range.prefix) {
            return Err(local("host_executor_project_network_range_conflict"));
        }
        let routed = settings.routed_network.is_some();
        let network_config = network::LinuxConfig {
            ip: settings.ip.network()?,
            nsenter: settings.nsenter.network()?,
            nft: settings.nft.network()?,
            conntrack: settings.conntrack.network()?,
            // Named in the rules of a project only once a workload of it asks
            // for the internet.
            uplink: routed.then(|| network::INTERNET_LINK.to_owned()),
            denied: Vec::new(),
            // The internet worker applies the saved or current resolver list.
            upstream: Vec::new(),
            dns_port: 53,
        };
        let engine = match &settings.routed_network {
            Some(routed) => network::Linux::new_routed(
                network_config,
                routed.namespace(daemon)?,
                routed.interface.clone(),
            ),
            None => network::Linux::new(network_config),
        }
        .map_err(|_| local("host_executor_network_engine_unavailable"))?;
        let network = network::ProjectNetworks::open_with_live(
            &settings.network_root,
            queue.live_network().as_deref(),
            settings.range,
            &network_floors,
            engine,
        )
        .map_err(|error| match error {
            network::Error::ModeChanged(networks) => {
                let projects: Vec<_> = networks
                    .iter()
                    .map(|network| format!("{}/{}", Uuid::from(network.project), network.generation))
                    .collect();
                tracing::error!(
                    condition = "host_executor_network_mode_change_requires_drain",
                    routed = settings.routed_network.is_some(),
                    ?projects,
                    "project networks of the other mode remain; drain the host before changing routedNetwork"
                );
                local("host_executor_network_mode_change_requires_drain")
            }
            _ => local("host_executor_network_journal_unavailable"),
        })?;
        let dns = network.dns_server();
        let source = RuntimeSource::read().map_err(|error| Failure::Startup(error.to_string()))?;
        let host = Host {
            state_dir: self.state_dir,
            config: self.config,
            status_directory: self
                .socket
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
            identity,
            offers: Arc::new(Offers {
                served,
                queue: queue.root.clone(),
                turns: Arc::clone(&queue.turns),
                choice: Choice::read(),
                told: Mutex::new(Told {
                    offer: Offer {
                        moves: settings.moves_volumes(),
                        ..Offer::default()
                    },
                    ..Told::default()
                }),
            }),
            queue,
            writers: settings
                .volume_mount
                .as_ref()
                .map(|mount| mount.open(subject.actor(), settings.volume_root.as_deref()))
                .transpose()?,
            containers_ended: Arc::default(),
            settings: Arc::new(settings),
            io,
            source: Arc::new(source),
            containers: Arc::default(),
            keeper: Arc::new(answered),
            contained: Arc::new(Mutex::new(contained)),
            machines: Arc::default(),
            machine_ends: Arc::default(),
            dns,
            publications: Arc::default(),
            project_reads: Arc::default(),
            project_exchange: Arc::default(),
            mesh_prefixes: Arc::new(threads::Fresh::new(threads::MESH_PREFIX_FRESHNESS)),
            internet: Arc::default(),
            network: Arc::new(Mutex::new(Networks {
                controller: network,
                floors: network_floors,
            })),
            #[cfg(all(test, feature = "native-host-fixture"))]
            registry_ca: None,
            #[cfg(all(test, feature = "native-host-fixture"))]
            fixture_control: None,
        };
        Ok((host, owner))
    }
}

/// The organisation this host serves. Waits until control names one, because
/// an operator usually dedicates a node only after it has joined.
fn serving(
    queue: &std::path::Path,
    configured: Option<Uuid>,
    identity: &Identity,
    served: Option<&Served>,
) -> Result<Uuid, Failure> {
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(engine_unavailable)?;
    let mut said = None;
    loop {
        if let Some(organisation) = organisation::known(queue, configured)? {
            return Ok(organisation);
        }
        let member = identity.member()?;
        let (_, key) = member.local_identity()?;
        // Control may not answer, and a check can still see that this goes on.
        let asked = io.block_on(socket::waiting(
            served,
            organisation::ask(queue, &member, &key),
        ));
        let condition = match asked {
            Ok(Some(_)) => continue,
            Ok(None) => "host_executor_node_not_dedicated",
            Err(_) => "host_executor_organisation_unanswered",
        };
        if said.replace(condition) != Some(condition) {
            tracing::warn!(
                condition,
                "containers wait until control dedicates this node to an organisation"
            );
        }
        io.block_on(socket::waiting(
            served,
            tokio::time::sleep(Duration::from_secs(5)),
        ));
    }
}

type Settling = std::thread::JoinHandle<Option<Result<usize, Failure>>>;

/// What ends the machines of this host. To open it can wait for guests that do
/// not answer.
#[derive(Default)]
struct MachineEnds {
    opened: OnceLock<Arc<machine::Ends>>,
    opening: Mutex<()>,
    /// Somebody who cannot wait asked for it.
    wanted: AtomicBool,
}

impl MachineEnds {
    /// Never waits. While they are closed, it asks to have them opened.
    fn is_open(&self) -> bool {
        let open = self.opened.get().is_some();
        if !open {
            self.wanted.store(true, Ordering::Relaxed);
        }
        open
    }
}

/// Ends what an earlier executor left of one runtime, one execution at a time.
/// Each runtime has its own, so guests that do not answer hold up no container.
#[derive(Default)]
struct Recovery {
    /// The last permit that had its turn.
    after: u64,
    job: Option<std::thread::JoinHandle<()>>,
}

impl Recovery {
    fn idle(&self) -> bool {
        self.job.is_none()
    }

    fn collect(&mut self) {
        let finished = self.job.take_if(|job| job.is_finished());
        if finished.is_some_and(|job| job.join().is_err()) {
            tracing::error!(
                thread = "host-executor-recovery",
                "host executor recovery thread failed"
            );
        }
    }

    /// Gives the next execution its turn. They are in the order of their
    /// permits, and one that stays held does not keep the others waiting.
    fn start<T: Send + 'static>(
        &mut self,
        mut left: Vec<(u64, T)>,
        end: impl FnOnce(u64, T) + Send + 'static,
    ) -> std::io::Result<()> {
        if left.is_empty() || !self.idle() {
            return Ok(());
        }
        let next = left.partition_point(|(permit, _)| *permit <= self.after);
        let (permit, execution) = left.swap_remove(next % left.len());
        self.after = permit;
        self.job = Some(
            std::thread::Builder::new()
                .name("host-executor-recovery".into())
                .spawn(move || end(permit, execution))?,
        );
        Ok(())
    }
}

#[derive(Default)]
struct Reaper {
    next: Option<std::time::Instant>,
    after: u64,
    query: Option<FloorRead>,
    container_recovery: Recovery,
    machine_recovery: Recovery,
    network_sweep: routed::Sweep,
    volumes: volumes::Sweep,
    images: images::Sweep,
    namespace: NamespaceRetirement,
    settled: settled::Schedule,
    settling: Option<Settling>,
}

/// The most control addresses that a member's trust bundle holds.
const CONTROL_ADDRESSES: usize = 16;

/// Serve output reads of one control address until the task is stopped.
async fn poll_output(
    output: Arc<super::output::HostOutput>,
    identity: member::host_trust::Identity,
    subject: SubjectId,
    endpoint: usize,
    polled: Arc<std::sync::Mutex<std::collections::BTreeSet<Uuid>>>,
) {
    const RETRY: Duration = Duration::from_secs(2);
    let mut sweep = super::output::Sweep::default();
    let mut version = super::output::Version::default();
    let mut retry = RETRY;
    loop {
        let now = tokio::time::Instant::now();
        let session = version.session(now);
        let retained = sweep.retained(now, || output.retained_slots());
        let result = tokio::time::timeout(DEADLINE, async {
            member::poll_output(
                &identity.member()?,
                subject,
                member::OutputPoll {
                    endpoint,
                    session,
                    polled: &polled,
                },
                retained,
                |read| output.read(read),
                |expired| output.expire(expired),
            )
            .await
        })
        .await;
        let delay = match result {
            Ok(Ok(member::OutputPolled::Served)) => {
                version.served();
                retry = RETRY;
                Duration::from_millis(250)
            }
            Ok(Ok(member::OutputPolled::Unused)) => Duration::from_secs(10),
            Ok(Ok(member::OutputPolled::Closed)) => {
                version.closed(now);
                // Control has not read the list that went with the request.
                sweep = Default::default();
                Duration::from_millis(250)
            }
            _ => {
                version = Default::default();
                let delay = retry;
                retry = (retry * 2).min(Duration::from_secs(10));
                delay
            }
        };
        tokio::time::sleep(delay).await;
    }
}

/// A background task that ends with the loop that started it.
struct Background(tokio::task::JoinHandle<()>);

impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Whether an executor accepts these settings for virtual machines.
#[cfg(test)]
pub(crate) fn reads_machines(settings: serde_json::Value) -> bool {
    serde_json::from_value::<machine::Settings>(settings).is_ok()
}

/// What this executor tells its daemon. The way to the internet and both
/// runtimes come and go at times of their own, so one place writes the file,
/// with all of them.
struct Offers {
    /// The socket for a daemon with an account of its own.
    served: Option<Served>,
    queue: PathBuf,
    /// Where something else provides the runtimes.
    choice: Option<Choice>,
    told: Mutex<Told>,
    turns: Arc<Turns>,
}

/// What the system says about the runtimes that it provides. Both files have one
/// id on each line.
struct Choice {
    /// What somebody chose for this machine.
    chosen: PathBuf,
    /// What passed its check. Without the file nothing did.
    ready: PathBuf,
}

impl Choice {
    fn read() -> Option<Self> {
        let path = |name| std::env::var_os(name).map(PathBuf::from);
        Some(Self {
            chosen: path("CANAVERAL_RUNTIME_CHOICE")?,
            ready: path("CANAVERAL_RUNTIME_READY")?,
        })
    }

    /// Whether a runtime may not have new work: it did not pass its check, or it is
    /// gone after the next start and the work with it. An empty choice is what a power cut leaves, and
    /// only an empty line means none.
    fn leaves(&self, machine: bool) -> bool {
        let id = if machine { "vms" } else { "containers" };
        let has = |text: &str| text.lines().any(|line| line == id);
        fs::read_to_string(&self.chosen).is_ok_and(|text| !text.is_empty() && !has(&text))
            || !fs::read_to_string(&self.ready).is_ok_and(|text| has(&text))
    }
}

#[derive(Default)]
struct Told {
    offer: Offer,
    /// Why each broken runtime is broken, to log it once.
    containers: Option<String>,
    machines: Option<String>,
    /// Since when the watch of each runtime looks at it, containers first.
    looking: [Option<std::time::Instant>; 2],
    /// The file does not say all of this yet, also after a failed write.
    behind: bool,
    /// This executor ends, and the file is for the next one to write.
    closed: bool,
}

impl Told {
    fn note(&mut self, machine: bool, found: Result<bool, Failure>) -> bool {
        let (now, reason) = match found {
            Ok(true) => (Availability::Ready, None),
            Ok(false) => (Availability::Absent, None),
            Err(error) => (Availability::Broken, Some(error.to_string())),
        };
        let Self {
            offer,
            containers,
            machines,
            behind,
            ..
        } = self;
        let (runtime, before, known) = if machine {
            ("virtual machines", &mut offer.machines, machines)
        } else {
            ("containers", &mut offer.containers, containers)
        };
        let changed = *before != now;
        *before = now;
        *behind |= changed;
        if *known != reason {
            if let Some(reason) = &reason {
                tracing::warn!(
                    condition = "host_executor_runtime_broken",
                    runtime,
                    reason,
                    "this host starts nothing with a runtime that does not work"
                );
            }
            *known = reason;
        }
        if changed && now != Availability::Broken {
            tracing::info!(runtime, state = ?now, "a runtime of this host changed");
        }
        self.behind
    }
}

impl Offers {
    /// Write the file anew, after a change of the internet if one is named.
    fn publish(&self, internet: Option<bool>) -> Result<(), Failure> {
        let mut told = self.told.lock().map_err(engine_unavailable)?;
        told.offer.internet = internet.unwrap_or(told.offer.internet);
        self.write(&mut told)
    }

    fn write(&self, told: &mut Told) -> Result<(), Failure> {
        if told.closed {
            return Ok(());
        }
        let result = match &self.served {
            Some(served) => served
                .publish_features(told.offer)
                .map_err(engine_unavailable),
            None => super::publish_features(&self.queue, told.offer),
        };
        told.behind = result.is_err();
        result
    }

    /// Notes what a look at one runtime found, and whether the file has yet to
    /// say so. That also holds for an earlier look that nobody published.
    fn note(&self, machine: bool, found: Result<bool, Failure>) -> Result<bool, Failure> {
        if !machine {
            self.turns.looked(matches!(found, Ok(true)));
        }
        let leaves = |choice: &Choice| choice.leaves(machine);
        let found = found.map(|there| there && !self.choice.as_ref().is_some_and(leaves));
        let mut told = self.told.lock().map_err(engine_unavailable)?;
        // The time limit begins again with each answer.
        if let Some(since) = &mut told.looking[usize::from(machine)] {
            *since = std::time::Instant::now();
        }
        Ok(told.note(machine, found))
    }

    /// Notes that the watch of a runtime begins or ends a look.
    fn looks(&self, machine: bool, since: Option<std::time::Instant>) {
        self.told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .looking[usize::from(machine)] = since;
    }

    /// A look can hang, such as on a file system that is gone. A runtime that
    /// was ready is broken then, until the look ends and says what it found.
    /// Whether the file has yet to say so, or anything else that is known.
    fn give_up(&self, now: std::time::Instant) -> Result<bool, Failure> {
        let mut told = self.told.lock().map_err(engine_unavailable)?;
        for machine in [false, true] {
            let since = told.looking[usize::from(machine)];
            if told.offer.refusal(machine).is_none()
                && since.is_some_and(|since| now.saturating_duration_since(since) >= LOOK_BOUND)
            {
                told.note(machine, Err(Failure::Startup(HANGS.into())));
            }
        }
        Ok(told.behind)
    }

    fn offer(&self) -> Result<Offer, Failure> {
        Ok(self.told.lock().map_err(engine_unavailable)?.offer)
    }

    /// Refuses a start whose runtime is gone.
    fn admit(&self, machine: bool) -> Result<(), Failure> {
        self.offer()?
            .refusal(machine)
            .map_or(Ok(()), |condition| Err(local(condition)))
    }

    /// Admits a start. Until the caller drops the result, nobody can take the
    /// runtime away: whoever does that first sees that nothing runs in it, and
    /// this start does not show there yet.
    fn admit_start(&self, machine: bool) -> Result<Option<fs::File>, Failure> {
        let starts = self
            .choice
            .as_ref()
            .map(|choice| {
                let starts = fs::File::create(choice.chosen.with_extension("starts"))?;
                starts.lock_shared()?;
                // It can have changed since the last look.
                std::io::Result::Ok((starts, choice.leaves(machine)))
            })
            .transpose()
            .map_err(engine_unavailable)?;
        // A look that read the choice before can still say that it is ready.
        if starts.as_ref().is_some_and(|(_, leaves)| *leaves) {
            let condition = Offer::default().refusal(machine);
            return Err(local(condition.unwrap_or("host_executor_runtime_leaves")));
        }
        self.admit(machine)?;
        Ok(starts.map(|(starts, _)| starts))
    }

    /// Waits for a write that goes on, and lets no other one follow.
    fn close(&self) {
        let told = self.told.lock();
        told.unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed = true;
    }
}

/// What an executor has open for its daemon. A look at a runtime can outlive
/// this, but it then tells the daemon nothing.
struct Open {
    offers: Arc<Offers>,
    _door: Option<socket::Door>,
    _watches: [RuntimeWatch; 2],
}

impl Drop for Open {
    fn drop(&mut self) {
        self.offers.close();
    }
}

/// How long a start waits for containerd, and virtual machines with it.
const PATIENCE: Duration = Duration::from_secs(20);
/// How long it waits to read the files of QEMU.
const MACHINE_PATIENCE: Duration = Duration::from_secs(10);
const PROBE_PAUSE: Duration = Duration::from_secs(5);
/// How long a look at a runtime that worked can take. One reads all of QEMU
/// when a file of it changed.
const LOOK_BOUND: Duration = Duration::from_secs(30);
const HANGS: &str = "a look at it does not end";

/// When to look at a runtime again. What was missing can come after the
/// executor started, such as KVM or a connection to download QEMU, and a
/// restart would leave the containers alone for a while.
fn next_probe(pause: Duration, now: Availability, longest: Duration) -> Duration {
    match now {
        Availability::Broken => (pause * 2).min(longest),
        _ => PROBE_PAUSE,
    }
}

/// Looks at a runtime again and again until this is dropped. It has a thread
/// of its own: a look blocks on processes and downloads, and the executor's
/// async runtime may not end inside one of its own tasks.
struct RuntimeWatch {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: std::thread::JoinHandle<Option<()>>,
}

impl RuntimeWatch {
    fn start(
        first: impl FnOnce() + Send + 'static,
        asked: impl Fn() -> bool + Send + 'static,
        mut look: impl FnMut(Duration) -> Duration + Send + 'static,
    ) -> Result<Self, Failure> {
        use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
        // Until the pause is over or somebody asks. False when this has to stop.
        let waits = move |stopped: &Receiver<()>, pause: Duration| {
            let begun = std::time::Instant::now();
            loop {
                let left = pause.saturating_sub(begun.elapsed());
                let slice = left.min(Duration::from_millis(250));
                if stopped.recv_timeout(slice) != Err(RecvTimeoutError::Timeout) {
                    return false;
                }
                if asked() || begun.elapsed() >= pause {
                    return true;
                }
            }
        };
        let (stop, stopped) = channel();
        let thread = threads::spawn("host-runtime-watch", move || {
            first();
            let mut pause = PROBE_PAUSE;
            while waits(&stopped, pause) {
                pause = look(pause);
            }
        })
        .map_err(engine_unavailable)?;
        Ok(Self {
            stop: Some(stop),
            thread,
        })
    }
}

impl Drop for RuntimeWatch {
    /// Waits until the thread let go of the host, but not for a download.
    fn drop(&mut self) {
        self.stop = None;
        let started = std::time::Instant::now();
        while !self.thread.is_finished() && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Host {
    /// Opens the runtimes that are there, answers a daemon with an account of
    /// its own, and keeps looking at both.
    fn open_to_daemon(&self) -> Result<Open, Failure> {
        let offers = &self.offers;
        // Either runtime can hang, and the other one does not wait for that.
        let first = |machine, patience, slow: &str| {
            let (opened, looked) = std::sync::mpsc::channel();
            let host = self.clone();
            let watch = self.watch_runtime(machine, move || {
                let found = if machine {
                    // The containers do not wait for a download.
                    host.probe_machines(engine::installed)
                } else {
                    host.first_containers()
                };
                let _ = host.offers.note(machine, found);
                let _ = opened.send(());
            })?;
            if looked.recv_timeout(patience).is_err() {
                offers.note(machine, Err(Failure::Startup(slow.into())))?;
            }
            Ok::<_, Failure>(watch)
        };
        let containers = first(false, PATIENCE, "containerd is slow")?;
        let machines = first(true, MACHINE_PATIENCE, "reading QEMU is slow")?;
        let offer = offers.offer()?;
        let door = offers
            .served
            .clone()
            .map(|served| served.open(offer, &self.io, self.queue.clone()))
            .transpose()?;
        // Again, because a runtime can have changed since, and so that a
        // failure is noted and the next look repeats it.
        self.publish_offer();
        Ok(Open {
            offers: Arc::clone(offers),
            _door: door,
            _watches: [containers, machines],
        })
    }

    /// containerd usually starts together with this executor, and work that
    /// waits here would be refused before it is ready.
    fn first_containers(&self) -> Result<bool, Failure> {
        let started = std::time::Instant::now();
        loop {
            let found = self.probe_containers();
            if found.is_ok() || started.elapsed() >= PATIENCE {
                return found;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn watch_runtime(
        &self,
        machine: bool,
        first: impl FnOnce() + Send + 'static,
    ) -> Result<RuntimeWatch, Failure> {
        let host = self.clone();
        let longest = Duration::from_secs(if machine { 300 } else { 60 });
        let turns = Arc::clone(&self.queue.turns);
        let asked = move || !machine && turns.asked.load(Ordering::SeqCst);
        RuntimeWatch::start(first, asked, move |pause| {
            host.offers.looks(machine, Some(std::time::Instant::now()));
            let found = host.look(machine);
            host.offers.looks(machine, None);
            // A failure to note what was found is as short as a look.
            found.map_or(PROBE_PAUSE, |now| next_probe(pause, now, longest))
        })
    }

    /// Looks at a runtime just before a start. Both runtimes share the places
    /// for starts, so one that hangs may not keep them.
    fn look_before_start(&self, machine: bool) -> Result<(), Failure> {
        let host = self.clone();
        let looked = threads::within("host-runtime-look", LOOK_BOUND, move || host.look(machine));
        match looked.map_err(engine_unavailable)? {
            Some(found) => found.map(|_| ()),
            None => {
                self.offers
                    .note(machine, Err(Failure::Startup(HANGS.into())))?;
                self.publish_offer();
                Ok(())
            }
        }
    }

    fn publish_offer(&self) {
        if let Err(error) = self.offers.publish(None) {
            tracing::warn!(condition = "host_executor_features_unpublished", %error,
                "executor could not tell its daemon which features it has");
        }
    }

    /// Looks at one runtime and tells the daemon when that changed.
    fn look(&self, machine: bool) -> Result<Availability, Failure> {
        let found = if machine {
            self.probe_machines(engine::install)
        } else {
            self.probe_containers()
        };
        if self.offers.note(machine, found)? {
            self.publish_offer();
        }
        let offer = self.offers.offer()?;
        Ok(if machine {
            offer.machines
        } else {
            offer.containers
        })
    }

    /// Whether this host has containers, and an error if they do not work.
    fn probe_containers(&self) -> Result<bool, Failure> {
        let asked = self.queue.turns.asked.swap(false, Ordering::SeqCst);
        let broken = |error: &dyn std::fmt::Display| Failure::Startup(error.to_string());
        let bundle = self
            .source
            .bundle("containers")
            .map_err(|error| broken(&error))?;
        self.contain_left().map_err(|error| broken(&error))?;
        if matches!(*self.source, RuntimeSource::Provided(_)) && bundle.is_none() {
            return Ok(false);
        }
        let host = if let Some(host) = self.containers.get() {
            host
        } else {
            // Only one caller at a time opens them.
            let opened = self.open_containers(bundle.clone())?;
            self.containers.get_or_init(|| opened)
        };
        if host.bundle != bundle {
            return Err(broken(&"its files changed while this executor ran"));
        }
        self.io
            .block_on(host.health.check())
            .map_err(|error| broken(&format!("containerd: {error}")))?;
        if let Some(keeper) = self.keeper.get().and_then(Option::as_ref) {
            keeper
                .list()
                .map_err(|failure| broken(&format!("the keeper: {failure:?}")))?;
        }
        // Without the runtime, which each container that runs needs all the time.
        let wanted = asked.then(|| {
            host.runtime
                .try_lock()
                .ok()
                .map(|held| held.namespace_ownership())
        });
        let owns = wanted.flatten().is_some_and(|wanted| {
            let accepted = self.io.block_on(host.health.accepts_namespace(wanted));
            matches!(accepted, Ok(true))
        });
        self.queue.turns.owns.store(owns, Ordering::SeqCst);
        Ok(true)
    }

    /// Ends what an earlier executor left, when that failed at the start.
    fn contain_left(&self) -> Result<(), Failure> {
        let mut contained = self.contained.lock().map_err(engine_unavailable)?;
        if !contained.confirmed {
            let left = match self.keeper.get().and_then(Option::as_ref) {
                Some(keeper) => takeover::left(keeper, boot_time()),
                None => Vec::new(),
            };
            contained.cutoffs.extend(self.settings.contain(&left)?);
            contained.at = boot_time();
            contained.confirmed = true;
        }
        Ok(())
    }

    fn open_containers(&self, bundle: Option<PathBuf>) -> Result<ContainerHost, Failure> {
        let settings = &self.settings;
        let keeper = if let Some(keeper) = self.keeper.get() {
            keeper
        } else {
            let answered = settings.keeper()?;
            self.keeper.get_or_init(|| answered)
        };
        // The keeper can have ended some since this executor started. Until it
        // answers it still ends each one in time, so the next look asks again.
        let left = match keeper {
            Some(keeper) => takeover::held(keeper, boot_time())?,
            None => Vec::new(),
        };
        let (mut runtime, output, health) = containers::Runtime::open_monitored(
            &settings.runtime_root,
            settings.container_config_from(&self.source)?,
            &container_floors(),
            |execution| {
                tracing::warn!(
                    condition = "host_executor_output_capture_unavailable",
                    permit = %Uuid::from(execution.permit),
                    "container output capture unavailable"
                );
            },
        )
        .map_err(|error| Failure::Startup(format!("containerd or its journal: {error}")))?;
        let subject = self.queue.subject;
        runtime
            .bind_host(containers::HostIdentity {
                installation: subject.installation_id,
                node: subject.node_id,
                incarnation: subject.incarnation,
            })
            .map_err(engine_unavailable)?;
        let mut takeovers = takeover::Takeovers::new();
        let mut kept = Vec::new();
        if let (Some(keeper), Some((boot, _)), false) = (keeper, boot_time(), left.is_empty()) {
            let mut networks = self.networks()?;
            let records = takeover::Records {
                boot,
                keeper,
                queue: &self.queue,
                runtime: &mut runtime,
                networks: &mut networks,
            };
            (takeovers, kept) = records.account(left);
        } else {
            runtime.discard_output_left();
        }
        {
            let mut contained = self.contained.lock().map_err(engine_unavailable)?;
            contained.cutoffs.extend(settings.contain(&kept)?);
            contained.at = boot_time();
        }
        // Every start would be refused, so say it before the first one.
        if let Ok(containers::NamespaceClaim::OtherJournal(previous)) = runtime.namespace_claim() {
            self.report_foreign_namespace(previous);
        }
        Ok(ContainerHost {
            bundle,
            usage: runtime.usage_reader(settings.cgroup_parent.clone()),
            runtime: Arc::new(Mutex::new(runtime)),
            health,
            output: Arc::new(super::output::HostOutput::new(output)),
            takeovers: Mutex::new(takeovers),
        })
    }

    /// Whether this host has virtual machines, and an error if they do not
    /// work.
    fn probe_machines(&self, get: machine::GetEngine) -> Result<bool, Failure> {
        let broken = |error: &dyn std::fmt::Display| Failure::Startup(error.to_string());
        let Some(settings) = &self.settings.virtual_machines else {
            return Ok(false);
        };
        let bundle = self.source.bundle("vms").map_err(|error| broken(&error))?;
        let provided = matches!(*self.source, RuntimeSource::Provided(_));
        if provided && bundle.is_none() {
            return Ok(false);
        }
        if let Some(machines) = self.machines.get() {
            machines.check(bundle.as_deref())?;
            return Ok(true);
        }
        if !engine::has_kvm() {
            // Most hosts for containers stay like this, so it is no error.
            // Where something provides QEMU, it is.
            return if provided {
                Err(broken(&"this machine has no KVM"))
            } else {
                Ok(false)
            };
        }
        let ends = self.machine_ends()?;
        let machines = settings.open(
            self.queue.subject.installation_id,
            &self.settings.cgroups().parent,
            ends,
            &self.source,
            get,
        )?;
        let _ = self.machines.set(machines);
        Ok(true)
    }

    /// What ends the machines of this host, with or without QEMU.
    fn machine_ends(&self) -> Result<Arc<machine::Ends>, Failure> {
        let broken =
            |error: &dyn std::fmt::Display| Failure::Startup(format!("control group: {error}"));
        let settings = self
            .settings
            .virtual_machines
            .as_ref()
            .ok_or_else(|| local("host_executor_workload_unsupported"))?;
        let _opening = self
            .machine_ends
            .opening
            .lock()
            .map_err(engine_unavailable)?;
        if let Some(ends) = self.machine_ends.opened.get() {
            return Ok(Arc::clone(ends));
        }
        let cgroups = self.settings.cgroups();
        // containerd's service makes this group where there is one.
        if !cgroups.parent.is_dir() {
            crate::host_runtime::prepare_cgroups(&cgroups.parent)
                .map_err(|error| broken(&error))?;
        }
        cgroups.prepare().map_err(|error| broken(&error))?;
        let ends = Arc::new(settings.open_to_end(
            self.queue.subject.installation_id,
            &cgroups.parent,
            self.io.handle(),
        )?);
        Ok(Arc::clone(self.machine_ends.opened.get_or_init(|| ends)))
    }

    /// Whether this host can end what an earlier executor started for this
    /// work. Containers need their runtime for that, and machines do not.
    fn can_end(&self, intent: &Intent, cut: &Cut) -> bool {
        if is_machine(intent) {
            // A host that cannot open them never made one.
            let ends = self.machine_ends().inspect_err(|error| {
                tracing::debug!(condition = "host_executor_machine_held", %error,
                    "a virtual machine of the last executor cannot be ended yet");
            });
            ends.is_ok() || !cut.may_have_started
        } else {
            self.containers.get().is_some()
        }
    }

    fn container_host(&self) -> Result<&ContainerHost, Failure> {
        self.containers
            .get()
            .ok_or_else(|| local("host_executor_containerd_unavailable"))
    }

    fn namespace_claim(&self) -> Result<containers::NamespaceClaim, Failure> {
        let mut runtime = self
            .container_host()?
            .runtime
            .lock()
            .map_err(engine_unavailable)?;
        runtime.namespace_claim().map_err(engine_unavailable)
    }

    fn report_foreign_namespace(&self, previous: Uuid) {
        report_foreign_namespace(&self.queue.root, &self.config, previous);
    }

    fn run_loop(&self, finished: impl Fn() -> bool) -> Result<(), Failure> {
        let mut ingress = ingress::Supervisor::default();
        // The internet worker installs the saved list before DNS takes queries.
        let mut internet = internet::keep(self)?;
        // Stopped when the loop returns, on every path.
        let (timed, behind) = (self.clone(), std::sync::atomic::AtomicU32::new(0));
        let mut clock = threads::Polling::start(&threads::RUNTIME_CLOCK, move || {
            let now = std::time::Instant::now();
            if !timed.offers.give_up(now).unwrap_or(false) {
                behind.store(0, std::sync::atomic::Ordering::Relaxed);
            } else if behind.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 10 == 0 {
                // At once, and every five seconds while the file cannot be
                // written: a look that hangs writes nothing by itself.
                timed.publish_offer();
            }
        })
        .map_err(engine_unavailable)?;
        let mut dns = start_dns(
            self.dns.clone(),
            self.publications.clone(),
            self.project_reads.clone(),
            self.mesh_prefixes.clone(),
            self.queue.subject.actor(),
        )?;
        let mut prefixes = routed::prefix_refresh(self)?;
        let _clients = Background(self.io.spawn(clients::serve(
            self.identity.clone(),
            self.queue.subject,
            Arc::clone(&self.publications),
            self.queue.clone(),
        )));
        let mut container_reports = None;
        let mut jobs = BTreeMap::new();
        let mut next_scan = std::time::Instant::now();
        let mut reaper = Reaper::default();
        loop {
            let stopping = finished();
            if !stopping && container_reports.is_none() {
                container_reports = self
                    .containers
                    .get()
                    .map(|host| self.container_reports(host));
            }
            if !stopping {
                ingress.poll(self);
            }
            if std::time::Instant::now() >= next_scan {
                match self.pass(&mut jobs, stopping, &mut reaper) {
                    Ok(()) => self.queue.turns.passed(),
                    Err(error) => {
                        tracing::warn!(condition = "host_executor_queue_scan_failed", %error, "container queue held");
                    }
                }
                next_scan = std::time::Instant::now() + Duration::from_millis(250);
            }
            reaper.network_sweep.poll(self, stopping)?;
            reaper.volumes.poll(self, stopping)?;
            reaper.images.poll(self, stopping)?;
            if stopping
                && jobs.is_empty()
                && reaper.query.is_none()
                && reaper.container_recovery.idle()
                && reaper.machine_recovery.idle()
                && reaper.settling.is_none()
                && reaper.network_sweep.idle()
                && reaper.volumes.idle()
                && reaper.images.idle()
            {
                // A host that stops idle and without images does not wait
                // out the settle period.
                if self
                    .queue
                    .queued_intents()
                    .is_ok_and(|intents| intents.is_empty())
                {
                    self.retire_namespace(&mut reaper.namespace);
                }
                return Ok(());
            }
            clock.check();
            dns.check();
            if let Some(prefixes) = &mut prefixes {
                prefixes.check();
            }
            if let Some(internet) = &mut internet {
                internet.check();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn container_reports(&self, host: &ContainerHost) -> (tokio::task::JoinSet<()>, Background) {
        let polled = Arc::default();
        let mut polls = tokio::task::JoinSet::new();
        for endpoint in 0..CONTROL_ADDRESSES {
            polls.spawn_on(
                poll_output(
                    Arc::clone(&host.output),
                    self.identity.clone(),
                    self.queue.subject,
                    endpoint,
                    Arc::clone(&polled),
                ),
                self.io.handle(),
            );
        }
        let metrics = Background(self.io.spawn(super::usage::run(
            self.identity.clone(),
            self.queue.subject,
            host.usage.clone(),
            Arc::clone(&host.output),
        )));
        (polls, metrics)
    }

    fn retire_namespace(&self, retirement: &mut NamespaceRetirement) {
        let Some(host) = self.containers.get() else {
            return;
        };
        let outcome = host
            .runtime
            .lock()
            .map_err(|_| ())
            .and_then(|mut runtime| runtime.retire_empty_namespace().map_err(|_| ()));
        retirement.record(std::time::Instant::now(), outcome);
    }

    fn pass(
        &self,
        jobs: &mut BTreeMap<u64, std::thread::JoinHandle<()>>,
        stopping: bool,
        reaper: &mut Reaper,
    ) -> Result<(), Failure> {
        let finished: Vec<_> = jobs
            .iter()
            .filter(|(_, job)| job.is_finished())
            .map(|(id, _)| *id)
            .collect();
        for id in finished {
            if jobs.remove(&id).expect("finished job").join().is_err() {
                tracing::error!(thread = "host-execution", "host executor thread failed");
            }
        }
        reaper.container_recovery.collect();
        reaper.machine_recovery.collect();
        let retired = if reaper
            .query
            .as_ref()
            .is_some_and(|query| query.is_finished())
        {
            match reaper.query.take().expect("finished query").join() {
                Ok(Some(Ok(retired))) => retired,
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        self.poll_settled(reaper, stopping);
        if stopping {
            return Ok(());
        }
        let mut queued = Vec::new();
        let mut held = BTreeSet::new();
        let mut done = Vec::new();
        let (mut containers, mut machines) = (Vec::new(), Vec::new());
        let intents = self.queue.queued_intents()?;
        // With no execution queued or running, nothing can be unpacking
        // images into the namespace, so this journal's emptied one can go
        // once its last image is gone.
        if !intents.is_empty()
            || !jobs.is_empty()
            || !reaper.container_recovery.idle()
            || !reaper.machine_recovery.idle()
        {
            reaper.namespace.busy();
        } else if reaper.namespace.due(std::time::Instant::now()) {
            self.retire_namespace(&mut reaper.namespace);
        }
        for intent in intents {
            let permit = intent.dispatch.work.permit.id;
            let work = intent.dispatch.work;
            if jobs.contains_key(&permit) {
                held.insert(intent.dispatch.assignment_id);
                continue;
            }
            let cut_file = self.queue.path(work, "execution");
            let mut cut = match load::<Cut>(&cut_file) {
                Ok(Some(cut)) if cut.generation == intent.generation => cut,
                Ok(None) => {
                    queued.push((intent, cut_file));
                    continue;
                }
                _ => {
                    held.insert(intent.dispatch.assignment_id);
                    tracing::debug!(
                        condition = "host_executor_queue_row_invalid",
                        permit,
                        "invalid execution cut"
                    );
                    continue;
                }
            };
            if cut.done {
                if cut.uncertain_start() && !retired.contains(&intent.generation) {
                    let assignment = intent.generation.try_into().map_err(engine_unavailable)?;
                    if !self.network.try_lock().is_ok_and(|network| {
                        network.floors.fenced_assignments.contains(&assignment)
                    }) {
                        held.insert(intent.dispatch.assignment_id);
                    }
                }
                done.push(intent);
                continue;
            }
            if let Err(error) = self.queue.finish_refusal(&intent, &mut cut) {
                tracing::warn!(condition = "host_executor_refusal_unrecorded", permit, %error, "the refusal of a launch is not recorded yet");
            }
            if cut.done {
                done.push(intent);
                continue;
            }
            held.insert(intent.dispatch.assignment_id);
            // A durable cut may own a running workload. Leave it, its
            // network and its fencing intact until its runtime can prove an end.
            // For a machine the recovery thread asks: to open what ends them
            // can wait for guests that do not answer.
            if !is_machine(&intent) && !self.can_end(&intent, &cut) {
                continue;
            }
            let takeover = match self.containers.get() {
                Some(host) if !is_machine(&intent) => host
                    .takeovers
                    .lock()
                    .map_err(engine_unavailable)?
                    .remove(&intent.generation),
                _ => None,
            };
            if let Some(takeover) = takeover {
                let mut host = self.clone();
                let job = std::thread::Builder::new()
                    .name("host-execution".into())
                    .spawn(move || {
                        if let Err(error) = host.go_on(intent, cut_file, cut, takeover) {
                            tracing::warn!(condition = "host_executor_execution_held", permit, %error, "resumed container held");
                        }
                    })
                    .map_err(engine_unavailable)?;
                jobs.insert(permit, job);
                continue;
            }
            let left = if is_machine(&intent) {
                &mut machines
            } else {
                &mut containers
            };
            left.push((permit, (intent, cut_file, cut)));
        }
        if !done.is_empty() {
            if let Err(error) = self.reap_finished(&done, &retired) {
                tracing::debug!(condition = "host_executor_prune_deferred", %error, "finished execution pruning deferred");
            }
        }
        // On every scan, so a busy network or a crash only delays it.
        if let Err(error) = self.forget_finished() {
            tracing::debug!(condition = "host_executor_prune_deferred", %error, "finished network receipts kept");
        }
        let now = std::time::Instant::now();
        if reaper.query.is_none() && !done.is_empty() && reaper.next.is_none_or(|next| now >= next)
        {
            let first =
                done.partition_point(|intent| intent.dispatch.work.permit.id <= reaper.after);
            let batch: Vec<_> = done[first..]
                .iter()
                .chain(&done[..first])
                .take(32)
                .collect();
            reaper.after = batch
                .last()
                .expect("nonempty reap batch")
                .dispatch
                .work
                .permit
                .id;
            reaper.next = Some(now + Duration::from_secs(10));
            let host = self.clone();
            let ids = batch.into_iter().map(|intent| intent.generation).collect();
            reaper.query = Some(
                threads::spawn("host-executor-retirement", move || {
                    host.read_fence_floor(ids)
                })
                .map_err(engine_unavailable)?,
            );
        }
        // A held execution prevents another start of its slot.
        let offer = self.offers.offer()?;
        for (intent, cut_file) in queued {
            if let Some(condition) = offer.refusal(is_machine(&intent)).or_else(|| {
                recovery::dispatch_refusal(jobs.len(), &held, intent.dispatch.assignment_id)
            }) {
                self.queue.refuse_unstarted(&intent, condition)?;
                continue;
            }
            let mut host = self.clone();
            let id = intent.dispatch.work.permit.id;
            held.insert(intent.dispatch.assignment_id);
            let job = std::thread::Builder::new().name("host-execution".into()).spawn(move || {
                if let Err(error) = host.run_intent(intent.clone(), cut_file.clone(), None) {
                    if cut_file.symlink_metadata().is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
                        let condition = refusal_condition(&error);
                        let _ = host.queue.refuse_unstarted(&intent, condition);
                    }
                    tracing::warn!(condition = "host_executor_execution_held", %error, "container execution held");
                }
            }).map_err(engine_unavailable)?;
            jobs.insert(id, job);
        }
        for (recovery, left) in [
            (&mut reaper.container_recovery, containers),
            (&mut reaper.machine_recovery, machines),
        ] {
            let mut host = self.clone();
            recovery
                .start(left, move |permit, (intent, cut_file, cut)| {
                    if !host.can_end(&intent, &cut) {
                        return;
                    }
                    if let Err(error) = host.run_intent(intent, cut_file, Some(cut)) {
                        tracing::warn!(condition = "host_executor_execution_held", permit, %error, "container recovery held");
                    }
                })
                .map_err(engine_unavailable)?;
        }
        Ok(())
    }

    fn networks(&self) -> Result<std::sync::MutexGuard<'_, Networks>, Failure> {
        self.network.lock().map_err(engine_unavailable)
    }

    fn publications(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<Uuid, Publication>>, Failure> {
        self.publications.lock().map_err(engine_unavailable)
    }

    /// Each execution keeps its own polling thread so a blocked runtime
    /// operation leaves discovery responsive. A shared schedule admits
    /// only one read per project each period, including during handover.
    fn spawn_endpoint_reads(
        &self,
        generation: Uuid,
        work: PermanentWork,
    ) -> Result<std::thread::JoinHandle<Option<()>>, Failure> {
        let (reader, host) = (self.clone(), self.clone());
        let project = work.object.collection.project().ok_or_else(crypto_error)?;
        let mut condition = None;
        threads::spawn_reads(
            self.io.clone(),
            project_endpoints::READ_BOUND,
            project_endpoints::READ_PERIOD,
            move || {
                let reader = reader.clone();
                let (boot, sent) = reader.queue.sample().ok_or_else(crypto_error)?;
                let eligible = reader
                    .publications()?
                    .get(&generation)
                    .is_some_and(|publication| !publication.consumer_refused);
                let begin = eligible
                    && reader
                        .project_reads
                        .lock()
                        .map_err(engine_unavailable)?
                        .begin(project, boot, sent);
                // A read past its bound reaches `apply` with this context, so
                // it counts as failed in transit rather than vanishing.
                let context = begin.then_some((boot, sent));
                Ok((context, async move {
                    if !begin {
                        return Ok(None);
                    }
                    reader.endpoint_request(work).await.map(Some)
                }))
            },
            move |result| {
                let Ok(mut publications) = host.publications.lock() else {
                    return false;
                };
                if !publications.contains_key(&generation) {
                    return false;
                }
                let Ok((Some((boot, sent)), result)) = result else {
                    return true;
                };
                let Some(result) = result.transpose() else {
                    return true;
                };
                let Some((_, received)) =
                    host.queue.sample().filter(|(current, _)| *current == boot)
                else {
                    return true;
                };
                if result
                    .as_ref()
                    .is_err_and(project_endpoints::consumer_refused)
                {
                    if let Some(publication) = publications.get_mut(&generation) {
                        publication.consumer_refused = true;
                        publication.local_until = None;
                    }
                    if let Ok(assignment) = network::AssignmentId::try_from(generation) {
                        host.dns
                            .snapshot()
                            .fence_more(&BTreeSet::from([assignment]));
                    }
                    return true;
                }
                let degraded = match &result {
                    Err(Failure::Api(ErrorCode::RateLimited)) => {
                        Some("host_executor_endpoint_reads_rate_limited")
                    }
                    _ => None,
                };
                if degraded.is_some() && degraded != condition {
                    tracing::warn!(condition = degraded, project_id = %project.project_id,
                        "project endpoint reads rate limited");
                }
                condition = degraded;
                let Ok(mut projects) = host.project_reads.lock() else {
                    return false;
                };
                projects.by_project.retain(|scope, _| {
                    publications
                        .values()
                        .any(|entry| entry.work.object.collection.project() == Some(*scope))
                });
                let evidence = projects.by_project.entry(project).or_default();
                match result {
                    Ok(page) => evidence.set(page, sent, received),
                    Err(error) => evidence.failed(sent, &error),
                }
                true
            },
        )
        .map_err(engine_unavailable)
    }

    async fn endpoint_request(
        &self,
        work: PermanentWork,
    ) -> Result<project_endpoints::Page, Failure> {
        let (member, host) = (self.member()?, self.queue.subject);
        project_endpoints::request(&member, host, work, &self.project_exchange).await
    }

    fn member(&self) -> Result<member::MemberState, Failure> {
        self.identity.member()
    }

    fn ask_control(&self, request: placement::Request) -> Result<placement::Reply, Failure> {
        self.io.block_on(self.control_request(request))
    }

    async fn control_request(
        &self,
        request: placement::Request,
    ) -> Result<placement::Reply, Failure> {
        let member = self.member()?;
        let (subject, key) = member.local_identity()?;
        if subject != self.queue.subject {
            return Err(local("host_executor_enrolment_changed"));
        }
        let (probe, _unused) = mesh::probe_channel();
        member::contact_placement(&member, &key, request, probe).await
    }

    fn read_fence_floor(&self, executions: Vec<Uuid>) -> Result<Vec<Uuid>, Failure> {
        let request = placement::Request::FenceFloor {
            nonce: Uuid::new_v4(),
            executions,
        };
        let placement::Reply::FenceFloor { fenced, .. } = self.ask_control(request)? else {
            return Err(crypto_error());
        };
        Ok(fenced)
    }

    fn refresh_floor(&self, executions: Vec<Uuid>) -> Result<(), Failure> {
        if executions.is_empty() {
            return Ok(());
        }
        let fenced = self.read_fence_floor(executions)?;
        self.apply_floor(fenced)
    }

    /// Adds the fenced executions control returned to the local floor.
    fn apply_floor(&self, fenced: Vec<Uuid>) -> Result<(), Failure> {
        let fenced = fenced
            .into_iter()
            .map(network::AssignmentId::try_from)
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(engine_unavailable)?;
        fence_floor::add(
            self.dns.snapshot(),
            || Ok(self.local_floor(self.networks()?)),
            &fenced,
        )
    }

    fn local_floor<'a>(&self, network: std::sync::MutexGuard<'a, Networks>) -> LocalFloor<'a> {
        LocalFloor {
            network,
            path: self.queue.root.join("fence-floor.json"),
            subject: self.queue.subject,
        }
    }

    fn reap_finished(&self, done: &[Intent], fenced: &[Uuid]) -> Result<(), Failure> {
        let mut completed = Vec::new();
        for intent in done {
            if !self.queue.retirement_confirmed(intent, fenced) {
                continue;
            }
            match self.queue.prune_retired_sidecars(intent) {
                Ok(()) => completed.push(intent),
                Err(error) => tracing::debug!(condition = "host_executor_prune_deferred",
                    permit = intent.dispatch.work.permit.id, %error, "finished execution pruning deferred"),
            }
        }
        if completed.is_empty() {
            return Ok(());
        }
        let reaped = completed
            .iter()
            .map(|intent| network::AssignmentId::try_from(intent.generation))
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(engine_unavailable)?;
        let mut floor = self.local_floor(self.network.try_lock().map_err(engine_unavailable)?);
        fence_floor::remove(self.dns.snapshot(), &mut floor, &reaped)?;
        drop(floor);
        for intent in completed {
            // Preserve the done cut until its launchable queue entry is gone.
            self.queue
                .remove_execution_rows(intent, &["intent", "terminal-ack", "execution"])?;
        }
        Ok(())
    }

    /// Asks control now and then which finished containers this host may
    /// forget. The request and the removal have their own thread, so neither
    /// holds up a scan of the queue.
    fn poll_settled(&self, reaper: &mut Reaper, stopping: bool) {
        let now = std::time::Instant::now();
        let died = || Err(local("host_executor_engine_unavailable"));
        if let Some(asked) = reaper.settling.take_if(|asked| asked.is_finished()) {
            let left = asked.join().ok().flatten().unwrap_or_else(died);
            reaper.settled.record(now, left);
        }
        let Some(host) = self.containers.get() else {
            return;
        };
        let finished = || Some(host.runtime.try_lock().ok()?.finished());
        if stopping || reaper.settling.is_some() || !reaper.settled.due(now, finished) {
            return;
        }
        let host = self.clone();
        match threads::spawn("host-executor-settled", move || host.forget_settled()) {
            Ok(asked) => reaper.settling = Some(asked),
            Err(_) => reaper.settled.record(now, died()),
        }
    }

    /// Drops the container records of permits control has settled. The queue is
    /// read with the runtime locked, so an execution that arrives meanwhile
    /// cannot lose a record.
    fn forget_settled(&self) -> Result<usize, Failure> {
        let request = placement::Request::SettledPermits {
            nonce: Uuid::new_v4(),
        };
        let placement::Reply::SettledPermits { through, open, .. } = self.ask_control(request)?
        else {
            return Err(crypto_error());
        };
        let (through, open) = (settled::permit(through)?, settled::open(open)?);
        let mut runtime = self
            .container_host()?
            .runtime
            .lock()
            .map_err(engine_unavailable)?;
        let known = self.queue.known_permits()?;
        let busy = known
            .into_iter()
            .map(settled::permit)
            .collect::<Result<BTreeSet<_>, _>>()?;
        runtime
            .forget_settled(through, &open, |permit| busy.contains(&permit))
            .map_err(engine_unavailable)
    }

    /// Frees the network receipts of executions that left the queue. The
    /// journal is locked before the queue is read, so an execution that
    /// arrives meanwhile cannot lose a receipt.
    fn forget_finished(&self) -> Result<(), Failure> {
        let mut network = self.network.try_lock().map_err(engine_unavailable)?;
        let known = self.queue.known_permits()?;
        network
            .controller
            .forget(|operation| known.contains(&(operation.get() / 32)));
        Ok(())
    }

    fn run_intent(
        &mut self,
        intent: Intent,
        cut_file: PathBuf,
        old: Option<Cut>,
    ) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service | PermanentKind::Vm,
        } = work.object.collection
        else {
            // The container journal takes every record it does not name
            // otherwise for one of a service.
            return Err(local("host_executor_workload_unsupported"));
        };
        if Some(project.organisation_id) != self.settings.organisation {
            return Err(local("host_executor_organisation_mismatch"));
        }
        let scope = registry::RegistryProject {
            organisation: project
                .organisation_id
                .try_into()
                .map_err(engine_unavailable)?,
            project: project.project_id.try_into().map_err(engine_unavailable)?,
        };
        let execution = settled::execution(work, intent.dispatch.assignment_id)?;
        if work.permit.id > u64::MAX / 32 - 1 {
            return Err(local("host_executor_invalid_permit"));
        }
        let recovering = old.is_some();
        let mut cut = old.unwrap_or_else(|| Cut::new(intent.generation));
        let project_id = project.project_id.try_into().map_err(engine_unavailable)?;
        // Local and routed networks are both named by the committed slice
        // generation. Control allocates a new slice, with a new generation,
        // after the host cleans an old one, so a retired network of either
        // mode never blocks the next placement of the same project.
        let network_binding = if recovering {
            None
        } else {
            let binding = self.routed_binding(work, project_id)?;
            cut.network_generation = Some(binding.network.generation);
            self.settings.routed_network.is_some().then_some(binding)
        };
        let network_id = network::Network {
            project: project_id,
            generation: cut.network_generation.unwrap_or(NonZeroU64::MIN),
        };
        if recovering && cut.attach_issued && cut.network_generation.is_none() {
            return Err(local("host_executor_network_binding_unconfirmed"));
        }
        let assignment = intent.generation.try_into().map_err(engine_unavailable)?;
        let private = self.queue.root.join(intent.generation.to_string());
        let exit_path = private.join("natural-exit.json");
        if recovering {
            if let Some(armed) = self.queue.renewed_deadline(&intent) {
                cut.armed_deadline = armed;
            }
            let contained = self.contained.lock().map_err(engine_unavailable)?;
            if cut.may_have_started
                && !cut.done
                && cut.recover_exits(&exit_path, contained.at, || {
                    if is_machine(&intent) {
                        return Ok(Vec::new());
                    }
                    Ok(self
                        .container_host()?
                        .runtime
                        .try_lock()
                        .map_err(engine_unavailable)?
                        .exits_before_fence(execution, &contained.cutoffs)
                        .unwrap_or_default())
                })?
            {
                save(&cut_file, &cut, true)?;
            }
            drop(contained);
            return self.cleanup(
                &intent, execution, network_id, assignment, &private, &cut_file, &mut cut, true,
            );
        }
        // Once the cut exists, recovery only cleans up or publishes a refusal.
        save(&cut_file, &cut, false)?;
        let launch = LaunchClock::take(&self.queue, work);
        let started = (|| {
            let member = self.member()?;
            let (subject, key) = member.local_identity()?;
            if subject != self.queue.subject {
                return Err(local("host_executor_enrolment_changed"));
            }
            let checkpoint = member.verified_checkpoint()?;
            // Before any control contact, which would only answer unavailable.
            let (roster, epoch) = control_voters(checkpoint)?;
            let trust = HostRenewalTrust::from_verified_checkpoint(checkpoint, epoch.0)
                .ok_or_else(crypto_error)?;
            after_rate_limit(|| self.refresh_floor(vec![intent.generation]))?;
            if self
                .networks()?
                .floors
                .fenced_assignments
                .contains(&assignment)
            {
                return Err(local("host_executor_assignment_fenced"));
            }
            let target = ss::Target {
                installation: subject.installation_id,
                host: subject.node_id,
                workload: intent.dispatch.assignment_id,
            };
            let placement = ss::Placement {
                epoch: epoch.get(),
                incarnation: subject.incarnation,
                generation: work.generation(),
            };
            let boot = self.queue.sample().ok_or_else(crypto_error)?.0;
            let policy = roster.policy(wire::LeaseDuration(LEASE_DURATION_NS));
            let config = wire::ConfigurationInput {
                roster: &roster,
                duration: policy.duration,
                authenticated_digest: roster.configuration_digest(policy.duration),
            };

            private_file::private_state_dir(&private).map_err(engine_unavailable)?;
            let engine = match self.machine(&intent, assignment)? {
                Some(machine) => {
                    launch.reached("disk_ready");
                    Engine::Machine(machine)
                }
                None => Engine::Containers {
                    runtime: Arc::clone(&self.container_host()?.runtime),
                    watchdog: Mutex::new(None),
                    kept: self.kept(&intent),
                },
            };
            let owner = SupervisorToken::issue();
            // A full /run must not stop a healthy workload, so the record
            // continues on the disk when it cannot be written in memory.
            let mut store = match self.queue.live_execution(intent.generation) {
                Ok(memory) => {
                    ss::FileStore::new(memory.join("authority")).with_fallback(private.clone())
                }
                Err(_) => ss::FileStore::new(private.join("authority")),
            };
            let first = ss::FirstPlacement::from_verified_new_placement(
                ss::AppliedPlacement { target, placement },
                owner,
            )
            .with_renewal_configuration(config)
            .map_err(engine_unavailable)?;
            store.provision(first).map_err(engine_unavailable)?;
            let instance = InstanceHandle::issue(target.installation, target.workload);
            let driver = Arc::new(ExecutionDriver {
                instance: instance.clone(),
                generation: intent.generation,
                epoch,
                execution,
                clock: BootClock::open().ok_or_else(crypto_error)?,
                engine,
                writers: self.writers.clone(),
                work: intent.dispatch.work,
                owner,
                phase: Mutex::new(Phase::Empty),
                armed_until: Default::default(),
                forced: Default::default(),
                exit: Mutex::new(None),
                exit_path,
            });
            let mut binding = ss::DriverBinding::recover(
                Arc::clone(&driver),
                &mut store,
                instance,
                ss::Config {
                    target,
                    boot,
                    timing: timing()?,
                    protected: true,
                    has_other_node: true,
                },
                Duration::from_secs(8),
            )
            .map_err(engine_unavailable)?;
            binding
                .apply_renewal_configuration(Some(config))
                .map_err(engine_unavailable)?;
            let request = binding
                .record_placement_request()
                .map_err(engine_unavailable)?;
            let challenge = first_placement::Claim {
                nonce: Uuid::new_v4(),
                work,
                launch: container_launch_digest(&intent.dispatch.spec, &intent.dispatch.images),
                heartbeat: wire::Heartbeat {
                    execution: wire::Execution {
                        target,
                        placement,
                        generation: intent.generation,
                    },
                    request,
                    policy,
                    term_floor: roster.id.term,
                },
                retry: false,
            };
            let (probe, _unused) = mesh::probe_channel();
            let reply = after_rate_limit(|| {
                self.io.block_on(member::contact_placement(
                    &member,
                    &key,
                    placement::Request::Authorize {
                        claim: Box::new(challenge),
                    },
                    probe.clone(),
                ))
            })
            .inspect_err(|error| {
                let disabled = matches!(
                    error,
                    Failure::Local(canaverald::CONTAINER_RENEWAL_DISABLED)
                );
                if let Some(directory) = self.status_directory.as_deref().filter(|_| disabled) {
                    crate::local_status::report_executor_renewal_refusal(directory);
                }
                let field = match error {
                    Failure::Api(ErrorCode::InvalidRequest) => "admission",
                    Failure::Api(ErrorCode::PermanentReportAuthority) => "claim.work",
                    _ => "",
                };
                tracing::warn!(
                    condition = if disabled {
                        "ordinary_renewal_disabled"
                    } else {
                        "host_executor_execution_held"
                    },
                    service = %work.object.id,
                    request = "authorize",
                    path = "placement_v1/authorize",
                    field,
                    %error,
                    "container execution held at first-placement authority"
                );
            })?;
            let placement::Reply::Authority { grant } = reply else {
                return Err(crypto_error());
            };
            // Whichever voter leads. The contact held it to its certificate,
            // and the lease counts for every voter of the list.
            let issuer = grant
                .issuer()
                .and_then(|voter| checkpoint.peers.get(&voter))
                .ok_or_else(crypto_error)?
                .identity;
            let issuer = NodeActor {
                node_id: issuer.node_id,
                incarnation: issuer.incarnation,
            };
            let authority = grant.verify(challenge, subject, issuer, checkpoint)?;
            if !matches!(
                binding.dispatch(ss::Event::Authority(&authority)).outcome,
                Some(ss::Outcome::Accepted(_))
            ) {
                return Err(local("host_executor_first_placement_refused"));
            }
            launch.reached("authorized");

            if driver.machine().is_none()
                && !self.container_host()?.output.register(work, execution)
            {
                tracing::warn!(
                    condition = "host_executor_output_replica_limit",
                    permit = work.permit.id,
                    "container output unavailable"
                );
            }
            let started = self.prepare_and_run(
                &intent,
                scope,
                network_id,
                network_binding.as_ref(),
                assignment,
                &private,
                &cut_file,
                &mut cut,
                &driver,
                &mut binding,
                trust,
                &launch,
            );
            drop(binding);
            driver.wind_down();
            keep_exit(&driver, &mut cut, &cut_file)?;
            started
        })();
        if let Err(error) = &started {
            if !cut.may_have_started {
                cut.refusal = Some(refusal_condition(error).to_owned());
                // Before publishing a terminal refusal, make the cause and
                // the no-release cut independently recoverable.
                save(&cut_file, &cut, true)?;
            }
        }
        let cleanup = self.cleanup(
            &intent, execution, network_id, assignment, &private, &cut_file, &mut cut, false,
        );
        started.and(cleanup)
    }

    fn kept(&self, intent: &Intent) -> Option<driver::Kept> {
        let RemoteDispatch {
            work, spec, images, ..
        } = &intent.dispatch;
        let keeper = self.keeper.get()?.clone()?;
        Some(driver::Kept {
            keeper,
            service: work.object.id,
            launch: container_launch_digest(spec, images).bytes(),
        })
    }

    /// Goes on with a replica that the previous executor of this host
    /// started. It keeps its permit and its lease, so control sees nothing
    /// but later renewals. When anything about it cannot be confirmed, it
    /// ends as any other replica does.
    fn go_on(
        &mut self,
        intent: Intent,
        cut_file: PathBuf,
        mut cut: Cut,
        takeover: takeover::Takeover,
    ) -> Result<(), Failure> {
        let work = intent.dispatch.work;
        let assignment = intent.generation.try_into().map_err(engine_unavailable)?;
        let private = self.queue.root.join(intent.generation.to_string());
        let network_id = takeover.endpoint.spec.network;
        let execution = settled::execution(work, intent.dispatch.assignment_id)?;
        if let Some(armed) = self.queue.renewed_deadline(&intent) {
            cut.armed_deadline = armed;
        }
        // Held until this copy has ended, as after a launch.
        let asking = (internet::egress(&intent.dispatch.spec) == network::Egress::Outbound)
            .then(|| self.internet.still_asks());
        let ran = self.resume(
            &intent, network_id, assignment, &private, &cut_file, &mut cut, takeover,
        );
        drop(asking);
        let cleanup = self.cleanup(
            &intent, execution, network_id, assignment, &private, &cut_file, &mut cut, true,
        );
        ran.and(cleanup)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    fn resume(
        &self,
        intent: &Intent,
        network_id: network::Network,
        assignment: network::AssignmentId,
        private: &Path,
        cut_file: &Path,
        cut: &mut Cut,
        takeover: takeover::Takeover,
    ) -> Result<(), Failure> {
        let takeover::Takeover {
            guard,
            deadline,
            endpoint,
        } = takeover;
        let work = intent.dispatch.work;
        let unconfirmed = || local("host_executor_resume_authority_unconfirmed");
        let member = self.member()?;
        let subject = member.local_identity()?.0;
        if subject != self.queue.subject {
            return Err(local("host_executor_enrolment_changed"));
        }
        let checkpoint = member.verified_checkpoint()?;
        let (roster, epoch) = control_voters(checkpoint)?;
        let trust = HostRenewalTrust::from_verified_checkpoint(checkpoint, epoch.0)
            .ok_or_else(crypto_error)?;
        let target = ss::Target {
            installation: subject.installation_id,
            host: subject.node_id,
            workload: intent.dispatch.assignment_id,
        };
        let placement = ss::Placement {
            epoch: epoch.get(),
            incarnation: subject.incarnation,
            generation: work.generation(),
        };
        let memory = self
            .queue
            .live_execution(intent.generation)
            .map_err(engine_unavailable)?;
        let mut store =
            ss::FileStore::new(memory.join("authority")).with_fallback(private.to_owned());
        let record = ss::Store::load(&store).map_err(|_| unconfirmed())?;
        // Another policy would switch its renewals off for good.
        if record.target != target
            || record.placement != placement
            || record.pinned_renewal_policy()
                != Some(roster.policy(wire::LeaseDuration(LEASE_DURATION_NS)))
        {
            return Err(unconfirmed());
        }
        let exit_path = private.join("natural-exit.json");
        let instance = InstanceHandle::issue(target.installation, target.workload);
        let driver = Arc::new(ExecutionDriver {
            instance: instance.clone(),
            generation: intent.generation,
            epoch,
            execution: settled::execution(work, intent.dispatch.assignment_id)?,
            clock: BootClock::open().ok_or_else(crypto_error)?,
            engine: Engine::Containers {
                runtime: Arc::clone(&self.container_host()?.runtime),
                watchdog: Mutex::new(Some(guard)),
                kept: self.kept(intent),
            },
            writers: self.writers.clone(),
            work,
            owner: record.supervisor_token,
            phase: Mutex::new(Phase::Released),
            armed_until: deadline.into(),
            forced: Default::default(),
            exit: Mutex::new(NaturalExit::recover(&exit_path, intent.generation)),
            exit_path,
        });
        let mut binding = ss::DriverBinding::resume(
            Arc::clone(&driver),
            &mut store,
            instance,
            ss::Config {
                target,
                boot: self.queue.sample().ok_or_else(crypto_error)?.0,
                timing: timing()?,
                protected: true,
                has_other_node: true,
            },
            Duration::from_secs(8),
            ss::GuardedRun {
                generation: intent.generation,
                due: Instant(deadline),
            },
        )
        .map_err(engine_unavailable)?;
        binding
            .apply_renewal_configuration(Some(trust.configuration()))
            .map_err(engine_unavailable)?;
        if !self
            .container_host()?
            .output
            .register(work, driver.execution)
        {
            tracing::warn!(
                condition = "host_executor_output_replica_limit",
                permit = work.permit.id,
                "container output unavailable"
            );
        }
        let namespace = Arc::new(File::open(private.join("netns")).map_err(engine_unavailable)?);
        let attached = Attached {
            handle: endpoint.handle,
            installed: endpoint.spec.deadline.ok_or_else(unconfirmed)?,
            entrance: clients::Entrance::of(
                &intent.dispatch.spec.workload,
                Arc::clone(&namespace),
                self.bridges()?,
                endpoint.address,
                None,
            ),
            probes: super::probes::Probes::open(&self.queue, intent, namespace, endpoint.address)?,
        };
        let ending = Ending {
            driver: &driver,
            intent,
            network_id,
            assignment,
            private,
            cut_file,
        };
        let ran = self.supervise(&ending, attached, cut, &mut binding, trust);
        drop(binding);
        keep_exit(&driver, cut, cut_file)?;
        ran
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    fn prepare_and_run(
        &mut self,
        intent: &Intent,
        scope: registry::RegistryProject,
        network_id: network::Network,
        network_binding: Option<&routed::Binding>,
        assignment: network::AssignmentId,
        private: &Path,
        cut_file: &Path,
        cut: &mut Cut,
        driver: &Arc<ExecutionDriver>,
        binding: &mut ss::DriverBinding<'_, ExecutionDriver, ss::FileStore>,
        trust: HostRenewalTrust,
        launch: &LaunchClock,
    ) -> Result<(), Failure> {
        let egress = internet::egress(&intent.dispatch.spec);
        // Held until this copy has ended.
        let asking = match egress {
            network::Egress::Outbound => Some(self.internet.ask()?),
            network::Egress::None => None,
        };
        // Only services get the secrets that they name.
        let (mut containers, secrets) = if driver.machine().is_some() {
            (None, None)
        } else {
            let PermanentConfig::Service(service) = &intent.dispatch.spec.workload else {
                return Err(local("host_executor_workload_unsupported"));
            };
            let (directory, mounts) = self
                .secrets_directory(service, scope, driver.execution, private)?
                .unzip();
            let models = self.mount_models(service, scope, driver.execution, private)?;
            let ready = self.ready_images(
                intent,
                service,
                scope,
                driver.execution,
                (mounts.unwrap_or_default(), models),
                launch,
            )?;
            (Some(ready), directory.map(|directory| (directory, service)))
        };
        if let Some(asking) = &asking {
            asking.opened(internet::OPENING)?;
        }
        let work = intent.dispatch.work;
        // As late as possible, so a slow image download does not start the
        // containers with a value that was replaced meanwhile.
        if let (Some((directory, service)), Some((spec, _))) = (&secrets, &mut containers) {
            self.fill_secrets(directory, work, service, spec)?;
            launch.reached("secrets_ready");
        }
        let op = |offset| driver.operation(offset).operation;
        let attachment = intent.generation.try_into().map_err(engine_unavailable)?;
        let subnet = {
            let mut managed = self.networks()?;
            let Networks { controller, floors } = &mut *managed;
            if let Some(subnet) = controller
                .active_subnet(network_id, floors)
                .map_err(engine_unavailable)?
            {
                subnet
            } else {
                // Only new work reaches this path, after routed_binding
                // confirmed the assignment and slice for this permit. Images
                // may have taken long since, so the lease must still hold.
                let lease = binding
                    .report()
                    .authority
                    .ok_or_else(|| local("host_executor_lease_unavailable"))?;
                let until = attachment_deadline(binding.report().origin.boot, lease.due)?;
                if !until.valid_at(controller.clock().map_err(engine_unavailable)?) {
                    return Err(local("host_executor_lease_unavailable"));
                }
                let command = network::Command::EnsureAssigned {
                    network: network_id,
                    routed: network_binding.map(|binding| binding.subnet),
                    assignment,
                    attachment,
                };
                let network::Outcome::Ensured(subnet) = managed.execute(op(6), command, None)?
                else {
                    return Err(local("host_executor_network_unavailable"));
                };
                subnet
            }
        };
        let namespace_path = private.join("netns");
        let resolver_path = private.join("resolv.conf");
        self.create_namespace(&namespace_path, &resolver_path, subnet.gateway())?;
        let probe_namespace = File::open(&namespace_path).map_err(engine_unavailable)?;
        let namespace =
            network::NetNamespace::new(probe_namespace.try_clone().map_err(engine_unavailable)?)
                .map_err(engine_unavailable)?;
        if let Some((spec, images)) = containers {
            let pins = containers::AttachedNetwork::open(
                scope,
                driver.execution,
                &namespace_path,
                &resolver_path,
                subnet.gateway(),
            )
            .map_err(engine_unavailable)?;
            let result = self
                .container_host()?
                .runtime
                .lock()
                .map_err(engine_unavailable)?
                .create_with_registry_images_and_network(
                    scope,
                    driver.operation(1),
                    spec,
                    images,
                    pins,
                    &container_floors(),
                )
                .map_err(engine_unavailable)?;
            if result != containers::Outcome::Applied(containers::Effect::Create) {
                let foreign = |previous| self.report_foreign_namespace(previous);
                let refusal = prepare_refusal(&result, || self.namespace_claim(), foreign);
                return Err(local(refusal));
            }
            launch.reached("created");
        }
        let deadline = binding
            .report()
            .authority
            .ok_or_else(|| local("host_executor_lease_unavailable"))?;
        let installed = attachment_deadline(binding.report().origin.boot, deadline.due)?;
        if network_binding.is_some_and(|binding| binding.subnet != subnet) {
            return Err(local("host_executor_network_binding_unconfirmed"));
        }
        let attachment_spec = network::AttachmentSpec {
            network: network_id,
            assignment,
            attachment,
            service: format!("svc-{}", work.object.id)
                .try_into()
                .map_err(engine_unavailable)?,
            replica: format!("svc-{}-{}", work.object.id, work.replica)
                .try_into()
                .map_err(engine_unavailable)?,
            egress,
            deadline: Some(installed),
        };
        let attachment = if let Some(binding) = network_binding {
            network::Command::AttachRouted(attachment_spec, binding.address)
        } else {
            network::Command::Attach(attachment_spec)
        };
        let network::Outcome::Attached(handle, address) = cut.issue(
            recovery::Effect::Attach,
            |cut| save(cut_file, cut, true),
            || {
                self.networks()?
                    .execute(op(7), attachment, Some(&namespace))
            },
        )?
        else {
            return Err(local("host_executor_attachment_unconfirmed"));
        };
        launch.reached("network_attached");
        #[cfg(all(test, feature = "native-host-fixture"))]
        if let Some(control) = &self.fixture_control {
            use std::sync::atomic::Ordering;
            let _ = control.first_cutoff_ms.compare_exchange(
                0,
                installed.millis.get(),
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
        tracing::debug!(
            permit = work.permit.id,
            lease_due_ns = deadline.due.0,
            attachment_due_ms = installed.millis.get(),
            "installed first certified project attachment deadline"
        );
        cut.attachment = Some(handle);
        save(cut_file, cut, true)?;
        if let Some(binding) = network_binding {
            self.activate_routed(work, binding)?;
        }
        if let Some(machine) = driver.machine() {
            self.prepare_machine(machine, intent, private, handle, &namespace)?;
            launch.reached("created");
        }
        after_rate_limit(|| self.refresh_floor(vec![intent.generation]))?;
        if self
            .networks()?
            .floors
            .fenced_assignments
            .contains(&assignment)
        {
            return Err(local("host_executor_assignment_fenced"));
        }
        let probe_namespace = Arc::new(probe_namespace);
        let screen = driver.machine().and_then(|machine| machine.screen());
        let entrance = clients::Entrance::of(
            &intent.dispatch.spec.workload,
            Arc::clone(&probe_namespace),
            self.bridges()?,
            address,
            screen,
        );
        let probes = super::probes::Probes::open(&self.queue, intent, probe_namespace, address)?;
        // Its images can have taken long, and the runtime can be gone since.
        self.look_before_start(driver.machine().is_some())?;
        let starts = self.offers.admit_start(driver.machine().is_some())?;
        let started = cut.issue(
            recovery::Effect::Start,
            |cut| save(cut_file, cut, true),
            || {
                driver.set_phase(Phase::Prepared)?;
                Ok(binding.dispatch(ss::Event::Start))
            },
        )?;
        if started.report.inventory.state() != VmState::Running {
            return Err(local("host_executor_start_unconfirmed"));
        }
        // From now on it shows that the runtime is in use.
        drop(starts);
        launch.reached("task_started");
        cut.start_confirmed = true;
        cut.armed_deadline = started.report.inventory.armed().map(|armed| ArmedDeadline {
            boot: started.report.origin.boot,
            due: armed.deadline.due,
        });
        save(cut_file, cut, true)?;
        let ending = Ending {
            driver,
            intent,
            network_id,
            assignment,
            private,
            cut_file,
        };
        let attached = Attached {
            handle,
            installed,
            entrance,
            probes,
        };
        self.supervise(&ending, attached, cut, binding, trust)
    }

    /// Keeps a running replica under its lease, from the moment that it
    /// started or that this executor took it over, until it ends.
    fn supervise(
        &self,
        ending: &Ending<'_>,
        attached: Attached,
        cut: &mut Cut,
        binding: &mut ss::DriverBinding<'_, ExecutionDriver, ss::FileStore>,
        mut trust: HostRenewalTrust,
    ) -> Result<(), Failure> {
        let &Ending {
            driver,
            intent,
            network_id,
            assignment,
            ..
        } = ending;
        let Attached {
            handle,
            mut installed,
            entrance,
            mut probes,
        } = attached;
        let work = intent.dispatch.work;
        self.publications()?.insert(
            intent.generation,
            Publication {
                network: network_id,
                work,
                handle,
                entrance,
                local_until: None,
                consumer_refused: false,
                local_name: None,
                deadline: None,
            },
        );
        let reads = self.spawn_endpoint_reads(intent.generation, work)?;

        // Fence-floor reads and renewals wait for control on threads of
        // their own: the loop keeps observing the task, so its receipt and
        // its local DNS bound stay current while control answers.
        let mut renew = Some(member::HeartbeatWorker::default());
        let mut floor_read: Option<FloorRead> = None;
        let mut renewal: Option<(wire::Heartbeat, RenewalThread)> = None;
        let mut next = std::time::Instant::now();
        // The supervisor boot, lease due and last observation of the task.
        let mut lease: Option<(Uuid, Instant, Instant)> = None;
        let mut last_renewal = None;
        loop {
            #[cfg(all(test, feature = "native-host-fixture"))]
            if let Some(control) = &self.fixture_control {
                use std::sync::atomic::Ordering;
                if control.park.load(Ordering::Acquire) {
                    control.parked.store(true, Ordering::Release);
                    while control.park.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            if driver.machine().is_none() && self.container_host()?.runtime.try_lock().is_err() {
                // Another execution's native mutation can hold the runtime.
                // No tick observes the task meanwhile, so the receipt lapses
                // a receipt period after the last observation.
                if let Some((boot, due, observed)) = lease {
                    let cutoff = Instant(installed.millis.get() * 1_000_000);
                    self.keep_started(intent, boot, observed, due, cutoff, Duration::ZERO)?;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            // A failed sample anchors no extension.
            let before = self.queue.sample().map_or(Instant(0), |(_, now)| now);
            if let Some(publication) = self.publications()?.get_mut(&intent.generation) {
                publication.record_deadline(before);
            }
            let tick = binding.dispatch(ss::Event::Tick);
            let report = tick.report;
            let detail = (
                tick.outcome,
                report.inventory.state(),
                last_renewal,
                installed.millis.get(),
            );
            let due = match liveness::after_observation(
                report.inventory.armed().map(|armed| armed.deadline.due),
                report.inventory.state() == VmState::Running,
                report
                    .protected_lease_expired
                    .is_some_and(|expiry| expiry.execution == intent.generation),
                driver.exit.lock().is_ok_and(|exit| exit.is_some()),
            ) {
                liveness::TickVerdict::Running(due) => due,
                liveness::TickVerdict::Ended(loss) => {
                    if let Some(loss) = loss {
                        self.queue.record_authority_loss(intent, loss, &detail)?;
                    }
                    return Ok(());
                }
            };
            let observed = liveness::observation_anchor(report.inventory.observed_at(), before);
            lease = Some((report.origin.boot, due, observed));
            let certified = attachment_deadline(report.origin.boot, due)?;
            if certified.millis > installed.millis {
                let mut managed = self.networks()?;
                let Networks { controller, floors } = &mut *managed;
                let result = controller.renew_deadline(handle, installed, certified, floors);
                drop(managed);
                let after = if matches!(result, Ok(network::Outcome::Updated)) {
                    Some(certified.millis.get())
                } else {
                    None
                };
                tracing::debug!(
                    permit = work.permit.id,
                    lease_due_ns = due.0,
                    previous_attachment_due_ms = installed.millis.get(),
                    requested_attachment_due_ms = certified.millis.get(),
                    installed_attachment_due_ms = after,
                    ?result,
                    "project attachment renewal"
                );
                if after.is_some() {
                    installed = certified;
                } else {
                    // Another execution's fence holds the shared controller
                    // until its own cleanup fences that endpoint locally.
                    let transient = matches!(
                        result,
                        Ok(network::Outcome::Refused(
                            network::Refusal::Held | network::Refusal::Stale
                        ))
                    );
                    let now = self
                        .queue
                        .sample()
                        .map_or(Instant(u64::MAX), |(_, now)| now);
                    let cutoff = Instant(installed.millis.get() * 1_000_000);
                    let fenced_here = self
                        .networks()?
                        .floors
                        .fenced_assignments
                        .contains(&assignment);
                    match liveness::after_unconfirmed_renewal(fenced_here, transient, cutoff, now) {
                        liveness::DeadlineRenewal::Retry => {}
                        liveness::DeadlineRenewal::Fenced => {
                            self.end_cleanly(ending, due);
                            self.queue.record_authority_loss(
                                intent,
                                liveness::AuthorityLoss::AssignmentFenced,
                                &(result, intent.generation),
                            )?;
                            return Ok(());
                        }
                        liveness::DeadlineRenewal::Lost => {
                            self.queue.record_authority_loss(
                                intent,
                                liveness::AuthorityLoss::AttachmentRenewalUnconfirmed,
                                &(result, installed.millis.get(), now.0),
                            )?;
                            return Err(local("host_executor_attachment_renewal_unconfirmed"));
                        }
                    }
                }
            }
            let cutoff = Instant(installed.millis.get() * 1_000_000);
            let Some((_, now)) = self.queue.sample() else {
                self.queue.record_authority_loss(
                    intent,
                    liveness::AuthorityLoss::ClockUnavailable,
                    &installed.millis.get(),
                )?;
                return Ok(());
            };
            if now >= cutoff {
                self.queue.record_authority_loss(
                    intent,
                    liveness::AuthorityLoss::AttachmentCutoff,
                    &(due.0, installed.millis.get(), now.0),
                )?;
                return Ok(());
            }
            let boot = report.origin.boot;
            self.keep_started(intent, boot, observed, due, cutoff, Duration::ZERO)?;
            // The resolver answers for this replica only while this loop
            // keeps seeing the task, and its probes, pass.
            // ... and never past the attachment's kernel deadline.
            let local_until = match probes.pass(&self.queue, intent) {
                Ok(()) => project_endpoints::local_bound(probes.publication_expiry(now), cutoff),
                Err(error) => {
                    tracing::warn!(condition = "host_executor_probe_unavailable", %error, "service probe unavailable");
                    None
                }
            };
            if let Some(publication) = self.publications()?.get_mut(&intent.generation) {
                publication.local_until = local_until;
                publication.deadline = Some(cutoff);
                let project = publication.work.object.collection.project();
                let projects = self.project_reads.lock().map_err(engine_unavailable)?;
                let evidence = project.and_then(|project| projects.by_project.get(&project));
                let work = publication.work;
                let answered = project_endpoints::local_name(evidence, now, work, local_until);
                publication.record_local_name(answered, || {
                    project_endpoints::missing_row(evidence?, now, work)
                });
            }
            // The publication outlives this loop, so its reads cannot have ended:
            // without them the replica would serve SERVFAIL until withdrawn.
            if reads.is_finished() {
                tracing::error!(
                    thread = "host-endpoint-reads",
                    condition = "host_executor_endpoint_reads_stopped",
                    permit = work.permit.id,
                    "endpoint reads stopped; ending the execution"
                );
                return Err(local("host_executor_endpoint_reads_stopped"));
            }
            if floor_read.is_none() && renewal.is_none() && std::time::Instant::now() >= next {
                let fenced_here = self
                    .networks()?
                    .floors
                    .fenced_assignments
                    .contains(&assignment);
                if fenced_here {
                    self.end_cleanly(ending, due);
                    self.queue.record_authority_loss(
                        intent,
                        liveness::AuthorityLoss::AssignmentFenced,
                        &intent.generation,
                    )?;
                    return Ok(());
                }
                let host = self.clone();
                let generation = intent.generation;
                floor_read = Some(
                    threads::spawn("host-executor-fence-floor", move || {
                        host.read_fence_floor(vec![generation])
                    })
                    .map_err(engine_unavailable)?,
                );
            }
            if floor_read.as_ref().is_some_and(|read| read.is_finished()) {
                let read = floor_read.take().expect("finished fence-floor read").join();
                let local = self
                    .networks()?
                    .floors
                    .fenced_assignments
                    .contains(&assignment);
                if liveness::assignment_fenced(local, || {
                    // A panicked read was reported by name; the next period retries.
                    self.apply_floor(read.ok().flatten()?.ok()?).ok()?;
                    let network = self.networks().ok()?;
                    Some(network.floors.fenced_assignments.contains(&assignment))
                }) {
                    self.end_cleanly(ending, due);
                    self.queue.record_authority_loss(
                        intent,
                        liveness::AuthorityLoss::AssignmentFenced,
                        &intent.generation,
                    )?;
                    return Ok(());
                }
                // Control renews only for its current voters. A task whose
                // voters changed keeps its deadline until it has followed.
                let member = self.member()?;
                let followed = member.follow_voters(&mut trust, |previous, next| {
                    binding.activate_renewal_configuration(previous, next)
                });
                match followed {
                    None => {}
                    Some(Ok(())) => tracing::info!(
                        condition = "host_executor_voters_followed",
                        permit = work.permit.id,
                        roster = trust.configuration().roster.id.index,
                        "container follows the current control nodes"
                    ),
                    Some(Err(outcome)) => tracing::warn!(
                        condition = "host_executor_voters_not_followed",
                        permit = work.permit.id,
                        ?outcome,
                        "container cannot follow the current control nodes"
                    ),
                }
                let request = binding.renewal_client().record_request(None);
                match (
                    self.queue.track_renewal_recording(intent, request)?,
                    renew.take(),
                ) {
                    (Some(heartbeat), Some(mut worker)) => {
                        let (_, key) = member.local_identity()?;
                        let io = Arc::clone(&self.io);
                        let clock = self.queue.clock.clone();
                        let submit = move || {
                            let response = io.block_on(member::submit_heartbeat(
                                &member,
                                &key,
                                heartbeat,
                                clock.as_deref(),
                                &mut worker,
                            ));
                            (response, worker)
                        };
                        renewal = Some((
                            heartbeat,
                            threads::spawn("host-executor-renewal", submit)
                                .map_err(engine_unavailable)?,
                        ));
                    }
                    (_, worker) => {
                        renew = worker;
                        next = std::time::Instant::now() + Duration::from_secs(4);
                    }
                }
            }
            if renewal
                .as_ref()
                .is_some_and(|(_, submit)| submit.is_finished())
            {
                let (heartbeat, submit) = renewal.take().expect("finished renewal");
                let (response, worker) = submit
                    .join()
                    .ok()
                    .flatten()
                    .ok_or_else(|| local("host_executor_renewal_thread_failed"))?;
                renew = Some(worker);
                next = std::time::Instant::now() + Duration::from_secs(4);
                if let Some(response) = response.as_ref() {
                    let renewed = binding.dispatch(ss::Event::Renewal(response));
                    let armed_deadline =
                        renewed.report.inventory.armed().map(|armed| ArmedDeadline {
                            boot: renewed.report.origin.boot,
                            due: armed.deadline.due,
                        });
                    if cut.armed_deadline != armed_deadline {
                        cut.armed_deadline = armed_deadline;
                        self.queue.save_renewed_deadline(intent, armed_deadline)?;
                    }
                    // Dispatch checks inventory before applying a grant.
                    // A workload can exit while the reply is in flight.
                    if let liveness::TickVerdict::Ended(loss) = liveness::after_observation(
                        renewed
                            .report
                            .inventory
                            .armed()
                            .map(|armed| armed.deadline.due),
                        renewed.report.inventory.state() == VmState::Running,
                        renewed
                            .report
                            .protected_lease_expired
                            .is_some_and(|expiry| expiry.execution == intent.generation),
                        driver.exit.lock().is_ok_and(|exit| exit.is_some()),
                    ) {
                        if let Some(loss) = loss {
                            self.queue.record_authority_loss(
                                intent,
                                loss,
                                &(renewed.outcome, renewed.report.inventory.state()),
                            )?;
                        }
                        return Ok(());
                    }
                    #[cfg(all(test, feature = "native-host-fixture"))]
                    if let (Some(control), Some(ss::Outcome::Accepted(deadline))) =
                        (&self.fixture_control, renewed.outcome)
                    {
                        if deadline.due > due {
                            *control
                                .extended_leases
                                .lock()
                                .unwrap()
                                .entry(work.permit.id)
                                .or_default() += 1;
                        }
                    }
                    tracing::debug!(
                        permit = work.permit.id,
                        challenge = heartbeat.request.challenge,
                        lease_due_before_ns = due.0,
                        lease_due_after_ns = renewed.report.inventory.armed().map(|lease| lease.deadline.due.0),
                        outcome = ?renewed.outcome,
                        "supervisor processed lease renewal"
                    );
                    if renewed.outcome.is_some_and(|outcome| {
                        !matches!(outcome, ss::Outcome::Accepted(_) | ss::Outcome::Replay(_))
                    }) {
                        tracing::warn!(
                            condition = "host_executor_renewal_refused",
                            permit = work.permit.id,
                            outcome = ?renewed.outcome,
                            lease_due_ns = due.0,
                            "supervisor refused a lease renewal"
                        );
                    }
                    last_renewal = renewed.outcome;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn ready_images(
        &self,
        intent: &Intent,
        service: &ServiceSpec,
        scope: registry::RegistryProject,
        execution: containers::Execution,
        inputs: Inputs,
        launch: &LaunchClock,
    ) -> Result<(containers::ReplicaSpec, Vec<registry::PulledImage>), Failure> {
        let (spec, images) = self
            .io
            .block_on(self.pull(intent, service, scope, execution, inputs))?;
        launch.reached("images_pulled");
        // Unpack before taking the runtime that every other execution needs
        // to observe its task: create then finds the images ready. The first
        // replica of an organisation on this host still unpacks inside create.
        self.prepare_images(intent.dispatch.work, execution, &images)?;
        launch.reached("images_ready");
        Ok((spec, images))
    }

    fn create_namespace(
        &self,
        namespace: &Path,
        resolver: &Path,
        gateway: Ipv4Addr,
    ) -> Result<(), Failure> {
        private_file::write_durable(namespace, b"", false).map_err(engine_unavailable)?;
        let target = namespace.to_owned();
        std::thread::Builder::new()
            .name("host-executor-netns".into())
            .spawn(move || {
                // rustix deprecates the safe wrapper for `unshare_unsafe`, whose
                // hazards come from unsharing file tables or credentials. A new
                // network namespace on this dedicated thread has none, so keep
                // the safe call instead of adding `unsafe`.
                #[allow(deprecated, reason = "the hazards of unshare do not apply here")]
                rustix::thread::unshare(rustix::thread::UnshareFlags::NEWNET)?;
                rustix::mount::mount_bind("/proc/thread-self/ns/net", &target)
            })
            .map_err(engine_unavailable)?
            .join()
            .map_err(engine_unavailable)?
            .map_err(|_| local("host_executor_namespace_unavailable"))?;
        // New attachments search the `cvl` project zone. Resolver files written
        // by the previous release keep `search cnv`, which the project resolver
        // and the container runtime still accept for one release.
        let resolver_body = format!("nameserver {gateway}\nsearch {}\n", network::PROJECT_ZONE);
        private_file::write_durable(resolver, resolver_body.as_bytes(), false)
            .map_err(engine_unavailable)?;
        fs::set_permissions(resolver, fs::Permissions::from_mode(0o444))
            .map_err(engine_unavailable)?;
        File::open(resolver)
            .and_then(|file| file.sync_all())
            .map_err(engine_unavailable)?;
        Ok(())
    }

    async fn pull(
        &self,
        intent: &Intent,
        service: &ServiceSpec,
        scope: registry::RegistryProject,
        execution: containers::Execution,
        (secrets, models): Inputs,
    ) -> Result<(containers::ReplicaSpec, Vec<registry::PulledImage>), Failure> {
        // Only the local storage host can supply these pins. Release the
        // shared runtime before registry I/O and keep the IDs across retries.
        let runtime = &self.container_host()?.runtime;
        let mounted = if service
            .containers
            .iter()
            .any(|member| !member.volumes.is_empty())
        {
            let refused = |_| launch_refused(containers::launch::LaunchRefusal::AttachedInputs);
            self.writers
                .as_ref()
                .ok_or_else(|| refused(ErrorCode::VolumeNotReady))?
                .bind(runtime, intent.dispatch.work, service)
                .map_err(refused)?;
            runtime
                .lock()
                .map_err(engine_unavailable)?
                .service_volume_mounts(scope, execution, service)
                .map_err(|_| launch_refused(containers::launch::LaunchRefusal::AttachedInputs))?
        } else {
            BTreeMap::new()
        };
        let client = self.registry_client(scope)?;
        let mut pulled = BTreeMap::new();
        let mut received = 0_u64;
        let mut last_progress: Option<Instant> = None;
        // Translation checks members in order and stops at the first image
        // not yet pulled, so each image is pulled only once every earlier
        // member has been checked.
        let replica = loop {
            match containers::launch::replica_spec_with_inputs(
                service,
                &pulled,
                self.settings.process_limit,
                mounted.clone(),
                secrets.clone(),
                models.clone(),
            ) {
                Ok(replica) => break replica,
                Err(containers::launch::LaunchRefusal::ImageMissing(image)) => {
                    let pin = intent
                        .dispatch
                        .images
                        .get(&image)
                        .filter(|pin| {
                            service.containers.iter().all(|member| {
                                member.image.key() != image || member.image.is_pinned_by(pin)
                            })
                        })
                        .ok_or_else(|| local("host_executor_committed_image_missing"))?;
                    let pin = registry::ResolvedImage::from(pin);
                    let found = self.local_image(&pin, scope, execution).await?;
                    let ready = if let Some(ready) = found {
                        ready
                    } else {
                        let mut bytes = 0;
                        let image = client
                            .pull_observing(&pin, |layer_bytes| {
                                bytes = layer_bytes;
                                let sample = self.queue.sample().filter(|(_, now)| {
                                    last_progress.is_none_or(|last| {
                                        now.0.saturating_sub(last.0) >= 30_000_000_000
                                    })
                                });
                                if let Some((boot, now)) = sample {
                                    let result = RemoteResult::Downloading {
                                        bytes: received.saturating_add(layer_bytes),
                                    };
                                    if self
                                        .write_receipt(
                                            intent,
                                            boot,
                                            Instant(now.0.saturating_add(45_000_000_000)),
                                            result,
                                        )
                                        .is_ok()
                                    {
                                        last_progress = Some(now);
                                    }
                                }
                            })
                            .await
                            .map_err(|_| local("host_executor_registry_pull_refused"))?;
                        received = received.saturating_add(bytes);
                        image
                    };
                    pulled.insert(image, ready);
                }
                Err(refusal) => return Err(launch_refused(refusal)),
            }
        };
        Ok((replica, pulled.into_values().collect()))
    }

    /// The pinned image, if this machine still has it as it fetched it for
    /// this project. Starting from it asks no registry anything.
    async fn local_image(
        &self,
        pin: &registry::ResolvedImage,
        scope: registry::RegistryProject,
        execution: containers::Execution,
    ) -> Result<Option<registry::PulledImage>, Failure> {
        let preparer = self
            .container_host()?
            .runtime
            .lock()
            .map_err(engine_unavailable)?
            .image_preparer(execution);
        let Some(preparer) = preparer else {
            return Ok(None);
        };
        let wanted = pin.clone();
        // Reading an image from a slow disk takes seconds.
        let found = tokio::task::spawn_blocking(move || preparer.find(scope, &wanted))
            .await
            .map_err(engine_unavailable)?;
        let error = match found {
            Ok(registry::LocalImage::Ready(image)) => return Ok(Some(*image)),
            Ok(registry::LocalImage::Absent) => return Ok(None),
            Ok(registry::LocalImage::Damaged) => None,
            Err(error) => Some(error),
        };
        tracing::warn!(
            condition = "host_executor_local_image_unusable",
            project = %Uuid::from(scope.project),
            image = pin.image_digest().ok().as_ref().map(|image| image.as_str()),
            ?error,
            "the image this machine has is damaged or could not be checked; fetching it again"
        );
        Ok(None)
    }

    fn registry_client(
        &self,
        scope: registry::RegistryProject,
    ) -> Result<registry::RegistryClient, Failure> {
        #[cfg(all(test, feature = "native-host-fixture"))]
        if let Some(ca) = self.registry_ca.as_deref() {
            return registry::RegistryClient::native_fixture(
                scope,
                Arc::new(Anonymous),
                self.settings.registry_staging.clone(),
                registry::PullLimits::default(),
                Some(ca),
            )
            .map_err(engine_unavailable);
        }
        registry::RegistryClient::new(
            scope,
            Arc::new(Anonymous),
            self.settings.registry_staging.clone(),
            registry::PullLimits::default(),
        )
        .map_err(engine_unavailable)
    }

    fn write_receipt(
        &self,
        intent: &Intent,
        boot: Uuid,
        valid_through: Instant,
        result: RemoteResult,
    ) -> Result<(), Failure> {
        self.queue.save_receipt(intent, boot, valid_through, result)
    }

    /// Rewrites the `Started` receipt so it stays current across a call that
    /// can block for `blocking`, counted from the tick that last observed the
    /// task running, and never past the lease or the cutoff.
    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    fn keep_started(
        &self,
        intent: &Intent,
        boot: Uuid,
        observed_at: Instant,
        lease_due: Instant,
        cutoff: Instant,
        blocking: Duration,
    ) -> Result<(), Failure> {
        let Some((_, now)) = self.queue.sample() else {
            return Ok(());
        };
        match liveness::started_until(observed_at, now, lease_due, cutoff, blocking) {
            Some(until) => self.queue.save_started(intent, boot, until),
            None => Ok(()),
        }
    }

    /// Gives a task that control ends on purpose the time to end by itself:
    /// the signal of its [`liveness::EndRequest`], then a wait of at most its
    /// limit while its lease still runs. It decides nothing. Whatever happens here, the caller
    /// goes on to contain and remove the task, and its supervisor still stops
    /// it when the lease runs out.
    ///
    /// Its network goes first. Until this endpoint is fenced, the controller
    /// refuses the work of every other execution on this host.
    fn end_cleanly(&self, ending: &Ending<'_>, lease_due: Instant) {
        let driver = ending.driver;
        // A machine still needs its network to end well. `wind_down` follows.
        if driver.machine().is_some() {
            return;
        }
        let Ok(host) = self.container_host() else {
            return;
        };
        let mut cleanup = Cleanup {
            host: self,
            intent: ending.intent,
            execution: driver.execution,
            network_id: ending.network_id,
            assignment: ending.assignment,
            private: ending.private,
            cut_file: ending.cut_file,
            retain_output: false,
            recovering: false,
        };
        if recovery::Cleanup::withdraw_endpoints(&mut cleanup).is_err()
            || recovery::Cleanup::fence_network(&mut cleanup).is_err()
        {
            return;
        }
        let request = liveness::EndRequest::of(&ending.intent.dispatch.spec.workload);
        // From here an exit is the answer to the request, not one of its own.
        driver.ending();
        let asked = match host.runtime.lock() {
            Ok(mut runtime) => runtime
                .request_exit(driver.execution, request.signal)
                .unwrap_or_default(),
            Err(_) => return,
        };
        // Another execution can have held the runtime, so count from the request.
        let Some((_, began)) = self.queue.sample() else {
            return;
        };
        let mut left = asked.len();
        while left != 0 {
            let Some((_, now)) = self.queue.sample() else {
                break;
            };
            if !liveness::may_end_cleanly(request, began, now, lease_due) {
                break;
            }
            // Another execution can hold the runtime. The next look follows.
            let seen = host.runtime.try_lock().ok().and_then(|mut runtime| {
                runtime
                    .observe_current(driver.execution, &container_floors())
                    .ok()
            });
            if let Some(seen) = seen {
                left = seen
                    .members
                    .iter()
                    .filter(|member| {
                        asked.contains(&member.member)
                            && !matches!(
                                member.lifecycle,
                                containers::Lifecycle::Exited { .. }
                                    | containers::Lifecycle::Absent { .. }
                            )
                    })
                    .count();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let waited_ms = self
            .queue
            .sample()
            .map(|(_, now)| now.0.saturating_sub(began.0) / 1_000_000);
        tracing::info!(
            condition = "host_executor_ended_on_request",
            permit = ending.intent.dispatch.work.permit.id,
            asked = asked.len(),
            left,
            waited_ms,
            "asked the containers to end before removing them"
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "every argument is a separate fact"
    )]
    fn cleanup(
        &mut self,
        intent: &Intent,
        execution: containers::Execution,
        network_id: network::Network,
        assignment: network::AssignmentId,
        private: &Path,
        cut_file: &Path,
        cut: &mut Cut,
        recovering: bool,
    ) -> Result<(), Failure> {
        cut.clean(&mut Cleanup {
            host: self,
            intent,
            execution,
            network_id,
            assignment,
            private,
            cut_file,
            retain_output: cut.natural_exit.is_some(),
            recovering,
        })?;
        if !is_machine(intent) {
            self.container_host()?.output.cleanup(
                intent.dispatch.work,
                execution,
                cut.natural_exit.is_some(),
            );
        }
        if let Some((result, reported_as_exit)) = cut.end_class() {
            tracing::info!(
                condition = EXIT_CLASSIFIED,
                permit = intent.dispatch.work.permit.id,
                result,
                reported_as_exit,
                recovering,
                natural_exit = ?cut.natural_exit,
                refusal = cut.refusal.as_deref(),
                "execution end classified"
            );
        }
        if let Some((container, exit_status)) = cut.natural_exit {
            self.write_receipt(
                intent,
                Uuid::nil(),
                Instant(0),
                RemoteResult::Exited {
                    container,
                    exit_status,
                },
            )?;
        } else if cut.may_have_started && cut.refusal.is_none() {
            // Every step above returns early unless it is proven: stop and
            // destroy applied, the attachment detached or never present, and
            // the namespace removed. On any early return the receipt written
            // before cleanup keeps this execution unknown and held.
            self.write_receipt(intent, Uuid::nil(), Instant(0), RemoteResult::Absent)?;
        }
        cut.done = true;
        save(cut_file, cut, true)?;
        self.containers_ended.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn recover_attachment(
        &self,
        operation: NonZeroU64,
        network_id: network::Network,
        assignment: network::AssignmentId,
    ) -> Result<Option<network::AttachmentHandle>, Failure> {
        let unknown = || local("host_executor_attachment_inventory_unconfirmed");
        // A reboot can take the network before the handle is saved. Cleanup
        // fenced the assignment first, so no port can follow.
        if self.networks()?.attachment_absent(network_id, assignment)? {
            return Ok(None);
        }
        let network::Outcome::Observed(inventory) =
            self.networks()?
                .execute(operation, network::Command::Recover, None)?
        else {
            return Err(unknown());
        };
        let project = inventory
            .iter()
            .find(|item| item.network == network_id && !item.held)
            .ok_or_else(unknown)?;
        Ok(project
            .endpoints
            .iter()
            .find(|endpoint| endpoint.spec.assignment == assignment)
            .map(|endpoint| endpoint.handle))
    }
}

/// What ending a running task on request needs.
struct Ending<'a> {
    driver: &'a Arc<ExecutionDriver>,
    intent: &'a Intent,
    network_id: network::Network,
    assignment: network::AssignmentId,
    private: &'a Path,
    cut_file: &'a Path,
}

/// How a running replica is reached, and until when its network lets it.
struct Attached {
    handle: network::AttachmentHandle,
    installed: network::Deadline,
    entrance: clients::Entrance,
    probes: super::probes::Probes,
}

struct Cleanup<'a> {
    host: &'a Host,
    intent: &'a Intent,
    execution: containers::Execution,
    network_id: network::Network,
    assignment: network::AssignmentId,
    private: &'a Path,
    cut_file: &'a Path,
    retain_output: bool,
    recovering: bool,
}

fn is_machine(intent: &Intent) -> bool {
    matches!(intent.dispatch.spec.workload, PermanentConfig::Vm(_))
}

impl Cleanup<'_> {
    fn op(&self, offset: u64) -> NonZeroU64 {
        NonZeroU64::new(self.intent.dispatch.work.permit.id * 32 + offset).expect("positive op")
    }
}

impl recovery::Cleanup<network::AttachmentHandle> for Cleanup<'_> {
    fn fence_tasks(&mut self, need_proof: bool) -> Result<bool, Failure> {
        if let Some(writers) = &self.host.writers {
            writers.let_go(self.intent.dispatch.work);
        }
        if is_machine(self.intent) {
            self.host
                .machine_ends()?
                .end(self.intent.generation, self.recovering)?;
            // Nothing here tells whether the guest ran before it ended.
            return Ok(false);
        }
        let mut runtime = self
            .host
            .container_host()?
            .runtime
            .try_lock()
            .map_err(engine_unavailable)?;
        // Stop and destroy receipts allow replay after the cgroup is gone.
        // A refusal still needs fresh positive containment and inventory proof.
        let _ = runtime.fence_execution(self.execution);
        Ok(need_proof && runtime.prove_unreleased(self.execution).unwrap_or(false))
    }

    fn save_cut(&mut self, cut: &Cut) -> Result<(), Failure> {
        save(self.cut_file, cut, true)
    }

    fn withdraw_endpoints(&mut self) -> Result<(), Failure> {
        let removed = self.host.publications()?.remove(&self.intent.generation);
        if let (Some(mut publication), Some((_, now))) = (removed, self.host.queue.sample()) {
            // An exit in the same tick as the deadline still names it.
            publication.record_deadline(now);
        }
        Ok(())
    }

    fn report(&mut self, may_have_started: bool, refusal: Option<&str>) -> Result<(), Failure> {
        if may_have_started && refusal.is_none() {
            self.host
                .write_receipt(self.intent, Uuid::nil(), Instant(0), RemoteResult::Unknown)
        } else {
            self.host.queue.refuse(
                self.intent,
                refusal.unwrap_or("host_executor_interrupted_before_start"),
            )
        }
    }

    fn fence_network(&mut self) -> Result<(), Failure> {
        let mut networks = self.host.networks()?;
        let mut fence = |operation| {
            recovery::retry_held(
                &mut *networks,
                |networks| networks.settle(self.network_id.project),
                |networks| {
                    networks.execute(
                        operation,
                        network::Command::Fence(self.network_id, self.assignment),
                        None,
                    )
                },
            )
        };
        // An earlier attempt may have been refused while a reboot had taken
        // the network. This execution still owns the assignment, so a new
        // operation decides against the network that is there now.
        let stale = network::Outcome::Refused(network::Refusal::Stale);
        let mut fenced = fence(self.op(8))?;
        if fenced == stale {
            fenced = fence(self.op(11))?;
        }
        if fenced != network::Outcome::Fenced {
            return Err(local("host_executor_network_fence_unconfirmed"));
        }
        Ok(())
    }

    fn remove_tasks(&mut self, may_have_started: bool) -> Result<(), Failure> {
        if is_machine(self.intent) {
            return match self.host.machine_ends() {
                Ok(ends) => {
                    ends.let_go(self.intent);
                    ends.remove(self.intent.generation)
                }
                // A host that cannot open them never made one.
                Err(_) if !may_have_started => Ok(()),
                Err(error) => Err(error),
            };
        }
        let request = |offset| containers::Request {
            execution: self.execution,
            operation: self.op(offset),
        };
        let host = self.host.container_host()?;
        let mut runtime = host.runtime.try_lock().map_err(engine_unavailable)?;
        let stopped = runtime
            .stop(request(3), &container_floors())
            .map_err(engine_unavailable)?;
        match stopped {
            containers::Outcome::Applied(containers::Effect::Stop) => {
                host.output.stop(
                    self.intent.dispatch.work,
                    self.execution,
                    self.retain_output,
                );
                let removed = runtime
                    .destroy(request(4), &container_floors())
                    .map_err(engine_unavailable)?;
                if removed != containers::Outcome::Applied(containers::Effect::Destroy) {
                    return Err(local("host_executor_destroy_unconfirmed"));
                }
            }
            // Neither one was ever created here. Control has also settled the
            // second, so its create was refused.
            containers::Outcome::Refused(
                containers::Refusal::StaleExecution | containers::Refusal::OperationSealed,
            ) if !may_have_started => {}
            _ => return Err(local("host_executor_stop_unconfirmed")),
        }
        Ok(())
    }

    fn detach(
        &mut self,
        attach_issued: bool,
        attachment: Option<network::AttachmentHandle>,
    ) -> Result<(), Failure> {
        let attach = match (attach_issued, attachment) {
            (true, None) => {
                self.host
                    .recover_attachment(self.op(9), self.network_id, self.assignment)?
            }
            (_, handle) => handle,
        };
        if let Some(handle) = attach {
            let mut networks = self.host.networks()?;
            let detached = recovery::retry_held(
                &mut *networks,
                |networks| networks.settle(self.network_id.project),
                |networks| {
                    networks.execute(
                        self.op(10),
                        network::Command::Detach(
                            handle,
                            network::DetachProof {
                                retired: handle,
                                evidence: self.op(4),
                            },
                        ),
                        None,
                    )
                },
            )?;
            if detached != network::Outcome::Detached {
                tracing::warn!(
                    condition = "host_executor_detach_unconfirmed",
                    permit = self.intent.dispatch.work.permit.id,
                    outcome = ?detached,
                    "the network of an ended execution was not removed"
                );
                return Err(local("host_executor_detach_unconfirmed"));
            }
        }
        Ok(())
    }

    fn unpin(&mut self) -> Result<(), Failure> {
        let namespace = self.private.join("netns");
        if namespace.exists() {
            match rustix::mount::unmount(&namespace, rustix::mount::UnmountFlags::empty()) {
                Ok(()) | Err(rustix::io::Errno::INVAL) => {}
                Err(error) => return Err(engine_unavailable(error)),
            }
            private_file::remove_durable(&namespace).map_err(engine_unavailable)?;
        }
        // A start that was refused before create still pins its directories.
        if !is_machine(self.intent) {
            self.host
                .container_host()?
                .runtime
                .try_lock()
                .map_err(engine_unavailable)?
                .discard_unused_directory_bindings(self.execution)
                .map_err(engine_unavailable)?;
        }
        secrets::remove(self.private)?;
        self.host.release_models(self.execution, self.private)
    }
}

/// Asks again when control already took this host's requests for the period.
/// Control refuses those before it looks at them, and a start that gave up
/// on one would have to begin again with a new permit. The period is five
/// seconds, so one of these falls in the next.
fn after_rate_limit<T>(mut ask: impl FnMut() -> Result<T, Failure>) -> Result<T, Failure> {
    for _ in 0..RATE_LIMIT_RETRIES {
        match ask() {
            Err(Failure::Api(ErrorCode::RateLimited)) => std::thread::sleep(RATE_LIMIT_PAUSE),
            answer => return answer,
        }
    }
    ask()
}

fn refusal_condition(error: &Failure) -> &'static str {
    match error {
        Failure::Local(condition) => condition,
        Failure::Api(code) => code.code(),
        Failure::Network => "host_executor_authority_unreachable",
        Failure::Startup(_) => "host_executor_preparation_refused",
    }
}

/// Saves the exit of a task that ended by itself, before its records go.
fn keep_exit(driver: &ExecutionDriver, cut: &mut Cut, cut_file: &Path) -> Result<(), Failure> {
    if driver.fence_natural_end().is_err() {
        driver.fence();
    }
    let exit = driver.exit.lock().ok().and_then(|exit| *exit);
    if exit.is_some() {
        cut.natural_exit = exit;
        save(cut_file, cut, true)?;
    }
    Ok(())
}

fn attachment_deadline(boot: Uuid, deadline: Instant) -> Result<network::Deadline, Failure> {
    Ok(network::Deadline {
        clock: boot,
        millis: NonZeroU64::new(deadline.0 / 1_000_000).ok_or_else(crypto_error)?,
    })
}

fn timing() -> Result<ss::Timing, Failure> {
    ss::Timing::new(ss::TimingLimits {
        fast_rate_ppm: 1_001_000,
        max_duration_ns: LEASE_DURATION_NS,
        initiation_real_ns: 500_000_000,
        completion_host_ns: 8_000_000_000,
        lost_host_ns: 250_000_000,
        timer_quantum_ns: 25_000_000,
    })
    .map_err(engine_unavailable)
}

#[cfg(test)]
mod offer_tests {
    use super::*;

    fn offers(queue: PathBuf) -> Arc<Offers> {
        Arc::new(Offers {
            served: None,
            queue,
            choice: None,
            turns: Arc::default(),
            told: Mutex::default(),
        })
    }

    #[test]
    fn work_that_was_taken_does_not_start_once_its_runtime_is_gone() {
        let offers = offers(PathBuf::new());
        for machine in [false, true] {
            offers.note(machine, Ok(true)).unwrap();
        }
        assert!(offers.admit(false).is_ok() && offers.admit(true).is_ok());
        offers
            .note(false, Err(Failure::Startup("containerd".into())))
            .unwrap();
        assert!(matches!(
            offers.admit(false),
            Err(Failure::Local("host_executor_container_runtime_broken"))
        ));
        assert!(offers.admit(true).is_ok());
    }

    #[test]
    fn a_look_that_hangs_makes_only_a_ready_runtime_broken() {
        let offers = offers(PathBuf::new());
        let began = std::time::Instant::now();
        let late = began + LOOK_BOUND;
        for machine in [false, true] {
            offers.note(machine, Ok(true)).unwrap();
        }
        offers.looks(false, Some(began));
        offers.give_up(late - Duration::from_secs(1)).unwrap();
        assert!(offers.admit(false).is_ok());
        assert!(offers.give_up(late).unwrap());
        assert!(offers.admit(false).is_err() && offers.admit(true).is_ok());
        // A write that failed is still to do.
        assert!(offers.give_up(late).unwrap());
        // It ends after all, and says what it found.
        offers.note(false, Ok(true)).unwrap();
        for ended in [false, true] {
            if ended {
                offers.looks(false, None);
            }
            offers.give_up(late).unwrap();
            assert!(offers.admit(false).is_ok());
        }
        // To download QEMU can take long, and it is not ready before that.
        offers.note(true, Ok(false)).unwrap();
        offers.looks(true, Some(began));
        offers.give_up(late).unwrap();
        assert_eq!(offers.offer().unwrap().machines, Availability::Absent);
    }

    /// A look can block for longer than its executor waits for it. The next
    /// executor has the file by then.
    #[test]
    fn a_look_that_outlives_its_executor_tells_the_daemon_nothing() {
        use std::sync::mpsc::channel;
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(canaverald::EXECUTOR_FEATURES_FILE);
        let offers = offers(directory.path().to_path_buf());
        offers.note(false, Ok(true)).unwrap();
        offers.publish(None).unwrap();
        assert!(file.exists());

        let (blocks, blocked) = channel();
        let (go_on, waits) = channel::<()>();
        let late = Arc::clone(&offers);
        let look = std::thread::spawn(move || {
            blocks.send(()).unwrap();
            waits.recv().unwrap();
            assert!(late.note(false, Ok(false)).unwrap());
            late.publish(None).unwrap();
        });
        blocked.recv().unwrap();
        offers.close();
        std::fs::write(&file, "of the next executor").unwrap();
        go_on.send(()).unwrap();
        look.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "of the next executor"
        );
    }
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;

    /// A start whose request comes too much in this period goes on in the
    /// next one. Every other refusal still ends it at once, and so does a
    /// limit that stays.
    #[test]
    fn a_start_waits_for_the_next_period_instead_of_giving_up() {
        let limited = || Err::<i32, _>(Failure::Api(ErrorCode::RateLimited));
        let mut asked = 0;
        let answer = after_rate_limit(|| {
            asked += 1;
            if asked < 3 { limited() } else { Ok(asked) }
        });
        assert!(matches!(answer, Ok(3)));
        let mut asked = 0;
        let answer = after_rate_limit(|| {
            asked += 1;
            Err::<(), _>(Failure::Api(ErrorCode::PermanentReportAuthority))
        });
        assert!(matches!(
            answer,
            Err(Failure::Api(ErrorCode::PermanentReportAuthority))
        ));
        assert_eq!(asked, 1);
        let mut asked = 0;
        assert!(
            after_rate_limit(|| {
                asked += 1;
                limited()
            })
            .is_err()
        );
        assert_eq!(asked, RATE_LIMIT_RETRIES + 1);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::{MachineEnds, Recovery};
    use std::sync::atomic::Ordering;

    #[test]
    fn a_disk_never_waits_until_what_ends_machines_is_open() {
        let ends = MachineEnds::default();
        // Another thread opens them now, and waits for a guest.
        let _opening = ends.opening.lock().unwrap();
        assert!(!ends.is_open());
        assert!(ends.wanted.load(Ordering::Relaxed));
    }

    #[test]
    fn guests_that_do_not_answer_hold_up_no_container() {
        let (told, tells) = std::sync::mpsc::channel();
        let (answer, waits) = std::sync::mpsc::channel::<()>();
        let mut machines = Recovery::default();
        let start = |recovery: &mut Recovery, left: &[u64]| {
            let told = told.clone();
            let left = left.iter().map(|permit| (*permit, ())).collect();
            recovery.start(left, move |permit, ()| told.send(permit).unwrap())
        };
        machines
            .start(vec![(1, waits)], |_, waits| waits.recv().unwrap())
            .unwrap();
        // One that is busy takes no other.
        start(&mut machines, &[2]).unwrap();
        let mut containers = Recovery::default();
        // Each has its turn, and one that is still held comes back after the rest.
        for expected in [3, 4, 3] {
            start(&mut containers, &[3, 4]).unwrap();
            assert_eq!(tells.recv().unwrap(), expected);
            while !containers.idle() {
                containers.collect();
                std::thread::yield_now();
            }
        }
        machines.collect();
        assert!(!machines.idle());
        answer.send(()).unwrap();
        while !machines.idle() {
            machines.collect();
            std::thread::yield_now();
        }
        assert!(tells.try_recv().is_err());
    }
}
