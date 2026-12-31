//! Priority levels: which work gets room first.

use super::{Api, Failure};
use crate::local;
use canaveral_sdk::Body;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Priority {
    /// Show the cluster's levels, from high to low, for operators.
    Show,
    /// Replace the levels with those in a JSON file, for operators.
    Update {
        #[arg(long)]
        version: u64,
        /// The levels, defaults, projectMaximum and replace fields.
        #[arg(long)]
        levels_file: PathBuf,
    },
    /// Show the levels a project may choose and what it chose.
    Project(Scope),
    /// Set the highest level a project may choose, for operators.
    Maximum {
        #[command(flatten)]
        project: Scope,
        /// The name or ID of a level. Without it the cluster's maximum counts.
        #[arg(long)]
        level: Option<String>,
    },
    /// Set the level of an app, virtual machine or database.
    Set {
        #[command(flatten)]
        project: Scope,
        #[command(flatten)]
        work: Work,
        /// The name or ID of a level. Without it the default of its kind counts.
        #[arg(long)]
        level: Option<String>,
    },
}

#[derive(Args)]
pub(super) struct Scope {
    #[arg(long)]
    organisation: Uuid,
    #[arg(long)]
    project: Uuid,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(super) struct Work {
    #[arg(long)]
    app: Option<Uuid>,
    #[arg(long)]
    vm: Option<Uuid>,
    #[arg(long)]
    database: Option<Uuid>,
}

impl Work {
    fn kind(&self) -> (&'static str, Option<Uuid>) {
        match self {
            Self { vm: Some(id), .. } => ("vm", Some(*id)),
            Self {
                database: Some(id), ..
            } => ("database", Some(*id)),
            Self { app, .. } => ("app", *app),
        }
    }
}

/// The ID of the level with this name, or this ID, in a list the API gave.
fn level_id(list: &Value, wanted: &str) -> Result<Value, Failure> {
    let levels = list["levels"].as_array().into_iter().flatten();
    let mut found = levels.filter(|level| {
        level["name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
            || wanted.parse().is_ok_and(|id: u64| level["id"] == id)
    });
    match (found.next(), found.next()) {
        (Some(level), None) => Ok(level["id"].clone()),
        (None, _) => Err(local("no priority level has that name or ID")),
        _ => Err(local("more than one priority level matches; use its ID")),
    }
}

impl Priority {
    pub(super) async fn run(self, api: &Api) -> Result<Value, Failure> {
        let client = &api.client;
        let call = match self {
            Self::Show => client.get_priority_levels().untyped(),
            Self::Update {
                version,
                levels_file,
            } => {
                let bytes = std::fs::read(levels_file)
                    .map_err(|_| local("could not read the priority levels file"))?;
                let body: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| local("the priority levels file is not valid JSON"))?;
                client
                    .set_priority_levels(version, Body::raw(body))
                    .untyped()
            }
            Self::Project(scope) => client
                .get_project_priority(scope.organisation, scope.project)
                .untyped(),
            Self::Maximum { project, level } => {
                let level = match level {
                    Some(level) => {
                        level_id(&api.send(client.get_priority_levels()).await?, &level)?
                    }
                    None => Value::Null,
                };
                client
                    .set_project_priority_maximum(
                        project.organisation,
                        project.project,
                        Body::raw(json!({ "level": level })),
                    )
                    .untyped()
            }
            Self::Set {
                project,
                work,
                level,
            } => {
                let level = match level {
                    Some(level) => {
                        let known =
                            client.get_project_priority(project.organisation, project.project);
                        level_id(&api.send(known).await?, &level)?
                    }
                    None => Value::Null,
                };
                let (kind, id) = work.kind();
                client
                    .set_work_priority(
                        project.organisation,
                        project.project,
                        Body::raw(json!({ "kind": kind, "id": id, "level": level })),
                    )
                    .untyped()
            }
        };
        api.send(call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_is_found_by_its_name_or_id_and_never_guessed() {
        let list = json!({"levels": [
            {"id": 2, "name": "High"},
            {"id": 3, "name": "Normal"},
            {"id": 7, "name": "2"},
        ]});
        assert_eq!(level_id(&list, "high").unwrap(), 2);
        assert_eq!(level_id(&list, "3").unwrap(), 3);
        for wanted in ["2", "Hi", "4", ""] {
            assert!(level_id(&list, wanted).is_err(), "{wanted}");
        }
    }
}
