//! What the Nodes screen says about the control set and join tokens, and what
//! the Placement screen says.

use canaveral_sdk::{
    ErrorCode,
    types::{
        ControlLogPosition, ControlSetConfirmation, ControlSetReport,
        ControlSetReportAwaitingConfirmationItem, ControlSetReportPendingKind,
        ControlSetReportProgressItem, ControlSetReportProgressItemPromotionBlocker, Id, JoinToken,
        JoinTokenState, PlacementDecision, PlacementExplanation, ResourceAmounts,
    },
};

use super::{
    super::{errors, format},
    nodes::{self, Names},
};

// The control set.
pub const CONTROL_SECTION: &str = "Control set";
pub const CONTROL_INTRO: &str = "The control machines that vote, as the installation last committed them, and the members that have not confirmed it yet.";
pub const LOADING_CONTROL: &str = "Loading the control set…";
pub const PENDING_SECTION: &str = "Waiting change";
pub const NO_PENDING: &str = "No membership change is waiting.";
pub const AWAITING: &str = "Members awaiting confirmation";
pub const NONE_AWAITING: &str = "Every member has confirmed the committed control set.";
pub const PROGRESS: &str = "Replication progress";

/// A position in the control log, such as "Entry 412, term 3".
pub fn position(position: &ControlLogPosition) -> String {
    format!("Entry {}, term {}", position.index, position.term)
}

fn confirmation(confirmation: &ControlSetConfirmation) -> String {
    format!("Entry {}, term {}", confirmation.index, confirmation.term)
}

fn named(ids: &[Id], names: &Names) -> String {
    if ids.is_empty() {
        return nodes::NONE.into();
    }
    ids.iter()
        .map(|id| names.of(*id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The voters of a confirmation: one set, or both sets of a joint
/// configuration.
fn voters(sets: &[Vec<Id>], names: &Names) -> String {
    match sets {
        [one] => named(one, names),
        sets => sets
            .iter()
            .enumerate()
            .map(|(index, set)| format!("set {}: {}", index + 1, named(set, names)))
            .collect::<Vec<_>>()
            .join("; "),
    }
}

/// The committed control set, with plain labels.
pub fn committed(report: &ControlSetReport, names: &Names) -> Vec<(&'static str, String)> {
    let current = &report.current;
    vec![
        ("Voters", voters(&current.voter_sets, names)),
        ("Leader", names.of(current.leader)),
        ("Committed at", confirmation(current)),
        ("Epoch", current.epoch.to_string()),
    ]
}

fn kind(kind: &ControlSetReportPendingKind) -> &str {
    match kind {
        ControlSetReportPendingKind::AddLearner => "Add a learner",
        ControlSetReportPendingKind::RemoveLearner => "Remove a learner",
        ControlSetReportPendingKind::TransitionVoters => "Change the voters",
        ControlSetReportPendingKind::UpdateEndpoints => "Update endpoints",
        ControlSetReportPendingKind::RetireLeafPin => "Retire a key pin",
        other @ ControlSetReportPendingKind::Unknown(_) => other.as_str(),
    }
}

/// The waiting change, with plain labels, if there is one.
pub fn pending(report: &ControlSetReport, names: &Names) -> Option<Vec<(&'static str, String)>> {
    let pending = report.pending.as_ref()?;
    let mut fields = vec![
        ("Change", kind(&pending.kind).into()),
        ("Machines", named(&pending.nodes, names)),
        ("Prepared at", position(&pending.intent_position)),
        ("Prepared against", position(&pending.expected_revision)),
        (
            "Joint configuration",
            pending
                .joint_revision
                .as_ref()
                .map_or_else(|| "Not reached".into(), position),
        ),
        (
            "Checkpoint to archive",
            pending
                .checkpoint_required
                .as_ref()
                .map_or_else(|| nodes::NONE.into(), position),
        ),
        ("Operation ID", pending.operation_id.to_string()),
    ];
    if let Some(failure) = &pending.archive_failure {
        fields.push((
            "Archive failed",
            format!("{} at {}", failure.reason, position(&failure.position)),
        ));
    }
    Some(fields)
}

/// A member awaiting confirmation: its node, and what it last confirmed.
pub fn awaiting(
    item: &ControlSetReportAwaitingConfirmationItem,
    names: &Names,
) -> (String, String) {
    (
        names.of(item.node_id),
        item.last_confirmed.as_ref().map_or_else(
            || "Has not confirmed a control set".into(),
            |last| format!("Last confirmed {}", confirmation(last).to_lowercase()),
        ),
    )
}

fn blocker(blocker: &ControlSetReportProgressItemPromotionBlocker) -> &str {
    match blocker {
        ControlSetReportProgressItemPromotionBlocker::ConfigurationChanging => {
            "the configuration is changing"
        }
        ControlSetReportProgressItemPromotionBlocker::UnknownProgress => "its progress is unknown",
        ControlSetReportProgressItemPromotionBlocker::EnrolmentNotApplied => {
            "it has not applied its enrolment"
        }
        ControlSetReportProgressItemPromotionBlocker::BehindLeader => "it is behind the leader",
        other => other.as_str(),
    }
}

/// How far a member has replicated the control log. The `leader` matches and
/// hears itself, which the report leaves out.
pub fn progress(
    item: &ControlSetReportProgressItem,
    leader: Id,
    names: &Names,
) -> (String, String) {
    if item.node_id == leader {
        let mut detail = String::from("Leads the control set");
        if let Some(applied) = &item.applied {
            detail.push_str(&format!(", applied {}", position(applied).to_lowercase()));
        }
        return (names.of(leader), detail);
    }
    let mut parts = vec![
        match &item.applied {
            Some(applied) => format!("Applied {}", position(applied).to_lowercase()),
            None => "Applied nothing known".into(),
        },
        match &item.matched {
            Some(matched) => format!("matched {}", position(matched).to_lowercase()),
            None => "matched nothing known".into(),
        },
        match item.last_contact_age_millis {
            Some(age) => format!("last heard {} ago", format::duration(age / 1000)),
            None => "not heard from".into(),
        },
    ];
    if let Some(reason) = &item.promotion_blocker {
        parts.push(format!("cannot be promoted: {}", blocker(reason)));
    }
    (names.of(item.node_id), parts.join(", "))
}

pub const PREPARE: &str = "Prepare a change";
pub const PREPARE_TITLE: &str = "Prepare a control membership change";
pub const PREPARE_INTRO: &str = "This records the change as the one waiting, against the committed control set shown. Nothing changes until it is applied.";
pub const CHANGE_JSON: &str = "Change, as JSON";
pub const PREPARE_SUBMIT: &str = "Prepare";
pub const APPLY: &str = "Apply";
pub const APPLY_TITLE: &str = "Apply the waiting change";
pub const APPLY_INTRO: &str = "This changes the control membership as prepared. A change of voters passes through a joint configuration of the old and new voters; applying again finishes it.";
pub const ARCHIVE: &str = "Archive checkpoint";
pub const ARCHIVE_TITLE: &str = "Archive the control checkpoint";
pub const ARCHIVE_INTRO: &str = "This archives the signed checkpoint at the position shown, which the waiting change needs before it can be applied.";
pub const ARCHIVE_SUBMIT: &str = "Archive";
pub const WITHDRAW: &str = "Withdraw";
pub const WITHDRAW_TITLE: &str = "Withdraw the waiting change";
pub const WITHDRAW_INTRO: &str = "This drops the waiting change before it reaches a joint configuration. The control membership stays as it is.";

// Join tokens.
pub const JOIN_SECTION: &str = "Join tokens";
pub const LOADING_TOKENS: &str = "Loading join tokens…";
pub const TOKENS_EMPTY: &str = "No join token has been made yet.";
pub const TOKENS: &str = "Join tokens";
pub const NEW_TOKEN: &str = "New join token";
pub const NEW_TOKEN_TITLE: &str = "Make a join token";
pub const NEW_TOKEN_INTRO: &str = "A machine joins once with the join string this makes. The Console shows the string once, and the installation keeps only a digest of the token.";
pub const TOKEN_NAME: &str = "Name (optional)";
pub const TOKEN_ROLES: &str = "Roles (optional): control and host roles, separated by commas";
pub const TOKEN_LIFETIME: &str = "Lifetime in seconds (optional)";
pub const CREATE_TOKEN: &str = "Make token";
pub const JOIN_STRING_TITLE: &str = "Join string";
pub const REVOKE: &str = "Revoke";
pub const REVOKE_TITLE: &str = "Revoke the join token";
pub const REVOKE_INTRO: &str = "No machine can join with this token's join string any more.";
pub const REVOKE_KEPT: &str = "Machines that have already joined stay.";
pub const UNNAMED: &str = "Unnamed token";

/// Where a join string sends a machine.
pub fn join_addresses(endpoints: &[String]) -> String {
    if endpoints.is_empty() {
        "No control machine advertises an enrolment address, so no machine can join yet.".into()
    } else {
        format!("A join string sends a machine to {}.", endpoints.join(", "))
    }
}

pub fn token_state(state: &JoinTokenState) -> &str {
    match state {
        JoinTokenState::Available => "Available",
        JoinTokenState::Used => "Used",
        JoinTokenState::Expired => "Expired",
        JoinTokenState::Revoked => "Revoked",
        other @ JoinTokenState::Unknown(_) => other.as_str(),
    }
}

/// The name of a token, or that it has none.
pub fn token_name(token: &JoinToken) -> String {
    token.name.clone().unwrap_or_else(|| UNNAMED.into())
}

/// What a row of the tokens says below the token's name.
pub fn token_detail(token: &JoinToken, names: &Names) -> String {
    let roles = token
        .roles
        .as_ref()
        .map_or_else(|| "the default roles".into(), nodes::roles);
    // When it would have expired matters no more once a machine has used it.
    let end = match token.used_by {
        Some(node) => format!("used by {}", names.of(node)),
        None => format!("expires {}", format::date(token.expires_at)),
    };
    let state = match token.state {
        JoinTokenState::Used if token.used_by.is_some() => return format!("{roles} · {end}"),
        ref state => token_state(state),
    };
    format!("{state} · {roles} · {end}")
}

/// What a screen reader reads for a row of the tokens.
pub fn token_row_name(token: &JoinToken, names: &Names) -> String {
    format!("{}, {}", token_name(token), token_detail(token, names))
}

/// The tokens in the order of the list: those a node can still join with
/// first.
pub fn tokens_in_order(tokens: &[JoinToken]) -> Vec<&JoinToken> {
    let mut tokens: Vec<_> = tokens.iter().collect();
    tokens.sort_by_key(|token| token.state != JoinTokenState::Available);
    tokens
}

/// The name of the button that revokes a token, for a screen reader.
pub fn revoke(token: &JoinToken) -> String {
    format!("Revoke join token {}", token_name(token))
}

// Placement.
/// The button below the map that shows and hides everything but the map.
pub const SETTINGS: &str = "Cluster settings";
pub const HIDE_SETTINGS: &str = "Hide cluster settings";
pub const EXPLAIN_PLACEMENT: &str = "Explain placement";
pub const ARCHITECTURE: &str = "Processor";
pub const ROLE: &str = "What it is";
pub const BUCKET: &str = "How long it runs";
pub const CPU: &str = "CPUs, such as 2 or 0.5";
pub const MEMORY: &str = "Memory, such as 8 GB";
pub const DISK: &str = "Disk, such as 100 GB";
pub const GPU_MEMORY: &str = "GPU memory, such as 8 GB";
pub const ORGANISATION: &str = "Organisation";
pub const ANY_ORGANISATION: &str = "None in particular";
pub const FAILOVER: &str = "As if another machine had just failed";
pub const REQUIRED_NODE: &str = "Machine";
pub const ANY_NODE: &str = "Any machine";
pub const EXPLAIN: &str = "Explain";
pub const LOADING_PLACEMENT: &str = "Asking the installation…";
pub const DECISIONS: &str = "Each machine's decision";
pub const NO_NODES: &str = "The installation has no machine to consider.";

/// What the Placement screen says first.
pub fn placement_intro() -> Vec<String> {
    vec![
        "Ask where the installation would place a request, and why each machine would or would not take it.".into(),
        "This only explains. It reserves nothing, and a later request may be placed elsewhere.".into(),
    ]
}

/// Amounts in the units of the map, such as "2 CPUs, 4 GB memory". What is
/// not asked for is left out.
fn room(amounts: &ResourceAmounts) -> String {
    let cpu = (amounts.cpu_millicores > 0).then(|| format::cpu(amounts.cpu_millicores));
    let sizes = [
        (amounts.memory_bytes, "memory"),
        (amounts.disk_bytes, "disk"),
        (amounts.gpu_memory_bytes, "GPU memory"),
    ];
    let sizes = sizes
        .into_iter()
        .filter(|(size, _)| *size > 0)
        .map(|(size, name)| format!("{} {name}", format::bytes(size)));
    let parts: Vec<_> = cpu.into_iter().chain(sizes).collect();
    if parts.is_empty() {
        nodes::NONE.to_lowercase()
    } else {
        parts.join(", ")
    }
}

/// One node's decision, or the decision for the request as a whole.
pub fn decision(decision: &PlacementDecision) -> String {
    match decision {
        PlacementDecision::Place(place) => {
            let mut text = format!("Would take it: {}", room(&place.resources));
            let borrowed = &place.borrowed;
            if borrowed.cpu_millicores
                + borrowed.memory_bytes
                + borrowed.disk_bytes
                + borrowed.gpu_memory_bytes
                > 0
            {
                text.push_str(&format!(
                    ", borrowing {} from the room kept for failover",
                    room(borrowed)
                ));
            }
            text + "."
        }
        PlacementDecision::Blocked(blocked) => {
            let reason = errors::code(&ErrorCode::from(blocked.reason.as_str()));
            let mut text = format!("Would not take it. {}", reason.what);
            if let Some(preemption) = &blocked.preemption {
                text.push_str(&format!(
                    " Stopping short-lived machines would free {}.",
                    room(preemption)
                ));
            }
            text
        }
    }
}

/// The node the installation would choose, if any.
pub fn selected(explanation: &PlacementExplanation, names: &Names) -> String {
    match &explanation.decision {
        PlacementDecision::Place(place) => format!(
            "The installation would place it on {}.",
            names.of(place.node.node_id)
        ),
        PlacementDecision::Blocked(blocked) => format!(
            "No machine would take it. {}",
            errors::code(&ErrorCode::from(blocked.reason.as_str())).what
        ),
    }
}
