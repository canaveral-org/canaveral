//! Writes the secrets of one start where only its containers read them: a
//! `ramfs` of its own under the execution's private directory, with one
//! directory for each container. It is never swapped, it is gone after a
//! reboot, and cleanup removes it once the containers are gone. A restarted
//! executor ends a replica that has secrets, so it never asks for a value
//! again.
//!
//! A container that takes a secret as an environment variable also gets the
//! launcher, which sets it from the file. So the variable is never part of a
//! container's configuration, which containerd keeps on the disk.

use super::*;
use crate::service_secrets::SecretFile;
use containers::{GUEST_UID, RAMFS_MAGIC};
use rustix::{
    fd::OwnedFd,
    fs::{Gid, Mode, OFlags, Uid, fchmod, fchown, fstat, fstatfs, mkdirat, open, openat},
    mount::{MountFlags, UnmountFlags, mount, unmount},
};
use std::{io::Write, os::unix::fs::OpenOptionsExt};

const NAME: &str = "secrets";
const LAUNCHERS: &str = "launchers";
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

/// The mounts of each container that names a secret, by its name.
pub(super) type Mounts = BTreeMap<String, containers::launch::SecretMounts>;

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

/// The launcher in a directory of its own, because two mounts of one start
/// never share a source. Only root can change either.
fn launcher(private: &Path, container: u16) -> Result<PathBuf, Failure> {
    let parent = private.join(LAUNCHERS);
    match rustix::fs::mkdir(&parent, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(unavailable(error)),
    }
    let directory = parent.join(container.to_string());
    let all = Mode::from_raw_mode(0o555);
    rustix::fs::mkdir(&directory, Mode::RWXU).map_err(unavailable)?;
    let mut program = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .open(directory.join(containers::LAUNCHER_NAME))
        .map_err(unavailable)?;
    program
        .write_all(containers::LAUNCHER)
        .map_err(unavailable)?;
    fchmod(&program, all).map_err(unavailable)?;
    let opened = open(&directory, DIRECTORY, Mode::empty()).map_err(unavailable)?;
    fchmod(&opened, all).map_err(unavailable)?;
    Ok(directory)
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

/// Nobody can write to these directories, so not everyone could empty them.
fn remove_launchers(parent: &Path) -> std::io::Result<()> {
    let entries = match fs::read_dir(parent) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let directory = open(entry?.path(), DIRECTORY, Mode::empty())?;
        fchmod(&directory, Mode::RWXU)?;
    }
    fs::remove_dir_all(parent)
}

/// Remove the directories and the values in them. The caller has removed the
/// containers and released their pins.
pub(super) fn remove(private: &Path) -> Result<(), Failure> {
    remove_launchers(&private.join(LAUNCHERS)).map_err(engine_unavailable)?;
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

/// The secrets of one container in the order in which control sends their
/// files: by ID, each once.
fn in_file_order(member: &ServiceContainer) -> BTreeSet<Uuid> {
    member.secrets.iter().map(|secret| secret.id).collect()
}

/// The file behind each variable that a container takes from a secret.
fn variables(member: &ServiceContainer, files: &[SecretFile]) -> BTreeMap<String, String> {
    let names: BTreeMap<_, _> = in_file_order(member)
        .into_iter()
        .zip(files.iter().map(|file| &file.name))
        .collect();
    member
        .secrets
        .iter()
        .filter_map(|secret| {
            let variable = secret.environment_variable.clone()?;
            Some((variable, (*names.get(&secret.id)?).clone()))
        })
        .collect()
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
            let launcher = member
                .secrets
                .iter()
                .any(|secret| secret.environment_variable.is_some())
                .then(|| launcher(private, container))
                .transpose()?;
            let mut runtime = self
                .container_host()?
                .runtime
                .lock()
                .map_err(engine_unavailable)?;
            let mount = containers::launch::SecretMounts {
                directory: runtime
                    .bind_secrets_directory(scope, execution, &name, &source)
                    .map_err(unavailable)?,
                launcher: launcher
                    .map(|source| runtime.bind_launcher_directory(scope, execution, &name, &source))
                    .transpose()
                    .map_err(unavailable)?,
            };
            drop(runtime);
            mounts.insert(member.name.clone(), mount);
        }
        Ok(Some((directory, mounts)))
    }

    /// Ask control for the values and write them. Values of different
    /// revisions never end up in one start: when an answer names another
    /// revision than the one before it, this asks for all of them again.
    /// Only now are the names of the files known, so `replica` learns here
    /// which one is behind each variable.
    pub(super) fn fill_secrets(
        &self,
        directory: &Directory,
        work: PermanentWork,
        service: &ServiceSpec,
        replica: &mut containers::ReplicaSpec,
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
                if files.len() != in_file_order(member).len() {
                    return Err(local("host_executor_secrets_incomplete"));
                }
                if *agreed.get_or_insert_with(|| revisions.clone()) != revisions {
                    continue 'start;
                }
                delivered.push((container, member, files));
            }
            for (container, member, files) in delivered {
                directory.write(container, &files)?;
                replica
                    .containers
                    .get_mut(usize::from(container))
                    .ok_or_else(|| local("host_executor_secrets_incomplete"))?
                    .secret_variables = variables(member, &files);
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

    /// Control sends the files by the ID of the secret, whatever the order in
    /// the service. One secret can be behind two variables.
    #[test]
    fn a_variable_gets_the_file_of_its_own_secret() {
        let secret = |id: u128, variable: Option<&str>| ServiceSecretRef {
            id: Uuid::from_u128(id),
            environment_variable: variable.map(Into::into),
        };
        let member = ServiceContainer {
            name: "web".into(),
            image: ImageRef {
                id: Uuid::from_u128(1),
            }
            .into(),
            resources: Default::default(),
            ports: Vec::new(),
            health_check: None,
            restart_policy: RestartPolicy::Never,
            volumes: Vec::new(),
            secrets: vec![
                secret(9, Some("LAST")),
                secret(7, Some("FIRST")),
                secret(8, None),
                secret(9, Some("ALSO_LAST")),
            ],
            command: None,
            args: None,
            temporary_folders: None,
            environment: None,
            model: None,
        };
        let files = ["seven", "eight", "nine"].map(|name| SecretFile {
            name: name.into(),
            value: serde_json::from_str(r#""c3ludGhldGlj""#).unwrap(),
        });
        assert_eq!(in_file_order(&member).len(), files.len());
        assert_eq!(
            variables(&member, &files),
            [("ALSO_LAST", "nine"), ("FIRST", "seven"), ("LAST", "nine")]
                .map(|(name, file)| (name.into(), file.into()))
                .into()
        );
    }

    #[test]
    fn the_launcher_is_removed_with_the_start() {
        let private = tempfile::tempdir().unwrap();
        let first = launcher(private.path(), 0).unwrap();
        assert_ne!(first, launcher(private.path(), 1).unwrap());
        let program = first.join(containers::LAUNCHER_NAME);
        assert_eq!(fs::read(&program).unwrap(), containers::LAUNCHER);
        for path in [&first, &program] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, 0o555, "{}", path.display());
        }
        remove(private.path()).unwrap();
        assert!(!private.path().join(LAUNCHERS).exists());
    }

    #[test]
    fn removing_what_was_never_made_is_fine() {
        let private = tempfile::tempdir().unwrap();
        remove(private.path()).unwrap();
    }
}
