//! `environment run`: one command in a microVM of its own.

use super::{Api, Failure};
use canaveral_sdk::{Body, CapabilityCall, CapabilitySession, Credentials};
use serde_json::{json, Value};
use std::{
    io::Write,
    time::{Duration, Instant},
};
use uuid::Uuid;

const POLL: Duration = Duration::from_millis(500);
/// How long a node may take to start the microVM, out of the lease.
const START_SECONDS: u32 = 60;
/// How long to wait until the node says that nothing of the microVM is left.
const REMOVAL: Duration = Duration::from_secs(30);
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
        request.submit(&self).await?;
        let ran = tokio::select! {
            ran = request.execute(&self) => ran,
            _ = tokio::signal::ctrl_c() => Err(crate::local("interrupted")),
        };
        if let Err(failure) = request.give_back().await {
            eprintln!(
                "The microVM of request {} was not confirmed gone ({failure}). It ends by itself when its time is up.",
                request.id
            );
        }
        match ran? {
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
                ("/bin/sh", [&find[..], &self.command[..]].concat())
            }
        };
        json!({
            "program": program, "args": args, "env": {}, "cwd": "", "stdin": "",
            "timeout_ms": (u64::from(self.seconds) * 1000).min(limit_ms),
        })
    }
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
            "access": [], "priority": 1, "preemptible": false,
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
        let ready = self.ready().await?;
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

    async fn ready(&self) -> Result<Value, Failure> {
        let mut told = Value::Null;
        loop {
            let request = self.read().await?;
            match request["state"].as_str() {
                Some("ready") => return Ok(request),
                Some("admitted") => {}
                Some("waiting") => {
                    let call =
                        self.api
                            .client
                            .explain_ephemeral(self.organisation, self.project, self.id);
                    let reason = self.api.send(call).await?["reason"].take();
                    if reason != told {
                        if let Some(reason) = reason.as_str() {
                            eprintln!("Waiting for a node ({reason})");
                        }
                        told = reason;
                    }
                }
                state => {
                    eprintln!(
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

    /// End the request, and wait until its node removed the microVM.
    async fn give_back(&self) -> Result<(), Failure> {
        let (organisation, project, id) = (self.organisation, self.project, self.id);
        let client = &self.api.client;
        let until = Instant::now() + REMOVAL;
        loop {
            let request = self.read().await?;
            let body = || Body::raw(json!({"generation": request["generation"]}));
            let ended = match request["state"].as_str() {
                Some("waiting") => {
                    let call = client.cancel_ephemeral(organisation, project, id, body());
                    self.api.send(call).await
                }
                Some("admitted" | "ready") => {
                    let call = client.release_ephemeral(organisation, project, id, body());
                    self.api.send(call).await
                }
                Some("released" | "expired" | "preempted" | "failed") => Ok(Value::Null),
                _ => return Ok(()),
            };
            match ended {
                // The request changed since it was read, or its node is still
                // busy with it. Read it again.
                Ok(_) => {}
                Err(Failure::Api(refusal)) if refusal.status == 409 => {}
                Err(failure) => return Err(failure),
            }
            if Instant::now() >= until {
                return Err(crate::local("its node did not answer in time"));
            }
            tokio::time::sleep(POLL).await;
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
            eprintln!("Some output came faster than it could be read and is missing here");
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
            eprintln!("The command took too long and was stopped");
            124
        }
        (state, ..) => {
            eprintln!("The command did not finish: {state}");
            1
        }
    })
}
