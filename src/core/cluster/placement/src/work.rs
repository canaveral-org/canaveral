//! What runs and what waits for room, and what would have to go to make
//! room. The answers here only explain: nothing in this module stops work.

use crate::{
    CapacityLedger, LevelId, PlacementNode, PlacementRequest, Resources, Timestamp, allocation,
};
use serde::Serialize;
use uuid::Uuid;

/// Kinds of work that share a machine's room.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    App,
    Vm,
    Sandbox,
    Desktop,
    Browser,
    Simulator,
}

/// The priority level of a piece of work.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkPriority {
    pub id: LevelId,
    pub name: String,
}

/// One piece of work. The project, ID and name are absent when the reader
/// has no access to the project it belongs to.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkRef {
    pub kind: WorkKind,
    pub organisation_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The copy of an app. Zero for everything else.
    pub replica: u16,
    pub level: WorkPriority,
    pub resources: Resources,
}

/// What one machine holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeldWork {
    /// Whether it takes no new work.
    pub draining: bool,
    pub work: Vec<WorkRef>,
}

/// What a higher priority request has asked this work to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorityInterruption {
    Notice,
    Pausing,
    Paused,
    Stopping,
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningWork {
    pub work: WorkRef,
    /// The machine. Absent for borrowed work that a project reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<Uuid>,
    /// When borrowed work ends at the latest, unless it is renewed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority_interruption: Option<PriorityInterruption>,
}

/// Why work waits.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// It fits. It starts as soon as it is its turn.
    Turn,
    /// Something it needs is not ready, such as an image or a volume.
    NotReady,
    /// The project or organisation uses all it may.
    Limit,
    /// The machines that could run it are full.
    Room,
    /// Finding the smallest safe interruption set exceeded the search budget.
    InterruptionSearchLimit,
    /// It is larger than any suitable machine, even an empty one.
    TooLarge,
    /// No machine is available that can run it. For a virtual machine that the
    /// cluster cannot run at all, this never changes.
    Machine,
}

/// Work with a reservation that is no longer running.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeptWork {
    Paused,
    Resuming,
    Stopped,
}

/// What is missing on the machine that comes closest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingRoom {
    /// Absent when a project reads: it would show how full others keep the
    /// machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<Resources>,
    /// Running work that would make enough room if all of it ended, and no
    /// more than is needed. For a project, only its own work.
    pub held_by: Vec<WorkRef>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingWork {
    pub work: WorkRef,
    /// The place in line, from 1, among the borrowed work in this list.
    /// Absent for apps and virtual machines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    pub reason: WaitReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_state: Option<KeptWork>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority_interruption: Option<PriorityInterruption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<MissingRoom>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkQueue {
    pub running: Vec<RunningWork>,
    pub waiting: Vec<WaitingWork>,
    /// Whether more work exists than these lists hold.
    pub truncated: bool,
}

/// The reservations that have to leave `node` for `request` to fit, or `None`
/// when it would not fit even without all of `leaving`. `leaving` is in order
/// of preference: a later entry is named only when the earlier ones are not
/// enough. No smaller part of the answer is enough either.
pub fn make_room(
    request: &PlacementRequest,
    node: PlacementNode<'_>,
    leaving: &[Uuid],
) -> Option<Vec<Uuid>> {
    let mut ledger: CapacityLedger = node.ledger.clone();
    let fits = |ledger: &CapacityLedger| {
        allocation(
            request,
            PlacementNode {
                node: node.node,
                ledger,
            },
        )
        .is_ok()
    };
    let mut emptied = ledger.clone();
    for id in leaving {
        emptied.reservations.remove(id);
    }
    if !fits(&emptied) {
        return None;
    }
    let mut left = Vec::new();
    let mut rest = leaving.iter();
    while !fits(&ledger) {
        let id = *rest.next()?;
        if let Some(reservation) = ledger.reservations.remove(&id) {
            left.push(reservation);
        }
    }
    // Put back what turned out not to be needed.
    let mut needed = Vec::new();
    for reservation in left {
        let id = reservation.workload_id;
        ledger.reservations.insert(id, reservation);
        if !fits(&ledger) {
            ledger.reservations.remove(&id);
            needed.push(id);
        }
    }
    Some(needed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        AssignmentFacts, Bucket, HostPlatform, HostRole, Node, NodeInventory, NodeState,
        WorkloadKind, admit_assignment, missing_room,
    };
    use std::collections::BTreeSet;

    fn cpu(cpu_millicores: u64) -> Resources {
        Resources {
            cpu_millicores,
            ..Resources::default()
        }
    }

    /// A machine with room for 1000 permanent millicores.
    pub(crate) fn machine() -> Node {
        let mut node = Node {
            id: Uuid::from_u128(1),
            name: "host".into(),
            created_at: 1,
            version: 1,
            inventory: NodeInventory {
                features: Default::default(),
                platform: HostPlatform::Linux,
                architecture: "aarch64".into(),
                logical_cpus: 4,
                memory_bytes: 1 << 30,
                gpu_memory_bytes: None,
                disk: None,
                os_name: None,
                os_version: None,
                virtualisation: None,
                health: None,
                reported_at: 1,
            },
            cluster: Box::default(),
        };
        node.cluster.state = NodeState::Active;
        node.cluster.roles.host = [HostRole::Vm].into();
        node.cluster.budgets.permanent = cpu(1_000);
        node
    }

    pub(crate) fn request(cpu_millicores: u64) -> PlacementRequest {
        PlacementRequest {
            architecture: "aarch64".into(),
            role: HostRole::Vm,
            bucket: Bucket::Permanent,
            resources: cpu(cpu_millicores),
            organisation_id: None,
            workload_kind: WorkloadKind::General,
            preemptible: false,
            failover: false,
            required_node: None,
            excluded_nodes: BTreeSet::new(),
        }
    }

    /// Fills the machine with work of these sizes, numbered from 1.
    pub(crate) fn filled(node: &Node, sizes: &[u64]) -> (CapacityLedger, Vec<Uuid>) {
        let mut ledger = CapacityLedger::default();
        let mut ids = Vec::new();
        for (index, size) in sizes.iter().enumerate() {
            let id = Uuid::from_u128(index as u128 + 1);
            let reservation = admit_assignment(
                node,
                &ledger,
                id,
                &request(*size),
                &AssignmentFacts {
                    slot: Ok(()),
                    hold: Ok(()),
                    reserved: false,
                },
            )
            .unwrap();
            ledger.reservations.insert(id, reservation);
            ids.push(id);
        }
        (ledger, ids)
    }

    #[test]
    fn making_room_names_no_more_work_than_is_needed() {
        let node = machine();
        let (ledger, ids) = filled(&node, &[100, 200, 700]);
        let full = PlacementNode {
            node: &node,
            ledger: &ledger,
        };
        let room = |size, leaving: &[Uuid]| make_room(&request(size), full, leaving);
        assert_eq!(room(100, &ids), Some(vec![ids[0]]));
        // The small one alone is not enough, and the next one is on its own.
        assert_eq!(room(200, &ids), Some(vec![ids[1]]));
        assert_eq!(room(300, &ids), Some(vec![ids[0], ids[1]]));
        assert_eq!(room(700, &ids), Some(vec![ids[2]]));
        assert_eq!(room(1_000, &ids), Some(ids.clone()));
        // The order given decides between equals.
        assert_eq!(room(100, &[ids[2], ids[0]]), Some(vec![ids[2]]));
        assert_eq!(missing_room(&request(300), full), cpu(300));
    }

    #[test]
    fn making_room_names_nothing_when_it_would_not_be_enough() {
        let node = machine();
        let (ledger, ids) = filled(&node, &[100, 200, 600]);
        let full = PlacementNode {
            node: &node,
            ledger: &ledger,
        };
        assert_eq!(make_room(&request(500), full, &ids[..2]), None);
        assert_eq!(make_room(&request(1_001), full, &ids), None);
        assert_eq!(make_room(&request(101), full, &[]), None);
        // It fits as it is.
        assert_eq!(make_room(&request(100), full, &ids), Some(Vec::new()));
        assert_eq!(missing_room(&request(500), full), cpu(400));
        assert_eq!(missing_room(&request(100), full), cpu(0));
    }
}
