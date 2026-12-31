//! Several lost hosts at once: which virtual machine moves next.

use super::*;
use canaveral_domain::ProtectedHostLiveness;
use std::sync::Mutex;

const FIRST: NodeActor = NodeActor {
    node_id: Uuid::from_u128(1),
    incarnation: 1,
};
const SECOND: NodeActor = NodeActor {
    node_id: Uuid::from_u128(2),
    incarnation: 1,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
    Revoked(NodeActor),
    /// A virtual machine on this level moved.
    Moved(NodeActor, usize),
}

struct Host {
    revoked: bool,
    /// From when the survivors have shut this host out for certain.
    excluded: Option<Due>,
    /// The levels of its virtual machines, 0 the highest.
    vms: Vec<usize>,
}

struct World {
    hosts: BTreeMap<NodeActor, Host>,
    room: usize,
    /// How long a write takes to commit.
    commit: Duration,
    events: Vec<Event>,
}

struct Losses(Mutex<World>);

impl Losses {
    fn new(room: usize, first: &[usize], second: &[usize]) -> Self {
        let host = |vms: &[usize]| Host {
            revoked: false,
            excluded: Some(Due::now()),
            vms: vms.to_vec(),
        };
        Self(Mutex::new(World {
            hosts: [(FIRST, host(first)), (SECOND, host(second))].into(),
            room,
            commit: Duration::ZERO,
            events: Vec::new(),
        }))
    }

    fn with<T>(&self, change: impl FnOnce(&mut World) -> T) -> T {
        change(&mut self.0.lock().unwrap())
    }

    fn moved(&self) -> Vec<(NodeActor, usize)> {
        let moved = |event: &Event| match *event {
            Event::Moved(node, level) => Some((node, level)),
            Event::Revoked(_) => None,
        };
        self.with(|world| world.events.iter().filter_map(moved).collect())
    }

    fn step(&self, node: NodeActor, moves: bool) -> ReplacementStep {
        self.with(|world| {
            let host = world.hosts.get_mut(&node).unwrap();
            if !host.revoked {
                host.revoked = true;
                world.events.push(Event::Revoked(node));
                return ReplacementStep::Revoked;
            }
            if host.excluded.is_none_or(|at| Due::now() < at) {
                return ReplacementStep::WaitingForMesh;
            }
            host.vms.sort_unstable();
            let Some(level) = host.vms.first().copied() else {
                return ReplacementStep::Complete;
            };
            if !moves {
                return ReplacementStep::Ready(level);
            }
            if world.room == 0 {
                return ReplacementStep::Refused(ErrorCode::InsufficientFailoverReserve);
            }
            world.room -= 1;
            host.vms.remove(0);
            world.events.push(Event::Moved(node, level));
            ReplacementStep::Placed
        })
    }

    async fn write(&self, step: ReplacementStep) -> ReplacementStep {
        use ReplacementStep::{Placed, Refused, Revoked};
        let commit = self.with(|world| world.commit);
        if matches!(step, Revoked | Placed | Refused(_)) && !commit.is_zero() {
            tokio::time::sleep(commit).await;
        }
        step
    }
}

impl Control for Losses {
    async fn failover(&self) -> bool {
        true
    }

    async fn authority(&self) -> Option<LeaderCommandAuthority> {
        Some(super::cadence::authority())
    }

    async fn barrier(&self, _: LeaderCommandAuthority) -> bool {
        true
    }

    async fn prepare_wait(&self, _: LeaderCommandAuthority) {}

    async fn state(&self) -> Option<DetectorState> {
        let hosts = [FIRST, SECOND].map(|node| ProtectedHostObservation {
            node,
            execution: Uuid::from_u128(41),
            liveness: ProtectedHostLiveness::default(),
            host_only: true,
            profile_covers_inventory: true,
            loss_recorded: true,
            authority_closed: true,
        });
        Some((hosts.into(), None, true))
    }

    async fn propose(&self, _: LeaderCommandAuthority, _: Command) -> bool {
        unreachable!("both losses are recorded")
    }

    async fn loss_applied(&self, _: Command) -> bool {
        unreachable!("both losses are recorded")
    }

    async fn advance(&self, node: NodeActor, _: &mut ReplacementObservation) -> ReplacementStep {
        self.write(self.step(node, true)).await
    }

    async fn prepare(&self, node: NodeActor, _: &mut ReplacementObservation) -> ReplacementStep {
        self.write(self.step(node, false)).await
    }
}

fn due_in(detector: &Detector, node: NodeActor) -> Duration {
    detector.replacements[&node].due.unwrap() - Due::now()
}

#[tokio::test(start_paused = true)]
async fn vms_of_two_lost_hosts_move_by_level() {
    let store = Losses::new(3, &[1, 3], &[2, 0]);
    let mut detector = Detector::default();
    detector.advance_replacements(&store).await;
    // Both hosts are shut out before anything moves.
    let events = store.with(|world| world.events.clone());
    assert_eq!(events[..2], [Event::Revoked(FIRST), Event::Revoked(SECOND)]);
    // The last room goes to level 2, not to level 3 on the first host.
    assert_eq!(store.moved(), [(SECOND, 0), (FIRST, 1), (SECOND, 2)]);
    assert_eq!(due_in(&detector, FIRST), HEARTBEAT_INTERVAL);
    assert_eq!(due_in(&detector, SECOND), HEARTBEAT_INTERVAL);
}

/// Runs the detector's passes until a pass moves something.
async fn first_moves(store: &Losses) -> Vec<(NodeActor, usize)> {
    let mut detector = Detector::default();
    for _ in 0..100 {
        detector.advance_replacements(store).await;
        let moved = store.moved();
        if !moved.is_empty() {
            return moved;
        }
        tokio::time::sleep_until(detector.wake()).await;
    }
    panic!("nothing moved");
}

/// Writes take time, so the two hosts are shut out and asked a write apart.
/// They are ready at the same moment, and there is room for one.
#[tokio::test(start_paused = true)]
async fn hosts_that_wait_for_the_mesh_together_are_compared() {
    let store = Losses::new(1, &[3], &[0]);
    store.with(|world| {
        world.commit = Duration::from_millis(20);
        for host in world.hosts.values_mut() {
            host.excluded = Some(Due::now() + Duration::from_secs(3));
        }
    });
    assert_eq!(first_moves(&store).await, [(SECOND, 0)]);
}

/// The second host is ready just after the first one was asked. It takes its
/// turn after one move, not after all of them.
#[tokio::test(start_paused = true)]
async fn a_host_that_is_ready_a_moment_later_takes_the_next_turn() {
    let store = Losses::new(2, &[3, 3, 3], &[0]);
    let mut detector = Detector::default();
    store.with(|world| {
        world.commit = Duration::from_millis(20);
        for host in world.hosts.values_mut() {
            host.revoked = true;
        }
        world.hosts.get_mut(&SECOND).unwrap().excluded =
            Some(Due::now() + Duration::from_millis(10));
    });
    detector.advance_replacements(&store).await;
    assert_eq!(store.moved(), [(FIRST, 3), (SECOND, 0)]);
}

#[tokio::test(start_paused = true)]
async fn a_lost_host_that_is_not_ready_keeps_nothing_from_another() {
    let store = Losses::new(9, &[0], &[3, 3]);
    store.with(|world| world.hosts.get_mut(&FIRST).unwrap().excluded = None);
    let mut detector = Detector::default();
    detector.advance_replacements(&store).await;
    assert_eq!(store.moved(), [(SECOND, 3), (SECOND, 3)]);
    assert_eq!(due_in(&detector, FIRST), MESH_READBACK);
    store.with(|world| world.hosts.get_mut(&FIRST).unwrap().excluded = Some(Due::now()));
    tokio::time::advance(MESH_READBACK).await;
    detector.advance_replacements(&store).await;
    assert_eq!(store.moved()[2..], [(FIRST, 0)]);
}

#[tokio::test(start_paused = true)]
async fn moves_of_several_lost_hosts_stop_at_the_budget_and_go_on() {
    let store = Losses::new(99, &[1; 15], &[0; 15]);
    let mut detector = Detector::default();
    let pass = 2 * (PROGRESS_BUDGET + 1);
    detector.advance_replacements(&store).await;
    assert_eq!(store.moved().len(), pass);
    assert!(
        store.moved()[..15]
            .iter()
            .all(|moved| *moved == (SECOND, 0))
    );
    assert_eq!(due_in(&detector, FIRST), MESH_READBACK);
    // The second host is done, so the first one goes on alone.
    for moved in [pass + PROGRESS_BUDGET + 1, 30] {
        tokio::time::advance(MESH_READBACK).await;
        detector.advance_replacements(&store).await;
        assert_eq!(store.moved().len(), moved);
    }
}
