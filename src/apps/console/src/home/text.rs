//! What Home says.

use crate::model::look::Tone;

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

/// The card of the machines, for a screen reader.
pub fn open_cluster(machines: &[String]) -> String {
    format!("Open the cluster. {}", machines.join(". "))
}
