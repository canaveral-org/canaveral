//! Cluster's HTTP adapter: the operations of `src/core/cluster/placement/api/cluster.yaml`.
//!
//! The installation, nodes, join tokens and material, control membership,
//! node defaults, placement and node usage. The shared code in `api.rs`
//! keeps the order of the checks, paging, timing headers and response
//! shaping; this module decodes Cluster's reads and commands and holds
//! Cluster's hidden-error rules. The internal enrolment, placement, renewal,
//! checkpoint and control-request protocols are not part of the contract and
//! are not served here.

mod direct;
mod metrics;
mod plugins;
pub(super) mod system;

pub use direct::machine_router;

use super::{Binding, Endpoint, Ids, Read, State, body, input::Decoded, input::name, required};
use crate::{ApiResult, auth::token_verifier, diagnostics};
use axum::{extract::Request, http::Method, response::Response};
use canaveral_api::OperationId;
use canaveral_domain::{
    settings::{SettingLimits, SettingsPlace},
    *,
};
use serde::Deserialize;
use uuid::Uuid;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::GetInstallation, Endpoint::Installation),
    (OperationId::EditInstallation, Endpoint::Installation),
    (
        OperationId::GetInstallationDiagnostics,
        Endpoint::Diagnostics,
    ),
    (OperationId::GetControlSet, Endpoint::ControlSet),
    (
        OperationId::ManageControlMembership,
        Endpoint::ControlMembership,
    ),
    (OperationId::ExplainPlacement, Endpoint::Placement),
    (OperationId::ListNodes, Endpoint::Nodes),
    (OperationId::GetNodeUsage, Endpoint::NodeUsage),
    (OperationId::GetWorkQueue, Endpoint::WorkQueue),
    (OperationId::GetNodeMaintenance, Endpoint::NodeMaintenance),
    (OperationId::GetProjectWorkQueue, Endpoint::ProjectWorkQueue),
    (OperationId::GetPriorityLevels, Endpoint::PriorityLevels),
    (OperationId::SetPriorityLevels, Endpoint::PriorityLevels),
    (OperationId::GetProjectPriority, Endpoint::ProjectPriority),
    (
        OperationId::SetProjectPriorityMaximum,
        Endpoint::PriorityMaximum,
    ),
    (OperationId::SetWorkPriority, Endpoint::WorkPriority),
    (OperationId::ListNodeMetrics, Endpoint::NodesMetrics),
    (OperationId::GetNodeMetrics, Endpoint::NodeMetrics),
    (OperationId::GetNodeSystem, Endpoint::NodeSystem),
    (OperationId::RestartNode, Endpoint::RestartNode),
    (OperationId::UpdateNodeSystem, Endpoint::UpdateNodeSystem),
    (
        OperationId::SetNodeUpdateSettings,
        Endpoint::NodeUpdateSettings,
    ),
    (OperationId::SetNodeRuntimes, Endpoint::NodeRuntimes),
    (OperationId::GoBackNodeSystem, Endpoint::GoBackNodeSystem),
    (OperationId::ShutDownNode, Endpoint::ShutDownNode),
    (OperationId::ListNodeServices, Endpoint::NodeServices),
    (
        OperationId::RestartNodeService,
        Endpoint::RestartNodeService,
    ),
    (OperationId::ReadNodeLog, Endpoint::NodeLog),
    (OperationId::GetNodeHardware, Endpoint::NodeHardware),
    (OperationId::GetNodeNetwork, Endpoint::NodeNetwork),
    (OperationId::SetNodeNetwork, Endpoint::SetNodeNetwork),
    (OperationId::KeepNodeNetwork, Endpoint::KeepNodeNetwork),
    (OperationId::GetJoinMaterial, Endpoint::JoinMaterial),
    (OperationId::GetNode, Endpoint::Node),
    (OperationId::EditNode, Endpoint::Node),
    (OperationId::RemoveNode, Endpoint::RemoveNode),
    (OperationId::GetNodeDefaults, Endpoint::NodeDefaults),
    (OperationId::SetNodeDefaults, Endpoint::NodeDefaults),
    (OperationId::ListPlugins, Endpoint::Plugins),
    (OperationId::ListSettings, Endpoint::Settings),
    (OperationId::ChangeSetting, Endpoint::Settings),
    (OperationId::ListNodeSettings, Endpoint::NodeSettings),
    (OperationId::ChangeNodeSetting, Endpoint::NodeSettings),
    (OperationId::ListProjectSettings, Endpoint::ProjectSettings),
    (OperationId::ChangeProjectSetting, Endpoint::ProjectSettings),
    (OperationId::ListSettingChanges, Endpoint::SettingChanges),
    (
        OperationId::ListProjectSettingChanges,
        Endpoint::ProjectSettingChanges,
    ),
    (OperationId::GetRecoveryKey, Endpoint::RecoveryKey),
    (OperationId::RegisterRecoveryKey, Endpoint::RecoveryKey),
    (OperationId::RotateRecoveryKey, Endpoint::RecoveryKey),
    (OperationId::RotateNodeIdentity, Endpoint::NodeIdentity),
    (OperationId::SetNodePlacement, Endpoint::NodePlacement),
    (OperationId::ListJoinTokens, Endpoint::JoinTokens),
    (OperationId::CreateJoinToken, Endpoint::JoinToken),
    (OperationId::RevokeJoinToken, Endpoint::JoinToken),
];

/// Endpoints that answer an anonymous caller with 404 instead of 401.
pub(super) const HIDES_UNAUTHENTICATED: &[Endpoint] = &[
    Endpoint::NodeIdentity,
    Endpoint::NodePlacement,
    Endpoint::NodeUsage,
    Endpoint::NodesMetrics,
    Endpoint::NodeMetrics,
    Endpoint::NodeSystem,
    Endpoint::RestartNode,
    Endpoint::UpdateNodeSystem,
    Endpoint::NodeUpdateSettings,
    Endpoint::NodeRuntimes,
    Endpoint::GoBackNodeSystem,
    Endpoint::ShutDownNode,
    Endpoint::NodeServices,
    Endpoint::RestartNodeService,
    Endpoint::NodeLog,
    Endpoint::NodeHardware,
    Endpoint::NodeNetwork,
    Endpoint::SetNodeNetwork,
    Endpoint::KeepNodeNetwork,
    Endpoint::JoinMaterial,
    Endpoint::NodeDefaults,
    Endpoint::Settings,
    Endpoint::NodeSettings,
    Endpoint::SettingChanges,
    Endpoint::JoinTokens,
    Endpoint::JoinToken,
    Endpoint::RemoveNode,
];

/// Endpoints whose unreadable credentials are answered with 404, so only an
/// operator learns that the control plane answers them.
pub(super) const HIDES_AUTHENTICATION_FAILURE: &[Endpoint] = &[
    Endpoint::Diagnostics,
    Endpoint::ControlSet,
    Endpoint::ControlMembership,
];

/// Endpoints served outside `query` and `mutation`: control membership,
/// through `require_membership_operator` and `manage_membership`, and what a
/// machine does itself, through `system::change`.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[
    Endpoint::ControlMembership,
    Endpoint::RestartNode,
    Endpoint::UpdateNodeSystem,
    Endpoint::NodeUpdateSettings,
    Endpoint::NodeRuntimes,
    Endpoint::GoBackNodeSystem,
    Endpoint::ShutDownNode,
    Endpoint::RestartNodeService,
    Endpoint::SetNodeNetwork,
    Endpoint::KeepNodeNetwork,
];

/// Cluster's PUT endpoints that replace part of an existing resource and
/// answer 200 with it, not 201.
pub(super) fn replies_ok(endpoint: Endpoint) -> bool {
    matches!(endpoint, Endpoint::NodePlacement | Endpoint::PriorityLevels)
}

/// Cluster's reads. `None` for an endpoint Cluster does not read.
pub(super) async fn query<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::Installation => Read::Query(QueryKind::Get(Subject::Installation)),
        Endpoint::NodeDefaults => Read::Query(QueryKind::NodeDefaults),
        Endpoint::RecoveryKey => Read::Query(QueryKind::RecoveryKey),
        Endpoint::Placement => Read::Query(QueryKind::ExplainPlacement(placement_request(query)?)),
        Endpoint::WorkQueue => Read::Query(QueryKind::WorkQueue),
        Endpoint::NodeMaintenance => Read::Query(QueryKind::NodeMaintenance),
        Endpoint::ProjectWorkQueue => Read::Query(QueryKind::ProjectWorkQueue(ids.project()?)),
        Endpoint::PriorityLevels => Read::Query(QueryKind::PriorityLevels),
        Endpoint::ProjectPriority => Read::Query(QueryKind::ProjectPriority(ids.project()?)),
        Endpoint::NodeUsage => Read::Query(QueryKind::NodeUsage {
            node_id: required(ids.node_id)?,
        }),
        Endpoint::NodesMetrics => Read::Response(metrics::all(state, actor, query).await?),
        Endpoint::NodeMetrics => Read::Response(metrics::one(state, actor, ids, query).await?),
        Endpoint::NodeSystem => Read::Response(system::read(state, actor, ids).await?),
        Endpoint::NodeServices
        | Endpoint::NodeLog
        | Endpoint::NodeHardware
        | Endpoint::NodeNetwork => {
            Read::Response(system::look(state, endpoint, actor, ids, query).await?)
        }
        Endpoint::Plugins => {
            // For whoever may read their own account, as getOpenApi.
            state.read(actor, QueryKind::Me).await?;
            Read::Response(plugins::list())
        }
        Endpoint::JoinMaterial => Read::Query(QueryKind::JoinMaterial),
        Endpoint::Diagnostics => Read::Response(diagnostics::get(state, actor).await?),
        Endpoint::ControlSet => Read::Response(diagnostics::control_set(state, actor).await?),
        Endpoint::Settings | Endpoint::NodeSettings | Endpoint::ProjectSettings => {
            Read::Query(QueryKind::Settings(settings_place(endpoint, ids)?))
        }
        Endpoint::Nodes
        | Endpoint::JoinTokens
        | Endpoint::SettingChanges
        | Endpoint::ProjectSettingChanges => Read::List,
        Endpoint::Node => Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?))),
        _ => return Ok(None),
    }))
}

fn settings_place(endpoint: Endpoint, ids: &Ids) -> ApiResult<SettingsPlace> {
    Ok(match endpoint {
        Endpoint::Settings => SettingsPlace::Cluster,
        Endpoint::NodeSettings => SettingsPlace::Machine {
            node_id: required(ids.node_id)?,
        },
        Endpoint::ProjectSettings => SettingsPlace::Project {
            project: ids.project()?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PlacementParameters {
    architecture: String,
    role: HostRole,
    bucket: Bucket,
    cpu_millicores: u64,
    memory_bytes: u64,
    disk_bytes: u64,
    gpu_memory_bytes: u64,
    #[serde(default)]
    failover: bool,
    required_node: Option<Uuid>,
    organisation_id: Option<Uuid>,
    #[serde(default)]
    workload_kind: WorkloadKind,
    #[serde(default)]
    preemptible: bool,
    excluded_nodes: Option<String>,
}

fn placement_request(query: Option<&str>) -> ApiResult<PlacementRequest> {
    let params: PlacementParameters = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let excluded_nodes = match params.excluded_nodes {
        Some(ids) => ids
            .split(',')
            .map(Uuid::parse_str)
            .collect::<Result<_, _>>()
            .map_err(|_| ErrorCode::InvalidRequest)?,
        None => Default::default(),
    };
    Ok(PlacementRequest {
        architecture: params.architecture,
        role: params.role,
        bucket: params.bucket,
        resources: Resources {
            cpu_millicores: params.cpu_millicores,
            memory_bytes: params.memory_bytes,
            disk_bytes: params.disk_bytes,
            gpu_memory_bytes: params.gpu_memory_bytes,
        },
        failover: params.failover,
        required_node: params.required_node,
        organisation_id: params.organisation_id,
        workload_kind: params.workload_kind,
        preemptible: params.preemptible,
        excluded_nodes,
    })
}

/// manageControlMembership is for operators only. An operator check that
/// cannot reach the store while membership changes are configured reports
/// the missing control quorum.
pub(super) async fn require_membership_operator<S: Store>(
    state: &State<S>,
    actor: Actor,
) -> ApiResult<()> {
    diagnostics::require_operator(state, actor, Action::ManageCluster)
        .await
        .map_err(|error| {
            if error.0 == ErrorCode::Unavailable
                && state
                    .diagnostics
                    .as_ref()
                    .is_some_and(|config| config.membership.is_some())
            {
                ErrorCode::ControlQuorumUnavailable.into()
            } else {
                error
            }
        })
}

/// manageControlMembership, after the operator check and the operation ID.
pub(super) async fn manage_membership<S: Store>(
    state: &State<S>,
    id: Uuid,
    request: Request,
) -> ApiResult<Response> {
    let request = body(request).await?;
    diagnostics::membership(state, id, request).await
}

/// The node a node command acts on, read as the caller before the command is
/// decoded. `None` for every other endpoint.
pub(super) async fn node<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    actor: Actor,
    ids: &Ids,
) -> ApiResult<Option<Node>> {
    if !matches!(
        endpoint,
        Endpoint::Node | Endpoint::NodeIdentity | Endpoint::NodePlacement | Endpoint::RemoveNode
    ) {
        return Ok(None);
    }
    let snapshot = state
        .read(
            actor,
            QueryKind::Get(Subject::Object(Endpoint::Node.object(ids)?)),
        )
        .await?;
    let View::Resource(Resource::Node(node)) = snapshot.value else {
        return Err(ErrorCode::Internal.into());
    };
    Ok(Some(node))
}

input!(Name { name: String });
input!(NodePatch {
    name: Option<String>,
    roles: Option<NodeRoles>,
    budgets: Option<NodeBudgets>,
    tenancy: Option<NodeTenancy>
});
input!(NodeDefaultsPatch {
    roles: NodeRoles,
    budgets: NodeBudgets
});
/// Read null as a value: a body without the level is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PriorityMaximumPut {
    #[serde(deserialize_with = "Option::deserialize")]
    level: Option<LevelId>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WorkPriorityPut {
    kind: LevelKind,
    id: Uuid,
    #[serde(deserialize_with = "Option::deserialize")]
    level: Option<LevelId>,
}
input!(SettingPatch {
    key: String,
    reset: Option<bool>,
    value: Option<serde_json::Value>,
    limits: Option<SettingLimits>
});
input!(NodeIdentityPatch { mesh_public_key: String, endpoints: Vec<String> });
input!(NodePlacementPut { draining: bool });
input!(JoinTokenPut { token: String, ttl_seconds: Option<u32>, name: Option<String>, roles: Option<NodeRoles> });
input!(RecoveryKeyPut { public_key: String });
input!(RecoveryKeyPatch {
    public_key: String,
    nonce: Uuid,
    signature: String
});

/// Decodes unpadded base64url into exactly `N` bytes.
fn key_bytes<const N: usize>(text: &str) -> ApiResult<[u8; N]> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| ErrorCode::InvalidRequest.into())
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RemoveQuery {
    force: bool,
}

/// Cluster's commands. `node` is the node that `node` read. The request
/// comes back for an endpoint Cluster does not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    node: Option<Node>,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (RemoveNode | JoinToken, &Method::DELETE)
        | (
            Installation | Node | NodeDefaults | NodeIdentity | Settings | NodeSettings
            | ProjectSettings | RecoveryKey,
            &Method::PATCH,
        )
        | (
            JoinToken | RecoveryKey | NodePlacement | PriorityLevels | PriorityMaximum
            | WorkPriority,
            &Method::PUT,
        ) => Ok(decode(endpoint, method, ids, node, request).await),
        _ => Err(Box::new(request)),
    }
}

async fn decode(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    node: Option<Node>,
    request: Request,
) -> ApiResult<Mutation> {
    use Endpoint::*;
    let node_actor = || {
        node.as_ref()
            .map(|node| NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            })
            .ok_or(ErrorCode::Internal)
    };
    Ok(match (endpoint, method) {
        (RemoveNode, &Method::DELETE) => {
            let RemoveQuery { force } =
                serde_urlencoded::from_str(request.uri().query().unwrap_or_default())
                    .map_err(|_| ErrorCode::InvalidRequest)?;
            Mutation::RemoveNode {
                node: node_actor()?,
                force,
            }
        }
        (JoinToken, &Method::DELETE) => Mutation::RevokeJoinToken {
            id: required(ids.join_token_id)?,
        },
        (Installation, &Method::PATCH) => Mutation::EditInstallation {
            name: name(body::<Name>(request).await?.name)?,
        },
        (Node, &Method::PATCH) => {
            let patch: NodePatch = body(request).await?;
            let node = node_actor()?;
            let new_name = patch.name.map(name).transpose()?;
            if patch.roles.is_none() && patch.budgets.is_none() && patch.tenancy.is_none() {
                Mutation::EditNode {
                    node_id: node.node_id,
                    incarnation: node.incarnation,
                    name: new_name.ok_or(ErrorCode::InvalidRequest)?,
                }
            } else {
                Mutation::ConfigureNode {
                    node,
                    name: new_name,
                    roles: patch.roles,
                    budgets: patch.budgets,
                    tenancy: patch.tenancy,
                }
            }
        }
        (PriorityLevels, &Method::PUT) => Mutation::SetPriorityLevels {
            edit: Box::new(body(request).await?),
        },
        (PriorityMaximum, &Method::PUT) => Mutation::SetProjectPriorityMaximum {
            project: ids.project()?,
            maximum: body::<PriorityMaximumPut>(request).await?.level,
        },
        (WorkPriority, &Method::PUT) => {
            let WorkPriorityPut { kind, id, level } = body(request).await?;
            Mutation::SetWorkPriority {
                project: ids.project()?,
                work_kind: kind,
                id,
                level,
            }
        }
        (NodeDefaults, &Method::PATCH) => {
            let NodeDefaultsPatch { roles, budgets } = body(request).await?;
            // The command does not check them, as voters can know other ranges.
            budgets.validate(settings::LARGEST_BUDGET)?;
            Mutation::ChangeJoinDefaults { roles, budgets }
        }
        (Settings | NodeSettings | ProjectSettings, &Method::PATCH) => {
            let patch: SettingPatch = body(request).await?;
            let place = settings_place(endpoint, ids)?;
            Mutation::ChangeSetting {
                place,
                edit: settings::edit(
                    place,
                    &patch.key,
                    patch.reset.unwrap_or_default(),
                    patch.value,
                    patch.limits,
                )?,
                key: patch.key,
            }
        }
        (NodeIdentity, &Method::PATCH) => {
            let patch: NodeIdentityPatch = body(request).await?;
            let actor = node_actor()?;
            let prior = node.ok_or(ErrorCode::Internal)?.cluster.identity;
            Mutation::RotateNodeIdentity {
                node: actor,
                identity: PublicNodeIdentity {
                    mesh_public_key: patch.mesh_public_key,
                    enrolment_public_key: prior.enrolment_public_key,
                    endpoints: patch.endpoints,
                    certificate_fingerprint: prior.certificate_fingerprint,
                    certificate_issuer: prior.certificate_issuer,
                    revision: 0,
                },
            }
        }
        (NodePlacement, &Method::PUT) => {
            let NodePlacementPut { draining } = body(request).await?;
            Mutation::SetNodeDraining {
                node: node_actor()?,
                draining,
            }
        }
        (RecoveryKey, &Method::PUT) => {
            let RecoveryKeyPut { public_key } = body(request).await?;
            Mutation::RegisterRecoveryKey {
                public_key: key_bytes(&public_key)?,
            }
        }
        (RecoveryKey, &Method::PATCH) => {
            let patch: RecoveryKeyPatch = body(request).await?;
            Mutation::RotateRecoveryKey {
                public_key: key_bytes(&patch.public_key)?,
                nonce: patch.nonce,
                signature: key_bytes(&patch.signature)?,
            }
        }
        (JoinToken, &Method::PUT) => {
            let grant: JoinTokenPut = body(request).await?;
            Mutation::CreateJoinToken {
                id: required(ids.join_token_id)?,
                verifier: token_verifier(
                    CredentialKind::Join,
                    &grant.token,
                    ErrorCode::InvalidRequest,
                )?,
                ttl_seconds: grant.ttl_seconds,
                name: grant.name.map(name).transpose()?,
                roles: grant.roles,
            }
        }
        _ => return Err(ErrorCode::Internal.into()),
    })
}
