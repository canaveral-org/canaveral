//! The WireGuard link a host creates for the mesh network namespace.
//!
//! WireGuard keeps a link's UDP sockets in the namespace the link was created
//! from, wherever the link itself lives. Created here, encrypted packets leave
//! like those of any host process, so the host needs no forwarding, address
//! translation or route to a peer. The mesh worker only configures the link,
//! without rights outside its own namespace.
#![allow(unsafe_code, reason = "talks to the system through its C interface")]

use super::{context, netlink, wire};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Create and mark `interface` in the network namespace at `namespace`, from
/// the caller's own. Returns whether it had to be created. A link of the same
/// owner that was created inside the namespace is replaced, because its
/// sockets cannot reach the network. Any other link is refused.
pub fn prepare_host_link(namespace: &Path, interface: &str, owner: &str) -> io::Result<bool> {
    let namespace = open_namespace(namespace)?;
    let ready = inside(&namespace, || match netlink::link(interface)? {
        None => Ok(false),
        Some(link) if unmarked(&link) => mark(interface, owner),
        Some(link) if from_host(&link) && link.owner == owner => Ok(true),
        Some(link) => {
            let index =
                wire::owned_wireguard(Some(link), interface, owner)?.ok_or_else(wire::malformed)?;
            netlink::route()?.command(wire::DEL_LINK, 0, &wire::link_request(index, None))?;
            Ok(false)
        }
    })?;
    if ready {
        return Ok(false);
    }
    context(
        netlink::route()?.command(
            wire::NEW_LINK,
            wire::CREATE_EXCLUSIVE,
            &wire::create_host_link(interface, namespace.as_raw_fd()),
        ),
        format_args!("create WireGuard interface {interface} for the mesh namespace"),
    )?;
    inside(&namespace, || mark(interface, owner))
}

/// Remove the owner's link from the namespace, also one that an interrupted
/// creation left without its mark. Returns whether it was there.
pub fn remove_host_link(namespace: &Path, interface: &str, owner: &str) -> io::Result<bool> {
    inside(&open_namespace(namespace)?, || {
        let index = match netlink::link(interface)? {
            Some(link) if unmarked(&link) => Some(link.index),
            link => wire::owned_wireguard(link, interface, owner)?,
        };
        let Some(index) = index else {
            return Ok(false);
        };
        netlink::route()?.command(wire::DEL_LINK, 0, &wire::link_request(index, None))?;
        Ok(true)
    })
}

/// The owner's mark on `interface` in the namespace, empty on a link without
/// one, or `None` without a link. The caller may be in that namespace.
pub fn host_link_mark(namespace: &Path, interface: &str) -> io::Result<Option<String>> {
    inside(&any_namespace(namespace)?.into(), || {
        Ok(netlink::link(interface)?.map(|link| link.owner))
    })
}

/// Take the owner's link down, which also drops what waits in it for a
/// handshake. The next mesh worker brings it up. Returns whether it was there.
/// The caller may be in that namespace, as what systemd runs after the worker is.
pub fn close_host_link(namespace: &Path, interface: &str, owner: &str) -> io::Result<bool> {
    inside(
        &any_namespace(namespace)?.into(),
        || match wire::owned_wireguard(netlink::link(interface)?, interface, owner)? {
            Some(index) => {
                netlink::route()?.command(
                    wire::NEW_LINK,
                    0,
                    &wire::link_request(index, Some(false)),
                )?;
                Ok(true)
            }
            None => Ok(false),
        },
    )
}

/// The index of the link the host prepared in the calling thread's namespace.
pub(super) fn prepared(interface: &str, owner: &str) -> io::Result<u32> {
    let link = netlink::link(interface)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("the host has not prepared the WireGuard interface {interface}"),
        )
    })?;
    if link.kind == "wireguard" && link.owner == owner && !from_host(&link) {
        return Err(io::Error::other(format!(
            "WireGuard interface {interface} was created inside the mesh namespace, so its socket cannot reach the network; prepare it from the host again"
        )));
    }
    wire::owned_wireguard(Some(link), interface, owner)?.ok_or_else(wire::malformed)
}

/// Refuse a link the host prepared, for a worker that forwards its packets.
/// Their socket is on the host, so the gate around the forwarded path would
/// never see them. The owner's own link is also taken down.
pub(super) fn refuse_prepared(interface: &str, owner: &str) -> io::Result<()> {
    let Some(link) = netlink::link(interface)?.filter(from_host) else {
        return Ok(());
    };
    if link.owner == owner {
        netlink::route()?.command(
            wire::NEW_LINK,
            0,
            &wire::link_request(link.index, Some(false)),
        )?;
    }
    Err(io::Error::other(format!(
        "WireGuard interface {interface} was prepared from the host; start the mesh worker with --host-socket, or remove the interface with mesh-link remove"
    )))
}

fn from_host(link: &wire::Link) -> bool {
    link.kind == "wireguard" && link.group == Some(wire::HOST_LINK_GROUP)
}

/// What a creation leaves that was interrupted before the link got its mark.
fn unmarked(link: &wire::Link) -> bool {
    from_host(link) && link.owner.is_empty() && !link.up
}

fn mark(interface: &str, owner: &str) -> io::Result<bool> {
    let link = netlink::link(interface)?.ok_or_else(wire::malformed)?;
    context(
        netlink::route()?.command(wire::NEW_LINK, 0, &wire::set_link_alias(link.index, owner)),
        format_args!("mark WireGuard interface {interface}"),
    )?;
    Ok(true)
}

pub(super) fn any_namespace(path: &Path) -> io::Result<File> {
    let file = context(
        File::open(path),
        format_args!("open mesh network namespace {}", path.display()),
    )?;
    // SAFETY: NS_GET_NSTYPE takes no argument and only reads the descriptor.
    let kind = unsafe { libc::ioctl(file.as_raw_fd(), libc::NS_GET_NSTYPE) };
    if kind == libc::CLONE_NEWNET {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a network namespace", path.display()),
        ))
    }
}

/// Open a network namespace other than the caller's own.
pub(super) fn open_namespace(path: &Path) -> io::Result<OwnedFd> {
    let file = any_namespace(path)?;
    let (own, other) = (
        std::fs::metadata("/proc/thread-self/ns/net")?,
        file.metadata()?,
    );
    if (own.dev(), own.ino()) == (other.dev(), other.ino()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the mesh needs a network namespace of its own",
        ));
    }
    Ok(file.into())
}

/// Run `work` on a thread of its own in `namespace`.
pub(super) fn inside<T: Send>(
    namespace: &OwnedFd,
    work: impl FnOnce() -> io::Result<T> + Send,
) -> io::Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                // SAFETY: setns changes only this thread, which ends with the scope.
                if unsafe { libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNET) } < 0 {
                    return context(
                        Err(io::Error::last_os_error()),
                        "enter the mesh network namespace",
                    );
                }
                work()
            })
            .join()
            .map_err(|_| io::Error::other("mesh namespace thread failed"))?
    })
}

#[cfg(all(test, feature = "linux-wire-tests"))]
mod tests;
