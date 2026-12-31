//! Control's way to the agents of microVMs. A worker opens every connection:
//! control asks for one in its answer to the worker's next poll, and the
//! worker joins it to the agent inside the guest.

use super::*;
use canaveral_domain::LeaseTarget;
use canaverald::{AgentConnection, CapabilityFuture, TargetConnector, ephemeral_scheduler::Offers};
use std::{collections::BTreeMap, num::NonZeroU64, sync::Mutex, time::Instant};
use tokio::{net::TcpStream, sync::oneshot};

/// A worker polls each second. One that was silent this long is not reachable.
const REACHABLE: Duration = Duration::from_secs(10);

pub(super) type Channel = tokio_rustls::server::TlsStream<TcpStream>;

/// What control keeps in memory about the workers that run microVMs.
#[derive(Default)]
pub(crate) struct MicroVms {
    /// What can start now, simulators included. The API lists them.
    pub(crate) offers: Arc<Offers>,
    agents: Mutex<Agents>,
}

#[derive(Default)]
struct Agents {
    polled: BTreeMap<NodeActor, Instant>,
    wanted: BTreeMap<Uuid, Wanted>,
}

struct Wanted {
    node: NodeActor,
    lease_id: Uuid,
    asked: bool,
    channel: oneshot::Sender<Channel>,
}

/// One connection that control asks a worker to open.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentRequest {
    pub(super) ticket: Uuid,
    pub(super) lease_id: Uuid,
}

impl MicroVms {
    fn agents(&self) -> std::sync::MutexGuard<'_, Agents> {
        self.agents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Note that a worker polled, and take the connections it must open now.
    pub(super) fn polled(&self, node: NodeActor) -> Vec<AgentRequest> {
        let mut agents = self.agents();
        let now = Instant::now();
        agents
            .polled
            .retain(|_, at| now.saturating_duration_since(*at) < REACHABLE);
        agents.polled.insert(node, now);
        agents
            .wanted
            .iter_mut()
            .filter(|(_, wanted)| wanted.node == node && !wanted.asked)
            .map(|(ticket, wanted)| {
                wanted.asked = true;
                AgentRequest {
                    ticket: *ticket,
                    lease_id: wanted.lease_id,
                }
            })
            .collect()
    }

    /// Who waits for the connection that `node` opened. Only the worker that
    /// was asked can answer, once.
    pub(super) fn waiting(
        &self,
        node: NodeActor,
        ticket: Uuid,
    ) -> Option<oneshot::Sender<Channel>> {
        let mut agents = self.agents();
        if agents.wanted.get(&ticket)?.node != node {
            return None;
        }
        agents.wanted.remove(&ticket).map(|wanted| wanted.channel)
    }
}

/// Withdraws a connection nobody waits for any more.
struct Withdraw<'a>(&'a MicroVms, Uuid);

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.0.agents().wanted.remove(&self.1);
    }
}

impl TargetConnector for MicroVms {
    fn reaches(&self, node: NodeActor) -> bool {
        self.agents()
            .polled
            .get(&node)
            .is_some_and(|at| at.elapsed() < REACHABLE)
    }

    /// The caller bounds the wait.
    fn connect(&self, target: LeaseTarget) -> CapabilityFuture<'_, AgentConnection> {
        Box::pin(async move {
            if !self.reaches(target.node) {
                return Err(ErrorCode::CapabilityUnavailable);
            }
            let ticket = Uuid::new_v4();
            let (channel, opened) = oneshot::channel();
            self.agents().wanted.insert(
                ticket,
                Wanted {
                    node: target.node,
                    lease_id: target.scope.lease_id,
                    asked: false,
                    channel,
                },
            );
            let _withdraw = Withdraw(self, ticket);
            let unavailable = |_| ErrorCode::CapabilityUnavailable;
            let mut opened = opened.await.map_err(|_| ErrorCode::CapabilityUnavailable)?;
            // An agent starts with its generation.
            let generation = NonZeroU64::new(opened.read_u64().await.map_err(unavailable)?)
                .ok_or(ErrorCode::CapabilityUnavailable)?;
            let (reader, writer) = tokio::io::split(opened);
            Ok(AgentConnection {
                generation,
                reader: Box::new(reader),
                writer: Box::new(writer),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::LeaseScope;

    const WORKER: NodeActor = NodeActor {
        node_id: Uuid::from_u128(1),
        incarnation: 1,
    };

    #[tokio::test]
    async fn only_the_asked_worker_answers_and_an_abandoned_wait_is_withdrawn() {
        let control = MicroVms::default();
        let lease_id = Uuid::from_u128(5);
        let target = LeaseTarget {
            scope: LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                request_id: Uuid::from_u128(4),
                lease_id,
            },
            node: WORKER,
        };
        let others = [
            NodeActor {
                node_id: Uuid::from_u128(9),
                ..WORKER
            },
            NodeActor {
                incarnation: 2,
                ..WORKER
            },
        ];
        assert!(!control.reaches(WORKER));
        assert_eq!(control.polled(WORKER), []);
        assert!(control.reaches(WORKER));
        assert!(others.iter().all(|other| !control.reaches(*other)));

        let mut waiting = control.connect(target);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        for other in others {
            assert_eq!(control.polled(other), []);
        }
        let asked = control.polled(WORKER);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].lease_id, lease_id);
        assert_eq!(control.polled(WORKER), [], "a worker is asked once");
        for other in others {
            assert!(control.waiting(other, asked[0].ticket).is_none());
        }
        drop(waiting);
        assert!(control.waiting(WORKER, asked[0].ticket).is_none());

        let mut waiting = control.connect(target);
        assert!(futures_util::poll!(&mut waiting).is_pending());
        let ticket = control.polled(WORKER)[0].ticket;
        let channel = control.waiting(WORKER, ticket).unwrap();
        assert!(
            control.waiting(WORKER, ticket).is_none(),
            "a ticket is used once"
        );
        // The worker's connection broke before it arrived.
        drop(channel);
        assert_eq!(waiting.await.err(), Some(ErrorCode::CapabilityUnavailable));
    }
}
