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
    assert!(ended
        .steps
        .iter()
        .any(|step| step.action == Restored && step.at > deadline));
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
    assert!(ended
        .steps
        .iter()
        .any(|step| step.service == "fixture" && step.action == Restored && step.at > deadline));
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

/// Lead the release with a new leader every nine minutes until it ends.
fn end_with_repeated_elections(
    cluster: &mut Cluster,
    mut current: StackRelease,
    seconds: Timestamp,
) -> StackRelease {
    let started = now(cluster);
    while matches!(current.result, StackReleaseResult::Installing { .. }) {
        let elapsed = now(cluster) - started;
        assert!(elapsed < seconds, "elections kept it alive: {current:?}");
        current = advance(cluster, &current, 1 + elapsed / 540);
        flush(cluster, 4);
    }
    current
}

#[test]
fn repeated_elections_do_not_keep_a_release_that_never_starts_alive() {
    let (mut cluster, base) = fixture(2);
    let good = install_good(&mut cluster, &base, "good", 41051);
    let (stuck, _) = release_spec(base, "stuck", false);
    let began = apply(&mut cluster, stuck, 41052);
    let waiting = advance(&mut cluster, &began, 1);
    cluster
        .launches
        .insert(live(&cluster, cluster.service()).generation, Launch::Hang);
    let ended = end_with_repeated_elections(&mut cluster, waiting, 700);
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

#[test]
fn repeated_elections_do_not_extend_the_room_wait() {
    let (mut cluster, _, next, images) = without_spare_room();
    let waiting = request_room(&mut cluster, next, images);
    let ended = end_with_repeated_elections(&mut cluster, waiting, 700);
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
