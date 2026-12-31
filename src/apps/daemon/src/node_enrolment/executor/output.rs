use super::*;
use canaveral_container::{MemberOutput, RunLog, read_runs};
use canaverald::container_output::{LogRead, Slot, Tail};
use std::collections::{BTreeMap, VecDeque};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use canaveral_container::{Execution, OutputReader};
    use canaverald::container_output::Read;
    use std::sync::Mutex;

    pub(in crate::node_enrolment) struct HostOutput {
        reader: OutputReader,
        active: Mutex<BTreeMap<Slot, Execution>>,
        retained: Mutex<Retained>,
    }

    impl HostOutput {
        pub(in crate::node_enrolment::executor) fn new(reader: OutputReader) -> Self {
            Self {
                reader,
                active: Mutex::default(),
                retained: Mutex::default(),
            }
        }

        pub(in crate::node_enrolment::executor) fn register(
            &self,
            work: PermanentWork,
            execution: Execution,
        ) -> bool {
            let slot = slot(work);
            let mut active = self.active.lock().expect("active output");
            if active.len() < RETAINED_SLOTS || active.contains_key(&slot) {
                active.insert(slot, execution);
                true
            } else {
                false
            }
        }

        pub(in crate::node_enrolment::executor) fn stop(
            &self,
            work: PermanentWork,
            execution: Execution,
            retain: bool,
        ) {
            // A reader of lines must find this run in one place or the other.
            let mut retained = self.retained.lock().expect("retained output");
            let log = self.reader.log(execution);
            let members = self.reader.take(execution);
            let mut active = self.active.lock().expect("active output");
            let tracked = active.get(&slot(work)) == Some(&execution);
            if tracked {
                active.remove(&slot(work));
            }
            drop(active);
            if !tracked {
                return;
            }
            if !retain {
                return retained.lose(slot(work));
            }
            retained.stage(slot(work), execution.permit.into(), members, log);
        }

        pub(in crate::node_enrolment::executor) fn cleanup(
            &self,
            work: PermanentWork,
            execution: Execution,
            exited: bool,
        ) {
            let slot = slot(work);
            let mut active = self.active.lock().expect("active output");
            if active.get(&slot) == Some(&execution) {
                active.remove(&slot);
            }
            drop(active);
            self.retained.lock().expect("retained output").complete(
                slot,
                execution.permit.into(),
                exited,
            );
        }

        pub(in crate::node_enrolment) fn read(&self, request: Read) -> Tail {
            if let Some(log) = request.log {
                return self.lines(request.slot, log);
            }
            let retained = || {
                self.retained
                    .lock()
                    .expect("retained output")
                    .read(request.slot)
            };
            if request.prefer_exit {
                if let Some(tail) = retained() {
                    return tail;
                }
            }
            let active = self
                .active
                .lock()
                .expect("active output")
                .get(&request.slot)
                .copied();
            if let Some(execution) = active {
                let members = self.reader.snapshot(execution);
                if !members.is_empty() {
                    return Tail::Running { members };
                }
            }
            retained().unwrap_or(Tail::TailGone)
        }

        fn lines(&self, slot: Slot, log: LogRead) -> Tail {
            let retained = self.retained.lock().expect("retained output");
            let mut runs = retained.logs(slot);
            let active = self
                .active
                .lock()
                .expect("active output")
                .get(&slot)
                .copied();
            runs.extend(
                active
                    .and_then(|execution| self.reader.log(execution))
                    .map(|log| (log, false)),
            );
            drop(retained);
            lines(&runs, log)
        }

        /// The copies that run now, at most `RETAINED_SLOTS`.
        pub(in crate::node_enrolment::executor) fn running(&self) -> Vec<(Slot, Execution)> {
            self.active
                .lock()
                .expect("active output")
                .iter()
                .map(|(slot, execution)| (*slot, *execution))
                .collect()
        }

        pub(in crate::node_enrolment::executor) fn retained_slots(&self) -> Vec<Slot> {
            self.retained
                .lock()
                .expect("retained output")
                .exits
                .iter()
                .map(|exit| exit.slot)
                .collect()
        }

        pub(in crate::node_enrolment::executor) fn expire(&self, expired: Vec<Slot>) {
            self.retained
                .lock()
                .expect("retained output")
                .expire(&expired);
        }
    }

    fn slot(work: PermanentWork) -> Slot {
        Slot {
            object: work.object,
            generation: work.generation(),
            reservation_revision: work.permit.reservation_revision.unwrap_or_default(),
            replica: work.replica,
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) use live::HostOutput;

fn lines(runs: &[(RunLog, bool)], log: LogRead) -> Tail {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64);
    read_runs(runs, log.from, log.bytes as usize, now)
        .map_or(Tail::TailGone, |page| Tail::Log { page })
}

/// What the lines of exited runs may use together, whatever their number.
const RETAINED_LOG_BYTES: usize = 8 * 1024 * 1024;

struct Stopped {
    slot: Slot,
    members: Vec<MemberOutput>,
    log: Option<RunLog>,
}

#[derive(Default)]
struct Retained {
    // Cleanup can be retried after native tasks have already been destroyed.
    // Stage once and publish after the full cleanup cut succeeds.
    staging: BTreeMap<Uuid, Stopped>,
    exits: VecDeque<Stopped>,
}

impl Retained {
    fn stage(&mut self, slot: Slot, permit: Uuid, members: Vec<MemberOutput>, log: Option<RunLog>) {
        if !members.is_empty() && self.staging.len() < RETAINED_SLOTS {
            self.staging
                .entry(permit)
                .or_insert(Stopped { slot, members, log });
        } else {
            self.lose(slot);
        }
    }

    /// A run of this slot is not kept. A reader of the one before it must
    /// hear that.
    fn lose(&self, slot: Slot) {
        let kept = self.exits.iter().find(|exit| exit.slot == slot);
        if let Some(log) = kept.and_then(|exit| exit.log.as_ref()) {
            log.lose_next_run();
        }
    }

    fn complete(&mut self, slot: Slot, permit: Uuid, exited: bool) {
        let staged = self.staging.remove(&permit);
        if exited {
            if let Some(stopped) = staged {
                self.exits.retain(|previous| previous.slot != slot);
                if self.exits.len() == RETAINED_SLOTS {
                    self.exits.pop_front();
                }
                self.exits.push_back(Stopped { slot, ..stopped });
                self.bound_logs();
            }
        } else if staged.is_some() {
            self.lose(slot);
        }
    }

    /// Give up the lines of the oldest exits first. Their tails stay.
    fn bound_logs(&mut self) {
        let mut left = RETAINED_LOG_BYTES;
        for exit in self.exits.iter_mut().rev() {
            let cost = exit.log.as_ref().map_or(0, RunLog::cost);
            if cost > left {
                left = 0;
                exit.log = None;
            } else {
                left -= cost;
            }
        }
    }

    fn expire(&mut self, expired: &[Slot]) {
        self.exits.retain(|exit| !expired.contains(&exit.slot));
    }

    /// The stopped runs of a slot, oldest first, each with whether its exit
    /// is confirmed.
    fn logs(&self, slot: Slot) -> Vec<(RunLog, bool)> {
        let exits = self.exits.iter().map(|exit| (exit, true));
        let staging = self.staging.values().map(|stopped| (stopped, false));
        let mut logs: Vec<_> = exits
            .chain(staging)
            .filter(|(stopped, _)| stopped.slot == slot)
            .filter_map(|(stopped, exited)| Some((stopped.log.clone()?, exited)))
            .collect();
        logs.sort_by_key(|(log, _)| log.id());
        logs
    }

    fn read(&self, slot: Slot) -> Option<Tail> {
        self.exits
            .iter()
            .find(|exit| exit.slot == slot)
            .map(|exit| Tail::Exited {
                members: exit.members.clone(),
            })
    }
}

use crate::node_enrolment::output::RETAINED_SLOTS;

#[derive(Default)]
pub(super) struct Sweep(Option<tokio::time::Instant>);

impl Sweep {
    pub(super) fn retained(
        &mut self,
        now: tokio::time::Instant,
        list: impl FnOnce() -> Vec<Slot>,
    ) -> Vec<Slot> {
        if self.0.is_some_and(|next| now < next) {
            return Vec::new();
        }
        self.0 = Some(now + Duration::from_secs(30));
        list()
    }
}

/// What a control node understands. One that closes two session requests in
/// a row is on the previous version. One alone can be a broken connection.
#[derive(Default)]
pub(super) struct Version {
    previous: Option<tokio::time::Instant>,
    closed: bool,
}

impl Version {
    pub(super) fn session(&self, now: tokio::time::Instant) -> bool {
        self.previous.is_none_or(|until| now >= until)
    }

    pub(super) fn served(&mut self) {
        self.closed = false;
    }

    pub(super) fn closed(&mut self, now: tokio::time::Instant) {
        let second = self.closed;
        self.closed = !second;
        if second {
            // Ask again now and then, because control gets updated too.
            self.previous = Some(now + Duration::from_secs(30));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_container::StreamTail;

    #[test]
    fn two_closed_sessions_in_a_row_mean_the_previous_version() {
        let start = tokio::time::Instant::now();
        let mut version = Version::default();
        version.closed(start);
        assert!(version.session(start));
        version.served();
        version.closed(start);
        assert!(version.session(start));
        version.closed(start);
        assert!(!version.session(start + Duration::from_millis(29_999)));
        // Then it asks again, and needs two more to give up again.
        let later = start + Duration::from_secs(30);
        assert!(version.session(later));
        version.closed(later);
        assert!(version.session(later));
        version.closed(later);
        assert!(!version.session(later));
    }

    #[test]
    fn retained_sweep_runs_once_each_thirty_seconds() {
        let start = tokio::time::Instant::now();
        let mut sweep = Sweep::default();
        let stale = slot(1, 3);
        let list = || vec![stale];
        assert_eq!(sweep.retained(start, list), [stale]);
        assert!(
            sweep
                .retained(start + Duration::from_millis(29_999), list)
                .is_empty()
        );
        assert_eq!(
            sweep.retained(start + Duration::from_secs(30), list),
            [stale]
        );
        assert!(
            sweep
                .retained(start + Duration::from_secs(59), list)
                .is_empty()
        );
        assert_eq!(
            sweep.retained(start + Duration::from_secs(60), list),
            [stale]
        );
        let mut retained = Retained::default();
        let other = slot(1, 4);
        retained.exits.extend([stale, other].map(|slot| Stopped {
            slot,
            members: vec![],
            log: None,
        }));
        retained.expire(&[stale]);
        assert!(retained.read(stale).is_none());
        assert!(retained.read(other).is_some());
    }

    fn slot(project: u128, id: u128) -> Slot {
        Slot {
            object: Object {
                collection: Collection::Permanent {
                    project: ProjectScope {
                        organisation_id: Uuid::from_u128(project),
                        project_id: Uuid::from_u128(project + 1),
                    },
                    resource_kind: PermanentKind::Service,
                },
                id: Uuid::from_u128(id),
            },
            generation: 1,
            reservation_revision: 1,
            replica: 0,
        }
    }

    #[test]
    fn confirmed_natural_exit_resolves_to_the_retained_tail() {
        use crate::node_enrolment::output::confirmed_natural_exit_slot;

        let (_, dispatch) = crate::node_enrolment::executor::tests::fixture();
        let work = dispatch.work;
        let committed_slot = Slot {
            object: work.object,
            generation: work.generation(),
            reservation_revision: work.permit.reservation_revision.unwrap(),
            replica: work.replica,
        };
        let permit = Uuid::from_u128(10);
        let mut retained = Retained::default();
        let member = MemberOutput {
            member: "web".into(),
            stdout: StreamTail {
                text: String::new(),
                truncated: false,
            },
            stderr: StreamTail {
                text: "known stderr line\n".into(),
                truncated: false,
            },
        };
        retained.stage(committed_slot, permit, vec![member], None);
        assert!(retained.read(committed_slot).is_none());
        // The worker publishes the tail after local cleanup, before it reports
        // the terminal result to control.
        retained.complete(committed_slot, permit, true);

        let mut observation = ReplicaReport {
            permit_id: work.permit.id,
            replica: work.replica,
            generation: work.generation(),
            sequence: 1,
            state: ReplicaState::NotReady,
            exits: 1,
            restarts: 0,
            stop_evidence: None,
        };
        assert!(confirmed_natural_exit_slot(work, std::slice::from_ref(&observation)).is_none());
        observation.state = ReplicaState::Stopped;
        observation.stop_evidence = Some(StopEvidence::AbsenceConfirmed);
        let wrong_permit = ReplicaReport {
            permit_id: work.permit.id + 1,
            ..observation.clone()
        };
        assert!(confirmed_natural_exit_slot(work, &[wrong_permit]).is_none());
        let slot = confirmed_natural_exit_slot(work, &[observation]).expect("confirmed exit slot");
        assert_eq!(slot, committed_slot);
        let Some(Tail::Exited { members }) = retained.read(slot) else {
            panic!("expected retained exit tail");
        };
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].member, "web");
        assert!(members[0].stdout.text.is_empty());
        assert_eq!(members[0].stderr.text, "known stderr line\n");
    }

    #[test]
    fn exit_tail_is_scoped_and_published_only_after_confirmed_cleanup() {
        let mut retained = Retained::default();
        let correct = slot(1, 3);
        let permit = Uuid::from_u128(10);
        let tail = StreamTail {
            text: "known stderr line".into(),
            truncated: false,
        };
        let member = MemberOutput {
            member: "web".into(),
            stdout: tail.clone(),
            stderr: tail,
        };
        retained.stage(correct, permit, vec![member.clone()], None);
        assert!(retained.read(correct).is_none());
        retained.complete(correct, permit, false);
        assert!(retained.read(correct).is_none());
        retained.stage(correct, permit, vec![member.clone()], None);
        retained.complete(correct, permit, true);
        let Some(Tail::Exited { members }) = retained.read(correct) else {
            panic!("no exit tail");
        };
        assert_eq!(members[0].stderr.text, "known stderr line");
        assert!(retained.read(slot(2, 3)).is_none());
        assert!(
            retained
                .read(Slot {
                    generation: 2,
                    ..correct
                })
                .is_none()
        );
        assert!(
            retained
                .read(Slot {
                    replica: 1,
                    ..correct
                })
                .is_none()
        );
        assert!(
            retained
                .read(Slot {
                    reservation_revision: 2,
                    ..correct
                })
                .is_none()
        );
        for id in 0..RETAINED_SLOTS as u128 {
            let other = slot(1, id + 20);
            retained.stage(other, Uuid::from_u128(id + 100), vec![member.clone()], None);
            retained.complete(other, Uuid::from_u128(id + 100), true);
        }
        assert_eq!(retained.exits.len(), RETAINED_SLOTS);
        assert!(retained.read(correct).is_none());
    }

    #[test]
    fn lines_follow_a_crash_from_the_live_run_through_cleanup() {
        use canaveral_domain::container_output::{LOG_PAGE_BYTES, LogPosition, LogStream};
        let correct = slot(1, 3);
        let tail = || StreamTail {
            text: String::new(),
            truncated: false,
        };
        let member = || MemberOutput {
            member: "web".into(),
            stdout: tail(),
            stderr: tail(),
        };
        let read = |runs: &[(RunLog, bool)], from: Option<LogPosition>| {
            let bytes = LOG_PAGE_BYTES;
            match lines(runs, LogRead { from, bytes }) {
                Tail::Log { page } => Some(page),
                _ => None,
            }
        };
        let mut retained = Retained::default();
        let crashed = RunLog::default();
        crashed.push("web", LogStream::Stderr, b"boom\n", 0);
        let live = read(&[(crashed.clone(), false)], None).unwrap();
        crashed.push("web", LogStream::Stderr, b"trace\n", 0);

        // Between the stop and the confirmed cleanup the run stays readable,
        // so a reader that follows it neither restarts nor misses a line.
        let permit = Uuid::from_u128(10);
        retained.stage(correct, permit, vec![member()], Some(crashed));
        let stopped = read(&retained.logs(correct), Some(live.next)).unwrap();
        assert!(!stopped.dropped && !stopped.runs[0].exited);
        assert_eq!(stopped.runs[0].lines[0].text, "trace");
        retained.complete(correct, permit, true);
        let exited = read(&retained.logs(correct), Some(stopped.next)).unwrap();
        assert!(!exited.dropped && exited.runs[0].exited);
        assert!(exited.runs[0].lines.is_empty());

        // The next run ends without a confirmed exit, so it is not kept. A
        // reader in it does not get the first one again, and a reader of the
        // first one hears of the gap once another run starts.
        let killed = RunLog::default();
        killed.push("web", LogStream::Stdout, b"again\n", 0);
        let mut runs = retained.logs(correct);
        runs.push((killed.clone(), false));
        let inside = read(&runs, Some(exited.next)).unwrap();
        let permit = Uuid::from_u128(11);
        retained.stage(correct, permit, vec![member()], Some(killed));
        retained.complete(correct, permit, false);
        let gone = read(&retained.logs(correct), Some(inside.next)).unwrap();
        assert!(gone.dropped && gone.runs.is_empty());
        let mut runs = retained.logs(correct);
        runs.push((RunLog::default(), false));
        assert!(read(&runs, Some(exited.next)).unwrap().dropped);

        for other in [
            slot(2, 3),
            Slot {
                generation: 2,
                ..correct
            },
        ] {
            assert!(read(&retained.logs(other), None).is_none());
        }

        // Full logs of later exits push out the oldest lines, not the tails.
        for id in 0..RETAINED_SLOTS as u128 - 1 {
            let log = RunLog::default();
            for name in ["a", "b", "c"] {
                log.push(name, LogStream::Stdout, &b"\n".repeat(2000), 0);
            }
            let permit = Uuid::from_u128(id + 100);
            retained.stage(slot(1, id + 20), permit, vec![member()], Some(log));
            retained.complete(slot(1, id + 20), permit, true);
        }
        let used: usize = retained
            .exits
            .iter()
            .filter_map(|exit| exit.log.as_ref())
            .map(RunLog::cost)
            .sum();
        assert!(used <= RETAINED_LOG_BYTES, "{used}");
        assert!(read(&retained.logs(correct), None).is_none());
        assert!(retained.read(correct).is_some());
    }
}
