//! Named values a project keeps for its services.
//!
//! The replicated state holds a secret's name, its revision and a sealed
//! value. No type here can hold the value itself: the control node that
//! receives it seals it before it proposes anything.

use crate::{Object, ProjectScope, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The largest value a secret may hold, before sealing.
pub const MAX_SECRET_VALUE_BYTES: usize = 32 * 1024;
/// A value is padded to a multiple of this before sealing, so the size of a
/// sealed one tells apart only values that differ by about this much.
pub const SECRET_PADDING_BYTES: usize = 1024;
/// How many secrets one project may keep.
pub const MAX_PROJECT_SECRETS: u64 = 256;

/// What anybody may read back about a secret. The value is not part of it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Secret {
    pub id: Uuid,
    pub project: ProjectScope,
    pub name: String,
    /// Rises with every new value. The current one was sealed for it.
    pub version: Version,
    /// The machines that received the current value and have since been
    /// removed. Filled in when a secret is read, never stored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_on: Vec<Uuid>,
}

/// What the host of a start may receive for one container.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceSecrets {
    pub project: ProjectScope,
    /// The revision of every secret that the service names, by secret. The
    /// containers of one start agree on it, or the host asks for all again.
    pub revisions: BTreeMap<Uuid, Version>,
    /// The container's own secrets.
    pub values: Vec<SealedServiceSecret>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SealedServiceSecret {
    pub id: Uuid,
    pub name: String,
    pub revision: Version,
    pub sealed: SealedSecret,
}

/// The newest revision of a secret that each machine received, by node and
/// incarnation. A machine that joins again under its old ID does not make up
/// for the one that was removed.
pub type SecretDeliveries = BTreeMap<Uuid, BTreeMap<u64, Version>>;

/// A snapshot row is tagged, so its object keys arrive as strings. Read the
/// incarnations from them; the stored form is the same either way.
pub fn decode_deliveries<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<SecretDeliveries, D::Error> {
    BTreeMap::<Uuid, BTreeMap<String, Version>>::deserialize(decoder)?
        .into_iter()
        .map(|(node, received)| {
            let received = received
                .into_iter()
                .map(|(key, revision)| {
                    let incarnation: u64 = key.parse().map_err(serde::de::Error::custom)?;
                    if incarnation.to_string() != key {
                        return Err(serde::de::Error::custom("invalid incarnation"));
                    }
                    Ok((incarnation, revision))
                })
                .collect::<Result<_, D::Error>>()?;
            Ok((node, received))
        })
        .collect()
}

pub const fn secret_object(project: ProjectScope, id: Uuid) -> Object {
    Object {
        collection: crate::Collection::Secrets { project },
        id,
    }
}

/// Names the key that sealed a value. It is derived one way from the key and
/// says nothing about it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretsKeyId(pub [u8; 32]);

/// The progress of a replacement. Only key identifiers are replicated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecretsKeyChange {
    Asked,
    Distributing { to: SecretsKeyId },
    Sealing { to: SecretsKeyId, left: u64 },
    Retiring { from: SecretsKeyId },
    Complete,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsRotation {
    pub request: Uuid,
    pub change: SecretsKeyChange,
    pub ready: Vec<Uuid>,
    pub waiting: Vec<Uuid>,
    pub old_key_lost: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<SecretsRotationProblem>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretsRotationReason {
    KeyFileUnwritable,
    KeyUnavailableOnLeader,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsRotationProblem {
    pub node: Uuid,
    pub reason: SecretsRotationReason,
}

impl SecretsRotation {
    pub fn valid(&self) -> bool {
        let sorted = |nodes: &[Uuid]| {
            nodes.iter().all(|node| !node.is_nil())
                && nodes.windows(2).all(|pair| pair[0] < pair[1])
        };
        !self.request.is_nil()
            && self.problem.is_none_or(|problem| !problem.node.is_nil())
            && sorted(&self.ready)
            && sorted(&self.waiting)
            && self
                .ready
                .iter()
                .all(|node| self.waiting.binary_search(node).is_err())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SecretsKeyState {
    pub key_id: SecretsKeyId,
    pub rotation: Option<SecretsRotation>,
}

impl SecretsKeyState {
    pub fn change(&self) -> Option<SecretsKeyChange> {
        self.rotation.as_ref().map(|rotation| rotation.change)
    }

    /// The key for a value that is stored now.
    pub fn sealing(&self) -> SecretsKeyId {
        match self.change() {
            Some(SecretsKeyChange::Sealing { to, .. }) => to,
            _ => self.key_id,
        }
    }

    /// Both keys are readable and exchanged only until the last old value is
    /// sealed again. The retiring identifier is used only for local deletion.
    pub fn next_key(&self) -> Option<SecretsKeyId> {
        match self.change() {
            Some(SecretsKeyChange::Distributing { to } | SecretsKeyChange::Sealing { to, .. }) => {
                Some(to)
            }
            _ => None,
        }
    }

    pub fn allows(&self, id: SecretsKeyId) -> bool {
        self.key_id == id || self.next_key() == Some(id)
    }
}

/// Operator-visible progress. It contains neither keys nor identifiers for them.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretsRotationStatus {
    pub state: &'static str,
    pub remaining: Option<u64>,
    pub request: Option<Uuid>,
    pub ready_nodes: Vec<SecretsRotationNode>,
    pub waiting_nodes: Vec<SecretsRotationNode>,
    pub reentry: Vec<SecretReentry>,
    pub old_key_retired: bool,
    pub retirement_scope: &'static str,
    pub reason: Option<&'static str>,
    pub reason_node: Option<SecretsRotationNode>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretsRotationNode {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretReentry {
    pub project: ProjectScope,
    pub project_name: String,
    pub id: Uuid,
    pub name: String,
}

/// A step fenced by the store's current leader and membership authority.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum SecretsKeyStep {
    Distribute {
        from: SecretsKeyId,
        to: SecretsKeyId,
    },
    Prepared {
        to: SecretsKeyId,
        ready: Vec<Uuid>,
        waiting: Vec<Uuid>,
        old_key_lost: bool,
    },
    RetryCandidate {
        to: SecretsKeyId,
    },
    ReportKeyLoss {
        to: SecretsKeyId,
        old_key_lost: bool,
    },
    Waiting {
        request: Uuid,
        problem: SecretsRotationProblem,
    },
    Unreadable {
        object: Object,
        revision: Version,
    },
    Reseal {
        object: Object,
        revision: Version,
        sealed: SealedSecret,
    },
    Finish {
        to: SecretsKeyId,
    },
    Retired {
        to: SecretsKeyId,
        ready: Vec<Uuid>,
        waiting: Vec<Uuid>,
    },
}

/// A stored value under a key that is on its way out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OldSecretValue {
    pub object: Object,
    pub revision: Version,
    pub sealed: SealedSecret,
}

/// A sealed value: a format version, the identifier of the key that sealed
/// it, a nonce, the ciphertext and its authentication tag.
#[derive(Clone, Eq, PartialEq)]
pub struct SealedSecret(Vec<u8>);

impl SealedSecret {
    pub const FORMAT: u8 = 1;
    pub const KEY_ID_BYTES: usize = 32;
    pub const NONCE_BYTES: usize = 12;
    pub const HEADER_BYTES: usize = 1 + Self::KEY_ID_BYTES + Self::NONCE_BYTES;
    pub const TAG_BYTES: usize = 16;
    /// The value's length, in front of the value and its padding.
    pub const LENGTH_BYTES: usize = 4;
    pub const MAX_PADDED_BYTES: usize =
        (MAX_SECRET_VALUE_BYTES + Self::LENGTH_BYTES).next_multiple_of(SECRET_PADDING_BYTES);

    /// `None` unless `envelope` has this format and could hold a value within
    /// the limit.
    pub fn new(envelope: Vec<u8>) -> Option<Self> {
        let padded = envelope
            .len()
            .checked_sub(Self::HEADER_BYTES + Self::TAG_BYTES)?;
        (envelope.first() == Some(&Self::FORMAT)
            && padded.is_multiple_of(SECRET_PADDING_BYTES)
            && (1..=Self::MAX_PADDED_BYTES).contains(&padded))
        .then_some(Self(envelope))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn key_id(&self) -> SecretsKeyId {
        let mut id = [0; Self::KEY_ID_BYTES];
        id.copy_from_slice(&self.0[1..1 + Self::KEY_ID_BYTES]);
        SecretsKeyId(id)
    }
}

impl std::fmt::Debug for SealedSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SealedSecret([redacted])")
    }
}

impl Serialize for SealedSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for SealedSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD
            .decode(encoded)
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| serde::de::Error::custom("invalid sealed secret"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(padded: usize) -> Vec<u8> {
        let mut bytes = vec![7; SealedSecret::HEADER_BYTES + SealedSecret::TAG_BYTES + padded];
        bytes[0] = SealedSecret::FORMAT;
        bytes
    }

    #[test]
    fn a_sealed_secret_has_one_format_and_a_bounded_size() {
        for size in [SECRET_PADDING_BYTES, SealedSecret::MAX_PADDED_BYTES] {
            let sealed = SealedSecret::new(envelope(size)).unwrap();
            assert_eq!(sealed.key_id(), SecretsKeyId([7; 32]));
            assert_eq!(format!("{sealed:?}"), "SealedSecret([redacted])");
            let stored = serde_json::to_string(&sealed).unwrap();
            assert_eq!(
                serde_json::from_str::<SealedSecret>(&stored).unwrap(),
                sealed
            );
        }
        for size in [
            0,
            1,
            SECRET_PADDING_BYTES - 1,
            SealedSecret::MAX_PADDED_BYTES + SECRET_PADDING_BYTES,
        ] {
            assert!(SealedSecret::new(envelope(size)).is_none(), "{size}");
        }
        assert!(SealedSecret::new(Vec::new()).is_none());
        let mut later = envelope(SECRET_PADDING_BYTES);
        later[0] = 2;
        assert!(SealedSecret::new(later.clone()).is_none());
        for refused in [STANDARD.encode(later), "not base64".into(), String::new()] {
            assert!(serde_json::from_value::<SealedSecret>(refused.into()).is_err());
        }
    }
}
