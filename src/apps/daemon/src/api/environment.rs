//! Environment's HTTP adapter: the operations of `src/core/compute/environments/api/environment.yaml`.
//!
//! The ephemeral requests, their queue, leases and cleanup, and the
//! organisation and project policies and ceiling. The shared code in
//! `api.rs` keeps the order of the checks and the response shaping; this
//! module decodes Environment's reads and commands and holds Environment's
//! reply rules and its clock gate. The internal commands (admission,
//! readiness, expiry, preemption, failure, destruction and the clock) have no
//! public path and are not served here.

use super::{Binding, Endpoint, Ids, Read, body, input::Decoded, input::timed, required};
use crate::{ApiResult, ephemeral_scheduler::Offers};
use axum::{Json, extract::Request, http::Method, response::IntoResponse, response::Response};
use canaveral_api::OperationId;
use canaveral_domain::*;

pub(super) const BINDINGS: &[Binding] = &[
    (OperationId::ListEphemeral, Endpoint::EphemeralRequests),
    (OperationId::GetEphemeral, Endpoint::EphemeralRequest),
    (OperationId::SubmitEphemeral, Endpoint::EphemeralRequest),
    (OperationId::CancelEphemeral, Endpoint::CancelEphemeral),
    (OperationId::RenewEphemeral, Endpoint::RenewEphemeral),
    (OperationId::ReleaseEphemeral, Endpoint::ReleaseEphemeral),
    (OperationId::PauseEphemeral, Endpoint::PauseEphemeral),
    (OperationId::ResumeEphemeral, Endpoint::ResumeEphemeral),
    (OperationId::ExplainEphemeral, Endpoint::ExplainEphemeral),
    (
        OperationId::ListEphemeralChoices,
        Endpoint::EphemeralChoices,
    ),
    (
        OperationId::GetOrganisationEphemeralPolicy,
        Endpoint::OrganisationEphemeralPolicy,
    ),
    (
        OperationId::SetOrganisationEphemeralPolicy,
        Endpoint::OrganisationEphemeralPolicy,
    ),
    (
        OperationId::GetProjectEphemeralPolicy,
        Endpoint::ProjectEphemeralPolicy,
    ),
    (
        OperationId::SetProjectEphemeralPolicy,
        Endpoint::ProjectEphemeralPolicy,
    ),
    (
        OperationId::GetOrganisationEphemeralCeiling,
        Endpoint::OrganisationEphemeralCeiling,
    ),
    (
        OperationId::SetOrganisationEphemeralCeiling,
        Endpoint::OrganisationEphemeralCeiling,
    ),
    (OperationId::GetEphemeralQueue, Endpoint::EphemeralQueue),
];

/// Endpoints served outside `query` and `mutation`: none.
#[cfg(test)]
pub(super) const SPECIAL: &[Endpoint] = &[];

input!(EphemeralRenew {
    ttl_seconds: u32,
    generation: u64
});
input!(EphemeralGeneration { generation: u64 });
input!(EphemeralSubmit {
    kind: EphemeralKind,
    image: String,
    image_source: ImageSource,
    architecture: String,
    workload_kind: WorkloadKind,
    resources: Resources,
    duration_seconds: u32,
    access: std::collections::BTreeSet<NetworkAccess>,
    priority: Option<u8>,
    level: Option<u16>,
    preemptible: bool,
    pause_at_end: Option<bool>,
    queue_ttl_seconds: Option<u32>,
});

/// Whether the endpoint needs the ephemeral clock: renew, explain and a
/// protected submit. `state.store.ephemeral_clock_available()` is Cluster's
/// guard that the caller asks.
pub(super) fn requires_clock(endpoint: Endpoint, protected: bool) -> bool {
    matches!(
        endpoint,
        Endpoint::RenewEphemeral | Endpoint::ExplainEphemeral
    ) || (matches!(endpoint, Endpoint::EphemeralRequest) && protected)
}

/// Whether a read of the endpoint carries timing headers.
pub(super) fn times_list(endpoint: Endpoint) -> bool {
    matches!(endpoint, Endpoint::EphemeralRequests)
}

/// Whether a command on the endpoint answers 200 and not 201: these act on a
/// request that exists.
pub(super) fn replies_ok(endpoint: Endpoint) -> bool {
    matches!(
        endpoint,
        Endpoint::CancelEphemeral
            | Endpoint::RenewEphemeral
            | Endpoint::ReleaseEphemeral
            | Endpoint::PauseEphemeral
            | Endpoint::ResumeEphemeral
    )
}

/// Environment's reads. `None` for an endpoint Environment does not read.
/// The nodes' offers are not committed, so the caller passes them.
pub(super) fn query(
    endpoint: Endpoint,
    ids: &Ids,
    offers: Option<&Offers>,
) -> ApiResult<Option<Read>> {
    Ok(Some(match endpoint {
        Endpoint::EphemeralRequests => Read::List,
        Endpoint::EphemeralRequest => {
            Read::Query(QueryKind::Get(Subject::Object(endpoint.object(ids)?)))
        }
        Endpoint::OrganisationEphemeralCeiling => Read::Query(QueryKind::EphemeralCeiling {
            organisation_id: ids.organisation()?,
        }),
        Endpoint::EphemeralQueue => Read::Query(QueryKind::EphemeralQueue),
        Endpoint::EphemeralChoices => Read::Query(QueryKind::EphemeralChoices {
            project: ids.project()?,
            offers: offers.map(Offers::current).unwrap_or_default(),
        }),
        Endpoint::ExplainEphemeral => Read::Query(QueryKind::ExplainEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            offers: offers.and_then(Offers::for_explanation),
        }),
        Endpoint::OrganisationEphemeralPolicy => {
            Read::Query(QueryKind::EphemeralPolicy(EphemeralScope::Organisation {
                organisation_id: ids.organisation()?,
            }))
        }
        Endpoint::ProjectEphemeralPolicy => {
            Read::Query(QueryKind::EphemeralPolicy(EphemeralScope::Project {
                project: ids.project()?,
            }))
        }
        _ => return Ok(None),
    }))
}

/// The answer to one of Environment's outcomes. The outcome comes back,
/// boxed, when it is not Environment's.
pub(super) fn applied(outcome: Applied) -> Result<Response, Box<Applied>> {
    match outcome {
        Applied::EphemeralPolicyChanged { waiting, held } => Ok(Json(
            serde_json::json!({ "waitingOverLimit": waiting, "heldOverLimit": held }),
        )
        .into_response()),
        outcome => Err(Box::new(outcome)),
    }
}

/// Environment's commands. The request comes back for an endpoint
/// Environment does not decode.
pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> Decoded {
    use Endpoint::*;
    match (endpoint, method) {
        (
            EphemeralRequest
            | CancelEphemeral
            | RenewEphemeral
            | ReleaseEphemeral
            | PauseEphemeral
            | ResumeEphemeral
            | OrganisationEphemeralCeiling
            | OrganisationEphemeralPolicy
            | ProjectEphemeralPolicy,
            &Method::PUT,
        ) => Ok(decode(endpoint, ids, request).await),
        _ => Err(Box::new(request)),
    }
}

async fn decode(endpoint: Endpoint, ids: &Ids, request: Request) -> ApiResult<Mutation> {
    use Endpoint::*;
    Ok(match endpoint {
        EphemeralRequest => {
            let input: EphemeralSubmit = body(request).await?;
            if input.level == Some(0) || (input.level.is_some() && input.priority.is_some()) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            timed(
                input.queue_ttl_seconds,
                Mutation::SubmitEphemeral {
                    project: ids.project()?,
                    request_id: required(ids.request_id)?,
                    spec: EphemeralSpec {
                        kind: input.kind,
                        image: input.image,
                        image_source: input.image_source,
                        architecture: input.architecture,
                        workload_kind: input.workload_kind,
                        resources: input.resources,
                        duration_seconds: input.duration_seconds,
                        access: input.access,
                        priority: input.priority.unwrap_or_default(),
                        // Without a number or a level: the default of its kind.
                        level: input.priority.is_none().then(|| input.level.unwrap_or(0)),
                        preemptible: input.preemptible,
                        pause_at_end: input.pause_at_end.unwrap_or_default(),
                        queue_deadline: 0,
                    },
                },
            )
        }
        CancelEphemeral => Mutation::CancelEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        RenewEphemeral => {
            let input: EphemeralRenew = body(request).await?;
            timed(
                Some(input.ttl_seconds),
                Mutation::RenewEphemeral {
                    project: ids.project()?,
                    request_id: required(ids.request_id)?,
                    generation: input.generation,
                    deadline: 0,
                },
            )
        }
        ReleaseEphemeral => Mutation::ReleaseEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        PauseEphemeral => Mutation::PauseEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        ResumeEphemeral => Mutation::ResumeEphemeral {
            project: ids.project()?,
            request_id: required(ids.request_id)?,
            generation: body::<EphemeralGeneration>(request).await?.generation,
        },
        OrganisationEphemeralCeiling => Mutation::SetEphemeralCeiling {
            organisation_id: ids.organisation()?,
            policy: body(request).await?,
        },
        OrganisationEphemeralPolicy => Mutation::SetEphemeralPolicy {
            scope: EphemeralScope::Organisation {
                organisation_id: ids.organisation()?,
            },
            policy: body(request).await?,
        },
        ProjectEphemeralPolicy => Mutation::SetEphemeralPolicy {
            scope: EphemeralScope::Project {
                project: ids.project()?,
            },
            policy: body(request).await?,
        },
        _ => return Err(ErrorCode::Internal.into()),
    })
}

/// Says on a read that the machine of a request is silent. The time is that of
/// this machine's own clock: the committed one stands still while control is off.
pub(super) fn annotate(resource: &Resource, body: &mut serde_json::Value, offers: Option<&Offers>) {
    let (Resource::Ephemeral(request), Some(offers)) = (resource, offers) else {
        return;
    };
    let Some(lease) = request.lease.filter(|lease| lease.ended_as.is_none()) else {
        return;
    };
    if request.state.running() || request.state.paused() || request.state == EphemeralState::Pausing
    {
        if let Some(elapsed) = offers.silence(lease.node, std::time::Instant::now()) {
            body["lease"]["silentSince"] = crate::now().saturating_sub(elapsed.as_secs()).into();
        }
    }
}
