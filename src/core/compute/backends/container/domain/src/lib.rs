#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

//! Container: the Container owner's spec contract. A service is a set of
//! containers, their ports, health checks and process overrides, the images
//! pinned for one generation, and the endpoints and probe reports its replicas
//! publish.

use canaveral_domain_cluster::{
    HostPlatform, HostRole, Node, NodeState, NodeTenancy, PermanentWork, Resources,
};
use canaveral_domain_foundation::{
    architecture, attachment_ids, label, Cursor, ErrorCode, Fingerprint, ProjectScope, SecretRef,
    Timestamp, Version, CLOCK_TICK_CAP,
};

mod folder;
mod image;
mod postgresql;
mod readiness;
mod remote;
mod visit;

pub use folder::{
    folders_valid, service_volume_destination_valid, MAX_TEMPORARY_FOLDERS,
    SERVICE_FOLDERS_FEATURE, TEMPORARY_FOLDER_BYTES,
};
pub use image::{
    environment_name_valid, environment_value_valid, EnvironmentVariable, ImageName,
    RegistryImageRef, ServiceImage, EXECUTOR_CONTROL_CHANGE_FEATURE, EXECUTOR_VOLUMES_FEATURE,
    INTERNET_READY_FEATURE, MAX_ENVIRONMENT_BYTES, MAX_ENVIRONMENT_VARIABLES, POSTGRESQL_FEATURE,
    SERVICE_ENVIRONMENT_FEATURE, SERVICE_FEATURES, SERVICE_HTTP_CHECK_FEATURE,
    SERVICE_IMAGE_FEATURE, SERVICE_INTERNET_FEATURE, SERVICE_MODEL_FEATURE,
    SERVICE_SECRETS_FEATURE, SERVICE_SECRET_ENVIRONMENT_FEATURE,
};
pub use postgresql::{postgresql_launch, DatabaseLaunch, POSTGRESQL_VERSION};
pub use readiness::{
    healthy, last_seen, observed, observed_until, probe_check, running, valid_until, Health,
};
pub use remote::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
pub use visit::{
    plan_lost, plan_visit, slot_withdrawing, LostAction, LostPermit, ServiceSlot, VisitAction,
    VisitPlacement, IMAGE_LOOKUP_SLOT,
};

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const MAX_SERVICE_REPLICAS: u16 = 32;

/// Concurrent execution jobs in the host executor, shared by container
/// copies and ordinary Linux VMs dispatched through that executor.
pub const HOST_EXECUTION_SLOTS: usize = 8;
pub const MAX_SERVICE_CONTAINERS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartPolicy {
    Always,
    OnFailure,
    Never,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePort {
    pub name: String,
    pub port: u16,
    /// Whether people and project keys may reach the port from their own
    /// device. A port that does not say so is closed to them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<bool>,
}

impl ServicePort {
    pub fn open_to_clients(&self) -> bool {
        self.clients == Some(true)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    pub port: String,
    /// Ask this path over HTTP and expect a 2xx answer. Absent only connects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Grace period before a release counts missed startup probes.
    #[serde(default, skip_serializing_if = "zero_seconds")]
    pub start_period_seconds: u16,
    pub interval_seconds: u16,
    pub timeout_seconds: u16,
    pub failure_threshold: u8,
    #[serde(default = "probe_success_threshold")]
    pub success_threshold: u8,
}

const fn zero_seconds(seconds: &u16) -> bool {
    *seconds == 0
}

const fn probe_success_threshold() -> u8 {
    2
}

pub const SERVICE_OBSERVATION_STALE_SECONDS: Timestamp = 15;
/// How long a new copy without a health check has to keep running before a
/// change replaces the next one.
pub const SETTLE_SECONDS: Timestamp = 10;

/// What a consumer of a service endpoint page subtracts from
/// `valid_until - clock` before it treats the row as current on its own
/// monotonic clock. After the read, the committed clock can still charge one
/// in-flight tick and one accumulated interval, each at most
/// [`CLOCK_TICK_CAP`] seconds, plus under one second that whole-second
/// ticks carry. A consumer that stops this much earlier never outlives the
/// moment control withdraws the row by time.
pub const SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS: Timestamp = 1 + 2 * CLOCK_TICK_CAP as Timestamp;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceProbeReport {
    pub version: u8,
    pub container: u16,
    pub sequence: Version,
    pub passed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpoint {
    pub service_id: Uuid,
    pub service_name: String,
    pub replica_name: String,
    pub port_name: String,
    pub port: u16,
    pub assignment_id: Uuid,
    pub execution: PermanentWork,
    pub valid_until: Timestamp,
}

/// Who opened a connection from outside the cluster.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ClientPrincipal {
    Account(Uuid),
    ProjectKey(Uuid),
}

/// Where a client's connection enters a copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientDoor {
    Port(u16),
    /// The screen of a virtual machine, which speaks RFB.
    Screen {},
}

/// What a client may reach at one committed state: a port that is open to
/// clients or a door of a virtual machine, and the ready copies behind it. No
/// copies is an answer, not a refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientTarget {
    pub principal: ClientPrincipal,
    pub door: ClientDoor,
    pub copies: Vec<PermanentWork>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEndpointCursor {
    pub replica: u16,
    pub port: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceEndpointPage {
    pub revision: Cursor,
    pub clock: Timestamp,
    pub items: Vec<ServiceEndpoint>,
    pub next_after: Option<ServiceEndpointCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceVolumeRef {
    pub id: Uuid,
    /// An ID-only declaration does not select a default guest path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
}

/// An AI model of the installation whose files a container reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceModelRef {
    pub id: Uuid,
}

/// A secret that a container reads as a file, and as an environment variable
/// if it names one.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSecretRef {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_variable: Option<String>,
}

impl From<SecretRef> for ServiceSecretRef {
    fn from(secret: SecretRef) -> Self {
        Self {
            id: secret.id,
            environment_variable: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceContainer {
    pub name: String,
    pub image: ServiceImage,
    pub resources: Resources,
    pub ports: Vec<ServicePort>,
    pub health_check: Option<HealthCheck>,
    pub restart_policy: RestartPolicy,
    pub volumes: Vec<ServiceVolumeRef>,
    pub secrets: Vec<ServiceSecretRef>,
    /// Replaces the image's `Entrypoint`. Absent keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// Replaces the image's `Cmd`. Absent keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Added to the image's variables. A name the image also sets takes the
    /// value given here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<Vec<EnvironmentVariable>>,
    /// Its files are in a read-only directory of the container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ServiceModelRef>,
    /// Folders in memory, for an image that writes outside its volumes. They
    /// are empty again after every start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporary_folders: Option<Vec<String>>,
}

/// Most items in one process argument vector, including the executable.
pub const PROCESS_MAX_ITEMS: usize = 64;
/// Most bytes in one argument.
pub const PROCESS_MAX_ITEM_BYTES: usize = 4096;
/// Most bytes in all arguments of one process together.
pub const PROCESS_MAX_BYTES: usize = 16 * 1024;
/// Most bytes in an absolute executable or guest path.
pub const GUEST_PATH_MAX_BYTES: usize = 256;

/// An absolute, normalized guest path without NUL.
pub fn absolute_guest_path(value: &str) -> bool {
    value.len() <= GUEST_PATH_MAX_BYTES
        && value.strip_prefix('/').is_some_and(|segments| {
            segments.split('/').all(|segment| {
                !segment.is_empty() && segment != "." && segment != ".." && !segment.contains('\0')
            })
        })
}

/// The path of an HTTP health check: visible ASCII, so it is one request line
/// and nothing after it.
pub fn health_check_path_valid(path: &str) -> bool {
    path.len() <= GUEST_PATH_MAX_BYTES
        && path.starts_with('/')
        && path
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'#')
}

/// Bounds shared by every list of process arguments: count, each item and
/// the total, with no NUL.
pub fn process_items_valid(items: &[String]) -> bool {
    items.len() <= PROCESS_MAX_ITEMS
        && items
            .iter()
            .all(|item| item.len() <= PROCESS_MAX_ITEM_BYTES && !item.contains('\0'))
        && items.iter().map(String::len).sum::<usize>() <= PROCESS_MAX_BYTES
}

/// The rule for the vector a container starts with, from the image, the
/// service or both. A program without a full path is found in the container:
/// a bare name along `PATH`, and one with a slash from the working directory.
pub fn start_arguments_valid(argv: &[String]) -> bool {
    argv.first().is_some_and(|program| {
        if program.starts_with('/') {
            return absolute_guest_path(program);
        }
        program.len() <= GUEST_PATH_MAX_BYTES
            && program
                .split('/')
                .all(|part| !part.is_empty() && part != "..")
            && !program.ends_with("/.")
            && program != "."
    }) && process_items_valid(argv)
}

impl ServiceContainer {
    /// The Kubernetes override rule. `command` replaces the image's
    /// `Entrypoint` and drops its `Cmd`; `args` replaces `Cmd`; `args` alone
    /// keeps the image's `Entrypoint`. The process is the resulting
    /// entrypoint followed by its arguments.
    pub fn launch_arguments(&self, entrypoint: &[String], cmd: &[String]) -> Vec<String> {
        match &self.command {
            Some(command) => {
                [command.as_slice(), self.args.as_deref().unwrap_or_default()].concat()
            }
            None => [entrypoint, self.args.as_deref().unwrap_or(cmd)].concat(),
        }
    }

    /// A declared command names the executable. Arguments alone continue
    /// the image's `Entrypoint`, so the host checks the merged vector again.
    pub(crate) fn process_valid(&self) -> bool {
        let args = self.args.as_deref().unwrap_or_default();
        match &self.command {
            Some(command) => {
                !command.is_empty() && start_arguments_valid(&[command.as_slice(), args].concat())
            }
            None => process_items_valid(args),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSpec {
    pub architecture: String,
    pub containers: Vec<ServiceContainer>,
    pub replicas: u16,
    /// No replica runs, and every setting stays, including `replicas`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// Its containers may open connections to the internet. Without it they
    /// reach only their project.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internet_access: bool,
    /// Set by Canaveral on the service that runs a database, never by a
    /// caller. A host gives its container what that engine needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<ServiceEngine>,
}

/// The program a service runs, when Canaveral chose it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceEngine {
    Postgresql,
}

/// Immutable image metadata carried from the project registry resolver to the
/// executor. These fields contain neither registry credentials nor image bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryImageDescriptor {
    pub name: RegistryRepository,
    pub root: RegistryBlob,
    pub manifest: RegistryBlob,
    pub platform: RegistryPlatform,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryRepository {
    pub registry: String,
    pub repository: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegistryBlob {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistryPlatform {
    Amd64,
    Arm64,
}

impl RegistryPlatform {
    pub(crate) fn architecture(self) -> &'static str {
        match self {
            Self::Amd64 => "x86_64",
            Self::Arm64 => "aarch64",
        }
    }
}

impl RegistryImageDescriptor {
    pub fn valid(&self, architecture: &str) -> bool {
        let name = &self.name;
        let clean = |value: &str, extra: &[u8]| {
            !value.is_empty()
                && value.len() <= 255
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || extra.contains(&byte)
                })
        };
        let manifest_type = |media: &str| {
            matches!(
                media,
                "application/vnd.oci.image.manifest.v1+json"
                    | "application/vnd.docker.distribution.manifest.v2+json"
            )
        };
        let blob = |value: &RegistryBlob| {
            (1..=2 * 1024 * 1024).contains(&value.size)
                && value.digest.strip_prefix("sha256:").is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
                })
        };
        self.platform.architecture() == architecture
            && clean(&name.registry, b".-:")
            && clean(&name.repository, b"/._-")
            && blob(&self.root)
            && blob(&self.manifest)
            && manifest_type(&self.manifest.media_type)
            && (self.root == self.manifest
                || matches!(
                    self.root.media_type.as_str(),
                    "application/vnd.oci.image.index.v1+json"
                        | "application/vnd.docker.distribution.manifest.list.v2+json"
                ))
    }
}

impl ServiceSpec {
    /// Leaves out which ports are open to clients, which changes nothing
    /// that runs.
    pub fn clear_client_ports(&mut self) {
        for port in self.containers.iter_mut().flat_map(|one| &mut one.ports) {
            port.clients = None;
        }
    }

    /// Leaves every port that `other` has too as open to clients as it is
    /// there.
    pub fn keep_client_ports(&mut self, other: &Self) {
        let ports = |spec: &Self| -> BTreeMap<String, Option<bool>> {
            spec.containers
                .iter()
                .flat_map(|one| &one.ports)
                .map(|port| (port.name.clone(), port.clients))
                .collect()
        };
        let current = ports(other);
        for port in self.containers.iter_mut().flat_map(|one| &mut one.ports) {
            if let Some(clients) = current.get(&port.name) {
                port.clients = *clients;
            }
        }
    }
}

pub type ServiceImages = BTreeMap<Uuid, RegistryImageDescriptor>;

/// Digest of everything a container host launches from at one generation:
/// the committed spec, including each container's command and arguments,
/// and the pinned images. A change of the replica count, a stop and a start
/// keep the generation, so they are excluded. Which ports are open to clients
/// changes nothing on the host, and a host that predates the field must reach
/// the same digest, so that is excluded too.
pub fn service_launch_digest(
    schema_version: u16,
    name: &str,
    service: &ServiceSpec,
    images: &ServiceImages,
) -> Fingerprint {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Spec<'a> {
        schema_version: u16,
        name: &'a str,
        workload: Workload,
    }

    #[derive(Serialize)]
    #[serde(tag = "kind", content = "config", rename_all = "snake_case")]
    enum Workload {
        Service(ServiceSpec),
    }

    let mut service = service.clone();
    service.replicas = 0;
    service.stopped = false;
    service.clear_client_ports();
    let spec = Spec {
        schema_version,
        name,
        workload: Workload::Service(service),
    };
    let bytes =
        serde_json::to_vec(&("container-launch-v1", spec, images)).expect("launch identity");
    Fingerprint::of(&bytes)
}

/// An image as a project names it: by the digest its services are pinned to.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectImage {
    pub project_id: Uuid,
    pub digest: String,
}

/// How many images a host asks about at once. They fit in one request.
pub const MAX_PROJECT_IMAGES: usize = 100;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedServiceImages {
    pub generation: Version,
    pub images: ServiceImages,
}

impl ServiceSpec {
    /// The replicas that should run now: none while the service is stopped.
    pub fn desired_replicas(&self) -> u16 {
        if self.stopped {
            0
        } else {
            self.replicas
        }
    }

    /// Validate the workload fields before composition checks the total charge.
    pub fn valid_workload(&self) -> Result<bool, ErrorCode> {
        if !architecture(&self.architecture)
            || !(1..=MAX_SERVICE_REPLICAS).contains(&self.replicas)
            || !(1..=MAX_SERVICE_CONTAINERS).contains(&self.containers.len())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.replicas > 1
            && self
                .containers
                .iter()
                .any(|container| !container.volumes.is_empty())
        {
            return Err(ErrorCode::VolumeWriterBusy);
        }
        // One server owns its data directory, so an engine never has a
        // second copy or a second container beside it.
        if self.engine.is_some()
            && (self.replicas != 1
                || !matches!(self.containers.as_slice(), [server]
                    if server.volumes.len() == 1 && server.volumes[0].destination.is_some()
                        && server.command.is_some()))
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut names = BTreeSet::new();
        let mut ports = BTreeSet::new();
        let mut numbers = BTreeSet::new();
        // The runner consumes each writable binding once across the replica.
        let mut volume_ids = BTreeSet::new();
        Ok(self.containers.iter().all(|container| {
            label(&container.name)
                && names.insert(&container.name)
                && container.image.valid()
                && container.resources != Resources::default()
                && container.ports.len() <= 8
                && container.ports.iter().all(|port| {
                    label(&port.name)
                        && port.port != 0
                        && ports.insert(&port.name)
                        && numbers.insert(port.port)
                })
                && attachment_ids(
                    container.volumes.iter().map(|volume| volume.id),
                    container.secrets.iter().map(|secret| secret.id),
                )
                && container
                    .volumes
                    .iter()
                    .all(|volume| volume_ids.insert(volume.id))
                && container.folders_valid()
                && container.process_valid()
                && container
                    .environment
                    .as_deref()
                    .is_none_or(image::environment_valid)
                && container.model.is_none_or(|model| !model.id.is_nil())
                && image::secret_variables_valid(container)
                && container.health_check.as_ref().is_none_or(|check| {
                    (1..=3600).contains(&check.interval_seconds)
                        && (1..=check.interval_seconds).contains(&check.timeout_seconds)
                        && check.start_period_seconds <= 3600
                        && (1..=20).contains(&check.failure_threshold)
                        && (1..=20).contains(&check.success_threshold)
                        && container.ports.iter().any(|port| port.name == check.port)
                        && check.path.as_deref().is_none_or(health_check_path_valid)
                })
        }))
    }
}

/// Whether an enrolled dedicated Linux node can take a new service copy.
pub fn eligible(node: &Node, project: ProjectScope) -> bool {
    eligible_as(node, project, HostRole::Container)
}

/// The same for a workload that needs `role` on its host.
pub fn eligible_as(node: &Node, project: ProjectScope, role: HostRole) -> bool {
    serves_as(node, project, role) && !node.cluster.placement.draining
}

/// Whether the node may finish what it already holds: keep running, starting
/// again and reporting its service copies, and let go of them. A draining node
/// takes nothing new, but each copy leaves only once control withdraws it.
pub fn serves(node: &Node, project: ProjectScope) -> bool {
    serves_as(node, project, HostRole::Container)
}

/// The same for a workload that needs `role` on its host.
pub fn serves_as(node: &Node, project: ProjectScope, role: HostRole) -> bool {
    node.inventory.platform == HostPlatform::Linux
        && node.cluster.tenancy
            == NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            }
        && node.cluster.roles.host.contains(&role)
        && node.cluster.state == NodeState::Active
        && node.cluster.identity.enrolment_public_key.is_some()
        && !node.cluster.placement.fenced
}

impl ServiceSpec {
    /// Whether a confirmed exit allows this replica to restart.
    pub fn exit_restarts(
        &self,
        index: u16,
        failed: bool,
        whole_replica: bool,
    ) -> Result<bool, ErrorCode> {
        let member = self
            .containers
            .get(usize::from(index))
            .ok_or(ErrorCode::InvalidRequest)?;
        let restarts = |member: &ServiceContainer| {
            member.restart_policy == RestartPolicy::Always
                || (member.restart_policy == RestartPolicy::OnFailure && failed)
        };
        Ok(if whole_replica {
            self.containers.iter().any(restarts)
        } else {
            restarts(member)
        })
    }
}

#[cfg(test)]
mod tests;
