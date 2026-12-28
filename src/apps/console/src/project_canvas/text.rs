//! What the blocks of a project say.

use std::collections::BTreeSet;

use canaveral_sdk::types::{
    HostnameCertificateStatusState, HostnameState, HostnameStatus, HostnameVerificationResult, Id,
    IngressStatus, IngressStatusReason, IngressStatusState, Node, PermanentManager, PermanentState,
    ServiceResource, VolumeCondition, VolumeResource,
};

use super::map::Thing;
use crate::{
    canvas::{BlockState, BlockVisual, Tone},
    model::{
        format, look,
        services::{self, Copy, CopyState, Rest},
        text::{permanent, volumes},
        volumes::{room, Room},
    },
};

pub use crate::model::text::routes::audience;

pub const NODE: &str = "Node";
pub const FOLDER: &str = "Folder";
pub const PORT: &str = "Port";
pub const AUDIENCE: &str = "Open to";
pub const SENDS_TO: &str = "Sends to";
pub const MANAGED_BY: &str = "Managed by";
pub const SERVICE: &str = "Service";
pub const VOLUME: &str = "Volume";
pub const VOLUME_GONE: &str = "Its volume no longer exists";
pub const SERVICE_GONE: &str = "Its service no longer exists";
/// Why a change is off while the connection is lost.
pub const STALE: &str = "Canaveral cannot be reached, so nothing can change now.";
/// Why a change is off that the canvas cannot make yet.
pub const NOT_HERE: &str = "This cannot be changed on the canvas yet. Open it to change it.";
/// The same for what does not open.
pub const NOT_YET: &str = "This cannot be changed on the canvas yet.";

pub fn port_gone(service: &str, port: &str) -> String {
    format!("{service} has no port {port}")
}

pub fn tcp_port(port: u64) -> String {
    format!("TCP port {port}")
}

pub fn environment(port: u64) -> String {
    format!("Something on loan, port {port}")
}

/// Who changes a thing, unless people do it directly.
pub fn manager(manager: &PermanentManager) -> Option<&'static str> {
    match manager {
        PermanentManager::Direct(_) => None,
        PermanentManager::Stack(_) => Some("A stack file"),
        PermanentManager::Gitops(_) => Some("Git"),
        PermanentManager::Terraform(_) => Some("Terraform"),
    }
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
        (_, others) => Some(format!("{} nodes", others + 1)),
    }
}

/// A volume of this size, such as "Volume, 20 GiB".
pub fn volume_of(bytes: u64) -> String {
    let size = format::bytes(bytes).replace(".0 ", " ");
    format!("{VOLUME}, {size}")
}

/// Where a service runs.
pub fn on(nodes: String) -> String {
    format!("On {nodes}")
}

/// How full a volume is, for its block.
pub fn volume_used(share: f32) -> String {
    format!("{} used", look::percent(share))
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
    let text = match copies > BlockVisual::MOST_COPIES {
        true => format!("Not created yet, {copies} copies"),
        false => "Not created yet".into(),
    };
    state(Tone::Idle, text)
}

fn stopping() -> BlockState {
    state(Tone::Busy, "Stopping")
}

/// How a service does. The worst of its copies decides, and how many are
/// healthy comes first when there are several.
pub fn service_state(service: &ServiceResource, copies: &[Copy]) -> BlockState {
    if service.state == PermanentState::Deleting {
        return removing();
    }
    match services::rest(service) {
        Some(Rest::Stopping) => return stopping(),
        Some(Rest::Stopped(_)) => return state(Tone::Idle, "Stopped"),
        None => {}
    }
    let healthy = services::count(copies, |copy| *copy == CopyState::Healthy);
    let wanted = service.spec.workload.config.replicas as usize;
    let worst = copies
        .iter()
        .filter(|copy| copy.state != CopyState::Removing)
        .map(|copy| copy_state(&copy.state))
        .max_by_key(|(rank, _)| *rank);
    let (tone, text) = match worst {
        None => return state(Tone::Idle, "No copies"),
        Some((_, worst)) => (worst.tone, worst.text),
    };
    match (wanted, healthy) {
        (1, _) => state(tone, text),
        (_, healthy) if healthy == wanted => state(tone, format!("{healthy} of {wanted} healthy")),
        _ => state(tone, format!("{healthy} of {wanted} healthy. {text}")),
    }
}

/// How each copy that should run does.
pub fn copies(copies: &[Copy]) -> Vec<Tone> {
    let wanted = copies
        .iter()
        .filter(|copy| copy.state != CopyState::Removing);
    wanted.map(|copy| copy_state(&copy.state).1.tone).collect()
}

/// How bad a state of a copy is next to the others, and what it is.
fn copy_state(copy: &CopyState) -> (u8, BlockState) {
    match copy {
        CopyState::Healthy => (0, state(Tone::Active, "Healthy")),
        CopyState::Removing => (0, removing()),
        CopyState::Stopping => (0, stopping()),
        CopyState::Unreported => (1, state(Tone::Idle, "Not reported yet")),
        CopyState::Other(other) => (1, state(Tone::Idle, format!("Other state ({other})"))),
        CopyState::Starting => (2, state(Tone::Busy, "Starting")),
        CopyState::Waiting => (2, state(Tone::Busy, "Choosing a node")),
        CopyState::Replacing => (2, state(Tone::Busy, "Replacing the old version")),
        CopyState::Unhealthy => (3, state(Tone::Warning, "Not healthy yet")),
        CopyState::Uncertain => (4, state(Tone::Warning, "Its node does not answer")),
        CopyState::Blocked(reason) => {
            let mut reason = permanent::block_reason(reason);
            reason[..1].make_ascii_uppercase();
            (5, state(Tone::Warning, reason))
        }
        CopyState::Stopped => (6, state(Tone::Danger, "Stopped")),
        CopyState::Broken => (7, state(Tone::Danger, "Keeps stopping")),
    }
}

/// How a volume does. `used` says whether a service names it.
pub fn volume_state(volume: &VolumeResource, used: bool) -> BlockState {
    let worst = volume.conditions.iter().filter_map(condition);
    if let Some((_, worst)) = worst.max_by_key(|(rank, _)| *rank) {
        let filled = [volumes::NEARLY_FULL, volumes::MACHINE_FULL].contains(&&*worst.text);
        return match room(volume) {
            Some(Room::Hardly) if filled => state(Tone::Danger, volumes::FULL),
            _ => worst,
        };
    }
    match (&volume.observed, used) {
        (Some(seen), _) if seen.attached => state(Tone::Active, "In use"),
        (Some(_), true) => state(Tone::Idle, "Waiting for its service"),
        (Some(_), false) => state(Tone::Idle, "Not used by a service"),
        (None, _) => state(Tone::Idle, "Not reported yet"),
    }
}

fn condition(condition: &VolumeCondition) -> Option<(u8, BlockState)> {
    use VolumeCondition::*;
    Some(match condition {
        AllocationPending => (2, state(Tone::Busy, "Choosing a node")),
        ProvisionPending => (2, state(Tone::Busy, "Being made")),
        AttachmentPending => (2, state(Tone::Busy, "Being attached")),
        GrowthPending => (2, state(Tone::Busy, "Growing")),
        DeletionPending => (3, removing()),
        DetachUnconfirmed => (4, state(Tone::Warning, "Its old node still holds it")),
        StaleCopy => (4, state(Tone::Warning, "An old copy is left on a node")),
        NearlyFull => (1, state(Tone::Warning, volumes::NEARLY_FULL)),
        NodeFull => (4, state(Tone::Warning, volumes::MACHINE_FULL)),
        Unavailable => (5, state(Tone::Danger, "Not available")),
        EngineRefused => (5, state(Tone::Danger, "The node refused it")),
        // Who manages it says nothing about how it does.
        ManagementDrift => return None,
        Unknown(other) => (0, state(Tone::Idle, format!("Other state ({other})"))),
    })
}

const NOT_PUBLISHED: &str = "Not published";

/// Whether a TCP address takes traffic, or what it waits for. One without a
/// status was never published.
pub fn port_state(status: Option<&IngressStatus>) -> BlockState {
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
        NoReadyReplica => (Tone::Warning, "No healthy copy to send to"),
        NodeUnavailable => (Tone::Warning, "Its node does not answer"),
        NodeBindingWithdrawn | BindAddressRevoked | DelegationRevoked => {
            (Tone::Danger, "Its port was taken back")
        }
        ProjectConnectionShareExhausted | NodeConnectionLimitExhausted => {
            (Tone::Danger, "Full, new visitors are refused")
        }
        DescriptorLimitInsufficient => (Tone::Danger, "The node has no room for it"),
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
pub const SETTINGS: &str = "Settings";
pub const LOADING: &str = "Loading the project…";
pub const READING_AGAIN: &str = "Trying again…";
pub const EMPTY: &str = "This project is empty.";
pub const EMPTY_THEN: &str =
    "Services, volumes and public addresses show up here as soon as someone makes them.";
pub const ADDRESSES: &str = "Public addresses";
pub const SERVICES: &str = "Services";
pub const VOLUMES: &str = "Volumes";
/// The name of the cards with what is known of an address or a volume.
pub const KNOWN: &str = "Known of it";
pub const JOINED: &str = "Joined to";
pub const OPEN: &str = "Open";
pub const SHOW: &str = "Show";
/// Whether a hostname takes traffic, or what it waits for.
pub fn hostname_state(claim: Option<&HostnameStatus>) -> BlockState {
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
        (0, HostnameState::Active) => state(Tone::Danger, "No node takes its traffic"),
        (0, _) => state(Tone::Busy, "Being opened"),
        _ if ready < all => state(
            Tone::Warning,
            format!("{ready} of {all} nodes take its traffic"),
        ),
        _ => state(Tone::Active, "Published"),
    }
}

/// Why a volume does not open.
pub const VOLUME_NOT_OPENED: &str = "A volume has no screen of its own. Select it to see more.";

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
        Thing::Volume(_) => VOLUME,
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
