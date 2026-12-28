//! The recent lines of one run of a replica's containers, in memory only.
use canaveral_domain::container_output::{
    LogLine, LogPosition, LogRun, LogStream, LOG_LINE_BYTES, LOG_LINE_COST,
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, OnceLock,
    },
};
use uuid::Uuid;

/// What one container keeps of its lines. The oldest go first, and a chatty
/// container cannot push out the lines of another.
pub const CONTAINER_LOG_BYTES: usize = 128 * 1024;
/// How long an unfinished line, such as a prompt, waits for its ending
/// before a reader gets the part that is there.
const UNFINISHED_MS: u64 = 1000;

/// A clone reads and writes the same lines. No Debug, as for the tails (D44).
#[derive(Clone)]
pub struct RunLog(Arc<Mutex<Inner>>);

/// Runs of one process count up behind a random start, so a reader can tell
/// a run that it has passed from one that it has not seen. A clock could not:
/// it can go back.
fn next_run() -> Uuid {
    static PROCESS: OnceLock<Uuid> = OnceLock::new();
    static RUNS: AtomicU64 = AtomicU64::new(0);
    let mut bytes = *PROCESS.get_or_init(Uuid::new_v4).as_bytes();
    bytes[8..].copy_from_slice(&RUNS.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Whether `run` started before `other` in the same process.
fn precedes(run: Uuid, other: Uuid) -> bool {
    run.as_bytes()[..8] == other.as_bytes()[..8] && run < other
}

struct Inner {
    id: Uuid,
    /// A later run of the same replica is gone, with all of its lines.
    gap_after: bool,
    /// Numbers the lines of all containers together, in the order they came.
    next: u64,
    members: Vec<Member>,
}

struct Member {
    name: String,
    lines: VecDeque<Stored>,
    cost: usize,
    /// The highest number of a line that is gone.
    gone: Option<u64>,
    unfinished: [Unfinished; 2],
}

struct Stored {
    number: u64,
    at: u64,
    stream: LogStream,
    partial: bool,
    text: Box<str>,
}

#[derive(Default)]
struct Unfinished {
    bytes: Vec<u8>,
    since: u64,
}

/// The lines after a position that fit a reader's budget.
pub struct Chunk {
    pub lines: Vec<LogLine>,
    pub next: u64,
    pub more: bool,
    pub dropped: bool,
}

impl Default for RunLog {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Inner {
            id: next_run(),
            gap_after: false,
            next: 0,
            members: Vec::new(),
        })))
    }
}

impl RunLog {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn id(&self) -> Uuid {
        self.lock().id
    }

    pub fn cost(&self) -> usize {
        self.lock().members.iter().map(|member| member.cost).sum()
    }

    pub fn push(&self, container: &str, stream: LogStream, mut bytes: &[u8], at: u64) {
        let mut inner = self.lock();
        let index = inner.member(container);
        while !bytes.is_empty() {
            let unfinished = &mut inner.members[index].unfinished[stream as usize];
            if unfinished.bytes.is_empty() {
                unfinished.since = at;
            }
            let room = LOG_LINE_BYTES - unfinished.bytes.len();
            let window = &bytes[..bytes.len().min(room + 1)];
            if let Some(end) = window.iter().position(|byte| *byte == b'\n') {
                unfinished.bytes.extend(&bytes[..end]);
                bytes = &bytes[end + 1..];
                if unfinished.bytes.last() == Some(&b'\r') {
                    unfinished.bytes.pop();
                }
                inner.commit(index, stream, false, at);
            } else {
                let taken = window.len().min(room);
                unfinished.bytes.extend(&bytes[..taken]);
                bytes = &bytes[taken..];
                if !bytes.is_empty() {
                    inner.commit(index, stream, true, at);
                }
            }
        }
    }

    /// Record that output of this container was lost before it became a line.
    pub fn lose(&self, container: &str) {
        let mut inner = self.lock();
        let index = inner.member(container);
        let number = inner.next;
        inner.next += 1;
        inner.members[index].gone = Some(number);
    }

    /// Record that the run after this one was not kept.
    pub fn lose_next_run(&self) {
        self.lock().gap_after = true;
    }

    /// The container has ended, so what is unfinished is its last line.
    pub fn finish(&self, container: &str, at: u64) {
        let mut inner = self.lock();
        let index = inner.member(container);
        for stream in [LogStream::Stdout, LogStream::Stderr] {
            if !inner.members[index].unfinished[stream as usize]
                .bytes
                .is_empty()
            {
                inner.commit(index, stream, false, at);
            }
        }
    }

    /// The lines from number `from`, for at most `budget` bytes of text and
    /// line costs. `first` returns one line whatever it costs, so a reader
    /// always gets further.
    pub fn read(&self, from: u64, budget: usize, first: bool, now: u64) -> Chunk {
        let mut inner = self.lock();
        for index in 0..inner.members.len() {
            for stream in [LogStream::Stdout, LogStream::Stderr] {
                let unfinished = &inner.members[index].unfinished[stream as usize];
                if !unfinished.bytes.is_empty()
                    && now.saturating_sub(unfinished.since) >= UNFINISHED_MS
                {
                    inner.commit(index, stream, true, now);
                }
            }
        }
        let mut heads: Vec<_> = inner
            .members
            .iter()
            .map(|member| {
                let start = member.lines.partition_point(|line| line.number < from);
                (member, member.lines.range(start..).peekable())
            })
            .collect();
        let mut chunk = Chunk {
            lines: Vec::new(),
            next: inner.next,
            more: false,
            dropped: inner
                .members
                .iter()
                .any(|member| member.gone.is_some_and(|gone| gone >= from)),
        };
        let mut left = budget;
        while let Some((member, lines)) = heads
            .iter_mut()
            .filter_map(|(member, lines)| {
                let number = lines.peek()?.number;
                Some((number, member, lines))
            })
            .min_by_key(|(number, ..)| *number)
            .map(|(_, member, lines)| (member, lines))
        {
            let Some(line) = lines.peek() else { break };
            let cost = line.text.len() + LOG_LINE_COST;
            if cost > left && !(first && chunk.lines.is_empty()) {
                chunk.next = line.number;
                chunk.more = true;
                break;
            }
            left = left.saturating_sub(cost);
            chunk.lines.push(LogLine {
                at: line.at,
                container: member.name.clone(),
                stream: line.stream,
                partial: line.partial,
                text: line.text.to_string(),
            });
            lines.next();
        }
        chunk
    }
}

impl Inner {
    fn member(&mut self, name: &str) -> usize {
        if let Some(index) = self.members.iter().position(|member| member.name == name) {
            return index;
        }
        self.members.push(Member {
            name: name.to_owned(),
            lines: VecDeque::new(),
            cost: 0,
            gone: None,
            unfinished: Default::default(),
        });
        self.members.len() - 1
    }

    fn commit(&mut self, index: usize, stream: LogStream, partial: bool, at: u64) {
        let number = self.next;
        let member = &mut self.members[index];
        let unfinished = &mut member.unfinished[stream as usize];
        let mut bytes = std::mem::take(&mut unfinished.bytes);
        if partial {
            // Keep a character whose last bytes have not come yet.
            let last = bytes.iter().rposition(|byte| byte & 0xc0 != 0x80);
            let cut = last.filter(|last| {
                *last != 0
                    && std::str::from_utf8(&bytes[*last..])
                        .is_err_and(|error| error.error_len().is_none())
            });
            if let Some(cut) = cut {
                unfinished.bytes = bytes.split_off(cut);
                unfinished.since = at;
            }
        }
        let text: Box<str> = String::from_utf8_lossy(&bytes).into();
        self.next += 1;
        member.cost += text.len() + LOG_LINE_COST;
        member.lines.push_back(Stored {
            number,
            at,
            stream,
            partial,
            text,
        });
        while member.cost > CONTAINER_LOG_BYTES {
            let Some(line) = member.lines.pop_front() else {
                break;
            };
            member.cost -= line.text.len() + LOG_LINE_COST;
            member.gone = member.gone.max(Some(line.number));
        }
    }
}

/// Continue in `runs`, oldest first and each with whether it has exited,
/// after `from`, or from the oldest line without one. A reader never goes back
/// to a run before its own. `None` when there is no run to read.
pub fn read_runs(
    runs: &[(RunLog, bool)],
    from: Option<LogPosition>,
    bytes: usize,
    now: u64,
) -> Option<canaveral_domain::container_output::LogPage> {
    /// Where a reader waits whose run is gone, once it knows that.
    const GONE: u64 = u64::MAX;
    let ids: Vec<_> = runs.iter().map(|(log, _)| log.id()).collect();
    let known = from.and_then(|from| ids.iter().position(|id| *id == from.run));
    let start = match from {
        Some(from) => known
            .or_else(|| ids.iter().position(|id| !precedes(*id, from.run)))
            .unwrap_or(ids.len()),
        None => 0,
    };
    let mut page = canaveral_domain::container_output::LogPage {
        runs: Vec::new(),
        next: LogPosition {
            run: from.map_or(*ids.last()?, |from| from.run),
            next: GONE,
        },
        more: false,
        // The run that the reader was in is gone, and maybe others after it.
        // Say so once while there is nothing newer.
        dropped: from
            .is_some_and(|from| known.is_none() && (start < ids.len() || from.next != GONE)),
    };
    let mut left = bytes;
    let mut next = from.filter(|_| known.is_some()).map_or(0, |from| from.next);
    let mut empty = true;
    for (index, (log, exited)) in runs.iter().enumerate().skip(start) {
        if index > start {
            page.dropped |= runs[index - 1].0.lock().gap_after;
        }
        let chunk = log.read(next, left, empty, now);
        next = 0;
        page.next = LogPosition {
            run: ids[index],
            next: chunk.next,
        };
        page.dropped |= chunk.dropped;
        page.more = chunk.more;
        for line in &chunk.lines {
            left = left.saturating_sub(line.text.len() + LOG_LINE_COST);
            empty = false;
        }
        page.runs.push(LogRun {
            id: ids[index],
            exited: *exited,
            lines: chunk.lines,
        });
        if chunk.more {
            break;
        }
    }
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use LogStream::{Stderr, Stdout};

    fn texts(chunk: &Chunk) -> Vec<(&str, &str)> {
        chunk
            .lines
            .iter()
            .map(|line| (line.container.as_str(), line.text.as_str()))
            .collect()
    }

    #[test]
    fn lines_keep_their_order_and_a_cursor_neither_repeats_nor_skips() {
        let log = RunLog::default();
        log.push("web", Stdout, b"one\r\ntw", 5);
        log.push("db", Stderr, b"two\n", 6);
        log.push("web", Stdout, b"o halves\n\n", 7);
        let all = log.read(0, 10_000, true, 8);
        assert_eq!(
            texts(&all),
            [
                ("web", "one"),
                ("db", "two"),
                ("web", "two halves"),
                ("web", "")
            ]
        );
        assert_eq!(
            all.lines.iter().map(|line| line.at).collect::<Vec<_>>(),
            [5, 6, 7, 7]
        );
        assert!(all.lines[1].stream == Stderr && !all.more && !all.dropped);

        // One line at a time gives the same lines, also while more come in.
        let mut next = 0;
        let mut seen = Vec::new();
        for step in 0..5 {
            let chunk = log.read(next, 1, true, 8);
            assert_eq!(chunk.lines.len(), 1);
            assert_eq!(chunk.more, step == 0 || step == 1 || step == 2);
            seen.push(chunk.lines[0].text.clone());
            next = chunk.next;
            if step == 3 {
                log.push("db", Stdout, b"late\n", 9);
            }
        }
        assert_eq!(seen, ["one", "two", "two halves", "", "late"]);
        let chunk = log.read(next, 1, true, 9);
        assert!(chunk.lines.is_empty() && !chunk.more && chunk.next == next);
    }

    #[test]
    fn an_unfinished_line_waits_then_arrives_as_a_part() {
        let log = RunLog::default();
        log.push("web", Stdout, "Password: \u{20ac}".as_bytes(), 100);
        log.push("web", Stdout, &[0xe2, 0x82], 100);
        assert!(log.read(0, 10_000, true, 1099).lines.is_empty());
        let part = log.read(0, 10_000, true, 1100);
        assert_eq!(texts(&part), [("web", "Password: \u{20ac}")]);
        assert!(part.lines[0].partial);
        log.push("web", Stdout, b"\xac done", 1200);
        log.finish("web", 1300);
        let rest = log.read(part.next, 10_000, true, 1300);
        assert_eq!(texts(&rest), [("web", "\u{20ac} done")]);
        assert!(!rest.lines[0].partial);
    }

    #[test]
    fn long_lines_split_and_a_full_line_stays_whole() {
        let log = RunLog::default();
        let mut line = vec![b'a'; LOG_LINE_BYTES];
        line.push(b'\n');
        log.push("web", Stdout, &line, 0);
        line.insert(0, b'a');
        log.push("web", Stdout, &line, 0);
        let chunk = log.read(0, 100_000, true, 0);
        let shape: Vec<_> = chunk
            .lines
            .iter()
            .map(|line| (line.text.len(), line.partial))
            .collect();
        assert_eq!(
            shape,
            [(LOG_LINE_BYTES, false), (LOG_LINE_BYTES, true), (1, false)]
        );
    }

    #[test]
    fn memory_is_bounded_per_container_and_a_gap_is_reported() {
        let log = RunLog::default();
        log.push("quiet", Stderr, b"why it crashed\n", 0);
        let before = log.read(0, 10_000, true, 0).next;
        for _ in 0..200 {
            log.push("chatty", Stdout, &b"\n".repeat(1000), 0);
        }
        assert!(log.cost() <= CONTAINER_LOG_BYTES * 2);
        let first = log.read(0, 10_000, true, 0);
        assert!(first.dropped && first.more);
        assert_eq!(texts(&first)[0], ("quiet", "why it crashed"));
        assert!(log.read(before, 10_000, true, 0).dropped);
        let mut next = before;
        while {
            let chunk = log.read(next, 10_000, true, 0);
            next = chunk.next;
            chunk.more
        } {}
        log.push("chatty", Stdout, b"new\n", 0);
        assert!(!log.read(next, 10_000, true, 0).dropped);
        // Output that the collector itself lost is a gap too.
        log.lose("chatty");
        assert!(log.read(next, 10_000, true, 0).dropped);
    }

    #[test]
    fn reading_continues_from_a_crashed_run_into_the_next() {
        let (first, second, third) = (RunLog::default(), RunLog::default(), RunLog::default());
        first.push("web", Stdout, b"start\nboom\n", 0);
        let runs = [(first.clone(), true), (second.clone(), false)];
        let page = read_runs(&runs[..1], None, 10_000, 0).unwrap();
        assert_eq!(page.runs[0].lines.len(), 2);
        let end = page.next;

        second.push("web", Stdout, b"start again\n", 0);
        let page = read_runs(&runs, Some(end), 10_000, 0).unwrap();
        assert!(!page.dropped && page.runs[0].exited && !page.runs[1].exited);
        assert!(page.runs[0].lines.is_empty());
        assert_eq!(page.runs[1].lines[0].text, "start again");
        assert_eq!(page.next.run, second.id());

        // A small budget stops inside the first run, not at the second.
        let page = read_runs(&runs, None, 1, 0).unwrap();
        assert!(page.more && page.runs.len() == 1 && page.next.run == first.id());

        // The run is gone: start at the next one and say so.
        third.push("web", Stdout, b"third\n", 0);
        let runs = [(second, true), (third, false)];
        let page = read_runs(&runs, Some(end), 10_000, 0).unwrap();
        assert!(page.dropped);
        assert_eq!(page.runs.len(), 2);
        assert_eq!(page.runs[0].lines[0].text, "start again");
        assert!(read_runs(&[], Some(end), 10_000, 0).is_none());

        // A cursor of another process says nothing about these runs.
        let elsewhere = LogPosition {
            run: Uuid::max(),
            next: 5,
        };
        let page = read_runs(&runs, Some(elsewhere), 10_000, 0).unwrap();
        assert!(page.dropped && page.runs.len() == 2);
    }

    #[test]
    fn a_reader_never_returns_to_a_run_before_its_own() {
        let (kept, lost, next) = (RunLog::default(), RunLog::default(), RunLog::default());
        kept.push("web", Stderr, b"boom\n", 0);
        lost.push("web", Stdout, b"start again\n", 0);
        next.push("web", Stdout, b"and again\n", 0);
        let before = read_runs(&[(kept.clone(), true)], None, 10_000, 0).unwrap();
        let both = [(kept.clone(), true), (lost, false)];
        let inside = read_runs(&both, Some(before.next), 10_000, 0).unwrap();
        assert_eq!(inside.runs[1].lines[0].text, "start again");

        // The second run was stopped and not kept. What is left was read.
        kept.lose_next_run();
        let left = [(kept.clone(), true)];
        let gone = read_runs(&left, Some(inside.next), 10_000, 0).unwrap();
        assert!(gone.dropped && gone.runs.is_empty() && !gone.more);
        assert!(gone.within_limit(10_000));
        let quiet = read_runs(&left, Some(gone.next), 10_000, 0).unwrap();
        assert!(!quiet.dropped && quiet.runs.is_empty());

        // A third run is new to a reader of the second and of the first.
        let runs = [(kept, true), (next, false)];
        let page = read_runs(&runs, Some(quiet.next), 10_000, 0).unwrap();
        assert!(page.dropped && page.runs.len() == 1);
        assert_eq!(page.runs[0].lines[0].text, "and again");
        let page = read_runs(&runs, Some(before.next), 10_000, 0).unwrap();
        assert!(page.dropped && page.runs[0].lines.is_empty());
        assert_eq!(page.runs[1].lines[0].text, "and again");
        let page = read_runs(&runs, Some(page.next), 10_000, 0).unwrap();
        assert!(!page.dropped && page.runs[0].lines.is_empty());
    }
}
