//! Access's HTTP adapter for the apps a project shows to its members: the
//! `/apps` operations of `src/core/access/api/access.yaml`.

use super::{body, input::Decoded, required, Binding, Endpoint, Ids, Read};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_api::OperationId;
use canaveral_domain::*;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::ListShownApps, Endpoint::ShownApps),
    (OperationId::ShowApp, Endpoint::ShownApp),
    (OperationId::HideApp, Endpoint::ShownApp),
    (OperationId::SetAppFavourite, Endpoint::AppFavourite),
    (OperationId::ReportApp, Endpoint::AppReport),
    (OperationId::ClearAppReport, Endpoint::AppReport),
];

/// Endpoints served outside `query` and `mutation`: none.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[];

input!(AppFavourite { favourite: bool });

pub(super) fn query(endpoint: Endpoint, ids: &Ids) -> ApiResult<Option<Read>> {
    Ok(match endpoint {
        Endpoint::ShownApps => Some(Read::Query(QueryKind::ShownApps {
            project: ids.project()?,
        })),
        _ => None,
    })
}

/// The commands on a shown app. The request comes back for an endpoint that
/// is not one.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (ShownApp | AppReport, &Method::PUT | &Method::DELETE) | (AppFavourite, &Method::PUT) => {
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
    let project = ids.project()?;
    let service_id = required(ids.resource_id)?;
    Ok(match (endpoint, method) {
        (Endpoint::ShownApp, &Method::PUT) => Mutation::ShowApp {
            project,
            service_id,
            tile: body::<AppTile>(request).await?,
        },
        (Endpoint::ShownApp, _) => Mutation::HideApp {
            project,
            service_id,
        },
        (Endpoint::AppFavourite, _) => Mutation::SetAppFavourite {
            project,
            service_id,
            favourite: body::<AppFavourite>(request).await?.favourite,
        },
        (Endpoint::AppReport, &Method::PUT) => Mutation::ReportApp {
            project,
            service_id,
        },
        (Endpoint::AppReport, _) => Mutation::ClearAppReport {
            project,
            service_id,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
