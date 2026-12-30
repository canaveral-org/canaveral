use super::*;
use canaveral_domain::tunnel::{TunnelAccount, TunnelDelegation, TunnelMutation, TunnelQuery};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    account: TunnelAccount,
    expected_revision: Version,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Grant {
    organisation_id: Uuid,
    project_id: Uuid,
    name: String,
    suffix: bool,
    allowed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    route_generation: Version,
}

pub(in crate::api) async fn configure_tunnel<S: Store + 'static>(
    state: &std::sync::Arc<State<S>>,
    actor: Actor,
    id: Uuid,
    clock_frozen: bool,
    request: Request,
) -> ApiResult<Response> {
    let view = state
        .read(actor, QueryKind::Tunnel(TunnelQuery::Operator))
        .await?
        .value;
    let View::TunnelStatus(status) = view else {
        return Err(ErrorCode::Internal.into());
    };
    let Settings {
        mut account,
        expected_revision,
        key,
    } = body(request).await?;
    let key = Zeroizing::new(key);
    account.zone_name = canonical_hostname(&account.zone_name)?;
    if !account.is_valid() || key.is_empty() || key.len() > MAX_HOSTNAME_PRIVATE_KEY_BYTES {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let custody = state
        .diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.tunnel_credentials.as_ref())
        .ok_or(ErrorCode::HostnameWrappingKeyUnavailable)?;
    let revision = expected_revision
        .checked_add(1)
        .filter(|revision| *revision <= MAX_API_INTEGER)
        .ok_or(ErrorCode::InvalidRequest)?;
    let (provider, fingerprint) = custody
        .seal(account.clone(), id, revision, key.as_bytes())
        .await?;
    let command = CommandV2 {
        actor,
        at: super::super::now(),
        operation: Some(Operation { id, fingerprint }),
        if_match: None,
        mutation: Mutation::Tunnel {
            command: TunnelMutation::Configure {
                provider,
                expected_revision,
            },
        },
    };
    if state.replay(command.clone()).await?.is_some() {
        return Ok(axum::http::StatusCode::NO_CONTENT.into_response());
    }
    if clock_frozen {
        return Err(ErrorCode::EphemeralClockUnavailable.into());
    }
    if status.key_revision != expected_revision {
        return Err(ErrorCode::VersionConflict.into());
    }
    if status
        .account
        .as_ref()
        .is_some_and(|existing| !existing.same_scope(&account))
    {
        return Err(ErrorCode::TunnelScopeChanged.into());
    }
    custody.verify(account, key).await?;
    state.propose(command).await?;
    Ok(axum::http::StatusCode::NO_CONTENT.into_response())
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Removal {
    leave_provider_records: bool,
}

pub(super) async fn mutation(
    endpoint: Endpoint,
    method: &Method,
    ids: &Ids,
    request: Request,
) -> ApiResult<Mutation> {
    let command = match (endpoint, method) {
        (Endpoint::TunnelProvider, &Method::DELETE) => {
            let input: Removal =
                serde_urlencoded::from_str(request.uri().query().unwrap_or_default())
                    .map_err(|_| ErrorCode::InvalidRequest)?;
            if input.leave_provider_records {
                TunnelMutation::AbandonProvider
            } else {
                TunnelMutation::RemoveProvider
            }
        }
        (Endpoint::TunnelDelegations, &Method::PUT) => {
            let input: Grant = body(request).await?;
            TunnelMutation::Delegate {
                delegation: TunnelDelegation {
                    project: ProjectScope {
                        organisation_id: input.organisation_id,
                        project_id: input.project_id,
                    },
                    name: canonical_hostname(&input.name)?,
                    suffix: input.suffix,
                },
                allowed: input.allowed,
            }
        }
        (Endpoint::TunnelPublication, &Method::PUT) => {
            let input: Publish = body(request).await?;
            TunnelMutation::Claim {
                route: route(ids)?,
                route_generation: input.route_generation,
                intent: Uuid::nil(),
            }
        }
        (Endpoint::TunnelPublication, &Method::DELETE) => {
            TunnelMutation::Withdraw { route: route(ids)? }
        }
        _ => return Err(ErrorCode::Internal.into()),
    };
    Ok(Mutation::Tunnel { command })
}

pub(in crate::api) fn bind_tunnel_intent(mut mutation: Mutation) -> Mutation {
    if let Mutation::Tunnel {
        command: TunnelMutation::Claim { intent, .. },
    } = &mut mutation
    {
        *intent = Uuid::new_v4();
    }
    mutation
}

pub(in crate::api) async fn tunnel_removal_detail<S: Store>(
    state: &State<S>,
    actor: Actor,
) -> ApiResult<String> {
    let View::TunnelStatus(status) = state
        .read(actor, QueryKind::Tunnel(TunnelQuery::Operator))
        .await?
        .value
    else {
        return Err(ErrorCode::Internal.into());
    };
    let names = status
        .hostnames
        .iter()
        .map(|row| row.hostname.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Ok(if names.is_empty() {
        "Wait for the provider to confirm deletion of the managed tunnel.".into()
    } else {
        format!("Withdraw these hostnames and wait for their cleanup: {names}.")
    })
}
