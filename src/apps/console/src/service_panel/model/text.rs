//! What the panel of a service says, beside the words that it shares with
//! the list of services.

use canaveral_sdk::types::{Id, Node, PermanentRouteConfigAudience};

use super::facts::{NameUse, Reach, Shown, Volume, Where};
use crate::model::{
    format,
    ingress::Open,
    service_create::typed,
    services::Rest,
    text::{new_service as form, services as words},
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
pub const COPY_PLACES: &str = "Where the copies run";
pub const ADDRESSES: &str = "Addresses";
pub const VOLUMES: &str = "Volumes";
pub const ACTIONS: &str = "What you can do";
pub const CHANGE: &str = "Change";
pub const CHANGES: &str = "What do you want to change?";
pub const COPY: &str = "Copy";
pub const COPIED: &str = "Copied";
pub const NO_ADDRESS: &str = "Nothing can reach it: it has no port.";
pub const INTERNET: &str = "Internet access is on.";
pub const READING_AGAIN: &str = "Reading how it does now…";
pub const CHANGE_LOADING: &str = "Waiting for the latest service details.";
pub const ADDRESSES_LOADING: &str = "Reading where it is reached…";
pub const ROUTES_UNREAD: &str = "Its addresses from outside the project could not be read.";
pub const NAME_UNREAD: &str = "Whether other services can use its name could not be read.";
pub const USE_UNREAD: &str = "What it uses could not be read.";
pub const VOLUMES_UNREAD: &str = "Their size and state could not be read.";
pub const LAST_WORDS: &str = "It wrote last:";

/// How large the service is now, such as "3 copies, 0.5 CPU, 512 MB each".
pub fn size_now(copies: u64, each: (u64, u64)) -> String {
    let [cpu, memory] = typed(each);
    form::size(copies, &cpu, &memory)
}

/// What a chart is of. With several copies its number is of the busiest.
pub fn measure(measure: Measure, several: bool) -> String {
    let name = match measure {
        Measure::Processor => PROCESSOR,
        Measure::Memory => MEMORY,
        Measure::Received => RECEIVED,
        Measure::Sent => SENT,
    };
    if several {
        format!("{name}, busiest copy")
    } else {
        name.into()
    }
}

fn amount(measure: Measure, amount: u64) -> String {
    match measure {
        Measure::Processor => format::cpu(amount),
        Measure::Memory => format::bytes(amount),
        Measure::Received | Measure::Sent => format!("{}/s", format::bytes(amount)),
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
        (Measure::Received | Measure::Sent, _) => amount(measure, used),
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

/// The change of a container, by its name when there are several.
pub fn container_change(name: &str, several: bool) -> String {
    if several {
        format!("{name}: ports and health check")
    } else {
        "Ports and health check".into()
    }
}

pub fn restarts(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("Restarted once".into()),
        count => Some(format!("Restarted {count} times")),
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

/// Whom an address is for, and whether it takes visitors now.
pub fn reach(reach: &Reach, open: Option<Open>) -> String {
    let who = audience(reach);
    match open {
        Some(Open::No) => format!("{who}. {NOT_OPEN}"),
        Some(Open::Full) => format!("{who}. {FULL}"),
        Some(Open::Yes) | None => who,
    }
}

/// Why an address takes no new visitors. Nothing when it does, or when the
/// API does not say.
pub fn closed(open: Option<Open>) -> Option<&'static str> {
    match open? {
        Open::No => Some(NOT_OPEN),
        Open::Full => Some(FULL),
        Open::Yes => None,
    }
}

const NOT_OPEN: &str = "Not open now";
const FULL: &str = "Full, new visitors are refused";

pub fn audience(reach: &Reach) -> String {
    match reach {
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

pub const TABS: &str = "Service tabs";
pub const TAB_NAMES: [&str; 5] = ["Deployments", "Variables", "Metrics", "Logs", "Settings"];
pub const TROUBLE: &str = "Trouble";
pub const HISTORY: &str = "History";
pub const ACTIVE: &str = "Active";
pub const REPLACED: &str = "Replaced";
pub const NEVER_WORKED: &str = "Never worked";
pub const HISTORY_LOADING: &str = "Reading earlier versions…";
pub const HISTORY_EMPTY: &str = "There are no earlier versions.";
pub const IMAGE_UNKNOWN: &str = "Image not known";
pub const VIEW_LOGS: &str = "View logs";
pub const LOGS_UNAVAILABLE: &str = "Logs cannot be read right now.";
pub const ROLLBACK: &str = "Go back to this";
pub const ROLLBACK_TITLE: &str = "Go back to this version";
pub const ROLLBACK_INTRO: &str = "The service gets this version’s settings and exact images.";
pub const ROLLBACK_KEPT: &str = "The number of copies stays the same. A stopped service stays stopped. Data in volumes does not go back.";
pub const ROLLBACK_PORTS: &str = "Ports it has now stay as open as they are. A port that comes back is as open as it was in that version.";
pub const ROLLBACK_RESTARTS: &str = "Every copy starts again.";
pub const ROLLBACK_ONE_AWAY: &str = "The service is away for a moment.";
pub const NEVER_READY: &str = "This version never became ready.";
pub const REFRESH_DEPLOYMENTS: &str = "Read the deployments again";

pub fn restored_ports(names: &[&str]) -> String {
    format!("Ports that come back: {}.", names.join(", "))
}

pub fn deployment_names(spec: &canaveral_sdk::types::ServiceSpec) -> String {
    spec.workload
        .config
        .containers
        .iter()
        .map(|container| named_image(&container.image, true))
        .collect::<Vec<_>>()
        .join(", ")
}
pub fn deployment_names_for_image(image: &canaveral_sdk::types::ServiceImage) -> String {
    named_image(image, false)
}

fn named_image(image: &canaveral_sdk::types::ServiceImage, show_digest: bool) -> String {
    use canaveral_sdk::types::ServiceImage;
    match image {
        ServiceImage::RegistryImageRef(image) => {
            let name = if image.registry == "docker.io" {
                image.repository.clone()
            } else {
                format!("{}/{}", image.registry, image.repository)
            };
            match &image.tag {
                Some(tag) => format!("{name}:{tag}"),
                None if show_digest => format!("{name}@{}", words::short_digest(&image.digest)),
                None => name,
            }
        }
        ServiceImage::ImageRef(_) => IMAGE_UNKNOWN.into(),
    }
}

pub fn deployment_images(spec: &canaveral_sdk::types::ServiceSpec) -> String {
    spec.workload
        .config
        .containers
        .iter()
        .map(|container| image(&container.image))
        .collect::<Vec<_>>()
        .join(", ")
}

pub const ROLLBACK_VOLUME_GONE: &str = "A volume this version uses no longer exists.";
pub const ROLLBACK_ONE_COPY: &str =
    "This version uses a volume. Set the service to one copy first.";
pub const ROLLBACK_REFRESH: &str = "Read the deployments again before going back.";
pub const REMOVING: &str = "This service is being removed.";
pub const SETTINGS_INDEX: &str = "Go to a setting";
pub const SETTING_NAMES: [&str; 9] = [
    "Image",
    "Addresses",
    "Size",
    "Health",
    "Volumes",
    "Members",
    "Technical details",
    "Start, stop and restart",
    "Remove",
];
pub const VARIABLES: &str = "Variables";
pub const VARIABLES_EMPTY: &str = "This service has no variables of its own.";
pub const VARIABLES_TEXT: &str = "View as text";
pub const VARIABLES_TABLE: &str = "View as rows";
pub const VARIABLES_COPY: &str = "Copy variables as text";
pub const DATABASE_NONE: &str = "There are no connected databases.";
pub const DATABASE_VARIABLES_UNKNOWN: &str = "Variable names not reported";
pub const DATABASE_LOADING: &str = "Reading connected databases…";
pub const SECRET_UNREAD: &str = "A secret’s name could not be read.";
pub const DATABASE_UNREAD: &str = "The connected databases could not be read.";
pub const DATABASES: &str = "Connected databases";
pub const SECRET_REFERENCE: &str = "Secret name only";
pub const NO_HEALTH_CHECK: &str = "No health check";
pub const PLACED: &str = "Found a machine";
pub const PLACEMENT_PENDING: &str = "Waiting for a machine";
pub const STARTED: &str = "Started";
pub const STARTING: &str = "Starting";
pub const HEALTH_PASSED: &str = "Passed its health check";
pub const HEALTH_PENDING: &str = "Has not passed its health check";
pub const COPY_ERROR: &str = "Copy the error";

pub fn version(generation: u64) -> String {
    format!("Version {generation}")
}

pub fn image(image: &canaveral_sdk::types::ServiceImage) -> String {
    use canaveral_sdk::types::ServiceImage;
    match image {
        ServiceImage::RegistryImageRef(image) => words::image_name(image),
        ServiceImage::ImageRef(image) => format!("Image {}", short(image.id)),
    }
}

pub fn stopped_at(copy: u64, machine: Option<&str>) -> String {
    let copy = words::error_of(&[copy]);
    let machine = machine
        .map(|name| format!(" on {name}"))
        .unwrap_or_default();
    format!("{copy} stopped{machine}.")
}

pub fn deployment_saved(
    time: Option<u64>,
    who: Option<&canaveral_sdk::types::ServiceChangeActor>,
    now: u64,
) -> Option<(String, String)> {
    use canaveral_sdk::types::ServiceChangeActor;
    let author = match who {
        Some(ServiceChangeActor::Person(person)) if !person.display_name.is_empty() => {
            Some(person.display_name.as_str())
        }
        Some(ServiceChangeActor::ProjectKey(_)) => Some("a project key"),
        _ => None,
    };
    let describe = |time: Option<String>| match (time, author) {
        (Some(time), Some(author)) => Some(format!("{time} by {author}")),
        (Some(time), None) => Some(time),
        (None, Some(author)) => Some(format!("By {author}")),
        (None, None) => None,
    };
    let shown = describe(time.map(|time| deployment_age(time, now)))?;
    let exact = describe(time.map(format::moment))?;
    Some((shown, exact))
}

fn deployment_age(time: u64, now: u64) -> String {
    let elapsed = now.saturating_sub(time);
    let minutes = elapsed / 60;
    let days = now / 86_400 - time.min(now) / 86_400;
    match (minutes, days) {
        (0, _) => "just now".into(),
        (1, _) => "1 minute ago".into(),
        (2..=59, _) => format!("{minutes} minutes ago"),
        (_, 0) => {
            let hours = minutes / 60;
            if hours == 1 {
                "1 hour ago".into()
            } else {
                format!("{hours} hours ago")
            }
        }
        (_, 1) => "Yesterday".into(),
        (_, 2..=6) => format!("{days} days ago"),
        _ => format::date_in_year(time, now),
    }
}

pub fn from_database(name: &str) -> String {
    format!("From {name}")
}

pub fn variable_text(name: &str, value: &str) -> String {
    if value.trim() != value || value.contains(['\n', '\r', '"']) {
        let quoted = serde_json::Value::String(value.to_owned());
        format!("{name}={quoted}")
    } else {
        format!("{name}={value}")
    }
}

pub fn secret_text(name: &str) -> String {
    format!("{name} · {SECRET_REFERENCE}")
}

pub const HAS_STOPPED: &str = "A copy has stopped.";

pub fn step(step: &super::deployments::Step) -> String {
    use super::deployments::Step;
    match step {
        Step::Placed => PLACED.into(),
        Step::Placing => PLACEMENT_PENDING.into(),
        Step::Blocked(reason) => crate::model::text::permanent::block_reason(reason),
        Step::Starting => STARTING.into(),
        Step::Started => STARTED.into(),
        Step::HealthPending => HEALTH_PENDING.into(),
        Step::HealthPassed => HEALTH_PASSED.into(),
    }
}

pub const ROLLBACK_MANAGED: &str = "Change this with what manages the service.";

pub fn rollback_label(generation: u64) -> String {
    format!("{ROLLBACK}: {}", version(generation))
}

pub fn text_comment(text: &str) -> String {
    format!("# {text}")
}

pub fn disabled(label: &str, why: &str) -> String {
    format!("{label}. {why}")
}

pub const VIEW_VOLUME: &str = "View the volume";

pub const EDIT_HEALTH: &str = "Change ports and health check";
pub const VOLUME_WARNING: &str = "A volume is nearly full.";

pub fn health_check(check: &canaveral_sdk::types::PermanentHealthCheck) -> String {
    words::health_check(check)
}

pub const RECEIVED: &str = "Network received";
pub const SENT: &str = "Network sent";
pub const NOT_MEASURED: &str = "Not measured";

pub fn last_history_read(time: u64) -> String {
    format!("Earlier versions last read on {}.", format::moment(time))
}
