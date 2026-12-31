use super::*;
use crate::StackReleaseStepAction::Restored;

fn checked(spec: PermanentSpec) -> PermanentSpec {
    let mut spec = with_health_check(spec);
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    let check = service.containers[0].health_check.as_mut().unwrap();
    check.start_period_seconds = 0;
    check.interval_seconds = 2;
    check.timeout_seconds = 1;
    check.failure_threshold = 2;
    check.success_threshold = 1;
    spec
}

fn advance(cluster: &mut Cluster, current: &StackRelease, epoch: u64) -> StackRelease {
    let StackReleaseResult::Installing { position } = current.result else {
        panic!(
            "release stopped before it could advance: {:?}",
            current.result
        );
    };
    release(send(
        cluster,
        StackReleaseAction::Advance {
            number: current.number,
            position,
            epoch,
        },
    ))
}

fn pass(cluster: &mut Cluster, volumes: bool) {
    resolve_fixture_images(cluster);
    cluster.tick(2);
    cluster.control();
    if volumes {
        fixture_volume_work(cluster);
    }
    cluster.hosts();
}

fn until(
    cluster: &mut Cluster,
    mut current: StackRelease,
    epoch: u64,
    volumes: bool,
    done: impl Fn(&StackReleaseProgress) -> bool,
) -> StackRelease {
    for _ in 0..340 {
        if active_release(cluster).is_some_and(|active| done(&active.progress)) {
            return current;
        }
        current = advance(cluster, &current, epoch);
        pass(cluster, volumes);
    }
    panic!("release never reached the expected phase: {current:?}");
}

fn finish_after_election(
    cluster: &mut Cluster,
    mut current: StackRelease,
    volumes: bool,
) -> StackRelease {
    for _ in 0..340 {
        if !matches!(current.result, StackReleaseResult::Installing { .. }) {
            return current;
        }
        current = advance(cluster, &current, 2);
        pass(cluster, volumes);
    }
    panic!("release stalled after the election: {current:?}");
}

fn election_near_deadline(cluster: &mut Cluster) -> Timestamp {
    let deadline = active_release(cluster).unwrap().progress.deadline.unwrap();
    // Let the hosts keep reporting while control cannot advance the release.
    // The old deadline still has time left, but less than a fresh proof needs.
    assert!(now(cluster) + 4 < deadline);
    while now(cluster) + 4 < deadline {
        cluster.tick(1);
        cluster.hosts();
    }
    assert!(now(cluster) < deadline && now(cluster) + 10 > deadline);
    deadline
}

fn ready_to_prove(wait: Option<&StackReleaseWait>) -> bool {
    wait.is_some_and(|wait| wait.attempted && !wait.settling.is_empty() && wait.proven.is_empty())
}

#[test]
fn an_election_gives_an_install_time_to_prove_a_ready_copy_again() {
    let (mut cluster, base) = fixture(3);
    let base = checked(base);
    install_good(&mut cluster, &base, "web-v1", 41001);
    let (next, _) = release_spec(base, "web-v2", false);
    let began = apply(&mut cluster, next.clone(), 41002);
    let waiting = until(&mut cluster, began, 1, false, |progress| {
        progress.deadline.is_some() && ready_to_prove(progress.waiting.as_ref())
    });
    let deadline = election_near_deadline(&mut cluster);
    let installed = finish_after_election(&mut cluster, waiting, false);
    assert_eq!(
        installed.result,
        StackReleaseResult::Installed,
        "{installed:?}"
    );
    assert!(installed.steps.iter().any(|step| step.at > deadline));
    assert_eq!(live(&cluster, cluster.service()).spec, next);
    assert_eq!(cluster.serving(cluster.service()).len(), 3);
}

#[test]
fn an_election_gives_recovery_time_to_prove_a_restored_copy_again() {
    let (mut cluster, base) = fixture(1);
    let base = checked(base);
    let good = install_good(&mut cluster, &base, "good", 41011);
    let (bad, _) = release_spec(base, "bad", false);
    let began = apply(&mut cluster, bad, 41012);
    let waiting = advance(&mut cluster, &began, 1);
    cluster.launches.insert(
        live(&cluster, cluster.service()).generation,
        Launch::Unhealthy,
    );
    let recovering = until(&mut cluster, waiting, 1, false, |progress| {
        progress.recovering.is_some()
            && progress.deadline.is_some()
            && ready_to_prove(progress.waiting.as_ref())
    });
    let deadline = election_near_deadline(&mut cluster);
    let ended = finish_after_election(&mut cluster, recovering, false);
    assert!(
        matches!(
            ended.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseServiceUnready,
                recovery_error: None,
                ..
            }
        ),
        "{ended:?}"
    );
    assert!(
        ended
            .steps
            .iter()
            .any(|step| step.action == Restored && step.at > deadline)
    );
    assert_eq!(live(&cluster, cluster.service()).spec, good);
    assert_eq!(cluster.serving(cluster.service()).len(), 1);
}

#[test]
fn an_election_gives_the_old_volume_writer_time_to_prove_readiness_again() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    for host in [HOST, SECOND] {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    give_volume_room(&mut cluster.tx, 1 << 20);
    let donor = cluster.service();
    let project = donor.collection.project().unwrap();
    let volume = volume_object(project, id(41020));
    provision_service_volume(&mut cluster.tx, cluster.owner, volume, id(41021), 9000);
    let receiver = Object {
        id: id(41022),
        ..donor
    };
    let base = checked(live(&cluster, donor).spec);
    let (mut writer, _) = release_spec(base.clone(), "writer", false);
    let PermanentConfig::Service(service) = &mut writer.workload else {
        unreachable!()
    };
    service.containers[0].volumes = vec![crate::ServiceVolumeRef {
        id: volume.id,
        destination: Some("/data".into()),
    }];
    let began = apply(&mut cluster, writer.clone(), 41023);
    assert_eq!(
        drive_release_with(&mut cluster, began, |_, _| {}, fixture_volume_work).result,
        StackReleaseResult::Installed
    );
    let mut next = writer.clone();
    next.name = "receiver".into();
    let (without_volume, _) = release_spec(base, "without-volume", false);
    let began = with_services(
        &mut cluster,
        vec![(donor, without_volume), (receiver, next)],
        41024,
    );
    let receiver_wait = until(&mut cluster, began, 1, true, |progress| {
        progress
            .waiting
            .as_ref()
            .is_some_and(|wait| wait.service == receiver.id && wait.installed)
    });
    cluster
        .launches
        .insert(live(&cluster, receiver).generation, Launch::Crash);
    let restoring = until(&mut cluster, receiver_wait, 1, true, |progress| {
        progress.restoring_donors
            && progress.deadline.is_some()
            && ready_to_prove(progress.donor_wait.as_ref())
    });
    let deadline = election_near_deadline(&mut cluster);
    let ended = finish_after_election(&mut cluster, restoring, true);
    assert!(
        matches!(
            ended.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseServiceUnready,
                recovery_error: None,
                ..
            }
        ),
        "{ended:?}"
    );
    assert!(
        ended
            .steps
            .iter()
            .any(|step| step.service == "fixture" && step.action == Restored && step.at > deadline)
    );
    assert_eq!(live(&cluster, donor).spec, writer);
    assert_eq!(cluster.serving(donor).len(), 1);
}

#[test]
fn an_unhealthy_release_stops_within_one_health_window_after_an_election() {
    let (mut cluster, base) = fixture(1);
    let (bad, _) = release_spec(checked(base), "bad", false);
    let window = crate::apply::stack_releases::health_window(&bad);
    let object = Object {
        id: id(41031),
        ..cluster.service()
    };
    let mut bad = bad;
    bad.name = "new-service".into();
    let began = with_services(&mut cluster, vec![(object, bad)], 41032);
    let waiting = advance(&mut cluster, &began, 1);
    cluster
        .launches
        .insert(live(&cluster, object).generation, Launch::Unhealthy);
    let waiting = until(&mut cluster, waiting, 1, false, |progress| {
        progress.deadline.is_some()
            && progress
                .waiting
                .as_ref()
                .is_some_and(|wait| wait.attempted && wait.settling.is_empty())
    });
    election_near_deadline(&mut cluster);
    let elected_at = now(&cluster);
    let ended = finish_after_election(&mut cluster, waiting, false);
    assert!(
        matches!(
            ended.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseServiceUnready,
                recovery_error: None,
                ..
            }
        ),
        "{ended:?}"
    );
    assert!(now(&cluster) <= elected_at + window + 2);
}

/// Lead the release with a new leader every `term` seconds until it ends.
fn end_with_repeated_elections(
    cluster: &mut Cluster,
    mut current: StackRelease,
    term: Timestamp,
    seconds: Timestamp,
) -> StackRelease {
    let started = now(cluster);
    while matches!(current.result, StackReleaseResult::Installing { .. }) {
        let elapsed = now(cluster) - started;
        assert!(elapsed < seconds, "elections kept it alive: {current:?}");
        current = advance(cluster, &current, 2 + elapsed / term);
        flush(cluster, 4);
    }
    current
}

/// Each term is long enough for a restored copy to prove itself.
const TERMS: [Timestamp; 3] = [20, 60, 300];

#[test]
fn repeated_elections_do_not_keep_a_release_that_never_starts_alive() {
    for term in TERMS {
        let (mut cluster, base) = fixture(2);
        let good = install_good(&mut cluster, &base, "good", 41051);
        let (stuck, _) = release_spec(base, "stuck", false);
        let began = apply(&mut cluster, stuck, 41052);
        let waiting = advance(&mut cluster, &began, 1);
        cluster
            .launches
            .insert(live(&cluster, cluster.service()).generation, Launch::Hang);
        let ended = end_with_repeated_elections(&mut cluster, waiting, term, 700);
        assert!(
            matches!(
                ended.result,
                StackReleaseResult::Stopped {
                    reason: ErrorCode::ReleaseNoProgress,
                    recovery_error: None,
                    ..
                }
            ),
            "{ended:?}"
        );
        assert_eq!(live(&cluster, cluster.service()).spec, good);
        assert_eq!(cluster.serving(cluster.service()).len(), 2);
    }
}

#[test]
fn repeated_elections_do_not_extend_the_room_wait() {
    for term in TERMS {
        let (mut cluster, _, next, images) = without_spare_room();
        let waiting = request_room(&mut cluster, next, images);
        let ended = end_with_repeated_elections(&mut cluster, waiting, term, 700);
        assert!(
            matches!(
                ended.result,
                StackReleaseResult::Stopped {
                    reason: ErrorCode::ReleaseNoRoom,
                    recovery_error: None,
                    ..
                }
            ),
            "{ended:?}"
        );
        assert_eq!(cluster.serving(cluster.service()).len(), 3);
    }
}

#[test]
fn repeated_elections_do_not_extend_the_final_check() {
    for term in [4, 20, 60] {
        let (mut cluster, base) = fixture(1);
        let object = cluster.service();
        let first = pair(&mut cluster, &base, "web-v1", "worker-v1", 41061);
        assert_eq!(
            drive_pinned_release(&mut cluster, first).result,
            StackReleaseResult::Installed
        );
        let began = pair(&mut cluster, &base, "web-v2", "worker-v2", 41062);
        let second = until(&mut cluster, began, 1, false, |progress| {
            progress
                .waiting
                .as_ref()
                .is_some_and(|wait| wait.service != object.id)
        });
        // The first service passed its step and now goes down for good.
        cluster
            .launches
            .insert(live(&cluster, object).generation, Launch::Crash);
        let checking = until(&mut cluster, second, 1, false, |progress| {
            progress.finishing.is_some()
        });
        let ended = end_with_repeated_elections(&mut cluster, checking, term, 640);
        assert!(
            matches!(&ended.result, StackReleaseResult::Stopped { service, .. } if service == "fixture"),
            "{ended:?}"
        );
    }
}

#[test]
fn copies_that_keep_failing_do_not_renew_the_limit() {
    // Each copy runs long enough to prove itself, but never all together.
    for (running, term) in [(16, 100_000), (60, 60)] {
        let (mut cluster, base) = fixture(3);
        let good = install_good(&mut cluster, &base, "good", 41071);
        let object = cluster.service();
        let fails = Launch::CrashAfter {
            download: 0,
            running,
        };
        cluster
            .launches
            .insert(live(&cluster, object).generation, fails);
        let (flapping, _) = release_spec(base, "flapping", false);
        let began = apply(&mut cluster, flapping, 41072);
        let waiting = advance(&mut cluster, &began, 1);
        cluster
            .launches
            .insert(live(&cluster, object).generation, fails);
        let ended = end_with_repeated_elections(&mut cluster, waiting, term, 1_800);
        assert!(
            matches!(ended.result, StackReleaseResult::Stopped { .. }),
            "{ended:?}"
        );
        assert_eq!(live(&cluster, object).spec, good);
    }
}

/// Two services with a readiness window of about 400 seconds fail in turn
/// during the final check. The one being checked recovers `delay(visit)` seconds
/// after its visit began, and then the other one fails, for `visits` visits.
/// Returns the release and how long its final check took.
fn fail_in_turn(
    term: Timestamp,
    visits: usize,
    delay: impl Fn(usize) -> Timestamp,
) -> (StackRelease, Timestamp) {
    let (mut cluster, base) = fixture(1);
    let mut base = checked(base);
    let PermanentConfig::Service(service) = &mut base.workload else {
        unreachable!()
    };
    let check = service.containers[0].health_check.as_mut().unwrap();
    check.start_period_seconds = 400;
    install_good(&mut cluster, &base, "good", 41101);
    let first = cluster.service();
    let second = Object {
        id: id(40001),
        ..first
    };
    let mut current = pair(&mut cluster, &base, "web", "worker", 41102);
    let mut started = None;
    let mut visit = (0, None, 0);
    while matches!(current.result, StackReleaseResult::Installing { .. }) {
        let at = now(&cluster);
        assert!(started.is_none_or(|started| at - started < 10_000));
        let epoch = 1 + at / term;
        current = advance(&mut cluster, &current, epoch);
        let Some(active) = active_release(&cluster) else {
            break;
        };
        let waiting = active.progress.waiting.map(|wait| wait.service);
        let fails = if active.progress.finishing.is_some() {
            started.get_or_insert(at);
            if visit.1 != waiting {
                visit = (visit.0 + 1, waiting, at);
            }
            let checked = if waiting == Some(first.id) {
                [first, second]
            } else {
                [second, first]
            };
            if at - visit.2 < delay(visit.0) {
                Some(checked[0])
            } else {
                (visit.0 < visits).then_some(checked[1])
            }
        } else {
            (waiting == Some(second.id)).then_some(first)
        };
        cluster.launches.clear();
        if let Some(object) = fails {
            let generation = live(&cluster, object).generation;
            cluster.launches.insert(generation, Launch::Unhealthy);
        }
        pass(&mut cluster, false);
    }
    let took = now(&cluster) - started.unwrap();
    (current, took)
}

#[test]
fn a_recovery_in_the_final_check_gives_the_next_service_its_own_limit() {
    for term in [100_000, 60] {
        // Both services come back a second time, each within its own window.
        let (ended, took) = fail_in_turn(term, 4, |visit| [0, 4, 4, 330, 300][visit]);
        assert_eq!(ended.result, StackReleaseResult::Installed, "{ended:?}");
        assert!(took > 640);
    }
}

#[test]
fn services_that_fail_in_turn_end_after_their_renewals() {
    for term in [100_000, 60, 12] {
        for delay in [4, 200, 380] {
            let (ended, took) = fail_in_turn(term, usize::MAX, |_| delay);
            assert!(
                matches!(
                    ended.result,
                    StackReleaseResult::Stopped {
                        reason: ErrorCode::ReleaseServiceUnready,
                        ..
                    }
                ),
                "{ended:?}"
            );
            // Two first visits and two renewals. A visit ends with its only proof.
            assert!(took <= 4 * 620, "{term} {delay}: {took}");
        }
    }
}

#[test]
fn one_failing_copy_does_not_use_up_the_progress_of_another() {
    let (mut cluster, base) = fixture(1);
    let mut base = checked(base);
    let PermanentConfig::Service(service) = &mut base.workload else {
        unreachable!()
    };
    let check = service.containers[0].health_check.as_mut().unwrap();
    check.start_period_seconds = 600;
    let object = Object {
        id: id(41111),
        ..cluster.service()
    };
    let (mut spec, _) = release_spec(base, "new-service", false);
    spec.name = "new-service".into();
    let began = with_services(
        &mut cluster,
        vec![(object, spec.with_replica_count(2))],
        41112,
    );
    let mut current = advance(&mut cluster, &began, 1);
    let generation = live(&cluster, object).generation;
    // The second copy keeps crashing while the first one proves itself again
    // and again in new containers.
    cluster.failing_slots.insert(1, generation);
    let mut proofs = BTreeSet::new();
    let mut last = 0;
    while matches!(current.result, StackReleaseResult::Installing { .. }) {
        current = advance(&mut cluster, &current, 1);
        let Some(progress) = active_release(&cluster).map(|active| active.progress) else {
            break;
        };
        let proven = progress.waiting.unwrap().proven;
        if let Some(permit) = proven.get(&0) {
            if proofs.insert(*permit) {
                last = progress.progress_at.unwrap();
            }
        }
        if proven.contains_key(&1) {
            assert_eq!(progress.progress_at, Some(now(&cluster)));
            assert!(now(&cluster) > last && proofs.len() >= 5);
            return;
        }
        if proofs.len() >= 5 {
            cluster.failing_slots.clear();
        }
        pass(&mut cluster, false);
        let first = container::progress(&OwnerView::reader(&cluster.tx), object, 0)
            .unwrap()
            .filter(|progress| proofs.contains(&progress.work.permit.id));
        if let Some(RemoteProgress {
            work,
            result: RemoteResult::Probe { .. },
            ..
        }) = first
        {
            cluster.report(
                work,
                RemoteResult::Exited {
                    container: 0,
                    exit_status: 1,
                },
            );
        }
    }
    panic!("the second copy never proved itself: {current:?} {proofs:?}");
}

#[test]
fn an_election_at_the_limit_lets_a_ready_copy_finish_its_proof() {
    for election in [592, 594, 598] {
        let (mut cluster, base) = fixture(1);
        let mut base = checked(base);
        let PermanentConfig::Service(service) = &mut base.workload else {
            unreachable!()
        };
        let check = service.containers[0].health_check.as_mut().unwrap();
        check.start_period_seconds = 600;
        install_good(&mut cluster, &base, "good", 41081);
        let (next, _) = release_spec(base, "slow", false);
        let began = apply(&mut cluster, next.clone(), 41082);
        let waiting = advance(&mut cluster, &began, 1);
        let generation = live(&cluster, cluster.service()).generation;
        cluster.launches.insert(generation, Launch::Unhealthy);
        let mut current = until(&mut cluster, waiting, 1, false, |progress| {
            progress.waiting.as_ref().is_some_and(|wait| wait.attempted)
        });
        let since = active_release(&cluster)
            .unwrap()
            .progress
            .progress_at
            .unwrap();
        while matches!(current.result, StackReleaseResult::Installing { .. }) {
            let elapsed = now(&cluster) - since;
            if elapsed >= 586 {
                cluster.launches.remove(&generation);
            }
            let epoch = if elapsed < election { 1 } else { 2 };
            current = advance(&mut cluster, &current, epoch);
            pass(&mut cluster, false);
        }
        assert_eq!(current.result, StackReleaseResult::Installed, "{current:?}");
        assert!(now(&cluster) - since > 600);
        assert_eq!(live(&cluster, cluster.service()).spec, next);
    }
}

#[test]
fn repeated_elections_do_not_renew_the_time_for_a_last_proof() {
    let (mut cluster, base) = fixture(1);
    install_good(&mut cluster, &base, "good", 41091);
    let (next, _) = release_spec(base, "next", false);
    let began = apply(&mut cluster, next, 41092);
    // No leader stays long enough to see a proof, in the update or after it.
    let ended = end_with_repeated_elections(&mut cluster, began, 4, 1_300);
    assert!(
        matches!(
            ended.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseNoProgress,
                recovery_error: Some(ErrorCode::ReleaseNoProgress),
                ..
            }
        ),
        "{ended:?}"
    );
    assert_eq!(cluster.serving(cluster.service()).len(), 1);
}
