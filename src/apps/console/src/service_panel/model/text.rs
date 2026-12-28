//! What the panel of a service says, beside the words that it shares with
//! the list of services.

use canaveral_sdk::types::{Id, Node, PermanentRouteConfigAudience};

use super::facts::{Glance, NameUse, Reach, Shown, Volume, VolumeHealth, Where};
use crate::model::{
    format,
    ingress::Open,
    services::{CopyState, Rest},
    text::{services as words, volumes},
    usage::Measure,
};

pub const CLOSE: &str = "Close";
pub const OWN_SCREEN: &str = "Open on its own screen";
pub const LIMITS: &str = "Each copy may use";
pub const PROCESSOR: &str = "Processor";
pub const MEMORY: &str = "Memory";
pub const USE: &str = "What it uses";
pub const HOUR_AGO: &str = "An hour ago";
pub const LIMIT: &str = "Limit";
pub const NOW: &str = "Now";
pub const CLOSE_TO_LIMIT: &str = "Close to its limit";
pub const COPIES: &str = "Copies";
pub const ADDRESSES: &str = "Addresses";
pub const VOLUMES: &str = "Volumes";
pub const TECHNICAL: &str = "Technical details";
pub const ACTIONS: &str = "What you can do";
pub const CHANGE: &str = "Change";
pub const CHANGES: &str = "What do you want to change?";
pub const COPIES_CHANGE: &str = "Number of copies";
pub const COPY: &str = "Copy";
pub const COPIED: &str = "Copied";
pub const NO_ADDRESS: &str = "Nothing can reach it: it has no port.";
pub const ADDRESSES_LOADING: &str = "Reading where it is reached…";
pub const ROUTES_UNREAD: &str = "Its addresses from outside the project could not be read.";
pub const NAME_UNREAD: &str = "Whether other services can use its name could not be read.";
pub const USE_UNREAD: &str = "What it uses could not be read.";
pub const VOLUMES_UNREAD: &str = "Their size and state could not be read.";
pub const LAST_WORDS: &str = "It wrote last:";

/// What a chart is of. With several copies its number is of the busiest.
pub fn measure(measure: Measure, several: bool) -> String {
    let name = match measure {
        Measure::Processor => PROCESSOR,
        Measure::Memory => MEMORY,
    };
    if several {
        format!("{name}, busiest copy")
    } else {
        name.into()
    }
}

/// A size with the units that people know, as the map of the cluster has them:
/// "512 MB" is what the API and the forms call 512 MiB.
fn plain(size: &str) -> String {
    size.replacen(".0 ", " ", 1).replacen("iB", "B", 1)
}

fn amount(measure: Measure, amount: u64) -> String {
    match measure {
        Measure::Processor => format::cpu(amount),
        Measure::Memory => plain(&format::bytes(amount)),
    }
}

/// How much is used, and of how much when there is a limit. A part of a
/// processor says little by itself, so that is a share.
pub fn used(measure: Measure, used: u64, limit: u64) -> String {
    match (measure, limit) {
        (_, 0) => amount(measure, used),
        (Measure::Processor, limit) => {
            let share = match (used as f64 / limit as f64 * 100.).round() as u64 {
                0 if used > 0 => "Under 1%".into(),
                share => format!("{share}%"),
            };
            format!("{share} of {}", amount(measure, limit))
        }
        (Measure::Memory, limit) => {
            format!("{} of {}", amount(measure, used), amount(measure, limit))
        }
    }
}

/// The limit alone, while nothing is known of the use.
pub fn limit(measure: Measure, limit: u64) -> String {
    match limit {
        0 => "No limit".into(),
        limit => format!("{LIMIT} {}", amount(measure, limit)),
    }
}

/// What a chart shows, for who does not see it: how much now, the most and
/// over what time. `now` says whether the value is of now, when it is one.
pub fn chart(title: &str, value: &str, most: Option<String>, now: Option<bool>) -> String {
    let value = match now {
        Some(true) => format!("{value} now"),
        Some(false) => format!("{value} when it was last measured"),
        None => value.into(),
    };
    match most {
        Some(most) => format!("{title}: {value}. The most in the last hour was {most}."),
        None => format!("{title}: {value}. Nothing was measured in the last hour."),
    }
}

/// Why there are no numbers of now, with the copies when there are others.
pub fn no_numbers(message: &str, copies: &[u64], of: usize) -> String {
    if copies.len() == of {
        message.into()
    } else {
        format!("{}: {message}", words::error_of(copies))
    }
}

pub fn no_newer(what: &str) -> String {
    format!("These numbers are not of now. {what}")
}

pub fn copies_now(count: u64) -> String {
    match count {
        1 => "Now 1".into(),
        count => format!("Now {count}"),
    }
}

/// The change of a container, by its name when there are several.
pub fn container_change(name: &str, several: bool) -> String {
    if several {
        format!("{name}: limits, ports and health check")
    } else {
        "Limits, ports and health check".into()
    }
}

pub fn restarts(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("Restarted once".into()),
        count => Some(format!("Restarted {count} times")),
    }
}

/// How the service does, in a word or two.
pub fn glance(glance: &Glance) -> String {
    match glance {
        Glance::Removing => "Being removed".into(),
        Glance::Rest(Rest::Stopping) => words::STOPPING.into(),
        Glance::Rest(Rest::Stopped(_)) => words::STOPPED.into(),
        Glance::Partly(state) => match state {
            CopyState::Starting | CopyState::Waiting | CopyState::Replacing => {
                "Working, more copies on the way".into()
            }
            CopyState::Unreported | CopyState::Other(_) => "Working".into(),
            _ => "Working, but not all copies".into(),
        },
        Glance::All(state) => match state {
            CopyState::Blocked(_) => "Waiting for a machine".into(),
            CopyState::Broken => "Broken".into(),
            state => words::copy_state(state),
        },
    }
}

/// Since when the service is stopped, where the API says so.
pub fn since(rest: Rest) -> Option<String> {
    match rest {
        Rest::Stopping => None,
        Rest::Stopped(since) => since.map(|since| format!("Since {}", format::moment(since))),
    }
}

/// The start of an ID, where there is no name to show.
fn short(id: Id) -> String {
    id.to_string().chars().take(8).collect()
}

pub fn place(place: Where, nodes: &[Node]) -> String {
    match place {
        Where::Node(id) => nodes.iter().find(|node| node.id == id).map_or_else(
            || format!("Machine {}", short(id)),
            |node| node.name.clone(),
        ),
        Where::Nowhere => "Without a machine".into(),
        Where::Unsaid => "Machine not known".into(),
    }
}

/// Why other services cannot use the name of this one.
pub fn no_name(name: NameUse) -> Option<&'static str> {
    match name {
        NameUse::Works | NameUse::Unknown => None,
        NameUse::Shared => {
            Some("Other services cannot use its name: another service of this project has it too.")
        }
        NameUse::Unfit => Some(
            "Other services cannot use its name. That takes a name of small letters, digits and hyphens that starts with a letter.",
        ),
        NameUse::Reserved => {
            Some("Other services cannot use its name: Canaveral keeps it for itself.")
        }
    }
}

pub fn address(shown: &Shown) -> String {
    match shown {
        Shown::Whole(address) => address.clone(),
        Shown::Port(port) => format!("TCP port {port}"),
    }
}

/// What copying an address puts on the clipboard.
pub fn copied(shown: &Shown) -> String {
    match shown {
        Shown::Whole(address) => address.clone(),
        Shown::Port(port) => port.to_string(),
    }
}

pub fn copy_address(shown: &Shown) -> String {
    format!("{COPY} {}", address(shown))
}

pub fn reach(reach: &Reach, open: Option<Open>) -> String {
    let who = match reach {
        Reach::Project(None) => "For this project".into(),
        Reach::Project(Some(port)) => format!("For this project, {port}"),
        Reach::Route(PermanentRouteConfigAudience::Public) => "For everyone".into(),
        Reach::Route(PermanentRouteConfigAudience::ProjectMembers) => {
            "For members of the project".into()
        }
        Reach::Route(PermanentRouteConfigAudience::MeshOnly) => {
            "For the cluster's own network".into()
        }
        Reach::Route(PermanentRouteConfigAudience::Unknown(other)) => format!("For {other}"),
    };
    match open {
        Some(Open::No) => format!("{who}. Not open now"),
        Some(Open::Full) => format!("{who}. Full, new visitors are refused"),
        Some(Open::Yes) | None => who,
    }
}

/// What a volume goes by: its name, or else the folder that the service finds
/// it in.
pub fn volume(volume: &Volume) -> String {
    match volume.name.as_ref().or(volume.folder.as_ref()) {
        Some(name) => name.clone(),
        None => format!("Volume {}", short(volume.id)),
    }
}

/// The folder of a volume that goes by its name.
pub fn volume_folder(volume: &Volume) -> Option<String> {
    let folder = volume.folder.as_ref();
    volume.name.as_ref().and(folder).cloned()
}

pub fn volume_health(health: VolumeHealth) -> &'static str {
    match health {
        VolumeHealth::InUse => "In use",
        VolumeHealth::Unattached => "Not attached",
        VolumeHealth::Preparing => "Being prepared",
        VolumeHealth::Growing => "Growing",
        VolumeHealth::Removing => "Being removed",
        VolumeHealth::NearlyFull => volumes::NEARLY_FULL,
        VolumeHealth::Full => volumes::FULL,
        VolumeHealth::MachineFull => volumes::MACHINE_FULL,
        VolumeHealth::Held => "Its old machine still holds it",
        VolumeHealth::Unavailable => "Not available",
        VolumeHealth::Gone => "No longer exists",
    }
}

/// A size that someone chose.
pub fn size(bytes: u64) -> String {
    plain(&format::exact_bytes(bytes))
}
