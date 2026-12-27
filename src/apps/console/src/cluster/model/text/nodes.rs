//! What the Nodes and Node screens say: the nodes, their capacity, their
//! configuration and the defaults for joining nodes.

use std::collections::HashMap;

use canaveral_sdk::types::{
    BucketUsage, Id, Node, NodeBudgets, NodeDefaults, NodeInventoryPlatform, NodeRoles, NodeState,
    NodeTenancy, NodeUsage, ResourceAmounts,
};

use super::{super::format, NO, YES};

pub const LIST: &str = "Nodes";
pub const LOADING: &str = "Loading nodes…";
pub const EMPTY: &str = "No node has joined the installation yet.";
pub const LOADING_NODE: &str = "Loading the node…";
pub const LOADING_USAGE: &str = "Loading the capacity…";
pub const OPEN: &str = "Open";
pub const DETAILS_SECTION: &str = "Details";
pub const REMOVE_SECTION: &str = "Remove from the installation";
pub const NOT_REPORTED: &str = "Not reported";
pub const CAPACITY_SECTION: &str = "Capacity";
pub const CAPACITY_INTRO: &str = "What work has reserved of each budget, and what is free.";
pub const NONE: &str = "None";
pub const NO_LIMIT: &str = "No limit";

/// What a person who is not an operator sees instead of the nodes.
pub fn operator_only() -> Vec<String> {
    vec![
        "Only an operator of the installation can see its nodes.".into(),
        "Ask the operator for what you need.".into(),
    ]
}

/// The name of the button that opens one node, for a screen reader.
pub fn open(name: &str) -> String {
    format!("Open node {name}")
}

pub fn state(state: &NodeState) -> &str {
    match state {
        NodeState::Joining => "Joining",
        NodeState::Active => "Active",
        NodeState::Removed => "Removed",
        // A state that this version does not know, as the API names it.
        other => other.as_str(),
    }
}

/// Names of things by their ID, for a screen that only gets IDs. One that is
/// not known, such as a node removed since, is shown by its ID.
#[derive(Default)]
pub struct Names(HashMap<Id, String>);

impl FromIterator<(Id, String)> for Names {
    fn from_iter<T: IntoIterator<Item = (Id, String)>>(names: T) -> Self {
        Self(names.into_iter().collect())
    }
}

impl Names {
    pub fn of(&self, id: Id) -> String {
        self.0.get(&id).cloned().unwrap_or_else(|| id.to_string())
    }
}

/// The roles of a node, such as "control, virtual machines, containers", or
/// "None".
pub fn roles(roles: &NodeRoles) -> String {
    let host = roles.host.iter().map(|role| match role.as_str() {
        "vm" => "virtual machines",
        "container" => "containers",
        "volume" => "volumes",
        // A role that this version does not know, as the API names it.
        other => other,
    });
    let names: Vec<_> = roles
        .control
        .then_some("control")
        .into_iter()
        .chain(host)
        .collect();
    if names.is_empty() {
        NONE.into()
    } else {
        names.join(", ")
    }
}

/// An architecture, as the API names it, in the words of the other screens.
pub fn architecture(name: &str) -> String {
    match name {
        "aarch64" => "ARM64".into(),
        "x86_64" => "x86-64".into(),
        other => other.into(),
    }
}

/// A node reports every 15 seconds. After this long without a report,
/// something is wrong.
const SILENT_AFTER_SECONDS: u64 = 120;

/// How long the node has been silent, if it should have reported by `now`.
fn silent(node: &Node, now: u64) -> Option<u64> {
    let health = node.inventory.health.as_ref()?;
    let age = now.saturating_sub(health.reported_at);
    (age >= SILENT_AFTER_SECONDS).then_some(age)
}

/// What needs an operator's attention on a node at `now`, the worst first.
pub fn problems(node: &Node, now: u64) -> Vec<String> {
    if node.cluster.state == NodeState::Removed {
        return Vec::new();
    }
    let mut problems = Vec::new();
    if let Some(age) = silent(node, now) {
        problems.push(format!("Not heard from for {}", format::duration(age)));
    } else if node
        .inventory
        .health
        .as_ref()
        .is_some_and(|health| !health.healthy)
    {
        problems.push("Reports that it is unhealthy".into());
    }
    if node.cluster.over_committed {
        problems.push(
            "It holds more work or volumes than its budgets allow, so it takes no new work".into(),
        );
    }
    if node.cluster.placement.fenced {
        problems.push("Fenced, so it takes no work".into());
    }
    if node.cluster.placement.draining {
        problems.push("Draining, so it takes no new work".into());
    }
    problems
}

/// Whether the node is well at `now`, in a few words.
pub fn health(node: &Node, now: u64) -> String {
    let Some(health) = &node.inventory.health else {
        return NOT_REPORTED.into();
    };
    if silent(node, now).is_some() {
        return format!("No report since {}", format::moment(health.reported_at));
    }
    let state = if health.healthy {
        "Healthy"
    } else {
        "Unhealthy"
    };
    let age = format::duration(now.saturating_sub(health.reported_at));
    format!("{state}, reported {age} ago")
}

/// The nodes in the order of the list: those that need attention first, then
/// by name.
pub fn in_order(nodes: &[Node], now: u64) -> Vec<&Node> {
    let mut nodes: Vec<_> = nodes.iter().collect();
    nodes.sort_by_cached_key(|node| (problems(node, now).is_empty(), node.name.to_lowercase()));
    nodes
}

/// What a row of the list says below the node's name.
pub fn row_detail(node: &Node) -> String {
    format!(
        "{} · {} · {}",
        state(&node.cluster.state),
        roles(&node.cluster.roles),
        architecture(&node.inventory.architecture)
    )
}

/// What a screen reader reads for a row of the list.
pub fn row_name(node: &Node, now: u64) -> String {
    let mut parts = vec![node.name.clone()];
    parts.extend(problems(node, now));
    parts.push(row_detail(node));
    parts.join(", ")
}

fn yes_no(value: bool) -> String {
    if value { YES } else { NO }.into()
}

fn platform(platform: &NodeInventoryPlatform) -> &str {
    match platform {
        NodeInventoryPlatform::Macos => "macOS",
        NodeInventoryPlatform::Linux => "Linux",
        other => other.as_str(),
    }
}

fn tenancy(tenancy: &NodeTenancy, organisations: &Names) -> String {
    match tenancy {
        NodeTenancy::Shared(_) => "Every organisation".into(),
        NodeTenancy::Dedicated(dedicated) => {
            format!("Only {}", organisations.of(dedicated.organisation_id))
        }
    }
}

/// Resource amounts in a few words, such as "4 CPUs, 8.0 GiB memory, 100.0
/// GiB disk". GPU memory is named where there is any. The largest amount that
/// the API accepts stands for no limit.
pub fn amounts(amounts: &ResourceAmounts) -> String {
    let sizes = [
        (amounts.memory_bytes, "memory"),
        (amounts.disk_bytes, "disk"),
        (amounts.gpu_memory_bytes, "GPU memory"),
    ];
    let all =
        |value| amounts.cpu_millicores == value && sizes.iter().all(|(size, _)| *size == value);
    if all(0) {
        return NONE.into();
    }
    if all(format::MAX_AMOUNT) {
        return NO_LIMIT.into();
    }
    let cpu = match amounts.cpu_millicores {
        format::MAX_AMOUNT => "any number of CPUs".into(),
        millicores => format::cpu(millicores),
    };
    let sizes = sizes
        .into_iter()
        .filter(|(size, name)| *size > 0 || *name != "GPU memory")
        .map(|(size, name)| match size {
            format::MAX_AMOUNT => format!("any amount of {name}"),
            size => format!("{} {name}", format::bytes(size)),
        });
    std::iter::once(cpu)
        .chain(sizes)
        .collect::<Vec<_>>()
        .join(", ")
}

fn list(items: &[String]) -> String {
    if items.is_empty() {
        NONE.into()
    } else {
        items.join(", ")
    }
}

/// The budgets of a node or of the defaults, one field each.
pub fn budgets(budgets: &NodeBudgets) -> Vec<(&'static str, String)> {
    vec![
        ("Permanent budget", amounts(&budgets.permanent)),
        ("Ephemeral budget", amounts(&budgets.ephemeral)),
        ("Headroom", amounts(&budgets.headroom)),
        (
            "Failover reserve",
            match &budgets.failover_reserve {
                Some(Some(reserve)) => amounts(reserve),
                _ => NONE.into(),
            },
        ),
        (
            "Volume budget",
            budgets
                .volume_bytes
                .map_or_else(|| NONE.into(), format::bytes),
        ),
    ]
}

/// A part of a node's details: its title, and fields with plain labels.
pub struct Part {
    pub id: &'static str,
    pub title: &'static str,
    pub fields: Vec<(&'static str, String)>,
}

/// What a node is and how it is doing, for the top of its screen.
pub fn summary(node: &Node, organisations: &Names, now: u64) -> Vec<(&'static str, String)> {
    let cluster = &node.cluster;
    let inventory = &node.inventory;
    let system = match (&inventory.os_name, &inventory.os_version) {
        (Some(name), Some(version)) => format!("{name} {version}"),
        (Some(name), None) => name.clone(),
        _ => platform(&inventory.platform).into(),
    };
    let mut fields = vec![
        ("Name", node.name.clone()),
        ("State", state(&cluster.state).into()),
        ("Health", health(node, now)),
        ("Runs", roles(&cluster.roles)),
        ("Takes work of", tenancy(&cluster.tenancy, organisations)),
        (
            "System",
            format!("{system}, {}", architecture(&inventory.architecture)),
        ),
        (
            "Processor",
            match inventory.logical_cpus {
                0 => NOT_REPORTED.into(),
                1 => "1 core".into(),
                cores => format!("{cores} cores"),
            },
        ),
        (
            "Memory",
            match inventory.memory_bytes {
                0 => NOT_REPORTED.into(),
                bytes => format::bytes(bytes),
            },
        ),
        (
            "Disk",
            inventory.disk.as_ref().map_or_else(
                || NOT_REPORTED.into(),
                |disk| {
                    format!(
                        "{} free of {}",
                        format::bytes(disk.available_bytes),
                        format::bytes(disk.total_bytes)
                    )
                },
            ),
        ),
    ];
    if let Some(bytes) = inventory.gpu_memory_bytes {
        fields.push(("GPU memory", format::bytes(bytes)));
    }
    fields.push(("Virtualisation", virtualisation(node)));
    fields
}

fn virtualisation(node: &Node) -> String {
    let Some(offered) = &node.inventory.virtualisation else {
        return NOT_REPORTED.into();
    };
    let offered: Vec<String> = [
        (offered.kvm, "KVM"),
        (offered.apple_virtualization, "Apple Virtualization"),
        (offered.nested, "nested"),
        (offered.windows_uefi, "Windows UEFI"),
        (offered.windows_vtpm, "Windows vTPM"),
    ]
    .into_iter()
    .filter(|(offered, _)| *offered == Some(true))
    .map(|(_, name)| name.to_owned())
    .collect();
    list(&offered)
}

/// The rest of a node's fields, in parts, from what decides where work goes
/// to what only a fault needs.
pub fn parts(node: &Node, nodes: &Names) -> [Part; 3] {
    let cluster = &node.cluster;
    let identity = &cluster.identity;
    let mut work = budgets(&cluster.budgets);
    work.extend([
        ("Reservation limit", cluster.reservation_limit.to_string()),
        ("Over-committed", yes_no(cluster.over_committed)),
        ("Draining", yes_no(cluster.placement.draining)),
        ("Fenced", yes_no(cluster.placement.fenced)),
    ]);
    let keys = vec![
        ("Endpoints", list(&identity.endpoints)),
        ("Mesh public key", identity.mesh_public_key.clone()),
        (
            "Certificate fingerprint",
            identity
                .certificate_fingerprint
                .clone()
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            "Certificate issuer",
            match &identity.certificate_issuer {
                Some(Some(issuer)) => format!(
                    "{}, authority {}",
                    nodes.of(issuer.node_id),
                    issuer.ca_fingerprint
                ),
                _ => NONE.into(),
            },
        ),
        (
            "Enrolment public key",
            identity
                .enrolment_public_key
                .clone()
                .unwrap_or_else(|| NONE.into()),
        ),
        (
            "Control authority",
            cluster
                .control_ca
                .as_ref()
                .map_or_else(|| NONE.into(), |ca| ca.fingerprint.clone()),
        ),
        ("Identity revision", identity.revision.to_string()),
    ];
    let record = vec![
        ("Node ID", node.id.to_string()),
        ("Joined", format::moment(cluster.joined_at)),
        ("Changed", format::moment(cluster.updated_at)),
        (
            "Inventory reported",
            format::moment(node.inventory.reported_at),
        ),
        (
            "Control set confirmed",
            cluster.control_set_confirmation.as_ref().map_or_else(
                || "Never".into(),
                |confirmation| format!("Entry {}, term {}", confirmation.index, confirmation.term),
            ),
        ),
        ("Version", node.version.to_string()),
        ("Incarnation", cluster.incarnation.to_string()),
        ("Ledger revision", cluster.ledger_revision.to_string()),
    ];
    [
        Part {
            id: "work",
            title: "Budgets and placement",
            fields: work,
        },
        Part {
            id: "identity",
            title: "Network and certificates",
            fields: keys,
        },
        Part {
            id: "record",
            title: "Record",
            fields: record,
        },
    ]
}

/// One resource of a bucket: what is reserved of the budget, and what is
/// free.
fn use_of(reserved: String, configured: String, free: String) -> String {
    format!("{reserved} reserved of {configured}, {free} free")
}

fn bucket(prefix: Bucket, usage: &BucketUsage) -> [(&'static str, String); 4] {
    let (configured, reserved, free) = (&usage.configured, &usage.reserved, &usage.free);
    let labels = match prefix {
        Bucket::Permanent => [
            "Permanent CPU",
            "Permanent memory",
            "Permanent disk",
            "Permanent GPU memory",
        ],
        Bucket::Ephemeral => [
            "Ephemeral CPU",
            "Ephemeral memory",
            "Ephemeral disk",
            "Ephemeral GPU memory",
        ],
    };
    [
        (
            labels[0],
            use_of(
                format::cpu(reserved.cpu_millicores),
                format::cpu(configured.cpu_millicores),
                format::cpu(free.cpu_millicores),
            ),
        ),
        (
            labels[1],
            use_of(
                format::bytes(reserved.memory_bytes),
                format::bytes(configured.memory_bytes),
                format::bytes(free.memory_bytes),
            ),
        ),
        (
            labels[2],
            use_of(
                format::bytes(reserved.disk_bytes),
                format::bytes(configured.disk_bytes),
                format::bytes(free.disk_bytes),
            ),
        ),
        (
            labels[3],
            use_of(
                format::bytes(reserved.gpu_memory_bytes),
                format::bytes(configured.gpu_memory_bytes),
                format::bytes(free.gpu_memory_bytes),
            ),
        ),
    ]
}

enum Bucket {
    Permanent,
    Ephemeral,
}

/// A node's capacity: each budget beside its use, then the headroom. GPU
/// memory is left out where a budget has none and nothing holds any.
pub fn usage(usage: &NodeUsage) -> Vec<(&'static str, String)> {
    let mut fields = Vec::new();
    for (kind, bucket_usage) in [
        (Bucket::Permanent, &usage.permanent),
        (Bucket::Ephemeral, &usage.ephemeral),
    ] {
        let mut rows = Vec::from(bucket(kind, bucket_usage));
        if bucket_usage.configured.gpu_memory_bytes == 0
            && bucket_usage.reserved.gpu_memory_bytes == 0
        {
            rows.pop();
        }
        fields.extend(rows);
    }
    fields.push(("Headroom", amounts(&usage.headroom)));
    fields.push(("Ledger revision", usage.ledger_revision.to_string()));
    fields
}

// Changing a node.
pub const EDIT: &str = "Edit";
pub const EDIT_TITLE: &str = "Edit the node";
pub const EDIT_INTRO: &str = "Change the name, the roles or the budgets. A role or budget that work still uses cannot be taken away.";
pub const NAME: &str = "Node name";
pub const ROLES: &str = "Roles: control and host roles, separated by commas";
pub const PERMANENT: &str = "Permanent budget: CPU millicores, memory, disk, GPU memory";
pub const EPHEMERAL: &str = "Ephemeral budget: CPU millicores, memory, disk, GPU memory";
pub const HEADROOM: &str = "Headroom: CPU millicores, memory, disk, GPU memory";
pub const SAVE: &str = "Save";

pub const ROTATE: &str = "Rotate identity";
pub const ROTATE_TITLE: &str = "Rotate the node's identity";
pub const ROTATE_INTRO: &str = "This replaces the node's public mesh key and endpoints. Other nodes then trust only the new key, so give the node its new key first.";
pub const MESH_KEY: &str = "New mesh public key";
pub const ENDPOINTS: &str = "Endpoints, separated by commas";
pub const ROTATE_SUBMIT: &str = "Rotate";

pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove the node";
pub const REMOVE_INTRO: &str = "The node leaves the installation and must join again to come back. The installation refuses while work is reserved on it.";
pub const FORCE_REMOVE: &str = "Remove with reservations";
pub const FORCE_REMOVE_TITLE: &str = "Remove the node with its reservations";
pub const FORCE_REMOVE_INTRO: &str = "The node leaves the installation even though work is reserved on it. The reservations stay recorded until they are released.";

// The defaults for joining nodes.
pub const DEFAULTS_SECTION: &str = "Defaults for joining nodes";
pub const DEFAULTS_INTRO: &str =
    "A node that joins gets these roles and budgets, unless its join token names roles.";
pub const LOADING_DEFAULTS: &str = "Loading the defaults…";
pub const CHANGE_DEFAULTS: &str = "Change defaults";
pub const DEFAULTS_TITLE: &str = "Change the defaults for joining nodes";
pub const DEFAULTS_DIALOG_INTRO: &str =
    "Nodes that join from now on get these. Nodes that have joined keep their own.";

/// Every field of the defaults, with a plain label.
pub fn defaults(defaults: &NodeDefaults) -> Vec<(&'static str, String)> {
    let mut fields = vec![("Roles", roles(&defaults.roles))];
    fields.extend(budgets(&defaults.budgets));
    fields.push(("Version", defaults.version.to_string()));
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_is_written_with_units() {
        let amounts = |cpu, bytes| ResourceAmounts {
            cpu_millicores: cpu,
            memory_bytes: bytes,
            disk_bytes: bytes * 10,
            gpu_memory_bytes: 0,
        };
        let read = NodeUsage {
            permanent: BucketUsage {
                configured: amounts(4000, 8 << 30),
                reserved: amounts(1500, 2 << 30),
                free: amounts(2500, 6 << 30),
            },
            ephemeral: BucketUsage {
                configured: amounts(2000, 4 << 30),
                reserved: amounts(0, 0),
                free: amounts(2000, 4 << 30),
            },
            headroom: amounts(500, 1 << 30),
            ledger_revision: 7,
        };
        let fields = usage(&read);
        assert_eq!(
            fields[0],
            (
                "Permanent CPU",
                "1.5 CPUs reserved of 4 CPUs, 2.5 CPUs free".into()
            )
        );
        assert_eq!(
            fields[1],
            (
                "Permanent memory",
                "2.0 GiB reserved of 8.0 GiB, 6.0 GiB free".into()
            )
        );
        assert_eq!(
            fields[4],
            (
                "Ephemeral memory",
                "0 bytes reserved of 4.0 GiB, 4.0 GiB free".into()
            )
        );
        assert_eq!(
            fields[6],
            ("Headroom", "0.5 CPUs, 1.0 GiB memory, 10.0 GiB disk".into())
        );
        assert_eq!(fields[7], ("Ledger revision", "7".into()));
    }

    const NOW: u64 = 1_800_000_000;

    fn node(name: &str) -> Node {
        let amounts = serde_json::json!({
            "cpuMillicores": 1000, "memoryBytes": 1, "diskBytes": 1, "gpuMemoryBytes": 0,
        });
        serde_json::from_value(serde_json::json!({
            "id": "4d000000-0000-4000-8000-000000000001", "name": name, "createdAt": 1,
            "version": 1,
            "inventory": {
                "architecture": "aarch64", "platform": "linux", "logicalCpus": 4,
                "memoryBytes": 0, "reportedAt": NOW,
                "health": { "healthy": true, "reportedAt": NOW - 12 },
            },
            "cluster": {
                "budgets": { "permanent": amounts, "ephemeral": amounts, "headroom": amounts },
                "controlCa": null,
                "identity": { "certificateFingerprint": null, "endpoints": [],
                              "meshPublicKey": "key", "revision": 1 },
                "incarnation": 1, "joinedAt": 1, "ledgerRevision": 1, "overCommitted": false,
                "placement": { "draining": false, "fenced": false }, "reservationLimit": 1,
                "roles": { "control": false, "host": ["container", "volume"] },
                "state": "active", "updatedAt": 1,
                "tenancy": { "kind": "dedicated",
                             "organisationId": "7e000000-0000-4000-8000-000000000001" },
            },
        }))
        .unwrap()
    }

    #[test]
    fn a_node_that_stops_reporting_is_not_healthy() {
        let mut node = node("one");
        assert_eq!(health(&node, NOW), "Healthy, reported 12 seconds ago");
        assert_eq!(problems(&node, NOW), Vec::<String>::new());
        // It said it was well the last time, which no longer says anything.
        assert_eq!(problems(&node, NOW + 3_600), ["Not heard from for 1 hour"]);
        assert_eq!(
            health(&node, NOW + 3_600),
            "No report since 15 January 2027, 07:59 UTC"
        );
        node.inventory.health.as_mut().unwrap().healthy = false;
        assert_eq!(problems(&node, NOW), ["Reports that it is unhealthy"]);
        // A removed node owes no report.
        node.cluster.state = NodeState::Removed;
        assert_eq!(problems(&node, NOW), Vec::<String>::new());
    }

    #[test]
    fn nodes_that_need_attention_come_first() {
        let mut full = node("zeta");
        full.cluster.over_committed = true;
        let nodes = [node("beta"), full, node("Alpha")];
        let names: Vec<_> = in_order(&nodes, NOW)
            .iter()
            .map(|node| node.name.as_str())
            .collect();
        assert_eq!(names, ["zeta", "Alpha", "beta"]);
        assert_eq!(
            row_name(&nodes[1], NOW),
            "zeta, It holds more work or volumes than its budgets allow, so it takes no new work, \
             Active · containers, volumes · ARM64"
        );
    }

    #[test]
    fn what_a_node_did_not_report_is_not_a_zero() {
        let organisation = "7e000000-0000-4000-8000-000000000001".parse().unwrap();
        let names = Names::from_iter([(organisation, "Example Lab".to_owned())]);
        let fields = summary(&node("one"), &names, NOW);
        for expected in [
            ("Memory", NOT_REPORTED),
            ("Takes work of", "Only Example Lab"),
            ("System", "Linux, ARM64"),
        ] {
            assert!(
                fields
                    .iter()
                    .any(|(name, value)| (*name, value.as_str()) == expected),
                "lacks {expected:?}: {fields:?}"
            );
        }
    }

    #[test]
    fn the_largest_amount_means_no_limit() {
        let max = format::MAX_AMOUNT;
        let mut limit = ResourceAmounts {
            cpu_millicores: max,
            memory_bytes: max,
            disk_bytes: max,
            gpu_memory_bytes: max,
        };
        assert_eq!(amounts(&limit), NO_LIMIT);
        limit.memory_bytes = 1 << 30;
        limit.gpu_memory_bytes = 0;
        assert_eq!(
            amounts(&limit),
            "any number of CPUs, 1.0 GiB memory, any amount of disk"
        );
    }
}
