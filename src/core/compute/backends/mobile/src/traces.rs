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

/// A process of the simulator that crashed.
pub(crate) struct Crash {
    pub(crate) crash: AppCrash,
    body: Value,
}

/// The crashes in a simulator, the newest first.
pub(crate) fn crashes(home: &Path, udid: &str) -> Vec<Crash> {
    let reports = crash_reports(home, udid).into_iter();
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
    found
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
fn crash_reports(home: &Path, udid: &str) -> Vec<(PathBuf, Value)> {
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
