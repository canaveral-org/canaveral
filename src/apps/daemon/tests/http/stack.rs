use super::*;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The CLI of somebody who may change the project, with a stack file.
struct Stack<'a> {
    fixture: &'a Fixture,
    server: &'a Server,
    directory: tempfile::TempDir,
}

impl<'a> Stack<'a> {
    fn new(fixture: &'a Fixture, server: &'a Server) -> Self {
        Self::of(fixture, server, "project_admin")
    }

    fn of(fixture: &'a Fixture, server: &'a Server, actor: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let token = fixture.auth(actor).0.as_deref().unwrap();
        let token = token.strip_prefix("Bearer ").unwrap();
        private_test_file(
            &directory.path().join("session"),
            &json!({"token": token, "origin": server.base}).to_string(),
        );
        Self {
            fixture,
            server,
            directory,
        }
    }

    /// The exit code and what was printed: the plan or the report of a run.
    async fn run(&self, command: &str, file: &str, choices: &[&str]) -> (i32, Value) {
        let path = self.directory.path().join("app.yaml");
        std::fs::write(&path, file).unwrap();
        let mut words = vec![command, path.to_str().unwrap()];
        words.extend(choices);
        self.call(&words).await
    }

    async fn call(&self, words: &[&str]) -> (i32, Value) {
        let mut call = std::process::Command::new(common::client_binary());
        call.args(["--output", "json", "--api", &self.server.base])
            .arg("--session-file")
            .arg(self.directory.path().join("session"))
            .args(["stack", "--organisation", &self.fixture.org.to_string()])
            .args(["--project", &self.fixture.project.project_id.to_string()])
            .args(words);
        tokio::task::spawn_blocking(move || {
            let output = call.output().unwrap();
            let printed = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
                panic!("{}", String::from_utf8_lossy(&output.stderr));
            });
            (output.status.code().unwrap(), printed)
        })
        .await
        .unwrap()
    }

    async fn list(&self, kind: &str) -> Vec<Value> {
        let path = format!("{}/{kind}", self.fixture.project_path());
        let owner = self.fixture.auth("project_admin");
        let page = self.server.send(Method::GET, &path, owner, None, None);
        let page = page.await;
        page.assert_status(200);
        page.json()["items"].as_array().unwrap().clone()
    }
}

/// What runs in the project is read from a real API, and a plan that needs
/// consent changes none of it.
#[tokio::test]
async fn a_stack_does_not_touch_what_it_does_not_manage() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let owner = f.auth("project_admin");
    for (kind, noun, object) in [
        (PermanentKind::Service, "services", id(991)),
        (PermanentKind::Route, "routes", id(992)),
    ] {
        let path = format!("{}/{noun}/{object}", f.project_path());
        let spec = json!({"spec": permanent_spec(kind)});
        server
            .send(Method::PUT, &path, owner, Some(spec), None)
            .await
            .assert_status(201);
    }
    let volume = format!("{}/volumes/{}", f.project_path(), id(993));
    let spec = json!({"sizeBytes": 4096, "placement": {"kind": "scheduled"}});
    server
        .send(Method::PUT, &volume, owner, Some(spec), None)
        .await
        .assert_status(201);
    let before = [stack.list("services").await, stack.list("routes").await];

    let file = format!(
        "stack: shop\nservices:\n  fixture:\n    architecture: aarch64\n    containers:\n      \
         web: {{ image: \"ghcr.io/example/web@{DIGEST}\", memory: 64MiB, ports: {{ http: 8080 }} }}\n\
         routes:\n  fixture: {{ https: app.example.com, to: fixture/http, audience: public }}\n"
    );
    for command in ["plan", "apply"] {
        let (code, plan) = stack.run(command, &file, &[]).await;
        assert_eq!((code, &plan["state"]), (5, &json!("blocked")));
        let taken: Vec<_> = plan["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|blocker| blocker["reason"] == "not_managed")
            .map(|blocker| (blocker["kind"].as_str().unwrap(), &blocker["consent"]))
            .collect();
        let adopt = json!("take_over");
        assert_eq!(taken, [("service", &adopt), ("route", &adopt)]);
    }

    // With consent for the route only its audience is different.
    let (_, plan) = stack
        .run("plan", &file, &["--adopt", "route/fixture"])
        .await;
    let steps = plan["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["takeOver"], true);
    let changes = steps[0]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["from"], "project-members");
    assert_eq!(
        before,
        [stack.list("services").await, stack.list("routes").await]
    );
}

/// The lists of the API do not say that a route is published. Without that,
/// the service would lose the port before the route is refused.
#[tokio::test]
async fn a_change_behind_a_published_route_is_refused_before_anything_changes() {
    let f = Fixture::build_with_ingress(true).await;
    ingress_cases::seed_hostnames(&f, false).await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let owner = f.auth("project_admin");
    let file = |port: &str| {
        format!(
            "stack: shop\nservices:\n  web:\n    architecture: aarch64\n    containers:\n      \
             web: {{ image: \"ghcr.io/example/web@{DIGEST}\", memory: 64MiB, \
             ports: {{ {port}: 8080 }} }}\nroutes:\n  \
             name: {{ https: shop.example.com, to: web/{port}, audience: public }}\n  \
             port: {{ tcp: 9050, to: web/{port}, audience: public }}\n"
        )
    };
    let (code, report) = stack.run("apply", &file("http"), &[]).await;
    assert_eq!(code, 0, "{report:#}");
    let (_, plan) = stack.run("plan", &file("web"), &[]).await;
    assert_eq!(plan["state"], "ready", "{plan:#}");

    let routes = stack.list("routes").await;
    let path = |name: &str, what: &str| {
        let route = routes.iter().find(|row| row["spec"]["name"] == name);
        let id = route.unwrap()["id"].as_str().unwrap();
        format!("{}/routes/{id}/{what}", f.project_path())
    };
    let claim = json!({"routeGeneration": 1, "nodes": [f.node]});
    for (path, body) in [
        (path("name", "hostname"), claim),
        (
            path("port", "publication"),
            ingress_cases::publish_body(f.node),
        ),
    ] {
        server
            .send(Method::PUT, &path, owner, Some(body), None)
            .await
            .assert_status(200);
    }
    let before = stack.list("services").await;
    let (code, plan) = stack.run("apply", &file("web"), &["--yes"]).await;
    assert_eq!(code, 5, "{plan:#}");
    let blockers = plan["blockers"].as_array().unwrap();
    let names: Vec<_> = blockers
        .iter()
        .map(|row| {
            (
                row["reason"].as_str().unwrap(),
                row["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(names, [("published", "name"), ("published", "port")]);
    assert_eq!(before, stack.list("services").await);
}

/// An app that somebody made by hand becomes a stack without any change to
/// what runs.
#[tokio::test]
async fn an_app_made_by_hand_is_exported_and_taken_over_unchanged() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let owner = f.auth("project_admin");
    let first = format!(
        "stack: first\nservices:\n  web:\n    architecture: aarch64\n    containers:\n      \
         web: {{ image: \"ghcr.io/example/web@{DIGEST}\", memory: 64MiB, ports: {{ http: 8080 }}, \
         volumes: {{ uploads: /data }}, environment: {{ GREETING: \"a: 'b' # c\" }} }}\n\
         volumes:\n  uploads: {{ size: 4KiB }}\n\
         routes:\n  site: {{ tcp: 8443, to: web/http, audience: public }}\n"
    );
    let (code, report) = stack.run("apply", &first, &[]).await;
    assert_eq!(code, 0, "{report:#}");

    // What a stack has is not offered to another one.
    let (code, other) = stack.call(&["export", "second"]).await;
    assert_eq!((code, &other["file"]), (0, &json!("stack: second\n")));
    let notes = other["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 4, "{other:#}");
    assert!(notes[3].as_str().unwrap().contains("at least one service"));

    for kind in ["volumes", "services", "routes"] {
        let row = stack.list(kind).await.remove(0);
        let path = format!(
            "{}/{kind}/{}/management",
            f.project_path(),
            row["id"].as_str().unwrap()
        );
        let body = json!({"manager": {"kind": "direct"}});
        server
            .send(
                Method::PUT,
                &path,
                owner,
                Some(body),
                row["version"].as_u64(),
            )
            .await
            .assert_status(200);
    }
    let (code, second) = stack.call(&["export", "second"]).await;
    assert_eq!((code, &second["notes"]), (0, &json!([])));
    let file = second["file"].as_str().unwrap();
    let all = || async {
        [
            stack.list("volumes").await,
            stack.list("services").await,
            stack.list("routes").await,
        ]
    };
    let before = all().await;
    let adopt = ["volume/uploads", "service/web", "route/site"].map(|item| ["--adopt", item]);
    let (code, report) = stack.run("apply", file, adopt.as_flattened()).await;
    assert_eq!((code, &report["complete"]), (0, &json!(true)), "{report:#}");
    let (code, plan) = stack.run("plan", file, &[]).await;
    assert_eq!((code, &plan["state"]), (0, &json!("matches")), "{plan:#}");
    let after = all().await;
    assert_eq!(after.iter().flatten().count(), 3);
    for (before, after) in before.iter().flatten().zip(after.iter().flatten()) {
        assert_eq!(
            (&before["id"], &before["spec"]),
            (&after["id"], &after["spec"])
        );
        assert_eq!(
            after["managedBy"],
            json!({"kind": "stack", "id": plan["stackId"]})
        );
    }
}

/// A file that no longer has a volume does not delete what somebody saved.
#[tokio::test]
async fn saved_data_grows_with_the_file_and_stays_until_it_is_named() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let web = |mount: &str| {
        format!(
            "stack: notes\nservices:\n  web:\n    architecture: aarch64\n    containers:\n      \
             web: {{ image: \"ghcr.io/example/web@{DIGEST}\", memory: 64MiB{mount} }}\n"
        )
    };
    let with = |size: &str| {
        let service = web(", volumes: { uploads: /data }");
        format!("{service}volumes:\n  uploads: {{ size: {size} }}\n")
    };
    for (size, bytes) in [("4KiB", 4096), ("8KiB", 8192)] {
        let (code, report) = stack.run("apply", &with(size), &[]).await;
        assert_eq!(code, 0, "{report:#}");
        let (code, plan) = stack.run("plan", &with(size), &[]).await;
        assert_eq!((code, &plan["state"]), (0, &json!("matches")), "{plan:#}");
        let volumes = stack.list("volumes").await;
        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0]["spec"]["sizeBytes"], bytes);
        assert_eq!(volumes[0]["drift"], Value::Null);
        assert_eq!(volumes[0]["managedBy"]["id"], plan["stackId"]);
    }
    let (code, plan) = stack.run("apply", &with("4KiB"), &[]).await;
    assert_eq!((code, &plan["state"]), (5, &json!("blocked")));

    // Somebody gives it another name. The file would make a new one.
    let rename = |name: &'static str| {
        let (server, f) = (&server, &f);
        let stack = &stack;
        async move {
            let row = stack.list("volumes").await.remove(0);
            let id = row["id"].as_str().unwrap();
            let path = format!("{}/volumes/{id}", f.project_path());
            let (owner, body) = (f.auth("project_admin"), Some(json!({"name": name})));
            let version = row["version"].as_u64();
            let answer = server.send(Method::PATCH, &path, owner, body, version);
            answer.await.assert_status(200);
        }
    };
    rename("archive").await;
    let (code, plan) = stack.run("apply", &with("8KiB"), &["--yes"]).await;
    assert_eq!((code, &plan["state"]), (5, &json!("blocked")));
    assert_eq!(plan["blockers"][0]["reason"], "renamed");
    assert_eq!(stack.list("volumes").await.len(), 1);
    rename("uploads").await;
    let (code, report) = stack.run("apply", &with("8KiB"), &[]).await;
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(stack.list("volumes").await.len(), 1);

    let (code, plan) = stack.run("apply", &web(""), &[]).await;
    assert_eq!((code, &plan["state"]), (5, &json!("ready")));
    let (code, report) = stack.run("apply", &web(""), &["--yes"]).await;
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["plan"]["keptVolumes"], json!(["uploads"]));
    assert_eq!(stack.list("volumes").await[0]["state"], "desired");

    let named = ["--delete-volume", "uploads", "--yes"];
    let (code, report) = stack.run("apply", &web(""), &named).await;
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["done"][0]["action"], "remove");
    let left = stack.list("volumes").await;
    assert!(left.iter().all(|volume| volume["state"] == "deleting"));
}

/// The file has a name. The service gets the secret, and holds on to it.
#[tokio::test]
async fn a_service_gets_a_stored_secret_by_its_name() {
    let f = Fixture::build().await;
    secret_cases::register_key(&f).await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let owner = f.auth("project_admin");
    let file = format!(
        "stack: mailer\nservices:\n  worker:\n    architecture: aarch64\n    containers:\n      \
         worker: {{ image: \"ghcr.io/example/worker@{DIGEST}\", memory: 64MiB, \
         secrets: [mail-password] }}\n"
    );
    let (code, plan) = stack.run("apply", &file, &[]).await;
    assert_eq!((code, &plan["state"]), (5, &json!("blocked")));
    assert_eq!(plan["blockers"][0]["reason"], "no_secret");

    for (number, name) in [(981, "api-key"), (982, "mail-password")] {
        let path = format!("{}/secrets/{}", f.project_path(), id(number));
        let body = Some(secret_cases::body(name));
        let answer = server.send(Method::PUT, &path, owner, body, None);
        answer.await.assert_status(201);
    }
    let (code, report) = stack.run("apply", &file, &[]).await;
    assert_eq!(code, 0, "{report:#}");
    let service = stack.list("services").await.remove(0);
    let container = &service["spec"]["workload"]["config"]["containers"][0];
    assert_eq!(container["secrets"], json!([{"id": id(982)}]));
    let (code, plan) = stack.run("plan", &file, &[]).await;
    assert_eq!((code, &plan["state"]), (0, &json!("matches")), "{plan:#}");
    let (code, exported) = stack.call(&["export", "mailer"]).await;
    let text = exported["file"].as_str().unwrap();
    assert!(code == 0 && text.contains("secrets: [mail-password]"));

    // A viewer sees the service and not the name of its secret.
    let viewer = Stack::of(&f, &server, "viewer");
    let (code, plan) = viewer.run("plan", &file, &[]).await;
    assert_eq!((code, &plan["state"]), (5, &json!("blocked")));
    assert_eq!(plan["blockers"][0]["reason"], "secrets_hidden");
    assert!(!plan.to_string().contains("api-key"));

    let without = file.replace(", secrets: [mail-password]", "");
    let (code, report) = stack.run("apply", &without, &[]).await;
    assert_eq!(code, 0, "{report:#}");
    let path = format!("{}/secrets/{}", f.project_path(), id(982));
    let answer = server.send(Method::DELETE, &path, owner, None, Some(1));
    answer.await.assert_status(204);
}

/// From an empty project to a changed app and back, with a change by hand
/// in between.
#[tokio::test]
async fn a_stack_file_is_applied_changed_and_cleaned_up() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let stack = Stack::new(&f, &server);
    let service = |name: &str, memory: &str| {
        format!(
            "  {name}:\n    architecture: aarch64\n    containers:\n      {name}:\n        \
             image: ghcr.io/example/{name}:1.4@{DIGEST}\n        memory: {memory}\n        \
             environment: {{ LOG_LEVEL: info }}\n        ports: {{ http: 8080 }}\n"
        )
    };
    let route = "routes:\n  site: { tcp: 8443, to: web/http, audience: public }\n";
    let first = format!(
        "stack: shop\nservices:\n{}{}{route}",
        service("web", "64MiB"),
        service("worker", "64MiB")
    );
    let (code, report) = stack.run("apply", &first, &[]).await;
    assert_eq!((code, &report["complete"]), (0, &json!(true)), "{report}");
    assert_eq!(report["done"].as_array().unwrap().len(), 3);
    let (code, plan) = stack.run("plan", &first, &[]).await;
    assert_eq!((code, &plan["state"]), (0, &json!("matches")), "{plan:#}");

    let services = stack.list("services").await;
    assert_eq!(services.len(), 2);
    let find = |rows: &[Value], name: &str| {
        let row = rows.iter().find(|row| row["spec"]["name"] == name);
        row.cloned().unwrap()
    };
    let web = find(&services, "web");
    assert_eq!(
        web["managedBy"],
        json!({"kind": "stack", "id": plan["stackId"]})
    );
    let site = &stack.list("routes").await[0];
    let backend = &site["spec"]["workload"]["config"]["backend"];
    assert_eq!(backend["serviceId"], web["id"]);

    // Somebody scales it by hand. The next run needs to be told to undo it.
    let path = format!(
        "{}/services/{}",
        f.project_path(),
        web["id"].as_str().unwrap()
    );
    let scaled = json!({"spec": {"workload": {"config": {"replicas": 2}}}});
    let version = web["version"].as_u64();
    server
        .send(
            Method::PATCH,
            &path,
            f.auth("project_admin"),
            Some(scaled),
            version,
        )
        .await
        .assert_status(200);
    let second = format!("stack: shop\nservices:\n{}", service("web", "128MiB"));
    let (code, plan) = stack.run("apply", &second, &[]).await;
    assert_eq!(code, 5);
    assert_eq!(plan["blockers"][0]["reason"], "changed_by_hand");
    // It removes two things and stops one, and nobody can be asked here.
    let mut overwrite = vec!["--overwrite", "service/web"];
    let (code, plan) = stack.run("apply", &second, &overwrite).await;
    assert_eq!((code, &plan["state"]), (5, &json!("ready")));
    assert_eq!(plan["steps"][0]["stops"], true);
    assert_eq!(
        find(&stack.list("services").await, "web")["version"],
        version.map_or(0, |v| v + 1)
    );
    overwrite.push("--yes");
    let (code, report) = stack.run("apply", &second, &overwrite).await;
    assert_eq!(code, 0, "{report:#}");
    let actions: Vec<_> = report["done"]
        .as_array()
        .unwrap()
        .iter()
        .map(|done| {
            (
                done["action"].as_str().unwrap(),
                done["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        actions,
        [("update", "web"), ("remove", "site"), ("remove", "worker")]
    );
    let web = find(&stack.list("services").await, "web");
    assert_eq!(web["drift"], Value::Null);
    let config = &web["spec"]["workload"]["config"];
    assert_eq!(config["replicas"], 1);
    assert_eq!(config.get("stopped"), None);
    assert_eq!(
        config["containers"][0]["resources"]["memoryBytes"],
        128 << 20
    );
    let (code, plan) = stack.run("plan", &second, &[]).await;
    assert_eq!((code, &plan["state"]), (0, &json!("matches")), "{plan:#}");

    // No host is here to confirm the removals, so the names are not free yet.
    let (code, plan) = stack.run("apply", &first, &[]).await;
    assert_eq!(code, 5);
    let blockers = plan["blockers"].as_array().unwrap();
    assert_eq!(blockers.len(), 2);
    assert!(blockers.iter().all(|row| row["reason"] == "being_removed"));
}
