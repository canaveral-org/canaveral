//! What copies and machines used during the last hour, kept from one read to
//! the next. What was not measured stays unknown, and is never a zero.

use std::collections::BTreeMap;

use canaveral_sdk::types::{
    MetricsPoints, MetricsReason, MetricsSample, MetricsState, NodeMetrics, ServiceMetrics,
};

use super::map::Share;

/// How far back a chart goes, in seconds.
pub const WINDOW: u64 = 3600;
/// The seconds between two points.
pub const STEP: u16 = 10;
/// Numbers that are older than this did not come in as they should.
const LATE: u64 = 120;
/// From this share of its limit, something is close to it.
pub const CLOSE: f64 = 0.8;

/// What is measured, against a limit of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Processor,
    Memory,
    Received,
    Sent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Point {
    processor: Option<u64>,
    memory: Option<u64>,
    received: Option<u64>,
    sent: Option<u64>,
}

impl Point {
    fn get(self, measure: Measure) -> Option<u64> {
        match measure {
            Measure::Processor => self.processor,
            Measure::Memory => self.memory,
            Measure::Received => self.received,
            Measure::Sent => self.sent,
        }
    }
}

/// A line without a gap: when, as a share of the hour, and how much.
pub type Run = Vec<(f32, u64)>;

/// What one thing used: a copy of a service, or a machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct History {
    now: u64,
    latest: Option<MetricsSample>,
    /// Whether the latest numbers are of now.
    current: bool,
    /// By the moment each point starts.
    points: BTreeMap<u64, Point>,
}

impl History {
    /// Takes in a newer answer. Its points replace those of the same moment.
    pub fn add(
        &mut self,
        now: u64,
        state: MetricsState,
        latest: Option<MetricsSample>,
        points: Option<MetricsPoints>,
    ) {
        self.now = now;
        self.latest = latest;
        self.current = state == MetricsState::Current;
        if let Some(new) = points {
            let step = new.step_seconds.max(1);
            let length = [
                new.cpu_millicores.len(),
                new.memory_bytes.len(),
                new.network_receive_bytes_per_second.len(),
                new.network_send_bytes_per_second.len(),
            ]
            .into_iter()
            .max()
            .unwrap_or_default();
            let at = |values: &[Option<u64>], index| values.get(index).copied().flatten();
            let points = (0..length).map(|index| {
                let time = new.start.saturating_add(step.saturating_mul(index as u64));
                let point = Point {
                    processor: at(&new.cpu_millicores, index),
                    memory: at(&new.memory_bytes, index),
                    received: at(&new.network_receive_bytes_per_second, index),
                    sent: at(&new.network_send_bytes_per_second, index),
                };
                (time, point)
            });
            self.points.extend(points);
        }
        let oldest = now.saturating_sub(WINDOW);
        self.points.retain(|at, _| *at >= oldest);
    }

    /// The moment of the last point, which may have changed since.
    pub fn since(&self) -> Option<u64> {
        self.points.keys().next_back().copied()
    }

    pub fn is_known(&self) -> bool {
        self.latest.is_some() || !self.points.is_empty()
    }

    /// The last value, and whether it is of now.
    pub fn last(&self, measure: Measure) -> Option<(u64, bool)> {
        let latest = self.latest.as_ref()?;
        let value = match measure {
            Measure::Processor => latest.cpu_millicores,
            Measure::Memory => latest.memory_bytes,
            Measure::Received => latest.network_receive_bytes_per_second,
            Measure::Sent => latest.network_send_bytes_per_second,
        };
        Some((value?, self.current))
    }

    /// The most that was used in the hour.
    pub fn peak(&self, measure: Measure) -> Option<u64> {
        let values = self.points.values();
        values.filter_map(|point| point.get(measure)).max()
    }

    /// The lines of a chart. A moment without a number ends a line, and so
    /// does one that is missing.
    pub fn runs(&self, measure: Measure) -> Vec<Run> {
        self.runs_at(measure, self.now)
    }

    fn runs_at(&self, measure: Measure, end: u64) -> Vec<Run> {
        let start = end.saturating_sub(WINDOW);
        let mut runs: Vec<Run> = Vec::new();
        let mut before = None;
        for (at, point) in self.points.range(start..=end) {
            let Some(value) = point.get(measure) else {
                before = None;
                continue;
            };
            let place = at.saturating_sub(start) as f32 / WINDOW as f32;
            let place = (place.min(1.), value);
            match runs.last_mut() {
                Some(run) if before.is_some_and(|last| at - last <= u64::from(STEP)) => {
                    run.push(place);
                }
                _ => runs.push(vec![place]),
            }
            before = Some(*at);
        }
        runs
    }
}

/// What a machine used during the last hour, as parts of all that it has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineHour {
    history: History,
    processor: u64,
    memory: u64,
}

impl MachineHour {
    /// From when to read again.
    pub fn since(&self) -> Option<u64> {
        self.history.since()
    }

    /// Takes in the answer to a read from [`MachineHour::since`].
    pub fn add(&mut self, answer: NodeMetrics) {
        self.processor = answer.capacity.cpu_millicores;
        self.memory = answer.capacity.memory_bytes;
        self.history
            .add(answer.now, answer.state, answer.latest, answer.points);
    }

    /// Whether nothing was measured in the hour.
    pub fn is_empty(&self) -> bool {
        let of = |measure| self.peak(measure);
        of(Measure::Processor).is_none() && of(Measure::Memory).is_none()
    }

    fn whole(&self, measure: Measure) -> u64 {
        match measure {
            Measure::Processor => self.processor,
            Measure::Memory => self.memory,
            Measure::Received | Measure::Sent => 0,
        }
    }

    /// The most that was used at one moment. A machine that had more before
    /// than it has now cannot have used more than all of it.
    pub fn peak(&self, measure: Measure) -> Option<Share> {
        let whole = self.whole(measure);
        Share::new(self.history.peak(measure)?.min(whole), whole)
    }

    /// The lines of a chart as high as the whole machine, and none where the
    /// machine does not say how much it has.
    pub fn lines(&self, measure: Measure) -> Vec<Vec<(f32, f32)>> {
        let whole = self.whole(measure) as f32;
        if whole == 0. {
            return Vec::new();
        }
        let runs = self.history.runs(measure).into_iter();
        runs.map(|run| {
            let places = run.into_iter();
            places
                .map(|(at, used)| (at, (used as f32 / whole).min(1.)))
                .collect()
        })
        .collect()
    }

    /// For how many seconds nothing has come in, where that is longer than
    /// numbers take to arrive.
    pub fn silent(&self) -> Option<u64> {
        let silent = self.history.now.saturating_sub(self.since()?);
        (silent > LATE).then_some(silent)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct CopyUsage {
    replica: u64,
    reason: Option<MetricsReason>,
    message: Option<String>,
    history: History,
}

/// The last value to show, and whether it is of now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Last {
    pub replica: u64,
    pub value: u64,
    pub current: bool,
}

/// What each copy of a service used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    copies: Vec<CopyUsage>,
    now: u64,
    /// A copy got its first numbers in an answer about a part of the hour. It
    /// may have older ones.
    partly: bool,
}

impl Usage {
    /// From when to read again, as some copies may be behind the others.
    pub fn since(&self) -> Option<u64> {
        if self.partly {
            return None;
        }
        let copies = self.copies.iter();
        copies.filter_map(|copy| copy.history.since()).min()
    }

    /// Takes in the answer to a read from [`Usage::since`].
    pub fn add(&mut self, answer: ServiceMetrics) {
        self.now = answer.now;
        let whole = self.since().is_none();
        let mut partly = false;
        let mut known: BTreeMap<u64, _> = std::mem::take(&mut self.copies)
            .into_iter()
            .map(|copy| (copy.replica, copy.history))
            .collect();
        let copies = answer.copies.into_iter().map(|copy| {
            let mut history = known.remove(&copy.replica).unwrap_or_default();
            let first = history.since().is_none();
            history.add(answer.now, copy.state, copy.latest, copy.points);
            partly |= !whole && first && history.since().is_some();
            CopyUsage {
                replica: copy.replica,
                reason: copy.reason,
                message: copy.message,
                history,
            }
        });
        self.copies = copies.collect();
        self.partly = partly;
    }

    /// Whether anything was measured of any copy.
    pub fn is_known(&self) -> bool {
        self.copies.iter().any(|copy| copy.history.is_known())
    }

    pub fn by_copy(&self) -> impl Iterator<Item = (u64, &History)> {
        self.copies.iter().map(|copy| (copy.replica, &copy.history))
    }

    /// The copy that uses the most, of those whose numbers are of now, or of
    /// all when no number is.
    pub fn busiest(&self, measure: Measure) -> Option<Last> {
        let last = self.copies.iter().filter_map(|copy| {
            let (value, current) = copy.history.last(measure)?;
            Some(Last {
                replica: copy.replica,
                value,
                current,
            })
        });
        last.max_by_key(|last| (last.current, last.value))
    }

    /// The most that any copy used in the hour.
    pub fn peak(&self, measure: Measure) -> Option<u64> {
        let copies = self.copies.iter();
        copies.filter_map(|copy| copy.history.peak(measure)).max()
    }

    /// The lines of each copy.
    pub fn lines(&self, measure: Measure) -> Vec<(u64, Vec<Run>)> {
        let copies = self.copies.iter();
        copies
            .map(|copy| (copy.replica, copy.history.runs(measure)))
            .collect()
    }

    pub fn as_of(&self) -> u64 {
        self.now
    }

    /// Draws each service against the same end of the hour.
    pub fn lines_at(&self, measure: Measure, end: u64) -> Vec<(u64, Vec<Run>)> {
        self.copies
            .iter()
            .map(|copy| (copy.replica, copy.history.runs_at(measure, end)))
            .collect()
    }

    /// Why there are no numbers of now, in the words of the installation, with
    /// the copies that it is about. What the copies say themselves is left out,
    /// unless old numbers are shown that need it.
    pub fn messages(&self) -> Vec<(String, Vec<u64>)> {
        let mut messages: Vec<(String, Vec<u64>)> = Vec::new();
        for copy in &self.copies {
            let said = matches!(
                copy.reason,
                Some(
                    MetricsReason::Starting | MetricsReason::NotRunning | MetricsReason::NotPlaced
                )
            );
            let old = copy.history.latest.is_some();
            let Some(message) = copy.message.as_ref().filter(|_| old || !said) else {
                continue;
            };
            match messages.iter_mut().find(|(known, _)| known == message) {
                Some((_, copies)) => copies.push(copy.replica),
                None => messages.push((message.clone(), vec![copy.replica])),
            }
        }
        messages
    }

    pub fn copies(&self) -> usize {
        self.copies.len()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use Measure::{Memory, Processor};

    fn answer(now: u64, copies: Value) -> ServiceMetrics {
        serde_json::from_value(json!({ "now": now, "copies": copies })).unwrap()
    }

    fn copy(replica: u64, state: &str, latest: u64, start: u64, processor: Value) -> Value {
        let count = processor.as_array().unwrap().len();
        json!({
            "replica": replica, "state": state,
            "latest": { "at": start, "cpuMillicores": latest, "memoryBytes": 10 },
            "points": { "start": start, "stepSeconds": 10, "cpuMillicores": processor,
                        "memoryBytes": vec![10; count],
                        "networkReceiveBytesPerSecond": vec![0; count],
                        "networkSendBytesPerSecond": vec![0; count] },
        })
    }

    #[test]
    fn the_hour_of_a_machine_ends_where_it_went_silent() {
        let answer = |now: u64, start: u64, memory: Value| -> NodeMetrics {
            let processor = vec![500; memory.as_array().unwrap().len()];
            serde_json::from_value(json!({
                "nodeId": "4d000000-0000-4000-8000-000000000001", "now": now, "state": "current",
                "capacity": { "cpuMillicores": 1000, "memoryBytes": 100 },
                "points": { "start": start, "stepSeconds": 10, "cpuMillicores": processor,
                            "memoryBytes": memory,
                            "networkReceiveBytesPerSecond": vec![0; processor.len()],
                            "networkSendBytesPerSecond": vec![0; processor.len()] },
            }))
            .unwrap()
        };
        let mut hour = MachineHour::default();
        assert!(hour.is_empty());
        hour.add(answer(3630, 3600, json!([40, null, 90])));
        assert_eq!(hour.peak(Memory), Share::new(90, 100));
        assert_eq!(hour.peak(Processor), Share::new(500, 1000));
        assert_eq!(hour.silent(), None);
        // A moment that was not measured is a gap, and not a line to zero.
        let lines = hour.lines(Memory);
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0][0].1, lines[1][0].1), (0.4, 0.9));
        // Nothing newer came in, so the line ends before the chart does.
        hour.add(answer(4220, 3620, json!([90])));
        assert_eq!(hour.silent(), Some(600));
        let end = hour.lines(Memory).last().unwrap().last().unwrap().0;
        assert!((end - 3000. / 3600.).abs() < 0.001, "{end}");
        // A machine that had more memory before was at most full.
        let mut smaller = answer(4230, 4220, json!([40]));
        smaller.capacity.memory_bytes = 60;
        hour.add(smaller);
        assert_eq!(hour.peak(Memory), Share::new(60, 60));
        let lines = hour.lines(Memory).concat();
        assert!(lines.iter().all(|(_, used)| *used <= 1.), "{lines:?}");
        // One that does not say how much it has is not full.
        let mut unknown = answer(4240, 4230, json!([40]));
        unknown.capacity.memory_bytes = 0;
        hour.add(unknown);
        assert_eq!((hour.peak(Memory), hour.lines(Memory)), (None, Vec::new()));
        assert!(!hour.is_empty() && !hour.lines(Processor).is_empty());
        // After an hour nothing is left of it.
        let mut none = answer(7840, 0, json!([]));
        none.points = None;
        hour.add(none);
        assert!(hour.is_empty() && hour.silent().is_none());
    }

    #[test]
    fn newer_points_replace_and_follow_the_ones_kept() {
        let mut usage = Usage::default();
        assert_eq!(usage.since(), None);
        usage.add(answer(
            7230,
            json!([
                copy(0, "current", 3, 7200, json!([1, 2, 3])),
                copy(1, "current", 9, 7200, json!([9])),
            ]),
        ));
        // The copy that is behind decides, so that nothing of it is missed.
        assert_eq!(usage.since(), Some(7200));
        usage.add(answer(
            7240,
            json!([copy(0, "current", 5, 7220, json!([4, 5]))]),
        ));
        assert_eq!(usage.copies(), 1);
        let values: Vec<_> = usage.lines(Processor)[0].1[0]
            .iter()
            .map(|(_, value)| *value)
            .collect();
        assert_eq!(values, [1, 2, 4, 5]);
        // What is older than an hour goes.
        usage.add(answer(
            10_840,
            json!([copy(0, "current", 6, 10_830, json!([6]))]),
        ));
        assert_eq!(usage.lines(Processor)[0].1, [vec![(3590. / 3600., 6)]]);
    }

    #[test]
    fn a_copy_that_is_first_measured_later_gets_its_whole_hour() {
        let mut usage = Usage::default();
        let none = json!({ "replica": 1, "state": "none", "reason": "unreachable" });
        let first = copy(0, "current", 1, 7200, json!([1]));
        usage.add(answer(7205, json!([first, none])));
        assert_eq!(usage.since(), Some(7200));
        // Its machine is back, with numbers from before this answer too.
        let (first, second) = (
            copy(0, "current", 1, 7200, json!([1, 1])),
            copy(1, "current", 2, 7200, json!([2, 2])),
        );
        usage.add(answer(7215, json!([first, second])));
        assert_eq!(usage.since(), None);
        let second = copy(1, "current", 2, 7180, json!([2, 2, 2, 2]));
        usage.add(answer(7215, json!([first, second])));
        assert_eq!(usage.lines(Processor)[1].1[0].len(), 4);
        assert_eq!(usage.since(), Some(7210));
    }

    #[test]
    fn what_was_not_measured_is_a_gap_and_not_a_zero() {
        let mut usage = Usage::default();
        usage.add(answer(
            3600,
            json!([copy(0, "current", 5, 0, json!([1, 2, null, 4]))]),
        ));
        // Nothing at all is said of the moments between two answers.
        usage.add(answer(3600, json!([copy(0, "current", 5, 60, json!([5]))])));
        let lines = usage.lines(Processor);
        let values: Vec<Vec<u64>> = lines[0]
            .1
            .iter()
            .map(|run| run.iter().map(|(_, value)| *value).collect())
            .collect();
        assert_eq!(values, [vec![1, 2], vec![4], vec![5]]);
        assert_eq!(usage.peak(Processor), Some(5));
        assert_eq!(usage.lines(Memory)[0].1.len(), 2);
    }

    #[test]
    fn the_busiest_copy_is_one_with_numbers_of_now() {
        let mut usage = Usage::default();
        usage.add(answer(
            100,
            json!([
                copy(0, "outdated", 90, 60, json!([])),
                copy(1, "current", 20, 90, json!([])),
                copy(2, "current", 30, 90, json!([])),
            ]),
        ));
        let last = usage.busiest(Processor).unwrap();
        assert_eq!((last.replica, last.value, last.current), (2, 30, true));
        usage.add(answer(200, json!([copy(0, "outdated", 90, 60, json!([]))])));
        assert!(!usage.busiest(Processor).unwrap().current);

        // Without any number there is nothing to draw, only a reason.
        let old = "This machine does not measure use.";
        let none = |replica, reason: &str, message: &str| json!({ "replica": replica, "state": "none", "reason": reason, "message": message });
        usage.add(answer(
            300,
            json!([
                none(0, "not_measured", old),
                none(1, "not_placed", "It has no machine."),
                none(2, "later_reason", old),
            ]),
        ));
        assert_eq!(usage.busiest(Memory), None);
        assert_eq!(usage.messages(), [(old.to_owned(), vec![0, 2])]);
        // What was measured before is still of the last hour.
        let mut new = Usage::default();
        new.add(answer(300, json!([none(0, "not_measured", old)])));
        assert!(!new.is_known());
    }

    #[test]
    fn project_charts_use_one_end_even_when_services_answer_at_different_times() {
        let earlier = answer(
            8_000,
            json!([copy(0, "current", 7_900, 7_900, json!([42]))]),
        );
        let later = answer(
            8_100,
            json!([copy(0, "current", 7_900, 7_900, json!([42]))]),
        );
        let mut first = Usage::default();
        let mut second = Usage::default();
        first.add(earlier);
        second.add(later);
        let end = first.as_of().max(second.as_of());
        let processor = Measure::Processor;
        assert_ne!(first.lines(processor), second.lines(processor));
        let points = first.lines_at(processor, end);
        assert_eq!(points, second.lines_at(processor, end));
        assert_eq!(points[0].1[0][0].1, 42);
    }
}
