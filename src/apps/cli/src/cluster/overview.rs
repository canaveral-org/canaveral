//! What `canaveral status` shows a person: the machines, every service with
//! its ready copies, and why something waits.

use super::{
    cluster, context, permanent,
    render::{self, Cell, Listing, Style, Table, Tone},
    Api, Failure,
};
use canaveral_sdk::{collect_pages, ListOptions};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde_json::{json, Value};
use std::fmt::Write as _;
use uuid::Uuid;

/// How many projects are read at the same time.
const PROJECTS_AT_ONCE: usize = 4;

/// Reads what the account may see. A member who is no operator gets their
/// projects without the machines.
pub(super) async fn read(api: &Api) -> Result<Value, Failure> {
    let client = api.client.with_credentials(api.session()?);
    let nodes = collect_pages(move |cursor| {
        client.list_nodes(ListOptions {
            cursor,
            limit: None,
        })
    });
    let (installation, diagnostics, nodes, organisations) = tokio::try_join!(
        async { allowed(api.send(api.client.get_installation()).await) },
        async { allowed(api.send(api.client.get_installation_diagnostics()).await) },
        async { allowed(nodes.await.map(|all| json!(all.items)).map_err(Into::into)) },
        context::organisations(api),
    )?;
    // An operator sees every organisation, but only members see its projects.
    let mut closed = 0;
    let mut projects = Vec::new();
    for organisation in organisations {
        let Some(found) = allowed(context::projects(api, organisation.id).await)? else {
            closed += 1;
            continue;
        };
        projects.extend(
            found
                .into_iter()
                .map(|project| (organisation.clone(), project)),
        );
    }
    let read = projects
        .into_iter()
        .map(|(organisation, project)| async move {
            let services = allowed(services(api, organisation.id, project.id).await)?;
            Ok::<_, Failure>(json!({
                "organisation": organisation.name, "project": project.name, "services": services,
            }))
        });
    let projects: Vec<Value> = stream::iter(read)
        .buffered(PROJECTS_AT_ONCE)
        .try_collect()
        .await?;
    Ok(json!({
        "installation": installation, "diagnostics": diagnostics,
        "nodes": nodes, "projects": projects, "closedOrganisations": closed,
    }))
}

/// Nothing for what this account may not read or what is gone by now.
fn allowed<T>(answer: Result<T, Failure>) -> Result<Option<T>, Failure> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(Failure::Api(refusal)) if matches!(refusal.status, 403 | 404) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn services(api: &Api, organisation: Uuid, project: Uuid) -> Result<Value, Failure> {
    let client = api.client.with_credentials(api.session()?);
    let all = collect_pages(move |cursor| {
        client.list_services(
            organisation,
            project,
            ListOptions {
                cursor,
                limit: None,
            },
        )
    })
    .await?;
    let mut page = json!({"items": all.items});
    permanent::explain(
        api,
        &mut page,
        organisation,
        project,
        permanent::Kind::Service,
    )
    .await?;
    Ok(page["items"].take())
}

/// The columns of a list without the ones that only a next command needs.
fn columns(listing: &'static Listing) -> impl Iterator<Item = &'static render::Column> {
    let shown = |(title, _): &&render::Column| !matches!(*title, "ID" | "VERSION");
    listing.columns.iter().filter(shown)
}

pub(super) fn show(status: &Value, style: Style) -> String {
    let mut out = String::new();
    if let Some(name) = status["installation"]["name"].as_str() {
        let version = status["diagnostics"]["daemonVersion"].as_str();
        let version = version.map_or(String::new(), |version| {
            format!(", version {}", render::safe(version))
        });
        let _ = writeln!(out, "Cluster {}{version}\n", render::safe(name));
    }
    match status["nodes"].as_array() {
        Some(nodes) => {
            let mut table = Table::new(columns(&cluster::NODES).map(|(title, _)| match *title {
                "NAME" => "NODE",
                title => title,
            }));
            for node in nodes {
                table.row(columns(&cluster::NODES).map(|(_, cell)| cell(node)));
            }
            out += &table.render(style);
        }
        None => out += "Only an operator can see the nodes.\n",
    }
    out.push('\n');
    let closed = status["closedOrganisations"].as_u64().unwrap_or(0);
    out += &show_services(&status["projects"], closed, style);
    if closed > 0 {
        let _ = writeln!(
            out,
            "Organisations whose projects this account can't read: {closed}."
        );
    }
    out
}

fn show_services(projects: &Value, closed: u64, style: Style) -> String {
    let projects = projects.as_array().map_or(&[][..], Vec::as_slice);
    if projects.is_empty() && closed > 0 {
        return "No projects that you can see.\n".into();
    }
    if projects.is_empty() {
        return "No projects that you can see. Make one with: canaveral project create NAME\n"
            .into();
    }
    let titles = columns(&permanent::SERVICES).map(|(title, _)| match *title {
        "NAME" => "SERVICE",
        title => title,
    });
    let mut table = Table::new(std::iter::once("PROJECT").chain(titles));
    let (mut all, mut running, mut stopped) = (0, 0, 0);
    let mut hidden = 0;
    for project in projects {
        let Some(services) = project["services"].as_array() else {
            hidden += 1;
            continue;
        };
        let name = |what: &str| project[what].as_str().unwrap_or("-");
        for service in services {
            all += 1;
            match permanent::status(service) {
                status if status == Cell::toned("ready", Tone::Good) => running += 1,
                status if status == Cell::new("stopped") => stopped += 1,
                _ => {}
            }
            let place = Cell::new(format!("{}/{}", name("organisation"), name("project")));
            let cells = columns(&permanent::SERVICES).map(|(_, cell)| cell(service));
            table.row(std::iter::once(place).chain(cells));
        }
    }
    let mut out = match all {
        0 => "No services yet.\n".to_owned(),
        _ => table.render(style),
    };
    if all > 0 {
        let _ = write!(out, "\n{running} of {all} services ready");
        if stopped > 0 {
            let _ = write!(out, ", {stopped} stopped on request");
        }
        out += ".\n";
    }
    if hidden > 0 {
        let _ = writeln!(out, "Projects that this account can't read: {hidden}.");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    fn id(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn page(items: Value) -> FakeResponse {
        FakeResponse::new(
            200,
            json!({"items": items, "nextCursor": null, "watchCursor": null}),
        )
    }

    fn service(name: &str, copies: u64, observed: Value, conditions: Value) -> Value {
        json!({"id": id(9), "projectId": id(2), "createdAt": 1, "updatedAt": 1, "version": 1,
            "generation": 1, "state": "desired", "managedBy": {"kind": "direct"}, "drift": null,
            "observed": observed, "conditions": conditions,
            "spec": {"schemaVersion": 1, "name": name, "workload": {"kind": "service",
                "config": {"replicas": copies}}}})
    }

    fn ready(copy: u64) -> Value {
        json!({"replica": copy, "generation": 1, "permitId": 1, "sequence": 1, "state": "ready"})
    }

    #[test]
    fn status_shows_ready_copies_and_why_the_rest_waits() {
        let blocked = json!([{"type": "placement_blocked", "reason": "insufficient_budget"}]);
        let stopped = json!([{"type": "stopped", "reason": "stopped_on_request"}]);
        let mut old = service("old", 1, json!([]), stopped);
        old["spec"]["workload"]["config"]["stopped"] = json!(true);
        let status = json!({
            "installation": {"name": "home"}, "diagnostics": {"daemonVersion": "1.2.3"},
            "nodes": [{"id": id(1), "name": "node-a", "cluster": {"state": "active",
                "placement": {}, "roles": {"control": true, "host": ["container_host"]}},
                "inventory": {"logicalCpus": 8, "memoryBytes": 17179869184_u64,
                    "platform": "linux", "architecture": "x86_64"}}],
            "projects": [
                {"organisation": "Acme", "project": "Shop", "services": [
                    service("web", 2, json!([ready(0), ready(1)]), json!([])),
                    service("mail", 1, json!([]), blocked),
                    old]},
                {"organisation": "Acme", "project": "Closed", "services": null}]
        });
        let text = show(&status, Style::default());
        let lines: Vec<Vec<&str>> = text
            .lines()
            .map(|line| {
                line.split("  ")
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                    .collect()
            })
            .collect();
        assert_eq!(lines[0], ["Cluster home, version 1.2.3"]);
        assert_eq!(&lines[3][..2], ["node-a", "active"]);
        assert_eq!(lines[5], ["PROJECT", "SERVICE", "READY", "STATUS"]);
        assert_eq!(lines[6], ["Acme/Shop", "web", "2/2", "ready"]);
        let why = "waits: no node has enough of its budget free";
        assert_eq!(lines[7], ["Acme/Shop", "mail", "0/1", why]);
        assert_eq!(lines[8], ["Acme/Shop", "old", "0/0", "stopped"]);
        assert_eq!(lines[10], ["1 of 3 services ready, 1 stopped on request."]);
        assert_eq!(lines[11], ["Projects that this account can't read: 1."]);
        // The rows hold no ID: `status` is for looking around.
        assert!(!text.contains(&id(9).to_string()) && !text.contains(&id(1).to_string()));
    }

    #[tokio::test]
    async fn a_member_sees_their_services_without_the_machines() {
        let fake = FakeApi::new();
        let directory = tempfile::tempdir().unwrap();
        let mut api = super::super::fake_api(&fake, directory.path());
        api.person = true;
        for operation in ["getInstallation", "getInstallationDiagnostics", "listNodes"] {
            fake.reply(operation, FakeResponse::problem(403, "forbidden"));
        }
        fake.reply(
            "listOrganisations",
            page(json!([{"id": id(1), "name": "Acme"}])),
        );
        fake.reply("listProjects", page(json!([{"id": id(2), "name": "Shop"}])));
        let settled = service("web", 1, json!([ready(0)]), json!([]));
        fake.reply("listServices", page(json!([settled])));
        let text = show(&read(&api).await.unwrap(), Style::default());
        assert!(
            text.starts_with("Only an operator can see the nodes.\n"),
            "{text}"
        );
        assert!(text.contains("1 of 1 services ready."), "{text}");
        assert!(!text.contains("can't read"), "{text}");

        // An operator who is no member there hears that something is missing,
        // beside the services of another organisation and also without any.
        let operator = |organisations: Value| {
            fake.reply("getInstallation", FakeResponse::new(200, json!({})));
            fake.reply(
                "getInstallationDiagnostics",
                FakeResponse::new(200, json!({})),
            );
            fake.reply("listNodes", page(json!([])));
            fake.reply("listOrganisations", page(organisations));
        };
        let missing = "Organisations whose projects this account can't read: 1.";
        operator(json!([{"id": id(1), "name": "Acme"}, {"id": id(3), "name": "Closed"}]));
        fake.reply("listProjects", page(json!([{"id": id(2), "name": "Shop"}])));
        fake.reply("listProjects", FakeResponse::problem(403, "forbidden"));
        let settled = service("web", 1, json!([ready(0)]), json!([]));
        fake.reply("listServices", page(json!([settled])));
        let text = show(&read(&api).await.unwrap(), Style::default());
        assert!(text.contains("1 of 1 services ready."), "{text}");
        assert!(text.contains(missing), "{text}");
        operator(json!([{"id": id(3), "name": "Closed"}]));
        fake.reply("listProjects", FakeResponse::problem(403, "forbidden"));
        let text = show(&read(&api).await.unwrap(), Style::default());
        assert!(text.contains(missing), "{text}");
        assert!(!text.contains("project create"), "{text}");

        // An answer that says nothing about access is still an error.
        fake.reply("getInstallation", FakeResponse::problem(500, "internal"));
        for operation in ["getInstallationDiagnostics", "listNodes"] {
            fake.reply(operation, FakeResponse::problem(403, "forbidden"));
        }
        fake.reply("listOrganisations", page(json!([])));
        assert!(read(&api).await.is_err());
    }
}
