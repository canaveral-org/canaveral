//! Writes the secrets of one start where only its containers read them: a
//! `ramfs` of its own under the execution's private directory, with one
//! directory for each container. It is never swapped, it is gone after a
//! reboot, and cleanup removes it once the containers are gone. A restarted
//! executor ends a replica that has secrets, so it never asks for a value
//! again.

use super::*;
use crate::service_secrets::SecretFile;
use containers::{GUEST_UID, RAMFS_MAGIC};
use rustix::{
    fd::OwnedFd,
    fs::{fchmod, fchown, fstat, fstatfs, mkdirat, open, openat, Gid, Mode, OFlags, Uid},
    mount::{mount, unmount, MountFlags, UnmountFlags},
};
use std::io::Write;

const NAME: &str = "secrets";
/// How often a start asks again for values that were replaced meanwhile.
const ATTEMPTS: usize = 3;
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn unavailable(error: impl std::fmt::Display) -> Failure {
    tracing::warn!(
        condition = "host_executor_secrets_directory_unavailable",
        %error,
        "could not prepare the memory for a container's secrets"
    );
    local("host_executor_secrets_directory_unavailable")
}

/// The mount of each container that names a secret, by its name.
pub(super) type Mounts = BTreeMap<String, containers::VolumeMount>;

/// The directories of one start. They are pinned while they are empty and
/// filled just before the containers are created.
pub(super) struct Directory {
    path: PathBuf,
    root: OwnedFd,
}

impl Directory {
    fn create(private: &Path) -> Result<Self, Failure> {
        let path = private.join(NAME);
        rustix::fs::mkdir(&path, Mode::RWXU).map_err(unavailable)?;
        mount(
            "ramfs",
            &path,
            "ramfs",
            MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
            c"mode=0700",
        )
        .map_err(unavailable)?;
        let root = open(&path, DIRECTORY, Mode::empty()).map_err(unavailable)?;
        in_memory(&root, 0, 0o700)?;
        Ok(Self { path, root })
    }

    /// An empty directory that only the containers' own user can read.
    fn member(&self, container: u16) -> Result<PathBuf, Failure> {
        let name = container.to_string();
        mkdirat(&self.root, &name, Mode::RWXU).map_err(unavailable)?;
        let directory = openat(&self.root, &name, DIRECTORY, Mode::empty()).map_err(unavailable)?;
        fchown(
            &directory,
            Some(Uid::from_raw(GUEST_UID)),
            Some(Gid::from_raw(GUEST_UID)),
        )
        .map_err(unavailable)?;
        fchmod(&directory, Mode::RUSR | Mode::XUSR).map_err(unavailable)?;
        Ok(self.path.join(name))
    }

    fn write(&self, container: u16, files: &[SecretFile]) -> Result<(), Failure> {
        let directory = openat(&self.root, container.to_string(), DIRECTORY, Mode::empty())
            .map_err(unavailable)?;
        // Looked at again right before a value is written: without the mount
        // this would be a directory on the disk.
        in_memory(&directory, GUEST_UID, 0o500)?;
        for file in files {
            if !names_a_file(&file.name) {
                return Err(local("host_executor_secret_name_invalid"));
            }
            let target = openat(
                &directory,
                &file.name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR,
            )
            .map_err(unavailable)?;
            fchown(
                &target,
                Some(Uid::from_raw(GUEST_UID)),
                Some(Gid::from_raw(GUEST_UID)),
            )
            .map_err(unavailable)?;
            fchmod(&target, Mode::RUSR).map_err(unavailable)?;
            File::from(target)
                .write_all(file.value.expose())
                .map_err(unavailable)?;
        }
        Ok(())
    }
}

fn in_memory(directory: &OwnedFd, owner: u32, mode: u32) -> Result<(), Failure> {
    let info = fstat(directory).map_err(unavailable)?;
    let filesystem = fstatfs(directory).map_err(unavailable)?;
    if filesystem.f_type != RAMFS_MAGIC
        || info.st_uid != owner
        || info.st_gid != owner
        || info.st_mode & 0o7777 != mode
    {
        return Err(unavailable("not a private directory in memory"));
    }
    Ok(())
}

/// Control sends the name of a secret, which is a label. Nothing else may
/// become a path here.
fn names_a_file(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Remove the directories and the values in them. The caller has removed the
/// containers and released their pins.
pub(super) fn remove(private: &Path) -> Result<(), Failure> {
    let path = private.join(NAME);
    match unmount(&path, UnmountFlags::NOFOLLOW) {
        // Not mounted: a reboot came in between, or the mount never succeeded.
        Ok(()) | Err(rustix::io::Errno::INVAL) => {}
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(error) => return Err(engine_unavailable(error)),
    }
    match fs::remove_dir(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(engine_unavailable(error))
        }
        _ => Ok(()),
    }
}

fn names_secrets(service: &ServiceSpec) -> impl Iterator<Item = (u16, &ServiceContainer)> {
    (0..)
        .zip(&service.containers)
        .filter(|(_, member)| !member.secrets.is_empty())
}

impl Host {
    /// Pin an empty directory for each container that names a secret.
    pub(super) fn secrets_directory(
        &self,
        service: &ServiceSpec,
        scope: registry::RegistryProject,
        execution: containers::Execution,
        private: &Path,
    ) -> Result<Option<(Directory, Mounts)>, Failure> {
        if names_secrets(service).next().is_none() {
            return Ok(None);
        }
        let directory = Directory::create(private)?;
        let mut mounts = Mounts::new();
        for (container, member) in names_secrets(service) {
            let source = directory.member(container)?;
            let name = member.name.clone().try_into().map_err(engine_unavailable)?;
            let mount = self
                .runtime
                .lock()
                .map_err(engine_unavailable)?
                .bind_secrets_directory(scope, execution, &name, &source)
                .map_err(unavailable)?;
            mounts.insert(member.name.clone(), mount);
        }
        Ok(Some((directory, mounts)))
    }

    /// Ask control for the values and write them. Values of different
    /// revisions never end up in one start: when an answer names another
    /// revision than the one before it, this asks for all of them again.
    pub(super) fn fill_secrets(
        &self,
        directory: &Directory,
        work: PermanentWork,
        service: &ServiceSpec,
    ) -> Result<(), Failure> {
        crate::service_secrets::keep_out_of_swap()
            .map_err(|_| local("host_executor_secret_memory_unprotected"))?;
        'start: for _ in 0..ATTEMPTS {
            let mut agreed = None;
            let mut delivered = Vec::new();
            for (container, member) in names_secrets(service) {
                let placement::Reply::ServiceSecrets {
                    revisions, files, ..
                } = self.ask_control(placement::Request::ServiceSecrets {
                    nonce: Uuid::new_v4(),
                    work,
                    container,
                })?
                else {
                    return Err(crypto_error());
                };
                if files.len() != member.secrets.len() {
                    return Err(local("host_executor_secrets_incomplete"));
                }
                if *agreed.get_or_insert_with(|| revisions.clone()) != revisions {
                    continue 'start;
                }
                delivered.push((container, files));
            }
            for (container, files) in delivered {
                directory.write(container, &files)?;
            }
            return Ok(());
        }
        Err(local("host_executor_secrets_changing"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_label_becomes_a_file_name() {
        assert!(names_a_file("database-password"));
        for name in ["", ".", "..", "../key", "a/b", "A", "a\0", &"a".repeat(64)] {
            assert!(!names_a_file(name), "{name:?}");
        }
    }

    /// Without the mount the same path is on the disk, so nothing is written.
    #[test]
    fn a_directory_outside_memory_receives_no_value() {
        let disk = tempfile::tempdir().unwrap();
        let root = open(disk.path(), DIRECTORY, Mode::empty()).unwrap();
        let own = nix::unistd::geteuid().as_raw();
        assert!(in_memory(&root, own, 0o700).is_err());
        let directory = Directory {
            path: disk.path().into(),
            root,
        };
        mkdirat(&directory.root, "0", Mode::RWXU).unwrap();
        let file = SecretFile {
            name: "token".into(),
            value: serde_json::from_str(r#""c3ludGhldGlj""#).unwrap(),
        };
        assert!(directory.write(0, &[file]).is_err());
        assert!(!disk.path().join("0/token").exists());
    }

    #[test]
    fn removing_what_was_never_made_is_fine() {
        let private = tempfile::tempdir().unwrap();
        remove(private.path()).unwrap();
    }
}
