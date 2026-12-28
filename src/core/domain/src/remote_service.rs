use crate::permanent::PermanentSpec;
use canaveral_domain_cluster::{NodeActor, PermanentWork};
use canaveral_domain_container::ServiceImages;
pub use canaveral_domain_container::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
use canaveral_domain_foundation::{Object, ProjectScope, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDispatch {
    pub work: PermanentWork,
    pub assignment_id: Uuid,
    pub spec: PermanentSpec,
    pub images: ServiceImages,
    pub progress: Option<RemoteProgress>,
}

/// Identity for BeginVolumeOperation at the time of the read. The store
/// checks it again before the host may make any change to the copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ServiceVolumeCopy {
    pub object: Object,
    pub copy_id: Uuid,
    pub generation: Version,
    pub epoch: Version,
}

impl ServiceVolumeCopy {
    /// The same writer's copy. Its generation rises when the volume grows
    /// under that writer.
    pub fn same_writer(&self, other: &Self) -> bool {
        (self.object, self.copy_id, self.epoch) == (other.object, other.copy_id, other.epoch)
    }
}

/// One service permit's next storage step. This in-process view neither
/// authorizes a mount nor carries a launchable dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteVolumeWork {
    /// Request the whole set, then read again for the granted epochs.
    Grant { work: PermanentWork },
    Prepare {
        work: PermanentWork,
        copies: Vec<ServiceVolumeCopy>,
    },
    /// Grow volumes in place, under the running service that uses them.
    Grow {
        work: PermanentWork,
        copies: Vec<ServiceVolumeCopy>,
    },
    /// Only the grants remaining on the stopped permit, even after an edit.
    Release {
        work: PermanentWork,
        copies: Vec<ServiceVolumeCopy>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemotePlacement {
    AttestMesh {
        node: NodeActor,
        identity_revision: Version,
        expires_at: u64,
        observed: PlacementTime,
    },
    ResolveImages {
        object: Object,
        generation: Version,
        images: Option<ServiceImages>,
        /// Why there are none, as a sentence for the service's admins. The
        /// proposer words it, so every voter stores the same text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<String>,
    },
    Reserve {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
        ledger_revision: Version,
    },
    Offer {
        object: Object,
        replica: u16,
        generation: Version,
        node: NodeActor,
    },
    Report {
        progress: RemoteProgress,
        enrolment_key: String,
    },
    /// Record that this host is about to receive the current value of every
    /// secret that the service of an accepted, not yet started execution names.
    DeliverSecrets {
        work: PermanentWork,
        enrolment_key: String,
    },
    /// Release a cleaned remote replica's reservation: an older generation's,
    /// or one the restart policy leaves unused at this generation. For the highest
    /// retiring slot, finish scale-down once it is unbound. For a deleting
    /// service, the last desired slot then confirms removal.
    Release { object: Object, replica: u16 },
    /// Acknowledge installation of the local routing and containment policy.
    ActivateNetwork {
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
        range_base: std::net::Ipv4Addr,
        range_prefix: u8,
    },
    /// Acknowledge cleanup of a retired address in a still-owned slice.
    ReleaseNetworkAddress {
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
        retirement: Version,
    },
    /// Acknowledge read-back of removal on the exact empty host slice.
    ReleaseNetwork {
        project: ProjectScope,
        node: NodeActor,
        generation: Version,
    },
}
