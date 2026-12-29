//! The native store for the text of the person's appearance choices.

use std::{
    fs::{self, File},
    io::{self, Read as _, Write as _},
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::PathBuf,
};

use rustix::fs::{open, Mode, OFlags};

pub(super) struct Store(pub PathBuf);

// Bound what a damaged file can make the Console read at startup.
const MAX_BYTES: usize = 1024 * 1024;

impl Store {
    pub fn read(&self) -> io::Result<Option<String>> {
        match self.open() {
            Ok(file) => {
                let mut text = String::new();
                file.take((MAX_BYTES + 1) as u64)
                    .read_to_string(&mut text)?;
                if text.len() > MAX_BYTES {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Ok(Some(text))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn open(&self) -> io::Result<File> {
        let folder = fs::symlink_metadata(self.folder())?;
        if !folder.is_dir() || folder.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let file = File::from(open(
            &self.0,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        let info = file.metadata()?;
        if !info.is_file() || info.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(file)
    }

    pub fn write(&self, text: &str) -> io::Result<()> {
        if text.len() > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.folder())?;
        let folder = fs::symlink_metadata(self.folder())?;
        if !folder.is_dir() || folder.permissions().mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Replace the whole choice at once, with the temporary file's 0600 mode.
        let mut file = tempfile::NamedTempFile::new_in(self.folder())?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&self.0)?;
        Ok(())
    }

    fn folder(&self) -> &std::path::Path {
        self.0.parent().expect("the store is in its own folder")
    }
}
