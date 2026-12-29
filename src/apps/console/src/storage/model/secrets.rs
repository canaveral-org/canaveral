//! The passwords and keys that a project keeps for its services. The API
//! gives their names and never a value.

use canaveral_sdk::{
    types::{Id, SecretResource, ServiceResource},
    Secret,
};

use super::{
    databases::is_label,
    errors::{self, Wording},
};

/// What the contract takes in one container.
pub const PER_CONTAINER: usize = 8;
/// What the contract takes as a value, in bytes.
const VALUE_MAX: usize = 32 * 1024;

/// The form of a new secret. The value is sent as it is, with its spaces.
pub fn entry(name: &str, typed: &str) -> Result<(String, Secret), Wording> {
    let name = name.trim();
    if !is_label(name) {
        return Err(errors::SECRET_NAME_INVALID.at(0));
    }
    Ok((name.to_owned(), value(typed).map_err(|error| error.at(1))?))
}

/// The value of a secret that a person typed or pasted.
pub fn value(typed: &str) -> Result<Secret, Wording> {
    match typed.len() {
        0 => Err(errors::SECRET_VALUE_MISSING),
        1..=VALUE_MAX => Ok(Secret::new(typed.to_owned())),
        _ => Err(errors::SECRET_VALUE_TOO_LONG),
    }
}

/// A secret that a container of a service reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Used {
    pub id: Id,
    /// The place of the container in its service.
    pub container: usize,
    /// The name of the container, when the service has several.
    pub reader: Option<String>,
    /// Its name and version, once the secrets are read.
    pub known: Option<(String, u64)>,
    /// The other services of the project that read it.
    pub others: Vec<String>,
}

/// The names of the services that read a secret, in the same order however the
/// services were read.
pub fn readers_of(id: Id, services: &[ServiceResource]) -> Vec<String> {
    let readers = services.iter().filter(|service| names(service, id));
    let mut readers: Vec<_> = readers.map(|service| service.spec.name.clone()).collect();
    readers.sort_unstable();
    readers
}

fn names(service: &ServiceResource, id: Id) -> bool {
    let containers = &service.spec.workload.config.containers;
    let mut secrets = containers.iter().flat_map(|container| &container.secrets);
    secrets.any(|secret| secret.id == id)
}

/// The secrets of `service`. `secrets` and `services` are those of its project.
pub fn used(
    service: &ServiceResource,
    secrets: &[SecretResource],
    services: &[ServiceResource],
) -> Vec<Used> {
    let containers = &service.spec.workload.config.containers;
    let several = containers.len() > 1;
    let of_container = |(index, container): (usize, &_)| {
        let container: &canaveral_sdk::types::PermanentContainer = container;
        let one = |id: Id| {
            let known = secrets.iter().find(|secret| secret.id == id);
            let others = services
                .iter()
                .filter(|other| other.id != service.id && names(other, id));
            Used {
                id,
                container: index,
                reader: several.then(|| container.name.clone()),
                known: known.map(|secret| (secret.name.clone(), secret.version)),
                others: others.map(|other| other.spec.name.clone()).collect(),
            }
        };
        let used = container.secrets.iter().map(|secret| one(secret.id));
        used.collect::<Vec<_>>()
    };
    let containers = containers.iter().enumerate();
    containers.flat_map(of_container).collect()
}

/// The containers of a service that can read one more secret, by their place.
pub fn readers(service: &ServiceResource) -> Vec<(usize, String)> {
    let containers = service.spec.workload.config.containers.iter().enumerate();
    containers
        .filter(|(_, container)| container.secrets.len() < PER_CONTAINER)
        .map(|(index, container)| (index, container.name.clone()))
        .collect()
}

/// The secrets of the project that no container of `service` reads, by name.
pub fn offers(service: &ServiceResource, secrets: &[SecretResource]) -> Vec<(Id, String)> {
    let mut offers: Vec<_> = secrets
        .iter()
        .filter(|secret| !names(service, secret.id))
        .map(|secret| (secret.id, secret.name.clone()))
        .collect();
    offers.sort_by(|(_, one), (_, other)| one.cmp(other));
    offers
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn id(number: usize) -> String {
        format!("5e000000-0000-4000-8000-{number:012}")
    }

    fn secret(number: usize, name: &str) -> SecretResource {
        serde_json::from_value(json!({
            "id": id(number), "name": name, "version": 3,
            "project": { "organisationId": id(100), "projectId": id(101) },
        }))
        .unwrap()
    }

    /// A service with these secrets in each of its containers.
    fn service(number: usize, name: &str, containers: &[&[usize]]) -> ServiceResource {
        let containers = containers.iter().enumerate().map(|(index, secrets)| {
            let secrets = secrets.iter().map(|secret| json!({ "id": id(*secret) }));
            json!({
                "name": format!("part-{index}"), "image": { "id": id(102) },
                "resources": { "cpuMillicores": 1, "memoryBytes": 1, "diskBytes": 1,
                               "gpuMemoryBytes": 0 },
                "ports": [], "restartPolicy": "always", "volumes": [],
                "secrets": secrets.collect::<Vec<_>>(),
            })
        });
        let containers = containers.collect::<Vec<Value>>();
        serde_json::from_value(json!({
            "id": id(number), "version": 1, "generation": 1, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
            "project": { "organisationId": id(100), "projectId": id(101) },
            "spec": { "name": name, "schemaVersion": 1, "workload": { "kind": "service",
                "config": { "architecture": "x86_64", "replicas": 1, "containers": containers } } },
        }))
        .unwrap()
    }

    #[test]
    fn a_value_is_kept_as_it_is_and_never_shown() {
        let (name, value) = entry(" db-password ", " two words ").unwrap();
        assert_eq!((&*name, value.expose()), ("db-password", " two words "));
        assert!(!format!("{value:?}").contains("two words"));
        assert!(super::value(&"é".repeat(VALUE_MAX / 2)).is_ok());
        for (name, typed, refused) in [
            ("", "value", errors::SECRET_NAME_INVALID),
            ("DB_PASSWORD", "value", errors::SECRET_NAME_INVALID),
            ("db-password", "", errors::SECRET_VALUE_MISSING),
            (
                "db-password",
                &"é".repeat(VALUE_MAX / 2 + 1),
                errors::SECRET_VALUE_TOO_LONG,
            ),
        ] {
            assert_eq!(entry(name, typed).unwrap_err(), refused, "{name}");
        }
    }

    #[test]
    fn a_secret_says_which_other_services_read_it() {
        let secrets = [secret(1, "token"), secret(2, "db-password")];
        let web = service(11, "web", &[&[1]]);
        let services = [
            web.clone(),
            service(12, "worker", &[&[2, 1]]),
            service(13, "mailer", &[&[2]]),
        ];
        let read = used(&web, &secrets, &services);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].known, Some(("token".into(), 3)));
        assert_eq!(
            (&read[0].reader, &*read[0].others),
            (&None, &["worker".into()][..])
        );
        // Before the secrets are read there is no name to show.
        assert_eq!(used(&web, &[], &services)[0].known, None);
        assert_eq!(
            offers(&web, &secrets),
            [(secrets[1].id, "db-password".to_owned())]
        );
    }

    #[test]
    fn only_a_container_with_room_reads_one_more() {
        let full: Vec<_> = (1..=PER_CONTAINER).collect();
        let web = service(11, "web", &[&full, &[1]]);
        assert_eq!(readers(&web), [(1, "part-1".to_owned())]);
        let read = used(&web, &[], &[]);
        assert_eq!(read.len(), PER_CONTAINER + 1);
        let last = read.last().unwrap();
        assert_eq!(
            (last.container, last.reader.as_deref()),
            (1, Some("part-1"))
        );
    }
}
