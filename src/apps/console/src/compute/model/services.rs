//! What a service's answer says about each of its copies: where it runs, how
//! it does and, when it does not run, what it waits for. The API reports the
//! placement of a copy and what its node saw of it in two lists, and leaves
//! the placement out of the list of services.

use canaveral_sdk::types::{
    Id, PermanentCondition, PermanentConditionType, PermanentReplicaReport, PermanentReplicaState,
    PermanentResourceAmounts, PermanentState, PlacementBlockReason, RemotePlacementStep,
    ServiceReplicaOutput, ServiceReplicaOutputVariant1, ServiceReplicaOutputVariant1State,
    ServiceReplicaOutputVariant2State, ServiceResource, ServiceSpec,
};

/// How one copy of a service does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyState {
    /// It runs and passes its health check.
    Healthy,
    /// Its node has it, and has not reported it running yet.
    Starting,
    /// It runs and does not pass its health check, and nothing says that it
    /// stopped before.
    Unhealthy,
    /// It stopped by itself and does not pass its health check since.
    Broken,
    /// It stopped. While it is placed its node starts it again.
    Stopped,
    /// Its node does not confirm whether it runs.
    Uncertain,
    /// No node is chosen yet.
    Waiting,
    /// The previous version of the service still holds its place.
    Replacing,
    /// No node can take it, for this reason.
    Blocked(PlacementBlockReason),
    /// It is no longer wanted, and is being removed.
    Removing,
    /// The service was stopped, and this copy still runs.
    Stopping,
    /// Nothing is reported of it.
    Unreported,
    /// A state this version does not know.
    Other(String),
}

/// One copy of a service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    /// Its number, counted from 0 as the API does. People read it from 1.
    pub replica: u64,
    pub state: CopyState,
    /// The node it is placed on, where the API says so.
    pub node: Option<Id>,
    /// Whether it is known to have stopped by itself. An enrolled node counts
    /// from zero at each start, so what it wrote before may be all that says
    /// so: see [`with_output`].
    pub stopped: bool,
    /// How often it stopped by itself since its node counts.
    pub exits: u64,
    /// How often its node started it again.
    pub restarts: u64,
    /// When its node last reported it healthy, for one that went silent.
    pub silent_since: Option<u64>,
}

fn reported(report: &PermanentReplicaReport) -> CopyState {
    match &report.state {
        PermanentReplicaState::Starting => CopyState::Starting,
        PermanentReplicaState::Ready => CopyState::Healthy,
        // A node reports a copy as not ready from its start until it passes
        // its health check, so only one that stopped before is broken.
        PermanentReplicaState::NotReady if report.exits == 0 => CopyState::Unhealthy,
        PermanentReplicaState::NotReady => CopyState::Broken,
        PermanentReplicaState::Stopped => CopyState::Stopped,
        PermanentReplicaState::Uncertain => CopyState::Uncertain,
        PermanentReplicaState::Unknown(other) => CopyState::Other(other.clone()),
    }
}

/// The copy and the run of it that a condition is about. The API names them
/// only in the condition's message: "Replica 1, permit 7".
pub fn subject(condition: &PermanentCondition) -> Option<(u64, u64)> {
    let rest = condition.message.as_deref()?.strip_prefix("Replica ")?;
    let (replica, rest) = rest.split_once(", permit ")?;
    let permit = rest.split(' ').next()?;
    Some((replica.parse().ok()?, permit.parse().ok()?))
}

/// Whether the control node lost track of the run of a copy, which leaves the
/// copy's last report as it was.
fn lost(service: &ServiceResource, replica: u64, newest: Option<&PermanentReplicaReport>) -> bool {
    service.conditions.iter().any(|condition| {
        let held = condition.reason.starts_with("execution_")
            || condition.reason == "exit_evidence_missing";
        held && condition.r#type == PermanentConditionType::HostUncertain
            && subject(condition).is_some_and(|(of, permit)| {
                of == replica && newest.is_none_or(|report| report.permit_id <= permit)
            })
    })
}

/// Since when the node of a copy says nothing about it any more.
fn silent_since(service: &ServiceResource, report: &PermanentReplicaReport) -> Option<u64> {
    service.conditions.iter().find_map(|condition| {
        let about = subject(condition) == Some((report.replica, report.permit_id));
        (condition.reason == "execution_unreported" && about)
            .then_some(condition.since)
            .flatten()
    })
}

/// The newest report of a copy.
fn newest(service: &ServiceResource, replica: u64) -> Option<&PermanentReplicaReport> {
    service
        .observed
        .iter()
        .filter(|report| report.replica == replica)
        .max_by_key(|report| (report.generation, report.permit_id, report.sequence))
}

fn desired(service: &ServiceResource, replica: u64) -> Copy {
    let report = newest(service, replica);
    let current = report.filter(|report| report.generation == service.generation);
    let step = service
        .replica_steps
        .iter()
        .flatten()
        .find(|step| step.replica == replica)
        .map(|step| &step.remote_placement);
    let (state, node) = match step {
        Some(RemotePlacementStep::Blocked(blocked)) => {
            (CopyState::Blocked(blocked.reason.clone()), None)
        }
        Some(RemotePlacementStep::Pending(_)) => {
            let stopped =
                |report: &PermanentReplicaReport| report.state == PermanentReplicaState::Stopped;
            let state = match (current, report) {
                // Its restart policy leaves it as it is.
                (Some(current), _) if !stopped(current) || current.exits > 0 => reported(current),
                (None, Some(earlier)) if !stopped(earlier) => CopyState::Replacing,
                _ => CopyState::Waiting,
            };
            (state, None)
        }
        Some(RemotePlacementStep::Placed(placed)) => (
            current.map_or(CopyState::Starting, reported),
            Some(placed.node_id),
        ),
        None => (current.map_or(CopyState::Unreported, reported), None),
    };
    let state = if lost(service, replica, report) {
        CopyState::Uncertain
    } else {
        state
    };
    let exits = current.map_or(0, |report| report.exits);
    Copy {
        replica,
        state,
        node,
        stopped: exits > 0,
        exits,
        restarts: current.map_or(0, |report| report.restarts),
        silent_since: report.and_then(|report| silent_since(service, report)),
    }
}

/// How far a service is that someone stopped, and since when, in Unix
/// seconds, where the API says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    /// Copies still have to stop.
    Stopping,
    /// No copy runs.
    Stopped(Option<u64>),
}

/// Whether someone stopped the service.
pub fn rest(service: &ServiceResource) -> Option<Rest> {
    if service.spec.workload.config.stopped != Some(true) {
        return None;
    }
    let mut conditions = service.conditions.iter();
    let stopped = conditions.find(|one| one.r#type == PermanentConditionType::Stopped);
    Some(stopped.map_or(Rest::Stopping, |one| Rest::Stopped(one.since)))
}

/// The copies of a service: the ones it should have, in order, then the ones
/// that a node still reports and that are being removed.
pub fn copies(service: &ServiceResource) -> Vec<Copy> {
    let rest = rest(service);
    if let Some(Rest::Stopped(_)) = rest {
        return Vec::new();
    }
    let wanted = match service.state {
        PermanentState::Deleting => 0,
        _ if rest.is_some() => 0,
        _ => service.spec.workload.config.replicas,
    };
    let mut leaving: Vec<_> = service
        .observed
        .iter()
        .map(|report| report.replica)
        .filter(|replica| *replica >= wanted)
        .collect();
    leaving.sort_unstable();
    leaving.dedup();
    let leaving = leaving.into_iter().filter_map(|replica| {
        let report = newest(service, replica)?;
        (report.state != PermanentReplicaState::Stopped).then_some(Copy {
            replica,
            state: match service.state {
                PermanentState::Deleting => CopyState::Removing,
                _ if rest.is_some() => CopyState::Stopping,
                _ => CopyState::Removing,
            },
            node: None,
            stopped: report.exits > 0,
            exits: report.exits,
            restarts: report.restarts,
            silent_since: None,
        })
    });
    (0..wanted)
        .map(|replica| desired(service, replica))
        .chain(leaving)
        .collect()
}

pub(crate) fn unsettled(service: &ServiceResource) -> bool {
    use CopyState::{Removing, Replacing, Starting, Stopping, Unreported, Waiting};
    service.state == PermanentState::Deleting
        || rest(service) == Some(Rest::Stopping)
        || copies(service).iter().any(|copy| {
            matches!(
                copy.state,
                Waiting | Replacing | Starting | Unreported | Removing | Stopping
            ) || service.replica_steps.is_some()
                && copy.node.is_none()
                && !matches!(copy.state, CopyState::Blocked(_))
        })
}

/// `copies` with what an answer that prefers the output from before the last
/// stop adds: a node has such output only of a copy that stopped.
pub fn with_output(mut copies: Vec<Copy>, output: &[ServiceReplicaOutput]) -> Vec<Copy> {
    for copy in &mut copies {
        let exited = output.iter().any(|output| {
            matches!(output, ServiceReplicaOutput::Variant1(tail)
                if tail.replica == copy.replica
                    && tail.state == ServiceReplicaOutputVariant1State::Exited)
        });
        copy.stopped |= exited;
        if exited && copy.state == CopyState::Unhealthy {
            copy.state = CopyState::Broken;
        }
    }
    copies
}

/// How many of `copies` are in a state that `matches`.
pub fn count(copies: &[Copy], matches: impl Fn(&CopyState) -> bool) -> usize {
    copies.iter().filter(|copy| matches(&copy.state)).count()
}

/// Why copies cannot be placed, and how many each reason holds back, in the
/// order of the first copy it holds.
pub fn blocks(copies: &[Copy]) -> Vec<(PlacementBlockReason, usize)> {
    let mut blocks: Vec<(PlacementBlockReason, usize)> = Vec::new();
    for copy in copies {
        let CopyState::Blocked(reason) = &copy.state else {
            continue;
        };
        match blocks.iter_mut().find(|(known, _)| known == reason) {
            Some((_, count)) => *count += 1,
            None => blocks.push((reason.clone(), 1)),
        }
    }
    blocks
}

/// Whether a service may open connections to the internet. It is off unless the
/// service says so.
pub fn internet(spec: &ServiceSpec) -> bool {
    spec.workload.config.internet_access == Some(true)
}

/// What one copy asks for: the resources of all its containers together.
pub fn needs(spec: &ServiceSpec) -> PermanentResourceAmounts {
    let zero = PermanentResourceAmounts {
        cpu_millicores: 0,
        memory_bytes: 0,
        disk_bytes: 0,
        gpu_memory_bytes: 0,
    };
    let containers = &spec.workload.config.containers;
    containers.iter().fold(zero, |sum, container| {
        let one = &container.resources;
        PermanentResourceAmounts {
            cpu_millicores: sum.cpu_millicores.saturating_add(one.cpu_millicores),
            memory_bytes: sum.memory_bytes.saturating_add(one.memory_bytes),
            disk_bytes: sum.disk_bytes.saturating_add(one.disk_bytes),
            gpu_memory_bytes: sum.gpu_memory_bytes.saturating_add(one.gpu_memory_bytes),
        }
    })
}

/// What is known of the last words of a copy that stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastError {
    /// The end of what its containers wrote.
    Wrote(String),
    /// Its containers wrote nothing.
    Nothing,
    /// Its node no longer has it.
    Gone,
    /// Its node does not answer.
    Unreachable,
    /// Its node answers too many readers.
    Busy,
}

/// The most lines shown of what one container wrote.
const LAST_LINES: usize = 8;

fn wrote(output: &ServiceReplicaOutputVariant1) -> LastError {
    let several = output.members.len() > 1;
    let members: Vec<_> = output
        .members
        .iter()
        .filter_map(|member| {
            // A program that says nothing on its error output may still say
            // on its ordinary output why it stops.
            let text = [&member.stderr.text, &member.stdout.text]
                .into_iter()
                .map(|text| text.trim())
                .find(|text| !text.is_empty())?;
            let lines: Vec<_> = text.lines().collect();
            let last = lines[lines.len().saturating_sub(LAST_LINES)..].join("\n");
            Some(if several {
                format!("{}:\n{last}", member.member)
            } else {
                last
            })
        })
        .collect();
    if members.is_empty() {
        LastError::Nothing
    } else {
        LastError::Wrote(members.join("\n"))
    }
}

/// What each of `copies` that stopped wrote last, from the answer that
/// [`with_output`] took. Copies that say the same are
/// together: a mistake in the service stops all of them alike. What still
/// goes wrong is before what a healthy copy recovered from.
pub fn last_errors(copies: &[Copy], output: &[ServiceReplicaOutput]) -> Vec<(LastError, Vec<u64>)> {
    let mut errors: Vec<(LastError, Vec<u64>)> = Vec::new();
    let mut stopped: Vec<_> = copies.iter().filter(|copy| copy.stopped).collect();
    stopped.sort_by_key(|copy| copy.state == CopyState::Healthy);
    for copy in stopped {
        let error = output.iter().find_map(|output| match output {
            ServiceReplicaOutput::Variant1(tail) if tail.replica == copy.replica => {
                Some(match tail.state {
                    ServiceReplicaOutputVariant1State::Exited => wrote(tail),
                    // Only what it writes now is left.
                    _ => LastError::Gone,
                })
            }
            ServiceReplicaOutput::Variant2(tail) if tail.replica == copy.replica => {
                Some(match tail.state {
                    ServiceReplicaOutputVariant2State::HostUnreachable => LastError::Unreachable,
                    ServiceReplicaOutputVariant2State::OutputBusy => LastError::Busy,
                    _ => LastError::Gone,
                })
            }
            _ => None,
        });
        let error = error.unwrap_or(LastError::Gone);
        match errors.iter_mut().find(|(known, _)| *known == error) {
            Some((_, copies)) => copies.push(copy.replica),
            None => errors.push((error, vec![copy.replica])),
        }
    }
    for (_, copies) in &mut errors {
        copies.sort_unstable();
    }
    errors
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const NODE: &str = "4d000000-0000-4000-8000-000000000001";

    fn report(replica: u64, generation: u64, state: &str, exits: u64) -> Value {
        json!({ "replica": replica, "generation": generation, "state": state, "exits": exits,
                "restarts": 0, "permitId": generation, "sequence": 1, "stopEvidence": null })
    }

    /// A service of generation 2, whose copies have `steps` in order.
    fn service(state: &str, steps: &[Value], observed: &[Value]) -> ServiceResource {
        let steps: Vec<_> = steps
            .iter()
            .enumerate()
            .map(|(replica, step)| json!({ "replica": replica, "remotePlacement": step }))
            .collect();
        let mut service = json!({
            "id": NODE, "version": 3, "generation": 2, "state": state,
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
            "observed": observed, "project": { "organisationId": NODE, "projectId": NODE },
            "spec": { "name": "web", "schemaVersion": 1, "workload": {
                "kind": "service",
                "config": { "architecture": "x86_64", "replicas": steps.len().max(1),
                            "containers": [] },
            } },
        });
        if !steps.is_empty() {
            service["replicaSteps"] = json!(steps);
        }
        serde_json::from_value(service).unwrap()
    }

    fn states(service: &ServiceResource) -> Vec<CopyState> {
        copies(service).into_iter().map(|copy| copy.state).collect()
    }

    #[test]
    fn a_copy_is_told_by_its_placement_and_its_newest_report() {
        let placed = json!({ "state": "placed", "nodeId": NODE });
        let pending = json!({ "state": "pending" });
        let blocked = json!({ "state": "blocked", "reason": "capacity_held" });
        let copy = |step: &Value, observed: &[Value]| {
            states(&service("desired", std::slice::from_ref(step), observed)).remove(0)
        };
        assert_eq!(copy(&placed, &[]), CopyState::Starting);
        assert_eq!(
            copy(&placed, &[report(0, 2, "ready", 1)]),
            CopyState::Healthy
        );
        // Never stopped, so its health check may only need time.
        assert_eq!(
            copy(&placed, &[report(0, 2, "not_ready", 0)]),
            CopyState::Unhealthy
        );
        assert_eq!(
            copy(&placed, &[report(0, 2, "not_ready", 3)]),
            CopyState::Broken
        );
        assert_eq!(
            copy(&placed, &[report(0, 2, "uncertain", 0)]),
            CopyState::Uncertain
        );
        // A report of the version before says nothing of this one.
        assert_eq!(
            copy(&placed, &[report(0, 1, "ready", 0)]),
            CopyState::Starting
        );
        assert_eq!(
            copy(&pending, &[report(0, 1, "ready", 0)]),
            CopyState::Replacing
        );
        assert_eq!(
            copy(&pending, &[report(0, 1, "stopped", 0)]),
            CopyState::Waiting
        );
        assert_eq!(copy(&pending, &[]), CopyState::Waiting);
        // Its restart policy does not start it again.
        assert_eq!(
            copy(&pending, &[report(0, 2, "stopped", 1)]),
            CopyState::Stopped
        );
        assert_eq!(
            copy(&blocked, &[report(0, 1, "ready", 0)]),
            CopyState::Blocked(PlacementBlockReason::CapacityHeld)
        );
        // The list of services leaves the placement out.
        assert_eq!(
            states(&service("desired", &[], &[])),
            [CopyState::Unreported]
        );
    }

    #[test]
    fn copies_that_are_no_longer_wanted_are_shown_until_they_stop() {
        let placed = json!({ "state": "placed", "nodeId": NODE });
        let observed = [
            report(0, 2, "ready", 0),
            report(1, 2, "ready", 0),
            report(2, 2, "stopped", 0),
        ];
        assert_eq!(
            states(&service("desired", &[placed], &observed)),
            [CopyState::Healthy, CopyState::Removing]
        );
        assert_eq!(
            states(&service("deleting", &[], &observed)),
            [CopyState::Removing, CopyState::Removing]
        );
    }

    #[test]
    fn a_copy_that_its_node_lost_is_not_healthy() {
        let node = json!({ "state": "placed", "nodeId": NODE });
        let steps = vec![node; 3];
        let observed = [report(0, 2, "ready", 0), report(2, 2, "ready", 0)];
        let mut service = service("desired", &steps, &observed);
        let condition = |reason: &str, message: &str| json!({ "type": "host_uncertain", "reason": reason, "message": message });
        // The report of copy 2 is of a later run than the one that was lost.
        service.conditions = serde_json::from_value(json!([
            condition("execution_supervision_lost", "Replica 0, permit 2"),
            condition("execution_launch_unconfirmed", "Replica 1, permit 3"),
            condition("execution_supervision_lost", "Replica 2, permit 1"),
            condition("no_executor", "Replica 2, permit 2"),
        ]))
        .unwrap();
        let states: Vec<_> = copies(&service)
            .into_iter()
            .map(|copy| copy.state)
            .collect();
        assert_eq!(
            states,
            [
                CopyState::Uncertain,
                CopyState::Uncertain,
                CopyState::Healthy
            ]
        );
    }

    #[test]
    fn output_from_before_a_stop_tells_a_broken_copy_from_a_new_one() {
        let node = json!({ "state": "placed", "nodeId": NODE });
        // Each start is a new run, which reports no exit.
        let observed: Vec<_> = ["not_ready", "not_ready", "ready", "starting"]
            .into_iter()
            .zip(0..)
            .map(|(state, replica)| report(replica, 2, state, 0))
            .collect();
        let service = service("desired", &vec![node; 4], &observed);
        let tail = json!({ "text": "no port", "truncated": false });
        let output: Vec<ServiceReplicaOutput> =
            [("exited", 0), ("running", 1), ("exited", 2), ("exited", 3)]
                .map(|(state, replica)| {
                    serde_json::from_value(json!({ "replica": replica, "state": state,
                "members": [{ "member": "web", "stdout": tail, "stderr": tail }] }))
                    .unwrap()
                })
                .into();
        let copies = with_output(copies(&service), &output);
        let shown: Vec<_> = copies
            .iter()
            .map(|copy| (copy.state.clone(), copy.stopped))
            .collect();
        assert_eq!(
            shown,
            [
                (CopyState::Broken, true),
                (CopyState::Unhealthy, false),
                (CopyState::Healthy, true),
                (CopyState::Starting, true),
            ]
        );
        assert_eq!(
            last_errors(&copies, &output),
            [(LastError::Wrote("no port".into()), vec![0, 2, 3])]
        );
    }

    #[test]
    fn copies_that_stop_with_the_same_words_share_one_error() {
        let copy = |replica, exits| Copy {
            replica,
            state: CopyState::Broken,
            node: None,
            stopped: exits > 0,
            exits,
            restarts: exits,
            silent_since: None,
        };
        let exited = |replica: u64, stdout: &str, stderr: &str| {
            let tail = |text: &str| json!({ "text": text, "truncated": false });
            serde_json::from_value::<ServiceReplicaOutput>(json!({
                "replica": replica, "state": "exited",
                "members": [{ "member": "web", "stdout": tail(stdout), "stderr": tail(stderr) }],
            }))
            .unwrap()
        };
        let long: Vec<_> = (0..20).map(|line| line.to_string()).collect();
        let output = [
            exited(0, "hello", "no port\n"),
            exited(1, "", "no port"),
            exited(2, &long.join("\n"), " "),
            exited(3, "", ""),
            serde_json::from_value(json!({ "replica": 4, "state": "host_unreachable" })).unwrap(),
        ];
        let mut copies = [
            copy(0, 1),
            copy(1, 2),
            copy(2, 1),
            copy(3, 1),
            copy(4, 1),
            copy(5, 0),
        ];
        assert_eq!(
            last_errors(&copies, &output),
            [
                (LastError::Wrote("no port".into()), vec![0, 1]),
                (LastError::Wrote(long[12..].join("\n")), vec![2]),
                (LastError::Nothing, vec![3]),
                (LastError::Unreachable, vec![4]),
            ]
        );
        for healthy in [0, 2] {
            copies[healthy].state = CopyState::Healthy;
        }
        let order: Vec<_> = last_errors(&copies, &output)
            .into_iter()
            .map(|(_, copies)| copies)
            .collect();
        assert_eq!(order, [vec![0, 1], vec![3], vec![4], vec![2]]);
    }
}
