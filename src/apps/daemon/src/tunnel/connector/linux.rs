use super::*;
use canaveral_container::fetch_pinned;
use nix::unistd::{Group, User};
use rustix::{
    fs::{FlockOperation, flock},
    process::{Gid, Uid},
};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::Arc,
};

const ROOT: &str = "/run/canaveral-tunnel";
const PROGRAMS: &str = "/var/lib/canaveral-tunnel";
const ACCOUNT: &str = "canaveral-tunnel";
const TMPFILES: &str = "/etc/tmpfiles.d/canaveral-tunnel.conf";
const UNIT: &str = "canaveral-tunnel.service";
const PARENT: &str = "canaveral-executor.service";
const VERSION: &str = "2026.12.2";
// https://github.com/cloudflare/cloudflared/releases/tag/2026.12.2
const AMD64: (&str, u64, &str) = (
    "amd64",
    40_733_367,
    "758796d8fdea3c095a6899865e50a7a80b99d12d63a6e0e881ac14dcb1da51c2",
);
const ARM64: (&str, u64, &str) = (
    "arm64",
    38_129_246,
    "4dcab96c353485a9b7f3919c2762f2875560553469460c821a696b6f16e2d947",
);

fn pin() -> io::Result<(&'static str, u64, &'static str)> {
    match std::env::consts::ARCH {
        "x86_64" => Ok(AMD64),
        "aarch64" => Ok(ARM64),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

fn program() -> PathBuf {
    Path::new(PROGRAMS).join(format!("cloudflared-{VERSION}"))
}

fn verified(path: &Path, bytes: u64, sha: &str) -> io::Result<()> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let stat = file.metadata()?;
    if !stat.is_file() || stat.uid() != 0 || stat.mode() & 0o777 != 0o755 || stat.len() != bytes {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut file = file.take(bytes + 1);
    let mut buffer = [0; 16 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    let actual = digest
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual != sha {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

/// Install the pinned system program, dedicated account and origin directory.
/// Run from the privileged host service, away from the forwarding reactor.
pub fn install(ingress_uid: u32) -> io::Result<()> {
    if !rustix::process::geteuid().is_root() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if User::from_name(ACCOUNT)?.is_none() {
        let created = std::process::Command::new("/usr/bin/systemd-sysusers")
            .args([
                "--inline",
                "u canaveral-tunnel - \"Canaveral tunnel connector\" /nonexistent",
            ])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !created.success() {
            return Err(io::Error::other(
                "Could not provision the Canaveral tunnel system account.",
            ));
        }
    }
    layout(ingress_uid)?;
    let path = Path::new(TMPFILES);
    let mut setup = tempfile::NamedTempFile::new_in(path.parent().expect("tmpfiles parent"))?;
    setup.write_all(origin_tmpfiles(ingress_uid).as_bytes())?;
    setup
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    setup.as_file().sync_all()?;
    setup.persist(path)?;
    File::open(path.parent().expect("tmpfiles parent"))?.sync_all()?;
    let (arch, bytes, sha) = pin()?;
    let program = program();
    if verified(&program, bytes, sha).is_ok() {
        return Ok(());
    }
    let url = format!(
        "https://github.com/cloudflare/cloudflared/releases/download/{VERSION}/cloudflared-linux-{arch}"
    );
    let data = fetch_pinned(&[url], bytes, sha)?;
    let mut staging = tempfile::NamedTempFile::new_in(PROGRAMS)?;
    staging.write_all(&data)?;
    staging
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o755))?;
    staging.as_file().sync_all()?;
    staging.persist(&program)?;
    verified(&program, bytes, sha)
}

fn origin_tmpfiles(ingress_uid: u32) -> String {
    format!("d {ROOT} 0755 root root -\nd {ROOT}/origin 2710 {ingress_uid} {ACCOUNT} -\n")
}

fn layout(ingress_uid: u32) -> io::Result<()> {
    let user = account()?;
    directory(Path::new(PROGRAMS), Uid::ROOT, Gid::ROOT, 0o755)?;
    directory(Path::new(ROOT), Uid::ROOT, Gid::ROOT, 0o755)?;
    directory(
        &Path::new(ROOT).join("origin"),
        Uid::from_raw(ingress_uid),
        Gid::from_raw(user.gid.as_raw()),
        0o2710,
    )
}

/// Recreate the volatile private directories at each executor startup.
pub fn prepare_local(ingress_uid: u32) -> io::Result<()> {
    let (_, bytes, sha) = pin()?;
    verified(&program(), bytes, sha)?;
    layout(ingress_uid)
}

fn account() -> io::Result<User> {
    if !rustix::process::geteuid().is_root() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let Some(user) = User::from_name(ACCOUNT)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Install the dedicated canaveral-tunnel system account.",
        ));
    };
    if user.uid.is_root()
        || user.gid.as_raw() == 0
        || !Group::from_name(ACCOUNT)?.is_some_and(|group| group.gid == user.gid)
        || user
            .shell
            .file_name()
            .is_none_or(|shell| shell != "nologin")
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The canaveral-tunnel account must have a private group and a disabled login shell.",
        ));
    }
    Ok(user)
}

#[derive(Clone)]
pub(super) struct Service {
    _lock: Arc<File>,
}

impl Driver {
    pub(super) fn open() -> io::Result<Self> {
        let user = account()?;
        let (_, bytes, sha) = pin()?;
        directory(Path::new(PROGRAMS), Uid::ROOT, Gid::ROOT, 0o755)?;
        verified(&program(), bytes, sha)?;
        let directory_path = PathBuf::from(ROOT);
        directory(&directory_path, Uid::ROOT, Gid::ROOT, 0o755)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(directory_path.join("lock"))?;
        flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
        Ok(Self {
            directory: directory_path,
            metrics: SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 19711),
            uid: Uid::from_raw(user.uid.as_raw()),
            service: Some(Service {
                _lock: Arc::new(lock),
            }),
            #[cfg(test)]
            fixture: None,
            #[cfg(test)]
            stopped_units: None,
        })
    }
}

impl Service {
    pub(super) fn command(&self) -> Command {
        let mut command = Command::new("/usr/bin/systemd-run");
        command.args([
            "--quiet",
            "--wait",
            "--collect",
            "--service-type=exec",
            "--unit",
            UNIT,
        ]);
        for property in [
            format!("User={ACCOUNT}"),
            format!("Group={ACCOUNT}"),
            format!("BindsTo={PARENT}"),
            format!("After={PARENT}"),
        ] {
            command.arg("--property").arg(property);
        }
        for property in [
            "NoNewPrivileges=yes",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "PrivateTmp=yes",
            "PrivateDevices=yes",
            "ProtectKernelTunables=yes",
            "ProtectKernelModules=yes",
            "ProtectControlGroups=yes",
            "RestrictSUIDSGID=yes",
            "RestrictNamespaces=yes",
            "LimitCORE=0",
            "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
            "CapabilityBoundingSet=",
            "StandardOutput=null",
            "StandardError=null",
            "KillMode=control-group",
            "TimeoutStopSec=3s",
            "TasksMax=64",
            "MemoryMax=512M",
            "UMask=0077",
            "InaccessiblePaths=-/etc/cloudflared -/usr/local/etc/cloudflared",
            "UnsetEnvironment=TUNNEL_TOKEN TUNNEL_TOKEN_FILE",
        ] {
            command.arg("--property").arg(property);
        }
        command.arg("--").arg(program());
        command
    }

    pub(super) async fn stop(&self) -> io::Result<()> {
        let status = Command::new("/usr/bin/systemctl")
            .args(["stop", UNIT])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        if status.success() {
            return Ok(());
        }
        let output = Command::new("/usr/bin/systemctl")
            .args(["show", "--property=LoadState", "--value", UNIT])
            .env_clear()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        if output.status.success() && output.stdout == b"not-found\n" {
            return Ok(());
        }
        Err(io::Error::other(
            "Could not stop the Canaveral tunnel system service.",
        ))
    }
}

#[cfg(test)]
mod tmpfiles_tests {
    use super::*;

    #[test]
    fn boot_creates_the_private_origin_directory_with_its_connector_group() {
        assert_eq!(
            origin_tmpfiles(1234),
            "d /run/canaveral-tunnel 0755 root root -\nd /run/canaveral-tunnel/origin 2710 1234 canaveral-tunnel -\n",
        );
    }
}
