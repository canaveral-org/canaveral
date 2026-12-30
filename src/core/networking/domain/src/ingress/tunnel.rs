//! Committed intent for a provider-managed public hostname.

use crate::{NodeActor, Object, ProjectScope, Timestamp, Version, WrappedHostnameKey};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_TUNNEL_HOSTNAMES: usize = 256;
pub const MAX_TUNNEL_DELEGATIONS: usize = 256;
/// Allow an earlier request with an uncertain result to become visible
/// before making the final absence check.
pub const TUNNEL_CLEANUP_RECHECK: u64 = 30;
/// Time reserved for a provider operation dispatched by an earlier worker.
pub const TUNNEL_DISPATCH_SECONDS: u64 = 30;
pub const MAX_PROVIDER_RETRY_SECONDS: u64 = 600;
pub const TUNNEL_STOP_GRACE: u64 = 5;
pub const TUNNEL_WORKER_POLL_SECONDS: u64 = 2;
pub const TUNNEL_CONNECTOR_LEASE_SECONDS: u64 = 40;

const CONNECTOR_REFRESH_SECONDS: u64 = super::INGRESS_REFRESH_WINDOW_MILLIS.div_ceil(1_000);
const CONNECTOR_RENEW_AT: u64 = super::INGRESS_ACTIVATION_MARGIN_SECONDS
    + 2 * TUNNEL_WORKER_POLL_SECONDS
    + CONNECTOR_REFRESH_SECONDS;

/// Leave room for a worker poll, a node refresh, and the node's activation margin.
pub fn connector_needs_renewal(now: Timestamp, until: Timestamp) -> bool {
    until <= now.saturating_add(CONNECTOR_RENEW_AT)
}

/// Convert the committed connector grant to time usable by the node.
pub fn connector_span(now: Timestamp, until: Timestamp) -> u64 {
    until
        .saturating_sub(now)
        .saturating_sub(super::INGRESS_ACTIVATION_MARGIN_SECONDS)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKeyKind {
    User,
    Account,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelAccount {
    pub account_id: String,
    pub zone_id: String,
    pub zone_name: String,
    pub key_kind: TunnelKeyKind,
}

impl TunnelAccount {
    pub fn contains(&self, hostname: &str) -> bool {
        hostname == self.zone_name
            || hostname
                .strip_suffix(&self.zone_name)
                .is_some_and(|prefix| prefix.ends_with('.'))
    }

    pub fn is_valid(&self) -> bool {
        [&self.account_id, &self.zone_id].into_iter().all(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) && crate::replay_canonical_hostname(&self.zone_name).as_deref()
            == Ok(self.zone_name.as_str())
    }

    pub fn same_scope(&self, other: &Self) -> bool {
        self.account_id == other.account_id
            && self.zone_id == other.zone_id
            && self.zone_name == other.zone_name
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelDelegation {
    pub project: ProjectScope,
    pub name: String,
    pub suffix: bool,
}

impl TunnelDelegation {
    pub fn allows(&self, project: ProjectScope, name: &str) -> bool {
        self.project == project
            && (name == self.name
                || self.suffix
                    && name
                        .strip_suffix(&self.name)
                        .is_some_and(|prefix| prefix.ends_with('.')))
    }
}

/// A successful read of the provider does not expose either credential to a person.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelProvider {
    pub account: TunnelAccount,
    pub credential: Uuid,
    pub key_revision: Version,
    pub key: WrappedHostnameKey,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelHandle {
    pub intent: Uuid,
    pub id: Option<String>,
    pub token: Option<WrappedHostnameKey>,
    #[serde(default)]
    pub token_revision: Version,
    pub empty_since: Option<Timestamp>,
    pub checked_absent: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelPublication {
    pub route: Object,
    pub hostname: String,
    pub generation: Version,
    /// Also used as the name of the node's private origin socket.
    pub intent: Uuid,
    pub dns_id: Option<String>,
    /// The target of our last DNS create, including an uncertain response.
    #[serde(default)]
    pub dns_target: Option<String>,
    #[serde(default)]
    pub issue: Option<TunnelWait>,
    #[serde(default)]
    pub retry_at: Timestamp,
    pub withdrawing_since: Option<Timestamp>,
    pub checked_absent: bool,
    pub dns_conflict: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelRoute {
    pub hostname: String,
    pub origin: Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelOriginGrant {
    pub hostname: String,
    pub origin: Uuid,
    pub upstream: crate::IngressPublication,
    pub hostname_connections: u16,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelNodeGrant {
    pub intent: Uuid,
    #[serde(default)]
    pub token_revision: Version,
    pub until: Timestamp,
    pub origins: Vec<TunnelOriginGrant>,
    #[serde(default)]
    pub connect: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelConnector {
    pub node: NodeActor,
    pub until: Timestamp,
    pub ready: bool,
    pub stopping: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelOriginReport {
    pub node: NodeActor,
    pub until: Timestamp,
    pub origins: Vec<Uuid>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelWait {
    TunnelPending,
    TokenPending,
    ConnectorPending,
    OnlyOneConnector,
    OriginPending,
    RoutesPending,
    DnsPending,
    DnsOccupied,
    ProviderUnavailable,
    ProviderRateLimited,
    ProviderKeyDenied,
    ProviderOwnershipChanged,
    ProviderConfigurationInvalid,
    SecretUnavailable,
    Withdrawing,
    Active,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TunnelEffect {
    EnsureTunnel,
    FetchToken,
    RotateToken,
    SetRoutes { routes: Vec<TunnelRoute> },
    EnsureDns { publication: Uuid },
    RemoveDns { publication: Uuid },
    RemoveTunnel,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "result",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TunnelEffectResult {
    Tunnel {
        id: String,
    },
    Token {
        token: WrappedHostnameKey,
    },
    Dns {
        id: String,
    },
    Done,
    MissingTunnel,
    Failed {
        reason: TunnelWait,
        retry_at: Timestamp,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelDispatch {
    pub worker: Uuid,
    pub until: Timestamp,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunnelState {
    pub revision: Version,
    pub provider: Option<TunnelProvider>,
    pub tunnel: Option<TunnelHandle>,
    pub delegations: Vec<TunnelDelegation>,
    pub publications: Vec<TunnelPublication>,
    pub connectors: Vec<TunnelConnector>,
    #[serde(default)]
    pub origin_reports: Vec<TunnelOriginReport>,
    #[serde(default)]
    pub token_holders: Vec<NodeActor>,
    #[serde(default)]
    pub rotate_token: bool,
    pub routes: Vec<TunnelRoute>,
    pub effect: Option<TunnelEffect>,
    pub effect_number: Version,
    pub dispatch: Option<TunnelDispatch>,
    pub issue: Option<TunnelWait>,
    pub retry_at: Timestamp,
}

impl TunnelState {
    /// The report exists only while this node proves at least one private
    /// socket is listening. Its list contains the individual healthy names.
    fn origin_report(&self, node: NodeActor, now: Timestamp) -> Option<&TunnelOriginReport> {
        self.origin_reports
            .iter()
            .find(|report| report.node == node && now < report.until)
    }

    pub fn origins_listening(&self, node: NodeActor, now: Timestamp) -> bool {
        self.origin_report(node, now).is_some()
    }

    pub fn origin_ready(&self, node: NodeActor, origin: Uuid, now: Timestamp) -> bool {
        self.origin_report(node, now)
            .is_some_and(|report| report.origins.contains(&origin))
    }

    /// An eligible node already authorized for the token can renew while the
    /// provider processes rotation. Do not copy the old token to new holders.
    pub fn can_deliver_token(&self, node: NodeActor) -> bool {
        !self.rotate_token || self.token_holders.binary_search(&node).is_ok()
    }

    pub fn connector_serves(&self, connector: &TunnelConnector, now: Timestamp) -> bool {
        self.tunnel
            .as_ref()
            .is_some_and(|handle| handle.token.is_some())
            && self.can_deliver_token(connector.node)
            && connector.ready
            && !connector.stopping
            && now < connector.until
            && self.origins_listening(connector.node, now)
    }

    pub fn publication_ready(&self, origin: Uuid, now: Timestamp) -> bool {
        self.routes.iter().any(|route| route.origin == origin)
            && self.connectors.iter().any(|node| {
                self.connector_serves(node, now) && self.origin_ready(node.node, origin, now)
            })
    }

    pub fn desired_routes(&self) -> Vec<TunnelRoute> {
        self.publications
            .iter()
            .filter(|row| row.withdrawing_since.is_none() && !row.dns_conflict)
            .map(|row| TunnelRoute {
                hostname: row.hostname.clone(),
                origin: row.intent,
            })
            .collect()
    }

    pub fn publication(&self, route: Object) -> Option<&TunnelPublication> {
        self.publications.iter().find(|row| row.route == route)
    }

    /// The persisted effect takes precedence after a crash. Mutating provider
    /// calls always use the intent and scope already in this record.
    pub fn next_effect(&self, now: Timestamp) -> Option<TunnelEffect> {
        if self.retry_at > now {
            return None;
        }
        if let Some(effect) = &self.effect {
            return Some(effect.clone());
        }
        let tunnel = self.tunnel.as_ref()?;
        let desired = self.desired_routes();
        if tunnel.id.is_none() && !desired.is_empty() {
            return Some(TunnelEffect::EnsureTunnel);
        }
        if self.rotate_token && tunnel.id.is_some() && tunnel.token.is_some() {
            return Some(TunnelEffect::RotateToken);
        }
        if tunnel.id.is_some() && self.routes != desired {
            return Some(TunnelEffect::SetRoutes { routes: desired });
        }
        if !self.routes.is_empty() && tunnel.token.is_none() {
            return Some(TunnelEffect::FetchToken);
        }
        for row in &self.publications {
            if now < row.retry_at {
                continue;
            }
            let old_target = row.dns_target.is_some() && row.dns_target != tunnel.id;
            let remove = row.withdrawing_since.is_some_and(|since| {
                (row.dns_target.is_some() || tunnel.id.is_some())
                    && (row.dns_id.is_some()
                        || !row.checked_absent
                        || now >= since.saturating_add(TUNNEL_CLEANUP_RECHECK))
            });
            if remove || (row.withdrawing_since.is_none() && old_target) {
                return Some(TunnelEffect::RemoveDns {
                    publication: row.intent,
                });
            }
            if row.withdrawing_since.is_none()
                && tunnel.id.is_some()
                && row.dns_id.is_none()
                && (row.dns_conflict || self.publication_ready(row.intent, now))
            {
                return Some(TunnelEffect::EnsureDns {
                    publication: row.intent,
                });
            }
        }
        if self.publications.is_empty()
            && self
                .connectors
                .iter()
                .all(|node| node.stopping && now >= node.until.saturating_add(TUNNEL_STOP_GRACE))
            && tunnel.empty_since.is_some_and(|since| {
                !tunnel.checked_absent || now >= since.saturating_add(TUNNEL_CLEANUP_RECHECK)
            })
        {
            return Some(TunnelEffect::RemoveTunnel);
        }
        None
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TunnelMutation {
    Configure {
        provider: TunnelProvider,
        expected_revision: Version,
    },
    Delegate {
        delegation: TunnelDelegation,
        allowed: bool,
    },
    Claim {
        route: Object,
        route_generation: Version,
        intent: Uuid,
    },
    Withdraw {
        route: Object,
    },
    RemoveProvider,
    AbandonProvider,
    Begin {
        expected_revision: Version,
        effect: TunnelEffect,
        worker: Uuid,
    },
    Resume {
        expected_revision: Version,
        worker: Uuid,
    },
    Complete {
        expected_revision: Version,
        worker: Uuid,
        result: TunnelEffectResult,
    },
    Assign {
        expected_revision: Version,
        nodes: Vec<NodeActor>,
    },
}

impl TunnelMutation {
    pub fn internal(&self) -> bool {
        matches!(
            self,
            Self::Begin { .. } | Self::Resume { .. } | Self::Complete { .. } | Self::Assign { .. }
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TunnelQuery {
    Work,
    Candidates,
    Operator,
    Publication(Object),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub account: Option<TunnelAccount>,
    pub key_revision: Version,
    pub https_ends_at_provider: bool,
    pub security_notice: String,
    pub hostnames: Vec<TunnelHostnameStatus>,
    pub connectors: Vec<TunnelConnector>,
    pub delegations: Vec<TunnelDelegation>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelHostnameStatus {
    pub hostname: String,
    pub route_id: Uuid,
    pub generation: Version,
    pub reason: TunnelWait,
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    #[test]
    fn connector_renewal_remains_usable_through_each_poll_and_refresh() {
        let mut until = TUNNEL_CONNECTOR_LEASE_SECONDS;
        for now in 0..(4 * TUNNEL_CONNECTOR_LEASE_SECONDS) {
            assert!(connector_span(now, until) > 0, "grant expired at {now}");
            if now % TUNNEL_WORKER_POLL_SECONDS == 1 && connector_needs_renewal(now, until) {
                // A node may receive this grant up to one refresh after the
                // worker decides to renew it.
                assert!(connector_span(now + CONNECTOR_REFRESH_SECONDS, until) > 0);
                until = now + TUNNEL_CONNECTOR_LEASE_SECONDS;
            }
        }
        assert_eq!(connector_span(until, until), 0);
    }
}

/// Acknowledges exactly what can remain at the provider after local removal.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbandonedTunnel {
    pub tunnel_id: Option<String>,
    pub records: Vec<AbandonedTunnelRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AbandonedTunnelRecord {
    pub hostname: String,
    pub id: Option<String>,
    pub intent: Uuid,
}
