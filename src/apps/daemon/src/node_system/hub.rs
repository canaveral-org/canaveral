//! What this control node heard from machines, and the requests that wait
//! until a machine collects them.

use super::{Answer, Request, System};
use canaveral_domain::NodeActor;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::Duration,
};
use tokio::sync::{Notify, Semaphore, oneshot};
use uuid::Uuid;

/// How long a call of a machine waits for a request.
pub(super) const COLLECT_WAIT: Duration = Duration::from_secs(2);
/// How long a request waits for its machine, and then for the answer. Both
/// together stay below the time limit of an API request.
const DELIVERY_WAIT: Duration = Duration::from_secs(8);
const ANSWER_WAIT: Duration = Duration::from_secs(5);
/// A report is current for this many seconds.
pub const CURRENT: u64 = 60;
/// A machine that was silent for this long is forgotten.
const KEPT: u64 = 24 * 3600;
const WAITING: usize = 4;

/// A request that a machine collected.
pub struct Job {
    pub request: Request,
    pub answer: oneshot::Sender<Answer>,
}

struct Waiting {
    id: Uuid,
    job: Job,
}

struct Machine {
    system: System,
    heard: u64,
    waiting: VecDeque<Waiting>,
}

pub struct Hub {
    machines: Mutex<BTreeMap<NodeActor, Machine>>,
    wake: Notify,
    pub collecting: Semaphore,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            machines: Mutex::default(),
            wake: Notify::new(),
            collecting: Semaphore::new(64),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    Answered(Answer),
    /// No current report, so nothing can be asked.
    Unknown,
    /// The machine did not collect the request, and now never will.
    Undelivered,
    /// The machine collected the request, and may have done it.
    Unanswered,
}

/// Takes a request back when its caller stops waiting.
struct Withdraw<'a> {
    hub: &'a Hub,
    node: NodeActor,
    id: Uuid,
}

impl Withdraw<'_> {
    /// Whether the request was still waiting.
    fn now(&self) -> bool {
        let mut machines = self.hub.machines.lock().expect("node system hub");
        let Some(machine) = machines.get_mut(&self.node) else {
            return false;
        };
        let before = machine.waiting.len();
        machine.waiting.retain(|waiting| waiting.id != self.id);
        machine.waiting.len() < before
    }
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.now();
    }
}

impl Hub {
    pub fn record(&self, node: NodeActor, system: System, now: u64) {
        let mut machines = self.machines.lock().expect("node system hub");
        machines.retain(|_, machine| machine.heard + KEPT > now);
        match machines.get_mut(&node) {
            Some(machine) => {
                machine.system = system;
                machine.heard = now;
            }
            None => {
                machines.insert(
                    node,
                    Machine {
                        system,
                        heard: now,
                        waiting: VecDeque::new(),
                    },
                );
            }
        }
    }

    /// The last report of a machine and when it came.
    pub fn read(&self, node: NodeActor) -> Option<(System, u64)> {
        let machines = self.machines.lock().expect("node system hub");
        machines
            .get(&node)
            .map(|machine| (machine.system.clone(), machine.heard))
    }

    /// Hands a request to a machine and waits for what it says.
    pub async fn ask(&self, node: NodeActor, request: Request, now: u64) -> Outcome {
        let (answer, mut receiver) = oneshot::channel();
        let id = Uuid::new_v4();
        {
            let mut machines = self.machines.lock().expect("node system hub");
            let Some(machine) = machines
                .get_mut(&node)
                .filter(|machine| machine.heard + CURRENT >= now)
            else {
                return Outcome::Unknown;
            };
            // An older system would not understand it, and could not say so.
            if request
                .action()
                .is_some_and(|action| !machine.system.actions.iter().any(|known| known == action))
            {
                return Outcome::Answered(Answer::Unsupported);
            }
            if machine.waiting.len() == WAITING {
                return Outcome::Undelivered;
            }
            machine.waiting.push_back(Waiting {
                id,
                job: Job { request, answer },
            });
        }
        let withdraw = Withdraw {
            hub: self,
            node,
            id,
        };
        self.wake.notify_waiters();
        if let Ok(answer) = tokio::time::timeout(DELIVERY_WAIT, &mut receiver).await {
            return answer.map_or(Outcome::Unanswered, Outcome::Answered);
        }
        if withdraw.now() {
            return Outcome::Undelivered;
        }
        match tokio::time::timeout(ANSWER_WAIT, receiver).await {
            Ok(Ok(answer)) => Outcome::Answered(answer),
            _ => Outcome::Unanswered,
        }
    }

    /// The request that waits for a machine already.
    pub fn take(&self, node: NodeActor) -> Option<Job> {
        let mut machines = self.machines.lock().expect("node system hub");
        let waiting = machines.get_mut(&node)?.waiting.pop_front()?;
        Some(waiting.job)
    }

    /// The next request for a machine that calls now.
    pub async fn collect(&self, node: NodeActor) -> Option<Job> {
        tokio::time::timeout(COLLECT_WAIT, async {
            loop {
                // Listen before looking, so that no request is missed.
                let wake = self.wake.notified();
                tokio::pin!(wake);
                wake.as_mut().enable();
                if let Some(job) = self.take(node) {
                    return job;
                }
                wake.await;
            }
        })
        .await
        .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Order, tests::system};
    use super::*;

    const NODE: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 2,
    };
    const RESTART: Request = Request::Restart(Order {
        boot_id: Uuid::from_u128(3),
        operation_id: Uuid::from_u128(4),
    });

    #[tokio::test(start_paused = true)]
    async fn only_the_machine_itself_collects_its_request() {
        let hub = Hub::default();
        hub.record(NODE, system(3), 100);
        let earlier = NodeActor {
            incarnation: 1,
            ..NODE
        };
        let (outcome, ()) = tokio::join!(hub.ask(NODE, RESTART, 100), async {
            assert!(hub.collect(earlier).await.is_none());
            let job = hub.collect(NODE).await.unwrap();
            assert_eq!(job.request, RESTART);
            job.answer.send(Answer::Accepted).unwrap();
        });
        assert_eq!(outcome, Outcome::Answered(Answer::Accepted));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_nobody_collected_can_no_longer_be_collected() {
        let hub = Hub::default();
        hub.record(NODE, system(3), 100);
        assert_eq!(hub.ask(NODE, RESTART, 100).await, Outcome::Undelivered);
        assert!(hub.collect(NODE).await.is_none());

        // The same when the caller goes away.
        let gone = tokio::time::timeout(Duration::from_secs(1), hub.ask(NODE, RESTART, 100));
        assert!(gone.await.is_err());
        assert!(hub.collect(NODE).await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_collected_request_without_an_answer_may_have_happened() {
        for silent in [false, true] {
            let hub = Hub::default();
            hub.record(NODE, system(3), 100);
            let (outcome, ()) = tokio::join!(hub.ask(NODE, RESTART, 100), async {
                let job = hub.collect(NODE).await.unwrap();
                if silent {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
                drop(job);
            });
            assert_eq!(outcome, Outcome::Unanswered, "{silent}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_machine_without_a_current_report_is_not_asked() {
        let hub = Hub::default();
        assert_eq!(hub.ask(NODE, RESTART, 100).await, Outcome::Unknown);
        hub.record(NODE, system(3), 100);
        assert_eq!(
            hub.ask(NODE, RESTART, 101 + CURRENT).await,
            Outcome::Unknown
        );
        // It is forgotten when another machine reports a day later.
        let other = NodeActor {
            node_id: Uuid::from_u128(9),
            ..NODE
        };
        hub.record(other, system(5), 101 + KEPT);
        assert!(hub.read(NODE).is_none());
        assert_eq!(hub.read(other).unwrap().1, 101 + KEPT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_report_keeps_the_waiting_requests() {
        let hub = Hub::default();
        hub.record(NODE, system(3), 100);
        let (outcome, ()) = tokio::join!(hub.ask(NODE, RESTART, 100), async {
            tokio::task::yield_now().await;
            hub.record(NODE, system(3), 105);
            let job = hub.collect(NODE).await.unwrap();
            job.answer.send(Answer::Busy).unwrap();
        });
        assert_eq!(outcome, Outcome::Answered(Answer::Busy));
    }

    #[tokio::test]
    async fn a_machine_is_only_asked_what_it_knows() {
        let hub = Hub::default();
        let go_back = Request::GoBack(crate::node_system::GoBack {
            boot_id: Uuid::nil(),
            operation_id: Uuid::nil(),
            version: "6".into(),
        });
        let mut system = system(1);
        hub.record(NODE, system.clone(), 100);
        assert_eq!(
            hub.ask(NODE, go_back.clone(), 100).await,
            Outcome::Answered(Answer::Unsupported)
        );
        system.actions.push(crate::node_system::GO_BACK.into());
        hub.record(NODE, system, 100);
        let (outcome, ()) = tokio::join!(hub.ask(NODE, go_back.clone(), 100), async {
            let job = hub.collect(NODE).await.unwrap();
            assert_eq!(job.request, go_back);
            job.answer.send(Answer::Accepted).unwrap();
        });
        assert_eq!(outcome, Outcome::Answered(Answer::Accepted));
    }
}
