//! What an app left behind when it did not do what a test expected: its log and the
//! reports about its crashes.

use super::*;
use canaveral_capability::{
    AppCrash, AppCrashRead, AppLog, AppLogLine, ByteRange, Bytes, CHUNK_BYTES,
};
use serde_json::{json, Value};

/// How far back a log is read. The log of a whole system fills quickly.
const PAST: &str = "10m";

/// A line as the simulator's `log` writes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Logged {
    timestamp: String,
    message_type: Option<String>,
    event_message: Option<String>,
}

impl SimulatorControl {
    /// The newest lines, or those after a cursor, which is the time of the last one read.
    pub(super) async fn log(&self, request: &Request) -> Result<Page<AppLogLine>> {
        let args: AppLog = request.args()?;
        let bundle = self.installed(&args.app).await?.bundle_id;
        let folder = ["get_app_container", &self.udid, &bundle, "app"].map(str::to_owned);
        let folder = self.simctl(folder.into()).await?;
        // The container has a name of its own, so this means no other app.
        let mut parts = folder.rsplit('/').take(2).collect::<Vec<_>>();
        parts.reverse();
        let folder = parts.join("/");
        if folder.contains(['"', '\\']) {
            return Err(Error::Io);
        }
        let mut arguments = vec!["show".to_owned(), "--style".into(), "ndjson".into()];
        match &args.cursor {
            Some(cursor) => arguments.extend(["--start".into(), second(cursor)?]),
            None => arguments.extend(["--last".into(), PAST.into()]),
        }
        arguments.extend([
            "--info".into(),
            "--predicate".into(),
            format!("processImagePath CONTAINS \"/{folder}/\""),
        ]);
        let output: Vec<w::LogOutput> = self
            .companion
            .call("log", async move |sender| {
                sender.send(&w::ReadLog { arguments }).await
            })
            .await?;
        let output: Vec<u8> = output.into_iter().flat_map(|part| part.output).collect();
        let lines = String::from_utf8_lossy(&output);
        let lines = lines
            .lines()
            .filter_map(|line| serde_json::from_str::<Logged>(line).ok())
            .filter(|line| {
                args.cursor
                    .as_ref()
                    .is_none_or(|last| line.timestamp > *last)
            })
            .map(|line| AppLogLine {
                at: line.timestamp,
                level: line.message_type.unwrap_or_default(),
                text: cut(line.event_message.unwrap_or_default()),
            });
        newest(lines.collect(), args.cursor, args.limit)
    }

    async fn reports(&self) -> Result<Vec<Crash>> {
        let (tools, udid) = (self.tools.clone(), self.udid.clone());
        tokio::task::spawn_blocking(move || tools.crash_reports(&udid))
            .await
            .map_err(|_| Error::Io)?
            .map(crashes)
            .ok_or(Error::CapabilityUnsupported)
    }

    /// The crashes in this simulator, the newest first.
    pub(super) async fn crashes(&self, request: &Request) -> Result<Page<AppCrash>> {
        let args: AppList = request.args()?;
        let crashes = self.reports().await?.into_iter().map(|found| found.crash);
        page(crashes.collect(), args.cursor.as_deref(), args.limit)
    }

    pub(super) async fn crash(&self, request: &Request) -> Result<ByteRange> {
        let args: AppCrashRead = request.args()?;
        let reports = self.reports().await?;
        let found = reports
            .into_iter()
            .find(|report| report.crash.crash == args.crash)
            .ok_or(Error::NotFound)?;
        let home = self.tools.home.as_deref();
        let home = home.ok_or(Error::CapabilityUnsupported)?;
        let report = found.report(&home.to_string_lossy()).into_bytes();
        let start = usize::try_from(args.offset).map_err(|_| Error::InvalidRequest)?;
        let rest = report.get(start..).ok_or(Error::InvalidRequest)?;
        let count = rest.len().min(args.limit as usize).min(CHUNK_BYTES);
        Ok(ByteRange {
            offset: args.offset,
            data: Bytes::new(rest[..count].to_vec())?,
            eof: count == rest.len(),
        })
    }
}

/// A process of the simulator that crashed.
struct Crash {
    crash: AppCrash,
    body: Value,
}

/// The crashes that these reports are about, the newest first.
fn crashes(reports: Vec<Value>) -> Vec<Crash> {
    let mut found: Vec<_> = reports
        .into_iter()
        .filter_map(|body| {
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
    fn report(&self, home: &str) -> String {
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
        format!("{:#}", without_folders(report, home))
    }
}

/// The texts of a report quote paths, also those where a library was looked for.
fn without_folders(value: Value, home: &str) -> Value {
    let short = |text: String| {
        if !text.contains('/') {
            return text;
        }
        let text = text.replace(home, "~");
        text.split('\n')
            .map(shortened)
            .collect::<Vec<_>>()
            .join("\n")
    };
    match value {
        Value::String(text) => Value::String(short(text)),
        Value::Array(parts) => {
            let parts = parts.into_iter().map(|part| without_folders(part, home));
            parts.collect()
        }
        Value::Object(fields) => {
            let fields = fields.into_iter();
            let fields = fields.map(|(name, value)| (short(name), without_folders(value, home)));
            Value::Object(fields.collect())
        }
        other => other,
    }
}

/// A folder's name can hold any character, so it does not show where a path ends. Everything
/// between the first and the last slash of a line goes.
fn shortened(line: &str) -> String {
    match (line.find('/'), line.rfind('/')) {
        (Some(first), Some(last)) if first < last => {
            format!("{}/…{}", &line[..first], &line[last..])
        }
        _ => line.to_owned(),
    }
}

/// `log` takes whole seconds. The lines before the cursor in that second are dropped after.
fn second(cursor: &str) -> Result<String> {
    // 2026-01-02 03:04:05.678901+0100
    let bytes = cursor.as_bytes();
    let plain = |byte: &u8| byte.is_ascii_digit() || b" :.+-".contains(byte);
    if !(19..=40).contains(&bytes.len()) || !bytes.iter().all(plain) {
        return Err(Error::CursorExpired);
    }
    let zone = cursor[19..].find(['+', '-']).map(|at| &cursor[19 + at..]);
    Ok(format!("{}{}", &cursor[..19], zone.unwrap_or_default()))
}

/// As many of the last lines as fit, and how many before them do not.
fn newest(lines: Vec<AppLogLine>, before: Option<String>, limit: u32) -> Result<Page<AppLogLine>> {
    let limits = Limits::default();
    let most = limit.clamp(1, limits.list_entries) as usize;
    let (total, mut bytes, mut first) = (lines.len(), 0, lines.len());
    while first > 0 && total - first < most {
        bytes += serde_json::to_vec(&lines[first - 1])
            .map_err(|_| Error::Io)?
            .len()
            + 1;
        if bytes > limits.list_bytes as usize {
            break;
        }
        first -= 1;
    }
    let entries: Vec<_> = lines.into_iter().skip(first).collect();
    Ok(Page {
        cursor: entries.last().map(|line| line.at.clone()).or(before),
        entries,
        skipped: u32::try_from(first).unwrap_or(u32::MAX),
    })
}
