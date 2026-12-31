//! What this machine uses, from `/proc` and the file system of its state.

use super::Reading;
use canaveral_container::interface_totals;
use std::path::{Path, PathBuf};

/// Reads this machine. On a system without `/proc` it reads nothing.
#[derive(Clone)]
pub struct Machine {
    root: PathBuf,
    state: PathBuf,
}

impl Machine {
    /// Measures the disk that holds `state`, as the node inventory does.
    pub fn new(state: &Path) -> Self {
        Self {
            root: "/".into(),
            state: state.into(),
        }
    }

    /// `None` on a system that this reader does not know.
    pub fn read(&self) -> Option<Reading> {
        if !cfg!(any(target_os = "linux", test)) {
            return None;
        }
        let text = |path: &str| std::fs::read_to_string(self.root.join(path)).ok();
        let (received_bytes, sent_bytes) = text("proc/net/dev")
            .and_then(|text| interface_totals(&text, |name| self.is_hardware(name)))
            .map(|totals| (totals.received_bytes, totals.sent_bytes))
            .unzip();
        Some(Reading {
            cpu_micros: text("proc/stat").and_then(|text| processor(&text)),
            memory_bytes: text("proc/meminfo").and_then(|text| memory(&text)),
            disk_bytes: disk(&self.state),
            received_bytes,
            sent_bytes,
        })
    }

    /// Only a real network card has a device. Bridges, tunnels and the cables
    /// to containers do not, and would count the same traffic again.
    fn is_hardware(&self, name: &str) -> bool {
        !name.contains('/')
            && self
                .root
                .join("sys/class/net")
                .join(name)
                .join("device")
                .exists()
    }
}

/// Busy processor time in microseconds, from the first line of `/proc/stat`.
/// Linux counts it in hundredths of a second for every program.
fn processor(text: &str) -> Option<u64> {
    let mut fields = text
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace();
    let mut next = || fields.next()?.parse::<u64>().ok();
    let (user, nice, system) = (next()?, next()?, next()?);
    let (_idle, _waiting) = (next()?, next()?);
    let (interrupts, soft_interrupts) = (next()?, next()?);
    [user, nice, system, interrupts, soft_interrupts]
        .into_iter()
        .try_fold(0_u64, u64::checked_add)?
        .checked_mul(10_000)
}

fn memory(text: &str) -> Option<u64> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    field("MemTotal:")?
        .checked_sub(field("MemAvailable:")?)?
        .checked_mul(1024)
}

fn disk(path: &Path) -> Option<u64> {
    let disk = rustix::fs::statvfs(path).ok()?;
    disk.f_blocks
        .checked_sub(disk.f_bfree)?
        .checked_mul(disk.f_frsize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_a_machine_and_leaves_out_what_it_cannot_read() {
        let directory = tempfile::tempdir().unwrap();
        let machine = Machine {
            root: directory.path().into(),
            state: directory.path().join("missing"),
        };
        assert_eq!(machine.read(), Some(Reading::default()));

        fs::create_dir_all(directory.path().join("proc/net")).unwrap();
        fs::create_dir_all(directory.path().join("sys/class/net/eth0/device")).unwrap();
        fs::create_dir_all(directory.path().join("sys/class/net/veth1")).unwrap();
        let write = |path: &str, text: &str| fs::write(directory.path().join(path), text).unwrap();
        write(
            "proc/stat",
            "cpu  10 20 30 1000 500 4 6 90 0 0\ncpu0 1 1 1 1\n",
        );
        write(
            "proc/meminfo",
            "MemTotal:  1000 kB\nMemFree: 1 kB\nMemAvailable: 400 kB\n",
        );
        write(
            "proc/net/dev",
            "head | er\n face |bytes\n lo: 9 0 0 0 0 0 0 0 9 0\n eth0: 70 0 0 0 0 0 0 0 30 0\n veth1: 5 0 0 0 0 0 0 0 5 0\n",
        );
        let machine = Machine {
            state: directory.path().into(),
            ..machine
        };
        let reading = machine.read().unwrap();
        // Time that is idle, waiting for a disk or taken by another virtual
        // machine is not use.
        assert_eq!(reading.cpu_micros, Some(700_000));
        assert_eq!(reading.memory_bytes, Some(600 * 1024));
        assert!(reading.disk_bytes.is_some_and(|bytes| bytes > 0));
        assert_eq!(
            reading.received_bytes.zip(reading.sent_bytes),
            Some((70, 30))
        );
        #[cfg(target_os = "linux")]
        {
            let real = Machine::new(directory.path()).read().unwrap();
            assert!(real.cpu_micros.is_some_and(|micros| micros > 0));
            assert!(real.memory_bytes.is_some_and(|bytes| bytes > 0));
            assert!(real.disk_bytes.is_some_and(|bytes| bytes > 0));
        }
    }
}
