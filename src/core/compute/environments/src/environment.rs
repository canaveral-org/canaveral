use crate::{
    ErrorCode, HostRole, NodeActor, PlacementRequest, ProjectScope, Resources, Timestamp, Version,
    WorkloadKind,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

pub const MAX_EPHEMERAL_LIFETIME: u32 = 86_400;
pub const PREEMPTION_NOTICE_SECONDS: Timestamp = 15;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EphemeralKind {
    LinuxSandbox,
    Desktop,
    MobileDevice,
    BrowserSession,
}

impl EphemeralKind {
    /// The role of the nodes that run it.
    pub fn role(self) -> HostRole {
        match self {
            Self::LinuxSandbox | Self::Desktop => HostRole::Vm,
            Self::MobileDevice => HostRole::MobileDevice,
            Self::BrowserSession => HostRole::Browser,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    Installation,
    Registry,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccess {
    Internet,
    ProjectServices,
    Tunnel,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EphemeralSpec {
    pub kind: EphemeralKind,
    pub image: String,
    pub image_source: ImageSource,
    pub architecture: String,
    /// The caller identifies macOS guests and iOS simulators for placement.
    pub workload_kind: WorkloadKind,
    pub resources: Resources,
    pub duration_seconds: u32,
    pub access: BTreeSet<NetworkAccess>,
    /// A number from before there were levels. It counts when `level` is not set.
    pub priority: u8,
    /// The chosen level, or 0 for the default level of its kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u16>,
    pub preemptible: bool,
    /// When its time runs out, pause it instead of wiping it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pause_at_end: bool,
    pub queue_deadline: Timestamp,
}

impl EphemeralSpec {
    /// The placement request the scheduler admits this spec under.
    pub fn placement(&self, project: ProjectScope) -> PlacementRequest {
        PlacementRequest {
            architecture: self.architecture.clone(),
            role: self.kind.role(),
            bucket: crate::Bucket::Ephemeral,
            resources: self.resources,
            organisation_id: Some(project.organisation_id),
            workload_kind: self.workload_kind,
            preemptible: self.preemptible,
            failover: false,
            required_node: None,
            excluded_nodes: BTreeSet::new(),
        }
    }

    /// Whether the spec is well formed for `project`: a valid placement, a
    /// bounded image name, a nonzero duration and a priority up to 7.
    pub fn validate(&self, project: ProjectScope) -> Result<(), ErrorCode> {
        self.placement(project).validate()?;
        if self.image.is_empty()
            || self.image.len() > 512
            || !self
                .image
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/:._@-+".contains(&c))
            || self.duration_seconds == 0
            || self.priority > 7
            || (self.level.is_some() && self.priority != 0)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.pause_at_end && self.kind != EphemeralKind::LinuxSandbox {
            return Err(ErrorCode::EphemeralPauseUnsupported);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EphemeralScope {
    Organisation { organisation_id: Uuid },
    Project { project: ProjectScope },
}

impl EphemeralScope {
    /// The scopes a project request counts against: its organisation, then
    /// the project.
    pub fn for_project(project: ProjectScope) -> [Self; 2] {
        [
            Self::Organisation {
                organisation_id: project.organisation_id,
            },
            Self::Project { project },
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EphemeralCapacity {
    pub count: u32,
    pub resources: Resources,
}

impl EphemeralCapacity {
    /// One more request of `resources`, saturating. Named for what it does
    /// rather than as `std::ops::Add`.
    #[allow(
        clippy::should_implement_trait,
        reason = "an operator would hide the saturation"
    )]
    pub fn add(self, resources: Resources) -> Self {
        Self {
            count: self.count.saturating_add(1),
            resources: self.resources.add(resources),
        }
    }
    /// One request of `resources` fewer, or `None` when it would underflow.
    pub fn remove(self, resources: Resources) -> Option<Self> {
        Some(Self {
            count: self.count.checked_sub(1)?,
            resources: self.resources.subtract(resources).ok()?,
        })
    }
    /// Whether this usage stays within `limit`.
    pub fn fits(self, limit: Self) -> bool {
        self.count <= limit.count && self.resources.shortage(limit.resources).is_none()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EphemeralPolicy {
    pub waiting: EphemeralCapacity,
    pub held: EphemeralCapacity,
    pub max_size: Resources,
    pub max_lifetime_seconds: u32,
    pub max_queue_seconds: u32,
    pub image_sources: BTreeSet<ImageSource>,
    pub network_access: BTreeSet<NetworkAccess>,
}

impl Default for EphemeralPolicy {
    fn default() -> Self {
        let r = Resources {
            cpu_millicores: crate::MAX_API_INTEGER,
            memory_bytes: crate::MAX_API_INTEGER,
            disk_bytes: crate::MAX_API_INTEGER,
            gpu_memory_bytes: crate::MAX_API_INTEGER,
        };
        Self {
            waiting: EphemeralCapacity {
                count: 100_000,
                resources: r,
            },
            held: EphemeralCapacity {
                count: 1_024,
                resources: r,
            },
            max_size: r,
            max_lifetime_seconds: MAX_EPHEMERAL_LIFETIME,
            max_queue_seconds: MAX_EPHEMERAL_LIFETIME,
            image_sources: [ImageSource::Installation, ImageSource::Registry]
                .into_iter()
                .collect(),
            network_access: [
                NetworkAccess::Internet,
                NetworkAccess::ProjectServices,
                NetworkAccess::Tunnel,
            ]
            .into_iter()
            .collect(),
        }
    }
}

impl EphemeralPolicy {
    /// Whether every bound of the policy is within its wire limits.
    pub fn valid(&self) -> bool {
        (1..=MAX_EPHEMERAL_LIFETIME).contains(&self.max_lifetime_seconds)
            && (1..=MAX_EPHEMERAL_LIFETIME).contains(&self.max_queue_seconds)
            && self.waiting.count <= 100_000
            && self.held.count <= 100_000
            && [self.waiting.resources, self.held.resources, self.max_size]
                .into_iter()
                .all(|r| r == r.min_wire_limit())
    }

    /// This policy narrowed by `parent`: the lower of each bound and the
    /// common image sources and network access.
    pub fn narrowed(&self, parent: &Self) -> Self {
        let cap = |a: EphemeralCapacity, b: EphemeralCapacity| EphemeralCapacity {
            count: a.count.min(b.count),
            resources: a.resources.component_min(b.resources),
        };
        Self {
            waiting: cap(self.waiting, parent.waiting),
            held: cap(self.held, parent.held),
            max_size: self.max_size.component_min(parent.max_size),
            max_lifetime_seconds: self.max_lifetime_seconds.min(parent.max_lifetime_seconds),
            max_queue_seconds: self.max_queue_seconds.min(parent.max_queue_seconds),
            image_sources: self
                .image_sources
                .intersection(&parent.image_sources)
                .copied()
                .collect(),
            network_access: self
                .network_access
                .intersection(&parent.network_access)
                .copied()
                .collect(),
        }
    }

    /// Whether `spec` is within this policy.
    pub fn permits(&self, spec: &EphemeralSpec) -> bool {
        spec.duration_seconds <= self.max_lifetime_seconds
            && spec.resources.shortage(self.max_size).is_none()
            && self.image_sources.contains(&spec.image_source)
            && spec.access.is_subset(&self.network_access)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralUsage {
    pub waiting: EphemeralCapacity,
    pub held: EphemeralCapacity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EphemeralState {
    Waiting,
    Admitted,
    Ready,
    Released,
    Expired,
    PreemptionNotice,
    Preempted,
    /// Its node stops it and keeps its disk.
    Pausing,
    /// Only its disk is left, until `EphemeralLease::kept_until`.
    Paused,
    /// Paused, and waiting for room on its node to start again.
    Resuming,
    Destroyed,
    /// Terminal reason recorded on destruction after confirmed host failure.
    Failed,
    Cancelled,
    DeadlinePassed,
    Refused,
}

impl EphemeralState {
    /// Whether a request in this state holds a lease on a node.
    pub fn running(self) -> bool {
        matches!(self, Self::Admitted | Self::Ready | Self::PreemptionNotice)
    }

    /// Whether only the disk of a request in this state is left on its node.
    pub fn paused(self) -> bool {
        matches!(self, Self::Paused | Self::Resuming)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralLease {
    /// A higher priority level interrupted this lease.
    #[serde(default, skip_serializing_if = "is_false")]
    pub priority_interrupted: bool,
    pub id: Uuid,
    pub node: NodeActor,
    pub admitted_at: Timestamp,
    pub deadline: Timestamp,
    pub max_deadline: Timestamp,
    pub notice_deadline: Option<Timestamp>,
    pub notice_from: Option<EphemeralState>,
    /// The hold whose notice the lease is under. Holds are never reused, so
    /// a command finishing a notice names this hold and cannot end a later
    /// notice on the same lease.
    pub notice_hold: Option<Uuid>,
    pub ended_as: Option<EphemeralState>,
    pub fenced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_millis: Option<u64>,
    /// When the disk of a paused environment is wiped. While it is set, the
    /// lease holds only disk space on its node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_until: Option<Timestamp>,
    /// When the current pause began, kept across an unsuccessful resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_since: Option<Timestamp>,
    /// Admitted again after a pause, and not ready yet. If it cannot start,
    /// it is paused again until this time and not wiped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_until: Option<Timestamp>,
    /// Why it is paused although nobody asked for that, or without its files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_problem: Option<PauseProblem>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseProblem {
    /// Its node does not find its disk.
    FilesMissing,
    /// It was resumed, and did not start in time.
    StartFailed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralRequest {
    pub id: Uuid,
    /// Identifies this request among every request the project has
    /// submitted under any client ID. A project's generations increase from
    /// 1 and are never reused, even after the record is forgotten or the
    /// project is deleted, so a command naming a generation can never act on
    /// a later request that reuses the client's request ID.
    pub generation: u64,
    pub project: ProjectScope,
    pub spec: EphemeralSpec,
    pub created_at: Timestamp,
    /// The queue sequence number assigned at submission.
    pub sequence: u64,
    /// The project's count of served turns at submission, for fair ordering.
    pub submitted_turn: u64,
    pub version: Version,
    pub state: EphemeralState,
    pub refusal: Option<ErrorCode>,
    pub lease: Option<EphemeralLease>,
}

/// How long before its deadline an environment is paused, at most. Its node
/// stops it hard at the deadline, and its programs need time to save their work.
const PAUSE_LEAD_SECONDS: u64 = 30;

impl EphemeralRequest {
    /// Whether its time is nearly over and it asked to be paused then.
    pub fn pause_due(&self, at: Timestamp) -> bool {
        let lead = PAUSE_LEAD_SECONDS.min(u64::from(self.spec.duration_seconds) / 4);
        self.state == EphemeralState::Ready
            && self.spec.pause_at_end
            && self
                .lease
                .is_some_and(|lease| at >= lease.deadline.saturating_sub(lead))
    }

    /// What the lease of this request holds on its node and of its quota.
    pub fn held(&self) -> Resources {
        if self.lease.is_some_and(|lease| lease.kept_until.is_some()) {
            Resources {
                disk_bytes: self.spec.resources.disk_bytes,
                ..Resources::default()
            }
        } else {
            self.spec.resources
        }
    }
}

/// The least that a request for an iOS simulator may ask for. A simulator has
/// no limit of its own on its host, so a smaller claim would let more of them
/// start than the host holds. An idle iPhone with iOS 27.3 held 6 GiB of a Mac
/// that had already compressed what it could.
pub const SIMULATOR_RESOURCES: Resources = Resources {
    cpu_millicores: 2000,
    memory_bytes: 6 << 30,
    disk_bytes: 8 << 30,
    gpu_memory_bytes: 0,
};

/// An image a node keeps, or the device it can start.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EphemeralImage {
    /// The only project that may use it, or `None` for every project that may
    /// use the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectScope>,
    pub name: String,
    pub architecture: String,
}

/// What a node says it can start now. A node without KVM makes no offer, so
/// it is never planned for this work.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EphemeralOffer {
    pub node: NodeActor,
    pub kind: EphemeralKind,
    pub workload_kind: WorkloadKind,
    /// The network access that every environment on this node has.
    pub access: BTreeSet<NetworkAccess>,
    /// The largest environment the node starts now. Without memory it starts
    /// none, and requests for its images wait.
    pub largest: Resources,
    pub images: BTreeSet<EphemeralImage>,
}

impl EphemeralOffer {
    pub fn covers(&self, project: ProjectScope, spec: &EphemeralSpec) -> bool {
        let resources = spec.resources;
        let whole = |amount: u64, unit: u64| amount != 0 && amount.is_multiple_of(unit);
        let shaped = match (self.kind, self.workload_kind) {
            // A microVM gets whole processors, whole mebibytes and whole sectors.
            (EphemeralKind::LinuxSandbox, _) => {
                whole(resources.cpu_millicores, 1000)
                    && whole(resources.memory_bytes, 1 << 20)
                    && whole(resources.disk_bytes, 512)
            }
            _ => self.minimum().shortage(resources).is_none(),
        };
        shaped
            && spec.kind == self.kind
            && spec.workload_kind == self.workload_kind
            && spec.image_source == ImageSource::Installation
            && spec.access == self.access
            && resources.cpu_millicores <= self.largest.cpu_millicores
            && resources.memory_bytes <= self.largest.memory_bytes
            && resources.disk_bytes <= self.largest.disk_bytes
            && resources.gpu_memory_bytes <= self.largest.gpu_memory_bytes
            && self
                .images_for(project)
                .any(|image| image.name == spec.image && image.architecture == spec.architecture)
    }

    /// The least that a request for one of its images may ask for.
    pub fn minimum(&self) -> Resources {
        match self.workload_kind {
            WorkloadKind::IosSimulator => SIMULATOR_RESOURCES,
            _ => Resources {
                cpu_millicores: 1000,
                memory_bytes: 1 << 20,
                disk_bytes: 512,
                gpu_memory_bytes: 0,
            },
        }
    }

    /// The images that a request of this project may name.
    pub fn images_for(&self, project: ProjectScope) -> impl Iterator<Item = &EphemeralImage> {
        self.images
            .iter()
            .filter(move |image| image.project.is_none_or(|only| only == project))
    }
}

/// What a project can ask for now, without the nodes that offer it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralChoice {
    pub kind: EphemeralKind,
    pub workload_kind: WorkloadKind,
    pub image: String,
    pub architecture: String,
    pub access: BTreeSet<NetworkAccess>,
    pub minimum: Resources,
}

impl EphemeralChoice {
    /// What tells one choice from another.
    pub fn key(&self) -> impl Ord + '_ {
        (
            self.kind,
            self.workload_kind,
            &self.image,
            &self.architecture,
            &self.access,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralAdmission {
    pub project: ProjectScope,
    pub request_id: Uuid,
    pub generation: u64,
    pub node: NodeActor,
    pub expected_revision: Version,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EphemeralPreemption {
    HigherPriority {
        project: ProjectScope,
        request_id: Uuid,
        generation: u64,
    },
    PermanentPriority {
        object: canaveral_domain_foundation::Object,
        replica: u16,
        generation: u64,
        request: PlacementRequest,
    },
    Failover {
        node: NodeActor,
        workload_id: Uuid,
        expected_revision: Version,
        request: PlacementRequest,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralNotice {
    pub project: ProjectScope,
    pub request_id: Uuid,
    pub generation: u64,
    pub lease_id: Uuid,
    pub node: NodeActor,
    /// The hold that issued the notice. Finishing the notice must name it.
    pub hold_id: Uuid,
    pub deadline: Timestamp,
}

/// A preemption hold on one node, as control sees it. The hold ID is never
/// reused, so cancelling a failover hold or finishing one of its notices by
/// this ID can never act on a later hold on the same node or for the same
/// trigger.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralHoldGrant {
    pub node_id: Uuid,
    pub hold_id: Uuid,
    pub expires_at: Timestamp,
    pub notices: Vec<EphemeralNotice>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct EphemeralQueueSummary {
    pub waiting: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralPlacement {
    pub fits: bool,
    pub reason: Option<ErrorCode>,
}

fn is_false(value: &bool) -> bool {
    !*value
}
