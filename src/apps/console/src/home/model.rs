//! What Home says about everything that runs, made from what the map of the
//! cluster reads.

use std::collections::{HashMap, HashSet};

use canaveral_sdk::types::{Id, Node, NodeMetrics, NodeState, PermanentRouteConfigBackend};

use super::text;
use crate::{
    model::{
        look::{Kind, Tone},
        map::{self, ClusterMap, Gauge, Kind as Of, Machine, Work},
        route::Route,
        services,
        text::map as map_text,
    },
    project_canvas::map::{Answers, Map, Thing},
};

/// Something that someone has to look at.
#[derive(Clone, Debug, PartialEq)]
pub struct Concern {
    /// What it is, or none for a machine.
    pub kind: Option<Kind>,
    pub id: Id,
    pub name: String,
    /// The project that it is in.
    pub project: Option<String>,
    /// What is wrong, in words.
    pub what: String,
    pub tone: Tone,
    /// Where to look at it.
    pub opens: Route,
}

impl Concern {
    /// Where it is: its project, or that it is a machine.
    pub fn place(&self) -> String {
        match &self.project {
            Some(project) => project.clone(),
            None => text::MACHINE.into(),
        }
    }
}

/// All that needs a look, the worst first, and a machine before what runs on
/// it.
pub fn concerns(map: &ClusterMap, work: &Work) -> Vec<Concern> {
    let mut found: Vec<_> = machines(map).collect();
    found.extend(things(work));
    found.extend(vms(map));
    found.sort_by_key(|concern| {
        (
            concern.tone != Tone::Danger,
            concern.kind.is_some(),
            concern.name.clone(),
            concern.id,
        )
    });
    // A list that changes while it is read can have the same thing twice, and
    // two of these reads can know something of the same virtual machine.
    let mut known = HashSet::new();
    found.retain(|concern| known.insert(concern.id));
    found
}

fn needs_a_look(tone: Tone) -> bool {
    matches!(tone, Tone::Warning | Tone::Danger)
}

fn machines(map: &ClusterMap) -> impl Iterator<Item = Concern> + '_ {
    let machines = map.machines.iter();
    machines.filter_map(|machine| {
        let tone = machine.condition.tone();
        needs_a_look(tone).then(|| Concern {
            kind: None,
            id: machine.id,
            name: machine.name.clone(),
            project: None,
            what: map_text::condition(machine.condition).unwrap_or_default(),
            tone,
            opens: Route::Node(machine.id),
        })
    })
}

/// The blocks of every project, as its canvas has them. Home and the canvas
/// then say the same of each.
fn blocks(work: &Work) -> Map {
    Map::new(Answers {
        services: &work.services,
        vms: &work.vms,
        volumes: &work.volumes,
        databases: &[],
        databases_unknown: false,
        routes: &work.routes,
        // Nothing of a secret ever needs a look.
        secrets: &[],
        hostnames: Some(&work.hostnames),
        nodes: &[],
    })
}

/// The services, virtual machines, volumes and addresses that need a look.
fn things(work: &Work) -> Vec<Concern> {
    let blocks = blocks(work).blocks;
    let services = work.services.iter();
    let services = services.map(|it| {
        let place = &it.project;
        (
            Thing::Service(it.id),
            place.organisation_id,
            place.project_id,
        )
    });
    let vms = work.vms.iter();
    let vms = vms.map(|it| {
        let place = &it.project;
        (Thing::Vm(it.id), place.organisation_id, place.project_id)
    });
    let volumes = work.volumes.iter();
    let volumes = volumes.map(|it| {
        let place = &it.project;
        (
            Thing::Volume(it.id),
            place.organisation_id,
            place.project_id,
        )
    });
    let routes = work.routes.iter();
    let routes = routes.map(|it| {
        let place = &it.project;
        (Thing::Route(it.id), place.organisation_id, place.project_id)
    });
    let all = services.chain(vms).chain(volumes).chain(routes);
    all.filter_map(|(thing, organisation, project)| {
        let block = blocks.get(&thing)?;
        let state = block.state.as_ref().filter(|it| needs_a_look(it.tone))?;
        let (kind, id, opens) = match thing {
            Thing::Service(id) => (Kind::Service, id, Route::Service(organisation, project, id)),
            Thing::Vm(id) => (Kind::Vm, id, Route::Vm(organisation, project, id)),
            Thing::Route(id) => (
                Kind::Address,
                id,
                Route::RouteDetail(organisation, project, id),
            ),
            Thing::Volume(id) => (
                Kind::Volume,
                id,
                Route::ProjectCanvas(organisation, project),
            ),
            Thing::Database(_) | Thing::Secret(_) => return None,
        };
        Some(Concern {
            kind: Some(kind),
            id,
            name: block.label.clone(),
            project: work.projects.get(&project).cloned(),
            what: state.text.clone(),
            tone: state.tone,
            opens,
        })
    })
    .collect()
}

/// The map also knows whether the machine that a virtual machine is on answers,
/// and why one waits.
fn vms(map: &ClusterMap) -> impl Iterator<Item = Concern> + '_ {
    let placed = map.machines.iter().flat_map(|machine| &machine.tiles);
    let placed = placed
        .chain(&map.elsewhere)
        .map(|tile| (tile, tile.tone, None));
    let waiting = map.waiting.iter();
    let waiting = waiting.map(|it| (&it.tile, Tone::Warning, Some(map_text::reason(&it.reason))));
    let vms = placed.chain(waiting);
    vms.filter_map(|(tile, tone, reason)| {
        if tile.kind != Of::Vm || !needs_a_look(tone) {
            return None;
        }
        Some(Concern {
            kind: Some(Kind::Vm),
            id: tile.app,
            name: map_text::tile(tile),
            project: tile.project.clone(),
            what: reason.unwrap_or_else(|| text::vm(tone).into()),
            tone,
            opens: tile.opens?,
        })
    })
}

/// The map of the cluster without the machines that were removed. What was last
/// on one of those is somewhere that nobody knows, instead of gone with it.
/// There are no `nodes` for someone who may not see them.
pub fn map(
    nodes: Option<&[Node]>,
    metrics: &HashMap<Id, NodeMetrics>,
    work: &Work,
    clock: u64,
) -> ClusterMap {
    let Some(nodes) = nodes else {
        return map::without_machines(work);
    };
    let removed = |node: &&Node| node.cluster.state == NodeState::Removed;
    let nodes: Vec<_> = nodes.iter().filter(|it| !removed(it)).cloned().collect();
    map::map(&nodes, &HashMap::new(), metrics, Some(work), clock)
}

/// How everything is, in a few words. It is as sure as what was read allows,
/// and the map of the cluster says the same of what it shows.
pub fn headline(map: &ClusterMap, work: &Work, concerns: &[Concern]) -> (Tone, String) {
    if let Some(worst) = concerns.first() {
        return (worst.tone, text::look_at(concerns.len()));
    }
    let all = work.hidden == 0;
    let nothing = map.machines.is_empty() && map.waiting.is_empty() && map.elsewhere.is_empty();
    if nothing {
        let says = if all {
            text::NOTHING
        } else {
            text::NOTHING_SEEN
        };
        return (Tone::Idle, says.into());
    }
    let (tone, says) = map_text::summary(map, all);
    if tone != Tone::Active {
        return (tone, says);
    }
    let unsure = says == map_text::NO_ATTENTION;
    let says = match (all, unsure) {
        (true, _) => says,
        (false, true) => text::SEEN_NO_ATTENTION.into(),
        (false, false) => text::SEEN_HEALTHY.into(),
    };
    match addresses(work) {
        Some(but) if unsure => (Tone::Busy, format!("{says}, but {but}")),
        Some(but) => (Tone::Busy, text::healthy_but(all, but)),
        None => (tone, says),
    }
}

/// What keeps the addresses from being all well, which the map of the cluster
/// does not know. Nobody expects one to work whose service someone stopped.
fn addresses(work: &Work) -> Option<&'static str> {
    let blocks = blocks(work).blocks;
    let stopped = |id: Id| {
        let service = work.services.iter().find(|service| service.id == id);
        service.is_some_and(|service| services::rest(service).is_some())
    };
    let expected = work.routes.iter().filter(|route| {
        let backend = &route.spec.workload.config.backend;
        !matches!(backend, PermanentRouteConfigBackend::Service(to) if stopped(to.service_id))
    });
    let mut unchecked = None;
    for route in expected {
        let block = blocks.get(&Thing::Route(route.id));
        match block.and_then(|block| block.state.as_ref()) {
            Some(state) if state.tone == Tone::Active => {}
            Some(_) => return Some(text::ADDRESSES_NOT_READY),
            None => unchecked = Some(text::ADDRESSES_UNCHECKED),
        }
    }
    unchecked
}

/// How much there is of each, under the headline.
pub fn amounts(map: &ClusterMap, work: &Work) -> String {
    [
        (map.machines.len(), "machine", "machines"),
        (work.services.len(), "service", "services"),
        (work.vms.len(), "virtual machine", "virtual machines"),
        (work.volumes.len(), "volume", "volumes"),
        (work.routes.len(), "address", "addresses"),
    ]
    .into_iter()
    .filter(|(count, ..)| *count > 0)
    .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
    .chain(map_text::hidden(work.hidden))
    .collect::<Vec<_>>()
    .join(" · ")
}

/// How full the machines are together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fullness {
    /// Each from 0 to 1, or none where nothing is measured.
    pub processor: Option<f32>,
    pub memory: Option<f32>,
    /// How many machines this is of, and how many there are. One that only runs
    /// the cluster need not be measured, so without that it does not count.
    pub measured: usize,
    pub machines: usize,
}

/// How full the machines are that are measured now. The numbers of one that is
/// away are old, so it counts as not measured.
pub fn fullness(map: &ClusterMap) -> Fullness {
    let is_measured = |machine: &&Machine| {
        let known = machine.processor.used.is_some() && machine.memory.used.is_some();
        known && !machine.condition.is_gone()
    };
    let measured: Vec<_> = map.machines.iter().filter(is_measured).collect();
    let counted = map.machines.iter();
    let counted = counted.filter(|machine| !machine.only_control || is_measured(machine));
    let sum = |pick: fn(&Machine) -> Gauge| {
        let used = measured.iter().filter_map(|machine| pick(machine).used);
        let (part, whole) = used.fold((0_f64, 0_f64), |(part, whole), used| {
            (part + used.part as f64, whole + used.whole as f64)
        });
        (whole > 0.).then(|| (part / whole) as f32)
    };
    Fullness {
        processor: sum(|machine| machine.processor),
        memory: sum(|machine| machine.memory),
        measured: measured.len(),
        machines: counted.count(),
    }
}

/// The projects to show, the last one first and then as they are listed.
pub fn last_first(mut projects: Vec<Id>, last: Option<Id>, most: usize) -> Vec<Id> {
    if let Some(at) = projects.iter().position(|id| Some(*id) == last) {
        projects[..=at].rotate_right(1);
    }
    projects.truncate(most);
    projects
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::map::{
        tests::{api, draw, node, on, volume, ONE, TWO},
        Condition, Share,
    };

    const DATA: &str = "7a000000-0000-4000-8000-000000000001";

    /// One machine is away, and the service on the other keeps stopping.
    fn trouble() -> (ClusterMap, Work) {
        let nodes = [node(ONE, "One", 1_000), node(TWO, "Two", 1_100)];
        let mut data = volume(DATA, json!({ "kind": "local", "nodeId": TWO }));
        data.conditions = serde_json::from_value(json!(["unavailable"])).unwrap();
        let folder = json!([{ "id": DATA, "destination": "/data", "readOnly": false }]);
        let work = Work {
            services: vec![api(vec![on(TWO)], vec![(0, "stopped", 3)], folder)],
            volumes: vec![data],
            projects: [(ONE.parse().unwrap(), "Shop".into())].into(),
            ..Work::default()
        };
        (draw(&nodes, Some(&work), 1_100), work)
    }

    #[test]
    fn what_needs_a_look_says_what_it_is_and_opens() {
        let (map, work) = trouble();
        let mut twice = work.clone();
        twice.services.extend(work.services.clone());
        assert_eq!(concerns(&map, &twice).len(), 3);
        let concerns = concerns(&map, &work);
        let said: Vec<_> = concerns
            .iter()
            .map(|it| (it.name.as_str(), it.place(), it.tone))
            .collect();
        let danger = Tone::Danger;
        assert_eq!(
            said,
            [
                ("One", "Machine".into(), danger),
                ("api", "Shop".into(), danger),
                ("data", "Shop".into(), danger),
            ]
        );
        assert_eq!(concerns[0].what, "Away for 1 minute");
        assert!(concerns.iter().all(|it| !it.what.is_empty()));
        let shop = ONE.parse().unwrap();
        assert_eq!(concerns[0].opens, Route::Node(shop));
        assert!(matches!(concerns[1].opens, Route::Service(..)));
        assert_eq!(concerns[2].opens, Route::ProjectCanvas(shop, shop));
        let headline = headline(&map, &work, &concerns);
        assert_eq!(headline, (danger, "3 things need a look".into()));
    }

    #[test]
    fn the_headline_claims_no_more_than_is_known() {
        let nodes = [node(TWO, "Two", 1_100)];
        let says = |nodes: &[_], work: &Work| {
            let map = draw(nodes, Some(work), 1_100);
            headline(&map, work, &concerns(&map, work))
        };
        let nothing = Work::default();
        assert_eq!(says(&[], &nothing), (Tone::Idle, text::NOTHING.into()));
        let healthy = (Tone::Active, "Everything is healthy".into());
        assert_eq!(says(&nodes, &nothing), healthy);
        // What nobody may see could be broken.
        let hidden = Work {
            hidden: 1,
            ..Work::default()
        };
        assert_eq!(says(&[], &hidden), (Tone::Idle, text::NOTHING_SEEN.into()));
        let seen = (Tone::Active, text::SEEN_HEALTHY.into());
        assert_eq!(says(&nodes, &hidden), seen);
        // Two run the cluster, and one of them only does that and is silent.
        let mut silent = node(ONE, "One", 1_100);
        silent.cluster.roles.control = true;
        silent.cluster.roles.host.clear();
        silent.inventory.disk = None;
        silent.inventory.health = None;
        let both = [node(TWO, "Two", 1_100), silent];
        let calm = (Tone::Active, map_text::NO_ATTENTION.into());
        assert_eq!(says(&both, &nothing), calm);
        let seen = (Tone::Active, text::SEEN_NO_ATTENTION.into());
        assert_eq!(says(&both, &hidden), seen);
        let but = "Nothing needs attention, but not every address is ready";
        assert_eq!(says(&both, &site("http", "pending")).1, but);
        // Its copy has not said yet that it runs.
        let work = Work {
            services: vec![api(vec![on(TWO)], vec![], json!([]))],
            ..Work::default()
        };
        assert_eq!(says(&nodes, &work).0, Tone::Busy);
    }

    /// An address of the service of [`api`], and what its claim says.
    fn site(port: &str, claim: &str) -> Work {
        let of = json!({ "organisationId": ONE, "projectId": ONE });
        let mut service = api(vec![on(TWO)], vec![(0, "ready", 0)], json!([]));
        let ports = json!([{ "name": "http", "port": 8080 }]);
        service.spec.workload.config.containers[0].ports = serde_json::from_value(ports).unwrap();
        let route = json!({
            "id": DATA, "version": 1, "generation": 1, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [],
            "observed": [], "project": of,
            "spec": { "name": "site", "schemaVersion": 1,
                "workload": { "kind": "route", "config": {
                    "listener": { "kind": "https", "hostname": "shop.example.com" },
                    "backend": { "kind": "service", "serviceId": service.id, "port": port },
                    "audience": "public" } } },
        });
        let hostname = json!({
            "routeId": DATA, "hostname": "shop.example.com", "generation": 1, "state": claim,
            "txtName": "_canaveral.shop.example.com", "txtValue": "proof",
            "nodes": [TWO], "readyNodes": [TWO], "verification": null,
            "certificate": { "state": "ready", "expiresAt": null, "failureReason": null,
                             "lastAttemptAt": null, "wrappingKeyIssue": null },
        });
        Work {
            services: vec![service],
            routes: vec![serde_json::from_value(route).unwrap()],
            hostnames: vec![serde_json::from_value(hostname).unwrap()],
            projects: [(ONE.parse().unwrap(), "Shop".into())].into(),
            ..Work::default()
        }
    }

    #[test]
    fn an_address_counts_as_much_as_a_service() {
        let nodes = [node(TWO, "Two", 1_100)];
        let look = |work: &Work| {
            let map = draw(&nodes, Some(work), 1_100);
            let concerns = concerns(&map, work);
            (headline(&map, work, &concerns), concerns)
        };
        let (says, concerns) = look(&site("http", "active"));
        assert_eq!(says, (Tone::Active, "Everything is healthy".into()));
        assert!(concerns.is_empty(), "{concerns:?}");
        // Someone still has to add its DNS record.
        let (says, concerns) = look(&site("http", "pending"));
        let healthy = "Healthy, but not every address is ready";
        let not_ready = (Tone::Busy, healthy.into());
        assert_eq!(says, not_ready);
        assert!(concerns.is_empty(), "{concerns:?}");
        // It speaks only of what this person sees.
        let mut hidden = site("http", "pending");
        hidden.hidden = 1;
        let seen = "What you can see is healthy, but not every address is ready";
        assert_eq!(look(&hidden).0, (Tone::Busy, seen.into()));
        // Nobody claimed its hostname, or nobody does any more.
        let mut unclaimed = site("http", "released");
        assert_eq!(look(&unclaimed).0, not_ready);
        unclaimed.hostnames.clear();
        assert_eq!(look(&unclaimed).0, not_ready);
        // Someone stopped its service, so it need not work.
        unclaimed.services[0].spec.workload.config.stopped = Some(true);
        assert_ne!(look(&unclaimed).0, not_ready);
        // A list does not tell how a port does that leads to something on loan.
        let mut on_loan = site("http", "active");
        let config = &mut on_loan.routes[0].spec.workload.config;
        config.listener = serde_json::from_value(json!({ "kind": "tcp", "port": 22 })).unwrap();
        let backend = json!({ "kind": "environment", "requestId": ONE, "port": 22 });
        config.backend = serde_json::from_value(backend).unwrap();
        let unchecked = "Healthy, but not every address could be checked";
        let unchecked = (Tone::Busy, unchecked.into());
        assert_eq!(look(&on_loan).0, unchecked);
        // Its service does not have the port that it sends to.
        let (says, concerns) = look(&site("gone", "active"));
        assert_eq!(says, (Tone::Danger, "1 thing needs a look".into()));
        let [address] = &concerns[..] else {
            panic!("{concerns:?}");
        };
        assert_eq!(address.name, "shop.example.com");
        assert_eq!(
            (address.kind, address.place()),
            (Some(Kind::Address), "Shop".into())
        );
        assert!(matches!(address.opens, Route::RouteDetail(..)));
    }

    /// Control may not know yet that a copy went with its machine.
    #[test]
    fn what_was_on_a_removed_machine_is_not_forgotten() {
        let work = site("http", "active");
        let mut nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_100)];
        let says = |nodes: &[Node]| {
            let map = map(Some(nodes), &HashMap::new(), &work, 1_100);
            let concerns = concerns(&map, &work);
            (map.machines.len(), headline(&map, &work, &concerns).0)
        };
        assert_eq!(says(&nodes), (2, Tone::Active));
        nodes[1].cluster.state = NodeState::Removed;
        let (machines, tone) = says(&nodes);
        assert_eq!(machines, 1);
        assert_ne!(tone, Tone::Active);
    }

    /// Their machines are not gone: this person only does not see them.
    #[test]
    fn someone_who_sees_no_machines_hears_how_their_apps_are() {
        let says = |work: &Work| {
            let map = map(None, &HashMap::new(), work, 1_100);
            headline(&map, work, &concerns(&map, work))
        };
        let mut work = site("http", "active");
        let healthy = "Everything is healthy";
        assert_eq!(says(&work), (Tone::Active, healthy.into()));
        work.hidden = 1;
        let seen = (Tone::Active, text::SEEN_HEALTHY.into());
        assert_eq!(says(&work), seen);
        // Nor does it hide what is wrong.
        let stopping = vec![(0, "stopped", 3)];
        work.services = vec![api(vec![on(TWO)], stopping, json!([]))];
        work.routes.clear();
        assert_eq!(says(&work).0, Tone::Danger);
    }

    #[test]
    fn what_is_hidden_is_counted_under_the_headline() {
        let (map, mut work) = trouble();
        assert_eq!(amounts(&map, &work), "2 machines · 1 service · 1 volume");
        work.hidden = 1;
        assert_eq!(
            amounts(&map, &work),
            "2 machines · 1 service · 1 volume · 1 project is hidden from you"
        );
    }

    #[test]
    fn the_rings_say_of_how_many_machines_they_are() {
        let nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_100)];
        let mut map = draw(&nodes, None, 1_100);
        let says = |map: &ClusterMap| {
            let full = fullness(map);
            (full.processor, full.memory, full.measured, full.machines)
        };
        assert_eq!(says(&map), (None, None, 0, 2));
        map.machines[0].processor.used = Share::new(1_000, 4_000);
        map.machines[0].memory.used = Share::new(1, 4);
        assert_eq!(says(&map), (Some(0.25), Some(0.25), 1, 2));
        // It runs no apps, so nothing is missing.
        map.machines[1].only_control = true;
        assert_eq!(says(&map), (Some(0.25), Some(0.25), 1, 1));
        // A bigger machine weighs more.
        map.machines[1].processor.used = Share::new(9_000, 12_000);
        map.machines[1].memory.used = Share::new(0, 4);
        assert_eq!(says(&map), (Some(0.625), Some(0.125), 2, 2));
        // What a machine used before it went away says nothing about now.
        map.machines[1].only_control = false;
        map.machines[1].condition = Condition::Away(100);
        assert_eq!(says(&map), (Some(0.25), Some(0.25), 1, 2));
    }

    #[test]
    fn the_last_project_comes_first() {
        let ids: Vec<Id> = [ONE, TWO, DATA].map(|id| id.parse().unwrap()).into();
        let (one, two, data) = (ids[0], ids[1], ids[2]);
        assert_eq!(last_first(ids.clone(), Some(data), 2), [data, one]);
        assert_eq!(last_first(ids.clone(), Some(two), 3), [two, one, data]);
        assert_eq!(last_first(ids, None, 2), [one, two]);
    }
}
