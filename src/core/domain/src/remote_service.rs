use crate::permanent::PermanentSpec;
use canaveral_domain_cluster::{NodeActor, PermanentWork};
use canaveral_domain_container::ServiceImages;
pub use canaveral_domain_container::{PlacementTime, RemoteProgress, RemoteRefusal, RemoteResult};
use canaveral_domain_foundation::{Object, ProjectScope, Timestamp, Version};
use canaveral_domain_storage::OwnImageSpec;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDispatch {
    pub work: PermanentWork,
    pub assignment_id: Uuid,
    pub spec: PermanentSpec,
    pub images: ServiceImages,
    /// The project's own system image that a VM starts from. The host knows
    /// the listed ones itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_image: Option<Box<OwnImageSpec>>,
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

/// The extra copies of one service and the reservations it was told to give
/// up, while its copies move to other hosts.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceMoves {
    /// Extra copies by their own slot number, above the desired slots.
    #[serde(deserialize_with = "by_number")]
    pub standins: BTreeMap<u16, StandIn>,
    /// Slots whose copy must stop, with the exact reservation it holds.
    #[serde(deserialize_with = "by_number")]
    pub withdrawn: BTreeMap<u16, WithdrawnSlot>,
    /// Copies that may still start in room a drain needs.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "by_number"
    )]
    pub trials: BTreeMap<u16, StartupTrial>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupTrial {
    pub generation: Version,
    pub until: Timestamp,
    pub limit: Timestamp,
}

/// Snapshot rows buffer nested fields and hand numeric keys over as
/// strings, which is also how they are stored.
fn by_number<'de, D: Deserializer<'de>, K: Ord + std::str::FromStr, T: Deserialize<'de>>(
    decoder: D,
) -> Result<BTreeMap<K, T>, D::Error> {
    BTreeMap::<String, T>::deserialize(decoder)?
        .into_iter()
        .map(|(key, value)| {
            let key = key
                .parse()
                .map_err(|_| D::Error::custom("invalid numeric key"))?;
            Ok((key, value))
        })
        .collect()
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
    /// The extra copy on a draining host that this copy is taking over from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<u16>,
    /// An unready generation that gave up its room for this one. The replica
    /// is the desired slot whose availability this copy now protects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yielded: Option<YieldedCopy>,
    /// The home slot serves again: stop this copy and forget it.
    pub retiring: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YieldedCopy {
    pub replica: u16,
    pub generation: Version,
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

/// Which copies of a service still run earlier settings, while a change
/// replaces them one by one.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRollout {
    /// Desired slots that stay on an earlier generation, with that
    /// generation. A slot that is not named runs the current settings.
    #[serde(deserialize_with = "by_number")]
    pub kept: BTreeMap<u16, Version>,
    /// The settings of those generations. They go when no slot needs them.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "by_number"
    )]
    pub settings: BTreeMap<Version, EarlierSettings>,
    /// The current settings are awaiting their first proven copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unproven: bool,
    /// Desired homes that have never had a permit since they were added.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unoffered: BTreeSet<u16>,
    /// Recent confirmed failures for a slot and its assigned settings.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "by_number"
    )]
    pub failures: BTreeMap<u16, RolloutFailure>,
    /// New copies without a health check, and since when each keeps running.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "by_number"
    )]
    pub settling: BTreeMap<u16, SettlingCopy>,
    /// Committed deadlines for homes waiting briefly for a less loaded host.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "by_number"
    )]
    pub spread_until: BTreeMap<u16, Timestamp>,
    /// Earlier settings that can fill a slot again if a change with no spare
    /// room cannot start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_trial: Option<HomeTrial>,
    /// A failed in-place trial needs a spare copy before it tries again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_place_failed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeTrial {
    pub replica: u16,
    pub earlier: Version,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup: Option<StartupTrial>,
    pub phase: HomeTrialPhase,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeTrialPhase {
    Starting,
    Withdrawing,
    Restoring,
}

/// A new copy that has to keep running for `SETTLE_SECONDS` before the next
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RolloutFailure {
    pub generation: Version,
    pub node: NodeActor,
    pub count: u8,
    #[serde(default)]
    pub longest_ready: Timestamp,
}

/// Settings that a copy of a service still runs after a change.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EarlierSettings {
    pub spec: PermanentSpec,
    /// The images they were resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ServiceImages>,
    /// No copy proved these settings before they were overtaken.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unproven: bool,
}

impl ServiceRollout {
    /// Stores from before rolling updates have no proof marker. Keep their
    /// settings until a replacement is ready.
    pub fn proven(&self, generation: Version, current: Version) -> bool {
        if generation == current {
            !self.unproven
        } else {
            self.settings
                .get(&generation)
                .is_none_or(|settings| !settings.unproven)
        }
    }
}

/// The next step that moves a service off a draining host.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceMove {
    /// Add an extra copy for the slot `home`.
    Cover { home: u16 },
    /// Start another copy with the settings of this extra copy.
    Rehome {
        slot: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        yield_replica: Option<u16>,
    },
    /// Tell the copy in `replica` to stop and give up its reservation.
    Vacate { replica: u16 },
    /// The home slot serves again: stop the extra copy in `slot`.
    Retire { slot: u16 },
    /// Give a drain cover the room used by a new copy that never became ready.
    MakeRoom { slot: u16, cover: u16 },
    /// Give a starting copy time to work before a drain takes its room.
    Trial { slot: u16 },
    /// Give a desired copy the only room available while keeping a fallback.
    TryHome { cover: u16, replica: u16 },
    /// Try the new settings in a repeatedly failing slot's own room.
    TryReplace { replica: u16 },
    /// Stop the attempted copy and give back its reservation.
    EndHomeTrial { replica: u16 },
    /// Every execution of the attempted copy is gone. Restore its settings.
    RestoreHome { replica: u16 },
    /// A copy works and no longer needs its fallback.
    KeepHome { replica: u16 },
    /// A trial lost its host or room. Let another home try the change.
    AbandonHomeTrial { replica: u16 },
    /// After a change, start an extra copy with the new settings.
    StartNew { home: u16 },
    /// Keep a ready change extra as the cover of a desired home without room.
    AdoptExtra { slot: u16, home: u16 },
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
    /// A withdrawn slot's reservation and a retired extra copy go the same way.
    Release { object: Object, replica: u16 },
    /// Let go of a wanted replica whose node was removed, so that it can start
    /// on another node. Without a permit nothing runs there, and this gives its
    /// reservation back. With one, the reservation is released first, which
    /// asks for proof that the permit can run nothing any more, and this
    /// forgets the permit.
    Replace { object: Object, replica: u16 },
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
