//! Where a control node keeps the key.
//!
//! A key whose identifier is not committed yet lies next to the key file, so
//! an attempt that never finished cannot replace a key that is in use.

use super::{invalid_key, KeyBytes, WrappingKey, KEY_FILE_PREFIX, KEY_LEN};
use crate::private_file;
use canaveral_domain::SecretsKeyId;
use std::{
    fs, io,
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
        self.any().is_ok_and(|key| key.id == id)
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
