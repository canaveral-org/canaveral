//! The container runtime a Linux host runs for Canaveral: containerd and
//! runc from this release's pins, with storage and a cgroup of their own.
//! Another runtime on the machine, such as Docker, is neither used nor
//! touched.
use crate::Failure;
use clap::{Args, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    /// Say what this machine lacks, and change nothing.
    Check,
    /// Download this release's runtime, if it is not there yet.
    Fetch,
    /// Fail where nobody provides this runtime, so that its service does not
    /// start.
    Provided,
    /// Set up storage, then become containerd.
    Run,
    /// Write the host executor's settings for this machine.
    Configure,
    /// Refuse while the executor's records still have containers.
    #[cfg(feature = "installer")]
    Vacant,
    /// Stop what is left of the containers and take the storage out of use.
    /// Images and volumes stay on disk.
    Release,
}

/// Canaveral's own container runtime on this host. Run it as root.
#[derive(Args)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(crate) struct HostRuntime {
    action: Action,
    /// Programs, images, volumes and the executor's records.
    #[arg(skip = PathBuf::from(STATE))]
    root: PathBuf,
    /// Directory for containerd's socket.
    #[arg(long, default_value = "/run/canaveral-containerd")]
    runtime_dir: PathBuf,
    /// The daemon's runtime directory, where its mesh report is.
    #[arg(long, default_value = "/run/canaveral-core")]
    daemon_runtime_dir: PathBuf,
    /// The executor's directory, which the mesh worker can read.
    #[arg(long, default_value = "/run/canaveral-executor")]
    executor_dir: PathBuf,
    #[arg(long, default_value = "/run/netns/canaveral")]
    namespace: PathBuf,
}

pub(crate) const STATE: &str = "/var/lib/canaveral-containers";
#[cfg(target_os = "linux")]
pub(crate) use linux::{RuntimeSource, container_programs, prepare_cgroups};
/// Settings from a setup that this one took over.
#[cfg(target_os = "linux")]
const KEPT_SETTINGS: &str = "adopted.json";
/// Every machine can publish services. Control only gives routes to one that
/// has the ingress role and an address for them.
#[cfg(target_os = "linux")]
const SERVES_ROUTES: bool = true;

#[cfg(not(target_os = "linux"))]
impl HostRuntime {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        Err(Failure::Local("containers require a Linux host"))
    }
}

#[cfg(all(target_os = "linux", feature = "installer"))]
pub(crate) use linux::suitable;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::private_file::private_state_dir;
    use canaveral_container::{PinnedRuntime, install_pinned_runtime};
    use canaverald::compute::engine;
    use canaverald::member_volumes::{ServiceWriters, not_held, release_mount};
    use serde_json::{Value, json};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    const CGROUP: &str = "/sys/fs/cgroup/canaveral-executor";
    /// The folder with QEMU and its firmware.
    const ENGINE: &str = "vm-engine";
    const GIB: u64 = 1 << 30;
    const GB: u64 = 1_000_000_000;
    /// Every supported distribution keeps its administration tools here.
    const TOOL_DIRECTORIES: [&str; 4] = ["/usr/sbin", "/usr/bin", "/sbin", "/bin"];
    /// Each tool, and its package on Debian and Ubuntu, on Fedora, and on Arch.
    const TOOLS: [(&str, [&str; 3]); 6] = [
        ("ip", ["iproute2", "iproute", "iproute2"]),
        ("nft", ["nftables"; 3]),
        ("nsenter", ["util-linux"; 3]),
        ("mount", ["mount", "util-linux", "util-linux"]),
        (
            "conntrack",
            ["conntrack", "conntrack-tools", "conntrack-tools"],
        ),
        ("mkfs.ext4", ["e2fsprogs"; 3]),
    ];

    fn failed(error: io::Error) -> Failure {
        Failure::Startup(format!("container runtime: {error}"))
    }

    /// Where a provided folder really is. Its programs run as root and its
    /// receipt lies next to them, so nobody else may be able to change either,
    /// or to put another folder in its place: not in it, and not in any folder
    /// or link on the way to it. The checks of the single programs refuse a
    /// folder such as `/tmp` on the way too, so this does. Only a test, which
    /// has no other place, says that one is `temporary`.
    fn only_ours(bundle: &Path, temporary: bool) -> io::Result<PathBuf> {
        use std::path::Component;
        let refuse = |path: &Path| {
            Err(io::Error::other(format!(
                "others can change {}",
                path.display()
            )))
        };
        let ours = |file: &std::fs::Metadata| {
            [0, rustix::process::geteuid().as_raw()].contains(&file.uid())
        };
        let steps = |path: &Path| -> Vec<PathBuf> {
            let steps = path.components().rev();
            steps.map(|step| PathBuf::from(step.as_os_str())).collect()
        };
        let (mut bundle, mut left, mut links) = (PathBuf::new(), steps(bundle), 0);
        while let Some(step) = left.pop() {
            if step.components().next() == Some(Component::ParentDir) {
                bundle.pop();
                continue;
            }
            let path = bundle.join(step);
            let entry = path.symlink_metadata()?;
            let shared = entry.mode() & 0o022 != 0 && !(temporary && entry.mode() & 0o1000 != 0);
            if !ours(&entry) || (shared && !entry.is_symlink()) {
                return refuse(&path);
            }
            if entry.is_symlink() {
                links += 1;
                if links > 40 {
                    return Err(io::Error::other("too many links"));
                }
                left.extend(steps(&path.read_link()?));
            } else {
                bundle = path;
            }
        }
        let mut left = vec![bundle.clone()];
        while let Some(path) = left.pop() {
            let entry = path.symlink_metadata()?;
            // A link could lead to a file that somebody else can change.
            if entry.is_symlink() || !ours(&entry) || entry.mode() & 0o022 != 0 {
                return refuse(&path);
            }
            if entry.is_dir() {
                for entry in path.read_dir()? {
                    left.push(entry?.path());
                }
            } else if !entry.is_file() {
                // To read a pipe can take forever.
                return Err(io::Error::other(format!("{} is no file", path.display())));
            }
        }
        Ok(bundle)
    }

    /// Where the programs of the container and VM runtimes come from.
    #[derive(Clone, Debug)]
    pub(crate) enum RuntimeSource {
        /// Canaveral downloads the pinned sets of its release itself.
        Managed,
        /// Something else provides them under this folder, which Canaveral
        /// only reads: `containers` and `vms`, each with the layout of a
        /// downloaded set. Either may be absent.
        Provided(PathBuf),
    }

    impl RuntimeSource {
        pub(crate) fn read() -> io::Result<Self> {
            match std::env::var_os("CANAVERAL_RUNTIME_DIRECTORY").map(PathBuf::from) {
                None => Ok(Self::Managed),
                Some(path) if path.is_absolute() => Ok(Self::Provided(path)),
                Some(_) => Err(io::Error::other(
                    "CANAVERAL_RUNTIME_DIRECTORY must be absolute",
                )),
            }
        }

        /// A missing selection is normal. A selected directory that cannot
        /// be opened, including a dangling link, is a provider failure.
        pub(crate) fn bundle(&self, name: &str) -> io::Result<Option<PathBuf>> {
            let Self::Provided(root) = self else {
                return Ok(None);
            };
            let bundle = root.join(name);
            match bundle.symlink_metadata() {
                Ok(_) if bundle.metadata()?.is_dir() => only_ours(&bundle, cfg!(test)).map(Some),
                Ok(_) => Err(io::Error::other("runtime bundle is not a directory")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        }

        /// A folder that cannot be read is not absent. Its service then starts
        /// and fails with the reason.
        fn lacks_containers(&self) -> bool {
            matches!(self, Self::Provided(_)) && matches!(self.bundle("containers"), Ok(None))
        }

        fn containers(&self, root: &Path) -> Result<Option<PinnedRuntime>, Failure> {
            match self {
                Self::Managed => fetch(root).map(Some),
                Self::Provided(_) => self.installed_containers(root).map_err(failed),
            }
        }

        pub(crate) fn installed_containers(
            &self,
            root: &Path,
        ) -> io::Result<Option<PinnedRuntime>> {
            match self {
                Self::Managed => {
                    canaveral_container::installed_pinned_runtime(&root.join("runtime")).map(Some)
                }
                Self::Provided(_) => self
                    .bundle("containers")?
                    .as_deref()
                    .map(PinnedRuntime::provided)
                    .transpose(),
            }
        }

        pub(crate) fn qemu(
            &self,
            managed: &Path,
            get: impl FnOnce(&Path) -> io::Result<engine::Engine>,
        ) -> io::Result<engine::Engine> {
            match self {
                Self::Managed => {
                    private_state_dir(managed)?;
                    get(managed)
                }
                Self::Provided(_) => {
                    let bundle = self.bundle("vms")?.ok_or(io::ErrorKind::NotFound)?;
                    engine::provided(&bundle)
                }
            }
        }
    }

    impl HostRuntime {
        pub(crate) fn run(self) -> Result<Value, Failure> {
            match self.action {
                Action::Check => {
                    check(&self.root, false)?;
                    Ok(json!({"ready": true}))
                }
                Action::Fetch => {
                    let source = RuntimeSource::read().map_err(failed)?;
                    let runtime = source.containers(&self.root)?;
                    if matches!(source, RuntimeSource::Managed) {
                        fetch_engine(&self.root);
                    }
                    Ok(match runtime {
                        Some(runtime) => {
                            json!({"version": runtime.version(), "directory": runtime.directory})
                        }
                        None => json!({"present": false}),
                    })
                }
                Action::Provided => {
                    let source = RuntimeSource::read().map_err(failed)?;
                    if source.lacks_containers() {
                        return Err(Failure::Local("no container runtime is provided"));
                    }
                    Ok(json!({"provided": true}))
                }
                Action::Run => {
                    let source = RuntimeSource::read().map_err(failed)?;
                    if matches!(source, RuntimeSource::Managed) {
                        check(&self.root, false)?;
                    }
                    let Some(runtime) = source.containers(&self.root)? else {
                        return Err(Failure::Local("no container runtime is provided"));
                    };
                    Err(failed(self.become_containerd(&source, &runtime)))
                }
                Action::Configure => {
                    self.configure().map_err(failed)?;
                    Ok(json!({"configuration": self.root.join("executor.json")}))
                }
                #[cfg(feature = "installer")]
                Action::Vacant => {
                    crate::takeover::vacant()?;
                    Ok(json!({"vacant": true}))
                }
                Action::Release => {
                    self.release().map_err(failed)?;
                    Ok(json!({"released": true}))
                }
            }
        }

        fn become_containerd(&self, source: &RuntimeSource, runtime: &PinnedRuntime) -> io::Error {
            let prepare = || {
                self.storage()?;
                if matches!(source, RuntimeSource::Managed) {
                    runtime.use_now()?;
                }
                prepare_cgroups(Path::new(CGROUP))?;
                let config = self.root.join("containerd.toml");
                replace(
                    &config,
                    containerd_config(&self.data("images"), &self.runtime_dir).as_bytes(),
                )?;
                Ok(config)
            };
            let config = match prepare() {
                Ok(prepared) => prepared,
                Err(error) => return error,
            };
            // containerd finds its shim and runc through PATH.
            let programs = runtime.directory.join("bin");
            Command::new(programs.join("containerd"))
                .arg("--config")
                .arg(config)
                .env(
                    "PATH",
                    format!("{}:{}", programs.display(), TOOL_DIRECTORIES.join(":")),
                )
                .exec()
        }

        fn data(&self, name: &str) -> PathBuf {
            self.root.join("data").join(name)
        }

        /// The image cache is a file system of its own with a fixed size, so
        /// that images never fill the machine's disk.
        fn storage(&self) -> io::Result<()> {
            self.shared_storage()?;
            private_state_dir(&self.data("images"))?;
            private_state_dir(&self.runtime_dir)?;
            let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
            let mounted = |path: &Path| mount_points(&mounts, path).any(|point| point == path);
            let images = self.data("images");
            if !mounted(&images) {
                let cache = self.root.join("cache.ext4");
                if !cache.exists() {
                    let bytes = cache_bytes(free_space(&self.root)?)
                        .ok_or_else(|| io::Error::other("not enough free disk space for images"))?;
                    // Only a complete file system gets the final name.
                    let new = self.root.join("cache.new");
                    absent(std::fs::remove_file(&new))?;
                    let file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&new)?;
                    allocate(&file, bytes)?;
                    format_disk(&new)?;
                    std::fs::rename(&new, &cache)?;
                }
                run("mount", |command| {
                    command
                        .args(["-o", "loop,nodev,nosuid"])
                        .arg(&cache)
                        .arg(&images)
                })?;
                private_mode(&images)?;
            }
            Ok(())
        }

        fn shared_storage(&self) -> io::Result<()> {
            private_state_dir(&self.root)?;
            for name in [
                "volumes",
                "mounts",
                "runtime",
                "network",
                "registry-staging",
            ] {
                private_state_dir(&self.data(name))?;
            }
            // containerd and the executor start together, and only one of them
            // may put this mount there.
            let only = std::fs::File::open(&self.root)?;
            only.lock()?;
            let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
            // Volume mounts must not appear in other mount namespaces, and
            // systemd shares every mount by default.
            let volumes = self.data("mounts");
            if !mount_points(&mounts, &volumes).any(|point| point == volumes) {
                rustix::mount::mount_bind(&volumes, &volumes)?;
            }
            rustix::mount::mount_change(&volumes, rustix::mount::MountPropagationFlags::PRIVATE)?;
            Ok(())
        }

        fn configure(&self) -> io::Result<()> {
            let source = RuntimeSource::read()?;
            self.shared_storage()?;
            let mut settings = self.settings(Machine::read()?)?;
            settings["virtualMachines"] = self.virtual_machines()?;
            // Keep the installed configuration format for an ordinary,
            // working install. Retry reading the set in the executor if the
            // runtime service has not finished starting.
            let installed = match source {
                RuntimeSource::Managed => source.installed_containers(&self.root).ok().flatten(),
                RuntimeSource::Provided(_) => None,
            };
            if let Some((runtime, programs)) = installed.and_then(|runtime| {
                let programs = container_programs(&self.root, &runtime).ok()?;
                Some((runtime, programs))
            }) {
                for (name, (path, sha256)) in ["ctr", "shim", "runc"].into_iter().zip(programs) {
                    settings[name] = json!({"path": path, "sha256": sha256});
                }
                settings["containerdVersion"] = json!(runtime.version());
            }
            replace(
                &self.root.join("executor.json"),
                &serde_json::to_vec(&settings)?,
            )
        }

        fn settings(&self, machine: Machine) -> io::Result<Value> {
            let own = |name: &str| {
                let path = tool(name)
                    .ok_or_else(|| io::Error::other(format!("{name} is not installed")))?;
                let sha256 = sha256(&path)?;
                Ok::<_, io::Error>(json!({"path": path, "sha256": sha256}))
            };
            let cache =
                std::fs::metadata(self.root.join("cache.ext4")).map_or(0, |file| file.len());
            let mut settings = json!({
                "runtimeRoot": self.data("runtime"),
                "networkRoot": self.data("network"),
                "registryStaging": self.data("registry-staging"),
                "imageRoot": self.data("images"),
                "imageCacheBytes": cache,
                "imageBytes": cache / 2,
                "volumeRoot": self.data("volumes"),
                "volumeMount": {"root": self.data("mounts"), "mkfs": own("mkfs.ext4")?},
                "containerdSocket": self.runtime_dir.join("containerd.sock"),
                "cgroupParent": CGROUP,
                "keeperSocket": crate::host_keeper::SOCKET,
                "cpuMillis": machine.cpu_millis,
                "memoryBytes": machine.container_memory(),
                "processLimit": 16_384,
                // Only the mesh namespace has this network, on every host.
                "range": {"base": "10.79.0.0", "prefix": 24, "project_prefix": 28},
                "routedNetwork": {
                    "namespace": self.namespace,
                    "interface": "cnvwg0",
                    "meshRuntime": self.daemon_runtime_dir,
                    "projectGuard": self.executor_dir.join("project-guard.json"),
                },
                "ingress": SERVES_ROUTES,
                "ip": own("ip")?,
                "nft": own("nft")?,
                "nsenter": own("nsenter")?,
                "conntrack": own("conntrack")?,
            });
            keep(&mut settings, &self.root.join(KEPT_SETTINGS))?;
            Ok(settings)
        }

        /// The executor itself looks for KVM, gets QEMU and makes the folders, as
        /// none of them may keep it from starting. A machine's folder holds the socket of its
        /// screen, so its path has to stay short.
        fn virtual_machines(&self) -> io::Result<Value> {
            Ok(json!({
                "root": self.data("machines"),
                "imageRoot": self.data("machine-images"),
                "imageCacheBytes": machine_image_bytes(disk_size(&self.root)?),
                "engineRoot": self.root.join(ENGINE),
            }))
        }

        /// Refuses before it stops anything while a volume still has writes that
        /// could not be saved.
        fn release(&self) -> io::Result<()> {
            let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
            let volumes = self.data("mounts");
            resume_left(&mounts, &volumes, ServiceWriters::resume_left);
            nothing_held(&mounts, &volumes)?;
            // The kernel stops every process in the containers at once.
            absent(std::fs::write(Path::new(CGROUP).join("cgroup.kill"), "1"))?;
            // What is left of the runtime, such as the shims of containers.
            let programs = [self.root.join("runtime"), self.root.join("bin")];
            let file = |path: &Path| std::fs::metadata(path).map(|file| (file.dev(), file.ino()));
            let here = file(Path::new("/"))?;
            for entry in std::fs::read_dir("/proc")? {
                let entry = entry?;
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse().ok())
                    .and_then(rustix::process::Pid::from_raw)
                else {
                    continue;
                };
                let program = entry.path().join("exe");
                // In a container the same path can be a program of its own, also
                // when that container is a node itself.
                let ours = file(&entry.path().join("root")).is_ok_and(|root| root == here);
                if ours
                    && std::fs::read_link(&program)
                        .is_ok_and(|program| programs.iter().any(|own| program.starts_with(own)))
                {
                    let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
                }
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while let Err(error) = self.unmount_all().and_then(|()| remove_cgroups()) {
                if std::time::Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // The services leave these for the containers that outlive them.
            absent(std::fs::remove_dir_all(&self.executor_dir))?;
            absent(std::fs::remove_dir_all(&self.runtime_dir))
        }

        /// Never by force: a volume that is still written keeps its mount.
        fn unmount_all(&self) -> io::Result<()> {
            let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
            let volumes = self.data("mounts");
            for point in own_mounts(&mounts, &self.root, &self.runtime_dir) {
                if point.parent() == Some(&volumes) {
                    release_mount(&point)?;
                } else {
                    rustix::mount::unmount(&point, rustix::mount::UnmountFlags::NOFOLLOW)?;
                }
            }
            Ok(())
        }
    }

    pub(crate) fn prepare_cgroups(parent: &Path) -> io::Result<()> {
        std::fs::write(
            "/sys/fs/cgroup/cgroup.subtree_control",
            "+cpu +memory +pids",
        )?;
        present(std::fs::create_dir(parent))
    }

    pub(crate) fn container_programs(
        root: &Path,
        runtime: &PinnedRuntime,
    ) -> io::Result<[(PathBuf, String); 3]> {
        let program = |name| {
            runtime
                .program(name)
                .map(|(path, digest)| (path, digest.to_owned()))
                .ok_or_else(|| io::Error::other(format!("the container runtime lacks {name}")))
        };
        let (pinned, digest) = program("runc")?;
        // Keep the path stable so the executor can recognize an earlier run.
        let runc = root.join("bin/runc");
        place(&pinned, &digest, &runc)?;
        Ok([
            program("ctr")?,
            program("containerd-shim-runc-v2")?,
            (runc, digest),
        ])
    }

    /// A setup that this one replaced can have left settings that its records
    /// depend on.
    fn keep(settings: &mut Value, kept: &Path) -> io::Result<()> {
        let kept = match std::fs::read(kept) {
            Ok(kept) => serde_json::from_slice::<serde_json::Map<_, _>>(&kept)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for (name, value) in kept {
            settings[name] = value;
        }
        Ok(())
    }

    fn check(root: &Path, brings_images: bool) -> Result<(), Failure> {
        let mut problems = Vec::new();
        let controllers =
            std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
        problems.extend(missing_controllers(&controllers));
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        problems.extend(missing_tools(&release, |name| tool(name).is_some()));
        if !brings_images && !root.join("cache.ext4").exists() {
            let space = free_space(root).map_err(failed)?;
            if cache_bytes(space).is_none() {
                problems.push(format!(
                    "Containers need at least 8 GB of free disk space. {} has {:.1} GB.",
                    root.display(),
                    space as f64 / 1e9
                ));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(Failure::Startup(format!(
                "this machine cannot run containers:\n{}",
                problems.join("\n")
            )))
        }
    }

    /// Refuse a machine that cannot run containers, and have the runtime
    /// ready before anything on it changes. A setup that is taken over
    /// brings its disk for images along.
    #[cfg(feature = "installer")]
    pub(crate) fn suitable(brings_images: bool) -> Result<(), Failure> {
        check(Path::new(STATE), brings_images)?;
        fetch(Path::new(STATE))?;
        fetch_engine(Path::new(STATE));
        Ok(())
    }

    /// This release's runtime, downloaded if it is not there yet.
    fn fetch(root: &Path) -> Result<PinnedRuntime, Failure> {
        fetched(root, "runtime", install_pinned_runtime)
    }

    /// Get what this release runs virtual machines with, on a machine that
    /// can. Containers do without, and the executor tries again.
    fn fetch_engine(root: &Path) {
        if !engine::has_kvm() {
            return;
        }
        if let Err(error) = fetched(root, ENGINE, engine::install) {
            tracing::warn!(%error, "QEMU for virtual machines is not here yet");
        }
    }

    fn fetched<T: Send>(
        root: &Path,
        name: &str,
        install: impl FnOnce(&Path) -> io::Result<T> + Send,
    ) -> Result<T, Failure> {
        let programs = root.join(name);
        private_state_dir(root)
            .and_then(|()| private_state_dir(&programs))
            .and_then(|()| {
                // The download blocks, and this may be an async thread.
                std::thread::scope(|scope| {
                    scope
                        .spawn(|| install(&programs))
                        .join()
                        .map_err(|_| io::Error::other("the download stopped"))?
                })
            })
            .map_err(failed)
    }

    fn containerd_config(images: &Path, runtime: &Path) -> String {
        format!(
            "version = 3\nroot = \"{}\"\nstate = \"{}\"\n\
             disabled_plugins = [\"io.containerd.cri.v1.images\", \"io.containerd.cri.v1.runtime\", \
             \"io.containerd.nri.v1.nri\"]\n[grpc]\n  address = \"{}\"\n",
            images.display(),
            runtime.join("state").display(),
            runtime.join("containerd.sock").display()
        )
    }

    /// A quarter of the free space, between 4 and 200 GB. `None` when the
    /// machine would keep less than it gives.
    fn cache_bytes(free: u64) -> Option<u64> {
        (free >= 8 * GB).then(|| (free / 4).clamp(4 * GB, 200 * GB) & !0xf_ffff)
    }

    /// The most that downloaded system images take. They are only a copy, so
    /// a machine that needs another one gets it again.
    fn machine_image_bytes(disk: u64) -> u64 {
        (disk / 8).clamp(4 * GB, 40 * GB)
    }

    fn disk_size(path: &Path) -> io::Result<u64> {
        let disk = rustix::fs::statvfs(path)?;
        Ok(disk.f_blocks.saturating_mul(disk.f_frsize))
    }

    /// Claim the space now. Otherwise a disk that others filled would show up
    /// as a broken file system inside the containers.
    fn allocate(file: &std::fs::File, bytes: u64) -> io::Result<()> {
        match rustix::fs::fallocate(file, rustix::fs::FallocateFlags::empty(), 0, bytes) {
            // Some file systems cannot promise space.
            Err(rustix::io::Errno::OPNOTSUPP) => file.set_len(bytes),
            result => Ok(result?),
        }
    }

    fn free_space(path: &Path) -> io::Result<u64> {
        let existing = path
            .ancestors()
            .find(|path| path.exists())
            .unwrap_or(Path::new("/"));
        let space = rustix::fs::statvfs(existing)?;
        Ok(space.f_bavail.saturating_mul(space.f_frsize))
    }

    fn missing_controllers(available: &str) -> Option<String> {
        let missing: Vec<_> = ["cpu", "memory", "pids"]
            .into_iter()
            .filter(|name| !available.split_whitespace().any(|have| have == *name))
            .collect();
        match missing[..] {
            [] => None,
            _ if available.is_empty() => Some(
                "Containers need control groups version 2, which this system does not use.".into(),
            ),
            _ => Some(format!(
                "This kernel does not limit {} for containers. Turn that on in its boot options, \
                 for example with \"cgroup_enable=memory\" on a Raspberry Pi.",
                missing.join(" and ")
            )),
        }
    }

    /// Names the packages with the names this distribution uses.
    fn missing_tools(os_release: &str, present: impl Fn(&str) -> bool) -> Option<String> {
        let names: Vec<_> = os_release
            .lines()
            .filter_map(|line| line.strip_prefix("ID=").or(line.strip_prefix("ID_LIKE=")))
            .flat_map(|names| names.trim_matches('"').split_whitespace())
            .collect();
        let known = |options: &[&str]| names.iter().any(|name| options.contains(name));
        let (column, install) = if known(&["fedora", "rhel"]) {
            (1, "dnf install")
        } else if known(&["arch"]) {
            (2, "pacman -S")
        } else {
            (0, "apt install")
        };
        let missing: Vec<_> = TOOLS.iter().filter(|(name, _)| !present(name)).collect();
        if missing.is_empty() {
            return None;
        }
        let tools: Vec<_> = missing.iter().map(|(name, _)| *name).collect();
        let mut packages: Vec<_> = missing.iter().map(|(_, names)| names[column]).collect();
        packages.dedup();
        let packages = packages.join(" ");
        Some(if column > 0 || known(&["debian", "ubuntu"]) {
            format!(
                "Containers need {}. Install them with: {install} {packages}",
                tools.join(", ")
            )
        } else {
            format!(
                "Containers need {}. Debian has them in the packages {packages}.",
                tools.join(", ")
            )
        })
    }

    struct Machine {
        cpu_millis: u32,
        memory_bytes: u64,
    }

    impl Machine {
        fn read() -> io::Result<Self> {
            let memory = std::fs::read_to_string("/proc/meminfo")?
                .lines()
                .find_map(|line| line.strip_prefix("MemTotal:"))
                .and_then(|value| value.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("cannot read this machine's memory size"))?;
            let cpus = std::thread::available_parallelism()?.get();
            Ok(Self {
                cpu_millis: u32::try_from(cpus * 1000).unwrap_or(u32::MAX),
                memory_bytes: memory * 1024,
            })
        }

        /// The system, the daemon and containerd keep an eighth, at least
        /// 512 MB and at most 4 GB. The kernel only keeps whole pages, and the
        /// executor refuses a limit that the kernel changed.
        fn container_memory(&self) -> u64 {
            let kept = (self.memory_bytes / 8).clamp(GIB / 2, 4 * GIB);
            self.memory_bytes.saturating_sub(kept).max(GIB / 4) & !0xf_ffff
        }
    }

    /// The program as root would run it, without links in its path.
    fn tool(name: &str) -> Option<PathBuf> {
        TOOL_DIRECTORIES
            .iter()
            .filter_map(|directory| Path::new(directory).join(name).canonicalize().ok())
            .find(|path| {
                path.metadata()
                    .is_ok_and(|file| file.is_file() && file.uid() == 0 && file.mode() & 0o111 != 0)
            })
    }

    /// A power cut must leave the images usable, so their disk needs the
    /// journal of ext4. The type is named because `run` starts the program by
    /// its real name, mke2fs, which makes ext2 when it isn't told otherwise.
    fn format_disk(disk: &Path) -> io::Result<()> {
        run("mkfs.ext4", |command| {
            command
                .args(["-q", "-t", "ext4", "-E", "nodiscard"])
                .arg(disk)
        })
    }

    fn run(name: &str, arguments: impl FnOnce(&mut Command) -> &mut Command) -> io::Result<()> {
        let program =
            tool(name).ok_or_else(|| io::Error::other(format!("{name} is not installed")))?;
        let output = arguments(&mut Command::new(program)).output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "{name} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }

    fn sha256(path: &Path) -> io::Result<String> {
        let digest = ring::digest::digest(&ring::digest::SHA256, &std::fs::read(path)?);
        Ok(digest
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    /// The mount points at or below `root`, in the order they were mounted.
    fn mount_points<'a>(mountinfo: &'a str, root: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
        mountinfo
            .lines()
            .filter_map(|line| line.split(' ').nth(4))
            // The kernel escapes a space in a path, and no path here has one.
            .map(PathBuf::from)
            .filter(move |point| point.starts_with(root))
    }

    /// An executor that was killed during a snapshot left a volume paused. No
    /// process that waits to write to it can be killed, so this comes first.
    fn resume_left(mountinfo: &str, volumes: &Path, resume: impl FnOnce(&Path) -> io::Result<()>) {
        if mount_points(mountinfo, volumes).any(|point| point != volumes) {
            if let Err(error) = resume(volumes) {
                tracing::warn!(%error, "could not look for paused volumes");
            }
        }
    }

    /// The executor keeps a volume mounted when its last writes could not be
    /// saved, until an operator has copied them.
    fn nothing_held(mountinfo: &str, volumes: &Path) -> io::Result<()> {
        mount_points(mountinfo, volumes)
            .filter(|point| point != volumes)
            .try_for_each(|point| not_held(&point))
    }

    /// What this runtime and its containers mounted, the last one first because
    /// it can sit on an earlier one. The root itself may be a disk of the
    /// machine, and so may the volumes. Those stay. The executor keeps each
    /// container's network below its queue.
    fn own_mounts(mountinfo: &str, root: &Path, runtime: &Path) -> Vec<PathBuf> {
        let own = ["data/images", "data/mounts"].map(|name| root.join(name));
        let queue = root.join("queue");
        let mut points: Vec<_> = mount_points(mountinfo, root)
            .filter(|point| {
                own.iter().any(|own| point.starts_with(own))
                    || point.starts_with(&queue) && *point != queue
            })
            .chain(mount_points(mountinfo, runtime).filter(|point| point != runtime))
            .collect();
        points.reverse();
        points
    }

    fn remove_cgroups() -> io::Result<()> {
        fn remove(directory: &Path) -> io::Result<()> {
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    remove(&entry.path())?;
                }
            }
            std::fs::remove_dir(directory)
        }
        absent(remove(Path::new(CGROUP)))
    }

    /// Put a program with this digest at `path`, in one step.
    fn place(program: &Path, digest: &str, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(directory) = path.parent() {
            private_state_dir(directory)?;
        }
        let runs = std::fs::Permissions::from_mode(0o755);
        if sha256(path).is_ok_and(|present| present == digest) {
            return std::fs::set_permissions(path, runs);
        }
        // A container that ends in this moment needs a runc that runs.
        let new = path.with_extension("new");
        replace(&new, &std::fs::read(program)?)?;
        std::fs::set_permissions(&new, runs)?;
        std::fs::rename(&new, path)?;
        path.parent().map_or(Ok(()), |directory| {
            std::fs::File::open(directory)?.sync_all()
        })
    }

    fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
        crate::private_file::write_durable(path, bytes, true)
    }

    fn private_mode(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }

    fn absent(result: io::Result<()>) -> io::Result<()> {
        result.or_else(|error| match error.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(error),
        })
    }

    fn present(result: io::Result<()>) -> io::Result<()> {
        result.or_else(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => Ok(()),
            _ => Err(error),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_executor_is_told_where_qemu_goes_before_it_is_there() {
            let root = tempfile::tempdir().unwrap();
            let host = HostRuntime {
                action: Action::Configure,
                root: root.path().to_owned(),
                runtime_dir: PathBuf::new(),
                daemon_runtime_dir: PathBuf::new(),
                executor_dir: PathBuf::new(),
                namespace: PathBuf::new(),
            };
            private_state_dir(&host.root.join("data")).unwrap();
            // A damaged folder of virtual machines is no reason to stop here:
            // containers do not need it.
            std::fs::write(host.data("machine-images"), "").unwrap();
            let settings = host.virtual_machines().unwrap();
            let engine = host.root.join(ENGINE);
            assert_eq!(settings["engineRoot"], json!(engine));
            assert!(!engine.exists(), "nothing was downloaded");
            assert!(crate::node_enrolment::executor::reads_machines(settings));
        }

        #[test]
        fn a_missing_tool_is_named_with_its_package() {
            let without = |system: &str, missing: &[&str]| {
                missing_tools(system, |name| !missing.contains(&name))
            };
            assert_eq!(without("ID=debian\n", &[]), None);
            for (system, expected) in [
                (
                    "ID=ubuntu\nID_LIKE=debian\n",
                    "apt install iproute2 conntrack",
                ),
                ("ID=fedora\n", "dnf install iproute conntrack-tools"),
                (
                    "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n",
                    "dnf install iproute conntrack-tools",
                ),
                ("ID=arch\n", "pacman -S iproute2 conntrack-tools"),
                ("ID=other\n", "in the packages iproute2 conntrack."),
            ] {
                let message = without(system, &["ip", "conntrack"]).unwrap();
                assert!(
                    message.starts_with("Containers need ip, conntrack."),
                    "{message}"
                );
                assert!(message.ends_with(expected), "{message}");
            }
        }

        #[test]
        fn a_kernel_without_memory_limits_is_refused() {
            assert_eq!(missing_controllers("cpuset cpu io memory pids\n"), None);
            let message = missing_controllers("cpuset cpu io pids\n").unwrap();
            assert!(message.contains("does not limit memory"), "{message}");
            assert!(missing_controllers("").unwrap().contains("version 2"));
        }

        #[test]
        fn the_disk_for_images_has_a_journal() {
            let directory = tempfile::tempdir().unwrap();
            let disk = directory.path().join("disk");
            let file = std::fs::File::create(&disk).unwrap();
            file.set_len(64 << 20).unwrap();
            format_disk(&disk).unwrap();
            // The compatible features in the superblock, which starts at 1024.
            let features = std::fs::read(&disk).unwrap()[1024 + 0x5c];
            assert_eq!(features & 0x4, 0x4);
        }

        #[test]
        fn containers_leave_room_for_the_machine() {
            let mb = |bytes: Option<u64>| bytes.map(|bytes| bytes.div_ceil(1 << 20));
            let gb = |size: u64| Some((size * GB) >> 20);
            assert_eq!(cache_bytes(8 * GB - 1), None);
            assert_eq!(mb(cache_bytes(8 * GB)), gb(4));
            assert_eq!(mb(cache_bytes(100 * GB)), gb(25));
            assert_eq!(mb(cache_bytes(4000 * GB)), gb(200));
            assert_eq!(machine_image_bytes(10 * GB), 4 * GB);
            assert_eq!(machine_image_bytes(160 * GB), 20 * GB);
            assert_eq!(machine_image_bytes(4000 * GB), 40 * GB);
            let memory = |memory_bytes| {
                Machine {
                    cpu_millis: 1000,
                    memory_bytes,
                }
                .container_memory()
            };
            assert_eq!(memory(GIB), GIB / 2);
            assert_eq!(memory(16 * GIB), 14 * GIB);
            assert_eq!(memory(256 * GIB), 252 * GIB);
            // As an 8 GB machine reports it.
            assert_eq!(memory(8_123_456 * 1024) % (1 << 20), 0);
        }

        #[test]
        fn a_replaced_setup_keeps_its_address_range_and_its_choice_about_routes() {
            #[cfg(feature = "installer")]
            assert_eq!(KEPT_SETTINGS, canaveral_install::KEPT_SETTINGS);
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join(KEPT_SETTINGS);
            let own = json!({"range": {"base": "10.79.0.0"}, "cpuMillis": 4000});
            let mut settings = own.clone();
            keep(&mut settings, &path).unwrap();
            assert_eq!(settings, own);
            std::fs::write(&path, r#"{"range":{"base":"10.90.0.0"}}"#).unwrap();
            keep(&mut settings, &path).unwrap();
            assert_eq!(settings["range"]["base"], "10.90.0.0");
            assert_eq!(settings["cpuMillis"], 4000);
            // An administrator who kept routes off a machine still decides.
            let mut settings = json!({"ingress": SERVES_ROUTES});
            keep(&mut settings, &path).unwrap();
            assert_eq!(settings["ingress"], true);
            std::fs::write(&path, r#"{"ingress":false}"#).unwrap();
            keep(&mut settings, &path).unwrap();
            assert_eq!(settings["ingress"], false);
            // Without them, the executor would refuse its own records.
            std::fs::write(&path, "broken").unwrap();
            assert!(keep(&mut settings, &path).is_err());
        }

        #[test]
        fn another_release_puts_its_runc_at_the_same_path() {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("bin/runc");
            // An upgrade, the same release again, and the way back.
            for release in ["old", "new", "new", "old"] {
                let set = root.path().join(release);
                std::fs::write(&set, release).unwrap();
                place(&set, &sha256(&set).unwrap(), &path).unwrap();
                assert_eq!(std::fs::read_to_string(&path).unwrap(), release);
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o755);
            }
        }

        #[test]
        fn a_volume_with_unsaved_writes_is_not_released() {
            let root = tempfile::tempdir().unwrap();
            let volumes = root.path().join("mounts");
            std::fs::create_dir(&volumes).unwrap();
            let mounts = format!(
                "1 0 8:1 / {0} rw - ext4 /dev/sda1 rw\n\
                 2 1 7:0 / {0}/service-volume-a rw - ext4 /dev/loop0 rw\n",
                volumes.display()
            );
            // The writes of a volume that is not mounted any more are gone.
            std::fs::write(volumes.join("service-volume-b.unflushed"), "").unwrap();
            nothing_held(&mounts, &volumes).unwrap();
            let hold = volumes.join("service-volume-a.unflushed");
            std::fs::write(&hold, "").unwrap();
            let error = nothing_held(&mounts, &volumes).unwrap_err().to_string();
            assert!(
                error.contains(&format!("delete {}", hold.display())),
                "{error}"
            );
            assert!(hold.exists());
        }

        #[test]
        fn paused_volumes_are_resumed_before_their_services_are_killed() {
            let volumes = Path::new("/srv/mounts");
            let root = "1 0 8:1 / /srv/mounts rw - ext4 /dev/sda1 rw\n";
            let one = "2 1 7:0 / /srv/mounts/service-volume-a rw - ext4 /dev/loop0 rw\n";
            let resumed = |mounts: &str| {
                let mut looked = Vec::new();
                resume_left(mounts, volumes, |root| {
                    looked.push(root.to_owned());
                    // It does not keep the machine from being released.
                    Err(io::Error::other("not a mount root"))
                });
                looked
            };
            assert_eq!(resumed(&format!("{root}{one}")), [volumes]);
            assert!(resumed(root).is_empty());
        }

        #[test]
        fn only_mounts_of_this_runtime_are_released() {
            let mounts = "\
                1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
                2 1 7:0 / /var/lib/canaveral-containers/data/images rw - ext4 /dev/loop0 rw\n\
                3 1 0:9 / /var/lib/canaveral-containers-of-others rw - tmpfs tmpfs rw\n\
                4 2 0:8 / /var/lib/canaveral-containers/data/images/x rw - overlay overlay rw\n\
                5 1 8:2 / /var/lib/canaveral-containers rw - ext4 /dev/sdb rw\n\
                6 5 8:3 / /var/lib/canaveral-containers/data/volumes rw - ext4 /dev/sdc rw\n\
                7 5 7:1 / /var/lib/canaveral-containers/data/mounts/v rw - ext4 /dev/loop1 rw\n\
                8 1 0:7 / /run/canaveral-containerd rw - tmpfs tmpfs rw\n\
                9 8 0:6 / /run/canaveral-containerd/state/x/rootfs rw - overlay overlay rw\n\
                10 5 8:4 / /var/lib/canaveral-containers/queue rw - ext4 /dev/sdd rw\n\
                11 10 0:4 net:[4026532335] /var/lib/canaveral-containers/queue/c/netns rw - nsfs nsfs rw\n";
            let points = own_mounts(
                mounts,
                Path::new(STATE),
                Path::new("/run/canaveral-containerd"),
            );
            // The disk of the machine below all of it stays, and so do its volumes.
            let expected = [
                "/run/canaveral-containerd/state/x/rootfs",
                "/var/lib/canaveral-containers/queue/c/netns",
                "/var/lib/canaveral-containers/data/mounts/v",
                "/var/lib/canaveral-containers/data/images/x",
                "/var/lib/canaveral-containers/data/images",
            ];
            assert_eq!(points, expected.map(PathBuf::from));
        }

        #[test]
        fn supplied_runtime_directories_are_independent_and_offline() {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            let source = RuntimeSource::Provided(root.to_owned());
            let managed = root.join("managed");
            let qemu = || source.qemu(&managed, |_| panic!("provided QEMU must never fetch"));
            assert!(source.installed_containers(&managed).unwrap().is_none());
            assert!(source.lacks_containers() && !RuntimeSource::Managed.lacks_containers());
            assert_eq!(qemu().unwrap_err().kind(), io::ErrorKind::NotFound);

            let containers = root.join("containers");
            std::fs::create_dir(&containers).unwrap();
            assert_eq!(
                source.bundle("containers").unwrap().as_ref(),
                Some(&containers)
            );
            assert!(source.installed_containers(&managed).is_err());
            assert!(source.bundle("vms").unwrap().is_none());
            let vms = root.join("vms");
            std::fs::create_dir(&vms).unwrap();
            assert_eq!(source.bundle("vms").unwrap().as_ref(), Some(&vms));
            assert_eq!(qemu().unwrap_err().kind(), io::ErrorKind::Other);
            std::fs::remove_dir(&containers).unwrap();
            assert!(source.installed_containers(&managed).unwrap().is_none());
            assert_eq!(source.bundle("vms").unwrap(), Some(vms));
            std::os::unix::fs::symlink("missing", &containers).unwrap();
            assert!(source.bundle("containers").is_err());
            assert!(!source.lacks_containers());
            assert!(!managed.exists());
        }

        #[test]
        fn a_provided_runtime_that_others_can_change_does_not_run() {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let bundle = root.join("containers");
            let program = bundle.join("bin/containerd");
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, "").unwrap();
            let mode = |path: &Path, mode| {
                std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))
                    .unwrap();
            };
            mode(&program, 0o755);
            for folder in [&root, &bundle, &bundle.join("bin")] {
                mode(folder, 0o755);
            }
            let source = RuntimeSource::Provided(root.clone());
            assert_eq!(source.bundle("containers").unwrap().as_ref(), Some(&bundle));
            // Nobody can rename it in a folder like this, and still it is refused
            // here and not only when a program starts.
            mode(&root, 0o1777);
            assert!(only_ours(&bundle, true).is_ok());
            let error = only_ours(&bundle, false).unwrap_err().to_string();
            assert!(error.contains("others can change"), "{error}");
            mode(&root, 0o755);
            for path in [&root, &bundle, &program] {
                mode(path, 0o775);
                let error = source.bundle("containers").unwrap_err().to_string();
                assert!(error.contains("others can change"), "{error}");
                assert!(!source.lacks_containers());
                mode(path, 0o755);
            }
            // A link counts like the folder that it is in.
            let links = root.join("links");
            std::fs::create_dir(&links).unwrap();
            mode(&links, 0o755);
            std::os::unix::fs::symlink("../containers", links.join("containers")).unwrap();
            std::os::unix::fs::symlink("links", root.join("chosen")).unwrap();
            let linked = RuntimeSource::Provided(root.join("chosen"));
            assert_eq!(linked.bundle("containers").unwrap().as_ref(), Some(&bundle));
            mode(&links, 0o775);
            assert!(linked.bundle("containers").is_err());
            assert!(source.bundle("containers").is_ok());
            let runc = bundle.join("bin/runc");
            std::os::unix::fs::symlink(&program, &runc).unwrap();
            assert!(source.bundle("containers").is_err());
            std::fs::remove_file(&runc).unwrap();
            // Whoever reads a pipe or socket can wait forever.
            let _socket = std::os::unix::net::UnixListener::bind(&runc).unwrap();
            mode(&runc, 0o755);
            let error = source.bundle("containers").unwrap_err().to_string();
            assert!(error.contains("is no file"), "{error}");
        }
    }
}
