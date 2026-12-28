use super::{interface_totals, NetworkTotals};
use crate::Execution;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// The most bytes read from one kernel file.
const FILE_BYTES: u64 = 64 * 1024;

/// Totals since the replica started, and its memory now. A value that could
/// not be read is absent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReplicaUsage {
    pub cpu_micros: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub network: Option<NetworkTotals>,
}

/// Reads the replicas of one runtime.
#[derive(Clone)]
pub struct UsageReader {
    /// The delegated cgroup that holds one group per replica.
    parent: PathBuf,
    proc: PathBuf,
    root: Uuid,
}

impl UsageReader {
    #[cfg(target_os = "linux")]
    pub(crate) fn new(parent: PathBuf, root: Uuid) -> Self {
        Self {
            parent,
            proc: "/proc".into(),
            root,
        }
    }

    pub fn read(&self, execution: Execution) -> ReplicaUsage {
        let name = execution.group(self.root);
        let group = self.parent.join(&name);
        ReplicaUsage {
            cpu_micros: read(&group.join("cpu.stat")).and_then(|text| field(&text, "usage_usec")),
            memory_bytes: memory(&group),
            network: self.network(&group, &name),
        }
    }

    /// The traffic of the replica's own network namespace. Its containers
    /// share it, so any live process of the replica shows it.
    fn network(&self, group: &Path, name: &str) -> Option<NetworkTotals> {
        let host = fs::metadata(self.proc.join("self/ns/net")).ok()?;
        for member in fs::read_dir(group).ok()?.flatten() {
            let Some(processes) = read(&member.path().join("cgroup.procs")) else {
                continue;
            };
            let Some(pid) = processes
                .lines()
                .next()
                .and_then(|pid| pid.parse::<u32>().ok())
            else {
                continue;
            };
            let process = self.proc.join(pid.to_string());
            let own = fs::metadata(process.join("ns/net")).ok();
            let text = read(&process.join("net/dev"));
            // The process can end and its number can be reused between the
            // reads. Only one that is still in the replica counts.
            let kept = read(&process.join("cgroup"))
                .is_some_and(|text| text.trim_end().split('/').any(|part| part == name));
            let (Some(own), Some(text), true) = (own, text, kept) else {
                continue;
            };
            // The host's own traffic is not the replica's.
            if (own.dev(), own.ino()) == (host.dev(), host.ino()) {
                return None;
            }
            return interface_totals(&text, |interface| interface != "lo");
        }
        None
    }
}

fn read(path: &Path) -> Option<String> {
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(FILE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok())?
    })
}

/// Memory without the file cache that the kernel drops first.
fn memory(group: &Path) -> Option<u64> {
    let current: u64 = read(&group.join("memory.current"))?.trim().parse().ok()?;
    let idle_cache =
        read(&group.join("memory.stat")).and_then(|text| field(&text, "inactive_file"))?;
    Some(current.saturating_sub(idle_cache))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICES: &str = "Inter-|   Receive  |  Transmit\n face |bytes packets\n    lo: 9 1 0 0 0 0 0 0 9 1 0 0 0 0 0 0\n  eth0: 700 5 0 0 0 0 0 0 300 4 0 0 0 0 0 0\n";

    #[test]
    fn reads_a_replica_and_never_reports_a_missing_value_as_zero() {
        let directory = tempfile::tempdir().unwrap();
        let execution = Execution {
            organisation: Uuid::from_u128(1).try_into().unwrap(),
            workload: Uuid::from_u128(2).try_into().unwrap(),
            generation: 1.try_into().unwrap(),
            slot: 0,
            node_incarnation: 1.try_into().unwrap(),
            permit: Uuid::from_u128(3).try_into().unwrap(),
        };
        let root = Uuid::from_u128(7);
        let reader = UsageReader {
            parent: directory.path().join("cgroup"),
            proc: directory.path().join("proc"),
            root,
        };
        assert_eq!(reader.read(execution), ReplicaUsage::default());

        let name = execution.group(root);
        let group = reader.parent.join(&name);
        let process = reader.proc.join("41");
        for path in [
            group.join("cvl-a"),
            process.join("ns"),
            process.join("net"),
            reader.proc.join("self/ns"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let write = |path: PathBuf, text: &str| fs::write(path, text).unwrap();
        write(group.join("cpu.stat"), "usage_usec 5000\nuser_usec 1\n");
        write(group.join("memory.current"), "1000\n");
        write(reader.proc.join("self/ns/net"), "");
        write(process.join("ns/net"), "");
        write(process.join("net/dev"), DEVICES);
        write(process.join("cgroup"), "0::/other\n");
        write(group.join("cvl-a/cgroup.procs"), "41\n42\n");
        // Without its cache figure memory is unknown, and a process outside
        // the replica says nothing about it.
        assert_eq!(
            reader.read(execution),
            ReplicaUsage {
                cpu_micros: Some(5000),
                ..ReplicaUsage::default()
            }
        );

        write(group.join("memory.stat"), "anon 1\ninactive_file 400\n");
        write(
            process.join("cgroup"),
            &format!("0::/canaveral-x/{name}/cvl-a\n"),
        );
        assert_eq!(
            reader.read(execution),
            ReplicaUsage {
                cpu_micros: Some(5000),
                memory_bytes: Some(600),
                network: Some(NetworkTotals {
                    received_bytes: 700,
                    sent_bytes: 300,
                }),
            }
        );

        // A process in the host's network would show the host's traffic.
        fs::remove_file(process.join("ns/net")).unwrap();
        fs::hard_link(reader.proc.join("self/ns/net"), process.join("ns/net")).unwrap();
        assert_eq!(reader.read(execution).network, None);
    }

    #[test]
    fn interface_totals_need_a_counted_interface() {
        assert_eq!(interface_totals(DEVICES, |name| name == "eth1"), None);
        assert_eq!(interface_totals("  eth0: 1 2", |_| true), None);
        let all = interface_totals(DEVICES, |_| true).unwrap();
        assert_eq!((all.received_bytes, all.sent_bytes), (709, 309));
    }
}
