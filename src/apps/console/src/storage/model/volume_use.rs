//! How a service gets a volume: which ones it can have, on which machine a new
//! one goes, and the checks of the forms.
//!
//! A volume is on one machine and has one writer. So the service has one copy,
//! which runs where its volumes are, and all of them are on the same machine:
//! with volumes on two machines it would never start again.

use canaveral_sdk::types::{
    HostRoleV1, Id, Node, NodeInventoryPlatform, NodeState, NodeTenancy, ServiceResource,
    VmResource, VolumeCondition, VolumePlacement, VolumeResource, VolumeState,
};

use super::{
    errors::{self, Wording},
    services,
};

/// What the contract takes in one container.
pub const PER_CONTAINER: usize = 8;
pub const GB: u64 = 1 << 30;
/// The largest volume that the contract takes.
pub const LARGEST: u64 = 1 << 40;
/// The longest name of a folder in the contract, after its slash.
const FOLDER_MAX: usize = 63;
/// The folders of the system in a container, which the contract keeps free.
const SYSTEM: [&str; 19] = [
    "bin",
    "boot",
    "dev",
    "etc",
    "home",
    "lib",
    "lib32",
    "lib64",
    "libx32",
    "lost-found",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "sys",
    "tmp",
    "usr",
    "var",
];

/// Where the volumes of a service have to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// It has a volume there already.
    On(Id),
    /// It has none, so it goes where its first volume is.
    Free,
    /// It has one, and the API does not say on which machine.
    Unknown,
}

pub fn home(service: &ServiceResource, volumes: &[VolumeResource]) -> Home {
    let containers = service.spec.workload.config.containers.iter();
    let mut used = containers.flat_map(|container| &container.volumes);
    let Some(first) = used.next() else {
        return Home::Free;
    };
    let volume = volumes.iter().find(|volume| volume.id == first.id);
    volume.and_then(machine).map_or(Home::Unknown, Home::On)
}

/// The machine a volume was put on, where the API says so.
pub fn machine(volume: &VolumeResource) -> Option<Id> {
    match &volume.spec.placement {
        VolumePlacement::Local(local) => Some(local.node_id),
        _ => None,
    }
}

/// Whether a service can have a volume: only one copy of it can write.
pub fn takes(service: &ServiceResource) -> bool {
    service.spec.workload.config.replicas <= 1
}

/// The machine for a new volume of a service, or `None` when somebody has to
/// choose it: where its other volumes are, or else where it runs.
pub fn place(
    service: &ServiceResource,
    volumes: &[VolumeResource],
    nodes: &[Node],
) -> Result<Option<Id>, Wording> {
    match home(service, volumes) {
        Home::On(node) => Ok(Some(node)),
        Home::Unknown => Err(errors::VOLUME_HOME_UNKNOWN),
        Home::Free => {
            let runs = runs_on(service);
            // Only an operator reads the machines, and knows better.
            let known = nodes.iter().find(|node| Some(node.id) == runs);
            Ok(runs.filter(|_| known.is_none_or(holds)))
        }
    }
}

/// The machine that a service runs on, where the API says so.
fn runs_on(service: &ServiceResource) -> Option<Id> {
    let copies = services::copies(service);
    copies.iter().find_map(|copy| copy.node)
}

/// Whether a machine gets anything new for this role now.
fn open(node: &Node, role: &HostRoleV1) -> bool {
    let cluster = &node.cluster;
    cluster.state == NodeState::Active
        && cluster.roles.host.contains(role)
        && !cluster.placement.draining
        && !cluster.placement.fenced
}

/// Whether a machine can get a new volume now.
pub fn holds(node: &Node) -> bool {
    open(node, &HostRoleV1::Volume)
}

/// Whether a service that runs elsewhere, or nowhere, can run on a machine. On
/// one that refuses it, it would never start. These are the rules of the API.
pub fn suits(node: &Node, service: &ServiceResource) -> bool {
    let ours = matches!(&node.cluster.tenancy, NodeTenancy::Dedicated(one)
        if one.organisation_id == service.project.organisation_id);
    ours && open(node, &HostRoleV1::Container)
        && node.inventory.platform == NodeInventoryPlatform::Linux
        && node.inventory.architecture == service.spec.workload.config.architecture.as_str()
        && node.cluster.identity.enrolment_public_key.is_some()
}

/// Whether a volume can be given away: its machine has made it, and nothing
/// else has it.
pub fn ready(volume: &VolumeResource) -> bool {
    use VolumeCondition::*;
    let seen = volume.observed.as_ref();
    let made = seen.is_some_and(|seen| {
        !seen.attached
            && seen
                .size_bytes
                .is_some_and(|size| size == volume.spec.size_bytes)
    });
    // One condition that this Console does not know is no reason to refuse. Nor
    // is little space: it was measured while something used the volume, and
    // only a service that has it again can free some.
    let waits = volume
        .conditions
        .iter()
        .any(|one| !matches!(one, NearlyFull | Unknown(_)));
    volume.state == VolumeState::Desired && made && !waits
}

/// A volume that a service can have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub id: Id,
    pub name: String,
    pub size: u64,
    pub machine: Option<Id>,
}

impl Offer {
    pub fn of(volume: &VolumeResource) -> Self {
        Self {
            id: volume.id,
            name: volume.spec.name.clone(),
            size: volume.spec.size_bytes,
            machine: machine(volume),
        }
    }
}

/// What decides which volumes a service can have: everything of its project
/// that has volumes, also what is being removed, and the machines, for whoever
/// may see them.
#[derive(Clone, Copy)]
pub struct Around<'a> {
    pub volumes: &'a [VolumeResource],
    pub services: &'a [ServiceResource],
    pub vms: &'a [VmResource],
    pub nodes: &'a [Node],
}

impl Around<'_> {
    /// Whether anything has this volume in its settings. It may not run, and
    /// take the volume once it does.
    fn uses(&self, id: Id) -> bool {
        let services = self.services.iter();
        let containers = services.flat_map(|service| &service.spec.workload.config.containers);
        let mut services = containers.flat_map(|container| &container.volumes);
        let vms = self.vms.iter();
        let mut vms = vms.flat_map(|vm| &vm.spec.workload.config.volumes);
        services.any(|used| used.id == id) || vms.any(|used| used.id == id)
    }

    /// Whether `service` can run on the machine of a volume.
    fn runs(&self, service: &ServiceResource, volume: &VolumeResource) -> bool {
        let Some(on) = machine(volume) else {
            return false;
        };
        let known = self.nodes.iter().find(|node| node.id == on);
        match home(service, self.volumes) {
            Home::On(node) => {
                node == on && known.is_none_or(|node| open(node, &HostRoleV1::Container))
            }
            Home::Free if runs_on(service) == Some(on) => {
                known.is_none_or(|node| open(node, &HostRoleV1::Container))
            }
            // Who does not see the machine cannot tell.
            Home::Free => known.is_some_and(|node| suits(node, service)),
            Home::Unknown => false,
        }
    }

    /// Why a service cannot have volume `id` now. The copy that runs is
    /// replaced by one that waits for the volume, so each of these would keep
    /// the app away.
    pub fn check(&self, service: &ServiceResource, id: Id) -> Result<&VolumeResource, Wording> {
        let volume = self.volumes.iter().find(|volume| volume.id == id);
        let free = volume.filter(|volume| ready(volume) && !self.uses(id));
        let volume = free.ok_or(errors::VOLUME_NOT_FREE)?;
        match self.runs(service, volume) {
            true => Ok(volume),
            false => Err(errors::VOLUME_ELSEWHERE),
        }
    }

    /// The volumes of the project that a service can have.
    pub fn offers(&self, service: &ServiceResource) -> Vec<Offer> {
        let volumes = self.volumes.iter();
        let offers = volumes.filter_map(|volume| self.check(service, volume.id).ok());
        offers.map(Offer::of).collect()
    }
}

/// Whether a service that gets one of these may leave the machine it runs on.
pub fn moves(service: &ServiceResource, offers: &[Offer]) -> bool {
    let runs = runs_on(service);
    let containers = &service.spec.workload.config.containers;
    containers.iter().all(|one| one.volumes.is_empty())
        && offers.iter().any(|offer| offer.machine != runs)
}

/// The containers of a service that can have one more volume, by their place.
pub fn writers(service: &ServiceResource) -> Vec<(usize, String)> {
    let containers = service.spec.workload.config.containers.iter().enumerate();
    containers
        .filter(|(_, container)| container.volumes.len() < PER_CONTAINER)
        .map(|(index, container)| (index, container.name.clone()))
        .collect()
}

/// The size of a new volume that a person typed, in whole GB.
pub fn size(text: &str) -> Result<u64, Wording> {
    let text = text.trim();
    let unit = text.len().checked_sub(2);
    let number = match unit.and_then(|at| text.split_at_checked(at)) {
        Some((number, unit)) if unit.eq_ignore_ascii_case("GB") => number.trim_end(),
        _ => text,
    };
    let bytes = number.parse::<u64>().ok();
    let bytes = bytes.and_then(|number| number.checked_mul(GB));
    bytes
        .filter(|bytes| (GB..=LARGEST).contains(bytes))
        .ok_or(errors::VOLUME_SIZE_INVALID)
}

/// The folder that a person typed for a volume.
pub fn folder_path(text: &str) -> Result<String, Wording> {
    let text = text.trim();
    let name = text.trim_end_matches('/').strip_prefix('/');
    let name = name.ok_or(errors::FOLDER_INVALID)?;
    let letters = |character: char| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    };
    if !name.starts_with(|first: char| first.is_ascii_lowercase())
        || name.len() > FOLDER_MAX
        || !name.chars().all(letters)
    {
        return Err(errors::FOLDER_INVALID);
    }
    if SYSTEM.contains(&name) {
        return Err(errors::FOLDER_OF_SYSTEM);
    }
    Ok(format!("/{name}"))
}

/// The folder that a person typed for a volume in container `index` of a
/// service.
pub fn folder(text: &str, service: &ServiceResource, index: usize) -> Result<String, Wording> {
    let folder = folder_path(text)?;
    let container = service.spec.workload.config.containers.get(index);
    let mut volumes = container
        .into_iter()
        .flat_map(|container| &container.volumes);
    if volumes.any(|used| used.destination.as_ref() == Some(&folder)) {
        return Err(errors::FOLDER_TAKEN);
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const ONE: &str = "4d000000-0000-4000-8000-000000000001";
    const TWO: &str = "4d000000-0000-4000-8000-000000000002";

    fn id(number: usize) -> String {
        format!("7a000000-0000-4000-8000-{number:012}")
    }

    /// A volume on machine `node` that is there for whoever wants it.
    fn volume(number: usize, node: &str, changes: Value) -> VolumeResource {
        let mut volume = json!({
            "id": id(number), "version": 2, "generation": 1, "state": "desired", "conditions": [],
            "observed": { "attached": false, "copyId": ONE, "sizeBytes": 10 * GB },
            "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "name": "data", "sizeBytes": 10 * GB,
                      "placement": { "kind": "local", "nodeId": node } },
        });
        for (name, value) in changes.as_object().unwrap() {
            volume[name] = value.clone();
        }
        serde_json::from_value(volume).unwrap()
    }

    /// A service with one container for each of `volumes`, that runs on `node`.
    fn service(name: &str, volumes: &[&[usize]], node: Option<&str>) -> ServiceResource {
        let containers = volumes.iter().enumerate().map(|(index, volumes)| {
            let volumes = volumes.iter();
            let volumes = volumes.map(|one| json!({ "id": id(*one), "destination": "/data" }));
            json!({
                "name": format!("part-{index}"), "image": { "id": ONE },
                "resources": { "cpuMillicores": 500, "memoryBytes": 1, "diskBytes": 1,
                               "gpuMemoryBytes": 0 },
                "ports": [], "restartPolicy": "always", "secrets": [],
                "volumes": volumes.collect::<Vec<_>>(),
            })
        });
        let step = node.map(|node| {
            json!({ "replica": 0, "remotePlacement": { "state": "placed", "nodeId": node } })
        });
        serde_json::from_value(json!({
            "id": ONE, "version": 6, "generation": 3, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
            "project": { "organisationId": ONE, "projectId": ONE },
            "replicaSteps": step.into_iter().collect::<Vec<_>>(),
            "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "service",
                "config": { "architecture": "aarch64", "replicas": 1,
                            "containers": containers.collect::<Vec<_>>() } } },
        }))
        .unwrap()
    }

    fn offered(
        service: &ServiceResource,
        volumes: &[VolumeResource],
        nodes: &[Node],
    ) -> Vec<String> {
        let other = super::tests::service("other", &[&[3]], None);
        let around = Around {
            volumes,
            services: &[other, service.clone()],
            vms: &[],
            nodes,
        };
        let offers = around.offers(service).into_iter();
        offers.map(|offer| offer.id.to_string()).collect()
    }

    /// A machine that takes the service of these tests, with `changes`.
    fn machine(id: &str, changes: &[(&str, Value)]) -> Node {
        let amounts = json!({ "cpuMillicores": 1, "memoryBytes": 1, "diskBytes": 1,
                              "gpuMemoryBytes": 0 });
        let mut node = json!({
            "id": id, "name": "Birch", "createdAt": 1, "version": 1,
            "inventory": { "architecture": "aarch64", "platform": "linux", "logicalCpus": 4,
                "memoryBytes": 1, "reportedAt": 1, "osName": "Debian", "osVersion": "13",
                "disk": { "availableBytes": 1, "totalBytes": 1 } },
            "cluster": {
                "budgets": { "permanent": amounts, "ephemeral": amounts, "headroom": amounts },
                "controlCa": null,
                "identity": { "certificateFingerprint": null, "endpoints": [],
                              "enrolmentPublicKey": "key", "meshPublicKey": "key", "revision": 1 },
                "incarnation": 1, "joinedAt": 1, "ledgerRevision": 1, "overCommitted": false,
                "placement": { "draining": false, "fenced": false }, "reservationLimit": 1024,
                "roles": { "control": false, "host": ["container", "volume"] }, "state": "active",
                "tenancy": { "kind": "dedicated", "organisationId": ONE }, "updatedAt": 1,
            },
        });
        for (path, value) in changes {
            *node.pointer_mut(path).unwrap() = value.clone();
        }
        serde_json::from_value(node).unwrap()
    }

    #[test]
    fn a_service_is_offered_only_volumes_on_the_machine_of_its_own() {
        let none = || json!({});
        let volumes = [
            volume(1, ONE, none()),
            volume(2, ONE, none()),
            // Another service has it.
            volume(3, ONE, none()),
            volume(4, TWO, none()),
            volume(
                5,
                TWO,
                json!({ "spec": { "name": "data", "sizeBytes": 10 * GB,
                                              "placement": { "kind": "scheduled" } } }),
            ),
        ];
        let free = service("web", &[&[]], Some(ONE));
        let nodes = [machine(ONE, &[]), machine(TWO, &[])];
        assert_eq!(offered(&free, &volumes, &nodes), [id(1), id(2), id(4)]);
        // Who may not see the machines cannot tell whether it runs on another.
        assert_eq!(offered(&free, &volumes, &[]), [id(1), id(2)]);
        let stopped = service("web", &[&[]], None);
        assert_eq!(offered(&stopped, &volumes, &[]), Vec::<String>::new());
        assert_eq!(place(&free, &volumes, &[]), Ok(Some(ONE.parse().unwrap())));

        // With volumes on two machines it would never start again.
        let bound = service("web", &[&[1], &[]], Some(ONE));
        assert_eq!(home(&bound, &volumes), Home::On(ONE.parse().unwrap()));
        assert_eq!(offered(&bound, &volumes, &nodes), [id(2)]);
        assert_eq!(offered(&bound, &volumes, &[]), [id(2)]);

        // One whose machine is not known gets none, new or not.
        for unknown in [5, 9] {
            let service = service("web", &[&[unknown]], Some(ONE));
            assert_eq!(offered(&service, &volumes, &nodes), Vec::<String>::new());
            assert_eq!(
                place(&service, &volumes, &[]),
                Err(errors::VOLUME_HOME_UNKNOWN)
            );
        }
        assert_eq!(
            place(&service("web", &[&[]], None), &volumes, &[]),
            Ok(None)
        );
    }

    #[test]
    fn a_service_goes_only_to_a_machine_that_can_run_it() {
        let volumes = [volume(1, ONE, json!({})), volume(4, TWO, json!({}))];
        let web = service("web", &[&[]], Some(ONE));
        let offered = |on: &str, change: (&str, Value)| {
            let other = if on == ONE { TWO } else { ONE };
            let nodes = [machine(on, &[change]), machine(other, &[])];
            offered(&web, &volumes, &nodes)
        };
        let moved_only = [
            ("/inventory/architecture", json!("x86_64")),
            ("/inventory/platform", json!("macos")),
            ("/cluster/tenancy", json!({ "kind": "shared" })),
            ("/cluster/tenancy/organisationId", json!(TWO)),
            ("/cluster/identity/enrolmentPublicKey", Value::Null),
        ];
        for change in moved_only {
            assert_eq!(offered(TWO, change.clone()), [id(1)], "{change:?}");
            // It runs there, so the machine takes it.
            assert_eq!(offered(ONE, change.clone()), [id(1), id(4)], "{change:?}");
        }
        for change in [
            ("/cluster/roles/host", json!(["volume"])),
            ("/cluster/state", json!("removed")),
            ("/cluster/placement/draining", json!(true)),
            ("/cluster/placement/fenced", json!(true)),
        ] {
            assert_eq!(offered(TWO, change.clone()), [id(1)], "{change:?}");
            assert_eq!(offered(ONE, change.clone()), [id(4)], "{change:?}");
        }
    }

    #[test]
    fn only_a_volume_that_is_made_and_free_is_ready() {
        let ready = |changes| super::ready(&volume(1, ONE, changes));
        assert!(ready(json!({})));
        assert!(ready(json!({ "conditions": ["moved_away"] })));
        assert!(ready(json!({ "conditions": ["nearly_full"] })));
        for not in [
            json!({ "state": "deleting" }),
            json!({ "observed": null }),
            json!({ "conditions": ["provision_pending"] }),
            json!({ "conditions": ["detach_unconfirmed"] }),
            json!({ "observed": { "attached": true, "copyId": ONE, "sizeBytes": 10 * GB } }),
            json!({ "observed": { "attached": false, "copyId": ONE, "sizeBytes": GB } }),
        ] {
            assert!(!ready(not.clone()), "{not}");
        }
    }

    #[test]
    fn a_size_and_a_folder_are_checked_before_they_are_sent() {
        for (text, bytes) in [("10", 10), (" 1 GB ", 1), ("1024gb", 1024)] {
            assert_eq!(size(text), Ok(bytes * GB), "{text}");
        }
        for text in ["", "0", "1025", "1.5", "10 MB", "GB", "-1", "é"] {
            assert_eq!(size(text), Err(errors::VOLUME_SIZE_INVALID), "{text}");
        }

        let web = service("web", &[&[1], &[]], None);
        let folder = |text, index| super::folder(text, &web, index);
        assert_eq!(folder(" /uploads/ ", 0), Ok("/uploads".into()));
        assert_eq!(folder("/data", 0), Err(errors::FOLDER_TAKEN));
        assert_eq!(folder("/data", 1), Ok("/data".into()));
        assert_eq!(folder("/etc", 0), Err(errors::FOLDER_OF_SYSTEM));
        let long = format!("/{}", "a".repeat(64));
        for text in ["", "/", "data", "/a/b", "/Data", "/1", "/a_b", &long] {
            assert_eq!(folder(text, 0), Err(errors::FOLDER_INVALID), "{text}");
        }
    }
}
