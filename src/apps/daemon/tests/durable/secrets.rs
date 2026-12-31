//! A secret from the CLI to the installed daemon's disk, with every place a
//! value could stay behind searched afterwards.

use super::*;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};

/// Where the key goes unless a setting says otherwise.
pub(super) const DEFAULT_KEY: &str = "state/service-secrets-wrapping-key";

/// Make a project for [`store`]. Gives its path.
pub(super) async fn project(
    client: &Client,
    token: &str,
    organisation: Uuid,
    control: SocketAddr,
) -> String {
    let project = format!(
        "/api/v1/organisations/{organisation}/projects/{}",
        Uuid::new_v4()
    );
    let created = client
        .put(format!("http://{control}{project}"))
        .bearer_auth(token)
        .header("Operation-Id", Uuid::new_v4().to_string())
        .json(&json!({"name": "Web", "firstOwnerId": Uuid::new_v4()}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201, "{}", created.text().await.unwrap());
    project
}

/// Every one of these control nodes seals and stores a new secret, the first
/// of the installation among them.
pub(super) async fn store(
    client: &Client,
    token: &str,
    project: &str,
    controls: impl IntoIterator<Item = SocketAddr>,
) {
    for control in controls {
        let id = Uuid::new_v4();
        // A control node that was busy when the key was made gets it later.
        let stored = timeout(Duration::from_secs(120), async {
            loop {
                let stored = client
                    .put(format!("http://{control}{project}/secrets/{id}"))
                    .bearer_auth(token)
                    .header("Operation-Id", id.to_string())
                    .json(&json!({"name": format!("s-{id}"), "valueBase64": "c3ludGhldGlj"}))
                    .send()
                    .await
                    .unwrap();
                if stored.status() == 201 {
                    break;
                }
                let problem: Value = stored.json().await.unwrap();
                assert_eq!(problem["code"], "secrets_key_unavailable", "{problem}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        stored.await.expect("a control node never got the key");
    }
}

/// All of these have the same key, readable by nobody else, and no half of an
/// exchange is left.
pub(super) fn assert_same_key<'a>(works: impl IntoIterator<Item = &'a WorkingDirectory>) {
    let keys = works.into_iter().map(|work| {
        let path = work.path().join(DEFAULT_KEY);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);
        assert!(!path.with_extension("offered").exists());
        std::fs::read(path).unwrap()
    });
    let keys = keys.collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys.len(), 1);
}

/// Every form this codebase could write `value` in, the decimal byte list of
/// its JSON among them.
pub(super) fn forms(value: &str) -> Vec<Vec<u8>> {
    byte_forms(value.as_bytes())
}

pub(super) fn byte_forms(bytes: &[u8]) -> Vec<Vec<u8>> {
    let decimal = serde_json::to_string(bytes).unwrap();
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    vec![
        bytes.to_vec(),
        STANDARD.encode(bytes).into_bytes(),
        STANDARD_NO_PAD.encode(bytes).into_bytes(),
        URL_SAFE.encode(bytes).into_bytes(),
        URL_SAFE_NO_PAD.encode(bytes).into_bytes(),
        hex.into_bytes(),
        decimal.trim_matches(['[', ']']).as_bytes().to_vec(),
    ]
}

/// The daemon's state and runtime directories: the database, its write-ahead
/// log, the Raft log, snapshots and receipts are all below them.
pub(super) fn assert_disk_clean(work: &WorkingDirectory, needles: &[Vec<u8>]) {
    let mut scanned = 0;
    let mut stack = vec![work.path().join("state"), work.path().join("run")];
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            let entries = std::fs::read_dir(&path).unwrap();
            stack.extend(entries.map(|entry| entry.unwrap().path()));
        } else if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            assert_absent(&path.display().to_string(), &bytes, needles);
            scanned += 1;
        }
    }
    assert!(scanned > 0);
}

/// A replicated control node, as an installation has it: its key is committed
/// under leader authority.
fn serve(work: &WorkingDirectory, key: &Path, port: u16, replication: SocketAddr) -> Child {
    Daemon::command(work, port)
        .args(["--replication-bind", &replication.to_string()])
        .arg("--service-secrets-key-file")
        .arg(key)
        .spawn()
        .unwrap()
}

pub(super) struct Cli<'a> {
    work: &'a WorkingDirectory,
    origin: String,
    scope: [String; 4],
    /// Everything the CLI ever printed.
    printed: Vec<u8>,
}

impl<'a> Cli<'a> {
    /// The `secret` commands of one project, whose scope arguments are `scope`.
    pub(super) fn new(work: &'a WorkingDirectory, daemon: &Daemon, scope: [String; 4]) -> Self {
        Self {
            work,
            origin: daemon.origin(),
            scope,
            printed: Vec::new(),
        }
    }

    /// Run a `secret` command with `value` on standard input.
    pub(super) async fn secret(&mut self, args: &[&str], value: &str) -> Result<Value, Value> {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new(common::client_binary())
            .args(["--output", "json", "--api", &self.origin, "--session-file"])
            .arg(&self.work.session)
            .arg("secret")
            .args(&self.scope)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // A command that takes no value may be gone before this is written.
        let _ = stdin.write_all(value.as_bytes()).await;
        drop(stdin);
        let output = timeout(TIMEOUT, child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        self.printed.extend_from_slice(&output.stdout);
        self.printed.extend_from_slice(&output.stderr);
        if output.status.success() {
            Ok(serde_json::from_slice(&output.stdout).unwrap())
        } else {
            let stderr = String::from_utf8(output.stderr).unwrap();
            let problem = stderr.trim_end().lines().last().unwrap();
            Err(serde_json::from_str(problem).unwrap())
        }
    }
}

#[tokio::test]
async fn a_secret_leaves_no_trace_of_its_value() {
    let work = WorkingDirectory::new();
    // Kept apart from the state, so that a copy of the state opens nothing.
    let keys = tempfile::tempdir().unwrap();
    let key = keys.path().join("secrets-key");
    let replication = replication_address();
    let mut daemon = Daemon::from_child(serve(&work, &key, 0, replication)).await;
    daemon.login(&work).await;
    let organisation = daemon
        .cli(&work, &["org", "create", "Example", "--self-owner"])
        .await["organisation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let create = ["project", "--organisation", &organisation, "create", "Web"];
    let project = daemon.cli(&work, &create).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let scope = [
        "--organisation".into(),
        organisation,
        "--project".into(),
        project,
    ];
    let mut cli = Cli::new(&work, &daemon, scope);
    let mut key_create = vec!["key"];
    key_create.extend(cli.scope.iter().map(String::as_str));
    key_create.extend(["create", "Deploys", "--secret-use", "--secret-write"]);
    let made = daemon.cli(&work, &key_create).await;
    assert_eq!(
        made["key"]["actions"],
        json!(["secret:use", "secret:write"])
    );
    let values = [(); 3].map(|()| Uuid::new_v4().simple().to_string());
    let mut needles: Vec<_> = values.iter().flat_map(|value| forms(value)).collect();
    assert!(!key.exists());

    let operation = Uuid::new_v4().to_string();
    let create = ["create", "token", "--operation-id", &operation];
    let created = cli.secret(&create, &values[0]).await.unwrap();
    assert_eq!(
        (&created["name"], &created["version"]),
        (&json!("token"), &json!(1))
    );
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    assert!(!work.path().join(DEFAULT_KEY).exists());
    // A repeat is the same request only while the value is the same.
    assert_eq!(cli.secret(&create, &values[0]).await.unwrap(), created);
    let conflict = cli.secret(&create, &values[1]).await.unwrap_err();
    assert_eq!(conflict["code"], "operation_conflict");
    let replace = ["replace", &id, "--version", "1"];
    let replaced = cli.secret(&replace, &values[1]).await.unwrap();
    assert_eq!(replaced["version"], 2);
    let stale = cli.secret(&replace, &values[2]).await.unwrap_err();
    assert_eq!(stale["code"], "version_conflict");
    let taken = cli
        .secret(&["create", "token"], &values[2])
        .await
        .unwrap_err();
    assert_eq!(taken["code"], "already_exists");

    // Killed, so that the write-ahead log is still there to be read.
    let port = daemon.address.port();
    daemon.kill().await;
    let mut logs = daemon.logs.await.unwrap();
    assert_disk_clean(&work, &needles);

    let daemon = Daemon::from_child(serve(&work, &key, port, replication)).await;
    let listed = cli.secret(&["list"], "").await.unwrap();
    assert_eq!(listed["items"], json!([replaced]));
    assert_eq!(cli.secret(&["show", &id], "").await.unwrap(), replaced);
    let before_key = std::fs::read(&key).unwrap();
    needles.extend(byte_forms(&before_key[before_key.len() - 32..]));
    let rotate = ["installation", "replace-secrets-key"];
    let mut progress = cli_value(&rotate, &daemon.cli_output(&work, &rotate).await);
    timeout(Duration::from_secs(30), async {
        while progress["oldKeyRetired"] != true {
            tokio::time::sleep(Duration::from_millis(250)).await;
            progress = daemon
                .cli(&work, &["installation", "replace-secrets-key", "--status"])
                .await;
        }
    })
    .await
    .expect("the rotation retires the earlier key");
    let after_key = std::fs::read(&key).unwrap();
    assert!(before_key != after_key, "a different key is on disk");
    needles.extend(byte_forms(&after_key[after_key.len() - 32..]));
    assert_absent("rotation status", progress.to_string().as_bytes(), &needles);
    assert_eq!(cli.secret(&["show", &id], "").await.unwrap(), replaced);
    let replace = ["replace", &id, "--version", "2"];
    let replaced = cli.secret(&replace, &values[2]).await.unwrap();
    assert_eq!(replaced["version"], 3);
    logs.extend(daemon.stop("-TERM").await);

    // Without its key the daemon refuses values and makes no other key.
    let saved = keys.path().join("saved");
    std::fs::rename(&key, &saved).unwrap();
    for entry in std::fs::read_dir(keys.path()).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("secrets-key.key-")
        {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    let daemon = Daemon::from_child(serve(&work, &key, port, replication)).await;
    let refused = cli
        .secret(&["create", "other"], &values[0])
        .await
        .unwrap_err();
    assert_eq!(refused["code"], "secrets_key_unavailable");
    assert!(!key.exists());
    let delete = ["delete", &id, "--version", "3"];
    cli.secret(&delete, "").await.unwrap();
    logs.extend(daemon.stop("-TERM").await);

    assert_disk_clean(&work, &needles);
    assert_absent("the daemon log", logs.join("\n").as_bytes(), &needles);
    assert_absent("the CLI's output", &cli.printed, &needles);
}
