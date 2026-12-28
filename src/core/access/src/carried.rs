//! Targets on nodes that connect to this one. Such a node holds one line open for
//! each of its targets, and every call for the target travels over that line.

use super::rfb::{DisplayStream, View};
use super::{
    AgentConnection, CapabilityFuture, CapabilityProvider, CapabilityResult,
    HostCapabilityProvider, LifecycleProvider, ProviderBindings, TargetConnector,
    CAPABILITY_QUEUE_DEPTH,
};
use canaveral_capability::{
    Advertisement, DisplayFrames, DisplayOpen, Empty, Operation, Reply, Request, ViewId,
};
use canaveral_domain_environment::LeaseTarget;
use canaveral_domain_foundation::{ErrorCode, NodeActor};
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

/// How long a viewer waits before it looks again at a screen that did not change.
const LOOK_AGAIN: Duration = Duration::from_millis(250);
/// How long the end of a channel waits for its touches and keys to be let go.
const RELEASE: Duration = Duration::from_millis(500);
/// How many targets one node carries here at most.
const LINES: usize = 32;
/// Without a view of its own, a channel counts in the pixels of the largest one.
const LARGEST_VIEW: (u32, u32) = (1280, 1024);

/// What the node is asked to do with its target.
#[derive(Clone, Debug)]
pub enum Ask {
    /// `view` is the largest picture this channel looks at. Coordinates count its pixels.
    Call { request: Request, view: (u32, u32) },
    /// A PNG of the whole screen, no larger than this.
    Picture { width: u32, height: u32 },
    /// The channel ended: let go of what it still holds down.
    Release,
}

#[derive(Debug)]
pub enum Answer {
    Reply(Reply),
    Picture {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    Released,
}

pub struct Job {
    pub channel: Uuid,
    pub ask: Ask,
    pub answer: oneshot::Sender<CapabilityResult<Answer>>,
}

/// A node and a lease that it says it holds.
type Place = (NodeActor, Uuid);

struct Line {
    id: Uuid,
    offer: Advertisement,
    jobs: mpsc::Sender<Job>,
}

/// The connector and the provider of every target that another node carries.
#[derive(Default)]
pub struct CarriedTargets {
    lines: Mutex<BTreeMap<Place, Line>>,
    views: Mutex<BTreeMap<Uuid, Arc<View>>>,
}

/// One node's line for one target. Dropping it takes the target away.
pub struct Carrier {
    targets: Arc<CarriedTargets>,
    place: Place,
    id: Uuid,
    jobs: mpsc::Receiver<Job>,
}

impl Carrier {
    pub async fn next(&mut self) -> Option<Job> {
        self.jobs.recv().await
    }
}

impl Drop for Carrier {
    fn drop(&mut self) {
        let mut lines = self.targets.lines();
        if lines
            .get(&self.place)
            .is_some_and(|line| line.id == self.id)
        {
            lines.remove(&self.place);
        }
    }
}

fn place(target: LeaseTarget) -> Place {
    (target.node, target.scope.lease_id)
}

impl CarriedTargets {
    fn lines(&self) -> MutexGuard<'_, BTreeMap<Place, Line>> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn views(&self) -> MutexGuard<'_, BTreeMap<Uuid, Arc<View>>> {
        self.views.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the line of an authenticated node for one lease. A newer line of the same
    /// node replaces its older one. A line is only used for a lease that its own node
    /// holds, so a node that names the lease of another gets nothing and stops nobody.
    pub fn carry(
        self: &Arc<Self>,
        node: NodeActor,
        lease: Uuid,
        offer: Advertisement,
    ) -> CapabilityResult<Carrier> {
        let (sender, jobs) = mpsc::channel(CAPABILITY_QUEUE_DEPTH);
        let id = Uuid::new_v4();
        let mut lines = self.lines();
        let place = (node, lease);
        let held = lines
            .keys()
            .filter(|other| **other != place && other.0.node_id == node.node_id)
            .count();
        if held >= LINES {
            return Err(ErrorCode::CapabilityBusy);
        }
        lines.insert(
            place,
            Line {
                id,
                offer,
                jobs: sender,
            },
        );
        Ok(Carrier {
            targets: Arc::clone(self),
            place,
            id,
            jobs,
        })
    }

    /// What serves every target that has a line here.
    pub fn provider(self: &Arc<Self>) -> Arc<dyn HostCapabilityProvider> {
        Arc::new(Carried(Arc::clone(self)))
    }

    async fn ask(&self, target: LeaseTarget, channel: Uuid, ask: Ask) -> CapabilityResult<Answer> {
        let jobs = self
            .lines()
            .get(&place(target))
            .map(|line| line.jobs.clone())
            .ok_or(ErrorCode::CapabilityUnavailable)?;
        let (answer, answered) = oneshot::channel();
        jobs.send(Job {
            channel,
            ask,
            answer,
        })
        .await
        .map_err(|_| ErrorCode::CapabilityUnavailable)?;
        // The line can end with a call on its way: nobody knows whether that ran.
        answered
            .await
            .unwrap_or(Err(ErrorCode::CapabilityChannelLost))
    }

    async fn picture(
        &self,
        target: LeaseTarget,
        channel: Uuid,
        (width, height): (u32, u32),
    ) -> CapabilityResult<(u32, u32, Vec<u8>)> {
        match self
            .ask(target, channel, Ask::Picture { width, height })
            .await?
        {
            Answer::Picture {
                width: w,
                height: h,
                bytes,
            } if (1..=width).contains(&w) && (1..=height).contains(&h) => Ok((w, h, bytes)),
            _ => Err(ErrorCode::CapabilityChannelLost),
        }
    }

    fn open_view(&self, channel: Uuid, request: &Request) -> CapabilityResult<ViewId> {
        let args: DisplayOpen = request.args().map_err(super::contract_error)?;
        let id = request.mutation.ok_or(ErrorCode::InvalidRequest)?;
        let view = View::new(id, args.max_width, args.max_height)?;
        let mut views = self.views();
        if views.contains_key(&channel) {
            return Err(ErrorCode::CapabilityConflict);
        }
        views.insert(channel, view);
        Ok(ViewId { view: id })
    }

    fn close_view(&self, channel: Uuid, request: &Request) -> CapabilityResult<Empty> {
        let args: ViewId = request.args().map_err(super::contract_error)?;
        let mut views = self.views();
        if views
            .get(&channel)
            .is_none_or(|view| view.id() != args.view)
        {
            return Err(ErrorCode::CapabilityNotFound);
        }
        if let Some(view) = views.remove(&channel) {
            view.close(ErrorCode::CapabilityCancelled);
        }
        Ok(Empty {})
    }
}

/// What the capability API uses for the targets that other nodes carry.
pub struct CarriedConnector {
    pub targets: Arc<CarriedTargets>,
    /// Serves every target that has no line here.
    pub others: Arc<dyn TargetConnector>,
}

impl TargetConnector for CarriedConnector {
    fn connect(&self, target: LeaseTarget) -> CapabilityFuture<'_, AgentConnection> {
        self.others.connect(target)
    }

    fn reaches(&self, node: NodeActor) -> bool {
        let carries = self.targets.lines().keys().any(|(other, _)| *other == node);
        carries || self.others.reaches(node)
    }

    fn managed_agent_generation(&self, target: LeaseTarget) -> Option<NonZeroU64> {
        self.others.managed_agent_generation(target)
    }

    fn lifecycle(&self, target: LeaseTarget) -> Option<Arc<LifecycleProvider>> {
        self.others.lifecycle(target)
    }

    fn providers(&self, target: LeaseTarget) -> ProviderBindings {
        if !self.targets.lines().contains_key(&place(target)) {
            return self.others.providers(target);
        }
        let mut bindings = ProviderBindings::default();
        let provider = self.targets.provider();
        for operation in provider.advertisement(target).operations {
            bindings.bind(operation, Some(CapabilityProvider::Host(provider.clone())));
        }
        bindings
    }
}

struct Carried(Arc<CarriedTargets>);

impl HostCapabilityProvider for Carried {
    fn advertisement(&self, target: LeaseTarget) -> Advertisement {
        let lines = self.0.lines();
        lines.get(&place(target)).map_or_else(
            || Advertisement {
                managed_staging: false,
                version: canaveral_capability::VERSION,
                operations: Vec::new(),
                limits: Default::default(),
            },
            |line| line.offer.clone(),
        )
    }

    fn invoke(
        &self,
        target: LeaseTarget,
        channel: Uuid,
        request: Request,
    ) -> CapabilityFuture<'_, Reply> {
        Box::pin(async move {
            match request.operation {
                Operation::DisplayOpen => {
                    let view = self.0.open_view(channel, &request)?;
                    Ok(Reply::from_result(Ok(view)))
                }
                Operation::DisplayClose => {
                    let closed = self.0.close_view(channel, &request)?;
                    Ok(Reply::from_result(Ok(closed)))
                }
                _ => {
                    let view = self.0.views().get(&channel).map(|view| view.largest());
                    let view = view.unwrap_or(LARGEST_VIEW);
                    match self
                        .0
                        .ask(target, channel, Ask::Call { request, view })
                        .await?
                    {
                        Answer::Reply(reply) => Ok(reply),
                        _ => Err(ErrorCode::CapabilityChannelLost),
                    }
                }
            }
        })
    }

    fn open_display(
        &self,
        target: LeaseTarget,
        channel: Uuid,
        args: DisplayFrames,
    ) -> CapabilityFuture<'_, DisplayStream> {
        Box::pin(async move {
            if args.control == 0 {
                return Err(ErrorCode::InvalidRequest);
            }
            let view = self
                .0
                .views()
                .get(&channel)
                .filter(|view| view.id() == args.view)
                .cloned()
                .ok_or(ErrorCode::CapabilityNotFound)?;
            let (targets, largest) = (Arc::clone(&self.0), view.largest());
            DisplayStream::asking(view, args.cursor, move |seen| {
                let targets = Arc::clone(&targets);
                async move {
                    loop {
                        let picture = targets.picture(target, channel, largest).await?;
                        if seen.as_ref() != Some(&picture.2) {
                            return Ok(picture);
                        }
                        sleep(LOOK_AGAIN).await;
                    }
                }
            })
        })
    }

    fn disconnected(&self, target: LeaseTarget, channel: Uuid) -> CapabilityFuture<'_, ()> {
        Box::pin(async move {
            if let Some(view) = self.0.views().remove(&channel) {
                view.close(ErrorCode::CapabilityChannelLost);
            }
            let _ = timeout(RELEASE, self.0.ask(target, channel, Ask::Release)).await;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain_environment::LeaseScope;
    use canaveral_domain_foundation::ProjectScope;
    use serde_json::json;

    fn target(node: u128, lease: u128) -> LeaseTarget {
        LeaseTarget {
            scope: LeaseScope {
                project: ProjectScope {
                    organisation_id: Uuid::from_u128(2),
                    project_id: Uuid::from_u128(3),
                },
                request_id: Uuid::from_u128(4),
                lease_id: Uuid::from_u128(lease),
            },
            node: NodeActor {
                node_id: Uuid::from_u128(node),
                incarnation: 1,
            },
        }
    }

    fn carry(targets: &Arc<CarriedTargets>, target: LeaseTarget) -> CapabilityResult<Carrier> {
        let offer = Advertisement {
            managed_staging: false,
            version: canaveral_capability::VERSION,
            operations: vec![Operation::InputText, Operation::DisplayOpen],
            limits: Default::default(),
        };
        targets.carry(target.node, target.scope.lease_id, offer)
    }

    fn open(mutation: u64, side: u32) -> Request {
        let view = json!({"max_width": side, "max_height": side});
        Request::new(Operation::DisplayOpen, Some(mutation), view).unwrap()
    }

    #[tokio::test]
    async fn a_line_serves_only_the_lease_of_its_own_node() {
        let targets = Arc::new(CarriedTargets::default());
        let connector = CarriedConnector {
            targets: Arc::clone(&targets),
            others: Arc::new(crate::RefusingConnector),
        };
        let (own, foreign) = (target(1, 5), target(9, 5));
        assert!(!connector.reaches(own.node));
        let mut first = carry(&targets, own).unwrap();
        // Another node that names the same lease takes nothing over.
        let intruder = carry(&targets, foreign).unwrap();
        assert!(connector.reaches(own.node));
        // Only the lease with a line is served over it.
        assert!(!connector.providers(own).uses_guest());
        let other = target(1, 6);
        assert!(connector.providers(other).uses_guest());
        assert!(matches!(
            connector.connect(other).await,
            Err(ErrorCode::CapabilityUnavailable)
        ));
        drop(intruder);
        assert!(!connector.reaches(foreign.node));
        let answered = async {
            let job = first.next().await.unwrap();
            assert!(matches!(
                job.ask,
                Ask::Picture {
                    width: 7,
                    height: 8
                }
            ));
            let _ = job.answer.send(Ok(Answer::Picture {
                width: 7,
                height: 8,
                bytes: vec![1],
            }));
        };
        let (picture, ()) =
            tokio::join!(targets.picture(own, Uuid::from_u128(8), (7, 8)), answered);
        assert_eq!(picture.unwrap(), (7, 8, vec![1]));

        // The node came back: its new line counts, and the end of the old one takes
        // nothing away.
        let second = carry(&targets, own).unwrap();
        drop(first);
        assert!(connector.reaches(own.node));
        drop(second);
        assert!(!connector.reaches(own.node));
        assert!(matches!(
            targets.picture(own, Uuid::from_u128(8), (7, 8)).await,
            Err(ErrorCode::CapabilityUnavailable)
        ));

        let held: Vec<_> = (0..LINES)
            .map(|lease| carry(&targets, target(1, 100 + lease as u128)).unwrap())
            .collect();
        assert!(matches!(
            carry(&targets, own),
            Err(ErrorCode::CapabilityBusy)
        ));
        assert!(carry(&targets, target(9, 99)).is_ok());
        drop(held);
        assert!(carry(&targets, own).is_ok());
    }

    #[tokio::test]
    async fn a_call_that_the_line_loses_has_an_unknown_end() {
        let targets = Arc::new(CarriedTargets::default());
        let own = target(1, 5);
        let mut line = carry(&targets, own).unwrap();
        let provider = Carried(Arc::clone(&targets));
        let channel = Uuid::from_u128(8);
        let text = |mutation| {
            Request::new(Operation::InputText, Some(mutation), json!({"text": "abc"})).unwrap()
        };
        provider
            .invoke(own, channel, open(1, 300))
            .await
            .unwrap()
            .decode::<ViewId>()
            .unwrap();
        // One view for each channel.
        assert!(matches!(
            provider.invoke(own, channel, open(2, 400)).await,
            Err(ErrorCode::CapabilityConflict)
        ));
        let lost = async {
            let job = line.next().await.unwrap();
            // Its coordinates count the pixels of the view that the channel has open.
            assert!(matches!(
                job.ask,
                Ask::Call {
                    view: (300, 300),
                    ..
                }
            ));
            drop(job);
        };
        let (answer, ()) = tokio::join!(provider.invoke(own, channel, text(3)), lost);
        assert!(matches!(answer, Err(ErrorCode::CapabilityChannelLost)));
        let let_go = async {
            let job = line.next().await.unwrap();
            assert_eq!(job.channel, channel);
            assert!(matches!(job.ask, Ask::Release));
            let _ = job.answer.send(Ok(Answer::Released));
        };
        let (ended, ()) = tokio::join!(provider.disconnected(own, channel), let_go);
        ended.unwrap();
        assert!(targets.views().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_viewer_gets_a_picture_once_the_screen_has_changed() {
        let targets = Arc::new(CarriedTargets::default());
        let own = target(1, 5);
        let mut line = carry(&targets, own).unwrap();
        let provider = Carried(Arc::clone(&targets));
        let channel = Uuid::from_u128(8);
        provider.invoke(own, channel, open(1, 300)).await.unwrap();
        let frames = |view, control| DisplayFrames {
            view,
            cursor: 0,
            control,
        };
        for wrong in [frames(2, 1), frames(1, 0)] {
            assert!(provider.open_display(own, channel, wrong).await.is_err());
        }
        let mut stream = provider
            .open_display(own, channel, frames(1, 1))
            .await
            .unwrap();
        assert!(matches!(
            provider.open_display(own, channel, frames(1, 1)).await,
            Err(ErrorCode::CapabilityBusy)
        ));
        tokio::spawn(async move {
            // The same picture twice, then another.
            for shade in [1, 1, 1, 2] {
                let job = line.next().await.unwrap();
                let _ = job.answer.send(Ok(Answer::Picture {
                    width: 3,
                    height: 4,
                    bytes: vec![shade],
                }));
            }
        });
        for (sequence, shade) in [(1, 1), (2, 2)] {
            let frame = stream.next().await.unwrap();
            assert_eq!(frame.descriptor.sequence, sequence);
            assert_eq!((frame.descriptor.width, frame.descriptor.height), (3, 4));
            assert_eq!(frame.bytes, [shade]);
        }
        assert!(stream.next().await.is_err());
    }
}
