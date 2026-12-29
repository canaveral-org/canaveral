//! Words and times for the service's Logs view.

use canaveral_sdk::types::ServiceReplicaLogsState;
use jiff::{tz::TimeZone, Timestamp};

use super::logs::Gap;

pub const VIEWS: &str = "Service views";
pub const OVERVIEW: &str = "Overview";
pub const LOGS: &str = "Logs";
pub const SEARCH: &str = "Search logs";
pub const LINES: &str = "Log lines";
pub const COPY: &str = "Copy lines";
pub const COPY_LINES: &str = "Copy shown log lines";
pub const COPIED: &str = "Log lines copied.";
pub const COPIES: &str = "Copies";
pub const CONTAINERS: &str = "Containers";
pub const ALL_COPIES: &str = "All copies";
pub const ALL_CONTAINERS: &str = "All containers";
pub const NEW: &str = "New lines";
pub const LOADING: &str = "Reading logs…";
pub const SEARCHING: &str = "Searching logs…";
pub const EMPTY: &str =
    "There are no logs yet. A machine loses its logs when Canaveral restarts on it.";
pub const NONE_SHOWN: &str = "There are no logs for this choice.";
pub const NONE_REPORTED: &str = "No copy has reported logs.";
pub const NO_MATCH: &str = "No matching lines.";
pub const TRIMMED: &str = "Older lines were removed from this view to make room for new ones.";
pub const REFUSED: &str = "The cluster did not allow these logs to be read.";
pub const MISSING: &str = "The cluster could not find these logs.";
pub const CURRENT: &str = "Logs are current again.";
pub const ERROR_OUTPUT: &str = "Error output";
pub const BEFORE: &str = "From before";

pub fn copy(number: u64) -> String {
    format!("Copy {}", number + 1)
}

pub fn new_lines(count: usize) -> String {
    format!("{NEW} ({count})")
}

pub fn matches(count: usize) -> String {
    match count {
        1 => "1 matching line".into(),
        count => format!("{count} matching lines"),
    }
}

pub fn state(copy_number: u64, state: &ServiceReplicaLogsState, name: Option<&str>) -> String {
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

pub fn gap(number: u64, gap: Gap) -> String {
    let what = match gap {
        Gap::Oldest => "The machine keeps only the latest lines.",
        Gap::Lines => "Some lines are missing here.",
        Gap::Perhaps => "Some lines may be missing here.",
    };
    format!("{}: {what}", copy(number))
}

pub fn behind(since: u64, zone: &TimeZone) -> String {
    format!(
        "Reading logs failed. Logs may be out of date since {}. Trying again.",
        local(since.saturating_mul(1000), zone, false)
    )
}

pub fn restart(number: u64, millis: Option<u64>, zone: &TimeZone, full: bool) -> String {
    let copy = copy(number);
    match millis {
        Some(millis) => format!(
            "{copy} started again. First line at {}.",
            local(millis, zone, full)
        ),
        None => format!("{copy} started again."),
    }
}

pub fn local(millis: u64, zone: &TimeZone, full: bool) -> String {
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

pub fn copied_line(millis: u64, number: u64, container: &str, body: &str) -> String {
    let time = i64::try_from(millis)
        .ok()
        .and_then(|millis| Timestamp::from_millisecond(millis).ok());
    let time = time.map_or_else(
        || format!("{millis} ms since 1970"),
        |time| time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
    );
    format!("{time} {}/{} {body}", copy(number), container)
}
