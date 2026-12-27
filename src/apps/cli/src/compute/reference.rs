//! A VM, service or route of the chosen project by its ID or its name.

use super::{
    permanent::{list_call, Kind},
    Api, Failure,
};
use canaveral_sdk::{collect_pages, ListOptions};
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
        let client = api.client.with_credentials(api.session()?);
        let page = move |cursor| {
            let limit = Some(200);
            list_call(kind, &client, org, project, ListOptions { cursor, limit })
        };
        let (mut kept, mut deleting) = (Vec::new(), Vec::new());
        for item in collect_pages(page).await?.items {
            let listed: Listed = serde_json::from_value(item).map_err(|_| Failure::Network)?;
            if listed.spec.name == name {
                if listed.state == "deleting" {
                    deleting.push(listed.id);
                } else {
                    kept.push(listed.id);
                }
            }
        }
        let found = if kept.is_empty() { deleting } else { kept };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::permanent::Command;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use serde_json::{json, Value};

    fn service(id: u128, name: &str, state: &str) -> Value {
        json!({"id": Uuid::from_u128(id), "state": state, "spec": {"name": name}})
    }

    fn page(items: &[Value], next: Option<&str>) -> FakeResponse {
        let body = json!({"items": items, "nextCursor": next, "watchCursor": "0"});
        FakeResponse::new(200, body)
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
                version: 3,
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
        assert!(failure
            .to_string()
            .contains("No service in this project is named \"Web\""));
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
        assert!(failure
            .to_string()
            .contains(&Uuid::from_u128(5).to_string()));
        assert!(deleted(before).is_empty());
    }
}
