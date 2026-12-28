//! What a replica really uses, read from its cgroup and network namespace.
//!
//! Reads only. It never takes the runtime lock, writes to a cgroup or talks to
//! the engine, so a failed or slow read cannot hold up a replica or its lease.

#[cfg(any(target_os = "linux", test))]
mod reader;
#[cfg(target_os = "linux")]
pub use reader::{ReplicaUsage, UsageReader};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NetworkTotals {
    pub received_bytes: u64,
    pub sent_bytes: u64,
}

/// The summed totals of the interfaces of `/proc/<pid>/net/dev` that `counted`
/// accepts, or `None` when it accepts none.
pub fn interface_totals(text: &str, counted: impl Fn(&str) -> bool) -> Option<NetworkTotals> {
    let mut totals = None::<NetworkTotals>;
    for line in text.lines() {
        let Some((name, values)) = line.split_once(':') else {
            continue;
        };
        if !counted(name.trim()) {
            continue;
        }
        let mut values = values.split_whitespace();
        let received: u64 = values.next()?.parse().ok()?;
        let sent: u64 = values.nth(7)?.parse().ok()?;
        let sum = totals.get_or_insert_default();
        sum.received_bytes = sum.received_bytes.checked_add(received)?;
        sum.sent_bytes = sum.sent_bytes.checked_add(sent)?;
    }
    totals
}
