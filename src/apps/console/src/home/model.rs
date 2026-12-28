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

/// How full all machines are together, from those that are measured: the
/// processor and the memory, each from 0 to 1. Without a measurement of each
/// machine that runs apps it is not known, because the rest would look free. One
/// that only runs the cluster may never be measured, and is then left out.
pub fn fullness(map: &ClusterMap) -> (Option<f32>, Option<f32>) {
    let sum = |pick: fn(&Machine) -> Gauge| {
        let machines = map.machines.iter();
        let mut machines = machines.filter(|machine| {
            let left_out = machine.only_control && pick(machine).used.is_none();
            !machine.condition.is_gone() && !left_out
        });
        let (part, whole) = machines.try_fold((0_u64, 0_u64), |(part, whole), machine| {
            let used = pick(machine).used?;
            Some((part.checked_add(used.part)?, whole.checked_add(used.whole)?))
        })?;
        (whole > 0).then(|| (part as f64 / whole as f64) as f32)
    };
    (
        sum(|machine| machine.processor),
        sum(|machine| machine.memory),
    )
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
        Share,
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
        // Its copy has not said how it is.
        let work = Work {
            services: vec![api(vec![on(TWO)], vec![], json!([]))],
            ..Work::default()
        };
        assert_eq!(says(&nodes, &work).0, Tone::Idle);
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
    fn all_machines_are_as_full_as_those_that_are_measured_say() {
        let nodes = [node(ONE, "One", 1_100), node(TWO, "Two", 1_100)];
        let mut map = draw(&nodes, None, 1_100);
        assert_eq!(fullness(&map), (None, None));
        map.machines[0].processor.used = Share::new(1_000, 4_000);
        map.machines[0].memory.used = Share::new(1, 4);
        // The other one may be full.
        assert_eq!(fullness(&map), (None, None));
        map.machines[1].processor.used = Share::new(3_000, 4_000);
        assert_eq!(fullness(&map), (Some(0.5), None));
        // It runs no apps, so it is not one of those that fill up.
        map.machines[1].only_control = true;
        assert_eq!(fullness(&map), (Some(0.5), Some(0.25)));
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
