//! What the Databases screen says: the managed databases of a project, what
//! each does, which service it is connected to, and the dialogs that create,
//! start, stop, delete, connect and disconnect one.

use canaveral_sdk::types::{
    DatabaseResource, DatabaseStatusPhase, Id, PlacementBlockReason, Plugin,
};

use crate::model::{
    databases::{ServiceName, engines},
    format,
    look::Tone,
    text::permanent::block_reason,
};

pub const LIST: &str = "Databases";
pub const LOADING: &str = "Loading databases…";
pub const DATABASE_GONE: &str = "This database is no longer listed in the project.";
/// Said while the project has no volume either.
pub const EMPTY: &str = "Nothing is stored here yet";
pub const EMPTY_THEN: &str =
    "New database makes one. Volumes, where services keep their files, show here too.";
pub const REFRESH_NAME: &str = "Read the databases, volumes and services again";
pub const WRITE_REFUSED: &str = "Only project admins can change this database.";
pub const SERVICE_REQUIRED: &str = "A service must be available before you can connect it.";

/// What to do about a disk that is nearly full.
pub const DISK_NEARLY_FULL: &str = "Nearly full";
pub const NEARLY_FULL: &str = "The disk is nearly full. Remove data you do not need: a database with a full disk stops accepting changes.";

pub const SERVICES_LOADING: &str = "Loading the project's services…";
pub const NO_SERVICE: &str = "This project has no service to connect a database to.";

pub const NEW: &str = "New database";
/// Said instead of the introduction while no engine can be offered.
pub const NO_ENGINES: &str = "This installation has not said which databases it can make. Close this and try again, or update the installation if it is older than this Console.";

/// Said before a database is created.
pub const NEW_INTRO: &str = "A managed database of this project. It starts without a connection; connect it to a service once it is created. A project that holds a database cannot be deleted.";

/// What a new database takes, for each engine that has a server.
pub fn new_note(plugins: &[Plugin]) -> Vec<String> {
    if engines(plugins).next().is_none() {
        return vec![NO_ENGINES.into()];
    }
    engines(plugins)
        .filter_map(|engine| {
            let size = format::bytes(engine.capacity.as_ref()?.usual.size_bytes);
            let title = &engine.title;
            Some(format!(
                "A {title} database gets {size} of disk space on one machine and starts right away."
            ))
        })
        .collect()
}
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

pub const START: &str = "Start";
pub const START_TITLE: &str = "Start the database";
pub const START_INTRO: &str = "The database starts on its machine with the data it had.";

/// For one that was saved before Canaveral ran servers.
pub const START_FIRST: &str = "This database has never run, so it holds no data yet. It gets a server on one machine and starts right away.";

pub const STOP: &str = "Stop";
pub const STOP_TITLE: &str = "Stop the database";
pub const STOP_INTRO: &str = "Services cannot use the database until it is started again. Its data stays on its machine, and so does the disk space it takes. Its memory and CPU are given back.";

pub const DELETE: &str = "Delete";
pub const DELETE_TITLE: &str = "Delete the database";
pub const DELETE_INTRO: &str = "This deletes the database and all its data. It cannot be undone.";
pub const DELETE_KEPT: &str = "Snapshots made of it stay.";
pub const DELETE_SUBMIT: &str = "Delete database and data";

/// What starting this database does.
pub fn start_intro(database: &DatabaseResource) -> &'static str {
    match database.runtime {
        Some(_) => START_INTRO,
        None => START_FIRST,
    }
}

/// The disk space that a database takes when it is started for the first time.
pub fn start_note(database: &DatabaseResource, plugins: &[Plugin]) -> Option<String> {
    let engine = engines(plugins).find(|engine| engine.name == database.spec.engine)?;
    let size = engine.capacity.as_ref()?.usual.size_bytes;
    let first = database.runtime.is_none();
    first.then(|| format!("It takes {} of disk space.", format::bytes(size)))
}

/// What people call an engine, or its stored name when the installation does
/// not list it.
pub fn engine<'a>(name: &'a str, plugins: &'a [Plugin]) -> &'a str {
    engines(plugins)
        .find(|engine| engine.name == name)
        .map_or(name, |engine| &engine.title)
}

/// The engines that the form offers, in order.
pub fn engine_options(plugins: &[Plugin]) -> Vec<(String, String)> {
    engines(plugins)
        .map(|engine| (format!("engine-{}", engine.name), engine.title.clone()))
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

/// What the server of a database does now, or nothing for one without a
/// server.
pub(crate) fn server_phase(database: &DatabaseResource) -> Option<(Tone, String)> {
    let status = database.status.as_ref()?;
    let (tone, phase) = match &status.phase {
        DatabaseStatusPhase::Declared => return None,
        DatabaseStatusPhase::Starting => (Tone::Busy, "Starting"),
        DatabaseStatusPhase::Running => (Tone::Active, "Running"),
        DatabaseStatusPhase::NotReady => (Tone::Warning, "Not ready"),
        DatabaseStatusPhase::Stopping => (Tone::Busy, "Stopping"),
        DatabaseStatusPhase::Stopped => (Tone::Idle, "Stopped"),
        DatabaseStatusPhase::Deleting => (Tone::Busy, "Being deleted"),
        DatabaseStatusPhase::Unknown(other) => {
            return Some((Tone::Idle, format!("Other state ({other})")));
        }
    };
    Some((tone, phase.into()))
}

pub fn server(database: &DatabaseResource) -> Option<(Tone, String)> {
    let (tone, phase) = server_phase(database)?;
    let status = database.status.as_ref()?;
    let phase = match &status.address {
        Some(address) => format!("{phase} at {address}"),
        None => phase,
    };
    let words = match status.reason.as_deref().and_then(reason) {
        Some(reason) => format!("{phase} ({reason})"),
        None => phase,
    };
    Some((tone, words))
}

pub(crate) fn row_state(database: &DatabaseResource, nearly_full: bool) -> Option<(Tone, String)> {
    use crate::model::storage_state::{Severity, worst};

    let server = server(database).map(|(tone, words)| {
        let severity = match database.status.as_ref().map(|status| &status.phase) {
            Some(DatabaseStatusPhase::NotReady) => Severity::Unavailable,
            Some(
                DatabaseStatusPhase::Stopping
                | DatabaseStatusPhase::Stopped
                | DatabaseStatusPhase::Deleting,
            ) => Severity::GoingAway,
            Some(DatabaseStatusPhase::Starting) => Severity::Changing,
            _ => Severity::Other,
        };
        (severity, tone, words)
    });
    let capacity =
        nearly_full.then(|| (Severity::NearlyFull, Tone::Warning, DISK_NEARLY_FULL.into()));
    worst(server.into_iter().chain(capacity))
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
        _ => {
            return Some(match PlacementBlockReason::from(reason) {
                PlacementBlockReason::Unknown(other) => other.replace('_', " "),
                known => block_reason(&known),
            });
        }
    };
    Some(words.into())
}

/// The engine of a database, with the version of its server.
pub fn version(database: &DatabaseResource, plugins: &[Plugin]) -> String {
    let engine = engine(&database.spec.engine, plugins);
    match &database.runtime {
        Some(runtime) => format!("{engine} {}", runtime.engine_version),
        None => engine.into(),
    }
}

/// How much of its disk a database uses, in words.
pub enum Disk {
    Roomy(String),
    NearlyFull(String),
}

/// Nothing before the machine of the database has measured it.
pub fn disk(database: &DatabaseResource) -> Option<Disk> {
    let disk = database.status.as_ref()?.disk.as_ref()?;
    let used = format!(
        "{} of disk used, {} free",
        format::bytes(disk.used_bytes),
        format::bytes(disk.available_bytes)
    );
    Some(if disk.nearly_full {
        Disk::NearlyFull(used)
    } else {
        Disk::Roomy(used)
    })
}

/// What the row of a database shows below its name.
pub fn row_detail(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    plugins: &[Plugin],
) -> String {
    let connection = connection(database, services);
    let parts = [
        Some(version(database, plugins)),
        server(database).map(|(_, server)| server),
        Some(connection),
        disk(database).map(|disk| match disk {
            Disk::Roomy(words) => words,
            Disk::NearlyFull(words) => format!("{words}. {NEARLY_FULL}"),
        }),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// What a screen reader reads for the row of a database.
pub fn row_name(
    database: &DatabaseResource,
    services: Option<&[ServiceName]>,
    plugins: &[Plugin],
) -> String {
    let detail = row_detail(database, services, plugins);
    format!("{}, {detail}", database.spec.name)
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
        DatabaseDisk, DatabaseRuntime, DatabaseRuntimeState, DatabaseSpec, DatabaseStatus,
        ProjectScope,
    };

    use crate::model::databases::test_engines;

    fn row_detail(database: &DatabaseResource, services: Option<&[ServiceName]>) -> String {
        super::row_detail(database, services, &test_engines())
    }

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
                engine: "test_server".into(),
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
                disk: None,
            });
            row_detail(&database, None)
        };
        use DatabaseStatusPhase as Phase;
        assert_eq!(
            shown(Phase::Running, Some("orders-db.cvl")),
            "Test Server, Running at orders-db.cvl, Not connected"
        );
        assert_eq!(
            shown(Phase::Stopped, None),
            "Test Server, Stopped, Not connected"
        );
        // A database that was only declared has nothing that runs.
        assert_eq!(shown(Phase::Declared, None), "Test Server, Not connected");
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
                reason: Some(reason.into()),
                disk: None,
            });
            row_detail(&database, None)
        };
        use DatabaseStatusPhase as Phase;
        assert_eq!(
            shown(Phase::Starting, "insufficient_budget"),
            "Test Server 18.7, Starting (no machine has enough room left), Not connected"
        );
        assert_eq!(
            shown(Phase::NotReady, "host_unreachable"),
            "Test Server 18.7, Not ready (its machine is out of reach), Not connected"
        );
        // A reason without words of its own is still shown.
        assert_eq!(
            shown(Phase::NotReady, "something_new"),
            "Test Server 18.7, Not ready (something new), Not connected"
        );
        // An ordinary start, stop or deletion needs no reason.
        for (phase, reason, words) in [
            (Phase::Starting, "observation_pending", "Starting"),
            (Phase::Stopping, "replicas_stopping", "Stopping"),
            (Phase::Deleting, "removal_unconfirmed", "Being deleted"),
        ] {
            assert_eq!(
                shown(phase, reason),
                format!("Test Server 18.7, {words}, Not connected")
            );
        }
    }

    #[test]
    fn what_a_new_database_takes_comes_from_its_engine() {
        assert_eq!(
            new_note(&test_engines()),
            [
                "A Test Server database gets 10 GB of disk space on one machine and starts right away."
            ]
        );
        assert_eq!(new_note(&[]), [NO_ENGINES]);
        let mut database = database(None);
        let first = start_note(&database, &test_engines());
        assert_eq!(first.as_deref(), Some("It takes 10 GB of disk space."));
        database.spec.engine = "test_file".into();
        assert_eq!(start_note(&database, &test_engines()), None);
    }

    #[test]
    fn only_a_name_with_room_for_its_server_can_be_started() {
        let mut database = database(None);
        for (length, offered) in [(60, Some(true)), (61, None)] {
            database.spec.name = "a".repeat(length);
            assert_eq!(
                crate::model::databases::can_run(&database, &test_engines()),
                offered
            );
        }
        // An older installation lists nothing, and answers for itself.
        assert_eq!(crate::model::databases::can_run(&database, &[]), Some(true));
    }

    #[test]
    fn a_database_says_how_full_its_disk_is_and_warns_in_time() {
        let mut database = database(None);
        let mut shown = |used_bytes, available_bytes, nearly_full| {
            database.status = Some(DatabaseStatus {
                phase: DatabaseStatusPhase::Running,
                address: None,
                reason: None,
                disk: Some(DatabaseDisk {
                    available_bytes,
                    nearly_full,
                    used_bytes,
                }),
            });
            row_detail(&database, None)
        };
        let roomy = shown(2 << 30, 8 << 30, false);
        assert!(roomy.ends_with(", 2 GB of disk used, 8 GB free"), "{roomy}");
        let full = shown(19 << 30, 1 << 30, true);
        let expected = format!(", 19 GB of disk used, 1 GB free. {NEARLY_FULL}");
        assert!(full.ends_with(&expected), "{full}");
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
            row_name(
                &database(Some(SERVICE_ID)),
                Some(&services),
                &test_engines()
            ),
            "orders, Test Server, Connected to Example API"
        );
        assert_eq!(
            row_detail(&database(None), Some(&services)),
            "Test Server, Not connected"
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
        assert_eq!(engine("test_file", &test_engines()), "Test File");
        // One that is not in the list shows by its stored name.
        assert_eq!(engine("test_newer", &test_engines()), "test_newer");
        assert_eq!(engine("test_other", &test_engines()), "test_other");
        assert_eq!(
            engine_options(&test_engines()),
            vec![
                ("engine-test_server".into(), "Test Server".into()),
                ("engine-test_file".into(), "Test File".into())
            ]
        );
    }
}
