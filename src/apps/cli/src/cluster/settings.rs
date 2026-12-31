//! `canaveral settings`: every adjustable setting at one level, drawn from
//! the list that the API returns.

use super::{Api, Failure, resources::Page};
use crate::local;
use canaveral_sdk::Body;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use uuid::Uuid;

/// The level to read or change. Without one it is the whole cluster.
#[derive(Args)]
pub(super) struct Level {
    #[arg(long, conflicts_with_all = ["organisation", "project"], help = "One machine")]
    node: Option<Uuid>,
    #[arg(long, requires = "project", help = "The organisation of --project")]
    organisation: Option<Uuid>,
    #[arg(long, requires = "organisation", help = "One project")]
    project: Option<Uuid>,
}

#[derive(Args)]
pub(super) struct Change {
    #[command(flatten)]
    level: Level,
    #[arg(
        long,
        help = "Change only this version of the level's settings [default: the current version]"
    )]
    version: Option<u64>,
}

#[derive(Subcommand)]
pub(super) enum Settings {
    /// Show every setting, the value in use and where it comes from.
    List {
        #[command(flatten)]
        level: Level,
    },
    /// Show one setting.
    Show {
        key: String,
        #[command(flatten)]
        level: Level,
    },
    /// Choose a value, or limits for the levels below.
    Set {
        key: String,
        /// A number, addresses separated by commas, or JSON for roles and budgets.
        #[arg(required_unless_present_any = ["minimum", "maximum"])]
        value: Option<String>,
        #[arg(long, help = "The smallest value a project or machine may choose")]
        minimum: Option<u64>,
        #[arg(long, help = "The largest value a project or machine may choose")]
        maximum: Option<u64>,
        #[command(flatten)]
        change: Change,
    },
    /// Go back to the cluster's value, or on the cluster to our default.
    Reset {
        key: String,
        #[command(flatten)]
        change: Change,
    },
    /// Show who changed what, newest first. The cluster's history includes machines.
    History {
        #[arg(long, requires = "project")]
        organisation: Option<Uuid>,
        #[arg(long, requires = "organisation")]
        project: Option<Uuid>,
        #[command(flatten)]
        page: Page,
    },
}

impl Level {
    async fn list(&self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match (self.node, self.organisation, self.project) {
            (Some(node), ..) => client.list_node_settings(node),
            (None, Some(organisation), Some(project)) => {
                client.list_project_settings(organisation, project)
            }
            _ => client.list_settings(),
        };
        api.send(call).await
    }

    async fn change(&self, api: &Api, version: u64, body: Value) -> Result<Value, Failure> {
        let (client, body) = (&api.client, Body::raw(body));
        let call = match (self.node, self.organisation, self.project) {
            (Some(node), ..) => client.change_node_setting(node, version, body),
            (None, Some(organisation), Some(project)) => {
                client.change_project_setting(organisation, project, version, body)
            }
            _ => client.change_setting(version, body),
        };
        api.send(call).await
    }
}

impl Change {
    /// Sends the change on the version that was given or just read. A repeat
    /// with the same operation ID must carry the same version, so then the
    /// version has to be given.
    async fn send(
        self,
        api: &Api,
        key: &str,
        body: impl FnOnce(&Value) -> Result<Value, Failure>,
    ) -> Result<Value, Failure> {
        if api.operation_id.is_some() && self.version.is_none() {
            return Err(local("--operation-id needs --version for a setting"));
        }
        let list = self.level.list(api).await?;
        let setting = find(&list, key)?;
        let version = match self.version {
            Some(version) => version,
            None => list["version"].as_u64().ok_or(Failure::Network)?,
        };
        let looked_up = self.version.is_none().then_some(version);
        let body = body(setting)?;
        let limits = [&body["limits"], &setting["limits"]]
            .into_iter()
            .find(|limits| limits.is_object())
            .cloned();
        match self.level.change(api, version, body).await {
            Err(Failure::Api(refusal)) if refusal.code.as_str().starts_with("setting_") => {
                let outside = refusal.code.as_str() == "setting_outside_limits";
                let allowed = match limits.filter(|_| outside) {
                    Some(limits) => {
                        let end = |end: &str| limits[end].as_u64().or(setting[end].as_u64());
                        let [low, high] = ["minimum", "maximum"].map(end);
                        format!(
                            "{} to {}, the limits of the cluster",
                            low.unwrap_or_default(),
                            high.unwrap_or_default()
                        )
                    }
                    None => setting["allowed"].as_str().unwrap_or_default().to_owned(),
                };
                Err(Failure::Setting {
                    refusal,
                    allowed: allowed.into(),
                })
            }
            // Repeating with the ID alone would read a newer version.
            Err(failure) => Err(failure.of(None, looked_up)),
            result => result,
        }
    }
}

impl Settings {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        match self {
            Self::List { level } => level.list(api).await,
            Self::Show { key, level } => {
                let list = level.list(api).await?;
                let mut setting = find(&list, &key)?.clone();
                setting["version"] = list["version"].clone();
                Ok(setting)
            }
            Self::Set {
                key,
                value,
                minimum,
                maximum,
                change,
            } => {
                change
                    .send(api, &key, |setting| {
                        let mut body = json!({"key": key});
                        if let Some(value) = &value {
                            body["value"] = parse(setting, value)?;
                        }
                        if minimum.is_some() || maximum.is_some() {
                            // The API takes both ends together, so the one
                            // that was left out keeps what the cluster has.
                            let kept = |end: &str| setting["limits"][end].as_u64();
                            body["limits"] = json!({
                                "minimum": minimum.or_else(|| kept("minimum")),
                                "maximum": maximum.or_else(|| kept("maximum")),
                            });
                        }
                        Ok(body)
                    })
                    .await
            }
            Self::Reset { key, change } => {
                change
                    .send(api, &key, |_| Ok(json!({"key": key, "reset": true})))
                    .await
            }
            Self::History {
                organisation,
                project,
                page,
            } => {
                let client = &api.client;
                let call = match (organisation, project) {
                    (Some(organisation), Some(project)) => {
                        client.list_project_setting_changes(organisation, project, page.into())
                    }
                    _ => client.list_setting_changes(page.into()),
                };
                api.send(call).await
            }
        }
    }
}

fn find<'a>(list: &'a Value, key: &str) -> Result<&'a Value, Failure> {
    list["items"]
        .as_array()
        .ok_or(Failure::Network)?
        .iter()
        .find(|setting| setting["key"] == key)
        .ok_or_else(|| local("no such setting at this level; `settings list` shows them"))
}

/// The value as the API takes it. The API checks the range.
fn parse(setting: &Value, text: &str) -> Result<Value, Failure> {
    match setting["type"].as_str() {
        Some("integer") => text
            .parse::<u64>()
            .map(Value::from)
            .map_err(|_| local("the value must be a whole number without a unit")),
        Some("public_addresses") => Ok(text.split(',').map(str::trim).collect()),
        _ => serde_json::from_str(text).map_err(|_| local("the value must be JSON")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    #[test]
    fn a_value_is_read_by_the_type_of_its_setting() {
        let read = |kind: &str, text: &str| parse(&json!({"type": kind}), text).ok();
        assert_eq!(read("integer", "30"), Some(json!(30)));
        assert_eq!(read("integer", "30 days"), None);
        assert_eq!(
            read("public_addresses", "1.1.1.1, 9.9.9.9"),
            Some(json!(["1.1.1.1", "9.9.9.9"]))
        );
        assert_eq!(
            read("node_roles", r#"{"control":false,"host":["vm"]}"#),
            Some(json!({"control": false, "host": ["vm"]}))
        );
        assert_eq!(read("node_roles", "vm"), None);
    }

    #[test]
    fn a_setting_of_another_level_is_not_found() {
        let list = json!({"items": [{"key": "a.b"}], "version": 1});
        assert!(find(&list, "a.b").is_ok());
        assert!(matches!(find(&list, "a.c"), Err(Failure::Local(_))));
    }

    #[tokio::test]
    async fn a_lost_answer_names_the_version_for_the_repeat() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = crate::cli::fake_api(&fake, directory.path());
        let reset = |version| Settings::Reset {
            key: "a.b".into(),
            change: Change {
                level: Level {
                    node: None,
                    organisation: None,
                    project: None,
                },
                version,
            },
        };
        let list = json!({"items": [{"key": "a.b"}], "version": 6});
        for (given, named) in [(None, json!(6)), (Some(5), Value::Null)] {
            fake.reply("listSettings", FakeResponse::new(200, list.clone()));
            fake.disconnect("changeSetting");
            let failure = reset(given).run(&api).await.unwrap_err();
            assert_eq!(failure.exit_code(), 8);
            assert_eq!(failure.json()["version"], named);
            assert!(failure.to_string().contains("--operation-id"));
            let sent = fake.requests().pop().unwrap();
            assert_eq!(sent.expected_version, Some(given.unwrap_or(6)));
        }

        // A repeat that would read a newer version is refused before it asks.
        api.operation_id = Some(Uuid::from_u128(7));
        let before = fake.requests().len();
        assert_eq!(reset(None).run(&api).await.unwrap_err().exit_code(), 2);
        assert_eq!(fake.requests().len(), before);
    }
}
