//! How the API stores a secret without keeping it: the control process seals
//! the value before anything is proposed, logged or replicated.

use canaveral_domain::{ErrorCode, Fingerprint, ProjectScope, SealedSecret, Version};
use std::{future::Future, pin::Pin};
use uuid::Uuid;

/// A request to store `value` as one revision of a secret. It has no `Debug`,
/// so it cannot reach a log line by accident.
pub struct SecretIntent<'a> {
    pub project: ProjectScope,
    pub secret_id: Uuid,
    pub operation_id: Uuid,
    pub revision: Version,
    /// Set when the request creates the secret.
    pub name: Option<&'a str>,
    pub value: &'a [u8],
}

pub type Sealing<'a> =
    Pin<Box<dyn Future<Output = Result<(SealedSecret, Fingerprint), ErrorCode>> + Send + 'a>>;

/// The installation's secrets key, as the API uses it.
pub trait SecretCustody: Send + Sync {
    /// Seal the value and return the request's fingerprint. A retry seals to
    /// other bytes, so the fingerprint comes from what was asked. It is keyed,
    /// because a stored plain hash would confirm a guessed value.
    fn seal<'a>(&'a self, intent: SecretIntent<'a>) -> Sealing<'a>;
}
