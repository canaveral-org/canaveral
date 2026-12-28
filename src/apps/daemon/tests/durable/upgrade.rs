//! `canaveral node upgrade` against three real daemons, which the test
//! replaces with another program when the command asks for it.

use super::*;

/// A machine reports every few seconds and settles for twenty after a start.
const STEP: Duration = Duration::from_secs(90);

/// The same daemon as another file, so the cluster sees a new version.
async fn another_program(directory: &Path) -> PathBuf {
    let path = directory.join("canaverald-new");
    // A child writes the file. While this process has it open for writing,
    // a concurrent test's fork could keep it busy.
    let written = Command::new("/bin/sh")
        .args(["-c", "cp \"$1\" \"$2\" && printf x >> \"$2\"", "sh", BIN])
        .arg(&path)
        .status()
        .await
        .unwrap();
    assert!(written.success());
    path
}

/// `command` with `program` in place of the daemon under test.
fn with_program(program: &Path, command: &Command) -> Command {
    let mut changed = Command::new(program);
    changed
        .args(command.as_std().get_args())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    changed
}

/// Starts a joined worker. Its output is read until it ends, so it never
/// waits for a reader.
fn start_worker(program: &Path, host: &WorkingDirectory) -> Child {
    let mut child = with_program(program, &Daemon::command(host, 0))
        .spawn()
        .unwrap();
    let mut errors = child.stderr.take().unwrap();
    tokio::spawn(async move { tokio::io::copy(&mut errors, &mut tokio::io::sink()).await });
    child
}

async fn terminate(child: &mut Child) {
    let pid = child.id().unwrap().to_string();
    let sent = Command::new("/bin/kill").args(["-TERM", &pid]).status();
    assert!(sent.await.unwrap().success());
    timeout(TIMEOUT, child.wait()).await.unwrap().unwrap();
}

/// What the command says, line by line.
struct Update {
    process: Child,
    lines: Lines<BufReader<tokio::process::ChildStderr>>,
    said: Vec<String>,
}

impl Update {
    fn start(api: &str, work: &WorkingDirectory, program: &Path) -> Self {
        let mut process = Command::new(common::client_binary())
            .args(["--output", "json", "--api", api, "--session-file"])
            .arg(&work.session)
            .args(["node", "upgrade", "--program"])
            .arg(program)
            .current_dir(work.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(process.stderr.take().unwrap()).lines();
        Self {
            process,
            lines,
            said: Vec::new(),
        }
    }

    /// Reads up to the first line with `text` in it.
    async fn says(&mut self, text: &str) {
        let found = timeout(STEP, async {
            while let Some(line) = self.lines.next_line().await.unwrap() {
                let found = line.contains(text);
                self.said.push(line);
                if found {
                    return true;
                }
            }
            false
        })
        .await;
        assert!(
            matches!(found, Ok(true)),
            "never said {text:?}, but:\n{}",
            self.said.join("\n")
        );
    }
}

#[tokio::test]
async fn three_machines_are_updated_one_at_a_time_and_a_missing_one_pauses_it() {
    let control = WorkingDirectory::new();
    let workers = [WorkingDirectory::new(), WorkingDirectory::new()];
    let old = Path::new(BIN);
    let new = another_program(control.path()).await;
    let start_control = |program: &Path, api: u16, raft: u16, join: u16| {
        let mut command = Daemon::command(&control, api);
        command.args([
            "--replication-bind",
            &format!("127.0.0.1:{raft}"),
            "--enrolment-bind",
            &format!("127.0.0.1:{join}"),
        ]);
        with_program(program, &command).spawn().unwrap()
    };
    let reserved = voter_ports::reserve();
    let [api, raft, join] = reserved
        .each_ref()
        .map(|socket| socket.local_addr().unwrap().port());
    drop(reserved);
    let mut leader = Daemon::from_child(start_control(old, api, raft, join)).await;
    leader.login(&control).await;
    // Only a machine that can run work is emptied first.
    let roles = control.path().join("roles.json");
    std::fs::write(&roles, br#"{"control":false,"host":["container"]}"#).unwrap();
    let mut ids = Vec::new();
    for (number, worker) in workers.iter().enumerate() {
        let id = join_replication_fixture(&leader, &control, worker).await;
        let shown = leader.cli(&control, &["node", "show", &id]).await;
        let version = shown["version"].as_u64().unwrap().to_string();
        let name = format!("worker-{number}");
        let change = [
            "node",
            "update",
            &id,
            "--version",
            &version,
            "--name",
            &name,
            "--roles-file",
            roles.to_str().unwrap(),
        ];
        leader.cli(&control, &change).await;
        ids.push(id);
    }
    let machine = |leader: &Daemon, id: String| {
        let origin = leader.origin();
        let session = control.session.clone();
        async move {
            let shown = Command::new(common::client_binary())
                .args(["--output", "json", "--api", &origin, "--session-file"])
                .arg(session)
                .args(["node", "maintenance"])
                .output()
                .await
                .unwrap();
            let shown: Value = serde_json::from_slice(&shown.stdout).unwrap();
            let items = shown["items"].as_array().unwrap();
            items.iter().find(|node| node["nodeId"] == *id).cloned()
        }
    };

    // The second worker is down, so nothing else may go down either.
    // It joined and then never reported, so its joining counts for a while.
    let mut first = start_worker(old, &workers[0]);
    timeout(STEP, async {
        loop {
            let worker = machine(&leader, ids[1].clone()).await.unwrap();
            if worker["notBack"] == json!(["no_contact"]) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .expect("the silent worker was never missed");
    let mut update = Update::start(&leader.origin(), &control, &new);
    update.says("\"worker-1\" does not report").await;
    assert!(update.said.last().unwrap().starts_with("Paused: "));
    assert!(!update.said.iter().any(|line| line.contains("can go down")));

    // It goes on by itself once that machine is back, control first.
    let mut second = start_worker(old, &workers[1]);
    update.says("can go down").await;
    assert!(!update.said.last().unwrap().contains("worker-"));
    leader.stop("-TERM").await;
    leader = Daemon::from_child(start_control(&new, api, raft, join)).await;

    update.says("\"worker-0\" can go down").await;
    let drained = machine(&leader, ids[0].clone()).await.unwrap();
    assert_eq!(drained["draining"], true);
    let waiting = machine(&leader, ids[1].clone()).await.unwrap();
    assert_eq!(waiting["draining"], false);
    // Stopping the command here loses nothing. The next run goes on.
    update.process.kill().await.unwrap();
    let mut update = Update::start(&leader.origin(), &control, &new);
    update.says("\"worker-0\" can go down").await;
    terminate(&mut first).await;
    first = start_worker(&new, &workers[0]);
    update
        .says("\"worker-0\" is back and takes work again")
        .await;

    update.says("\"worker-1\" can go down").await;
    terminate(&mut second).await;
    second = start_worker(&new, &workers[1]);
    update.says("Every machine runs the new version").await;
    let ended = timeout(TIMEOUT, update.process.wait_with_output()).await;
    let ended = ended.unwrap().unwrap();
    assert!(ended.status.success());
    let report: Value = serde_json::from_slice(&ended.stdout).unwrap();
    let machines = report["items"].as_array().unwrap();
    assert_eq!(machines.len(), 3);
    for machine in machines {
        assert_eq!(machine["draining"], false);
        assert_eq!(machine["notBack"], json!([]));
        assert_eq!(
            machine["software"]["daemon"]["build"],
            machines[0]["software"]["daemon"]["build"]
        );
    }
    terminate(&mut first).await;
    terminate(&mut second).await;
    leader.stop("-TERM").await;
}
