//! What the Nodes and Node screens say: the nodes, their capacity, their
//! configuration and the defaults for joining nodes.

use std::{borrow::Cow, collections::HashMap};

use canaveral_sdk::types::{
    BucketUsage, Id, Node, NodeBudgets, NodeDefaults, NodeInventoryPlatform, NodeRoles,
    NodeRuntime, NodeState, NodeSystem, NodeSystemReceipt, NodeSystemReceiptOutcome,
    NodeSystemReport, NodeSystemState, NodeTenancy, NodeUsage, ResourceAmounts,
};

use super::{
    super::{errors::Wording, format},
    NO, YES,
};

pub const LOADING_NODE: &str = "Loading the machine…";
pub const LOADING_USAGE: &str = "Loading the room…";
pub const DETAILS_SECTION: &str = "Details";
pub const CAPACITY_SECTION: &str = "Room";
pub const CAPACITY_INTRO: &str =
    "Each budget beside what is reserved in it and what is free, at one revision of the ledger.";
pub const NONE: &str = "None";
pub const NO_LIMIT: &str = "No limit";

pub const LOADING_RUNTIMES: &str = "Loading the runtimes…";
pub const RUNTIMES: &str = "Optional runtimes";
pub const RUNTIMES_INTRO: &str = "What this machine has besides its system, to run containers or virtual machines. Each is downloaded only when you choose it.";
pub const CHOOSE_RUNTIMES: &str = "Choose runtimes";
pub const CHOOSE_RUNTIMES_INTRO: &str = "The machine downloads what you choose, and usually restarts by itself. What runs on it stops, so empty the machine first. It only lets a runtime go when it is empty.";

/// What a person calls a runtime.
pub fn runtime_name(runtime: &NodeRuntime) -> &str {
    runtime.title.as_deref().unwrap_or(&runtime.id)
}

pub fn runtime_state(runtime: &NodeRuntime) -> String {
    let text = match (runtime.state.as_str(), &runtime.unavailable) {
        (_, Some(_)) => "Not available",
        ("available", _) if runtime.chosen => "Chosen, not downloaded yet",
        ("available", _) => "Not chosen",
        ("chosen", _) => "Starts with the next restart",
        ("active", _) if !runtime.chosen => "Works until the next restart",
        ("active", _) => "Works",
        ("failed", _) => "Does not work",
        // A state that this version does not know, as the API names it.
        (other, _) => other,
    };
    text.into()
}

/// Why a machine cannot have or use a runtime, as the machine says it. What it
/// lacks comes first, because that can be why the runtime does not work.
pub fn runtime_why(runtime: &NodeRuntime) -> Option<String> {
    let both = [&runtime.unavailable, &runtime.reason];
    let both: Vec<&str> = both.into_iter().flatten().map(String::as_str).collect();
    (!both.is_empty()).then(|| both.join(" "))
}

pub fn no_runtimes(system: &NodeSystemReport) -> &'static str {
    let track = system.updates.as_ref().and_then(|it| it.track.as_ref());
    match track {
        Some(_) => {
            "The machine has found no runtimes that it can have. It looks again when it looks for an update."
        }
        None => {
            "This machine follows no track, so it does not know what it can have. Choose one with canaveral node update-settings."
        }
    }
}

/// Why nothing can be chosen now.
pub fn cannot_choose(report: &NodeSystem) -> Option<&'static str> {
    if report.state != NodeSystemState::Current {
        return Some("The machine has not reported for a while.");
    }
    let restarting = report.system.as_ref().is_some_and(|it| it.restarting);
    restarting.then_some("The machine is about to restart.")
}

const LOOK_FIRST: &str = "Look at the machine before you choose again.";

/// What became of a choice. The machine or the installation says why it was
/// refused. When nobody knows, a second one could do it twice, so the list has to
/// say what became of it.
pub fn runtimes_chosen(answer: &serde_json::Value) -> Result<String, Wording> {
    use NodeSystemReceiptOutcome::*;
    let Ok(receipt) = serde_json::from_value::<NodeSystemReceipt>(answer.clone()) else {
        return Ok(format!("The answer could not be read. {LOOK_FIRST}"));
    };
    let then = match receipt.outcome {
        Accepted => return Ok(
            "The machine fetches what it does not have yet. The choice counts from its next start."
                .into(),
        ),
        Unsuitable | Unsupported => "Nothing was changed.",
        InUse => "Nothing was changed. Try again after that.",
        Changed => "Close this, and look at the machine again.",
        Busy | Refused | Undelivered => "Try again later.",
        _ => return Ok(format!("{} {LOOK_FIRST}", receipt.message.as_str())),
    };
    Err(Wording {
        field: None,
        what: receipt.message.into(),
        then: then.into(),
    })
}

/// What a person who is not an operator sees instead of the nodes.
pub fn operator_only() -> Vec<String> {
    vec![
        "Only an operator of the installation can see its machines.".into(),
        "Ask the operator for what you need.".into(),
    ]
}

pub fn state(state: &NodeState) -> &str {
    match state {
        NodeState::Joining => "Joining",
        NodeState::Active => "Active",
        NodeState::Removed => "Removed",
        // A state that this version does not know, as the API names it.
        other @ NodeState::Unknown(_) => other.as_str(),
    }
}

/// The names of machines by their ID, for a record that has only IDs. One
/// that is not known, such as a machine removed since, is shown by its ID.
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

/// The roles of a node, such as "control, vm, container", or "None".
pub fn roles(roles: &NodeRoles) -> String {
    let entry = super::super::forms::roles_entry(roles);
    if entry.is_empty() { NONE.into() } else { entry }
}

fn yes_no(value: bool) -> String {
    if value { YES } else { NO }.into()
}

fn platform(platform: &NodeInventoryPlatform) -> &str {
    match platform {
        NodeInventoryPlatform::Macos => "macOS",
        NodeInventoryPlatform::Linux => "Linux",
        other @ NodeInventoryPlatform::Unknown(_) => other.as_str(),
    }
}

fn tenancy(tenancy: &NodeTenancy) -> String {
    match tenancy {
        NodeTenancy::Shared(_) => "Shared by every organisation".into(),
        NodeTenancy::Dedicated(dedicated) => {
            format!("Dedicated to organisation {}", dedicated.organisation_id)
        }
    }
}

/// Resource amounts in a few words, such as "4 CPUs, 8 GB memory, 100
/// GB disk, 0 bytes GPU memory". The largest amount that the API accepts
/// stands for no limit.
pub fn amounts(amounts: &ResourceAmounts) -> String {
    let sizes = [
        (amounts.memory_bytes, "memory"),
        (amounts.disk_bytes, "disk"),
        (amounts.gpu_memory_bytes, "GPU memory"),
    ];
    let unlimited = |amount: &u64| *amount == format::MAX_AMOUNT;
    if unlimited(&amounts.cpu_millicores) && sizes.iter().all(|(size, _)| unlimited(size)) {
        return NO_LIMIT.into();
    }
    let cpu = match amounts.cpu_millicores {
        format::MAX_AMOUNT => "any number of CPUs".into(),
        millicores => format::cpu(millicores),
    };
    let sizes = sizes.map(|(size, name)| match size {
        format::MAX_AMOUNT => format!("any amount of {name}"),
        size => format!("{} {name}", format::bytes(size)),
    });
    format!("{cpu}, {}", sizes.join(", "))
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

fn system(node: &Node) -> String {
    let inventory = &node.inventory;
    match (&inventory.os_name, &inventory.os_version) {
        (Some(name), Some(version)) => format!("{name} {version}"),
        (Some(name), None) => name.clone(),
        _ => platform(&inventory.platform).into(),
    }
}

/// What most people want to know of a node. [`fields`] has the rest.
pub fn facts(node: &Node) -> Vec<(&'static str, String)> {
    vec![
        ("System", system(node)),
        ("Processor", processor(&node.inventory.architecture)),
        ("Used by", used_by(&node.cluster.tenancy)),
        ("Joined", format::date(node.cluster.joined_at)),
    ]
}

/// The kind of processor, which decides what images run there.
pub fn processor(architecture: &str) -> String {
    match architecture {
        "x86_64" | "amd64" => "Intel or AMD, 64-bit".into(),
        "aarch64" | "arm64" => "ARM, 64-bit".into(),
        other => other.into(),
    }
}

fn used_by(tenancy: &NodeTenancy) -> String {
    match tenancy {
        NodeTenancy::Shared(_) => "Every organisation".into(),
        NodeTenancy::Dedicated(_) => "One organisation only".into(),
    }
}

/// Every field of a node, with a plain label, in the order shown.
pub fn fields(node: &Node) -> Vec<(&'static str, String)> {
    let cluster = &node.cluster;
    let inventory = &node.inventory;
    let identity = &cluster.identity;
    let mut fields = vec![
        ("Name", node.name.clone()),
        ("Machine ID", node.id.to_string()),
        ("State", state(&cluster.state).into()),
        ("Roles", roles(&cluster.roles)),
        ("Tenancy", tenancy(&cluster.tenancy)),
        ("Architecture", inventory.architecture.clone()),
        ("Platform", platform(&inventory.platform).into()),
        (
            "Operating system",
            match (&inventory.os_name, &inventory.os_version) {
                (Some(name), Some(version)) => format!("{name} {version}"),
                (Some(name), None) => name.clone(),
                _ => "Not reported".into(),
            },
        ),
        ("Logical CPUs", inventory.logical_cpus.to_string()),
        ("Memory", format::bytes(inventory.memory_bytes)),
        (
            "Disk",
            inventory.disk.as_ref().map_or_else(
                || "Not reported".into(),
                |disk| {
                    format!(
                        "{} free of {}",
                        format::bytes(disk.available_bytes),
                        format::bytes(disk.total_bytes)
                    )
                },
            ),
        ),
        (
            "GPU memory",
            inventory
                .gpu_memory_bytes
                .map_or_else(|| "Not reported".into(), format::bytes),
        ),
        (
            "Health",
            inventory.health.as_ref().map_or_else(
                || "Not reported".into(),
                |health| {
                    format!(
                        "{} on {}",
                        if health.healthy {
                            "Healthy"
                        } else {
                            "Unhealthy"
                        },
                        format::date(health.reported_at)
                    )
                },
            ),
        ),
        (
            "Virtualisation",
            inventory.virtualisation.as_ref().map_or_else(
                || "Not reported".into(),
                |virtualisation| {
                    let offered: Vec<String> = [
                        (virtualisation.kvm, "KVM"),
                        (virtualisation.apple_virtualization, "Apple Virtualization"),
                        (virtualisation.nested, "nested"),
                        (virtualisation.windows_uefi, "Windows UEFI"),
                        (virtualisation.windows_vtpm, "Windows vTPM"),
                    ]
                    .into_iter()
                    .filter(|(offered, _)| *offered == Some(true))
                    .map(|(_, name)| name.to_owned())
                    .collect();
                    list(&offered)
                },
            ),
        ),
        ("Inventory reported", format::date(inventory.reported_at)),
        ("Draining", yes_no(cluster.placement.draining)),
        ("Fenced", yes_no(cluster.placement.fenced)),
        ("Over-committed", yes_no(cluster.over_committed)),
        ("Reservation limit", cluster.reservation_limit.to_string()),
    ];
    fields.extend(budgets(&cluster.budgets));
    fields.extend([
        ("Mesh public key", identity.mesh_public_key.clone()),
        ("Endpoints", list(&identity.endpoints)),
        ("Identity revision", identity.revision.to_string()),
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
                Some(Some(issuer)) => {
                    format!(
                        "Machine {}, authority {}",
                        issuer.node_id, issuer.ca_fingerprint
                    )
                }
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
        (
            "Control set confirmed",
            cluster.control_set_confirmation.as_ref().map_or_else(
                || "Never".into(),
                |confirmation| format!("Entry {}, term {}", confirmation.index, confirmation.term),
            ),
        ),
        ("Joined", format::date(cluster.joined_at)),
        ("Created", format::date(node.created_at)),
        ("Updated", format::date(cluster.updated_at)),
        ("Version", node.version.to_string()),
        ("Incarnation", cluster.incarnation.to_string()),
        ("Ledger revision", cluster.ledger_revision.to_string()),
    ]);
    fields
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

/// A node's capacity: each budget beside its use, then the headroom.
pub fn usage(usage: &NodeUsage) -> Vec<(&'static str, String)> {
    let mut fields: Vec<_> = bucket(Bucket::Permanent, &usage.permanent).into();
    fields.extend(bucket(Bucket::Ephemeral, &usage.ephemeral));
    fields.push(("Headroom", amounts(&usage.headroom)));
    fields.push(("Ledger revision", usage.ledger_revision.to_string()));
    fields
}

// Changing a node.
pub const EDIT: &str = "Edit";
pub const EDIT_TITLE: &str = "Edit the machine";
pub const EDIT_INTRO: &str = "Change the name, the roles or the room for work. A role or room that work still uses cannot be taken away.";
pub const NAME: &str = "Name of the machine";
pub const ROLES: &str = "Roles: control and host roles, separated by commas";
pub const PERMANENT: &str = "Room for permanent work";
pub const EPHEMERAL: &str = "Room for temporary work";
pub const HEADROOM: &str = "Headroom";
pub const SAVE: &str = "Save";

pub const ROTATE: &str = "Rotate identity";
pub const ROTATE_TITLE: &str = "Rotate the machine's identity";
pub const ROTATE_INTRO: &str = "This replaces the machine's public mesh key and endpoints. Other machines then trust only the new key, so give the machine its new key first.";
pub const MESH_KEY: &str = "New mesh public key";
pub const ENDPOINTS: &str = "Endpoints, separated by commas";
pub const ROTATE_SUBMIT: &str = "Rotate";

/// Which machine a dialog is about.
pub fn about(node: &Node) -> String {
    format!("Machine: {}", node.name)
}

pub const EMPTY: &str = "Empty this machine";
pub const EMPTY_INTRO: &str =
    "Nothing new starts here. An app moves once another machine has room for it.";
pub const MOVES: &str = "Moves without stopping";
/// Its copy here does not wait until one on another machine is healthy.
pub const MOVES_UNWELL: &str = "May stop, because it is not healthy now";
pub const STOPS: &str = "Stops, because its data is here";
pub const RESTARTS: &str = "Stops until another machine has room for it";
pub const VMS_STOP: &str =
    "Virtual machines here stop at once. To start again, they need room on another machine.";
pub const VMS_WITH_DISKS_STOP: &str = "Virtual machines here stop at once. One with a disk here starts again only when this machine is used again. Others need room on another machine.";
/// Taking an address away is final and emptying a machine is not, so it keeps
/// those it has.
pub const ADDRESSES_STAY: &str =
    "Public addresses on this machine keep working until you turn it off.";
pub const USE_AGAIN: &str = "Use this machine again";
pub const USE_AGAIN_INTRO: &str = "New work can come here again. What stopped here starts again.";
/// The installation did not say that it empties the machine. It never does
/// while it can have protected virtual machines that not every control node can
/// move.
pub const EMPTY_UNAVAILABLE: Wording = Wording {
    field: None,
    what: Cow::Borrowed("The installation did not confirm this."),
    then: Cow::Borrowed(
        "Try again. If you use protected virtual machines, first update every machine that runs the cluster.",
    ),
};
/// An earlier version empties only machines that have nothing but virtual
/// machines.
pub const EMPTY_NEEDS_UPDATE: Wording = Wording {
    field: None,
    what: Cow::Borrowed("This installation cannot empty a machine with apps yet."),
    then: Cow::Borrowed("Update the installation, then try again."),
};
pub const REMOVE: &str = "Remove";
pub const REMOVE_TITLE: &str = "Remove the machine";
pub const REMOVE_INTRO: &str = "Empty the machine before removing it.";
pub const REMOVE_LOST: &str =
    "The machine leaves the installation and must join again to come back.";
pub const REMOVE_KEPT: &str = "The other machines and their work stay.";
pub const FORCE_REMOVE: &str = "Remove with reservations";
pub const FORCE_REMOVE_TITLE: &str = "Remove the machine with its reservations";
pub const FORCE_REMOVE_INTRO: &str =
    "The machine can join again once its reservations and outdated volume copies are cleared.";
pub const FORCE_REMOVE_LOST: &str = "The machine leaves. Its apps lose permission to run and stop within minutes. The installation cannot confirm they stopped.";
pub const FORCE_REMOVE_KEPT: &str =
    "Reservations stay recorded until released. Volume copies on the machine count as outdated.";

// The defaults for joining nodes.
pub const DEFAULTS_SECTION: &str = "Defaults for joining machines";
pub const DEFAULTS_INTRO: &str =
    "A machine that joins gets these roles and this room, unless its join token names roles.";
pub const LOADING_DEFAULTS: &str = "Loading the defaults…";
pub const CHANGE_DEFAULTS: &str = "Change defaults";
pub const DEFAULTS_TITLE: &str = "Change the defaults for joining machines";
pub const DEFAULTS_DIALOG_INTRO: &str =
    "Machines that join from now on get these. Machines that have joined keep their own.";

/// The defaults that describe the machine as a whole.
pub fn defaults(defaults: &NodeDefaults) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("Roles", roles(&defaults.roles)),
        ("Version", defaults.version.to_string()),
    ];
    fields.extend(budget_totals(&defaults.budgets));
    fields
}

pub fn budget_totals(budgets: &NodeBudgets) -> Vec<(&'static str, String)> {
    let mut fields = vec![(
        "Volume budget",
        budgets.volume_bytes.map_or_else(
            || NONE.into(),
            |amount| budget_amount(amount, format::bytes),
        ),
    )];
    if !matches!(budgets.failover_reserve, Some(Some(_))) {
        fields.push(("Failover reserve", NONE.into()));
    }
    fields
}

fn budget_amount(amount: u64, display: fn(u64) -> String) -> String {
    match amount {
        0 => NONE.into(),
        format::MAX_AMOUNT => NO_LIMIT.into(),
        amount => display(amount),
    }
}

fn budget_rows(amounts: &ResourceAmounts) -> [(&'static str, String); 4] {
    [
        (
            "Processor",
            budget_amount(amounts.cpu_millicores, format::cpu),
        ),
        ("Memory", budget_amount(amounts.memory_bytes, format::bytes)),
        ("Disk", budget_amount(amounts.disk_bytes, format::bytes)),
        (
            "GPU memory",
            budget_amount(amounts.gpu_memory_bytes, format::bytes),
        ),
    ]
}

/// Each kind of room a machine keeps, with one row per amount.
pub fn default_budgets(budgets: &NodeBudgets) -> Vec<(&'static str, [(&'static str, String); 4])> {
    let mut groups = vec![
        ("Permanent budget", budget_rows(&budgets.permanent)),
        ("Ephemeral budget", budget_rows(&budgets.ephemeral)),
        ("Headroom", budget_rows(&budgets.headroom)),
    ];
    if let Some(Some(reserve)) = &budgets.failover_reserve {
        groups.push(("Failover reserve", budget_rows(reserve)));
    }
    groups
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
                "2 GB reserved of 8 GB, 6 GB free".into()
            )
        );
        assert_eq!(
            fields[5],
            (
                "Ephemeral memory",
                "0 bytes reserved of 4 GB, 4 GB free".into()
            )
        );
        assert_eq!(
            fields[8],
            (
                "Headroom",
                "0.5 CPU, 1 GB memory, 10 GB disk, 0 bytes GPU memory".into()
            )
        );
        assert_eq!(fields[9], ("Ledger revision", "7".into()));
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
        assert_eq!(
            amounts(&limit),
            "any number of CPUs, 1 GB memory, any amount of disk, any amount of GPU memory"
        );
    }
}
