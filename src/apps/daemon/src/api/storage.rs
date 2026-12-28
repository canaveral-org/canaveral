//! Storage's HTTP adapter: the operations of `src/core/storage/domain/api/storage.yaml`.
//!
//! Public database, volume and AI model operations. The shared code in `api.rs` keeps the
//! order of the checks, paging, timing headers and response shaping; this
//! module decodes Storage's reads and commands. The internal volume
//! protocols (allocation, reports, planning, copies and engine floors) are
//! not part of the contract and are not served here.

use super::{body, input::Decoded, Binding, Endpoint, Ids, Read, State};
use crate::{diagnostics, ApiResult};
use axum::{extract::Request, http::Method, response::IntoResponse, Json};
use canaveral_api::OperationId;
use canaveral_domain::*;
use canaveral_image_cache::models::hub::{Listing, LookupError, ModelName};
use uuid::Uuid;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::LookUpModel, Endpoint::ModelLookup),
    (OperationId::ListModels, Endpoint::Models),
    (OperationId::GetModel, Endpoint::Model),
    (OperationId::AddModel, Endpoint::Model),
    (OperationId::SetModelNodes, Endpoint::Model),
    (OperationId::RemoveModel, Endpoint::Model),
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
    (
        OperationId::PreviewVolumeSnapshot,
        Endpoint::VolumeSnapshotPreview,
    ),
    (
        OperationId::SetVolumeSnapshotSchedule,
        Endpoint::VolumeSnapshotSchedule,
    ),
    (
        OperationId::RemoveVolumeSnapshotSchedule,
        Endpoint::VolumeSnapshotSchedule,
    ),
    (OperationId::ListVolumeSnapshots, Endpoint::VolumeSnapshots),
    (OperationId::GetVolumeSnapshot, Endpoint::VolumeSnapshot),
    (OperationId::CreateVolumeSnapshot, Endpoint::VolumeSnapshot),
    (OperationId::DeleteVolumeSnapshot, Endpoint::VolumeSnapshot),
];

/// Endpoints whose unreadable credentials are answered with 404, so only an
/// operator learns that the control plane answers them.
pub(super) const HIDES_AUTHENTICATION_FAILURE: &[Endpoint] = &[Endpoint::ModelLookup];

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

// A missing licence must not read as "the publisher states none".
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelPut {
    repository: String,
    revision: String,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    license: Option<String>,
    files: Vec<ModelFile>,
    nodes: Vec<Uuid>,
}

input!(ModelNodes { nodes: Vec<Uuid> });
input!(VolumeCreate {
    name: Option<String>,
    size_bytes: u64,
    placement: VolumePlacement,
    manager: Option<PermanentManager>,
    snapshot_id: Option<Uuid>
});
input!(VolumeSnapshotCreate { volume_id: Uuid });
input!(VolumeSnapshotScheduleInput {
    every_hours: Option<u16>,
    keep: Option<u16>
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
pub(super) async fn query<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    ids: &Ids,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::ModelLookup => {
            Read::Response(Json(look_up_model(state, actor, query).await?).into_response())
        }
        Endpoint::Databases | Endpoint::Volumes | Endpoint::VolumeSnapshots | Endpoint::Models => {
            Read::List
        }
        Endpoint::Database | Endpoint::Volume | Endpoint::VolumeSnapshot | Endpoint::Model => {
            Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?)))
        }
        Endpoint::VolumeSnapshotPreview => Read::Query(QueryKind::VolumeSnapshotPreview {
            object: endpoint.object(ids)?,
        }),
        Endpoint::VolumeRecovery => Read::Query(QueryKind::VolumeRecovery {
            object: endpoint.object(ids)?,
        }),
        _ => return Ok(None),
    }))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelParameters {
    repository: String,
    revision: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelListing {
    repository: String,
    revision: String,
    license: Option<String>,
    needs_account: bool,
    files: Vec<ModelFile>,
    omitted_files: usize,
}

impl From<Listing> for ModelListing {
    fn from(listing: Listing) -> Self {
        Self {
            repository: listing.name.repository().into(),
            revision: listing.name.revision().into(),
            license: listing.license,
            needs_account: listing.needs_account,
            omitted_files: listing.omitted_files,
            files: listing
                .files
                .into_iter()
                .map(|file| ModelFile {
                    path: file.path,
                    size_bytes: file.size,
                    sha256: file.sha256.to_string(),
                })
                .collect(),
        }
    }
}

/// The caller's right is checked first: only an operator may make this node
/// contact a publisher.
async fn look_up_model<S: Store>(
    state: &State<S>,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<ModelListing> {
    diagnostics::require_operator(state, actor, Action::ManageCluster).await?;
    let asked: ModelParameters = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let refused = |error| match error {
        LookupError::Invalid => ErrorCode::InvalidRequest,
        LookupError::NotFound => ErrorCode::ModelNotFound,
        LookupError::Unavailable => ErrorCode::ModelPublisherUnavailable,
    };
    let name = ModelName::new(&asked.repository, &asked.revision).map_err(refused)?;
    let hub = state
        .diagnostics
        .as_ref()
        .and_then(|config| config.models.as_ref())
        .ok_or(ErrorCode::ModelPublisherUnavailable)?;
    Ok(hub.look_up(name).await.map_err(refused)?.into())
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
        | (VolumeSnapshot | VolumeSnapshotSchedule, &Method::PUT | &Method::DELETE)
        | (Volume | Model, &Method::PUT | &Method::PATCH | &Method::DELETE) => {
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
        (Model, &Method::PUT) => {
            let input: ModelPut = body(request).await?;
            Mutation::AddModel {
                id: endpoint.object(ids)?.id,
                spec: Box::new(ModelSpec {
                    repository: input.repository,
                    revision: input.revision,
                    license: input.license,
                    files: input.files,
                }),
                nodes: input.nodes,
            }
        }
        (Model, &Method::PATCH) => Mutation::SetModelNodes {
            id: endpoint.object(ids)?.id,
            nodes: body::<ModelNodes>(request).await?.nodes,
        },
        (Model, &Method::DELETE) => Mutation::RemoveModel {
            id: endpoint.object(ids)?.id,
        },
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
                snapshot_id: input.snapshot_id,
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
        (VolumeSnapshot, &Method::PUT) => Mutation::CreateVolumeSnapshot {
            object: endpoint.object(ids)?,
            volume_id: body::<VolumeSnapshotCreate>(request).await?.volume_id,
        },
        (VolumeSnapshotSchedule, &Method::PUT) => {
            let input: VolumeSnapshotScheduleInput = body(request).await?;
            let usual = VolumeSnapshotTimes::default();
            Mutation::SetVolumeSnapshotSchedule {
                object: endpoint.object(ids)?,
                times: Some(VolumeSnapshotTimes {
                    every_hours: input.every_hours.unwrap_or(usual.every_hours),
                    keep: input.keep.unwrap_or(usual.keep),
                }),
            }
        }
        (VolumeSnapshotSchedule, &Method::DELETE) => Mutation::SetVolumeSnapshotSchedule {
            object: endpoint.object(ids)?,
            times: None,
        },
        (VolumeSnapshot, &Method::DELETE) => Mutation::DeleteVolumeSnapshot {
            object: endpoint.object(ids)?,
        },
        (Volume, &Method::DELETE) => Mutation::DeleteVolume {
            object: endpoint.object(ids)?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
