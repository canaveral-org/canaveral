//! Words and times for the service's Logs view.

use canaveral_sdk::types::ServiceReplicaLogsState;
use jiff::{Timestamp, tz::TimeZone};

use super::logs::Gap;

pub(crate) const SEARCH: &str = "Search logs";
pub(crate) const LINES: &str = "Log lines";
pub(crate) const COPY: &str = "Copy lines";
pub(crate) const COPY_LINES: &str = "Copy shown log lines";
pub(crate) const COPIED: &str = "Log lines copied.";
pub(crate) const COPIES: &str = "Copies";
pub(crate) const CONTAINERS: &str = "Containers";
pub(crate) const ALL_COPIES: &str = "All copies";
pub(crate) const ALL_CONTAINERS: &str = "All containers";
pub(crate) const NEW: &str = "New lines";
pub(crate) const LOADING: &str = "Reading logs…";
pub(crate) const SEARCHING: &str = "Searching logs…";
pub(crate) const EMPTY: &str =
    "There are no logs yet. A machine loses its logs when Canaveral restarts on it.";
pub(crate) const NONE_SHOWN: &str = "There are no logs for this choice.";
pub(crate) const NONE_REPORTED: &str = "No copy has reported logs.";
pub(crate) const NO_MATCH: &str = "No matching lines.";
pub(crate) const TRIMMED: &str =
    "Older lines were removed from this view to make room for new ones.";
pub(crate) const REFUSED: &str = "The cluster did not allow these logs to be read.";
pub(crate) const MISSING: &str = "The cluster could not find these logs.";
pub(crate) const CURRENT: &str = "Logs are current again.";
pub(crate) const ERROR_OUTPUT: &str = "Error output";
pub(crate) const BEFORE: &str = "From before";

pub(crate) fn copy(number: u64) -> String {
    format!("Copy {}", number + 1)
}

pub(crate) fn new_lines(count: usize) -> String {
    format!("{NEW} ({count})")
}

pub(crate) fn matches(count: usize) -> String {
    match count {
        1 => "1 matching line".into(),
        count => format!("{count} matching lines"),
    }
}

pub(crate) fn state(
    copy_number: u64,
    state: &ServiceReplicaLogsState,
    name: Option<&str>,
) -> String {
    use ServiceReplicaLogsState::*;
    let copy = copy(copy_number);
    let machine = name.unwrap_or("Its machine");
    match state {
        Available => format!("{copy}: Logs can be read again."),
        NoOutput => format!("{copy} has no logs."),
        HostUnreachable => {
            format!("{copy}: {machine} does not answer. Its logs can be read when it is back.")
        }
        OutputBusy => format!("{copy}: {machine} is busy reading logs. Trying again."),
        HostOutdated => format!("{copy}: Update Canaveral on its machine to read its logs."),
        Unknown(_) => format!("{copy}: This version of Console cannot read its logs."),
    }
}

pub(crate) fn gap(number: u64, gap: Gap) -> String {
    let what = match gap {
        Gap::Oldest => "The machine keeps only the latest lines.",
        Gap::Lines => "Some lines are missing here.",
        Gap::Perhaps => "Some lines may be missing here.",
    };
    format!("{}: {what}", copy(number))
}

pub(crate) fn behind(since: u64, zone: &TimeZone) -> String {
    format!(
        "Reading logs failed. Logs may be out of date since {}. Trying again.",
        local(since.saturating_mul(1000), zone, false)
    )
}

pub(crate) fn restart(number: u64, millis: Option<u64>, zone: &TimeZone, full: bool) -> String {
    let copy = copy(number);
    match millis {
        Some(millis) => format!(
            "{copy} started again. First line at {}.",
            local(millis, zone, full)
        ),
        None => format!("{copy} started again."),
    }
}

pub(crate) fn local(millis: u64, zone: &TimeZone, full: bool) -> String {
    let time = i64::try_from(millis)
        .ok()
        .and_then(|millis| Timestamp::from_millisecond(millis).ok());
    time.map_or_else(
        || "Time unavailable".into(),
        |time| {
            time.to_zoned(zone.clone())
                .strftime(if full {
                    "%Y-%m-%d %H:%M:%S %:z"
                } else {
                    "%H:%M:%S"
                })
                .to_string()
        },
    )
}

pub(crate) fn copied_line(millis: u64, number: u64, container: &str, body: &str) -> String {
    let time = i64::try_from(millis)
        .ok()
        .and_then(|millis| Timestamp::from_millisecond(millis).ok());
    let time = time.map_or_else(
        || format!("{millis} ms since 1970"),
        |time| time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
    );
    format!("{time} {}/{} {body}", copy(number), container)
}
