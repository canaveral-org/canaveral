//! What root gives a Linux host once per boot, so that its mesh worker and
//! its project networks need no root and nothing written by hand.
use crate::Failure;
#[cfg(target_os = "linux")]
use crate::node_enrolment::mesh::link_owner;
use clap::{Args, ValueEnum};
use std::path::PathBuf;

const NAMESPACE: &str = "/run/netns/canaveral";
const LISTEN_PORT: u16 = 51820;

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    /// Say what this machine lacks, and change nothing.
    Check,
    Prepare,
    /// Take the link down once the mesh worker has stopped.
    Close,
    Remove,
}

/// The network namespace for the mesh and project networks, with its BPF
/// file system and WireGuard link. Run `prepare` as root after each boot; it
/// changes nothing that is already there. `remove` leaves nothing behind.
#[derive(Args)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux uses it")
)]
pub(crate) struct HostNetwork {
    action: Action,
    #[arg(long, default_value = NAMESPACE)]
    namespace: PathBuf,
    /// Directory for the mesh worker's BPF file system.
    #[arg(long, default_value = "/run/canaveral-network")]
    runtime_dir: PathBuf,
    #[arg(long, env = "CANAVERAL_CORE_STATE_DIR")]
    state_dir: PathBuf,
    /// The account of the daemon and its mesh worker.
    #[arg(long)]
    daemon_account: String,
    #[arg(long, default_value = "cnvwg0")]
    interface: String,
    #[arg(long, default_value_t = LISTEN_PORT)]
    listen_port: u16,
}

#[cfg(not(target_os = "linux"))]
impl HostNetwork {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        Err(Failure::Local("project networks require a Linux host"))
    }
}

#[cfg(target_os = "linux")]
impl HostNetwork {
    pub(crate) fn run(self) -> Result<serde_json::Value, Failure> {
        use canaveral_mesh::linux::{
            close_host_link, host_link_mark, lock_namespaces, namespace_exists, prepare_host_link,
            prepare_namespace, remove_host_link, remove_namespace,
        };
        let failed = |error: std::io::Error| Failure::Startup(format!("host network: {error}"));
        let pins = self.runtime_dir.join("bpf");
        let _alone = match self.action {
            // Nothing may keep a link up whose worker has stopped, and any local
            // user can hold the lock. Taking it down twice does no harm.
            Action::Check | Action::Close => None,
            _ => Some(lock_namespaces(&self.namespace).map_err(failed)?),
        };
        let there = namespace_exists(&self.namespace).map_err(failed)?;
        let mark = if there {
            host_link_mark(&self.namespace, &self.interface).map_err(failed)?
        } else {
            None
        };
        let owner = || {
            let account = nix::unistd::User::from_name(&self.daemon_account)
                .ok()
                .flatten()
                .ok_or(Failure::Local("the daemon account does not exist"))?;
            let owner = link_owner(&self.state_dir, account.uid.as_raw())?;
            if mark
                .as_ref()
                .is_some_and(|mark| !mark.is_empty() && *mark != owner)
            {
                return Err(Failure::Startup(format!(
                    "host network: the link {} in {} belongs to another enrolment of this machine. \
                     Restart the machine to remove it.",
                    self.interface,
                    self.namespace.display()
                )));
            }
            Ok::<_, Failure>((account, owner))
        };
        match self.action {
            Action::Check => {
                check(self.listen_port, mark.is_some())?;
                Ok(serde_json::json!({"ready": true}))
            }
            Action::Prepare => {
                let (account, owner) = owner()?;
                if !there {
                    check(self.listen_port, false)?;
                }
                let created = prepare_namespace(&self.namespace).map_err(failed)?;
                bpf::mount(&pins, &account).map_err(failed)?;
                prepare_host_link(&self.namespace, &self.interface, &owner).map_err(failed)?;
                Ok(serde_json::json!({"namespace": self.namespace, "created": created}))
            }
            Action::Close => {
                let closed = mark.is_some()
                    && close_host_link(&self.namespace, &self.interface, &owner()?.1)
                        .map_err(failed)?;
                Ok(serde_json::json!({"interface": self.interface, "closed": closed}))
            }
            Action::Remove => {
                // The link goes first: a process that is still in the
                // namespace would otherwise keep it and its port, without
                // the gate. A host that never joined has no link.
                if mark.is_some() {
                    remove_host_link(&self.namespace, &self.interface, &owner()?.1)
                        .map_err(failed)?;
                }
                bpf::unmount(&pins).map_err(failed)?;
                let removed = remove_namespace(&self.namespace).map_err(failed)?;
                Ok(serde_json::json!({"namespace": self.namespace, "removed": removed}))
            }
        }
    }
}

/// Refuse a machine that cannot carry project networks. One that has the
/// network already can.
#[cfg(feature = "installer")]
pub(crate) fn suitable() -> Result<(), Failure> {
    #[cfg(target_os = "linux")]
    if !std::path::Path::new(NAMESPACE).exists() {
        check(LISTEN_PORT, false)?;
    }
    Ok(())
}

/// Every reason this machine cannot carry project networks, at once.
/// Once `linked`, this host's own link holds the port.
#[cfg(target_os = "linux")]
fn check(port: u16, linked: bool) -> Result<(), Failure> {
    let mut problems = canaveral_mesh::linux::missing_kernel_features()
        .map_err(|error| Failure::Startup(format!("host network: {error}")))?;
    let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    problems.extend(overlapping_networks(&routes).into_iter().map(|(name, network)| {
        let pool = canaveral_network::PROJECT_ROUTING_POOL;
        format!(
            "This machine's network {network} on {name} overlaps {}/{}, which Canaveral gives to projects.",
            pool.base, pool.prefix
        )
    }));
    if let Some(error) = free_port(port).err().filter(|_| !linked) {
        problems.push(format!(
            "UDP port {port} is not free for the mesh: {error}. Stop what uses it."
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failure::Startup(format!(
            "this machine cannot carry project networks:\n{}",
            problems.join("\n")
        )))
    }
}

/// WireGuard listens on both families, on one of them where the other is off.
#[cfg(target_os = "linux")]
fn free_port(port: u16) -> std::io::Result<()> {
    use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
    match UdpSocket::bind((Ipv6Addr::UNSPECIFIED, port)) {
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => Err(error),
        _ => Ok(()),
    }
}

/// The directly connected networks in `/proc/net/route` that share addresses
/// with the project pool. A wider route through a gateway is no conflict: it
/// never applies inside the mesh namespace.
#[cfg(target_os = "linux")]
fn overlapping_networks(routes: &str) -> Vec<(String, String)> {
    let pool = canaveral_network::PROJECT_ROUTING_POOL;
    routes
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // The kernel prints each address as one number in memory order.
            let address = |field: usize| {
                u32::from_str_radix(fields.get(field)?, 16)
                    .ok()
                    .map(|value| std::net::Ipv4Addr::from(value.to_ne_bytes()))
            };
            let (network, gateway, mask) = (address(1)?, address(2)?, address(7)?);
            let network = canaveral_network::Subnet {
                base: network,
                prefix: u32::from(mask).leading_ones() as u8,
            };
            (gateway.is_unspecified()
                && network.prefix > 0
                && (pool.contains(network.base) || network.contains(pool.base)))
            .then(|| {
                (
                    fields[0].to_owned(),
                    format!("{}/{}", network.base, network.prefix),
                )
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
mod bpf {
    //! The BPF file system that keeps the mesh gate closed while its worker
    //! is away. Only the worker's account can enter it.
    use nix::unistd::User;
    use rustix::mount::{MountFlags, UnmountFlags};
    use std::io;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    const MAGIC: i64 = 0xcafe_4a11;

    fn mounted(path: &Path) -> io::Result<bool> {
        match rustix::fs::statfs(path) {
            Ok(stat) => Ok(stat.f_type == MAGIC),
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn mount(path: &Path, account: &User) -> io::Result<()> {
        if !mounted(path)? {
            if let Some(parent) = path.parent().filter(|parent| !parent.is_dir()) {
                std::fs::create_dir(parent)?;
                // Whatever the caller's umask, the worker passes through it.
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))?;
            }
            match std::fs::create_dir(path) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
            rustix::mount::mount(
                "bpf",
                path,
                "bpf",
                MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
                c"mode=0700",
            )?;
        }
        let (user, group) = (account.uid.as_raw(), account.gid.as_raw());
        std::os::unix::fs::chown(path, Some(user), Some(group))
    }

    pub(super) fn unmount(path: &Path) -> io::Result<()> {
        if mounted(path)? {
            rustix::mount::unmount(path, UnmountFlags::DETACH | UnmountFlags::NOFOLLOW)?;
        }
        match std::fs::remove_dir(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn only_a_connected_network_inside_the_pool_conflicts() {
        let row = |name: &str, network: [u8; 4], gateway: [u8; 4], mask: [u8; 4]| {
            let hex = |bytes| format!("{:08X}", u32::from_ne_bytes(bytes));
            format!(
                "{name}\t{}\t{}\t0001\t0\t0\t0\t{}\t0\t0\t0\n",
                hex(network),
                hex(gateway),
                hex(mask)
            )
        };
        let routes = [
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n"
                .to_owned(),
            row("lan0", [0; 4], [192, 0, 2, 1], [0; 4]),
            row("lan0", [192, 0, 2, 0], [0; 4], [255, 255, 255, 0]),
            row("vpn0", [10, 0, 0, 0], [192, 0, 2, 9], [255, 0, 0, 0]),
            row("lan1", [10, 0, 0, 0], [0; 4], [255, 0, 0, 0]),
            row("lan2", [10, 130, 4, 0], [0; 4], [255, 255, 255, 0]),
            row("lan3", [10, 144, 0, 0], [0; 4], [255, 255, 0, 0]),
        ]
        .concat();
        let found = |name: &str, network: &str| (name.to_owned(), network.to_owned());
        assert_eq!(
            overlapping_networks(&routes),
            [found("lan1", "10.0.0.0/8"), found("lan2", "10.130.4.0/24")]
        );
        assert!(overlapping_networks("").is_empty());
    }

    #[test]
    fn a_port_in_use_is_not_free() {
        let taken = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        assert!(free_port(port).is_err());
        drop(taken);
        assert!(free_port(port).is_ok());
    }
}
