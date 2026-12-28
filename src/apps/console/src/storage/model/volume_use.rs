//! How a service gets a volume: which ones it can have, on which machine a new
//! one goes, and the checks of the forms.
//!
//! A volume is on one machine and has one writer. So the service has one copy,
//! which runs where its volumes are, and all of them are on the same machine:
//! with volumes on two machines it would never start again.

use canaveral_sdk::types::{
    HostRoleV1, Id, Node, NodeState, ServiceResource, VolumeCondition, VolumePlacement,
    VolumeResource, VolumeState,
};

use super::{
    errors::{self, Wording},
    services,
};

/// What the contract takes in one container.
pub const PER_CONTAINER: usize = 8;
const GB: u64 = 1 << 30;
/// The largest volume that the contract takes.
const LARGEST: u64 = 1 << 40;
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
            let runs = services::copies(service)
                .into_iter()
                .find_map(|copy| copy.node);
            // Only an operator reads the machines, and knows better.
            let known = nodes.iter().find(|node| Some(node.id) == runs);
            Ok(runs.filter(|_| known.is_none_or(holds)))
        }
    }
}

/// Whether a machine can get a new volume now.
pub fn holds(node: &Node) -> bool {
    let cluster = &node.cluster;
    cluster.state == NodeState::Active
        && cluster.roles.host.contains(&HostRoleV1::Volume)
        && !cluster.placement.draining
        && !cluster.placement.fenced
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
    // One condition that this Console does not know is no reason to refuse.
    let waits = volume
        .conditions
        .iter()
        .any(|one| !matches!(one, Unknown(_)));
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
            name: super::text::volumes::name(volume),
            size: volume.spec.size_bytes,
            machine: machine(volume),
        }
    }
}

/// The volumes of the project that `service` can have. `services` are all of
/// the project, also those that are being removed.
pub fn offers(
    service: &ServiceResource,
    volumes: &[VolumeResource],
    services: &[ServiceResource],
) -> Vec<Offer> {
    let home = home(service, volumes);
    let used = |id: Id| {
        let services = services.iter().chain([service]);
        let mut containers = services.flat_map(|service| &service.spec.workload.config.containers);
        containers.any(|container| container.volumes.iter().any(|used| used.id == id))
    };
    let fits = |volume: &&VolumeResource| match home {
        Home::On(node) => machine(volume) == Some(node),
        Home::Free => true,
        Home::Unknown => false,
    };
    let offers = volumes.iter().filter(|volume| ready(volume)).filter(fits);
    offers
        .filter(|volume| !used(volume.id))
        .map(Offer::of)
        .collect()
}

/// Whether a service that gets one of these may leave the machine it runs on.
pub fn moves(service: &ServiceResource, offers: &[Offer]) -> bool {
    let copies = services::copies(service);
    let runs = copies.iter().find_map(|copy| copy.node);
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

/// The folder that a person typed for a volume in container `index` of a
/// service.
pub fn folder(text: &str, service: &ServiceResource, index: usize) -> Result<String, Wording> {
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
    let folder = format!("/{name}");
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
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "sizeBytes": 10 * GB, "placement": { "kind": "local", "nodeId": node } },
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

    fn offered(service: &ServiceResource, volumes: &[VolumeResource]) -> Vec<String> {
        let other = super::tests::service("other", &[&[3]], None);
        let offers = offers(service, volumes, &[other]);
        offers
            .into_iter()
            .map(|offer| offer.id.to_string())
            .collect()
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
                json!({ "spec": { "sizeBytes": 10 * GB,
                                              "placement": { "kind": "scheduled" } } }),
            ),
        ];
        let free = service("web", &[&[]], Some(ONE));
        assert_eq!(offered(&free, &volumes), [id(1), id(2), id(4), id(5)]);
        assert_eq!(place(&free, &volumes, &[]), Ok(Some(ONE.parse().unwrap())));

        // With volumes on two machines it would never start again.
        let bound = service("web", &[&[1], &[]], Some(ONE));
        assert_eq!(home(&bound, &volumes), Home::On(ONE.parse().unwrap()));
        assert_eq!(offered(&bound, &volumes), [id(2)]);

        // One whose machine is not known gets none, new or not.
        for unknown in [5, 9] {
            let service = service("web", &[&[unknown]], Some(ONE));
            assert_eq!(offered(&service, &volumes), Vec::<String>::new());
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
    fn only_a_volume_that_is_made_and_free_is_ready() {
        let ready = |changes| super::ready(&volume(1, ONE, changes));
        assert!(ready(json!({})));
        assert!(ready(json!({ "conditions": ["moved_away"] })));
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
