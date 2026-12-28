//! What macOS keeps about a simulator outside its device set: a folder of logs, and a
//! report for each of its processes that crashed. Both name the simulator they came from,
//! so nothing about another one is touched.
use canaveral_capability::AppCrash;
use serde_json::{json, Value};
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
    for (report, _) in crash_reports(home, udid)? {
        missing_is_done(fs::remove_file(report))?;
    }
    Ok(())
}

/// A process of the simulator that crashed.
pub(crate) struct Crash {
    pub(crate) crash: AppCrash,
    body: Value,
}

/// The crashes in a simulator, the newest first.
pub(crate) fn crashes(home: &Path, udid: &str) -> io::Result<Vec<Crash>> {
    let reports = crash_reports(home, udid)?.into_iter();
    let mut found: Vec<_> = reports
        .filter_map(|(_, body)| {
            let text = |value: &Value| value.as_str().map(str::to_owned);
            let app = text(&body["bundleInfo"]["CFBundleIdentifier"]);
            let crash = AppCrash {
                crash: text(&body["incident"])?,
                app: app.or_else(|| text(&body["procName"]))?,
                at: text(&body["captureTime"])?,
            };
            Some(Crash { crash, body })
        })
        .collect();
    found.sort_by(|a, b| b.crash.at.cmp(&a.crash.at));
    Ok(found)
}

impl Crash {
    /// The report without what it says about the Mac: its model, its system, its owner's
    /// name in paths and the numbers that would recognize it elsewhere.
    pub(crate) fn report(&self) -> String {
        const KEPT: [&str; 12] = [
            "procName",
            "bundleInfo",
            "captureTime",
            "procLaunch",
            "exception",
            "termination",
            "asi",
            "lastExceptionBacktrace",
            "faultingThread",
            "threads",
            "legacyInfo",
            "ktriageinfo",
        ];
        let mut report = json!({});
        for name in KEPT {
            if let Some(value) = self.body.get(name) {
                report[name] = value.clone();
            }
        }
        // Frames count from these, and `atos` needs the rest to name a line.
        let images = self.body["usedImages"].as_array().into_iter().flatten();
        let images = images.map(|image| {
            json!({"name": image["name"], "uuid": image["uuid"], "arch": image["arch"],
                "base": image["base"], "size": image["size"]})
        });
        report["usedImages"] = images.collect();
        format!("{report:#}")
    }
}

/// The reports about this simulator's processes. The others here are about the Mac and
/// about simulators that Canaveral did not make.
fn crash_reports(home: &Path, udid: &str) -> io::Result<Vec<(PathBuf, Value)>> {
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
                Ok(report) => found.extend(about(&report, udid).map(|body| (path, body))),
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                Err(_) => {}
            }
        }
    }
    Ok(found)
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

fn missing_is_done(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}
