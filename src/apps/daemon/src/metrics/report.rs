//! The answers of the metrics reads.

use super::{Hub, Ring, Sample, EVERY, IDLE, WINDOW};
use crate::{container_output::Slot, ApiResult};
use canaveral_domain::{ErrorCode, HostPlatform, Node, NodeActor};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Numbers that are older than this are not shown as the present.
const CURRENT: u64 = 60;
/// A machine that reported its inventory this recently is in contact.
/// It does so every 15 seconds.
const CONTACT: u64 = 45;

#[derive(Clone, Copy, Default, Deserialize)]
pub(crate) struct Options {
    step: Option<u64>,
    since: Option<u64>,
}

pub(crate) fn options(query: Option<&str>) -> ApiResult<Options> {
    let options: Options = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    match options {
        Options {
            step: None,
            since: None,
        }
        | Options {
            step: Some(10 | 60),
            ..
        } => Ok(options),
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Current,
    Outdated,
    None,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Starting,
    NotMeasured,
    UnsupportedPlatform,
    Unreachable,
    NotReceived,
    NotRunning,
    WrongClock,
    NotPlaced,
}

impl Reason {
    fn message(self, outdated: bool) -> &'static str {
        match self {
            Self::Starting => "The first numbers are on their way.",
            Self::NotMeasured => {
                "This machine runs an older version of Canaveral that does not measure use. \
                 Update it to see numbers."
            }
            Self::UnsupportedPlatform => "Canaveral does not measure use on a Mac yet.",
            Self::Unreachable if outdated => {
                "There is no contact with this machine. These are its last numbers."
            }
            Self::Unreachable => "There is no contact with this machine, so there are no numbers.",
            Self::NotReceived => {
                "This machine is in contact but has stopped sending numbers. \
                 These are its last ones."
            }
            Self::NotRunning => {
                "This copy has not been measured lately, so it probably does not run. \
                 These are its last numbers."
            }
            Self::WrongClock => {
                "The clock of this machine differs more than a minute from the control node, \
                 so its numbers cannot be shown. Correct the clock."
            }
            Self::NotPlaced => "This copy does not run on a machine yet.",
        }
    }
}

/// The part of an answer that machines and copies share.
#[derive(Debug, Serialize)]
pub(crate) struct Report {
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest: Option<Latest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    points: Option<Points>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Latest {
    at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_millicores: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network_receive_bytes_per_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network_send_bytes_per_second: Option<u64>,
}

impl From<Sample> for Latest {
    fn from(sample: Sample) -> Self {
        Self {
            at: sample.at,
            cpu_millicores: sample.cpu_millicores,
            memory_bytes: sample.memory_bytes,
            disk_bytes: sample.disk_bytes,
            network_receive_bytes_per_second: sample.receive_rate,
            network_send_bytes_per_second: sample.send_rate,
        }
    }
}

type Series = Vec<Option<u64>>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Points {
    start: u64,
    step_seconds: u64,
    cpu_millicores: Series,
    memory_bytes: Series,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_bytes: Option<Series>,
    network_receive_bytes_per_second: Series,
    network_send_bytes_per_second: Series,
}

/// Averages the measurements of every step. A step without one stays empty.
fn points(samples: &[Sample], options: Options, disk: bool) -> Option<Points> {
    let step = options.step?;
    let since = options.since.unwrap_or_default();
    let samples: Vec<_> = samples
        .iter()
        .filter(|sample| sample.at / step * step >= since)
        .collect();
    let start = samples.first()?.at / step;
    let length = usize::try_from(samples.last()?.at / step - start + 1).ok()?;
    let series = |value: fn(&Sample) -> Option<u64>| {
        let mut sums = vec![(0u128, 0u128); length];
        for sample in &samples {
            if let (Ok(index), Some(value)) =
                (usize::try_from(sample.at / step - start), value(sample))
            {
                sums[index].0 += u128::from(value);
                sums[index].1 += 1;
            }
        }
        sums.into_iter()
            .map(|(sum, count)| u64::try_from(sum.checked_div(count)?).ok())
            .collect::<Series>()
    };
    Some(Points {
        start: start * step,
        step_seconds: step,
        cpu_millicores: series(|sample| sample.cpu_millicores),
        memory_bytes: series(|sample| sample.memory_bytes),
        disk_bytes: disk.then(|| series(|sample| sample.disk_bytes)),
        network_receive_bytes_per_second: series(|sample| sample.receive_rate),
        network_send_bytes_per_second: series(|sample| sample.send_rate),
    })
}

impl Report {
    fn new(
        ring: &Ring,
        options: Options,
        now: u64,
        disk: bool,
        absent: Reason,
        stopped: Reason,
    ) -> Self {
        let samples: Vec<_> = ring
            .0
            .iter()
            .filter(|sample| sample.at + WINDOW > now)
            .copied()
            .collect();
        let latest = samples.last().copied();
        let state = match latest {
            Some(sample) if sample.at + CURRENT >= now => State::Current,
            Some(_) => State::Outdated,
            None => State::None,
        };
        let reason = match (state, absent) {
            (State::Current, _) => None,
            (State::Outdated, Reason::Unreachable | Reason::WrongClock) => Some(absent),
            (State::Outdated, _) => Some(stopped),
            (State::None, absent) => Some(absent),
        };
        Self {
            state,
            reason,
            message: reason.map(|reason| reason.message(state == State::Outdated)),
            latest: latest.map(Latest::from),
            points: points(&samples, options, disk),
        }
    }
}

/// Why a machine has no numbers, from what control knows about it.
fn absent(hub: &Hub, node: &Node, measures: bool, now: u64) -> Reason {
    if node.inventory.platform != HostPlatform::Linux {
        Reason::UnsupportedPlatform
    } else if hub.has_wrong_clock(NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    }) {
        Reason::WrongClock
    } else if node.inventory.reported_at + CONTACT < now {
        Reason::Unreachable
    } else if measures || !hub.settled() || node.created_at + 3 * IDLE + EVERY > now {
        Reason::Starting
    } else {
        Reason::NotMeasured
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capacity {
    cpu_millicores: u64,
    memory_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_bytes: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MachineReport {
    node_id: Uuid,
    now: u64,
    capacity: Capacity,
    #[serde(flatten)]
    report: Report,
}

pub(crate) fn describe_machine(
    hub: &Hub,
    node: &Node,
    options: Options,
    now: u64,
) -> MachineReport {
    let ring = hub.machine(NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    });
    MachineReport {
        node_id: node.id,
        now,
        capacity: Capacity {
            cpu_millicores: u64::from(node.inventory.logical_cpus) * 1000,
            memory_bytes: node.inventory.memory_bytes,
            disk_bytes: node.inventory.disk.as_ref().map(|disk| disk.total_bytes),
        },
        report: Report::new(
            &ring,
            options,
            now,
            true,
            absent(hub, node, false, now),
            Reason::NotReceived,
        ),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CopyReport {
    replica: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<Uuid>,
    #[serde(flatten)]
    report: Report,
}

/// One copy of a service. `place` is the machine that committed state says
/// holds it, and the slot it holds there. Numbers another machine sent for
/// the same copy are never read.
pub(crate) fn describe_copy(
    hub: &Hub,
    replica: u16,
    node_id: Option<Uuid>,
    place: Option<(&Node, Slot)>,
    options: Options,
    now: u64,
) -> CopyReport {
    let mut stopped = Reason::NotReceived;
    let (ring, absent) = match place {
        Some((node, slot)) => {
            let actor = NodeActor {
                node_id: node.id,
                incarnation: node.cluster.incarnation,
            };
            let (ring, measured) = hub.copy(actor, slot);
            if measured.is_some_and(|at| at + CURRENT >= now) {
                stopped = Reason::NotRunning;
            }
            (ring, absent(hub, node, measured.is_some(), now))
        }
        None if node_id.is_some() => (Ring::default(), Reason::Starting),
        None => (Ring::default(), Reason::NotPlaced),
    };
    CopyReport {
        replica,
        node_id,
        report: Report::new(&ring, options, now, false, absent, stopped),
    }
}
