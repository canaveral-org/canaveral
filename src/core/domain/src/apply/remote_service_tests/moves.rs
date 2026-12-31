//! Draining a host with services, driven the way the daemon drives it: each
//! pass takes the next move, visits every slot with the real planner and lets
//! the simulated hosts answer their dispatches. Every step checks that as
//! many copies serve as before, that no copy has two reservations and that a
//! rebuilt controller would decide the same.

use super::*;
use crate::container::{MAX_SERVICE_REPLICAS, VisitAction, VisitPlacement, plan_visit};
use canaveral_domain_container::SETTLE_SECONDS;

pub(super) struct Cluster {
    pub(super) tx: MemoryTransaction,
    hosts: Vec<NodeActor>,
    pub(super) owner: Actor,
    services: Vec<Object>,
    seq: u64,
    /// Copies from this generation on start but never become healthy.
    pub(super) broken_from: Version,
    /// Nor do copies from before this one.
    pub(super) broken_until: Version,
    /// Delay starting a newly accepted launch by this many committed seconds.
    pub(super) launch_delay: Option<(Version, Timestamp)>,
    /// Copies of this generation start, then exit at the next host pass.
    pub(super) crashing: Option<Version>,
    pub(super) launches: BTreeMap<Version, Launch>,
    pub(super) failing_slots: BTreeMap<u16, Version>,
    pub(super) silent_hosts: BTreeSet<NodeActor>,
    pub(super) refusing_launches: BTreeSet<NodeActor>,
    pub(super) pending_cleanup_hosts: BTreeSet<NodeActor>,
    accepted_at: BTreeMap<Version, Timestamp>,
    started_at: BTreeMap<Version, Timestamp>,
    probed_at: BTreeMap<Version, Timestamp>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Launch {
    Hang,
    Crash,
    CrashAfter {
        download: Timestamp,
        running: Timestamp,
    },
    Slow(Timestamp),
    Unhealthy,
    Flap,
}

impl Cluster {
    pub(super) fn new(hosts: &[NodeActor], replicas: u16) -> Self {
        let mut cluster = Self::pending(hosts, replicas);
        cluster.settle(0);
        cluster
    }

    pub(super) fn pending(hosts: &[NodeActor], replicas: u16) -> Self {
        let (tx, service, owner) = status_fixture(hosts, replicas);
        Self {
            tx,
            hosts: hosts.to_vec(),
            owner,
            services: vec![service],
            seq: 100,
            broken_from: Version::MAX,
            broken_until: 0,
            launch_delay: None,
            crashing: None,
            launches: BTreeMap::new(),
            failing_slots: BTreeMap::new(),
            silent_hosts: BTreeSet::new(),
            refusing_launches: BTreeSet::new(),
            pending_cleanup_hosts: BTreeSet::new(),
            accepted_at: BTreeMap::new(),
            started_at: BTreeMap::new(),
            probed_at: BTreeMap::new(),
        }
    }

    pub(super) fn service(&self) -> Object {
        self.services[0]
    }

    pub(super) fn command(
        &mut self,
        actor: Actor,
        version: Option<Version>,
        mutation: Mutation,
    ) -> Applied {
        self.seq += 1;
        let mut command = command(actor, self.seq, version, mutation);
        command.at = maintenance::clock(&self.tx).unwrap().at;
        run(&mut self.tx, command)
    }

    pub(super) fn drain(&mut self, node: NodeActor, draining: bool) {
        let version = fixture_node(&self.tx, node).version;
        let applied = self.command(
            Actor::Session(verifier(1)),
            Some(version),
            Mutation::SetNodeDraining { node, draining },
        );
        assert!(
            matches!(applied, Applied::Resource(Resource::Node(_))),
            "{applied:?}"
        );
    }

    pub(super) fn remove(&mut self, node: NodeActor) {
        lost_node::remove(&mut self.tx, node);
        self.hosts.retain(|host| *host != node);
    }

    pub(super) fn edit(&mut self, patch: serde_json::Value) -> Applied {
        let object = self.service();
        let version = permanent::row(&self.tx, object).ok().unwrap().version;
        self.command(self.owner, Some(version), patch_spec(object, patch))
    }

    pub(super) fn view(&self, object: Object, replica: u16) -> PermanentExecution {
        let View::PermanentExecution(view) = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::PermanentExecution { object, replica },
        )
        .unwrap() else {
            panic!("no execution view")
        };
        *view
    }

    pub(super) fn next_move(&self, object: Object) -> Option<ServiceMove> {
        let View::ServiceMove(next) = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::ServiceMove {
                object,
                time: SAMPLE,
            },
        )
        .unwrap() else {
            panic!("no move view")
        };
        next
    }

    pub(super) fn step(&mut self, action: RemotePlacement) -> bool {
        let label = format!("{action:?}");
        let offering = matches!(&action, RemotePlacement::Offer { .. });
        let attempted_move = match &action {
            RemotePlacement::Move { object, next } => Some((*object, *next)),
            _ => None,
        };
        let applied = remote(&mut self.tx, CONTROL, action);
        if let Applied::Rejected(code) = applied {
            if let Some((object, next)) = attempted_move {
                assert_ne!(
                    self.next_move(object),
                    Some(next),
                    "the planner repeats a rejected move without a state change: {label}: {code:?}"
                );
            }
            // A reservation survives the host losing authority. Try its offer
            // again on a later pass, after the host has had a chance to report.
            assert!(
                code == ErrorCode::PermanentBusy
                    || (offering && code == ErrorCode::PermanentReportAuthority),
                "{label}: {code:?}"
            );
            return false;
        }
        true
    }

    /// One controller pass over every service, as `PlacementReconciler`.
    pub(super) fn control(&mut self) {
        let View::PermanentReconcile { items, .. } = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::PermanentReconcile {
                after: None,
                limit: 50,
            },
        )
        .unwrap() else {
            panic!("no reconcile page")
        };
        for item in items {
            if matches!(
                item.object.collection,
                Collection::Permanent {
                    resource_kind: PermanentKind::Route,
                    ..
                }
            ) {
                continue;
            }
            let next = self.next_move(item.object);
            assert!(item.moving || next.is_none(), "{next:?} would be missed");
            if let Some(next) = next {
                self.step(RemotePlacement::Move {
                    object: item.object,
                    next,
                });
            }
            for replica in item
                .retiring
                .into_iter()
                .chain(0..item.replicas)
                .chain(item.standins)
            {
                for _ in 0..3 {
                    if read_as(
                        &self.tx,
                        Actor::Node(CONTROL),
                        QueryKind::Get(Subject::Object(item.object)),
                    ) == Err(ErrorCode::NotFound)
                        || !self.visit(item.object, replica)
                    {
                        break;
                    }
                }
            }
        }
    }

    fn visit(&mut self, object: Object, replica: u16) -> bool {
        if permanent::row(&self.tx, object).is_err() {
            return false;
        }
        let view = self.view(object, replica);
        let mut facts = None;
        loop {
            let action = plan_visit(&view, facts.as_ref(), replica);
            let generation = view.resource.generation;
            let action = match action {
                VisitAction::ReadPlacement => {
                    let View::ServicePlacement {
                        images_pinned,
                        registry_allowed,
                        decision,
                    } = placement(&self.tx, object, replica)
                    else {
                        panic!("no placement view")
                    };
                    facts = Some(VisitPlacement {
                        images_pinned,
                        registry_allowed,
                        decision,
                    });
                    continue;
                }
                VisitAction::Done => return false,
                VisitAction::AwaitReport => {
                    lost_node::settle(&mut self.tx, object, replica);
                    return false;
                }
                VisitAction::CleanupOffer { permit, .. } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation: permit.generation,
                    node: permit.node,
                },
                VisitAction::Release { .. } => RemotePlacement::Release { object, replica },
                VisitAction::Replace => RemotePlacement::Replace { object, replica },
                VisitAction::ResolveImages { .. } => RemotePlacement::ResolveImages {
                    object,
                    generation,
                    images: Some(images()),
                    failure: None,
                },
                VisitAction::StartOffer { node } => RemotePlacement::Offer {
                    object,
                    replica,
                    generation,
                    node,
                },
                VisitAction::Reserve {
                    node,
                    ledger_revision,
                } => RemotePlacement::Reserve {
                    object,
                    replica,
                    generation,
                    node,
                    ledger_revision,
                },
            };
            return self.step(action);
        }
    }

    /// Every host answers each of its dispatches: it starts new work, keeps
    /// reporting running work and stops work it gets no images for or that
    /// lost its lease with its service. It then confirms the addresses and
    /// networks it cleaned up.
    pub(super) fn hosts(&mut self) {
        for host in self.hosts.clone() {
            if self.silent_hosts.contains(&host) {
                continue;
            }
            attest(&mut self.tx, host);
            let mut after = None;
            loop {
                let (work, next) = dispatch(&self.tx, host, after);
                if let Some(work) = work {
                    let last = work.progress.map(|progress| progress.result);
                    let deleting = permanent::row(&self.tx, work.work.object)
                        .is_ok_and(|value| value.state == PermanentState::Deleting);
                    if matches!(last, Some(RemoteResult::Exited { .. })) {
                        after = next;
                        if after.is_none() {
                            break;
                        }
                        continue;
                    }
                    let generation = work.work.generation();
                    let launch = self.launches.get(&generation).copied();
                    let broken = generation >= self.broken_from
                        || generation < self.broken_until
                        || matches!(launch, Some(Launch::Hang));
                    let now = maintenance::clock(&self.tx).unwrap().at;
                    let delay = match launch {
                        Some(Launch::Slow(delay)) => Some(delay),
                        Some(Launch::CrashAfter { download, .. }) => Some(download),
                        _ => self
                            .launch_delay
                            .filter(|(first, _)| generation >= *first)
                            .map(|(_, delay)| delay),
                    };
                    let waiting = delay.is_some_and(|delay| {
                        let at = self.accepted_at.entry(work.work.permit.id).or_insert(now);
                        now.saturating_sub(*at) < delay
                    });
                    let permit = work.work.permit.id;
                    let crashed = self.crashing == Some(generation)
                        || self.failing_slots.get(&work.work.replica) == Some(&generation)
                        || match launch {
                            Some(Launch::Crash) => true,
                            Some(Launch::CrashAfter { running, .. }) => self
                                .started_at
                                .get(&permit)
                                .is_some_and(|at| now.saturating_sub(*at) >= running),
                            _ => false,
                        };
                    let checked = matches!(
                        &work.spec.workload,
                        PermanentConfig::Service(service)
                            if service.containers[0].health_check.is_some()
                    );
                    let result = match last {
                        _ if work.images.is_empty() || deleting => Some(RemoteResult::Absent),
                        None => Some(RemoteResult::Accepted),
                        Some(RemoteResult::Accepted) if self.refusing_launches.contains(&host) => {
                            Some(RemoteResult::Refused {
                                reason: RemoteRefusal::ExecutorRefused,
                            })
                        }
                        // It never comes up, so there is nothing to report.
                        Some(RemoteResult::Accepted | RemoteResult::Downloading { .. })
                            if broken || waiting =>
                        {
                            None
                        }
                        Some(RemoteResult::Started | RemoteResult::Probe { .. }) if crashed => {
                            Some(RemoteResult::Exited {
                                container: 0,
                                exit_status: 1,
                            })
                        }
                        Some(RemoteResult::Started | RemoteResult::Probe { .. }) if checked => {
                            (self.probed_at.insert(permit, now) != Some(now)).then(|| {
                                RemoteResult::Probe {
                                    sample: ServiceProbeReport {
                                        version: 1,
                                        container: 0,
                                        sequence: work.progress.unwrap().sequence + 1,
                                        passed: match launch {
                                            Some(Launch::Unhealthy) => false,
                                            Some(Launch::Flap) => (now / 4).is_multiple_of(2),
                                            _ => true,
                                        },
                                    },
                                }
                            })
                        }
                        Some(
                            RemoteResult::Accepted
                            | RemoteResult::Downloading { .. }
                            | RemoteResult::Started,
                        ) => {
                            self.started_at.entry(permit).or_insert(now);
                            Some(RemoteResult::Started)
                        }
                        other => panic!("unexpected progress {other:?}"),
                    };
                    if let Some(result) = result {
                        self.report(work.work, result);
                    }
                }
                let Some(next) = next else { break };
                after = Some(next);
            }
            if self.pending_cleanup_hosts.contains(&host) {
                continue;
            }
            for network in host_project_networks(&self.tx, host).unwrap() {
                let (project, generation) = (network.project, network.slice.generation);
                for address in network.retired {
                    self.step(RemotePlacement::ReleaseNetworkAddress {
                        project,
                        node: host,
                        generation,
                        retirement: address.retirement,
                    });
                }
                if network.slice.empty {
                    self.step(RemotePlacement::ReleaseNetwork {
                        project,
                        node: host,
                        generation,
                    });
                }
            }
        }
    }

    pub(super) fn report(&mut self, work: PermanentWork, result: RemoteResult) {
        let sequence = container::progress(&OwnerView::reader(&self.tx), work.object, work.replica)
            .unwrap()
            .filter(|progress| progress.work == work)
            .map_or(1, |progress| progress.sequence + 1);
        self.step(RemotePlacement::Report {
            progress: RemoteProgress {
                work,
                sequence,
                result,
            },
            enrolment_key: HOST_KEY.into(),
        });
    }

    /// From here on the program of the first service runs once.
    fn run_once(&mut self) {
        let mut spec = permanent::row(&self.tx, self.service()).ok().unwrap().spec;
        let PermanentConfig::Service(config) = &mut spec.workload else {
            panic!("not a service")
        };
        for container in &mut config.containers {
            container.restart_policy = RestartPolicy::Never;
        }
        self.edit(serde_json::json!({"workload": {"config": config}}));
        self.settle(0);
    }

    /// The program in this slot of the first service ends, if it runs.
    pub(super) fn end(&mut self, slot: u16, exit_status: u32) -> bool {
        let progress =
            container::progress(&OwnerView::reader(&self.tx), self.service(), slot).unwrap();
        let Some(work) = progress
            .filter(|progress| {
                matches!(
                    progress.result,
                    RemoteResult::Started | RemoteResult::Probe { .. }
                )
            })
            .map(|progress| progress.work)
        else {
            return false;
        };
        self.report(
            work,
            RemoteResult::Exited {
                container: 0,
                exit_status,
            },
        );
        true
    }

    pub(super) fn serving(&self, object: Object) -> Vec<(u16, NodeActor)> {
        let clock = maintenance::clock(&self.tx).unwrap().at;
        let value = permanent::row(&self.tx, object).ok().unwrap();
        container::readiness::ready_set(&self.tx, object, &value, clock)
            .ok()
            .unwrap()
            .into_iter()
            .filter(|copy| copy.host_eligible)
            .map(|copy| (copy.replica, copy.work.node()))
            .collect()
    }

    /// Passes until nothing changes any more. A started copy serves one pass
    /// before control acts on it, so one quiet pass is not the end.
    /// At least `least` copies of the first service serve after every step.
    pub(super) fn settle(&mut self, least: u16) {
        let mut quiet = 0;
        for _ in 0..320 {
            let before = self.tx.rows().clone();
            let settling = self.settling();
            if settling {
                self.tick(4);
            }
            self.control();
            self.check(least, "after control");
            self.hosts();
            self.check(least, "after the hosts");
            quiet = if self.quiet(&before) && !settling {
                quiet + 1
            } else {
                0
            };
            if quiet == 3 {
                return;
            }
        }
        panic!("the cluster does not settle: {:?}", self.moves());
    }

    /// A new copy still has to show that it keeps running.
    fn settling(&self) -> bool {
        let now = maintenance::clock(&self.tx).unwrap().at;
        let moves = self.moves();
        if moves.trials.values().any(|trial| now < trial.until) {
            return true;
        }
        let rollout = container::rollout::rollout(&self.tx, self.service()).unwrap();
        rollout.home_trial.is_some_and(|trial| {
            trial.phase == HomeTrialPhase::Starting
                && trial.startup.is_some_and(|startup| now < startup.until)
        }) || rollout
            .settling
            .values()
            .any(|copy| now < copy.since + SETTLE_SECONDS)
    }

    pub(super) fn tick(&mut self, elapsed_seconds: u8) {
        let expected_at = maintenance::clock(&self.tx).unwrap().at;
        let tick = CommandV2 {
            actor: Actor::Internal,
            at: 0,
            operation: None,
            if_match: None,
            mutation: Mutation::AdvanceClock {
                expected_at,
                elapsed_seconds,
            },
        };
        assert_eq!(run(&mut self.tx, tick), Applied::Empty);
    }

    fn check(&self, least: u16, when: &str) {
        permanent::check_invariants(&self.tx).unwrap();
        if least > 0 {
            let serving = self.serving(self.service());
            assert!(serving.len() >= usize::from(least), "{when}: {serving:?}");
        }
    }

    /// Whether a pass changed no placement: reports refresh every pass.
    fn quiet(&self, before: &BTreeMap<RecordKey, Record>) -> bool {
        let placed = |rows: &BTreeMap<RecordKey, Record>| {
            rows.iter()
                .filter(|(key, row)| {
                    **row != Record::Pruned
                        && matches!(
                            key,
                            RecordKey::ServiceMoves(_)
                                | RecordKey::ServiceRollout(_)
                                | RecordKey::PermanentPermit(..)
                                | RecordKey::PermanentReservation(_)
                        )
                })
                .map(|(key, row)| (key.clone(), row.clone()))
                .collect::<Vec<_>>()
        };
        placed(before) == placed(self.tx.rows())
    }

    pub(super) fn moves(&self) -> ServiceMoves {
        container::moves::moves(&self.tx, self.service()).unwrap()
    }

    pub(super) fn reserved(&self, node: NodeActor) -> usize {
        mutation::cluster_view::ledger(&OwnerView::reader(&self.tx), node.node_id)
            .unwrap()
            .reservations
            .len()
    }

    pub(super) fn resize(&mut self, node: NodeActor, cpu: u64) {
        let mut host = fixture_node(&self.tx, node);
        host.cluster.budgets.permanent = amounts([cpu, 0, 0, 0]);
        put_node(&mut self.tx, host);
    }
}

#[test]
fn repeated_refusals_reach_a_host_that_already_has_a_copy() {
    let three = [HOST, SECOND, THIRD];
    for (hosts, accepting, replicas) in [
        (&three[..], HOST, 2),
        (&three[..], SECOND, 2),
        (&three[..], THIRD, 2),
        (&three[..], SECOND, 3),
        (&MAX_REPLICA_HOSTS[..], MAX_REPLICA_HOSTS[4], 2),
    ] {
        let mut cluster = Cluster::pending(hosts, replicas);
        for &host in hosts {
            cluster.resize(host, 1_000);
            if host != accepting {
                cluster.refusing_launches.insert(host);
            }
        }
        let service = cluster.service();
        for _ in 0..20 {
            cluster.tick(4);
            cluster.control();
            cluster.hosts();
        }
        assert_eq!(
            cluster.serving(service),
            (0..replicas)
                .map(|replica| (replica, accepting))
                .collect::<Vec<_>>(),
            "{hosts:?}"
        );
    }
}

#[test]
fn refusal_rotation_reaches_the_host_that_another_copy_moved_to() {
    let mut cluster = Cluster::pending(&[HOST, SECOND, THIRD], 2);
    for host in [HOST, SECOND, THIRD] {
        cluster.resize(host, 1_000);
    }
    let object = cluster.service();
    assert_eq!(place_replica(&mut cluster.tx, object, 0), HOST);
    assert_eq!(place_replica(&mut cluster.tx, object, 1), SECOND);
    let refuse = |cluster: &mut Cluster, node, replica| {
        let work = dispatch(&cluster.tx, node, None).0.unwrap().work;
        assert_eq!(work.replica, replica);
        cluster.report(work, RemoteResult::Accepted);
        cluster.report(
            work,
            RemoteResult::Refused {
                reason: RemoteRefusal::ExecutorRefused,
            },
        );
        cluster.step(RemotePlacement::Offer {
            object,
            replica,
            generation: 1,
            node,
        });
    };

    refuse(&mut cluster, HOST, 0);
    assert!(matches!(
        placement(&cluster.tx, object, 0),
        View::ServicePlacement {
            decision: PlacementDecision::Place { node: THIRD, .. },
            ..
        }
    ));
    // The other copy retries on the previously empty candidate before slot
    // zero commits its next placement, changing both candidates' ranks.
    refuse(&mut cluster, SECOND, 1);
    cluster.hosts();
    assert_eq!(place_replica(&mut cluster.tx, object, 1), THIRD);
    assert_eq!(place_replica(&mut cluster.tx, object, 0), SECOND);
    refuse(&mut cluster, SECOND, 0);
    assert_eq!(place_replica(&mut cluster.tx, object, 0), THIRD);
    cluster.settle(0);
    assert_eq!(cluster.serving(object), [(0, THIRD), (1, THIRD)]);
}

#[test]
fn a_single_copy_moves_off_a_draining_host_without_a_gap() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
    let service = cluster.service();
    let [(0, from)] = cluster.serving(service)[..] else {
        panic!("one copy serves");
    };
    cluster.drain(from, true);
    assert_eq!(
        cluster.serving(service),
        [(0, from)],
        "draining stops nothing"
    );
    assert_eq!(
        cluster.next_move(service),
        Some(ServiceMove::Cover { home: 0 })
    );
    cluster.settle(1);
    let [(0, to)] = cluster.serving(service)[..] else {
        panic!(
            "the desired copy serves alone: {:?}",
            cluster.serving(service)
        );
    };
    assert_ne!(to, from);
    assert_eq!(cluster.reserved(from), 0, "the host is empty");
    assert_eq!(cluster.moves(), ServiceMoves::default());
    // The service stayed ready to its owner, and undraining moves nothing.
    let shown = shown(&cluster.tx, cluster.owner, service);
    assert_eq!(shown.conditions, []);
    cluster.drain(from, false);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, to)]);
}

#[test]
fn without_room_a_copy_stays_and_the_drain_waits() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    let service = cluster.service();
    let from = cluster.serving(service)[0].1;
    let other = if from == HOST { SECOND } else { HOST };
    cluster.resize(other, 0);
    cluster.drain(from, true);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, from)]);
    assert_eq!(cluster.moves(), ServiceMoves::default(), "nothing started");
    // Room appears: the drain goes on by itself.
    cluster.resize(other, 250);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, other)]);
    assert_eq!(cluster.reserved(from), 0);
}

/// A copy with internet access leaves only for a host with a checked
/// connection. Until there is one it keeps serving where it is.
#[test]
fn a_copy_with_internet_access_waits_for_a_host_with_a_connection() {
    let ready = &[SERVICE_INTERNET_FEATURE, INTERNET_READY_FEATURE];
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    for host in [HOST, SECOND] {
        report_features(&mut cluster.tx, host, ready);
    }
    cluster.edit(serde_json::json!({"workload": {"config": {"internetAccess": true}}}));
    cluster.settle(0);
    let service = cluster.service();
    let [(0, from)] = cluster.serving(service)[..] else {
        panic!("one copy serves");
    };
    let other = if from == HOST { SECOND } else { HOST };
    report_features(&mut cluster.tx, other, &[SERVICE_INTERNET_FEATURE]);
    cluster.drain(from, true);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, from)]);
    assert_eq!(cluster.moves(), ServiceMoves::default(), "nothing started");
    // The connection comes up: the drain goes on by itself.
    report_features(&mut cluster.tx, other, ready);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, other)]);
    assert_eq!(cluster.reserved(from), 0);
}

/// The extra copy waits for room on the level of its service, like any copy.
#[test]
fn an_extra_copy_takes_its_turn_by_level() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    let service = cluster.service();
    let project = service.collection.project().unwrap();
    let from = cluster.serving(service)[0].1;
    cluster.drain(from, true);
    cluster.step(RemotePlacement::Move {
        object: service,
        next: ServiceMove::Cover { home: 0 },
    });
    let extra = (service, MAX_SERVICE_REPLICAS - 1);
    let other = object(project, PermanentKind::Service, 1_402);
    let mut desired = spec(PermanentKind::Service, 10);
    desired.name = "other".into();
    if let PermanentConfig::Service(service) = &mut desired.workload {
        service.replicas = 1;
    }
    let created = cluster.command(
        cluster.owner,
        None,
        create(other, desired, PermanentManager::Direct),
    );
    assert!(matches!(created, Applied::Resource(_)), "{created:?}");
    cluster.step(RemotePlacement::ResolveImages {
        object: other,
        generation: 1,
        images: Some(images()),
        failure: None,
    });
    let goes_first = |cluster: &Cluster, (object, replica): (Object, u16)| {
        let kind = QueryKind::PlacementTurn {
            object,
            replica,
            time: SAMPLE,
            observed_at: 0,
            tried: Vec::new(),
        };
        let View::PlacementTurn(first) = read_as(&cluster.tx, Actor::Node(CONTROL), kind).unwrap()
        else {
            panic!("not a turn");
        };
        first
    };
    let level = |cluster: &mut Cluster, object: Object, level| {
        let applied = cluster.command(
            cluster.owner,
            None,
            Mutation::SetWorkPriority {
                project,
                work_kind: canaveral_domain_cluster::LevelKind::App,
                id: object.id,
                level: Some(level),
            },
        );
        assert_eq!(applied, Applied::Empty);
    };
    level(&mut cluster, other, canaveral_domain_cluster::LOW);
    assert_eq!(goes_first(&cluster, (other, 0)), Some(extra));
    assert_eq!(goes_first(&cluster, extra), None);
    level(&mut cluster, other, canaveral_domain_cluster::HIGH);
    level(&mut cluster, service, canaveral_domain_cluster::LOW);
    assert_eq!(goes_first(&cluster, (other, 0)), None);
    assert_eq!(goes_first(&cluster, extra), Some((other, 0)));
}

#[test]
fn room_for_one_copy_is_enough_to_empty_a_host() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    let service = cluster.service();
    let from = cluster.serving(service)[0].1;
    let other = if from == HOST { SECOND } else { HOST };
    cluster.resize(other, 32);
    cluster.drain(from, true);
    cluster.settle(1);
    // The extra copy serves; the desired slot waits for room of its own.
    assert_eq!(
        cluster.serving(service),
        [(MAX_SERVICE_REPLICAS - 1, other)]
    );
    assert_eq!(cluster.reserved(from), 0);
    // The host returns, takes the desired copy back and frees the extra one.
    cluster.drain(from, false);
    cluster.settle(1);
    assert_eq!(cluster.serving(service), [(0, from)]);
    assert_eq!(cluster.reserved(other), 0);
    assert_eq!(cluster.moves(), ServiceMoves::default());
}

#[test]
fn every_copy_of_a_service_keeps_serving_while_two_hosts_drain() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 6);
    cluster.drain(HOST, true);
    cluster.settle(6);
    assert_eq!(cluster.reserved(HOST), 0);
    // The host that took the copies drains next, before the first is back.
    cluster.drain(SECOND, true);
    cluster.settle(6);
    assert_eq!(cluster.reserved(SECOND), 0);
    assert_eq!(cluster.moves(), ServiceMoves::default());
    assert!(
        cluster
            .serving(cluster.service())
            .iter()
            .all(|(_, node)| *node == THIRD)
    );
}

/// The host with the extra copy drains as well, at any moment of the move.
#[test]
fn an_extra_copy_moves_on_when_its_own_host_drains() {
    for passes in 0..12 {
        let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
        let service = cluster.service();
        let from = cluster.serving(service)[0].1;
        cluster.drain(from, true);
        for _ in 0..passes {
            cluster.control();
            cluster.check(1, "after control");
            cluster.hosts();
            cluster.check(1, "after the hosts");
        }
        let next = [HOST, SECOND, THIRD]
            .into_iter()
            .find(|node| *node != from && cluster.reserved(*node) > 0)
            .unwrap_or(if from == HOST { SECOND } else { HOST });
        cluster.drain(next, true);
        cluster.settle(1);
        let last = [HOST, SECOND, THIRD]
            .into_iter()
            .find(|node| ![from, next].contains(node))
            .unwrap();
        assert_eq!(cluster.serving(service), [(0, last)], "after {passes}");
        assert_eq!(cluster.reserved(from), 0);
        assert_eq!(cluster.reserved(next), 0);
        assert_eq!(cluster.moves(), ServiceMoves::default());
    }
}

/// An undrain after any number of passes ends with the desired copies only.
#[test]
fn undraining_at_any_moment_leaves_no_extra_copy() {
    for passes in 0..12 {
        let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 2);
        cluster.drain(HOST, true);
        for _ in 0..passes {
            cluster.control();
            cluster.check(2, "after control");
            cluster.hosts();
            cluster.check(2, "after the hosts");
        }
        cluster.drain(HOST, false);
        cluster.settle(2);
        let serving = cluster.serving(cluster.service());
        assert_eq!(
            serving.iter().map(|(slot, _)| *slot).collect::<Vec<_>>(),
            [0, 1],
            "undrained after {passes} passes"
        );
        assert_eq!(cluster.moves(), ServiceMoves::default());
        assert_eq!(
            [HOST, SECOND, THIRD]
                .map(|node| cluster.reserved(node))
                .iter()
                .sum::<usize>(),
            2
        );
    }
}

/// A host that reboots loses its containers and reports them absent. The
/// drain goes on from the committed state, whatever step it was at.
#[test]
fn a_reboot_at_any_moment_does_not_change_the_outcome() {
    for passes in 0..12 {
        for rebooted in [HOST, SECOND] {
            let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 2);
            cluster.drain(HOST, true);
            for _ in 0..passes {
                cluster.control();
                cluster.hosts();
            }
            let running: Vec<_> = permanent::runs(&cluster.tx, cluster.service())
                .unwrap()
                .into_values()
                .filter(|run| run.work.node() == rebooted && run.first_dispatch.is_some())
                .map(|run| run.work)
                .collect();
            for work in running {
                if container::progress(&OwnerView::reader(&cluster.tx), work.object, work.replica)
                    .unwrap()
                    .is_some_and(|progress| {
                        progress.work == work && progress.result != RemoteResult::Absent
                    })
                {
                    cluster.report(work, RemoteResult::Absent);
                }
            }
            cluster.settle(0);
            assert_eq!(cluster.serving(cluster.service()).len(), 2);
            assert_eq!(cluster.reserved(HOST), 0, "{rebooted:?} after {passes}");
            assert_eq!(cluster.moves(), ServiceMoves::default());
        }
    }
}

/// A program that runs once ends in the extra copy or in the copy it covers.
/// Neither starts again, and the host still empties.
#[test]
fn a_copy_that_ends_for_good_does_not_hold_up_the_drain() {
    for passes in 0..12 {
        for finishing in [0, 31] {
            let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
            let service = cluster.service();
            cluster.run_once();
            let from = cluster.serving(service)[0].1;
            cluster.drain(from, true);
            for _ in 0..passes {
                cluster.control();
                cluster.hosts();
            }
            let ended = cluster.end(finishing, 0);
            cluster.settle(0);
            let label = format!("slot {finishing} after {passes}");
            assert_eq!(cluster.reserved(from), 0, "{label}");
            assert_eq!(cluster.moves(), ServiceMoves::default(), "{label}");
            let slots: Vec<_> = cluster.serving(service).iter().map(|one| one.0).collect();
            let expected: &[u16] = if ended && finishing == 0 { &[] } else { &[0] };
            assert_eq!(slots, expected, "{label}");
        }
    }
}

/// An extra copy that fails says that the program may not run elsewhere. The
/// healthy copy then keeps serving on the draining host, and an undrain
/// clears up.
#[test]
fn an_extra_copy_that_fails_for_good_does_not_stop_the_last_one() {
    let mut waited = 0;
    for passes in 0..12 {
        let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
        let service = cluster.service();
        cluster.run_once();
        let from = cluster.serving(service)[0].1;
        cluster.drain(from, true);
        for _ in 0..passes {
            cluster.control();
            cluster.check(1, "after control");
            cluster.hosts();
            cluster.check(1, "after the hosts");
        }
        let covered = cluster.reserved(from) == 1 && cluster.moves().withdrawn.is_empty();
        let failed = cluster.end(31, 1);
        if failed && covered {
            waited += 1;
            cluster.settle(1);
            assert_eq!(cluster.serving(service), [(0, from)], "after {passes}");
        }
        cluster.drain(from, false);
        cluster.settle(0);
        assert_eq!(cluster.serving(service).len(), 1, "after {passes}");
        assert_eq!(cluster.moves(), ServiceMoves::default(), "after {passes}");
    }
    assert!(waited > 0, "the extra copy failed while it covered");
}

/// No slot number is left for an extra copy, so the others keep serving
/// while the copies on the host move one at a time.
#[test]
fn a_service_with_every_slot_in_use_moves_one_copy_at_a_time() {
    for exit_status in [0, 1] {
        let mut cluster = Cluster::new(&MAX_REPLICA_HOSTS, MAX_SERVICE_REPLICAS - 1);
        for node in MAX_REPLICA_HOSTS {
            cluster.resize(node, 250 * u64::from(MAX_SERVICE_REPLICAS));
        }
        cluster.run_once();
        let applied = cluster
            .edit(serde_json::json!({"workload": {"config": {"replicas": MAX_SERVICE_REPLICAS}}}));
        assert!(matches!(applied, Applied::Resource(_)), "{applied:?}");
        cluster.settle(MAX_SERVICE_REPLICAS - 1);
        assert_eq!(
            cluster.serving(cluster.service()).len(),
            usize::from(MAX_SERVICE_REPLICAS)
        );
        let failed_slot = cluster
            .serving(cluster.service())
            .into_iter()
            .find_map(|(slot, node)| (node != HOST).then_some(slot))
            .unwrap();
        assert!(cluster.end(failed_slot, exit_status));
        cluster.settle(MAX_SERVICE_REPLICAS - 1);
        let held = cluster.reserved(HOST);
        assert!(held > 1);
        cluster.drain(HOST, true);
        if exit_status == 0 {
            // It finished. It serves no more and holds nothing up.
            cluster.settle(MAX_SERVICE_REPLICAS - 2);
            assert_eq!(cluster.reserved(HOST), 0);
        } else {
            // It failed, so the others may be the last that work.
            cluster.settle(MAX_SERVICE_REPLICAS - 1);
            assert_eq!(cluster.reserved(HOST), held);
        }
        assert_eq!(
            cluster.serving(cluster.service()).len(),
            usize::from(MAX_SERVICE_REPLICAS - 1)
        );
        assert_eq!(cluster.moves(), ServiceMoves::default());
    }
}

#[test]
fn changing_a_service_during_a_drain_finishes_both() {
    for passes in 0..12 {
        for change in ["scale up", "scale down", "edit", "delete"] {
            let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 2);
            let service = cluster.service();
            cluster.drain(HOST, true);
            for _ in 0..passes {
                cluster.control();
                cluster.hosts();
            }
            let copies = match change {
                "scale up" => 4,
                "scale down" => 1,
                "edit" => 2,
                _ => 0,
            };
            let applied = match change {
                "delete" => {
                    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
                    cluster.command(
                        cluster.owner,
                        Some(version),
                        Mutation::DeletePermanent { object: service },
                    )
                }
                "edit" => cluster.edit(serde_json::json!({"name": "renamed"})),
                _ => cluster.edit(serde_json::json!({"workload":{"config":{"replicas":copies}}})),
            };
            assert!(
                matches!(applied, Applied::Resource(_)),
                "{change} after {passes}: {applied:?}"
            );
            cluster.settle(0);
            assert_eq!(
                cluster.reserved(HOST),
                0,
                "{change} after {passes}: {:?}, {:?}, next {:?}",
                cluster.moves(),
                container::rollout::rollout(&cluster.tx, service),
                permanent::row(&cluster.tx, service)
                    .is_ok()
                    .then(|| cluster.next_move(service)),
            );
            assert_eq!(cluster.moves(), ServiceMoves::default());
            if change == "delete" {
                assert!(permanent::row(&cluster.tx, service).is_err());
            } else {
                assert_eq!(cluster.serving(service).len(), copies);
            }
        }
    }
}

/// A stop at any moment of a move ends every copy, the extra one too, and the
/// service counts as stopped only then. A start at any moment after it brings
/// back the desired copies, and no extra copy that was already ending.
#[test]
fn a_stop_and_a_start_at_any_moment_of_a_move_leave_no_extra_copy() {
    let stopped = |cluster: &Cluster| {
        permanent::row(&cluster.tx, cluster.service())
            .ok()
            .unwrap()
            .conditions
            .iter()
            .any(|condition| condition.kind == PermanentConditionType::Stopped)
    };
    let held = |cluster: &Cluster| {
        [HOST, SECOND, THIRD]
            .map(|node| cluster.reserved(node))
            .iter()
            .sum::<usize>()
    };
    let switch = |cluster: &mut Cluster, stopped: bool, when: &str| {
        let applied = cluster.edit(serde_json::json!({"workload":{"config":{"stopped": stopped}}}));
        assert!(
            matches!(applied, Applied::Resource(_)),
            "{when}: {applied:?}"
        );
    };
    let mut early = false;
    for passes in 0..12 {
        for wait in [0, 1, 2, 3, 40] {
            let when = format!("stopped after {passes} passes, started after {wait}");
            let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 2);
            cluster.drain(HOST, true);
            for _ in 0..passes {
                cluster.control();
                cluster.hosts();
            }
            switch(&mut cluster, true, &when);
            for _ in 0..wait {
                cluster.control();
                cluster.check(0, "after control");
                cluster.hosts();
                cluster.check(0, "after the hosts");
                assert!(cluster.serving(cluster.service()).is_empty(), "{when}");
                if stopped(&cluster) {
                    assert_eq!(held(&cluster), 0, "{when}");
                    assert!(cluster.moves().standins.is_empty(), "{when}");
                }
            }
            if wait == 40 {
                assert!(stopped(&cluster), "{when}");
            }
            early |= !cluster.moves().standins.is_empty();
            switch(&mut cluster, false, &when);
            assert!(
                cluster.moves().standins.values().all(|copy| copy.retiring),
                "{when}"
            );
            cluster.settle(0);
            assert_eq!(cluster.serving(cluster.service()).len(), 2, "{when}");
            assert_eq!(cluster.reserved(HOST), 0, "{when}");
            assert_eq!(held(&cluster), 2, "{when}");
            assert_eq!(cluster.moves(), ServiceMoves::default(), "{when}");
        }
    }
    assert!(early, "no start met an extra copy that was still ending");
}

#[test]
fn a_scale_up_into_an_extra_copy_is_refused_until_it_is_gone() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
    let from = cluster.serving(cluster.service())[0].1;
    cluster.drain(from, true);
    cluster.control();
    assert_eq!(
        cluster.moves().standins.keys().copied().collect::<Vec<_>>(),
        [MAX_SERVICE_REPLICAS - 1]
    );
    let all = serde_json::json!({"workload":{"config":{"replicas": MAX_SERVICE_REPLICAS}}});
    assert_eq!(
        cluster.edit(all),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
}

#[test]
fn a_stale_or_early_move_is_refused() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
    let object = cluster.service();
    let from = cluster.serving(object)[0].1;
    let early = [
        ServiceMove::Cover { home: 0 },
        ServiceMove::Vacate { replica: 0 },
        ServiceMove::Retire {
            slot: MAX_SERVICE_REPLICAS - 1,
        },
    ];
    let refused = |cluster: &mut Cluster, next| {
        assert_eq!(
            remote(
                &mut cluster.tx,
                CONTROL,
                RemotePlacement::Move { object, next }
            ),
            Applied::Rejected(ErrorCode::PermanentReportStale),
            "{next:?}"
        );
    };
    for next in early {
        refused(&mut cluster, next);
    }
    cluster.drain(from, true);
    // The only copy may not stop before another one serves.
    refused(&mut cluster, early[1]);
    cluster.step(RemotePlacement::Move {
        object,
        next: early[0],
    });
    for next in early {
        refused(&mut cluster, next);
    }
}

#[test]
fn a_service_with_a_volume_leaves_last_and_waits_for_its_host() {
    let ServiceWithVolume {
        mut tx,
        owner,
        other_service,
        service,
        ..
    } = service_with_volume();
    for object in [other_service, service] {
        resource_reply(remote(
            &mut tx,
            CONTROL,
            RemotePlacement::ResolveImages {
                object,
                failure: None,
                generation: 1,
                images: Some(images()),
            },
        ));
    }
    // Both services start on the volume's host.
    let mut first = fixture_node(&tx, HOST);
    first.cluster.budgets.permanent = Resources::default();
    put_node(&mut tx, first);
    let mut cluster = Cluster {
        tx,
        hosts: vec![HOST, SECOND],
        owner,
        services: vec![other_service, service],
        seq: 100,
        broken_from: Version::MAX,
        broken_until: 0,
        launch_delay: None,
        crashing: None,
        launches: BTreeMap::new(),
        failing_slots: BTreeMap::new(),
        silent_hosts: BTreeSet::new(),
        refusing_launches: BTreeSet::new(),
        pending_cleanup_hosts: BTreeSet::new(),
        accepted_at: BTreeMap::new(),
        started_at: BTreeMap::new(),
        probed_at: BTreeMap::new(),
    };
    cluster.settle(0);
    assert_eq!(cluster.serving(other_service), [(0, SECOND)]);
    assert_eq!(cluster.reserved(SECOND), 2);
    let leaving = |cluster: &Cluster| -> Vec<_> {
        let mut how: Vec<_> = cluster
            .of(0, SECOND)
            .leaving
            .iter()
            .map(|w| w.how)
            .collect();
        how.sort();
        how
    };
    use canaveral_domain_cluster::Leaving::{Moves, WaitsWithData};
    assert_eq!(leaving(&cluster), [Moves, WaitsWithData]);

    cluster.drain(SECOND, true);
    cluster.settle(1);
    assert_eq!(leaving(&cluster), [Moves, WaitsWithData]);
    assert_eq!(
        cluster.next_move(service),
        None,
        "it waits for the other one"
    );
    assert_eq!(cluster.reserved(SECOND), 2);
    cluster.resize(HOST, 250);
    cluster.settle(1);
    assert_eq!(cluster.serving(other_service), [(0, HOST)]);
    assert_eq!(cluster.reserved(SECOND), 0);
    assert_eq!(
        steps(&cluster.tx, owner, service),
        [blocked(PlacementBlockReason::HostDraining)]
    );
    // Only its place is kept, and the wait holds up no other machine.
    assert_eq!(leaving(&cluster), []);
    let waits = |cluster: &Cluster| {
        cluster.of(0, HOST).blockers.iter().any(|blocker| {
            blocker.reason == canaveral_domain_cluster::MaintenanceBlockReason::AppNotReady
        })
    };
    assert!(!waits(&cluster));
    cluster.drain(SECOND, false);
    assert!(waits(&cluster), "it has to serve again first");
    cluster.settle(1);
    assert_eq!(steps(&cluster.tx, owner, service), [placed(SECOND)]);
    assert_eq!(waits(&cluster), cluster.serving(service).is_empty());
}

/// A machine dies, an operator drains it, so an extra copy takes over, and then
/// removes it. The service returns to one normal copy elsewhere.
#[test]
fn a_dead_machine_that_was_drained_first_gives_its_copy_a_new_home() {
    for drained in [false, true] {
        let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
        let service = cluster.service();
        let dead = cluster.serving(service)[0].1;
        cluster.hosts.retain(|host| *host != dead);
        if drained {
            cluster.drain(dead, true);
            cluster.settle(0);
            assert_eq!(cluster.moves().standins.len(), 1);
        }
        lost_node::remove(&mut cluster.tx, dead);
        cluster.settle(0);
        assert_eq!(cluster.moves(), ServiceMoves::default(), "{drained}");
        let [(0, home)] = cluster.serving(service)[..] else {
            panic!("{drained}: {:?}", cluster.serving(service));
        };
        assert_ne!(home, dead);
        assert_eq!(cluster.reserved(dead), 0);
    }
}

/// The machine of an extra copy is removed for good at any moment of a move.
/// Nothing there reports again, and still the drain ends, the service can stop
/// or go, and no record of the copy is left.
#[test]
fn an_extra_copy_on_a_removed_machine_holds_up_nothing() {
    let mut lost = 0;
    for passes in 1..12 {
        for change in ["none", "stop", "delete"] {
            let when = format!("{change} after {passes} passes");
            let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 1);
            let service = cluster.service();
            let from = cluster.serving(service)[0].1;
            cluster.drain(from, true);
            for _ in 0..passes {
                cluster.control();
                cluster.hosts();
            }
            let on = |cluster: &Cluster, slot| {
                permanent::report_permit(&cluster.tx, service, slot)
                    .unwrap()
                    .map(|permit| permit.node)
            };
            let Some(gone) = on(&cluster, MAX_SERVICE_REPLICAS - 1) else {
                continue;
            };
            if on(&cluster, 0) == Some(gone) {
                continue;
            }
            lost += 1;
            lost_node::remove(&mut cluster.tx, gone);
            cluster.hosts.retain(|host| *host != gone);
            match change {
                "stop" => {
                    let stop = serde_json::json!({"workload":{"config":{"stopped": true}}});
                    let applied = cluster.edit(stop);
                    assert!(
                        matches!(applied, Applied::Resource(_)),
                        "{when}: {applied:?}"
                    );
                }
                "delete" => {
                    let version = permanent::row(&cluster.tx, service).ok().unwrap().version;
                    let delete = Mutation::DeletePermanent { object: service };
                    let applied = cluster.command(cluster.owner, Some(version), delete);
                    assert!(
                        matches!(applied, Applied::Resource(_)),
                        "{when}: {applied:?}"
                    );
                }
                _ => {}
            }
            cluster.settle(0);
            assert_eq!(cluster.moves(), ServiceMoves::default(), "{when}");
            assert_eq!(on(&cluster, MAX_SERVICE_REPLICAS - 1), None, "{when}");
            assert_eq!(cluster.reserved(from), 0, "{when}");
            match change {
                "none" => {
                    let [(0, to)] = cluster.serving(service)[..] else {
                        panic!("{when}: {:?}", cluster.serving(service));
                    };
                    assert!(to != from && to != gone, "{when}");
                }
                "stop" => assert!(
                    permanent::row(&cluster.tx, service)
                        .ok()
                        .unwrap()
                        .conditions
                        .iter()
                        .any(|condition| condition.kind == PermanentConditionType::Stopped),
                    "{when}"
                ),
                _ => assert!(permanent::row(&cluster.tx, service).is_err(), "{when}"),
            }
        }
    }
    assert!(
        lost > 3,
        "the machine never held the extra copy alone: {lost}"
    );
}

#[path = "moves/maintenance_check.rs"]
mod maintenance_check;
