use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path},
};

pub fn private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)
}

pub fn private_state_dir(path: &Path) -> io::Result<()> {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    let path = std::path::absolute(path)?;
    // macOS exposes these system directories through fixed root-owned aliases.
    #[cfg(target_os = "macos")]
    let path = [("/var", "/private/var"), ("/tmp", "/private/tmp")]
        .into_iter()
        .find_map(|(alias, target)| {
            let suffix = path.strip_prefix(alias).ok()?;
            let metadata = fs::symlink_metadata(alias).ok()?;
            (metadata.uid() == 0 && fs::read_link(alias).ok()? == Path::new(&target[1..]))
                .then(|| Path::new(target).join(suffix))
        })
        .unwrap_or(path);
    let denied = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe node state directory",
        )
    };
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open("/", flags, Mode::empty())?;
    let uid = rustix::process::geteuid().as_raw();
    let mut components = path.components().skip(1).peekable();
    if components.peek().is_none() {
        return Err(denied());
    }
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(denied());
        };
        let child = match openat(&directory, name, flags, Mode::empty()) {
            Ok(child) => child,
            Err(rustix::io::Errno::NOENT) => {
                match mkdirat(&directory, name, Mode::from_bits_truncate(0o700)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                openat(&directory, name, flags, Mode::empty())?
            }
            Err(error) => return Err(error.into()),
        };
        let stat = rustix::fs::fstat(&child)?;
        let trusted_owner = stat.st_uid == uid || stat.st_uid == 0;
        let public_sticky = stat.st_uid == 0 && stat.st_mode & 0o1000 != 0;
        let leaf = components.peek().is_none();
        if !trusted_owner
            || (stat.st_mode & 0o022 != 0 && !public_sticky)
            || (leaf && (stat.st_uid != uid || stat.st_mode & 0o077 != 0))
        {
            return Err(denied());
        }
        directory = child;
    }
    Ok(())
}

pub fn open_private(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "expected a regular user-only file",
        ));
    }
    Ok(file)
}

pub fn read(path: &Path) -> io::Result<String> {
    read_small(open_private(path, false)?)
}

pub fn open_owned_credential(path: &Path) -> io::Result<File> {
    let bad_owner = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "credential file must belong to the current user and have mode 0600",
        )
    };
    let file = open_private(path, false)?;
    let uid = rustix::process::geteuid().as_raw();
    let metadata = file.metadata()?;
    if metadata.uid() != uid || metadata.mode() & 0o7777 != 0o600 {
        return Err(bad_owner());
    }
    Ok(file)
}

pub fn read_owned_credential(path: &Path) -> io::Result<String> {
    read_small(open_owned_credential(path)?)
}

fn read_small(file: File) -> io::Result<String> {
    let mut result = String::new();
    file.take(8193).read_to_string(&mut result)?;
    if result.len() > 8192 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "credential file is too large",
        ));
    }
    Ok(result)
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static FLUSHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often this thread has flushed a file or a directory here. A test that
/// compares files misses one that was written and removed in between.
#[cfg(any(test, feature = "testing"))]
pub fn flushes() -> u64 {
    FLUSHES.get()
}

fn flush(file: &File) -> io::Result<()> {
    #[cfg(any(test, feature = "testing"))]
    FLUSHES.set(FLUSHES.get() + 1);
    file.sync_all()
}

pub fn write_durable(path: &Path, contents: &[u8], replace: bool) -> io::Result<()> {
    write(path, contents, replace)?;
    sync_parent(path)
}

/// Makes the name of a file in its directory survive a power cut.
pub fn sync_parent(path: &Path) -> io::Result<()> {
    flush(&File::open(parent(path))?)
}

/// Replaces a file that only describes the current boot. Readers never see a
/// partial file, but nothing is flushed: a power cut may lose it.
#[cfg(any(target_os = "linux", test, feature = "testing"))]
pub fn write_volatile(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(parent(path))?;
    file.write_all(contents)?;
    file.persist(path)?;
    Ok(())
}

/// The start of the name that a daemon's report has until it is complete. Other
/// programs can share the runtime directory, so it names its owner.
const UNFINISHED_REPORT: &str = ".canaveral-report-";

/// Replaces one of the daemon's reports in its runtime directory.
pub fn write_report(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_as(UNFINISHED_REPORT, path, contents, true)
}

/// Removes reports that a killed daemon did not finish. The caller holds the
/// lock of the runtime directory, so no daemon is writing one. A file that
/// can't be removed doesn't keep the others; the first error is returned.
pub fn clear_unfinished_reports(runtime: &Path) -> io::Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(runtime)? {
        let cleared = entry.and_then(|entry| {
            let name = entry.file_name();
            if !name
                .as_encoded_bytes()
                .starts_with(UNFINISHED_REPORT.as_bytes())
            {
                return Ok(());
            }
            remove(&entry.path())
        });
        result = result.and(cleared);
    }
    result
}

pub fn write(path: &Path, contents: &[u8], replace: bool) -> io::Result<()> {
    write_as(".tmp", path, contents, replace)
}

fn write_as(prefix: &str, path: &Path, contents: &[u8], replace: bool) -> io::Result<()> {
    let parent = parent(path);
    private_dir(parent)?;
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(parent)?;
    file.write_all(contents)?;
    flush(file.as_file())?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

pub fn remove_durable(path: &Path) -> io::Result<()> {
    remove(path)?;
    sync_parent(path)
}

pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn hostname_wrapping_key(
    path: &Path,
) -> Result<crate::acme::WrappingKey, canaveral_domain::ErrorCode> {
    let unavailable = |_| canaveral_domain::ErrorCode::HostnameWrappingKeyUnavailable;
    let mut file = open_owned_credential(path).map_err(unavailable)?;
    let mut bytes = zeroize::Zeroizing::new([0; 32]);
    file.read_exact(&mut bytes[..]).map_err(unavailable)?;
    if file.read(&mut [0]).map_err(unavailable)? != 0 {
        return Err(canaveral_domain::ErrorCode::HostnameWrappingKeyUnavailable);
    }
    Ok(crate::acme::WrappingKey::from_bytes(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn hostname_wrapping_key_refuses_absent_truncated_and_exposed_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wrapping-key");
        let unavailable = canaveral_domain::ErrorCode::HostnameWrappingKeyUnavailable;
        assert!(matches!(hostname_wrapping_key(&path), Err(error) if error == unavailable));
        write_durable(&path, &[0; 31], false).unwrap();
        assert!(matches!(hostname_wrapping_key(&path), Err(error) if error == unavailable));
        write_durable(&path, &[0; 33], true).unwrap();
        assert!(matches!(hostname_wrapping_key(&path), Err(error) if error == unavailable));
        write_durable(&path, &[0; 32], true).unwrap();
        assert!(hostname_wrapping_key(&path).is_ok());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(hostname_wrapping_key(&path), Err(error) if error == unavailable));
    }

    #[test]
    fn node_state_directory_rejects_unsafe_ancestors_and_leaf() {
        let parent = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let controlled = parent.path().join("controlled");
        let state = controlled.join("state");
        private_state_dir(&state).unwrap();
        let alias = parent.path().join("alias");
        symlink(&controlled, &alias).unwrap();
        assert!(private_state_dir(&alias.join("state")).is_err());
        assert!(private_state_dir(&alias).is_err());

        fs::set_permissions(&controlled, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(private_state_dir(&state).is_err());
        fs::set_permissions(&controlled, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(private_state_dir(&state).is_err());
        assert!(private_state_dir(&controlled.join("../state")).is_err());
    }
}
