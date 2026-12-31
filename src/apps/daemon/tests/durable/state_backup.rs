//! A cluster with one control node loses it and gets it back from the copy of
//! a backup that another machine keeps.

use super::*;
use tokio::io::AsyncWriteExt;

/// The backups in `folder`, oldest first.
fn backups(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|kind| kind == "canaveral-backup")
        })
        .collect();
    files.sort();
    files
}

async fn until<T>(what: &str, mut ready: impl AsyncFnMut() -> Option<T>) -> T {
    timeout(TIMEOUT, async {
        loop {
            if let Some(value) = ready().await {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {what}"))
}

/// Run `canaverald restore` and answer its request with what `unlock` gives.
async fn restore(file: &Path, state: &Path, unlock: impl AsyncFnOnce(&str) -> String) -> Output {
    let mut process = Command::new(BIN)
        .args(["--output", "json", "restore"])
        .arg(file)
        .arg("--state-dir")
        .arg(state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut messages = BufReader::new(process.stderr.take().unwrap()).lines();
    let mut said = Vec::new();
    let request = timeout(TIMEOUT, async {
        while let Some(line) = messages.next_line().await.unwrap() {
            let request = line
                .split_whitespace()
                .find(|word| word.starts_with("canaveral-backup-request-"))
                .map(str::to_owned);
            said.push(line);
            if request.is_some() {
                return request;
            }
        }
        None
    })
    .await
    .unwrap();
    if let Some(request) = request {
        let code = unlock(&request).await;
        let mut input = process.stdin.take().unwrap();
        input
            .write_all(format!("{code}\n").as_bytes())
            .await
            .unwrap();
    }
    timeout(TIMEOUT, async {
        while let Some(line) = messages.next_line().await.unwrap() {
            said.push(line);
        }
        let mut output = process.wait_with_output().await.unwrap();
        output.stderr = said.join("\n").into_bytes();
        output
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_lost_control_node_comes_back_on_a_new_machine() {
    let control = WorkingDirectory::new();
    let folder = control.path().join("copies");
    std::fs::create_dir(&folder).unwrap();
    let [replication, enrolment, api] =
        voter_ports::reserve::<3>().map(|listener| listener.local_addr().unwrap());
    // The test scans the store separately from the owner's private key file.
    let project_key = control.path().join("project-wrapping-key");
    let start = |work: &WorkingDirectory| {
        let mut command = Daemon::command(work, api.port());
        if work.path() == control.path() {
            command.arg("--service-secrets-key-file").arg(&project_key);
        }
        command
            .args([
                "--replication-bind",
                &replication.to_string(),
                "--enrolment-bind",
                &enrolment.to_string(),
                "--backup-dir",
            ])
            .arg(&folder)
            .spawn()
            .unwrap()
    };
    let mut daemon = Daemon::from_child(start(&control)).await;
    // Without a recovery key nobody could open a backup, so none is made.
    let problem = until("a report about the missing key", async || {
        let status = control.local_status().await;
        status["backup"]["problem"].as_str().map(str::to_owned)
    })
    .await;
    assert!(problem.contains("no recovery key"), "{problem}");
    assert_eq!(backups(&folder), Vec::<PathBuf>::new());

    // This writes the recovery key of this test's installation.
    daemon.login(&control).await;
    let key = std::fs::read_dir(control.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with("canaveral-recovery-key-")
        })
        .unwrap();
    let id = |value: &Value| value["id"].as_str().unwrap().to_owned();
    let organisation = id(&daemon
        .cli(&control, &["org", "create", "Before", "--self-owner"])
        .await["organisation"]);
    let create = ["project", "--organisation", &organisation, "create", "Web"];
    let project = id(&daemon.cli(&control, &create).await);
    let scope = ["--organisation", &organisation, "--project", &project].map(str::to_owned);
    let value = Uuid::new_v4().simple().to_string();
    let secret = id(&secrets::Cli::new(&control, &daemon, scope.clone())
        .secret(&["create", "token"], &value)
        .await
        .unwrap());

    let member = WorkingDirectory::new();
    let node = join_replication_fixture(&daemon, &control, &member).await;
    std::fs::write(
        &member.config,
        br#"{"installed_join":true,"control":false}"#,
    )
    .unwrap();
    member.stage_managed_join().await;
    let mut worker = member.managed_serve().spawn().unwrap();
    let confirmed = async |daemon: &Daemon, work: &WorkingDirectory| {
        let set = daemon.cli(work, &["node", "control-set"]).await;
        let shown = daemon.cli(work, &["node", "show", &node]).await;
        (shown["cluster"]["controlSetConfirmation"] == set["current"])
            .then(|| set["current"].clone())
    };
    let before = until("the worker's first contact", async || {
        confirmed(&daemon, &control).await
    })
    .await;

    let load_key = |path: &Path| {
        let file = std::fs::read(path).unwrap();
        zeroize::Zeroizing::new(file[file.len() - 32..].to_vec())
    };
    let old_key = load_key(&project_key);
    daemon
        .cli(&control, &["installation", "replace-secrets-key"])
        .await;
    until("rotation to retire the former key", async || {
        let status = daemon
            .cli(
                &control,
                &["installation", "replace-secrets-key", "--status"],
            )
            .await;
        (status["oldKeyRetired"] == true).then_some(())
    })
    .await;
    let new_key = load_key(&project_key);
    assert_ne!(old_key, new_key);
    let mut needles = secrets::forms(&value);
    needles.extend(secrets::byte_forms(&old_key));
    needles.extend(secrets::byte_forms(&new_key));

    // A start makes a backup at once.
    daemon.stop("-TERM").await;
    let known = backups(&folder);
    let mut daemon = Daemon::from_child(start(&control)).await;
    let file = until("a backup", async || {
        let found = backups(&folder);
        (found.last() != known.last()).then(|| found.last().unwrap().clone())
    })
    .await;
    until("the backup in the status", async || {
        let backup = control.local_status().await["backup"].clone();
        (backup["lastBackupAt"].is_u64() && backup["problem"].is_null()).then_some(())
    })
    .await;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
        0
    );
    let local_copy = control
        .path()
        .join("state/backups")
        .join(file.file_name().unwrap());
    for (name, path) in [
        ("the live backup", local_copy.as_path()),
        ("the second folder", file.as_path()),
    ] {
        assert_absent(name, &std::fs::read(path).unwrap(), &needles);
    }
    let status = control
        .status_command()
        .args(["--system", "--runtime-dir"])
        .arg(control.path().join("run"))
        .output()
        .await
        .unwrap();
    assert!(status.status.success());
    assert_absent("local status", &status.stdout, &needles);
    assert_absent("local status errors", &status.stderr, &needles);
    control.settled_runtime_files().await;
    assert_absent(
        "local status file",
        &std::fs::read(control.path().join("run/status.json")).unwrap(),
        &needles,
    );
    // The worker fetches it, and the control node knows.
    let copies = member.path().join("state/backups");
    let file = until("the worker's copy", async || {
        let copy = copies.is_dir().then(|| backups(&copies).pop())??;
        (copy.file_name() >= file.file_name()).then_some(copy)
    })
    .await;
    until("the copy in the status", async || {
        let backup = control.local_status().await["backup"].clone();
        (backup["lastCopyAt"] == backup["lastBackupAt"]).then_some(())
    })
    .await;
    // It says nothing about the cluster to whoever finds it.
    let bytes = std::fs::read(&file).unwrap();
    assert_absent("the worker backup", &bytes, &needles);
    for secret in [b"Before".as_slice(), b"SQLite format 3"] {
        assert!(!bytes.windows(secret.len()).any(|window| window == secret));
    }
    daemon
        .cli(&control, &["org", "create", "After", "--self-owner"])
        .await;

    // The machine is lost with everything on it. The worker has the copy.
    daemon.kill().await;
    secrets::assert_disk_clean(&control, &needles);
    let [lost, away] = ["state", "lost"].map(|name| control.path().join(name));
    std::fs::rename(&lost, &away).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::create_dir(&folder).unwrap();

    // The replacement was just installed, and nobody set it up.
    let fresh = WorkingDirectory::new();
    let state = fresh.path().join("state");
    let mut unused = Daemon::from_child(Daemon::command(&fresh, 0).spawn().unwrap()).await;
    unused.setup_path().await;
    unused.kill().await;
    let installed = std::fs::read(state.join("identity.json")).unwrap();

    let unlock = async |request: &str| {
        let output = Command::new(common::client_binary())
            .args(["--output", "json", "backup", "unlock", "--key-file"])
            .arg(&key)
            .arg(request)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let unlocked: Value = serde_json::from_slice(&output.stdout).unwrap();
        unlocked["unlockCode"].as_str().unwrap().to_owned()
    };
    // The code of another backup opens nothing and leaves the machine alone.
    let wrong = restore(&file, &state, async |_| {
        format!("canaveral-backup-unlock-{}", "A".repeat(43))
    })
    .await;
    let said = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        !wrong.status.success() && said.contains("does not open this backup"),
        "{said}"
    );
    assert_eq!(
        std::fs::read(state.join("identity.json")).unwrap(),
        installed
    );

    let restored = restore(&file, &state, &unlock).await;
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let report: Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(
        report["addresses"][1]["bind"].as_str().unwrap(),
        enrolment.to_string()
    );
    assert_ne!(
        std::fs::read(state.join("identity.json")).unwrap(),
        installed
    );

    let said = String::from_utf8_lossy(&restored.stderr);
    assert!(said.contains("It does not bring back:"), "{said}");

    // The operator's session still works, on the restored data.
    let daemon = Daemon::from_child(start(&fresh)).await;
    std::fs::copy(&control.session, &fresh.session).unwrap();
    let organisations = daemon.cli(&fresh, &["org", "list"]).await;
    let names: Vec<_> = organisations["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Before"]);
    let restored_key = state.join("service-secrets-wrapping-key");
    assert_eq!(report["wrappingKeyFiles"], json!([restored_key]));
    assert_eq!(load_key(&restored_key), new_key);
    // The replacement reads and authenticates the existing revision with
    // the same custody logic used to deliver it to a starting service.
    daemon
        .cli(&fresh, &["installation", "replace-secrets-key"])
        .await;
    until("the restored value is opened and resealed", async || {
        let status = daemon
            .cli(&fresh, &["installation", "replace-secrets-key", "--status"])
            .await;
        (status["oldKeyRetired"] == true).then_some(())
    })
    .await;
    assert_ne!(load_key(&restored_key), new_key);
    let replaced = secrets::Cli::new(&fresh, &daemon, scope)
        .secret(&["replace", &secret, "--version", "1"], "another")
        .await
        .unwrap();
    assert_eq!(replaced["version"], 2);

    // Nothing may run before the leases of the lost node have ended, so the
    // worker gets no answer yet. This test does not wait that long.
    assert!(confirmed(&daemon, &fresh).await.is_none());
    daemon.stop("-TERM").await;
    std::fs::remove_file(state.join("restored.json")).unwrap();
    // A backup is still worth making without the project secrets key.
    std::fs::remove_file(&restored_key).unwrap();
    // A completed rotation keeps a durable copy alongside the canonical key.
    for entry in std::fs::read_dir(&state).unwrap() {
        let entry = entry.unwrap();
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("service-secrets-wrapping-key.key-")
        {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    let daemon = Daemon::from_child(start(&fresh)).await;
    until("a report about the key and the folder", async || {
        let backup = fresh.local_status().await["backup"].clone();
        let problem = backup["problem"].as_str()?;
        (backup["lastBackupAt"].is_u64()
            && problem.contains("project secrets key")
            && problem.contains("1 secret value")
            && problem.contains("could not copy"))
        .then_some(())
    })
    .await;
    let incomplete = backups(&state.join("backups")).pop().unwrap();
    let incomplete_restore = WorkingDirectory::new();
    let incomplete_state = incomplete_restore.path().join("state");
    std::fs::create_dir(&incomplete_state).unwrap();
    std::fs::set_permissions(&incomplete_state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let restored_without_key = restore(&incomplete, &incomplete_state, &unlock).await;
    assert!(
        restored_without_key.status.success(),
        "{}",
        String::from_utf8_lossy(&restored_without_key.stderr)
    );
    let incomplete_report: Value = serde_json::from_slice(&restored_without_key.stdout).unwrap();
    assert_eq!(
        incomplete_report["installationId"],
        report["installationId"]
    );
    let warnings = incomplete_report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains("current project secrets key"));
    assert!(warning.contains("1 secret value"));

    // The worker was never stopped or joined again. It follows the restored
    // node to a position the lost one never reached.
    let after = until("the worker's return", async || {
        confirmed(&daemon, &fresh).await
    })
    .await;
    let index = |position: &Value| position["index"].as_u64().unwrap();
    assert!(
        index(&after) > index(&before) + (1 << 32),
        "{before} {after}"
    );

    // A machine that belongs to an installation is never replaced.
    daemon.stop("-TERM").await;
    let refused = restore(&file, &state, &unlock).await;
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && said.contains("already belongs"),
        "{said}"
    );

    // The lost machine comes back at the old address. The worker shows it
    // that it was replaced. It stops and does not start again.
    std::fs::rename(&away, &lost).unwrap();
    for _ in 0..2 {
        let output = timeout(TIMEOUT, start(&control).wait_with_output())
            .await
            .expect("the replaced control node keeps running")
            .unwrap();
        assert!(!output.status.success());
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(said.contains("took the place of this one"), "{said}");
        assert!(lost.join("superseded.json").exists());
    }
    // The restored one is still welcome.
    let daemon = Daemon::from_child(start(&fresh)).await;
    until("the worker after the lost node's return", async || {
        confirmed(&daemon, &fresh).await
    })
    .await;
    daemon.stop("-TERM").await;
    worker.start_kill().unwrap();
    worker.wait().await.unwrap();
}
