//! Storage's HTTP adapter: the operations of `src/core/storage/domain/api/storage.yaml`.
//!
//! Public database, volume and AI model operations. The shared code in `api.rs` keeps the
//! order of the checks, paging, timing headers and response shaping; this
//! module decodes Storage's reads and commands. The internal volume
//! protocols (allocation, reports, planning, copies and engine floors) are
//! not part of the contract and are not served here.

use super::{body, bounded_body, input::Decoded, Binding, Endpoint, Ids, Read, State};
use crate::{diagnostics, ApiResult, SecretCustody, SecretIntent};
use axum::{extract::Request, http::Method, response::IntoResponse, Json};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use canaveral_api::OperationId;
use canaveral_domain::*;
use canaveral_image_cache::models::hub::{Listing, LookupError, ModelName};
use uuid::Uuid;
use zeroize::Zeroizing;

mod login;
pub use login::database_credentials;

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
    (OperationId::ListSecrets, Endpoint::Secrets),
    (OperationId::GetSecret, Endpoint::Secret),
    (OperationId::CreateSecret, Endpoint::SealSecret),
    (OperationId::ReplaceSecret, Endpoint::SealSecret),
    (OperationId::DeleteSecret, Endpoint::Secret),
];

/// Endpoints whose unreadable credentials are answered with 404, so only an
/// operator learns that the control plane answers them.
pub(super) const HIDES_AUTHENTICATION_FAILURE: &[Endpoint] = &[Endpoint::ModelLookup];

/// Endpoints served outside `query` and `mutation`: `seal` serves the writes
/// that carry a secret's value.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[Endpoint::SealSecret];

// Omission must not be interpreted as a request to disconnect.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DatabaseBinding {
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    service_id: Option<Uuid>,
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
        Endpoint::Databases | Endpoint::Volumes | Endpoint::Models | Endpoint::Secrets => {
            Read::List
        }
        Endpoint::Database | Endpoint::Volume | Endpoint::Model | Endpoint::Secret => {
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
        | (Volume | Model, &Method::PUT | &Method::PATCH | &Method::DELETE)
        | (Secret, &Method::DELETE) => Ok(decode(endpoint, method, ids, request).await),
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
        (Database, &Method::PATCH) => Mutation::BindDatabase {
            object: endpoint.object(ids)?,
            service_id: body::<DatabaseBinding>(request).await?.service_id,
            credentials: None,
        },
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
        (Secret, &Method::DELETE) => Mutation::DeleteSecret {
            object: endpoint.object(ids)?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}

/// Room for the longest value in base64 and the JSON around it.
const SECRET_BODY_BYTES: usize = 64 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SecretPut {
    name: String,
    value_base64: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SecretPatch {
    value_base64: String,
}

fn secret_value(encoded: &str) -> ApiResult<Zeroizing<Vec<u8>>> {
    let value = STANDARD
        .decode(encoded)
        .map(Zeroizing::new)
        .map_err(|_| ErrorCode::InvalidRequest)?;
    if value.is_empty() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if value.len() > MAX_SECRET_VALUE_BYTES {
        return Err(ErrorCode::PayloadTooLarge.into());
    }
    Ok(value)
}

/// Apply decides again. Asking first keeps a caller without the permission
/// from reaching the key, which the first accepted value creates.
async fn may_seal<S: Store>(
    state: &State<S>,
    actor: Actor,
    project: ProjectScope,
) -> ApiResult<()> {
    let kind = QueryKind::List {
        collection: Collection::Secrets { project },
        after: None,
        limit: 1,
    };
    state.read(actor, kind).await.map(|_| ())
}

fn custody<S: Store>(state: &State<S>) -> ApiResult<&dyn SecretCustody> {
    Ok(state
        .diagnostics
        .as_ref()
        .and_then(|context| context.secrets.as_deref())
        .ok_or(ErrorCode::SecretsKeyUnavailable)?)
}

/// The command that connects a database, and the fingerprint of what was
/// asked. An application that gets a database with a server also gets a new
/// password, which no answer, log or record holds in readable form.
pub(super) async fn connect<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
    if_match: Option<Version>,
    operation_id: Uuid,
    request: Request,
) -> ApiResult<(Mutation, Fingerprint)> {
    let method = request.method().clone();
    let mut mutation = decode(Endpoint::Database, &method, ids, request).await?;
    let fingerprint = super::input::fingerprint(&mutation, actor, if_match)?;
    let Mutation::BindDatabase {
        object,
        service_id: Some(service),
        credentials,
    } = &mut mutation
    else {
        return Ok((mutation, fingerprint));
    };
    let read = state
        .read(actor, QueryKind::Get(Subject::Object(*object)))
        .await?;
    let View::Resource(Resource::Database(database)) = read.value else {
        return Err(ErrorCode::Internal.into());
    };
    // A retry, or a request that changes nothing: no new password.
    if database.runtime.is_none() || database.service_id == Some(*service) {
        return Ok((mutation, fingerprint));
    }
    may_seal(state, actor, database.project).await?;
    *credentials = Some(Box::new(
        database_credentials(custody(state)?, &database, operation_id).await?,
    ));
    Ok((mutation, fingerprint))
}

/// The command that stores a secret's value, with the value already sealed,
/// and the fingerprint of what was asked. The value goes no further than this.
pub(super) async fn seal<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
    if_match: Option<Version>,
    operation_id: Uuid,
    request: Request,
) -> ApiResult<(Mutation, Fingerprint)> {
    let object = Endpoint::SealSecret.object(ids)?;
    let creates = request.method() == Method::PUT;
    match may_seal(state, actor, ids.project()?).await {
        Ok(_) => {}
        Err(error) if !creates && error.0 == ErrorCode::Forbidden => {
            return Err(ErrorCode::NotFound.into())
        }
        Err(error) => return Err(error),
    }
    let (name, encoded, revision) = if creates {
        let input: SecretPut = bounded_body(request, SECRET_BODY_BYTES).await?;
        (Some(input.name), Zeroizing::new(input.value_base64), 1)
    } else {
        let input: SecretPatch = bounded_body(request, SECRET_BODY_BYTES).await?;
        let current = if_match.ok_or(ErrorCode::PreconditionRequired)?;
        let next = current.checked_add(1).ok_or(ErrorCode::InvalidRequest)?;
        (None, Zeroizing::new(input.value_base64), next)
    };
    let value = secret_value(&encoded)?;
    let (sealed, fingerprint) = custody(state)?
        .seal(SecretIntent {
            project: ids.project()?,
            secret_id: object.id,
            operation_id,
            revision,
            name: name.as_deref(),
            value: &value,
        })
        .await?;
    let mutation = match name {
        Some(name) => Mutation::CreateSecret {
            object,
            name,
            sealed,
        },
        None => Mutation::ReplaceSecret {
            object,
            revision,
            sealed,
        },
    };
    Ok((mutation, fingerprint))
}
