//! What the Queue screens say: how many requests wait in the installation,
//! the ephemeral requests of a project, one of them and what holds it back,
//! and the policies that bound them.

use canaveral_sdk::types::{
    EphemeralCapacity, EphemeralImageSource, EphemeralKind, EphemeralLease, EphemeralLeaseEndedAs,
    EphemeralLeasePauseProblem, EphemeralNetworkAccessItem, EphemeralPlacement,
    EphemeralPlacementReason, EphemeralPolicy, EphemeralRequest, EphemeralRequestRefusal,
    EphemeralSpecWorkloadKind, EphemeralState,
};

use super::{nodes, permanent};
use crate::model::format;

pub const INSTALLATION_SECTION: &str = "Installation queue";
pub const QUEUE_LOADING: &str = "Loading the installation's queue…";

pub const LIST: &str = "Ephemeral requests";
pub const LOADING: &str = "Loading ephemeral requests…";
pub const EMPTY: &str = "This project has no ephemeral request.";
pub const OPEN: &str = "Open";

pub const POLICY_SECTION: &str = "Policy";
pub const PROJECT_POLICY: &str = "Project policy";
pub const ORGANISATION_POLICY: &str = "Organisation policy";
pub const CEILING: &str = "Organisation ceiling, set by the operator";
pub const POLICY_LOADING: &str = "Loading the policy…";
pub const POLICY_READ_ONLY: &str =
    "The policies are shown as they are. The Console does not change them yet.";

pub const DETAILS_SECTION: &str = "Details";
pub const REQUEST_LOADING: &str = "Loading the request…";
pub const PLACEMENT_SECTION: &str = "Placement";
pub const PLACEMENT_LOADING: &str = "Loading what holds it back…";
pub const LEASE_SECTION: &str = "Lease";
pub const NO_LEASE: &str = "The request has no lease.";

pub const CANCEL: &str = "Cancel request";
pub const CANCEL_TITLE: &str = "Cancel the request";
pub const CANCEL_INTRO: &str =
    "The request stops waiting. It cannot be resumed; submit a new one instead.";
pub const RENEW: &str = "Renew lease";
pub const RENEW_TITLE: &str = "Renew the lease";
pub const RENEW_INTRO: &str =
    "The lease then lasts the time given from now, up to its longest deadline.";
pub const RENEW_SUBMIT: &str = "Renew";
pub const LIFETIME: &str = "Lifetime from now, in seconds";
pub const RELEASE: &str = "Release lease";
pub const RELEASE_TITLE: &str = "Release the lease";
pub const RELEASE_INTRO: &str =
    "The machine is stopped and its resources go back to the installation.";
pub const RELEASE_SUBMIT: &str = "Release";
pub const BACK: &str = "Keep it";

pub const KIND: &str = "Kind";
pub const WORKLOAD: &str = "Workload";
pub const IMAGE: &str = "Image";
pub const ARCHITECTURE: &str = "Architecture";
pub const RESOURCES: &str = "Resources";
pub const DURATION: &str = "Duration";
pub const PRIORITY: &str = "Priority";
pub const PREEMPTIBLE: &str = "Preemptible";
pub const NETWORK: &str = "Network access";
pub const QUEUE_DEADLINE: &str = "Waits until";
pub const REFUSAL: &str = "Refused because";
pub const GENERATION: &str = "Generation";
pub const ID: &str = "ID";
pub const ADMITTED: &str = "Admitted";
pub const DEADLINE: &str = "Deadline";
pub const MAX_DEADLINE: &str = "Longest deadline";
pub const NOTICE: &str = "Preemption notice until";
pub const KEPT: &str = "Files kept until";
pub const PAUSE_PROBLEM: &str = "Problem";
pub const FENCED: &str = "Fenced";
pub const ENDED: &str = "Ended";

pub const WAITING: &str = "Waiting requests";
pub const HELD: &str = "Running requests";
pub const MAX_SIZE: &str = "Largest request";
pub const MAX_LIFETIME: &str = "Longest lease";
pub const MAX_QUEUE: &str = "Longest wait";
pub const IMAGE_SOURCES: &str = "Image sources";

/// How many requests wait in the installation.
pub fn waiting(count: u64) -> String {
    match count {
        0 => "No request waits in the installation.".into(),
        1 => "1 request waits in the installation.".into(),
        count => format!("{count} requests wait in the installation."),
    }
}

pub fn state(state: &EphemeralState) -> String {
    use EphemeralState::*;
    let text = match state {
        Waiting => "Waiting",
        Admitted => "Admitted",
        Ready => "Ready",
        Released => "Released",
        Expired => "Expired",
        PreemptionNotice => "Under preemption notice",
        Preempted => "Preempted",
        Pausing => "Pausing",
        Paused => "Paused",
        Resuming => "Waiting to resume",
        Destroyed => "Destroyed",
        Cancelled => "Cancelled",
        DeadlinePassed => "Waited too long",
        Refused => "Refused",
        Unknown(other) => return format!("Other state ({other})"),
    };
    text.into()
}

pub fn kind(kind: &EphemeralKind) -> String {
    match kind {
        EphemeralKind::LinuxSandbox => "Linux sandbox".into(),
        EphemeralKind::Desktop => "Desktop".into(),
        EphemeralKind::MobileDevice => "Mobile device".into(),
        EphemeralKind::BrowserSession => "Browser session".into(),
        EphemeralKind::Unknown(other) => format!("Other kind ({other})"),
    }
}

fn workload(kind: &EphemeralSpecWorkloadKind) -> String {
    match kind {
        EphemeralSpecWorkloadKind::General => "General".into(),
        EphemeralSpecWorkloadKind::MacosGuest => "macOS guest".into(),
        EphemeralSpecWorkloadKind::IosSimulator => "iOS simulator".into(),
        EphemeralSpecWorkloadKind::Unknown(other) => format!("Other ({other})"),
    }
}

fn source(source: &EphemeralImageSource) -> String {
    match source {
        EphemeralImageSource::Installation => "the installation".into(),
        EphemeralImageSource::Registry => "a registry".into(),
        EphemeralImageSource::Unknown(other) => format!("another source ({other})"),
    }
}

fn access(access: &[EphemeralNetworkAccessItem]) -> String {
    if access.is_empty() {
        return "None".into();
    }
    access
        .iter()
        .map(|item| match item {
            EphemeralNetworkAccessItem::Internet => "the internet".into(),
            EphemeralNetworkAccessItem::ProjectServices => "the project's services".into(),
            EphemeralNetworkAccessItem::Tunnel => "a tunnel".into(),
            EphemeralNetworkAccessItem::Unknown(other) => format!("other ({other})"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn refusal(refusal: &EphemeralRequestRefusal) -> String {
    match refusal {
        EphemeralRequestRefusal::EphemeralQuota => "the project's quota is used up".into(),
        EphemeralRequestRefusal::EphemeralPolicyDenied => "the policy does not allow it".into(),
        EphemeralRequestRefusal::EphemeralUnsatisfiable => {
            "no machine of the installation could ever take it".into()
        }
        EphemeralRequestRefusal::Unknown(other) => {
            format!("a reason this Console does not know ({other})")
        }
    }
}

fn yes_no(value: bool) -> String {
    if value { super::YES } else { super::NO }.into()
}

/// The main words of a request's row: its kind and image.
pub fn row_main(request: &EphemeralRequest) -> String {
    format!("{} {}", kind(&request.spec.kind), request.spec.image)
}

pub fn row_detail(request: &EphemeralRequest) -> String {
    let mut text = format!(
        "{}, {}",
        state(&request.state),
        nodes::amounts(&request.spec.resources)
    );
    if let Some(lease) = &request.lease {
        text.push_str(&format!(", lease until {}", format::moment(lease.deadline)));
    }
    text
}

pub fn row_name(request: &EphemeralRequest) -> String {
    format!("{}, {}", row_main(request), row_detail(request))
}

pub fn open(request: &EphemeralRequest) -> String {
    format!("Open request {}", row_main(request))
}

/// Every part of a request, under a plain label.
pub fn details(request: &EphemeralRequest) -> Vec<(&'static str, String)> {
    let spec = &request.spec;
    let mut details = vec![
        (permanent::STATE, state(&request.state)),
        (KIND, kind(&spec.kind)),
        (WORKLOAD, workload(&spec.workload_kind)),
        (
            IMAGE,
            format!("{}, from {}", spec.image, source(&spec.image_source)),
        ),
        (ARCHITECTURE, spec.architecture.clone()),
        (RESOURCES, nodes::amounts(&spec.resources)),
        (DURATION, format::duration(spec.duration_seconds)),
        (PRIORITY, spec.priority.to_string()),
        (PREEMPTIBLE, yes_no(spec.preemptible)),
        (NETWORK, access(&spec.access)),
        (QUEUE_DEADLINE, format::moment(spec.queue_deadline)),
        (super::CREATED, format::moment(request.created_at)),
    ];
    if let Some(reason) = &request.refusal {
        details.push((REFUSAL, refusal(reason)));
    }
    details.push((GENERATION, request.generation.to_string()));
    details.push((ID, request.id.to_string()));
    details
}

fn ended(ended: &EphemeralLeaseEndedAs) -> String {
    match ended {
        EphemeralLeaseEndedAs::Released => "Released".into(),
        EphemeralLeaseEndedAs::Expired => "Expired".into(),
        EphemeralLeaseEndedAs::Preempted => "Preempted".into(),
        EphemeralLeaseEndedAs::Failed => "Failed".into(),
        EphemeralLeaseEndedAs::Unknown(other) => format!("Other ({other})"),
    }
}

/// A lease, under plain labels.
pub fn lease(lease: &EphemeralLease) -> Vec<(&'static str, String)> {
    let mut details = vec![
        (ADMITTED, format::moment(lease.admitted_at)),
        (DEADLINE, format::moment(lease.deadline)),
        (MAX_DEADLINE, format::moment(lease.max_deadline)),
    ];
    if let Some(notice) = lease.notice_deadline {
        details.push((NOTICE, format::moment(notice)));
    }
    if let Some(until) = lease.kept_until {
        details.push((KEPT, format::moment(until)));
    }
    if let Some(problem) = &lease.pause_problem {
        let text = match problem {
            EphemeralLeasePauseProblem::FilesMissing => {
                "Its machine does not find its files now. Check the disks of that machine.".into()
            }
            EphemeralLeasePauseProblem::StartFailed => {
                "It did not start in time, and is paused again. Its files are kept.".into()
            }
            EphemeralLeasePauseProblem::Unknown(other) => format!("Other ({other})"),
        };
        details.push((PAUSE_PROBLEM, text));
    }
    details.push((FENCED, yes_no(lease.fenced)));
    if let Some(how) = &lease.ended_as {
        details.push((ENDED, ended(how)));
    }
    details.push((ID, lease.id.to_string()));
    details
}

/// What happens to the files of a paused request.
pub fn wipe(state: &EphemeralState, lease: &EphemeralLease) -> Option<String> {
    // The date stays on the lease when a paused request has ended.
    if !matches!(state, EphemeralState::Paused | EphemeralState::Resuming) {
        return None;
    }
    let until = format::moment(lease.kept_until?);
    Some(format!(
        "Its programs are stopped. Its files are wiped on {until}, unless it is resumed before."
    ))
}

/// What holds a request back, as `explainEphemeral` says.
pub fn placement(placement: &EphemeralPlacement) -> Vec<String> {
    let text = match &placement.reason {
        None if placement.fits => "It fits: nothing holds this request back.".into(),
        None => "It does not fit now, and the installation gives no reason.".into(),
        Some(EphemeralPlacementReason::EphemeralTransition) => {
            "It is between two states; read it again in a moment.".into()
        }
        Some(EphemeralPlacementReason::EphemeralQuota) => {
            "It waits because the project's or the organisation's quota is used up.".into()
        }
        Some(EphemeralPlacementReason::Unavailable) => {
            "It waits because no machine can take it now.".into()
        }
        Some(EphemeralPlacementReason::Unknown(other)) => {
            format!("It waits for a reason this Console does not know ({other}).")
        }
    };
    vec![text]
}

fn capacity(capacity: &EphemeralCapacity) -> String {
    let amounts = nodes::amounts(&capacity.resources);
    if amounts == nodes::NO_LIMIT {
        return format!("{} at most", capacity.count);
    }
    format!("{} at most, {amounts} in all", capacity.count)
}

/// A policy, under plain labels.
pub fn policy(policy: &EphemeralPolicy) -> Vec<(&'static str, String)> {
    vec![
        (WAITING, capacity(&policy.waiting)),
        (HELD, capacity(&policy.held)),
        (MAX_SIZE, nodes::amounts(&policy.max_size)),
        (MAX_LIFETIME, format::duration(policy.max_lifetime_seconds)),
        (MAX_QUEUE, format::duration(policy.max_queue_seconds)),
        (
            IMAGE_SOURCES,
            policy
                .image_sources
                .iter()
                .map(source)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        (NETWORK, access(&policy.network_access)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_and_its_states_read_well() {
        assert_eq!(waiting(0), "No request waits in the installation.");
        assert_eq!(waiting(1), "1 request waits in the installation.");
        assert_eq!(waiting(7), "7 requests wait in the installation.");
        assert_eq!(state(&EphemeralState::DeadlinePassed), "Waited too long");
        assert_eq!(
            state(&EphemeralState::Unknown("parked".into())),
            "Other state (parked)"
        );
        assert_eq!(
            placement(&EphemeralPlacement {
                fits: true,
                reason: None
            }),
            ["It fits: nothing holds this request back."]
        );
        let held = EphemeralPlacement {
            fits: false,
            reason: Some(EphemeralPlacementReason::EphemeralQuota),
        };
        assert!(placement(&held)[0].contains("quota"));
    }

    #[test]
    fn a_paused_lease_that_did_not_start_says_why() {
        let mut paused = serde_json::json!({
            "id": "2f000000-0000-4000-8000-000000000001", "admittedAt": 100,
            "deadline": 200, "maxDeadline": 300, "noticeDeadline": null,
            "fenced": false, "endedAs": null, "keptUntil": 900,
        });
        let problem = |value: &serde_json::Value| {
            let read: EphemeralLease = serde_json::from_value(value.clone()).unwrap();
            let details = lease(&read);
            let found = details.iter().find(|(name, _)| *name == PAUSE_PROBLEM);
            found.map(|(_, text)| text.clone())
        };
        assert_eq!(problem(&paused), None);
        paused["pauseProblem"] = "files_missing".into();
        assert!(problem(&paused)
            .unwrap()
            .contains("does not find its files"));
        paused["pauseProblem"] = "start_failed".into();
        assert!(problem(&paused).unwrap().contains("did not start in time"));
    }

    #[test]
    fn a_paused_request_says_when_its_files_are_wiped() {
        let lease: EphemeralLease = serde_json::from_value(serde_json::json!({
            "id": "2f000000-0000-4000-8000-000000000001", "admittedAt": 100,
            "deadline": 200, "maxDeadline": 300, "noticeDeadline": null,
            "fenced": false, "endedAs": null, "keptUntil": 900,
        }))
        .unwrap();
        let text = wipe(&EphemeralState::Paused, &lease).unwrap();
        assert!(text.contains(&format::moment(900)), "{text}");
        assert!(wipe(&EphemeralState::Resuming, &lease).is_some());
        assert_eq!(wipe(&EphemeralState::Released, &lease), None);
    }
}
