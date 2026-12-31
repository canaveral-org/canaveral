//! `environment run`: one command in a microVM of its own.

use super::{Api, Failure};
use crate::cli::render;
use canaveral_sdk::{Body, CapabilityCall, CapabilitySession, Credentials, ErrorCode};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    io::Write,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use uuid::Uuid;

/// Print a line to standard error. `eprintln!` panics when nobody reads it
/// any more, as after a closed terminal, and the microVM must still go.
macro_rules! say {
    ($($text:tt)*) => {{ let _ = writeln!(std::io::stderr(), $($text)*); }};
}

const POLL: Duration = Duration::from_millis(500);
/// How long a node may take to start the microVM, out of the lease.
const START_SECONDS: u32 = 60;
/// How long to wait until the node says that nothing of the microVM is left.
const REMOVAL: Duration = Duration::from_secs(30);
/// How long a request that control did not confirm may still appear there.
const SETTLE: Duration = Duration::from_secs(3);
/// The worker opens the connection to its guest when it next asks for work.
const CONNECTS: usize = 3;
const MIB: u64 = 1 << 20;

/// Run one command in a new microVM and remove the microVM afterwards. The
/// output and the exit code are those of the command.
#[derive(clap::Args)]
pub(in crate::cli) struct Run {
    /// Name of an image that a worker keeps for this project.
    #[arg(long)]
    image: String,
    /// Architecture of the image: aarch64 or x86_64. This machine's by default.
    #[arg(long, default_value = std::env::consts::ARCH)]
    architecture: String,
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=1024))]
    cpus: u64,
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u64).range(1..=16_777_216))]
    memory_mib: u64,
    #[arg(long, default_value_t = 1024, value_parser = clap::value_parser!(u64).range(1..=16_777_216))]
    disk_mib: u64,
    /// The longest that the command may run.
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..=300))]
    seconds: u32,
    /// The program and its arguments. A name without a slash is looked up in
    /// the image.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

/// The request of one run.
struct Request<'a> {
    api: &'a Api,
    organisation: Uuid,
    project: Uuid,
    id: Uuid,
}

impl Run {
    pub(in crate::cli) async fn run(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
    ) -> Result<(), Failure> {
        self.run_until(api, organisation, project, interrupted())
            .await
    }

    /// `stops` gives the exit code of an interrupted run. Once control ended the
    /// request, another one ends the wait for the removal too.
    async fn run_until(
        self,
        api: &Api,
        organisation: Uuid,
        project: Uuid,
        mut stops: mpsc::Receiver<u8>,
    ) -> Result<(), Failure> {
        // Several changes make one run, so one ID cannot name them.
        if api.operation_id.is_some() {
            return Err(crate::local("environment run does not take --operation-id"));
        }
        let request = Request {
            api,
            organisation,
            project,
            id: Uuid::new_v4(),
        };
        let taken = Cell::new(false);
        let ran = tokio::select! {
            biased;
            Some(code) = stops.recv() => {
                say!("Interrupted. Removing the microVM");
                Err(Failure::Command(code))
            }
            ran = async {
                request.submit(&self).await?;
                taken.set(true);
                request.execute(&self).await
            } => ran,
        };
        // Control may have the request, unless it answered with a refusal.
        let refused = |failure: &Failure| match failure {
            Failure::Network | Failure::Command(_) | Failure::Uncertain { .. } => false,
            Failure::Api(refusal) => refusal.status < 500 && refusal.status != 408,
            _ => true,
        };
        if taken.get() || !ran.as_ref().is_err_and(refused) {
            if let Err(failure) = request.give_back(taken.get(), &mut stops).await {
                say!(
                    "Request {id} may still exist ({failure}). Check its state and generation on the same cluster:\n    \
                     canaveral --output json environment --organisation {organisation} --project {project} show {id}\n\
                     If it is waiting, cancel it:\n    \
                     canaveral environment --organisation {organisation} --project {project} cancel {id} --generation <generation>\n\
                     For a granted lease, use release instead of cancel.",
                    id = request.id
                );
            }
        }
        // The advice to repeat a change by its ID does not fit this command.
        match ran.map_err(|failure| match failure {
            Failure::Uncertain { refusal, .. } => {
                refusal.map_or(Failure::Network, |refusal| Failure::Api(*refusal))
            }
            failure => failure,
        })? {
            0 => Ok(()),
            code => Err(Failure::Command(code)),
        }
    }

    /// The program needs an absolute path in the target.
    fn process(&self, limit_ms: u64) -> Value {
        let (program, args) = match self.command.split_first() {
            Some((program, args)) if program.starts_with('/') => (program.as_str(), args.to_vec()),
            _ => {
                let find = ["-c", "exec \"$@\"", "sh"].map(String::from);
                ("/bin/sh", [&find[..], (&*self.command)].concat())
            }
        };
        json!({
            "program": program, "args": args, "env": {}, "cwd": "", "stdin": "",
            "timeout_ms": (u64::from(self.seconds) * 1000).min(limit_ms),
        })
    }
}

/// The signals that end a run, each as the exit code that a shell gives.
#[cfg(unix)]
fn interrupted() -> mpsc::Receiver<u8> {
    use tokio::signal::unix::{SignalKind, signal};
    let (send, stops) = mpsc::channel(1);
    let kinds = [
        SignalKind::interrupt(),
        SignalKind::terminate(),
        SignalKind::hangup(),
    ];
    for kind in kinds {
        // The handler is there before the first change is sent.
        if let Ok(mut signal) = signal(kind) {
            let send = send.clone();
            tokio::spawn(async move {
                while signal.recv().await.is_some() {
                    // One that waits to be read stands for all of them.
                    let _ = send.try_send(kind.as_raw_value() as u8 | 128);
                }
            });
        }
    }
    stops
}

#[cfg(not(unix))]
fn interrupted() -> mpsc::Receiver<u8> {
    let (send, stops) = mpsc::channel(1);
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            let _ = send.try_send(130);
        }
    });
    stops
}

/// How far the end of a request is.
enum End {
    /// Nothing of it is left.
    Gone,
    /// Control ended it, and its node still has to remove the microVM.
    Ended,
    /// It changed meanwhile and has to be read again.
    Changed,
}

impl Request<'_> {
    async fn submit(&self, run: &Run) -> Result<(), Failure> {
        let body = json!({
            "kind": "linux_sandbox", "workloadKind": "general",
            "image": run.image, "imageSource": "installation", "architecture": run.architecture,
            "resources": {
                "cpuMillicores": run.cpus * 1000, "memoryBytes": run.memory_mib * MIB,
                "diskBytes": run.disk_mib * MIB, "gpuMemoryBytes": 0,
            },
            "durationSeconds": run.seconds + START_SECONDS,
            "access": [], "preemptible": false,
        });
        let call = self.api.client.submit_ephemeral(
            self.organisation,
            self.project,
            self.id,
            Body::raw(body),
        );
        self.api.send(call).await.map(drop)
    }

    async fn read(&self) -> Result<Value, Failure> {
        let call = self
            .api
            .client
            .get_ephemeral(self.organisation, self.project, self.id);
        self.api.send(call).await
    }

    /// Wait for the microVM, run the command in it and return its exit code.
    async fn execute(&self, run: &Run) -> Result<u8, Failure> {
        let ready = self.ready(run).await?;
        let ran = async {
            let session = self.session(&ready).await?;
            let (channel, limit_ms) = connect(&session).await?;
            let started = session
                .invoke(CapabilityCall {
                    channel,
                    operation: "commands.run".into(),
                    // The first change on a new machine.
                    mutation: Some(1),
                    arguments: run.process(limit_ms),
                })
                .await?;
            let command = started.data["command"].as_u64().ok_or(Failure::Network)?;
            follow(&session, channel, command).await
        }
        .await;
        if let Err(failure) = &ran {
            self.warn_if_lost(failure).await;
        }
        ran
    }

    async fn warn_if_lost(&self, failure: &Failure) {
        let connection_lost = match failure {
            Failure::Network => true,
            Failure::Api(refusal) => refusal.code == ErrorCode::CapabilityUnavailable,
            Failure::Uncertain { refusal, .. } => refusal
                .as_deref()
                .is_none_or(|refusal| refusal.code == ErrorCode::CapabilityUnavailable),
            _ => false,
        };
        if connection_lost {
            say!("The connection broke off. Checking whether its machine still answers…");
        }
        // Control calls a machine silent only after 15 seconds.
        let _ = tokio::time::timeout(Duration::from_secs(17), async {
            while let Ok(request) = self.read().await {
                if let Some(warning) = render::lost_environment(&request) {
                    say!("{warning}");
                    break;
                }
                if !connection_lost || request["state"] != "ready" {
                    break;
                }
                tokio::time::sleep(POLL).await;
            }
        })
        .await;
    }

    async fn ready(&self, run: &Run) -> Result<Value, Failure> {
        let mut told = None;
        loop {
            let request = self.read().await?;
            if let Some(warning) = render::lost_environment(&request) {
                say!("{warning}");
                return Err(crate::local("the microVM cannot be reached"));
            }
            match request["state"].as_str() {
                Some("ready") => return Ok(request),
                Some("admitted") => {}
                Some("waiting") => {
                    let call =
                        self.api
                            .client
                            .explain_ephemeral(self.organisation, self.project, self.id);
                    let placement = self.api.send(call).await?;
                    let reason = render::waiting_because(&placement);
                    if told != Some(reason) {
                        let why = reason.map(|reason| format!(". {reason}"));
                        say!(
                            "Waiting for a node that can start the image {} for {}{}",
                            run.image,
                            run.architecture,
                            why.unwrap_or_default(),
                        );
                        told = Some(reason);
                    }
                }
                state => {
                    say!(
                        "Request {} ended as {} before the command started. Reason: {}",
                        self.id,
                        state.unwrap_or("unknown"),
                        request["refusal"].as_str().unwrap_or("none given"),
                    );
                    return Err(crate::local("the microVM did not start"));
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn session(&self, ready: &Value) -> Result<CapabilitySession, Failure> {
        let lease = ready["lease"]["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(Failure::Network)?;
        let call = self.api.client.issue_lease_key(
            self.organisation,
            self.project,
            self.id,
            lease,
            Body::raw(json!({"generation": ready["generation"]})),
        );
        let key = self.api.send(call).await?["leaseKey"].take();
        let key = key
            .as_str()
            .and_then(|key| Credentials::lease_key(key.to_owned()).ok())
            .ok_or(Failure::Network)?;
        Ok(self
            .api
            .client
            .capability_session(self.organisation, self.project, self.id, lease, key))
    }

    /// End the request, and wait until its node removed the microVM. `taken`
    /// says that control confirmed the request. A signal stops the wait, but only
    /// once control ended the request: a closing terminal can send several.
    async fn give_back(&self, taken: bool, stops: &mut mpsc::Receiver<u8>) -> Result<(), Failure> {
        let started = Instant::now();
        let (mut sure, mut told) = (false, false);
        loop {
            let asked = self.end();
            tokio::pin!(asked);
            let end = loop {
                tokio::select! {
                    end = &mut asked => break end,
                    Some(_) = stops.recv() => {
                        if sure {
                            return Err(crate::local("interrupted"));
                        }
                        if !told && started.elapsed() > POLL {
                            say!("Control has not confirmed the end of the request yet. Still trying");
                            told = true;
                        }
                    }
                }
            };
            let (limit, last) = match end {
                Ok(End::Gone) => return Ok(()),
                Ok(End::Ended) => {
                    if !sure {
                        while stops.try_recv().is_ok() {}
                        sure = true;
                    }
                    (REMOVAL, crate::local("its node did not answer in time"))
                }
                Ok(End::Changed) => (REMOVAL, crate::local("it kept changing")),
                Err(Failure::Api(refusal)) if refusal.status == 404 => {
                    // It may still arrive when its answer was lost.
                    if taken || started.elapsed() >= SETTLE {
                        return Ok(());
                    }
                    (SETTLE, Failure::Api(refusal))
                }
                Err(failure @ (Failure::Network | Failure::Uncertain { .. })) => {
                    (if taken { REMOVAL } else { SETTLE }, failure)
                }
                Err(Failure::Api(refusal)) if refusal.status == 429 || refusal.status >= 500 => {
                    (REMOVAL, Failure::Api(refusal))
                }
                Err(failure) => return Err(failure),
            };
            if started.elapsed() >= limit {
                return Err(last);
            }
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                Some(_) = stops.recv(), if sure => return Err(crate::local("interrupted")),
            }
        }
    }

    /// Ask for the end of the request once.
    async fn end(&self) -> Result<End, Failure> {
        let (organisation, project, id) = (self.organisation, self.project, self.id);
        let client = &self.api.client;
        let request = self.read().await?;
        let body = Body::raw(json!({"generation": request["generation"]}));
        let asked = match request["state"].as_str() {
            Some("waiting") => {
                let call = client.cancel_ephemeral(organisation, project, id, body);
                self.api.send(call).await
            }
            Some("admitted" | "ready" | "preemption_notice") => {
                let call = client.release_ephemeral(organisation, project, id, body);
                self.api.send(call).await
            }
            // Its node still has to remove the microVM.
            Some("released" | "expired" | "preempted") => return Ok(End::Ended),
            _ => return Ok(End::Gone),
        };
        match asked {
            // The request changed since it was read. Read it again.
            Err(Failure::Api(refusal)) if refusal.status == 409 => Ok(End::Changed),
            asked => asked.map(|_| End::Ended),
        }
    }
}

/// Open the channel to the machine: its ID and the longest that a command may
/// run on it.
async fn connect(session: &CapabilitySession) -> Result<(Uuid, u64), Failure> {
    let mut attempt = 1;
    let target = loop {
        match session.get_capabilities().untyped().await {
            Ok(target) => break target.data,
            Err(_) if attempt < CONNECTS => attempt += 1,
            Err(error) => return Err(error.into()),
        }
        tokio::time::sleep(POLL).await;
    };
    target["channel"]
        .as_str()
        .and_then(|channel| Uuid::parse_str(channel).ok())
        .zip(target["advertisement"]["limits"]["timeout_ms"].as_u64())
        .ok_or(Failure::Network)
}

/// Copy the output of a command as it comes, and return its exit code.
async fn follow(session: &CapabilitySession, channel: Uuid, command: u64) -> Result<u8, Failure> {
    let mut output = session.command_output(channel, command, 0, 0);
    let mut seen = [0, 0];
    let mut last = None;
    while let Some(status) = output.next().await {
        let status = status?;
        let (stdout, stderr) = (&status.stdout, &status.stderr);
        // The machine keeps a bounded tail of the output.
        if stdout.offset > seen[0] || stderr.offset > seen[1] {
            say!("Some output came faster than it could be read and is missing here");
        }
        seen = [stdout.end(), stderr.end()];
        let written = std::io::stdout()
            .write_all(&stdout.data)
            .and_then(|()| std::io::stdout().flush())
            .and_then(|()| std::io::stderr().write_all(&stderr.data));
        written.map_err(|_| crate::local("could not write the output"))?;
        last = Some(status);
    }
    let last = last.ok_or(Failure::Network)?;
    Ok(match (last.state.as_str(), last.code, last.signal) {
        ("exited", Some(code), _) => u8::try_from(code).unwrap_or(1),
        // As a shell reports them.
        ("exited", None, Some(signal)) => u8::try_from(signal).map_or(1, |signal| signal | 128),
        ("timed_out", ..) => {
            say!("The command took too long and was stopped");
            124
        }
        (state, ..) => {
            say!("The command did not finish: {state}");
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::fake_api;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    /// A run that is interrupted after each of `stops`.
    async fn run(fake: &FakeApi, stops: &[Duration]) -> Result<(), Failure> {
        let directory = tempfile::tempdir().unwrap();
        let api = fake_api(fake, directory.path());
        let run = Run {
            image: "small".into(),
            architecture: "aarch64".into(),
            cpus: 1,
            memory_mib: 256,
            disk_mib: 128,
            seconds: 5,
            command: vec!["true".into()],
        };
        let (send, receive) = mpsc::channel(1);
        let interrupt = async {
            for stop in stops {
                tokio::time::sleep(*stop).await;
                send.send(130).await.unwrap();
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            ran = run.run_until(&api, Uuid::nil(), Uuid::nil(), receive) => ran,
            () = interrupt => unreachable!(),
        }
    }

    fn reply(fake: &FakeApi, operation: &str, state: &str) {
        let body = json!({"state": state, "generation": 4});
        fake.reply(operation, FakeResponse::new(200, body));
    }

    fn sent(fake: &FakeApi) -> Vec<String> {
        let requests = fake.requests();
        requests.into_iter().map(|sent| sent.operation).collect()
    }

    #[tokio::test]
    async fn a_request_whose_answer_was_lost_is_withdrawn() {
        let fake = FakeApi::new();
        fake.reply(
            "submitEphemeral",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        // The first read comes too early to find it.
        fake.reply("getEphemeral", FakeResponse::problem(404, "not_found"));
        reply(&fake, "getEphemeral", "waiting");
        reply(&fake, "cancelEphemeral", "cancelled");
        reply(&fake, "getEphemeral", "cancelled");
        let failure = run(&fake, &[]).await.unwrap_err();
        assert_eq!(failure.exit_code(), 7);
        assert!(!failure.to_string().contains("--operation-id"));
        let expected = [
            "submitEphemeral",
            "getEphemeral",
            "getEphemeral",
            "cancelEphemeral",
            "getEphemeral",
        ];
        assert_eq!(sent(&fake), expected);
        let requests = fake.requests();
        assert!(requests[0].body.get("priority").is_none());
        assert!(requests[0].body.get("level").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_after_an_unconfirmed_submit_still_withdraws_the_request() {
        for (status, code) in [
            (429, "rate_limited"),
            (403, "permission_denied"),
            (401, "unauthenticated"),
        ] {
            let fake = FakeApi::new();
            fake.reply("submitEphemeral", FakeResponse::problem(503, "unavailable"));
            fake.reply("submitEphemeral", FakeResponse::problem(status, code));
            reply(&fake, "getEphemeral", "waiting");
            reply(&fake, "cancelEphemeral", "cancelled");
            reply(&fake, "getEphemeral", "cancelled");

            let failure = run(&fake, &[]).await.unwrap_err();
            assert_eq!(failure.json()["code"], code);
            assert_eq!(
                sent(&fake),
                [
                    "submitEphemeral",
                    "submitEphemeral",
                    "getEphemeral",
                    "cancelEphemeral",
                    "getEphemeral"
                ]
            );
            let requests = fake.requests();
            assert_eq!(requests[0], requests[1]);
            assert_eq!(requests[2].path, requests[0].path);
        }
    }

    #[tokio::test]
    async fn a_run_whose_machine_is_silent_reports_it_and_releases_the_lease() {
        let fake = FakeApi::new();
        reply(&fake, "submitEphemeral", "waiting");
        fake.reply(
            "getEphemeral",
            FakeResponse::new(
                200,
                json!({
                    "state": "ready", "generation": 4, "lease": {"silentSince": 1},
                }),
            ),
        );
        reply(&fake, "getEphemeral", "ready");
        reply(&fake, "releaseEphemeral", "released");
        reply(&fake, "getEphemeral", "destroyed");
        let failure = run(&fake, &[]).await.unwrap_err();
        assert_eq!(failure.to_string(), "the microVM cannot be reached");
        assert_eq!(
            sent(&fake),
            [
                "submitEphemeral",
                "getEphemeral",
                "getEphemeral",
                "releaseEphemeral",
                "getEphemeral",
            ]
        );
    }

    #[tokio::test]
    async fn a_run_checks_for_silence_after_a_lost_reply() {
        let fake = FakeApi::new();
        reply(&fake, "submitEphemeral", "waiting");
        fake.reply(
            "getEphemeral",
            FakeResponse::new(
                200,
                json!({
                    "state": "ready", "generation": 4, "lease": {"id": Uuid::nil()},
                }),
            ),
        );
        fake.disconnect("issueLeaseKey");
        reply(&fake, "getEphemeral", "ready");
        fake.reply(
            "getEphemeral",
            FakeResponse::new(
                200,
                json!({
                    "state": "ready", "generation": 4, "lease": {"silentSince": 1},
                }),
            ),
        );
        reply(&fake, "getEphemeral", "ready");
        reply(&fake, "releaseEphemeral", "released");
        reply(&fake, "getEphemeral", "destroyed");
        assert!(matches!(run(&fake, &[]).await, Err(Failure::Network)));
        assert_eq!(
            sent(&fake),
            [
                "submitEphemeral",
                "getEphemeral",
                "issueLeaseKey",
                "getEphemeral",
                "getEphemeral",
                "getEphemeral",
                "releaseEphemeral",
                "getEphemeral",
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_request_leaves_nothing_to_withdraw() {
        let fake = FakeApi::new();
        fake.reply("submitEphemeral", FakeResponse::problem(403, "forbidden"));
        let failure = run(&fake, &[]).await.unwrap_err();
        assert_eq!(failure.exit_code(), 3);
        assert_eq!(sent(&fake), ["submitEphemeral"]);
    }

    #[tokio::test]
    async fn an_interrupted_run_gives_its_microvm_back_and_outlasts_a_short_outage() {
        let fake = FakeApi::new();
        reply(&fake, "submitEphemeral", "waiting");
        reply(&fake, "getEphemeral", "admitted");
        fake.reply(
            "getEphemeral",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        reply(&fake, "getEphemeral", "preemption_notice");
        reply(&fake, "releaseEphemeral", "released");
        reply(&fake, "getEphemeral", "released");
        reply(&fake, "getEphemeral", "destroyed");
        // Between the first and the second look at the request.
        let failure = run(&fake, &[POLL / 2]).await.unwrap_err();
        assert!(matches!(failure, Failure::Command(130)));
        let sent = sent(&fake);
        assert_eq!(
            sent.iter()
                .filter(|sent| *sent == "releaseEphemeral")
                .count(),
            1
        );
        assert_eq!(sent.len(), 7);
    }

    /// A closing terminal can send its signal twice.
    #[tokio::test]
    async fn a_second_interrupt_does_not_stop_the_release() {
        let fake = FakeApi::new();
        reply(&fake, "submitEphemeral", "waiting");
        reply(&fake, "getEphemeral", "admitted");
        // The second one comes before control could be asked.
        fake.reply(
            "getEphemeral",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        reply(&fake, "getEphemeral", "admitted");
        reply(&fake, "releaseEphemeral", "released");
        reply(&fake, "getEphemeral", "destroyed");
        let failure = run(&fake, &[POLL / 2, POLL / 4]).await.unwrap_err();
        assert!(matches!(failure, Failure::Command(130)));
        let expected = [
            "submitEphemeral",
            "getEphemeral",
            "getEphemeral",
            "getEphemeral",
            "releaseEphemeral",
            "getEphemeral",
        ];
        assert_eq!(sent(&fake), expected);
    }

    #[tokio::test]
    async fn a_second_interrupt_stops_the_wait_for_the_removal() {
        let fake = FakeApi::new();
        reply(&fake, "submitEphemeral", "waiting");
        reply(&fake, "getEphemeral", "admitted");
        reply(&fake, "getEphemeral", "admitted");
        reply(&fake, "releaseEphemeral", "released");
        // The node never says that it removed the microVM.
        for _ in 0..REMOVAL.as_millis() / POLL.as_millis() {
            reply(&fake, "getEphemeral", "released");
        }
        let started = Instant::now();
        let failure = run(&fake, &[POLL / 2, 2 * POLL]).await.unwrap_err();
        assert!(matches!(failure, Failure::Command(130)));
        assert!(started.elapsed() < REMOVAL / 2);
        assert!(sent(&fake).contains(&"releaseEphemeral".to_owned()));
    }
}
