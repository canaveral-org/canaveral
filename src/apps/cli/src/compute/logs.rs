//! `service logs`: the output lines that the nodes of a service hold. The
//! API returns them with a cursor, so following asks only for new lines.
use super::{
    completion, ingress_client::Scope, output, permanent::Kind, reference::Reference, Api, Failure,
    Output,
};
use canaveral_sdk::{
    types::{ServiceLogLine, ServiceLogRunState, ServiceLogs, ServiceReplicaLogsState},
    ErrorCode, GetServiceLogsOptions,
};
use clap::Args;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{ErrorKind, Write},
    time::Duration,
};
use uuid::Uuid;

const FOLLOW_INTERVAL: Duration = Duration::from_secs(2);
/// More reads than all lines that 32 replicas can hold need. It ends a read
/// without --follow of a service that writes faster than it is read.
const MAX_READS: usize = 300;

#[derive(Args)]
pub(super) struct Logs {
    /// Name in this project, or ID.
    #[arg(value_name = "NAME_OR_ID", add = completion::resources())]
    id: Reference,
    /// Keep printing new lines until interrupted.
    #[arg(long, short)]
    follow: bool,
    /// Print only this copy of the service, counted from 0.
    #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(u16).range(0..32))]
    copy: Option<u16>,
    /// Print only this container.
    #[arg(long, value_name = "NAME")]
    container: Option<String>,
    /// Print only the last run that ended, such as the one before a restart.
    #[arg(long, conflicts_with = "follow")]
    previous: bool,
    /// Print only lines that contain this text, in upper or lower case.
    #[arg(long, value_name = "TEXT")]
    search: Option<String>,
}

struct Line<'a> {
    copy: u64,
    run: Uuid,
    line: &'a ServiceLogLine,
    /// The text as the container wrote it. Never print this.
    original: String,
}

/// What was last said about each copy, so following says it once.
#[derive(Default)]
struct Seen {
    state: BTreeMap<u64, ServiceReplicaLogsState>,
    run: BTreeMap<u64, Uuid>,
}

impl Logs {
    pub(super) async fn run(
        self,
        api: &Api,
        scope: Scope,
        format: Output,
        out: &mut impl Write,
        notices: &mut impl Write,
    ) -> Result<(), Failure> {
        // Once, so that following stays with the service that the name led to.
        let id = self
            .id
            .clone()
            .find(api, scope.organisation, scope.project, Kind::Service)
            .await?;
        let search = self.search.as_ref().map(|text| text.to_lowercase());
        let mut cursor = None;
        let mut seen = Seen::default();
        let mut reads = 0;
        let mut interrupted = false;
        loop {
            let options = GetServiceLogsOptions {
                replica: self.copy,
                cursor: cursor.clone(),
            };
            let call = api
                .client
                .get_service_logs(scope.organisation, scope.project, id, options);
            let logs = match api.send(call).await {
                Ok(value) => {
                    interrupted = false;
                    serde_json::from_value::<ServiceLogs>(value).map_err(|_| Failure::Network)?
                }
                // The cursor still holds, so nothing is lost by waiting.
                Err(error) if self.follow && cursor.is_some() && passes(&error) => {
                    if !interrupted {
                        notice(notices, "The API does not answer. Trying again.");
                        interrupted = true;
                    }
                    tokio::time::sleep(FOLLOW_INTERVAL).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if logs.replicas.is_empty() {
                return Err(crate::local("the service has no such copy"));
            }
            self.report(&logs, &mut seen, notices);
            let lines = self.select(&logs, search.as_deref())?;
            for line in &lines {
                if let Err(error) = writeln!(out, "{}", render(line, format)) {
                    // The reader of a pipe, such as head, has seen enough.
                    return if error.kind() == ErrorKind::BrokenPipe {
                        Ok(())
                    } else {
                        Err(crate::local("could not print the logs"))
                    };
                }
            }
            let _ = out.flush();
            let unread = |state: &ServiceReplicaLogsState| {
                !matches!(
                    state,
                    ServiceReplicaLogsState::Available | ServiceReplicaLogsState::NoOutput
                )
            };
            reads += 1;
            if !self.follow && (!logs.more || reads == MAX_READS) {
                return if seen.state.values().all(unread) {
                    Err(crate::local("the logs could not be read"))
                } else {
                    Ok(())
                };
            }
            cursor = Some(logs.cursor);
            if !logs.more {
                tokio::time::sleep(FOLLOW_INTERVAL).await;
            }
        }
    }

    /// Say what a reader must know besides the lines: which copies are not
    /// read and why, where lines are missing and where a run begins.
    fn report(&self, logs: &ServiceLogs, seen: &mut Seen, notices: &mut impl Write) {
        use ServiceReplicaLogsState::*;
        for replica in &logs.replicas {
            let copy = replica.replica;
            if replica.dropped {
                notice(
                    notices,
                    &format!(
                        "Copy {copy}: some lines are missing. A node keeps only the last ones."
                    ),
                );
            }
            for run in &replica.runs {
                if seen.run.insert(copy, run.id).is_some_and(|id| id != run.id) && !self.previous {
                    notice(notices, &format!("Copy {copy} started again."));
                }
            }
            if seen.state.insert(copy, replica.state.clone()).as_ref() == Some(&replica.state) {
                continue;
            }
            let node = replica
                .node_id
                .map_or_else(|| "Its node".to_owned(), |id| format!("Node {id}"));
            let text = match &replica.state {
                Available => continue,
                NoOutput => format!("Copy {copy} has no logs."),
                HostUnreachable => format!(
                    "Copy {copy}: {node} does not answer. The logs are on that node and can be \
                     read when it is back."
                ),
                OutputBusy => format!("Copy {copy}: {node} is busy with other reads. Try again."),
                HostOutdated => {
                    format!(
                        "Copy {copy}: {node} runs an older version. Update it to read its logs."
                    )
                }
                Unknown(_) => format!("Copy {copy}: update this program to read its logs."),
            };
            notice(notices, &text);
        }
    }

    /// The lines to print. The copies are merged by time, and the lines of
    /// one copy keep their order even when the clock of its node was set back.
    fn select<'a>(
        &self,
        logs: &'a ServiceLogs,
        search: Option<&str>,
    ) -> Result<Vec<Line<'a>>, Failure> {
        let mut copies = Vec::new();
        for replica in &logs.replicas {
            let mut lines = VecDeque::new();
            for run in &replica.runs {
                for line in &run.lines {
                    let original = output::unescape(&line.text)
                        .filter(|_| output::name_is_safe(&line.container))
                        .ok_or(Failure::Network)?;
                    let wanted = (!self.previous || run.state == ServiceLogRunState::Exited)
                        && self
                            .container
                            .as_ref()
                            .is_none_or(|name| *name == line.container)
                        && search.is_none_or(|text| original.to_lowercase().contains(text));
                    if wanted {
                        lines.push_back(Line {
                            copy: replica.replica,
                            run: run.id,
                            line,
                            original,
                        });
                    }
                }
            }
            copies.push(lines);
        }
        let mut merged = Vec::new();
        while let Some(next) = copies
            .iter_mut()
            .filter(|lines| !lines.is_empty())
            .min_by_key(|lines| lines[0].line.at_millis)
        {
            merged.extend(next.pop_front());
        }
        Ok(merged)
    }
}

/// A failure that can pass while the same person keeps following.
fn passes(error: &Failure) -> bool {
    match error {
        Failure::Network => true,
        Failure::Api(refusal) => {
            matches!(
                refusal.code,
                ErrorCode::Unavailable | ErrorCode::RateLimited
            )
        }
        _ => false,
    }
}

fn notice(notices: &mut impl Write, text: &str) {
    let _ = writeln!(notices, "{text}");
}

fn render(line: &Line, format: Output) -> String {
    let entry = line.line;
    match format {
        Output::Json => json!({
            "replica": line.copy, "run": line.run, "atMillis": entry.at_millis,
            "container": entry.container, "stream": Value::from(entry.stream.as_str()),
            "text": entry.text, "partial": entry.partial,
        })
        .to_string(),
        Output::Text | Output::Table => format!(
            "{} {}/{} {}",
            utc(entry.at_millis),
            line.copy,
            entry.container,
            readable(line)
        ),
    }
}

/// Tabs and backslashes are harmless and common in output, so a person sees
/// them as they are. Every other escape stays.
fn readable(line: &Line) -> String {
    let plain = |ch: char| matches!(ch, '\t' | '\\');
    if line.original.contains(plain) {
        line.line
            .text
            .replace("\\u{9}", "\t")
            .replace("\\u{5c}", "\\")
    } else {
        line.line.text.clone()
    }
}

/// `millis` since 1970 as an RFC 3339 time.
fn utc(millis: u64) -> String {
    let (seconds, millis) = (millis / 1000, millis % 1000);
    let (days, second) = (seconds / 86_400, seconds % 86_400);
    // Count from 1 March of year 0, so that a leap day ends its year.
    let days = days + 719_468;
    let era = days / 146_097;
    let day = days % 146_097;
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let date = day - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

#[cfg(test)]
mod tests {
    use super::super::context::{self, Place};
    use super::*;
    use canaveral_sdk::testing::{FakeApi, FakeResponse};
    use clap::Parser;

    const SERVICE: &str = "00000000-0000-0000-0000-000000000003";

    fn parse(options: &[&str]) -> (Scope, Logs) {
        let mut args = vec![
            "canaveral",
            "service",
            "--organisation",
            "00000000-0000-0000-0000-000000000001",
            "--project",
            "00000000-0000-0000-0000-000000000002",
            "logs",
            SERVICE,
        ];
        args.extend(options);
        let args = super::super::Args::try_parse_from(args).unwrap();
        let super::super::Operation::Service {
            scope,
            command: super::super::ingress_client::Service::Logs(logs),
        } = args.command
        else {
            panic!("expected service logs");
        };
        let Place {
            organisation: Some(context::Reference::Id(organisation)),
            project: Some(context::Reference::Id(project)),
        } = scope
        else {
            panic!("expected both IDs");
        };
        let scope = Scope {
            organisation,
            project,
        };
        (scope, logs)
    }

    fn line(at: u64, container: &str, text: &str) -> Value {
        json!({"atMillis": at, "container": container, "stream": "stderr",
            "text": text, "partial": false})
    }

    fn copy(replica: u64, runs: Value) -> Value {
        json!({"replica": replica, "nodeId": Uuid::from_u128(7), "state": "available",
            "dropped": false, "runs": runs})
    }

    fn page(cursor: &str, more: bool, replicas: Value) -> FakeResponse {
        FakeResponse::new(
            200,
            json!({"replicas": replicas, "cursor": cursor, "more": more}),
        )
    }

    async fn print(
        fake: &FakeApi,
        options: &[&str],
        format: Output,
    ) -> (Result<(), Failure>, String, String) {
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(fake, directory.path());
        let (scope, logs) = parse(options);
        let (mut out, mut notices) = (Vec::new(), Vec::new());
        let result = logs.run(&api, scope, format, &mut out, &mut notices).await;
        (
            result,
            String::from_utf8(out).unwrap(),
            String::from_utf8(notices).unwrap(),
        )
    }

    fn crash_loop() -> Value {
        let run =
            |id, state, lines| json!({"id": Uuid::from_u128(id), "state": state, "lines": lines});
        json!([
            copy(
                0,
                json!([
                    run(
                        1,
                        "exited",
                        vec![line(1000, "web", "at\\u{9}C:\\u{5c}app \\u{1b}[2J")]
                    ),
                    run(
                        2,
                        "running",
                        vec![line(3000, "web", "Listening"), line(3001, "db", "ready")]
                    ),
                ])
            ),
            copy(
                1,
                json!([run(3, "running", vec![line(2000, "web", "listening too")])])
            ),
        ])
    }

    #[tokio::test]
    async fn logs_merge_copies_and_filter_without_printing_controls() {
        let expected = [
            (
                &[][..],
                "1970-01-01T00:00:01.000Z 0/web at\tC:\\app \\u{1b}[2J\n\
                 1970-01-01T00:00:02.000Z 1/web listening too\n\
                 1970-01-01T00:00:03.000Z 0/web Listening\n\
                 1970-01-01T00:00:03.001Z 0/db ready\n",
            ),
            (
                &["--search", "LISTENING", "--container", "web"],
                "1970-01-01T00:00:02.000Z 1/web listening too\n\
                 1970-01-01T00:00:03.000Z 0/web Listening\n",
            ),
            (
                &["--previous", "--search", "c:\\APP"],
                "1970-01-01T00:00:01.000Z 0/web at\tC:\\app \\u{1b}[2J\n",
            ),
        ];
        for (options, expected) in expected {
            let fake = FakeApi::new();
            fake.reply("getServiceLogs", page("a", false, crash_loop()));
            let (result, out, notices) = print(&fake, options, Output::Text).await;
            result.unwrap();
            assert_eq!(out, expected, "{options:?}");
            assert_eq!(
                notices.contains("Copy 0 started again."),
                !options.contains(&"--previous")
            );
        }
        // An answer that was not escaped never reaches the terminal.
        for bad in [line(0, "web", "\x1b[2J"), line(0, "\x1b", "text")] {
            let fake = FakeApi::new();
            let run = json!([{"id": Uuid::from_u128(1), "state": "running", "lines": [bad]}]);
            fake.reply("getServiceLogs", page("a", false, json!([copy(0, run)])));
            let (result, out, _) = print(&fake, &[], Output::Json).await;
            assert!(matches!(result, Err(Failure::Network)) && out.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn following_continues_from_the_cursor_and_says_why_a_copy_is_silent() {
        let run = |text| {
            json!([{"id": Uuid::from_u128(1), "state": "running",
            "lines": [line(0, "web", text)]}])
        };
        let away = json!([{"replica": 0, "nodeId": Uuid::from_u128(7),
            "state": "host_unreachable", "dropped": false, "runs": []}]);
        let mut gap = copy(0, run("three"));
        gap["dropped"] = json!(true);
        let fake = FakeApi::new();
        fake.reply(
            "getServiceLogs",
            page("a", true, json!([copy(0, run("one"))])),
        );
        fake.reply(
            "getServiceLogs",
            page("b", false, json!([copy(0, run("two"))])),
        );
        fake.reply(
            "getServiceLogs",
            FakeResponse::problem(503, "unavailable").header("retry-after", "60"),
        );
        fake.reply("getServiceLogs", page("b", false, away.clone()));
        fake.reply("getServiceLogs", page("b", false, away.clone()));
        fake.reply("getServiceLogs", page("c", false, json!([gap])));
        fake.reply("getServiceLogs", FakeResponse::problem(403, "forbidden"));
        let (result, out, notices) = print(&fake, &["--follow", "--copy", "0"], Output::Json).await;
        assert_eq!(result.unwrap_err().exit_code(), 3);
        let texts: Vec<Value> = out
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["text"].clone())
            .collect();
        assert_eq!(texts, ["one", "two", "three"]);
        assert_eq!(
            notices.matches("does not answer. The logs are on").count(),
            1
        );
        assert_eq!(notices.matches("The API does not answer").count(), 1);
        assert_eq!(notices.matches("some lines are missing").count(), 1);
        let cursors: Vec<_> = fake
            .requests()
            .iter()
            .map(|request| request.query.clone())
            .collect();
        assert!(!format!("{:?}", cursors[0]).contains("cursor"));
        for (index, cursor) in ["a", "b", "b", "b", "b", "c"].iter().enumerate() {
            let query = format!("{:?}", cursors[index + 1]);
            assert!(
                query.contains("cursor") && query.contains(cursor),
                "{query}"
            );
            assert!(query.contains("replica"));
        }

        // Without --follow an unread service is a failure.
        let fake = FakeApi::new();
        fake.reply("getServiceLogs", page("a", false, away));
        let (result, out, _) = print(&fake, &[], Output::Text).await;
        assert_eq!(result.unwrap_err().exit_code(), 2);
        assert!(out.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_is_looked_up_once_and_every_read_uses_its_id() {
        let service =
            |id: &str, name: &str| json!({"id": id, "state": "desired", "spec": {"name": name}});
        let list = json!({"items": [service(SERVICE, "web"), service("00000000-0000-0000-0000-000000000004", "db")],
            "nextCursor": null, "watchCursor": "0"});
        let fake = FakeApi::new();
        fake.reply("listServices", FakeResponse::new(200, list.clone()));
        fake.reply("getServiceLogs", page("a", false, crash_loop()));
        fake.reply("getServiceLogs", FakeResponse::problem(403, "forbidden"));
        let directory = tempfile::tempdir().unwrap();
        let api = super::super::fake_api(&fake, directory.path());
        let (scope, mut logs) = parse(&["--follow"]);
        logs.id = "web".parse().unwrap();
        let (mut out, mut notices) = (Vec::new(), Vec::new());
        let result = logs.run(&api, scope, Output::Text, &mut out, &mut notices);
        assert_eq!(result.await.unwrap_err().exit_code(), 3);
        let paths: Vec<_> = fake
            .requests()
            .iter()
            .map(|request| request.path.clone())
            .collect();
        assert_eq!(paths.len(), 3);
        assert!(
            paths[1..].iter().all(|path| path.contains(SERVICE)),
            "{paths:?}"
        );

        // A name that no service has reads nothing.
        fake.reply("listServices", FakeResponse::new(200, list));
        let (_, mut logs) = parse(&[]);
        logs.id = "wbe".parse().unwrap();
        let result = logs.run(&api, scope, Output::Text, &mut out, &mut notices);
        assert!(matches!(result.await, Err(Failure::UnknownName { .. })));
        assert_eq!(fake.requests().len(), 4);
    }

    #[test]
    fn times_follow_the_calendar() {
        for (millis, expected) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_399_999, "2000-02-28T23:59:59.999Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (1_798_761_599_001, "2026-12-31T23:59:59.001Z"),
        ] {
            assert_eq!(utc(millis), expected);
        }
    }
}
