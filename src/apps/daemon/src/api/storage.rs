//! Storage's HTTP adapter: the operations of `src/core/storage/domain/api/storage.yaml`.
//!
//! Public database and volume operations. The shared code in `api.rs` keeps the
//! order of the checks, paging, timing headers and response shaping; this
//! module decodes Storage's reads and commands. The internal volume
//! protocols (allocation, reports, planning, copies and engine floors) are
//! not part of the contract and are not served here.

use super::{body, bounded_body, input::Decoded, Binding, Endpoint, Ids, Read, State};
use crate::{ApiResult, SecretIntent};
use axum::{extract::Request, http::Method};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use canaveral_api::OperationId;
use canaveral_domain::*;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::ListDatabases, Endpoint::Databases),
    (OperationId::GetDatabase, Endpoint::Database),
    (OperationId::CreateDatabase, Endpoint::Database),
    (OperationId::BindDatabase, Endpoint::Database),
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

input!(VolumeGrow { size_bytes: u64 });
input!(VolumeRecoveryInput {
    copy_id: Uuid,
    epoch: u64
});

/// Storage's reads. `None` for an endpoint Storage does not read.
pub(super) fn query(endpoint: Endpoint, ids: &Ids) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::Databases | Endpoint::Volumes | Endpoint::Secrets => Read::List,
        Endpoint::Database | Endpoint::Volume | Endpoint::Secret => {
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
        (ClearVolumeHold | DiscardVolumeCopy, &Method::PUT)
        | (Database, &Method::PUT | &Method::PATCH)
        | (Volume, &Method::PUT | &Method::PATCH | &Method::DELETE)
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
        (Database, &Method::PUT) => Mutation::CreateDatabase {
            object: endpoint.object(ids)?,
            spec: body::<DatabaseSpec>(request).await?,
        },
        (Database, &Method::PATCH) => Mutation::BindDatabase {
            object: endpoint.object(ids)?,
            service_id: body::<DatabaseBinding>(request).await?.service_id,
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
    // Apply decides again. Asking first keeps a caller without the permission
    // from reaching the key, which the first accepted value creates.
    let allowed = state
        .read(
            actor,
            QueryKind::List {
                collection: object.collection,
                after: None,
                limit: 1,
            },
        )
        .await;
    match allowed {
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
    let custody = state
        .diagnostics
        .as_ref()
        .and_then(|context| context.secrets.as_ref())
        .ok_or(ErrorCode::SecretsKeyUnavailable)?;
    let (sealed, fingerprint) = custody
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
