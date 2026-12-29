//! What fills a machine: each app on it, as a part of the whole machine.

use std::collections::HashMap;

use canaveral_sdk::types::{Id, MetricsSample, MetricsState, ServiceMetrics};

use super::map::{Gauge, Kind, Machine, Room, Share, Tile};

/// What the copies of each app use now, for the apps that could be read.
pub type Uses = HashMap<Id, ServiceMetrics>;

/// How much of a machine something takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Takes {
    pub processor: Gauge,
    pub memory: Gauge,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fills<'a> {
    /// The app that reserves the most first. The order does not go by what is
    /// in use now, or they would change places all the time.
    pub apps: Vec<(&'a Tile, Takes)>,
    /// What the machine has besides these apps, where that is known: its
    /// system, and what this account may not see.
    pub rest: Takes,
}

/// One of the two things that are measured.
struct Measure {
    sample: fn(&MetricsSample) -> Option<u64>,
    room: fn(Room) -> u64,
}

const PROCESSOR: Measure = Measure {
    sample: |sample| sample.cpu_millicores,
    room: |room| room.processor,
};
const MEMORY: Measure = Measure {
    sample: |sample| sample.memory_bytes,
    room: |room| room.memory,
};

/// The parts that `tile` has of `whole`, which is the whole machine.
fn takes(machine: &Machine, tile: &Tile, uses: &Uses, measure: &Measure, whole: Gauge) -> Gauge {
    let of = |part: Option<u64>, whole: Option<Share>| Share::new(part?, whole?.whole);
    let copies = uses.get(&tile.app).map(|of| of.copies.as_slice());
    let here = copies
        .unwrap_or_default()
        .iter()
        .filter(|copy| copy.node_id == Some(machine.id) && copy.state == MetricsState::Current);
    // One copy that is not measured makes the sum unknown.
    let parts: Option<Vec<_>> = here
        .map(|copy| copy.latest.as_ref().and_then(measure.sample))
        .collect();
    let used = parts
        .filter(|parts| parts.len() == tile.copies && !machine.condition.is_gone())
        .map(|parts| parts.into_iter().fold(0, u64::saturating_add));
    let copies = tile.copies as u64;
    let reserved = tile
        .room
        .map(|each| (measure.room)(each).saturating_mul(copies));
    Gauge {
        used: of(used, whole.used),
        reserved: of(reserved, whole.reserved),
    }
}

/// What is left of `whole` without the `apps`, if each of them is known.
fn rest(whole: Option<Share>, apps: impl Iterator<Item = Option<Share>>) -> Option<Share> {
    let whole = whole?;
    let apps: Option<Vec<_>> = apps.collect();
    let apps = apps?
        .iter()
        .fold(0, |sum: u64, share| sum.saturating_add(share.part));
    // They are measured at different moments, so it can be less than nothing.
    Share::new(whole.part.saturating_sub(apps), whole.whole).filter(|share| share.part > 0)
}

pub fn fills<'a>(machine: &'a Machine, uses: &Uses) -> Fills<'a> {
    let tiles = machine.tiles.iter().filter(|tile| tile.kind == Kind::App);
    let mut apps: Vec<_> = tiles
        .map(|tile| {
            let takes = Takes {
                processor: takes(machine, tile, uses, &PROCESSOR, machine.processor),
                memory: takes(machine, tile, uses, &MEMORY, machine.memory),
            };
            (tile, takes)
        })
        .collect();
    let most = |takes: &Takes| {
        let parts = [takes.processor.reserved, takes.memory.reserved];
        let parts = parts.into_iter().flatten().map(Share::fraction);
        parts.fold(0., f32::max)
    };
    apps.sort_by(|(_, a), (_, b)| most(b).total_cmp(&most(a)));
    let rest = |whole: Gauge, pick: fn(&Takes) -> Gauge| {
        let parts = || apps.iter().map(|(_, takes)| pick(takes));
        let used = whole.used.filter(|_| !machine.condition.is_gone());
        Gauge {
            used: rest(used, parts().map(|part| part.used)),
            reserved: rest(whole.reserved, parts().map(|part| part.reserved)),
        }
    };
    let rest = Takes {
        processor: rest(machine.processor, |takes| takes.processor),
        memory: rest(machine.memory, |takes| takes.memory),
    };
    Fills { apps, rest }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::{
        look::Tone,
        map::{Condition, Shape},
    };

    const GIB: u64 = 1 << 30;

    fn id(index: usize) -> Id {
        format!("2c000000-0000-4000-8000-{index:012}")
            .parse()
            .unwrap()
    }

    fn tile(index: usize, kind: Kind, copies: usize, room: Option<Room>) -> Tile {
        Tile {
            app: id(index),
            kind,
            name: Some(format!("app {index}")),
            colour: 0,
            copies,
            bytes: None,
            room,
            keeps_data: false,
            removing: false,
            tone: Tone::Active,
            project: None,
            opens: None,
        }
    }

    fn gauge(used: Option<u64>, reserved: Option<u64>, whole: u64) -> Gauge {
        Gauge {
            used: used.and_then(|part| Share::new(part, whole)),
            reserved: reserved.and_then(|part| Share::new(part, whole)),
        }
    }

    fn machine(tiles: Vec<Tile>) -> Machine {
        Machine {
            id: id(100),
            name: "One".into(),
            shape: Shape::Plain,
            control: false,
            cpus: 4,
            memory_bytes: 8 * GIB,
            reported_at: 100,
            condition: Condition::Working,
            takes_apps: true,
            only_control: false,
            processor: gauge(Some(3000), Some(2000), 4000),
            memory: gauge(Some(6 * GIB), Some(5 * GIB), 8 * GIB),
            unmeasured: None,
            disk: None,
            tiles,
            unseen: false,
            vms: false,
            vm_disks: false,
            public: false,
            empty: false,
        }
    }

    fn answer(copies: serde_json::Value) -> ServiceMetrics {
        serde_json::from_value(json!({ "now": 100, "copies": copies })).unwrap()
    }

    fn copy(replica: u64, node: Id, processor: u64, gib: u64) -> serde_json::Value {
        json!({ "replica": replica, "nodeId": node, "state": "current",
                "latest": { "at": 100, "cpuMillicores": processor, "memoryBytes": gib * GIB } })
    }

    fn room(processor: u64, gib: u64) -> Option<Room> {
        Some(Room {
            processor,
            memory: gib * GIB,
        })
    }

    #[test]
    fn each_app_is_a_part_of_the_machine_and_the_biggest_is_first() {
        let machine = machine(vec![
            tile(1, Kind::Volume, 1, None),
            tile(2, Kind::App, 1, room(400, 1)),
            tile(3, Kind::App, 2, room(500, 2)),
        ]);
        // The third copy is on another machine.
        let three = json!([
            copy(0, id(100), 1000, 1),
            copy(1, id(100), 800, 2),
            copy(2, id(101), 900, 7),
        ]);
        let two = json!([copy(0, id(100), 200, 1)]);
        let uses = Uses::from([(id(2), answer(two)), (id(3), answer(three))]);
        let Fills { apps, rest } = fills(&machine, &uses);
        let [(first, most), (second, least)] = apps[..] else {
            panic!("a volume takes neither: {apps:?}");
        };
        assert_eq!((first.app, second.app), (id(3), id(2)));
        assert_eq!(most.processor, gauge(Some(1800), Some(1000), 4000));
        assert_eq!(most.memory, gauge(Some(3 * GIB), Some(4 * GIB), 8 * GIB));
        assert_eq!(least.processor, gauge(Some(200), Some(400), 4000));
        assert_eq!(rest.processor, gauge(Some(1000), Some(600), 4000));
        // All that is reserved is of these apps.
        assert_eq!(rest.memory, gauge(Some(2 * GIB), None, 8 * GIB));
    }

    #[test]
    fn what_is_not_measured_is_not_made_up() {
        let mut machine = machine(vec![
            tile(2, Kind::App, 1, room(400, 1)),
            tile(3, Kind::App, 2, room(500, 2)),
        ]);
        let known = answer(json!([copy(0, id(100), 200, 1)]));
        // One of two copies is not measured.
        let half = answer(json!([
            copy(0, id(100), 1000, 1),
            { "replica": 1, "nodeId": id(100), "state": "none", "reason": "starting" },
        ]));
        let read = Uses::from([(id(2), known.clone())]);
        for uses in [
            Uses::from([(id(2), known), (id(3), half)]),
            // The other app was not read, or may not be.
            read.clone(),
        ] {
            let Fills { apps, rest } = fills(&machine, &uses);
            assert_eq!(apps[0].1.memory, gauge(None, Some(4 * GIB), 8 * GIB));
            assert_eq!(apps[1].1.memory.used, Share::new(GIB, 8 * GIB));
            // So what is left of the machine is not known either.
            assert_eq!(rest.processor, gauge(None, Some(600), 4000));
        }
        // Nobody knows what is in use on a machine that is away.
        machine.condition = Condition::Away(600);
        machine.tiles.pop();
        let Fills { apps, rest } = fills(&machine, &read);
        assert_eq!(apps[0].1.processor, gauge(None, Some(400), 4000));
        assert_eq!(rest.processor.used, None);
    }
}
