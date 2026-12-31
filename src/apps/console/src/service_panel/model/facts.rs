//! What the panel of a service shows, told from what the API answered: its
//! copies by the node they are on, where it is reached and its volumes.

use canaveral_sdk::types::{
    Id, PermanentRouteConfigAudience, PermanentRouteConfigBackend, PermanentRouteConfigListener,
    PermanentState, RouteResource, ServiceResource, VolumeResource,
};

use crate::model::{
    ingress::Open,
    look::Tone,
    services::{Copy, CopyState},
    text::volumes as words,
    volumes::{Room, given_name, room},
};

/// Where copies are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    Node(Id),
    /// They have no node.
    Nowhere,
    /// The API does not say which node has them.
    Unsaid,
}

pub(in crate::service_panel) fn place(copy: &Copy) -> Where {
    match (copy.node, &copy.state) {
        (Some(node), _) => Where::Node(node),
        (
            None,
            CopyState::Removing | CopyState::Stopping | CopyState::Unreported | CopyState::Other(_),
        ) => Where::Unsaid,
        (None, _) => Where::Nowhere,
    }
}

/// The copies by where they are: the nodes in the order of their first copy,
/// then the copies without one.
pub fn by_node(copies: &[Copy]) -> Vec<(Where, Vec<&Copy>)> {
    let mut places: Vec<(Where, Vec<&Copy>)> = Vec::new();
    for copy in copies {
        let at = place(copy);
        match places.iter_mut().find(|(known, _)| *known == at) {
            Some((_, copies)) => copies.push(copy),
            None => places.push((at, vec![copy])),
        }
    }
    places.sort_by_key(|(at, _)| !matches!(at, Where::Node(_)));
    places
}

/// Who an address is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The services of its own project, with the name of the port when there
    /// are several.
    Project(Option<String>),
    Route(PermanentRouteConfigAudience),
}

/// Somewhere the service is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub shown: Shown,
    pub reach: Reach,
    /// Whether the port takes traffic, where the API says so.
    pub open: Option<Open>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Something to use as it is.
    Whole(String),
    /// A port, on nodes that the API does not name here.
    Port(u64),
}

/// Whether other services of the project find this one by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameUse {
    Works,
    /// Another service has it too, so it leads to neither.
    Shared,
    /// It is no name that can be looked up.
    Unfit,
    /// Canaveral keeps names like it for itself.
    Reserved,
    /// The other services are not read.
    Unknown,
}

/// The rules are those of the project's DNS: a label that starts with a
/// letter, is not reserved, and is of one service. `services` is every service
/// of the project, once read.
pub fn name_use(service: &ServiceResource, services: Option<&[ServiceResource]>) -> NameUse {
    let name = service.spec.name.as_str();
    let fit = name.len() <= 63
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .chars()
            .all(|one| one.is_ascii_lowercase() || one.is_ascii_digit() || one == '-');
    // The technical names of services start with their ID.
    let technical = name.strip_prefix("svc-").and_then(|rest| rest.get(..36));
    let technical = technical.is_some_and(|id| id.parse::<Id>().is_ok());
    let shared = |services: &[ServiceResource]| {
        let mut others = services.iter().filter(|other| other.id != service.id);
        others.any(|other| other.spec.name == name)
    };
    match services {
        _ if !fit => NameUse::Unfit,
        _ if technical || name == "canaveral-ingress" => NameUse::Reserved,
        None => NameUse::Unknown,
        Some(services) if shared(services) => NameUse::Shared,
        Some(_) => NameUse::Works,
    }
}

pub fn has_port(service: &ServiceResource) -> bool {
    let containers = &service.spec.workload.config.containers;
    containers.iter().any(|one| !one.ports.is_empty())
}

/// Where a service is reached: from outside by its routes, then from its own
/// project by its ports, when its name works there.
pub fn addresses(
    service: &ServiceResource,
    routes: &[RouteResource],
    name: NameUse,
) -> Vec<Address> {
    let mut addresses = Vec::new();
    for route in routes {
        let config = &route.spec.workload.config;
        let leads_here = matches!(&config.backend,
            PermanentRouteConfigBackend::Service(backend) if backend.service_id == service.id);
        if !leads_here || route.state == PermanentState::Deleting {
            continue;
        }
        // The service names each published TCP route that leads to it. The list
        // of routes says nothing of this, and nobody does of an HTTPS route.
        let mut published = service.ingress_routes.iter().flatten();
        let published = published.find(|status| status.route_id == route.id);
        addresses.push(Address {
            shown: match &config.listener {
                PermanentRouteConfigListener::Https(https) => {
                    Shown::Whole(format!("https://{}", https.hostname))
                }
                PermanentRouteConfigListener::Tcp(tcp) => Shown::Port(tcp.port),
            },
            reach: Reach::Route(config.audience.clone()),
            open: match &config.listener {
                PermanentRouteConfigListener::Https(_) => None,
                PermanentRouteConfigListener::Tcp(_) => published.map_or(Some(Open::No), Open::of),
            },
        });
    }
    if name == NameUse::Works {
        let name = &service.spec.name;
        let containers = &service.spec.workload.config.containers;
        let ports = containers.iter().flat_map(|container| &container.ports);
        let several = ports.clone().count() > 1;
        addresses.extend(ports.map(|port| Address {
            shown: Shown::Whole(format!("{name}:{}", port.port)),
            reach: Reach::Project(several.then(|| port.name.clone())),
            open: None,
        }));
    }
    addresses
}

/// What is said of a volume that the project does not have.
pub const GONE: &str = "No longer exists";

/// A volume that a service uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub id: Id,
    /// The name that someone gave it, once the volumes are read.
    pub name: Option<String>,
    /// Where its container finds it.
    pub folder: Option<String>,
    /// Whether it has little room left, whatever else happens to it.
    pub filling: bool,
    /// Its size and how it does, once the volumes are read.
    pub known: Option<(Option<u64>, Tone, String)>,
}

/// The volumes of a service. `read` is every volume of its project.
pub fn volumes(service: &ServiceResource, read: Option<&[VolumeResource]>) -> Vec<Volume> {
    let containers = &service.spec.workload.config.containers;
    let used = containers.iter().flat_map(|container| &container.volumes);
    used.map(|used| {
        let volume = read.map(|read| read.iter().find(|volume| volume.id == used.id));
        Volume {
            id: used.id,
            name: volume.flatten().and_then(given_name).map(str::to_owned),
            folder: used.destination.clone(),
            filling: volume
                .flatten()
                .is_some_and(|volume| room(volume).is_some_and(|room| room != Room::Enough)),
            known: volume.map(|volume| match volume {
                Some(volume) => {
                    let (tone, state) = words::state(volume, Some(true));
                    (Some(volume.spec.size_bytes), tone, state)
                }
                None => (None, Tone::Danger, GONE.into()),
            }),
        }
    })
    .collect()
}

/// Whether one of these volumes is full or almost, which stops what uses it.
pub fn filling(volumes: &[Volume]) -> Option<&Volume> {
    volumes.iter().find(|volume| volume.filling)
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::types::{PlacementBlockReason, VolumeCondition, VolumeUsage};
    use serde_json::{Value, json};

    use super::*;

    const ONE: &str = "4d000000-0000-4000-8000-000000000001";
    const TWO: &str = "4d000000-0000-4000-8000-000000000002";

    fn copy(replica: u64, state: CopyState, node: Option<&str>) -> Copy {
        Copy {
            replica,
            state,
            node: node.map(|node| node.parse().unwrap()),
            restarts: 0,
            exits: 0,
            stopped: false,
            silent_since: None,
        }
    }

    fn service(name: &str, state: &str) -> ServiceResource {
        serde_json::from_value(json!({
            "id": ONE, "version": 3, "generation": 2, "state": state,
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "service",
                "config": { "architecture": "x86_64", "replicas": 1, "containers": [ {
                    "name": "web", "image": { "id": ONE },
                    "resources": { "cpuMillicores": 500, "memoryBytes": 1, "diskBytes": 0,
                                   "gpuMemoryBytes": 0 },
                    "ports": [ { "name": "http", "port": 8080 } ], "healthCheck": null,
                    "restartPolicy": "always", "secrets": [],
                    "volumes": [ { "id": ONE, "destination": "/data" }, { "id": TWO } ],
                } ] },
            } },
        }))
        .unwrap()
    }

    fn route(listener: Value, service: &str) -> RouteResource {
        serde_json::from_value(json!({
            "id": TWO, "version": 1, "generation": 1, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
            "project": { "organisationId": ONE, "projectId": ONE },
            "spec": { "name": "web", "schemaVersion": 1, "workload": { "kind": "route",
                "config": { "listener": listener, "audience": "public",
                    "backend": { "kind": "service", "serviceId": service, "port": "http" } } } },
        }))
        .unwrap()
    }

    #[test]
    fn copies_are_grouped_by_the_node_they_are_on() {
        let blocked = CopyState::Blocked(PlacementBlockReason::HostDraining);
        let copies = [
            copy(0, blocked, None),
            copy(1, CopyState::Healthy, Some(TWO)),
            copy(2, CopyState::Healthy, Some(ONE)),
            copy(3, CopyState::Broken, Some(TWO)),
            copy(4, CopyState::Unreported, None),
        ];
        let grouped: Vec<_> = by_node(&copies)
            .into_iter()
            .map(|(at, copies)| {
                (
                    at,
                    copies.iter().map(|copy| copy.replica).collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            grouped,
            [
                (Where::Node(TWO.parse().unwrap()), vec![1, 3]),
                (Where::Node(ONE.parse().unwrap()), vec![2]),
                (Where::Nowhere, vec![0]),
                (Where::Unsaid, vec![4]),
            ]
        );
    }

    #[test]
    fn a_service_is_reached_by_its_routes_and_its_name() {
        let https = json!({ "kind": "https", "hostname": "app.example.com" });
        let tcp = json!({ "kind": "tcp", "port": 5432 });
        let routes = [
            route(https.clone(), ONE),
            route(tcp, ONE),
            route(https, TWO),
        ];
        let found = addresses(&service("web-api", "desired"), &routes, NameUse::Works);
        let found: Vec<_> = found
            .into_iter()
            .map(|address| (address.shown, address.open))
            .collect();
        assert_eq!(
            found,
            [
                (Shown::Whole("https://app.example.com".into()), None),
                (Shown::Port(5432), Some(Open::No)),
                (Shown::Whole("web-api:8080".into()), None),
            ]
        );
        assert_eq!(
            addresses(&service("web", "desired"), &[], NameUse::Unknown),
            []
        );
    }

    #[test]
    fn a_port_is_open_only_when_it_takes_visitors() {
        let open = |kind: Value, published: Value| {
            let mut service = service("web", "desired");
            service.ingress_routes = serde_json::from_value(published).unwrap();
            addresses(&service, &[route(kind, ONE)], NameUse::Unknown)[0].open
        };
        let port = |state: &str, reason: &str| {
            let tcp = json!({ "kind": "tcp", "port": 5432 });
            let status = json!({ "routeId": TWO, "state": state, "reason": reason,
                                 "port": 5432, "claimGeneration": 1 });
            open(tcp, json!([status]))
        };
        assert_eq!(port("serving", "serving"), Some(Open::Yes));
        assert_eq!(port("pending", "no_ready_replica"), Some(Open::No));
        for full in [
            "node_connection_limit_exhausted",
            "project_connection_share_exhausted",
        ] {
            assert_eq!(port("serving", full), Some(Open::Full), "{full}");
        }
        assert_eq!(port("later", "later"), None);
        // A route that is not published is left out by the API.
        let tcp = json!({ "kind": "tcp", "port": 5432 });
        assert_eq!(open(tcp, Value::Null), Some(Open::No));
        let https = json!({ "kind": "https", "hostname": "app.example.com" });
        assert_eq!(open(https, Value::Null), None);
    }

    #[test]
    fn a_name_is_an_address_when_the_project_answers_to_it() {
        let named = |id: &str, name: &str| {
            let mut other = service(name, "desired");
            other.id = id.parse().unwrap();
            other
        };
        let of = |name: &str| name_use(&named(ONE, name), Some(&[named(ONE, name)]));
        for name in ["web", "svc-web", "a1-b"] {
            assert_eq!(of(name), NameUse::Works, "{name}");
        }
        for name in ["Example API", "2fauth", "web-", "", "wéb"] {
            assert_eq!(of(name), NameUse::Unfit, "{name}");
        }
        for name in ["canaveral-ingress", &format!("svc-{ONE}")] {
            assert_eq!(of(name), NameUse::Reserved, "{name}");
        }
        let web = named(ONE, "web");
        assert_eq!(name_use(&web, None), NameUse::Unknown);
        let others = [named(ONE, "web"), named(TWO, "web")];
        assert_eq!(name_use(&web, Some(&others)), NameUse::Shared);
        assert_eq!(name_use(&web, Some(&[named(TWO, "api")])), NameUse::Works);
    }

    #[test]
    fn a_volume_does_as_the_list_of_volumes_says() {
        let volume = |conditions: &[&str], attached: Option<bool>| {
            let observed = attached
                .map(|attached| json!({ "attached": attached, "copyId": ONE, "sizeBytes": null }));
            serde_json::from_value::<VolumeResource>(json!({
                "id": ONE, "version": 1, "generation": 1, "state": "desired",
                "conditions": conditions, "observed": observed,
                "project": { "organisationId": ONE, "projectId": ONE },
                "managedBy": { "kind": "direct" }, "drift": null, "usage": null,
                "spec": { "name": "data", "sizeBytes": 1024, "placement": { "kind": "scheduled" } },
            }))
            .unwrap()
        };
        let service = service("web", "desired");
        assert!(
            volumes(&service, None)
                .iter()
                .all(|one| one.known.is_none())
        );
        let of = |conditions: &[&str], attached| {
            let read = [volume(conditions, attached)];
            let [first, second] = &volumes(&service, Some(&read))[..] else {
                panic!("two volumes")
            };
            assert_eq!(first.folder.as_deref(), Some("/data"));
            assert_eq!(second.known, Some((None, Tone::Danger, GONE.into())));
            let (size, tone, state) = first.known.clone().unwrap();
            assert_eq!(size, Some(1024));
            (tone, state)
        };
        assert_eq!(of(&[], Some(true)), (Tone::Active, "In use".into()));
        assert_eq!(of(&[], None), (Tone::Idle, "Not reported yet".into()));
        // Never healthy while the cluster says something this Console does not know.
        let (tone, state) = of(&["later"], Some(true));
        assert_eq!((tone, state.as_str()), (Tone::Idle, "Other state (later)"));
        let (held, old) = (
            of(&["detach_unconfirmed"], Some(false)),
            of(&["stale_copy"], None),
        );
        assert_eq!((held.0, old.0), (Tone::Warning, Tone::Warning));
        assert_ne!(held.1, old.1);

        // One that fills up is said first, whatever else happens to it.
        let mut full = volume(&["nearly_full"], Some(true));
        let fills = |volume: &VolumeResource| {
            let read = [volume.clone()];
            filling(&volumes(&service, Some(&read))).is_some()
        };
        assert!(!fills(&full));
        full.usage = Some(VolumeUsage {
            total_bytes: 1000,
            used_bytes: 950,
            available_bytes: 9,
        });
        assert!(fills(&full));
        full.conditions.push(VolumeCondition::GrowthPending);
        assert!(fills(&full));
    }
}
