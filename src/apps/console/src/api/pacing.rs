//! When a read starts, what a late answer or a failure does to what is shown,
//! and what ends a wait. There is no window and no request in here: `Live`
//! follows these rules for a screen, and the generated test of the shared
//! reads follows the same ones with a clock of its own.

use std::time::{Duration, Instant};

use canaveral_sdk::Error;

use super::{
    expired,
    followers::{Reason, Status},
    shared_reads::Asked,
};

/// Wait between successful reads, or before the first retry.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const SAFETY_INTERVAL: Duration = Duration::from_secs(60);
const ENTRY_FRESHNESS: Duration = Duration::from_secs(5);
const SUMMARY_INTERVAL: Duration = Duration::from_secs(30);
const UNSETTLED_INTERVAL: Duration = Duration::from_secs(5);
/// Between two reads of a list that only reports ask for.
pub(super) const REPORT_INTERVAL: Duration = Duration::from_secs(2);
/// The same on a screen that reads the lists of many projects.
pub(super) const OVERVIEW_REPORT_INTERVAL: Duration = Duration::from_secs(8);

/// Reconnect after transient errors, doubling the delay up to one minute.
/// The SDK parses and bounds the server's Retry-After header.
#[derive(Default)]
pub(super) struct Refresh {
    failures: u32,
    /// The time that the server asked to wait for.
    server: Option<Instant>,
}

impl Refresh {
    pub(super) fn next<T>(&mut self, answer: &Result<T, Error>, now: Instant) -> Option<Duration> {
        self.server = None;
        match answer {
            Ok(_) => {
                self.failures = 0;
                Some(REFRESH_INTERVAL)
            }
            Err(error) if !expired(error) && error.is_transient() => {
                let backoff = REFRESH_INTERVAL * (1 << self.failures);
                self.failures = (self.failures + 1).min(2);
                let retry_after = error.retry_after().unwrap_or_default();
                self.server = (!retry_after.is_zero()).then(|| now + retry_after);
                Some(backoff.max(retry_after))
            }
            Err(_) => {
                self.failures = 0;
                None
            }
        }
    }

    /// What is left of the wait that the server asked for.
    fn server_wait(&self, now: Instant) -> Option<Duration> {
        let left = self.server?.saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }

    pub(super) fn can_reload(&self, now: Instant) -> bool {
        self.server_wait(now).is_none()
    }

    fn backing_off(&self) -> bool {
        self.failures != 0
    }
}

/// Whether a screen drew the data since its last answer.
#[derive(Default)]
struct Sight {
    seen: bool,
    /// The next read is held back until a screen draws the data.
    held: bool,
    /// The screen opened again and shows what was read before it closed.
    returned: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// A timer that runs keeps running.
    Stay,
    /// Nothing is planned any more.
    Rest,
    Wait(Duration, Timer),
    Read(Round),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Timer {
    /// Something is due.
    Due,
    /// Nothing is known to have changed.
    Poll,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Round {
    /// Says that it is loading instead of what was shown.
    pub foreground: bool,
    /// A report asked for it, so lists that are not due keep their answer.
    pub reported: bool,
    pub polled: bool,
}

impl Next {
    const QUIET: Self = Self::Read(Round {
        foreground: false,
        reported: false,
        polled: false,
    });
    const FOREGROUND: Self = Self::Read(Round {
        foreground: true,
        reported: false,
        polled: false,
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Begin {
    /// Not now: nobody looks, or a read is out. It is due afterwards.
    Later,
    Now(Started),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Started {
    pub asked: Asked,
    pub after: u64,
    pub reported: bool,
    polled: bool,
    /// The least time between two requests for one list.
    pub pace: Option<Duration>,
}

/// What an answer does to what is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shows {
    Answer,
    /// It failed in a way that passes. What was read before stays known.
    Previous,
    /// Refused, or it does not exist: what was read before is no longer
    /// theirs to see.
    Nothing,
}

impl Shows {
    pub(super) fn of<T>(answer: &Result<T, Error>) -> Self {
        match answer {
            Ok(_) => Self::Answer,
            Err(error) if error.is_transient() => Self::Previous,
            Err(_) => Self::Nothing,
        }
    }
}

pub(super) struct Pacing {
    status: Option<Status>,
    /// A read is due.
    dirty: bool,
    /// It does not wait for the interval between reports.
    urgent: bool,
    /// Only an answer that was asked for after this mark is current.
    after: u64,
    started: Option<Asked>,
    /// When a list may be asked for that the last round passed over.
    turn: Option<Instant>,
    /// When the last good answer was asked for. None after a failure.
    answered: Option<Instant>,
    failed: bool,
    unsettled: bool,
    refresh: Refresh,
    sight: Option<Sight>,
    /// The wait after a read that succeeded.
    pub every: Duration,
    pub report_interval: Duration,
    pub shared: bool,
    pub totals: bool,
    pub directory: bool,
    pub once: bool,
}

impl Pacing {
    pub(super) fn new(shared: bool) -> Self {
        Self {
            status: None,
            dirty: false,
            urgent: false,
            after: 0,
            started: None,
            turn: None,
            answered: None,
            failed: false,
            unsettled: false,
            refresh: Refresh::default(),
            sight: None,
            every: REFRESH_INTERVAL,
            report_interval: REPORT_INTERVAL,
            shared,
            totals: false,
            directory: false,
            once: false,
        }
    }

    /// Another sign-in: nothing of the last one counts.
    pub(super) fn restart(&mut self) {
        self.dirty = false;
        self.urgent = false;
        self.after = 0;
        self.started = None;
        self.turn = None;
        self.answered = None;
        self.failed = false;
        self.unsettled = false;
        self.refresh = Refresh::default();
    }

    pub(super) fn only_while_seen(&mut self) {
        self.sight = Some(Sight::default());
    }

    pub(super) fn hidden(&self) -> bool {
        self.status.is_some_and(|status| !status.visible)
    }

    fn visible(&self) -> bool {
        self.status.is_some_and(|status| status.visible)
    }

    fn live(&self) -> bool {
        self.status.is_some_and(|status| status.live)
    }

    /// Whether a screen that opened again shows what was read before, until the
    /// read behind it answers.
    pub(super) fn catching_up(&self) -> bool {
        self.sight.as_ref().is_some_and(|sight| sight.returned)
    }

    /// Whether what is shown was asked for after the last own change.
    pub(super) fn answers_last_request(&self) -> bool {
        self.after == 0
    }

    pub(super) fn mark_due(&mut self, mark: u64) {
        self.after = mark;
    }

    /// Someone looks at the data or no longer does, a stream started or
    /// stopped, or a report came in. `due` says that a shared answer is.
    pub(super) fn watched(
        &mut self,
        status: Status,
        reason: Option<Reason>,
        (due, reading): (bool, bool),
        now: Instant,
    ) -> Next {
        if self.status.is_none() && !status.visible {
            return Next::Stay;
        }
        let previous = self.status.replace(status);
        let changed = previous != Some(status);
        if let Some(reason) = reason {
            self.dirty = true;
            self.urgent |= matches!(reason, Reason::Relist);
            // A report ends our own wait, never the one of the server.
            self.refresh.failures = 0;
        }
        if !status.visible {
            self.dirty |= reading;
            if let Some(sight) = &mut self.sight {
                *sight = Sight::default();
            }
            return Next::Rest;
        }
        if reading {
            return Next::Stay;
        }
        let age = self.age(now);
        let reopened = previous.map_or(age.is_some(), |before| !before.visible);
        if let Some(left) = self.refresh.server_wait(now) {
            return if reopened || self.dirty {
                self.dirty = true;
                Next::Wait(left, Timer::Due)
            } else {
                Next::Stay
            };
        }
        if reopened && self.failed {
            self.refresh = Refresh::default();
            return Next::FOREGROUND;
        }
        let interval = self.cadence();
        if reopened && self.due_after_absence(due, age, interval) {
            if let Some(sight) = &mut self.sight {
                sight.returned = age.is_some();
            }
            return self.when_seen(Next::QUIET);
        }
        if self.dirty {
            return self.after_event(now);
        }
        if changed && self.polls() {
            return age.map_or(Next::Stay, |age| {
                Next::Wait(interval.saturating_sub(age), Timer::Poll)
            });
        }
        if changed && !self.refresh.backing_off() {
            return Next::Rest;
        }
        Next::Stay
    }

    pub(super) fn cadence(&self) -> Duration {
        let status = self.status.unwrap_or_default();
        if self.unsettled {
            UNSETTLED_INTERVAL
        } else if self.every != REFRESH_INTERVAL {
            self.every
        } else if status.live || status.overview_only && status.surface_live && !self.totals {
            SAFETY_INTERVAL
        } else if status.overview_only {
            SUMMARY_INTERVAL
        } else {
            self.every
        }
    }

    fn age(&self, now: Instant) -> Option<Duration> {
        self.answered.map(|at| now.saturating_duration_since(at))
    }

    fn due_after_absence(&self, due: bool, age: Option<Duration>, interval: Duration) -> bool {
        let interval = self.entry_interval(interval);
        self.dirty
            || due
            || !self.once && age.map_or_else(|| self.refresh.backing_off(), |age| age >= interval)
    }

    fn entry_interval(&self, interval: Duration) -> Duration {
        if self.shared && !self.live() {
            interval.min(ENTRY_FRESHNESS)
        } else {
            interval
        }
    }

    fn polls(&self) -> bool {
        !self.once && (!self.directory || self.live())
    }

    fn when_seen(&mut self, next: Next) -> Next {
        match &mut self.sight {
            Some(sight) if !sight.seen => {
                sight.held = true;
                Next::Stay
            }
            _ => next,
        }
    }

    fn after_event(&mut self, now: Instant) -> Next {
        let next = self
            .turn
            .or_else(|| Some(self.started?.clock + self.report_interval));
        let until = next.filter(|_| !self.urgent).unwrap_or(now);
        let next = if now >= until {
            Next::Read(Round {
                reported: true,
                ..Round::default()
            })
        } else {
            Next::Wait(until - now, Timer::Due)
        };
        self.when_seen(next)
    }

    pub(super) fn rang(&mut self, timer: Timer, now: Instant) -> Next {
        if !self.visible() {
            self.dirty |= self.refresh.backing_off();
            return Next::Rest;
        }
        if let Some(left) = self.refresh.server_wait(now) {
            return Next::Wait(left, timer);
        }
        if self.dirty {
            return self.after_event(now);
        }
        self.when_seen(Next::Read(Round {
            polled: timer == Timer::Poll,
            ..Round::default()
        }))
    }

    /// The screen draws the data.
    pub(super) fn seen(&mut self, now: Instant) -> Next {
        let Some(sight) = &mut self.sight else {
            return Next::Stay;
        };
        sight.seen = true;
        if !std::mem::take(&mut sight.held) {
            Next::Stay
        } else if let Some(left) = self.refresh.server_wait(now) {
            Next::Wait(left, Timer::Due)
        } else if self.dirty {
            self.after_event(now)
        } else {
            Next::QUIET
        }
    }

    /// Reads again after an own change, which does not wait for the interval
    /// between reports.
    pub(super) fn changed(&mut self, foreground: bool, now: Instant) -> Next {
        match self.refresh.server_wait(now) {
            Some(left) => {
                self.dirty = true;
                Next::Wait(left, Timer::Due)
            }
            None if foreground => Next::FOREGROUND,
            None => Next::QUIET,
        }
    }

    /// Only a person who asks goes past the wait of the server.
    pub(super) fn try_again(&mut self) -> Next {
        self.refresh = Refresh::default();
        Next::FOREGROUND
    }

    pub(super) fn stale_without_watch(&self, age: Duration, now: Instant) -> bool {
        !self.live() && self.age(now).is_some_and(|since| since >= age)
    }

    /// Find reads what is older than `age`, and on opening also what is due
    /// or failed.
    pub(super) fn search(
        &mut self,
        age: Duration,
        reopening: bool,
        (due, reading): (bool, bool),
        now: Instant,
    ) -> Next {
        if !self.refresh.can_reload(now) {
            Next::Stay
        } else if reopening && self.failed {
            self.refresh = Refresh::default();
            Next::FOREGROUND
        } else if !reading && self.stale_without_watch(age, now) || reopening && due {
            if reopening {
                Next::QUIET
            } else {
                Next::FOREGROUND
            }
        } else {
            Next::Stay
        }
    }

    pub(super) fn begin(&mut self, round: Round, reading: bool, now: Instant) -> Begin {
        if self.hidden() {
            self.dirty = true;
            if round.foreground {
                self.failed = false;
            }
            return Begin::Later;
        }
        if self.shared && reading {
            self.dirty = true;
            self.urgent |= round.foreground;
            return Begin::Later;
        }
        let started = Started {
            asked: Asked::now(now),
            after: self.after,
            reported: round.reported,
            polled: round.polled,
            pace: (round.reported && !self.urgent).then_some(self.report_interval),
        };
        self.started = Some(started.asked);
        self.turn = None;
        self.dirty = false;
        self.urgent = false;
        if let Some(sight) = &mut self.sight {
            sight.held = false;
        }
        if round.foreground {
            self.failed = false;
            self.unsettled = false;
        }
        Begin::Now(started)
    }

    /// The round passed over a list that was read a moment ago.
    pub(super) fn passed_over(&mut self, until: Option<Instant>) {
        self.turn = until;
    }

    /// The answer is older than what is known already, so it is not shown.
    pub(super) fn outdated(&mut self, now: Instant) -> Next {
        self.dirty = true;
        self.after_event(now)
    }

    /// Takes in an answer that is shown, or a failure. A late answer is shown
    /// too, and leaves the read due.
    pub(super) fn finished<T>(
        &mut self,
        started: Started,
        asked: Asked,
        answer: &Result<T, Error>,
        unsettled: bool,
        due: bool,
        now: Instant,
    ) -> Next {
        if asked.order > self.after {
            self.after = 0;
        }
        let retry = (!self.once)
            .then(|| self.refresh.next(answer, now))
            .flatten();
        if self.shared {
            self.dirty = due;
        }
        if let Some(sight) = &mut self.sight {
            sight.seen = false;
            sight.returned = false;
        }
        let succeeded = answer.is_ok();
        self.failed = !succeeded;
        self.unsettled = succeeded && unsettled;
        self.answered = succeeded.then_some(asked.clock);
        let age = now.saturating_duration_since(asked.clock);
        let reused = asked.order < started.asked.order;
        if reused && self.dirty && !started.reported && !started.polled {
            self.urgent = true;
        }
        if self.hidden() {
            return Next::Rest;
        }
        if self.dirty && self.refresh.can_reload(now) {
            return self.after_event(now);
        }
        if !succeeded {
            return retry.map_or(Next::Rest, |delay| Next::Wait(delay, Timer::Due));
        }
        let interval = self.cadence();
        if reused && self.visible() && age >= self.entry_interval(interval) {
            Next::Wait(Duration::ZERO, Timer::Due)
        } else if self.polls() {
            let passed = if reused { age } else { Duration::ZERO };
            Next::Wait(interval.saturating_sub(passed), Timer::Poll)
        } else {
            Next::Rest
        }
    }
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::InvalidResponseError;

    use super::*;

    const LIVE: Status = Status {
        visible: true,
        live: true,
        surface_live: true,
        overview_only: false,
    };
    const ALONE: Status = Status {
        visible: true,
        live: false,
        surface_live: false,
        overview_only: false,
    };
    const HIDDEN: Status = Status {
        visible: false,
        live: false,
        surface_live: false,
        overview_only: false,
    };
    const IDLE: (bool, bool) = (false, false);

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    fn failed(status: u16, retry_after: Option<&str>) -> Result<(), Error> {
        Err(Error::InvalidResponse(InvalidResponseError {
            status,
            retry_after: retry_after.map(Into::into),
        }))
    }

    /// A screen with `status` that asked at `now` and got `answer` at once.
    fn answered(status: Status, answer: &Result<(), Error>, now: Instant) -> (Pacing, Next) {
        let mut pacing = Pacing::new(true);
        let _ = pacing.watched(status, None, IDLE, now);
        let next = read(&mut pacing, answer, now);
        (pacing, next)
    }

    fn read(pacing: &mut Pacing, answer: &Result<(), Error>, now: Instant) -> Next {
        let Begin::Now(started) = pacing.begin(Round::default(), false, now) else {
            panic!("nothing is out");
        };
        pacing.finished(started, started.asked, answer, false, false, now)
    }

    fn reads(next: Next) -> bool {
        matches!(next, Next::Read(_))
    }

    #[test]
    fn refresh_backoff_caps_resets_and_stops_for_permanent_failures() {
        let now = Instant::now();
        let mut refresh = Refresh::default();
        for wait in [15, 30, 60, 60] {
            assert_eq!(refresh.next(&failed(503, None), now), Some(seconds(wait)));
        }
        assert_eq!(refresh.next(&Ok(()), now), Some(REFRESH_INTERVAL));
        assert_eq!(
            refresh.next(&failed(503, None), now),
            Some(REFRESH_INTERVAL)
        );
        assert_eq!(refresh.next(&failed(401, None), now), None);
        assert_eq!(refresh.next(&failed(403, None), now), None);
    }

    #[test]
    fn a_report_ends_our_own_wait_and_not_the_one_of_the_server() {
        let now = Instant::now();
        let (mut pacing, next) = answered(LIVE, &failed(503, None), now);
        assert_eq!(next, Next::Wait(seconds(15), Timer::Due));
        let later = now + seconds(3);
        assert!(reads(pacing.watched(
            LIVE,
            Some(Reason::Report),
            IDLE,
            later
        )));

        let (mut pacing, next) = answered(LIVE, &failed(503, Some("20")), now);
        assert_eq!(next, Next::Wait(seconds(20), Timer::Due));
        for reason in [Reason::Report, Reason::Relist] {
            assert_eq!(
                pacing.watched(LIVE, Some(reason), IDLE, later),
                Next::Wait(seconds(17), Timer::Due)
            );
        }
        assert_eq!(
            pacing.changed(true, later),
            Next::Wait(seconds(17), Timer::Due),
            "an own change waits too"
        );
        let _ = pacing.watched(HIDDEN, None, IDLE, later);
        assert_eq!(
            pacing.watched(LIVE, None, IDLE, later),
            Next::Wait(seconds(17), Timer::Due),
            "and so does a screen that opens"
        );
        assert!(reads(pacing.rang(Timer::Due, now + seconds(20))));

        let (mut pacing, _) = answered(LIVE, &failed(503, Some("20")), now);
        assert_eq!(pacing.try_again(), Next::FOREGROUND);
    }

    #[test]
    fn a_failed_screen_reads_when_it_opens_again() {
        let now = Instant::now();
        for status in [503, 403] {
            let (mut pacing, _) = answered(ALONE, &failed(status, None), now);
            assert_eq!(pacing.watched(HIDDEN, None, IDLE, now), Next::Rest);
            assert_eq!(
                pacing.watched(ALONE, None, IDLE, now + seconds(1)),
                Next::FOREGROUND
            );
        }
    }

    #[test]
    fn find_reads_what_is_older_than_its_age_and_what_is_due_when_it_opens() {
        let now = Instant::now();
        let age = seconds(5);
        let (mut pacing, _) = answered(ALONE, &Ok(()), now);
        let four = now + seconds(4);
        assert_eq!(pacing.search(age, false, IDLE, four), Next::Stay);
        assert_eq!(pacing.search(age, true, IDLE, four), Next::Stay);
        assert_eq!(pacing.search(age, true, (true, false), four), Next::QUIET);
        let five = now + age;
        assert_eq!(pacing.search(age, false, IDLE, five), Next::FOREGROUND);
        assert_eq!(pacing.search(age, true, IDLE, five), Next::QUIET);
        assert_eq!(pacing.search(age, false, (false, true), five), Next::Stay);

        let (mut pacing, _) = answered(LIVE, &Ok(()), now);
        assert_eq!(pacing.search(age, true, IDLE, five), Next::Stay);
        let (mut pacing, _) = answered(ALONE, &failed(403, None), now);
        assert_eq!(pacing.search(age, false, IDLE, four), Next::Stay);
        assert_eq!(pacing.search(age, true, IDLE, four), Next::FOREGROUND);
    }

    #[test]
    fn an_overview_reads_a_first_report_at_once_and_then_every_eight_seconds() {
        let now = Instant::now();
        let (mut pacing, _) = answered(LIVE, &Ok(()), now);
        pacing.report_interval = OVERVIEW_REPORT_INTERVAL;
        let quiet = now + seconds(30);
        assert!(reads(pacing.watched(
            LIVE,
            Some(Reason::Report),
            IDLE,
            quiet
        )));
        let _ = read(&mut pacing, &Ok(()), quiet);
        let next = quiet + seconds(1);
        assert_eq!(
            pacing.watched(LIVE, Some(Reason::Report), IDLE, next),
            Next::Wait(seconds(7), Timer::Due)
        );
        assert_eq!(pacing.changed(true, next), Next::FOREGROUND);
        assert!(reads(pacing.watched(
            LIVE,
            Some(Reason::Relist),
            IDLE,
            next
        )));
    }

    #[test]
    fn a_list_that_was_passed_over_is_read_as_soon_as_it_may() {
        let now = Instant::now();
        let mut pacing = Pacing::new(true);
        pacing.report_interval = OVERVIEW_REPORT_INTERVAL;
        let _ = pacing.watched(LIVE, None, IDLE, now);
        let Begin::Now(started) = pacing.begin(Round::default(), false, now) else {
            panic!("nothing is out");
        };
        // Another screen asked for it five seconds ago.
        pacing.passed_over(Some(now + seconds(3)));
        assert_eq!(
            pacing.finished(started, started.asked, &Ok(()), false, true, now),
            Next::Wait(seconds(3), Timer::Due)
        );
        assert!(reads(pacing.rang(Timer::Due, now + seconds(3))));
    }

    #[test]
    fn data_that_nobody_draws_is_read_once_it_is_drawn() {
        let now = Instant::now();
        let (mut pacing, _) = answered(LIVE, &Ok(()), now);
        pacing.only_while_seen();
        let later = now + seconds(10);
        assert_eq!(
            pacing.watched(LIVE, Some(Reason::Report), IDLE, later),
            Next::Stay
        );
        assert!(reads(pacing.seen(later)));
    }

    #[test]
    fn only_a_failure_that_passes_leaves_what_was_read() {
        assert_eq!(Shows::of(&Ok::<_, Error>(())), Shows::Answer);
        assert_eq!(Shows::of(&failed(503, None)), Shows::Previous);
        for status in [403, 404] {
            assert_eq!(Shows::of(&failed(status, None)), Shows::Nothing);
        }
    }
}
