use crate::permanent::PermanentSpec;
use canaveral_domain_cluster::{NodeActor, PermanentWork};
use canaveral_domain_container::ServiceImages;
pub use canaveral_domain_container::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
use canaveral_domain_foundation::{Object, ProjectScope, Timestamp, Version};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
    /// Only the grants remaining on the stopped permit, even after an edit.
    Release {
        work: PermanentWork,
        copies: Vec<ServiceVolumeCopy>,
    },
}

/// The extra copies of one service and the reservations it was told to give
/// up, while its copies move to other hosts.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceMoves {
    /// Extra copies by their own slot number, above the desired slots.
    pub standins: BTreeMap<u16, StandIn>,
    /// Slots whose copy must stop, with the exact reservation it holds.
    pub withdrawn: BTreeMap<u16, WithdrawnSlot>,
}

/// An extra copy that serves next to a desired slot, so that slot can stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StandIn {
    /// The desired slot this copy covers.
    pub home: u16,
    /// The generation this copy runs.
    pub generation: Version,
    pub reason: MoveReason,
    /// The home slot serves again: stop this copy and forget it.
    pub retiring: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    /// The home slot's host is draining.
    Drain,
    /// The service's copies are replaced one by one after a change.
    Change,
}

/// The reservation a withdrawn slot holds. Revisions belong to one node's
/// ledger, so the node is part of the name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithdrawnSlot {
    pub node: NodeActor,
    pub revision: Version,
}

/// How many earlier versions of a service's settings are kept, besides those
/// that a copy still runs.
pub const MAX_SERVICE_VERSIONS: usize = 10;

/// Which copies of a service still run earlier settings, while a change
/// replaces them one by one.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRollout {
    /// Desired slots that stay on an earlier generation, with that
    /// generation. A slot that is not named runs the current settings.
    pub kept: BTreeMap<u16, Version>,
    /// A restart asked for new copies from this generation on. An earlier
    /// copy has to go even when its settings are the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_from: Option<Version>,
    /// New copies without a health check, and since when each keeps running.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settling: BTreeMap<u16, SettlingCopy>,
}

/// A new copy that has to keep running for [`SETTLE_SECONDS`] before the next
/// one is replaced, because nothing else says that it works.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettlingCopy {
    /// The permit it runs with, and how often it had ended by then.
    pub permit: Version,
    pub exits: u32,
    /// The service clock when it was first seen running.
    pub since: Timestamp,
}

/// How long a new copy without a health check has to keep running.
pub const SETTLE_SECONDS: Timestamp = 10;

/// Settings a service had before the current ones.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceVersion {
    pub generation: Version,
    pub spec: PermanentSpec,
    /// The images this version ran, when they had been resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ServiceImages>,
    /// When these settings were made. Unknown for a service from before
    /// versions were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_at: Option<Timestamp>,
}

/// The earlier settings of a service, by generation.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceHistory {
    pub versions: BTreeMap<Version, ServiceVersion>,
}

/// The next step that moves a service off a draining host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceMove {
    /// Add an extra copy for the slot `home`.
    Cover { home: u16 },
    /// Tell the copy in `replica` to stop and give up its reservation.
    Vacate { replica: u16 },
    /// The home slot serves again: stop the extra copy in `slot`.
    Retire { slot: u16 },
    /// After a change, start an extra copy with the new settings.
    StartNew { home: u16 },
    /// Stop the copy in `replica`, which runs earlier settings, and start one
    /// with the new settings in its slot.
    Replace { replica: u16 },
    /// The new copy in `slot` runs, but has no health check. Note the time, so
    /// it can show that it keeps running.
    Settle { slot: u16 },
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
    /// Release a cleaned remote replica's reservation: an older generation's,
    /// or one the restart policy leaves unused at this generation. For the highest
    /// retiring slot, finish scale-down once it is unbound. For a deleting
    /// service, the last desired slot then confirms removal.
    /// A withdrawn slot's reservation and a retired extra copy go the same way.
    Release { object: Object, replica: u16 },
    /// Take the next step in moving a service off a draining host. Refused
    /// unless it still is the next step for the committed state.
    Move { object: Object, next: ServiceMove },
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
