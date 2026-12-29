use super::*;
use canaverald::ingress::{TunnelDirectory, TunnelGrant};

pub(super) fn directory() -> Option<TunnelDirectory> {
    #[cfg(target_os = "linux")]
    {
        let user = nix::unistd::User::from_name("canaveral-tunnel").ok()??;
        TunnelDirectory::open(user.uid.as_raw(), user.gid.as_raw()).ok()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

pub(super) async fn ready() -> Option<bool> {
    #[cfg(target_os = "linux")]
    return executor::tunnel_call(None).await;
    #[cfg(not(target_os = "linux"))]
    None
}

pub(super) async fn stop() {
    #[cfg(target_os = "linux")]
    let _ = executor::tunnel_call(Some(executor::tunnel::Update::Stop)).await;
}

pub(super) fn origins(projection: &IngressProjection) -> Vec<TunnelGrant> {
    projection
        .tunnel
        .iter()
        .flat_map(|grant| &grant.origins)
        .filter_map(|origin| {
            Some(TunnelGrant {
                hostname: origin.hostname.clone(),
                origin: canaverald::tunnel::Origin::new(origin.origin)?,
                upstream: origin.upstream.clone(),
                hostname_connections: origin.hostname_connections,
            })
        })
        .collect()
}

pub(super) async fn renew(
    horizon: Horizon,
    scope: Option<(Uuid, Timestamp, Timestamp)>,
    token: Option<TunnelToken>,
) {
    #[cfg(target_os = "linux")]
    if let (Some((intent, until, clock)), Some(token)) = (scope, token) {
        use executor::tunnel::Update;
        let span = until
            .saturating_sub(clock)
            .saturating_sub(INGRESS_ACTIVATION_MARGIN_SECONDS);
        let deadline_nanos = horizon
            .sent_nanos
            .saturating_add(span.saturating_mul(1_000_000_000))
            .min(horizon.lease_deadline_nanos);
        let _ = executor::tunnel_call(Some(Update::Run {
            intent,
            boot: horizon.boot,
            deadline_nanos,
            token,
        }))
        .await;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (horizon, scope, token);
}
