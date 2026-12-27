use super::{Api, Failure};
use canaveral_sdk::{
    collect_pages,
    types::{Me, OrganisationListItem, Project, ProjectMember, ProjectRole},
    ErrorCode, ListOptions,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashSet;
use uuid::Uuid;

const BASELINE: &str = "v0.10.0-rc.1";
pub(super) const INCOMPLETE: &str = "not checked: ask an admin of the project to run this";

pub(super) async fn run(api: &Api, organisation: Option<Uuid>) -> Result<Value, Failure> {
    let contract = api.send(api.client.get_open_api()).await?;
    let Some(roles) = contract["components"]["schemas"]["ProjectRole"]["enum"].as_array() else {
        return Err(crate::local(
            "could not identify the daemon's project roles",
        ));
    };
    if roles.iter().any(|role| role == "admin") {
        return Ok(json!({
            "outcome": "already_upgraded",
            "message": "The daemon already uses the new project roles. There is nothing to do."
        }));
    }
    if !["owner", "member", "viewer"]
        .iter()
        .all(|role| roles.iter().any(|value| value == role))
    {
        return Err(crate::local(
            "could not identify the daemon's project roles",
        ));
    }

    let credentials = api.session()?;
    let client = api.client.clone();
    let organisations = if let Some(id) = organisation {
        vec![id]
    } else {
        // Operators can see organisations they do not belong to.
        let me: Me = client
            .get_me()
            .credentials(credentials.clone())
            .await?
            .decode()?;
        let memberships: HashSet<_> = me
            .memberships
            .into_iter()
            .map(|m| m.organisation_id)
            .collect();
        let credentials = credentials.clone();
        let client = client.clone();
        let all = collect_pages(move |cursor| {
            client
                .list_organisations(ListOptions {
                    cursor,
                    limit: None,
                })
                .credentials(credentials.clone())
        })
        .await?;
        decode::<OrganisationListItem>(all.items)?
            .into_iter()
            .filter(|org| memberships.contains(&org.id))
            .map(|org| org.id)
            .collect()
    };

    let mut projects = Vec::new();
    let mut not_checked = Vec::new();
    let mut unknown_roles = false;
    for organisation in organisations {
        let all = {
            let client = client.clone();
            let credentials = credentials.clone();
            collect_pages(move |cursor| {
                client
                    .list_projects(
                        organisation,
                        ListOptions {
                            cursor,
                            limit: None,
                        },
                    )
                    .credentials(credentials.clone())
            })
            .await?
        };
        for project in decode::<Project>(all.items)? {
            let members = {
                let client = client.clone();
                let credentials = credentials.clone();
                collect_pages(move |cursor| {
                    client
                        .list_project_members(
                            organisation,
                            project.id,
                            ListOptions {
                                cursor,
                                limit: None,
                            },
                        )
                        .credentials(credentials.clone())
                })
                .await
                .map_err(Failure::from)
            };
            let scope = json!({
                "organisationId": organisation,
                "projectId": project.id,
                "name": project.name
            });
            let members = match members {
                Ok(members) => decode::<ProjectMember>(members.items)?,
                Err(Failure::Api(refusal))
                    if matches!(
                        (refusal.status, &refusal.code),
                        (403, ErrorCode::Forbidden) | (404, ErrorCode::NotFound)
                    ) =>
                {
                    not_checked.push(scope);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let changes: Vec<_> = members
                .into_iter()
                .map(|member| {
                    let (after, loses, gains) = changes(&member.role);
                    unknown_roles |= after.is_none();
                    json!({
                        "displayName": member.display_name,
                        "organisationMemberId": member.organisation_member_id,
                        "before": member.role,
                        "after": after,
                        "loses": loses,
                        "gains": gains,
                    })
                })
                .collect();
            let mut scope = scope;
            scope["members"] = json!(changes);
            projects.push(scope);
        }
    }

    let incomplete = !not_checked.is_empty() || unknown_roles;
    let mut report = json!({
        "outcome": if incomplete { "upgrade_preview_incomplete" } else { "complete" },
        "baseline": BASELINE,
        "projects": projects,
        "notChecked": not_checked,
    });
    let mut messages = Vec::new();
    if !not_checked.is_empty() {
        messages.push(INCOMPLETE);
    }
    if unknown_roles {
        messages.push("An unknown project role has no permission comparison.");
    }
    if incomplete {
        report["messages"] = json!(messages);
        return Err(Failure::UpgradePreviewIncomplete(report));
    }
    Ok(report)
}

fn decode<T: DeserializeOwned>(items: Vec<Value>) -> Result<Vec<T>, Failure> {
    serde_json::from_value(Value::Array(items)).map_err(|_| Failure::Network)
}

type Changes = (
    Option<&'static str>,
    Option<&'static [&'static str]>,
    Option<&'static [&'static str]>,
);

fn changes(role: &ProjectRole) -> Changes {
    // v0.10.0-rc.1 uses ReadPermanent for container output and lets members
    // write permanent workloads and volumes and publish ingress. AdminsBuild
    // reserves those actions and ReadServiceOutput for admins.
    match role.as_str() {
        "owner" => (Some("admin"), Some(&[]), Some(&[])),
        "member" => (
            Some("member"),
            Some(&[
                "Change services, volumes, VMs and routes",
                "Publish addresses",
                "Read container output",
            ]),
            Some(&[]),
        ),
        "viewer" => (
            Some("member"),
            Some(&["Read container output"]),
            Some(&["Borrow environments"]),
        ),
        _ => (None, None, None),
    }
}
