//! Merge and retain the output of one service.

use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    mem::size_of,
    ops::Range,
    sync::Arc,
};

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
    pub(crate) fn new(service: &ServiceResource, nodes: &[Node]) -> Self {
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    /// Before the oldest line that a machine has.
    Oldest,
    Lines,
    /// A machine sent its lines again. What it lost can be what is here.
    Perhaps,
}

pub enum Entry {
    Restart,
    Gap(Gap),
    Line(Line),
}

pub struct Row {
    pub millis: Option<u64>,
    pub machine: Option<Id>,
    pub entry: Entry,
}

impl Row {
    fn bytes(&self) -> usize {
        // Include the index entry and the shared row's two reference counts.
        size_of::<(Key, Arc<Self>)>()
            + size_of::<Self>()
            + 2 * size_of::<usize>()
            + match &self.entry {
                Entry::Restart | Entry::Gap(_) => 0,
                Entry::Line(line) => line.container.len() + line.text.len(),
            }
    }
}

#[derive(Default)]
pub struct CopyLog {
    pub state: Option<ServiceReplicaLogsState>,
    pub machine: Option<Id>,
    /// How many of its lines are kept.
    pub lines: usize,
    ends_in: Option<Gap>,
    has_position: bool,
    /// Each run so far, the current one last.
    runs: Vec<Id>,
    /// While its machine sends its lines again.
    here: Option<Here>,
    /// Restarts and gaps that no line followed yet. They move along with it.
    waiting: Vec<Key>,
    time: u64,
}

impl CopyLog {
    pub fn from_before(&self, row: &Row) -> bool {
        self.state.is_none()
            || row.machine != self.machine
            || matches!(self.state, Some(ServiceReplicaLogsState::HostUnreachable))
    }
}

#[derive(Default)]
pub struct History {
    pub rows: BTreeMap<Key, Arc<Row>>,
    pub copies: BTreeMap<u64, CopyLog>,
    pub trimmed: bool,
    pub serial: u64,
    pub containers: BTreeMap<Box<str>, usize>,
    bytes: usize,
}

#[derive(Default)]
pub struct PageChanges {
    pub added: Vec<Key>,
    pub moved: Vec<Key>,
    pub evicted: Vec<(Key, bool)>,
    pub availability: Vec<u64>,
    pub provenance_changed: bool,
}

/// The lines of the current run that are here, to know them when they come again.
#[derive(Default)]
struct Here {
    /// How often each mark is here.
    lines: HashMap<u64, u32>,
    /// One came again, so what comes next and is not here is new.
    met: bool,
}

/// Tells a line of a run from another one. The API gives lines no number.
fn mark(millis: u64, container: &str, error: bool, text: &str) -> u64 {
    let mut mark = DefaultHasher::new();
    (millis, container, error, text).hash(&mut mark);
    mark.finish()
}

impl History {
    /// The position was lost, so each machine starts again at its oldest line.
    /// Nothing leaves for that, because no machine may have it any more.
    pub fn replay(&mut self) {
        for log in self.copies.values_mut() {
            log.here = log.has_position.then(Here::default);
        }
        for (key, row) in &self.rows {
            let log = self.copies.get_mut(&key.1).expect("retained copy");
            let Some(here) = &mut log.here else {
                continue;
            };
            match (&row.entry, row.millis) {
                (Entry::Restart, _) => here.lines.clear(),
                (Entry::Line(line), Some(millis)) => {
                    let mark = mark(millis, &line.container, line.error, &line.text);
                    *here.lines.entry(mark).or_default() += 1;
                }
                _ => {}
            }
        }
    }

    pub fn add(&mut self, answer: ServiceLogs) -> PageChanges {
        // A line that is not newer than any row here had to make room before.
        let made_room = self.rows.first_key_value().filter(|_| self.trimmed);
        let made_room = made_room.map(|(key, _)| key.0);
        let mut changes = PageChanges::default();
        let mut seen = 0_u32;
        for replica in answer.replicas {
            if replica.replica >= 32 {
                continue;
            }
            let copy = replica.replica;
            seen |= 1 << copy;
            let mut log = self.copies.remove(&copy).unwrap_or_default();
            if log.state.as_ref() != Some(&replica.state)
                && (log.state.is_some() || replica.state != ServiceReplicaLogsState::Available)
            {
                changes.availability.push(copy);
            }
            changes.provenance_changed |= log.has_position
                && (log.machine != replica.node_id
                    || log.state.is_none()
                    || (log.state == Some(ServiceReplicaLogsState::HostUnreachable))
                        != (replica.state == ServiceReplicaLogsState::HostUnreachable));
            let available = replica.state == ServiceReplicaLogsState::Available;
            let mut gap = None;
            if available && replica.dropped {
                let missing = match (log.has_position, &log.here) {
                    (false, _) => Gap::Oldest,
                    (true, None) => Gap::Lines,
                    (true, Some(_)) => Gap::Perhaps,
                };
                let told = log
                    .ends_in
                    .is_some_and(|last| last == missing || missing == Gap::Perhaps);
                gap = (!told).then_some(missing);
            }
            log.has_position |= available;
            log.state = Some(replica.state);
            log.machine = replica.node_id;
            for mut run in replica.runs {
                let current = log.runs.last() == Some(&run.id);
                if let Some(here) = &mut log.here {
                    if !current && log.runs.contains(&run.id) {
                        // It was over before the current one began.
                        continue;
                    } else if !current {
                        here.lines.clear();
                        here.met = true;
                    }
                    run.lines.retain(|line| {
                        let error = line.stream == ServiceLogLineStream::Stderr;
                        let text = readable(&line.text);
                        let mark = mark(line.at_millis, &line.container, error, &text);
                        if let Some(count) = here.lines.get_mut(&mark).filter(|count| **count > 0) {
                            *count -= 1;
                            here.met = true;
                            return false;
                        }
                        here.met || made_room.is_none_or(|oldest| line.at_millis > oldest)
                    });
                }
                let first = run.lines.first().map(|line| line.at_millis);
                if let Some((missing, millis)) = gap.zip(first) {
                    gap = None;
                    let entry = Entry::Gap(missing);
                    self.insert(copy, &mut log, Some(millis), entry, &mut changes);
                }
                let restarted = !current && !log.runs.is_empty();
                if !current {
                    log.runs.push(run.id);
                }
                if restarted {
                    log.waiting.clear();
                    let key = self.insert(copy, &mut log, first, Entry::Restart, &mut changes);
                    log.waiting.extend(first.is_none().then_some(key));
                } else if let Some(millis) = first {
                    for key in std::mem::take(&mut log.waiting) {
                        let Some(row) = self.rows.remove(&key) else {
                            continue;
                        };
                        log.time = log.time.max(millis);
                        let next = (log.time, copy, key.2);
                        self.rows.insert(
                            next,
                            Arc::new(Row {
                                millis: Some(millis),
                                machine: row.machine,
                                entry: match row.entry {
                                    Entry::Gap(gap) => Entry::Gap(gap),
                                    _ => Entry::Restart,
                                },
                            }),
                        );
                        changes.moved.push(key);
                        changes.added.push(next);
                    }
                }
                for line in run.lines {
                    let entry = Entry::Line(Line {
                        text: readable(&line.text).into_boxed_str(),
                        container: line.container.into_boxed_str(),
                        error: line.stream == ServiceLogLineStream::Stderr,
                    });
                    self.insert(copy, &mut log, Some(line.at_millis), entry, &mut changes);
                }
            }
            // Nothing came after it yet, and a quiet copy may never say more.
            if let Some(gap) = gap {
                let key = self.insert(copy, &mut log, None, Entry::Gap(gap), &mut changes);
                log.waiting.push(key);
            }
            if available && !answer.more {
                log.here = None;
            }
            self.copies.insert(copy, log);
        }
        for (&copy, log) in &mut self.copies {
            if seen & (1 << copy) == 0 && log.state.take().is_some() {
                changes.provenance_changed = true;
            }
        }
        changes.added.retain(|key| self.rows.contains_key(key));
        changes.added.sort_unstable();
        changes.added.dedup();
        changes
    }

    fn insert(
        &mut self,
        copy: u64,
        log: &mut CopyLog,
        millis: Option<u64>,
        entry: Entry,
        changes: &mut PageChanges,
    ) -> Key {
        log.time = log.time.max(millis.unwrap_or_default());
        self.serial += 1;
        let key = (log.time, copy, self.serial);
        let row = Row {
            millis,
            machine: log.machine,
            entry,
        };
        self.bytes += row.bytes();
        log.ends_in = match row.entry {
            Entry::Gap(gap) => Some(gap),
            _ => None,
        };
        if let Entry::Line(line) = &row.entry {
            *self.containers.entry(line.container.clone()).or_default() += 1;
            log.lines += 1;
        }
        self.rows.insert(key, Arc::new(row));
        changes.added.push(key);
        while self.rows.len() > MAX_ROWS || self.bytes > MAX_BYTES {
            let (key, row) = self.rows.pop_first().expect("over the retention limit");
            self.bytes -= row.bytes();
            let is_line = matches!(row.entry, Entry::Line(_));
            if let Entry::Line(line) = &row.entry {
                let count = self
                    .containers
                    .get_mut(&line.container)
                    .expect("retained container");
                *count -= 1;
                if *count == 0 {
                    self.containers.remove(&line.container);
                }
                if key.1 == copy {
                    log.lines -= 1;
                } else {
                    let other = self.copies.get_mut(&key.1).expect("retained copy");
                    other.lines -= 1;
                }
            }
            changes.evicted.push((key, is_line));
            self.trimmed = true;
        }
        key
    }
}

/// The rows that a filter shows, and how many of them are lines.
pub fn collect_keys<'a>(
    filter: &Filter,
    rows: impl Iterator<Item = (Key, &'a Row)>,
) -> (Vec<Key>, usize) {
    let mut keys = Vec::new();
    let mut lines = 0;
    for (key, row) in rows {
        if filter.shows(key, row) {
            keys.push(key);
            lines += usize::from(matches!(row.entry, Entry::Line(_)));
        }
    }
    (keys, lines)
}

/// What a search `found` in the rows up to `serial`, as if it had read the
/// history of now.
pub fn brought_up(
    mut found: Vec<Key>,
    serial: u64,
    filter: &Filter,
    history: &History,
) -> (Vec<Key>, usize) {
    // A restart moves once its first line is known, so its key can be old.
    let is_line = |key: &Key| {
        matches!(
            history.rows.get(key).map(|row| &row.entry),
            Some(Entry::Line(_))
        )
    };
    found.retain(is_line);
    let mut lines = found.len();
    let later = history
        .rows
        .iter()
        .map(|(&key, row)| (key, &**row))
        .filter(|(key, row)| key.2 > serial || !matches!(row.entry, Entry::Line(_)));
    let (later, later_lines) = collect_keys(filter, later);
    lines += later_lines;
    found.extend(later);
    found.sort_unstable();
    (found, lines)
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

#[derive(Clone, Default, PartialEq, Eq)]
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
            Entry::Restart | Entry::Gap(_) => !self.searching(),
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
                Entry::Restart | Entry::Gap(_) => None,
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
        assert!(matches!(
            history.rows.first_key_value().unwrap().1.entry,
            Entry::Gap(Gap::Oldest)
        ));
        assert!(matches!(
            history.rows.last_key_value().unwrap().1.entry,
            Entry::Restart
        ));

        let mut empty = copy(0, vec![run(2, vec![])]);
        empty.dropped = true;
        // It shows at once, and only once while nothing follows it.
        history.add(page(vec![empty.clone()]));
        history.add(page(vec![empty]));
        assert_eq!(history.rows.len(), 4);
        assert!(matches!(
            history.rows.last_key_value().unwrap().1.entry,
            Entry::Gap(Gap::Lines)
        ));

        history.add(page(vec![copy(0, vec![run(2, vec![line(20, "again")])])]));
        let mut later = copy(0, vec![run(2, vec![line(30, "last")])]);
        later.dropped = true;
        history.add(page(vec![later]));
        history.add(page(vec![copy(0, vec![run(2, vec![line(40, "next")])])]));
        let rows: Vec<_> = history.rows.values().collect();
        assert_eq!(rows.len(), 8);
        assert!(matches!(rows[2].entry, Entry::Restart));
        assert_eq!(rows[2].millis, Some(20));
        for (index, time) in [(3, 20), (5, 30)] {
            assert!(matches!(rows[index].entry, Entry::Gap(Gap::Lines)));
            assert_eq!(rows[index].millis, Some(time));
            assert_eq!(rows[index + 1].millis, Some(time));
            assert!(matches!(rows[index + 1].entry, Entry::Line(_)));
        }
    }

    #[test]
    fn a_copy_that_disappears_leaves_its_lines_from_before() {
        let mut history = History::default();
        history.add(page(vec![copy(0, vec![run(1, vec![line(10, "first")])])]));
        let mut offline = copy(0, vec![]);
        offline.state = ServiceReplicaLogsState::HostUnreachable;
        history.add(page(vec![offline]));
        assert!(history.copies[&0].state.is_some());
        let changes = history.add(page(vec![copy(1, vec![])]));
        assert!(changes.provenance_changed);
        assert!(history.copies[&0].state.is_none());
        assert!(history.copies[&0].from_before(history.rows.first_key_value().unwrap().1));
    }

    fn told(history: &History) -> Vec<&str> {
        let rows = history.rows.values().map(|row| match &row.entry {
            Entry::Restart => "restart",
            Entry::Gap(Gap::Oldest) => "only the latest",
            Entry::Gap(Gap::Lines) => "missing",
            Entry::Gap(Gap::Perhaps) => "perhaps missing",
            Entry::Line(line) => &*line.text,
        });
        rows.collect()
    }

    fn dropped(mut copy: ServiceReplicaLogs) -> ServiceReplicaLogs {
        copy.dropped = true;
        copy
    }

    #[test]
    fn a_replay_adds_only_what_is_new() {
        let mut history = History::default();
        let old = || run(1, vec![line(10, "a"), line(20, "b")]);
        let kept = || run(2, vec![line(30, "c"), line(40, "d"), line(40, "d")]);
        history.add(page(vec![
            copy(0, vec![old(), kept()]),
            copy(1, vec![run(9, vec![line(15, "other")])]),
        ]));
        let before = ["a", "other", "b", "restart", "c", "d", "d"];
        assert_eq!(told(&history), before);

        // One machine does not answer, and the other one has the same lines.
        history.replay();
        let mut away = copy(1, vec![]);
        away.state = ServiceReplicaLogsState::HostUnreachable;
        history.add(page(vec![copy(0, vec![old(), kept()]), away.clone()]));
        assert_eq!(told(&history), before);

        // It lost a line in the middle, and the answer takes two pages. The
        // position is refused again between them.
        let rest = || run(2, vec![line(30, "c"), line(40, "d"), line(50, "e")]);
        for more in [true, false] {
            history.replay();
            let mut answer = page(vec![dropped(copy(0, vec![rest()])), away.clone()]);
            answer.more = more;
            history.add(answer);
        }
        let mut after = before.to_vec();
        after.extend(["perhaps missing", "e"]);
        // The second time, it can have lost something after "e" too.
        after.push("perhaps missing");
        assert_eq!(told(&history), after);

        // The other machine is back. Then an equal line is a new one.
        let again = || page(vec![copy(1, vec![run(9, vec![line(15, "other")])])]);
        history.add(again());
        assert_eq!(told(&history), after);
        history.add(again());
        assert_eq!(history.copies[&1].lines, 2);
    }

    #[test]
    fn a_replay_knows_a_new_run_and_a_clock_that_went_back() {
        for (at, text) in [(50, "new"), (100, "old")] {
            let mut history = History::default();
            history.add(page(vec![copy(0, vec![run(1, vec![line(100, "old")])])]));
            history.replay();
            history.add(page(vec![copy(0, vec![run(2, vec![line(at, text)])])]));
            assert_eq!(told(&history), ["old", "restart", text]);
        }
    }

    #[test]
    fn lines_lost_after_a_replay_are_told_apart() {
        let mut history = History::default();
        history.add(page(vec![copy(0, vec![run(1, vec![line(10, "a")])])]));
        history.replay();
        let lost = || page(vec![dropped(copy(0, vec![run(1, vec![])]))]);
        history.add(lost());
        assert_eq!(told(&history), ["a", "perhaps missing"]);
        for _ in 0..2 {
            history.add(lost());
            assert_eq!(told(&history), ["a", "perhaps missing", "missing"]);
        }
        history.replay();
        history.add(lost());
        assert_eq!(told(&history), ["a", "perhaps missing", "missing"]);
    }

    #[test]
    fn a_replay_does_not_bring_back_what_made_room() {
        let mut history = History::default();
        let lines = |from: u64| {
            run(
                1,
                (from..=MAX_ROWS as u64 + 5)
                    .map(|at| line(at, "x"))
                    .collect(),
            )
        };
        history.add(page(vec![copy(0, vec![lines(1)])]));
        assert!(history.trimmed);
        let first = *history.rows.first_key_value().unwrap().0;
        history.replay();
        assert!(
            history
                .add(page(vec![copy(0, vec![lines(1)])]))
                .added
                .is_empty()
        );
        assert_eq!(*history.rows.first_key_value().unwrap().0, first);

        // After a line that is here, one with an early time is a new one.
        history.replay();
        let mut sent = lines(MAX_ROWS as u64);
        sent.lines.push(line(1, "clock went back"));
        assert_eq!(history.add(page(vec![copy(0, vec![sent])])).added.len(), 1);
        assert_eq!(told(&history).last(), Some(&"clock went back"));
    }

    #[test]
    fn missing_lines_show_before_the_first_line_comes() {
        let mut history = History::default();
        history.add(page(vec![dropped(copy(0, vec![run(1, vec![])]))]));
        assert_eq!(told(&history), ["only the latest"]);
        history.add(page(vec![copy(0, vec![run(1, vec![line(10, "a")])])]));
        assert_eq!(told(&history), ["only the latest", "a"]);
    }

    #[test]
    fn a_search_counts_what_arrived_and_left_while_it_ran() {
        let mut history = History::default();
        history.add(page(vec![copy(
            0,
            vec![
                run(1, vec![line(10, "hit"), line(20, "miss")]),
                run(2, vec![]),
            ],
        )]));
        for text in ["hit", ""] {
            let mut filter = Filter::default();
            filter.search(text);
            let rows = |history: &History| {
                let rows = history.rows.iter().map(|(&key, row)| (key, row.clone()));
                rows.collect::<Vec<_>>()
            };
            let all = |history: &History| {
                let rows = rows(history);
                collect_keys(&filter, rows.iter().map(|(key, row)| (*key, &**row)))
            };
            let (found, _) = all(&history);
            let serial = history.serial;
            // The restart moves to its first line, a gap comes, and the
            // oldest line leaves.
            let mut later = copy(0, vec![run(2, vec![line(30, "hit"), line(40, "miss")])]);
            later.dropped = true;
            history.add(page(vec![later]));
            history.rows.pop_first();
            assert_eq!(brought_up(found, serial, &filter, &history), all(&history));
        }
    }

    #[test]
    fn each_copy_counts_the_lines_that_are_kept() {
        let mut history = History::default();
        let lines = |from: u64, count: u64| (from..from + count).map(|at| line(at, "x")).collect();
        history.add(page(vec![
            copy(0, vec![run(1, lines(1, 5))]),
            copy(1, vec![run(2, lines(100, 5))]),
        ]));
        assert_eq!([0, 1].map(|copy| history.copies[&copy].lines), [5, 5]);
        history.add(page(vec![copy(
            1,
            vec![run(2, lines(200, MAX_ROWS as u64 - 3))],
        )]));
        assert_eq!(
            [0, 1].map(|copy| history.copies[&copy].lines),
            [0, MAX_ROWS]
        );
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
            assert!(history.rows.first_key_value().unwrap().0.0 > 1);
            assert_eq!(history.rows.last_key_value().unwrap().0.0, count as u64);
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
