//! The network namespace a host keeps for its mesh and project containers.
#![allow(unsafe_code, reason = "talks to the system through its C interface")]

use super::host_link::{any_namespace, inside, open_namespace};
use super::{context, gate::KernelGate, netlink, wire};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Project traffic is forwarded between bridges and the mesh, arrives on
/// another link than its answer leaves by, and is filtered by Canaveral's own
/// rules only. The last file exists only where something loaded the module.
const SETTINGS: [(&str, &str); 4] = [
    ("/proc/sys/net/ipv4/ip_forward", "1"),
    ("/proc/sys/net/ipv4/conf/all/rp_filter", "0"),
    ("/proc/sys/net/ipv4/conf/default/rp_filter", "0"),
    (BRIDGE_FILTER, "0"),
];
const BRIDGE_FILTER: &str = "/proc/sys/net/bridge/bridge-nf-call-iptables";

/// Wait until no other setup works in the directory of `path`, and keep it so
/// while the result lives. `ip netns` takes the same lock.
pub fn lock_namespaces(path: &Path) -> io::Result<std::fs::File> {
    let directory = path.parent().ok_or_else(wire::malformed)?;
    match std::fs::create_dir(directory) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
        Ok(()) => {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    let lock = std::fs::File::open(directory)?;
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    while let Err(error) = lock.try_lock() {
        match error {
            std::fs::TryLockError::Error(error) => return Err(error),
            std::fs::TryLockError::WouldBlock if std::time::Instant::now() >= deadline => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("another program keeps {} locked", directory.display()),
                ));
            }
            std::fs::TryLockError::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Ok(lock)
}

/// Any local user can take the lock, so nothing waits for it without end.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Create the namespace at `path` unless it is there, and set it up. Returns
/// whether it had to be created. Hold [`lock_namespaces`].
pub fn prepare_namespace(path: &Path) -> io::Result<bool> {
    if namespace_exists(path)? {
        inside(&open_namespace(path)?, configure)?;
        return Ok(false);
    }
    // An interrupted creation leaves an empty file.
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o444)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    apart(|| {
        configure()?;
        mount_own_namespace(path)
    })?;
    Ok(true)
}

/// Turn the filter on bridged packets off again. A program that loads the
/// module later, such as Docker, turns it on in every namespace. Returns
/// whether it was on.
pub fn restore_bridge_filter(path: &Path) -> io::Result<bool> {
    inside(&open_namespace(path)?, || {
        match std::fs::read_to_string(BRIDGE_FILTER) {
            Ok(value) if value.trim() != "0" => {
                std::fs::write(BRIDGE_FILTER, "0")?;
                Ok(true)
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(false),
        }
    })
}

/// Remove the namespace at `path`. What still runs in it keeps it alive.
pub fn remove_namespace(path: &Path) -> io::Result<bool> {
    let there = namespace_exists(path)?;
    if there {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the path is a valid C string and umount2 keeps no pointer.
        if unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) } < 0 {
            return context(Err(io::Error::last_os_error()), "remove the mesh namespace");
        }
    }
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(there),
    }
}

/// What this kernel lacks for the mesh and project networks, one sentence
/// each. Everything is tried in a namespace that ends with the call.
pub fn missing_kernel_features() -> io::Result<Vec<String>> {
    apart(|| {
        let mut missing = Vec::new();
        for (kind, name) in [
            ("wireguard", "WireGuard"),
            ("bridge", "network bridges"),
            ("veth", "virtual network pairs (veth)"),
        ] {
            if let Err(error) = netlink::route()?.command(
                wire::NEW_LINK,
                wire::CREATE_EXCLUSIVE,
                &wire::create_kind(&format!("probe-{kind}"), kind),
            ) {
                missing.push(format!("This kernel does not offer {name}: {error}."));
            }
        }
        // Loopback is in every namespace and has index 1.
        if let Err(error) = KernelGate::probe(1) {
            missing.push(format!(
                "This kernel cannot run the mesh's packet gate, which needs Linux 6.6 or later: {error}."
            ));
        }
        Ok(missing)
    })
}

/// Whether a namespace is mounted at `path`. An empty file of the directory
/// itself is what an interrupted creation leaves. Anything else is refused.
pub fn namespace_exists(path: &Path) -> io::Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        metadata => metadata?,
    };
    let directory = std::fs::metadata(path.parent().ok_or_else(wire::malformed)?)?;
    if metadata.is_file() && metadata.len() == 0 && metadata.dev() == directory.dev() {
        return Ok(false);
    }
    any_namespace(path).map(|_| true)
}

fn configure() -> io::Result<()> {
    for (setting, value) in SETTINGS {
        match std::fs::write(setting, value) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            result => context(result, format_args!("set {setting}"))?,
        }
    }
    let loopback = netlink::link("lo")?.ok_or_else(wire::malformed)?;
    netlink::route()?.command(
        wire::NEW_LINK,
        0,
        &wire::link_request(loopback.index, Some(true)),
    )
}

fn mount_own_namespace(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid C strings, a bind mount reads neither the
    // type nor the data, and mount keeps no pointer.
    let mounted = unsafe {
        libc::mount(
            c"/proc/thread-self/ns/net".as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    };
    if mounted < 0 {
        return context(Err(io::Error::last_os_error()), "keep the mesh namespace");
    }
    Ok(())
}

/// Run `work` on a thread in a network namespace of its own.
fn apart<T: Send>(work: impl FnOnce() -> io::Result<T> + Send) -> io::Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: unshare changes only this thread, which ends with the scope.
                if unsafe { libc::unshare(libc::CLONE_NEWNET) } < 0 {
                    return context(
                        Err(io::Error::last_os_error()),
                        "create a network namespace",
                    );
                }
                work()
            })
            .join()
            .map_err(|_| io::Error::other("network namespace thread failed"))?
    })
}
