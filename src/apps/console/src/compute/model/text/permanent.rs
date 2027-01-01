//! What the screens of permanent resources share: the choice of a project,
//! a resource's state, who manages it, its conditions and replicas, and the
//! dialogs that manage, delete or edit one as JSON.

use canaveral_sdk::types::{
    PermanentCondition, PermanentConditionType, PermanentManager, PermanentReplicaReport,
    PermanentReplicaState, PermanentResourceAmounts, PermanentState, PlacementBlockReason,
    ResourceAmounts,
};

use super::nodes;
use crate::model::format;

pub const ORGANISATION: &str = "Organisation";
pub const PROJECT: &str = "Project";
/// Why an operator cannot choose an organisation.
pub const NOT_A_MEMBER: &str = "Only its members see its projects";
pub const NO_ORGANISATION: [&str; 2] = [
    "You are not a member of any organisation, so there is no project to show.",
    "Ask an owner to invite you, then accept the invitation on the Account screen.",
];
pub const LOADING_PROJECTS: &str = "Loading projects…";
pub const NO_PROJECT: [&str; 2] = [
    "This organisation has no project that you can see.",
    "A project holds what you run. An owner of the organisation makes one on the Projects screen.",
];

pub const OPEN: &str = "Open";
pub const CREATE: &str = "Create";
pub const NEW_JSON: &str = "New from JSON";
pub const EDIT: &str = "Edit";
pub const EDIT_JSON: &str = "Edit as JSON";
pub const EDIT_TEXT: &str = "Edit as text";
pub const WHO_MANAGES: &str = "Who manages it";
pub const REMOVE: &str = "Remove";
pub const SAVE: &str = "Save";
pub const SPEC_JSON: &str = "Description, as JSON";
pub const NEW_JSON_INTRO: &str =
    "Paste the file that you would give to the command canaveral permanent create.";
pub const EDIT_JSON_INTRO: &str =
    "This is everything the installation has saved about it. What you save replaces it.";
pub const MANAGE: &str = "Change management";
pub const MANAGE_TITLE: &str = "Change who manages it";
pub const MANAGE_INTRO: &str = "Someone who changes a resource of a stack directly stops the stack from changing it. Here you give it back to its stack, or release it for direct changes.";
pub const MANAGED_BY_CHOICE: &str = "Managed by";
pub const DIRECT: &str = "People and keys, directly";
pub const STACK: &str = "A stack";
pub const STACK_ID: &str = "Stack ID (for a stack)";
pub const MANAGE_SUBMIT: &str = "Change";
pub const DELETE: &str = "Delete";
pub const DELETE_SUBMIT: &str = "Delete";

pub const STATE: &str = "State";
pub const MANAGED_BY: &str = "Managed by";
pub const DRIFT: &str = "Changed outside it by";
pub const VERSION: &str = "Version";
pub const GENERATION: &str = "Generation";
pub const ID: &str = "ID";
pub const CONDITIONS: &str = "Needs attention";
pub const NO_CONDITIONS: &str = "Nothing";
pub const REPLICAS: &str = "Copies";
pub const NOT_REPORTED: &str = "Not reported yet";
/// A copy or a virtual machine whose version before the last edit still runs.
pub const REPLACING: &str = "Replacing the old version";

/// The words of a resource's state.
pub fn state(state: &PermanentState) -> String {
    match state {
        PermanentState::Desired => "Saved".into(),
        PermanentState::Deleting => "Being deleted".into(),
        PermanentState::Unknown(other) => format!("Other state ({other})"),
    }
}

pub(crate) fn size_summary(size: &ResourceAmounts) -> String {
    [
        (size.cpu_millicores != 0).then(|| format::cpu(size.cpu_millicores)),
        (size.memory_bytes != 0).then(|| format!("{} memory", format::bytes(size.memory_bytes))),
        (size.disk_bytes != 0).then(|| format!("{} disk", format::bytes(size.disk_bytes))),
        (size.gpu_memory_bytes != 0)
            .then(|| format!("{} GPU memory", format::bytes(size.gpu_memory_bytes))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

/// What manages a resource and, only when it happened, what else changed it.
pub fn management(
    managed_by: &PermanentManager,
    drift: Option<&PermanentManager>,
) -> Vec<(&'static str, String)> {
    let mut rows = vec![(MANAGED_BY, manager(managed_by))];
    rows.extend(drift.map(|other| (DRIFT, manager(other))));
    rows
}

/// Who manages a resource, or what drifted from it.
pub fn manager(manager: &PermanentManager) -> String {
    match manager {
        PermanentManager::Direct(_) => DIRECT.into(),
        PermanentManager::Stack(stack) => format!("Stack {}", stack.id),
        PermanentManager::Gitops(gitops) => format!("GitOps source {}", gitops.id),
        PermanentManager::Terraform(terraform) => format!("Terraform state {}", terraform.id),
    }
}

/// Why the installation cannot place a workload.
pub fn block_reason(reason: &PlacementBlockReason) -> String {
    use PlacementBlockReason::*;
    let text = match reason {
        NoEligibleHost => "no machine can take it",
        TenancyNotDedicated => "it needs a machine of its own, and none is dedicated",
        PlatformUnsupported => "no machine runs its platform",
        RoleMissing => "no machine has the host role and the working runtime it needs",
        HostJoining => "the machine is still joining",
        HostRemoved => "the machine was removed",
        HostFenced => "the machine is fenced",
        HostDraining => "the machine is being emptied",
        HostNotEnrolled => "the machine is not enrolled",
        HostOutdated => "the machine runs an earlier version that cannot run it",
        MeshAdmissionMissing => "the machine is not admitted to the mesh",
        InternetAccessUnavailable => {
            "it asks for internet access, and no machine has a checked internet connection now"
        }
        ProjectNetworkPoolExhausted => "the project's network addresses are used up",
        ProjectHostSlicesExhausted => "the project's network slices on machines are used up",
        ProjectHostAddressesExhausted => "the project's addresses on the machine are used up",
        HostProjectNetworkLimit => "the machine holds as many project networks as it may",
        ProjectNetworkCleanupPending => {
            "the project's network on the machine is still being cleaned up"
        }
        VolumeHostMismatch => "its volumes are on another machine",
        ModelNotReady => "no machine has its AI model yet",
        CapacityHeld => "the room it needs is held",
        ArchitectureMismatch => "no machine has the processor it needs",
        ExecutorCapacity => "all container executor places are in use",
        InsufficientBudget => "no machine has enough room left",
        ImageSourceNotAllowed => "its image source is not allowed",
        ImagesUnresolved => "looking up its image",
        VolumeUnavailable => "a volume it needs is unavailable",
        OrdinaryRenewalDisabled => "ordinary renewal is disabled on the control leader",
        OrdinaryRenewalWaitingForVoters => {
            "waiting for enough control voters to enable ordinary renewal"
        }
        OrdinaryRenewalRequiresReplication => "ordinary renewal requires replicated control",
        Unknown(other) => return format!("a reason this Console does not know ({other})"),
    };
    text.into()
}

/// One condition of a resource, in a sentence.
pub fn condition(condition: &PermanentCondition) -> String {
    use PermanentConditionType::*;
    let what = match &condition.r#type {
        RenewalUnavailable => {
            return condition
                .message
                .clone()
                .unwrap_or_else(|| "Ordinary renewal is disabled on the control leader.".into());
        }
        PlacementBlocked => {
            if condition.reason == "ordinary_renewal_disabled" {
                if let Some(message) = &condition.message {
                    return message.clone();
                }
            }
            return format!(
                "Placement blocked: {}.",
                block_reason(&PlacementBlockReason::from(condition.reason.as_str()))
            );
        }
        ReferenceUnresolved => "A reference is not resolved",
        VolumeNotReady => "A volume is not ready",
        VolumeWriterBusy => "A volume is in use by another writer",
        VolumeDetachHeld => "A volume is still held by its old machine",
        PublicationPending => "It is not published yet",
        ReadinessPending => "It is not ready yet",
        NotReady => "Not ready",
        HostUncertain => "Its machine's state is uncertain",
        ManagementDrift => "It was changed outside what manages it",
        DeletionPending => "It is being deleted",
        ScalingDown => "Scaling down",
        // Their messages are whole sentences, and none is a fault.
        Changing => return condition.message.clone().unwrap_or("Changing.".into()),
        Stopping => return condition.message.clone().unwrap_or("Stopping.".into()),
        Stopped => return condition.message.clone().unwrap_or("Stopped.".into()),
        Unknown(other) => return format!("Condition {other}: {}.", condition.reason),
    };
    // These reasons repeat what the condition says. Another one is named, so
    // that it can be looked up.
    let known = matches!(
        condition.reason.as_str(),
        "observation_pending" | "ingress_pending"
    );
    match (&condition.message, known) {
        (Some(message), true) => format!("{what}: {message}."),
        (None, true) => format!("{what}."),
        (Some(message), false) => format!("{what} ({}): {message}.", condition.reason),
        (None, false) => format!("{what} ({}).", condition.reason),
    }
}

/// The conditions of a resource, or that it has none.
pub fn conditions(conditions: &[PermanentCondition]) -> String {
    if conditions.is_empty() {
        return NO_CONDITIONS.into();
    }
    conditions
        .iter()
        .map(condition)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first reason the installation cannot place a resource, if any.
pub fn placement_blocked(conditions: &[PermanentCondition]) -> Option<String> {
    conditions
        .iter()
        .find(|condition| condition.r#type == PermanentConditionType::PlacementBlocked)
        .map(|condition| {
            if condition.reason == "ordinary_renewal_disabled" {
                return self::condition(condition);
            }
            format!(
                "placement blocked, {}",
                block_reason(&PlacementBlockReason::from(condition.reason.as_str()))
            )
        })
}

fn replica_state(state: &PermanentReplicaState) -> String {
    match state {
        PermanentReplicaState::Starting => "starting".into(),
        PermanentReplicaState::Ready => "ready".into(),
        PermanentReplicaState::NotReady => "not ready".into(),
        PermanentReplicaState::Stopped => "stopped".into(),
        PermanentReplicaState::Uncertain => "uncertain".into(),
        PermanentReplicaState::Unknown(other) => format!("in another state ({other})"),
    }
}

/// What the machines report of the copies, one sentence each. The API counts
/// them from 0.
pub fn replicas(observed: &[PermanentReplicaReport]) -> String {
    if observed.is_empty() {
        return NOT_REPORTED.into();
    }
    observed
        .iter()
        .map(|report| {
            format!(
                "Copy {} is {}, after {} restart{}.",
                report.replica.saturating_add(1),
                replica_state(&report.state),
                report.restarts,
                if report.restarts == 1 { "" } else { "s" }
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where a resource's placement stands, for its row: blocked, what its
/// replicas report, or nothing reported yet.
pub fn placement(conditions: &[PermanentCondition], observed: &[PermanentReplicaReport]) -> String {
    if let Some(blocked) = placement_blocked(conditions) {
        return blocked;
    }
    match observed.first() {
        Some(report) => format!("reported {}", replica_state(&report.state)),
        None => "not reported yet".into(),
    }
}

/// Amounts of CPU, memory, disk and GPU memory.
pub fn amounts(amounts: &PermanentResourceAmounts) -> String {
    nodes::amounts(&resources(amounts))
}

pub(crate) fn resources(amounts: &PermanentResourceAmounts) -> ResourceAmounts {
    ResourceAmounts {
        cpu_millicores: amounts.cpu_millicores,
        memory_bytes: amounts.memory_bytes,
        disk_bytes: amounts.disk_bytes,
        gpu_memory_bytes: amounts.gpu_memory_bytes,
    }
}

pub fn edit_name(name: &str) -> String {
    format!("Edit {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_and_block_reasons_are_worded() {
        let blocked = PermanentCondition {
            since: None,
            choices: None,
            message: None,
            reason: "insufficient_budget".into(),
            r#type: PermanentConditionType::PlacementBlocked,
        };
        assert_eq!(
            condition(&blocked),
            "Placement blocked: no machine has enough room left."
        );
        assert_eq!(
            placement_blocked(std::slice::from_ref(&blocked)).as_deref(),
            Some("placement blocked, no machine has enough room left")
        );
        let later = PermanentCondition {
            reason: "later_reason".into(),
            ..blocked.clone()
        };
        assert!(condition(&later).contains("later_reason"));
        let inactive = PermanentCondition {
            reason: "ordinary_renewal_disabled".into(),
            message: Some("Control machine 42 has ordinary renewal disabled.".into()),
            r#type: PermanentConditionType::RenewalUnavailable,
            ..blocked
        };
        assert_eq!(
            condition(&inactive),
            "Control machine 42 has ordinary renewal disabled."
        );
        assert_eq!(
            block_reason(&PlacementBlockReason::OrdinaryRenewalWaitingForVoters),
            "waiting for enough control voters to enable ordinary renewal"
        );
        assert_eq!(
            block_reason(&PlacementBlockReason::OrdinaryRenewalRequiresReplication),
            "ordinary renewal requires replicated control"
        );
        let drift = PermanentCondition {
            message: Some("edited outside its stack".into()),
            reason: "manager_mismatch".into(),
            r#type: PermanentConditionType::ManagementDrift,
            choices: None,
            since: None,
        };
        assert_eq!(
            condition(&drift),
            "It was changed outside what manages it (manager_mismatch): edited outside its stack."
        );
        let waiting = PermanentCondition {
            message: None,
            reason: "observation_pending".into(),
            r#type: PermanentConditionType::ReadinessPending,
            choices: None,
            since: None,
        };
        assert_eq!(condition(&waiting), "It is not ready yet.");
        assert_eq!(conditions(&[]), NO_CONDITIONS);
        assert_eq!(
            state(&PermanentState::Unknown("paused".into())),
            "Other state (paused)"
        );
    }
}
