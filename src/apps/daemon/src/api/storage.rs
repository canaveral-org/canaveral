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
    (OperationId::DeleteDatabase, Endpoint::Database),
    (OperationId::SetDatabaseRunning, Endpoint::DatabaseRunning),
    (OperationId::ListVolumes, Endpoint::Volumes),
    (OperationId::GetVolume, Endpoint::Volume),
    (OperationId::CreateVolume, Endpoint::Volume),
    (OperationId::GrowVolume, Endpoint::Volume),
    (OperationId::DeleteVolume, Endpoint::Volume),
    (OperationId::GetVolumeRecovery, Endpoint::VolumeRecovery),
    (OperationId::ClearVolumeHold, Endpoint::ClearVolumeHold),
    (OperationId::DiscardVolumeCopy, Endpoint::DiscardVolumeCopy),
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
    path: Option<String>,
    container: Option<String>,
}

input!(DatabaseRunningInput { running: bool });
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
input!(VolumeGrow { size_bytes: u64 });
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
        Endpoint::Databases | Endpoint::Volumes | Endpoint::Models => Read::List,
        Endpoint::Database | Endpoint::Volume | Endpoint::Model => {
            Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?)))
        }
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
        (ClearVolumeHold | DiscardVolumeCopy, &Method::PUT)
        | (Database, &Method::PUT | &Method::PATCH | &Method::DELETE)
        | (DatabaseRunning, &Method::PUT)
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
        (Database, &Method::PUT) => {
            let mut spec: DatabaseSpec = body(request).await?;
            let served = spec.engine == DatabaseEngine::Postgresql;
            if served {
                spec.server.get_or_insert_default();
            } else {
                spec.file.get_or_insert_default();
            }
            Mutation::CreateDatabase {
                object: endpoint.object(ids)?,
                spec,
                launch: served.then(|| Box::new(postgresql_launch())),
            }
        }
        (Database, &Method::DELETE) => Mutation::DeleteDatabase {
            object: endpoint.object(ids)?,
        },
        (DatabaseRunning, &Method::PUT) => Mutation::SetDatabaseRunning {
            object: endpoint.object(ids)?,
            start: body::<DatabaseRunningInput>(request)
                .await?
                .running
                .then(|| {
                    Box::new(DatabaseStart {
                        server: DatabaseServer::default(),
                        launch: postgresql_launch(),
                    })
                }),
        },
        (Database, &Method::PATCH) => {
            let binding: DatabaseBinding = body(request).await?;
            let folder = DatabaseMount {
                path: binding.path,
                container: binding.container,
                file: DatabaseFile::default(),
            };
            // Nobody who disconnects a service can mean a folder.
            if binding.service_id.is_none() && (folder.path.is_some() || folder.container.is_some())
            {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Mutation::BindDatabase {
                object: endpoint.object(ids)?,
                service_id: binding.service_id,
                mount: binding.service_id.map(|_| folder),
            }
        }
        (Volume, &Method::PUT) => Mutation::CreateVolume {
            object: endpoint.object(ids)?,
            spec: body::<VolumeSpec>(request).await?,
        },
        (Volume, &Method::PATCH) => Mutation::GrowVolume {
            object: endpoint.object(ids)?,
            size_bytes: body::<VolumeGrow>(request).await?.size_bytes,
        },
        (Volume, &Method::DELETE) => Mutation::DeleteVolume {
            object: endpoint.object(ids)?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}
