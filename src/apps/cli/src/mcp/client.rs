use super::{
    Failure, Options,
    app::App,
    files::{Arrival, Source},
    video::Video,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use canaveral_sdk::{
    ApiResponse, Body, Call, CanaveralClient, CapabilityCall, CapabilityConnection,
    CapabilitySession, ClientOptions, Credentials, Error, LocalPort, LocalPortError,
    LocalPortEvent, TargetPortAddress,
};
use futures_util::{FutureExt, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, io::Read, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore};
use uuid::Uuid;

const MAX_API_BYTES: usize = 512 * 1024;
const MAX_LEASE_KEYS: usize = 32;
const MAX_PORTS: usize = 8;
/// The API accepts twelve connections at a time for a lease. Two stay free for
/// the check of a port that opens. A browser opens six to one website.
const PORT_CONNECTIONS: usize = 10;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// A simulator can need all of the half minute that a host has for a call.
const APP_TIMEOUT: Duration = Duration::from_secs(35);
/// How long to wait before asking again for output of a terminal.
const OUTPUT_POLL: Duration = Duration::from_millis(100);
/// How many places `oldest` tries.
const MAX_SEEKS: usize = 64;
/// The contract's limit of one part of a file.
const PART_BYTES: u64 = 32 * 1024;
/// The contract's limit of a whole file. The target itself says how large its
/// file is, so without this it could fill the disk of this computer.
const FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The host decides whether to repeat a tool call, so the client never does.
pub(in crate::cli) fn limits(options: &mut ClientOptions) {
    options.timeout = REQUEST_TIMEOUT;
    options.max_response_bytes = Some(MAX_API_BYTES);
    options.read_retries = 0;
    options.mutation_retries = 0;
}

#[derive(Clone, Debug)]
pub(super) struct Problem {
    pub code: String,
    pub status: Option<u16>,
    pub operation_id: Option<Uuid>,
    pub api_code: Option<String>,
    pub retry_after: Option<u64>,
}

impl Problem {
    pub(super) fn local(code: &str) -> Self {
        Self {
            code: code.into(),
            status: None,
            operation_id: None,
            api_code: None,
            retry_after: None,
        }
    }

    /// Report a failed call. `id` names a mutation; an ordered capability
    /// mutation has none, and the SDK reports its outcome as uncertain.
    fn from_error(error: Error, id: Option<Uuid>) -> Self {
        // The failure of the only attempt says more than that the outcome is
        // unknown.
        let (error, mutation, uncertain) = match error {
            Error::UncertainMutation(error) => (error.cause, true, true),
            error => (error, id.is_some(), false),
        };
        // The SDK answers with a bare refusal only when it settles the outcome.
        let definite = !uncertain
            && matches!(&error, Error::Api(error) if canaveral_sdk::refused_before_change(error));
        let (status, code, retry_after) = match &error {
            Error::Api(error) => (
                error.status,
                error.problem.code.as_str(),
                &error.retry_after,
            ),
            Error::InvalidResponse(error) if !(200..300).contains(&error.status) => {
                (error.status, "api_error", &error.retry_after)
            }
            Error::ResponseTooLarge { .. } if !mutation => {
                return Self::local("result_limit_exceeded");
            }
            _ if mutation => return Self::unknown(id),
            _ => return Self::transport(),
        };
        let code = if code.len() <= 64 && code.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        {
            code
        } else {
            "api_error"
        };
        // A mutation that the API answered with 408 or a 5xx may have
        // committed.
        if mutation && matches!(status, 408 | 500..=599) && !definite {
            let mut problem = Self::unknown(id);
            problem.api_code = Some(code.into());
            problem.status = Some(status);
            return problem;
        }
        Self {
            code: code.into(),
            status: Some(status),
            operation_id: id,
            api_code: None,
            retry_after: retry_after.as_ref().and_then(|value| value.parse().ok()),
        }
    }

    /// Report a failed stream, whose frames must match the contract.
    fn from_stream(error: Error) -> Self {
        match error {
            Error::InvalidResponse(error) if matches!(error.status, 101 | 200..300) => {
                Self::local("invalid_api_response")
            }
            Error::IntegrityMismatch => Self::local("integrity_mismatch"),
            error => Self::from_error(error, None),
        }
    }

    fn transport() -> Self {
        Self::local("transport_unavailable")
    }

    /// A mutation was sent and no answer established its outcome.
    fn unknown(id: Option<Uuid>) -> Self {
        let mut problem = Self::local("outcome_unknown");
        problem.operation_id = id;
        problem
    }
}

type Result<T> = std::result::Result<T, Problem>;

struct Claim {
    operation_id: Uuid,
    generation: u64,
    /// The version of the request that it was claimed for.
    version: u64,
    session: Option<CapabilitySession>,
    ports: Ports,
}

/// The ports of a target that are open on this computer. They close with the
/// claim of its lease.
struct Ports {
    open: HashMap<u16, OpenPort>,
    connections: Arc<Semaphore>,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            open: HashMap::new(),
            connections: Arc::new(Semaphore::new(PORT_CONNECTIONS)),
        }
    }
}

struct OpenPort {
    channel: Uuid,
    local: LocalPort,
    /// No program answered the last connection.
    waiting: bool,
}

impl OpenPort {
    fn describe(&mut self, port: u16) -> Value {
        while let Some(Some(event)) = self.local.event().now_or_never() {
            self.waiting = !matches!(event, LocalPortEvent::Connected);
        }
        let address = self.local.address().to_string();
        json!({"port": port, "address": address, "waiting": self.waiting})
    }
}

pub(super) struct Client {
    pub api: CanaveralClient,
    pub organisation: Uuid,
    pub project: Uuid,
    leases: Mutex<HashMap<(Uuid, Uuid), Claim>>,
}

impl Client {
    pub(super) fn new(
        api: CanaveralClient,
        options: Options,
    ) -> std::result::Result<Self, Failure> {
        let key = std::env::var("CANAVERAL_MCP_PROJECT_KEY")
            .ok()
            .and_then(|key| Credentials::project_key(key).ok())
            .ok_or(crate::local(
                "CANAVERAL_MCP_PROJECT_KEY must contain a project key",
            ))?;
        Ok(Self {
            api: api.with_credentials(key),
            organisation: options.organisation,
            project: options.project,
            leases: Mutex::new(HashMap::new()),
        })
    }

    #[cfg(test)]
    pub(super) fn for_test(fake: &canaveral_sdk::testing::FakeApi) -> Self {
        let mut options = ClientOptions::new(
            canaveral_sdk::ApiOrigin::new("http://localhost".parse().unwrap()).unwrap(),
            Credentials::anonymous(),
        );
        limits(&mut options);
        Self {
            api: fake.client_with(options),
            organisation: Uuid::nil(),
            project: Uuid::nil(),
            leases: Mutex::default(),
        }
    }

    /// Read or change an environment. `id` names a change.
    pub(super) async fn environment<R: 'static>(
        &self,
        call: Call<R>,
        id: Option<Uuid>,
    ) -> Result<Value> {
        let call = call.untyped();
        let call = match id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let response = call.await.map_err(|error| Problem::from_error(error, id))?;
        let clock = [
            ("logicalTime", response.logical_time),
            ("expiresAt", response.expires_at),
            ("remainingSeconds", response.remaining_seconds),
        ];
        let mut body = body(response);
        if !body.is_object() {
            return Err(match id {
                Some(_) => Problem::unknown(id),
                None => Problem::transport(),
            });
        }
        for (property, number) in clock {
            if let Some(number) = number {
                body[property] = json!(number);
            }
        }
        Ok(body)
    }

    async fn read(&self, request: Uuid) -> Result<Value> {
        let call = self
            .api
            .get_ephemeral(self.organisation, self.project, request);
        self.environment(call, None).await
    }

    /// Drop the lease key of a request when `state` says that it ended. The API
    /// issues a key once, so an answer from before a claim must not drop it.
    pub(super) async fn forget_ended(&self, request: Uuid, state: &Value) {
        if !key_ended(state) {
            return;
        }
        let seen = (state["generation"].as_u64(), state["version"].as_u64());
        if let (Some(generation), Some(version)) = seen {
            self.leases.lock().await.retain(|(id, _), claim| {
                *id != request || (claim.generation, claim.version) > (generation, version)
            });
        }
    }

    /// Says whether it was open.
    pub(super) async fn close_port(&self, request: Uuid, lease: Uuid, port: u16) -> bool {
        let open = {
            let mut leases = self.leases.lock().await;
            let claim = leases.get_mut(&(request, lease));
            claim.and_then(|claim| claim.ports.open.remove(&port))
        };
        match open {
            Some(open) => {
                open.local.close().await;
                true
            }
            None => false,
        }
    }

    pub(super) async fn status(&self, request: Uuid) -> Result<Value> {
        let state = self.read(request).await?;
        self.forget_ended(request, &state).await;
        Ok(state)
    }

    async fn sweep(&self, claims: Vec<((Uuid, Uuid), Uuid, u64)>) {
        // Poll at most one cache's worth of reads concurrently under the
        // normal HTTP timeout, with the cache unlocked.
        let checked = stream::iter(claims)
            .map(|(scope, operation_id, generation)| async move {
                let (request, lease) = scope;
                let ended = match self.read(request).await {
                    Ok(state) => lease_ended(&state, lease, generation),
                    Err(problem) => problem.code == "not_found",
                };
                ended.then_some((scope, operation_id))
            })
            .buffer_unordered(MAX_LEASE_KEYS)
            .collect::<Vec<_>>()
            .await;
        let mut leases = self.leases.lock().await;
        for (scope, operation_id) in checked.into_iter().flatten() {
            if leases
                .get(&scope)
                .is_some_and(|claim| claim.operation_id == operation_id)
            {
                leases.remove(&scope);
            }
        }
    }

    pub(super) async fn target(&self, request: Uuid, lease: Uuid) -> Result<Target<'_>> {
        let mut leases = self.leases.lock().await;
        if leases.len() >= MAX_LEASE_KEYS && !leases.contains_key(&(request, lease)) {
            let claims = leases
                .iter()
                .map(|(scope, claim)| (*scope, claim.operation_id, claim.generation))
                .collect();
            drop(leases);
            self.sweep(claims).await;
            leases = self.leases.lock().await;
            if leases.len() >= MAX_LEASE_KEYS && !leases.contains_key(&(request, lease)) {
                return Err(Problem::local("lease_key_limit"));
            }
        }
        let claim = match leases.entry((request, lease)) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let resource = self.read(request).await?;
                let generation = resource["generation"]
                    .as_u64()
                    .ok_or_else(Problem::transport)?;
                let version = resource["version"]
                    .as_u64()
                    .ok_or_else(Problem::transport)?;
                entry.insert(Claim {
                    operation_id: Uuid::new_v4(),
                    generation,
                    version,
                    session: None,
                    ports: Ports::default(),
                })
            }
        };
        let session = if let Some(session) = &claim.session {
            session.clone()
        } else {
            let id = claim.operation_id;
            let issued = self
                .api
                .issue_lease_key(
                    self.organisation,
                    self.project,
                    request,
                    lease,
                    Body::raw(json!({"generation": claim.generation})),
                )
                .operation_id(id)
                .await
                .map_err(|error| Problem::from_error(error, Some(id)));
            match issued {
                Ok(issued) => {
                    let key = issued.data["leaseKey"]
                        .as_str()
                        .and_then(|key| Credentials::lease_key(key.to_owned()).ok())
                        .ok_or_else(|| Problem::unknown(Some(id)))?;
                    let session = self.api.capability_session(
                        self.organisation,
                        self.project,
                        request,
                        lease,
                        key,
                    );
                    claim.session.insert(session).clone()
                }
                Err(problem) => {
                    if problem.code != "outcome_unknown" && problem.code != "lease_key_claim_raced"
                    {
                        leases.remove(&(request, lease));
                    }
                    return Err(problem);
                }
            }
        };
        Ok(Target {
            client: self,
            scope: (request, lease),
            claim_id: claim.operation_id,
            session,
        })
    }
}

/// An answer without a body reads as an empty object.
fn body<R>(response: ApiResponse<R>) -> Value {
    match response.data {
        Value::Null => json!({}),
        body => body,
    }
}

fn lease_ended(state: &Value, lease: Uuid, generation: u64) -> bool {
    let Some(current_generation) = state["generation"].as_u64() else {
        return false;
    };
    if current_generation != generation {
        return current_generation > generation;
    }
    key_ended(state)
        || state["lease"]["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .is_some_and(|id| id != lease)
}

/// Whether the lease key of a request no longer works. A pause ends it too, and
/// the owner gets another one after the resume.
fn key_ended(state: &Value) -> bool {
    matches!(
        state["state"].as_str(),
        Some(
            "released"
                | "expired"
                | "preempted"
                | "destroyed"
                | "failed"
                | "cancelled"
                | "deadline_passed"
                | "refused"
                | "pausing"
                | "paused"
                | "resuming"
        )
    ) || state["lease"]["endedAs"].is_string()
        || (state["lease"].is_object() && state["remainingSeconds"].as_u64() == Some(0))
}

/// Filter credential-shaped substrings in every response, including client IDs
/// and target text. Structured file bytes are checked before base64 encoding.
pub(super) fn redact(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_text(text),
        Value::Array(values) => values.iter_mut().for_each(redact),
        Value::Object(object) => {
            for (key, mut value) in std::mem::take(object) {
                redact(&mut value);
                object.insert(redact_text(&key), value);
            }
        }
        _ => {}
    }
}

fn redact_text(text: &str) -> String {
    const PREFIXES: [&[u8]; 3] = [b"cnv_key_", b"cnv_lease_", b"cnv_session_"];
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut priority = PREFIXES.len();
    for (index, byte) in text.bytes().enumerate() {
        if !byte.is_ascii_alphanumeric() && !matches!(byte, b'_' | b'-') {
            if priority < PREFIXES.len() {
                copied = index;
                priority = PREFIXES.len();
            }
        } else if byte == b'c' {
            // Preserve prefix precedence within each token: only an
            // earlier-priority marker starts a new replacement.
            if let Some(next) = PREFIXES[..priority]
                .iter()
                .position(|prefix| text.as_bytes()[index..].starts_with(prefix))
            {
                if priority == PREFIXES.len() {
                    output.push_str(&text[copied..index]);
                }
                output.push_str("[redacted]");
                priority = next;
            }
        }
    }
    if priority == PREFIXES.len() {
        output.push_str(&text[copied..]);
    }
    output
}

pub(super) struct Target<'a> {
    client: &'a Client,
    scope: (Uuid, Uuid),
    claim_id: Uuid,
    session: CapabilitySession,
}

impl Target<'_> {
    async fn evict_if_ended<T>(&self, result: Result<T>, lifecycle: bool) -> Result<T> {
        if result.as_ref().is_err_and(|problem| {
            // Lifecycle calls also return capability_lease_ended during
            // preemption notice, while other capabilities still work.
            problem.code == "not_found" || (!lifecycle && problem.code == "capability_lease_ended")
        }) {
            let mut leases = self.client.leases.lock().await;
            if leases
                .get(&self.scope)
                .is_some_and(|claim| claim.operation_id == self.claim_id)
            {
                leases.remove(&self.scope);
            }
        }
        result
    }

    /// Work with the open ports, unless the lease ended in the meantime.
    async fn ports<T>(&self, work: impl FnOnce(&mut Ports) -> T) -> Result<T> {
        let mut leases = self.client.leases.lock().await;
        let claim = leases.get_mut(&self.scope);
        let claim = claim.filter(|claim| claim.operation_id == self.claim_id);
        let claim = claim.ok_or_else(|| Problem::local("not_found"))?;
        Ok(work(&mut claim.ports))
    }

    /// Open a port of the target on this computer. One that is open already
    /// stays as it is.
    pub(super) async fn open_port(
        &self,
        channel: Uuid,
        port: u16,
        wanted: Option<u16>,
    ) -> Result<Value> {
        let known = self.ports(|ports| {
            ports.open.retain(|_, open| !open.local.ended());
            let same = ports.open.get_mut(&port).filter(|open| {
                let local = open.local.address().port();
                open.channel == channel && wanted.is_none_or(|wanted| wanted == local)
            });
            if let Some(open) = same {
                return Ok(Err(open.describe(port)));
            }
            let old = ports.open.remove(&port);
            if ports.open.len() >= MAX_PORTS {
                return Err(Problem::local("port_limit"));
            }
            Ok(Ok((Arc::clone(&ports.connections), old)))
        });
        let (connections, old) = match known.await?? {
            Ok(new) => new,
            Err(open) => return Ok(open),
        };
        // The new one can ask for the same port here.
        if let Some(old) = old {
            old.local.close().await;
        }
        let target = TargetPortAddress {
            session: self.session.clone(),
            channel,
            port,
            connections,
        };
        let local = match LocalPort::open_target(target, wanted.unwrap_or(0)).await {
            Ok(local) => local,
            Err(LocalPortError::Listen(_)) => return Err(Problem::local("local_port_taken")),
            Err(LocalPortError::Refused(error)) => {
                let refused = Err(Problem::from_error(error, None));
                return self.evict_if_ended(refused, false).await;
            }
        };
        let mut open = OpenPort {
            channel,
            local,
            waiting: false,
        };
        let shown = open.describe(port);
        self.ports(|ports| ports.open.insert(port, open)).await?;
        Ok(shown)
    }

    pub(super) async fn advertisement(&self) -> Result<Value> {
        let result = self.session.get_capabilities().await;
        let result = result
            .map(body)
            .map_err(|error| Problem::from_error(error, None));
        self.evict_if_ended(result, false).await
    }

    /// `id` names a mutation. The API takes it for a lifecycle operation, and
    /// `mutation` for any other.
    pub(super) async fn invoke(
        &self,
        channel: Uuid,
        operation: &str,
        mutation: Option<u64>,
        arguments: Value,
        id: Option<Uuid>,
    ) -> Result<Value> {
        let call = self.session.invoke(CapabilityCall {
            channel,
            operation: operation.into(),
            mutation,
            arguments,
        });
        let call = match id {
            Some(id) => call.operation_id(id),
            None => call,
        };
        let result = call
            .await
            .map(body)
            .map_err(|error| Problem::from_error(error, id));
        self.evict_if_ended(result, operation.starts_with("lifecycle."))
            .await
    }

    /// Make calls on one connection that a simulator may take its time for.
    /// `id` names a change.
    async fn calls(&self, channel: Uuid, id: Option<Uuid>) -> Result<Calls> {
        let connection = self.session.connect().await;
        let connection = connection.map_err(|error| Problem::from_error(error, None))?;
        Ok(Calls {
            connection: connection.with_timeout(APP_TIMEOUT),
            channel,
            id,
        })
    }

    /// Like [`Self::invoke`], for what takes a device longer.
    pub(super) async fn invoke_slowly(
        &self,
        channel: Uuid,
        operation: &str,
        mutation: Option<u64>,
        arguments: Value,
        id: Option<Uuid>,
    ) -> Result<Value> {
        let result = async {
            let mut calls = self.calls(channel, id).await?;
            calls.make(operation, mutation, arguments).await
        };
        self.evict_if_ended(result.await, false).await
    }

    /// Bring an app to a simulator and install it.
    pub(super) async fn install(
        &self,
        channel: Uuid,
        first: u64,
        app: App,
        id: Uuid,
    ) -> Result<Value> {
        let to = json!({"path": app.name, "replace": true, "mode": 0o600});
        self.send(channel, first, app.source, to, true, id).await
    }

    /// Bring a file to the target.
    pub(super) async fn upload(
        &self,
        channel: Uuid,
        first: u64,
        source: Source,
        to: Value,
        id: Uuid,
    ) -> Result<Value> {
        self.send(channel, first, source, to, false, id).await
    }

    /// The parts of the file and the steps around them are changes with the
    /// numbers from `first` up to [`after_upload`].
    async fn send(
        &self,
        channel: Uuid,
        first: u64,
        source: Source,
        to: Value,
        install: bool,
        id: Uuid,
    ) -> Result<Value> {
        let last = after_upload(first, source.bytes, install) - 1;
        let result = async {
            let mut calls = self.calls(channel, Some(id)).await?;
            let mut begin = to.clone();
            begin["step"] = json!("begin");
            begin["manifest"] = json!({"bytes": source.bytes, "sha256": source.sha256});
            let begun = calls.make("files.upload", Some(first), begin).await?;
            let transfer = &begun["transfer"];
            let sent = async {
                let mut mutation = first;
                let mut parts = Parts::new(source);
                while let Some((offset, data)) = parts.next().await? {
                    mutation += 1;
                    let part = json!({"step": "chunk", "transfer": transfer, "offset": offset,
                        "data": STANDARD.encode(data)});
                    calls.make("files.upload", Some(mutation), part).await?;
                }
                let finish = json!({"step": "finish", "transfer": transfer});
                let finished = calls
                    .make("files.upload", Some(mutation + 1), finish)
                    .await?;
                if !install {
                    return Ok(finished);
                }
                let install = json!({"path": to["path"]});
                calls
                    .make("apps.install", Some(mutation + 2), install)
                    .await
            }
            .await;
            if sent.is_err() && calls.connection.is_usable() {
                let abort = json!({"step": "abort", "transfer": transfer});
                let _ = calls.make("files.upload", Some(last), abort).await;
            }
            sent
        };
        self.evict_if_ended(result.await, false).await
    }

    /// Bring a file from the target to this computer. This takes the numbers
    /// `first` and the one after it.
    pub(super) async fn download(
        &self,
        channel: Uuid,
        first: u64,
        path: &str,
        arrival: Arrival,
        id: Uuid,
    ) -> Result<Manifest> {
        let result = async {
            let mut calls = self.calls(channel, Some(id)).await?;
            let open = json!({"step": "open", "path": path});
            let opened = calls.make("files.download", Some(first), open).await?;
            let transfer = &opened["transfer"];
            let saved = save(&mut calls, &opened, arrival).await;
            if calls.connection.is_usable() {
                let close = json!({"step": "close", "transfer": transfer});
                let _ = calls.make("files.download", Some(first + 1), close).await;
            }
            saved
        };
        self.evict_if_ended(result.await, false).await
    }

    /// Stop a recording and bring it here.
    pub(super) async fn recording(
        &self,
        channel: Uuid,
        mutation: u64,
        id: Option<Uuid>,
        recording: u64,
        mut video: Video,
    ) -> Result<u64> {
        let result = async {
            let mut calls = self.calls(channel, id).await?;
            let stop = json!({"step": "stop", "recording": recording});
            let ready = calls.make("display.record", Some(mutation), stop).await?;
            let invalid = || Problem::local("invalid_api_response");
            let bytes = ready["manifest"]["bytes"].as_u64().ok_or_else(invalid)?;
            while video.bytes < bytes {
                let read = json!({"step": "read", "recording": recording,
                    "offset": video.bytes, "limit": PART_BYTES});
                let part = calls.make("display.record", None, read).await?;
                let data = part["data"].as_str().ok_or_else(invalid)?;
                let data = STANDARD.decode(data).map_err(|_| invalid())?;
                if data.is_empty() || part["offset"] != video.bytes {
                    return Err(invalid());
                }
                video.append(&data)?;
            }
            video.finish(ready["manifest"]["sha256"].as_str().ok_or_else(invalid)?)?;
            Ok(bytes)
        };
        self.evict_if_ended(result.await, false).await
    }

    pub(super) async fn inspect(&self, channel: Uuid, arguments: Value) -> Result<Value> {
        let call = CapabilityCall {
            channel,
            operation: "commands.inspect".into(),
            mutation: None,
            arguments,
        };
        let result = self.session.request(call).await;
        self.evict_if_ended(result.map_err(Problem::from_stream), false)
            .await
    }

    /// Output of a terminal from `cursor`, or an empty part when none comes in
    /// time. When the target no longer has that output, this is the oldest that
    /// it does have.
    pub(super) async fn terminal(
        &self,
        channel: Uuid,
        session: u64,
        cursor: u64,
        wait: Duration,
    ) -> Result<Value> {
        let reading = async {
            let mut calls = self.calls(channel, None).await?;
            loop {
                let read = attach(&mut calls, session, cursor).await;
                let output = match read {
                    Err(problem) if problem.code == "cursor_expired" => {
                        oldest(&mut calls, session, cursor).await?.ok_or(problem)?
                    }
                    read => read?,
                }["output"]
                    .take();
                if output["data"] != "" || output["eof"] != false {
                    return Ok(output);
                }
                tokio::time::sleep(OUTPUT_POLL).await;
            }
        };
        let nothing = json!({"offset": cursor, "eof": false, "data": ""});
        let result = tokio::time::timeout(wait, reading).await;
        self.evict_if_ended(result.unwrap_or(Ok(nothing)), false)
            .await
    }

    pub(super) async fn screenshot(&self, channel: Uuid, view: u64) -> Result<Vec<u8>> {
        let result = self.session.capture_display(channel, view).await;
        let result = result.map(|image| image.png).map_err(Problem::from_stream);
        self.evict_if_ended(result, false).await
    }
}

struct Calls {
    connection: CapabilityConnection,
    channel: Uuid,
    id: Option<Uuid>,
}

impl Calls {
    async fn make(
        &mut self,
        operation: &str,
        mutation: Option<u64>,
        arguments: Value,
    ) -> Result<Value> {
        let call = CapabilityCall {
            channel: self.channel,
            operation: operation.into(),
            mutation,
            arguments,
        };
        let changed = mutation.and(self.id);
        let answer = self.connection.call(call).await;
        answer.map_err(|error| Problem::from_error(error, changed))
    }
}

async fn attach(calls: &mut Calls, session: u64, cursor: u64) -> Result<Value> {
    let read = json!({"session": session, "cursor": cursor});
    calls.make("terminal.attach", None, read).await
}

/// The target tells where its output starts only to a reader who is at a place
/// that it has. This looks for one after `expired`.
async fn oldest(calls: &mut Calls, session: u64, expired: u64) -> Result<Option<Value>> {
    let (mut before, mut step) = (expired, 64 * 1024);
    for _ in 0..MAX_SEEKS {
        match attach(calls, session, before.saturating_add(step)).await {
            Ok(found) => {
                let earliest = found["earliest"].as_u64();
                let earliest = earliest.ok_or_else(|| Problem::local("invalid_api_response"))?;
                // More output can push it out again in the meantime.
                let first = attach(calls, session, earliest).await;
                return Ok(Some(first.unwrap_or(found)));
            }
            Err(problem) if problem.code == "cursor_expired" => {
                before = before.saturating_add(step);
                step = step.saturating_mul(2);
            }
            Err(problem) if problem.code == "invalid_request" && step > 1 => step /= 2,
            Err(problem) => return Err(problem),
        }
    }
    Ok(None)
}

/// What the target says about a file before it sends it.
#[derive(Deserialize)]
pub(super) struct Manifest {
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
struct Part {
    offset: u64,
    data: String,
}

/// Read an opened file part by part into its place on this computer.
async fn save(calls: &mut Calls, opened: &Value, mut arrival: Arrival) -> Result<Manifest> {
    let invalid = || Problem::local("invalid_api_response");
    let manifest = Manifest::deserialize(&opened["manifest"]).map_err(|_| invalid())?;
    if manifest.bytes > FILE_BYTES {
        return Err(Problem::local("limit_exceeded"));
    }
    let mut offset = 0;
    while offset < manifest.bytes {
        let read = json!({"step": "read", "transfer": opened["transfer"], "offset": offset,
            "limit": PART_BYTES});
        let part = calls.make("files.download", None, read).await?;
        let part = Part::deserialize(&part).map_err(|_| invalid())?;
        let data = STANDARD.decode(&part.data).map_err(|_| invalid())?;
        let count = data.len() as u64;
        if part.offset != offset || count == 0 || count > manifest.bytes - offset {
            return Err(invalid());
        }
        offset += count;
        arrival = blocking(move || arrival.write(&data).map(|()| arrival)).await?;
    }
    blocking(move || arrival.keep(&manifest.sha256).map(|()| manifest)).await
}

/// Work with a file without holding up other calls.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err(Problem::transport()))
}

/// The first number that is free once a file of this size is sent or refused:
/// one for each part, and one each to begin, finish and give up. An app also
/// takes one to install it.
pub(super) fn after_upload(first: u64, bytes: u64, install: bool) -> u64 {
    first + bytes.div_ceil(PART_BYTES) + 3 + u64::from(install)
}

/// The parts of a file in their order, read without blocking other calls.
struct Parts {
    file: Arc<Mutex<File>>,
    offset: u64,
    bytes: u64,
}

impl Parts {
    fn new(source: Source) -> Self {
        Self {
            file: Arc::new(Mutex::new(source.file)),
            offset: 0,
            bytes: source.bytes,
        }
    }

    async fn next(&mut self) -> Result<Option<(u64, Vec<u8>)>> {
        let count = (self.bytes - self.offset).min(PART_BYTES);
        if count == 0 {
            return Ok(None);
        }
        let file = Arc::clone(&self.file);
        let read = tokio::task::spawn_blocking(move || {
            let mut part = vec![0; count as usize];
            file.blocking_lock().read_exact(&mut part).map(|()| part)
        });
        // It has become shorter since it was measured.
        let changed = |_| Problem::local("file_not_readable");
        let part = read.await.map_err(|_| Problem::transport())?;
        let offset = self.offset;
        self.offset += count;
        Ok(Some((offset, part.map_err(changed)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::ErrorCode;
    use canaveral_sdk::{ApiError, ApiOrigin, InvalidResponseError};

    /// A client that holds the key of one lease, claimed at version 5.
    fn holding(scope: (Uuid, Uuid), claim_id: Uuid) -> (Client, CapabilitySession) {
        let origin = ApiOrigin::new("http://127.0.0.1:1".parse().unwrap()).unwrap();
        let options = ClientOptions::new(origin, Credentials::anonymous());
        let api = CanaveralClient::new(options).unwrap();
        let id = Uuid::nil();
        let session = api.capability_session(id, id, id, id, Credentials::anonymous());
        let client = Client {
            api,
            organisation: id,
            project: id,
            leases: Mutex::new(HashMap::from([(
                scope,
                Claim {
                    operation_id: claim_id,
                    generation: 1,
                    version: 5,
                    session: Some(session.clone()),
                    ports: Ports::default(),
                },
            )])),
        };
        (client, session)
    }

    #[tokio::test]
    async fn mcp_drops_the_key_of_a_paused_lease_but_never_a_newer_one() {
        let scope = (Uuid::new_v4(), Uuid::new_v4());
        let (client, _) = holding(scope, Uuid::new_v4());
        let holds = |state: &'static str, version: u64| {
            let state = json!({"state": state, "generation": 1, "version": version});
            let client = &client;
            async move {
                client.forget_ended(scope.0, &state).await;
                client.leases.lock().await.contains_key(&scope)
            }
        };
        assert!(holds("ready", 7).await);
        // An answer from before the claim, such as that of a late retry.
        assert!(holds("resuming", 4).await);
        assert!(!holds("paused", 6).await);
    }

    #[tokio::test]
    async fn mcp_capability_lease_ended_evicts_except_during_lifecycle_notice() {
        let scope = (Uuid::new_v4(), Uuid::new_v4());
        let claim_id = Uuid::new_v4();
        let (client, session) = holding(scope, claim_id);
        let target = Target {
            client: &client,
            scope,
            claim_id,
            session,
        };
        // The API returns this same code for lifecycle calls during an active
        // preemption notice and for other capabilities when a lease has ended.
        let ended = Problem::local(ErrorCode::CapabilityLeaseEnded.as_str());
        for lifecycle in [true, false] {
            let result = target
                .evict_if_ended::<()>(Err(ended.clone()), lifecycle)
                .await;
            assert_eq!(result.unwrap_err().code, ended.code);
            assert_eq!(client.leases.lock().await.contains_key(&scope), lifecycle);
        }
    }

    #[test]
    fn mcp_preserves_stable_api_errors() {
        let operation = Uuid::from_u128(1);
        // Every code with every status that a refusal can carry.
        let statuses = [
            400, 401, 403, 404, 408, 409, 410, 412, 428, 429, 500, 502, 503,
        ];
        for (code, status) in ErrorCode::KNOWN
            .iter()
            .flat_map(|code| statuses.map(|status| (code, status)))
        {
            let error = || {
                Error::Api(Box::new(ApiError {
                    status,
                    problem: canaveral_sdk::Problem {
                        code: code.clone(),
                        title: None,
                        field: None,
                        detail: Some("arbitrary remote details".into()),
                    },
                    retry_after: Some("2".into()),
                    version: None,
                    leader: None,
                }))
            };
            let refusal = Problem::from_error(error(), None);
            assert_eq!(refusal.code, code.as_str());
            assert_eq!(refusal.status, Some(status));
            assert_eq!(refusal.retry_after, Some(2));

            let refusal = Problem::from_error(error(), Some(operation));
            // A host key change stops an SSH call before it authenticates.
            let definite = *code == ErrorCode::SshHostKeyChanged;
            if matches!(status, 408 | 500..=599) && !definite {
                assert_eq!(refusal.code, "outcome_unknown");
                assert_eq!(refusal.api_code.as_deref(), Some(code.as_str()));
                assert_eq!(refusal.retry_after, None);
            } else {
                assert_eq!(refusal.code, code.as_str());
            }
            assert_eq!(refusal.operation_id, Some(operation));
        }
    }

    #[tokio::test]
    async fn mcp_reports_a_stream_that_breaks_the_contract() {
        use canaveral_sdk::testing::{FakeApi, FakeResponse};
        let fake = FakeApi::new();
        let id = Uuid::from_u128(1);
        let session = fake
            .client()
            .capability_session(id, id, id, id, Credentials::anonymous());
        let inspect = || CapabilityCall {
            channel: id,
            operation: "commands.inspect".into(),
            mutation: None,
            arguments: json!({"handle": "h"}),
        };
        // A binary first message after a valid upgrade, and an HTTP answer
        // instead of an upgrade: the API broke its contract either way, and
        // repeating the call would not help.
        let server = fake.accept("streamCapabilities");
        server.send_binary(vec![1, 2, 3]);
        let binary = session.request(inspect()).await.unwrap_err();
        assert_eq!(Problem::from_stream(binary).code, "invalid_api_response");
        fake.reply("streamCapabilities", FakeResponse::new(200, json!("{")));
        let plain = session.request(inspect()).await.unwrap_err();
        assert_eq!(Problem::from_stream(plain).code, "invalid_api_response");
    }

    #[test]
    fn mcp_reports_unreadable_answers() {
        let operation = Some(Uuid::from_u128(1));
        let invalid = |status| {
            Error::InvalidResponse(InvalidResponseError {
                status,
                retry_after: Some("3".into()),
            })
        };
        let too_large = || Error::ResponseTooLarge { limit: 1 };
        let closed = || Error::Closed { code: Some(1000) };
        for (problem, code, api_code, status) in [
            (
                Problem::from_error(invalid(502), None),
                "api_error",
                None,
                Some(502),
            ),
            (
                Problem::from_error(invalid(502), operation),
                "outcome_unknown",
                Some("api_error"),
                Some(502),
            ),
            (
                Problem::from_error(invalid(504), operation),
                "outcome_unknown",
                Some("api_error"),
                Some(504),
            ),
            (
                Problem::from_error(invalid(200), None),
                "transport_unavailable",
                None,
                None,
            ),
            (
                Problem::from_error(invalid(200), operation),
                "outcome_unknown",
                None,
                None,
            ),
            (
                Problem::from_error(too_large(), None),
                "result_limit_exceeded",
                None,
                None,
            ),
            (
                Problem::from_error(too_large(), operation),
                "outcome_unknown",
                None,
                None,
            ),
            (
                Problem::from_stream(invalid(101)),
                "invalid_api_response",
                None,
                None,
            ),
            (
                Problem::from_stream(invalid(502)),
                "api_error",
                None,
                Some(502),
            ),
            (
                Problem::from_stream(too_large()),
                "result_limit_exceeded",
                None,
                None,
            ),
            (
                Problem::from_stream(Error::IntegrityMismatch),
                "integrity_mismatch",
                None,
                None,
            ),
            (
                Problem::from_stream(closed()),
                "transport_unavailable",
                None,
                None,
            ),
        ] {
            assert_eq!(problem.code, code);
            assert_eq!(problem.api_code.as_deref(), api_code, "{code}");
            assert_eq!(problem.status, status, "{code}");
        }
    }

    #[test]
    fn mcp_redacts_credential_shaped_output() {
        let mut reply = json!({"id":"cnv_key_example","result":{
            "cnv_lease_example":"before cnv_lease_example after cnv_session_example"
        }});
        redact(&mut reply);
        assert_eq!(
            reply,
            json!({"id":"[redacted]","result":{
                "[redacted]":"before [redacted] after [redacted]"
            }})
        );
    }

    #[test]
    fn mcp_redacts_dense_markers_in_one_pass() {
        let input = "cnv_key_ ".repeat(MAX_API_BYTES / 9);
        let start = std::time::Instant::now();
        assert_eq!(redact_text(&input), "[redacted] ".repeat(MAX_API_BYTES / 9));
        assert!(start.elapsed() < Duration::from_secs(2));

        assert_eq!(
            redact_text("βcnv_session_a-cnv_lease_b_cnv_key_c-cnv_session_d😃cnv_key_"),
            "β[redacted][redacted][redacted]😃[redacted]"
        );
    }
}
