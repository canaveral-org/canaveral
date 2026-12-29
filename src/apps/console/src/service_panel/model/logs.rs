//! Merge and retain the output of one service.

use std::{collections::BTreeMap, mem::size_of, ops::Range};

use canaveral_sdk::types::{
    Id, Node, ServiceLogLineStream, ServiceLogs, ServiceReplicaLogsState, ServiceResource,
};

const MAX_ROWS: usize = 20_000;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(PartialEq, Eq)]
pub(in crate::service_panel) struct Sources {
    pub copies: u64,
    pub containers: Vec<String>,
    pub machines: BTreeMap<Id, String>,
}

impl Sources {
    pub fn new(service: &ServiceResource, nodes: &[Node]) -> Self {
        let config = &service.spec.workload.config;
        Self {
            copies: config.replicas,
            containers: config
                .containers
                .iter()
                .map(|one| one.name.clone())
                .collect(),
            machines: nodes
                .iter()
                .map(|node| (node.id, node.name.clone()))
                .collect(),
        }
    }
}

/// The highest timestamp encountered so far in this copy, then copy and arrival order.
/// This gives the same order as merging the heads of each copy's queue, even
/// when a machine's clock went backwards or one copy arrives on a later page.
pub type Key = (u64, u64, u64);

pub struct Line {
    pub container: Box<str>,
    pub text: Box<str>,
    pub error: bool,
}

pub enum Entry {
    Restart,
    Line(Line),
}

pub struct Row {
    pub millis: Option<u64>,
    pub machine: Option<Id>,
    pub entry: Entry,
}

impl Row {
    fn bytes(&self) -> usize {
        size_of::<(Key, Self)>()
            + match &self.entry {
                Entry::Restart => 0,
                Entry::Line(line) => line.container.len() + line.text.len(),
            }
    }
}

#[derive(Default)]
pub struct CopyLog {
    pub state: Option<ServiceReplicaLogsState>,
    pub machine: Option<Id>,
    pub dropped: bool,
    run: Option<Id>,
    restart: Option<Key>,
    time: u64,
}

impl CopyLog {
    pub fn from_before(&self, row: &Row) -> bool {
        row.machine != self.machine
            || matches!(self.state, Some(ServiceReplicaLogsState::HostUnreachable))
    }
}

#[derive(Default)]
pub struct History {
    pub rows: BTreeMap<Key, Row>,
    pub copies: BTreeMap<u64, CopyLog>,
    pub trimmed: bool,
    pub serial: u64,
    pub containers: BTreeMap<Box<str>, usize>,
    bytes: usize,
}

impl History {
    /// Returns the copies whose availability changed. Lines are not announcements.
    pub fn add(&mut self, answer: ServiceLogs) -> Vec<u64> {
        let mut changed = Vec::new();
        for replica in answer.replicas {
            if replica.replica >= 32 {
                continue;
            }
            let copy = replica.replica;
            let mut log = self.copies.remove(&copy).unwrap_or_default();
            if log.state.as_ref() != Some(&replica.state)
                && (log.state.is_some() || replica.state != ServiceReplicaLogsState::Available)
            {
                changed.push(copy);
            }
            log.state = Some(replica.state);
            log.machine = replica.node_id;
            log.dropped |= replica.dropped;
            for run in replica.runs {
                let first = run.lines.first().map(|line| line.at_millis);
                if log.run.replace(run.id).is_some_and(|id| id != run.id) {
                    let row = Row {
                        millis: first,
                        machine: log.machine,
                        entry: Entry::Restart,
                    };
                    let key = self.insert(copy, &mut log, row);
                    log.restart = first.is_none().then_some(key);
                } else if let Some((key, millis)) = log.restart.zip(first) {
                    log.restart = None;
                    if let Some(mut row) = self.rows.remove(&key) {
                        row.millis = Some(millis);
                        log.time = log.time.max(millis);
                        self.rows.insert((log.time, copy, key.2), row);
                    }
                }
                for line in run.lines {
                    let row = Row {
                        millis: Some(line.at_millis),
                        machine: log.machine,
                        entry: Entry::Line(Line {
                            text: readable(&line.text).into_boxed_str(),
                            container: line.container.into_boxed_str(),
                            error: line.stream == ServiceLogLineStream::Stderr,
                        }),
                    };
                    self.insert(copy, &mut log, row);
                }
            }
            self.copies.insert(copy, log);
        }
        changed
    }

    fn insert(&mut self, copy: u64, log: &mut CopyLog, row: Row) -> Key {
        log.time = log.time.max(row.millis.unwrap_or_default());
        self.serial += 1;
        let key = (log.time, copy, self.serial);
        self.bytes += row.bytes();
        if let Entry::Line(line) = &row.entry {
            *self.containers.entry(line.container.clone()).or_default() += 1;
        }
        self.rows.insert(key, row);
        while self.rows.len() > MAX_ROWS || self.bytes > MAX_BYTES {
            let (_, row) = self.rows.pop_first().expect("over the retention limit");
            self.bytes -= row.bytes();
            if let Entry::Line(line) = row.entry {
                let count = self
                    .containers
                    .get_mut(&line.container)
                    .expect("retained container");
                *count -= 1;
                if *count == 0 {
                    self.containers.remove(&line.container);
                }
            }
            self.trimmed = true;
        }
        key
    }
}

/// Decode in one pass so a literal backslash cannot create a new escape.
fn readable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chunks = text.split('\\');
    out.push_str(chunks.next().unwrap_or_default());
    for chunk in chunks {
        if let Some(rest) = chunk.strip_prefix("u{9}") {
            out.push('\t');
            out.push_str(rest);
        } else if let Some(rest) = chunk.strip_prefix("u{5c}") {
            out.push('\\');
            out.push_str(rest);
        } else {
            out.push('\\');
            out.push_str(chunk);
        }
    }
    out
}

#[derive(Default)]
pub struct Filter {
    pub copy: Option<u64>,
    pub container: Option<String>,
    search: String,
}

impl Filter {
    pub fn search(&mut self, text: &str) {
        self.search = text.to_lowercase();
    }

    pub fn searching(&self) -> bool {
        !self.search.is_empty()
    }

    pub fn shows(&self, key: Key, row: &Row) -> bool {
        if self.copy.is_some_and(|copy| copy != key.1) {
            return false;
        }
        match &row.entry {
            Entry::Restart => !self.searching(),
            Entry::Line(line) => {
                self.container
                    .as_deref()
                    .is_none_or(|name| name == &*line.container)
                    && (!self.searching() || line.text.to_lowercase().contains(&self.search))
            }
        }
    }

    /// Byte ranges in the original text, including characters whose lowercase
    /// form is more than one Unicode scalar.
    pub fn highlights(&self, text: &str) -> Vec<Range<usize>> {
        if !self.searching() {
            return Vec::new();
        }
        let lower = text.to_lowercase();
        let mut hits = lower.match_indices(&self.search).peekable();
        let mut chars = text.char_indices().peekable();
        let mut at = 0;
        let mut marks: Vec<Range<usize>> = Vec::new();
        while let (Some((start, _)), Some((index, ch))) = (hits.peek(), chars.next()) {
            let end = at + ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            let next = chars.peek().map_or(text.len(), |&(next, _)| next);
            if *start < end {
                match marks.last_mut() {
                    Some(last) if last.end == index => last.end = next,
                    _ => marks.push(index..next),
                }
                while hits
                    .peek()
                    .is_some_and(|(start, hit)| start + hit.len() <= end)
                {
                    hits.next();
                }
            }
            at = end;
        }
        marks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_sdk::types::{
        ServiceLogLine, ServiceLogRun, ServiceLogRunState, ServiceReplicaLogs,
    };

    fn line(at_millis: u64, text: &str) -> ServiceLogLine {
        ServiceLogLine {
            at_millis,
            container: "web".into(),
            partial: false,
            stream: ServiceLogLineStream::Stdout,
            text: text.into(),
        }
    }

    fn run(id: u128, lines: Vec<ServiceLogLine>) -> ServiceLogRun {
        ServiceLogRun {
            id: Id::from_u128(id),
            state: ServiceLogRunState::Running,
            lines,
        }
    }

    fn copy(replica: u64, runs: Vec<ServiceLogRun>) -> ServiceReplicaLogs {
        ServiceReplicaLogs {
            replica,
            node_id: None,
            state: ServiceReplicaLogsState::Available,
            dropped: false,
            runs,
        }
    }

    fn page(replicas: Vec<ServiceReplicaLogs>) -> ServiceLogs {
        ServiceLogs {
            cursor: "sample".into(),
            more: false,
            replicas,
        }
    }

    #[test]
    fn logs_merge_across_pages_without_reordering_a_copy() {
        let mut history = History::default();
        history.add(page(vec![copy(
            0,
            vec![run(1, vec![line(40, "a"), line(10, "b")])],
        )]));
        history.add(page(vec![copy(
            1,
            vec![run(2, vec![line(20, "c"), line(50, "d")])],
        )]));
        let ordered: Vec<_> = history
            .rows
            .values()
            .filter_map(|row| match &row.entry {
                Entry::Line(line) => Some(line.text.as_ref()),
                Entry::Restart => None,
            })
            .collect();
        assert_eq!(ordered, ["c", "a", "b", "d"]);
    }

    #[test]
    fn runs_and_missing_lines_survive_empty_reads() {
        let mut history = History::default();
        let mut first = copy(0, vec![run(1, vec![line(10, "first")]), run(2, vec![])]);
        first.dropped = true;
        history.add(page(vec![first]));
        assert!(history.copies[&0].dropped);
        assert!(matches!(
            history.rows.last_key_value().unwrap().1.entry,
            Entry::Restart
        ));
        history.add(page(vec![copy(0, vec![run(2, vec![line(20, "again")])])]));
        history.add(page(vec![copy(0, vec![run(2, vec![])])]));
        let rows: Vec<_> = history.rows.values().collect();
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[1].entry, Entry::Restart));
        assert_eq!(rows[1].millis, Some(20));
        assert!(history.copies[&0].dropped);
    }

    #[test]
    fn both_retention_limits_evict_the_oldest_rows() {
        for text in ["short".into(), "x".repeat(24_576)] {
            let count = if text.len() > 5 { 500 } else { MAX_ROWS + 5 };
            let mut history = History::default();
            let lines = (1..=count).map(|i| line(i as u64, &text)).collect();
            history.add(page(vec![copy(0, vec![run(1, lines)])]));
            assert!(history.trimmed);
            assert!(history.rows.len() <= MAX_ROWS);
            assert!(history.bytes <= MAX_BYTES);
            assert!(history.rows.first_key_value().unwrap().0 .0 > 1);
            assert_eq!(history.rows.last_key_value().unwrap().0 .0, count as u64);
            assert_eq!(history.containers["web"], history.rows.len());
        }
    }

    #[test]
    fn searches_ignore_case_and_highlight_original_characters() {
        let mut filter = Filter::default();
        let text = "Écho Iİ. ÉCHO";
        filter.search("écho");
        assert_eq!(filter.highlights(text), [0..5, 11..16]);
        filter.search("i");
        assert_eq!(
            filter.highlights(text),
            std::iter::once(6..9).collect::<Vec<_>>()
        );
        filter.search("nothing");
        assert!(filter.highlights(text).is_empty());
    }

    #[test]
    fn only_tabs_and_backslashes_are_unescaped() {
        assert_eq!(
            readable(r"\u{9}\u{5c}u{9} \u{1b}\u{200d}\u{a}"),
            "\t\\u{9} \\u{1b}\\u{200d}\\u{a}"
        );
    }
}
