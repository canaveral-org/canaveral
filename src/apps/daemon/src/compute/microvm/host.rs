//! What a Linux host needs before it runs microVMs: the engine this version
//! pins, and the images an administrator put there.

use super::{InstallationImage, LeaseError, LinuxMicroVm};
use crate::compute::ResolvedBoot;
use canaveral_domain::{NodeActor, ProjectScope};
use canaveral_image_cache::{
    Cancellation,
    download::{self, Checksum, Downloader, Request},
};
use canaveral_vm::{Architecture, Boot, BootDisk, Limits, firecracker};
use serde::Deserialize;
use std::{
    fs::{self, File},
    io,
    ops::RangeInclusive,
    path::{Path, PathBuf},
};
use tokio::sync::watch;
use uuid::Uuid;

const MAX_ARCHIVE_BYTES: u64 = 64 << 20;
/// Room left on the disk for everything else this host does.
const KEEP_FREE_BYTES: u64 = 256 << 20;

pub struct Host {
    pub installation: Uuid,
    /// Private directory for the engine, the leases and their disks.
    pub root: PathBuf,
    pub cgroup: PathBuf,
    /// The largest microVM this host starts.
    pub vcpus: u16,
    pub memory_mib: u64,
    /// Each microVM gets a user and group of its own from this range.
    pub users: RangeInclusive<u32>,
}

#[derive(Debug)]
pub enum HostError {
    ArchitectureUnsupported,
    ArchiveMissing,
    CgroupUnavailable,
    DownloadFailed,
    EngineUnverified,
    ImageUnverified,
    Engine(LeaseError),
}

impl From<io::Error> for HostError {
    fn from(error: io::Error) -> Self {
        Self::Engine(error.into())
    }
}

impl HostError {
    /// The name of this condition in the log.
    pub fn condition(&self) -> &'static str {
        match self {
            Self::ArchitectureUnsupported => "microvm_host_architecture_unsupported",
            Self::ArchiveMissing => "microvm_host_archive_missing",
            Self::CgroupUnavailable => "microvm_host_cgroup_unavailable",
            Self::DownloadFailed => "microvm_host_engine_download_failed",
            Self::EngineUnverified => "microvm_host_engine_unverified",
            Self::ImageUnverified => "microvm_host_image_unverified",
            Self::Engine(_) => "microvm_host_engine_unavailable",
        }
    }
}

/// `image.json` in an image directory.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    architecture: String,
    kernel: Artifact,
    disk: Artifact,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    path: String,
    sha256: String,
}

impl Artifact {
    /// The file and its digest, once its content has that digest.
    fn verified(&self, directory: &Path) -> Option<(PathBuf, [u8; 32])> {
        let name = Path::new(&self.path);
        if name.components().count() != 1 || name.file_name() != Some(name.as_os_str()) {
            return None;
        }
        let path = directory.join(name);
        firecracker::verify_engine(File::open(&path).ok()?, &self.sha256).ok()?;
        let mut digest = [0; 32];
        let (pairs, _) = self.sha256.as_bytes().as_chunks::<2>();
        for (byte, pair) in digest.iter_mut().zip(pairs) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some((path, digest))
    }
}

fn architecture(name: &str) -> Option<Architecture> {
    match name {
        "x86_64" => Some(Architecture::X86_64),
        "aarch64" => Some(Architecture::Aarch64),
        _ => None,
    }
}

/// An image from the output of `tools/build/microvm-image/build.sh`.
pub fn image(
    project: ProjectScope,
    name: String,
    directory: &Path,
) -> Result<InstallationImage, HostError> {
    let read = || {
        let manifest = fs::read(directory.join("image.json")).ok()?;
        let manifest: Manifest = serde_json::from_slice(&manifest).ok()?;
        let architecture = architecture(&manifest.architecture)?;
        let (kernel, _) = manifest.kernel.verified(directory)?;
        let (base, sha256) = manifest.disk.verified(directory)?;
        Some(InstallationImage {
            project,
            name,
            architecture,
            media: ResolvedBoot {
                disk: BootDisk { base, sha256 },
                boot: Boot::Kernel {
                    kernel,
                    initrd: None,
                    command_line: String::new(),
                },
            },
        })
    };
    read().ok_or(HostError::ImageUnverified)
}

impl Host {
    /// Install the engine this version pins, from a local copy of its release
    /// archive or from its publisher. Returns false when it is there already.
    pub async fn install_engine(&self, archive: Option<&Path>) -> Result<bool, HostError> {
        let store = self.engine_store();
        let architecture =
            architecture(std::env::consts::ARCH).ok_or(HostError::ArchitectureUnsupported)?;
        let pin = firecracker::engine_pin(architecture);
        let failed = |_| HostError::DownloadFailed;
        let checksum: Checksum = format!("sha256:{}", pin.archive_sha256)
            .parse()
            .map_err(failed)?;
        // An earlier run may have stopped between installing and clearing up.
        if firecracker::installed(&store).is_ok() {
            download::discard(&self.root, checksum).map_err(failed)?;
            return Ok(false);
        }
        let install = |archive| {
            firecracker::install(archive, &store).map_err(|_| HostError::EngineUnverified)
        };
        if let Some(path) = archive {
            install(File::open(path).map_err(|_| HostError::ArchiveMissing)?)?;
            return Ok(true);
        }
        let request = Request {
            url: pin.archive.into(),
            checksum,
            size: None,
            max_bytes: MAX_ARCHIVE_BYTES,
            keep_free: KEEP_FREE_BYTES,
            bearer_token: None,
        };
        let downloaded = Downloader::new()
            .map_err(failed)?
            .fetch(
                &request,
                &self.root,
                &watch::Sender::default(),
                &Cancellation::default(),
            )
            .await
            .map_err(failed)?;
        install(downloaded.file)?;
        // Only the installed programs are needed from here on.
        download::discard(&self.root, checksum).map_err(failed)?;
        Ok(true)
    }

    /// Take over the leases of this host. Its engine must be installed.
    pub fn open(
        &self,
        node: NodeActor,
        images: Vec<InstallationImage>,
    ) -> Result<LinuxMicroVm, HostError> {
        match fs::create_dir(&self.cgroup) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                return Err(HostError::CgroupUnavailable);
            }
            _ => {}
        }
        LinuxMicroVm::firecracker(
            self.root.join("leases"),
            node,
            images,
            firecracker::Config {
                installation: self.installation,
                root: self.root.join("machines"),
                engine_store: self.engine_store(),
                helper: std::env::current_exe()?,
                cgroup_subtree: self.cgroup.clone(),
                limits: Limits {
                    vcpus: self.vcpus,
                    memory_mib: self.memory_mib,
                },
                jail_ids: self.users.clone(),
            },
        )
        .map_err(HostError::Engine)
    }

    fn engine_store(&self) -> PathBuf {
        self.root.join("engine")
    }
}
