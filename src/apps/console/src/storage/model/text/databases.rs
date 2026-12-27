//! What the Databases screen says: the managed databases of a project, which
//! service each is connected to, and the dialogs that create one and connect
//! or disconnect it.

use canaveral_sdk::types::{DatabaseEngine, DatabaseResource, DatabaseStatusPhase, Id};

use crate::model::databases::ServiceName;

pub const LIST: &str = "Databases";
pub const LOADING: &str = "Loading databases…";
pub const EMPTY: &str = "This project has no database.";
pub const EMPTY_THEN: &str = "Choose New database to create a PostgreSQL or SQLite database.";
pub const REFRESH: &str = "Refresh";
pub const REFRESH_NAME: &str = "Read the databases and services again";

/// What a connection is, and what this screen does not know.
pub const INTENT: &str = "A connection is saved intent: it records which service of this project the database is meant for.";
pub const INTENT_THEN: &str = "This screen shows what is saved and whether the database runs, not whether the service has connected to it, and it never shows credentials.";

pub const SERVICES_LOADING: &str = "Loading the project's services…";
pub const NO_SERVICE: &str = "This project has no service to connect a database to.";

pub const NEW: &str = "New database";
/// Said before a database is created, with what this screen cannot undo.
pub const NEW_INTRO: &str = "A managed database of this project. A PostgreSQL database gets 10 GiB of disk space on one node and starts right away. It starts without a connection; connect it to a service once it is created. This screen cannot delete a database yet, but the command line can, and a project that holds one cannot be deleted.";
pub const DATABASE_NAME: &str = "Name: lowercase letters, digits and hyphens";
pub const ENGINE: &str = "Engine";
pub const CREATE: &str = "Create";

pub const CONNECT: &str = "Connect";
pub const CHANGE_SERVICE: &str = "Change service";
pub const CONNECT_TITLE: &str = "Connect to a service";
pub const CONNECT_INTRO: &str = "This saves which service the database is meant for, on the version shown. It does not hand anything to the service by itself.";
pub const SERVICE: &str = "Service";

pub const DISCONNECT: &str = "Disconnect";
pub const DISCONNECT_TITLE: &str = "Disconnect the service";
pub const DISCONNECT_INTRO: &str =
    "This saves that the database is meant for no service. The database and its data stay.";

/// The words of an engine, as the form and the list show it.
pub fn engine(engine: &DatabaseEngine) -> String {
    match engine {
        DatabaseEngine::Postgresql => "PostgreSQL".into(),
        DatabaseEngine::Sqlite => "SQLite".into(),
        DatabaseEngine::Unknown(other) => format!("Other engine ({other})"),
    }
}

/// The engines that the form offers, in order.
pub const ENGINES: [DatabaseEngine; 2] = [DatabaseEngine::Postgresql, DatabaseEngine::Sqlite];

pub fn engine_options() -> Vec<(String, String)> {
    ENGINES
        .iter()
        .map(|option| (format!("engine-{}", option.as_str()), engine(option)))
        .collect()
}

/// The name of the service with `id`, when the project's services have been
/// read and it is one of them.
fn service_name(id: Id, services: Option<&[ServiceName]>) -> Option<&str> {
    services?
        .iter()
        .find(|service| service.id == id)
        .map(|service| service.name.as_str())
}

/// Which service the database is connected to, by name when it is known.
/// Before the services are read, or when the service is not among them, it
/// names the ID.
pub fn connection(database: &DatabaseResource, services: Option<&[ServiceName]>) -> String {
    match database.service_id {
        None => "Not connected".into(),
        Some(id) => match (service_name(id, services), services) {
            (Some(name), _) => format!("Connected to {name}"),
            (None, Some(_)) => {
                format!("Connected to service {id}, which this project does not list")
            }
            (None, None) => format!("Connected to service {id}"),
        },
    }
}

/// What the server of a database does now, or nothing for one without a
/// server.
fn phase(database: &DatabaseResource) -> Option<String> {
    let status = database.status.as_ref()?;
    let phase = match &status.phase {
        DatabaseStatusPhase::Declared => return None,
        DatabaseStatusPhase::Starting => "Starting",
        DatabaseStatusPhase::Running => "Running",
        DatabaseStatusPhase::NotReady => "Not ready",
        DatabaseStatusPhase::Stopping => "Stopping",
        DatabaseStatusPhase::Stopped => "Stopped",
        DatabaseStatusPhase::Deleting => "Being deleted",
        DatabaseStatusPhase::Unknown(other) => return Some(format!("Other state ({other})")),
    };
    Some(match &status.address {
        Some(address) => format!("{phase} at {address}"),
        None => phase.into(),
    })
}

/// What the row of a database shows below its name.
pub fn row_detail(database: &DatabaseResource, services: Option<&[ServiceName]>) -> String {
    let connection = connection(database, services);
    let engine = engine(&database.spec.engine);
    match phase(database) {
        Some(phase) => format!("{engine}, {phase}, {connection}"),
        None => format!("{engine}, {connection}"),
    }
}

/// What a screen reader reads for the row of a database.
pub fn row_name(database: &DatabaseResource, services: Option<&[ServiceName]>) -> String {
    format!("{}, {}", database.spec.name, row_detail(database, services))
}

/// The name for a screen reader of an action on one database, such as
/// "Connect orders".
pub fn action_name(action: &str, database: &DatabaseResource) -> String {
    format!("{action} {}", database.spec.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::types::{DatabaseSpec, DatabaseStatus, ProjectScope};

    const SERVICE_ID: &str = "2c000000-0000-4000-8000-000000000001";

    fn database(service: Option<&str>) -> DatabaseResource {
        let scope: Id = "9b000000-0000-4000-8000-000000000001".parse().unwrap();
        DatabaseResource {
            id: "3d000000-0000-4000-8000-000000000001".parse().unwrap(),
            project: ProjectScope {
                organisation_id: scope,
                project_id: scope,
            },
            service_id: service.map(|id| id.parse().unwrap()),
            spec: DatabaseSpec {
                engine: DatabaseEngine::Postgresql,
                name: "orders".into(),
                server: None,
            },
            version: 4,
            runtime: None,
            status: None,
        }
    }

    #[test]
    fn a_database_with_a_server_says_what_it_does_and_where() {
        let mut database = database(None);
        let mut shown = |phase, address: Option<&str>| {
            database.status = Some(DatabaseStatus {
                phase,
                address: address.map(str::to_owned),
                reason: None,
            });
            row_detail(&database, None)
        };
        use DatabaseStatusPhase as Phase;
        assert_eq!(
            shown(Phase::Running, Some("orders-db.cvl")),
            "PostgreSQL, Running at orders-db.cvl, Not connected"
        );
        assert_eq!(
            shown(Phase::Stopped, None),
            "PostgreSQL, Stopped, Not connected"
        );
        // A database that was only declared has nothing that runs.
        assert_eq!(shown(Phase::Declared, None), "PostgreSQL, Not connected");
    }

    #[test]
    fn a_database_reads_its_engine_and_its_service_by_name() {
        let services = [ServiceName {
            id: SERVICE_ID.parse().unwrap(),
            name: "Example API".into(),
        }];
        assert_eq!(
            row_name(&database(Some(SERVICE_ID)), Some(&services)),
            "orders, PostgreSQL, Connected to Example API"
        );
        assert_eq!(
            row_detail(&database(None), Some(&services)),
            "PostgreSQL, Not connected"
        );
        // Before the services are read, and for one that is not listed, the
        // ID stands in for the name, and nothing is made up.
        assert_eq!(
            connection(&database(Some(SERVICE_ID)), None),
            format!("Connected to service {SERVICE_ID}")
        );
        assert_eq!(
            connection(&database(Some(SERVICE_ID)), Some(&[])),
            format!("Connected to service {SERVICE_ID}, which this project does not list")
        );
        assert_eq!(engine(&DatabaseEngine::Sqlite), "SQLite");
        assert_eq!(
            engine(&DatabaseEngine::Unknown("valkey".into())),
            "Other engine (valkey)"
        );
        assert_eq!(
            engine_options(),
            vec![
                ("engine-postgresql".into(), "PostgreSQL".into()),
                ("engine-sqlite".into(), "SQLite".into())
            ]
        );
    }
}
