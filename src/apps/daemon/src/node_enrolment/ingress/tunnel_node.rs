use super::*;
use canaverald::ingress::{TunnelDirectory, TunnelGrant};
use tokio::time::Instant;

pub(super) fn directory() -> Option<TunnelDirectory> {
    #[cfg(target_os = "linux")]
    {
        let user = nix::unistd::User::from_name("canaveral-tunnel").ok()??;
        TunnelDirectory::open(user.uid.as_raw(), user.gid.as_raw()).ok()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// A missed executor answer keeps one recent observation. A real negative
/// observation still takes effect immediately.
#[derive(Default)]
pub(super) struct ConnectorHealth(Option<(Instant, bool)>);

impl ConnectorHealth {
    pub(super) fn observe(&mut self, now: Instant, sample: Option<bool>) -> Option<bool> {
        if let Some(ready) = sample {
            self.0 = Some((now, ready));
        }
        self.0
            .filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(3))
            .map(|(_, ready)| ready)
    }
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
    TunnelGrant::from_projection(projection)
}

/// Check the result of the current preparation before running the connector.
pub(super) fn all_origins_listening(report: &Report, expected: &[IngressRetirement]) -> bool {
    !expected.is_empty()
        && expected.iter().all(|listener| {
            report
                .hostnames
                .iter()
                .any(|entry| *entry == (*listener, IngressRuntimeState::Listening))
        })
}

pub(super) async fn renew(
    horizon: Horizon,
    scope: Option<(Uuid, Timestamp, Timestamp)>,
    token: Option<TunnelToken>,
) {
    #[cfg(target_os = "linux")]
    if let (Some((intent, until, clock)), Some(token)) = (scope, token) {
        use executor::tunnel::Update;
        let span = canaveral_domain::tunnel::connector_span(clock, until);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_missed_executor_reply_preserves_only_a_recent_observation() {
        let start = Instant::now();
        let mut health = ConnectorHealth::default();
        assert_eq!(health.observe(start, None), None);
        assert_eq!(health.observe(start, Some(true)), Some(true));
        assert_eq!(
            health.observe(start + Duration::from_millis(250), None),
            Some(true)
        );
        assert_eq!(health.observe(start + Duration::from_secs(3), None), None);
        assert_eq!(
            health.observe(start + Duration::from_secs(4), Some(true)),
            Some(true)
        );
        assert_eq!(
            health.observe(start + Duration::from_secs(5), Some(false)),
            Some(false)
        );
    }
}
