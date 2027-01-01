use crate::{
    ApiResult, ChangeSignal, Limits,
    auth::{self, RateLimit},
    cursor::{Owner, Position, Sealer},
    diagnostics::Diagnostics,
    now,
    unknown_callers::UnknownCallers,
    watch,
};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, FromRequestParts, Path, Request, State as AxumState},
    http::{Extensions, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{MethodFilter, on},
};
use canaveral_api::OperationId;
use canaveral_domain::*;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::sync::{RwLock, Semaphore};
use uuid::Uuid;

/// A request body: a JSON object with exactly these fields.
macro_rules! input {
    ($name:ident { $($field:ident: $type:ty),* $(,)? }) => {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct $name { $($field: $type),* }
    };
}

mod apps;
mod capabilities;
mod capability_display;
mod capability_network;
mod cluster;
pub use cluster::machine_router;
mod compute;
mod container;
mod environment;
mod identity;
pub(crate) mod input;
pub(crate) mod network;
mod storage;
// TODO(CVRL-105): callers outside the Network adapter still use these paths;
// they move to `api::network::hostname` when the router is composed.
pub use container::{ImageInspection, ImageRegistry};
pub(crate) use network::hostname;
pub use network::hostname::{HostnameTxtResolver, TxtLookup};

#[derive(Clone)]
pub struct ApiConfig {
    pub origin: String,
    pub secure: bool,
    pub limits: Limits,
    pub change_signal: ChangeSignal,
}

pub(crate) struct State<S> {
    pub store: Arc<S>,
    pub diagnostics: Option<Diagnostics<S>>,
    pub capabilities: Arc<dyn crate::CapabilityHop>,
    pub capability_sockets: Arc<capabilities::SocketAdmission>,
    /// Every capability target check of the HTTP routes goes through here.
    pub access_authority: Arc<dyn crate::access::TargetAuthority>,
    pub capability_local: Arc<crate::capability_channel::LocalCapabilityHop>,
    pub capability_remote_files: bool,
    pub archive_failure: std::sync::Mutex<Option<crate::control_membership::ArchiveFailure>>,
    pub config: ApiConfig,
    pub sealer: Sealer,
    pub dummy: PasswordHash,
    pub sign_in_slots: Arc<Semaphore>,
    pub setup_slots: Arc<Semaphore>,
    pub watch_limits: watch::Admission,
    pub client_connections: Arc<crate::client_stream::Connections>,
    proposals: Arc<Semaphore>,
    hostname_verifier: hostname::Verifier,
    image_lookups: container::ImageLookups,
    /// Restarts run one at a time, so that two cannot count on the same room.
    restarts: Arc<tokio::sync::Mutex<()>>,
    pub rate: Arc<Mutex<RateLimit>>,
    pub unknown_callers: UnknownCallers,
    pub shutdown: Option<tokio::sync::watch::Receiver<()>>,
    // Order watch snapshots with API mutations. Socket I/O never takes this permit.
    pub changes: RwLock<()>,
}

impl<S: Store> State<S> {
    pub(crate) async fn read(&self, actor: Actor, kind: QueryKind) -> ApiResult<Versioned<View>> {
        Ok(self
            .store
            .read(Query {
                actor,
                at: now(),
                kind,
            })
            .await??)
    }

    pub(crate) async fn propose(self: &Arc<Self>, command: CommandV2) -> ApiResult<Applied>
    where
        S: 'static,
    {
        // Every proposal is written to the log of each control node, also one
        // that apply then refuses. Settle the caller, the access and a retry
        // here first, by the same rules, so a refused caller costs a read.
        // Apply settles again, for what changes in between.
        if command.actor != Actor::Internal {
            if let Some(applied) = self.replay(command.clone()).await? {
                return Ok(applied);
            }
        }
        let queued = Arc::clone(&self.proposals)
            .try_acquire_owned()
            .map_err(|_| ErrorCode::Unavailable)?;
        let state = Arc::clone(self);
        // Keep an admitted proposal and its notification alive if a client
        // disconnects or the HTTP request deadline expires after submission.
        let result = tokio::spawn(async move {
            let _queued = queued;
            let _ordered = state.changes.write().await;
            let result = state.store.propose(Command::V2(command)).await;
            state.config.change_signal.notify();
            result
        })
        .await
        .map_err(|_| ErrorCode::Internal)?;
        let Outcome::V1(applied) = result?;
        match applied {
            Applied::Rejected(code) => Err(code.into()),
            result => Ok(result),
        }
    }

    /// The committed outcome of `command`'s operation, without proposing it.
    /// `None` means the operation has not committed and would be new work.
    pub(crate) async fn replay(&self, command: CommandV2) -> ApiResult<Option<Applied>> {
        let actor = command.actor;
        self.outcome(actor, QueryKind::Replay(Box::new(command)))
            .await
    }

    /// As [`Self::replay`], but new work is refused unless the caller has room
    /// for this many receipts.
    pub(crate) async fn replay_with_room(
        &self,
        command: CommandV2,
        receipts: u16,
    ) -> ApiResult<Option<Applied>> {
        let actor = command.actor;
        let command = Box::new(command);
        self.outcome(actor, QueryKind::ReplayWithRoom { command, receipts })
            .await
    }

    async fn outcome(&self, actor: Actor, kind: QueryKind) -> ApiResult<Option<Applied>> {
        let View::Replay(outcome) = self.read(actor, kind).await?.value else {
            return Err(ErrorCode::Internal.into());
        };
        match outcome {
            None => Ok(None),
            Some(Outcome::V1(Applied::Rejected(code))) => Err(code.into()),
            Some(Outcome::V1(applied)) => Ok(Some(applied)),
        }
    }

    pub(crate) async fn owner(&self, actor: Actor) -> ApiResult<Owner> {
        match actor {
            Actor::Session(_) => match self.read(actor, QueryKind::Session).await?.value {
                View::Session(session) => Ok(Owner::Account(session.account_id)),
                _ => Err(ErrorCode::Internal.into()),
            },
            Actor::ProjectKey(verifier) => Ok(Owner::Key(verifier)),
            _ => Err(ErrorCode::Unauthenticated.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Endpoint {
    HostnameLimits,
    SharedWebListeners,
    HostnameAddressMove,
    Hostname,
    HostnameVerification,
    TunnelProvider,
    ConfigureTunnel,
    TunnelDelegations,
    TunnelPublication,
    IngressLimits,
    IngressAddresses,
    IngressDelegation,
    IngressPermission,
    IngressPublication,
    ShownApps,
    ShownApp,
    AppFavourite,
    AppReport,
    Installation,
    Diagnostics,
    ModelLookup,
    Models,
    Model,
    Databases,
    Database,
    DatabaseRunning,
    Volumes,
    Volume,
    VolumeManagement,
    VolumeRecovery,
    VolumeMovePreview,
    VolumeMove,
    VolumeMoveCopy,
    ClearVolumeHold,
    DiscardVolumeCopy,
    VolumeSnapshotPreview,
    VolumeSnapshotSchedule,
    VolumeSnapshots,
    VolumeSnapshot,
    Secrets,
    Secret,
    /// The writes that carry a value.
    SealSecret,
    PermanentList(PermanentKind),
    PermanentItem(PermanentKind),
    PermanentManagement(PermanentKind),
    ServiceLogs,
    ServiceConnection,
    VmConnection(VmDoor),
    ServiceMetrics,
    ServiceRestart,
    ImageLookup,
    SystemImages,
    ServiceVersions,
    ServiceRollback,
    StackReleases,
    SystemImage,
    ControlSet,
    ControlMembership,
    Nodes,
    Placement,
    WorkQueue,
    NodeMaintenance,
    ProjectWorkQueue,
    PriorityLevels,
    ProjectPriority,
    PriorityMaximum,
    WorkPriority,
    EphemeralRequests,
    EphemeralRequest,
    CancelEphemeral,
    RenewEphemeral,
    ReleaseEphemeral,
    PauseEphemeral,
    ResumeEphemeral,
    ExplainEphemeral,
    EphemeralChoices,
    LeaseKey,
    Access(capabilities::AccessOperation),
    OrganisationEphemeralPolicy,
    OrganisationEphemeralCeiling,
    ProjectEphemeralPolicy,
    ProjectCanvas,
    EphemeralQueue,
    Node,
    NodeUsage,
    NodesMetrics,
    NodeMetrics,
    NodeSystem,
    RestartNode,
    UpdateNodeSystem,
    NodeUpdateSettings,
    NodeRuntimes,
    GoBackNodeSystem,
    ShutDownNode,
    NodeServices,
    RestartNodeService,
    NodeLog,
    NodeHardware,
    NodeNetwork,
    SetNodeNetwork,
    KeepNodeNetwork,
    JoinMaterial,
    RemoveNode,
    NodeIdentity,
    NodePlacement,
    NodeDefaults,
    Plugins,
    Settings,
    NodeSettings,
    ProjectSettings,
    SettingChanges,
    ProjectSettingChanges,
    RecoveryKey,
    SecretsKey,
    JoinTokens,
    JoinToken,
    Organisations,
    Organisation,
    OrganisationMembers,
    OrganisationMember,
    SetupCredentials,
    SetupCredential,
    FirstOwnerSetup,
    Operators,
    Operator,
    Projects,
    Project,
    ProjectMembers,
    ProjectRoleChanges,
    ProjectMember,
    GrantCandidates,
    Keys,
    Key,
    Me,
    ClientDevices,
    ProjectClientHistory,
    OwnClientHistory,
    ClientDevice,
    AccountClientDevice,
    Password,
    OpenApi,
    Setup,
    Login,
    Logout,
    Watch,
}

/// One operation of the contract and the endpoint that serves it.
type Binding = (OperationId, Endpoint);

/// The bindings of every owner, by the owner's fragment name. Each group
/// names exactly the operations of `api/<owner>.yaml`; `root` would hold the
/// operations still in `src/core/api/root.yaml`, which has none. Adding an operation
/// edits one fragment and adds one binding to that owner's group.
const BINDINGS: &[(&str, &[Binding])] = &[
    ("access", capabilities::BINDINGS),
    ("access", apps::BINDINGS),
    ("cluster", cluster::BINDINGS),
    ("compute", compute::BINDINGS),
    ("container", container::BINDINGS),
    ("environment", environment::BINDINGS),
    ("foundation", FOUNDATION),
    ("identity", identity::BINDINGS),
    ("network", network::BINDINGS),
    ("storage", storage::BINDINGS),
];

const FOUNDATION: &[Binding] = &[
    (OperationId::WatchResources, Endpoint::Watch),
    (OperationId::GetOpenApi, Endpoint::OpenApi),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnboundKind {
    /// The contract has the operation and no owner binds it.
    Missing,
    /// Two bindings name the same operation.
    Duplicate,
    /// A binding names an operation the contract does not have.
    Unknown,
    /// A binding sits in the group of an owner that does not define its
    /// operation.
    WrongOwner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Unbound {
    operation_id: OperationId,
    kind: UnboundKind,
}

/// An operation of the generated contract and the endpoint that serves it.
type Bound = (&'static canaveral_api::Operation, Endpoint);

/// Pair every operation of the contract with its endpoint by operation ID, in
/// the contract's order. The table must bind each operation exactly once, in
/// the group of the owner whose fragment defines it, and bind nothing else.
fn bind(
    operations: &'static [canaveral_api::Operation],
    bindings: &[(&str, &[Binding])],
) -> Result<Vec<Bound>, Unbound> {
    let mut bound = std::collections::BTreeMap::new();
    for &(owner, group) in bindings {
        for &(operation_id, endpoint) in group {
            let Some(operation) = operations
                .iter()
                .find(|operation| operation.id == operation_id)
            else {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::Unknown,
                });
            };
            if operation.owner != owner {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::WrongOwner,
                });
            }
            if bound.insert(operation_id, endpoint).is_some() {
                return Err(Unbound {
                    operation_id,
                    kind: UnboundKind::Duplicate,
                });
            }
        }
    }
    operations
        .iter()
        .map(|operation| match bound.get(&operation.id) {
            Some(&endpoint) => Ok((operation, endpoint)),
            None => Err(Unbound {
                operation_id: operation.id,
                kind: UnboundKind::Missing,
            }),
        })
        .collect()
}

fn register<S: Store + 'static>(bound: &[Bound]) -> Router<Arc<State<S>>> {
    bound
        .iter()
        .fold(Router::new(), |router, &(operation, endpoint)| {
            let expected = Method::from_bytes(operation.method.as_str().as_bytes())
                .expect("contract method is valid");
            let filter = MethodFilter::try_from(expected.clone()).expect("routable method");
            // Axum merges the method routers of one path, so every method of a
            // path reaches its own endpoint.
            router.route(
                operation.path,
                on(filter, move |state, request| {
                    let expected = expected.clone();
                    async move {
                        dispatch(endpoint, expected, state, request)
                            .await
                            .map_err(|error| {
                                if endpoint.hides_unauthenticated() && error.0.status() == 401 {
                                    ErrorCode::NotFound.into()
                                } else {
                                    error
                                }
                            })
                    }
                }),
            )
        })
}

/// How the API reaches capability targets.
pub enum CapabilityPorts {
    /// No connector: every capability call is refused with
    /// `capability_unavailable`. The caller names this on purpose; there is no
    /// silent default.
    Refusing,
    /// This node's own host connector, supervised by the caller.
    Local {
        node: NodeActor,
        connector: Arc<dyn crate::TargetConnector>,
    },
    /// The session registry shared with the host listener.
    Channel {
        local: Arc<crate::capability_channel::LocalCapabilityHop>,
        client: crate::capability_channel::Client,
    },
}

/// Everything the API is built from.
pub struct ApiPorts<S: Store> {
    pub store: Arc<S>,
    pub diagnostics: Option<Diagnostics<S>>,
    pub capabilities: CapabilityPorts,
}

/// Build the API from its ports.
pub async fn build<S: Store + 'static>(
    ports: ApiPorts<S>,
    mut config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Result<Router, ErrorCode> {
    if let CapabilityPorts::Channel { local, .. } = &ports.capabilities {
        config.change_signal = ChangeSignal::from(local.changes.clone());
    }
    let limits = config.limits;
    let console = crate::console::router(crate::console::FILES, &config.origin);
    let state = build_state_with_connector(ports, config, shutdown).await?;
    if let Some(history) = state
        .diagnostics
        .as_ref()
        .and_then(|local| local.client_history.clone())
    {
        tokio::spawn(history.flush(Arc::downgrade(&state)));
    }
    let missing = || async { crate::ApiError::from(ErrorCode::NotFound) };
    let bound = bind(canaveral_api::OPERATIONS, BINDINGS).map_err(|unbound| {
        tracing::error!(
            ?unbound,
            "the API binding table does not match the contract"
        );
        ErrorCode::Internal
    })?;
    let api = register(&bound)
        .fallback(missing)
        .method_not_allowed_fallback(|| async {
            crate::ApiError::from(ErrorCode::MethodNotAllowed)
        })
        .layer(middleware::from_fn(move |request, next| {
            request_log(request, next, limits)
        }))
        .with_state(state);
    let missing_api = || async {
        let mut response = crate::ApiError::from(ErrorCode::NotFound).into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    };
    Ok(Router::new()
        .nest("/api/v1", api)
        .route("/api", axum::routing::any(missing_api))
        .route("/api/{*rest}", axum::routing::any(missing_api))
        .merge(console))
}

#[cfg(test)]
pub(crate) async fn build_state<S: Store + 'static>(
    store: Arc<S>,
    config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
    diagnostics: Option<Diagnostics<S>>,
) -> Result<Arc<State<S>>, ErrorCode> {
    let ports = ApiPorts {
        store,
        diagnostics,
        capabilities: CapabilityPorts::Refusing,
    };
    build_state_with_connector(ports, config, shutdown).await
}

/// The local hop of a node that supplies no connector: every capability
/// call that reaches the connector is refused.
async fn refusing_hop<S: Store + 'static>(
    store: &Arc<S>,
    diagnostics: Option<&Diagnostics<S>>,
    config: &ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Arc<crate::capability_channel::LocalCapabilityHop> {
    let node = diagnostics.map(|context| NodeActor {
        node_id: context.node_id,
        incarnation: context.incarnation,
    });
    let state = crate::capability_store::StoreState::shared(store.clone());
    let clock = crate::access::ClockProgress::start(&state, shutdown.clone()).await;
    Arc::new(crate::access::LocalCapabilityHop::new(
        state,
        node,
        clock,
        Arc::new(crate::access::RefusingConnector),
        config.change_signal.sender(),
        shutdown,
    ))
}

async fn build_state_with_connector<S: Store + 'static>(
    ports: ApiPorts<S>,
    config: ApiConfig,
    shutdown: Option<tokio::sync::watch::Receiver<()>>,
) -> Result<Arc<State<S>>, ErrorCode> {
    let ApiPorts {
        store,
        diagnostics,
        capabilities,
    } = ports;
    if !config.limits.valid() {
        return Err(ErrorCode::InvalidRequest);
    }
    let limits = config.limits;
    let dummy = tokio::task::spawn_blocking(|| {
        PasswordHash::prepare("Canaveral unused dummy password for unknown accounts")
    })
    .await
    .map_err(|_| ErrorCode::Internal)?
    .map_err(|_| ErrorCode::Internal)?;
    let (local, remote) = match capabilities {
        CapabilityPorts::Channel { local, client } => (local, Some(client)),
        CapabilityPorts::Local { node, connector } => (
            crate::capability_channel::LocalCapabilityHop::start(
                crate::capability_store::StoreState::shared(store.clone()),
                node,
                connector,
                config.change_signal.sender(),
                shutdown.clone().ok_or(ErrorCode::Internal)?,
            )
            .await,
            None,
        ),
        CapabilityPorts::Refusing => (
            refusing_hop(&store, diagnostics.as_ref(), &config, shutdown.clone()).await,
            None,
        ),
    };
    let access_authority = local.authority.clone();
    let capability_remote_files = remote
        .as_ref()
        .is_some_and(|client| client.has_data_route());
    let capabilities = Arc::new(crate::access::remote::RoutingHop {
        local: local.clone(),
        remote,
    });
    let (node_id, resolver) = diagnostics.as_ref().map_or_else(
        || {
            (
                crate::NodeIdentity::TRANSIENT_NODE_ID,
                Arc::new(hostname::SystemResolver) as Arc<dyn HostnameTxtResolver>,
            )
        },
        |local| (local.node_id, Arc::clone(&local.hostname_resolver)),
    );
    let images = diagnostics.as_ref().and_then(|local| local.images.clone());
    Ok(Arc::new(State {
        archive_failure: std::sync::Mutex::new(None),
        store,
        capabilities,
        capability_sockets: Arc::default(),
        access_authority,
        capability_local: local.clone(),
        capability_remote_files,
        diagnostics,
        config,
        dummy,
        sealer: Sealer::new().map_err(|e| e.0)?,
        rate: Arc::default(),
        unknown_callers: UnknownCallers::default(),
        shutdown,
        sign_in_slots: Arc::new(Semaphore::new(auth::SIGN_IN_SLOTS)),
        setup_slots: Arc::new(Semaphore::new(auth::SETUP_SLOTS)),
        watch_limits: watch::Admission::new(limits),
        client_connections: Arc::default(),
        proposals: Arc::new(Semaphore::new(limits.connections)),
        restarts: Arc::default(),
        changes: RwLock::default(),
        hostname_verifier: hostname::Verifier::new(node_id, resolver),
        image_lookups: container::ImageLookups::new(images),
    }))
}

async fn request_log(mut request: Request, next: Next, limits: Limits) -> Response {
    let request_id = Uuid::new_v4();
    request.extensions_mut().insert(limits);
    let mut response = match tokio::time::timeout(limits.request_timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => crate::ApiError::from(ErrorCode::RequestTimeout).into_response(),
    };
    if response.status() == StatusCode::REQUEST_TIMEOUT {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    tracing::info!(%request_id, status = response.status().as_u16(), "api request");
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    // A response identifier would make hidden-object responses distinguishable
    // byte for byte. Log identifiers are generated and kept server-side.
    response
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ids {
    node_id: Option<Uuid>,
    join_token_id: Option<Uuid>,
    request_id: Option<Uuid>,
    resource_id: Option<Uuid>,
    model_id: Option<Uuid>,
    move_id: Option<Uuid>,
    organisation_id: Option<Uuid>,
    organisation_member_id: Option<Uuid>,
    setup_id: Option<Uuid>,
    operator_id: Option<Uuid>,
    project_id: Option<Uuid>,
    project_member_id: Option<Uuid>,
    key_id: Option<Uuid>,
    session_id: Option<Uuid>,
    account_id: Option<Uuid>,
    device_id: Option<Uuid>,
    lease_id: Option<Uuid>,
    capability_operation: Option<String>,
    port_name: Option<String>,
}

fn required(id: Option<Uuid>) -> ApiResult<Uuid> {
    id.ok_or(ErrorCode::InvalidRequest.into())
}

impl Ids {
    fn organisation(&self) -> ApiResult<Uuid> {
        required(self.organisation_id)
    }

    fn project(&self) -> ApiResult<ProjectScope> {
        Ok(ProjectScope {
            organisation_id: self.organisation()?,
            project_id: required(self.project_id)?,
        })
    }
}

impl Endpoint {
    /// An anonymous caller sees 404 instead of 401 on these endpoints.
    fn hides_unauthenticated(self) -> bool {
        cluster::HIDES_UNAUTHENTICATED.contains(&self)
    }

    /// A request whose credentials cannot be read sees 404 on these endpoints.
    fn hides_authentication_failure(self) -> bool {
        cluster::HIDES_AUTHENTICATION_FAILURE.contains(&self)
            || identity::HIDES_AUTHENTICATION_FAILURE.contains(&self)
            || storage::HIDES_AUTHENTICATION_FAILURE.contains(&self)
    }

    fn collection(self, ids: &Ids) -> ApiResult<Collection> {
        Ok(match self {
            Self::PermanentList(resource_kind)
            | Self::PermanentItem(resource_kind)
            | Self::PermanentManagement(resource_kind) => Collection::Permanent {
                project: ids.project()?,
                resource_kind,
            },
            Self::ServiceLogs
            | Self::ServiceConnection
            | Self::ServiceVersions
            | Self::ServiceRollback => Collection::Permanent {
                project: ids.project()?,
                resource_kind: PermanentKind::Service,
            },
            Self::VmConnection(_) => Collection::Permanent {
                project: ids.project()?,
                resource_kind: PermanentKind::Vm,
            },
            Self::Database | Self::Databases | Self::DatabaseRunning => Collection::Databases {
                project: ids.project()?,
            },
            Self::Volume
            | Self::Volumes
            | Self::VolumeManagement
            | Self::VolumeRecovery
            | Self::VolumeMovePreview
            | Self::VolumeMove
            | Self::VolumeMoveCopy
            | Self::ClearVolumeHold
            | Self::DiscardVolumeCopy
            | Self::VolumeSnapshotPreview
            | Self::VolumeSnapshotSchedule => Collection::Volumes {
                project: ids.project()?,
            },
            Self::VolumeSnapshot | Self::VolumeSnapshots => Collection::VolumeSnapshots {
                project: ids.project()?,
            },
            Self::Secret | Self::Secrets | Self::SealSecret => Collection::Secrets {
                project: ids.project()?,
            },
            Self::SystemImage => Collection::OwnImages {
                project: ids.project()?,
            },
            Self::Node | Self::Nodes => Collection::Nodes,
            Self::JoinTokens => Collection::JoinTokens,
            Self::SettingChanges => Collection::SettingChanges { project: None },
            Self::ProjectSettingChanges => Collection::SettingChanges {
                project: Some(ids.project()?),
            },
            Self::Models | Self::Model => Collection::Models,
            Self::Operators | Self::Operator => Collection::Operators,
            Self::EphemeralRequest | Self::EphemeralRequests => Collection::Ephemeral {
                project: ids.project()?,
            },
            Self::Organisation | Self::Organisations => Collection::Organisations,
            Self::OrganisationMember | Self::OrganisationMembers => {
                Collection::OrganisationMembers {
                    organisation_id: ids.organisation()?,
                }
            }
            Self::Project | Self::Projects => Collection::Projects {
                organisation_id: ids.organisation()?,
            },
            Self::ProjectMember | Self::ProjectMembers => Collection::ProjectMembers {
                project: ids.project()?,
            },
            Self::ProjectRoleChanges => Collection::ProjectRoleChanges {
                project: ids.project()?,
            },
            Self::Key | Self::Keys => Collection::ProjectKeys {
                project: ids.project()?,
            },
            Self::SetupCredential | Self::SetupCredentials => Collection::SetupCredentials {
                organisation_id: ids.organisation()?,
            },
            _ => return Err(ErrorCode::Internal.into()),
        })
    }

    fn object(self, ids: &Ids) -> ApiResult<Object> {
        let id = match self {
            Self::Database
            | Self::DatabaseRunning
            | Self::Volume
            | Self::VolumeManagement
            | Self::VolumeRecovery
            | Self::VolumeMovePreview
            | Self::VolumeMove
            | Self::VolumeMoveCopy
            | Self::ClearVolumeHold
            | Self::DiscardVolumeCopy
            | Self::VolumeSnapshotPreview
            | Self::VolumeSnapshotSchedule
            | Self::VolumeSnapshot
            | Self::Secret
            | Self::SealSecret
            | Self::SystemImage
            | Self::PermanentItem(_)
            | Self::PermanentManagement(_)
            | Self::ServiceLogs
            | Self::ServiceConnection
            | Self::VmConnection(_)
            | Self::ServiceVersions
            | Self::ServiceRollback => ids.resource_id,
            Self::Node => ids.node_id,
            Self::Model => ids.model_id,
            Self::EphemeralRequest => ids.request_id,
            Self::Organisation => ids.organisation_id,
            Self::OrganisationMember => ids.organisation_member_id,
            Self::Project => ids.project_id,
            Self::ProjectMember => ids.project_member_id,
            Self::Key => ids.key_id,
            Self::SetupCredential => ids.setup_id,
            Self::Operator => ids.operator_id,
            _ => return Err(ErrorCode::Internal.into()),
        };
        Ok(Object {
            collection: self.collection(ids)?,
            id: required(id)?,
        })
    }
}

async fn dispatch<S: Store + 'static>(
    endpoint: Endpoint,
    expected: Method,
    AxumState(state): AxumState<Arc<State<S>>>,
    req: Request,
) -> ApiResult<Response> {
    if req.method() != expected {
        return Err(ErrorCode::MethodNotAllowed.into());
    }
    let (mut parts, body) = req.into_parts();
    let hide = |error: crate::ApiError| {
        let hidden = endpoint.hides_unauthenticated() || endpoint.hides_authentication_failure();
        if hidden && matches!(error.0, ErrorCode::Unauthenticated | ErrorCode::RateLimited) {
            ErrorCode::NotFound.into()
        } else {
            error
        }
    };
    if matches!(endpoint, Endpoint::Watch) {
        return watch::upgrade(state, parts).await;
    }
    auth::check_account(&state, &parts.headers, source(&parts.extensions))
        .await
        .map_err(hide)?;
    if matches!(
        endpoint,
        Endpoint::ServiceConnection | Endpoint::VmConnection(_)
    ) {
        return container::connect(state, endpoint, parts).await;
    }
    if matches!(endpoint, Endpoint::LeaseKey | Endpoint::Access(_)) {
        return capabilities::dispatch(state, endpoint, parts, body).await;
    }
    let protected = expected != Method::GET;
    if protected {
        auth::origin(&parts.headers, &state.config.origin, false)?;
    }
    let credentials = auth::authenticate(&parts.headers).map_err(|error| {
        if endpoint.hides_authentication_failure() {
            ErrorCode::NotFound.into()
        } else {
            error
        }
    })?;
    if protected && credentials.cookie {
        auth::origin(&parts.headers, &state.config.origin, true)?;
    }
    // Sign-in and setup carry their credential in the body and have limits of
    // their own. Everything else needs a caller before it reads anything.
    if !matches!(endpoint, Endpoint::Login | Endpoint::Setup) {
        let known = state
            .unknown_callers
            .require(&state, source(&parts.extensions), credentials.actor)
            .await;
        known.map_err(hide)?;
    }
    let Path(ids) = Path::<Ids>::from_request_parts(&mut parts, &state)
        .await
        .map_err(|_| ErrorCode::InvalidRequest)?;

    // Work that needs the logical clock is refused while the store cannot
    // advance it. A read is refused at once. A command is refused only as new
    // work: a retry of an operation that already committed replays its
    // receipt first, as apply would.
    let clock_frozen = (environment::requires_clock(endpoint, protected)
        || matches!(
            endpoint,
            Endpoint::TunnelProvider
                | Endpoint::ConfigureTunnel
                | Endpoint::TunnelPublication
                | Endpoint::TunnelDelegations
        ))
        && !state
            .store
            .ephemeral_clock_available()
            .await
            .map_err(crate::ApiError::from)?;
    if expected == Method::GET {
        if clock_frozen {
            return Err(ErrorCode::EphemeralClockUnavailable.into());
        }
        let mut response =
            get(&state, endpoint, &ids, credentials.actor, parts.uri.query()).await?;
        if environment::times_list(endpoint)
            || matches!(
                endpoint,
                Endpoint::JoinTokens | Endpoint::SetupCredentials | Endpoint::Operators
            )
        {
            timing_headers(&state, &mut response, None).await?;
        }
        return Ok(response);
    }
    if matches!(endpoint, Endpoint::ControlMembership) {
        cluster::require_membership_operator(&state, credentials.actor).await?;
    }
    let machine = matches!(
        endpoint,
        Endpoint::RestartNode
            | Endpoint::UpdateNodeSystem
            | Endpoint::NodeUpdateSettings
            | Endpoint::NodeRuntimes
            | Endpoint::GoBackNodeSystem
            | Endpoint::ShutDownNode
            | Endpoint::RestartNodeService
            | Endpoint::SetNodeNetwork
            | Endpoint::KeepNodeNetwork
    );
    if machine {
        crate::diagnostics::require_operator(&state, credentials.actor, Action::ManageCluster)
            .await?;
    }
    let id = operation_id(&parts.headers)?;
    if matches!(endpoint, Endpoint::ControlMembership) {
        return cluster::manage_membership(&state, id, Request::from_parts(parts, body)).await;
    }
    if matches!(endpoint, Endpoint::ServiceRestart) {
        let service = Endpoint::PermanentItem(PermanentKind::Service).object(&ids)?;
        return container::restart(&state, credentials.actor, service, id).await;
    }
    if machine {
        let request = Request::from_parts(parts, body);
        return cluster::system::change(&state, endpoint, credentials.actor, &ids, id, request)
            .await;
    }
    let if_match = if matches!(
        endpoint,
        Endpoint::PermanentManagement(_)
            | Endpoint::VolumeManagement
            | Endpoint::ServiceRollback
            | Endpoint::VolumeSnapshotSchedule
            | Endpoint::HostnameVerification
            | Endpoint::HostnameAddressMove
            | Endpoint::NodePlacement
            | Endpoint::DatabaseRunning
            | Endpoint::PriorityLevels
    ) || expected == Method::PATCH
        || (expected == Method::PUT && matches!(endpoint, Endpoint::VolumeMove))
        // The ID of a move already says which one is meant, and the volume's
        // version changes with every step of it.
        || (expected == Method::DELETE
            && !matches!(
                endpoint,
                Endpoint::Logout | Endpoint::ClientDevice | Endpoint::AccountClientDevice | Endpoint::VolumeMove | Endpoint::VolumeMoveCopy
            )) {
        version(&parts.headers)?
    } else {
        None
    };
    let node = cluster::node(&state, endpoint, credentials.actor, &ids).await?;
    let request = Request::from_parts(parts, body);
    if matches!(endpoint, Endpoint::ConfigureTunnel) {
        return network::configure_tunnel(&state, credentials.actor, id, clock_frozen, request)
            .await;
    }
    if matches!(endpoint, Endpoint::Login) {
        return identity::sign_in(&state, &credentials, &ids, request, id).await;
    }
    if matches!(endpoint, Endpoint::Password) {
        return identity::change_password(&state, credentials.actor, request, id).await;
    }
    let mut sealed_request = None;
    let (actor, mutation) = if matches!(endpoint, Endpoint::SealSecret) {
        let actor = credentials.actor;
        let (mutation, fingerprint) =
            storage::seal(&state, actor, &ids, if_match, id, request).await?;
        sealed_request = Some(fingerprint);
        (actor, mutation)
    } else if matches!(endpoint, Endpoint::DatabaseRunning) {
        let actor = credentials.actor;
        (
            actor,
            storage::set_running(&state, actor, &ids, (id, if_match), request).await?,
        )
    } else if matches!(endpoint, Endpoint::HostnameVerification) {
        let actor = credentials.actor;
        (
            actor,
            network::verify_hostname(&state, actor, &ids, if_match, id).await?,
        )
    } else if matches!(endpoint, Endpoint::Setup) {
        identity::redeem_setup(&state, request, credentials.actor).await?
    } else {
        (
            credentials.actor,
            input::mutation(endpoint, &expected, ids, node, request).await?,
        )
    };
    if let Mutation::StackRelease {
        project,
        name,
        action:
            action @ (canaveral_domain::StackReleaseAction::Apply { preview: true, .. }
            | canaveral_domain::StackReleaseAction::RollBack { preview: true, .. }),
    } = &mutation
    {
        let view = state
            .read(
                actor,
                QueryKind::StackReleasePreview {
                    project: *project,
                    name: name.clone(),
                    action: Box::new(action.clone()),
                },
            )
            .await?
            .value;
        return match view {
            View::StackReleasePreview(outcome) => match *outcome {
                Applied::StackRelease(release) => Ok(Json(release).into_response()),
                Applied::StackReleaseRefused { reason, detail } => {
                    Ok(crate::ApiError::from(reason).with_detail(detail))
                }
                _ => Err(ErrorCode::Internal.into()),
            },
            _ => Err(ErrorCode::Internal.into()),
        };
    }
    let fingerprint = match sealed_request {
        Some(fingerprint) => fingerprint,
        None => input::fingerprint(&mutation, actor, if_match)?,
    };
    let mutation = network::bind_tunnel_intent(mutation);
    let mutation = compute::protect_vm_create(state.store.as_ref(), mutation).await?;
    let command = CommandV2 {
        actor,
        at: now(),
        operation: Some(Operation { id, fingerprint }),
        if_match,
        mutation,
    };
    let outcome = if clock_frozen {
        state
            .replay(command)
            .await?
            .ok_or(ErrorCode::EphemeralClockUnavailable)?
    } else if let Err(refused) = network::admit(&state, &command).await {
        // A retry of an operation committed before its hostname was reserved
        // still gets its receipt; only new work is refused.
        state.replay(command).await?.ok_or(refused)?
    } else {
        match state.propose(command).await {
            Err(error)
                if matches!(endpoint, Endpoint::TunnelProvider)
                    && error.0 == ErrorCode::TunnelProviderInUse =>
            {
                let detail = network::tunnel_removal_detail(&state, actor).await?;
                return Ok(error.with_detail(detail));
            }
            outcome => outcome?,
        }
    };
    let (outcome, expiry) = match outcome {
        Applied::Timed {
            outcome,
            expires_at,
        } => (*outcome, Some(expires_at)),
        other => (other, None),
    };
    let outcome = match network::applied(outcome) {
        Ok(response) => return Ok(response),
        Err(outcome) => *outcome,
    };
    let outcome = match environment::applied(outcome) {
        Ok(response) => return Ok(response),
        Err(outcome) => *outcome,
    };
    match outcome {
        Applied::StackRelease(release) => Ok(Json(release).into_response()),
        Applied::StackReleaseRefused { reason, detail } => {
            Ok(crate::ApiError::from(reason).with_detail(detail))
        }
        Applied::PermanentVersionConflict { version } => {
            let mut response = crate::ApiError::from(ErrorCode::VersionConflict).into_response();
            set_etag(&mut response, version);
            Ok(response)
        }
        Applied::PermanentReceipt { version } => {
            // These change what is there.
            let changes = matches!(
                endpoint,
                Endpoint::VolumeMove | Endpoint::DatabaseRunning | Endpoint::ServiceRollback
            );
            let status = if expected == Method::PUT && !changes {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let mut response = (status, Json(json!({ "version": version }))).into_response();
            set_etag(&mut response, version);
            Ok(response)
        }
        Applied::Resource(resource) => {
            let status = if expected == Method::PUT
                && !(environment::replies_ok(endpoint)
                    || cluster::replies_ok(endpoint)
                    || matches!(
                        endpoint,
                        Endpoint::PermanentManagement(_)
                            | Endpoint::VolumeManagement
                            | Endpoint::ServiceRollback
                            | Endpoint::DatabaseRunning
                            | Endpoint::VolumeMove
                            | Endpoint::VolumeSnapshotSchedule
                    )) {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            timed_resource_response(&state, status, resource, expiry, None).await
        }
        Applied::Empty => {
            let mut response = StatusCode::NO_CONTENT.into_response();
            if matches!(endpoint, Endpoint::Logout) && credentials.cookie {
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, auth::cookie("", 0, state.config.secure));
            }
            if expiry.is_some() {
                timing_headers(&state, &mut response, expiry).await?;
            }
            Ok(response)
        }
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn timed_resource_response<S: Store>(
    state: &State<S>,
    status: StatusCode,
    resource: Resource,
    fallback: Option<Timestamp>,
    offers: Option<&crate::ephemeral_scheduler::Offers>,
) -> ApiResult<Response> {
    let expires_at = match &resource {
        Resource::Ephemeral(value) => {
            Some(value.lease.map_or(value.spec.queue_deadline, |lease| {
                lease.kept_until.unwrap_or(lease.deadline)
            }))
        }
        Resource::JoinToken(value) => Some(value.expires_at),
        Resource::SetupAudit(value) => Some(value.expires_at),
        _ => fallback,
    };
    let mut response = resource_response(status, resource, offers)?;
    if expires_at.is_some() {
        timing_headers(state, &mut response, expires_at).await?;
    }
    Ok(response)
}

pub(crate) async fn timing_headers<S: Store>(
    state: &State<S>,
    response: &mut Response,
    expires_at: Option<Timestamp>,
) -> ApiResult<()> {
    let View::Clock(at) = state.read(Actor::Internal, QueryKind::Clock).await?.value else {
        return Err(ErrorCode::Internal.into());
    };
    response
        .headers_mut()
        .insert("canaveral-logical-time", header::HeaderValue::from(at));
    if let Some(expires_at) = expires_at {
        response.headers_mut().insert(
            "canaveral-expires-at",
            header::HeaderValue::from(expires_at),
        );
        response.headers_mut().insert(
            "canaveral-remaining-seconds",
            header::HeaderValue::from(expires_at.saturating_sub(at)),
        );
    }
    Ok(())
}

fn operation_id(headers: &axum::http::HeaderMap) -> ApiResult<Uuid> {
    auth::single_header(headers, "operation-id", ErrorCode::InvalidRequest)?
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| ErrorCode::InvalidRequest.into())
}

fn version(headers: &axum::http::HeaderMap) -> ApiResult<Option<u64>> {
    let bad = ErrorCode::InvalidRequest;
    let Some(value) = auth::single_header(headers, "if-match", bad)? else {
        return Ok(None);
    };
    let version = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.starts_with('0') && s.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .ok_or(bad)?;
    Ok(Some(version))
}

pub(crate) fn source(extensions: &Extensions) -> IpAddr {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |info| {
            info.0.ip().to_canonical()
        })
}

pub(crate) async fn body<T: DeserializeOwned>(request: Request) -> ApiResult<T> {
    bounded_body(request, 16 * 1024).await
}

pub(crate) async fn bounded_body<T: DeserializeOwned>(
    request: Request,
    limit: usize,
) -> ApiResult<T> {
    let bytes = bounded_bytes(request, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| ErrorCode::InvalidRequest.into())
}

/// A JSON body within the limit and the body deadline, not yet decoded.
async fn bounded_bytes(request: Request, limit: usize) -> ApiResult<axum::body::Bytes> {
    let kind = auth::single_header(
        request.headers(),
        header::CONTENT_TYPE.as_str(),
        ErrorCode::UnsupportedMediaType,
    )?;
    if !kind
        .and_then(|kind| kind.split(';').next())
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ErrorCode::UnsupportedMediaType.into());
    }
    let wait = request
        .extensions()
        .get::<Limits>()
        .copied()
        .unwrap_or_default()
        .body_timeout;
    let bytes = tokio::time::timeout(wait, to_bytes(request.into_body(), limit))
        .await
        .map_err(|_| ErrorCode::RequestTimeout)?
        .map_err(|_| ErrorCode::PayloadTooLarge)?;
    Ok(bytes)
}

fn resource_response(
    status: StatusCode,
    resource: Resource,
    offers: Option<&crate::ephemeral_scheduler::Offers>,
) -> ApiResult<Response> {
    let version = resource.version();
    let mut body = resource.api_body().map_err(|_| ErrorCode::Internal)?;
    environment::annotate(&resource, &mut body, offers);
    let mut response = (status, Json(body)).into_response();
    set_etag(&mut response, version);
    Ok(response)
}

fn set_etag(response: &mut Response, version: Version) {
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{version}\"")).expect("numeric version"),
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    cursor: Option<String>,
    #[serde(default = "page_size")]
    limit: u16,
}

fn page_size() -> u16 {
    DEFAULT_PAGE_SIZE
}

/// How an owner adapter answers a read.
enum Read {
    /// Read this query and shape its view in the shared code.
    Query(QueryKind),
    /// A page of the endpoint's collection, through the shared list code.
    List,
    /// The owner shaped the response itself.
    Response(Response),
}

async fn get<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Response> {
    let offers = state.diagnostics.as_ref().map(|local| &*local.offers);
    let read = if let Some(read) = identity::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(read) = cluster::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(kind) = network::query(endpoint, ids)? {
        Read::Query(kind)
    } else if let Some(read) = storage::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(read) = compute::query(state, endpoint, ids, actor).await? {
        read
    } else if let Some(read) = container::query(state, endpoint, ids, actor, query).await? {
        read
    } else if let Some(read) = environment::query(endpoint, ids, offers)? {
        read
    } else if let Some(read) = apps::query(endpoint, ids)? {
        read
    } else {
        match endpoint {
            Endpoint::OpenApi => {
                // The contract of this build, for the callers that may read their
                // own account: the same check as getMe, whose answer is dropped.
                state.read(actor, QueryKind::Me).await?;
                let mut response = crate::openapi::OPENAPI_JSON.into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                );
                return Ok(response);
            }
            Endpoint::PermanentList(_) => Read::List,
            _ => Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?))),
        }
    };
    let kind = match read {
        Read::Query(kind) => kind,
        Read::List => return list(state, actor, endpoint.collection(ids)?, query).await,
        Read::Response(response) => return Ok(response),
    };
    let value = match network::response(state.read(actor, kind).await?.value) {
        Ok(response) => return Ok(response),
        Err(value) => *value,
    };
    match value {
        View::Resource(mut resource) => {
            if let Resource::Permanent(vm) = &mut resource {
                if vm.spec.cluster_vm() {
                    container::output::explain_renewal(state, vm).await;
                }
            }
            timed_resource_response(state, StatusCode::OK, resource, None, offers).await
        }
        View::ShownApps(apps) => Ok(Json(apps).into_response()),
        View::Me(me) => Ok(Json(me).into_response()),
        View::ClientDevices(items) => Ok(Json(json!({"items":items})).into_response()),
        View::ClientHistory(page) => Ok(Json(page).into_response()),
        View::SecretsKeyStatus(status) => Ok(Json(status).into_response()),
        View::RecoveryKey(status) => Ok(Json(status).into_response()),
        View::Settings(list) => {
            let version = list.version;
            let mut response = Json(list).into_response();
            set_etag(&mut response, version);
            Ok(response)
        }
        View::VolumeRecovery(status) => Ok(Json(status).into_response()),
        View::VolumeMovePreview(preview) => Ok(Json(preview).into_response()),
        View::VolumeSnapshotPreview(preview) => Ok(Json(preview).into_response()),
        View::NodeUsage(usage) => Ok(Json(usage).into_response()),
        View::JoinMaterial(mut material) => {
            if let Some(probe) = state
                .diagnostics
                .as_ref()
                .and_then(|config| config.join_material)
            {
                material = probe(&state.store).await?;
            } else if let Some(address) = state
                .diagnostics
                .as_ref()
                .and_then(|config| config.enrolment_address)
            {
                material.endpoints = vec![address];
            }
            if material.endpoints.is_empty() || material.authorities.is_empty() {
                return Err(ErrorCode::EnrolmentUnavailable.into());
            }
            Ok(Json(material).into_response())
        }
        View::WorkQueue(queue) => Ok(Json(queue).into_response()),
        View::ProjectPriority(priority) => Ok(Json(priority).into_response()),
        View::NodeMaintenance(report) => Ok(Json(report).into_response()),
        View::Placement(explanation) => Ok(Json(explanation).into_response()),
        View::EphemeralPlacement(explanation) => Ok(Json(explanation).into_response()),
        View::EphemeralChoices(items) => {
            Ok(Json(serde_json::json!({ "items": items })).into_response())
        }
        View::EphemeralPolicy(policy) => Ok(Json(policy).into_response()),
        View::ProjectCanvas(canvas) => Ok(Json(canvas).into_response()),
        View::EphemeralQueue(summary) => Ok(Json(summary).into_response()),
        _ => Err(ErrorCode::Internal.into()),
    }
}

async fn list<S: Store>(
    state: &State<S>,
    actor: Actor,
    collection: Collection,
    query: Option<&str>,
) -> ApiResult<Response> {
    let List { cursor, limit } = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let owner = state.owner(actor).await?;
    let after = match cursor {
        Some(token) => match state.sealer.open(owner, &token)? {
            Position::List {
                collection: bound,
                after,
            } if bound == collection => Some(after),
            _ => return Err(ErrorCode::CursorExpired.into()),
        },
        None => None,
    };
    let snapshot = state
        .read(
            actor,
            QueryKind::List {
                collection,
                after,
                limit,
            },
        )
        .await?;
    let View::Page(page) = snapshot.value else {
        return Err(ErrorCode::Internal.into());
    };
    let next = page
        .next_after
        .map(|after| {
            state
                .sealer
                .seal(owner, Position::List { collection, after })
        })
        .transpose()?;
    let watch = page
        .watch
        .map(|(scope, grant)| {
            state.sealer.seal(
                owner,
                Position::Watch {
                    scope,
                    grant,
                    cursor: snapshot.cursor,
                },
            )
        })
        .transpose()?;
    let offers = state.diagnostics.as_ref().map(|local| &*local.offers);
    let items = page
        .items
        .iter()
        .map(|resource| {
            let mut body = resource.api_list_body()?;
            environment::annotate(resource, &mut body, offers);
            Ok(body)
        })
        .collect::<serde_json::Result<Vec<_>>>()
        .map_err(|_| ErrorCode::Internal)?;
    Ok(Json(json!({ "items": items, "nextCursor": next, "watchCursor": watch })).into_response())
}

#[cfg(all(test, unix))]
#[path = "../../../core/api/tests/support/fragments.rs"]
mod contract_fragments;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    async fn state() -> Arc<State<MemoryStore>> {
        build_state(
            Arc::new(MemoryStore::default()),
            ApiConfig {
                origin: "http://127.0.0.1".into(),
                secure: false,
                limits: Limits::default(),
                change_signal: ChangeSignal::default(),
            },
            None,
            None,
        )
        .await
        .unwrap()
    }

    fn config() -> ApiConfig {
        ApiConfig {
            origin: "http://127.0.0.1".into(),
            secure: false,
            limits: Limits::default(),
            change_signal: ChangeSignal::default(),
        }
    }

    #[tokio::test]
    async fn every_capability_ports_variant_builds_a_router() {
        // The channel variant needs a control node's credentials and a host
        // listener; the capability route channel tests build it through
        // build with `CapabilityPorts::Channel`.
        let refusing = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Refusing,
        };
        let _router = build(refusing, config(), None).await.unwrap();
        let (_stop, shutdown) = tokio::sync::watch::channel(());
        let local = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Local {
                node: NodeActor {
                    node_id: Uuid::from_u128(1),
                    incarnation: 1,
                },
                connector: Arc::new(crate::access::RefusingConnector),
            },
        };
        let _router = build(local, config(), Some(shutdown)).await.unwrap();
    }

    #[tokio::test]
    async fn a_local_connector_needs_a_shutdown_signal() {
        let local = ApiPorts {
            store: Arc::new(MemoryStore::default()),
            diagnostics: None,
            capabilities: CapabilityPorts::Local {
                node: NodeActor {
                    node_id: Uuid::from_u128(1),
                    incarnation: 1,
                },
                connector: Arc::new(crate::access::RefusingConnector),
            },
        };
        assert!(matches!(
            build(local, config(), None).await,
            Err(ErrorCode::Internal)
        ));
    }

    #[tokio::test]
    async fn refusing_ports_name_the_refusing_connector() {
        // A lease check precedes the connector in an advertisement, and the
        // fixture store holds no lease, so the connector that the Refusing
        // variant installs is asked directly. The state builds without any
        // connector being supplied.
        let store = Arc::new(MemoryStore::default());
        let ports = ApiPorts {
            store: store.clone(),
            diagnostics: None,
            capabilities: CapabilityPorts::Refusing,
        };
        build_state_with_connector(ports, config(), None)
            .await
            .unwrap();
        // The same constructor the Refusing arm calls; the hop's own
        // connector is what answers.
        let hop = refusing_hop(&store, None, &config(), None).await;
        let target = LeaseTarget {
            scope: LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(1),
                    project_id: Uuid::from_u128(2),
                },
                request_id: Uuid::from_u128(3),
                lease_id: Uuid::from_u128(4),
            },
            node: NodeActor {
                node_id: Uuid::from_u128(5),
                incarnation: 1,
            },
        };
        let refusal = hop.connector.connect(target).await;
        assert_eq!(
            refusal.err().map(|code| code.code()),
            Some(ErrorCode::CapabilityUnavailable.code())
        );
    }

    #[tokio::test]
    async fn saturated_setup_pool_cannot_starve_sign_in_or_spend_account_budget() {
        let state = state().await;
        let account = Uuid::new_v4();
        let request = || {
            Request::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "accountId": account, "password": "test password", "delivery": "bearer",
                    })
                    .to_string(),
                ))
                .unwrap()
        };
        let source = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let busy = Arc::clone(&state.sign_in_slots)
            .acquire_many_owned(auth::SIGN_IN_SLOTS as u32)
            .await
            .unwrap();
        for _ in 0..6 {
            let error = auth::sign_in(&state, request(), source, Uuid::new_v4(), Uuid::new_v4())
                .await
                .err()
                .unwrap();
            assert_eq!(error.0, ErrorCode::Unavailable);
        }
        drop(busy);
        let _setup_busy = Arc::clone(&state.setup_slots)
            .acquire_many_owned(auth::SETUP_SLOTS as u32)
            .await
            .unwrap();
        assert_eq!(
            auth::sign_in(&state, request(), source, Uuid::new_v4(), Uuid::new_v4())
                .await
                .err()
                .unwrap()
                .0,
            ErrorCode::InvalidCredentials,
        );
        let body = json!({
            "token": CredentialKind::Setup.generate().unwrap(),
            "displayName": "Test person",
            "password": "a fixture password",
        });
        let setup = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(
            identity::redeem(&state, setup, Actor::Anonymous, source)
                .await
                .err()
                .unwrap()
                .0,
            ErrorCode::InvalidCredentials
        );
    }

    #[test]
    fn bind_reports_missing_duplicate_unknown_and_misplaced_bindings() {
        let operations = &canaveral_api::OPERATIONS[..2];
        let (one, two) = (operations[0].id, operations[1].id);
        let unknown = canaveral_api::OPERATIONS[2].id;
        let (owner_one, owner_two) = (operations[0].owner, operations[1].owner);
        let first = (one, Endpoint::Watch);
        let second = (two, Endpoint::Watch);
        let unbound = |operation_id, kind| Err(Unbound { operation_id, kind });
        assert_eq!(
            bind(operations, &[(owner_one, &[first])]),
            unbound(two, UnboundKind::Missing)
        );
        assert_eq!(
            bind(
                operations,
                &[(owner_one, &[first, second]), (owner_one, &[first])]
            ),
            unbound(one, UnboundKind::Duplicate)
        );
        assert_eq!(
            bind(
                operations,
                &[(owner_one, &[first, (unknown, Endpoint::Watch)])]
            ),
            unbound(unknown, UnboundKind::Unknown)
        );
        assert_eq!(
            bind(operations, &[("noSuchOwner", &[first])]),
            unbound(one, UnboundKind::WrongOwner)
        );
        let groups: Vec<(&str, Vec<Binding>)> = if owner_one == owner_two {
            vec![(owner_one, vec![second, first])]
        } else {
            vec![(owner_one, vec![first]), (owner_two, vec![second])]
        };
        let groups: Vec<(&str, &[Binding])> = groups
            .iter()
            .map(|(owner, group)| (*owner, group.as_slice()))
            .collect();
        let bound = bind(operations, &groups).unwrap();
        assert_eq!(
            bound,
            vec![
                (&operations[0], Endpoint::Watch),
                (&operations[1], Endpoint::Watch)
            ]
        );
    }

    #[test]
    fn every_contract_operation_is_bound() {
        let bound = bind(canaveral_api::OPERATIONS, BINDINGS).unwrap();
        assert_eq!(bound.len(), canaveral_api::OPERATIONS.len());
    }

    /// Each owner group binds exactly the operations of its local fragment.
    #[cfg(unix)]
    #[test]
    fn owner_groups_match_fragments() {
        use std::collections::BTreeSet;
        let mut fragments = BTreeSet::new();
        for &(owner, source) in contract_fragments::FRAGMENTS {
            let fragment: serde_json::Value = serde_yaml_ng::from_str(source).unwrap();
            let operations: BTreeSet<&str> = fragment
                .get("paths")
                .and_then(serde_json::Value::as_object)
                .into_iter()
                .flat_map(|paths| paths.values())
                .filter_map(serde_json::Value::as_object)
                .flat_map(|methods| methods.values())
                .filter_map(|operation| operation.get("operationId")?.as_str())
                .collect();
            let group: BTreeSet<&str> = BINDINGS
                .iter()
                .filter(|(name, _)| *name == owner)
                .flat_map(|(_, group)| group.iter().map(|(operation_id, _)| operation_id.as_str()))
                .collect();
            assert_eq!(group, operations, "{owner}");
            fragments.insert(owner);
        }
        assert!(fragments.contains("root"));
        for (owner, _) in BINDINGS {
            assert!(fragments.contains(*owner), "{owner} has no fragment");
        }
    }

    fn all_ids() -> Ids {
        let id = |n| Some(Uuid::from_u128(n));
        Ids {
            node_id: id(1),
            join_token_id: id(2),
            request_id: id(3),
            resource_id: id(4),
            model_id: id(13),
            organisation_id: id(5),
            organisation_member_id: id(6),
            setup_id: id(7),
            operator_id: id(7),
            project_id: id(8),
            project_member_id: id(9),
            key_id: id(10),
            port_name: Some("http".into()),
            session_id: id(11),
            account_id: id(14),
            device_id: id(15),
            lease_id: id(12),
            move_id: id(13),
            capability_operation: Some("files.read".into()),
        }
    }

    /// Whether `owner`'s adapter reads or decodes the endpoint of one bound
    /// operation. An error still counts: the adapter answered it.
    async fn adapter_serves(
        state: &State<MemoryStore>,
        owner: &str,
        operation_id: OperationId,
        endpoint: Endpoint,
    ) -> bool {
        let operation = canaveral_api::OPERATIONS
            .iter()
            .find(|operation| operation.id == operation_id)
            .unwrap();
        let method = Method::from_bytes(operation.method.as_str().as_bytes()).unwrap();
        let ids = all_ids();
        let actor = Actor::Anonymous;
        if method == Method::GET {
            let read = match owner {
                "identity" => identity::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "cluster" => cluster::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "network" => network::query(endpoint, &ids).map(|read| read.is_some()),
                "storage" => storage::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "compute" => compute::query(state, endpoint, &ids, actor)
                    .await
                    .map(|read| read.is_some()),
                "container" => container::query(state, endpoint, &ids, actor, None)
                    .await
                    .map(|read| read.is_some()),
                "environment" => {
                    environment::query(endpoint, &ids, None).map(|read| read.is_some())
                }
                "apps" => apps::query(endpoint, &ids).map(|read| read.is_some()),
                _ => unreachable!(),
            };
            return read.unwrap_or(true);
        }
        let request = Request::builder()
            .method(method.clone())
            .body(Body::empty())
            .unwrap();
        let decoded = match owner {
            "identity" => identity::mutation(endpoint, &method, &ids, request).await,
            "cluster" => cluster::mutation(endpoint, &method, &ids, None, request).await,
            "network" => network::mutation(endpoint, &method, &ids, request).await,
            "storage" => storage::mutation(endpoint, &method, &ids, request).await,
            "compute" => compute::mutation(endpoint, &method, &ids, request).await,
            "container" => container::mutation(endpoint, &method, &ids, request).await,
            "environment" => environment::mutation(endpoint, &method, &ids, request).await,
            "apps" => apps::mutation(endpoint, &method, &ids, request).await,
            _ => unreachable!(),
        };
        decoded.is_ok()
    }

    async fn adapter_serves_its_group(owner: &str, group: &[Binding], special: &[Endpoint]) {
        let state = state().await;
        for &(operation_id, endpoint) in group {
            let served = adapter_serves(&state, owner, operation_id, endpoint).await;
            assert!(
                served != special.contains(&endpoint),
                "{owner} {operation_id:?}: served by the adapter {served}"
            );
        }
    }

    #[tokio::test]
    async fn identity_adapter_serves_every_identity_operation() {
        adapter_serves_its_group("identity", identity::BINDINGS, identity::SPECIAL).await;
    }

    #[tokio::test]
    async fn cluster_adapter_serves_every_cluster_operation() {
        adapter_serves_its_group("cluster", cluster::BINDINGS, cluster::SPECIAL).await;
    }

    #[tokio::test]
    async fn network_adapter_serves_every_network_operation() {
        adapter_serves_its_group("network", network::BINDINGS, network::SPECIAL).await;
    }

    #[tokio::test]
    async fn storage_adapter_serves_every_storage_operation() {
        adapter_serves_its_group("storage", storage::BINDINGS, storage::SPECIAL).await;
    }

    #[tokio::test]
    async fn compute_adapter_serves_every_compute_operation() {
        adapter_serves_its_group("compute", compute::BINDINGS, compute::SPECIAL).await;
    }

    #[tokio::test]
    async fn container_adapter_serves_every_container_operation() {
        adapter_serves_its_group("container", container::BINDINGS, container::SPECIAL).await;
    }

    #[tokio::test]
    async fn environment_adapter_serves_every_environment_operation() {
        adapter_serves_its_group("environment", environment::BINDINGS, environment::SPECIAL).await;
    }

    #[tokio::test]
    async fn apps_adapter_serves_every_app_operation() {
        adapter_serves_its_group("apps", apps::BINDINGS, apps::SPECIAL).await;
    }

    fn group_ids(group: &[Binding]) -> Vec<&str> {
        let mut ids: Vec<&str> = group.iter().map(|(id, _)| id.as_str()).collect();
        ids.sort_unstable();
        ids
    }

    /// Each of these owners binds exactly the operations of its fragment and
    /// each one is a public route: the internal commands have no path.
    #[test]
    fn storage_compute_container_and_environment_bind_exactly_their_operations() {
        let expected: [(&[Binding], &[&str]); 4] = [
            (
                storage::BINDINGS,
                &[
                    "addModel",
                    "bindDatabase",
                    "cancelVolumeMove",
                    "clearVolumeHold",
                    "createDatabase",
                    "createSecret",
                    "createVolume",
                    "createVolumeSnapshot",
                    "deleteDatabase",
                    "deleteSecret",
                    "deleteVolume",
                    "deleteVolumeSnapshot",
                    "discardVolumeCopy",
                    "editVolume",
                    "getDatabase",
                    "getModel",
                    "getSecret",
                    "getSecretsKey",
                    "getVolume",
                    "getVolumeRecovery",
                    "getVolumeSnapshot",
                    "listDatabases",
                    "listModels",
                    "listSecrets",
                    "listVolumeSnapshots",
                    "listVolumes",
                    "lookUpModel",
                    "manageVolume",
                    "previewVolumeMove",
                    "previewVolumeSnapshot",
                    "removeModel",
                    "removeVolumeMoveCopy",
                    "removeVolumeSnapshotSchedule",
                    "replaceSecret",
                    "replaceSecretsKey",
                    "setDatabaseRunning",
                    "setModelNodes",
                    "setVolumeSnapshotSchedule",
                    "startVolumeMove",
                ],
            ),
            (
                compute::BINDINGS,
                &[
                    "addSystemImage",
                    "createVm",
                    "deleteVm",
                    "editVm",
                    "getVm",
                    "listSystemImages",
                    "listVms",
                    "manageVm",
                    "openVmScreen",
                    "openVmSsh",
                    "removeSystemImage",
                ],
            ),
            (
                container::BINDINGS,
                &[
                    "connectService",
                    "createService",
                    "deleteService",
                    "editService",
                    "getService",
                    "getServiceLogs",
                    "getServiceMetrics",
                    "installStackRelease",
                    "listServiceVersions",
                    "listServices",
                    "listStackReleases",
                    "lookupImage",
                    "manageService",
                    "restartService",
                    "rollBackService",
                ],
            ),
            (
                environment::BINDINGS,
                &[
                    "cancelEphemeral",
                    "explainEphemeral",
                    "getEphemeral",
                    "getEphemeralQueue",
                    "getOrganisationEphemeralCeiling",
                    "getOrganisationEphemeralPolicy",
                    "getProjectEphemeralPolicy",
                    "listEphemeral",
                    "listEphemeralChoices",
                    "pauseEphemeral",
                    "releaseEphemeral",
                    "renewEphemeral",
                    "resumeEphemeral",
                    "setOrganisationEphemeralCeiling",
                    "setOrganisationEphemeralPolicy",
                    "setProjectEphemeralPolicy",
                    "submitEphemeral",
                ],
            ),
        ];
        for (group, operations) in expected {
            assert_eq!(group_ids(group), operations);
            for (operation_id, _) in group {
                assert!(
                    canaveral_api::OPERATIONS
                        .iter()
                        .any(|operation| operation.id == *operation_id),
                    "{operation_id:?} has no route"
                );
            }
        }
    }
}
