//! Network's HTTP adapter: the operations of `src/core/networking/domain/api/network.yaml`.
//!
//! Routes, hostnames, publication and ingress. Route resources themselves are
//! permanent resources and go through the shared permanent code; this module
//! decodes the hostname and ingress reads and commands, shapes their answers
//! and runs the hostname proof.

use super::{Binding, Endpoint, Ids, State, body, required, set_etag};
use crate::ApiResult;
use axum::{
    Json,
    extract::Request,
    http::Method,
    response::{IntoResponse, Response},
};
use canaveral_api::OperationId;
use canaveral_domain::*;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

pub(crate) mod hostname;
mod tunnel;
pub(super) use tunnel::{bind_tunnel_intent, configure_tunnel, tunnel_removal_detail};

pub(super) const BINDINGS: &[Binding] = &[
    (
        OperationId::ListRoutes,
        Endpoint::PermanentList(PermanentKind::Route),
    ),
    (
        OperationId::GetRoute,
        Endpoint::PermanentItem(PermanentKind::Route),
    ),
    (
        OperationId::CreateRoute,
        Endpoint::PermanentItem(PermanentKind::Route),
    ),
    (
        OperationId::EditRoute,
        Endpoint::PermanentItem(PermanentKind::Route),
    ),
    (
        OperationId::DeleteRoute,
        Endpoint::PermanentItem(PermanentKind::Route),
    ),
    (
        OperationId::ManageRoute,
        Endpoint::PermanentManagement(PermanentKind::Route),
    ),
    (OperationId::GetTunnel, Endpoint::TunnelProvider),
    (OperationId::ConfigureTunnel, Endpoint::ConfigureTunnel),
    (OperationId::RemoveTunnelProvider, Endpoint::TunnelProvider),
    (
        OperationId::SetTunnelDelegation,
        Endpoint::TunnelDelegations,
    ),
    (
        OperationId::GetTunneledHostname,
        Endpoint::TunnelPublication,
    ),
    (
        OperationId::PublishTunneledHostname,
        Endpoint::TunnelPublication,
    ),
    (
        OperationId::WithdrawTunneledHostname,
        Endpoint::TunnelPublication,
    ),
    (OperationId::GetHostnameLimits, Endpoint::HostnameLimits),
    (OperationId::SetHostnameLimits, Endpoint::HostnameLimits),
    (
        OperationId::GetSharedWebListeners,
        Endpoint::SharedWebListeners,
    ),
    (
        OperationId::MoveHostnameAddress,
        Endpoint::HostnameAddressMove,
    ),
    (
        OperationId::SetSharedWebListeners,
        Endpoint::SharedWebListeners,
    ),
    (OperationId::GetHostname, Endpoint::Hostname),
    (OperationId::ClaimHostname, Endpoint::Hostname),
    (OperationId::WithdrawHostname, Endpoint::Hostname),
    (OperationId::VerifyHostname, Endpoint::HostnameVerification),
    (OperationId::GetIngressLimits, Endpoint::IngressLimits),
    (OperationId::SetIngressLimits, Endpoint::IngressLimits),
    (OperationId::GetIngressAddresses, Endpoint::IngressAddresses),
    (OperationId::SetIngressAddresses, Endpoint::IngressAddresses),
    (
        OperationId::GetIngressDelegation,
        Endpoint::IngressDelegation,
    ),
    (
        OperationId::SetIngressDelegation,
        Endpoint::IngressDelegation,
    ),
    (
        OperationId::GetIngressPermission,
        Endpoint::IngressPermission,
    ),
    (
        OperationId::SetIngressPermission,
        Endpoint::IngressPermission,
    ),
    (
        OperationId::GetIngressPublication,
        Endpoint::IngressPublication,
    ),
    (OperationId::PublishIngress, Endpoint::IngressPublication),
    (OperationId::WithdrawIngress, Endpoint::IngressPublication),
];

/// Endpoints served outside `query` and `mutation`: the hostname proof, run
/// by `verify_hostname`, and the route resources, which the shared
/// permanent code serves.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[
    Endpoint::HostnameVerification,
    Endpoint::ConfigureTunnel,
    Endpoint::PermanentList(PermanentKind::Route),
    Endpoint::PermanentItem(PermanentKind::Route),
    Endpoint::PermanentManagement(PermanentKind::Route),
];

fn route(ids: &Ids) -> ApiResult<Object> {
    Endpoint::PermanentItem(PermanentKind::Route).object(ids)
}

/// Network's reads. `None` for an endpoint Network does not read.
pub(super) fn query(endpoint: Endpoint, ids: &Ids) -> ApiResult<Option<QueryKind>> {
    Ok(Some(match endpoint {
        Endpoint::TunnelProvider => {
            QueryKind::Tunnel(canaveral_domain::tunnel::TunnelQuery::Operator)
        }
        Endpoint::TunnelPublication => QueryKind::Tunnel(
            canaveral_domain::tunnel::TunnelQuery::Publication(route(ids)?),
        ),
        Endpoint::HostnameLimits => QueryKind::Hostname(HostnameQuery::Limits),
        Endpoint::SharedWebListeners => QueryKind::Hostname(HostnameQuery::SharedListeners {
            node_id: required(ids.node_id)?,
        }),
        Endpoint::Hostname => QueryKind::Hostname(HostnameQuery::Status { route: route(ids)? }),
        Endpoint::IngressLimits => QueryKind::Ingress(IngressQuery::Limits),
        Endpoint::IngressAddresses => QueryKind::Ingress(IngressQuery::Addresses {
            node_id: required(ids.node_id)?,
        }),
        Endpoint::IngressDelegation => QueryKind::Ingress(IngressQuery::Delegation {
            project: ids.project()?,
        }),
        Endpoint::IngressPermission => QueryKind::Ingress(IngressQuery::Permission {
            member: Endpoint::ProjectMember.object(ids)?,
        }),
        Endpoint::IngressPublication => {
            QueryKind::Ingress(IngressQuery::Publication { route: route(ids)? })
        }
        _ => return Ok(None),
    }))
}

/// The answer to one of Network's views. The view comes back, boxed, when it is not
/// Network's.
pub(super) fn response(view: View) -> Result<Response, Box<View>> {
    Ok(match view {
        View::TunnelStatus(status) => {
            let generation = status
                .hostnames
                .first()
                .filter(|_| status.account.is_none())
                .map(|name| name.generation);
            let mut response = Json(status).into_response();
            if let Some(generation) = generation {
                set_etag(&mut response, generation);
            }
            response
        }
        View::HostnameLimits(limits) => Json(limits).into_response(),
        View::SharedWebListeners(listeners) => Json(listeners).into_response(),
        View::HostnameStatus(status) => hostname_status(*status),
        View::IngressLimits(limits) => Json(limits).into_response(),
        View::IngressAddresses(addresses) => {
            Json(json!({ "addresses": addresses })).into_response()
        }
        View::IngressDelegation(ranges) => Json(json!({ "ranges": ranges })).into_response(),
        View::IngressPermission(allowed) => Json(json!({ "allowed": allowed })).into_response(),
        View::IngressStatus(status) => ingress_status(&status),
        view => return Err(Box::new(view)),
    })
}

/// The answer to one of Network's command outcomes. The outcome comes back, boxed,
/// when it is not Network's.
pub(super) fn applied(outcome: Applied) -> Result<Response, Box<Applied>> {
    match outcome {
        Applied::HostnameStatus(status) => Ok(hostname_status(*status)),
        Applied::AbandonedTunnel(report) => Ok(Json(report).into_response()),
        Applied::IngressStatus(status) => Ok(ingress_status(&status)),
        outcome => Err(Box::new(outcome)),
    }
}

fn ingress_status(status: &IngressStatus) -> Response {
    let mut response = Json(status).into_response();
    if let Some(generation) = status.claim_generation {
        set_etag(&mut response, generation);
    }
    response
}

fn hostname_status(status: HostnameStatus) -> Response {
    let generation = status.generation;
    let mut response = Json(status).into_response();
    set_etag(&mut response, generation);
    response
}

/// verifyHostname: run the proof for the claim the caller names, then the
/// command that records it.
pub(super) async fn verify_hostname<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
    if_match: Option<Version>,
    operation_id: Uuid,
) -> ApiResult<Mutation> {
    let route = route(ids)?;
    let (verification, ownership_epoch) =
        hostname::verification(state, actor, route, if_match, operation_id).await?;
    Ok(Mutation::VerifyHostname {
        route,
        verification,
        ownership_epoch,
    })
}

/// Refuse a new route, edit or claim whose hostname new work may no longer
/// use, before it is proposed. Replicated apply keeps the hostname rules frozen
/// at `0.10.0-rc.1` so that committed entries replay unchanged on every voter;
/// the stricter rules of this release, which also reserve `cvl`, apply here.
/// An edit or a claim is judged against the route as this node last applied
/// it. The caller still answers a retry of an operation that already committed
/// with its receipt.
pub(super) async fn admit<S: Store>(
    state: &State<S>,
    command: &CommandV2,
) -> Result<(), ErrorCode> {
    let target = match &command.mutation {
        Mutation::EditPermanent { object, .. }
        | Mutation::ClaimHostname { route: object, .. }
        | Mutation::Tunnel {
            command: canaveral_domain::tunnel::TunnelMutation::Claim { route: object, .. },
        } if matches!(
            object.collection,
            Collection::Permanent {
                resource_kind: PermanentKind::Route,
                ..
            }
        ) =>
        {
            Some(*object)
        }
        _ => None,
    };
    let current = match target {
        Some(object) => match state
            .read(command.actor, QueryKind::Get(Subject::Object(object)))
            .await
            .map(|read| read.value)
        {
            Ok(View::Resource(Resource::Permanent(row))) => Some(row),
            _ => None,
        },
        None => None,
    };
    canaveral_domain::network::admit_hostnames(command, current.as_deref())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IngressAddressInput {
    addresses: Vec<std::net::IpAddr>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IngressDelegationInput {
    ranges: Vec<IngressPortRange>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IngressPermissionInput {
    allowed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IngressPublishInput {
    binds: Vec<IngressBind>,
    route_generation: Version,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HostnameClaimInput {
    route_generation: Version,
    nodes: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HostnameAddressMoveInput {
    source_node_id: Uuid,
    target_node_id: Uuid,
    address: std::net::IpAddr,
}

/// Network's commands. The request comes back for an endpoint Network does
/// not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> super::input::Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (TunnelProvider, &Method::DELETE)
        | (TunnelDelegations, &Method::PUT)
        | (TunnelPublication, &Method::PUT | &Method::DELETE) => {
            Ok(tunnel::mutation(endpoint, method, ids, request).await)
        }
        (
            HostnameLimits | SharedWebListeners | HostnameAddressMove | Hostname | IngressLimits
            | IngressAddresses | IngressDelegation | IngressPermission | IngressPublication,
            &Method::PUT,
        )
        | (Hostname | IngressPublication, &Method::DELETE) => {
            Ok(decode(endpoint, method, ids, request).await)
        }
        _ => Err(Box::new(request)),
    }
}

async fn decode(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> ApiResult<Mutation> {
    use Endpoint::*;
    Ok(match (endpoint, method) {
        (HostnameLimits, &Method::PUT) => Mutation::SetHostnameLimits {
            limits: body(request).await?,
        },
        (SharedWebListeners, &Method::PUT) => {
            let mut listeners: canaveral_domain::SharedWebListeners = body(request).await?;
            listeners.addresses.sort_unstable();
            listeners.ports.sort_unstable();
            Mutation::SetSharedWebListeners {
                node_id: required(ids.node_id)?,
                listeners,
            }
        }
        (HostnameAddressMove, &Method::PUT) => {
            let input: HostnameAddressMoveInput = body(request).await?;
            Mutation::MoveHostnameAddress {
                route: route(ids)?,
                source_node_id: input.source_node_id,
                target_node_id: input.target_node_id,
                address: input.address,
            }
        }
        (Hostname, &Method::PUT) => {
            let mut input: HostnameClaimInput = body(request).await?;
            input.nodes.sort_unstable();
            Mutation::ClaimHostname {
                route: route(ids)?,
                route_generation: input.route_generation,
                nodes: input.nodes,
            }
        }
        (Hostname, &Method::DELETE) => Mutation::WithdrawHostname { route: route(ids)? },
        (IngressLimits, &Method::PUT) => Mutation::SetIngressLimits {
            limits: body(request).await?,
        },
        (IngressAddresses, &Method::PUT) => {
            let mut input: IngressAddressInput = body(request).await?;
            input.addresses.sort_unstable();
            Mutation::SetIngressAddresses {
                node_id: required(ids.node_id)?,
                addresses: input.addresses,
            }
        }
        (IngressDelegation, &Method::PUT) => {
            let mut input: IngressDelegationInput = body(request).await?;
            input.ranges.sort_unstable();
            Mutation::SetIngressDelegation {
                project: ids.project()?,
                ranges: input.ranges,
            }
        }
        (IngressPermission, &Method::PUT) => {
            let input: IngressPermissionInput = body(request).await?;
            Mutation::SetIngressPermission {
                member: ProjectMember.object(ids)?,
                allowed: input.allowed,
            }
        }
        (IngressPublication, &Method::PUT) => {
            let mut input: IngressPublishInput = body(request).await?;
            input.binds.sort_by_key(|bind| bind.node_id);
            for bind in &mut input.binds {
                bind.addresses.sort_unstable();
            }
            Mutation::PublishIngress {
                route: route(ids)?,
                binds: input.binds,
                route_generation: input.route_generation,
            }
        }
        (IngressPublication, &Method::DELETE) => Mutation::WithdrawIngress { route: route(ids)? },
        _ => return Err(ErrorCode::Internal.into()),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeSet;

    fn operation_ids(document: &str) -> Vec<String> {
        let value: serde_json::Value = serde_yaml_ng::from_str(document).unwrap();
        value["paths"]
            .as_object()
            .unwrap()
            .values()
            .filter_map(serde_json::Value::as_object)
            .flat_map(|methods| methods.values())
            .filter_map(|operation| Some(operation.get("operationId")?.as_str()?.to_owned()))
            .collect()
    }

    /// The Network fragment holds exactly Network's public operations, each
    /// once in the assembled contract, and none of its internal commands.
    #[test]
    fn network_operations_match_the_fragment() {
        let public = [
            "listRoutes",
            "getRoute",
            "createRoute",
            "editRoute",
            "deleteRoute",
            "manageRoute",
            "getTunnel",
            "configureTunnel",
            "removeTunnelProvider",
            "setTunnelDelegation",
            "getTunneledHostname",
            "publishTunneledHostname",
            "withdrawTunneledHostname",
            "getHostnameLimits",
            "setHostnameLimits",
            "getSharedWebListeners",
            "setSharedWebListeners",
            "moveHostnameAddress",
            "getHostname",
            "claimHostname",
            "withdrawHostname",
            "verifyHostname",
            "getIngressLimits",
            "setIngressLimits",
            "getIngressAddresses",
            "setIngressAddresses",
            "getIngressDelegation",
            "setIngressDelegation",
            "getIngressPermission",
            "setIngressPermission",
            "getIngressPublication",
            "publishIngress",
            "withdrawIngress",
        ];
        let fragment = operation_ids(include_str!(
            "../../../../../core/networking/domain/api/network.yaml"
        ));
        assert_eq!(fragment.len(), public.len());
        assert_eq!(
            fragment.iter().map(String::as_str).collect::<BTreeSet<_>>(),
            BTreeSet::from(public)
        );
        let contract = operation_ids(include_str!("../../../../../core/api/openapi.yaml"));
        for operation in public {
            let count = contract.iter().filter(|id| *id == operation).count();
            assert_eq!(count, 1, "{operation}");
        }
        for internal in [
            "issueIngressProjection",
            "confirmIngressWithdrawal",
            "beginHostnameOrder",
            "updateHostnameOrder",
            "finishHostnameOrder",
            "refreshHostnameProof",
            "authorizeHostnameServing",
            "observeHostnameNode",
            "checkHostnameWrappingKey",
            "updateHostnameAcmeAccount",
        ] {
            assert!(!contract.iter().any(|id| id == internal), "{internal}");
        }
    }
}
