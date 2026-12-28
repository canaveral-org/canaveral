//! What machines and copies of services really use, now and in the last hour.
//!
//! Every value lives in memory only: a fixed ring per machine and per copy on
//! the machine that measured it, and the same ring on each control node that
//! it sent them to. Nothing here is replicated or written to disk. A value
//! that was not measured stays absent, so that a gap never looks like zero.

mod machine;
mod report;

pub use machine::Machine;
pub(crate) use report::{describe_copy, describe_machine, options};

use crate::container_output::Slot;
use canaveral_domain::NodeActor;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

/// Seconds between two measurements, which fall on multiples of it.
pub const EVERY: u64 = 10;
/// How long a measurement is kept.
pub const WINDOW: u64 = 3600;
const RING: usize = (WINDOW / EVERY) as usize;
/// A machine whose numbers nobody reads sends them this often.
pub const IDLE: u64 = 30;
/// How long a read keeps a machine sending every measurement.
const WATCHED: Duration = Duration::from_secs(45);
/// How far the clock of a machine may run ahead of this one.
const SKEW: u64 = 60;
/// The most copies a machine may report at once.
pub const MAX_COPIES: usize = 32;
/// The most copies kept for one machine, with those that already ended.
const KEPT_COPIES: usize = 2 * MAX_COPIES;
/// The most bytes of one batch: full rings for `MAX_COPIES` copies.
pub const BATCH_BYTES: usize = 2 * 1024 * 1024;

/// One measurement. On the wire it is a list, which keeps an hour small.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(from = "Wire", into = "Wire")]
pub struct Sample {
    pub at: u64,
    pub cpu_millicores: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
    pub receive_rate: Option<u64>,
    pub send_rate: Option<u64>,
}

type Wire = (
    u64,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
);

impl From<Wire> for Sample {
    fn from((at, cpu_millicores, memory_bytes, disk_bytes, receive_rate, send_rate): Wire) -> Self {
        // The contract's integers are exact in every client.
        let exact = |value: Option<u64>| value.filter(|value| *value < 1 << 53);
        Self {
            at,
            cpu_millicores: exact(cpu_millicores),
            memory_bytes: exact(memory_bytes),
            disk_bytes: exact(disk_bytes),
            receive_rate: exact(receive_rate),
            send_rate: exact(send_rate),
        }
    }
}

impl From<Sample> for Wire {
    fn from(sample: Sample) -> Self {
        (
            sample.at,
            sample.cpu_millicores,
            sample.memory_bytes,
            sample.disk_bytes,
            sample.receive_rate,
            sample.send_rate,
        )
    }
}

impl Sample {
    fn is_empty(&self) -> bool {
        *self
            == Self {
                at: self.at,
                ..Self::default()
            }
    }
}

/// The measurements of the last hour, oldest first.
#[derive(Clone, Default)]
pub struct Ring(VecDeque<Sample>);

impl Ring {
    /// Adds a newer measurement. One that is already here is ignored, and so
    /// is one without any value, such as of a copy that still gets its image.
    fn push(&mut self, sample: Sample) {
        if sample.is_empty() || self.newest().is_some_and(|newest| sample.at <= newest) {
            return;
        }
        if self.0.len() == RING {
            self.0.pop_front();
        }
        self.0.push_back(sample);
    }

    pub fn latest(&self) -> Option<Sample> {
        self.0.back().copied()
    }

    fn newest(&self) -> Option<u64> {
        self.latest().map(|sample| sample.at)
    }

    /// Drops what is too old, and what a clock that was set back left in the
    /// future.
    fn keep(&mut self, now: u64) {
        self.0
            .retain(|sample| sample.at <= now && sample.at + WINDOW > now);
    }

    fn after(&self, at: u64) -> Vec<Sample> {
        self.0
            .iter()
            .filter(|sample| sample.at > at)
            .copied()
            .collect()
    }
}

/// Which process of a machine measured something: the daemon measures the
/// machine and the container executor measures its copies.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Machine,
    Copies,
}

/// The measurements a machine sends, newer than what control already has.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Batch {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine: Vec<Sample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<(Slot, Vec<Sample>)>,
}

/// The rings of one machine.
#[derive(Clone, Default)]
pub struct Rings {
    machine: Ring,
    copies: BTreeMap<Slot, Ring>,
}

impl Rings {
    fn keep(&mut self, now: u64) {
        self.machine.keep(now);
        self.copies.retain(|_, ring| {
            ring.keep(now);
            !ring.0.is_empty()
        });
        while self.copies.len() > KEPT_COPIES {
            let oldest = self
                .copies
                .iter()
                .min_by_key(|(_, ring)| ring.newest())
                .map(|(slot, _)| *slot);
            if let Some(slot) = oldest {
                self.copies.remove(&slot);
            }
        }
    }

    fn newest(&self, part: Part) -> u64 {
        match part {
            Part::Machine => self.machine.newest(),
            Part::Copies => self.copies.values().filter_map(Ring::newest).max(),
        }
        .unwrap_or_default()
    }

    fn after(&self, part: Part, at: u64) -> Batch {
        match part {
            Part::Machine => Batch {
                machine: self.machine.after(at),
                ..Batch::default()
            },
            Part::Copies => Batch {
                copies: self
                    .copies
                    .iter()
                    .map(|(slot, ring)| (*slot, ring.after(at)))
                    .filter(|(_, samples)| !samples.is_empty())
                    .collect(),
                ..Batch::default()
            },
        }
    }
}

/// The measurements of this process, until they are an hour old.
#[derive(Default)]
pub struct Local {
    rings: Mutex<Rings>,
    measured: tokio::sync::Notify,
}

impl Local {
    /// Records one round. A copy that was not measured any more has ended.
    pub fn record(&self, machine: Option<Sample>, copies: Vec<(Slot, Sample)>, now: u64) {
        let mut rings = self.rings.lock().expect("local metrics");
        rings.keep(now);
        if let Some(sample) = machine {
            rings.machine.push(sample);
        }
        rings
            .copies
            .retain(|slot, _| copies.iter().any(|(measured, _)| measured == slot));
        for (slot, sample) in copies.into_iter().take(MAX_COPIES) {
            if !sample.is_empty() {
                rings.copies.entry(slot).or_default().push(sample);
            }
        }
        drop(rings);
        self.measured.notify_one();
    }

    /// Waits until there is something new to send.
    pub async fn measured(&self) {
        self.measured.notified().await;
    }

    pub fn after(&self, part: Part, at: u64) -> Batch {
        self.rings.lock().expect("local metrics").after(part, at)
    }
}

struct Node {
    rings: Rings,
    watched: Option<Instant>,
    /// When its clock was last seen to differ too much from this one.
    wrong_clock: Option<Instant>,
}

impl Node {
    fn has_wrong_clock(&self) -> bool {
        self.wrong_clock
            .is_some_and(|at| at.elapsed() < Duration::from_secs(3 * IDLE))
    }
}

/// What this control node heard from every machine.
pub struct Hub {
    nodes: Mutex<BTreeMap<NodeActor, Node>>,
    started: Instant,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            nodes: Mutex::default(),
            started: Instant::now(),
        }
    }
}

impl Hub {
    fn with<T>(&self, node: NodeActor, act: impl FnOnce(&mut Node) -> T) -> T {
        let mut nodes = self.nodes.lock().expect("metrics hub");
        if !nodes.contains_key(&node) {
            // An earlier enrolment of this machine sends nothing any more.
            nodes.retain(|known, _| known.node_id != node.node_id);
        }
        act(nodes.entry(node).or_insert_with(|| Node {
            rings: Rings::default(),
            watched: None,
            wrong_clock: None,
        }))
    }

    /// What a machine should send next: everything after this moment, and
    /// again after this many seconds. `node_now` is the machine's own clock.
    /// With a clock that differs too much, its measurements have no place in
    /// time here, so it should send none.
    pub fn wanted(&self, node: NodeActor, part: Part, node_now: u64, now: u64) -> (u64, u64) {
        self.with(node, |known| {
            if node_now.abs_diff(now) > SKEW {
                known.wrong_clock = Some(Instant::now());
                return (node_now, IDLE);
            }
            known.wrong_clock = None;
            known.rings.keep(node_now);
            let watched = known.watched.is_some_and(|at| at.elapsed() < WATCHED);
            (known.rings.newest(part), if watched { EVERY } else { IDLE })
        })
    }

    /// Keeps what an authenticated machine measured. The caller has checked
    /// that every slot belongs to an organisation the machine works for.
    pub fn record(&self, node: NodeActor, batch: Batch, now: u64) {
        self.with(node, |known| {
            let timely = |sample: &Sample| sample.at <= now + SKEW;
            for sample in batch.machine.into_iter().filter(timely) {
                known.rings.machine.push(sample);
            }
            for (slot, samples) in batch.copies.into_iter().take(MAX_COPIES) {
                let ring = known.rings.copies.entry(slot).or_default();
                samples
                    .into_iter()
                    .filter(timely)
                    .for_each(|sample| ring.push(sample));
            }
            known.rings.keep(now + SKEW);
        });
    }

    /// Keeps the measurements of this machine itself, which need no message,
    /// and forgets machines that have sent nothing for an hour.
    pub fn record_local(&self, node: NodeActor, local: &Local, now: u64) {
        let (after, _) = self.wanted(node, Part::Machine, now, now);
        self.record(node, local.after(Part::Machine, after), now);
        self.nodes.lock().expect("metrics hub").retain(|_, known| {
            known.rings.keep(now + SKEW);
            known.has_wrong_clock()
                || known.rings.newest(Part::Machine) > 0
                || known.rings.newest(Part::Copies) > 0
        });
    }

    /// Reads a machine's own numbers, and has it send every new one.
    pub fn machine(&self, node: NodeActor) -> Ring {
        self.with(node, |known| {
            known.watched = Some(Instant::now());
            known.rings.machine.clone()
        })
    }

    /// Whether the clock of a machine that still calls differs too much.
    fn has_wrong_clock(&self, node: NodeActor) -> bool {
        self.with(node, |known| known.has_wrong_clock())
    }

    /// Reads one copy on the machine that holds it, and when that machine
    /// last measured itself.
    pub fn copy(&self, node: NodeActor, slot: Slot) -> (Ring, Option<u64>) {
        self.with(node, |known| {
            known.watched = Some(Instant::now());
            (
                known.rings.copies.get(&slot).cloned().unwrap_or_default(),
                known.rings.machine.newest(),
            )
        })
    }

    /// Whether every machine in contact had the time to send something.
    fn settled(&self) -> bool {
        self.started.elapsed() > Duration::from_secs(3 * IDLE)
    }
}

/// Totals and levels read at one moment.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Reading {
    pub cpu_micros: Option<u64>,
    pub memory_bytes: Option<u64>,
    pub disk_bytes: Option<u64>,
    pub received_bytes: Option<u64>,
    pub sent_bytes: Option<u64>,
}

impl Reading {
    /// The use between `earlier` and this reading.
    fn since(&self, earlier: Option<&(Instant, Self)>, now: Instant, at: u64) -> Sample {
        let earlier = earlier
            .map(|(then, reading)| (now.duration_since(*then), reading))
            // An average over a long pause would hide the pause.
            .filter(|(elapsed, _)| {
                (Duration::from_secs(1)..Duration::from_secs(3 * EVERY)).contains(elapsed)
            });
        // A total that went down started again, so the difference is unknown.
        let rate = |total: fn(&Self) -> Option<u64>, per_second: u128| {
            let (elapsed, earlier) = earlier?;
            let used = total(self)?.checked_sub(total(earlier)?)?;
            u64::try_from(u128::from(used) * per_second / elapsed.as_micros()).ok()
        };
        Sample {
            at,
            // Microseconds of processor time in a microsecond, in thousandths.
            cpu_millicores: rate(|reading| reading.cpu_micros, 1000),
            memory_bytes: self.memory_bytes,
            disk_bytes: self.disk_bytes,
            receive_rate: rate(|reading| reading.received_bytes, 1_000_000),
            send_rate: rate(|reading| reading.sent_bytes, 1_000_000),
        }
    }
}

/// Turns consecutive readings into measurements.
pub struct Meter<K>(BTreeMap<K, (Instant, Reading)>);

impl<K> Default for Meter<K> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<K: Ord + Copy> Meter<K> {
    pub fn measure(
        &mut self,
        readings: Vec<(K, Reading)>,
        now: Instant,
        at: u64,
    ) -> Vec<(K, Sample)> {
        let samples = readings
            .iter()
            .map(|(key, reading)| (*key, reading.since(self.0.get(key), now, at)))
            .collect();
        self.0 = readings
            .into_iter()
            .map(|(key, reading)| (key, (now, reading)))
            .collect();
        samples
    }
}

/// Waits for the next moment to measure, and answers it.
pub async fn next_round() -> u64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let next = (since.as_secs() / EVERY + 1) * EVERY;
    tokio::time::sleep(Duration::from_secs(next).saturating_sub(since)).await;
    next
}

#[cfg(test)]
mod tests;
