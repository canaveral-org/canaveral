//! The CLI and its MCP server replay the first-release exchange corpus that
//! the daemon's HTTP tests record. The SDK test proves that the SDK sends
//! exactly the recorded requests; here every command must send exactly those
//! requests too, so the CLI adds nothing to the wire beyond the SDK (D72).

#[path = "../../../sdk/rust/tests/support/replay.rs"]
mod replay;

use canaveral_sdk::{ApiOrigin, CredentialKind, Uuid, generate_credential, stored::SessionStore};
use replay::{Replay, exchange};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const CLI: &str = env!("CARGO_BIN_EXE_canaveral");

/// The IDs in the recorded path of `name`, in order.
fn ids(name: &str) -> Vec<String> {
    exchange(name)["request"]["path"]
        .as_str()
        .unwrap()
        .split('/')
        .filter(|segment| segment.parse::<Uuid>().is_ok())
        .map(str::to_owned)
        .collect()
}

fn operation(name: &str) -> String {
    exchange(name)["request"]["headers"]["operation-id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn body(name: &str) -> &'static Value {
    &exchange(name)["response"]["body"]
}

/// The body as the CLI prints it: the CLI adds the ETag's version to an
/// object that has none.
fn shown(name: &str) -> Value {
    let mut shown = body(name).clone();
    let etag = exchange(name)["response"]["headers"]["etag"].as_str();
    if let (Some(etag), Some(object)) = (etag, shown.as_object_mut()) {
        let version: u64 = etag.trim_matches('"').parse().unwrap();
        object.entry("version").or_insert(json!(version));
    }
    shown
}

struct Session {
    _dir: tempfile::TempDir,
    file: PathBuf,
    origin: String,
}

impl Session {
    fn new(api: &Replay) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.json");
        let origin = ApiOrigin::new(api.origin.parse().unwrap()).unwrap();
        let token = generate_credential(CredentialKind::Session).unwrap();
        SessionStore::new(file.clone())
            .save(&origin, token.expose())
            .unwrap();
        Self {
            _dir: dir,
            file,
            origin: api.origin.clone(),
        }
    }

    async fn run(&self, args: &[&str]) -> Output {
        self.run_with_output("json", args).await
    }

    async fn run_with_output(&self, output: &str, args: &[&str]) -> Output {
        let mut command = Command::new(CLI);
        command
            .args(["--output", output, "--api", &self.origin, "--session-file"])
            .arg(&self.file)
            .args(args)
            .stdin(Stdio::null());
        tokio::task::spawn_blocking(move || command.output().unwrap())
            .await
            .unwrap()
    }

    async fn ok(&self, args: &[&str]) -> Value {
        let output = self.run(args).await;
        assert!(
            output.status.success(),
            "canaveral {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

/// The requests of the named exchanges, as recorded.
fn recorded(names: &[&str]) -> Vec<Value> {
    names
        .iter()
        .map(|name| exchange(name)["request"].clone())
        .collect()
}

fn spec_file(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.json"));
    let spec = &exchange(name)["request"]["body"]["spec"];
    std::fs::write(&path, serde_json::to_vec(spec).unwrap()).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cli_replays_the_first_release_corpus() {
    let api = Replay::start().await;
    let session = Session::new(&api);

    let status = session.ok(&["status"]).await;
    assert_eq!(
        api.requests(),
        recorded(&["getInstallation", "listNodes", "getInstallationDiagnostics"])
    );
    assert_eq!(status["installation"], shown("getInstallation"));
    assert_eq!(status["nodes"], body("listNodes")["items"]);
    assert_eq!(status["diagnostics"], shown("getInstallationDiagnostics"));

    // An organisation, and the same command again with its Operation-Id.
    let [organisation] = ids("createOrganisation").try_into().unwrap();
    let create = exchange("createOrganisation")["request"]["body"].clone();
    let id = operation("createOrganisation");
    let args = [
        "--operation-id",
        &id,
        "org",
        "create",
        create["name"].as_str().unwrap(),
        "--id",
        &organisation,
        "--first-owner",
        create["firstOwnerId"].as_str().unwrap(),
        "--self-owner",
    ];
    for name in ["createOrganisation", "createOrganisationRetry"] {
        let created = session.ok(&args).await;
        assert_eq!(api.requests(), recorded(&[name]), "{name}");
        assert_eq!(created["organisation"], shown(name));
    }
    let listed = session.ok(&["org", "list"]).await;
    assert_eq!(api.requests(), recorded(&["listOrganisations"]));
    assert_eq!(listed, shown("listOrganisations"));

    let [_, project] = ids("createProject").try_into().unwrap();
    let create = exchange("createProject")["request"]["body"].clone();
    let id = operation("createProject");
    let created = session
        .ok(&[
            "--operation-id",
            &id,
            "project",
            "--organisation",
            &organisation,
            "create",
            create["name"].as_str().unwrap(),
            "--id",
            &project,
            "--first-admin",
            create["firstOwnerId"].as_str().unwrap(),
        ])
        .await;
    assert_eq!(api.requests(), recorded(&["createProject"]));
    assert_eq!(created, shown("createProject"));

    // A versioned patch, then one against the superseded version.
    let [_, _, service] = ids("editService").try_into().unwrap();
    let specs = tempfile::tempdir().unwrap();
    for name in ["editService", "editServiceStale"] {
        let spec = spec_file(specs.path(), name);
        let id = operation(name);
        let output = session
            .run(&[
                "--operation-id",
                &id,
                "permanent",
                "--organisation",
                &organisation,
                "--project",
                &project,
                "service",
                "edit",
                &service,
                "--version",
                "1",
                "--spec",
                spec.to_str().unwrap(),
            ])
            .await;
        assert_eq!(api.requests(), recorded(&[name]), "{name}");
        if exchange(name)["response"]["status"] == 200 {
            assert!(output.status.success(), "{name}");
            let edited: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(edited, shown(name));
        } else {
            assert!(!output.status.success(), "{name}");
            let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(problem["code"], body(name)["code"], "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn project_admin_and_member_commands_send_public_wire_roles() {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        routing::any,
    };

    let [organisation, project, member] = ids("createProjectMember").try_into().unwrap();
    let path = format!("/organisations/{organisation}/projects/{project}/members/{member}");
    let problem = json!({
        "type": "urn:canaveral:problem:last_admin",
        "title": "At least one project admin is required",
        "status": 409,
        "code": "last_admin",
    });
    let api = Replay::start_with(|state| {
        let problem = problem.clone();
        let handler = move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
            state.take(&method, &uri, &headers, &bytes);
            let version = headers
                .get("if-match")
                .and_then(|value| value.to_str().ok());
            let response = if matches!(version, Some("\"3\"" | "\"4\"")) {
                let mut problem = problem.clone();
                if version == Some("\"4\"") {
                    problem["code"] = json!("last_owner");
                }
                json!({
                    "status": 409,
                    "headers": {"content-type": "application/problem+json"},
                    "body": problem,
                })
            } else if version == Some("\"5\"") {
                json!({
                    "status": 400,
                    "headers": {"content-type": "application/problem+json"},
                    "body": {"code": "invalid_request", "status": 400, "title": "Request is invalid"},
                })
            } else {
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                let mut answer = body("createProjectMember").clone();
                answer["role"] = request["role"].clone();
                json!({
                    "status": if method == Method::PUT { 201 } else { 200 },
                    "headers": {"content-type": "application/json"},
                    "body": answer,
                })
            };
            async move { replay::respond(&json!({"response": response})) }
        };
        Router::new().route(&format!("/api/v1{path}"), any(handler))
    })
    .await;
    let session = Session::new(&api);
    let scope = [
        "member",
        "--organisation",
        &organisation,
        "--project",
        &project,
    ];
    let organisation_member = body("createProjectMember")["organisationMemberId"]
        .as_str()
        .unwrap();
    for (role, wire) in [("admin", "admin"), ("member", "member"), ("owner", "admin")] {
        let mut grant = scope.to_vec();
        grant.extend([
            "create",
            "--id",
            &member,
            "--organisation-member",
            organisation_member,
            role,
        ]);
        let created = session.ok(&grant).await;
        let [request] = api.requests().try_into().unwrap();
        assert_eq!(request["method"], "PUT");
        assert_eq!(request["path"], path);
        assert_eq!(
            request["body"],
            json!({"organisationMemberId": organisation_member, "role": wire})
        );
        assert_eq!(created["role"], wire);

        let mut edit = scope.to_vec();
        edit.extend(["update", &member, "--version", "1", role]);
        let updated = session.ok(&edit).await;
        let [request] = api.requests().try_into().unwrap();
        assert_eq!(request["method"], "PATCH");
        assert_eq!(request["path"], path);
        assert_eq!(request["headers"]["if-match"], "\"1\"");
        assert_eq!(request["body"], json!({"role": wire}));
        assert_eq!(updated["role"], wire);
    }

    // Text output also says what the person can do from now on. It goes to
    // stderr, and JSON output has nothing besides the member.
    for (role, expected) in [
        (
            "admin",
            "is now an admin of this project. They can build in it",
        ),
        (
            "member",
            "is now a member of this project. They can use its apps",
        ),
        (
            "member",
            "Project keys keep working until someone deletes them.",
        ),
    ] {
        let mut edit = scope.to_vec();
        edit.extend(["update", &member, "--version", "1", role]);
        let told = session.run_with_output("text", &edit).await;
        assert!(told.status.success());
        let note = String::from_utf8_lossy(&told.stderr);
        assert!(note.contains(expected), "{note}");
        let shown: Value = serde_json::from_slice(&told.stdout).unwrap();
        assert_eq!(shown["role"], role);
        let quiet = session.run(&edit).await;
        assert!(quiet.status.success());
        assert!(quiet.stderr.is_empty());
    }
    assert_eq!(api.requests().len(), 6);

    let mut demote = scope.to_vec();
    demote.extend(["update", &member, "--version", "3", "member"]);
    let refused = session.run(&demote).await;
    assert_eq!(refused.status.code(), Some(5));
    assert_eq!(
        serde_json::from_slice::<Value>(&refused.stderr).unwrap(),
        problem
    );
    let refused = session.run_with_output("text", &demote).await;
    assert_eq!(refused.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Make someone else an admin first."));
    let mut legacy = scope.to_vec();
    legacy.extend(["delete", &member, "--version", "4"]);
    let refused = session.run_with_output("text", &legacy).await;
    assert_eq!(refused.status.code(), Some(5));
    let problem_text = String::from_utf8_lossy(&refused.stderr);
    assert!(problem_text.contains("last_owner"));
    assert!(problem_text.contains("Make someone else an admin first."));
    assert_eq!(api.requests().len(), 3);

    // A daemon from before the upgrade does not know the admin role.
    let mut early = scope.to_vec();
    early.extend(["update", &member, "--version", "5", "admin"]);
    let refused = session.run_with_output("text", &early).await;
    assert_eq!(refused.status.code(), Some(2));
    let text = String::from_utf8_lossy(&refused.stderr);
    assert!(text.contains("with the CLI of its own release"), "{text}");
    *early.last_mut().unwrap() = "member";
    let refused = session.run_with_output("text", &early).await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&refused.stderr).contains("CLI of its own release"));
    assert_eq!(api.requests().len(), 2);

    let mut viewer = scope.to_vec();
    viewer.extend(["update", &member, "--version", "1", "viewer"]);
    let refused = session.run(&viewer).await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("The viewer role no longer exists. Use member")
    );

    let refused = session
        .run(&["member", "--organisation", &organisation, "create", "admin"])
        .await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("admin requires --project"));
    assert!(api.requests().is_empty());
}

/// The MCP server reads an ephemeral request through the same SDK call.
#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_server_replays_the_first_release_corpus() {
    let api = Replay::start().await;
    let [organisation, project, request] = ids("getMissingEphemeral").try_into().unwrap();
    let key = generate_credential(CredentialKind::ProjectKey).unwrap();
    let mut server = Command::new(CLI)
        .args(["--api", &api.origin, "mcp", "--organisation", &organisation])
        .args(["--project", &project])
        .env("CANAVERAL_MCP_PROJECT_KEY", key.expose())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap());
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "replay", "version": "1"},
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "environment_status", "arguments": {"requestId": request},
        }}),
    ];
    let replies = tokio::task::spawn_blocking(move || {
        let mut replies = Vec::new();
        for message in messages {
            writeln!(input, "{message}").unwrap();
            input.flush().unwrap();
            if message.get("id").is_some() {
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                replies.push(serde_json::from_str::<Value>(&line).unwrap());
            }
        }
        drop(input);
        replies
    })
    .await
    .unwrap();
    assert_eq!(replies[0]["id"], 1);
    assert_eq!(api.requests(), recorded(&["getMissingEphemeral"]));
    let result = &replies[1]["result"];
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"]["code"],
        body("getMissingEphemeral")["code"],
        "{result}"
    );
    let status = tokio::task::spawn_blocking(move || server.wait().unwrap())
        .await
        .unwrap();
    assert!(status.success());
}

fn preview_contract(roles: &[&str]) -> Value {
    json!({"components":{"schemas":{"ProjectRole":{"enum":roles}}}})
}

fn preview_page(items: Vec<Value>, cursor: Option<&str>) -> Value {
    json!({"items":items,"nextCursor":cursor,"watchCursor":null})
}

async fn read_server(
    answer: impl Fn(&str, Option<&str>) -> (u16, Value) + Clone + Send + Sync + 'static,
) -> Replay {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        routing::any,
    };
    Replay::start_with(|state| {
        let handler = move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
            assert_eq!(method, Method::GET);
            assert!(headers.contains_key("authorization"));
            state.take(&method, &uri, &headers, &bytes);
            let (status, body) = answer(uri.path().strip_prefix("/api/v1").unwrap(), uri.query());
            let content_type = if status == 200 {
                "application/json"
            } else {
                "application/problem+json"
            };
            async move {
                let mut headers = json!({"content-type": content_type});
                if status == 503 {
                    headers["retry-after"] = json!("60");
                }
                replay::respond(
                    &json!({"response":{"status":status,"body":body,"headers":headers}}),
                )
            }
        };
        Router::new().route("/api/v1/{*path}", any(handler))
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preview_pages_and_names_projects_the_caller_cannot_check() {
    let [org, project, member_id] = ids("createProjectMember").try_into().unwrap();
    let other_project = "00000000-0000-0000-0000-000000000022";
    let orgs = format!("/organisations/{org}/projects");
    let grants = format!("{orgs}/{project}/members");
    let publisher_id = "00000000-0000-0000-0000-000000000033";
    let no_permission = format!("{grants}/{member_id}/ingress-permission");
    let permission = format!("{grants}/{publisher_id}/ingress-permission");
    let removed_id = "00000000-0000-0000-0000-000000000036";
    let removed = format!("{grants}/{removed_id}/ingress-permission");
    let denied = format!("{orgs}/{other_project}/members");
    let api = read_server(move |path, query| {
        let mut organisation = body("listOrganisations")["items"][0].clone();
        let other_org = body("listOrganisations")["items"][1].clone();
        let mut membership = body("createOrganisationMember").clone();
        membership["organisationId"] = organisation["id"].clone();
        let project = body("createProject").clone();
        let mut other = project.clone();
        other["name"] = json!("Second project");
        other["id"] = json!(other_project);
        other["project"]["projectId"] = json!(other_project);
        let mut member = body("createProjectMember").clone();
        let mut owner = member.clone();
        owner["role"] = json!("owner");
        owner["displayName"] = json!("Admin Example");
        let mut viewer = member.clone();
        viewer["role"] = json!("viewer");
        viewer["displayName"] = json!("Viewer Example");
        member["role"] = json!("member");
        let mut publisher = member.clone();
        publisher["id"] = json!(publisher_id);
        let mut leaver = member.clone();
        leaver["id"] = json!(removed_id);
        owner["id"] = json!("00000000-0000-0000-0000-000000000034");
        viewer["id"] = json!("00000000-0000-0000-0000-000000000035");
        match (path, query) {
            ("/openapi.json", _) => (200, preview_contract(&["owner", "member", "viewer"])),
            ("/me", _) => {
                let mut me = body("getMe").clone();
                me["memberships"] = json!([membership]);
                (200, me)
            }
            ("/organisations", None) => (200, preview_page(vec![other_org], Some("more-orgs"))),
            ("/organisations", Some("cursor=more-orgs")) => {
                organisation["projectCount"] = json!(2);
                (200, preview_page(vec![organisation], None))
            }
            (path, None) if orgs.strip_suffix("/projects") == Some(path) => {
                let mut organisation = body("createOrganisation").clone();
                organisation["projectCount"] = json!(2);
                (200, organisation)
            }
            (path, None) if path == orgs => {
                (200, preview_page(vec![project], Some("more-projects")))
            }
            (path, Some("cursor=more-projects")) if path == orgs => {
                (200, preview_page(vec![other], None))
            }
            (path, None) if path == grants => {
                (200, preview_page(vec![owner, member], Some("more-members")))
            }
            (path, Some("cursor=more-members")) if path == grants => {
                (200, preview_page(vec![publisher, leaver, viewer], None))
            }
            (path, None) if path == no_permission => (200, json!({"allowed":false})),
            (path, None) if path == permission => (200, json!({"allowed":true})),
            (path, None) if path == removed => (
                404,
                json!({"code":"not_found","status":404,"title":"Not found"}),
            ),
            (path, _) if path == denied => (
                403,
                json!({"code":"forbidden","status":403,"title":"Forbidden"}),
            ),
            _ => panic!("unexpected {path} {query:?}"),
        }
    })
    .await;
    let session = Session::new(&api);
    let output = session.run(&["upgrade-preview"]).await;
    assert_eq!(
        output.status.code(),
        Some(9),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(report["outcome"], "upgrade_preview_incomplete");
    assert_eq!(report["baseline"], "v0.10.0-rc.1");
    assert!(report["note"].as_str().unwrap().contains("v0.10.0-rc.1"));
    // The operator is not a member of the first organisation.
    let not_checked = report["notChecked"].as_array().unwrap();
    assert_eq!(not_checked.len(), 2);
    assert_eq!(
        not_checked[0]["name"],
        body("listOrganisations")["items"][1]["name"]
    );
    assert_eq!(not_checked[1]["name"], "Second project");
    let rows = report["projects"][0]["members"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["before"], "owner");
    assert_eq!(rows[0]["after"], "admin");
    assert_eq!(rows[0]["loses"], json!([]));
    assert_eq!(rows[0]["gains"], json!([]));
    assert_eq!(
        rows[1]["loses"],
        json!([
            "Change services, volumes, VMs and routes",
            "Read container output"
        ])
    );
    assert_eq!(
        rows[2]["loses"],
        json!([
            "Change services, volumes, VMs and routes",
            "Publish addresses",
            "Read container output"
        ])
    );
    assert_eq!(rows[3]["loses"], json!(["Read container output"]));
    assert_eq!(rows[3]["gains"], json!(["Borrow environments"]));
    assert_eq!(api.requests().len(), 12);
    let text = session
        .run_with_output("text", &["upgrade-preview", "--organisation", &org])
        .await;
    assert_eq!(text.status.code(), Some(9));
    let text = String::from_utf8(text.stderr).unwrap();
    assert!(text.contains("Second project"));
    assert!(text.contains("not checked: ask an admin of the project to run this"));
    assert_eq!(api.requests().len(), 10);
}

/// Neither an operator without a membership nor a member who sees only part
/// of an organisation may be told that the preview is complete.
#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preview_reports_organisations_and_projects_it_cannot_see() {
    for member in [false, true] {
        let mut organisation = body("createOrganisation").clone();
        organisation["name"] = json!("Example organisation");
        organisation["projectCount"] = json!(3);
        let mut listed = organisation.clone();
        listed["version"] = json!(1);
        let org = organisation["id"].as_str().unwrap().to_owned();
        let org_path = format!("/organisations/{org}");
        let projects = format!("{org_path}/projects");
        let api = read_server(move |path, _| match path {
            "/openapi.json" => (200, preview_contract(&["owner", "member", "viewer"])),
            "/me" => {
                let mut me = body("getMe").clone();
                let mut membership = body("createOrganisationMember").clone();
                membership["organisationId"] = organisation["id"].clone();
                me["memberships"] = if member {
                    json!([membership])
                } else {
                    json!([])
                };
                (200, me)
            }
            "/organisations" => (200, preview_page(vec![listed.clone()], None)),
            path if path == org_path => (200, organisation.clone()),
            path if path == projects && member => {
                (200, preview_page(vec![body("createProject").clone()], None))
            }
            path if path == projects => (
                404,
                json!({"code":"not_found","status":404,"title":"Not found"}),
            ),
            path if path.ends_with("/members") => (200, preview_page(vec![], None)),
            _ => panic!("unexpected {path}"),
        })
        .await;
        let mut expected = json!({"organisationId": org, "name": "Example organisation"});
        if member {
            expected["hiddenProjects"] = json!(2);
        }
        let session = Session::new(&api);
        for args in [
            vec!["upgrade-preview"],
            vec!["upgrade-preview", "--organisation", &org],
        ] {
            let output = session.run(&args).await;
            assert_eq!(output.status.code(), Some(9), "{args:?}");
            let report: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(report["outcome"], "upgrade_preview_incomplete");
            assert_eq!(report["notChecked"], json!([expected]), "{args:?}");
            assert_eq!(
                report["projects"].as_array().unwrap().len(),
                usize::from(member)
            );
            assert_eq!(report["messages"].as_array().unwrap().len(), 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preview_names_organisations_whose_projects_cannot_be_listed() {
    for (status, code) in [(403, "forbidden"), (404, "not_found")] {
        let mut organisations = body("listOrganisations")["items"]
            .as_array()
            .unwrap()
            .clone();
        organisations[0]["name"] = json!("Suspended organisation");
        for organisation in &mut organisations[1..] {
            organisation["projectCount"] = json!(1);
        }
        let blocked = organisations[0]["id"].as_str().unwrap().to_owned();
        let blocked_path = format!("/organisations/{blocked}");
        let blocked_projects = format!("{blocked_path}/projects");
        let api = read_server(move |path, _| match path {
            "/openapi.json" => (200, preview_contract(&["owner", "member", "viewer"])),
            "/me" => {
                let mut me = body("getMe").clone();
                me["memberships"] = json!(
                    organisations
                        .iter()
                        .map(|org| {
                            let mut member = body("createOrganisationMember").clone();
                            member["organisationId"] = org["id"].clone();
                            member
                        })
                        .collect::<Vec<_>>()
                );
                (200, me)
            }
            "/organisations" => (200, preview_page(organisations.clone(), None)),
            path if path == blocked_path && status == 403 => {
                let mut organisation = organisations[0].clone();
                organisation.as_object_mut().unwrap().remove("version");
                (200, organisation)
            }
            path if path == blocked_path => (
                503,
                json!({"code":"unavailable","status":503,"title":"Organisation name unavailable"}),
            ),
            path if path == blocked_projects => (
                status,
                json!({"code":code,"status":status,"title":"Project list refused"}),
            ),
            path if path.ends_with("/projects") => {
                (200, preview_page(vec![body("createProject").clone()], None))
            }
            path if path.ends_with("/members") => (200, preview_page(vec![], None)),
            _ => panic!("unexpected {path}"),
        })
        .await;
        let session = Session::new(&api);
        for (args, scoped) in [
            (vec!["upgrade-preview"], false),
            (vec!["upgrade-preview", "--organisation", &blocked], true),
        ] {
            let output = session.run(&args).await;
            assert_eq!(output.status.code(), Some(9));
            let report: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(
                report["notChecked"],
                json!([{
                    "organisationId": blocked, "name": if scoped && status == 404 { &blocked } else { "Suspended organisation" }
                }])
            );
            assert_eq!(
                report["projects"].as_array().unwrap().len(),
                usize::from(!scoped)
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preview_recognises_an_upgraded_daemon_without_any_grants() {
    let api = read_server(|path, _| {
        assert_eq!(path, "/openapi.json");
        (200, preview_contract(&["admin", "member"]))
    })
    .await;
    let report = Session::new(&api).ok(&["upgrade-preview"]).await;
    assert_eq!(report["outcome"], "already_upgraded");
    assert!(
        report["message"]
            .as_str()
            .unwrap()
            .contains("nothing to do")
    );
    assert_eq!(api.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_preview_reports_unknown_roles_and_propagates_other_errors() {
    for refusal in [false, true] {
        let api = read_server(move |path, _| {
            if path == "/openapi.json" {
                (200, preview_contract(&["owner", "member", "viewer"]))
            } else if path.ends_with("/projects") {
                (200, preview_page(vec![body("createProject").clone()], None))
            } else if !path.ends_with("/members") {
                let mut organisation = body("createOrganisation").clone();
                organisation["projectCount"] = json!(1);
                (200, organisation)
            } else if refusal {
                (
                    410,
                    json!({"code":"cursor_expired","status":410,"title":"Cursor expired"}),
                )
            } else {
                let mut member = body("createProjectMember").clone();
                member["role"] = json!("auditor");
                (200, preview_page(vec![member], None))
            }
        })
        .await;
        let [org] = ids("createOrganisation").try_into().unwrap();
        let output = Session::new(&api)
            .run(&["upgrade-preview", "--organisation", &org])
            .await;
        let report: Value = serde_json::from_slice(&output.stderr).unwrap();
        if refusal {
            assert_eq!(output.status.code(), Some(4));
            assert_eq!(report["code"], "cursor_expired");
        } else {
            assert_eq!(output.status.code(), Some(9));
            let grant = &report["projects"][0]["members"][0];
            assert_eq!(grant["before"], "auditor");
            assert!(grant["after"].is_null());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn member_history_reads_role_changes_and_passes_paging_options() {
    let [organisation, project, member] = ids("createProjectMember").try_into().unwrap();
    let scope = json!({"organisationId": organisation,"projectId": project});
    let row = json!({
        "id": member, "project": scope,
        "organisationMemberId": member, "displayName": "Grace",
        "changedBy": {"organisationMemberId": member, "displayName": "Ada"},
        "from": "admin", "to": "member", "changedAt": 1_000_000_000,
    });
    let server_row = row.clone();
    let expected_path = format!("/organisations/{organisation}/projects/{project}/role-changes");
    let api = read_server(move |path, query| {
        assert_eq!(path, expected_path);
        if query.is_some_and(|query| query.contains("cursor=older")) {
            (200, preview_page(vec![], None))
        } else {
            assert_eq!(query, Some("limit=1"));
            (200, preview_page(vec![server_row.clone()], Some("older")))
        }
    })
    .await;
    let session = Session::new(&api);
    let args = [
        "member",
        "--organisation",
        &organisation,
        "history",
        "--project",
        &project,
        "--limit",
        "1",
    ];
    let result = session.ok(&args).await;
    assert_eq!(result["items"], json!([row]));
    assert_eq!(result["nextCursor"], "older");
    let mut next = args.to_vec();
    next.extend(["--cursor", "older"]);
    assert_eq!(session.ok(&next).await["items"], json!([]));
    let refused = session.run(&args[..4]).await;
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("history requires --project"));
    assert_eq!(api.requests().len(), 2);
}

/// Every settings command reads the list first: it knows the type, the
/// version to change and what a refusal should say is allowed.
#[tokio::test(flavor = "multi_thread")]
async fn settings_commands_use_the_list_and_explain_refusals() {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        routing::any,
    };

    const KEY: &str = "paused_microvm.retention";
    let [organisation, project] = [Uuid::from_u128(1), Uuid::from_u128(2)].map(|id| id.to_string());
    let list = json!({
        "version": 4,
        "items": [{"key": KEY, "type": "integer", "value": 14, "source": "default",
            "minimum": 1, "maximum": 365, "limits": {"minimum": null, "maximum": 7},
            "allowed": "1 to 365 days"}],
    });
    let api = Replay::start_with(|state| {
        let list = list.clone();
        let handler = move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
            state.take(&method, &uri, &headers, &bytes);
            let response = if method == Method::GET {
                json!({
                    "status": 200,
                    "headers": {"content-type": "application/json", "etag": "\"4\""},
                    "body": list,
                })
            } else if let Some(code) =
                match &serde_json::from_slice::<Value>(&bytes).unwrap()["value"] {
                    value if *value == 900 => Some("setting_out_of_range"),
                    value if *value == 50 => Some("setting_outside_limits"),
                    _ => None,
                }
            {
                json!({
                    "status": 422,
                    "headers": {"content-type": "application/problem+json"},
                    "body": {
                        "type": format!("urn:canaveral:problem:{code}"),
                        "title": "The value was refused",
                        "status": 422,
                        "code": code,
                    },
                })
            } else {
                json!({"status": 204, "headers": {}, "body": null})
            };
            async move { replay::respond(&json!({"response": response})) }
        };
        Router::new().route("/api/v1/{*path}", any(handler))
    })
    .await;
    let session = Session::new(&api);
    let scope = format!("/organisations/{organisation}/projects/{project}/settings");
    let in_project = ["--organisation", &organisation, "--project", &project];

    let shown = session.ok(&["settings", "show", KEY]).await;
    assert_eq!(
        (&shown["source"], &shown["version"]),
        (&json!("default"), &json!(4))
    );
    assert_eq!(api.requests()[0]["path"], "/installation/settings");

    for (args, body) in [
        (
            vec!["settings", "set", KEY, "30"],
            json!({"key": KEY, "value": 30}),
        ),
        (
            vec!["settings", "reset", KEY],
            json!({"key": KEY, "reset": true}),
        ),
    ] {
        let mut args = args;
        args.extend(in_project);
        session.ok(&args).await;
        let [read, change] = api.requests().try_into().unwrap();
        assert_eq!(
            (&read["method"], &read["path"]),
            (&json!("GET"), &json!(scope))
        );
        assert_eq!(
            (&change["method"], &change["path"]),
            (&json!("PATCH"), &json!(scope))
        );
        assert_eq!(change["headers"]["if-match"], "\"4\"");
        assert_eq!(change["body"], body);
    }

    let refused = session
        .run_with_output("text", &["settings", "set", KEY, "900"])
        .await;
    assert!(!refused.status.success());
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("Allowed: 1 to 365 days"), "{message}");
    assert_eq!(api.requests().len(), 2);

    // Within the range, but outside the limits that the cluster has.
    let refused = session
        .run_with_output("text", &["settings", "set", KEY, "50"])
        .await;
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("Allowed: 1 to 7, the limits"), "{message}");
    assert!(!message.contains("365"), "{message}");
    api.requests();

    // One end alone keeps the other.
    session
        .ok(&["settings", "set", KEY, "--minimum", "2"])
        .await;
    assert_eq!(
        api.requests()[1]["body"],
        json!({"key": KEY, "limits": {"minimum": 2, "maximum": 7}})
    );

    // Neither reaches the API with a change.
    let id = Uuid::from_u128(9).to_string();
    for args in [
        vec!["settings", "set", KEY, "30 days"],
        vec!["--operation-id", &id, "settings", "set", KEY, "30"],
    ] {
        assert_eq!(session.run(&args).await.status.code(), Some(2));
        assert!(
            api.requests()
                .iter()
                .all(|request| request["method"] == "GET")
        );
    }
}
