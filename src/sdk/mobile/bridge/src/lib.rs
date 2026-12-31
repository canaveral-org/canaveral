use std::{
    collections::HashMap,
    ffi::c_int,
    slice,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex, PoisonError,
    },
    time::SystemTime,
};

use canaveral_sdk::{
    collect_pages, types, ApiOrigin, ApiResponse, CanaveralClient, CapabilityCall,
    CapabilityConnection, ClientOptions, ConnectionLink, Credentials, Error, EventStream,
    ListOptions, UncertainMutationError, Url, Uuid, WatchEvent, WatchScope,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio::{runtime::Runtime, sync::oneshot};
use zeroize::Zeroizing;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/dispatch.rs"));
}

type Watch = Arc<tokio::sync::Mutex<Option<EventStream<WatchEvent>>>>;
type Capability = Arc<tokio::sync::Mutex<CapabilityConnection>>;

#[derive(Clone)]
enum Handle {
    Client(Box<CanaveralClient>),
    Retry(Arc<UncertainMutationError>),
    Watch(Watch),
    Capability(Capability),
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static HANDLES: LazyLock<Mutex<HashMap<u64, Handle>>> = LazyLock::new(Mutex::default);
static JOBS: LazyLock<Mutex<HashMap<u64, oneshot::Sender<()>>>> = LazyLock::new(Mutex::default);
static RUNTIME: LazyLock<Option<Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("canaveral-sdk")
        .enable_all()
        .build()
        .ok()
});

enum BridgeError {
    Sdk(Box<Error>),
    InvalidRequest,
    InvalidResponse,
    Connection,
    Certificate,
    Cancelled,
}

impl From<Error> for BridgeError {
    fn from(error: Error) -> Self {
        Self::Sdk(Box::new(error))
    }
}

impl BridgeError {
    fn wire(self) -> Value {
        let kind = match self {
            Self::Sdk(error) => {
                let (kind, operation_id, retry) = match error.as_ref() {
                    Error::UncertainMutation(uncertain) => (
                        "uncertain",
                        uncertain.operation_id,
                        uncertain
                            .can_retry()
                            .then(|| store(Handle::Retry(Arc::new((**uncertain).clone())))),
                    ),
                    Error::Api(_) => ("api", None, None),
                    Error::InvalidRequest { .. } => ("invalidRequest", None, None),
                    Error::InvalidResponse(_) => ("invalidResponse", None, None),
                    _ if error.certificate_problem().is_some() => ("certificate", None, None),
                    _ => ("connection", None, None),
                };
                return json!({
                    "kind": kind, "code": error.code().map(|code| code.as_str()),
                    "status": error.status(), "operationID": operation_id, "retry": retry,
                });
            }
            Self::InvalidRequest => "invalidRequest",
            Self::InvalidResponse => "invalidResponse",
            Self::Connection => "connection",
            Self::Certificate => "certificate",
            Self::Cancelled => "cancelled",
        };
        json!({"kind": kind})
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn store(handle: Handle) -> u64 {
    let id = cvl_mobile_id();
    lock(&HANDLES).insert(id, handle);
    id
}

fn argument<T: DeserializeOwned>(args: &mut Value, key: &str) -> Result<T, BridgeError> {
    serde_json::from_value(args[key].take()).map_err(|_| BridgeError::InvalidRequest)
}

fn client(id: u64) -> Result<CanaveralClient, BridgeError> {
    match lock(&HANDLES).get(&id).cloned() {
        Some(Handle::Client(client)) => Ok(*client),
        _ => Err(BridgeError::InvalidRequest),
    }
}

fn response(response: ApiResponse) -> Value {
    json!({
        "value": response.data, "status": response.status, "version": response.version,
        "logicalTime": response.logical_time, "expiresAt": response.expires_at,
        "remainingSeconds": response.remaining_seconds,
    })
}

async fn connect(address: String) -> Result<CanaveralClient, BridgeError> {
    let parse = |text| {
        Url::parse(text)
            .ok()
            .and_then(|url| ApiOrigin::new(url).ok())
    };
    let options = if let Some(origin) = parse(&address) {
        ClientOptions::new(origin, Credentials::anonymous())
    } else {
        let link = ConnectionLink::parse(&address, SystemTime::now())
            .map_err(|_| BridgeError::InvalidRequest)?;
        let origin = link
            .reach(None, CanaveralClient::new)
            .await
            .map_err(|error| {
                if matches!(error, canaveral_sdk::LinkError::Certificate(_)) {
                    BridgeError::Certificate
                } else {
                    BridgeError::Connection
                }
            })?;
        let mut options = ClientOptions::new(origin, Credentials::anonymous());
        options.ca_certificate = link.ca_certificate();
        options
    };
    CanaveralClient::new(options).map_err(|_| BridgeError::Connection)
}

fn watch_scope(args: &mut Value) -> Result<WatchScope, BridgeError> {
    let organisation: Option<Uuid> = argument(args, "organisationID")?;
    let project: Option<Uuid> = argument(args, "projectID")?;
    match (organisation, project) {
        (None, None) => Ok(WatchScope::Installation),
        (Some(organisation_id), None) => Ok(WatchScope::Organisation { organisation_id }),
        (Some(organisation_id), Some(project_id)) => Ok(WatchScope::Project {
            organisation_id,
            project_id,
        }),
        _ => Err(BridgeError::InvalidRequest),
    }
}

fn watch_event(event: WatchEvent) -> Value {
    let kind = match event {
        WatchEvent::Relist => "relist",
        WatchEvent::Live => "live",
        WatchEvent::Reconnecting => "reconnecting",
        WatchEvent::SignedOut => "signedOut",
        WatchEvent::AccessLost => "accessLost",
        WatchEvent::Message(message) => return json!({"kind": "message", "message": message.body}),
    };
    json!({"kind": kind})
}

async fn collect<R: 'static, T: DeserializeOwned + serde::Serialize>(
    list: impl Fn(ListOptions) -> canaveral_sdk::Call<R> + Send + Sync + 'static,
) -> Result<Value, BridgeError> {
    let result = collect_pages(move |cursor| {
        list(ListOptions {
            cursor,
            limit: None,
        })
    })
    .await?;
    let items = result
        .items
        .into_iter()
        .map(serde_json::from_value::<T>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| BridgeError::InvalidResponse)?;
    Ok(json!({"items": items, "watchCursor": result.watch_cursor}))
}

fn credentials(
    args: &mut Value,
    read: fn(String) -> Result<Credentials, canaveral_sdk::CredentialError>,
) -> Result<Credentials, BridgeError> {
    read(argument(args, "token")?).map_err(|_| BridgeError::InvalidRequest)
}

fn capability_call(args: &mut Value) -> Result<CapabilityCall, BridgeError> {
    Ok(CapabilityCall {
        channel: argument(args, "channel")?,
        operation: argument(args, "operation")?,
        mutation: argument(args, "mutation")?,
        arguments: argument(args, "arguments")?,
    })
}

async fn dispatch(mut request: Value) -> Result<Value, BridgeError> {
    let command: String = argument(&mut request, "command")?;
    let mut args = request["args"].take();
    let id: u64 = argument(&mut request, "handle")?;
    match command.as_str() {
        "connect" => Ok(json!(store(Handle::Client(
            connect(argument(&mut args, "address")?).await?.into()
        )))),
        "authenticate" => {
            let client = client(id)?.with_credentials(credentials(&mut args, Credentials::bearer)?);
            Ok(json!(store(Handle::Client(client.into()))))
        }
        "call" => {
            let name: String = argument(&mut request, "operation")?;
            let mut call = generated::call(&client(id)?, &name, args)?;
            if let Some(id) = argument::<Option<Uuid>>(&mut request, "operationID")? {
                call = call.operation_id(id);
            }
            Ok(response(call.send().await?))
        }
        "retry" => {
            let Some(Handle::Retry(retry)) = lock(&HANDLES).get(&id).cloned() else {
                return Err(BridgeError::InvalidRequest);
            };
            let answer = match argument::<Option<Uuid>>(&mut args, "accountID")? {
                Some(account) => {
                    retry
                        .retry_with(credentials(&mut args, Credentials::bearer)?, account)
                        .await
                }
                None => retry.retry().await,
            }?;
            Ok(response(answer))
        }
        "organisations" => {
            let client = client(id)?;
            collect::<_, types::OrganisationListItem>(move |page| client.list_organisations(page))
                .await
        }
        "projects" => {
            let client = client(id)?;
            let organisation = argument(&mut args, "organisationID")?;
            collect::<_, types::Project>(move |page| client.list_projects(organisation, page)).await
        }
        "watch" => {
            let stream = client(id)?
                .watch_resources(watch_scope(&mut args)?, argument(&mut args, "cursor")?);
            Ok(json!(store(Handle::Watch(Arc::new(
                tokio::sync::Mutex::new(Some(stream))
            )))))
        }
        "nextWatch" => {
            let Some(Handle::Watch(watch)) = lock(&HANDLES).get(&id).cloned() else {
                return Err(BridgeError::InvalidRequest);
            };
            let mut state = watch.lock().await;
            let Some(mut stream) = state.take() else {
                return Ok(Value::Null);
            };
            match stream.next().await {
                Some(Ok(event)) => {
                    *state = Some(stream);
                    Ok(watch_event(event))
                }
                Some(Err(error)) => Err(error.into()),
                None => Ok(Value::Null),
            }
        }
        "invokeCapability" => {
            let client = client(id)?;
            let call = client.invoke_capability(
                argument(&mut args, "organisationID")?,
                argument(&mut args, "projectID")?,
                argument(&mut args, "requestID")?,
                argument(&mut args, "leaseID")?,
                capability_call(&mut args)?,
            );
            Ok(response(call.send().await?))
        }
        "connectCapability" => {
            let session = client(id)?.capability_session(
                argument(&mut args, "organisationID")?,
                argument(&mut args, "projectID")?,
                argument(&mut args, "requestID")?,
                argument(&mut args, "leaseID")?,
                credentials(&mut args, Credentials::lease_key)?,
            );
            let connection = session.connect().await?;
            Ok(json!(store(Handle::Capability(Arc::new(
                tokio::sync::Mutex::new(connection)
            )))))
        }
        "callCapability" => {
            let Some(Handle::Capability(connection)) = lock(&HANDLES).get(&id).cloned() else {
                return Err(BridgeError::InvalidRequest);
            };
            let value = connection
                .lock()
                .await
                .call(capability_call(&mut args)?)
                .await?;
            Ok(value)
        }
        _ => Err(BridgeError::InvalidRequest),
    }
}

type Completion = extern "C" fn(u64, *const u8, usize);

#[no_mangle]
extern "C" fn cvl_mobile_id() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The caller retains the byte slice until this function returns. Completion
/// owns no buffer: it copies the reply during its one invocation.
#[no_mangle]
unsafe extern "C" fn cvl_mobile_start(
    id: u64,
    bytes: *const u8,
    length: usize,
    completion: Completion,
) -> c_int {
    let Some(runtime) = RUNTIME.as_ref() else {
        return 0;
    };
    if bytes.is_null() || length > isize::MAX as usize {
        return 0;
    }
    // SAFETY: the C caller supplies this contiguous buffer for this call.
    let bytes = Zeroizing::new(unsafe { slice::from_raw_parts(bytes, length) }.to_vec());
    let (cancel, stopped) = oneshot::channel();
    lock(&JOBS).insert(id, cancel);
    runtime.spawn(async move {
        let request = serde_json::from_slice(&bytes);
        drop(bytes);
        let answer = match request {
            Ok(request) => tokio::select! {
                biased;
                _ = stopped => Err(BridgeError::Cancelled),
                result = dispatch(request) => result,
            },
            Err(_) => Err(BridgeError::InvalidRequest),
        };
        lock(&JOBS).remove(&id);
        let reply = match answer {
            Ok(value) => json!({"value": value}),
            Err(error) => json!({"error": error.wire()}),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&reply).expect("a JSON value serializes"));
        completion(id, bytes.as_ptr(), bytes.len());
    });
    1
}

#[no_mangle]
extern "C" fn cvl_mobile_cancel(id: u64) {
    if let Some(cancel) = lock(&JOBS).remove(&id) {
        let _ = cancel.send(());
    }
}

#[no_mangle]
extern "C" fn cvl_mobile_release(id: u64) {
    lock(&HANDLES).remove(&id);
}
