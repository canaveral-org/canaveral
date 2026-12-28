//! What macOS keeps about a simulator outside its device set: a folder of logs, and a
//! report for each of its processes that crashed. Both name the simulator they came from,
//! so nothing about another one is touched.
use serde_json::Value;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// No report of macOS comes near this.
const REPORT_BYTES: u64 = 64 << 20;

/// Deletes them. `udid` is a simulator that no longer exists. An app can make a file
/// that nobody may read or delete. Such a file must not hold up the end of the lease, so
/// it stays and is logged.
pub(crate) fn remove(home: &Path, udid: &str) {
    // Neither call follows a link that something in the simulator could have put here.
    let logs = home.join("Library/Logs/CoreSimulator").join(udid);
    done(&logs, fs::remove_dir_all(&logs));
    for (report, _) in crash_reports(home, udid) {
        done(&report, fs::remove_file(&report));
    }
}

/// The reports about this simulator's processes. The others here are about the Mac and
/// about simulators that Canaveral did not make.
pub(crate) fn crash_reports(home: &Path, udid: &str) -> Vec<(PathBuf, Value)> {
    let reports = home.join("Library/Logs/DiagnosticReports");
    let folders = [reports.join("Retired"), reports];
    let entries = folders
        .iter()
        .filter_map(|folder| done(folder, fs::read_dir(folder)));
    entries
        .flatten()
        .flatten()
        // Not through a link.
        .filter(|entry| {
            let about = entry.metadata();
            about.is_ok_and(|about| about.is_file() && about.len() <= REPORT_BYTES)
        })
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "ips"))
        .filter_map(|path| {
            let body = about(&done(&path, fs::read(&path))?, udid)?;
            Some((path, body))
        })
        .collect()
}

/// A report is a line about itself and then an object about the process. macOS runs every
/// process of a simulator in a coalition that carries the simulator's name.
fn about(report: &[u8], udid: &str) -> Option<Value> {
    let body = report.splitn(2, |byte| *byte == b'\n').nth(1)?;
    let body: Value = serde_json::from_slice(body).ok()?;
    let name = body["coalitionName"].as_str()?;
    let name = name.strip_prefix("com.apple.CoreSimulator.SimDevice.")?;
    name.eq_ignore_ascii_case(udid).then_some(body)
}

/// What is missing is as good as gone. Any other failure is logged.
fn done<T>(path: &Path, outcome: io::Result<T>) -> Option<T> {
    outcome
        .map_err(|error| {
            if error.kind() != ErrorKind::NotFound {
                tracing::warn!(
                    condition = "simulator_traces_left",
                    path = %path.display(),
                    %error,
                    "what macOS kept about a removed simulator may still be here"
                );
            }
        })
        .ok()
}
