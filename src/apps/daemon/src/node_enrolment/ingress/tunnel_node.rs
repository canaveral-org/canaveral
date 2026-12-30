use super::*;
use canaverald::ingress::{TunnelDirectory, TunnelGrant};
use std::collections::VecDeque;
use std::{future::Future, pin::Pin};
use tokio::time::Instant;

const CAPABILITY_RETRY: Duration = Duration::from_secs(1);
const REMEMBERED_CONTROLLERS: usize = 8;

pub(super) fn directory() -> Option<TunnelDirectory> {
    #[cfg(target_os = "linux")]
    {
        let user = nix::unistd::User::from_name("canaveral-tunnel").ok()??;
        TunnelDirectory::open(user.uid.as_raw(), user.gid.as_raw()).ok()
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// Negotiate this extension independently of direct ingress snapshots.
pub(super) struct ProtocolSupport<Fut> {
    controller: Option<NodeActor>,
    supported: VecDeque<NodeActor>,
    probe_at: Instant,
    pending: Option<Pin<Box<Fut>>>,
}

impl<Fut: Future<Output = Result<Reply, Failure>>> ProtocolSupport<Fut> {
    pub(super) fn new() -> Self {
        Self {
            controller: None,
            supported: VecDeque::new(),
            probe_at: Instant::now(),
            pending: None,
        }
    }

    pub(super) fn observed(&mut self, controller: NodeActor, now: Instant, extended: bool) {
        if self.controller != Some(controller) {
            self.controller = Some(controller);
            self.probe_at = now;
            self.pending = None;
        }
        // A valid reply to an extended snapshot proves its controller
        // decoded the optional field, even when it issued no tunnel grant.
        if extended {
            self.remember(controller);
            self.pending = None;
        }
    }

    pub(super) fn begin(&mut self, now: Instant, contact: &mut impl FnMut(Request) -> Fut) {
        if let Some(controller) = self
            .controller
            .filter(|_| !self.supported() && self.pending.is_none() && now >= self.probe_at)
        {
            self.pending = Some(Box::pin(contact(Request::TunnelCapability {
                nonce: Uuid::new_v4(),
                controller,
            })));
        }
    }

    /// Keep a probe in progress across refreshes so it has the normal node
    /// request deadline without delaying a snapshot or certificate fetch.
    pub(super) async fn during(&mut self, work: impl Future<Output = ()>) {
        let Some(probe) = &mut self.pending else {
            return work.await;
        };
        tokio::pin!(work);
        tokio::select! {
            reply = probe => {
                self.pending = None;
                let controller = reply.ok().map(|reply| reply.controller);
                self.probed(Instant::now(), controller);
                work.await;
            }
            () = &mut work => {}
        }
    }

    fn probed(&mut self, now: Instant, controller: Option<NodeActor>) {
        if let Some(controller) =
            controller.filter(|&controller| Some(controller) == self.controller)
        {
            self.remember(controller);
        }
        self.probe_at = now + CAPABILITY_RETRY;
    }

    fn remember(&mut self, controller: NodeActor) {
        self.supported
            .retain(|known| known.node_id != controller.node_id);
        if self.supported.len() == REMEMBERED_CONTROLLERS {
            let _ = self.supported.pop_front();
        }
        self.supported.push_back(controller);
    }

    pub(super) fn supported(&self) -> bool {
        self.controller
            .is_some_and(|controller| self.supported_by(controller))
    }

    pub(super) fn supported_by(&self, controller: NodeActor) -> bool {
        self.supported.contains(&controller)
    }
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
pub(super) fn any_origin_listening(report: &Report, expected: &[IngressRetirement]) -> bool {
    report.hostnames.iter().any(|(listener, state)| {
        matches!(
            state,
            IngressRuntimeState::Listening | IngressRuntimeState::NoReadyReplica
        ) && expected.contains(listener)
    })
}

pub(super) async fn renew(
    horizon: Horizon,
    scope: Option<(Uuid, Version, Timestamp, Timestamp)>,
    token: Option<TunnelToken>,
) {
    #[cfg(target_os = "linux")]
    if let (Some((intent, token_revision, until, clock)), Some(token)) = (scope, token) {
        use executor::tunnel::Update;
        let span = canaveral_domain::tunnel::connector_span(clock, until);
        let deadline_nanos = horizon
            .sent_nanos
            .saturating_add(span.saturating_mul(1_000_000_000))
            .min(horizon.lease_deadline_nanos);
        let _ = executor::tunnel_call(Some(Update::Run {
            intent,
            token_revision,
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

    #[tokio::test(start_paused = true)]
    async fn tunnel_capability_survives_slow_and_unanswered_voters() {
        let current = NodeActor {
            node_id: Uuid::from_u128(1),
            incarnation: 1,
        };
        let other = NodeActor {
            node_id: Uuid::from_u128(2),
            incarnation: 1,
        };
        for silent_first in [false, true] {
            let mut support = ProtocolSupport::new();
            let start = Instant::now();
            let mut contact = |request| async move {
                let Request::TunnelCapability { nonce, controller } = request else {
                    panic!("expected a capability probe");
                };
                assert_eq!(controller, current);
                let voters = if silent_first {
                    [other, current]
                } else {
                    [current, other]
                };
                member::first_voter(&voters, member::NEXT_VOTER, |&voter| async move {
                    if voter == other {
                        return std::future::pending().await;
                    }
                    if !silent_first {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    Ok(Reply {
                        nonce,
                        recipient: SubjectId {
                            installation_id: Uuid::from_u128(3),
                            node_id: Uuid::from_u128(4),
                            incarnation: 1,
                        },
                        controller,
                        projection: None,
                        mesh_revision: None,
                        certificate: None,
                        tunnel_token: None,
                    })
                })
                .await
            };
            support.begin(start, &mut contact);
            assert!(support.pending.is_none());
            support.observed(current, start, false);
            support.probed(start, None);
            support.begin(start, &mut contact);
            assert!(support.pending.is_none());
            tokio::time::advance(CAPABILITY_RETRY).await;
            support.begin(Instant::now(), &mut contact);
            support
                .during(tokio::time::sleep(Duration::from_millis(160)))
                .await;
            assert!(!support.supported());
            support
                .during(tokio::time::sleep(Duration::from_millis(160)))
                .await;
            assert!(support.supported_by(current));
            support.probed(Instant::now(), None);
            assert!(support.supported_by(current));
            support.observed(other, Instant::now(), false);
            assert!(!support.supported());
            support.probed(Instant::now(), Some(current));
            assert!(!support.supported());
            support.observed(current, Instant::now(), false);
            assert!(support.supported());
            support.observed(other, Instant::now(), true);
            assert!(support.supported());
            support.observed(current, Instant::now(), false);
            assert!(support.supported());
        }
    }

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
