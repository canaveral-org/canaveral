//! The checks of the Databases forms, before anything is sent: a new
//! database's name and engine, and the service a database is connected to.

use canaveral_sdk::types::{DatabaseEngine, DatabaseResource, DatabaseRuntimeState, Id};

use crate::model::{
    errors::{self, Wording},
    text::databases::ENGINES,
};

/// A service of the project, as the Storage screen names it: by its ID and its
/// name, with the volumes that its containers use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceName {
    pub id: Id,
    pub name: String,
    /// It is being removed: it still holds what it uses, and nothing new can be
    /// connected to it.
    pub leaving: bool,
    pub volumes: Vec<UsedVolume>,
}

/// A volume that a service uses, and the folder that its containers see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsedVolume {
    pub id: Id,
    pub folder: Option<String>,
}

impl ServiceName {
    /// The same service once it is being removed, which its name says too.
    pub fn leave(self) -> Self {
        Self {
            name: format!("{} (being removed)", self.name),
            leaving: true,
            ..self
        }
    }

    /// The services that a database can be connected to.
    pub fn offered(services: &[Self]) -> Vec<Self> {
        let staying = services.iter().filter(|service| !service.leaving);
        staying.cloned().collect()
    }

    pub fn disambiguate(services: &mut [Self]) {
        let mut counts = std::collections::HashMap::new();
        for service in services.iter() {
            *counts.entry(service.name.clone()).or_insert(0usize) += 1;
        }
        for service in services {
            if counts[&service.name] > 1 {
                service.name = format!("{} ({})", service.name, service.id);
            }
        }
    }
}

/// A new database, as its form describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseEntry {
    pub name: String,
    pub engine: DatabaseEngine,
}

/// The longest name the contract allows.
const NAME_MAX: usize = 63;

/// Whether `name` is a DNS label as the contract asks: 1 to 63 lowercase
/// letters, digits and hyphens, starting and ending with a letter or digit.
fn is_label(name: &str) -> bool {
    let edge = |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .chars()
            .all(|character| edge(character) || character == '-')
        && name.starts_with(edge)
        && name.ends_with(edge)
}

/// The form of a new database: a name that is a DNS label, and one of the
/// engines offered.
pub fn database(name: &str, engine: Option<usize>) -> Result<DatabaseEntry, Wording> {
    let name = name.trim();
    if !is_label(name) {
        return Err(errors::DATABASE_NAME_INVALID);
    }
    let engine = engine
        .and_then(|index| ENGINES.get(index))
        .cloned()
        .ok_or(errors::ENGINE_MISSING)?;
    // Its server is a service named after it, with "-db" at the end.
    if engine == DatabaseEngine::Postgresql && name.len() > NAME_MAX - "-db".len() {
        return Err(errors::DATABASE_NAME_LONG);
    }
    Ok(DatabaseEntry {
        name: name.to_owned(),
        engine,
    })
}

/// Whether the Console offers to start or to stop a database: `Some(true)` to
/// start it, and nothing for one that cannot have a server or is being
/// deleted. A PostgreSQL database that was saved before Canaveral ran servers
/// gets one when it is started.
pub fn can_run(database: &DatabaseResource) -> Option<bool> {
    let Some(runtime) = &database.runtime else {
        return (database.spec.engine == DatabaseEngine::Postgresql).then_some(true);
    };
    match runtime.state {
        DatabaseRuntimeState::Running => Some(false),
        DatabaseRuntimeState::Stopped => Some(true),
        DatabaseRuntimeState::Deleting | DatabaseRuntimeState::Unknown(_) => None,
    }
}

pub fn deleting(database: &DatabaseResource) -> bool {
    database
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.state == DatabaseRuntimeState::Deleting)
        || database.data.as_ref().is_some_and(|data| data.deleting)
}

/// The folder that the connect form of a SQLite database starts with, or
/// nothing for a database with a server.
pub fn folder(database: &DatabaseResource) -> Option<String> {
    (database.spec.engine == DatabaseEngine::Sqlite)
        .then(|| present_folder(database).unwrap_or("/data").to_owned())
}

/// The folder that the connected service has now.
pub fn present_folder(database: &DatabaseResource) -> Option<&str> {
    database.status.as_ref()?.path.as_deref()
}

/// A folder as the contract asks: one name right below the root. The control
/// plane refuses the folders of the system.
pub fn folder_entry(text: &str) -> Result<String, Wording> {
    let text = text.trim();
    let name = text.strip_prefix('/').unwrap_or_default();
    let valid = name.len() <= 63
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    valid.then(|| text.to_owned()).ok_or(errors::FOLDER_INVALID)
}

/// The confirmation of a deletion: the name of the database, typed out.
pub fn confirmed(typed: &str, name: &str) -> Result<(), Wording> {
    (typed.trim() == name)
        .then_some(())
        .ok_or(errors::DATABASE_NAME_DIFFERS)
}

/// The service chosen in the connect form, from the services it offered. A
/// choice of the service the database is already connected to changes
/// nothing unless its folder `moves`, and is refused before sending.
pub fn binding(
    choice: Option<usize>,
    services: &[ServiceName],
    current: Option<Id>,
    moves: bool,
) -> Result<Id, Wording> {
    let id = choice
        .and_then(|index| services.get(index))
        .map(|service| service.id)
        .ok_or(errors::SERVICE_MISSING)?;
    if current == Some(id) && !moves {
        return Err(errors::ALREADY_CONNECTED);
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_name_is_a_dns_label() {
        assert_eq!(
            database(" orders-2 ", Some(0)),
            Ok(DatabaseEntry {
                name: "orders-2".into(),
                engine: DatabaseEngine::Postgresql,
            })
        );
        assert_eq!(
            database("cache", Some(1)).map(|entry| entry.engine),
            Ok(DatabaseEngine::Sqlite)
        );
        assert!(database(&"a".repeat(63), Some(1)).is_ok());
        assert!(database(&"a".repeat(60), Some(0)).is_ok());
        assert_eq!(
            database(&"a".repeat(61), Some(0)),
            Err(errors::DATABASE_NAME_LONG)
        );
        for name in [
            "",
            "Orders",
            "-orders",
            "orders-",
            "or_ders",
            "orders db",
            "ördërs",
        ] {
            assert_eq!(
                database(name, Some(0)),
                Err(errors::DATABASE_NAME_INVALID),
                "{name}"
            );
        }
        assert_eq!(
            database(&"a".repeat(64), Some(0)),
            Err(errors::DATABASE_NAME_INVALID)
        );
        assert_eq!(database("orders", None), Err(errors::ENGINE_MISSING));
        assert_eq!(database("orders", Some(2)), Err(errors::ENGINE_MISSING));
    }

    #[test]
    fn a_deletion_needs_the_name_typed_out() {
        assert_eq!(confirmed(" orders ", "orders"), Ok(()));
        for typed in ["", "order", "Orders", "orders-2"] {
            assert_eq!(
                confirmed(typed, "orders"),
                Err(errors::DATABASE_NAME_DIFFERS),
                "{typed}"
            );
        }
    }

    #[test]
    fn a_connection_names_one_of_the_services_offered() {
        let api: Id = "2c000000-0000-4000-8000-000000000001".parse().unwrap();
        let worker: Id = "2c000000-0000-4000-8000-000000000002".parse().unwrap();
        let services = [
            ServiceName {
                id: api,
                name: "Example API".into(),
                leaving: false,
                volumes: Vec::new(),
            },
            ServiceName {
                id: worker,
                name: "Example Worker".into(),
                leaving: false,
                volumes: Vec::new(),
            },
        ];
        let binding = |choice, services: &[_], current| binding(choice, services, current, false);
        assert_eq!(binding(Some(1), &services, None), Ok(worker));
        assert_eq!(binding(Some(1), &services, Some(api)), Ok(worker));
        assert_eq!(
            binding(Some(0), &services, Some(api)),
            Err(errors::ALREADY_CONNECTED)
        );
        assert_eq!(super::binding(Some(0), &services, Some(api), true), Ok(api));
        assert_eq!(binding(None, &services, None), Err(errors::SERVICE_MISSING));
        assert_eq!(binding(Some(0), &[], None), Err(errors::SERVICE_MISSING));
    }

    #[test]
    fn a_folder_is_one_name_below_the_root() {
        assert_eq!(folder_entry(" /my-data2 "), Ok("/my-data2".into()));
        let long = format!("/{}", "a".repeat(64));
        for text in ["", "/", "data", "/Data", "/2", "/data/", "/data/db", &long] {
            assert_eq!(folder_entry(text), Err(errors::FOLDER_INVALID), "{text}");
        }
    }

    #[test]
    fn a_service_that_is_being_removed_is_not_offered() {
        let service = |name: &str| ServiceName {
            id: "2c000000-0000-4000-8000-000000000001".parse().unwrap(),
            name: name.into(),
            leaving: false,
            volumes: Vec::new(),
        };
        let services = [service("api"), service("worker").leave()];
        assert_eq!(services[1].name, "worker (being removed)");
        assert_eq!(ServiceName::offered(&services), [service("api")]);
    }
}
