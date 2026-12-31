//! Pausing an environment and starting it again with its disk.

use super::*;

fn size(cpu_millicores: u64, disk_bytes: u64) -> Resources {
    amounts([cpu_millicores, 0, disk_bytes, 0])
}

/// A world with a member beside the owner, on a node of which paused
/// environments may use 320 of the 1600 bytes of disk.
struct World {
    tx: MemoryTransaction,
    owner: Actor,
    member: Actor,
    operator: Actor,
    op: u64,
}

impl World {
    fn new() -> Self {
        let (mut tx, operator, owner, account) = world();
        let (member, other) = put_person(&mut tx, 21, false);
        put_tenant(
            &mut tx,
            PROJECT,
            &[
                (account, OrganisationRole::Owner, ProjectRole::Admin),
                (other, OrganisationRole::Member, ProjectRole::Admin),
            ],
        );
        let mut node = fixture_node(&tx, HOST);
        node.cluster.budgets.ephemeral = size(1_000, 1_000);
        put_node(&mut tx, node);
        Self {
            tx,
            owner,
            member,
            operator,
            op: 0,
        }
    }

    fn send(&mut self, actor: Actor, mutation: Mutation) -> Applied {
        self.op += 1;
        let at = now(&self.tx);
        send(&mut self.tx, actor, self.op, at, mutation)
    }

    fn setting(
        &mut self,
        actor: Actor,
        place: crate::settings::SettingsPlace,
        version: Version,
        setting: &crate::settings::Setting,
        value: Option<u64>,
        limits: Option<crate::settings::SettingLimits>,
    ) {
        let edit = crate::settings::edit(
            place,
            setting.key,
            value.is_none() && limits.is_none(),
            value.map(Into::into),
            limits,
        )
        .unwrap();
        self.op += 1;
        let mut change = command(
            actor,
            self.op,
            Some(version),
            Mutation::ChangeSetting {
                place,
                key: setting.key.into(),
                edit,
            },
        );
        change.at = now(&self.tx);
        assert_eq!(run(&mut self.tx, change), Applied::Empty);
    }

    fn set_clock(&mut self, at: Timestamp) {
        let mut clock = maintenance::clock(&self.tx).unwrap();
        assert!(clock.at <= at);
        clock.at = at;
        self.tx
            .put(RecordKey::Maintenance, Record::Maintenance(clock))
            .unwrap();
    }

    fn request(&self, request: u128) -> EphemeralRequest {
        request_state(&self.tx, PROJECT, id(request))
    }

    fn lease(&self, request: u128) -> EphemeralLease {
        self.request(request).lease.unwrap()
    }

    /// Submits a request and runs it until its guest answers.
    fn ready(&mut self, request: u128, resources: Resources) {
        self.ready_as(request, resources, false);
    }

    fn ready_as(&mut self, request: u128, resources: Resources, pause_at_end: bool) {
        let at = now(&self.tx);
        let spec = EphemeralSpec {
            resources,
            pause_at_end,
            queue_deadline: at + 500,
            ..spec(1)
        };
        let submitted = self.send(self.owner, submit(PROJECT, id(request), spec));
        state(submitted, EphemeralState::Waiting);
        self.op += 1;
        admit_one(&mut self.tx, self.op, at);
        self.answer(request);
    }

    fn answer(&mut self, request: u128) {
        let lease_id = self.lease(request).id;
        let ready = self.send(
            HOST_ACTOR,
            Mutation::ReadyEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
                lease_id,
                startup_millis: None,
                admitted_at: None,
            },
        );
        state(ready, EphemeralState::Ready);
    }

    fn pause(&mut self, actor: Actor, request: u128) -> Applied {
        self.send(
            actor,
            Mutation::PauseEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
            },
        )
    }

    /// Claims the lease key once: a repeated claim gets no key.
    fn claim(&mut self, scope: LeaseScope, verifier: Verifier) -> Applied {
        self.op += 1;
        let mut claim = command(
            self.owner,
            self.op,
            None,
            Mutation::IssueLeaseKey {
                scope,
                generation: self.request(1).generation,
                previous: None,
                verifier,
            },
        );
        claim.at = now(&self.tx);
        run(&mut self.tx, claim)
    }

    /// Lets a key be claimed for the only environment.
    fn with_keys(&mut self) -> LeaseScope {
        let mut node = fixture_node(&self.tx, CONTROL);
        node.cluster.identity.enrolment_public_key = Some("fixture".into());
        put_node(&mut self.tx, node);
        LeaseScope {
            project: PROJECT,
            request_id: id(1),
            lease_id: self.lease(1).id,
        }
    }

    fn opens(&self, scope: LeaseScope, verifier: Verifier) -> bool {
        let kind = QueryKind::LeaseTarget { scope, verifier };
        read_as(&self.tx, Actor::Internal, kind).is_ok()
    }

    /// The node reports that only the disk is left.
    fn stopped(&mut self, request: u128) -> Applied {
        self.halted(request, false)
    }

    fn halted(&mut self, request: u128, files_missing: bool) -> Applied {
        let lease_id = self.lease(request).id;
        self.send(
            HOST_ACTOR,
            Mutation::PausedEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
                lease_id,
                files_missing,
            },
        )
    }

    fn paused(&mut self, request: u128) {
        state(self.pause(self.owner, request), EphemeralState::Pausing);
        state(self.stopped(request), EphemeralState::Paused);
    }

    fn resume(&mut self, actor: Actor, request: u128) -> Applied {
        self.send(
            actor,
            Mutation::ResumeEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
            },
        )
    }

    fn admit(&mut self, request: u128) -> Applied {
        self.send(
            CONTROL_ACTOR,
            Mutation::AdmitResumedEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
                offers: Vec::new(),
            },
        )
    }

    fn release(&mut self, request: u128) -> Applied {
        self.send(
            self.owner,
            Mutation::ReleaseEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
            },
        )
    }

    fn expire(&mut self, request: u128) -> Applied {
        self.send(
            CONTROL_ACTOR,
            Mutation::ExpireEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
            },
        )
    }

    fn removed(&mut self, request: u128) {
        let lease_id = self.lease(request).id;
        let destroyed = self.send(
            HOST_ACTOR,
            Mutation::DestroyEphemeral {
                project: PROJECT,
                request_id: id(request),
                generation: LIVE,
                lease_id,
            },
        );
        state(destroyed, EphemeralState::Destroyed);
    }

    /// What the project holds of its quota, and what the node keeps free for
    /// the lease of `request`.
    fn held(&self, request: u128) -> (Resources, Option<Resources>) {
        let ([_, project], _) = charged(&self.tx);
        let ledger =
            mutation::cluster_view::ledger(&OwnerView::reader(&self.tx), HOST.node_id).unwrap();
        let reserved = self
            .request(request)
            .lease
            .and_then(|lease| ledger.reservations.get(&lease.id));
        (
            project.held.resources,
            reserved.map(|value| value.resources),
        )
    }

    fn scan(&self) -> EphemeralExpiryPage {
        let scan = QueryKind::ScanEphemeralExpiry(Default::default());
        let at = now(&self.tx);
        let query = Query {
            actor: CONTROL_ACTOR,
            at,
            kind: scan,
        };
        let Ok(View::EphemeralExpiry(page)) =
            read_view(&self.tx, query).unwrap().map(|view| view.value)
        else {
            panic!("expected a page of expiry work")
        };
        assert!(page.resuming.iter().all(|(_, node)| *node == HOST));
        page
    }

    /// The paused environments that can start now.
    fn resuming(&self) -> Vec<Uuid> {
        let resuming = self.scan().resuming.into_iter();
        resuming.map(|(target, _)| target.request_id).collect()
    }

    /// The environments whose time runs out now.
    fn due(&self) -> Vec<Uuid> {
        let due = self.scan().due.into_iter();
        due.map(|target| target.request_id).collect()
    }

    fn explain(&self, request: u128) -> Option<ErrorCode> {
        self.explain_with(request, None)
    }

    fn explain_with(
        &self,
        request: u128,
        offers: Option<Vec<EphemeralOffer>>,
    ) -> Option<ErrorCode> {
        let kind = QueryKind::ExplainEphemeral {
            project: PROJECT,
            request_id: id(request),
            offers,
        };
        let Ok(View::EphemeralPlacement(placement)) = read_as(&self.tx, self.owner, kind) else {
            panic!("expected a placement")
        };
        assert_eq!(placement.fits, placement.reason.is_none());
        placement.reason
    }
}

#[test]
fn forced_removal_fences_borrowed_environments_once() {
    use EphemeralState::*;
    let mut world = World::new();
    let another = ProjectScope {
        project_id: id(90),
        ..PROJECT
    };
    put_tenant(
        &mut world.tx,
        another,
        &[(id(120), OrganisationRole::Owner, ProjectRole::Admin)],
    );
    let mut host = fixture_node(&world.tx, HOST);
    host.cluster.budgets.failover_reserve = None;
    put_node(&mut world.tx, host);
    let permanent = id(91);
    let revision = ledger_revision(&world.tx);
    let assigned = world.send(
        CONTROL_ACTOR,
        Mutation::Assign {
            node: HOST,
            expected_revision: revision,
            workload_id: permanent,
            request: PlacementRequest {
                resources: cpu(10),
                ..placement_request()
            },
            slot: None,
        },
    );
    assert!(!matches!(assigned, Applied::Rejected(_)), "{assigned:?}");
    let begin = |world: &mut World, project, number, preemptible| {
        let submitted = world.send(
            world.owner,
            submit(
                project,
                id(number),
                EphemeralSpec {
                    resources: size(100, 50),
                    queue_deadline: now(&world.tx) + 500,
                    preemptible,
                    ..spec(1)
                },
            ),
        );
        state(submitted, Waiting);
        world.op += 1;
        let at = now(&world.tx);
        let (admitted, _) = admit_one(&mut world.tx, world.op, at);
        assert_eq!(admitted.request_id, id(number));
    };
    for number in [1, 2, 3, 4, 5, 7] {
        world.ready(number, size(100, 50));
    }
    state(world.pause(world.owner, 2), Pausing);
    world.paused(3);
    world.paused(4);
    state(world.resume(world.owner, 4), Resuming);
    state(world.release(5), Released);
    begin(&mut world, PROJECT, 6, false);
    let deadline = world.lease(7).deadline;
    tick_until(&mut world.tx, deadline);
    state(world.expire(7), Expired);

    begin(&mut world, PROJECT, 8, true);
    begin(&mut world, another, 9, true);
    let submitted = world.send(
        world.owner,
        submit(
            PROJECT,
            id(10),
            EphemeralSpec {
                resources: size(850, 50),
                queue_deadline: now(&world.tx) + 500,
                priority: 7,
                ..spec(1)
            },
        ),
    );
    state(submitted, Waiting);
    let notice = world.send(
        CONTROL_ACTOR,
        Mutation::NoticeEphemeralPreemption {
            trigger: EphemeralPreemption::HigherPriority {
                project: PROJECT,
                request_id: id(10),
                generation: LIVE,
            },
        },
    );
    let grant = grant(notice);
    assert_eq!(grant.notices.len(), 2);
    let victim = grant
        .notices
        .iter()
        .find(|notice| notice.request_id == id(8))
        .unwrap();
    tick_until(&mut world.tx, victim.deadline);
    state(
        world.send(
            CONTROL_ACTOR,
            Mutation::FinishEphemeralPreemption {
                project: PROJECT,
                request_id: id(8),
                generation: LIVE,
                lease_id: victim.lease_id,
                hold_id: grant.hold_id,
            },
        ),
        Preempted,
    );

    let held = [
        (PROJECT, 1, Ready),
        (PROJECT, 2, Pausing),
        (PROJECT, 3, Paused),
        (PROJECT, 4, Resuming),
        (PROJECT, 5, Released),
        (PROJECT, 6, Admitted),
        (PROJECT, 7, Expired),
        (PROJECT, 8, Preempted),
        (another, 9, PreemptionNotice),
    ];
    let before: Vec<_> = held
        .into_iter()
        .map(|(project, number, state)| {
            let stored = request_state(&world.tx, project, id(number));
            assert_eq!(stored.state, state);
            stored
        })
        .collect();
    let ledger = |tx: &MemoryTransaction| {
        mutation::cluster_view::ledger(&OwnerView::reader(tx), HOST.node_id).unwrap()
    };
    let original_ledger = ledger(&world.tx);
    let usage = |tx: &MemoryTransaction, scope| environment::usage(tx, scope).unwrap();
    let org = EphemeralScope::Organisation {
        organisation_id: PROJECT.organisation_id,
    };
    assert_eq!(usage(&world.tx, org).held.count, 9);
    let operator = Actor::Session(verifier(1));
    let remove = |tx: &MemoryTransaction, op, node, force| {
        Command::V2(command(
            operator,
            op,
            Some(fixture_node(tx, HOST).version),
            Mutation::RemoveNode { node, force },
        ))
    };
    let refused = remove(&world.tx, world.op + 1, HOST, false);
    assert_eq!(
        super::super::apply(&mut world.tx, refused).unwrap(),
        Outcome::V1(Applied::Rejected(ErrorCode::NodeHasReservations))
    );
    let stale = remove(
        &world.tx,
        world.op + 2,
        NodeActor {
            incarnation: HOST.incarnation + 1,
            ..HOST
        },
        true,
    );
    assert!(matches!(
        super::super::apply(&mut world.tx, stale).unwrap(),
        Outcome::V1(Applied::Rejected(_))
    ));
    assert_eq!(ledger(&world.tx), original_ledger);
    let forced = remove(&world.tx, world.op + 3, HOST, true);

    let mut old = world.tx.clone();
    assert_eq!(
        super::super::apply_under(&mut old, forced.clone(), CommandRules::ServiceHistory).unwrap(),
        Outcome::V1(Applied::Empty)
    );
    assert_eq!(ledger(&old).reservations, original_ledger.reservations);
    assert_eq!(usage(&old, org).held.count, 9);
    for request in &before {
        assert_eq!(request_state(&old, request.project, request.id), *request);
    }

    assert_eq!(
        super::super::apply(&mut world.tx, forced).unwrap(),
        Outcome::V1(Applied::Empty)
    );
    let after_ledger = ledger(&world.tx);
    assert_eq!(after_ledger.reservations.len(), 1);
    assert_eq!(
        after_ledger.reservations[&permanent],
        original_ledger.reservations[&permanent]
    );
    assert_eq!(
        world.tx.get(&RecordKey::AssignmentNode(permanent)).unwrap(),
        Some(Record::AssignmentNode(HOST.node_id))
    );
    for scope in [
        org,
        EphemeralScope::Project { project: PROJECT },
        EphemeralScope::Project { project: another },
    ] {
        assert_eq!(usage(&world.tx, scope).held, EphemeralCapacity::default());
    }
    for request in before {
        let destroyed = request_state(&world.tx, request.project, request.id);
        assert_eq!(destroyed.state, Destroyed);
        let lease = destroyed.lease.unwrap();
        assert!(lease.fenced);
        assert_eq!(
            lease.ended_as,
            request.lease.unwrap().ended_as.or(Some(Expired))
        );
        for key in [
            RecordKey::AssignmentNode(lease.id),
            RecordKey::AssignmentRevision(lease.id),
            RecordKey::EphemeralAssignment(lease.id),
        ] {
            assert!(world.tx.get(&key).unwrap().is_none(), "{key:?}");
        }
    }
    let previous = world.tx.domain_rows();
    let again = remove(&world.tx, world.op + 4, HOST, true);
    assert_eq!(
        super::super::apply(&mut world.tx, again).unwrap(),
        Outcome::V1(Applied::Empty)
    );
    assert_eq!(world.tx.domain_rows(), previous);
}

#[test]
fn a_new_start_replaces_the_measurement_and_an_old_report_cannot() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    let first = world.lease(1);
    let measured = |lease: EphemeralLease, millis| Mutation::ReadyEphemeral {
        project: PROJECT,
        request_id: id(1),
        generation: LIVE,
        lease_id: lease.id,
        startup_millis: Some(millis),
        admitted_at: Some(lease.admitted_at),
    };
    assert_eq!(first.startup_millis, None);
    state(
        world.send(HOST_ACTOR, measured(first, 412)),
        EphemeralState::Ready,
    );
    assert_eq!(world.lease(1).startup_millis, Some(412));
    assert_eq!(
        world.send(HOST_ACTOR, measured(first, 999)),
        Applied::Rejected(ErrorCode::EphemeralTransition)
    );

    state(world.pause(world.owner, 1), EphemeralState::Pausing);
    state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(world.lease(1).startup_millis, Some(412));
    tick_until(&mut world.tx, first.admitted_at + 1);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    assert_eq!(world.lease(1).startup_millis, None);
    assert_eq!(
        world.send(HOST_ACTOR, measured(first, 999)),
        Applied::Rejected(ErrorCode::EphemeralTransition)
    );
    state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(
        world.lease(1).pause_problem,
        Some(PauseProblem::StartFailed)
    );
    assert_eq!(world.lease(1).startup_millis, None);
    let retry_at = world.lease(1).admitted_at + 1;
    tick_until(&mut world.tx, retry_at);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    let next = world.lease(1);
    state(
        world.send(HOST_ACTOR, measured(next, 201)),
        EphemeralState::Ready,
    );
    assert_eq!(world.lease(1).startup_millis, Some(201));
}

#[test]
fn a_resumption_waits_for_its_own_machine_to_offer() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    state(world.pause(world.owner, 1), EphemeralState::Pausing);
    state(world.stopped(1), EphemeralState::Paused);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    let unavailable = Some(ErrorCode::Unavailable);
    assert_eq!(world.explain(1), None);
    assert_eq!(world.explain_with(1, Some(vec![])), unavailable);
    assert_eq!(
        world.explain_with(1, Some(vec![offer(SECOND, &[])])),
        unavailable
    );
    assert_eq!(world.explain_with(1, Some(vec![offer(HOST, &[])])), None);
}

#[test]
fn paused_settings_extend_existing_deadlines_and_apply_shorter_times_to_new_pauses() {
    use crate::settings::{PAUSED_MICROVM_RETENTION, SettingLimits, SettingsPlace};

    let mut world = World::new();
    let cluster = SettingsPlace::Cluster;
    let project = SettingsPlace::Project { project: PROJECT };
    let retention = &PAUSED_MICROVM_RETENTION;
    world.setting(world.operator, cluster, 1, retention, Some(10), None);
    world.setting(world.owner, project, 1, retention, Some(4), None);
    world.ready(1, size(100, 100));
    world.paused(1);

    let day = 86_400;
    let since = world.lease(1).paused_since.unwrap();
    let four_days = issuer_deadline(since, 4 * day).unwrap();
    assert_eq!(world.lease(1).kept_until, Some(four_days));
    world.setting(world.owner, project, 2, retention, Some(8), None);
    // A later cluster limit applies to a choice a project already made.
    world.setting(
        world.operator,
        cluster,
        2,
        retention,
        None,
        Some(SettingLimits {
            minimum: None,
            maximum: Some(6),
        }),
    );
    let six_days = issuer_deadline(since, 6 * day).unwrap();
    state(world.expire(1), EphemeralState::Paused);
    assert_eq!(world.lease(1).kept_until, Some(six_days));

    world.setting(
        world.operator,
        cluster,
        3,
        retention,
        Some(1),
        Some(SettingLimits {
            minimum: None,
            maximum: Some(1),
        }),
    );
    world.ready(2, size(100, 100));
    world.paused(2);
    assert_eq!(
        world.lease(2).kept_until,
        issuer_deadline(now(&world.tx), day)
    );
    assert_eq!(world.lease(1).kept_until, Some(six_days));
    world.set_clock(four_days);
    let unchanged = Applied::Rejected(ErrorCode::EphemeralTransition);
    assert_eq!(world.expire(1), unchanged);
    assert_eq!(world.lease(1).kept_until, Some(six_days));
    world.set_clock(six_days);
    state(world.expire(1), EphemeralState::Expired);
}

#[test]
fn paused_reports_keep_their_retention_rule_when_service_rollouts_are_available() {
    use crate::settings::{PAUSED_MICROVM_RETENTION, SettingsPlace};

    let day = 86_400;
    for (rules, retention_days) in [
        (CommandRules::ServiceSteps, 14),
        (CommandRules::PausedSettings, 1),
        (CommandRules::CURRENT, 1),
    ] {
        let mut world = World::new();
        world.setting(
            world.operator,
            SettingsPlace::Cluster,
            1,
            &PAUSED_MICROVM_RETENTION,
            Some(1),
            None,
        );
        world.ready(1, size(100, 100));
        state(world.pause(world.owner, 1), EphemeralState::Pausing);
        let at = now(&world.tx);
        let report = command(
            HOST_ACTOR,
            world.op + 1,
            None,
            Mutation::PausedEphemeral {
                project: PROJECT,
                request_id: id(1),
                generation: world.request(1).generation,
                lease_id: world.lease(1).id,
                files_missing: false,
            },
        );
        apply_under(&mut world.tx, Command::V2(report), rules).unwrap();
        assert_eq!(world.request(1).state, EphemeralState::Paused);
        assert_eq!(
            world.lease(1).kept_until,
            issuer_deadline(at, retention_days * day)
        );
        assert_eq!(
            world.lease(1).paused_since,
            (retention_days == 1).then_some(at)
        );
    }
}

#[test]
fn a_machine_disk_setting_governs_new_pauses_without_dropping_existing_files() {
    use crate::settings::{PAUSED_MICROVM_DISK_BUDGET, SettingLimits, SettingsPlace};

    let mut world = World::new();
    let cluster = SettingsPlace::Cluster;
    let machine = SettingsPlace::Machine {
        node_id: HOST.node_id,
    };
    let disk = &PAUSED_MICROVM_DISK_BUDGET;
    world.setting(world.operator, cluster, 1, disk, Some(5), None);
    world.ready(1, size(100, 100));
    let full = Applied::Rejected(ErrorCode::EphemeralPausedDiskFull);
    assert_eq!(world.pause(world.owner, 1), full);
    world.setting(world.operator, machine, 1, disk, Some(20), None);
    world.paused(1);

    world.setting(
        world.operator,
        cluster,
        2,
        disk,
        None,
        Some(SettingLimits {
            minimum: None,
            maximum: Some(5),
        }),
    );
    world.ready(2, size(100, 1));
    assert_eq!(world.pause(world.owner, 2), full);
    assert_eq!(world.request(1).state, EphemeralState::Paused);
    assert_eq!(world.held(1).1, Some(size(0, 100)));
    world.setting(world.operator, cluster, 3, disk, None, None);
    world.setting(world.operator, machine, 2, disk, None, None);
    world.paused(2);
}

#[test]
fn a_paused_environment_holds_only_its_disk_until_its_node_has_room_again() {
    let mut world = World::new();
    let whole = size(700, 100);
    let disk = size(0, 100);
    world.ready(1, whole);
    let lease = world.lease(1);
    state(world.pause(world.owner, 1), EphemeralState::Pausing);
    assert_eq!(
        world.held(1),
        (whole, Some(whole)),
        "its node still runs it"
    );
    let paused = state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(world.held(1), (disk, Some(disk)));
    let until = paused.lease.unwrap().kept_until.unwrap();
    let at = now(&world.tx);
    assert!((at + 14 * 86_400..at + 14 * 86_400 + 60).contains(&until));

    // Another environment takes the processors.
    world.ready(2, size(700, 0));
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    assert!(world.resuming().is_empty());
    assert_eq!(world.explain(1), Some(ErrorCode::Unavailable));
    let changed = ErrorCode::EphemeralAdmissionChanged;
    assert_eq!(world.admit(1), Applied::Rejected(changed));
    assert_eq!(world.request(1).lease.unwrap().kept_until, Some(until));

    state(world.release(2), EphemeralState::Released);
    world.removed(2);
    assert_eq!(world.explain(1), None);
    assert_eq!(world.resuming(), [id(1)]);
    let admitted = state(world.admit(1), EphemeralState::Admitted);
    let resumed = admitted.lease.unwrap();
    assert_eq!((resumed.id, resumed.node), (lease.id, lease.node));
    assert!(resumed.deadline > now(&world.tx));
    let times = (resumed.kept_until, resumed.resumed_until);
    assert_eq!(times, (None, Some(until)));
    assert_eq!(world.held(1), (whole, Some(whole)));
    world.answer(1);
    assert_eq!(world.lease(1).resumed_until, None);
}

#[test]
fn a_key_claimed_during_a_start_ends_when_the_start_fails() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    let scope = world.with_keys();
    world.paused(1);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    assert_eq!(world.claim(scope, verifier(60)), Applied::Empty);
    state(world.stopped(1), EphemeralState::Paused);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.answer(1);
    assert!(!world.opens(scope, verifier(60)));
    assert_eq!(world.claim(scope, verifier(61)), Applied::Empty);
    assert!(world.opens(scope, verifier(61)));
}

#[test]
fn a_resumed_environment_that_cannot_start_keeps_its_files() {
    let mut world = World::new();
    world.ready(1, size(700, 100));
    world.paused(1);
    let until = world.lease(1).kept_until;
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    // Its node could not start it.
    assert_eq!(world.lease(1).pause_problem, None);
    state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(world.lease(1).kept_until, until);
    assert_eq!(world.held(1).0, size(0, 100));
    let problem = |world: &World| world.lease(1).pause_problem;
    assert_eq!(problem(&world), Some(PauseProblem::StartFailed));

    // Its node did not find its files.
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    assert_eq!(problem(&world), None);
    state(world.halted(1, true), EphemeralState::Paused);
    assert_eq!(world.lease(1).kept_until, until);
    assert_eq!(world.held(1).0, size(0, 100));
    assert_eq!(problem(&world), Some(PauseProblem::FilesMissing));

    // Its node did not answer before the deadline of the new start.
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    let deadline = world.lease(1).deadline;
    tick_until(&mut world.tx, deadline);
    state(world.expire(1), EphemeralState::Pausing);
    state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(world.lease(1).kept_until, until);
    assert_eq!(problem(&world), Some(PauseProblem::StartFailed));
}

/// A control node that was restored from before the pause has it as ready.
#[test]
fn an_environment_that_its_node_paused_before_a_restore_is_paused_again() {
    let mut world = World::new();
    let disk = size(0, 100);
    world.ready(1, size(100, 100));
    let paused = state(world.stopped(1), EphemeralState::Paused);
    assert_eq!(world.held(1), (disk, Some(disk)));
    let lease = paused.lease.unwrap();
    assert!(lease.kept_until.is_some());
    assert_eq!(lease.pause_problem, None);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.answer(1);
    // The part of the disk for paused ones is full, but its disk is there.
    world.ready(2, size(100, 150));
    world.ready(3, size(100, 150));
    world.paused(2);
    world.paused(3);
    state(world.stopped(1), EphemeralState::Paused);
    // A new pause waits for room, and an end is not undone.
    world.ready(4, size(100, 10));
    let full = Applied::Rejected(ErrorCode::EphemeralPausedDiskFull);
    assert_eq!(world.pause(world.owner, 4), full);
    let refused = Applied::Rejected(ErrorCode::EphemeralTransition);
    state(world.release(1), EphemeralState::Released);
    assert_eq!(world.stopped(1), refused);
}

/// The scan for lapsed leases reads a few at a time. A paused environment does
/// not wait for its page, or a new request would take its room meanwhile.
#[test]
fn a_paused_environment_is_found_at_once_among_many_others() {
    let mut world = World::new();
    // The node has room for 850: the rest is its failover reserve.
    for request in 1..=12 {
        world.ready(request, size(70, 0));
    }
    let last = |world: &World| (1..=12).max_by_key(|&other| world.lease(other).id).unwrap();
    let paused = last(&world);
    world.paused(paused);
    world.ready(13, size(70, 0));
    state(world.resume(world.owner, paused), EphemeralState::Resuming);
    assert!(world.resuming().is_empty());
    state(world.release(13), EphemeralState::Released);
    world.removed(13);
    assert_eq!(world.resuming(), [id(paused)]);

    // One that is too large now does not stop the ones behind it.
    let mut value = world.request(paused);
    value.spec.resources = size(900, 0);
    put_resource(
        &mut world.tx,
        Subject::Object(obj(Collection::Ephemeral { project: PROJECT }, id(paused))),
        Resource::Ephemeral(Box::new(value)),
    );
    let other = if paused == 1 { 2 } else { 1 };
    world.paused(other);
    state(world.resume(world.owner, other), EphemeralState::Resuming);
    assert_eq!(world.resuming(), [id(other)]);
}

#[test]
fn only_a_linux_sandbox_can_be_paused() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    let mut value = world.request(1);
    value.spec.kind = EphemeralKind::Desktop;
    put_resource(
        &mut world.tx,
        Subject::Object(obj(Collection::Ephemeral { project: PROJECT }, id(1))),
        Resource::Ephemeral(Box::new(value)),
    );
    let refused = Applied::Rejected(ErrorCode::EphemeralPauseUnsupported);
    assert_eq!(world.pause(world.owner, 1), refused);
    assert_eq!(world.request(1).state, EphemeralState::Ready);
}

#[test]
fn only_who_started_an_environment_resumes_it_and_its_key_ends_with_a_pause() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    let scope = world.with_keys();
    let opens = |world: &World| world.opens(scope, verifier(60));
    assert_eq!(world.claim(scope, verifier(60)), Applied::Empty);
    assert!(opens(&world));
    state(world.pause(world.member, 1), EphemeralState::Pausing);
    assert!(!opens(&world));
    state(world.stopped(1), EphemeralState::Paused);
    let refused = Applied::Rejected(ErrorCode::NotFound);
    assert_eq!(world.resume(world.member, 1), refused);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    // Pausing it again stops its wait.
    state(world.pause(world.member, 1), EphemeralState::Paused);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.answer(1);
    assert!(!opens(&world), "the old key opened the resumed environment");
    assert_eq!(world.claim(scope, verifier(61)), Applied::Empty);
}

#[test]
fn paused_environments_share_a_part_of_the_disk_of_their_node() {
    let mut world = World::new();
    for request in 1..=3 {
        world.ready(request, size(100, 150));
    }
    world.paused(1);
    // One that is still stopping counts too.
    state(world.pause(world.owner, 2), EphemeralState::Pausing);
    let full = Applied::Rejected(ErrorCode::EphemeralPausedDiskFull);
    assert_eq!(world.pause(world.owner, 3), full);
    assert_eq!(world.request(3).state, EphemeralState::Ready);
    state(world.release(1), EphemeralState::Released);
    state(world.pause(world.owner, 3), EphemeralState::Pausing);
}

/// It is paused again if it cannot start, so its part of the disk stays taken
/// until its guest answers.
#[test]
fn a_starting_environment_keeps_its_part_of_the_disk_for_paused_ones() {
    let mut world = World::new();
    for request in 1..=3 {
        world.ready(request, size(100, 150));
    }
    world.paused(1);
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.paused(2);
    let full = Applied::Rejected(ErrorCode::EphemeralPausedDiskFull);
    assert_eq!(world.pause(world.owner, 3), full);
    world.answer(1);
    state(world.pause(world.owner, 3), EphemeralState::Pausing);
}

#[test]
fn a_paused_environment_ends_when_its_time_is_over_or_when_it_is_released() {
    let mut world = World::new();
    world.ready(1, size(100, 100));
    world.ready(2, size(100, 100));
    world.paused(1);
    world.paused(2);
    // The deadline of the lease itself no longer counts.
    let deadline = world.lease(2).deadline;
    tick_until(&mut world.tx, deadline + 10);
    let early = Applied::Rejected(ErrorCode::EphemeralTransition);
    assert_eq!(world.expire(1), early);
    state(world.release(2), EphemeralState::Released);
    // Move the fixture clock to the deadline previously shown to its owner.
    world.set_clock(world.lease(1).kept_until.unwrap());
    state(world.expire(1), EphemeralState::Expired);
    world.removed(1);
    world.removed(2);
    assert_eq!(world.held(1), (Resources::default(), None));
    assert_eq!(charged(&world.tx).1, 0);
}

#[test]
fn an_environment_that_asked_for_it_is_paused_shortly_before_its_deadline() {
    let mut world = World::new();
    world.ready_as(1, size(100, 100), true);
    world.ready(2, size(100, 100));
    let early = Applied::Rejected(ErrorCode::EphemeralTransition);
    let lead = u64::from(world.request(1).spec.duration_seconds / 4).min(30);
    let deadline = world.lease(1).deadline;
    tick_until(&mut world.tx, deadline - lead - 1);
    assert!(world.due().is_empty());
    assert_eq!(world.expire(1), early);
    // A renewal says that it is still used.
    let renew = Mutation::RenewEphemeral {
        project: PROJECT,
        request_id: id(1),
        generation: LIVE,
        deadline: deadline + 40,
    };
    state(world.send(world.owner, renew), EphemeralState::Ready);
    tick_until(&mut world.tx, deadline);
    assert_eq!(world.due(), [id(2)]);
    state(world.expire(2), EphemeralState::Expired);
    tick_until(&mut world.tx, deadline + 40 - lead);
    assert_eq!(world.due(), [id(1)]);
    state(world.expire(1), EphemeralState::Pausing);
    state(world.stopped(1), EphemeralState::Paused);
    // It asks for the same after every resume.
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.answer(1);
    let deadline = world.lease(1).deadline;
    // Control was away when its time ran out. Its node kept the disk.
    tick_until(&mut world.tx, deadline + 5);
    state(world.expire(1), EphemeralState::Pausing);
}

#[test]
fn a_node_that_stopped_it_at_its_end_pauses_it_even_after_a_renewal() {
    let mut world = World::new();
    world.ready_as(1, size(100, 100), true);
    world.ready(2, size(100, 100));
    // The renewal did not reach the node, which stopped it and kept its disk.
    let deadline = world.lease(1).deadline;
    let renew = Mutation::RenewEphemeral {
        project: PROJECT,
        request_id: id(1),
        generation: LIVE,
        deadline: deadline + 40,
    };
    state(world.send(world.owner, renew), EphemeralState::Ready);
    tick_until(&mut world.tx, deadline);
    state(world.stopped(1), EphemeralState::Paused);
    // Only its disk is still held, next to all of the other.
    assert_eq!(world.held(1).0, size(100, 200));
    assert_eq!(world.lease(1).pause_problem, None);

    // The share for paused disks is full, but its disk is kept already.
    let mut world = World::new();
    world.ready(1, size(100, 300));
    world.ready_as(2, size(100, 100), true);
    world.paused(1);
    state(world.stopped(2), EphemeralState::Paused);
}

#[test]
fn a_pause_that_only_the_node_reports_ends_the_key_too() {
    let mut world = World::new();
    world.ready_as(1, size(100, 100), true);
    let scope = world.with_keys();
    assert_eq!(world.claim(scope, verifier(60)), Applied::Empty);
    assert!(world.opens(scope, verifier(60)));
    state(world.stopped(1), EphemeralState::Paused);
    assert!(!world.opens(scope, verifier(60)));
    state(world.resume(world.owner, 1), EphemeralState::Resuming);
    state(world.admit(1), EphemeralState::Admitted);
    world.answer(1);
    assert!(!world.opens(scope, verifier(60)));
    assert_eq!(world.claim(scope, verifier(61)), Applied::Empty);
}

#[test]
fn an_environment_without_room_for_its_disk_runs_on_and_is_wiped_at_its_deadline() {
    let mut world = World::new();
    world.ready(1, size(100, 300));
    world.ready_as(2, size(100, 100), true);
    world.paused(1);
    let deadline = world.lease(2).deadline;
    let refused = Applied::Rejected(ErrorCode::EphemeralTransition);
    tick_until(&mut world.tx, deadline - 1);
    assert!(world.due().is_empty());
    assert_eq!(world.expire(2), refused);
    tick_until(&mut world.tx, deadline);
    // Its node can report the end before control acts on it.
    assert_eq!(world.stopped(2), refused);
    assert_eq!(world.due(), [id(2)]);
    state(world.expire(2), EphemeralState::Expired);
}

#[test]
fn only_a_sandbox_can_ask_to_be_paused_at_its_end() {
    let desktop = EphemeralSpec {
        kind: EphemeralKind::Desktop,
        pause_at_end: true,
        ..spec(1)
    };
    let refused = Err(ErrorCode::EphemeralPauseUnsupported);
    assert_eq!(desktop.validate(PROJECT), refused);
    let sandbox = EphemeralSpec {
        kind: EphemeralKind::LinuxSandbox,
        ..desktop
    };
    assert_eq!(sandbox.validate(PROJECT), Ok(()));
}
