//! Where a container may have a volume or a temporary folder.

use crate::{ServiceContainer, ServiceVolumeRef, absolute_guest_path};

/// A host with this feature mounts volumes and temporary folders below a
/// directory, and starts a service's own command by its name.
pub const SERVICE_FOLDERS_FEATURE: &str = "service_folders";
/// Most temporary folders in one container.
pub const MAX_TEMPORARY_FOLDERS: usize = 8;
/// What one temporary folder holds at most.
pub const TEMPORARY_FOLDER_BYTES: u64 = 64 << 20;
const MAX_FOLDER_NAME_BYTES: usize = 63;

/// The kernel's directories, and those the host fills itself.
const PROVIDED: [&str; 5] = ["/dev", "/proc", "/run", "/sys", "/tmp"];
/// The host mounts its own file on these.
const PROVIDED_FILES: [&str; 3] = ["/etc/hostname", "/etc/hosts", "/etc/resolv.conf"];
/// Hiding one of these as a whole leaves nothing to run. A directory below
/// one is fine, such as `/var/lib/mysql`.
const SYSTEM: [&str; 13] = [
    "/bin", "/boot", "/etc", "/home", "/lib", "/lib32", "/lib64", "/libx32", "/opt", "/root",
    "/sbin", "/usr", "/var",
];

/// Whether `path` is `directory` or something in it.
pub(crate) fn within(path: &str, directory: &str) -> bool {
    path.strip_prefix(directory)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A directory of the container where a volume or temporary folder may be.
pub fn service_volume_destination_valid(destination: &str) -> bool {
    absolute_guest_path(destination)
        && destination.split('/').skip(1).all(|name| {
            name.len() <= MAX_FOLDER_NAME_BYTES
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
        })
        && !SYSTEM.contains(&destination)
        && destination != "/lost-found"
        && !PROVIDED
            .iter()
            .chain(&PROVIDED_FILES)
            .any(|provided| within(destination, provided))
}

/// Every folder is allowed and none is, or is inside, another one.
pub fn folders_valid<'a>(folders: impl IntoIterator<Item = &'a str>) -> bool {
    let mut seen: Vec<&str> = Vec::new();
    folders.into_iter().all(|folder| {
        let apart = seen
            .iter()
            .all(|other| !within(folder, other) && !within(other, folder));
        seen.push(folder);
        apart && service_volume_destination_valid(folder)
    })
}

/// The rule of hosts without [`SERVICE_FOLDERS_FEATURE`]: one lowercase name
/// directly in the root directory.
fn earlier_destination(destination: &str) -> bool {
    destination.strip_prefix('/').is_some_and(|name| {
        name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    })
}

fn named_by_path(command: &[String]) -> bool {
    command
        .first()
        .is_none_or(|program| program.starts_with('/'))
}

impl ServiceContainer {
    pub(crate) fn folders_valid(&self) -> bool {
        let temporary = self.temporary_folders.as_deref().unwrap_or_default();
        temporary.len() <= MAX_TEMPORARY_FOLDERS
            && folders_valid(
                self.volumes
                    .iter()
                    .filter_map(|volume| volume.destination.as_deref())
                    .chain(temporary.iter().map(String::as_str)),
            )
    }

    /// Whether an earlier host would refuse or drop part of this container.
    pub(crate) fn needs_folders(&self) -> bool {
        self.temporary_folders.is_some()
            || !named_by_path(self.command.as_deref().unwrap_or_default())
            || self
                .volumes
                .iter()
                .filter_map(|volume| volume.destination.as_deref())
                .any(|path| !earlier_destination(path))
    }

    /// Leaves out what [`Self::needs_folders`] is about.
    pub(crate) fn without_folders(&mut self) {
        self.temporary_folders = None;
        if !named_by_path(self.command.as_deref().unwrap_or_default()) {
            self.command = None;
        }
        for ServiceVolumeRef { destination, .. } in &mut self.volumes {
            if destination
                .as_deref()
                .is_some_and(|path| !earlier_destination(path))
            {
                *destination = None;
            }
        }
    }
}
