//! The key of one encrypted backup.
//!
//! A backup is encrypted for the installation's recovery key. The control
//! node makes a fresh X25519 key for each backup, agrees on a key with the
//! registered public key and forgets both. Only the recovery key's holder can
//! agree on it again. They do that on their own machine, for one backup at a
//! time: the restore asks with a [`BackupKeyRequest`] and gets back an unlock
//! code that opens nothing else, so the recovery key never leaves its owner.

use crate::{valid_recovery_public_key, Timestamp};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Domain separation for the key of a backup. The CLI derives the same key;
/// its test compares the two.
pub const BACKUP_KEY_CONTEXT: &[u8] = b"canaveral backup key v1\0";
const REQUEST: &str = "canaveral-backup-request-";
const UNLOCK: &str = "canaveral-backup-unlock-";

/// What the holder of the recovery key needs to unlock one backup. It holds
/// nothing secret.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackupKeyRequest {
    pub installation_id: Uuid,
    /// When the backup was made, in seconds since 1970.
    pub created_at: Timestamp,
    /// The backup's own X25519 public key.
    pub ephemeral: [u8; 32],
    /// The recovery public key the backup was made for.
    pub recipient: [u8; 32],
}

impl BackupKeyRequest {
    /// Make the key of a new backup from 32 fresh random bytes. `None` when
    /// `recipient` is not a usable key.
    pub fn seal(
        installation_id: Uuid,
        created_at: Timestamp,
        recipient: [u8; 32],
        random: [u8; 32],
    ) -> Option<(Self, [u8; 32])> {
        let point = VerifyingKey::from_bytes(&recipient)
            .ok()
            .filter(|_| valid_recovery_public_key(&recipient))?
            .to_montgomery();
        let request = Self {
            installation_id,
            created_at,
            ephemeral: MontgomeryPoint::mul_base_clamped(random).to_bytes(),
            recipient,
        };
        let key = request.key(&point.mul_clamped(random).to_bytes())?;
        Some((request, key))
    }

    /// The backup's key from the agreed secret. `None` for the all-zero
    /// secret, which an invalid public key gives.
    pub fn key(&self, shared: &[u8; 32]) -> Option<[u8; 32]> {
        (*shared != [0; 32]).then(|| {
            let mut hash = Sha256::new();
            hash.update(BACKUP_KEY_CONTEXT);
            hash.update(shared);
            hash.update(self.to_bytes());
            hash.finalize().into()
        })
    }

    /// The canonical bytes, bound into the key.
    pub fn to_bytes(&self) -> [u8; 88] {
        let mut bytes = [0; 88];
        bytes[..16].copy_from_slice(self.installation_id.as_bytes());
        bytes[16..24].copy_from_slice(&self.created_at.to_be_bytes());
        bytes[24..56].copy_from_slice(&self.ephemeral);
        bytes[56..].copy_from_slice(&self.recipient);
        bytes
    }

    pub fn from_bytes(bytes: &[u8; 88]) -> Self {
        let part = |at: usize| std::array::from_fn(|offset| bytes[at + offset]);
        Self {
            installation_id: Uuid::from_bytes(std::array::from_fn(|at| bytes[at])),
            created_at: Timestamp::from_be_bytes(std::array::from_fn(|at| bytes[16 + at])),
            ephemeral: part(24),
            recipient: part(56),
        }
    }

    /// The request as one word to copy to the machine with the recovery key.
    pub fn encode(&self) -> String {
        format!("{REQUEST}{}", URL_SAFE_NO_PAD.encode(self.to_bytes()))
    }

    pub fn parse(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD
            .decode(text.trim().strip_prefix(REQUEST)?)
            .ok()?;
        Some(Self::from_bytes(&bytes.try_into().ok()?))
    }
}

/// The unlock code for a backup's key, and back.
pub fn encode_backup_unlock(key: &[u8; 32]) -> String {
    format!("{UNLOCK}{}", URL_SAFE_NO_PAD.encode(key))
}

pub fn parse_backup_unlock(text: &str) -> Option<[u8; 32]> {
    URL_SAFE_NO_PAD
        .decode(text.trim().strip_prefix(UNLOCK)?)
        .ok()?
        .try_into()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn agree(owner: &SigningKey, request: &BackupKeyRequest) -> Option<[u8; 32]> {
        request.key(
            &MontgomeryPoint(request.ephemeral)
                .mul_clamped(owner.to_scalar_bytes())
                .to_bytes(),
        )
    }

    #[test]
    fn only_the_recovery_key_agrees_on_the_key_of_a_backup() {
        let owner = SigningKey::from_bytes(&[7; 32]);
        let recipient = owner.verifying_key().to_bytes();
        let installation = Uuid::from_u128(1);
        let (request, key) =
            BackupKeyRequest::seal(installation, 1_000, recipient, [9; 32]).unwrap();
        assert_eq!(agree(&owner, &request), Some(key));
        assert_ne!(
            agree(&SigningKey::from_bytes(&[8; 32]), &request),
            Some(key)
        );

        let copied = BackupKeyRequest::parse(&format!(" {}\n", request.encode())).unwrap();
        assert_eq!(copied, request);
        // Another backup has another key, also at the same moment.
        let (_, second) = BackupKeyRequest::seal(installation, 1_000, recipient, [10; 32]).unwrap();
        assert_ne!(second, key);
        // The key is bound to everything the request says.
        for changed in [
            BackupKeyRequest {
                installation_id: Uuid::from_u128(2),
                ..request
            },
            BackupKeyRequest {
                created_at: 1_001,
                ..request
            },
        ] {
            assert_ne!(agree(&owner, &changed), Some(key));
        }
    }

    #[test]
    fn unusable_keys_and_malformed_words_are_refused() {
        assert!(BackupKeyRequest::seal(Uuid::nil(), 0, [0; 32], [9; 32]).is_none());
        let request = BackupKeyRequest {
            installation_id: Uuid::nil(),
            created_at: 0,
            ephemeral: [0; 32],
            recipient: [0; 32],
        };
        assert_eq!(agree(&SigningKey::from_bytes(&[7; 32]), &request), None);
        let unlock = encode_backup_unlock(&[5; 32]);
        assert_eq!(parse_backup_unlock(&unlock), Some([5; 32]));
        assert_eq!(parse_backup_unlock(&unlock[..unlock.len() - 2]), None);
        assert_eq!(parse_backup_unlock(&request.encode()), None);
        assert_eq!(BackupKeyRequest::parse(&unlock), None);
        assert_eq!(
            BackupKeyRequest::parse("canaveral-backup-request-AAAA"),
            None
        );
    }
}
