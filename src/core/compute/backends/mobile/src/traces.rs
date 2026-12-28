//! What macOS keeps about a simulator outside its device set: a folder of logs, and a
//! report for each of its processes that crashed. Both name the simulator they came from,
//! so nothing about another one is touched.
use serde_json::Value;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// No report of macOS comes near this.
const REPORT_BYTES: u64 = 64 << 20;

/// Deletes them. `udid` is a simulator that no longer exists.
pub(crate) fn remove(home: &Path, udid: &str) -> io::Result<()> {
    // Neither call follows a link that something in the simulator could have put here.
    let logs = home.join("Library/Logs/CoreSimulator").join(udid);
    missing_is_done(fs::remove_dir_all(logs))?;
    for report in crash_reports(home, udid)? {
        missing_is_done(fs::remove_file(report))?;
    }
    Ok(())
}

/// The reports about this simulator's processes. The others here are about the Mac and
/// about simulators that Canaveral did not make.
fn crash_reports(home: &Path, udid: &str) -> io::Result<Vec<PathBuf>> {
    let reports = home.join("Library/Logs/DiagnosticReports");
    let mut found = Vec::new();
    for folder in [reports.join("Retired"), reports] {
        let entries = match fs::read_dir(folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let plain = entry.file_type()?.is_file() && entry.metadata()?.len() <= REPORT_BYTES;
            if !plain || path.extension().is_none_or(|kind| kind != "ips") {
                continue;
            }
            match fs::read(&path) {
                Ok(report) if is_about(&report, udid) => found.push(path),
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(found)
}

/// A report is a line about itself and then an object about the process. macOS runs every
/// process of a simulator in a coalition that carries the simulator's name.
fn is_about(report: &[u8], udid: &str) -> bool {
    let body = report.splitn(2, |byte| *byte == b'\n').nth(1);
    let body: Value = serde_json::from_slice(body.unwrap_or_default()).unwrap_or_default();
    let coalition = body["coalitionName"].as_str();
    coalition
        .and_then(|name| name.strip_prefix("com.apple.CoreSimulator.SimDevice."))
        .is_some_and(|name| name.eq_ignore_ascii_case(udid))
}

fn missing_is_done(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}
