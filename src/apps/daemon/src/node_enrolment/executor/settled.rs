//! When this host asks control which finished containers it may forget, and
//! what the answer means for its container journal.

use super::*;
use canaveral_container as containers;
use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::time::Duration;

/// Ask once this many executions are finished: often enough that the journal
/// stays small, rarely enough that a quiet host never asks.
/// The native fixture asks for each one.
const BATCH: usize = if FIXTURE { 1 } else { 16 };
const PAUSE: Duration = Duration::from_secs(if FIXTURE { 1 } else { 10 });
/// After a failure, or an answer that left a whole batch open.
const LONG_PAUSE: Duration = Duration::from_secs(if FIXTURE { 2 } else { 60 });
const FIXTURE: bool = cfg!(feature = "native-host-fixture");

#[derive(Default)]
pub(super) struct Schedule {
    next: Option<std::time::Instant>,
    failing: bool,
}

impl Schedule {
    /// `finished` counts the finished executions on record, or `None` while
    /// the runtime is busy. It is asked only when no pause holds.
    pub(super) fn due(
        &self,
        now: std::time::Instant,
        finished: impl FnOnce() -> Option<usize>,
    ) -> bool {
        self.next.is_none_or(|at| now >= at) && finished().is_some_and(|count| count >= BATCH)
    }

    /// Records how many finished executions an answer left. A failure loses
    /// nothing, every record stays; it is named once until an answer helps.
    pub(super) fn record(&mut self, now: std::time::Instant, left: Result<usize, Failure>) {
        let pause = match &left {
            Ok(left) if *left < BATCH => PAUSE,
            _ => LONG_PAUSE,
        };
        self.next = Some(now + pause);
        let failing = left.is_err();
        match left {
            Err(error) if !self.failing => tracing::warn!(
                condition = "host_executor_finished_records_kept",
                %error,
                "control has not said which finished containers this host may forget; \
                 it keeps their records and asks again"
            ),
            Err(error) => tracing::debug!(
                condition = "host_executor_finished_records_kept",
                %error,
                "finished container records kept"
            ),
            Ok(_) => {}
        }
        self.failing = failing;
    }
}

pub(super) fn permit(number: u64) -> Result<containers::Id, Failure> {
    uuid::Uuid::from_u128(number.into())
        .try_into()
        .map_err(|_| local("host_executor_invalid_permit"))
}

/// The container execution a permit stands for, in the journal and in every
/// answer from control.
pub(super) fn execution(
    work: PermanentWork,
    assignment: Uuid,
) -> Result<containers::Execution, Failure> {
    let invalid = || local("host_executor_invalid_work");
    let id = |value: Uuid| containers::Id::try_from(value).map_err(|_| invalid());
    let project = work.object.collection.project().ok_or_else(invalid)?;
    Ok(containers::Execution {
        organisation: id(project.organisation_id)?,
        workload: id(assignment)?,
        generation: NonZeroU64::new(work.generation()).ok_or_else(invalid)?,
        slot: work.replica,
        node_incarnation: NonZeroU64::new(work.node().incarnation).ok_or_else(invalid)?,
        permit: permit(work.permit.id)?,
    })
}

/// The executions control may still ask about.
pub(super) fn open(works: Vec<PermanentWork>) -> Result<BTreeSet<containers::Execution>, Failure> {
    works
        .into_iter()
        .map(|work| {
            let assignment = canaveral_domain::permanent_assignment(work.object, work.replica);
            execution(work, assignment)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_enrolment::mesh::tests::conditions;

    #[test]
    fn a_host_asks_once_a_batch_has_finished_and_not_again_too_soon() {
        let start = std::time::Instant::now();
        let mut schedule = Schedule::default();
        assert!(!schedule.due(start, || Some(BATCH - 1)));
        // A busy runtime puts the question off.
        assert!(!schedule.due(start, || None));
        // A host that is full when this release starts asks at once.
        assert!(schedule.due(start, || Some(1025)));

        let early = Duration::from_millis(1);
        for (left, pause) in [(0, PAUSE), (BATCH, LONG_PAUSE)] {
            schedule.record(start, Ok(left));
            assert!(!schedule.due(start + pause - early, || panic!("counted during a pause")));
            assert!(schedule.due(start + pause, || Some(BATCH)));
        }
    }

    #[test]
    fn a_control_node_that_cannot_answer_is_named_once_and_asked_again() {
        let start = std::time::Instant::now();
        let mut schedule = Schedule::default();
        let warnings = |schedule: &mut Schedule, left: Result<usize, Failure>| {
            let ((), logged) = conditions(|| schedule.record(start, left));
            logged.iter().filter(|(level, _)| level == "WARN").count()
        };
        assert_eq!(warnings(&mut schedule, Err(Failure::Network)), 1);
        assert_eq!(warnings(&mut schedule, Err(Failure::Network)), 0);
        assert!(schedule.due(start + LONG_PAUSE, || Some(BATCH)));
        assert_eq!(warnings(&mut schedule, Ok(0)), 0);
        assert_eq!(warnings(&mut schedule, Err(Failure::Network)), 1);
    }

    #[test]
    fn an_open_permit_is_the_execution_its_dispatch_runs_as() {
        let (_, dispatch) = super::super::tests::fixture();
        let work = dispatch.work;
        let run = execution(work, dispatch.assignment_id).unwrap();
        assert_eq!(run.permit, permit(8).unwrap());
        assert_eq!(open(vec![work]).unwrap(), [run].into());
        // One row that names no execution voids the answer: the host would
        // otherwise forget what it could not match.
        let mut unnamed = work;
        unnamed.permit.id = 0;
        assert!(open(vec![work, unnamed]).is_err());
        assert!(permit(0).is_err());
    }
}
