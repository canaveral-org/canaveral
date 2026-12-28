//! What Home says about everything that runs, made from what the map of the
//! cluster reads.

use canaveral_sdk::types::{Id, ServiceResource};

use super::text;
use crate::model::{
    databases::ServiceName,
    look::{Kind, Tone},
    map::{ClusterMap, Gauge, Kind as Of, Machine, Work},
    route::Route,
    services,
    text::{map as map_text, services as service_text},
    volumes::volume_rows,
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
    found.extend(work.services.iter().filter_map(|it| service(it, work)));
    found.extend(vms(map));
    found.extend(volumes(work));
    found.sort_by_key(|concern| {
        (
            concern.tone != Tone::Danger,
            concern.kind.is_some(),
            concern.name.clone(),
            concern.id,
        )
    });
    // A list that changes while it is read can have the same thing twice.
    found.dedup_by_key(|concern| concern.id);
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

fn service(service: &ServiceResource, work: &Work) -> Option<Concern> {
    let (tone, what, _) = service_text::standing_with(service, services::copies(service));
    let place = &service.project;
    needs_a_look(tone).then(|| Concern {
        kind: Some(Kind::Service),
        id: service.id,
        name: service.spec.name.clone(),
        project: work.projects.get(&place.project_id).cloned(),
        what,
        tone,
        opens: Route::Service(place.organisation_id, place.project_id, service.id),
    })
}

/// The map knows how a virtual machine does, and why one waits.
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

fn volumes(work: &Work) -> impl Iterator<Item = Concern> + '_ {
    let services: Vec<_> = work.services.iter().map(ServiceName::from).collect();
    let rows = volume_rows(&work.volumes, Some(&services), &[]);
    let rows = rows.into_iter().zip(&work.volumes);
    rows.filter(|(row, _)| needs_a_look(row.tone))
        .map(|(row, volume)| {
            let place = &volume.project;
            Concern {
                kind: Some(Kind::Volume),
                id: row.id,
                name: row.name,
                project: work.projects.get(&place.project_id).cloned(),
                what: row.state,
                tone: row.tone,
                opens: Route::ProjectCanvas(place.organisation_id, place.project_id),
            }
        })
}

/// How everything is, in a few words. It is as sure as what was read allows,
/// and the map of the cluster says the same.
pub fn headline(map: &ClusterMap, concerns: &[Concern]) -> (Tone, String) {
    if let Some(worst) = concerns.first() {
        return (worst.tone, text::look_at(concerns.len()));
    }
    let nothing = map.machines.is_empty() && map.waiting.is_empty() && map.elsewhere.is_empty();
    if nothing {
        return (Tone::Idle, text::NOTHING.into());
    }
    map_text::summary(map, true)
}

/// How much there is of each, under the headline.
pub fn amounts(map: &ClusterMap, work: &Work) -> String {
    [
        (map.machines.len(), "machine", "machines"),
        (work.services.len(), "service", "services"),
        (work.vms.len(), "virtual machine", "virtual machines"),
        (work.volumes.len(), "volume", "volumes"),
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
    /// How many machines this is of, and how many it could be of.
    pub measured: usize,
    pub machines: usize,
}

/// How full the machines are that are measured. One that is away is left out,
/// because its numbers are old, and so is one that only runs the cluster and is
/// not measured. Any other without a measurement counts as missing.
pub fn fullness(map: &ClusterMap) -> Fullness {
    let is_measured =
        |machine: &&Machine| machine.processor.used.is_some() && machine.memory.used.is_some();
    let here = map.machines.iter();
    let here = here.filter(|machine| !machine.condition.is_gone());
    let counts = |machine: &&Machine| !machine.only_control || is_measured(machine);
    let here: Vec<_> = here.filter(counts).collect();
    let measured: Vec<_> = here.iter().copied().filter(is_measured).collect();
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
        machines: here.len(),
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
                ("/data", "Shop".into(), danger),
                ("api", "Shop".into(), danger),
            ]
        );
        assert_eq!(concerns[0].what, "Away for 1 minute");
        assert!(concerns.iter().all(|it| !it.what.is_empty()));
        let shop = ONE.parse().unwrap();
        assert_eq!(concerns[0].opens, Route::Node(shop));
        assert_eq!(concerns[1].opens, Route::ProjectCanvas(shop, shop));
        assert!(matches!(concerns[2].opens, Route::Service(..)));
        let headline = headline(&map, &concerns);
        assert_eq!(headline, (danger, "3 things need a look".into()));
    }

    #[test]
    fn the_headline_claims_no_more_than_is_known() {
        let nodes = [node(TWO, "Two", 1_100)];
        let says = |nodes: &[_], work: &Work| {
            let map = draw(nodes, Some(work), 1_100);
            headline(&map, &concerns(&map, work))
        };
        let nothing = Work::default();
        assert_eq!(says(&[], &nothing), (Tone::Idle, text::NOTHING.into()));
        let healthy = (Tone::Active, "Everything is healthy".into());
        assert_eq!(says(&nodes, &nothing), healthy);
        // Its copy has not said yet that it runs.
        let work = Work {
            services: vec![api(vec![on(TWO)], vec![], json!([]))],
            ..Work::default()
        };
        assert_eq!(says(&nodes, &work).0, Tone::Busy);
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
        map.machines[1].condition = Condition::Away(100);
        assert_eq!(says(&map), (Some(0.25), Some(0.25), 1, 1));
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
