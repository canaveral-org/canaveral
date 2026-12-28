//! Install the pinned Firecracker release. The engine never comes from the
//! distribution or from a search path.
use super::engine_pin;
use crate::{engine_store, Architecture};
use flate2::bufread::GzDecoder;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const ARCHIVE_MAX: u64 = 64 << 20;
const PROGRAM_MAX: u64 = 32 << 20;

fn refused(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn architecture() -> io::Result<Architecture> {
    match std::env::consts::ARCH {
        "x86_64" => Ok(Architecture::X86_64),
        "aarch64" => Ok(Architecture::Aarch64),
        other => Err(refused(format!("Firecracker does not run on {other}"))),
    }
}

/// Where this version keeps the engine for this machine inside `store`.
pub fn engine_directory(store: &Path) -> io::Result<PathBuf> {
    Ok(store
        .join(engine_pin(architecture()?).version)
        .join(std::env::consts::ARCH))
}

/// Whether `store` holds exactly the pinned programs, owned by root and
/// writable by nobody else.
pub fn installed(store: &Path) -> io::Result<()> {
    let pin = engine_pin(architecture()?);
    engine_store::verify_installation(
        &engine_directory(store)?,
        &[
            ("firecracker", pin.firecracker_sha256),
            ("jailer", pin.jailer_sha256),
        ],
    )
}

/// Install Firecracker and its jailer from the release archive this version
/// pins. Nothing in the archive is unpacked before its digest matches, and
/// each program must match its own digest too. `store` belongs to root.
pub fn install(archive: impl Read, store: &Path) -> io::Result<()> {
    if installed(store).is_ok() {
        return Ok(());
    }
    let pin = engine_pin(architecture()?);
    let mut bytes = Vec::new();
    archive.take(ARCHIVE_MAX + 1).read_to_end(&mut bytes)?;
    engine_store::verify_digest(&bytes[..], pin.archive_sha256)
        .map_err(|_| refused("the archive is not the pinned Firecracker release"))?;
    let target = engine_directory(store)?;
    let version = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(version)?;
    engine_store::verify_host_directory(version)?;

    let stage = version.join(format!(".install-{}", Uuid::new_v4()));
    let result = unpack(&bytes, &stage).and_then(|()| publish(&stage, &target));
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result?;
    File::open(version)?.sync_all()?;
    installed(store)
}

fn unpack(bytes: &[u8], stage: &Path) -> io::Result<()> {
    let pin = engine_pin(architecture()?);
    fs::DirBuilder::new().mode(0o755).create(stage)?;
    let (version, arch) = (pin.version, std::env::consts::ARCH);
    let mut missing = vec![
        ("firecracker", pin.firecracker_sha256),
        ("jailer", pin.jailer_sha256),
    ];
    for entry in tar::Archive::new(GzDecoder::new(bytes)).entries()? {
        let mut entry = entry?;
        let Some(index) = missing.iter().position(|(name, _)| {
            entry.path_bytes().as_ref()
                == format!("release-{version}-{arch}/{name}-{version}-{arch}").as_bytes()
        }) else {
            continue;
        };
        let (name, digest) = missing.swap_remove(index);
        if !entry.header().entry_type().is_file() || entry.size() > PROGRAM_MAX {
            return Err(refused(format!("{name} is not a regular program file")));
        }
        let path = stage.join(name);
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        io::copy(&mut entry, &mut output)?;
        engine_store::verify_digest(File::open(&path)?, digest)
            .map_err(|_| refused(format!("{name} does not match its pinned digest")))?;
        output.set_permissions(fs::Permissions::from_mode(0o555))?;
        output.sync_all()?;
    }
    if let Some((name, _)) = missing.first() {
        return Err(refused(format!("the archive has no {name}")));
    }
    fs::set_permissions(stage, fs::Permissions::from_mode(0o755))?;
    File::open(stage)?.sync_all()
}

/// Replace whatever is at `target`. It failed the check above, so no launch
/// accepts it. A running microVM keeps its own copy of the engine.
fn publish(stage: &Path, target: &Path) -> io::Result<()> {
    if fs::symlink_metadata(target).is_ok() {
        let old = stage.with_extension("old");
        fs::rename(target, &old)?;
        if fs::symlink_metadata(&old)?.is_dir() {
            fs::remove_dir_all(&old)?;
        } else {
            fs::remove_file(&old)?;
        }
    }
    fs::rename(stage, target)
}
