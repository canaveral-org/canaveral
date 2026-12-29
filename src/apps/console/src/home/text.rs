//! What Home says.

use super::model::Fullness;
use crate::model::{look::Tone, text::map};

pub const LOADING: &str = "Looking at everything that runs…";
/// Nothing runs that this person can see.
pub const NOTHING: &str = "Nothing runs yet";
pub const CONCERNS: &str = "Needs a look";
pub const MACHINE: &str = "Machine";
pub const MACHINES: &str = "Machines";
pub const PROJECTS: &str = "Projects";
pub const ALL_PROJECTS: &str = "All projects";
pub const NO_PROJECTS: &str = "No projects yet";
pub const NO_PROJECTS_THEN: &str =
    "A project holds the apps that belong together. Make the first one under Projects.";

/// The headline when `count` things are not as they should be.
pub fn look_at(count: usize) -> String {
    match count {
        1 => "1 thing needs a look".into(),
        count => format!("{count} things need a look"),
    }
}

/// The same where some projects are hidden from them.
pub const NOTHING_SEEN: &str = "Nothing runs that you can see";
/// The headline when all is well, where some projects are hidden.
pub const SEEN_HEALTHY: &str = "Everything you can see is healthy";
/// The same where nobody knows how each machine is.
pub const SEEN_NO_ATTENTION: &str = "Nothing you can see needs attention";
/// An address does not take traffic yet, or not any more.
pub const ADDRESSES_NOT_READY: &str = "not every address is ready";
/// Nothing says how an address does.
pub const ADDRESSES_UNCHECKED: &str = "not every address could be checked";

/// The headline when all is well but for this. `all` says that nothing is hidden
/// from them.
pub fn healthy_but(all: bool, but: &str) -> String {
    let healthy = if all {
        "Healthy"
    } else {
        "What you can see is healthy"
    };
    format!("{healthy}, but {but}")
}

/// How a virtual machine does that is not well.
pub fn vm(tone: Tone) -> &'static str {
    match tone {
        Tone::Danger => "Stopped",
        _ => "Its machine does not answer",
    }
}

/// Said below as many as Home shows.
pub fn more(count: usize) -> String {
    match count {
        1 => "1 more needs a look".into(),
        count => format!("{count} more need a look"),
    }
}

/// Below the rings, unless they are of every machine.
pub fn measured(full: &Fullness) -> Option<String> {
    (full.measured > 0 && full.measured < full.machines)
        .then(|| format!("{} of {} machines measured", full.measured, full.machines))
}

/// The card of the machines, for a screen reader.
pub fn open_cluster(full: &Fullness, machines: &[String]) -> String {
    let percent = |name: &str, share: Option<f32>| {
        share.map(|share| format!("{name} {:.0}% in use together", share * 100.))
    };
    let together = [
        percent(map::PROCESSOR, full.processor),
        percent(map::MEMORY, full.memory),
        measured(full),
    ];
    let mut parts = vec!["Open the cluster".to_owned()];
    parts.extend(together.into_iter().flatten());
    parts.extend(machines.iter().cloned());
    parts.join(". ")
}
