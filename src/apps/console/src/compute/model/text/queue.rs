//! What the Queue screens say: how many requests wait in the installation,
//! the ephemeral requests of a project, one of them and what holds it back,
//! and the policies that bound them.

use canaveral_sdk::types::{
    EphemeralCapacity, EphemeralImageSource, EphemeralKind, EphemeralLease, EphemeralLeaseEndedAs,
    EphemeralLeasePauseProblem, EphemeralNetworkAccessItem, EphemeralPlacement,
    EphemeralPlacementReason, EphemeralPolicy, EphemeralRequest, EphemeralRequestRefusal,
    EphemeralSpecWorkloadKind, EphemeralState, ResourceAmounts,
};

use super::{nodes, permanent};
use crate::model::{format, look::Tone};

pub const QUEUE_LOADING: &str = "Loading how many requests wait…";

pub const LIST: &str = "Requests";
pub const LOADING: &str = "Loading requests…";
pub const EMPTY: &str = "This project has no requests.";
pub const EMPTY_THEN: &str =
    "A request borrows a machine for a while, such as a Linux sandbox or a desktop.";
/// In place of the requests where all of them are over.
pub const NOTHING_NOW: &str = "Nothing waits or runs now.";
/// Said of a request whose time is over while its machine still stops.
const STOPPING: &str = "being cleaned up";
/// The requests that are over.
pub const EARLIER: &str = "Earlier";

pub const POLICY_SECTION: &str = "Limits";
pub const PROJECT_POLICY: &str = "This project";
pub const ORGANISATION_POLICY: &str = "The whole organisation";
/// What the organisation may allow itself at most.
pub const CEILING: &str = "Set by the operator";
pub const POLICY_LOADING: &str = "Loading the limits…";
pub const POLICY_READ_ONLY: &str = "Services and virtual machines count in what runs at once too. The limits cannot be changed from here yet.";
/// How many requests wait, of how many that may.
pub const WAITING_NOW: &str = "Waiting now";

pub const SETTINGS_SECTION: &str = "Settings";
pub const REQUEST_LOADING: &str = "Loading the borrowed environment…";
pub const REQUEST_MISSING: &str = "There is no borrowed environment to show.";
pub const PLACEMENT_LOADING: &str = "Loading what holds it back…";

pub const SCREEN_SECTION: &str = "Screen";
pub const SCREEN_INTRO: &str = "Only the person who borrowed this simulator can open its screen. An app in it can reach the files of the Mac it runs on, so use only apps that you trust.";
#[cfg(target_arch = "wasm32")]
pub const SCREEN_DESKTOP: &str =
    "The browser can't show this screen. Open it in the Console app for Mac or Linux.";
pub const OPEN_SCREEN: &str = "Open screen";
pub const CLOSE_SCREEN: &str = "Close screen";
pub const SCREEN_CONNECTING: &str = "Opening the screen…";
pub const SCREEN_OPEN: &str = "The screen is open.";
/// How to use it, and how to get back out.
pub const SCREEN_KEYS: &str = if cfg!(target_os = "macos") {
    "Click to tap, and drag to swipe. After a click, what you type goes to the simulator. Control, Option and G together leave it again."
} else {
    "Click to tap, and drag to swipe. After a click, what you type goes to the simulator. Ctrl, Alt and G together leave it again."
};

pub const CANCEL: &str = "Stop waiting";
pub const CANCEL_TITLE: &str = "Stop waiting for this environment";
pub const CANCEL_INTRO: &str =
    "The request stops waiting. It cannot be resumed; submit a new one instead.";
pub const RENEW: &str = "Renew";
pub const RENEW_TITLE: &str = "Renew this environment";
pub const RENEW_INTRO: &str =
    "The time counts from now. It has to end later than it does now, and within its time limit.";
pub const RENEW_SUBMIT: &str = "Renew";
pub const LIFETIME: &str = "Lifetime from now, in seconds";
pub const RELEASE: &str = "Give back";
pub const RELEASE_TITLE: &str = "Give back this environment";
pub const RELEASE_INTRO: &str =
    "The machine is stopped and its resources go back to the installation.";
pub const RELEASE_SUBMIT: &str = "Give back";
pub const BACK: &str = "Keep it";

pub const KIND: &str = "Kind";
pub const WORKLOAD: &str = "Workload";
pub const IMAGE: &str = "Image";
pub const ARCHITECTURE: &str = "Architecture";
pub const RESOURCES: &str = "Size";
pub const DURATION: &str = "Borrowed for";
pub const PRIORITY: &str = "Priority";
pub const PREEMPTIBLE: &str = "Can be interrupted";
pub const NETWORK: &str = "Network";
pub const QUEUE_DEADLINE: &str = "Waits until";
pub const REFUSAL: &str = "Refused because";
pub const GENERATION: &str = "Generation";
pub const ID: &str = "ID";
pub const ADMITTED: &str = "Admitted";
pub const DEADLINE: &str = "Deadline";
pub const MAX_DEADLINE: &str = "Longest deadline";
pub const NOTICE: &str = "May be taken back from";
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

/// How many requests wait in all projects together.
pub fn waiting(count: u64) -> String {
    match count {
        0 => "No request waits in the whole cluster.".into(),
        1 => "1 request waits in the whole cluster.".into(),
        count => format!("{count} requests wait in the whole cluster."),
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

/// Whether the request holds a simulator whose screen its borrower can open.
pub fn simulator(request: &EphemeralRequest) -> bool {
    request.spec.workload_kind == EphemeralSpecWorkloadKind::IosSimulator
        && request.state == EphemeralState::Ready
}

/// What a screen reader reads for the screen of `iPhone-17e@iOS-27-3`.
pub fn screen_name(request: &EphemeralRequest) -> String {
    let device = request.spec.image.split('@').next().unwrap_or_default();
    format!("Screen of {}", device.replace('-', " "))
}

/// A button of a device by its name in the API, if the Console knows it.
pub fn button(name: &str) -> Option<&'static str> {
    Some(match name {
        "home" => "Home",
        "lock" => "Lock",
        "siri" => "Siri",
        "volume_up" => "Volume up",
        "volume_down" => "Volume down",
        _ => return None,
    })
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

/// Whether nothing happens with the request any more, and it takes no room.
pub fn is_over(request: &EphemeralRequest) -> bool {
    use EphemeralState::*;
    matches!(
        request.state,
        Destroyed | Cancelled | DeadlinePassed | Refused
    )
}

/// Whether its time is over but its machine still has to stop. It takes its
/// room until then, which can be long where the machine does not answer.
fn stops(request: &EphemeralRequest) -> bool {
    use EphemeralState::*;
    matches!(request.state, Released | Expired | Preempted)
}

fn silent(since: u64) -> String {
    format!(
        "Control last heard from its machine {} and the environment may be gone.",
        format::moment(since)
    )
}

/// How a request does.
pub fn standing(request: &EphemeralRequest) -> (Tone, String) {
    use EphemeralState::*;
    let how = request.lease.as_ref().and_then(|it| it.ended_as.as_ref());
    if let Some(lease) = &request.lease {
        if let Some(since) = lease.silent_since {
            return (Tone::Warning, silent(since));
        }
        if request.state == Destroyed && lease.fenced {
            return (
                Tone::Warning,
                "Its machine is gone, along with the environment and its files.".into(),
            );
        }
    }
    if let (Destroyed, Some(how)) = (&request.state, how) {
        // Why it ended says more than that nothing is left of it.
        let tone = match how {
            EphemeralLeaseEndedAs::Failed | EphemeralLeaseEndedAs::Preempted => Tone::Warning,
            _ => Tone::Idle,
        };
        return (tone, ended(how));
    }
    let tone = match &request.state {
        Ready => Tone::Active,
        Waiting | Admitted | Released | Expired | Pausing | Resuming => Tone::Busy,
        PreemptionNotice | Preempted | DeadlinePassed | Refused => Tone::Warning,
        _ => Tone::Idle,
    };
    let state = state(&request.state);
    let text = match &request.refusal {
        Some(reason) => format!("{state}, {}", refusal(reason)),
        None if stops(request) => format!("{state}, {STOPPING}"),
        None => state,
    };
    (tone, text)
}

/// How long it goes on waiting or running.
pub fn until(request: &EphemeralRequest) -> Option<String> {
    if is_over(request) || stops(request) {
        return None;
    }
    if request.state == EphemeralState::Waiting {
        let deadline = format::moment(request.spec.queue_deadline);
        return Some(format!("{QUEUE_DEADLINE} {deadline}"));
    }
    let lease = request.lease.as_ref()?;
    if let Some(kept) = lease.kept_until {
        return Some(format!("{KEPT} {}", format::moment(kept)));
    }
    let runs = lease.ended_as.is_none();
    runs.then(|| format!("Until {}", format::moment(lease.deadline)))
}

/// Amounts, each under what it is of. Disk and the memory of a graphics card
/// are left out where there is none of them.
pub fn sizes(amounts: &ResourceAmounts) -> Vec<(&'static str, String)> {
    let limited = |amount: u64, words: fn(u64) -> String| match amount {
        format::MAX_AMOUNT => nodes::NO_LIMIT.into(),
        amount => words(amount),
    };
    let mut sizes = vec![
        ("Processor", limited(amounts.cpu_millicores, format::cpu)),
        ("Memory", limited(amounts.memory_bytes, format::bytes)),
    ];
    for (name, amount) in [
        ("Disk", amounts.disk_bytes),
        ("Graphics memory", amounts.gpu_memory_bytes),
    ] {
        if amount > 0 {
            sizes.push((name, limited(amount, format::bytes)));
        }
    }
    sizes
}

/// The same in one line, for a screen reader.
pub fn said(sizes: &[(&'static str, String)]) -> String {
    let sizes = sizes.iter().map(|(name, size)| format!("{name} {size}"));
    sizes.collect::<Vec<_>>().join(", ")
}

/// A request by its kind and image.
pub fn name(request: &EphemeralRequest) -> String {
    format!("{} {}", kind(&request.spec.kind), request.spec.image)
}

/// The card of a request, as it is read out.
pub fn card_name(request: &EphemeralRequest) -> String {
    let mut parts = vec![
        format!("Open request {}", name(request)),
        standing(request).1,
    ];
    if !is_over(request) {
        parts.push(said(&sizes(&request.spec.resources)));
    }
    parts.extend(until(request));
    parts.join(", ")
}

/// The settings of a borrowed environment.
pub fn details(request: &EphemeralRequest) -> Vec<(&'static str, String)> {
    let spec = &request.spec;
    let size = permanent::size_summary(&spec.resources);
    let mut rows = Vec::new();
    rows.extend((!size.is_empty()).then_some((RESOURCES, size)));
    rows.push((DURATION, format::duration(spec.duration_seconds)));
    let mut network = access(&spec.access);
    if let Some(first) = network.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    rows.push((NETWORK, network));
    rows
}

/// Why it can't come back from its pause.
fn pause_problem(problem: &EphemeralLeasePauseProblem) -> String {
    match problem {
        EphemeralLeasePauseProblem::FilesMissing => {
            "Its machine does not find its files now. Check the disks of that machine.".into()
        }
        EphemeralLeasePauseProblem::StartFailed => {
            "It did not start in time, and is paused again. Its files are kept.".into()
        }
        EphemeralLeasePauseProblem::Unknown(other) => {
            format!("It has a problem that this Console does not know ({other}).")
        }
    }
}

/// What someone needs to know about the time left, after what keeps it from
/// coming back.
pub fn borrowed_time(request: &EphemeralRequest) -> Vec<String> {
    if let Some(reason) = &request.refusal {
        return vec![format!(
            "It could not start because {}.",
            request_refusal(reason)
        )];
    }
    let Some(lease) = request
        .lease
        .as_ref()
        .filter(|lease| lease.ended_as.is_none())
    else {
        return Vec::new();
    };
    let mut notes: Vec<_> = lease.pause_problem.iter().map(pause_problem).collect();
    if let Some(wipe) = wipe(&request.state, lease) {
        notes.push(wipe);
        return notes;
    }
    let deadline = lease.deadline;
    notes.push(format!(
        "Yours until {} UTC on {}.",
        format::clock(deadline),
        format::date(deadline)
    ));
    if let Some(notice) = lease.notice_deadline {
        notes.push(format!(
            "It may be taken back from {}.",
            format::moment(notice)
        ));
    }
    notes
}

fn request_refusal(reason: &EphemeralRequestRefusal) -> String {
    if *reason == EphemeralRequestRefusal::EphemeralQuota {
        "the project or its organisation is using all the capacity it may".into()
    } else {
        refusal(reason)
    }
}

pub fn request_technical(request: &EphemeralRequest) -> Vec<(&'static str, String)> {
    let spec = &request.spec;
    let mut details = vec![
        (permanent::STATE, state(&request.state)),
        (WORKLOAD, workload(&spec.workload_kind)),
        (ARCHITECTURE, spec.architecture.clone()),
        (
            IMAGE,
            format!("{}, from {}", spec.image, source(&spec.image_source)),
        ),
        (PRIORITY, spec.priority.to_string()),
        (PREEMPTIBLE, yes_no(spec.preemptible)),
        (QUEUE_DEADLINE, format::moment(spec.queue_deadline)),
        (super::CREATED, format::moment(request.created_at)),
    ];
    if let Some(reason) = &request.refusal {
        details.push((REFUSAL, request_refusal(reason)));
    }
    details.push((GENERATION, request.generation.to_string()));
    details.push((ID, request.id.to_string()));
    if let Some(lease) = &request.lease {
        details.push((FENCED, yes_no(lease.fenced)));
        details.push(("Borrowing ID", lease.id.to_string()));
        details.extend(self::lease(lease));
    }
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
fn lease(lease: &EphemeralLease) -> Vec<(&'static str, String)> {
    let mut details = vec![
        (ADMITTED, format::moment(lease.admitted_at)),
        (DEADLINE, format::moment(lease.deadline)),
        (MAX_DEADLINE, format::moment(lease.max_deadline)),
    ];
    if let Some(millis) = lease.startup_millis {
        details.push(("Start time", format!("{millis} ms")));
    }
    if let Some(notice) = lease.notice_deadline {
        details.push((NOTICE, format::moment(notice)));
    }
    if let Some(until) = lease.kept_until {
        details.push((KEPT, format::moment(until)));
    }
    if let Some(problem) = &lease.pause_problem {
        details.push((PAUSE_PROBLEM, pause_problem(problem)));
    }
    if let Some(how) = &lease.ended_as {
        details.push((ENDED, ended(how)));
    }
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
        "Its programs stopped when it paused. Start them again after it resumes. Its files are wiped on {until} if it stays paused."
    ))
}

/// What holds a request back, as `explainEphemeral` says.
pub fn placement(placement: &EphemeralPlacement) -> Vec<String> {
    let text = match &placement.reason {
        None if placement.fits => "It can run when a machine is ready.".into(),
        None => "It does not fit now, and the installation gives no reason.".into(),
        Some(EphemeralPlacementReason::EphemeralTransition) => {
            "It is between two states; read it again in a moment.".into()
        }
        Some(EphemeralPlacementReason::EphemeralQuota) => {
            "Waiting. The project or its organisation is using all the capacity it may.".into()
        }
        Some(EphemeralPlacementReason::Unavailable) => {
            "It waits because no machine can take it now.".into()
        }
        Some(EphemeralPlacementReason::PlatformMismatch) => {
            "It waits because no machine has KVM.".into()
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

fn most(count: u64) -> String {
    match count {
        format::MAX_AMOUNT => nodes::NO_LIMIT.into(),
        count => count.to_string(),
    }
}

/// How many may wait and what may run at once. How many wait is left out where
/// it is drawn.
pub fn at_once(policy: &EphemeralPolicy, waiting: bool) -> Vec<(&'static str, String)> {
    let waiting = waiting.then(|| ("Wait at once", most(policy.waiting.count)));
    let held = [("Run at once", most(policy.held.count))];
    let sizes = sizes(&policy.held.resources);
    waiting.into_iter().chain(held).chain(sizes).collect()
}

/// How many of the requests that may wait do so, in words and as a share.
/// `waiting` is none until that is known.
pub fn waiting_now(policy: &EphemeralPolicy, waiting: Option<usize>) -> (String, Option<f32>) {
    let limit = policy.waiting.count;
    match (waiting, limit) {
        (None, limit) => (format!("{} at most", most(limit)), None),
        (Some(waiting), format::MAX_AMOUNT) => (waiting.to_string(), None),
        (Some(waiting), limit) => {
            let share = (limit > 0).then(|| waiting as f32 / limit as f32);
            (format!("{waiting} of {limit}"), share)
        }
    }
}

/// Amounts in a sentence.
fn all_of(size: &ResourceAmounts) -> String {
    let mut most = vec![match size.cpu_millicores {
        format::MAX_AMOUNT => "any number of CPUs".into(),
        cpu => format::cpu(cpu),
    }];
    for (amount, of, always) in [
        (size.memory_bytes, "memory", true),
        (size.disk_bytes, "disk", false),
        (size.gpu_memory_bytes, "graphics memory", false),
    ] {
        match amount {
            0 if !always => {}
            format::MAX_AMOUNT => most.push(format!("any amount of {of}")),
            amount => most.push(format!("{} of {of}", format::bytes(amount))),
        }
    }
    most.join(", ")
}

/// What one request may be at most, and what those that wait may ask for
/// together: that can be used up before their number is.
pub fn each(policy: &EphemeralPolicy) -> String {
    let runs = format::duration(policy.max_lifetime_seconds);
    let waits = format::duration(policy.max_queue_seconds);
    let one = all_of(&policy.max_size);
    let mut each =
        format!("One request gets at most {one}. It waits up to {waits} and runs up to {runs}.");
    let together = &policy.waiting.resources;
    let bounds = [together.cpu_millicores, together.memory_bytes];
    if bounds.iter().any(|most| *most != format::MAX_AMOUNT) {
        each += &format!(
            " Together, those that wait ask for at most {}.",
            all_of(together)
        );
    }
    each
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

/// The name of the button that shows all of one card of limits.
pub fn technical(title: &str) -> String {
    format!("{}: {title}", super::TECHNICAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(state: &str) -> EphemeralRequest {
        let sizes = serde_json::json!({ "cpuMillicores": 1000, "memoryBytes": 2_147_483_648_u64,
                                        "diskBytes": 0, "gpuMemoryBytes": 0 });
        let id = "2e000000-0000-4000-8000-000000000001";
        let refusal = (state == "refused").then_some("ephemeral_quota");
        let ended = match state {
            "ready" | "pausing" | "paused" => Some(None),
            "released" => Some(Some("released")),
            "destroyed" => Some(Some("failed")),
            _ => None,
        };
        let kept = (state == "paused").then_some(900);
        let lease = ended.map(|ended| {
            serde_json::json!({ "id": id, "keptUntil": kept, "admittedAt": 100, "deadline": 3_600,
                                "maxDeadline": 7_200, "noticeDeadline": null, "fenced": false,
                                "endedAs": ended })
        });
        serde_json::from_value(serde_json::json!({
            "id": id, "version": 3, "generation": 2, "createdAt": 100, "state": state,
            "refusal": refusal, "lease": lease,
            "project": { "organisationId": id, "projectId": id },
            "spec": {
                "kind": "linux_sandbox", "workloadKind": "general", "image": "example/ci",
                "imageSource": "installation", "architecture": "x86_64", "resources": sizes,
                "durationSeconds": 3600, "priority": 1, "preemptible": false,
                "access": ["internet"], "queueDeadline": 1_800,
            },
        }))
        .unwrap()
    }

    #[test]
    fn a_card_says_how_a_request_does_and_until_when() {
        let is = "Open request Linux sandbox example/ci";
        let size = "Processor 1 CPU, Memory 2 GB";
        for (state, tone, over, expected) in [
            (
                "waiting",
                Tone::Busy,
                false,
                format!("{is}, Waiting, {size}, Waits until 1 January 1970, 00:30 UTC"),
            ),
            (
                "ready",
                Tone::Active,
                false,
                format!("{is}, Ready, {size}, Until 1 January 1970, 01:00 UTC"),
            ),
            (
                "pausing",
                Tone::Busy,
                false,
                format!("{is}, Pausing, {size}, Until 1 January 1970, 01:00 UTC"),
            ),
            // It does not run, so its deadline says nothing.
            (
                "paused",
                Tone::Idle,
                false,
                format!("{is}, Paused, {size}, Files kept until 1 January 1970, 00:15 UTC"),
            ),
            (
                "refused",
                Tone::Warning,
                true,
                format!("{is}, Refused, the project's quota is used up"),
            ),
            // Its machine has yet to stop, so it still takes its room.
            (
                "released",
                Tone::Busy,
                false,
                format!("{is}, Released, being cleaned up, {size}"),
            ),
            ("destroyed", Tone::Warning, true, format!("{is}, Failed")),
            ("cancelled", Tone::Idle, true, format!("{is}, Cancelled")),
        ] {
            let request = request(state);
            assert_eq!(card_name(&request), expected);
            assert_eq!(standing(&request).0, tone, "{state}");
            assert_eq!(is_over(&request), over, "{state}");
        }
    }

    #[test]
    fn a_limit_is_drawn_only_where_its_use_is_known() {
        let sizes = |cpu: u64| {
            serde_json::json!({ "cpuMillicores": cpu, "memoryBytes": format::MAX_AMOUNT,
                                "diskBytes": 0, "gpuMemoryBytes": 0 })
        };
        let mut policy: EphemeralPolicy = serde_json::from_value(serde_json::json!({
            "waiting": { "count": 4, "resources": sizes(8000) },
            "held": { "count": 2, "resources": sizes(4000) },
            "maxSize": sizes(2000), "maxLifetimeSeconds": 7200, "maxQueueSeconds": 1800,
            "imageSources": ["installation"], "networkAccess": ["internet"],
        }))
        .unwrap();
        assert_eq!(waiting_now(&policy, None), ("4 at most".into(), None));
        assert_eq!(waiting_now(&policy, Some(1)), ("1 of 4".into(), Some(0.25)));
        assert_eq!(
            said(&at_once(&policy, true)),
            "Wait at once 4, Run at once 2, Processor 4 CPUs, Memory No limit"
        );
        assert_eq!(
            each(&policy),
            "One request gets at most 2 CPUs, any amount of memory. It waits up to 30 minutes and \
             runs up to 2 hours. Together, those that wait ask for at most 8 CPUs, any amount of \
             memory."
        );
        policy.waiting.resources.cpu_millicores = format::MAX_AMOUNT;
        assert!(!each(&policy).contains("Together"));
        policy.waiting.count = 0;
        assert_eq!(waiting_now(&policy, Some(0)), ("0 of 0".into(), None));
        policy.waiting.count = format::MAX_AMOUNT;
        assert_eq!(waiting_now(&policy, Some(3)), ("3".into(), None));
    }

    #[test]
    fn a_lease_shows_how_long_the_last_start_took() {
        let mut shown = request("ready").lease.unwrap();
        assert!(
            !lease(&shown)
                .iter()
                .any(|(label, _)| *label == "Start time")
        );
        shown.startup_millis = Some(2_412);
        assert!(lease(&shown).contains(&("Start time", "2412 ms".into())));
    }

    #[test]
    fn a_request_says_when_its_machine_is_silent_or_gone() {
        let mut ready = request("ready");
        ready.lease.as_mut().unwrap().silent_since = Some(60);
        let (tone, text) = standing(&ready);
        assert!(matches!(tone, Tone::Warning));
        assert_eq!(
            text,
            "Control last heard from its machine 1 January 1970, 00:01 UTC and the environment may be gone."
        );
        // The heading says it, so the settings do not say it again.
        assert!(details(&ready).iter().all(|(_, value)| *value != text));
        let mut destroyed = request("destroyed");
        destroyed.lease.as_mut().unwrap().fenced = true;
        assert!(standing(&destroyed).1.contains("environment and its files"));
        let missing = EphemeralPlacement {
            fits: false,
            reason: Some(EphemeralPlacementReason::PlatformMismatch),
        };
        assert_eq!(
            placement(&missing),
            ["It waits because no machine has KVM."]
        );
    }

    #[test]
    fn the_queue_and_its_states_read_well() {
        assert_eq!(waiting(0), "No request waits in the whole cluster.");
        assert_eq!(waiting(1), "1 request waits in the whole cluster.");
        assert_eq!(waiting(7), "7 requests wait in the whole cluster.");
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
            ["It can run when a machine is ready."]
        );
        let held = EphemeralPlacement {
            fits: false,
            reason: Some(EphemeralPlacementReason::EphemeralQuota),
        };
        assert!(placement(&held)[0].contains("using all the capacity it may"));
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
        assert!(
            problem(&paused)
                .unwrap()
                .contains("does not find its files")
        );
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
        assert!(text.contains("Start them again after it resumes"), "{text}");
        assert!(wipe(&EphemeralState::Resuming, &lease).is_some());
        assert_eq!(wipe(&EphemeralState::Released, &lease), None);
    }
}
