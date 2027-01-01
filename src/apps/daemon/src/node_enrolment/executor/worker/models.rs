//! Gives a container the files of its AI model: the folder that this machine
//! keeps for the model, mounted read-only under the execution's private
//! directory. The model is held for as long as the execution exists, so a
//! removal waits for it. A restarted executor only cleans up.

use super::*;
use canaveral_image_cache::models::shelf::Shelf;
use rustix::{
    fs::Mode,
    mount::{MountFlags, UnmountFlags, mount_bind, mount_remount, unmount},
};
use std::os::fd::AsRawFd;

const PREFIX: &str = "model-";
const READ_ONLY: MountFlags = MountFlags::BIND
    .union(MountFlags::RDONLY)
    .union(MountFlags::NOSUID)
    .union(MountFlags::NODEV)
    .union(MountFlags::NOEXEC);

/// The mount of each container that names a model, by its name.
pub(super) type Mounts = BTreeMap<String, containers::VolumeMount>;

fn unavailable(error: impl std::fmt::Display) -> Failure {
    tracing::warn!(
        condition = "host_executor_model_unavailable",
        %error,
        "could not give a container the files of its model"
    );
    local("host_executor_model_unavailable")
}

impl Host {
    /// The daemon beside this executor owns the shelf. Nothing is here before
    /// it was told to keep a model.
    fn shelf(&self) -> std::io::Result<Option<Shelf>> {
        Shelf::existing(&self.state_dir.join(crate::node_enrolment::models::FOLDER))
    }

    /// Holds and mounts the model of each container that names one.
    pub(super) fn mount_models(
        &self,
        service: &ServiceSpec,
        scope: registry::RegistryProject,
        execution: containers::Execution,
        private: &Path,
    ) -> Result<Mounts, Failure> {
        let mut mounts = Mounts::new();
        for (index, member) in service.containers.iter().enumerate() {
            let Some(model) = member.model else {
                continue;
            };
            let shelf = self.shelf().map_err(unavailable)?;
            let held = shelf
                .map(|shelf| shelf.hold(model.id, execution.permit.into()))
                .transpose()
                .map_err(unavailable)?
                .flatten()
                // It was complete when control chose this machine. An operator
                // may have taken it away since.
                .ok_or_else(|| local("host_executor_model_missing"))?;
            let target = private.join(format!("{PREFIX}{index}"));
            rustix::fs::mkdir(&target, Mode::RWXU).map_err(unavailable)?;
            // The opened folder and not its path: the account that owns the
            // shelf could put another folder in its place meanwhile.
            let source = format!("/proc/self/fd/{}", held.folder.as_raw_fd());
            mount_bind(source, &target).map_err(unavailable)?;
            mount_remount(&target, READ_ONLY, "").map_err(unavailable)?;
            let name = member.name.clone().try_into().map_err(engine_unavailable)?;
            let mount = self
                .container_host()?
                .runtime
                .lock()
                .map_err(engine_unavailable)?
                .bind_model_directory(scope, execution, &name, &target)
                .map_err(unavailable)?;
            mounts.insert(member.name.clone(), mount);
        }
        Ok(mounts)
    }

    /// Takes the mounts away and lets the models go. The caller has removed
    /// the containers. The service may name another model by now, so this looks
    /// at what is here and not at the service.
    pub(super) fn release_models(
        &self,
        execution: containers::Execution,
        private: &Path,
    ) -> Result<(), Failure> {
        let entries = match fs::read_dir(private) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(engine_unavailable(error)),
        };
        for entry in entries {
            let entry = entry.map_err(engine_unavailable)?;
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(PREFIX))
            {
                continue;
            }
            match unmount(entry.path(), UnmountFlags::NOFOLLOW) {
                // Not mounted: a reboot came in between, or the mount failed.
                Ok(()) | Err(rustix::io::Errno::INVAL) => {}
                Err(error) => return Err(engine_unavailable(error)),
            }
            // Only an empty directory goes, never the files of a model.
            fs::remove_dir(entry.path()).map_err(engine_unavailable)?;
        }
        let Some(shelf) = self.shelf().map_err(engine_unavailable)? else {
            return Ok(());
        };
        for model in shelf.list().map_err(engine_unavailable)? {
            shelf
                .release(model, execution.permit.into())
                .map_err(engine_unavailable)?;
        }
        Ok(())
    }
}
