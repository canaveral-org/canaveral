//! Files on this computer that an agent sends to its target or gets from it.

use super::client::Problem;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

/// A file to send, measured before its first part goes.
pub(super) struct Source {
    pub file: File,
    pub bytes: u64,
    pub sha256: String,
}

impl Source {
    pub(super) fn open(path: &Path) -> Result<Self, Problem> {
        absolute(path)?;
        let unusable = |_| Problem::local("file_not_readable");
        // Opening a pipe would wait for its other side.
        if !std::fs::metadata(path).map_err(unusable)?.is_file() {
            return Err(Problem::local("not_a_file"));
        }
        File::open(path).and_then(Self::measure).map_err(unusable)
    }

    pub(super) fn measure(mut file: File) -> io::Result<Self> {
        let mut hash = Sha256::new();
        let (mut part, mut bytes) = (vec![0; 64 * 1024], 0);
        file.rewind()?;
        loop {
            let count = file.read(&mut part)?;
            if count == 0 {
                break;
            }
            hash.update(&part[..count]);
            bytes += count as u64;
        }
        file.rewind()?;
        Ok(Self {
            file,
            bytes,
            sha256: format!("{:x}", hash.finalize()),
        })
    }
}

/// A file that arrives. It gets its name only once it is complete, so a
/// transfer that fails leaves nothing and changes nothing.
pub(super) struct Arrival {
    file: NamedTempFile,
    path: PathBuf,
    replace: bool,
    hash: Sha256,
}

impl Arrival {
    pub(super) fn prepare(path: &Path, replace: bool) -> Result<Self, Problem> {
        absolute(path)?;
        let refused = |code: &str| Err(Problem::local(code));
        match std::fs::symlink_metadata(path) {
            Ok(found) if found.is_dir() => return refused("not_a_file"),
            Ok(_) if !replace => return refused("file_exists"),
            _ => {}
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(".canaveral-");
        // Like any new file of this account, and not only for its owner.
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
        let Some(Ok(file)) = path.parent().map(|folder| builder.tempfile_in(folder)) else {
            return refused("file_not_writable");
        };
        Ok(Self {
            file,
            path: path.to_owned(),
            replace,
            hash: Sha256::new(),
        })
    }

    pub(super) fn write(&mut self, part: &[u8]) -> Result<(), Problem> {
        self.hash.update(part);
        let written = self.file.write_all(part);
        written.map_err(|_| Problem::local("file_not_writable"))
    }

    pub(super) fn keep(self, sha256: &str) -> Result<(), Problem> {
        if format!("{:x}", self.hash.finalize()) != sha256 {
            return Err(Problem::local("integrity_mismatch"));
        }
        let kept = if self.replace {
            self.file.persist(&self.path)
        } else {
            self.file.persist_noclobber(&self.path)
        };
        kept.map(drop).map_err(|error| match error.error.kind() {
            io::ErrorKind::AlreadyExists => Problem::local("file_exists"),
            _ => Problem::local("file_not_writable"),
        })
    }
}

fn absolute(path: &Path) -> Result<(), Problem> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(Problem::local("path_not_absolute"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code<T>(result: Result<T, Problem>) -> String {
        result.err().expect("a refusal").code
    }

    #[test]
    fn only_a_regular_file_is_sent() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("data");
        std::fs::write(&path, b"abc").unwrap();
        let mut source = Source::open(&path).unwrap();
        assert_eq!(source.bytes, 3);
        assert_eq!(source.sha256, format!("{:x}", Sha256::digest(b"abc")));
        let mut sent = Vec::new();
        source.file.read_to_end(&mut sent).unwrap();
        assert_eq!(sent, b"abc");

        assert_eq!(code(Source::open(folder.path())), "not_a_file");
        let absent = folder.path().join("absent");
        assert_eq!(code(Source::open(&absent)), "file_not_readable");
        assert_eq!(code(Source::open(Path::new("data"))), "path_not_absolute");
    }

    #[test]
    fn a_file_arrives_complete_or_not_at_all() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("data");
        let names = || std::fs::read_dir(folder.path()).unwrap().count();
        let sum = |data: &[u8]| format!("{:x}", Sha256::digest(data));

        let mut broken = Arrival::prepare(&path, false).unwrap();
        broken.write(b"ab").unwrap();
        assert!(!path.exists());
        assert_eq!(code(broken.keep(&sum(b"abc"))), "integrity_mismatch");
        assert_eq!(names(), 0);

        let mut arrival = Arrival::prepare(&path, false).unwrap();
        let mut late = Arrival::prepare(&path, false).unwrap();
        arrival.write(b"a").unwrap();
        arrival.write(b"bc").unwrap();
        arrival.keep(&sum(b"abc")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");

        // Another file with that name stays, also when it came in between.
        assert_eq!(code(Arrival::prepare(&path, false)), "file_exists");
        late.write(b"other").unwrap();
        assert_eq!(code(late.keep(&sum(b"other"))), "file_exists");
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        let mut newer = Arrival::prepare(&path, true).unwrap();
        newer.write(b"new").unwrap();
        newer.keep(&sum(b"new")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(names(), 1);

        assert_eq!(code(Arrival::prepare(folder.path(), true)), "not_a_file");
        let nowhere = folder.path().join("absent/data");
        assert_eq!(code(Arrival::prepare(&nowhere, false)), "file_not_writable");
        let relative = Arrival::prepare(Path::new("data"), false);
        assert_eq!(code(relative), "path_not_absolute");
    }
}
