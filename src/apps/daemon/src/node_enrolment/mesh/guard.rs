//! The executor's word that one network namespace keeps projects apart. The
//! mesh worker lets project traffic in only after it. The worker runs under
//! the daemon's account, which need not be the executor's.
use super::*;
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};

/// A guard is three short values.
const LIMIT: u64 = 4096;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::node_enrolment) struct ProjectGuard {
    pub(in crate::node_enrolment) boot: Uuid,
    pub(in crate::node_enrolment) device: u64,
    pub(in crate::node_enrolment) inode: u64,
}

impl ProjectGuard {
    /// Write the guard for a mesh worker under this account, or for one
    /// under another account that has `reader` as its group.
    pub(in crate::node_enrolment) fn publish(
        &self,
        path: &Path,
        reader: Option<u32>,
    ) -> Result<(), Failure> {
        let Some(group) = reader else {
            return save(path, self, true);
        };
        let parent = path.parent().ok_or_else(invalid)?;
        let bytes = serde_json::to_vec(self).map_err(|_| crypto_error())?;
        (|| {
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            std::io::Write::write_all(&mut file, &bytes)?;
            fchown(file.as_file(), None, Some(group))?;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o640))?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            std::fs::File::open(parent)?.sync_all()
        })()
        .map_err(|_: std::io::Error| local("could not publish the project network guard"))
    }

    /// The guard at `path`, if root or this account wrote it and nobody else
    /// can change it.
    pub(in crate::node_enrolment) fn approved(path: &Path) -> Option<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        let own = rustix::process::geteuid().as_raw();
        if !metadata.is_file()
            || !(metadata.uid() == 0 || metadata.uid() == own)
            || metadata.mode() & 0o022 != 0
        {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(LIMIT).read_to_end(&mut bytes).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_counts_only_when_nobody_else_could_have_written_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("guard.json");
        let guard = ProjectGuard {
            boot: Uuid::from_u128(1),
            device: 2,
            inode: 3,
        };
        assert_eq!(ProjectGuard::approved(&path), None);
        let mode = || path.metadata().unwrap().mode() & 0o7777;
        guard.publish(&path, None).unwrap();
        assert_eq!(mode(), 0o600);
        assert_eq!(ProjectGuard::approved(&path).as_ref(), Some(&guard));
        let group = rustix::process::getegid().as_raw();
        guard.publish(&path, Some(group)).unwrap();
        assert_eq!(mode(), 0o640);
        assert_eq!(ProjectGuard::approved(&path).as_ref(), Some(&guard));

        let link = directory.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(ProjectGuard::approved(&link), None);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert_eq!(ProjectGuard::approved(&path), None);
    }
}
