//! What the Storage screen says of the volumes of a project.

use canaveral_sdk::types::{Id, VolumeCondition, VolumeResource, VolumeState};

use crate::model::{format, look::Tone, volumes::VolumeRow};

pub const LIST: &str = "Volumes";
pub const LOADING: &str = "Loading volumes…";
pub const UNUSED: &str = "Not used by a service";
/// A machine holds it, though no service names it.
pub const MAYBE_MACHINE: &str = "A virtual machine may use it";
pub const SERVICES_UNKNOWN: &str = "Services not read";

/// The name a volume gets when nothing else names it.
pub fn name(volume: &VolumeResource) -> String {
    unnamed(volume.id)
}

/// The same, for one that is not read yet.
pub fn unnamed(id: Id) -> String {
    let id = id.to_string();
    format!("volume-{}", &id[id.len() - 12..])
}

/// Its size, such as "20 GB".
pub fn size(volume: &VolumeResource) -> String {
    format::bytes(volume.spec.size_bytes)
}

pub fn on(node: &str) -> String {
    format!("On {node}")
}

/// Which services use it, for its card.
pub fn users(row: &VolumeRow) -> Option<String> {
    let services = row.services.as_ref()?;
    (!services.is_empty()).then(|| services.join(", "))
}

/// What its card says while no service is known to use it.
pub fn nobody(row: &VolumeRow) -> &'static str {
    match row.services {
        None => SERVICES_UNKNOWN,
        Some(_) if row.attached => MAYBE_MACHINE,
        Some(_) => UNUSED,
    }
}

/// What a screen reader reads for its card.
pub fn row_name(row: &VolumeRow) -> String {
    let mut words = vec![
        row.name.clone(),
        format!("volume of {}", row.size),
        row.state.clone(),
    ];
    words.push(match users(row) {
        Some(users) => format!("used by {users}"),
        None => nobody(row).to_lowercase(),
    });
    words.extend(row.node.as_deref().map(on));
    words.join(", ")
}

/// How a volume does. The worst of what is reported decides. `used` says
/// whether a service names it, when that is known.
pub fn state(volume: &VolumeResource, used: Option<bool>) -> (Tone, String) {
    if volume.state == VolumeState::Deleting {
        return (Tone::Busy, REMOVING.into());
    }
    let worst = volume.conditions.iter().filter_map(condition);
    if let Some((_, tone, words)) = worst.max_by_key(|(rank, ..)| *rank) {
        return (tone, words);
    }
    let (tone, words) = match (&volume.observed, used) {
        (None, _) => (Tone::Idle, "Not reported yet"),
        // Something that is not a service holds it, or did until now.
        (Some(seen), Some(false)) if seen.attached => (Tone::Idle, "Attached"),
        (Some(seen), _) if seen.attached => (Tone::Active, "In use"),
        (Some(_), Some(true)) => (Tone::Idle, "Waiting for its service"),
        (Some(_), _) => (Tone::Idle, NOT_ATTACHED),
    };
    (tone, words.into())
}

pub const NOT_ATTACHED: &str = "Not attached";
const REMOVING: &str = "Being removed";

fn condition(condition: &VolumeCondition) -> Option<(u8, Tone, String)> {
    use VolumeCondition::*;
    let (rank, tone, words) = match condition {
        AllocationPending => (1, Tone::Busy, "Choosing a machine"),
        ProvisionPending => (1, Tone::Busy, "Being made"),
        AttachmentPending => (1, Tone::Busy, "Being attached"),
        GrowthPending => (2, Tone::Busy, "Growing"),
        RestorePending => (2, Tone::Busy, "Being filled from a snapshot"),
        DeletionPending => (3, Tone::Busy, REMOVING),
        DetachUnconfirmed => (4, Tone::Warning, "Its old machine still holds it"),
        StaleCopy => (4, Tone::Warning, "An old copy is left on a machine"),
        NearlyFull => (4, Tone::Warning, "Nearly full"),
        NodeFull => (4, Tone::Warning, "Its machine is full"),
        Unavailable => (5, Tone::Danger, "Not available"),
        EngineRefused => (5, Tone::Danger, "The machine refused it"),
        // Who manages it says nothing about how it does.
        ManagementDrift => return None,
        // A newer cluster can say more than this Console knows.
        Unknown(other) => return Some((0, Tone::Idle, format!("Other state ({other})"))),
    };
    Some((rank, tone, words.into()))
}
