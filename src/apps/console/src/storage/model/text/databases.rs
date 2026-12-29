//! What the Databases screen says: the managed databases of a project, what
//! each does, which service it is connected to, and the dialogs that create,
//! start, stop, delete, connect and disconnect one.

use canaveral_sdk::types::{
    DatabaseEngine, DatabaseResource, DatabaseStatusPhase, Id, PlacementBlockReason,
};

use crate::model::{
    databases::{self, ServiceName},
    format,
    look::Tone,
    text::permanent::block_reason,
};

pub const LIST: &str = "Databases";
pub const LOADING: &str = "Loading databases…";
/// Said while the project has no volume either.
pub const EMPTY: &str = "Nothing is stored here yet";
pub const EMPTY_THEN: &str = "New database makes a PostgreSQL or SQLite database. Volumes, where services keep their files, show here too.";
pub const REFRESH_NAME: &str = "Read the databases, volumes and services again";

pub const SERVICES_LOADING: &str = "Loading the project's services…";
pub const NO_SERVICE: &str = "This project has no service to connect a database to.";

pub const NEW: &str = "New database";
/// Said before a database is created.
pub const NEW_INTRO: &str = "A managed database of this project. A PostgreSQL database gets 10 GB of disk space on one machine and starts right away. A SQLite database is a folder of 1 GB for one service, which it gets when you connect it. Either starts without a connection; connect it to a service once it is created. A project that holds a database cannot be deleted.";
pub const DATABASE_NAME: &str = "Name: lowercase letters, digits and hyphens";
pub const ENGINE: &str = "Engine";
pub const CREATE: &str = "Create";

pub const CONNECT: &str = "Connect";
pub const CHANGE_SERVICE: &str = "Change service";
pub const CONNECT_TITLE: &str = "Connect to a service";
pub const CONNECT_INTRO: &str = "This saves which service the database is meant for, on the version shown. It does not hand anything to the service by itself.";
pub const SERVICE: &str = "Service";
pub const CONNECT_FOLDER_INTRO: &str = "The service gets a folder for the database file and starts again with it. Only one copy of the service can run while it has the database.";
pub const FOLDER: &str = "Folder in the service, such as /data";

pub const DISCONNECT: &str = "Disconnect";
pub const DISCONNECT_TITLE: &str = "Disconnect the service";
pub const DISCONNECT_INTRO: &str =
    "This saves that the database is meant for no service. The database and its data stay.";
pub const DISCONNECT_FOLDER_INTRO: &str =
    "The service starts again without the folder of the database. The database and its data stay.";

pub const START: &str = "Start";
pub const START_TITLE: &str = "Start the database";
pub const START_INTRO: &str = "The database starts on its machine with the data it had.";
/// For one that was saved before Canaveral ran servers.
pub const START_FIRST: &str = "This database has never run, so it holds no data yet. It gets a server with 10 GB of disk space on one machine and starts right away.";

pub const STOP: &str = "Stop";
pub const STOP_TITLE: &str = "Stop the database";
pub const STOP_INTRO: &str = "Services cannot use the database until it is started again. Its data stays on its machine, and so does the disk space it takes. Its memory and CPU are given back.";

pub const DELETE: &str = "Delete";
pub const DELETE_TITLE: &str = "Delete the database";
pub const DELETE_INTRO: &str =
    "This deletes the database and all its data. It cannot be undone. Snapshots made of it stay.";
pub const DELETE_NAME: &str = "Type the name of the database to delete it";
pub const DELETE_SUBMIT: &str = "Delete database and data";

/// What starting this database does.
pub fn start_intro(database: &DatabaseResource) -> &'static str {
    match database.runtime {
        Some(_) => START_INTRO,
        None => START_FIRST,
    }
}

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
        None => NOT_CONNECTED.into(),
        Some(id) => match (service_name(id, services), services) {
            (Some(name), _) => format!("Connected to {name}"),
            (None, Some(_)) => {
                format!("Connected to service {id}, which this project does not list")
            }
            (None, None) => format!("Connected to service {id}"),
        },
    }
}

/// What a database does now, or nothing for one that was only declared.
pub fn server(database: &DatabaseResource) -> Option<(Tone, String)> {
    let status = database.status.as_ref()?;
    let (tone, phase) = match &status.phase {
        DatabaseStatusPhase::Declared => return None,
        DatabaseStatusPhase::Starting => (Tone::Busy, "Starting"),
        DatabaseStatusPhase::Running => (Tone::Active, "Running"),
        DatabaseStatusPhase::Ready => (Tone::Active, "Ready"),
        DatabaseStatusPhase::NotReady => (Tone::Warning, "Not ready"),
        DatabaseStatusPhase::Stopping => (Tone::Busy, "Stopping"),
        DatabaseStatusPhase::Stopped => (Tone::Idle, "Stopped"),
        DatabaseStatusPhase::Deleting => (Tone::Busy, "Being deleted"),
        DatabaseStatusPhase::Unknown(other) => {
            return Some((Tone::Idle, format!("Other state ({other})")))
        }
    };
    let phase = match (&status.address, databases::present_folder(database)) {
        (Some(address), _) => format!("{phase} at {address}"),
        (None, Some(folder)) => format!("{phase} in {folder}"),
        (None, None) => phase.into(),
    };
    let words = match status.reason.as_deref().and_then(reason) {
        Some(reason) => format!("{phase} ({reason})"),
        None => phase,
    };
    Some((tone, words))
}

pub const NOT_CONNECTED: &str = "Not connected";
pub const NOT_LISTED: &str = "Its service is not listed";

/// The service that the database is connected to, for its card, or what to say
/// where that service would stand.
pub fn service(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
) -> Result<String, &'static str> {
    let id = database.service_id.ok_or(NOT_CONNECTED)?;
    match (service_name(id, services), services) {
        (Some(name), _) => Ok(name.into()),
        (None, Some(_)) => Err(NOT_LISTED),
        // The services are not read, so only its ID is known.
        (None, None) => Ok(format!("Service {id}")),
    }
}

/// Why a database does not run, in words where the Console has them. Nothing
/// for a reason that only repeats that it starts, stops or is deleted.
fn reason(reason: &str) -> Option<String> {
    let words = match reason {
        "observation_pending" | "replicas_stopping" | "removal_unconfirmed" => return None,
        "registry_resolution_unconfirmed" => "its image is not found yet",
        "volume_not_ready" => "its volume is not ready",
        "volume_writer_busy" => "its volume is still in use",
        "replica_unready" => "it does not answer",
        "execution_unconfirmed" => "its machine has not said what it does",
        "execution_unreported" => "its machine has not reported about it lately",
        "host_unreachable" => "its machine is out of reach",
        "host_removed" => "its machine is gone",
        "stale_copy" => "its machine no longer has the current data",
        "data_discarded" => "its only copy was given up",
        "engine_refused" => "its machine could not use the disk",
        "detach_unconfirmed" => "a service may still be using it",
        _ => {
            return Some(match PlacementBlockReason::from(reason) {
                PlacementBlockReason::Unknown(other) => other.replace('_', " "),
                known => block_reason(&known),
            })
        }
    };
    Some(words.into())
}

/// The engine of a database, with the version of its server or the size of
/// its folder.
pub fn version(database: &DatabaseResource) -> String {
    let engine = engine(&database.spec.engine);
    match &database.runtime {
        Some(runtime) => format!("{engine} {}", runtime.engine_version),
        None => match &database.spec.file {
            Some(file) => format!("{engine}, {}", size(file.size_bytes)),
            None => engine,
        },
    }
}

/// A size such as "1 GB" or "512 MB".
fn size(bytes: u64) -> String {
    format::bytes(bytes).replace(".0 ", " ").replace("iB", "B")
}

/// What the row of a database shows below its name.
pub fn row_detail(database: &DatabaseResource, services: Option<&[ServiceName]>) -> String {
    let connection = connection(database, services);
    let engine = version(database);
    match server(database) {
        Some((_, server)) => format!("{engine}, {server}, {connection}"),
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
    use canaveral_sdk::types::{
        DatabaseFile, DatabaseRuntime, DatabaseRuntimeState, DatabaseSpec, DatabaseStatus,
        ProjectScope,
    };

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
                file: None,
            },
            version: 4,
            runtime: None,
            data: None,
            status: None,
        }
    }

    #[test]
    fn a_sqlite_database_says_its_size_and_its_folder() {
        let mut database = database(None);
        database.spec.engine = DatabaseEngine::Sqlite;
        database.spec.file = Some(DatabaseFile {
            size_bytes: 512 << 20,
        });
        assert_eq!(row_detail(&database, None), "SQLite, 512 MB, Not connected");
        database.status = Some(DatabaseStatus {
            phase: DatabaseStatusPhase::Ready,
            address: None,
            path: Some("/files".into()),
            reason: None,
        });
        assert_eq!(
            server(&database),
            Some((Tone::Active, "Ready in /files".into()))
        );
        let status = database.status.as_mut().unwrap();
        status.phase = DatabaseStatusPhase::NotReady;
        status.path = None;
        status.reason = Some("data_discarded".into());
        assert_eq!(
            server(&database).unwrap().1,
            "Not ready (its only copy was given up)"
        );
    }

    #[test]
    fn a_database_with_a_server_says_what_it_does_and_where() {
        let mut database = database(None);
        let mut shown = |phase, address: Option<&str>| {
            database.status = Some(DatabaseStatus {
                phase,
                address: address.map(str::to_owned),
                path: None,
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
    fn a_database_that_does_not_run_says_why_and_which_version_it_is() {
        let mut database = database(None);
        database.runtime = Some(DatabaseRuntime {
            engine_version: "18.7".into(),
            node_id: database.id,
            service_id: database.id,
            state: DatabaseRuntimeState::Running,
        });
        let mut shown = |phase, reason: &str| {
            database.status = Some(DatabaseStatus {
                phase,
                address: None,
                path: None,
                reason: Some(reason.into()),
            });
            row_detail(&database, None)
        };
        use DatabaseStatusPhase as Phase;
        assert_eq!(
            shown(Phase::Starting, "insufficient_budget"),
            "PostgreSQL 18.7, Starting (no machine has enough room left), Not connected"
        );
        assert_eq!(
            shown(Phase::NotReady, "host_unreachable"),
            "PostgreSQL 18.7, Not ready (its machine is out of reach), Not connected"
        );
        // A reason without words of its own is still shown.
        assert_eq!(
            shown(Phase::NotReady, "something_new"),
            "PostgreSQL 18.7, Not ready (something new), Not connected"
        );
        // An ordinary start, stop or deletion needs no reason.
        for (phase, reason, words) in [
            (Phase::Starting, "observation_pending", "Starting"),
            (Phase::Stopping, "replicas_stopping", "Stopping"),
            (Phase::Deleting, "removal_unconfirmed", "Being deleted"),
        ] {
            assert_eq!(
                shown(phase, reason),
                format!("PostgreSQL 18.7, {words}, Not connected")
            );
        }
    }

    #[test]
    fn only_a_name_with_room_for_its_server_can_be_started() {
        let mut database = database(None);
        for (length, offered) in [(60, Some(true)), (61, None)] {
            database.spec.name = "a".repeat(length);
            assert_eq!(crate::model::databases::can_run(&database), offered);
        }
    }

    #[test]
    fn a_database_reads_its_engine_and_its_service_by_name() {
        let services = [ServiceName {
            id: SERVICE_ID.parse().unwrap(),
            name: "Example API".into(),
            leaving: false,
            stopped: false,
            ports: None,
            volumes: Vec::new(),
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
        let shown = |id, services| service(&database(id), services);
        assert_eq!(
            shown(Some(SERVICE_ID), Some(&services)),
            Ok("Example API".into())
        );
        assert_eq!(shown(Some(SERVICE_ID), Some(&[])), Err(NOT_LISTED));
        assert_eq!(
            shown(Some(SERVICE_ID), None),
            Ok(format!("Service {SERVICE_ID}"))
        );
        assert_eq!(shown(None, None), Err(NOT_CONNECTED));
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
