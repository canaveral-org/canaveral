//! What the Storage screen says of the volumes of a project.

use canaveral_sdk::types::{Id, PermanentManager, VolumeCondition, VolumeResource, VolumeState};

use crate::model::{
    format,
    look::Tone,
    volumes::{self, Room, Space, VolumeRow},
};

pub const LIST: &str = "Volumes";
pub const LOADING: &str = "Loading volumes…";
pub const UNUSED: &str = "Not used by a service";
/// A machine holds it, though no service names it.
pub const MAYBE_MACHINE: &str = "A virtual machine may use it";
pub const SERVICES_UNKNOWN: &str = "Services not read";

pub const SPACE: &str = "Space";
pub const GROW: &str = "Make larger";
pub const GROW_TITLE: &str = "Make a volume larger";
pub const GROW_INTRO: &str =
    "What uses the volume keeps running, and gets the space without a restart.";
pub const GROW_FIELD: &str = "New size in GB";
pub const RENAME: &str = "Rename";
pub const RENAME_TITLE: &str = "Rename a volume";
pub const RENAME_INTRO: &str = "What uses the volume keeps running. Its data and folders stay.";
pub const NAME_FIELD: &str = "Name, such as uploads";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove a volume";
pub const REMOVE_INTRO: &str = "This cannot be undone.";
/// Why a volume that something uses has no button to remove it.
pub const IN_USE: &str = "It can be removed once nothing uses it.";
pub const FULL: &str = "Full";
pub const NEARLY_FULL: &str = "Nearly full";
pub const MACHINE_FULL: &str = "Its machine is full";
/// What a machine without room means for a volume on it.
pub const MACHINE_FULL_THEN: &str =
    "The machine has no room for this size. Canaveral tries again until there is. The data already in the volume is safe.";

/// The name of the button that makes one volume larger.
pub fn grow_name(name: &str) -> String {
    format!("Make {name} larger")
}

/// The name of the button that does this with one volume.
pub fn named(does: &str, name: &str) -> String {
    format!("{does} {name}")
}

/// How much is used and free. `now` says whether something uses the volume,
/// because it is measured only then.
pub fn space(space: &Space, now: bool) -> String {
    let (used, free) = (format::bytes(space.used), format::bytes(space.free));
    let text = format!("{used} used, {free} free");
    match now {
        true => text,
        false => format!("{text} when it was last used"),
    }
}

/// What little room means, and what to do about it.
pub fn little_room(volume: &VolumeResource) -> Option<String> {
    let means = match volumes::room(volume)? {
        Room::Enough => return None,
        Room::Little => "When it is full, nothing new can be saved in it.",
        Room::Hardly => "Less than 1% is free, so new data may not be saved.",
    };
    let place = match &volume.managed_by {
        PermanentManager::Direct(_) => "",
        PermanentManager::Stack(_) => " in the stack that manages it",
        PermanentManager::Gitops(_) => " in the Git repository that manages it",
        PermanentManager::Terraform(_) => " in the Terraform configuration that manages it",
    };
    Some(format!(
        "{means} Make it larger{place}, or remove something from it."
    ))
}

/// What the dialog that makes a volume larger says of it.
pub fn growing(name: &str, volume: &VolumeResource) -> Vec<String> {
    let size = size(volume);
    let now = match Space::of(volume) {
        Some(used) => format!("{name} is {size} now: {}.", space(&used, true)),
        None => format!("{name} is {size} now."),
    };
    vec![now, "It cannot be made smaller later.".into()]
}

/// Data that someone wants to be rid of may still be in one.
const SNAPSHOTS_STAY: &str = "Snapshots made of it stay.";

/// What the dialog that removes a volume says goes with it, and what does not.
pub fn removing(name: &str, volume: &VolumeResource) -> Vec<String> {
    let lost = match Space::of(volume) {
        Some(space) => format!(
            "It had {} in it when it was last used. All of that is gone for good.",
            format::bytes(space.used)
        ),
        None => "Everything in it is gone for good.".into(),
    };
    vec![
        format!("{name}, {}.", size(volume)),
        lost,
        SNAPSHOTS_STAY.into(),
    ]
}

/// The name that the API gives a volume that nobody named: its whole ID,
/// without the dashes.
pub fn unnamed(id: Id) -> String {
    format!("volume-{}", id.simple())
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
    if let Some((tone, words)) =
        crate::model::storage_state::worst(volume.conditions.iter().filter_map(condition))
    {
        return match volumes::room(volume) {
            // Its machine without room is why it cannot grow, and that it is
            // full is what stops its services.
            Some(Room::Hardly) if [NEARLY_FULL, MACHINE_FULL].contains(&&*words) => {
                (Tone::Danger, FULL.into())
            }
            _ => (tone, words),
        };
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

fn condition(
    condition: &VolumeCondition,
) -> Option<(crate::model::storage_state::Severity, Tone, String)> {
    use crate::model::storage_state::Severity::*;
    use VolumeCondition::*;
    let (rank, tone, words) = match condition {
        AllocationPending => (Changing, Tone::Busy, "Choosing a machine"),
        ProvisionPending => (Changing, Tone::Busy, "Being made"),
        AttachmentPending => (Changing, Tone::Busy, "Being attached"),
        GrowthPending => (Changing, Tone::Busy, "Growing"),
        RestorePending => (Changing, Tone::Busy, "Being filled from a snapshot"),
        DeletionPending => (GoingAway, Tone::Busy, REMOVING),
        DetachUnconfirmed => (
            NeedsAttention,
            Tone::Warning,
            "Its old machine still holds it",
        ),
        StaleCopy => (
            NeedsAttention,
            Tone::Warning,
            "An old copy is left on a machine",
        ),
        VolumeCondition::NearlyFull => (
            crate::model::storage_state::Severity::NearlyFull,
            Tone::Warning,
            NEARLY_FULL,
        ),
        NodeFull => (NeedsAttention, Tone::Warning, MACHINE_FULL),
        VolumeCondition::Unavailable => (
            crate::model::storage_state::Severity::Unavailable,
            Tone::Danger,
            "Not available",
        ),
        EngineRefused => (
            crate::model::storage_state::Severity::Unavailable,
            Tone::Danger,
            "The machine refused it",
        ),
        // Who manages it says nothing about how it does.
        ManagementDrift => return None,
        // A newer cluster can say more than this Console knows.
        Unknown(other) => return Some((Other, Tone::Idle, format!("Other state ({other})"))),
    };
    Some((rank, tone, words.into()))
}
