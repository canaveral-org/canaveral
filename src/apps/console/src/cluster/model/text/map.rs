//! What the map of the cluster says.

use std::collections::BTreeMap;

use super::{
    super::{
        fills::Takes,
        format,
        look::Tone,
        map::{
            ClusterMap, Condition, Gauge, Kind, Machine, Reason, Share, Tile, Unmeasured, Waiting,
        },
        usage::{MachineHour, Measure},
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
/// What the rings and the marks on them count.
pub const RINGS: &str = "Ring: in use · Mark: reserved";
/// A machine that only runs the cluster, where the others have their rings.
pub const NO_APPS: &str = "Takes no apps";
pub const REMOVING: &str = "Being removed";
/// A machine whose budget for apps is nothing.
pub const NO_ROOM_SET: &str = "No room set aside for new apps";
pub const NOT_REPORTED: &str = "Not reported";
pub const NOTHING_HERE: &str = "Nothing runs here";
pub const HEALTHY: &str = "Healthy";
/// The headline when nothing is wrong, but nobody knows how each machine is.
pub const NO_ATTENTION: &str = "Nothing needs attention";
/// At Remove, for a machine that is away with work on it.
pub const REMOVE_AWAY: &str =
    "Nobody can see whether its apps still run there. If it may come back, wait for it.";
/// Beside a ring without a number.
pub const USE_UNKNOWN: &str = "Use not known";
pub const RUNS_HERE: &str = "Runs here";
/// In the panel of a machine that the map does not have, or not yet.
pub const STATE_UNKNOWN: &str = "The state of this machine is not known right now.";
/// Without tiles, where that does not say that nothing runs.
pub const NOT_KNOWN_HERE: &str = "What runs here is not known in full.";
pub const WAITING: &str = "Work without a machine";
pub const ELSEWHERE: &str = "Machine not known";
pub const ELSEWHERE_WHY: &str = "The cluster does not say yet on which machine these are.";
pub const WORK_LOADING: &str = "Looking for what runs…";
/// Back on the map, while it still shows what it said before.
pub const CATCHING_UP: &str = "Shown as it was before. Looking again…";
pub const WORK_FAILED: &str = "What runs on the machines could not be read.";
pub const METRICS_FAILED: &str = "What the machines use could not be read.";
pub const USAGE_FAILED: &str = "What is reserved on the machines could not be read.";
pub const HOUR_FAILED: &str = "What it used in the last hour could not be read.";
/// Below the charts of a machine.
pub const HOUR: &str = "Last hour";
pub const USES_FAILED: &str = "What each app uses could not be read.";
pub const APPS: &str = "Apps";
/// What fills a machine besides the apps that are listed.
pub const REST: &str = "Everything else";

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

/// What the panel says beside a ring.
#[derive(Debug, PartialEq, Eq)]
pub struct Amounts {
    /// Short lines, because there is little room: "1.5 of 8 CPUs" and
    /// "2 reserved".
    pub drawn: Vec<String>,
    /// The same in full: "1.5 of 8 CPUs in use, 2 reserved".
    pub spoken: String,
}

fn amounts(gauge: Gauge, amount: fn(u64) -> String, unit: &str, whole: String) -> Amounts {
    let part = |share: Option<Share>| share.map(|share| amount(share.part));
    let used = part(gauge.used).map(|part| format!("{part} of {whole}"));
    let reserved = part(gauge.reserved);
    let short = reserved.as_ref();
    let short = short.map(|part| format!("{part}{unit} reserved"));
    let spoken = match (&used, &reserved, &short) {
        (Some(used), _, Some(short)) => format!("{used} in use, {short}"),
        (Some(used), ..) => format!("{used} in use"),
        // How much there is stays known.
        (None, Some(part), _) => format!("{USE_UNKNOWN}, {part} of {whole} reserved"),
        (None, None, _) => USE_UNKNOWN.into(),
    };
    // Below an amount with its unit there is no room to say it again.
    let below = match (&used, &reserved) {
        (Some(_), Some(part)) => Some(format!("{part} reserved")),
        _ => short,
    };
    let first = used.unwrap_or_else(|| USE_UNKNOWN.into());
    Amounts {
        drawn: std::iter::once(first).chain(below).collect(),
        spoken,
    }
}

fn whole(gauge: Gauge) -> u64 {
    let known = gauge.used.or(gauge.reserved);
    known.map_or(0, |share| share.whole)
}

pub fn processor(gauge: Gauge) -> Amounts {
    let cpus = |cpu| amount(cpu as f64 / 1000.);
    amounts(gauge, cpus, "", format::cpu(whole(gauge)))
}

pub fn memory_part(gauge: Gauge) -> Amounts {
    let gigabytes = |bytes| amount(bytes as f64 / GIB);
    amounts(gauge, gigabytes, " GB", memory(whole(gauge)))
}

/// Why a card has no numbers, in a few words. The panel has the whole
/// sentence of the installation.
pub fn unmeasured(why: &Unmeasured) -> &'static str {
    use canaveral_sdk::types::MetricsReason::*;
    match why.reason {
        Some(Starting) => "First numbers are on their way",
        Some(UnsupportedPlatform) => "Use is not measured on a Mac yet",
        Some(NotMeasured) => "Needs an update to show its use",
        Some(WrongClock) => "Its clock is wrong, so its use is not known",
        Some(NotReceived) => "Has stopped sending its use",
        _ => USE_UNKNOWN,
    }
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
        Condition::Control => CONTROL,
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
        Condition::Unreported => "Health not reported",
        Condition::Overcommitted => "More reserved than it may hold",
    };
    Some(text.into())
}

/// In the panel of a machine that is away.
pub fn last_known(machine: &Machine) -> String {
    let at = format::moment(machine.reported_at);
    format!("Last heard from on {at}. This may have changed since.")
}

/// A chart in words, such as "Memory in the last hour: at most 97%, nothing for
/// the last 12 minutes".
pub fn hour(name: &str, hour: &MachineHour, measure: Measure) -> String {
    let peak = hour
        .peak(measure)
        .map(|share| format!("at most {}%", share.percent()));
    let peak = peak.unwrap_or_else(|| "not known".into());
    let silent = hour.silent().map(|seconds| {
        let minutes = count((seconds / 60) as usize, "minute", "minutes");
        format!(", nothing for the last {minutes}")
    });
    format!(
        "{name} in the last hour: {peak}{}",
        silent.unwrap_or_default()
    )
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

/// What a machine is, below how it is.
pub fn about_below(machine: &Machine) -> String {
    match machine.condition {
        Condition::Control => parts(None, machine),
        _ => about(machine),
    }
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
        Tone::Active => "healthy",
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

/// The app that is lit up and where it runs, such as "web" and "is on 3
/// machines".
pub fn spread(item: &Tile, machines: usize) -> [String; 2] {
    let place = match machines {
        0 => "is on no known machine".into(),
        1 => "is on 1 machine".into(),
        machines => format!("is on {machines} machines"),
    };
    [tile(item).to_string(), place]
}

/// The button that lights up an app wherever it is, or stops that.
pub fn light(item: &Tile, lit: bool) -> String {
    let name = tile(item);
    if lit {
        format!("Stop lighting up {name}")
    } else {
        format!("Light up {name}")
    }
}

/// The button that opens what a tile stands for.
pub fn open_tile(item: &Tile) -> String {
    match &item.project {
        Some(project) => format!("Open {} of {project}", tile(item)),
        None => format!("Open {}", tile(item)),
    }
}

/// Such as "Memory 40% in use, 25% reserved", or nothing if neither is known.
fn percents(name: &str, gauge: Gauge) -> Option<String> {
    let used = gauge
        .used
        .map(|share| format!("{}% in use", share.percent()));
    let reserved = gauge.reserved;
    let reserved = reserved.map(|share| format!("{}% reserved", share.percent()));
    let said: Vec<_> = used.into_iter().chain(reserved).collect();
    (!said.is_empty()).then(|| format!("{name} {}", said.join(", ")))
}

/// What `name` takes of its machine, for a screen reader.
pub fn takes(name: String, takes: &Takes) -> String {
    let parts = [
        Some(name),
        percents(PROCESSOR, takes.processor),
        percents(MEMORY, takes.memory),
    ];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    parts.join(". ")
}

/// All that a card shows, for a screen reader.
pub fn machine_name(machine: &Machine) -> String {
    let mut parts = vec![machine.name.clone(), about(machine)];
    parts.extend(match machine.condition {
        Condition::Working => Some(HEALTHY.into()),
        // What it is says so already.
        Condition::Control => None,
        other => condition(other),
    });
    if machine.only_control {
        parts.push(NO_APPS.into());
    }
    for (name, gauge) in [(PROCESSOR, machine.processor), (MEMORY, machine.memory)] {
        let reserved = gauge.reserved.filter(|_| !machine.only_control);
        parts.extend(percents(name, Gauge { reserved, ..gauge }));
    }
    if let Some(why) = &machine.unmeasured {
        let message = why.message.as_deref();
        let message = message.map(|message| message.trim_end_matches('.'));
        parts.push(message.unwrap_or(unmeasured(why)).into());
    }
    if !machine.only_control {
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
    let text = waiting_cause(reason);
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    format!("{}{}.", first.unwrap_or_default(), letters.as_str())
}

fn waiting_cause(reason: &Reason) -> String {
    match reason {
        Reason::Blocked(reason) => permanent::block_reason(reason),
        Reason::Choosing => "choosing a machine".into(),
    }
}

fn waiting_summary(waiting: &[Waiting]) -> impl Iterator<Item = (Tone, String)> {
    let mut groups = BTreeMap::<_, BTreeMap<_, _>>::new();
    for item in waiting {
        groups
            .entry((item.tile.tone, waiting_cause(&item.reason)))
            .or_default()
            .entry(item.tile.app)
            .or_insert_with(|| tile(&item.tile));
    }
    groups.into_iter().map(|((tone, cause), names)| {
        let subject = if names.len() == 1 {
            names.into_values().next().unwrap()
        } else {
            format!("{} apps", names.len())
        };
        (tone, format!("{subject}: {cause}"))
    })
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
    let mut parts = Vec::new();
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
            // One that only runs the cluster never says it, and that is right.
            machines(|condition| condition == Condition::Unreported),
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
            parts.push((tone, count(number, one, many)));
        }
    }
    parts.extend(waiting_summary(&map.waiting));
    parts.sort_by_key(|(tone, _)| std::cmp::Reverse(*tone));
    if let Some((worst, _)) = parts.first() {
        return (
            *worst,
            parts
                .iter()
                .map(|(_, words)| words.as_str())
                .collect::<Vec<_>>()
                .join(" · "),
        );
    }
    let text = if machines(|condition| condition == Condition::Unheard) > 0 {
        NO_ATTENTION
    } else if work_known {
        "Everything is healthy"
    } else {
        "Every machine is healthy"
    };
    (Tone::Active, text.into())
}

/// Said when the account cannot see inside some projects.
pub fn hidden(projects: u64) -> Option<String> {
    match projects {
        0 => None,
        1 => Some("1 project is hidden from you".into()),
        projects => Some(format!("{projects} projects are hidden from you")),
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
        let share = |part, whole| Some(Share { part, whole });
        let used = |used| Gauge {
            used,
            reserved: None,
        };
        let cpus = |part, whole| processor(used(share(part, whole))).spoken;
        assert_eq!(cpus(1_680, 8_000), "1.7 of 8 CPUs in use");
        assert_eq!(cpus(20, 1_000), "0.1 of 1 CPU in use");
        assert_eq!(cpus(0, 4_000), "0 of 4 CPUs in use");
        assert_eq!(cpus(9_970, 64_000), "10 of 64 CPUs in use");
        let gib = |tenths: u64| tenths * (1 << 30) / 10;
        let both = memory_part(Gauge {
            used: share(gib(64), gib(80)),
            reserved: share(gib(20), gib(80)),
        });
        assert_eq!(both.spoken, "6.4 of 8 GB in use, 2 GB reserved");
        assert_eq!(both.drawn, ["6.4 of 8 GB", "2 reserved"]);
        let reserved = memory_part(Gauge {
            used: None,
            reserved: share(gib(1_056), gib(2_560)),
        });
        let spoken = "Use not known, 106 of 256 GB reserved";
        assert_eq!(reserved.spoken, spoken);
        assert_eq!(reserved.drawn, [USE_UNKNOWN, "106 GB reserved"]);
        let none = processor(Gauge::default());
        assert_eq!((none.spoken.as_str(), none.drawn.len()), (USE_UNKNOWN, 1));
    }
}
