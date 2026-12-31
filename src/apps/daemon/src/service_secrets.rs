//! The key that seals service secrets, and the only code that opens one.
//!
//! The key is a file on the control node, outside the replicated state. The
//! state names it by an identifier, and a key that does not match that
//! identifier is never used.

use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use canaveral_domain::{
    Actor, Applied, Command, CommandV2, ErrorCode, Fingerprint, MAX_SECRET_VALUE_BYTES, Mutation,
    Outcome, Query, QueryKind, SECRET_PADDING_BYTES, SealedSecret, SecretsKeyId, SecretsKeyState,
    ServiceSecrets, StorageResult, Store, StoreError, View,
};
use canaveral_store::{SqliteStore, replication::LeaderCommandAuthority};
use canaverald::{
    SecretCustody, SecretIntent,
    control_membership::{Allowing, SharedKey},
};
use ring::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey},
    hkdf::{HKDF_SHA256, Salt},
    hmac,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::private_file;

mod files;
mod handover;
mod rotation;

use files::KeyFiles;

const KEY_FILE_PREFIX: &[u8] = b"canaveral-service-secrets-key-v1\0";
const KEY_LEN: usize = 32;
const HEADER_LEN: usize = SealedSecret::HEADER_BYTES;
const KEY_ID_END: usize = 1 + SealedSecret::KEY_ID_BYTES;
const PURPOSE: &[u8] = b"canaveral-service-secrets-custody-v1";
const INTENT_PURPOSE: &[u8] = b"canaveral-secret-intent-v1\0";

/// Keep the memory of this process out of core dumps and away from other
/// processes of the same user. Processes that handle values call it first.
pub(crate) fn keep_out_of_dumps() -> io::Result<()> {
    use rustix::process::{Resource, Rlimit, setrlimit};
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    Ok(())
}

/// Keep the memory of this process, now and later, out of swap. Pages lock
/// when they are first used, so unused stacks cost nothing.
#[cfg(target_os = "linux")]
pub(crate) fn keep_out_of_swap() -> io::Result<()> {
    use rustix::mm::{MlockAllFlags, mlockall};
    mlockall(MlockAllFlags::CURRENT | MlockAllFlags::FUTURE | MlockAllFlags::ONFAULT)?;
    Ok(())
}

/// Whether this backup file carries the committed project wrapping key.
pub(crate) fn backup_key_matches(contents: &[u8], id: SecretsKeyId) -> bool {
    contents
        .strip_prefix(KEY_FILE_PREFIX)
        .and_then(WrappingKey::derive)
        .is_some_and(|key| key.id == id)
}

pub(crate) fn backup_key(path: &Path, id: SecretsKeyId) -> Option<Zeroizing<Vec<u8>>> {
    KeyFiles::new(path.to_owned()).backup(id)
}

pub(crate) fn versioned_key_path(path: &Path, id: SecretsKeyId) -> PathBuf {
    KeyFiles::new(path.to_owned()).version_path(id)
}

/// The key of this control node, checked against the committed identifier
/// before every use.
pub(crate) struct Custody {
    store: Arc<SqliteStore>,
    files: KeyFiles,
    ready: Mutex<Option<WrappingKey>>,
    sharing: Mutex<()>,
    receiving: handover::Receiving,
}

impl Custody {
    pub(crate) fn new(store: Arc<SqliteStore>, key_file: PathBuf) -> Self {
        Self {
            store,
            files: KeyFiles::new(key_file),
            ready: Mutex::new(None),
            sharing: Mutex::new(()),
            receiving: Default::default(),
        }
    }

    async fn committed(&self) -> StorageResult<Option<SecretsKeyId>> {
        Ok(self.key_state().await?.map(|state| state.key_id))
    }

    async fn key_state(&self) -> StorageResult<Option<SecretsKeyState>> {
        let query = Query {
            actor: Actor::Internal,
            at: 0,
            kind: QueryKind::SecretsKey,
        };
        match self.store.read(query).await? {
            Ok(view) => match view.value {
                View::SecretsKey(key_id) => Ok(key_id),
                _ => Err(StoreError::Corrupt),
            },
            Err(_) => Err(StoreError::Corrupt),
        }
    }

    /// Use the key whose identifier is committed. The first secret of an
    /// installation creates and commits it.
    async fn seal_intent(
        &self,
        intent: &SecretIntent<'_>,
    ) -> Result<(SealedSecret, Fingerprint), ErrorCode> {
        // Held to the end, so two first requests cannot make two keys.
        let mut ready = self.ready.lock().await;
        let committed = match self.key_state().await.map_err(unavailable)? {
            Some(state) => state.sealing(),
            // Nothing to replace in an installation that never sealed a value.
            None if intent.revision != 1 => return Err(ErrorCode::NotFound),
            None => self.have_first_made(&mut ready).await?,
        };
        let key = self.key(&mut ready, committed)?;
        let context = SecretContext {
            installation_id: self.store.identity().installation_id,
            project_id: intent.project.project_id,
            secret_id: intent.secret_id,
            value_revision: intent.revision,
        };
        let sealed = key
            .seal(context, intent.value)
            .map_err(|error| match error {
                CustodyError::ValueSize => ErrorCode::InvalidRequest,
                _ => ErrorCode::Internal,
            })?;
        Ok((sealed, key.fingerprint(intent)))
    }

    /// Whether this control node can open what is stored. Asked before a
    /// delivery goes on record, so a node without the key records none.
    pub(crate) async fn can_open(&self) -> Result<(), ErrorCode> {
        let mut ready = self.ready.lock().await;
        if let Some(state) = self.key_state().await.map_err(unavailable)? {
            self.key(&mut ready, state.sealing())?;
        }
        Ok(())
    }

    /// Open the values of a delivery that is on record. Nothing else in a
    /// running installation opens one.
    pub(crate) async fn open(
        &self,
        delivery: &ServiceSecrets,
    ) -> Result<Vec<SecretFile>, ErrorCode> {
        if delivery.values.is_empty() {
            return Ok(Vec::new());
        }
        let mut ready = self.ready.lock().await;
        let state = self
            .key_state()
            .await
            .map_err(unavailable)?
            .ok_or(ErrorCode::Internal)?;
        delivery
            .values
            .iter()
            .map(|secret| {
                let id = secret.sealed.key_id();
                if !state.allows(id) {
                    return Err(ErrorCode::SecretsKeyUnavailable);
                }
                let key = self.key(&mut ready, id)?;
                let context = SecretContext {
                    installation_id: self.store.identity().installation_id,
                    project_id: delivery.project.project_id,
                    secret_id: secret.id,
                    value_revision: secret.revision,
                };
                let value = key.open(context, &secret.sealed).map_err(|error| {
                    tracing::error!(
                        condition = "secret_unreadable",
                        secret = %secret.id,
                        revision = secret.revision,
                        ?error,
                        "a stored secret does not open"
                    );
                    ErrorCode::Internal
                })?;
                Ok(SecretFile {
                    name: secret.name.clone(),
                    value,
                })
            })
            .collect()
    }

    /// The key with the committed identifier, read again when the one in
    /// memory is another.
    fn key<'a>(
        &self,
        ready: &'a mut Option<WrappingKey>,
        committed: SecretsKeyId,
    ) -> Result<&'a WrappingKey, ErrorCode> {
        let key = match ready.take() {
            Some(key) if key.id == committed => key,
            _ => self.files.committed_key(committed).map_err(|error| {
                self.key_unavailable(
                    &error,
                    "this control node does not have the key of this installation's secrets",
                )
            })?,
        };
        Ok(ready.insert(key))
    }

    /// Commit the identifier of the first key. The commit names the leader and
    /// the voters it was decided under, and apply keeps the first identifier,
    /// so two leaders cannot both succeed.
    async fn commit(
        &self,
        leader: Option<LeaderCommandAuthority>,
        key_id: SecretsKeyId,
    ) -> Result<SecretsKeyId, ErrorCode> {
        let command = Command::V2(CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::RegisterSecretsKey { key_id },
        });
        let outcome = match leader {
            Some(leader) => {
                self.store
                    .propose_leader_command(leader, command)
                    .await
                    .map_err(unavailable)?
                    .outcome
            }
            None => self.store.propose(command).await.map_err(unavailable)?,
        };
        match outcome {
            Outcome::V1(Applied::Empty) => self
                .committed()
                .await
                .map_err(unavailable)?
                .ok_or(ErrorCode::Unavailable),
            Outcome::V1(_) => Err(ErrorCode::Unavailable),
        }
    }

    /// Tell the operator which file it is about. The error never holds a key.
    fn key_unavailable(&self, error: &io::Error, message: &'static str) -> ErrorCode {
        tracing::error!(
            condition = "secrets_key_unavailable",
            path = %self.files.path().display(),
            %error,
            "{message}"
        );
        ErrorCode::SecretsKeyUnavailable
    }
}

fn invalid_key(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unavailable(error: StoreError) -> ErrorCode {
    match error {
        StoreError::Corrupt => ErrorCode::Internal,
        _ => ErrorCode::Unavailable,
    }
}

impl SecretCustody for Custody {
    fn seal<'a>(&'a self, intent: SecretIntent<'a>) -> canaverald::Sealing<'a> {
        Box::pin(async move { self.seal_intent(&intent).await })
    }
}

impl SharedKey for Custody {
    fn allows_voters<'a>(
        &'a self,
        before: &'a BTreeSet<Uuid>,
        after: &'a BTreeSet<Uuid>,
    ) -> Allowing<'a> {
        Box::pin(self.allows(before, after))
    }
}

#[derive(Clone, Copy)]
struct SecretContext {
    installation_id: Uuid,
    project_id: Uuid,
    secret_id: Uuid,
    value_revision: u64,
}

impl SecretContext {
    fn associated_data(self, header: &[u8]) -> Vec<u8> {
        // UUIDs occupy 16 bytes each and the revision occupies 8 bytes.
        let mut data = Vec::with_capacity(PURPOSE.len() + HEADER_LEN + 56);
        data.extend_from_slice(PURPOSE);
        data.extend_from_slice(header);
        data.extend_from_slice(self.installation_id.as_bytes());
        data.extend_from_slice(self.project_id.as_bytes());
        data.extend_from_slice(self.secret_id.as_bytes());
        data.extend_from_slice(&self.value_revision.to_be_bytes());
        data
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CustodyError {
    KeyMismatch,
    ValueSize,
    InvalidEnvelope,
    SealFailed,
}

/// An opened value. It is erased when dropped and never printed. Only the
/// connection to the host that starts its container carries it.
pub(crate) struct SecretValue(Zeroizing<Vec<u8>>);

impl SecretValue {
    pub(crate) fn expose(&self) -> &[u8] {
        &self.0
    }
}

/// A secret under the name its container reads it by.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretFile {
    pub(crate) name: String,
    pub(crate) value: SecretValue,
}

impl Serialize for SecretValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&Zeroizing::new(STANDARD.encode(self.expose())))
    }
}

impl<'de> Deserialize<'de> for SecretValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The error of the decoder names a byte of the input, so it goes no
        // further.
        let invalid = || serde::de::Error::custom("a secret value is malformed");
        let encoded = Zeroizing::new(String::deserialize(deserializer).map_err(|_| invalid())?);
        let value = Zeroizing::new(STANDARD.decode(encoded.as_bytes()).map_err(|_| invalid())?);
        if value.is_empty() || value.len() > MAX_SECRET_VALUE_BYTES {
            return Err(invalid());
        }
        Ok(Self(value))
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue([redacted])")
    }
}

type KeyBytes = Zeroizing<[u8; KEY_LEN]>;

struct WrappingKey {
    secret: KeyBytes,
    cipher: LessSafeKey,
    id: SecretsKeyId,
    intents: hmac::Key,
}

impl WrappingKey {
    /// Load the key file: the purpose marker followed by 32 random bytes,
    /// owned by this user and readable by nobody else.
    fn load(path: &Path) -> io::Result<Self> {
        let malformed = || invalid_key("the file is not a service secrets key");
        let mut file = private_file::open_owned_credential(path)?;
        let mut bytes = Zeroizing::new([0; KEY_FILE_PREFIX.len() + KEY_LEN]);
        let mut trailing = Zeroizing::new([0]);
        file.read_exact(&mut bytes[..])?;
        if !bytes.starts_with(KEY_FILE_PREFIX) || file.read(&mut trailing[..])? != 0 {
            return Err(malformed());
        }
        Self::derive(&bytes[KEY_FILE_PREFIX.len()..]).ok_or_else(malformed)
    }

    /// Every use has its own key, and the identifier gives none of them away.
    fn derive(secret: &[u8]) -> Option<Self> {
        let key = Salt::new(HKDF_SHA256, PURPOSE).extract(secret);
        let cipher = key.expand(&[b"aead"], &CHACHA20_POLY1305).ok()?;
        let mut id = [0; SealedSecret::KEY_ID_BYTES];
        key.expand(&[b"key-id"], HKDF_SHA256)
            .and_then(|material| material.fill(&mut id))
            .ok()?;
        let intents = key.expand(&[b"fingerprint"], hmac::HMAC_SHA256).ok()?;
        Some(Self {
            secret: Zeroizing::new(secret.try_into().ok()?),
            cipher: LessSafeKey::new(UnboundKey::from(cipher)),
            id: SecretsKeyId(id),
            intents: intents.into(),
        })
    }

    /// Seal the value behind its length, padded so that the size of the
    /// result says little about it.
    fn seal(&self, context: SecretContext, value: &[u8]) -> Result<SealedSecret, CustodyError> {
        if value.is_empty() || value.len() > MAX_SECRET_VALUE_BYTES {
            return Err(CustodyError::ValueSize);
        }
        let length = u32::try_from(value.len()).map_err(|_| CustodyError::ValueSize)?;
        let used = SealedSecret::LENGTH_BYTES + value.len();
        let mut padded = Zeroizing::new(vec![0; used.next_multiple_of(SECRET_PADDING_BYTES)]);
        padded[..SealedSecret::LENGTH_BYTES].copy_from_slice(&length.to_be_bytes());
        padded[SealedSecret::LENGTH_BYTES..used].copy_from_slice(value);

        let mut nonce = [0; SealedSecret::NONCE_BYTES];
        getrandom::fill(&mut nonce).map_err(|_| CustodyError::SealFailed)?;
        let mut envelope = Vec::with_capacity(HEADER_LEN + padded.len() + SealedSecret::TAG_BYTES);
        envelope.push(SealedSecret::FORMAT);
        envelope.extend_from_slice(&self.id.0);
        envelope.extend_from_slice(&nonce);
        let aad = context.associated_data(&envelope);
        let tag = self
            .cipher
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad),
                &mut padded,
            )
            .map_err(|_| CustodyError::SealFailed)?;
        envelope.extend_from_slice(&padded);
        envelope.extend_from_slice(tag.as_ref());
        SealedSecret::new(envelope).ok_or(CustodyError::SealFailed)
    }

    fn open(
        &self,
        context: SecretContext,
        sealed: &SealedSecret,
    ) -> Result<SecretValue, CustodyError> {
        if sealed.key_id() != self.id {
            return Err(CustodyError::KeyMismatch);
        }
        let (header, ciphertext) = sealed.as_bytes().split_at(HEADER_LEN);
        let nonce = Nonce::try_assume_unique_for_key(&header[KEY_ID_END..])
            .map_err(|_| CustodyError::InvalidEnvelope)?;
        let aad = context.associated_data(header);
        let mut bytes = Zeroizing::new(ciphertext.to_vec());
        let padded = self
            .cipher
            .open_in_place(nonce, Aad::from(aad), &mut bytes)
            .map_err(|_| CustodyError::InvalidEnvelope)?;
        let value = padded
            .split_first_chunk::<{ SealedSecret::LENGTH_BYTES }>()
            .and_then(|(length, rest)| {
                rest.get(..usize::try_from(u32::from_be_bytes(*length)).ok()?)
            })
            .ok_or(CustodyError::InvalidEnvelope)?;
        Ok(SecretValue(Zeroizing::new(value.to_vec())))
    }

    /// What a retry of the same request has in common with it. The key keeps
    /// anybody who reads the state from testing guesses against it, and the
    /// secret and the operation keep equal values from looking equal.
    fn fingerprint(&self, intent: &SecretIntent<'_>) -> Fingerprint {
        let mut tag = hmac::Context::with_key(&self.intents);
        tag.update(INTENT_PURPOSE);
        for id in [
            intent.project.organisation_id,
            intent.project.project_id,
            intent.secret_id,
            intent.operation_id,
        ] {
            tag.update(id.as_bytes());
        }
        tag.update(&intent.revision.to_be_bytes());
        for part in [intent.name.unwrap_or_default().as_bytes(), intent.value] {
            tag.update(&(part.len() as u64).to_be_bytes());
            tag.update(part);
        }
        let mut bytes = [0; 32];
        bytes.copy_from_slice(tag.sign().as_ref());
        Fingerprint::from_keyed_tag(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::{Operation, ProjectScope, Resource, secret_object, testing::journal};
    use canaveral_store::{CompactionOptions, OpenOptions, StartupOptions};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        time::Duration,
    };

    const CONTEXT: SecretContext = SecretContext {
        installation_id: Uuid::from_u128(1),
        project_id: Uuid::from_u128(2),
        secret_id: Uuid::from_u128(3),
        value_revision: 4,
    };
    const VALUE: &[u8] = b"synthetic service secret\x00\xff";
    /// The project of the first-release journal.
    const PROJECT: ProjectScope = ProjectScope {
        organisation_id: Uuid::from_u128(0x1000),
        project_id: Uuid::from_u128(0x2000),
    };

    fn key_path(dir: &Path) -> PathBuf {
        dir.join("secrets-key")
    }

    fn write_key(dir: &Path, byte: u8) {
        let contents = [KEY_FILE_PREFIX, &[byte; KEY_LEN]].concat();
        private_file::write_durable(&key_path(dir), &contents, true).unwrap();
    }

    fn load(dir: &Path) -> io::Result<WrappingKey> {
        WrappingKey::load(&key_path(dir))
    }

    fn intent(value: &[u8]) -> SecretIntent<'_> {
        SecretIntent {
            project: PROJECT,
            secret_id: Uuid::from_u128(3),
            operation_id: Uuid::from_u128(5),
            revision: 1,
            name: Some("token"),
            value,
        }
    }

    async fn open_store(dir: &Path) -> Arc<SqliteStore> {
        let path = dir.join("store.sqlite3");
        let identity = OpenOptions {
            installation_id: Some(journal::INSTALLATION_ID),
            node_id: Some(journal::NODE_ID),
        };
        // Every entry triggers a snapshot, so the tests read those too.
        let compaction = CompactionOptions {
            entries: Some(1),
            // Asks again when an entry applied while a snapshot was built.
            bytes: Some(1),
            retained_entries: 0,
        };
        Arc::new(if path.exists() {
            let options = StartupOptions {
                identity: identity.into(),
                compaction,
            };
            SqliteStore::open(path, options).await.unwrap()
        } else {
            let options = StartupOptions {
                identity,
                compaction,
            };
            SqliteStore::create(path, options).await.unwrap()
        })
    }

    async fn close(custody: Custody) {
        Arc::try_unwrap(custody.store)
            .unwrap_or_else(|_| panic!("the store is still in use"))
            .shutdown()
            .await
            .unwrap();
    }

    #[test]
    fn sealed_values_round_trip_after_key_reload() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let (sealed, second) = {
            let key = load(dir.path()).unwrap();
            (
                key.seal(CONTEXT, VALUE).unwrap(),
                key.seal(CONTEXT, VALUE).unwrap(),
            )
        };
        assert_eq!(sealed.key_id(), second.key_id());
        assert_ne!(
            sealed.as_bytes()[KEY_ID_END..],
            second.as_bytes()[KEY_ID_END..]
        );
        assert!(!contains(sealed.as_bytes(), VALUE));

        let key = load(dir.path()).unwrap();
        let value = key.open(CONTEXT, &sealed).unwrap();
        assert_eq!(value.0.as_slice(), VALUE);
        assert_eq!(format!("{value:?}"), "SecretValue([redacted])");
    }

    #[test]
    fn a_sealed_size_tells_apart_only_buckets_of_lengths() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let key = load(dir.path()).unwrap();
        let first = SECRET_PADDING_BYTES - SealedSecret::LENGTH_BYTES;
        let size = |length| {
            let value = vec![7; length];
            let sealed = key.seal(CONTEXT, &value).unwrap();
            assert_eq!(key.open(CONTEXT, &sealed).unwrap().0.as_slice(), value);
            sealed.as_bytes().len()
        };
        assert_eq!(size(1), size(first));
        assert_eq!(size(first) + SECRET_PADDING_BYTES, size(first + 1));
        assert!(size(MAX_SECRET_VALUE_BYTES) > MAX_SECRET_VALUE_BYTES);
        for length in [0, MAX_SECRET_VALUE_BYTES + 1] {
            assert_eq!(
                key.seal(CONTEXT, &vec![7; length]).unwrap_err(),
                CustodyError::ValueSize
            );
        }
    }

    #[test]
    fn a_value_travels_whole_and_a_malformed_one_is_not_echoed() {
        let file = SecretFile {
            name: "token".into(),
            value: SecretValue(Zeroizing::new(VALUE.to_vec())),
        };
        let encoded = serde_json::to_string(&file).unwrap();
        let decoded: SecretFile = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.value.expose(), VALUE);
        assert!(!format!("{decoded:?}").contains("synthetic"));
        let long = STANDARD.encode(vec![7; MAX_SECRET_VALUE_BYTES + 1]);
        for value in ["", "c3ludGhldGlj!", &long] {
            let value = serde_json::json!(value).to_string();
            let error = serde_json::from_str::<SecretValue>(&value).unwrap_err();
            assert!(error.to_string().starts_with("a secret value is malformed"));
        }
    }

    #[test]
    fn exact_record_and_envelope_are_authenticated() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let key = load(dir.path()).unwrap();
        let sealed = key.seal(CONTEXT, VALUE).unwrap();
        let other = Uuid::from_u128(6);
        for context in [
            SecretContext {
                installation_id: other,
                ..CONTEXT
            },
            SecretContext {
                project_id: other,
                ..CONTEXT
            },
            SecretContext {
                secret_id: other,
                ..CONTEXT
            },
            SecretContext {
                value_revision: 5,
                ..CONTEXT
            },
        ] {
            assert_eq!(
                key.open(context, &sealed).unwrap_err(),
                CustodyError::InvalidEnvelope
            );
        }
        for (offset, refusal) in [
            (1, CustodyError::KeyMismatch),
            (KEY_ID_END, CustodyError::InvalidEnvelope),
            (HEADER_LEN, CustodyError::InvalidEnvelope),
            (sealed.as_bytes().len() - 1, CustodyError::InvalidEnvelope),
        ] {
            let mut changed = sealed.as_bytes().to_vec();
            changed[offset] ^= 1;
            let changed = SealedSecret::new(changed).unwrap();
            assert_eq!(key.open(CONTEXT, &changed).unwrap_err(), refusal);
        }
    }

    #[test]
    fn key_file_requires_exact_purpose_length_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(dir.path());
        let refused = || {
            let before = fs::read(&path).ok();
            assert!(load(dir.path()).is_err());
            // Nor is a file that cannot be used ever replaced.
            if before.is_some() {
                assert!(KeyFiles::new(path.clone()).first_key().is_err());
                assert_eq!(fs::read(&path).ok(), before);
            }
        };
        refused();
        for bytes in [
            vec![5; KEY_LEN],
            [KEY_FILE_PREFIX, &[5; KEY_LEN - 1]].concat(),
            [KEY_FILE_PREFIX, &[5; KEY_LEN + 1]].concat(),
        ] {
            private_file::write_durable(&path, &bytes, true).unwrap();
            refused();
        }
        write_key(dir.path(), 5);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        refused();

        write_key(dir.path(), 5);
        let renamed = dir.path().join("key-target");
        fs::rename(&path, &renamed).unwrap();
        symlink(renamed, &path).unwrap();
        refused();
    }

    #[test]
    fn a_fingerprint_names_the_request_and_confirms_no_guess() {
        let dir = tempfile::tempdir().unwrap();
        write_key(dir.path(), 5);
        let key = load(dir.path()).unwrap();
        let expected = key.fingerprint(&intent(VALUE));
        assert_eq!(key.fingerprint(&intent(VALUE)), expected);
        let other = Uuid::from_u128(6);
        for changed in [
            intent(b"another value"),
            SecretIntent {
                project: ProjectScope {
                    project_id: other,
                    ..PROJECT
                },
                ..intent(VALUE)
            },
            SecretIntent {
                secret_id: other,
                ..intent(VALUE)
            },
            SecretIntent {
                operation_id: other,
                ..intent(VALUE)
            },
            SecretIntent {
                revision: 2,
                ..intent(VALUE)
            },
            SecretIntent {
                name: Some("other"),
                ..intent(VALUE)
            },
        ] {
            assert_ne!(key.fingerprint(&changed), expected);
        }
        assert_ne!(Fingerprint::of(VALUE), expected);
        // Somebody with the state but another key learns nothing from it.
        write_key(dir.path(), 6);
        let other_key = load(dir.path()).unwrap();
        assert_ne!(other_key.fingerprint(&intent(VALUE)), expected);
    }

    #[tokio::test]
    async fn the_first_secret_makes_one_key_and_a_lost_one_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(dir.path());
        let custody = Custody::new(open_store(dir.path()).await, path.clone());
        // A replace has nothing to replace and makes no key.
        let replace = SecretIntent {
            revision: 2,
            name: None,
            ..intent(VALUE)
        };
        assert_eq!(
            custody.seal(replace).await.unwrap_err(),
            ErrorCode::NotFound
        );
        assert!(!path.exists());

        let (one, two) = tokio::join!(custody.seal(intent(VALUE)), custody.seal(intent(VALUE)));
        let ((one, first), (two, second)) = (one.unwrap(), two.unwrap());
        assert_eq!((one.key_id(), first), (two.key_id(), second));
        assert_eq!(custody.committed().await.unwrap(), Some(one.key_id()));
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);
        close(custody).await;

        // Gone after a restart: refused, and no other key takes its place.
        let saved = dir.path().join("saved");
        fs::rename(&path, &saved).unwrap();
        let custody = Custody::new(open_store(dir.path()).await, path.clone());
        let refused = ErrorCode::SecretsKeyUnavailable;
        assert_eq!(custody.seal(intent(VALUE)).await.unwrap_err(), refused);
        assert!(!path.exists());
        write_key(dir.path(), 5);
        assert_eq!(custody.seal(intent(VALUE)).await.unwrap_err(), refused);

        fs::rename(&saved, &path).unwrap();
        let (sealed, again) = custody.seal(intent(VALUE)).await.unwrap();
        assert_eq!((sealed.key_id(), again), (one.key_id(), first));
        close(custody).await;

        // Moved to a directory that the daemon can only read.
        let read_only = dir.path().join("keys");
        private_file::private_dir(&read_only).unwrap();
        let moved = key_path(&read_only);
        fs::rename(&path, &moved).unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).unwrap();
        let custody = Custody::new(open_store(dir.path()).await, moved);
        let (sealed, again) = custody.seal(intent(VALUE)).await.unwrap();
        assert_eq!((sealed.key_id(), again), (one.key_id(), first));
        close(custody).await;
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[tokio::test]
    async fn a_key_left_by_a_killed_daemon_is_synced_before_it_is_committed() {
        let dir = tempfile::tempdir().unwrap();
        let custody = Custody::new(open_store(dir.path()).await, key_path(dir.path()));
        write_key(dir.path(), 5);
        let before = private_file::flushes();
        let (sealed, _) = custody.seal(intent(VALUE)).await.unwrap();
        assert_eq!(private_file::flushes(), before + 1);
        assert_eq!(sealed.key_id(), load(dir.path()).unwrap().id);
        close(custody).await;
    }

    #[test]
    fn retirement_keeps_every_previous_copy_until_the_successor_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(dir.path());
        let files = KeyFiles::new(path.clone());
        write_key(dir.path(), 5);
        let old = load(dir.path()).unwrap();
        let next = WrappingKey::derive(&[6; KEY_LEN]).unwrap();
        files.keep_version(old.id, &old.secret).unwrap();
        let old_version = files.version_path(old.id);
        assert!(files.retire(old.id, next.id).is_err());
        assert!(path.exists());
        assert!(old_version.exists());
        files.keep_version(next.id, &next.secret).unwrap();
        files.retire(old.id, next.id).unwrap();
        assert!(!old_version.exists());
        assert_eq!(load(dir.path()).unwrap().id, next.id);
    }

    #[tokio::test]
    async fn rotation_names_a_blocked_key_directory_and_skips_an_unreadable_value() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_store(dir.path()).await;
        let keys = dir.path().join("keys");
        private_file::private_dir(&keys).unwrap();
        let custody = Custody::new(store, key_path(&keys));
        let steps = journal::first_release_journal();
        let at = steps.last().unwrap().at;
        journal::record_transcript(&*custody.store, &steps).await;
        let unreadable = Uuid::from_u128(3);
        let readable = Uuid::from_u128(4);
        for (id, name, seal_for) in [
            (unreadable, "unreadable", readable),
            (readable, "readable", readable),
        ] {
            let operation_id = Uuid::new_v4();
            let (sealed, fingerprint) = custody
                .seal(SecretIntent {
                    secret_id: seal_for,
                    operation_id,
                    name: Some(name),
                    ..intent(VALUE)
                })
                .await
                .unwrap();
            let created = custody
                .store
                .propose(Command::V2(CommandV2 {
                    actor: journal::owner_session(),
                    at,
                    operation: Some(Operation {
                        id: operation_id,
                        fingerprint,
                    }),
                    if_match: None,
                    mutation: Mutation::CreateSecret {
                        object: secret_object(PROJECT, id),
                        name: name.into(),
                        sealed,
                    },
                }))
                .await
                .unwrap();
            assert!(
                matches!(created, Outcome::V1(Applied::Resource(_))),
                "{created:?}"
            );
        }
        let status = async || {
            let view = custody
                .store
                .read(Query {
                    actor: journal::operator_session(),
                    at,
                    kind: QueryKind::SecretsKeyStatus,
                })
                .await
                .unwrap()
                .unwrap()
                .value;
            let View::SecretsKeyStatus(status) = view else {
                panic!("missing replacement status")
            };
            status
        };
        assert_eq!(
            custody
                .store
                .propose(Command::V2(CommandV2 {
                    actor: journal::operator_session(),
                    at,
                    operation: Some(Operation {
                        id: Uuid::new_v4(),
                        fingerprint: Fingerprint::of(b"replace")
                    }),
                    if_match: None,
                    mutation: Mutation::ReplaceSecretsKey,
                }))
                .await
                .unwrap(),
            Applied::Empty.into()
        );

        let saved = dir.path().join("saved");
        fs::rename(&keys, &saved).unwrap();
        fs::write(&keys, b"blocked parent").unwrap();
        custody.rotate_once().await.unwrap();
        let waiting = status().await;
        assert_eq!(waiting.reason, Some("key_file_unwritable"));
        assert_eq!(
            waiting.reason_node.unwrap().id,
            custody.store.identity().node_id
        );
        fs::remove_file(&keys).unwrap();
        fs::rename(&saved, &keys).unwrap();

        for _ in 0..3 {
            custody.rotate_once().await.unwrap();
        }
        let waiting = status().await;
        assert_eq!(waiting.reason, Some("unreadable_values"));
        assert_eq!(waiting.remaining, Some(1));
        assert_eq!(waiting.reentry.len(), 1);
        assert_eq!(waiting.reentry[0].id, unreadable);
        assert_eq!(waiting.reentry[0].name, "unreadable");
        assert!(!waiting.reentry[0].project_name.is_empty());
        close(custody).await;
    }

    fn contains(bytes: &[u8], needle: &[u8]) -> bool {
        bytes.windows(needle.len()).any(|window| window == needle)
    }

    /// Every form this codebase could write a value in.
    fn forms(value: &[u8]) -> Vec<Vec<u8>> {
        let decimal = serde_json::to_string(value).unwrap();
        vec![
            value.to_vec(),
            STANDARD.encode(value).into_bytes(),
            value
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
                .into_bytes(),
            decimal.trim_matches(['[', ']']).as_bytes().to_vec(),
        ]
    }

    /// The database, its write-ahead log, the Raft log and the snapshots.
    fn assert_absent_below(dir: &Path, needles: &[Vec<u8>]) -> usize {
        let mut scanned = 0;
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scanned += assert_absent_below(&path, needles);
                continue;
            }
            let bytes = fs::read(&path).unwrap();
            for needle in needles {
                assert!(!contains(&bytes, needle), "{} has it", path.display());
            }
            scanned += 1;
        }
        scanned
    }

    #[derive(Clone, Default)]
    struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn no_value_reaches_the_store_its_logs_or_its_snapshots() {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _logs = tracing::subscriber::set_default(subscriber);
        // With one subscriber alone, a log line that another test's thread reaches
        // first is off for this thread too.
        let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());

        let dir = tempfile::tempdir().unwrap();
        let custody = Custody::new(open_store(dir.path()).await, key_path(dir.path()));
        let steps = journal::first_release_journal();
        let at = steps.last().unwrap().at;
        journal::record_transcript(&*custody.store, &steps).await;

        // Printable, so that a JSON string of it is a form of its own too.
        let mut random = [0; 24];
        getrandom::fill(&mut random).unwrap();
        let value: Vec<u8> = random.iter().map(|byte| b'a' + byte % 26).collect();
        let (sealed, fingerprint) = custody.seal(intent(&value)).await.unwrap();
        let object = secret_object(PROJECT, Uuid::from_u128(3));
        let command = |sealed: SealedSecret, fingerprint| {
            Command::V2(CommandV2 {
                actor: journal::owner_session(),
                at,
                operation: Some(Operation {
                    id: Uuid::from_u128(5),
                    fingerprint,
                }),
                if_match: None,
                mutation: Mutation::CreateSecret {
                    object,
                    name: "token".into(),
                    sealed,
                },
            })
        };
        let created = custody
            .store
            .propose(command(sealed.clone(), fingerprint))
            .await
            .unwrap();
        assert!(
            matches!(
                &created,
                Outcome::V1(Applied::Resource(Resource::Secret(_)))
            ),
            "{created:?}"
        );
        // A retry seals to other bytes and still gets the first answer. The
        // same operation with another value does not.
        let (again, same) = custody.seal(intent(&value)).await.unwrap();
        assert_ne!(again, sealed);
        let retried = custody.store.propose(command(again, same)).await.unwrap();
        assert_eq!(retried, created);
        let (other, changed) = custody.seal(intent(b"another value")).await.unwrap();
        assert_eq!(
            custody
                .store
                .propose(command(other, changed))
                .await
                .unwrap(),
            Applied::Rejected(ErrorCode::OperationConflict).into()
        );

        let old_key = load(dir.path()).unwrap();
        let context = SecretContext {
            installation_id: journal::INSTALLATION_ID,
            project_id: PROJECT.project_id,
            secret_id: object.id,
            value_revision: 1,
        };
        assert_eq!(old_key.open(context, &sealed).unwrap().expose(), value);
        let mut protected = forms(&old_key.secret[..]);
        let backup_keys = async || {
            let view = custody
                .store
                .read(Query {
                    actor: Actor::Internal,
                    at,
                    kind: QueryKind::SecretsBackupKeys,
                })
                .await
                .unwrap()
                .unwrap()
                .value;
            let View::SecretsBackupKeys(keys) = view else {
                panic!("missing backup keys")
            };
            keys
        };
        assert_eq!(backup_keys().await, [(old_key.id, 1)]);
        let request = Uuid::from_u128(207);
        assert_eq!(
            custody
                .store
                .propose(Command::V2(CommandV2 {
                    actor: journal::operator_session(),
                    at,
                    operation: Some(Operation {
                        id: request,
                        fingerprint: Fingerprint::of(b"replace")
                    }),
                    if_match: None,
                    mutation: Mutation::ReplaceSecretsKey,
                }))
                .await
                .unwrap(),
            Applied::Empty.into()
        );
        custody.rotate_once().await.unwrap();
        assert_eq!(backup_keys().await, [(old_key.id, 1)]);
        custody.rotate_once().await.unwrap();
        let during = backup_keys().await;
        assert_eq!(during.len(), 2);
        assert_eq!(during[0].1, 0);
        assert_eq!(during[1], (old_key.id, 1));
        for _ in 0..3 {
            custody.rotate_once().await.unwrap();
        }
        let current_key = load(dir.path()).unwrap();
        assert_ne!(current_key.id, old_key.id);
        protected.extend(forms(&current_key.secret[..]));
        assert_eq!(backup_keys().await, [(current_key.id, 1)]);
        // A learner may have received the previous key in either file,
        // without participating in the voter's retirement.
        custody
            .files
            .keep_version(old_key.id, &old_key.secret)
            .unwrap();
        let old_alias = key_path(dir.path()).with_file_name(format!(
            "{}.offered",
            key_path(dir.path()).file_name().unwrap().to_string_lossy(),
        ));
        let old_bytes = custody.files.backup(old_key.id).unwrap();
        private_file::write_durable(&old_alias, &old_bytes, false).unwrap();
        assert_eq!(
            custody.retire_local(old_key.id, current_key.id).await,
            Err(ErrorCode::SecretsKeyChanging)
        );
        assert!(custody.files.version_path(old_key.id).exists() && old_alias.exists());
        let restarted = Custody::new(Arc::clone(&custody.store), key_path(dir.path()));
        restarted.rotate_once().await.unwrap();
        drop(restarted);
        assert!(!custody.files.version_path(old_key.id).exists() && !old_alias.exists());
        let reply = custody
            .store
            .read(Query {
                actor: journal::operator_session(),
                at,
                kind: QueryKind::SecretsKeyStatus,
            })
            .await
            .unwrap()
            .unwrap();
        let View::SecretsKeyStatus(status) = reply.value else {
            panic!("rotation status is missing");
        };
        let status_json = serde_json::to_vec(&status).unwrap();
        assert_eq!(status.request, Some(request));
        assert!(status.old_key_retired);
        assert!(
            protected
                .iter()
                .all(|secret| !contains(&status_json, secret))
        );

        let last = custody.store.health().await.unwrap().last_applied.unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while custody.store.health().await.unwrap().snapshot_last_index < Some(last) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("no snapshot holds the secret");
        let needles = forms(&value);
        assert!(assert_absent_below(dir.path(), &needles) > 1);
        close(custody).await;

        // A restart reads it all back, and the key still opens the value.
        let custody = Custody::new(open_store(dir.path()).await, key_path(dir.path()));
        assert_eq!(custody.committed().await.unwrap(), Some(current_key.id));
        let key = load(dir.path()).unwrap();
        assert!(key.open(context, &sealed).is_err());
        let reply = custody
            .store
            .read(Query {
                actor: Actor::Internal,
                at,
                kind: QueryKind::OldSecretValues {
                    after: None,
                    limit: 1,
                },
            })
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(reply.value, View::OldSecretValues(values) if values.is_empty()));
        close(custody).await;
        assert_absent_below(dir.path(), &needles);
        let logs = logs.0.lock().unwrap();
        assert!(!logs.is_empty());
        for needle in needles.iter().chain(&protected) {
            assert!(!contains(&logs, needle), "the log has it");
        }
    }
}
