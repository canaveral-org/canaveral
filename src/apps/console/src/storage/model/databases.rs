//! The checks of the Databases forms, before anything is sent: a new
//! database's name and engine, and the service a database is connected to.

use canaveral_sdk::types::{DatabaseResource, DatabaseRuntimeState, Id, Plugin};

use crate::model::errors::{self, Wording};

/// A service of the project, as the Storage screen names it: by its ID and its
/// name, with the volumes that its containers use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceName {
    pub id: Id,
    pub name: String,
    /// It is being removed: it still holds what it uses, and nothing new can be
    /// connected to it.
    pub leaving: bool,
    /// Someone stopped it and no copy runs any more, so nothing is expected of
    /// it.
    pub stopped: bool,
    /// The names of its ports, unless this version cannot read them all.
    pub ports: Option<Vec<String>>,
    pub volumes: Vec<UsedVolume>,
}

/// A volume that a service uses, and the folder that its containers see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsedVolume {
    pub id: Id,
    pub folder: Option<String>,
}

impl ServiceName {
    /// Whether it is certain that it has no port of this name.
    pub fn lacks_port(&self, name: &str) -> bool {
        let ports = self.ports.as_ref();
        ports.is_some_and(|ports| !ports.iter().any(|port| port == name))
    }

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
            *counts.entry(service.name.clone()).or_insert(0_usize) += 1;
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
    pub engine: String,
}

/// The longest name the contract allows.
const NAME_MAX: usize = 63;

/// Whether `name` is a DNS label as the contract asks: 1 to 63 lowercase
/// letters, digits and hyphens, starting and ending with a letter or digit.
pub fn is_label(name: &str) -> bool {
    let edge = |character: char| character.is_ascii_lowercase() || character.is_ascii_digit();
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .chars()
            .all(|character| edge(character) || character == '-')
        && name.starts_with(edge)
        && name.ends_with(edge)
}

/// The plugins that a database can run on, in the order of the form.
pub fn engines(plugins: &[Plugin]) -> impl Iterator<Item = &Plugin> {
    plugins.iter().filter(|plugin| plugin.group == "database")
}

/// The form of a new database: a name that is a DNS label, and one of the
/// engines offered.
pub fn database(
    name: &str,
    engine: Option<usize>,
    plugins: &[Plugin],
) -> Result<DatabaseEntry, Wording> {
    let name = name.trim();
    if !is_label(name) {
        return Err(errors::DATABASE_NAME_INVALID);
    }
    let engine = engine
        .and_then(|index| engines(plugins).nth(index))
        .ok_or(errors::ENGINE_MISSING)?;
    if name.len() as u64 > engine.longest_name {
        return Err(errors::database_name_long(
            &engine.title,
            engine.longest_name,
        ));
    }
    Ok(DatabaseEntry {
        name: name.to_owned(),
        engine: engine.name.clone(),
    })
}

/// Whether the Console offers to start or to stop a database: `Some(true)` to
/// start it, and nothing for one that cannot have a server or is being
/// deleted. A database that was saved before Canaveral ran servers gets one
/// when it is started, if its engine has one and its name leaves room for it.
/// An older installation does not list its engines, and decides that itself.
pub fn can_run(database: &DatabaseResource, plugins: &[Plugin]) -> Option<bool> {
    let Some(runtime) = &database.runtime else {
        let known = engines(plugins).any(|engine| {
            engine.name == database.spec.engine
                && engine.capacity.is_some()
                && database.spec.name.len() as u64 <= engine.longest_name
        });
        return (known || plugins.is_empty()).then_some(true);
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
}

/// The service chosen in the connect form, from the services it offered. A
/// choice of the service the database is already connected to changes
/// nothing, and is refused before sending.
pub fn binding(
    choice: Option<usize>,
    services: &[ServiceName],
    current: Option<Id>,
) -> Result<Id, Wording> {
    let id = choice
        .and_then(|index| services.get(index))
        .map(|service| service.id)
        .ok_or(errors::SERVICE_MISSING)?;
    if current == Some(id) {
        return Err(errors::ALREADY_CONNECTED);
    }
    Ok(id)
}

/// Two made-up engines, one with a server and one without.
#[cfg(test)]
pub(crate) fn test_engines() -> Vec<Plugin> {
    let room =
        serde_json::json!({ "cpuMillicores": 1, "memoryBytes": 1, "sizeBytes": 10_u64 << 30 });
    serde_json::from_value(serde_json::json!([
        { "name": "test_server", "title": "Test Server", "summary": "One with a server.",
          "group": "database", "longestName": 60, "endpoints": [], "actions": ["stop"],
          "cannot": [], "version": "2", "capacity": { "least": room, "usual": room } },
        { "name": "test_file", "title": "Test File", "summary": "One without a server.",
          "group": "database", "longestName": 63, "endpoints": [], "actions": [],
          "cannot": [] },
        { "name": "test_other", "title": "Other", "summary": "Not a database.",
          "group": "other", "longestName": 63, "endpoints": [], "actions": [],
          "cannot": [] },
    ]))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(name: &str, engine: Option<usize>) -> Result<DatabaseEntry, Wording> {
        super::database(name, engine, &test_engines())
    }

    #[test]
    fn a_database_name_is_a_dns_label() {
        assert_eq!(
            database(" orders-2 ", Some(0)),
            Ok(DatabaseEntry {
                name: "orders-2".into(),
                engine: "test_server".into(),
            })
        );
        assert_eq!(
            database("cache", Some(1)).map(|entry| entry.engine),
            Ok("test_file".into())
        );
        assert!(database(&"a".repeat(63), Some(1)).is_ok());
        assert!(database(&"a".repeat(60), Some(0)).is_ok());
        assert_eq!(
            database(&"a".repeat(61), Some(0)),
            Err(errors::database_name_long("Test Server", 60))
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
    fn a_connection_names_one_of_the_services_offered() {
        let api: Id = "2c000000-0000-4000-8000-000000000001".parse().unwrap();
        let worker: Id = "2c000000-0000-4000-8000-000000000002".parse().unwrap();
        let services = [
            ServiceName {
                id: api,
                name: "Example API".into(),
                leaving: false,
                stopped: false,
                ports: None,
                volumes: Vec::new(),
            },
            ServiceName {
                id: worker,
                name: "Example Worker".into(),
                leaving: false,
                stopped: false,
                ports: None,
                volumes: Vec::new(),
            },
        ];
        assert_eq!(binding(Some(1), &services, None), Ok(worker));
        assert_eq!(binding(Some(1), &services, Some(api)), Ok(worker));
        assert_eq!(
            binding(Some(0), &services, Some(api)),
            Err(errors::ALREADY_CONNECTED)
        );
        assert_eq!(binding(None, &services, None), Err(errors::SERVICE_MISSING));
        assert_eq!(binding(Some(0), &[], None), Err(errors::SERVICE_MISSING));
    }

    #[test]
    fn a_service_that_is_being_removed_is_not_offered() {
        let service = |name: &str| ServiceName {
            id: "2c000000-0000-4000-8000-000000000001".parse().unwrap(),
            name: name.into(),
            leaving: false,
            stopped: false,
            ports: None,
            volumes: Vec::new(),
        };
        let services = [service("api"), service("worker").leave()];
        assert_eq!(services[1].name, "worker (being removed)");
        assert_eq!(ServiceName::offered(&services), [service("api")]);
    }
}
