//! What the map of the cluster says.

use std::collections::BTreeMap;

use super::{
    super::{
        format,
        map::{ClusterMap, Condition, Kind, Machine, Reason, Share, Tile, Waiting},
        tone::Tone,
    },
    permanent,
};

pub const MAP: &str = "Machines of the cluster";
pub const LOADING: &str = "Looking for the machines…";
pub const EMPTY: &str = "No machine has joined the cluster yet.";
pub const ADD: &str = "Add a machine";
pub const PROCESSOR: &str = "Processor";
pub const MEMORY: &str = "Memory";
pub const DISK: &str = "Disk";
/// What the rings count.
pub const RESERVED: &str = "Rings show what is reserved";
/// A machine that only runs the cluster, where the others have their rings.
pub const NO_APPS: &str = "Takes no apps";
pub const REMOVING: &str = "Being removed";
/// A machine whose budget for apps is nothing.
pub const NO_ROOM_SET: &str = "No room set aside for new apps";
pub const NOT_REPORTED: &str = "Not reported";
pub const NOTHING_HERE: &str = "Nothing runs here";
pub const HEALTHY: &str = "Healthy";
/// In the panel of a machine that is away.
pub const LAST_KNOWN: &str = "This is what it said last. It may have changed since.";
/// At Remove, for a machine that is away with work on it.
pub const REMOVE_AWAY: &str =
    "Nobody can see whether its apps still run there. If it may come back, wait for it.";
/// Below an amount, which is what a ring shows.
pub const RESERVED_PART: &str = "reserved";
pub const RUNS_HERE: &str = "Runs here";
/// In the panel of a machine that the map does not have, or not yet.
pub const STATE_UNKNOWN: &str = "The state of this machine is not known right now.";
/// Without tiles, where that does not say that nothing runs.
pub const NOT_KNOWN_HERE: &str = "What runs here is not known in full.";
pub const WAITING: &str = "Waiting for a machine";
pub const ELSEWHERE: &str = "Machine not known";
pub const ELSEWHERE_WHY: &str = "The cluster does not say yet on which machine these are.";
pub const WORK_LOADING: &str = "Looking for what runs…";
pub const WORK_FAILED: &str = "What runs on the machines could not be read.";
pub const USAGE_FAILED: &str = "What is reserved on the machines could not be read.";
pub const APPS: &str = "Apps";

fn count(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

const GIB: f64 = (1_u64 << 30) as f64;

/// A size in whole gigabytes, as it is written on a machine.
pub fn memory(bytes: u64) -> String {
    let whole = (bytes as f64 / GIB).round();
    if whole < 1. {
        format::bytes(bytes)
    } else {
        format!("{whole} GB")
    }
}

/// The same words, with each amount and its unit on one line.
pub fn unbroken(text: &str) -> String {
    let text = text.replace(" GB", "\u{a0}GB");
    text.replace(" CPU", "\u{a0}CPU")
}

/// One digit after the point below ten, where it matters beside a ring.
fn amount(value: f64) -> String {
    let tenths = (value * 10.).round() / 10.;
    if tenths >= 10. {
        format!("{value:.0}")
    } else if value > 0. && tenths == 0. {
        "0.1".into()
    } else {
        format!("{tenths}")
    }
}

/// A part of the processors, such as "1.5 of 8 CPUs".
pub fn processor(share: Share) -> String {
    let part = amount(share.part as f64 / 1000.);
    format!("{part} of {}", format::cpu(share.whole))
}

/// A part of the memory, such as "6.4 of 8 GB".
pub fn memory_part(share: Share) -> String {
    let part = amount(share.part as f64 / (1_u64 << 30) as f64);
    format!("{part} of {}", memory(share.whole))
}

/// A part of a disk, such as "93 of 200 GB".
pub fn disk(share: Share) -> String {
    let terabytes = |bytes: u64| {
        let text = format!("{:.1}", bytes as f64 / GIB / 1024.);
        text.strip_suffix(".0").map_or(text.clone(), str::to_owned)
    };
    if share.whole as f64 >= 1000. * GIB {
        let (part, whole) = (terabytes(share.part), terabytes(share.whole));
        return format!("{part} of {whole} TB");
    }
    let (part, whole) = (memory(share.part), memory(share.whole));
    match (part.strip_suffix(" GB"), whole.strip_suffix(" GB")) {
        (Some(part), Some(whole)) => format!("{part} of {whole} GB"),
        _ => format!("{part} of {whole}"),
    }
}

/// How a machine is, where there is something to say.
pub fn condition(condition: Condition) -> Option<String> {
    let text = match condition {
        Condition::Working => return None,
        Condition::Removed => "Removed",
        Condition::Joining => "Joining",
        Condition::Away(seconds) => {
            // The largest unit says enough: "2 hours".
            let time = format::duration(seconds);
            let time: Vec<_> = time.split(' ').take(2).collect();
            return Some(format!("Away for {}", time.join(" ")));
        }
        Condition::Unwell => "Has a problem",
        Condition::Fenced => "Kept out of the cluster",
        Condition::Draining => "Takes no new work",
        Condition::Unheard => "State not known",
        Condition::Overcommitted => "More reserved than it may hold",
    };
    Some(text.into())
}

pub const CONTROL: &str = "Runs the cluster";

/// What a machine is, such as "Runs the cluster · 8 CPUs · 16 GB".
pub fn about(machine: &Machine) -> String {
    let control = machine.control.then(|| CONTROL.to_owned());
    parts(control, machine)
}

/// What the card of a machine that only runs the cluster says instead of how
/// full it is, such as "Takes no apps · 8 CPUs · 16 GB".
pub fn no_apps(machine: &Machine) -> String {
    parts(Some(NO_APPS.into()), machine)
}

fn parts(first: Option<String>, machine: &Machine) -> String {
    let mut parts: Vec<_> = first.into_iter().collect();
    if machine.cpus > 0 {
        parts.push(format::cpu(machine.cpus.saturating_mul(1000)));
    }
    if machine.memory_bytes > 0 {
        parts.push(memory(machine.memory_bytes));
    }
    parts.join(" · ")
}

pub fn tile(tile: &Tile) -> String {
    match (tile.kind, &tile.name) {
        (Kind::Volume, Some(name)) => format!("{name} data"),
        (Kind::Volume, None) if tile.removing => REMOVING.into(),
        (Kind::Volume, None) => "Unused volume".into(),
        (_, name) => name.clone().unwrap_or_default(),
    }
}

fn tone(tone: Tone) -> &'static str {
    match tone {
        Tone::Good => "healthy",
        Tone::Idle => "state not known",
        Tone::Busy => "changing",
        Tone::Warning => "needs attention",
        Tone::Danger => "has a problem",
    }
}

/// A tile in full, such as "api, 2 copies, healthy".
pub fn tile_name(item: &Tile) -> String {
    let mut parts = match (item.kind, &item.name) {
        // What it is, because its icon does not say so here.
        (Kind::Volume, None) if item.removing => vec!["Volume".into()],
        _ => vec![tile(item)],
    };
    match item.kind {
        Kind::App if item.copies > 1 => parts.push(format!("{} copies", item.copies)),
        Kind::App => {}
        Kind::Vm => parts.push("virtual machine".into()),
        Kind::Volume => parts.extend(item.bytes.map(memory)),
    }
    parts.push(if item.removing {
        REMOVING.to_lowercase()
    } else {
        tone(item.tone).into()
    });
    parts.join(", ")
}

/// The button that opens what a tile stands for.
pub fn open_tile(item: &Tile) -> String {
    match &item.project {
        Some(project) => format!("Open {} of {project}", tile(item)),
        None => format!("Open {}", tile(item)),
    }
}

/// All that a card shows, for a screen reader.
pub fn machine_name(machine: &Machine) -> String {
    let mut parts = vec![machine.name.clone(), about(machine)];
    parts.push(condition(machine.condition).unwrap_or_else(|| HEALTHY.into()));
    if machine.only_control {
        parts.push(NO_APPS.into());
    } else {
        for (name, share) in [(PROCESSOR, machine.processor), (MEMORY, machine.memory)] {
            if let Some(share) = share {
                parts.push(format!("{name} {}% reserved", share.percent()));
            }
        }
        if let Some(share) = machine.disk {
            parts.push(format!("{DISK} {} used", disk(share)));
        }
        if !machine.takes_apps {
            parts.push(NO_ROOM_SET.into());
        }
    }
    if !machine.tiles.is_empty() {
        let tiles: Vec<_> = machine.tiles.iter().map(tile_name).collect();
        parts.push(format!("Runs {}", tiles.join("; ")));
    } else if machine.empty && !machine.only_control {
        parts.push(NOTHING_HERE.into());
    }
    parts.join(". ")
}

/// Why something waits, in a sentence.
pub fn reason(reason: &Reason) -> String {
    use canaveral_sdk::types::PlacementBlockReason::*;
    match reason {
        Reason::Choosing => "A machine is being chosen.".into(),
        Reason::Blocked(NoEligibleHost) => "No machine can take it.".into(),
        Reason::Blocked(InsufficientBudget) => "No machine has enough room left.".into(),
        Reason::Blocked(ArchitectureMismatch) => "No machine has the processor it needs.".into(),
        Reason::Blocked(reason) => {
            // The rest of the Console says node.
            let text = permanent::block_reason(reason).replace("node", "machine");
            let mut letters = text.chars();
            let first = letters.next().map(|first| first.to_uppercase().to_string());
            format!("{}{}.", first.unwrap_or_default(), letters.as_str())
        }
    }
}

pub fn waiting_name(waiting: &Waiting) -> String {
    let copies = match waiting.tile.copies {
        1 => String::new(),
        copies => format!(", {copies} copies"),
    };
    format!(
        "{}{copies}. {}",
        tile(&waiting.tile),
        reason(&waiting.reason)
    )
}

/// How the whole cluster is, in a few words. `work_known` says whether what
/// runs is known too.
pub fn summary(map: &ClusterMap, work_known: bool) -> (Tone, String) {
    let machines = |matches: fn(Condition) -> bool| {
        map.machines
            .iter()
            .filter(|machine| matches(machine.condition))
            .count()
    };
    let away = machines(|condition| matches!(condition, Condition::Away(_)));
    let troubled = machines(|condition| {
        matches!(
            condition,
            Condition::Unwell | Condition::Fenced | Condition::Overcommitted
        )
    });
    let tiles = map
        .machines
        .iter()
        .flat_map(|machine| &machine.tiles)
        .chain(&map.elsewhere);
    // The worst of each app, and of each volume that no app uses.
    let mut found = BTreeMap::new();
    for tile in tiles {
        let volume = tile.kind == Kind::Volume && tile.name.is_none();
        let worst = found.entry((volume, tile.app)).or_insert(tile.tone);
        *worst = tile.tone.max(*worst);
    }
    let things = |volume: bool, matches: fn(Tone) -> bool| {
        let same = |((is, _), tone): &(&(bool, _), &Tone)| *is == volume && matches(**tone);
        found.iter().filter(same).count()
    };
    let broken: fn(Tone) -> bool = |tone| tone >= Tone::Warning;
    let changing: fn(Tone) -> bool = |tone| tone == Tone::Busy;
    // A machine that is away explains why nobody knows how its apps are.
    let unknown: fn(Tone) -> bool = if away > 0 {
        |_| false
    } else {
        |tone| tone == Tone::Idle
    };
    let mut waiting: Vec<_> = map.waiting.iter().map(|waiting| waiting.tile.app).collect();
    waiting.sort_unstable();
    waiting.dedup();
    let mut parts = Vec::new();
    let mut worst = Tone::Good;
    for (number, one, many, tone) in [
        (away, "machine is away", "machines are away", Tone::Danger),
        (
            troubled,
            "machine needs attention",
            "machines need attention",
            Tone::Warning,
        ),
        (
            things(false, broken),
            "app needs attention",
            "apps need attention",
            Tone::Warning,
        ),
        (
            things(true, broken),
            "volume needs attention",
            "volumes need attention",
            Tone::Warning,
        ),
        (
            waiting.len(),
            "app waits for a machine",
            "apps wait for a machine",
            Tone::Warning,
        ),
        (
            machines(|condition| condition == Condition::Joining),
            "machine is joining",
            "machines are joining",
            Tone::Busy,
        ),
        (
            machines(|condition| condition == Condition::Draining),
            "machine takes no new work",
            "machines take no new work",
            Tone::Busy,
        ),
        (
            things(false, changing),
            "app is changing",
            "apps are changing",
            Tone::Busy,
        ),
        (
            things(true, changing),
            "volume is changing",
            "volumes are changing",
            Tone::Busy,
        ),
        (
            machines(|condition| condition == Condition::Unheard),
            "machine does not say how it is",
            "machines do not say how they are",
            Tone::Idle,
        ),
        (
            things(false, unknown),
            "app has an unknown state",
            "apps have an unknown state",
            Tone::Idle,
        ),
        (
            things(true, unknown),
            "volume has an unknown state",
            "volumes have an unknown state",
            Tone::Idle,
        ),
    ] {
        if number > 0 {
            parts.push(count(number, one, many));
            worst = worst.max(tone);
        }
    }
    if !parts.is_empty() {
        return (worst, parts.join(" · "));
    }
    let text = if work_known {
        "Everything is healthy"
    } else {
        "Every machine is healthy"
    };
    (Tone::Good, text.into())
}

/// Said when the account cannot see inside some projects.
pub fn hidden(projects: u64) -> Option<String> {
    match projects {
        0 => None,
        1 => Some("What runs in 1 project is not drawn, because you have no access to it.".into()),
        projects => Some(format!(
            "What runs in {projects} projects is not drawn, because you have no access to them."
        )),
    }
}

/// How many more tiles a card has than it shows.
pub fn more(tiles: usize) -> String {
    format!("+{tiles}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_agrees_with_its_ring() {
        let share = |part, whole| Share { part, whole };
        assert_eq!(processor(share(1_680, 8_000)), "1.7 of 8 CPUs");
        assert_eq!(processor(share(20, 1_000)), "0.1 of 1 CPU");
        assert_eq!(processor(share(0, 4_000)), "0 of 4 CPUs");
        assert_eq!(processor(share(9_970, 64_000)), "10 of 64 CPUs");
        let gib = |tenths: u64| tenths * (1 << 30) / 10;
        assert_eq!(memory_part(share(gib(64), gib(80))), "6.4 of 8 GB");
        assert_eq!(memory_part(share(gib(1_056), gib(2_560))), "106 of 256 GB");
    }
}
