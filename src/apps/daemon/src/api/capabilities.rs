use super::{Binding, Endpoint, Ids, State, bounded_bytes, required};
use crate::{
    ApiResult, CapabilityCall,
    access::{self as host, TargetGrant, TargetKey, contract_error},
    auth,
    transport::ConnectionPermit,
};
use axum::{
    Json,
    body::Body,
    extract::{
        FromRequestParts, Path, Request,
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, header, request::Parts},
    response::{IntoResponse, Response},
};
use canaveral_agent_protocol::MAX_FRAME_BYTES;
use canaveral_api::OperationId;
use canaveral_capability::Operation;
use canaveral_domain::{CredentialKind, ErrorCode, LeaseScope, Problem, Store, Verifier};
use serde::Serialize;
use serde_json::{Value, json};
use std::future::Future;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

const MAX_CAPABILITY_SOCKETS_PER_ORGANISATION: usize = 16;
const MAX_CAPABILITY_NETWORK_SOCKETS_PER_ORGANISATION: usize = 32;
/// Sockets for files, commands, terminals and the display.
const CALL_SOCKETS: SocketLimits = SocketLimits {
    total: 32,
    organisation: MAX_CAPABILITY_SOCKETS_PER_ORGANISATION,
    lease: 4,
};
/// Sockets that each carry one TCP connection. They have places of their own,
/// so that a website in a browser cannot take those of other work. The guest
/// agent has 16 streams for a target, and four of them stay free. An
/// organisation gets half of the connections that the API accepts from one
/// address by default.
const NETWORK_SOCKETS: SocketLimits = SocketLimits {
    total: 128,
    organisation: MAX_CAPABILITY_NETWORK_SOCKETS_PER_ORGANISATION,
    lease: 12,
};
const SOCKET_TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const SOCKET_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const SUBPROTOCOL: &str = "canaveral.capability.v1";

/// Access's public operations on a lease's capabilities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AccessOperation {
    /// getCapabilities: the target's advertisement.
    Advertisement,
    /// invokeCapability: one bounded operation.
    Invoke,
    /// streamCapabilities: the WebSocket for streaming operations.
    Stream,
}

pub(super) const BINDINGS: &[Binding] = &[
    (
        OperationId::GetCapabilities,
        Endpoint::Access(AccessOperation::Advertisement),
    ),
    (
        OperationId::InvokeCapability,
        Endpoint::Access(AccessOperation::Invoke),
    ),
    (
        OperationId::StreamCapabilities,
        Endpoint::Access(AccessOperation::Stream),
    ),
];

/// The lease routes: Access's three operations and Identity's lease key
/// claim, which share the lease path prelude.
pub(super) async fn dispatch<S: Store + 'static>(
    state: Arc<State<S>>,
    endpoint: Endpoint,
    mut parts: Parts,
    body: Body,
) -> ApiResult<Response> {
    let lease = async {
        let (scope, ids) = lease_path(&state, &mut parts).await?;
        if matches!(endpoint, Endpoint::LeaseKey) {
            return super::identity::issue_lease_key(&state, parts, body, scope).await;
        }
        let Endpoint::Access(operation) = endpoint else {
            return Err(ErrorCode::Internal.into());
        };
        let grant = lease_grant(&state, &parts, scope).await?;
        match operation {
            AccessOperation::Advertisement => advertisement(&state, grant).await,
            AccessOperation::Invoke => {
                let operation = ids.capability_operation.ok_or(ErrorCode::InvalidRequest)?;
                invoke_operation(&state, grant, operation, parts, body).await
            }
            AccessOperation::Stream => upgrade(state, parts, grant).await,
        }
    };
    let response: ApiResult<Response> = lease.await;
    if let Err(error) = &response {
        tracing::info!(code = error.0.code(), "capability access refused");
    }
    response
}

/// The shared lease prelude: the lease path, where any failure is NotFound,
/// then the Origin check.
async fn lease_path<S: Store>(state: &State<S>, parts: &mut Parts) -> ApiResult<(LeaseScope, Ids)> {
    let Path(ids) = Path::<Ids>::from_request_parts(parts, state)
        .await
        .map_err(|_| ErrorCode::NotFound)?;
    let scope = LeaseScope {
        project: ids.project().map_err(|_| ErrorCode::NotFound)?,
        request_id: required(ids.request_id).map_err(|_| ErrorCode::NotFound)?,
        lease_id: required(ids.lease_id).map_err(|_| ErrorCode::NotFound)?,
    };
    auth::origin(&parts.headers, &state.config.origin, false)?;
    Ok((scope, ids))
}

/// Access's grant for a lease: the lease key bearer, then the target
/// authority's decision.
async fn lease_grant<S: Store>(
    state: &State<S>,
    parts: &Parts,
    scope: LeaseScope,
) -> ApiResult<TargetGrant> {
    let verifier = bearer(&parts.headers)?;
    let lookup = state
        .unknown_callers
        .count(super::source(&parts.extensions), verifier)?;
    let grant = state.access_authority.authorise(scope, verifier).await;
    let accepted = match &grant {
        Ok(_) => Some(true),
        Err(ErrorCode::NotFound) => Some(false),
        Err(_) => None,
    };
    if let Some(lookup) = lookup {
        lookup.settle(accepted);
    }
    Ok(grant?)
}

/// getCapabilities.
async fn advertisement<S: Store>(state: &State<S>, grant: TargetGrant) -> ApiResult<Response> {
    let ad = state.capabilities.advertisement(grant).await?;
    Ok(Json(ad).into_response())
}

/// invokeCapability: lifecycle operations carry an operation ID, the body is
/// bounded by the frame limit, the path must name the call's operation and
/// streaming operations need the stream.
async fn invoke_operation<S: Store>(
    state: &State<S>,
    grant: TargetGrant,
    operation: String,
    parts: Parts,
    body: Body,
) -> ApiResult<Response> {
    let operation_id = if matches!(
        operation.as_str(),
        "lifecycle.start" | "lifecycle.stop" | "lifecycle.restart"
    ) {
        auth::single_header(&parts.headers, "operation-id", ErrorCode::InvalidRequest)?
            .and_then(|value| Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil())
    } else {
        None
    };
    let call =
        decode_call(&bounded_bytes(Request::from_parts(parts, body), MAX_FRAME_BYTES).await?)?;
    check_path(&operation, call.request.operation)?;
    if streaming(call.request.operation) {
        return Err(ErrorCode::UpgradeRequired.into());
    }
    let result = invoke(state, grant, call, operation_id).await?;
    Ok(Json(result).into_response())
}

fn bearer(headers: &HeaderMap) -> ApiResult<Verifier> {
    let bad = ErrorCode::NotFound;
    let header = auth::single_header(headers, header::AUTHORIZATION.as_str(), bad)?.ok_or(bad)?;
    let (scheme, key) = header.split_once(' ').ok_or(bad)?;
    if !scheme.eq_ignore_ascii_case("leasekey") {
        return Err(bad.into());
    }
    auth::token_verifier(CredentialKind::LeaseKey, key, bad)
}

/// Decode a capability call as the API schema describes it: the call and its
/// request are JSON objects, never positional arrays. Records inside the
/// arguments are checked when the request's arguments are validated.
pub(super) fn decode_call(bytes: &[u8]) -> Result<CapabilityCall, ErrorCode> {
    let call: CapabilityCall =
        serde_json::from_slice(bytes).map_err(|_| ErrorCode::InvalidRequest)?;
    let shape: Value = serde_json::from_slice(bytes).map_err(|_| ErrorCode::InvalidRequest)?;
    if !shape.get("request").is_some_and(Value::is_object) {
        return Err(ErrorCode::InvalidRequest);
    }
    Ok(call)
}

fn check_path(path: &str, operation: Operation) -> ApiResult<()> {
    let path_operation = Operation::ALL
        .iter()
        .copied()
        .find(|candidate| candidate.wire_name() == Some(path));
    match (path_operation, operation) {
        (None, Operation::Unknown) => Err(ErrorCode::CapabilityUnsupported.into()),
        (Some(Operation::FilesWrite), Operation::FilesMkdir) => Ok(()),
        (Some(known), actual) if known == actual && actual != Operation::FilesMkdir => Ok(()),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

struct SocketLimits {
    total: usize,
    organisation: usize,
    lease: usize,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum SocketKind {
    Call,
    Network,
}

impl SocketKind {
    fn of(protocol: &str) -> Self {
        if protocol == super::capability_network::SUBPROTOCOL {
            Self::Network
        } else {
            Self::Call
        }
    }

    const fn limits(self) -> SocketLimits {
        match self {
            Self::Call => CALL_SOCKETS,
            Self::Network => NETWORK_SOCKETS,
        }
    }
}

#[derive(Default)]
pub(crate) struct SocketAdmission(Mutex<BTreeMap<(SocketKind, TargetKey), usize>>);

impl SocketAdmission {
    fn take(self: &Arc<Self>, kind: SocketKind, key: TargetKey) -> ApiResult<SocketPermit> {
        let limits = kind.limits();
        let mut sockets = self.0.lock().map_err(|_| ErrorCode::Internal)?;
        let (mut total, mut organisation) = (0, 0);
        for ((_, active), count) in sockets.iter().filter(|((active, _), _)| *active == kind) {
            total += count;
            if active.organisation() == key.organisation() {
                organisation += count;
            }
        }
        let lease = sockets.get(&(kind, key)).copied().unwrap_or_default();
        if total >= limits.total || organisation >= limits.organisation || lease >= limits.lease {
            return Err(ErrorCode::CapabilityBusy.into());
        }
        sockets.insert((kind, key), lease + 1);
        Ok(SocketPermit {
            admission: self.clone(),
            place: (kind, key),
        })
    }
}

struct SocketPermit {
    admission: Arc<SocketAdmission>,
    place: (SocketKind, TargetKey),
}

impl Drop for SocketPermit {
    fn drop(&mut self) {
        if let Ok(mut sockets) = self.admission.0.lock() {
            if let std::collections::btree_map::Entry::Occupied(mut entry) =
                sockets.entry(self.place)
            {
                if *entry.get() == 1 {
                    entry.remove();
                } else {
                    *entry.get_mut() -= 1;
                }
            }
        }
    }
}

fn streaming(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::FilesUpload
            | Operation::FilesDownload
            | Operation::CommandsInspect
            | Operation::TerminalAttach
            | Operation::TerminalReconnect
            | Operation::TerminalWrite
    )
}

async fn invoke<S: Store>(
    state: &State<S>,
    caller: TargetGrant,
    call: CapabilityCall,
    operation_id: Option<Uuid>,
) -> ApiResult<Value> {
    if matches!(
        call.request.operation,
        Operation::LifecycleSnapshot | Operation::LifecycleRestore
    ) {
        return Err(ErrorCode::CapabilityUnsupported.into());
    }
    if let Some(operation) = host::LifecycleOperation::from_operation(call.request.operation) {
        call.request.validate_arguments().map_err(contract_error)?;
        if call.request.mutation.is_some() {
            return Err(ErrorCode::InvalidRequest.into());
        }
        state
            .capabilities
            .invoke_lifecycle(caller, call.channel, operation_id, operation)
            .await?;
        return Ok(json!({}));
    }
    let command = call.request.operation == Operation::CommandsRun;
    let reply = state
        .capabilities
        .invoke(caller, call)
        .await
        .inspect_err(|error| {
            if command && *error == ErrorCode::CapabilityLimitExceeded {
                tracing::info!(source = "dispatch", "command capability limit reached");
            }
        })?;
    if command
        && reply == canaveral_capability::Reply::Error(canaveral_capability::Error::LimitExceeded)
    {
        tracing::info!(source = "target", "command capability limit reached");
    }
    reply.decode().map_err(|error| contract_error(error).into())
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Result { value: Value },
    Problem { problem: Problem },
}

async fn upgrade<S: Store + 'static>(
    state: Arc<State<S>>,
    mut parts: Parts,
    caller: TargetGrant,
) -> ApiResult<Response> {
    let remote = match state.capability_local.check_target(caller.target) {
        Ok(()) => false,
        Err(ErrorCode::CapabilityRemote) if state.capability_remote_files => true,
        Err(error) => return Err(error.into()),
    };
    let ws = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ErrorCode::UpgradeRequired)?;
    let protocol = if ws
        .requested_protocols()
        .any(|value| value == super::capability_network::SUBPROTOCOL)
    {
        super::capability_network::SUBPROTOCOL
    } else if ws
        .requested_protocols()
        .any(|value| value == super::capability_display::SUBPROTOCOL)
    {
        super::capability_display::SUBPROTOCOL
    } else if ws.requested_protocols().any(|value| value == SUBPROTOCOL) {
        SUBPROTOCOL
    } else {
        return Err(ErrorCode::UpgradeRequired.into());
    };
    if remote {
        if protocol != SUBPROTOCOL {
            return Err(ErrorCode::CapabilityRemote.into());
        }
        let status = state.capabilities.advertisement(caller).await?;
        if status.advertisement.operations.is_empty() {
            return Err(ErrorCode::CapabilityRemote.into());
        }
    }
    let permit = state
        .capability_sockets
        .take(SocketKind::of(protocol), caller.key)?;
    let connection = parts.extensions.remove::<Arc<ConnectionPermit>>();
    let changes = state.config.change_signal.subscribe();
    Ok(ws.protocols([protocol])
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_FRAME_BYTES * 2)
        .on_upgrade(move |mut socket| async move {
            let _admission = (permit, connection);
            let result = tokio::select! {
                biased;
                error = host::monitor(&*state.access_authority, caller, changes, state.shutdown.clone()) => Some(error),
                result = async {
                    if protocol == super::capability_network::SUBPROTOCOL {
                        super::capability_network::serve(&state, &mut socket, caller).await
                    } else if protocol == super::capability_display::SUBPROTOCOL {
                        super::capability_display::serve(&state, &mut socket, caller).await
                    } else {
                        serve(&state, &mut socket, caller).await
                    }
                } => result,
            };
            if let Some(error) = result {
                tracing::info!(code = error.code(), "capability stream closed");
                let _ = timeout(SOCKET_SEND_TIMEOUT, async {
                    if send(&mut socket, Frame::Problem { problem: error.into() }).await {
                        let _ = socket.send(Message::Close(Some(CloseFrame {
                            code: close_code(error),
                            reason: error.code().into(),
                        }))).await;
                    }
                }).await;
            }
        }))
}

async fn serve<S: Store>(
    state: &State<S>,
    socket: &mut WebSocket,
    caller: TargetGrant,
) -> Option<ErrorCode> {
    let mut idle = Instant::now() + SOCKET_TIMEOUT;
    let mut channel = None;
    loop {
        let frame = tokio::select! {
            result = receive_text(idle, socket) => result,
            result = async {
                if let Some(channel) = channel {
                    state.capabilities.channel_end(caller, channel).await
                } else {
                    std::future::pending().await
                }
            } => return result.err(),
        };
        let frame = match frame {
            Ok(Some(text)) => text,
            Ok(None) => return None,
            Err(error) => return Some(error),
        };
        idle = Instant::now() + SOCKET_TIMEOUT;
        let call = match decode_call(frame.as_bytes()) {
            Ok(call) => call,
            Err(_) => return Some(ErrorCode::InvalidRequest),
        };
        let current_channel = call.channel;
        let request = invoke(state, caller, call, None);
        tokio::pin!(request);
        let result = loop {
            tokio::select! {
                // A disconnected client drops this waiter. An already dispatched
                // mutation still completes and records its receipt in the agent.
                frame = socket.recv() => match frame {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_) | Message::Binary(_))) => return Some(ErrorCode::InvalidRequest),
                    _ => return None,
                },
                result = &mut request => break result,
            }
        };
        let response = match result {
            Ok(value) => {
                channel = Some(current_channel);
                Frame::Result { value }
            }
            Err(error)
                if matches!(
                    error.0,
                    ErrorCode::CapabilityLeaseEnded
                        | ErrorCode::EphemeralClockUnavailable
                        | ErrorCode::CapabilityChannelLost
                        | ErrorCode::Unavailable
                ) =>
            {
                return Some(error.0);
            }
            Err(error) => {
                tracing::info!(code = error.0.code(), "capability operation refused");
                Frame::Problem {
                    problem: error.0.into(),
                }
            }
        };
        if !send(socket, response).await {
            return None;
        }
    }
}

pub(super) trait SocketRead {
    fn receive(&mut self) -> impl Future<Output = Option<Result<Message, ()>>> + Send;
}

impl SocketRead for WebSocket {
    async fn receive(&mut self) -> Option<Result<Message, ()>> {
        self.recv().await.map(|frame| frame.map_err(|_| ()))
    }
}

pub(super) async fn receive_text(
    deadline: Instant,
    socket: &mut impl SocketRead,
) -> Result<Option<Utf8Bytes>, ErrorCode> {
    loop {
        match timeout_at(deadline, socket.receive()).await {
            Ok(Some(Ok(Message::Text(text)))) => return Ok(Some(text)),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Ok(Some(Ok(Message::Binary(_)))) => return Err(ErrorCode::InvalidRequest),
            Ok(_) => return Ok(None),
            Err(_) => return Err(ErrorCode::CapabilityDeadlineExceeded),
        }
    }
}

fn close_code(error: ErrorCode) -> u16 {
    match error {
        ErrorCode::InvalidRequest
        | ErrorCode::CapabilityLimitExceeded
        | ErrorCode::CapabilityDisplaySizeExceeded => 4400,
        ErrorCode::NotFound | ErrorCode::CapabilityNotFound => 4404,
        ErrorCode::CapabilityDeadlineExceeded => 4408,
        ErrorCode::CapabilityLeaseEnded => 4410,
        ErrorCode::CapabilityChannelLost => 4412,
        _ => 1013,
    }
}

pub(super) async fn send(socket: &mut WebSocket, frame: impl Serialize) -> bool {
    let Ok(data) = serde_json::to_string(&frame) else {
        return false;
    };
    matches!(
        timeout(SOCKET_SEND_TIMEOUT, socket.send(Message::Text(data.into()))).await,
        Ok(Ok(()))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::ProjectScope;

    #[test]
    fn every_access_operation_is_bound_exactly_once() {
        use AccessOperation::*;
        for operation in [Advertisement, Invoke, Stream] {
            let bound = BINDINGS
                .iter()
                .filter(|(_, endpoint)| *endpoint == Endpoint::Access(operation))
                .count();
            assert_eq!(bound, 1, "{operation:?}");
        }
        assert_eq!(BINDINGS.len(), 3);
    }

    #[test]
    fn socket_limits_are_global_per_organisation_and_per_lease() {
        let sockets = Arc::new(SocketAdmission::default());
        let scope = |org, lease| {
            TargetKey::Lease(LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(org),
                    project_id: Uuid::from_u128(lease + 200),
                },
                request_id: Uuid::from_u128(lease + 100),
                lease_id: Uuid::from_u128(lease),
            })
        };
        let take = |scope| sockets.take(SocketKind::Call, scope);
        let mut permits: Vec<_> = (0..4).map(|_| take(scope(1, 1)).unwrap()).collect();
        let busy = |scope| assert_eq!(take(scope).err().unwrap().0, ErrorCode::CapabilityBusy);
        busy(scope(1, 1));
        drop(permits.pop());
        permits.push(take(scope(1, 1)).unwrap());
        for lease in 2..=13 {
            permits.push(take(scope(1, lease)).unwrap());
        }
        busy(scope(1, 14));
        permits.push(take(scope(2, 1)).unwrap());
        drop(permits.remove(0));
        permits.push(take(scope(1, 14)).unwrap());
        for lease in 2..=16 {
            permits.push(take(scope(2, lease)).unwrap());
        }
        busy(scope(3, 1));
        drop(permits.pop());
        assert!(take(scope(3, 1)).is_ok());

        // Network streams have places of their own, whatever else is full.
        let tunnel = |scope| sockets.take(SocketKind::Network, scope);
        let full = |scope| assert_eq!(tunnel(scope).err().unwrap().0, ErrorCode::CapabilityBusy);
        let mut tunnels: Vec<_> = (0..12).map(|_| tunnel(scope(1, 1)).unwrap()).collect();
        full(scope(1, 1));
        for lease in 2..=21 {
            tunnels.push(tunnel(scope(1, lease)).unwrap());
        }
        full(scope(1, 22));
        for organisation in 2..=4 {
            for lease in 1..=32 {
                tunnels.push(tunnel(scope(organisation, lease)).unwrap());
            }
        }
        full(scope(5, 1));
        permits.clear();
        assert!(take(scope(1, 1)).is_ok());
        full(scope(5, 1));
        tunnels.clear();
        assert!(sockets.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn capability_routes_check_the_lease_through_the_injected_authority() {
        use crate::access::FakeTargetAuthority;
        use axum::http::Request;
        use hyper::service::Service;
        use hyper_util::service::TowerToHyperService;
        let mut state = super::super::build_state(
            Arc::new(canaveral_domain::MemoryStore::default()),
            crate::ApiConfig {
                origin: "http://127.0.0.1".into(),
                secure: false,
                limits: crate::Limits::default(),
                change_signal: crate::ChangeSignal::default(),
            },
            None,
            None,
        )
        .await
        .unwrap();
        let authority = Arc::new(FakeTargetAuthority::refusing(
            ErrorCode::CapabilityLeaseEnded,
        ));
        Arc::get_mut(&mut state).unwrap().access_authority = authority.clone();
        let bound = super::super::bind(canaveral_api::OPERATIONS, super::super::BINDINGS).unwrap();
        let router = super::super::register(&bound).with_state(state);
        let service = TowerToHyperService::new(router.layer(axum::Extension(
            axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 1))),
        )));
        let token = CredentialKind::LeaseKey.generate().unwrap();
        let path = format!(
            "/organisations/{}/projects/{}/ephemeral-requests/{}/leases/{}/capabilities",
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        let request = Request::get(path)
            .header(header::AUTHORIZATION, format!("LeaseKey {token}"))
            .body(Body::empty())
            .unwrap();
        let response = service.call(request).await.unwrap();
        assert_eq!(authority.calls(), 1);
        assert_eq!(
            response.status(),
            crate::ApiError::from(ErrorCode::CapabilityLeaseEnded)
                .into_response()
                .status()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeat_frames_do_not_extend_socket_idle_and_binary_is_refused() {
        let deadline = Instant::now() + SOCKET_TIMEOUT;
        struct Frames(bool, bool);
        impl SocketRead for Frames {
            async fn receive(&mut self) -> Option<Result<Message, ()>> {
                if self.0 {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Some(Ok(Message::Ping(Vec::new().into())))
                } else if std::mem::replace(&mut self.1, true) {
                    None
                } else {
                    Some(Ok(Message::Binary(vec![1].into())))
                }
            }
        }
        let result = receive_text(deadline, &mut Frames(true, false)).await;
        assert!(matches!(result, Err(ErrorCode::CapabilityDeadlineExceeded)));
        assert_eq!(Instant::now(), deadline);
        let result = receive_text(Instant::now() + SOCKET_TIMEOUT, &mut Frames(false, false)).await;
        assert!(matches!(result, Err(ErrorCode::InvalidRequest)));
    }
}
