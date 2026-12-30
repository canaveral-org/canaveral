//! Container's HTTP adapter: the operations of `src/core/compute/backends/container/domain/api/container.yaml`.
//!
//! The six service operations, a restart, the service output, log and metrics reads, the
//! earlier versions of a service, the image lookup and `connect`, the WebSocket to a
//! service port. The service operations run on the
//! shared permanent resource code in `api.rs` and `input.rs`, bound here for
//! `PermanentKind::Service`; `output` answers getService when the caller asks
//! for a replica's output and `logs` answers getServiceLogs. The node-protocol output messages
//! (`container_output::Read` and `Tail`) are not part of the contract.

mod connect;
mod image;
mod logs;
mod metrics;
pub(super) mod output;
mod restart;
mod unwritable;

pub(super) use connect::upgrade as connect;
pub(super) use image::Lookups as ImageLookups;
pub use image::{ImageInspection, ImageRegistry};
pub(super) use restart::post as restart;

use super::{body, input::Decoded, Binding, Endpoint, Ids, Read, State};
use crate::ApiResult;
use axum::{extract::Request, http::Method, response::IntoResponse, Json};
use canaveral_api::OperationId;
use canaveral_domain::*;

pub(super) const BINDINGS: &[Binding] = &[
    (
        OperationId::ListServices,
        Endpoint::PermanentList(PermanentKind::Service),
    ),
    (
        OperationId::GetService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::CreateService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::EditService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::DeleteService,
        Endpoint::PermanentItem(PermanentKind::Service),
    ),
    (
        OperationId::ManageService,
        Endpoint::PermanentManagement(PermanentKind::Service),
    ),
    (OperationId::GetServiceLogs, Endpoint::ServiceLogs),
    (OperationId::ConnectService, Endpoint::ServiceConnection),
    (OperationId::GetServiceMetrics, Endpoint::ServiceMetrics),
    (OperationId::ListServiceVersions, Endpoint::ServiceVersions),
    (OperationId::RollBackService, Endpoint::ServiceRollback),
    (OperationId::ListStackReleases, Endpoint::StackReleases),
    (OperationId::InstallStackRelease, Endpoint::StackReleases),
    (OperationId::RestartService, Endpoint::ServiceRestart),
    (OperationId::LookupImage, Endpoint::ImageLookup),
];

/// Endpoints served outside `query` and `mutation`: a restart is two commands.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[Endpoint::ServiceConnection, Endpoint::ServiceRestart];

/// Container's reads. `None` for an endpoint Container does not read.
pub(super) async fn query<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::PermanentList(PermanentKind::Service) => Read::List,
        Endpoint::PermanentItem(PermanentKind::Service) => {
            Read::Response(output::get(state, actor, endpoint.object(ids)?, query).await?)
        }
        Endpoint::ServiceLogs => {
            Read::Response(logs::get(state, actor, endpoint.object(ids)?, query).await?)
        }
        Endpoint::ServiceMetrics => {
            let service = Endpoint::PermanentItem(PermanentKind::Service).object(ids)?;
            Read::Response(metrics::get(state, actor, service, query).await?)
        }
        Endpoint::ServiceVersions => {
            let object = endpoint.object(ids)?;
            let read = state
                .read(actor, QueryKind::ServiceVersions(object))
                .await?;
            let View::ServiceVersions(versions) = read.value else {
                return Err(ErrorCode::Internal.into());
            };
            Read::Response(Json(versions).into_response())
        }
        Endpoint::StackReleases => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Options {
                name: String,
            }
            let options: Options = serde_urlencoded::from_str(query.unwrap_or_default())
                .map_err(|_| ErrorCode::InvalidRequest)?;
            let read = state
                .read(
                    actor,
                    QueryKind::StackReleases {
                        project: ids.project()?,
                        name: options.name,
                    },
                )
                .await?;
            let View::StackReleases(releases) = read.value else {
                return Err(ErrorCode::Internal.into());
            };
            Read::Response(Json(releases).into_response())
        }
        Endpoint::ImageLookup => {
            Read::Response(image::get(state, actor, ids.project()?, query).await?)
        }
        _ => return Ok(None),
    }))
}

/// Container's commands. The request comes back for an endpoint Container
/// does not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    match endpoint {
        Endpoint::PermanentItem(PermanentKind::Service)
        | Endpoint::PermanentManagement(PermanentKind::Service) => {
            super::input::permanent(endpoint, method, ids, request).await
        }
        Endpoint::ServiceRollback => Ok(rollback(endpoint, ids, request).await),
        Endpoint::StackReleases => Ok(stack_release(ids, request).await),
        _ => Err(Box::new(request)),
    }
}

input!(Release {
    name: String,
    action: StackReleaseAction
});

async fn stack_release(ids: &Ids, request: Request) -> ApiResult<Mutation> {
    let input: Release = body(request).await?;
    if matches!(input.action, StackReleaseAction::Advance { .. }) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(Mutation::StackRelease {
        project: ids.project()?,
        name: input.name,
        action: input.action,
    })
}

input!(Rollback {
    generation: Version,
    manager: Option<PermanentManager>
});

async fn rollback(endpoint: Endpoint, ids: &Ids, request: Request) -> ApiResult<Mutation> {
    let input: Rollback = body(request).await?;
    Ok(Mutation::RollBackService {
        object: endpoint.object(ids)?,
        generation: input.generation,
        manager: input.manager.unwrap_or_default(),
    })
}
