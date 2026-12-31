//! A recording of a simulator's screen as a new file on this computer.

use super::client::Problem;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::PathBuf,
};

pub(super) struct Video {
    path: PathBuf,
    file: File,
    digest: Sha256,
    pub bytes: u64,
    whole: bool,
}

impl Video {
    /// Never replaces a file.
    pub(super) fn create(path: PathBuf) -> Result<Self, Problem> {
        if !path.is_absolute() {
            return Err(Problem::local("path_not_absolute"));
        }
        let created = OpenOptions::new().write(true).create_new(true).open(&path);
        let file = created.map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => Problem::local("file_exists"),
            _ => Problem::local("file_not_writable"),
        })?;
        Ok(Self {
            path,
            file,
            digest: Sha256::new(),
            bytes: 0,
            whole: false,
        })
    }

    pub(super) fn append(&mut self, part: &[u8]) -> Result<(), Problem> {
        let written = self.file.write_all(part);
        written.map_err(|_| Problem::local("file_not_writable"))?;
        self.digest.update(part);
        self.bytes += part.len() as u64;
        Ok(())
    }

    pub(super) fn finish(mut self, sha256: &str) -> Result<(), Problem> {
        if format!("{:x}", self.digest.clone().finalize()) != sha256 {
            return Err(Problem::local("integrity_mismatch"));
        }
        self.whole = true;
        Ok(())
    }
}

/// A part of a video is of no use.
impl Drop for Video {
    fn drop(&mut self) {
        if !self.whole {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_is_whole_or_absent_and_replaces_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("video.mp4");
        let sha256 = format!("{:x}", Sha256::digest(b"video"));
        let write = |sha256: &str| {
            let mut video = Video::create(path.clone())?;
            video.append(b"vid")?;
            video.append(b"eo")?;
            assert_eq!(video.bytes, 5);
            video.finish(sha256)
        };
        assert_eq!(write("other").unwrap_err().code, "integrity_mismatch");
        assert!(!path.exists());
        write(&sha256).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"video");
        assert_eq!(write(&sha256).unwrap_err().code, "file_exists");
        assert_eq!(std::fs::read(&path).unwrap(), b"video");
        let relative = Video::create("video.mp4".into()).err().unwrap();
        assert_eq!(relative.code, "path_not_absolute");
    }
}
