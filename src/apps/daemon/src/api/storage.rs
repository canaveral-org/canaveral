//! Storage's HTTP adapter: the operations of `src/core/storage/domain/api/storage.yaml`.
//!
//! Public database and volume operations. The shared code in `api.rs` keeps the
//! order of the checks, paging, timing headers and response shaping; this
//! module decodes Storage's reads and commands. The internal volume
//! protocols (allocation, reports, planning, copies and engine floors) are
//! not part of the contract and are not served here.

use super::{body, input::Decoded, Binding, Endpoint, Ids, Read};
use crate::ApiResult;
use axum::{extract::Request, http::Method};
use canaveral_api::OperationId;
use canaveral_domain::*;
use uuid::Uuid;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::ListDatabases, Endpoint::Databases),
    (OperationId::GetDatabase, Endpoint::Database),
    (OperationId::CreateDatabase, Endpoint::Database),
    (OperationId::BindDatabase, Endpoint::Database),
    (OperationId::ListVolumes, Endpoint::Volumes),
    (OperationId::GetVolume, Endpoint::Volume),
    (OperationId::CreateVolume, Endpoint::Volume),
    (OperationId::EditVolume, Endpoint::Volume),
    (OperationId::ManageVolume, Endpoint::VolumeManagement),
    (OperationId::DeleteVolume, Endpoint::Volume),
    (OperationId::GetVolumeRecovery, Endpoint::VolumeRecovery),
    (OperationId::ClearVolumeHold, Endpoint::ClearVolumeHold),
    (OperationId::DiscardVolumeCopy, Endpoint::DiscardVolumeCopy),
];

/// Endpoints served outside `query` and `mutation`: none.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[];

// Omission must not be interpreted as a request to disconnect.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DatabaseBinding {
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    service_id: Option<Uuid>,
}

input!(VolumeCreate {
    name: Option<String>,
    size_bytes: u64,
    placement: VolumePlacement,
    manager: Option<PermanentManager>
});
input!(VolumeEdit {
    name: Option<String>,
    size_bytes: Option<u64>,
    manager: Option<PermanentManager>
});
input!(VolumeManagementPut {
    manager: PermanentManager
});
input!(VolumeRecoveryInput {
    copy_id: Uuid,
    epoch: u64
});

/// Storage's reads. `None` for an endpoint Storage does not read.
pub(super) fn query(endpoint: Endpoint, ids: &Ids) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::Databases | Endpoint::Volumes => Read::List,
        Endpoint::Database | Endpoint::Volume => {
            Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?)))
        }
        Endpoint::VolumeRecovery => Read::Query(QueryKind::VolumeRecovery {
            object: endpoint.object(ids)?,
        }),
        _ => return Ok(None),
    }))
}

/// Storage's commands. The request comes back for an endpoint Storage does
/// not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (ClearVolumeHold | DiscardVolumeCopy | VolumeManagement, &Method::PUT)
        | (Database, &Method::PUT | &Method::PATCH)
        | (Volume, &Method::PUT | &Method::PATCH | &Method::DELETE) => {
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
        (ClearVolumeHold | DiscardVolumeCopy, &Method::PUT) => {
            let input: VolumeRecoveryInput = body(request).await?;
            let object = endpoint.object(ids)?;
            if matches!(endpoint, ClearVolumeHold) {
                Mutation::ClearVolumeHold {
                    object,
                    copy_id: input.copy_id,
                    epoch: input.epoch,
                }
            } else {
                Mutation::DiscardVolumeCopy {
                    object,
                    copy_id: input.copy_id,
                    epoch: input.epoch,
                }
            }
        }
        (Database, &Method::PUT) => Mutation::CreateDatabase {
            object: endpoint.object(ids)?,
            spec: body::<DatabaseSpec>(request).await?,
        },
        (Database, &Method::PATCH) => Mutation::BindDatabase {
            object: endpoint.object(ids)?,
            service_id: body::<DatabaseBinding>(request).await?.service_id,
        },
        (Volume, &Method::PUT) => {
            let input: VolumeCreate = body(request).await?;
            let object = endpoint.object(ids)?;
            // Only log entries from before volumes had names have none.
            if input.name.as_deref() == Some("") {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Mutation::CreateVolume {
                object,
                spec: VolumeSpec {
                    name: input.name.unwrap_or_else(|| default_volume_name(object.id)),
                    size_bytes: input.size_bytes,
                    placement: input.placement,
                },
                manager: input.manager.unwrap_or_default(),
            }
        }
        (Volume, &Method::PATCH) => {
            let input: VolumeEdit = body(request).await?;
            Mutation::EditVolume {
                object: endpoint.object(ids)?,
                name: input.name,
                size_bytes: input.size_bytes,
                manager: input.manager.unwrap_or_default(),
            }
        }
        (VolumeManagement, &Method::PUT) => Mutation::ManageVolume {
            object: endpoint.object(ids)?,
            manager: body::<VolumeManagementPut>(request).await?.manager,
        },
        (Volume, &Method::DELETE) => Mutation::DeleteVolume {
            object: endpoint.object(ids)?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
