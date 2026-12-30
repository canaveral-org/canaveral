//! connectService: one WebSocket carries one TCP connection from a person's
//! own device to one healthy copy of a service. `client_stream` has the way
//! to the copy. openVmScreen and openVmSsh do the same for the screen and the
//! SSH server of a virtual machine.
//!
//! Access, the choice of a copy and the connection to it all come before the
//! upgrade, so a refusal is a plain HTTP problem. Afterwards the same read
//! runs again on every committed change and every second, and the first
//! refusal ends the connection.

use crate::{
    api::*,
    client_stream::{Admitted, Offer, OpenFailure, Relay, Tunnel},
    transport::ConnectionPermit,
    watch::{check_host, stopped},
};
use axum::{
    body::Bytes,
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        FromRequestParts,
    },
    http::request::Parts,
};
use futures_util::{
    stream::{SplitSink, SplitStream},
    SinkExt, StreamExt,
};
use serde::Serialize;
use std::{
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    time::{timeout, timeout_at, Instant},
};

const SUBPROTOCOL: &str = "canaveral.connect.v1";
const DEVICE_PROTOCOL: &str = "canaveral.connect.device.v1";
/// The most bytes in one binary frame, as for a lease's network streams.
const CHUNK: usize = canaveral_capability::CHUNK_BYTES;
/// How much the caller may send before the copy has taken it.
const WINDOW: usize = 8 * CHUNK;
/// How long finding a copy that accepts the connection may take.
const OPEN_LIMIT: Duration = Duration::from_secs(9);
/// How many copies are tried. Nothing was sent yet, so another one is safe.
const ATTEMPTS: usize = 3;
/// How often access and the copy's health are read again without a change.
const RECHECK: Duration = Duration::from_secs(1);
/// The shortest time between two such reads.
const RECHECK_PAUSE: Duration = Duration::from_millis(100);
/// How long the connection may go on while the store cannot answer.
const BLIND_LIMIT: Duration = Duration::from_secs(5);
/// How long the caller may send nothing at all, not even a pong, while it may
/// still have data to read. A program that pauses its download also stops
/// answering pings for a while.
const SILENCE_LIMIT: Duration = Duration::from_secs(300);
/// How many pings a caller that has read everything may leave unanswered.
const MISSED_PINGS: u32 = 3;
/// How long the last frames may take.
const CLOSE_LIMIT: Duration = Duration::from_secs(5);

/// What the caller asked for and how to ask for it again.
#[derive(Clone)]
struct Wanted {
    actor: Actor,
    object: Object,
    way: Way,
    device: Option<ClientDeviceProof>,
}

#[derive(Clone)]
enum Way {
    Port(String),
    Vm(VmDoor),
}

impl Wanted {
    async fn target<S: Store>(&self, state: &State<S>) -> Result<(ClientTarget, bool), ErrorCode> {
        let object = self.object;
        let kind = match &self.way {
            Way::Port(port) => match self.device {
                Some(proof) => QueryKind::ClientDeviceTarget {
                    object,
                    port: port.clone(),
                    proof,
                },
                None => QueryKind::ClientTarget {
                    object,
                    port: port.clone(),
                },
            },
            Way::Vm(door) => QueryKind::VmTarget {
                object,
                door: *door,
            },
        };
        match state.read(self.actor, kind).await {
            Ok(Versioned {
                value: View::ClientTarget(target),
                ..
            }) => Ok((target, false)),
            Ok(Versioned {
                value: View::ClientDeviceTarget { target, use_due },
                ..
            }) => Ok((target, use_due)),
            Ok(_) => Err(ErrorCode::Internal),
            Err(error) => Err(error.0),
        }
    }
}

fn device_proof(parts: &Parts) -> ApiResult<ClientDeviceProof> {
    let bad = ErrorCode::ClientDeviceRevoked;
    let header = auth::single_header(&parts.headers, "canaveral-client-device", bad)?
        .ok_or(ErrorCode::ClientDeviceRequired)?;
    let (id, token) = header.split_once(' ').ok_or(bad)?;
    Ok(ClientDeviceProof {
        id: Uuid::parse_str(id).map_err(|_| bad)?,
        verifier: auth::token_verifier(CredentialKind::ClientDevice, token, bad)?,
    })
}

pub(in crate::api) async fn upgrade<S: Store + 'static>(
    state: Arc<State<S>>,
    endpoint: Endpoint,
    mut parts: Parts,
) -> ApiResult<Response> {
    auth::origin(
        &parts.headers,
        &state.config.origin,
        auth::browser_cookie(&parts.headers),
    )?;
    check_host(&parts, &state.config.origin, state.config.secure)?;
    let credentials = auth::authenticate(&parts.headers)?;
    state
        .unknown_callers
        .require(&state, source(&parts.extensions), credentials.actor)
        .await?;
    let Path(ids) = Path::<Ids>::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let mut wanted = Wanted {
        actor: credentials.actor,
        device: None,
        object: endpoint.object(&ids)?,
        way: match endpoint {
            Endpoint::VmConnection(door) => Way::Vm(door),
            _ => Way::Port(ids.port_name.ok_or(ErrorCode::InvalidRequest)?),
        },
    };
    if endpoint == Endpoint::ServiceConnection && matches!(credentials.actor, Actor::Session(_)) {
        match device_proof(&parts) {
            Ok(proof) => wanted.device = Some(proof),
            Err(error) => {
                // A missing or malformed proof does not supersede session and
                // service authorization, including hidden versus missing.
                wanted.target(&state).await?;
                return Err(error);
            }
        }
    }
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ErrorCode::UpgradeRequired)?;
    let protocol = if wanted.device.is_some() {
        DEVICE_PROTOCOL
    } else {
        SUBPROTOCOL
    };
    if !ws.requested_protocols().any(|value| value == protocol) {
        return Err(ErrorCode::UpgradeRequired.into());
    }
    let probe = if matches!(wanted.way, Way::Port(_)) {
        match auth::single_header(
            &parts.headers,
            "canaveral-connect-probe",
            ErrorCode::InvalidRequest,
        )? {
            Some("1") => true,
            None => false,
            Some(_) => return Err(ErrorCode::InvalidRequest.into()),
        }
    } else {
        false
    };
    let changes = state.config.change_signal.subscribe();
    let (target, use_due) = wanted.target(&state).await?;
    let admitted = state
        .client_connections
        .admit(target.principal, wanted.object)
        .ok_or(ErrorCode::ClientConnectionLimit)?;
    let history = if let Way::Port(port) = &wanted.way {
        let journal = state
            .diagnostics
            .as_ref()
            .and_then(|local| local.client_history.clone())
            .ok_or(ErrorCode::ClientHistoryUnavailable)?;
        let row = ClientHistoryRow {
            id: Uuid::new_v4(),
            project: wanted
                .object
                .collection
                .project()
                .ok_or(ErrorCode::Internal)?,
            principal: match target.principal {
                ClientPrincipal::Account(id) => ClientHistoryPrincipal::Account(id),
                ClientPrincipal::ProjectKey(id) => ClientHistoryPrincipal::ProjectKey(id),
            },
            device_id: wanted.device.map(|device| device.id),
            service_id: wanted.object.id,
            port: port.clone(),
            started_at: now(),
            ended_at: None,
            bytes_from_client: 0,
            bytes_to_client: 0,
            end_reason: None,
            attempts: None,
        };
        journal
            .check_admission(&row)
            .map_err(|_| ErrorCode::ClientHistoryUnavailable)?;
        Some((journal, row))
    } else {
        None
    };
    let relay = state.diagnostics.as_ref().and_then(|d| d.clients.clone());
    let (work, tunnel) =
        match open(relay.as_deref(), state.client_connections.turn(), &target).await {
            Ok(stream) => stream,
            Err(error) => {
                if let Some((journal, row)) = history.filter(|_| !probe) {
                    journal.refuse(row, error.code()).await;
                }
                return Err(error.into());
            }
        };
    if probe {
        // The relay established the backend connection. No application frames
        // travel on a preflight socket, and no stream is handed to the caller.
        drop(tunnel);
        return Ok(ws
            .protocols([protocol])
            .on_upgrade(|mut socket| async move {
                let _ = socket.send(text(&Event::Open)).await;
                let _ = socket.close().await;
            }));
    }
    if let Some(proof) = wanted.device.filter(|_| use_due) {
        state
            .propose(CommandV2 {
                actor: credentials.actor,
                at: now(),
                operation: None,
                if_match: None,
                mutation: Mutation::UseClientDevice { proof },
            })
            .await?;
    }
    let history = if let Some((journal, row)) = history {
        Some(
            journal
                .admit(row)
                .await
                .map_err(|_| ErrorCode::ClientHistoryUnavailable)?,
        )
    } else {
        None
    };
    let connection = parts.extensions.remove::<Arc<ConnectionPermit>>();
    let record = Record {
        principal: target.principal,
        object: wanted.object,
        door: target.door,
        work,
        started: Instant::now(),
        counts: Arc::default(),
    };
    record.opened();
    Ok(ws
        .protocols([protocol])
        .max_message_size(CHUNK)
        .max_frame_size(CHUNK)
        .write_buffer_size(0)
        .max_write_buffer_size(4 * CHUNK)
        .on_upgrade(move |socket| async move {
            let _connection = connection;
            let counts = Arc::clone(&record.counts);
            let end = carry(
                &state, socket, tunnel, &wanted, work, changes, admitted, &counts,
            )
            .await;
            if let Some(history) = history {
                history
                    .finish(
                        counts.from_client.load(Ordering::Relaxed),
                        counts.to_client.load(Ordering::Relaxed),
                        end.err().map_or("completed", ErrorCode::code),
                    )
                    .await;
            }
            record.closed(end);
        }))
}

/// Connects to one of the copies. Each call starts with the next one, so
/// connections spread over the copies.
async fn open(
    relay: Option<&Relay>,
    turn: usize,
    target: &ClientTarget,
) -> Result<(PermanentWork, Tunnel), ErrorCode> {
    let copies = &target.copies;
    if copies.is_empty() {
        return Err(ErrorCode::ClientNoHealthyCopy);
    }
    let relay = relay.ok_or(ErrorCode::ClientHostUnreachable)?;
    let deadline = Instant::now() + OPEN_LIMIT;
    let first = turn % copies.len();
    let mut silent = Vec::new();
    let mut attempts = 0;
    let mut worst: Option<(u8, ErrorCode)> = None;
    for work in copies[first..].iter().chain(&copies[..first]).copied() {
        // A host that did not answer does not answer for its next copy.
        if attempts == ATTEMPTS || silent.contains(&work.node()) {
            continue;
        }
        attempts += 1;
        let offer = Offer {
            work,
            door: target.door,
        };
        let failure = match timeout_at(deadline, relay.open(offer)).await {
            Ok(Ok(tunnel)) => return Ok((work, tunnel)),
            Ok(Err(failure)) => failure,
            Err(_) => OpenFailure::Unreachable,
        };
        if failure == OpenFailure::Unreachable {
            silent.push(work.node());
        }
        // Report what says most about the service itself.
        let told = match failure {
            OpenFailure::Gone => (0, ErrorCode::ClientNoHealthyCopy),
            OpenFailure::Unreachable => (1, ErrorCode::ClientHostUnreachable),
            OpenFailure::Busy => (2, ErrorCode::ClientConnectionLimit),
            OpenFailure::Refused => (3, ErrorCode::ClientConnectionRefused),
        };
        if worst.is_none_or(|worst| told.0 > worst.0) {
            worst = Some(told);
        }
    }
    Err(worst.map_or(ErrorCode::ClientNoHealthyCopy, |(_, code)| code))
}

#[derive(Default)]
struct Counts {
    from_client: AtomicU64,
    to_client: AtomicU64,
}

/// The connection's lines in this node's log.
struct Record {
    principal: ClientPrincipal,
    object: Object,
    door: ClientDoor,
    work: PermanentWork,
    started: Instant,
    counts: Arc<Counts>,
}

impl Record {
    fn opened(&self) {
        let (kind, principal) = self.principal();
        tracing::info!(
            condition = "client_connection_opened",
            principal_kind = kind,
            %principal,
            kind = self.kind(),
            resource = %self.object.id,
            door = ?self.door,
            replica = self.work.replica,
            permit = self.work.permit.id,
            node = %self.work.node().node_id,
            "client connected"
        );
    }

    fn kind(&self) -> &'static str {
        match self.object.collection {
            Collection::Permanent {
                resource_kind: PermanentKind::Vm,
                ..
            } => "vm",
            _ => "service",
        }
    }

    fn principal(&self) -> (&'static str, Uuid) {
        match self.principal {
            ClientPrincipal::Account(id) => ("account", id),
            ClientPrincipal::ProjectKey(id) => ("project_key", id),
        }
    }

    fn closed(self, end: Result<(), ErrorCode>) {
        let (kind, principal) = self.principal();
        tracing::info!(
            condition = "client_connection_closed",
            principal_kind = kind,
            %principal,
            kind = self.kind(),
            resource = %self.object.id,
            door = ?self.door,
            replica = self.work.replica,
            permit = self.work.permit.id,
            milliseconds = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            from_client = self.counts.from_client.load(Ordering::Relaxed),
            to_client = self.counts.to_client.load(Ordering::Relaxed),
            cause = end.err().map(ErrorCode::code),
            "client connection ended"
        );
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Open,
    Credit { bytes: usize },
    HalfClose,
    Close,
    Problem { problem: Problem },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    HalfClose,
    Close,
}

fn close_code(error: ErrorCode) -> u16 {
    match error {
        ErrorCode::InvalidRequest | ErrorCode::CapabilityLimitExceeded => 4400,
        ErrorCode::Unauthenticated
        | ErrorCode::InvalidCredentials
        | ErrorCode::ClientDeviceSignIn
        | ErrorCode::ClientDeviceRevoked => 4401,
        ErrorCode::Forbidden | ErrorCode::ClientPortClosed => 4403,
        ErrorCode::NotFound => 4404,
        _ => 1013,
    }
}

/// Carries the connection until one side ends it or the caller may no longer
/// have it.
#[allow(clippy::too_many_arguments)]
async fn carry<S: Store>(
    state: &State<S>,
    socket: WebSocket,
    tunnel: Tunnel,
    wanted: &Wanted,
    work: PermanentWork,
    changes: watch::Receiver<()>,
    admitted: Admitted,
    counts: &Counts,
) -> Result<(), ErrorCode> {
    let (mut sink, mut source) = socket.split();
    let ping = state.config.limits.watch_ping_interval;
    let end = async {
        // The upgrade took a moment, so look once more before any byte.
        check(state, wanted, work, Instant::now() + BLIND_LIMIT).await?;
        tokio::select! {
            biased;
            error = monitor(state, wanted, work, changes) => Err(error),
            () = stopped(state.shutdown.clone()) => Err(ErrorCode::Unavailable),
            end = transfer(&mut source, &mut sink, tunnel, &admitted, counts, ping) => end,
        }
    }
    .await;
    // Free the caller's place before the goodbye, which can take a while.
    drop(admitted);
    let goodbye = async {
        let (event, code, reason) = match end {
            Ok(()) => (Event::Close, 1000, ""),
            Err(error) => {
                let problem = error.into();
                (Event::Problem { problem }, close_code(error), error.code())
            }
        };
        sink.send(text(&event)).await?;
        let close = CloseFrame {
            code,
            reason: reason.into(),
        };
        sink.send(Message::Close(Some(close))).await?;
        // A caller that is still sending would otherwise see a reset instead
        // of the reason.
        while let Some(Ok(_)) = source.next().await {}
        Ok::<_, axum::Error>(())
    };
    let _ = timeout(CLOSE_LIMIT, goodbye).await;
    end
}

fn text(event: &Event) -> Message {
    let text = serde_json::to_string(event).expect("a client connection event is JSON");
    Message::Text(text.into())
}

/// Whether the caller may still have this connection to this copy. A store
/// that does not answer before `deadline` is unavailable.
async fn check<S: Store>(
    state: &State<S>,
    wanted: &Wanted,
    work: PermanentWork,
    deadline: Instant,
) -> Result<(), ErrorCode> {
    let deadline = deadline.min(Instant::now() + BLIND_LIMIT / 2);
    let (target, _) = timeout_at(deadline, wanted.target(state))
        .await
        .map_err(|_| ErrorCode::Unavailable)??;
    if target.copies.contains(&work) {
        Ok(())
    } else {
        Err(ErrorCode::ClientCopyLost)
    }
}

/// Resolves with the reason once the connection has to end.
async fn monitor<S: Store>(
    state: &State<S>,
    wanted: &Wanted,
    work: PermanentWork,
    mut changes: watch::Receiver<()>,
) -> ErrorCode {
    let mut confirmed = Instant::now();
    loop {
        tokio::time::sleep(RECHECK_PAUSE).await;
        // Without a change the clock alone can end a session or readiness.
        let blind = confirmed + BLIND_LIMIT;
        let next = blind.min(Instant::now() + RECHECK);
        if let Ok(Err(_)) = timeout_at(next, changes.changed()).await {
            return ErrorCode::Unavailable;
        }
        let asked = Instant::now();
        match check(state, wanted, work, blind).await {
            Ok(()) => confirmed = asked,
            Err(
                error @ (ErrorCode::Unavailable
                | ErrorCode::ServiceClockUnavailable
                | ErrorCode::Internal),
            ) => {
                if Instant::now() >= blind {
                    return error;
                }
            }
            Err(error) => return error,
        }
    }
}

/// Whether the caller has read all data. It answers pings in the order of the
/// frames, so the answer to a ping confirms everything sent before it.
#[derive(Default)]
struct Reading {
    pings: AtomicU64,
    /// The first ping after the last data.
    needed: AtomicU64,
    answered: AtomicU64,
}

impl Reading {
    fn data(&self) {
        let next = self.pings.load(Ordering::Relaxed) + 1;
        self.needed.store(next, Ordering::Relaxed);
    }

    fn ping(&self) -> Message {
        let number = self.pings.fetch_add(1, Ordering::Relaxed) + 1;
        Message::Ping(Bytes::copy_from_slice(&number.to_be_bytes()))
    }

    fn pong(&self, answer: &[u8]) {
        if let Ok(number) = answer.try_into() {
            self.answered
                .fetch_max(u64::from_be_bytes(number), Ordering::Relaxed);
        }
    }

    fn done(&self) -> bool {
        self.answered.load(Ordering::Relaxed) >= self.needed.load(Ordering::Relaxed)
    }
}

/// What goes to the caller, in order.
enum Outgoing {
    Data(Vec<u8>),
    Credit(usize),
    HalfClose,
}

async fn transfer(
    source: &mut SplitStream<WebSocket>,
    sink: &mut SplitSink<WebSocket, Message>,
    tunnel: Tunnel,
    admitted: &Admitted,
    counts: &Counts,
    ping: Duration,
) -> Result<(), ErrorCode> {
    let (mut read, mut write) = tokio::io::split(tunnel);
    let (outgoing, mut queued) = mpsc::channel(1);
    let (chunks, mut waiting) = mpsc::unbounded_channel::<Bytes>();
    // What the caller may still send, so `chunks` never holds more.
    let credit = AtomicUsize::new(WINDOW);
    let lost = |_| ErrorCode::ClientCopyLost;
    let reading = Reading::default();

    // Everything the caller sends. Its end is the end of the connection.
    let receive = async {
        let mut chunks = Some(chunks);
        loop {
            let heard = Instant::now();
            let patience = SILENCE_LIMIT.min(ping.saturating_mul(MISSED_PINGS));
            let mut frame = timeout(patience, source.next()).await;
            if frame.is_err() && !reading.done() {
                frame = timeout_at(heard + SILENCE_LIMIT, source.next()).await;
            }
            // A silent caller is gone, and its place is for someone else.
            let Ok(frame) = frame else {
                return Ok(());
            };
            match frame {
                Some(Ok(Message::Binary(data))) => {
                    let chunks = chunks.as_ref().ok_or(ErrorCode::InvalidRequest)?;
                    let bytes = data.len();
                    if bytes == 0 || bytes > credit.load(Ordering::Relaxed) {
                        return Err(ErrorCode::CapabilityLimitExceeded);
                    }
                    credit.fetch_sub(bytes, Ordering::Relaxed);
                    let _ = chunks.send(data);
                }
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(Control::HalfClose) => chunks = None,
                    Ok(Control::Close) => return Ok(()),
                    Err(_) => return Err(ErrorCode::InvalidRequest),
                },
                Some(Ok(Message::Pong(answer))) => reading.pong(&answer),
                Some(Ok(Message::Ping(_))) => {}
                _ => return Ok(()),
            }
        }
    };
    let credits = outgoing.clone();
    let to_copy = async {
        // Moved in, so that it closes when this direction is done.
        let credits = credits;
        while let Some(chunk) = waiting.recv().await {
            let bytes = chunk.len();
            admitted.pace(bytes).await;
            write.write_all(&chunk).await.map_err(lost)?;
            write.flush().await.map_err(lost)?;
            counts
                .from_client
                .fetch_add(bytes as u64, Ordering::Relaxed);
            credit.fetch_add(bytes, Ordering::Relaxed);
            let _ = credits.send(Outgoing::Credit(bytes)).await;
        }
        write.shutdown().await.map_err(lost)
    };
    let from_copy = async {
        let outgoing = outgoing;
        loop {
            let mut data = vec![0; CHUNK];
            let bytes = read.read(&mut data).await.map_err(lost)?;
            if bytes == 0 {
                let _ = outgoing.send(Outgoing::HalfClose).await;
                return Ok(());
            }
            data.truncate(bytes);
            admitted.pace(bytes).await;
            let _ = outgoing.send(Outgoing::Data(data)).await;
        }
    };
    // Ends once both directions have.
    let emit = async {
        let gone = |_| ErrorCode::ClientCopyLost;
        sink.send(text(&Event::Open)).await.map_err(gone)?;
        for _ in 0..WINDOW / CHUNK {
            let event = Event::Credit { bytes: CHUNK };
            sink.send(text(&event)).await.map_err(gone)?;
        }
        let mut ping = tokio::time::interval_at(Instant::now() + ping, ping);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                next = queued.recv() => match next {
                    Some(Outgoing::Data(data)) => {
                        counts.to_client.fetch_add(data.len() as u64, Ordering::Relaxed);
                        reading.data();
                        Message::Binary(data.into())
                    }
                    Some(Outgoing::Credit(bytes)) => text(&Event::Credit { bytes }),
                    Some(Outgoing::HalfClose) => text(&Event::HalfClose),
                    None => return Ok(()),
                },
                _ = ping.tick() => reading.ping(),
            };
            sink.send(message).await.map_err(gone)?;
        }
    };
    tokio::select! {
        end = receive => end,
        end = async { tokio::try_join!(to_copy, from_copy, emit) } => end.map(drop),
    }
}

#[cfg(test)]
mod tests;
