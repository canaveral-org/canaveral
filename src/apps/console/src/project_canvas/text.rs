//! What the blocks of a project say.

use std::collections::BTreeSet;

use canaveral_sdk::types::{
    HostnameCertificateStatusState, HostnameState, HostnameStatus, HostnameVerificationResult, Id,
    IngressStatus, IngressStatusReason, IngressStatusState, Node, PermanentManager, ServiceImage,
    ServiceResource, VmResource, VolumeResource,
};

use super::{changes::BadFolder, map::Thing};
use crate::{
    canvas::{BlockState, BlockVisual, Refusal, Tone},
    model::{
        errors::Wording,
        format, look,
        services::Copy,
        text::{permanent, services, vms, volumes},
    },
};

pub use crate::model::text::routes::audience;

pub const NODE: &str = "Machine";
pub const FOLDER: &str = "Folder";
pub const PORT: &str = "Port";
pub const PROCESSOR: &str = "Processor";
pub const AUDIENCE: &str = "Open to";
pub const SENDS_TO: &str = "Sends to";
pub const MANAGED_BY: &str = "Managed by";
pub const SERVICE: &str = "Service";
pub const VM: &str = "Virtual machine";
pub const VOLUME: &str = "Volume";
pub const SECRET: &str = "Secret";
pub const DATABASE: &str = "Database";
pub const DATABASES: &str = "Databases";
pub const DATABASES_LOADING: &str = "Loading databases…";
pub const DATABASES_OLD: &str = "Showing the last known databases. Their state may have changed.";
pub const VOLUME_DATABASE_UNKNOWN: &str = "It’s unknown whether a database uses this volume.";
pub const DATABASES_UNKNOWN: &str =
    "The project’s databases are unknown. Try reading them again in Storage.";
pub const EMPTY_WHILE_READING: &str = "No services yet.";
pub const DATABASE_UNKNOWN: &str = "Running state unknown";
pub const DATABASE_DECLARED: &str = "Saved";
pub const DATABASE_SERVICE_UNKNOWN: &str = "Connected service unknown";
pub const DATABASE_VOLUME: &str = "Data volume";
pub const DATA_FOR: &str = "Holds data for";
pub const DATABASE_DATA: &str = "This volume holds a database’s data. Manage it in Storage.";
pub const DRAFT_CONFLICT: &str = "Someone else changed this while it was waiting.";
pub const KEEP_MY_DRAFT: &str = "Keep my draft";
pub const DRAFT_SETTINGS: &str = "Changes service settings.";
pub const DRAFT_VARIABLES: &str = "Changes service variables.";

pub fn gets_database(name: &str) -> String {
    format!("Connects to {name}.")
}

pub fn loses_database(name: &str) -> String {
    format!("Disconnects from {name}.")
}

pub fn database_now(name: &str, service: Option<String>) -> String {
    match service {
        Some(service) => format!("{name} is now connected to {service}."),
        None => format!("{name} is now disconnected."),
    }
}

pub fn take_back_one(what: &str) -> String {
    format!("Take back this draft. {what}")
}
pub const OPEN_STORAGE: &str = "Open in Storage";
pub const NEW_BLOCK: &str = "New";
pub const NO_PLACE: &str = "No saved place";
pub const ADMIN_ONLY: &str = "Only project admins can open this project";
pub const GO_TO_APPS: &str = "Go to my apps";
pub const ACCESS_LOADING: &str = "Checking project access…";
pub const ACCESS_UNKNOWN: &str = "Could not check project access";
pub const ADMIN_NAMES_UNKNOWN: &str = "The project admin names are unknown.";
pub const TAKE_OVER: &str = "Take over by hand";
pub const TAKE_OVER_INTRO: &str = "You can make changes here after taking over. The file no longer decides how this works. Whoever keeps the file can apply it again.";
/// Where an app finds the value of a secret.
pub const FILE: &str = "An app reads it from";
/// Said on the block of a service that a member said does not work.
pub const REPORTED: &str = "Reported";
pub const NOT_WORKING: &str = "Does not work";
pub const VOLUME_GONE: &str = "Its volume no longer exists";
pub use crate::model::text::routes::SERVICE_GONE;
/// Why a change is off while the connection is lost.
pub const STALE: &str = "Canaveral cannot be reached, so nothing can change now.";
/// Why a line stays that leads from an address.
pub const LINE_OF_ADDRESS: &str =
    "An address always leads somewhere. Open the address to send it somewhere else.";
/// Why a line stays that leads from a service to a secret.
pub const LINE_OF_SECRET: &str =
    "What a service reads is part of the service. Select the service to see what can be changed.";
/// Why a secret does not open.
pub const SECRET_NOT_OPENED: &str =
    "A secret has no screen of its own. What can be done with it is beside the canvas.";
/// Why a line stays that leads from a virtual machine to its volume.
pub const LINE_OF_VM: &str =
    "A virtual machine gets other volumes on its own screen, not on the canvas yet.";
/// Why no line is drawn from where a service receives.
pub const SENT_FROM_ADDRESS: &str = "Open the address to choose where it sends its visitors.";
pub const BEING_REMOVED: &str = "It is being removed.";
/// Why a change that was planned is dropped.
pub const NOTHING_TO_CHANGE: &str = "What this change was for is not here any more.";

pub fn port_gone(service: &str, port: &str) -> String {
    format!("{service} has no port {port}")
}

pub fn tcp_port(port: u64) -> String {
    format!("TCP port {port}")
}

pub use crate::model::text::routes::on_loan as environment;

/// Who changes a thing, unless people do it directly.
pub fn manager(manager: &PermanentManager) -> Option<&'static str> {
    match manager {
        PermanentManager::Direct(_) => None,
        PermanentManager::Stack(_) => Some("A stack file"),
        PermanentManager::Gitops(_) => Some("Git"),
        PermanentManager::Terraform(_) => Some("Terraform"),
    }
}

/// Why a service that `manager` changes stays as it is here, such as "Git".
pub fn changed_there(manager: &str) -> String {
    format!("{manager} manages this. Make changes there, or take over by hand.")
}

pub fn too_many_copies(copies: u64) -> String {
    format!(
        "It has {copies} copies, and only one copy can write to a volume. Make it one copy first."
    )
}

pub fn already_used(user: &str) -> String {
    format!("{user} already uses this volume, and only one can.")
}

/// The node by its name, or several by their number. Nothing when it is not
/// known what the only one is called.
pub fn nodes(ids: &BTreeSet<Id>, known: &[Node]) -> Option<String> {
    let mut ids = ids.iter();
    match (ids.next()?, ids.count()) {
        (id, 0) => {
            let node = known.iter().find(|node| node.id == *id)?;
            Some(node.name.clone())
        }
        (_, others) => Some(format!("{} machines", others + 1)),
    }
}

// Lines that are drawn or taken away, and applied later.

pub const ATTACH: &str = "Attach a volume";
pub const CONTAINER: &str = "Container";
pub const ADD_TO_CHANGES: &str = "Add to the changes";
pub const ADDED_TO_CHANGES: &str = "Added to the changes.";
pub const REMOVE_DRAFT: &str = "Remove from the project";
pub const REMOVAL_WAITS: &str = "The removal waits until you deploy the changes.";
pub const VOLUME_REMOVAL: &str = "The volume and its data will be removed.";
pub const DATABASE_REMOVAL: &str = "The database and its data will be removed.";
pub const SERVICE_REMOVAL: &str = "The service and its copies will be removed.";
pub const ADDRESS_REMOVAL: &str = "The public address will stop serving traffic.";
pub const VM_REMOVAL: &str = "The virtual machine and its copies will be removed.";
pub const INTERNET_ALLOWED: &str = "Allow internet access";
pub const INTERNET_BLOCKED: &str = "Block internet access";
pub const SERVICE_STOPPED: &str = "Keep the service stopped";
pub const SERVICE_RUNNING: &str = "Run the service";

pub fn desired_copies(count: u64) -> String {
    format!("Run {count} copies")
}

pub fn changed_setting(mine: &str, theirs: &str) -> String {
    format!("My draft is {mine}. The project currently says {theirs}.")
}

pub fn changed_variable(
    container: &str,
    variable: &str,
    values: Option<(Option<&str>, Option<&str>)>,
) -> String {
    let subject = format!("{container}: {variable}");
    match values {
        Some((mine, theirs)) => {
            let mine = mine.unwrap_or("not set");
            let theirs = theirs.unwrap_or("not set");
            format!("{subject}. My draft is {mine}. The project currently says {theirs}.")
        }
        None => format!("{subject} differs from the value in your draft."),
    }
}

pub const VALUE_NOT_KEPT: &str = "The value was not kept. Fill it in again.";
pub const ANSWER_LOST: &str = "The answer was lost. The project is being read again.";
pub const EARLIER_WORK_PENDING: &str = "Earlier work on this has not finished.";
pub const READ_NOT_SEEN: &str =
    "The change was not confirmed in a read. Review it and press Deploy again.";
pub const STILL_REMOVING: &str = "Still being removed.";
pub const STILL_HELD: &str =
    "The machine is still holding this volume. Press Deploy again when it lets go.";

pub fn waiting_for_volume(name: &str) -> String {
    format!("Waiting until the machine lets go of {name}.")
}

pub const TAKE_THEIRS: &str = "Take theirs";
pub const KEEP_MINE: &str = "Keep mine";
pub const DEPLOY_AGAIN: &str = "Deploy again";

pub fn removal_connected(name: &str, user: &str) -> String {
    format!("{name} stays: it is still connected to {user}.")
}

pub fn remove_first(thing: Thing, from: Thing, to: Thing, name: &str, user: &str) -> String {
    match (from, to) {
        (Thing::Service(_), Thing::Database(_)) => {
            format!("Disconnect {name} and {user} before removing {name}.")
        }
        (Thing::Route(_), Thing::Service(_)) => {
            format!("Move or remove the address {user} before removing {name}.")
        }
        (Thing::Service(_), Thing::Service(_)) => {
            format!("Remove the setting in {user} that names {name}, or remove {user} too.")
        }
        _ if thing == to => format!("{user} must let go of {name} before it can be removed."),
        _ => format!("{name} must let go of {user} first."),
    }
}

pub fn removal_stays(name: &str, user: &str) -> String {
    format!("{name} stays: {user} still uses it.")
}

pub fn removal_effect(thing: Thing) -> &'static str {
    match thing {
        Thing::Volume(_) => VOLUME_REMOVAL,
        Thing::Database(_) => DATABASE_REMOVAL,
        Thing::Secret(_) => "The secret and its value will be removed.",
        Thing::Service(_) => SERVICE_REMOVAL,
        Thing::Route(_) => ADDRESS_REMOVAL,
        Thing::Vm(_) => VM_REMOVAL,
    }
}
pub const CHOOSE_ADDRESS_PORT: &str = "Choose where this address sends traffic";
pub const ADDRESS_WAITS: &str = "The address keeps its current destination until you deploy.";
pub const SERVICE_HAS_NO_PORT: &str = "This service has no port that the address can use.";
pub const CREATE_SERVICES_FIRST: &str =
    "Deploy the two services before setting how they find each other.";
pub const USE_SERVICE_ADDRESS: &str = "Use this service’s address";
pub const ADDRESS_SETTING_NAME: &str = "Variable name";
pub const SERVICE_ADDRESS_WAITS: &str =
    "The service gets this setting when you deploy the changes.";
pub const SERVICE_ADDRESS_GONE: &str =
    "The service that this setting names is no longer available at that address.";

pub fn private_address_note(host: &str) -> String {
    format!("The variable gives the service this address: {host}.")
}

pub fn address_setting(name: &str, host: &str, removes: bool) -> String {
    if removes {
        return format!("Remove {name}, which points to {host}.");
    }
    format!("Set {name} to {host}.")
}

pub fn address_destination(service: &str, port: &str) -> String {
    format!("{service}, port {port}")
}

pub fn current_mount(path: &str, container: &str) -> String {
    if path.is_empty() {
        return format!("The volume is now mounted in {container}.");
    }
    format!("The volume is now mounted at {path} in {container}.")
}

pub fn sends_address(address: &str, to: &str) -> String {
    format!("{address} will send traffic to {to}.")
}

pub fn current_address(address: &str, to: &str) -> String {
    format!("{address} currently sends traffic to {to}.")
}
pub const CANCEL: &str = "Cancel";
pub const REVIEW: &str = "Review changes";
pub const NOT_YET: &str = "Not yet";
pub const APPLYING: &str = "The changes are being applied.";
pub const APPLIED: &str = "Every change is made.";
pub const TAKE_BACK: &str = "Take back";
pub const TAKE_BACK_ALL: &str = "Take back all";
pub const OK: &str = "OK";
pub const RESTARTS: &str = "It restarts, so it is away for a moment.";
pub const STAYS_STOPPED: &str = "It is stopped and stays stopped.";
pub const WILL_START: &str = "It starts.";
pub const WILL_STOP: &str = "It stops.";

pub fn where_in(service: &str) -> String {
    format!("{service} finds the volume in this folder. Nothing changes before you apply it.")
}

/// Why a volume cannot be in the folder that was typed.
pub fn bad_folder(problem: BadFolder) -> &'static str {
    match problem {
        BadFolder::Form => {
            "Type one folder in small letters, such as /data. Digits and dashes may follow."
        }
        BadFolder::System => {
            "The container needs this folder itself. Choose another, such as /data."
        }
        BadFolder::Taken => "Another volume is in this folder already.",
        BadFolder::Container => "The container for it is not there any more.",
        BadFolder::Full => "The container has as many volumes as it can have.",
    }
}

/// How many changes wait.
pub fn waiting(changes: usize) -> String {
    match changes {
        0 => "No changes wait.".into(),
        1 => "1 change is not applied yet.".into(),
        _ => format!("{changes} changes are not applied yet."),
    }
}

/// What a service gets, such as "Gets Volume 3c00 in /data".
pub fn attaches(volume: &str, folder: &str, container: Option<&str>) -> String {
    let of = container.map(|container| format!(" of its container {container}"));
    format!(
        "Gets the volume {volume} in {folder}{}.",
        of.unwrap_or_default()
    )
}

pub fn detaches(volume: &str) -> String {
    format!("Loses the volume {volume}. What is in the volume stays.")
}

/// Why the changes of a service did not happen.
pub fn not_applied(service: &str, why: &Wording) -> String {
    format!("{service} did not change. {} {}", why.what, why.then)
}

/// What happens to a service that is planned here.
pub fn creates(image: Option<&str>, copies: u64) -> String {
    let image = image.map_or_else(String::new, |image| format!(" from {image}"));
    let copies = match copies {
        0 => ", with no copies yet".into(),
        1 => String::new(),
        copies => format!(", with {copies} copies"),
    };
    format!("This service is made{image}{copies}.")
}

/// Why a planned service cannot be made as it is.
pub fn not_ready(why: &Wording) -> String {
    format!("It is not ready. {} {}", why.what, why.then)
}

/// Why a planned service was not made.
pub fn not_created(service: &str, why: &Wording) -> String {
    format!("{service} was not made. {} {}", why.what, why.then)
}

/// The answer to a new service was lost. It has the same ID the next time.
pub fn maybe_created(service: &str) -> String {
    format!(
        "{service} may be made already, because the answer was lost. Applying this again does not \
         make it twice."
    )
}

/// A service whose answer was lost was changed here after that, and turned out
/// to be made. Which of both it is, nobody knows.
pub fn made_before(service: &str) -> String {
    format!(
        "{service} may have been made before its last changes here, so they may be missing. Open \
         it to check its settings."
    )
}

/// The answer to the changes of a service was lost.
pub fn maybe_applied(service: &str) -> String {
    format!(
        "{service} may have changed, because the answer was lost. Look at its lines before you \
         apply this again."
    )
}

/// Why a line that was just drawn is not there.
pub fn no_line(service: &str, why: &str) -> String {
    format!("{service} cannot have this volume. {why}")
}

/// Of a volume elsewhere, for someone who may not see the machines.
pub const MACHINE_NOT_SEEN: &str =
    "Only an operator can see whether the service can run on the machine that has it.";

/// Of the last volume of a service, for someone who may not see the machines.
pub const MAY_STRAY: &str =
    "Without a volume it may start on another machine. Then only an operator can give this one back.";

pub const TWO_MACHINES: &str =
    "All volumes of a service have to be on one machine, and another change gives it one elsewhere.";

/// What the canvas refuses, as what the API refuses is worded.
pub fn refused(why: &Refusal) -> Wording {
    Wording {
        field: None,
        what: why.reason.clone().into(),
        then: "Review the changes again.".into(),
    }
}

/// The image that a service runs, such as "nginx:1.29", with how many `others`
/// run beside it.
pub fn image(image: &ServiceImage, others: usize) -> String {
    let mut name = match image {
        ServiceImage::RegistryImageRef(image) => {
            let mut name = image.repository.trim_start_matches("library/").to_owned();
            if let Some(tag) = &image.tag {
                name.push(':');
                name.push_str(tag);
            }
            name
        }
        ServiceImage::ImageRef(image) => {
            let short: String = image.id.to_string().chars().take(8).collect();
            format!("Image {short}")
        }
    };
    if others > 0 {
        name.push_str(&format!(" and {others} more"));
    }
    name
}

/// A volume of this size, such as "Volume, 20 GB".
pub fn volume_of(bytes: u64) -> String {
    format!("{VOLUME}, {}", format::bytes(bytes))
}

/// What a virtual machine runs, such as "Virtual machine, Linux".
pub fn vm_of(vm: &VmResource) -> String {
    format!("{VM}, {}", vms::system(vm))
}

pub fn vm_state(vm: &VmResource) -> BlockState {
    let (tone, text) = vms::standing(vm);
    state(tone, text)
}

/// How large a virtual machine is, and for which processors.
pub fn vm_facts(vm: &VmResource) -> Vec<(&'static str, String)> {
    let config = &vm.spec.workload.config;
    vec![
        (vms::RESOURCES_LABEL, permanent::amounts(&config.resources)),
        (PROCESSOR, vms::architecture(&config.architecture)),
    ]
}

/// How full a volume is, for its block.
pub fn volume_used(share: f32) -> String {
    format!("{} used", look::percent(share))
}

pub const SPACE_USED: &str = "Space used";
pub const SPACE_UNKNOWN: &str = "Unknown";
pub const DRAFT_NEW: &str = "New";

pub fn more_addresses(more: usize) -> String {
    format!("and {more} more")
}

pub fn more_volumes(more: usize) -> String {
    if more == 1 {
        "1 more volume".into()
    } else {
        format!("{more} more volumes")
    }
}

pub fn part_trouble(part: &str, state: &str) -> String {
    format!("{part}: {state}")
}

fn state(tone: Tone, text: impl Into<String>) -> BlockState {
    BlockState {
        tone,
        text: text.into(),
    }
}

pub fn removing() -> BlockState {
    state(Tone::Busy, "Being removed")
}

/// A service that someone is about to make. A block draws only so many
/// copies, so the words count them when there are more.
pub fn not_made(copies: usize) -> BlockState {
    let text = match copies > BlockVisual::MOST_INDICATORS {
        true => format!("Not created yet, {copies} copies"),
        false => "Not created yet".into(),
    };
    state(Tone::Idle, text)
}

/// A planned service that was refused, or whose answer was lost. Its form says
/// more.
pub fn not_made_yet(lost: bool) -> BlockState {
    match lost {
        true => state(Tone::Warning, "May be made already"),
        false => state(Tone::Danger, "Was not made"),
    }
}

/// A service that was made a moment ago, and was not read since.
pub fn just_made() -> BlockState {
    state(Tone::Idle, permanent::NOT_REPORTED)
}

/// How a service does, and each of its copies.
pub fn service_state(service: &ServiceResource, copies: Vec<Copy>) -> (BlockState, Vec<Tone>) {
    let (tone, text, copies) = services::standing_with(service, copies);
    (state(tone, text), copies)
}

/// How a volume does. `used` says whether a service names it: here nothing
/// else says that none does.
pub fn volume_state(volume: &VolumeResource, used: bool) -> BlockState {
    match volumes::state(volume, Some(used)) {
        (tone, text) if text == volumes::NOT_ATTACHED => state(tone, volumes::UNUSED),
        (tone, text) => state(tone, text),
    }
}

const NOT_PUBLISHED: &str = "Not published";

pub fn address_unknown() -> BlockState {
    state(Tone::Idle, "Publication unknown")
}

/// Nothing is wrong with an address when someone stopped what is behind it.
fn service_stopped() -> BlockState {
    state(Tone::Idle, "Its service is stopped")
}

/// Whether a TCP address takes traffic, or what it waits for. One without a
/// status was never published. `stopped` says that someone stopped its service.
pub fn port_state(status: Option<&IngressStatus>, stopped: bool) -> BlockState {
    use IngressStatusReason::*;
    let Some(status) = status else {
        return state(Tone::Idle, NOT_PUBLISHED);
    };
    match &status.state {
        IngressStatusState::Withdrawing => return state(Tone::Busy, "Being closed"),
        // It also serves while it is full, and then turns people away.
        IngressStatusState::Serving if matches!(status.reason, Serving) => {
            return state(Tone::Active, "Published")
        }
        IngressStatusState::Serving
        | IngressStatusState::Inert
        | IngressStatusState::Pending
        | IngressStatusState::Unknown(_) => {}
    }
    let (tone, text) = match &status.reason {
        PublicationRequired => (Tone::Idle, NOT_PUBLISHED),
        ListenerPending | ConnectionSharePending => (Tone::Busy, "Being opened"),
        WithdrawalPending => (Tone::Busy, "Being closed"),
        BackendUnresolved => (Tone::Warning, "Its service is not found yet"),
        NoReadyReplica if stopped => return service_stopped(),
        NoReadyReplica => (Tone::Warning, "No healthy copy to send to"),
        NodeUnavailable => (Tone::Warning, "Its machine does not answer"),
        NodeBindingWithdrawn | BindAddressRevoked | DelegationRevoked => {
            (Tone::Danger, "Its port was taken back")
        }
        ProjectConnectionShareExhausted | NodeConnectionLimitExhausted => {
            (Tone::Danger, "Full, new visitors are refused")
        }
        DescriptorLimitInsufficient => (Tone::Danger, "The machine has no room for it"),
        ListenerAddressInUse => (Tone::Danger, "Its port is already in use"),
        Serving => (Tone::Busy, "Being opened"),
        Unknown(other) => return state(Tone::Idle, format!("Other state ({other})")),
    };
    state(tone, text)
}

// The screen around the canvas.

pub const SHOW_AS: &str = "Show the project as";
pub const CANVAS: &str = "Canvas";
pub const LIST: &str = "List";
pub const SHOW_ALL: &str = "Show all";
pub const ZOOM_IN: &str = "Zoom in";
pub const ZOOM_OUT: &str = "Zoom out";
pub const UNDO: &str = "Undo";
pub const NEW: &str = "New";
pub const DETAILS: &str = "Details";
pub const DEPLOY: &str = "Deploy";

pub fn changes_to_apply(changes: usize) -> String {
    if changes == 1 {
        "Apply 1 change".into()
    } else {
        format!("Apply {changes} changes")
    }
}
/// What needs a look, said once: things with one reason share a line.
pub fn one_line_each(issues: Vec<(Option<String>, String)>) -> Vec<String> {
    let mut lines: Vec<(Vec<String>, String)> = Vec::new();
    for (name, why) in issues {
        let same = |(names, known): &&mut (Vec<String>, String)| {
            *known == why && names.is_empty() == name.is_none()
        };
        match (lines.iter_mut().find(same), name) {
            (Some((names, _)), Some(name)) if !names.contains(&name) => names.push(name),
            (Some(_), _) => {}
            (None, name) => lines.push((name.into_iter().collect(), why)),
        }
    }
    lines
        .into_iter()
        .map(|(names, why)| match names.is_empty() {
            true => why,
            false => format!("{}: {why}", names.join(", ")),
        })
        .collect()
}
pub const NEW_SERVICE: &str = "New service";
pub const LOADING: &str = "Loading the project…";
/// The start of why a move is not saved.
pub const NOT_SAVED: &str = "Where you put the blocks is not saved yet.";
/// Of a cluster from before places were kept.
pub const NOT_KEPT: &str = "This cluster is too old to keep where you put the blocks, so they go back when you leave. Upgrade it to keep them.";
pub const READING_AGAIN: &str = "Trying again…";
pub const EMPTY: &str = "This project is empty.";
pub const EMPTY_THEN: &str =
    "Services, virtual machines, volumes, secrets and public addresses show up here as soon as someone makes them.";
pub const ADDRESSES: &str = "Public addresses";
pub const SERVICES: &str = "Services";
pub const VMS: &str = "Virtual machines";
pub const VOLUMES: &str = "Volumes";
pub const SECRETS: &str = "Secrets";
/// The name of the cards with what is known of an address or a volume.
pub const KNOWN: &str = "Known of it";
pub const JOINED: &str = "Joined to";
pub const OPEN: &str = "Open";
pub const SHOW: &str = "Show";
/// Whether a hostname takes traffic, or what it waits for. `stopped` says that
/// someone stopped its service.
pub fn hostname_state(claim: Option<&HostnameStatus>, stopped: bool) -> BlockState {
    use HostnameCertificateStatusState::*;
    let Some(claim) = claim else {
        return state(Tone::Idle, NOT_PUBLISHED);
    };
    match &claim.state {
        HostnameState::Pending => {
            let taken = claim.verification.as_ref().is_some_and(|proof| {
                matches!(
                    proof.result,
                    HostnameVerificationResult::HostnameUnavailable
                )
            });
            return if taken {
                state(Tone::Danger, "Another project has this name")
            } else {
                state(Tone::Busy, "Waiting for its DNS record")
            };
        }
        HostnameState::Withdrawing => return state(Tone::Busy, "Being closed"),
        HostnameState::Released => return state(Tone::Idle, NOT_PUBLISHED),
        HostnameState::Unknown(other) => {
            return state(Tone::Idle, format!("Other state ({other})"))
        }
        HostnameState::Verified | HostnameState::Active => {}
    }
    match &claim.certificate.state {
        Ready | Renewing => {}
        NotRequested | Issuing => return state(Tone::Busy, "Getting its certificate"),
        Expired => return state(Tone::Danger, "Its certificate has expired"),
        Failed => return state(Tone::Danger, "It could not get a certificate"),
        Withdrawing => return state(Tone::Busy, "Being closed"),
        Unknown(other) => return state(Tone::Idle, format!("Other state ({other})")),
    }
    let (ready, all) = (claim.ready_nodes.len(), claim.nodes.len());
    match (ready, &claim.state) {
        (0, HostnameState::Active) => state(Tone::Danger, "No machine takes its traffic"),
        (0, _) => state(Tone::Busy, "Being opened"),
        _ if ready < all => state(
            Tone::Warning,
            format!("{ready} of {all} machines take its traffic"),
        ),
        _ if stopped => service_stopped(),
        _ => state(Tone::Active, "Published"),
    }
}

/// Whether a service has a secret.
pub fn secret_state(used: bool) -> BlockState {
    if used {
        state(Tone::Active, "In use")
    } else {
        state(Tone::Idle, "Not used by a service")
    }
}

/// Why a volume does not open.
pub const VOLUME_NOT_OPENED: &str =
    "A volume has no screen of its own. What is known of it is beside the canvas.";

pub fn open(label: &str) -> String {
    format!("Open {label}")
}

pub fn show(label: &str) -> String {
    format!("Show {label}")
}

pub fn copy_address(address: &str) -> String {
    format!("Copy {address}")
}

/// What a thing is.
pub fn what(thing: Thing) -> &'static str {
    match thing {
        Thing::Route(_) => "Address",
        Thing::Service(_) => SERVICE,
        Thing::Vm(_) => VM,
        Thing::Volume(_) => VOLUME,
        Thing::Database(_) => DATABASE,
        Thing::Secret(_) => SECRET,
    }
}

/// What a thing is and what its block says below its name, in one line.
pub fn about(thing: Thing, detail: Option<&str>) -> String {
    let what = what(thing);
    match detail {
        None => what.into(),
        Some(detail) if detail.starts_with(what) => detail.into(),
        Some(detail) => match detail.strip_prefix("On ") {
            Some(nodes) => format!("{what}, on {nodes}"),
            None => format!("{what}, {detail}"),
        },
    }
}

pub fn old(since: u64) -> String {
    format!("This is how the project was on {}.", format::moment(since))
}
