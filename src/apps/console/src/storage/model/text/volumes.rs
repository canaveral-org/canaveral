//! What the Storage screen says of the volumes of a project.

use canaveral_sdk::types::{PermanentManager, VolumeCondition, VolumeResource, VolumeState};

use crate::model::{
    format,
    look::Tone,
    volumes::{self, Room, Space, VolumeRow},
};

pub const LIST: &str = "Volumes";
pub const LOADING: &str = "Loading volumes…";
pub const UNUSED: &str = "Not used by a service";
/// A node holds it, though no service names it.
pub const MAYBE_MACHINE: &str = "A virtual machine may use it";
pub const SERVICES_UNKNOWN: &str = "Services not read";

pub const SPACE: &str = "Space";
pub const GROW: &str = "Make larger";
pub const GROW_TITLE: &str = "Make a volume larger";
pub const GROW_INTRO: &str =
    "What uses the volume keeps running, and gets the space without a restart.";
pub const GROW_FIELD: &str = "New size in GB";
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

/// A size with the units that people know: "20 GB" is what the API calls
/// 20 GiB.
pub fn plain_size(bytes: u64) -> String {
    let size = format::bytes(bytes);
    size.replacen(".0 ", " ", 1).replacen("iB", "B", 1)
}

/// How much is used and free. `now` says whether something uses the volume,
/// because it is measured only then.
pub fn space(space: &Space, now: bool) -> String {
    let (used, free) = (plain_size(space.used), plain_size(space.free));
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
    let size = plain_size(volume.spec.size_bytes);
    let now = match Space::of(volume) {
        Some(used) => format!("{name} is {size} now: {}.", space(&used, true)),
        None => format!("{name} is {size} now."),
    };
    vec![now, "It cannot be made smaller later.".into()]
}

/// Its size, such as "20 GiB".
pub fn size(volume: &VolumeResource) -> String {
    format::bytes(volume.spec.size_bytes).replace(".0 ", " ")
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
pub fn state(volume: &VolumeResource, used: Option<bool>) -> (Tone, &'static str) {
    if volume.state == VolumeState::Deleting {
        return (Tone::Busy, REMOVING);
    }
    let worst = volume.conditions.iter().filter_map(condition);
    if let Some((_, tone, words)) = worst.max_by_key(|(rank, ..)| *rank) {
        return match volumes::room(volume) {
            // Its machine without room is why it cannot grow, and that it is
            // full is what stops its services.
            Some(Room::Hardly) if [NEARLY_FULL, MACHINE_FULL].contains(&words) => {
                (Tone::Danger, FULL)
            }
            _ => (tone, words),
        };
    }
    match (&volume.observed, used) {
        (None, _) => (Tone::Idle, "Not reported yet"),
        // Something that is not a service holds it, or did until now.
        (Some(seen), Some(false)) if seen.attached => (Tone::Idle, "Attached"),
        (Some(seen), _) if seen.attached => (Tone::Active, "In use"),
        (Some(_), Some(true)) => (Tone::Idle, "Waiting for its service"),
        (Some(_), _) => (Tone::Idle, "Not attached"),
    }
}

const REMOVING: &str = "Being removed";

fn condition(condition: &VolumeCondition) -> Option<(u8, Tone, &'static str)> {
    use VolumeCondition::*;
    Some(match condition {
        AllocationPending => (2, Tone::Busy, "Choosing a node"),
        ProvisionPending => (2, Tone::Busy, "Being made"),
        AttachmentPending => (2, Tone::Busy, "Being attached"),
        GrowthPending => (2, Tone::Busy, "Growing"),
        DeletionPending => (3, Tone::Busy, REMOVING),
        DetachUnconfirmed => (4, Tone::Warning, "Its old node still holds it"),
        StaleCopy => (4, Tone::Warning, "An old copy is left on a node"),
        NearlyFull => (1, Tone::Warning, NEARLY_FULL),
        NodeFull => (4, Tone::Warning, MACHINE_FULL),
        Unavailable => (5, Tone::Danger, "Not available"),
        EngineRefused => (5, Tone::Danger, "The node refused it"),
        // Who manages it says nothing about how it does.
        ManagementDrift | Unknown(_) => return None,
    })
}
