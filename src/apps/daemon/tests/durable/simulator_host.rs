//! A Mac that joined as a worker lends a real simulator: real daemons, the
//! real client, Xcode and idb. It uses one simulator at a time, in a device
//! set of its own, and leaves nothing behind. Run it by hand, with memory to
//! spare and in the account that uses Xcode:
//!
//! `cargo test -p canaverald --test durable simulator_host -- --ignored --nocapture`

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;

/// As `canaverald simulators status` names it.
fn device() -> String {
    std::env::var("CANAVERAL_TEST_SIMULATOR").unwrap_or_else(|_| "iPhone-17e@iOS-27-3".into())
}

struct Cluster {
    control: WorkingDirectory,
    member: WorkingDirectory,
    /// Short, because it holds the simulators' sockets.
    storage: PathBuf,
    daemon: Daemon,
    project: (String, String),
}

/// The worker daemon. Dropping it kills only this process.
struct Worker(std::process::Child);

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

impl Cluster {
    async fn new() -> Self {
        let control = WorkingDirectory::new();
        let member = WorkingDirectory::new();
        let mut daemon = Daemon::from_child(
            Daemon::replicated_command(&control, 0)
                .args(["--enrolment-bind", "127.0.0.1:0"])
                .spawn()
                .unwrap(),
        )
        .await;
        daemon.login(&control).await;
        let offer = daemon.cli(&control, &["join-token", "create"]).await;
        let offer_file = member.path().join("offer");
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&offer_file)
            .unwrap()
            .write_all(text(&offer["joinString"]).as_bytes())
            .unwrap();
        let name = format!("cvs-{:08x}", Uuid::new_v4().as_fields().0);
        let mut cluster = Self {
            control,
            member,
            storage: std::fs::canonicalize("/tmp").unwrap().join(name),
            daemon,
            project: Default::default(),
        };
        let offer_file = offer_file.to_str().unwrap();
        let joined = cluster
            .local(&["join", "--offer-file", offer_file])
            .await
            .unwrap();
        let node = text(&joined["nodeId"]);

        let organisation = cluster
            .cli(&["org", "create", "Phones", "--self-owner"])
            .await;
        let organisation = text(&organisation["organisation"]["id"]);
        let project = cluster
            .cli(&[
                "project",
                "--organisation",
                &organisation,
                "create",
                "Agents",
            ])
            .await;
        let shown = cluster.cli(&["node", "show", &node]).await;
        let mut budgets = shown["cluster"]["budgets"].clone();
        budgets["ephemeral"] = json!({"cpuMillicores": 4000, "memoryBytes": 8_u64 << 30,
            "diskBytes": 16_u64 << 30, "gpuMemoryBytes": 0});
        let mut update = vec![
            "node".to_owned(),
            "update".into(),
            node,
            "--version".into(),
            shown["version"].to_string(),
        ];
        for (name, content) in [
            (
                "roles",
                json!({"control": false, "host": ["mobile-device"]}),
            ),
            ("budgets", budgets),
            (
                "tenancy",
                json!({"kind": "dedicated", "organisationId": organisation}),
            ),
        ] {
            let path = cluster.control.path().join(name);
            std::fs::write(&path, content.to_string()).unwrap();
            update.extend([format!("--{name}-file"), path.to_str().unwrap().into()]);
        }
        cluster
            .cli(&update.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
        cluster.project = (organisation, text(&project["project"]["projectId"]));
        cluster
    }

    async fn cli(&self, args: &[&str]) -> Value {
        self.daemon.cli(&self.control, args).await
    }

    /// A command of the worker's own daemon program, as the Mac's owner runs it.
    async fn local(&self, args: &[&str]) -> Result<Value, String> {
        let output = timeout(
            Duration::from_secs(120),
            Command::new(BIN)
                .args(["--output", "json"])
                .args(args)
                .arg("--state-dir")
                .arg(self.member.path().join("state"))
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        if output.status.success() {
            Ok(serde_json::from_slice(&output.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn worker(&self) -> Worker {
        let mut command = std::process::Command::new(BIN);
        command
            .args(["serve", "--config"])
            .arg(&self.member.config)
            .arg("--state-dir")
            .arg(self.member.path().join("state"))
            .arg("--runtime-dir")
            .arg(self.member.path().join("run"))
            .stdin(Stdio::null());
        Worker(command.spawn().unwrap())
    }

    /// The client command of a borrower.
    async fn simulator(&self, args: &[&str]) -> Value {
        let (organisation, project) = &self.project;
        let mut all = vec![
            "simulator",
            "--organisation",
            organisation,
            "--project",
            project,
        ];
        all.extend(args);
        self.cli(&all).await
    }

    async fn borrow(&self, minutes: &str) -> String {
        let device = device();
        let (name, ios) = device.split_once("@iOS-").unwrap();
        let ios = ios.replace('-', ".");
        let options = ["--ios", &ios, "--minutes", minutes, "--wait", "0"];
        let mut args = vec!["borrow", name];
        args.extend(options);
        text(&self.simulator(&args).await["id"])
    }

    /// Starts the agent server of an agent of the project.
    async fn agent(&self) -> Agent {
        let (organisation, project) = &self.project;
        let scope = ["--organisation", organisation, "--project", project];
        let key = [
            &["key"],
            &scope[..],
            &["create", "Agent", "--ephemeral-use"],
        ]
        .concat();
        let key = self.cli(&key).await;
        let mut server = Command::new(common::client_binary())
            .args(["--api", &self.daemon.origin(), "mcp"])
            .args(scope)
            .env("CANAVERAL_MCP_PROJECT_KEY", key["token"].as_str().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Agent {
            input: server.stdin.take().unwrap(),
            answers: BufReader::new(server.stdout.take().unwrap()).lines(),
            _server: server,
        }
    }

    /// Lends the test's device and waits until the project sees it.
    async fn lend(&self) {
        let device = device();
        let storage = self.storage.to_str().unwrap();
        let enable = ["simulators", "enable", "--only", &device];
        let accept = ["--storage", storage, "--accept-risk"];
        let enabled = self.local(&[&enable[..], &accept].concat()).await.unwrap();
        assert_eq!(enabled["devices"], json!([device]));
        let began = Instant::now();
        while self.simulator(&["list"]).await["items"] == json!([]) {
            assert!(began.elapsed() < Duration::from_secs(60), "nothing is lent");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn show(&self, id: &str) -> Value {
        let (organisation, project) = &self.project;
        let scope = ["--organisation", organisation, "--project", project];
        let mut args = vec!["environment"];
        args.extend(scope);
        args.extend(["show", id]);
        self.cli(&args).await
    }

    async fn until(&self, id: &str, state: &str, limit: Duration) -> Value {
        let began = Instant::now();
        loop {
            let shown = self.show(id).await;
            if shown["state"] == state {
                println!("{state} after {:.1?}", began.elapsed());
                return shown;
            }
            assert!(began.elapsed() < limit, "not {state}: {shown}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Every simulator in the sets that Canaveral made here, as its name,
    /// state and device type.
    async fn simulators(&self) -> Vec<(String, String, String)> {
        let sets = std::fs::read_dir(self.storage.join("devices"));
        let mut found = Vec::new();
        for set in sets.into_iter().flatten().flatten() {
            let set = set.path().join("device-set");
            if !set.is_dir() {
                continue;
            }
            let listed = Command::new("/usr/bin/xcrun")
                .args(["simctl", "--set"])
                .arg(set)
                .args(["list", "devices", "--json"])
                .output()
                .await
                .unwrap();
            let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
            for (runtime, devices) in listed["devices"].as_object().unwrap() {
                for one in devices.as_array().unwrap() {
                    let kind = text(&one["deviceTypeIdentifier"]);
                    let kind = kind.rsplit('.').next().unwrap();
                    let runtime = runtime.rsplit('.').next().unwrap();
                    found.push((
                        text(&one["udid"]),
                        text(&one["state"]),
                        format!("{kind}@{runtime}"),
                    ));
                }
            }
        }
        found
    }

    /// Neither the simulator, a process, a record nor what macOS kept is left.
    async fn assert_nothing_left(&self, udid: &str) {
        let records = self.member.path().join("state/simulators");
        let began = Instant::now();
        while std::fs::read_dir(&records).unwrap().next().is_some() {
            assert!(began.elapsed() < Duration::from_secs(20), "a record stays");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(self.simulators().await, []);
        let processes = Command::new("/bin/ps")
            .args(["-axww", "-o", "command="])
            .output()
            .await
            .unwrap();
        let processes = String::from_utf8_lossy(&processes.stdout).into_owned();
        assert!(!processes.contains(&*self.storage.to_string_lossy()));
        assert!(!logs(udid).exists());
        let reports = std::fs::read_dir(library("DiagnosticReports"));
        for report in reports.into_iter().flatten().flatten() {
            let report = std::fs::read(report.path()).unwrap_or_default();
            let about = format!("SimDevice.{udid}");
            assert!(!String::from_utf8_lossy(&report).contains(&about));
        }
    }

    /// A panic is kept until the simulators are gone.
    async fn end(self, outcome: std::thread::Result<()>) {
        if outcome.is_err() {
            self.local(&["simulators", "disable"]).await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.storage);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

fn library(folder: &str) -> PathBuf {
    let home = std::env::var_os("HOME").unwrap();
    Path::new(&home).join("Library/Logs").join(folder)
}

fn logs(udid: &str) -> PathBuf {
    library("CoreSimulator").join(udid)
}

/// An agent's server, which keeps the key of its lease.
struct Agent {
    input: tokio::process::ChildStdin,
    answers: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    _server: tokio::process::Child,
}

impl Agent {
    async fn ask(&mut self, tool: &str, arguments: Value) -> Value {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": tool, "arguments": arguments, "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }}});
        tokio::io::AsyncWriteExt::write_all(&mut self.input, format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let answer = timeout(Duration::from_secs(120), self.answers.next_line()).await;
        let answer: Value = serde_json::from_str(&answer.unwrap().unwrap().unwrap()).unwrap();
        answer["result"].clone()
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let answer = self.ask(tool, arguments).await;
        assert_ne!(answer["isError"], true, "{tool}: {answer}");
        answer["structuredContent"]["value"].clone()
    }

    async fn borrow(&mut self, minutes: u32) -> String {
        let device = device();
        let (name, ios) = device.split_once("@iOS-").unwrap();
        let ask = json!({"requestId": Uuid::new_v4(), "operationId": Uuid::new_v4(),
            "device": name, "ios": ios.replace('-', "."), "minutes": minutes});
        text(&self.call("simulator_borrow", ask).await["id"])
    }
}

/// The simulator in an agent's hands.
struct Phone {
    agent: Agent,
    scope: Value,
    next: u64,
    /// A run is expensive, so it goes on after a setting that does not work.
    wrong: Vec<String>,
}

impl Phone {
    /// The channel is there moments after the simulator is ready.
    async fn new(mut agent: Agent, request: &str, lease: &Value) -> Self {
        let mut scope = json!({"requestId": request, "leaseId": lease});
        let began = Instant::now();
        let found = loop {
            let found = agent.ask("capabilities_list", scope.clone()).await;
            if found["isError"] != true {
                break found;
            }
            assert!(began.elapsed() < Duration::from_secs(30), "{found}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        println!("can be controlled after {:.1?}", began.elapsed());
        scope["channel"] = found["structuredContent"]["value"]["channel"].clone();
        Self {
            agent,
            scope,
            next: 1,
            wrong: Vec::new(),
        }
    }

    fn scoped(&self, fields: Value) -> Value {
        let mut scope = self.scope.clone();
        let fields = fields.as_object().unwrap().clone();
        scope.as_object_mut().unwrap().extend(fields);
        scope
    }

    async fn read(&mut self, tool: &str, fields: Value) -> Value {
        let arguments = self.scoped(fields);
        self.agent.call(tool, arguments).await
    }

    async fn attempt(&mut self, tool: &str, fields: Value) -> Value {
        let mut arguments = self.scoped(fields);
        arguments["mutation"] = json!(self.next);
        arguments["operationId"] = json!(Uuid::new_v4());
        let began = Instant::now();
        let answer = self.agent.ask(tool, arguments).await;
        println!("{tool} took {:.1?}", began.elapsed());
        // A screenshot opens and closes a view.
        let next = answer["structuredContent"]["value"]["nextMutation"].as_u64();
        self.next = next.unwrap_or(self.next + 2);
        answer
    }

    async fn change(&mut self, tool: &str, fields: Value) -> Value {
        let answer = self.attempt(tool, fields).await;
        assert_ne!(answer["isError"], true, "{tool}: {answer}");
        answer["structuredContent"]["value"].clone()
    }

    fn check(&mut self, right: bool, what: &str, found: impl std::fmt::Debug) {
        println!("{what}: {}", if right { "right" } else { "WRONG" });
        if !right {
            self.wrong.push(format!("{what}: {found:?}"));
        }
    }

    async fn set(&mut self, setting: &str, fields: Value) {
        let tool = format!("device_{setting}");
        let answer = self.attempt(&tool, fields.clone()).await;
        let done = &answer["structuredContent"]["value"]["done"];
        self.check(*done == true, &format!("{tool} {fields}"), &answer);
    }

    async fn check_shown(&mut self, name: &str) {
        let began = Instant::now();
        let mut found = self.find(name).await;
        while found.is_none() && began.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            found = self.find(name).await;
        }
        let all = self.read("accessibility_tree", json!({"limit": 128})).await;
        self.check(found.is_some(), name, all.to_string());
    }

    async fn find(&mut self, name: &str) -> Option<Value> {
        let search = json!({"selector": name, "limit": 5});
        let found = self.read("accessibility_query", search).await;
        found["entries"].get(0).cloned()
    }

    /// Waits until an element is on the screen, or no longer there.
    async fn until(&mut self, name: &str, shown: bool) -> Value {
        let began = Instant::now();
        loop {
            let found = self.find(name).await;
            if found.is_some() == shown {
                return found.unwrap_or_default();
            }
            if began.elapsed() > Duration::from_secs(40) {
                let all = self.read("accessibility_tree", json!({"limit": 128}));
                panic!("{name}, shown {shown}: {}", all.await);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn press(&mut self, name: &str) {
        let element = self.until(name, true).await;
        let press = json!({"node": element["id"], "action": "press"});
        self.change("accessibility_act", press).await;
    }

    /// The width and the height of the screen in the pixels of its picture.
    async fn size(&mut self) -> (u64, u64) {
        let mut arguments = self.scoped(json!({"mutation": self.next}));
        arguments["operationId"] = json!(Uuid::new_v4());
        self.next += 2;
        let shot = self.agent.ask("display_screenshot", arguments).await;
        let png = shot["content"][1]["data"].as_str();
        let png = STANDARD.decode(png.unwrap_or_else(|| panic!("no picture: {shot}")));
        let png = png.unwrap();
        if let Ok(folder) = std::env::var("CANAVERAL_TEST_PICTURES") {
            let name = format!("simulator-{}.png", self.next);
            std::fs::write(Path::new(&folder).join(name), &png).unwrap();
        }
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap()).into();
        (side(16), side(20))
    }
}

/// A small app with a text field, a button and a label.
async fn hello(folder: &Path) -> PathBuf {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../core/compute/backends/mobile/native/tests/hello");
    let app = folder.join("Hello.app");
    std::fs::create_dir(&app).unwrap();
    std::fs::copy(source.join("Info.plist"), app.join("Info.plist")).unwrap();
    let built = Command::new("/usr/bin/xcrun")
        .args(["--sdk", "iphonesimulator", "swiftc", "-parse-as-library"])
        .args(["-target", "arm64-apple-ios17.0-simulator", "-o"])
        .arg(app.join("Hello"))
        .arg(source.join("hello.swift"))
        .status()
        .await
        .unwrap();
    assert!(built.success());
    app
}

async fn controls_a_simulator(cluster: &Cluster) {
    let app = hello(cluster.member.path()).await;
    let _worker = cluster.worker();
    cluster.lend().await;
    let mut agent = cluster.agent().await;
    let request = agent.borrow(15).await;
    let ready = cluster.until(&request, "ready", START).await;
    let udid = cluster.simulators().await.remove(0).0;
    let mut phone = Phone::new(agent, &request, &ready["lease"]["id"]).await;

    let (width, height) = phone.size().await;
    println!("the picture is {width} by {height}");
    assert!(width < height && height <= 1024);
    let installed = phone.change("apps_install", json!({"file": app})).await;
    let app = json!({"app": installed["app"]});
    assert_eq!(app["app"], "studio.example.hello");
    let apps = phone.read("apps_list", json!({"limit": 128})).await;
    assert!(apps["entries"].as_array().unwrap().contains(&app), "{apps}");

    phone.change("apps_launch", app.clone()).await;
    phone.until("Nobody yet", true).await;
    phone.press("TextField").await;
    phone.change("input_text", json!({"text": "Ada 7!"})).await;
    for pressed in [true, false] {
        let keys = json!({"codes": ["Backspace"], "pressed": pressed});
        phone.change("input_keys", keys).await;
    }
    phone.press("Greet").await;
    phone.until("Hello Ada 7", true).await;
    assert_eq!(phone.find("Hello Ada 7!").await, None);

    // From the bottom edge up is the way out of an app.
    let point = |y: u64, at: u32| json!({"touch": 0, "x": width / 2, "y": y, "time_ms": at});
    let swipe = json!({"points": [point(height - 2, 0), point(height * 2 / 3, 100),
        point(height / 3, 200)]});
    phone.change("input_gestures", swipe).await;
    phone.until("Greet", false).await;
    phone.size().await;
    // It is still open, with what was typed.
    phone.change("apps_launch", app.clone()).await;
    phone.until("Hello Ada 7", true).await;
    phone.change("apps_terminate", app.clone()).await;
    phone.until("Greet", false).await;
    phone.change("apps_launch", app).await;
    phone.until("Nobody yet", true).await;

    sets_a_simulator_up(&mut phone, cluster.member.path()).await;

    cluster.simulator(&["return", &request]).await;
    let list = phone.scoped(json!({"limit": 5}));
    assert_eq!(phone.agent.ask("apps_list", list).await["isError"], true);
    cluster.until(&request, "destroyed", END).await;
    cluster.assert_nothing_left(&udid).await;
    assert!(phone.wrong.is_empty(), "{:#?}", phone.wrong);
}

/// What an app sees of the device's settings is on its screen.
async fn sets_a_simulator_up(phone: &mut Phone, folder: &Path) {
    let app = || json!({"app": "studio.example.hello"});
    let named = |name: &str, value: Value| {
        let mut fields = app();
        fields[name] = value;
        fields
    };
    let controls = phone.read("device_controls", json!({})).await;
    println!("{controls}");
    let home = controls["buttons"]
        .as_array()
        .unwrap()
        .contains(&json!("home"));
    let pressed = phone
        .change("device_press", json!({"button": "home"}))
        .await;
    phone.check(
        pressed["done"] == home,
        "a home button only where there is one",
        &pressed,
    );
    phone.change("apps_terminate", app()).await;

    phone
        .set("language", json!({"language": "nl", "region": "NL"}))
        .await;
    phone.set("appearance", json!({"value": "dark"})).await;
    phone
        .set("location", json!({"latitude": 10.25, "longitude": -20.5}))
        .await;
    for permission in ["location", "notifications"] {
        let mut allowed = named("permission", json!(permission));
        allowed["allowed"] = json!(true);
        phone.set("permission", allowed).await;
    }
    phone.change("apps_launch", app()).await;
    for shown in ["Language nl-NL", "Region NL", "Dark", "Place 10.25 -20.50"] {
        phone.check_shown(shown).await;
    }
    phone.set("appearance", json!({"value": "light"})).await;
    phone.check_shown("Light").await;

    let video = phone.change("display_record_start", json!({})).await;
    phone
        .set("rotation", json!({"value": "landscape_left"}))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (width, height) = phone.size().await;
    phone.check(width > height, "the picture is wide", (width, height));
    phone.press("Greet").await;
    phone.check_shown("Hello you").await;
    phone.set("rotation", json!({"value": "portrait"})).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (width, height) = phone.size().await;
    phone.check(width < height, "the picture is high", (width, height));
    let file = folder.join("video.mp4");
    let stop = json!({"recording": video["recording"], "file": file});
    let stopped = phone.attempt("display_record_stop", stop).await;
    let video = std::fs::read(&file).unwrap_or_default();
    println!("a video of {} bytes", video.len());
    let whole = video.len() > 10_000 && video[4..8] == *b"ftyp";
    phone.check(whole, "a recording", &stopped);
    if let Ok(folder) = std::env::var("CANAVERAL_TEST_PICTURES") {
        std::fs::write(Path::new(&folder).join("simulator.mp4"), &video).unwrap();
    }

    let opened = phone
        .attempt("apps_open", json!({"link": "hello://tower"}))
        .await;
    phone.check(opened["isError"] != true, "a link", &opened);
    phone.check_shown("Opened tower").await;
    let unknown = phone
        .attempt("apps_open", json!({"link": "nobody://tower"}))
        .await;
    let code = &unknown["structuredContent"]["code"];
    phone.check(code == "not_found", "a link that no app opens", &unknown);
    let payload = json!({"aps": {"alert": "Room 7 is free"}}).to_string();
    let sent = phone
        .attempt("apps_notify", named("payload", json!(payload)))
        .await;
    phone.check(sent["isError"] != true, "a push message", &sent);
    phone.check_shown("Message Room 7 is free").await;

    let log = phone.read("apps_log", named("limit", json!(100))).await;
    let greeted = log.to_string().contains("Greeted you");
    phone.check(greeted, "the log", &log);
    phone.press("Crash").await;
    phone.until("Greet", false).await;
    let began = Instant::now();
    let crash = loop {
        let crashes = phone.read("apps_crashes", json!({"limit": 5})).await;
        let newest = crashes["entries"][0].clone();
        if !newest.is_null() || began.elapsed() > Duration::from_secs(60) {
            break newest;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    println!("{crash} after {:.1?}", began.elapsed());
    phone.check(crash["app"] == app()["app"], "a crash is listed", &crash);
    if let Some(crash) = crash["crash"].as_str() {
        let report = phone
            .read("apps_crash", json!({"crash": crash}))
            .await
            .to_string();
        phone.check(report.contains("As asked"), "why it crashed", &report);
        let home = std::env::var("HOME").unwrap();
        phone.check(
            !report.contains(&home),
            "nothing about the Mac",
            "its home folder",
        );
    }

    for button in ["volume_up", "volume_down", "siri", "lock"] {
        phone.set("press", json!({ "button": button })).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        phone.size().await;
    }
    phone.change("apps_remove", app()).await;
    let apps = phone.read("apps_list", json!({"limit": 128})).await;
    phone.check(
        !apps.to_string().contains("example"),
        "the app is gone",
        &apps,
    );
}

async fn lends_a_simulator(cluster: &Cluster) {
    let device = device();
    let own = || async {
        let listed = Command::new("/usr/bin/xcrun")
            .args(["simctl", "list", "devices"])
            .output()
            .await
            .unwrap();
        String::from_utf8(listed.stdout).unwrap()
    };
    let before = own().await;
    let mut worker = cluster.worker();

    // Off by default, and the owner reads what it means before it is on.
    let status = cluster.local(&["simulators", "status"]).await.unwrap();
    assert_eq!(status["enabled"], false);
    assert_eq!(cluster.simulator(&["list"]).await["items"], json!([]));
    let storage = cluster.storage.to_str().unwrap();
    let enable = [
        "simulators",
        "enable",
        "--only",
        &device,
        "--storage",
        storage,
    ];
    let warning = cluster.local(&enable).await.unwrap_err();
    assert!(warning.contains("your files"), "{warning}");
    let status = cluster.local(&["simulators", "status"]).await.unwrap();
    assert_eq!(status["enabled"], false);
    cluster.lend().await;

    let first = cluster.borrow("30").await;
    let ready = cluster.until(&first, "ready", START).await;
    let running = cluster.simulators().await;
    let [(udid, state, kind)] = &running[..] else {
        panic!("one simulator expected: {running:?}");
    };
    assert_eq!((state.as_str(), kind), ("Booted", &device));
    assert!(logs(udid).exists());

    // A killed worker finds its simulator again and starts no other.
    drop(worker);
    assert_eq!(cluster.simulators().await, running);
    worker = cluster.worker();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(cluster.simulators().await, running);
    let still = cluster.show(&first).await;
    assert_eq!(still["state"], "ready");
    assert_eq!(still["lease"], ready["lease"]);

    cluster.simulator(&["return", &first]).await;
    cluster.until(&first, "destroyed", END).await;
    cluster.assert_nothing_left(udid).await;

    // An agent borrows the next one. Nobody gives it back, and the worker is
    // down when its time is up.
    let second = cluster.agent().await.borrow(2).await;
    cluster.until(&second, "ready", START).await;
    let udid = cluster.simulators().await.remove(0).0;
    drop(worker);
    let began = Instant::now();
    while cluster
        .simulators()
        .await
        .iter()
        .any(|(_, state, _)| state == "Booted")
    {
        assert!(began.elapsed() < Duration::from_secs(150), "it runs on");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    worker = cluster.worker();
    cluster.until(&second, "destroyed", END).await;
    cluster.assert_nothing_left(&udid).await;

    // The owner withdraws while the worker is down, so only the command ends it.
    let third = cluster.borrow("30").await;
    cluster.until(&third, "ready", START).await;
    let udid = cluster.simulators().await.remove(0).0;
    drop(worker);
    let began = Instant::now();
    cluster.local(&["simulators", "disable"]).await.unwrap();
    println!("withdrawn after {:.1?}", began.elapsed());
    assert_eq!(cluster.simulators().await, []);
    assert!(!logs(&udid).exists());
    let _worker = cluster.worker();
    cluster.until(&third, "destroyed", END).await;
    cluster.assert_nothing_left(&udid).await;
    assert_eq!(own().await, before, "another simulator changed");
}

const START: Duration = Duration::from_secs(360);
const END: Duration = Duration::from_secs(90);

#[tokio::test]
#[ignore = "boots a real simulator"]
async fn a_worker_lends_a_simulator_and_leaves_nothing_behind() {
    let cluster = Cluster::new().await;
    let outcome = AssertUnwindSafe(lends_a_simulator(&cluster))
        .catch_unwind()
        .await;
    cluster.end(outcome).await;
}

#[tokio::test]
#[ignore = "boots a real simulator"]
async fn an_agent_controls_the_simulator_it_borrowed() {
    let cluster = Cluster::new().await;
    let outcome = AssertUnwindSafe(controls_a_simulator(&cluster))
        .catch_unwind()
        .await;
    cluster.end(outcome).await;
}
