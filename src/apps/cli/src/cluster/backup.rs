//! Unlock an encrypted backup of the cluster state. This runs offline, on the
//! machine that has the recovery key. It gives a code for one backup, so the
//! key itself never goes near the machine that is being restored.

use super::{recovery_key::open_key_file, Failure};
use crate::local;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use clap::Subcommand;
use curve25519_dalek::montgomery::MontgomeryPoint;
use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

/// These must equal the domain's; a test compares them.
const CONTEXT: &[u8] = b"canaveral backup key v1\0";
const REQUEST: &str = "canaveral-backup-request-";
const UNLOCK: &str = "canaveral-backup-unlock-";

#[derive(Subcommand)]
pub(super) enum Backup {
    /// Print the code that unlocks one backup, from the request that
    /// `canaverald restore` shows. Works offline.
    Unlock {
        /// The recovery key file. A symlink is never followed.
        #[arg(long)]
        key_file: PathBuf,
        /// The request, starting with `canaveral-backup-request-`.
        request: String,
    },
}

impl Backup {
    pub(super) fn run(&self) -> Result<Value, Failure> {
        let Self::Unlock { key_file, request } = self;
        let code = unlock(&open_key_file(key_file, false)?, request)?;
        Ok(json!({ "unlockCode": code }))
    }
}

/// The request holds the installation (16 bytes), the time (8), the backup's
/// X25519 public key (32) and the recovery public key it is for (32).
fn unlock(key: &SigningKey, request: &str) -> Result<String, Failure> {
    let request: [u8; 88] = request
        .trim()
        .strip_prefix(REQUEST)
        .and_then(|text| URL_SAFE_NO_PAD.decode(text).ok())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| local("that is not a backup request; copy the whole line"))?;
    let recipient: [u8; 32] = request[56..].try_into().expect("32 bytes");
    if key.verifying_key().to_bytes() != recipient {
        return Err(local(
            "this backup needs another recovery key; `canaverald restore` shows its fingerprint",
        ));
    }
    let ephemeral: [u8; 32] = request[24..56].try_into().expect("32 bytes");
    let shared = MontgomeryPoint(ephemeral)
        .mul_clamped(key.to_scalar_bytes())
        .to_bytes();
    if shared == [0; 32] {
        return Err(local("that is not a valid backup request"));
    }
    let mut hash = Sha256::new();
    hash.update(CONTEXT);
    hash.update(shared);
    hash.update(request);
    Ok(format!(
        "{UNLOCK}{}",
        URL_SAFE_NO_PAD.encode(hash.finalize())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{encode_backup_unlock, BackupKeyRequest};
    use uuid::Uuid;

    #[test]
    fn unlocks_what_the_control_node_sealed() {
        let owner = SigningKey::from_bytes(&[7; 32]);
        let recipient = owner.verifying_key().to_bytes();
        let (request, key) =
            BackupKeyRequest::seal(Uuid::from_u128(1), 1_000, recipient, [9; 32]).unwrap();
        assert_eq!(
            unlock(&owner, &request.encode()).unwrap(),
            encode_backup_unlock(&key)
        );
        let other = SigningKey::from_bytes(&[8; 32]);
        assert!(unlock(&other, &request.encode()).is_err());
        assert!(unlock(&owner, &request.encode()[..60]).is_err());
        assert!(unlock(&owner, &encode_backup_unlock(&key)).is_err());
    }
}
