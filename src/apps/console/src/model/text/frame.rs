pub const FIND: &str = "Find or do";
pub const FIND_HINT: &str = "Find by name or enter an action";
pub const FIND_MAC: &str = "⌘K";
pub const FIND_OTHER: &str = "Ctrl K";
pub const CANVAS: &str = "Project canvas";
pub const CLUSTER: &str = "Cluster connection";
pub const CONNECTED: &str = "Connected";
pub const SIGNED_OUT: &str = "Signed out";
pub const SESSION_ENDED: &str = "Session ended";
pub const CONNECTION_LOST: &str = "Connection lost";
pub const CONNECT_ANOTHER: &str = "Connect to another";
pub const MANAGE_CONNECTIONS: &str = "Manage connections";
pub const ALL_PROJECTS: &str = "All projects";
pub const PROJECTS_LOADING: &str = "Reading projects…";
pub const PROJECTS_FAILED: &str = "Could not read projects";
pub const ACCOUNT: &str = "Account";
pub const WAIT: &str = "Wait for the connection to finish.";
pub const READING: &str = "Still looking for things…";
pub const INCOMPLETE: &str = "Some things could not be read.";
pub const THINGS: &str = "Things";
pub const ACTIONS: &str = "Actions";
pub const NO_RESULTS: &str = "Nothing found.";

pub fn results(count: usize) -> String {
    if count == 1 {
        "One result".into()
    } else {
        format!("{count} results")
    }
}

pub fn account(name: &str) -> String {
    format!("{ACCOUNT}, {name}")
}

pub fn cluster(name: &str, state: &str) -> String {
    format!("{CLUSTER}, {name}, {state}")
}

pub fn project(name: &str) -> String {
    format!("{name}, project menu")
}

pub fn profile(title: &str, state: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{title} · {state}, {name}"),
        None => format!("{title} · {state}"),
    }
}
