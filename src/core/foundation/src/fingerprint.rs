use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn into_bytes(self) -> [u8; 32] {
        self.0
    }

    pub fn bytes(self) -> [u8; 32] {
        self.0
    }

    /// A fingerprint its caller computed with a secret key. Intent that holds
    /// a value someone could guess needs one: a plain hash of it, kept in a
    /// receipt, would confirm the guess.
    pub fn from_keyed_tag(tag: [u8; 32]) -> Self {
        Self(tag)
    }

    /// Hash canonical, validated intent. Never pass a password or raw token.
    pub fn of(canonical_intent: &[u8]) -> Self {
        Self(Sha256::digest(canonical_intent).into())
    }
}
