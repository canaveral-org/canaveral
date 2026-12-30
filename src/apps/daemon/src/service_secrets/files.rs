//! Where a control node keeps the key.
//!
//! A key whose identifier is not committed yet lies next to the key file, so
//! an attempt that never finished cannot replace a key that is in use.

use super::{invalid_key, KeyBytes, WrappingKey, KEY_FILE_PREFIX, KEY_LEN};
use crate::private_file;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use canaveral_domain::SecretsKeyId;
use std::{
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) struct KeyFiles {
    path: PathBuf,
    offered: PathBuf,
    /// A key moves from one file to the other while nobody looks.
    turn: std::sync::Mutex<()>,
}

impl KeyFiles {
    pub(super) fn new(path: PathBuf) -> Self {
        let mut offered = path.clone().into_os_string();
        offered.push(".offered");
        Self {
            path,
            offered: offered.into(),
            turn: std::sync::Mutex::new(()),
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn turn(&self) -> std::sync::MutexGuard<'_, ()> {
        self.turn.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The key with this identifier, now that it is committed. An offered one
    /// becomes the key file, unless a file is already there: that may be the
    /// only copy of another key, so it stays and nothing else is used.
    pub(super) fn committed_key(&self, id: SecretsKeyId) -> io::Result<WrappingKey> {
        let _turn = self.turn();
        match self.version(id) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => return found,
        }
        let key = match WrappingKey::load(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let key = WrappingKey::load(&self.offered)?;
                if key.id == id {
                    fs::hard_link(&self.offered, &self.path)?;
                    private_file::sync_parent(&self.path)?;
                    private_file::remove_durable(&self.offered)?;
                }
                key
            }
            key => {
                let key = key?;
                // The process that moved it may have been killed in between.
                if key.id == id && WrappingKey::load(&self.offered).is_ok_and(|key| key.id == id) {
                    let _ = private_file::remove_durable(&self.offered);
                }
                key
            }
        };
        if key.id == id {
            Ok(key)
        } else {
            Err(invalid_key("the file holds another key"))
        }
    }

    /// Whether the key is on this disk, in either file.
    pub(super) fn has(&self, id: SecretsKeyId) -> bool {
        let _turn = self.turn();
        self.version(id).is_ok() || self.any().is_ok_and(|key| key.id == id)
    }

    pub(super) fn version_path(&self, id: SecretsKeyId) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(".key-");
        path.push(URL_SAFE_NO_PAD.encode(id.0));
        path.into()
    }

    pub(super) fn backup(&self, id: SecretsKeyId) -> Option<Zeroizing<Vec<u8>>> {
        let _turn = self.turn();
        let key = self.version(id).ok().or_else(|| {
            [&self.path, &self.offered]
                .into_iter()
                .filter_map(|path| WrappingKey::load(path).ok())
                .find(|key| key.id == id)
        })?;
        Some(contents(&key.secret))
    }

    fn version(&self, id: SecretsKeyId) -> io::Result<WrappingKey> {
        let key = WrappingKey::load(&self.version_path(id))?;
        if key.id == id {
            Ok(key)
        } else {
            Err(invalid_key("the file holds another key"))
        }
    }

    /// Keep a second key independently of the files that hold the active key.
    pub(super) fn keep_version(&self, id: SecretsKeyId, secret: &KeyBytes) -> io::Result<()> {
        if WrappingKey::derive(&secret[..]).is_none_or(|key| key.id != id) {
            return Err(invalid_key("the offered key is another one"));
        }
        let _turn = self.turn();
        self.write_version(id, secret)
    }

    fn write_version(&self, id: SecretsKeyId, secret: &KeyBytes) -> io::Result<()> {
        match self.version(id) {
            Ok(_) => private_file::sync_parent(&self.path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                private_file::write_durable(&self.version_path(id), &contents(secret)[..], false)
            }
            Err(error) => Err(error),
        }
    }

    /// Reuse an uncommitted candidate on restart. Both copies are durable
    /// before the leader may name this key in the log.
    pub(super) fn candidate(
        &self,
        request: uuid::Uuid,
        current: SecretsKeyId,
    ) -> io::Result<SecretsKeyId> {
        let _turn = self.turn();
        let candidate = self.candidate_path(request);
        let key = match WrappingKey::load(&candidate) {
            Ok(key) => key,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut secret = Zeroizing::new([0; KEY_LEN]);
                getrandom::fill(&mut secret[..])
                    .map_err(|_| io::Error::other("no random bytes"))?;
                private_file::write_durable(&candidate, &contents(&secret)[..], false)?;
                WrappingKey::load(&candidate)?
            }
            Err(error) => return Err(error),
        };
        if key.id == current {
            return Err(invalid_key("the new key matches the current one"));
        }
        self.write_version(key.id, &key.secret)?;
        Ok(key.id)
    }

    /// A named candidate has a durable versioned file. The temporary alias
    /// is no longer needed once the name is committed.
    pub(super) fn named(&self, request: uuid::Uuid, id: SecretsKeyId) -> io::Result<()> {
        let _turn = self.turn();
        let path = self.candidate_path(request);
        match WrappingKey::load(&path) {
            Ok(key) if key.id == id => {
                self.version(id)?;
                private_file::remove_durable(&path)
            }
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn candidate_path(&self, request: uuid::Uuid) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        path.push(format!(".candidate-{request}"));
        path.into()
    }

    /// A joining control receives only the current key once rotation ends.
    pub(super) fn promote_if_current(
        &self,
        id: SecretsKeyId,
        state: &Option<canaveral_domain::SecretsKeyState>,
    ) -> io::Result<()> {
        if state.as_ref().is_some_and(|state| {
            state.key_id == id
                && state.change() == Some(canaveral_domain::SecretsKeyChange::Complete)
        }) {
            let _turn = self.turn();
            if let Ok(current) = self.version(id) {
                match WrappingKey::load(&self.path) {
                    Ok(previous) if previous.id == id => {}
                    Ok(previous) => {
                        private_file::write_durable(
                            &self.path,
                            &contents(&current.secret)[..],
                            true,
                        )?;
                        let previous = self.version_path(previous.id);
                        if previous.try_exists()? {
                            private_file::remove_durable(&previous)?;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        fs::hard_link(self.version_path(id), &self.path)?;
                        private_file::sync_parent(&self.path)?;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    /// Drop every local copy of the retired key only once the successor is
    /// independently readable on this disk. An unrecognized file stays.
    pub(super) fn retire(&self, from: SecretsKeyId, to: SecretsKeyId) -> io::Result<()> {
        let _turn = self.turn();
        if from == to {
            return Err(invalid_key("the successor and retired key are the same"));
        }
        self.version(to)?;
        let version = self.version_path(from);
        for path in [&self.path, &self.offered, &version] {
            match WrappingKey::load(path) {
                Ok(key) if key.id == from => private_file::remove_durable(path)?,
                Ok(_) if path != &version => {}
                Ok(_) => return Err(invalid_key("the file holds another key")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        // Existing encrypted backups use the installation's usual key path.
        // Keep the new key in both places until its own retirement.
        match WrappingKey::load(&self.path) {
            Ok(key) if key.id == to => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::hard_link(self.version_path(to), &self.path)?;
            }
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid_key("another key file is in its place")),
        }
        private_file::sync_parent(&self.path)
    }

    /// Once every voter has retired the old key, a learner can have more
    /// than one obsolete key left over from earlier membership changes.
    pub(super) fn prune_completed(
        &self,
        state: canaveral_domain::SecretsKeyState,
    ) -> io::Result<()> {
        let current = state.key_id;
        self.promote_if_current(current, &Some(state))?;
        self.committed_key(current)?;
        let _turn = self.turn();
        let prefix = self
            .path
            .file_name()
            .map(OsStrExt::as_bytes)
            .ok_or_else(|| invalid_key("the key file name is invalid"))?;
        let parent = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(suffix) = name
                .as_bytes()
                .strip_prefix(prefix)
                .and_then(|suffix| std::str::from_utf8(suffix).ok())
            else {
                continue;
            };
            let version = suffix.strip_prefix(".key-").is_some_and(|id| {
                URL_SAFE_NO_PAD
                    .decode(id)
                    .is_ok_and(|bytes| bytes.len() == 32)
            });
            let candidate = suffix
                .strip_prefix(".candidate-")
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
            if suffix == ".offered" || version || candidate {
                let path = entry.path();
                let key = WrappingKey::load(&path)?;
                if key.id != current {
                    if version && Some(name.as_os_str()) != self.version_path(key.id).file_name() {
                        return Err(invalid_key("the file holds another key"));
                    }
                    private_file::remove_durable(&path)?;
                }
            }
        }
        Ok(())
    }

    fn any(&self) -> io::Result<WrappingKey> {
        match WrappingKey::load(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                WrappingKey::load(&self.offered)
            }
            key => key,
        }
    }

    /// The key to offer to the others and to commit. A file that exists and
    /// cannot be used stays as it is: it may be the only copy of a key.
    pub(super) fn first_key(&self) -> io::Result<WrappingKey> {
        let _turn = self.turn();
        let key = match self.any() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut key = Zeroizing::new([0; KEY_LEN]);
                getrandom::fill(&mut key[..]).map_err(|_| io::Error::other("no random bytes"))?;
                private_file::write(&self.offered, &contents(&key)[..], false)?;
                WrappingKey::load(&self.offered)?
            }
            key => key?,
        };
        // Also for a file that was already there: the process that wrote it
        // may have been killed before it got this far.
        private_file::sync_parent(&self.path)?;
        Ok(key)
    }

    /// Keep a key that another control node gave. It is on disk after this.
    pub(super) fn keep_offered(&self, id: SecretsKeyId, key: &KeyBytes) -> io::Result<()> {
        if WrappingKey::derive(&key[..]).is_none_or(|key| key.id != id) {
            return Err(invalid_key("the offered key is another one"));
        }
        let _turn = self.turn();
        match WrappingKey::load(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                private_file::write_durable(&self.offered, &contents(key)[..], true)
            }
            // Another control node was first to give it.
            Ok(key) if key.id == id => Ok(()),
            _ => Err(invalid_key("another key file is in its place")),
        }
    }
}

fn contents(key: &KeyBytes) -> Zeroizing<Vec<u8>> {
    let mut contents = Zeroizing::new(Vec::with_capacity(KEY_FILE_PREFIX.len() + KEY_LEN));
    contents.extend_from_slice(KEY_FILE_PREFIX);
    contents.extend_from_slice(&key[..]);
    contents
}
