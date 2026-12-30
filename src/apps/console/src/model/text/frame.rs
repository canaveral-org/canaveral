pub const FIND: &str = "Find or do";
pub const FIND_HINT: &str = "Find by name or enter an action";
pub const FIND_MAC: &str = "⌘K";
/// The font of the page has no sign for the Command key.
pub const FIND_MAC_WEB: &str = "Cmd K";
pub const FIND_OTHER: &str = "Ctrl K";
pub const CANVAS: &str = "Project canvas";
pub const CHARTS: &str = "Project charts";
pub const LOGS: &str = "Project logs";
pub const CLUSTER: &str = "Cluster connection";
pub const CONNECTED: &str = "Connected";
pub const LOCAL: &str = "This computer";
pub const SAVED_SIGN_IN: &str = "Signed in";
pub const SIGNED_OUT: &str = "Signed out";
pub const SESSION_ENDED: &str = "Session ended";
pub const CONNECTION_LOST: &str = "Connection lost";
pub const CONNECT_ANOTHER: &str = "Connect to another";
pub const MANAGE_CONNECTIONS: &str = "Manage connections";
pub const PROJECT_MENU: &str = "Project menu";
pub const NO_OTHER_PROJECTS: &str = "No other projects";
pub const ALL_PROJECTS: &str = "All projects";
pub const PROJECTS_LOADING: &str = "Reading projects…";
pub const PROJECTS_FAILED: &str = "Could not read projects";
pub const ACCOUNT: &str = "Account";
pub const WAIT: &str = "Wait for the connection to finish.";
pub const READING: &str = "Still looking for things…";
pub const INCOMPLETE: &str = "Some things could not be read.";
pub const EARLIER_RESULTS: &str = "The connection was lost. These are earlier results.";
pub const THINGS: &str = "Things";
pub const ACTIONS: &str = "Actions";
pub const CLEAR_SEARCH: &str = "Clear search";
pub(crate) const ACTION_UNAVAILABLE: &str = "This action is unavailable here.";
pub const READ_BEFORE_CHANGES: &str = "Wait for a new read before making changes.";

pub(crate) fn read_at(time: &str) -> String {
    format!("Read at {time} UTC.")
}

pub(crate) fn last_read(time: &str) -> String {
    format!("Last read on {time}.")
}

pub fn no_results(query: &str) -> String {
    format!("Nothing found for “{query}”.")
}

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

pub const PROJECT: &str = "Project";
pub const MACHINE: &str = "Machine";
pub const APP: &str = "App";
pub const ACTION: &str = "Action";

pub fn result(name: &str, kind: &str, project: &str) -> String {
    if project.is_empty() {
        format!("{name}, {kind}")
    } else {
        format!("{name}, {project}, {kind}")
    }
}
