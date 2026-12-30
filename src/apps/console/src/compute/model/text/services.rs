//! What the Services screens say: the services of a project, one of them, how
//! each of its copies does and what stands in the way of one that waits.

use canaveral_sdk::types::{
    EnvironmentVariable, Id, Node, PermanentCondition, PermanentConditionType, PermanentContainer,
    PermanentHealthCheck, PermanentManager, PermanentResourceAmounts, PermanentRestartPolicy,
    PermanentServiceConfigArchitecture, PermanentState, PlacementBlockReason, RegistryImageRef,
    ServiceImage, ServiceResource,
};

use super::{new_service, permanent};
use crate::model::{
    format,
    look::Tone,
    services::{self, Copy, CopyState, LastError, Rest},
};

pub const LIST: &str = "Services";
pub const LOADING: &str = "Loading services…";
pub const EMPTY: &str = "This project has no service.";
pub const EMPTY_THEN: &str =
    "A service runs a container and keeps it running. Choose New service, and name the image to run.";
pub const NEW: &str = "New service";
pub const NEW_JSON_TITLE: &str = "New service from JSON";

pub const PANEL: &str = "Service";
pub const SERVICE_LOADING: &str = "Loading the service…";
pub const COPIES_LIST: &str = "Copies of the service";
pub const CONTAINER: &str = "Container";
pub const IMAGE: &str = "Image";
pub const IMAGE_ID: &str = "Image ID";
pub const VARIABLES: &str = "Variables";
pub const PORTS: &str = "Ports";
pub const HEALTH_CHECK: &str = "Health check";
pub const RESOURCES: &str = "Asks for";
pub const RESTARTS: &str = "Restarts";
pub const VOLUMES: &str = "Volumes";
pub const ARCHITECTURE: &str = "Kind of machine";
pub const NONE: &str = "None";

pub const CHANGE_SIZE: &str = "Change size";
pub const SIZE_INTRO: &str = "With another number of copies, the ones with the highest numbers stop or are added. With another size, every copy is replaced.";
pub const SIZE_LATER_INTRO: &str = "The service has this size when it starts again.";
pub const CHANGE_CONTAINER: &str = "Change ports and health check";
pub const CONTAINER_INTRO: &str = "Saving replaces every copy with one that has the new settings. What this form does not show is kept as it is.";
pub const CONTAINER_LATER_INTRO: &str = "The service has the new settings when it starts again. What this form does not show is kept as it is.";
pub const PORTS_FIELD: &str = "Ports: a name and a number each, separated by commas";
pub const CHECK_FIELD: &str = "Health check: the name of the port to check, or empty for none";
pub const INTERVAL_FIELD: &str = "Seconds between two checks";
pub const TIMEOUT_FIELD: &str = "Seconds to wait for an answer";
pub const FAILURES_FIELD: &str = "Failures in a row before a copy gets no traffic";
pub const SUCCESSES_FIELD: &str = "Successes in a row before a copy gets traffic";
pub const INTERNET_ON_TITLE: &str = "Turn on internet access";
pub const INTERNET_ON_INTRO: &str = "The service can then open connections to the internet.";
pub const INTERNET_ON: &str = "Turn on";
pub const INTERNET_OFF_TITLE: &str = "Turn off internet access";
pub const INTERNET_OFF_INTRO: &str =
    "The service can then open connections only inside its own project.";
pub const INTERNET_OFF: &str = "Turn off";
pub const INTERNET_ON_STOPS: &str = "The copies that run now stop first. If no machine has a checked internet connection, the service is down until one has.";
pub const INTERNET_OFF_STOPS: &str =
    "The copies that run now stop first. Then new ones start without internet access.";
pub const INTERNET_LATER: &str = "The service has the new setting when it starts again.";
pub const EDIT_JSON_TITLE: &str = "Edit service as JSON";
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove service";
pub const REMOVE_INTRO: &str = "This cannot be undone.";
pub const STOP: &str = "Stop";
pub const STOP_TITLE: &str = "Stop service";
pub const STOP_INTRO: &str = "It stays stopped until someone starts it again.";
pub const START: &str = "Start";
pub const START_TITLE: &str = "Start service";
pub const START_INTRO: &str = "It starts with the settings it has now.";
pub const RESTART: &str = "Restart";
pub const RESTART_TITLE: &str = "Restart service";
pub const RESTART_INTRO: &str =
    "Every copy is replaced by a new one. Until those are ready, the service does not answer.";
pub const STOPPING: &str = "Stopping";
pub const STOPPED: &str = "Stopped";
pub const NO_COPY: &str = "No copy runs.";
/// A node out of contact may still run one.
pub const NO_COPY_REPORTED: &str = "No machine reports a copy.";

pub const LAST_ERROR_SECTION: &str = "Last error";
pub const LAST_ERROR_LOADING: &str = "Asking the machines what the service wrote…";

const HEALTHY: fn(&CopyState) -> bool = |state| *state == CopyState::Healthy;

fn copies_word(count: usize) -> &'static str {
    if count == 1 {
        "copy"
    } else {
        "copies"
    }
}

/// Copies by their number, such as "2 copies".
pub fn count(copies: usize) -> String {
    format!("{copies} {}", copies_word(copies))
}

/// How a service does, such as "2 of 3 copies healthy, 1 keeps stopping".
pub fn status(service: &ServiceResource) -> String {
    status_of(service, &services::copies(service))
}

/// How a service does whose `copies` are known better than from its own
/// answer.
pub fn status_of(service: &ServiceResource, copies: &[Copy]) -> String {
    if service.state == PermanentState::Deleting {
        return match copies.len() {
            0 => "Being removed".into(),
            left => format!("Being removed, {left} {} left", copies_word(left)),
        };
    }
    match services::rest(service) {
        // The API says how many copies are left, and counts more than reports.
        Some(Rest::Stopping) => return STOPPING.into(),
        Some(Rest::Stopped(since)) => {
            let since = since.map(|since| format!(" since {}", format::moment(since)));
            return format!("{STOPPED}{}", since.unwrap_or_default());
        }
        None => {}
    }
    let wanted = service.spec.workload.config.replicas as usize;
    let mut text = format!(
        "{} of {wanted} {} healthy",
        services::count(copies, HEALTHY),
        copies_word(wanted)
    );
    let broken = services::count(copies, |state| *state == CopyState::Broken);
    for (count, word) in [
        (
            broken,
            if broken == 1 {
                "keeps stopping"
            } else {
                "keep stopping"
            },
        ),
        (
            services::count(copies, |state| *state == CopyState::Stopped),
            "stopped",
        ),
        (
            services::count(copies, |state| *state == CopyState::Unhealthy),
            "not healthy yet",
        ),
        (
            services::count(copies, |state| matches!(state, CopyState::Blocked(_))),
            "without a machine",
        ),
        (
            services::count(copies, |state| *state == CopyState::Uncertain),
            "not confirmed by its machine",
        ),
    ] {
        if count > 0 {
            text = format!("{text}, {count} {word}");
        }
    }
    if waits_for_images(service) {
        text = format!(
            "{text}, {}",
            permanent::block_reason(&PlacementBlockReason::ImagesUnresolved)
        );
    }
    text
}

pub fn row_name(service: &ServiceResource) -> String {
    format!("{}, {}", service.spec.name, status(service))
}

/// Whether its image is still being looked up. The list of services leaves the
/// placement of each copy out, and still says this.
fn waits_for_images(service: &ServiceResource) -> bool {
    service.replica_steps.is_none()
        && service
            .conditions
            .iter()
            .any(|condition| condition.r#type == PermanentConditionType::ReferenceUnresolved)
}

/// How a service does in a few words, such as "2 of 3 healthy. Starting", and
/// how each of its copies does. The worst copy decides.
pub fn standing(service: &ServiceResource) -> (Tone, String, Vec<Tone>) {
    standing_with(service, services::copies(service))
}

/// The same, for who has its copies already.
pub fn standing_with(
    service: &ServiceResource,
    mut copies: Vec<services::Copy>,
) -> (Tone, String, Vec<Tone>) {
    if waits_for_images(service) {
        for copy in &mut copies {
            if copy.state == CopyState::Unreported {
                copy.state = CopyState::Blocked(PlacementBlockReason::ImagesUnresolved);
            }
        }
    }
    let wanted = copies
        .iter()
        .filter(|copy| copy.state != CopyState::Removing);
    let states: Vec<_> = wanted.map(|copy| copy_standing(&copy.state)).collect();
    let tones = states.iter().map(|(_, tone, _)| *tone).collect();
    if service.state == PermanentState::Deleting {
        return (Tone::Busy, "Being removed".into(), tones);
    }
    let count = service.spec.workload.config.replicas as usize;
    match services::rest(service) {
        Some(Rest::Stopping) => return (Tone::Busy, STOPPING.into(), tones),
        // It keeps its number of copies for when it starts again.
        Some(Rest::Stopped(_)) => return (Tone::Idle, STOPPED.into(), vec![Tone::Idle; count]),
        None => {}
    }
    let healthy = services::count(&copies, HEALTHY);
    let Some((_, tone, words)) = states.into_iter().max_by_key(|(rank, ..)| *rank) else {
        return (Tone::Idle, "No copies".into(), tones);
    };
    let words = match (count, healthy) {
        (1, _) => words,
        // The number already says that some are not healthy.
        (_, healthy) if healthy == count || words == NOT_YET => {
            format!("{healthy} of {count} healthy")
        }
        _ => format!("{healthy} of {count} healthy. {words}"),
    };
    (tone, words, tones)
}

const NOT_YET: &str = "Not healthy yet";

/// How a copy does, as the whole service does by its worst one.
pub fn copy_tone(copy: &CopyState) -> Tone {
    copy_standing(copy).1
}

/// How bad a state of a copy is next to the others, and what it is.
fn copy_standing(copy: &CopyState) -> (u8, Tone, String) {
    let (rank, tone, words) = match copy {
        CopyState::Healthy => (0, Tone::Active, "Healthy"),
        CopyState::Removing => (0, Tone::Busy, "Being removed"),
        CopyState::Stopping => (0, Tone::Busy, STOPPING),
        CopyState::Unreported => (1, Tone::Idle, "Not reported yet"),
        CopyState::Other(other) => return (1, Tone::Idle, format!("Other state ({other})")),
        CopyState::Starting => (2, Tone::Busy, "Starting"),
        CopyState::Waiting => (2, Tone::Busy, "Choosing a machine"),
        CopyState::Replacing => (2, Tone::Busy, permanent::REPLACING),
        CopyState::Unhealthy => (3, Tone::Warning, NOT_YET),
        CopyState::Uncertain => (4, Tone::Warning, "Its machine does not answer"),
        CopyState::Blocked(PlacementBlockReason::ImagesUnresolved) => {
            (2, Tone::Busy, "Looking up its image")
        }
        CopyState::Blocked(reason) => {
            let reason = permanent::block_reason(reason);
            let mut letters = reason.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            return (5, Tone::Warning, first.chain(letters).collect());
        }
        CopyState::Stopped => (6, Tone::Danger, STOPPED),
        CopyState::Broken => (7, Tone::Danger, "Keeps stopping"),
    };
    (rank, tone, words.into())
}

/// The ports of a service, such as "http 8080", when it has any.
pub fn ports_of(service: &ServiceResource) -> Option<String> {
    let containers = service.spec.workload.config.containers.iter();
    let ports: Vec<_> = containers
        .flat_map(|container| &container.ports)
        .map(|port| format!("{} {}", port.name, port.port))
        .collect();
    (!ports.is_empty()).then(|| ports.join(", "))
}

pub fn open(service: &ServiceResource) -> String {
    format!("Open service {}", service.spec.name)
}

fn times(count: u64) -> String {
    match count {
        1 => "once".into(),
        2 => "twice".into(),
        count => format!("{count} times"),
    }
}

/// The state of a copy in a word or two.
pub fn copy_state(state: &CopyState) -> String {
    copy_standing(state).2
}

/// The number of a copy as people count, from 1. The API counts from 0.
fn number(replica: u64) -> u64 {
    replica.saturating_add(1)
}

pub fn copy_name(copy: &Copy) -> String {
    format!("Copy {}", number(copy.replica))
}

pub fn copy_main(copy: &Copy) -> String {
    format!(
        "{}: {}",
        copy_name(copy),
        copy_state(&copy.state).to_lowercase()
    )
}

/// The name of a node, or its ID where the account may not list the nodes.
fn node(id: Id, nodes: &[Node]) -> String {
    nodes
        .iter()
        .find(|node| node.id == id)
        .map_or_else(|| format!("machine {id}"), |node| node.name.clone())
}

/// Where a copy is, and what is wrong with it.
pub fn copy_detail(copy: &Copy, nodes: &[Node]) -> String {
    let mut parts = Vec::new();
    parts.extend(copy.node.map(|id| format!("On {}.", node(id, nodes))));
    parts.push(copy_note(copy));
    parts.retain(|part| !part.is_empty());
    parts.join(" ")
}

/// What is wrong with a copy, if anything is.
pub fn copy_note(copy: &Copy) -> String {
    let mut parts = Vec::new();
    match &copy.state {
        CopyState::Healthy if copy.exits > 0 => {
            parts.push(format!("It stopped {} before.", times(copy.exits)));
        }
        CopyState::Healthy if copy.stopped => parts.push("It stopped before.".into()),
        CopyState::Healthy | CopyState::Unreported | CopyState::Other(_) => {}
        CopyState::Starting if copy.stopped => {
            parts.push("It stopped, and its machine is starting it again.".into());
        }
        CopyState::Starting => parts.push("Its machine is starting it.".into()),
        CopyState::Unhealthy => parts.push(
            "It runs, but does not pass its health check. Just after a start that is normal."
                .into(),
        ),
        CopyState::Broken if copy.exits > 0 && copy.restarts > 0 => parts.push(format!(
            "It stopped {} and was started again {}.",
            times(copy.exits),
            times(copy.restarts)
        )),
        CopyState::Broken => parts
            .push("It stopped and was started again, and does not pass its health check.".into()),
        // A copy that its restart policy leaves as it is loses its place.
        CopyState::Stopped if copy.node.is_some() => {
            parts.push("It stopped, and will be started again.".into());
        }
        CopyState::Stopped => parts.push("It is not started again.".into()),
        CopyState::Uncertain => parts.push(match copy.silent_since {
            Some(since) => format!(
                "Not known right now. Its machine last reported {}.",
                format::ago(since)
            ),
            None => "Its machine does not confirm whether it runs.".into(),
        }),
        CopyState::Waiting => parts.push("A machine is being chosen.".into()),
        CopyState::Replacing => {
            parts.push("The previous version has to stop first.".into());
        }
        CopyState::Blocked(reason) => {
            parts.push(format!("Not placed: {}.", permanent::block_reason(reason)));
        }
        CopyState::Removing => parts.push("It is no longer wanted.".into()),
        CopyState::Stopping => parts.push("It gets time to finish first.".into()),
    }
    parts.join(" ")
}

/// Amounts, without the kinds that are zero.
fn amounts(amounts: &PermanentResourceAmounts) -> String {
    let mut parts = vec![
        format::cpu(amounts.cpu_millicores),
        format!("{} memory", format::exact_bytes(amounts.memory_bytes)),
    ];
    for (bytes, kind) in [
        (amounts.disk_bytes, "disk"),
        (amounts.gpu_memory_bytes, "GPU memory"),
    ] {
        if bytes > 0 {
            parts.push(format!("{} {kind}", format::exact_bytes(bytes)));
        }
    }
    parts.join(", ")
}

/// Whether a container names its image in a registry.
fn public_image(service: &ServiceResource) -> bool {
    let containers = &service.spec.workload.config.containers;
    containers
        .iter()
        .any(|container| matches!(container.image, ServiceImage::RegistryImageRef(_)))
}

/// What stands in the way of copies that no node can take, and what lifts it:
/// a sentence for each reason with how many copies it holds, then the advice.
pub fn blocked(service: &ServiceResource, copies: &[Copy]) -> Vec<String> {
    use PlacementBlockReason::*;
    let config = &service.spec.workload.config;
    services::blocks(copies)
        .iter()
        .flat_map(|(reason, count)| {
            let advice = match reason {
                InsufficientBudget => format!(
                    "Each copy asks for {}. Ask for less, run fewer copies, or have the operator make more room.",
                    amounts(&services::needs(&service.spec))
                ),
                ArchitectureMismatch => format!(
                    "The service is made for {}. It needs a machine with that processor.",
                    architecture(&config.architecture)
                ),
                ImagesUnresolved if public_image(service) => format!(
                    "Check the name and digest of the image, that everyone may download it, and that it exists for {}. The installation keeps trying.",
                    architecture(&config.architecture)
                ),
                HostOutdated => {
                    "Ask the operator to update Canaveral on the machines. The service starts by itself after that.".into()
                }
                ImagesUnresolved => format!(
                    "Check that the operator has added the image for this project, and that it exists for {}. The installation keeps trying.",
                    architecture(&config.architecture)
                ),
                ImageSourceNotAllowed => {
                    "The limits of this project do not allow images from a registry. An admin of the project can see them on the Queue screen.".into()
                }
                InternetAccessUnavailable => {
                    "It starts by itself once a machine has one. If it does not need the internet, choose Change and turn off its internet access.".into()
                }
                TenancyNotDedicated => {
                    "Services run only on a machine that is dedicated to their organisation. The operator can dedicate one.".into()
                }
                _ => "It starts by itself once a machine can take it.".into(),
            };
            [
                format!(
                    "{count} {} cannot be placed: {}.",
                    copies_word(*count),
                    permanent::block_reason(reason)
                ),
                advice,
            ]
        })
        .collect()
}

/// What a container listens on.
pub fn container_row(container: &PermanentContainer) -> String {
    format!("Ports: {}", ports(container))
}

/// What a direct change does to a service that something else manages.
pub fn managed(service: &ServiceResource) -> Vec<String> {
    let manager = match &service.managed_by {
        PermanentManager::Direct(_) => return Vec::new(),
        PermanentManager::Stack(_) => "A stack file",
        PermanentManager::Gitops(_) => "A GitOps source",
        PermanentManager::Terraform(_) => "A Terraform state",
    };
    vec![
        format!("{manager} manages this service."),
        "After a change here it cannot change the service any more, until you give the service back to it with Change management.".into(),
    ]
}

/// What stopping a service ends, and what it leaves.
pub fn stopping() -> Vec<String> {
    vec![
        "Traffic to it ends at once. Then each copy gets time to finish.".into(),
        "Kept: its settings, its number of copies, and its volumes with their data.".into(),
    ]
}

/// What a restart ends, and what it leaves.
pub fn restarting() -> Vec<String> {
    vec![
        "Lost: everything its copies wrote outside a volume.".into(),
        "Kept: its settings, and its volumes with their data.".into(),
    ]
}

/// What starting a service brings back.
pub fn starting(service: &ServiceResource) -> Vec<String> {
    let copies = service.spec.workload.config.replicas as usize;
    vec![format!(
        "{} gets {} again.",
        service.spec.name,
        count(copies)
    )]
}

/// What it means to turn the internet access of a service on or off.
pub fn internet(service: &ServiceResource, on: bool) -> Vec<String> {
    let lines = match (on, services::rest(service)) {
        (true, None) => vec![new_service::INTERNET_HELP, INTERNET_ON_STOPS],
        (false, None) => vec![INTERNET_OFF_STOPS],
        (true, Some(_)) => vec![
            new_service::INTERNET_HELP,
            new_service::INTERNET_WAITS,
            INTERNET_LATER,
        ],
        (false, Some(_)) => vec![INTERNET_LATER],
    };
    lines.into_iter().map(Into::into).collect()
}

/// What the removal of a service takes away, and what it leaves.
pub fn removal(service: &ServiceResource) -> Vec<String> {
    let copies = service.spec.workload.config.replicas;
    vec![
        format!(
            "{} stops, with its {}.",
            service.spec.name,
            match copies {
                1 => "copy".into(),
                copies => format!("{copies} copies"),
            }
        ),
        "Lost: its settings, and everything its copies wrote outside a volume.".into(),
        "Kept: its volumes with their data, and the routes to it. Those routes answer nobody until they lead somewhere else.".into(),
    ]
}

/// Which copies a last error is of.
pub fn error_of(copies: &[u64]) -> String {
    match copies {
        [one] => format!("Copy {}", number(*one)),
        copies => format!(
            "Copies {}",
            copies
                .iter()
                .map(|copy| number(*copy).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

pub fn last_error(error: &LastError) -> String {
    match error {
        LastError::Wrote(text) => text.clone(),
        LastError::Nothing => "It stopped without writing anything.".into(),
        LastError::Gone => "What it wrote before it stopped is no longer on its machine.".into(),
        LastError::Unreachable => {
            "What it wrote is on its machine, and that machine does not answer now.".into()
        }
        LastError::Busy => {
            "Its machine is busy with other readers. The Console asks again by itself.".into()
        }
    }
}

pub fn architecture(architecture: &PermanentServiceConfigArchitecture) -> String {
    new_service::architecture(architecture.as_str())
}

/// An image by the name that people know, with its registry.
pub fn image_name(image: &RegistryImageRef) -> String {
    let tag = image.tag.iter().map(|tag| format!(":{tag}"));
    let tag: String = tag.collect();
    format!("{}/{}{tag}", image.registry, image.repository)
}

/// Enough of a digest to tell two images apart.
pub fn short_digest(digest: &str) -> String {
    let (kind, value) = digest.split_once(':').unwrap_or(("", digest));
    let start: String = value.chars().take(12).collect();
    format!("{kind}:{start}")
}

/// The variables of a container, each with the start of its value.
fn environment(variables: &[EnvironmentVariable]) -> String {
    const SHOWN: usize = 40;
    let one = |variable: &EnvironmentVariable| {
        let mut value: String = variable.value.chars().take(SHOWN).collect();
        if value.len() < variable.value.len() {
            value.push('…');
        }
        format!("{}={value}", variable.name)
    };
    variables.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn ports(container: &PermanentContainer) -> String {
    if container.ports.is_empty() {
        return NONE.into();
    }
    container
        .ports
        .iter()
        .map(|port| format!("{} ({})", port.port, port.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn seconds(count: u64) -> String {
    match count {
        1 => "second".into(),
        count => format!("{count} seconds"),
    }
}

pub fn health_check(check: &PermanentHealthCheck) -> String {
    format!(
        "Port {} every {}. After {} it gets no traffic.",
        check.port,
        seconds(check.interval_seconds),
        match check.failure_threshold {
            1 => "a failure".into(),
            failures => format!("{failures} failures in a row"),
        }
    )
}

fn restart_policy(policy: &PermanentRestartPolicy) -> String {
    match policy {
        PermanentRestartPolicy::Always => "Always".into(),
        PermanentRestartPolicy::OnFailure => "Only after a failure".into(),
        PermanentRestartPolicy::Never => "Never".into(),
        PermanentRestartPolicy::Unknown(other) => format!("Other ({other})"),
    }
}

/// A condition of a node that is not sure of a copy, in a sentence.
fn uncertain(condition: &PermanentCondition) -> String {
    match (services::subject(condition), condition.reason.as_str()) {
        (Some((replica, _)), "host_executor_execution_capacity") => format!(
            "The host executor had no free place for copy {}.",
            number(replica)
        ),
        (Some((replica, _)), "host_executor_slot_held") => format!(
            "The host executor still held the earlier execution of copy {}.",
            number(replica),
        ),
        (Some((replica, _)), "no_executor" | "remote_executor_refused") => format!(
            "A machine refused to start copy {}. The log of canaverald on that machine says why.",
            number(replica)
        ),
        // Its message has the number that the API gives the copy.
        (Some((replica, _)), _) => format!(
            "Its machine is not sure of copy {} ({}).",
            number(replica),
            condition.reason
        ),
        _ => self::condition(condition),
    }
}

/// A condition in a sentence. The API starts what it says of one copy with
/// the number that it gives the copy.
fn condition(condition: &PermanentCondition) -> String {
    let of_copy = condition.message.as_deref().and_then(|message| {
        let rest = message.strip_prefix("Replica ")?;
        let end = rest.find(|one: char| !one.is_ascii_digit());
        let (replica, rest) = rest.split_at(end.unwrap_or(rest.len()));
        let copy = number(replica.parse().ok()?);
        Some(format!("Copy {copy}{}", rest.trim_end_matches('.')))
    });
    match of_copy {
        Some(message) => permanent::condition(&PermanentCondition {
            message: Some(message),
            ..condition.clone()
        }),
        None => permanent::condition(condition),
    }
}

/// The conditions that the copies and the state do not say already.
pub fn other_conditions(service: &ServiceResource, copies: &[Copy]) -> Option<String> {
    use PermanentConditionType::*;
    // The copy says it, unless none does.
    let said = |condition: &PermanentCondition| {
        let subject = services::subject(condition);
        copies.iter().any(|copy| {
            copy.state == CopyState::Uncertain
                && subject.is_none_or(|(replica, _)| replica == copy.replica)
        })
    };
    let others: Vec<_> = service
        .conditions
        .iter()
        .filter(|condition| {
            !matches!(
                condition.r#type,
                PlacementBlocked | ReadinessPending | NotReady | DeletionPending
            ) && !(condition.r#type == HostUncertain && said(condition))
        })
        .map(|condition| match condition.r#type {
            HostUncertain => uncertain(condition),
            // Why the image is not there, in a sentence.
            ReferenceUnresolved if condition.message.is_some() => {
                condition.message.clone().unwrap_or_default()
            }
            _ => self::condition(condition),
        })
        .collect();
    (!others.is_empty()).then(|| others.join(" "))
}

/// The volumes of a container, by ID, and where it finds them.
fn volumes(container: &PermanentContainer) -> String {
    container
        .volumes
        .iter()
        .map(|volume| match &volume.destination {
            Some(destination) => format!("{} at {destination}", volume.id),
            None => format!("{}, not mounted", volume.id),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The settings of a service, under plain labels.
pub fn details(service: &ServiceResource) -> Vec<(&'static str, String)> {
    let config = &service.spec.workload.config;
    let internet = new_service::internet(services::internet(&service.spec));
    let mut details = vec![
        (ARCHITECTURE, architecture(&config.architecture)),
        (new_service::INTERNET, internet.into()),
    ];
    for container in &config.containers {
        details.push((CONTAINER, container.name.clone()));
        details.push(match &container.image {
            ServiceImage::RegistryImageRef(image) => (
                IMAGE,
                format!("{} ({})", image_name(image), short_digest(&image.digest)),
            ),
            // Only its ID is known.
            ServiceImage::ImageRef(image) => (IMAGE_ID, image.id.to_string()),
        });
        details.push((PORTS, ports(container)));
        details.push((
            HEALTH_CHECK,
            container
                .health_check
                .iter()
                .flatten()
                .next()
                .map_or_else(|| NONE.into(), health_check),
        ));
        if let Some(variables) = container
            .environment
            .as_deref()
            .filter(|all| !all.is_empty())
        {
            details.push((VARIABLES, environment(variables)));
        }
        details.push((RESOURCES, amounts(&container.resources)));
        details.push((RESTARTS, restart_policy(&container.restart_policy)));
        if !container.volumes.is_empty() {
            details.push((VOLUMES, volumes(container)));
        }
    }
    details.extend([
        (
            permanent::MANAGED_BY,
            permanent::manager(&service.managed_by),
        ),
        (permanent::VERSION, service.version.to_string()),
        (permanent::ID, service.id.to_string()),
    ]);
    details
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const ID: &str = "4d000000-0000-4000-8000-000000000001";

    /// A service with one copy for each of `copies`, which its node reports so.
    fn service(state: &str, copies: &[&str]) -> ServiceResource {
        let steps: Vec<_> = (0..copies.len())
            .map(|replica| {
                json!({ "replica": replica,
                "remotePlacement": { "state": "placed", "nodeId": ID } })
            })
            .collect();
        let observed: Vec<Value> = copies
            .iter()
            .enumerate()
            .map(|(replica, state)| {
                json!({ "replica": replica, "generation": 2, "state": state, "exits": 0,
                        "restarts": 0, "permitId": 2, "sequence": 1, "stopEvidence": null })
            })
            .collect();
        serde_json::from_value(json!({
            "id": ID, "version": 3, "generation": 2, "state": state,
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
            "observed": observed, "replicaSteps": steps,
            "project": { "organisationId": ID, "projectId": ID },
            "spec": { "name": "web", "schemaVersion": 1, "workload": {
                "kind": "service",
                "config": { "architecture": "x86_64", "replicas": copies.len(),
                            "containers": [] },
            } },
        }))
        .unwrap()
    }

    #[test]
    fn a_card_says_how_a_service_does_by_its_worst_copy() {
        let says = |state, copies: &[&str]| {
            let (tone, words, squares) = standing(&service(state, copies));
            // A square for each copy that is wanted.
            let wanted = if state == "deleting" { 0 } else { copies.len() };
            assert_eq!(squares.len(), wanted);
            (tone, words)
        };
        assert_eq!(
            says("desired", &["ready"]),
            (Tone::Active, "Healthy".into())
        );
        assert_eq!(
            says("desired", &["ready", "ready"]),
            (Tone::Active, "2 of 2 healthy".into())
        );
        // The number says it already.
        assert_eq!(
            says("desired", &["ready", "not_ready"]),
            (Tone::Warning, "1 of 2 healthy".into())
        );
        assert_eq!(
            says("desired", &["not_ready"]),
            (Tone::Warning, NOT_YET.into())
        );
        assert_eq!(
            says("desired", &["ready", "starting", "not_ready"]),
            (Tone::Warning, "1 of 3 healthy".into())
        );
        assert_eq!(
            says("deleting", &["ready"]),
            (Tone::Busy, "Being removed".into())
        );
    }

    #[test]
    fn a_card_says_that_someone_stopped_the_service() {
        let mut service = service("desired", &["ready", "ready"]);
        service.spec.workload.config.stopped = Some(true);
        let (tone, words, squares) = standing(&service);
        assert_eq!((tone, words.as_str()), (Tone::Busy, "Stopping"));
        assert_eq!(squares, [Tone::Busy; 2]);
        service.observed.clear();
        service.conditions =
            serde_json::from_value(json!([{ "type": "stopped", "reason": "stopped_on_request" }]))
                .unwrap();
        let (tone, words, squares) = standing(&service);
        assert_eq!((tone, words.as_str()), (Tone::Idle, "Stopped"));
        assert_eq!(squares, [Tone::Idle; 2]);
    }

    #[test]
    fn a_card_says_that_an_image_is_being_looked_up() {
        let mut service = service("desired", &["ready"]);
        // As the list answers: without the placement.
        service.replica_steps = None;
        service.observed.clear();
        assert_eq!(standing(&service).1, "Not reported yet");
        service.conditions =
            serde_json::from_value(json!([{ "type": "reference_unresolved", "reason": "registry_resolution_unconfirmed" }])).unwrap();
        assert_eq!(standing(&service).0, Tone::Busy);
        assert_eq!(standing(&service).1, "Looking up its image");
    }

    #[test]
    fn a_condition_of_a_copy_has_the_number_that_the_copy_has_on_screen() {
        let said = |message: &str| {
            let read = serde_json::from_value(serde_json::json!({
                "type": "volume_not_ready", "reason": "node_unreachable", "message": message,
            }));
            condition(&read.unwrap())
        };
        assert_eq!(
            said("Replica 0 is waiting for contact with the node that holds its volume."),
            "A volume is not ready (node_unreachable): Copy 1 is waiting for contact with the node that holds its volume."
        );
        assert_eq!(
            said("Replica 9, permit 2"),
            "A volume is not ready (node_unreachable): Copy 10, permit 2."
        );
        for other in ["Replica sets are full", "The disk of Replica 1 is full"] {
            assert_eq!(
                said(other),
                format!("A volume is not ready (node_unreachable): {other}.")
            );
        }
    }
}
