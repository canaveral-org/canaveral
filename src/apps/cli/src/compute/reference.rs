//! A VM, service or route of the chosen project by its ID or its name.

use super::{
    Api, Failure,
    permanent::{Kind, list_call},
};
use canaveral_sdk::{ListOptions, collect_pages};
use serde::Deserialize;
use std::{convert::Infallible, str::FromStr};
use uuid::Uuid;

/// What reads as an ID is one, also if a resource has it as its name.
#[derive(Clone, Debug)]
pub(super) enum Reference {
    Id(Uuid),
    Name(String),
}

impl FromStr for Reference {
    type Err = Infallible;

    fn from_str(value: &str) -> Result<Self, Infallible> {
        Ok(value
            .parse()
            .map_or_else(|_| Self::Name(value.to_owned()), Self::Id))
    }
}

#[derive(Deserialize)]
struct Listed {
    id: Uuid,
    state: String,
    spec: Named,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

impl Reference {
    /// Find what a change is for and keep its ID in place of the name. The API
    /// knows a repeated operation by the ID in its path, and the name can lead
    /// to another resource by then, so a repeat must give the ID.
    pub(super) async fn pin(
        &mut self,
        api: &Api,
        org: Uuid,
        project: Uuid,
        kind: Kind,
    ) -> Result<Option<Uuid>, Failure> {
        if matches!(self, Self::Id(_)) {
            return Ok(None);
        }
        if api.operation_id.is_some() {
            return Err(crate::local(
                "--operation-id needs the ID of the resource: its name can lead to another one by now",
            ));
        }
        let id = self.clone().find(api, org, project, kind).await?;
        *self = Self::Id(id);
        Ok(Some(id))
    }

    /// The ID this refers to in the project. Names are not unique, and a name
    /// that several resources share is refused: a guess could delete the wrong
    /// one. A resource being deleted gives its name up to a newer one, as it
    /// does in the project's network.
    pub(super) async fn find(
        self,
        api: &Api,
        org: Uuid,
        project: Uuid,
        kind: Kind,
    ) -> Result<Uuid, Failure> {
        let name = match self {
            Self::Id(id) => return Ok(id),
            Self::Name(name) => name,
        };
        let found = search(&name, api, org, project, kind).await?;
        let found = if found.kept.is_empty() {
            found.deleting
        } else {
            found.kept
        };
        match found.as_slice() {
            [id] => Ok(*id),
            [] => Err(Failure::UnknownName {
                kind: kind.label(),
                name,
            }),
            _ => Err(Failure::SharedName {
                kind: kind.label(),
                name,
                ids: found,
            }),
        }
    }
}

/// What has a name in the project.
struct Found {
    kept: Vec<Uuid>,
    deleting: Vec<Uuid>,
}

async fn search(
    name: &str,
    api: &Api,
    org: Uuid,
    project: Uuid,
    kind: Kind,
) -> Result<Found, Failure> {
    let (mut kept, mut deleting) = (Vec::new(), Vec::new());
    for listed in all(api, org, project, kind).await? {
        if listed.spec.name == name {
            if listed.state == "deleting" {
                deleting.push(listed.id);
            } else {
                kept.push(listed.id);
            }
        }
    }
    Ok(Found { kept, deleting })
}

/// Each one in the project that is not being deleted, with its name.
pub(super) async fn names(
    api: &Api,
    org: Uuid,
    project: Uuid,
    kind: Kind,
) -> Result<Vec<(Uuid, String)>, Failure> {
    let all = all(api, org, project, kind).await?.into_iter();
    let kept = all.filter(|listed| listed.state != "deleting");
    Ok(kept.map(|listed| (listed.id, listed.spec.name)).collect())
}

async fn all(api: &Api, org: Uuid, project: Uuid, kind: Kind) -> Result<Vec<Listed>, Failure> {
    let client = api.client.with_credentials(api.session()?);
    let page = move |cursor| {
        let limit = Some(200);
        list_call(kind, &client, org, project, ListOptions { cursor, limit })
    };
    let items = collect_pages(page).await?.items.into_iter();
    let listed = items.map(serde_json::from_value);
    listed
        .collect::<Result<_, _>>()
        .map_err(|_| Failure::Network)
}

/// Refuses a name that something in the project already has. One that is being
/// deleted gives its name up.
pub(super) async fn refuse_taken(
    name: &str,
    api: &Api,
    org: Uuid,
    project: Uuid,
    kind: Kind,
) -> Result<(), Failure> {
    let found = search(name, api, org, project, kind).await?;
    let Some(id) = found.kept.first() else {
        return Ok(());
    };
    let kind = kind.label();
    Err(Failure::Guide(format!(
        "this project already has a {kind} named {name:?} ({id}), so nothing was created. Change \
         that one, choose another name, or give an ID of your own to have two with one name"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{permanent::Command, wait::Wait};
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use serde_json::{Value, json};

    fn service(id: u128, name: &str, state: &str) -> Value {
        json!({"id": Uuid::from_u128(id), "state": state, "spec": {"name": name}})
    }

    fn page(items: &[Value], next: Option<&str>) -> FakeResponse {
        let body = json!({"items": items, "nextCursor": next, "watchCursor": "0"});
        FakeResponse::new(200, body)
    }

    #[tokio::test]
    async fn a_change_by_name_is_repeated_by_id_only() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = crate::cli::fake_api(&fake, directory.path());
        let (scope, web) = (Uuid::from_u128(1), Uuid::from_u128(4));
        let spec = directory.path().join("spec.json");
        std::fs::write(&spec, "{}").unwrap();
        let changes = |reference: &str| {
            let id = || reference.parse::<Reference>().unwrap();
            let (version, stack) = (3, scope);
            let spec = spec.clone();
            [
                (
                    "deleteService",
                    Command::Delete {
                        id: id(),
                        version: Some(version),
                        wait: Wait::default(),
                    },
                ),
                (
                    "editService",
                    Command::Edit {
                        id: id(),
                        version: Some(version),
                        spec,
                        wait: Wait::default(),
                    },
                ),
                (
                    "manageService",
                    Command::Adopt {
                        id: id(),
                        version,
                        stack,
                    },
                ),
                ("manageService", Command::Release { id: id(), version }),
                (
                    "editService",
                    Command::Stop {
                        id: id(),
                        version: Some(version),
                        wait: Wait::default(),
                    },
                ),
                (
                    "editService",
                    Command::Start {
                        id: id(),
                        version: Some(version),
                        wait: Wait::default(),
                    },
                ),
                ("restartService", Command::Restart { id: id() }),
                (
                    "rollBackService",
                    Command::Rollback {
                        id: id(),
                        options: crate::cli::rollback::Options {
                            to: Some(2),
                            version: Some(version),
                            data_stays: true,
                        },
                    },
                ),
            ]
        };

        // The answer is lost: the message gives the ID that the name led to.
        let all = || changes("web").into_iter();
        let all = all()
            .map(|it| (it, false))
            .chain(all().map(|it| (it, true)));
        for ((operation, change), cut) in all {
            fake.reply("listServices", page(&[service(4, "web", "desired")], None));
            match cut {
                true => fake.disconnect(operation),
                false => fake.reply(
                    operation,
                    FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
                ),
            }
            let failure = change.run(&api, scope, scope, Kind::Service).await;
            let failure = failure.unwrap_err();
            assert_eq!(failure.exit_code(), 8, "{operation}");
            assert_eq!(failure.json()["resourceId"], json!(web), "{operation}");
            let message = failure.to_string();
            assert!(message.contains(&format!("the ID {web} ")));
            let sent = fake.requests().last().unwrap().operation_id.unwrap();
            assert!(message.contains(&format!("--operation-id {sent}")));
        }

        // A repeat by name sends nothing, not even the read of the list.
        api.operation_id = Some(Uuid::from_u128(7));
        let before = fake.requests().len();
        for (operation, change) in changes("web") {
            let failure = change.run(&api, scope, scope, Kind::Service).await;
            let failure = failure.unwrap_err();
            assert_eq!(failure.exit_code(), 2, "{operation}");
            assert!(failure.to_string().contains("--operation-id needs the ID"));
        }
        assert_eq!(fake.requests().len(), before);

        // By ID it goes to that resource with the operation ID.
        for (operation, change) in changes(&web.to_string()) {
            fake.reply(
                operation,
                FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
            );
            let failure = change.run(&api, scope, scope, Kind::Service).await;
            let failure = failure.unwrap_err();
            assert!(failure.json().get("resourceId").is_none(), "{operation}");
            let request = fake.requests().pop().unwrap();
            assert_eq!(request.operation, operation);
            assert_eq!(request.operation_id, api.operation_id);
            assert!(request.path.contains(&web.to_string()));
        }
    }

    #[tokio::test]
    async fn a_service_without_an_id_gets_one_and_never_a_twin() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = crate::cli::fake_api(&fake, directory.path());
        let scope = Uuid::from_u128(1);
        let spec = directory.path().join("spec.json");
        let config = json!({"architecture": "aarch64", "replicas": 1, "containers": []});
        let body = json!({"schemaVersion": 1, "name": "web",
            "workload": {"kind": "service", "config": config}});
        std::fs::write(&spec, body.to_string()).unwrap();
        let create = async |api: &Api| {
            let words = ["canaveral", "service", "create", "--spec"];
            let words = words.into_iter().chain([spec.to_str().unwrap()]);
            let args = <crate::cli::Args as clap::Parser>::try_parse_from(words).unwrap();
            let crate::cli::Operation::Service {
                command: crate::cli::ingress_client::Service::Common(command),
                ..
            } = args.command
            else {
                panic!("a service command");
            };
            let failure = command.run(api, scope, scope, Kind::Service).await;
            failure.unwrap_err()
        };

        // The name is taken: a second try must not start a second service.
        fake.reply("listServices", page(&[service(4, "web", "desired")], None));
        let failure = create(&api).await;
        assert_eq!(failure.exit_code(), 2);
        assert!(failure.to_string().contains("already has a service named"));
        assert_eq!(fake.requests().len(), 1);

        // One that is being deleted gives the name up. When the answer is
        // lost, the message names the new ID, so a repeat finds the same one.
        for cut in [false, true] {
            fake.reply("listServices", page(&[service(4, "web", "deleting")], None));
            match cut {
                true => fake.disconnect("createService"),
                false => fake.reply(
                    "createService",
                    FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
                ),
            }
            let failure = create(&api).await;
            assert_eq!(failure.exit_code(), 8);
            let sent = fake.requests().pop().unwrap();
            assert_eq!(sent.operation, "createService");
            let id = failure.json()["resourceId"].as_str().unwrap().to_owned();
            assert!(sent.path.ends_with(&id) && failure.to_string().contains(&id));
        }

        // A repeat without that ID would make another service.
        api.operation_id = Some(Uuid::from_u128(7));
        let before = fake.requests().len();
        assert_eq!(create(&api).await.exit_code(), 2);
        assert_eq!(fake.requests().len(), before);
    }

    #[tokio::test]
    async fn a_looked_up_version_is_named_for_the_repeat() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(4);
        let delete = || Command::Delete {
            id: Reference::Id(id),
            version: None,
            wait: Wait::default(),
        };
        let read = json!({"id": id, "version": 6});
        for cut in [false, true] {
            fake.reply("getService", FakeResponse::new(200, read.clone()));
            match cut {
                true => fake.disconnect("deleteService"),
                false => fake.reply(
                    "deleteService",
                    FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
                ),
            }
            let failure = delete().run(&api, id, id, Kind::Service).await.unwrap_err();
            assert_eq!(failure.json()["version"], 6);
            assert!(failure.to_string().contains("--version 6, --operation-id"));
            assert_eq!(fake.requests().pop().unwrap().expected_version, Some(6));
        }

        // The API knows the repeat by that version, not by a newer one.
        api.operation_id = Some(Uuid::from_u128(7));
        let before = fake.requests().len();
        let failure = delete().run(&api, id, id, Kind::Service).await.unwrap_err();
        assert!(failure.to_string().contains("needs the --version"));
        assert_eq!(fake.requests().len(), before);
    }

    #[tokio::test]
    async fn a_name_leads_to_the_one_resource_that_has_it_or_to_none() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let api = crate::cli::fake_api(&fake, directory.path());
        let id = Uuid::from_u128(1);
        let delete = async |reference: &str| {
            let command = Command::Delete {
                id: reference.parse().unwrap(),
                version: Some(3),
                wait: Wait::default(),
            };
            command.run(&api, id, id, Kind::Service).await
        };
        let deleted = |from: usize| {
            fake.requests()[from..]
                .iter()
                .filter(|request| request.operation == "deleteService")
                .map(|request| request.path.rsplit('/').next().unwrap().to_owned())
                .collect::<Vec<_>>()
        };

        // The name is on the second page, and an older service that is being
        // deleted still has it too.
        let refused = || FakeResponse::problem(412, "version_conflict");
        fake.reply(
            "listServices",
            page(
                &[service(2, "web", "deleting"), service(3, "webs", "desired")],
                Some("next"),
            ),
        );
        fake.reply("listServices", page(&[service(4, "web", "desired")], None));
        fake.reply("deleteService", refused());
        assert_eq!(delete("web").await.unwrap_err().exit_code(), 5);
        assert_eq!(deleted(0), [Uuid::from_u128(4).to_string()]);

        // An ID is used as it is, without a list.
        let before = fake.requests().len();
        fake.reply("deleteService", refused());
        let _ = delete(&Uuid::from_u128(9).to_string()).await;
        assert_eq!(fake.requests().len(), before + 1);
        assert_eq!(deleted(before), [Uuid::from_u128(9).to_string()]);

        // No service has the name, or more than one has: nothing is deleted.
        let before = fake.requests().len();
        fake.reply("listServices", page(&[service(4, "web", "desired")], None));
        let failure = delete("Web").await.unwrap_err();
        assert_eq!(
            (failure.exit_code(), &failure.json()["code"]),
            (4, &json!("not_found"))
        );
        assert!(
            failure
                .to_string()
                .contains("No service in this project is named \"Web\"")
        );
        fake.reply(
            "listServices",
            page(
                &[service(4, "web", "desired"), service(5, "web", "desired")],
                None,
            ),
        );
        let failure = delete("web").await.unwrap_err();
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(
            failure.json()["ids"],
            json!([Uuid::from_u128(4), Uuid::from_u128(5)])
        );
        assert!(
            failure
                .to_string()
                .contains(&Uuid::from_u128(5).to_string())
        );
        assert!(deleted(before).is_empty());
    }
}
