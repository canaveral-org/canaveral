//! One provider operation at a time, proposed by the current control leader.
use super::{Error, Intent, Origin, Provider, Route, cloudflare::Cloudflare};
use crate::acme::CheckedWrappingKey;
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, Mutation, Outcome, Query, QueryKind, Store, Timestamp,
    View,
    tunnel::{
        TUNNEL_WORKER_POLL_SECONDS, TunnelAccount, TunnelEffect, TunnelEffectResult, TunnelKeyKind,
        TunnelMutation, TunnelQuery, TunnelState, TunnelWait, connector_needs_renewal,
    },
};
use canaveral_store::{SqliteStore, replication::LeaderCommandAuthority};
use std::time::Duration;
use zeroize::Zeroizing;

const POLL: Duration = Duration::from_secs(TUNNEL_WORKER_POLL_SECONDS);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(12);

pub fn client(account: &TunnelAccount, key: Zeroizing<String>) -> Result<Cloudflare, Error> {
    use super::cloudflare::KeyKind;
    Cloudflare::new(
        account.account_id.clone(),
        account.zone_id.clone(),
        match account.key_kind {
            TunnelKeyKind::User => KeyKind::User,
            TunnelKeyKind::Account => KeyKind::Account,
        },
        key,
    )
}

async fn read(store: &SqliteStore, kind: QueryKind) -> Option<View> {
    store
        .read(Query {
            actor: Actor::Internal,
            at: 0,
            kind,
        })
        .await
        .ok()?
        .ok()
        .map(|value| value.value)
}

async fn authority(store: &SqliteStore) -> Option<LeaderCommandAuthority> {
    let permit = crate::control_features::require_ephemeral_clock(store)
        .await
        .ok()?;
    if !store.ephemeral_clock_available().await.ok()? {
        return None;
    }
    permit.authority(store).await.ok()
}

async fn commit(
    store: &SqliteStore,
    authority: LeaderCommandAuthority,
    command: TunnelMutation,
) -> Option<()> {
    let command = Command::V2(CommandV2 {
        actor: Actor::Internal,
        at: 0,
        operation: None,
        if_match: None,
        mutation: Mutation::Tunnel { command },
    });
    let receipt = store
        .propose_leader_command(authority, command)
        .await
        .ok()?;
    matches!(receipt.outcome, Outcome::V1(Applied::Empty)).then_some(())
}

/// Reconcile only on the current leader. A lost commit reply is treated the
/// same as demotion: read committed state again before another provider call.
pub async fn run(
    store: &SqliteStore,
    wrapping_key: impl Fn() -> Result<crate::acme::WrappingKey, canaveral_domain::ErrorCode>,
) {
    let worker = uuid::Uuid::new_v4();
    loop {
        let _ = poll(store, worker, &wrapping_key, client).await;
        tokio::time::sleep(POLL).await;
    }
}

pub(crate) async fn poll<P: Provider>(
    store: &SqliteStore,
    worker: uuid::Uuid,
    wrapping_key: &impl Fn() -> Result<crate::acme::WrappingKey, canaveral_domain::ErrorCode>,
    provider_client: impl FnOnce(&TunnelAccount, Zeroizing<String>) -> Result<P, Error>,
) -> Option<()> {
    let leader = authority(store).await?;
    let wrapping = wrapping_key().ok()?;
    let key = wrapping.check_or_register(store, leader).await.ok()?;
    let View::TunnelState(row) = read(store, QueryKind::Tunnel(TunnelQuery::Work)).await? else {
        return None;
    };
    let View::Clock(now) = read(store, QueryKind::Clock).await? else {
        return None;
    };
    row.provider.as_ref()?;
    if row
        .tunnel
        .as_ref()
        .is_some_and(|handle| handle.token.is_some())
    {
        let View::TunnelCandidates(candidates) =
            read(store, QueryKind::Tunnel(TunnelQuery::Candidates)).await?
        else {
            return None;
        };
        let mut nodes: Vec<_> = row
            .connectors
            .iter()
            .filter(|node| !node.stopping && candidates.contains(&node.node))
            .map(|node| node.node)
            .take(2)
            .collect();
        for candidate in candidates {
            if nodes.len() == 2 {
                break;
            }
            if !nodes.contains(&candidate) {
                nodes.push(candidate);
            }
        }
        nodes.sort_unstable();
        let wanted = row
            .connectors
            .iter()
            .filter(|node| !node.stopping)
            .map(|node| node.node)
            .collect::<Vec<_>>();
        let renew = row
            .connectors
            .iter()
            .any(|node| !node.stopping && connector_needs_renewal(now, node.until));
        if nodes != wanted || renew {
            return commit(
                store,
                leader,
                TunnelMutation::Assign {
                    expected_revision: row.revision,
                    nodes,
                },
            )
            .await;
        }
    }
    let effect = row.next_effect(now)?;
    if row.effect.is_none() {
        return commit(
            store,
            leader,
            TunnelMutation::Begin {
                expected_revision: row.revision,
                effect,
                worker,
            },
        )
        .await;
    }
    match row.dispatch {
        Some(dispatch)
            if dispatch.worker == worker
                && now.saturating_add(DISPATCH_TIMEOUT.as_secs()) < dispatch.until => {}
        Some(dispatch) if now < dispatch.until => return None,
        _ => {
            return commit(
                store,
                leader,
                TunnelMutation::Resume {
                    expected_revision: row.effect_number,
                    worker,
                },
            )
            .await;
        }
    }
    if authority(store).await? != leader {
        return None;
    }
    let View::TunnelState(current) = read(store, QueryKind::Tunnel(TunnelQuery::Work)).await?
    else {
        return None;
    };
    if current.effect_number != row.effect_number
        || current.dispatch != row.dispatch
        || current.effect.as_ref() != Some(&effect)
    {
        return None;
    }
    let row = current;
    let provider = row.provider.as_ref()?;
    let result = match key.open_tunnel_secret(provider.credential, false, &provider.key) {
        Ok(mut bytes) => match String::from_utf8(std::mem::take(&mut *bytes)) {
            Ok(raw) => match provider_client(&provider.account, Zeroizing::new(raw)) {
                Ok(client) => effect_result(
                    tokio::time::timeout(
                        DISPATCH_TIMEOUT,
                        perform(&client, &row, &effect, &key, now),
                    )
                    .await
                    .unwrap_or(Err(Error::Unavailable)),
                    now,
                ),
                Err(error) => effect_result(Err(error), now),
            },
            Err(error) => {
                let _value = Zeroizing::new(error.into_bytes());
                secret_unavailable(now)
            }
        },
        Err(_) => secret_unavailable(now),
    };
    commit(
        store,
        leader,
        TunnelMutation::Complete {
            expected_revision: row.effect_number,
            worker,
            result,
        },
    )
    .await
}

fn secret_unavailable(now: Timestamp) -> TunnelEffectResult {
    TunnelEffectResult::Failed {
        reason: TunnelWait::SecretUnavailable,
        retry_at: now.saturating_add(10),
    }
}

fn effect_result(result: Result<TunnelEffectResult, Error>, now: Timestamp) -> TunnelEffectResult {
    result.unwrap_or_else(|error| {
        if error == Error::MissingTunnel {
            return TunnelEffectResult::MissingTunnel;
        }
        let reason = match error {
            Error::KeyDenied => TunnelWait::ProviderKeyDenied,
            Error::HostnameOccupied => TunnelWait::DnsOccupied,
            Error::ForeignTunnel | Error::RecordChanged => TunnelWait::ProviderOwnershipChanged,
            Error::InvalidConfiguration => TunnelWait::ProviderConfigurationInvalid,
            Error::RateLimited(_) => TunnelWait::ProviderRateLimited,
            _ => TunnelWait::ProviderUnavailable,
        };
        let delay = error.retry_after().unwrap_or(Duration::from_secs(30));
        TunnelEffectResult::Failed {
            reason,
            retry_at: now.saturating_add(delay.as_secs().max(1)),
        }
    })
}

async fn perform(
    provider: &impl Provider,
    row: &TunnelState,
    effect: &TunnelEffect,
    key: &CheckedWrappingKey<'_>,
    now: Timestamp,
) -> Result<TunnelEffectResult, Error> {
    use TunnelEffect::*;
    use TunnelEffectResult as Result;
    let handle = row.tunnel.as_ref().ok_or(Error::InvalidConfiguration)?;
    let tunnel = Intent {
        nonce: handle.intent,
        id: handle.id.clone(),
    };
    Ok(match effect {
        EnsureTunnel => Result::Tunnel {
            id: provider.ensure_tunnel(&tunnel).await?,
        },
        FetchToken | RotateToken => {
            let token = if matches!(effect, RotateToken) {
                let secret = key.tunnel_rotation_secret(handle.intent, row.effect_number);
                provider.rotate_token(&tunnel, &secret).await?
            } else {
                provider.token(&tunnel).await?
            };
            let token = key
                .seal_tunnel_secret(handle.intent, true, token.as_secret_bytes())
                .map_err(|_| Error::BadReply)?;
            Result::Token { token }
        }
        SetRoutes { routes } => {
            let routes = routes
                .iter()
                .map(|route| {
                    Ok(Route {
                        hostname: route.hostname.clone(),
                        origin: Origin::new(route.origin).ok_or(Error::InvalidConfiguration)?,
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            provider.set_routes(&tunnel, &routes).await?;
            Result::Done
        }
        EnsureDns { publication } | RemoveDns { publication } => {
            let hostname = row
                .publications
                .iter()
                .find(|row| row.intent == *publication)
                .ok_or(Error::InvalidConfiguration)?;
            let record = Intent {
                nonce: hostname.intent,
                id: hostname.dns_id.clone(),
            };
            if matches!(effect, EnsureDns { .. }) {
                if hostname.withdrawing_since.is_some() {
                    return Ok(Result::Done);
                }
                if hostname.dns_conflict {
                    provider
                        .find_dns(&tunnel, &record, &hostname.hostname)
                        .await?
                        .map_or(Result::Done, |id| Result::Dns { id })
                } else if row.publication_ready(hostname.intent, now) {
                    Result::Dns {
                        id: provider
                            .ensure_dns(&tunnel, &record, &hostname.hostname)
                            .await?,
                    }
                } else {
                    Result::Done
                }
            } else {
                let target = Intent {
                    nonce: tunnel.nonce,
                    id: hostname.dns_target.clone().or_else(|| tunnel.id.clone()),
                };
                provider
                    .remove_dns(&target, &record, &hostname.hostname)
                    .await?;
                Result::Done
            }
        }
        RemoveTunnel => {
            if tunnel.id.is_some() && provider.has_connections(&tunnel).await? {
                provider.disconnect(&tunnel).await?;
            }
            provider.remove_tunnel(&tunnel).await?;
            Result::Done
        }
    })
}
