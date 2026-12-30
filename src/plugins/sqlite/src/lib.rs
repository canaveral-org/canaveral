//! SQLite: a database that is one file of the application that uses it.

use canaveral_plugin::{Action, Data, Plugin};

const NO_SERVER: &str = "It has no server. It runs inside the application that uses it.";

pub static PLUGIN: Plugin = Plugin {
    name: "sqlite",
    title: "SQLite",
    summary: "A small database in one file, for a single application.",
    group: "database",
    capacity: None,
    endpoints: &[],
    data: Data::WithItsUser,
    needs: &[],
    actions: &[],
    cannot: &[(Action::Stop, NO_SERVER), (Action::Pause, NO_SERVER)],
    server: None,
};
