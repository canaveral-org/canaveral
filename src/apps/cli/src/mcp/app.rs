//! An app on this computer as the one file that a simulator takes.

use super::client::Problem;
use flate2::{write::GzEncoder, Compression};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufWriter, Seek, Write},
    path::Path,
};

pub(super) struct App {
    pub file: File,
    /// A name of our own, because the path on this computer is nobody's business.
    pub name: &'static str,
    pub bytes: u64,
    pub sha256: String,
}

struct Hash(Sha256);

impl Write for Hash {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl App {
    /// Takes an `.ipa`, a zip or a tar.gz as it is, and packs a `.app` directory.
    pub fn open(path: &Path) -> Result<Self, Problem> {
        let unusable = |_| Problem::local("app_not_readable");
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.unwrap_or_default().to_ascii_lowercase();
        let known = [
            (".app", "app.tar.gz"),
            (".ipa", "app.ipa"),
            (".zip", "app.zip"),
            (".tar.gz", "app.tar.gz"),
            (".tgz", "app.tar.gz"),
        ];
        let kind = known.iter().find(|(ending, _)| name.ends_with(ending));
        let directory = std::fs::metadata(path).map_err(unusable)?.is_dir();
        let Some(&(ending, name)) = kind.filter(|(ending, _)| directory == (*ending == ".app"))
        else {
            return Err(Problem::local("not_an_app"));
        };
        if !path.is_absolute() {
            return Err(Problem::local("path_not_absolute"));
        }
        let mut file = if ending == ".app" {
            pack(path).map_err(unusable)?
        } else {
            File::open(path).map_err(unusable)?
        };
        let mut hash = Hash(Sha256::new());
        file.rewind().map_err(unusable)?;
        let bytes = io::copy(&mut file, &mut hash).map_err(unusable)?;
        file.rewind().map_err(unusable)?;
        Ok(Self {
            file,
            name,
            bytes,
            sha256: format!("{:x}", hash.0.finalize()),
        })
    }
}

/// Packs the directory into a file that has no name and goes when it is closed. The same
/// app gives the same bytes, without the owner and the times of its files.
fn pack(app: &Path) -> io::Result<File> {
    let name = app.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let packed = BufWriter::new(tempfile::tempfile()?);
    let mut archive = tar::Builder::new(GzEncoder::new(packed, Compression::fast()));
    archive.mode(tar::HeaderMode::Deterministic);
    archive.follow_symlinks(false);
    archive.append_dir_all(name, app)?;
    let packed = archive.into_inner()?.finish()?;
    packed.into_inner().map_err(io::IntoInnerError::into_error)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::fs::PermissionsExt};

    fn refused(path: &Path) -> String {
        App::open(path).err().expect("no app").code
    }

    #[test]
    fn an_app_directory_is_packed_and_an_archive_is_taken_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let app = folder.path().join("Hello World.app");
        std::fs::create_dir_all(app.join("nl.lproj")).unwrap();
        std::fs::write(app.join("Hello"), b"program").unwrap();
        std::fs::set_permissions(app.join("Hello"), PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(app.join("nl.lproj/a.strings"), b"text").unwrap();
        std::os::unix::fs::symlink("Hello", app.join("link")).unwrap();

        let packed = App::open(&app).unwrap();
        assert_eq!(packed.name, "app.tar.gz");
        assert_eq!(packed.sha256, App::open(&app).unwrap().sha256);
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(packed.file));
        let mut found: Vec<_> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let name = entry.path().unwrap().to_str().unwrap().to_owned();
                let mode = entry.header().mode().unwrap() & 0o777;
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                (name.trim_end_matches('/').to_owned(), mode, text)
            })
            .collect();
        found.sort();
        let names: Vec<_> = found.iter().map(|(name, ..)| &**name).collect();
        assert_eq!(
            names,
            [
                "Hello World.app",
                "Hello World.app/Hello",
                "Hello World.app/link",
                "Hello World.app/nl.lproj",
                "Hello World.app/nl.lproj/a.strings"
            ]
        );
        assert_eq!((found[1].1, &*found[1].2), (0o755, "program"));

        let archive = folder.path().join("Hello.ipa");
        std::fs::write(&archive, b"abc").unwrap();
        let mut taken = App::open(&archive).unwrap();
        assert_eq!((taken.name, taken.bytes), ("app.ipa", 3));
        assert_eq!(taken.sha256, format!("{:x}", Sha256::digest(b"abc")));
        let mut bytes = Vec::new();
        taken.file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"abc");
    }

    #[test]
    fn what_is_not_an_app_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let secret = folder.path().join("secret.txt");
        std::fs::write(&secret, b"abc").unwrap();
        assert_eq!(refused(&secret), "not_an_app");
        assert_eq!(refused(folder.path()), "not_an_app");
        let file = folder.path().join("File.app");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(refused(&file), "not_an_app");
        let absent = folder.path().join("Absent.app");
        assert_eq!(refused(&absent), "app_not_readable");
    }
}
