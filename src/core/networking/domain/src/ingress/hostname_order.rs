use crate::{NodeActor, Timestamp, Version};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const HOSTNAME_ORDER_RETRY_SECONDS: u64 = 300;
/// 1 December 2026. This version did not exist before, so a machine with an
/// earlier date has not found the time yet. A build has no date of its own.
pub const EARLIEST_CERTIFICATE_DATE: Timestamp = 1_796_083_200;
pub const HOSTNAME_CHALLENGE_WAIT_SECONDS: u64 = 60;
pub const HOSTNAME_CHALLENGE_FRESH_SECONDS: u64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostnameOrderState {
    ProofFresh,
    Creating,
    ChallengePublished,
    ChallengeAnswered,
    Finalising,
    Finalised,
    CertificateStored,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostnameOrderFailure {
    Cancelled,
    ProofRecheckFailed,
    CreationUncertain,
    OrderRejected,
    ChallengeTimedOut,
    ValidationRejected,
    FinalisationRejected,
    CertificateRejected,
    HostnameWrappingKeyUnavailable,
    /// The authority found no usable address record for the name.
    AddressNotFound,
    /// The authority could not connect to port 80 at the name's address.
    PortUnreachable,
    /// Something else answered the authority's request on port 80.
    WrongAnswer,
    /// The authority refused the order because of its own limits.
    AuthorityLimited,
    /// This installation's daily order limit is used up. Only reported.
    OrderLimitReached,
    /// The control leader's date does not fit a new certificate.
    ControlClockWrong,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameCertificateLifetime {
    pub not_before: Timestamp,
    pub expires_at: Timestamp,
}

impl HostnameCertificateLifetime {
    /// Round toward the start of the validity period.
    pub fn renew_at(self) -> Option<Timestamp> {
        let duration = self.expires_at.checked_sub(self.not_before)?;
        if duration == 0 {
            return None;
        }
        let third_rounded_up = duration.div_ceil(3);
        Some(self.expires_at - third_rounded_up)
    }
}

/// Durable intent and observations for an exact claim generation. The
/// provider locator and timestamps carry no certificate or account keys.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameOrder {
    pub attempt_id: Uuid,
    pub revision: Version,
    pub state: HostnameOrderState,
    pub started_at: Timestamp,
    pub authority_order: Option<String>,
    pub challenge_deadline: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<HostnameOrderChallenge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_key: Option<crate::WrappedHostnameKey>,
    pub failure: Option<HostnameOrderFailure>,
    pub retry_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "step",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum HostnameOrderUpdate {
    DispatchCreate,
    RecordAuthorityOrder {
        authority_order: String,
    },
    PublishChallenge {
        authority_order: String,
        response: HostnameChallengeResponse,
    },
    RecordReadyOrder {
        authority_order: String,
    },
    ConfirmChallenge,
    DispatchFinalise {
        key: crate::WrappedHostnameKey,
    },
    ConfirmFinalised,
    StoreCertificate {
        lifetime: HostnameCertificateLifetime,
        chain_pem: String,
    },
    /// Keep the finished order and say that the leader's date is wrong.
    WaitForClock,
    Fail {
        reason: HostnameOrderFailure,
    },
}

impl HostnameOrderUpdate {
    /// A known locator may be handed back after the dispatching leader steps down.
    pub fn requires_local_order_leader(&self) -> bool {
        !matches!(self, Self::RecordAuthorityOrder { .. })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostnameCertificateState {
    #[default]
    NotRequested,
    Issuing,
    Ready,
    Renewing,
    Expired,
    Failed,
    Withdrawing,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameCertificateStatus {
    pub state: HostnameCertificateState,
    pub expires_at: Option<Timestamp>,
    pub last_attempt_at: Option<Timestamp>,
    pub failure_reason: Option<HostnameOrderFailure>,
    /// The earliest next attempt, while an order waits for a fixed time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapping_key_issue: Option<crate::HostnameWrappingKeyIssue>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameCertificate {
    pub attempt_id: Uuid,
    pub lifetime: HostnameCertificateLifetime,
}

/// HTTP-01 material is public at the exact challenge URL. Keep it out of
/// diagnostic formatting and use the same syntax checks at every boundary.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameChallengeResponse {
    token: String,
    key_authorization: String,
}

impl HostnameChallengeResponse {
    pub fn new(token: String, key_authorization: String) -> Option<Self> {
        let response = Self {
            token,
            key_authorization,
        };
        response.is_valid().then_some(response)
    }

    pub fn is_valid(&self) -> bool {
        let base64url = |value: &str| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        };
        (22..=256).contains(&self.token.len())
            && base64url(&self.token)
            && self
                .key_authorization
                .strip_prefix(&self.token)
                .and_then(|remainder| remainder.strip_prefix('.'))
                .is_some_and(|thumbprint| thumbprint.len() == 43 && base64url(thumbprint))
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn key_authorization(&self) -> &str {
        &self.key_authorization
    }
}

impl std::fmt::Debug for HostnameChallengeResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("HostnameChallengeResponse([redacted])")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameOrderChallenge {
    pub response: HostnameChallengeResponse,
    /// The hosts granted the challenge response, one receipt each.
    pub grants: Vec<HostnameChallengeReceipt>,
}

/// A host's receipt for a challenge response it was offered.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostnameChallengeReceipt {
    pub node: NodeActor,
    pub identity_revision: Version,
    pub projection: Version,
    pub offered_until: Timestamp,
    pub acknowledged_until: Timestamp,
}
