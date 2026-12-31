use super::super::moves::Launch;
use super::*;

#[path = "recovery/matrix.rs"]
mod matrix;

#[path = "recovery/leader_change.rs"]
mod leader_change;

const HOSTS: [NodeActor; 3] = [HOST, SECOND, THIRD];

fn fixture(replicas: u16) -> (Cluster, PermanentSpec) {
    let mut cluster = Cluster::new(&HOSTS, replicas);
    for host in HOSTS {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 12));
    }
    let base = live(&cluster, cluster.service()).spec;
    (cluster, base)
}

fn live(cluster: &Cluster, object: Object) -> PermanentResource {
    permanent::row(&cluster.tx, object).ok().unwrap()
}

fn now(cluster: &Cluster) -> Timestamp {
    maintenance::clock(&cluster.tx).unwrap().at
}

fn apply(cluster: &mut Cluster, spec: PermanentSpec, intent: u128) -> StackRelease {
    let object = cluster.service();
    release(send(cluster, apply_target(object.id, spec, intent)))
}

fn rollback(to: Option<Version>) -> StackReleaseAction {
    StackReleaseAction::RollBack {
        to,
        remove: false,
        preview: false,
        confirm: true,
    }
}

fn bigger(mut spec: PermanentSpec, multiplier: u64) -> PermanentSpec {
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].resources.cpu_millicores *= multiplier;
    spec
}

fn flush(cluster: &mut Cluster, seconds: u8) {
    resolve_fixture_images(cluster);
    cluster.tick(seconds);
    cluster.control();
    cluster.hosts();
}

fn with_health_check(mut spec: PermanentSpec) -> PermanentSpec {
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].ports.push(crate::ServicePort {
        name: "http".into(),
        port: 8080,
        clients: None,
    });
    service.containers[0].health_check = Some(HealthCheck {
        port: "http".into(),
        path: None,
        start_period_seconds: 200,
        interval_seconds: 10,
        timeout_seconds: 2,
        failure_threshold: 3,
        success_threshold: 2,
    });
    spec
}

fn install_good(
    cluster: &mut Cluster,
    base: &PermanentSpec,
    name: &str,
    intent: u128,
) -> PermanentSpec {
    let (version, _) = release_spec(base.clone(), name, false);
    let began = apply(cluster, version.clone(), intent);
    assert_eq!(
        drive_pinned_release(cluster, began).result,
        StackReleaseResult::Installed
    );
    version
}

fn with_services(
    cluster: &mut Cluster,
    specs: Vec<(Object, PermanentSpec)>,
    intent: u128,
) -> StackRelease {
    let main = cluster.service();
    release(send(
        cluster,
        StackReleaseAction::Apply {
            intent: id(intent),
            services: specs
                .into_iter()
                .map(|(object, spec)| StackReleaseTarget {
                    service: object.id,
                    spec,
                    adopt: object == main,
                    overwrite: false,
                })
                .collect(),
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ))
}

fn pair(
    cluster: &mut Cluster,
    base: &PermanentSpec,
    fixture: &str,
    worker: &str,
    intent: u128,
) -> StackRelease {
    let first = cluster.service();
    let second = Object {
        id: id(40001),
        ..first
    };
    let (version, _) = release_spec(base.clone(), fixture, false);
    let (mut worker, _) = release_spec(base.clone(), worker, false);
    worker.name = "worker".into();
    with_services(cluster, vec![(first, version), (second, worker)], intent)
}

#[test]
fn unchanged_proven_settings_do_not_block_repairing_a_dependency() {
    for corrected in [false, true] {
        let (mut cluster, base) = fixture(1);
        let object = cluster.service();
        let worker = Object {
            id: id(40001),
            ..object
        };
        let first = pair(&mut cluster, &base, "web", "worker-v1", 40010);
        assert_eq!(
            drive_pinned_release(&mut cluster, first).result,
            StackReleaseResult::Installed
        );
        let second = pair(&mut cluster, &base, "web", "worker-v2", 40011);
        assert_eq!(
            drive_pinned_release(&mut cluster, second).result,
            StackReleaseResult::Installed
        );
        let broken_worker = live(&cluster, worker).spec;
        cluster
            .launches
            .insert(live(&cluster, object).generation, Launch::Crash);
        for _ in 0..4 {
            flush(&mut cluster, 4);
        }
        assert!(cluster.serving(object).is_empty());

        let repair = if corrected {
            pair(&mut cluster, &base, "web", "worker-v3", 40012)
        } else {
            release(send(&mut cluster, rollback(None)))
        };
        assert_eq!(repair.changed_services, ["worker"]);
        let repaired = drive_release_with(
            &mut cluster,
            repair,
            |cluster, _| {
                if live(cluster, worker).spec != broken_worker {
                    cluster.launches.clear();
                }
            },
            |_| {},
        );
        assert_eq!(
            repaired.result,
            StackReleaseResult::Installed,
            "{repaired:?}"
        );
        assert_eq!(cluster.serving(worker).len(), 1);
        assert!(repaired.steps.iter().all(|step| step.service == "worker"));
    }
}

#[test]
fn a_kept_service_does_not_block_rollback_of_other_services() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    let aside = Object {
        id: id(40402),
        ..object
    };
    let original = install_good(&mut cluster, &base, "v1", 40410);
    let (version, _) = release_spec(base.clone(), "v2", false);
    let mut extra = version.clone();
    extra.name = "aside".into();
    let next = with_services(
        &mut cluster,
        vec![(aside, extra.clone()), (object, version)],
        40411,
    );
    assert_eq!(
        drive_pinned_release(&mut cluster, next).result,
        StackReleaseResult::Installed
    );
    cluster
        .launches
        .insert(live(&cluster, aside).generation, Launch::Crash);
    for _ in 0..4 {
        flush(&mut cluster, 4);
    }
    assert!(cluster.serving(aside).is_empty());
    let back = release(send(&mut cluster, rollback(None)));
    assert_eq!(back.kept_services, ["aside"]);
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, original);
    assert_eq!(live(&cluster, aside).spec, extra);
}

#[test]
fn failed_releases_restore_a_pre_feature_stack() {
    for (copies, repeated) in [(1, false), (1, true), (3, false), (3, true)] {
        let (mut cluster, base) = fixture(copies);
        let object = cluster.service();
        let project = object.collection.project().unwrap();
        let manager = PermanentManager::Stack {
            id: Uuid::new_v5(&project.project_id, b"stack/shop"),
        };
        let owner = cluster.owner;
        let version = live(&cluster, object).version;
        assert!(matches!(
            cluster.command(
                owner,
                Some(version),
                Mutation::ManagePermanent { object, manager }
            ),
            Applied::Resource(_)
        ));
        let (bad, _) = release_spec(base.clone(), "bad", false);
        let began = apply(&mut cluster, bad, 40100);
        let mut waiting = step(&mut cluster, &began);
        cluster
            .launches
            .insert(live(&cluster, object).generation, Launch::Crash);
        if repeated {
            flush(&mut cluster, 4);
            let (worse, _) = release_spec(base.clone(), "worse", false);
            let replacement = apply(&mut cluster, worse, 40101);
            waiting = step(&mut cluster, &replacement);
            cluster
                .launches
                .insert(live(&cluster, object).generation, Launch::Crash);
        }
        let stopped = drive_pinned_release(&mut cluster, waiting);
        assert!(
            matches!(
                stopped.result,
                StackReleaseResult::Stopped {
                    reason: ErrorCode::ReleaseServiceUnready,
                    recovery_error: None,
                    ..
                }
            ),
            "{stopped:?}"
        );
        assert_eq!(live(&cluster, object).spec, base);
        assert_eq!(cluster.serving(object).len(), usize::from(copies));
        assert!(
            stopped
                .steps
                .iter()
                .any(|step| step.action == crate::StackReleaseStepAction::Restored)
        );
    }
}

#[test]
fn a_port_change_can_stop_and_restart_its_own_volume_writer() {
    let (mut cluster, base) = fixture(1);
    give_volume_room(&mut cluster.tx, 1 << 20);
    let object = Object {
        id: id(40502),
        ..cluster.service()
    };
    let project = object.collection.project().unwrap();
    let volume = volume_object(project, id(40510));
    provision_service_volume(&mut cluster.tx, cluster.owner, volume, id(40511), 9000);
    let settings = |port| {
        let (mut spec, _) = release_spec(base.clone(), "writer", false);
        spec.name = "store".into();
        let PermanentConfig::Service(service) = &mut spec.workload else {
            unreachable!()
        };
        service.containers[0].volumes = vec![crate::ServiceVolumeRef {
            id: volume.id,
            destination: Some("/data".into()),
        }];
        service.containers[0].ports = vec![crate::ServicePort {
            name: "http".into(),
            port,
            clients: None,
        }];
        spec
    };
    let began = with_services(&mut cluster, vec![(object, settings(8080))], 40501);
    assert_eq!(
        drive_release_with(&mut cluster, began, |_, _| {}, fixture_volume_work).result,
        StackReleaseResult::Installed
    );
    let changed = settings(9090);
    let began = with_services(&mut cluster, vec![(object, changed.clone())], 40503);
    assert!(began.room_risks.is_empty(), "{began:?}");
    assert_eq!(began.interrupted_services, ["store"]);
    assert_eq!(
        drive_release_with(&mut cluster, began, |_, _| {}, fixture_volume_work).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, changed);
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn a_restart_of_an_earlier_service_can_recover_during_the_final_check() {
    let mut checked_restart = false;
    for at in 1..=8 {
        let (mut cluster, base) = fixture(1);
        let object = cluster.service();
        let first = pair(&mut cluster, &base, "web-v1", "worker-v1", 40300);
        assert_eq!(
            drive_pinned_release(&mut cluster, first).result,
            StackReleaseResult::Installed
        );
        let second = pair(&mut cluster, &base, "web-v2", "worker-v2", 40301);
        let mut ticks = 0;
        let installed = drive_release_with(
            &mut cluster,
            second,
            |cluster, release| {
                if matches!(
                    release.result,
                    StackReleaseResult::Installing { position: 1 }
                ) {
                    ticks += 1;
                    let generation = live(cluster, object).generation;
                    if ticks == at {
                        cluster.launches.insert(generation, Launch::Crash);
                    } else {
                        cluster.launches.remove(&generation);
                    }
                    checked_restart |= active_release(cluster).is_some_and(|active| {
                        active.progress.finishing.as_deref() == Some("fixture")
                    });
                }
            },
            |_| {},
        );
        assert_eq!(
            installed.result,
            StackReleaseResult::Installed,
            "restart at {at}: {installed:?}"
        );
        assert_eq!(cluster.serving(object).len(), 1);
    }
    assert!(
        checked_restart,
        "the release waited for a changed service at the final check"
    );
}

#[test]
fn applying_the_same_unproven_settings_cannot_report_installed() {
    for (replicas, launch) in [
        (1, Launch::Crash),
        (3, Launch::Crash),
        (1, Launch::Unhealthy),
    ] {
        let (mut cluster, base) = fixture(replicas);
        let base = with_health_check(base);
        let object = cluster.service();
        let good = install_good(&mut cluster, &base, "good", 31001);
        let (bad, _) = release_spec(base.clone(), "bad", false);
        let first = apply(&mut cluster, bad.clone(), 31002);
        let waiting = step(&mut cluster, &first);
        let generation = live(&cluster, object).generation;
        cluster.launches.insert(generation, launch);
        flush(&mut cluster, 4);
        assert!(matches!(
            waiting.result,
            StackReleaseResult::Installing { .. }
        ));

        let repeat = apply(&mut cluster, bad, 31003);
        assert!(matches!(
            step(&mut cluster, &repeat).result,
            StackReleaseResult::Installing { .. }
        ));
        let stopped = drive_pinned_release(&mut cluster, repeat);
        assert!(
            matches!(stopped.result, StackReleaseResult::Stopped { .. }),
            "{stopped:?}"
        );
        assert_eq!(live(&cluster, object).spec, good);
        assert_eq!(cluster.serving(object).len(), usize::from(replicas));
    }
}

#[test]
fn replaying_an_explicit_rollback_still_waits_for_readiness() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    install_good(&mut cluster, &base, "old", 31101);
    let last_good = install_good(&mut cluster, &base, "new", 31102);
    let first = release(send(&mut cluster, rollback(Some(1))));
    let waiting = step(&mut cluster, &first);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    cluster
        .launches
        .insert(live(&cluster, object).generation, Launch::Crash);
    flush(&mut cluster, 4);

    let repeat = release(send(&mut cluster, rollback(Some(1))));
    let stopped = drive_pinned_release(&mut cluster, repeat);
    assert!(
        matches!(stopped.result, StackReleaseResult::Stopped { .. }),
        "{stopped:?}"
    );
    assert_eq!(live(&cluster, object).spec, last_good);
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn a_repeated_default_rollback_keeps_the_target_that_is_starting() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    let earlier = install_good(&mut cluster, &base, "earlier", 31105);
    install_good(&mut cluster, &base, "newer", 31106);
    let first = release(send(&mut cluster, rollback(None)));
    assert_eq!(first.restored_from, Some(1));
    let starting = step(&mut cluster, &first);
    assert!(matches!(
        starting.result,
        StackReleaseResult::Installing { .. }
    ));

    let repeated = release(send(&mut cluster, rollback(None)));
    assert_eq!(repeated.restored_from, Some(1));
    assert_eq!(repeated.rollback_of, Some(2));
    assert_eq!(
        drive_pinned_release(&mut cluster, repeated).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, earlier);
    assert!(
        history(&cluster)
            .iter()
            .any(|entry| entry.number == 2 && entry.rolled_back)
    );
}

#[test]
fn repeating_a_file_waits_for_every_new_copy_of_a_proven_service() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    let single = install_good(&mut cluster, &base, "one", 31110);
    let scaled = single.with_replica_count(3);
    let first = apply(&mut cluster, scaled.clone(), 31111);
    let _ = step(&mut cluster, &first);
    assert!(cluster.serving(object).len() < 3);

    let repeat = apply(&mut cluster, scaled.clone(), 31112);
    assert_eq!(repeat.changed_services, ["fixture"]);
    let waiting = step(&mut cluster, &repeat);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    assert_eq!(
        drive_pinned_release(&mut cluster, waiting).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, scaled);
    assert_eq!(cluster.serving(object).len(), 3);
}

#[test]
fn a_failed_install_restores_the_settings_written_by_hand() {
    for copies in [1, 3] {
        for (adopt_again, repeat) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut cluster, base) = fixture(copies);
            let object = cluster.service();
            install_good(&mut cluster, &base, "released", 31120);
            if adopt_again {
                let version = live(&cluster, object).version;
                assert!(matches!(
                    cluster.command(
                        cluster.owner,
                        Some(version),
                        Mutation::ManagePermanent {
                            object,
                            manager: PermanentManager::Direct,
                        }
                    ),
                    Applied::Resource(_)
                ));
            }
            let PermanentConfig::Service(mut hand) = live(&cluster, object).spec.workload else {
                unreachable!()
            };
            hand.containers[0].args = Some(vec!["by-hand".into()]);
            assert!(matches!(
                cluster.edit(
                    serde_json::json!({"workload":{"config":{"containers":hand.containers}}})
                ),
                Applied::Resource(_)
            ));
            let hand = live(&cluster, object).spec;
            for _ in 0..40 {
                flush(&mut cluster, 4);
            }
            assert_eq!(cluster.serving(object).len(), usize::from(copies));
            let mut start = |name, intent| {
                let (bad, _) = release_spec(base.clone(), name, false);
                let mut request = apply_target(object.id, bad, intent);
                let StackReleaseAction::Apply { services, .. } = &mut request else {
                    unreachable!();
                };
                services[0].overwrite = true;
                let began = release(send(&mut cluster, request));
                let starting = step(&mut cluster, &began);
                cluster
                    .launches
                    .insert(live(&cluster, object).generation, Launch::Crash);
                flush(&mut cluster, 4);
                starting
            };
            let first = start("bad", 31121);
            let starting = if repeat { start("worse", 31122) } else { first };
            let ended = drive_pinned_release(&mut cluster, starting);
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
            assert_eq!(
                live(&cluster, object).spec,
                hand,
                "{copies} copies, readopt {adopt_again}, repeat {repeat}"
            );
            assert_eq!(cluster.serving(object).len(), usize::from(copies));
        }
    }
}

#[test]
fn a_kept_service_is_restored_without_blocking_its_dependants() {
    for use_rollback in [false, true] {
        for jobs_stays_down in [false, true] {
            let (mut cluster, base) = fixture(1);
            let web = cluster.service();
            let jobs = Object {
                id: id(40601),
                ..web
            };
            let original = install_good(&mut cluster, &base, "web-first", 40610);
            let mut current = original.clone();
            for intent in 40611..40616 {
                current = install_good(&mut cluster, &base, &format!("web-{intent}"), intent);
            }
            let (mut good, _) = release_spec(base.clone(), "good-jobs", false);
            good.name = "jobs".into();
            let began = with_services(
                &mut cluster,
                vec![(jobs, good.clone()), (web, current.clone())],
                40616,
            );
            assert_eq!(
                drive_pinned_release(&mut cluster, began).result,
                StackReleaseResult::Installed
            );
            let (mut bad, _) = release_spec(bigger(base.clone(), 2), "bad-jobs", false);
            bad.name = "jobs".into();
            let mut abandoned = with_services(
                &mut cluster,
                vec![(jobs, bad.clone()), (web, current)],
                40617,
            );
            for _ in 0..60 {
                abandoned = step(&mut cluster, &abandoned);
                let row = live(&cluster, jobs);
                if row.spec == bad {
                    cluster.launches.insert(row.generation, Launch::Crash);
                    flush(&mut cluster, 4);
                    break;
                }
                flush(&mut cluster, 4);
            }
            assert_eq!(live(&cluster, jobs).spec, bad);
            assert!(container::history::stack_stopped(&cluster.tx, jobs).unwrap());

            let (corrected, _) = release_spec(base, "web-corrected", false);
            let began = if use_rollback {
                release(send(&mut cluster, rollback(Some(1))))
            } else {
                apply(&mut cluster, corrected.clone(), 40618)
            };
            let wanted_web = if use_rollback { original } else { corrected };
            assert_eq!(began.kept_services, ["jobs"]);
            let ended = drive_release_with(
                &mut cluster,
                began,
                |cluster, _| {
                    let row = live(cluster, jobs);
                    if row.spec == bad || jobs_stays_down && row.spec == good {
                        cluster.launches.insert(row.generation, Launch::Crash);
                    }
                },
                |_| {},
            );
            assert_eq!(live(&cluster, jobs).spec, good);
            assert_eq!(live(&cluster, web).spec, wanted_web);
            assert_eq!(cluster.serving(web).len(), 1);
            if jobs_stays_down {
                assert!(
                    matches!(ended.result, StackReleaseResult::Stopped {
                    ref service, reason: ErrorCode::ReleaseServiceUnready, recovery_error: None,
                } if service == "jobs"),
                    "{ended:?}"
                );
                assert!(cluster.serving(jobs).is_empty());
            } else {
                assert_eq!(ended.result, StackReleaseResult::Installed, "{ended:?}");
                assert_eq!(cluster.serving(jobs).len(), 1);
            }
        }
    }
}

#[test]
fn an_election_pauses_the_final_readiness_deadline() {
    for before_election in [0, 3, 6] {
        let (mut cluster, base) = fixture(1);
        let object = cluster.service();
        let first = pair(&mut cluster, &base, "web-v1", "worker-v1", 31130);
        assert_eq!(
            drive_pinned_release(&mut cluster, first).result,
            StackReleaseResult::Installed
        );
        let mut next = pair(&mut cluster, &base, "web-v2", "worker-v2", 31131);
        let mut last_position = false;
        for _ in 0..80 {
            next = step(&mut cluster, &next);
            if active_release(&cluster).is_some_and(|active| active.progress.finishing.is_some()) {
                break;
            }
            if matches!(next.result, StackReleaseResult::Installing { position: 1 })
                && !last_position
            {
                last_position = true;
                cluster
                    .launches
                    .insert(live(&cluster, object).generation, Launch::Crash);
            }
            flush(&mut cluster, 4);
        }
        for _ in 0..before_election {
            flush(&mut cluster, 4);
            next = step(&mut cluster, &next);
        }
        let active = active_release(&cluster).unwrap();
        assert_eq!(active.progress.finishing.as_deref(), Some("fixture"));
        let deadline = active.progress.deadline.unwrap();
        while now(&cluster) <= deadline + 8 {
            flush(&mut cluster, 4);
        }
        cluster.launches.clear();
        for _ in 0..80 {
            let StackReleaseResult::Installing { position } = next.result else {
                break;
            };
            next = release(send(
                &mut cluster,
                StackReleaseAction::Advance {
                    number: next.number,
                    position,
                    epoch: 2,
                },
            ));
            flush(&mut cluster, 4);
        }
        assert_eq!(next.result, StackReleaseResult::Installed, "{next:?}");
        assert_eq!(cluster.serving(object).len(), 1);
    }
}

#[test]
fn two_failed_files_restore_the_last_proven_settings() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    let good = install_good(&mut cluster, &base, "good", 31201);
    for (index, label) in ["bad-1", "bad-2"].into_iter().enumerate() {
        let (bad, _) = release_spec(base.clone(), label, false);
        let began = apply(&mut cluster, bad, 31202 + index as u128);
        let waiting = step(&mut cluster, &began);
        cluster
            .launches
            .insert(live(&cluster, object).generation, Launch::Crash);
        flush(&mut cluster, 4);
        if index == 1 {
            let stopped = drive_pinned_release(&mut cluster, waiting);
            assert!(matches!(
                stopped.result,
                StackReleaseResult::Stopped {
                    reason: ErrorCode::ReleaseServiceUnready,
                    recovery_error: None,
                    ..
                }
            ));
        }
    }
    assert_eq!(live(&cluster, object).spec, good);
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn a_hand_edit_does_not_change_the_default_rollback_target() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    let first = install_good(&mut cluster, &base, "first", 31208);
    let second = install_good(&mut cluster, &base, "second", 31209);
    let PermanentConfig::Service(mut manual) = second.workload else {
        unreachable!()
    };
    manual.containers[0].args = Some(vec!["by-hand".into()]);
    assert!(matches!(
        cluster.edit(serde_json::json!({"workload":{"config":{"containers":manual.containers}}})),
        Applied::Resource(_)
    ));
    let back = release(send(&mut cluster, rollback(None)));
    assert_eq!(back.restored_from, Some(1));
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, first);
}

#[test]
fn a_previous_step_must_still_serve_when_the_release_finishes() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    install_good(&mut cluster, &base, "prior", 31210);
    let (web, _) = release_spec(base, "next", false);
    let mut worker = web.clone();
    worker.name = "worker".into();
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(31211),
            services: vec![
                StackReleaseTarget {
                    service: object.id,
                    spec: web,
                    adopt: true,
                    overwrite: false,
                },
                StackReleaseTarget {
                    service: id(31212),
                    spec: worker,
                    adopt: false,
                    overwrite: false,
                },
            ],
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ));
    let stopped = drive_release_with(
        &mut cluster,
        began,
        |cluster, release| {
            if matches!(
                release.result,
                StackReleaseResult::Installing { position: 1 }
            ) {
                let generation = live(cluster, object).generation;
                cluster.launches.insert(generation, Launch::Crash);
            }
        },
        |_| {},
    );
    assert!(matches!(stopped.result, StackReleaseResult::Stopped {
        reason: ErrorCode::ReleaseServiceUnready,
        service,
        ..
    } if service == "fixture"));
}

#[test]
fn a_stop_first_service_needs_room_for_every_replacement() {
    let (mut cluster, base) = fixture(3);
    let object = cluster.service();
    let good = install_good(&mut cluster, &base, "good", 30801);
    let before = cluster.serving(object);
    for host in HOSTS {
        cluster.resize(
            host,
            if host == HOST {
                128
            } else {
                32 * cluster.reserved(host) as u64
            },
        );
    }
    let (next, _) = release_spec(base, "large", false);
    let began = apply(&mut cluster, bigger(next, 4), 30802);
    assert_eq!(began.room_risks, ["fixture"]);

    let stopped = drive_release_with(
        &mut cluster,
        began,
        |cluster, _| {
            assert_eq!(live(cluster, object).spec, good);
            assert_eq!(cluster.serving(object), before);
        },
        |_| {},
    );
    assert!(matches!(
        stopped.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoRoom,
            ..
        }
    ));
    // The same change is allowed when all three copies fit together.
    for host in HOSTS {
        cluster.resize(host, 128);
    }
    let (next, _) = release_spec(good, "large", false);
    let began = apply(&mut cluster, bigger(next, 4), 30803);
    assert!(began.room_risks.is_empty());
    assert_eq!(
        drive_pinned_release(&mut cluster, began).result,
        StackReleaseResult::Installed
    );
    assert_eq!(cluster.serving(object).len(), 3);
}

#[test]
fn release_stop_survives_two_replacements_unless_the_owner_claims_it() {
    for owner_stops in [false, true] {
        let (mut cluster, base) = fixture(1);
        let object = cluster.service();
        let other = id(30101);
        let desired = |label: &str, multiplier| {
            let (primary, _) = release_spec(base.clone(), label, false);
            let mut worker = primary.clone();
            worker.name = "worker".into();
            vec![
                StackReleaseTarget {
                    service: other,
                    spec: worker,
                    adopt: false,
                    overwrite: false,
                },
                StackReleaseTarget {
                    service: object.id,
                    spec: bigger(primary, multiplier),
                    adopt: true,
                    overwrite: false,
                },
            ]
        };
        let submit = |cluster: &mut Cluster, label, multiplier, number| {
            release(send(
                cluster,
                StackReleaseAction::Apply {
                    intent: id(number),
                    services: desired(label, multiplier),
                    removals: Vec::new(),
                    resources: Vec::new(),
                    confirm: true,
                    preview: false,
                },
            ))
        };
        let good = submit(&mut cluster, "good", 1, 30102);
        assert_eq!(
            drive_pinned_release(&mut cluster, good).result,
            StackReleaseResult::Installed
        );
        let mut stopping = submit(&mut cluster, "large", 2, 30103);
        for _ in 0..60 {
            stopping = step(&mut cluster, &stopping);
            if live(&cluster, object).spec.stopped() {
                break;
            }
            flush(&mut cluster, 4);
        }
        assert!(live(&cluster, object).spec.stopped());
        if owner_stops {
            assert!(matches!(
                cluster.edit(serde_json::json!({"workload":{"config":{"stopped":true}}})),
                Applied::Resource(_)
            ));
        }
        let corrected = submit(&mut cluster, "corrected", 1, 30104);
        let mid = step(&mut cluster, &corrected);
        assert!(matches!(
            mid.result,
            StackReleaseResult::Installing { position: 0 }
        ));
        let back = release(send(&mut cluster, rollback(None)));
        assert_eq!(
            drive_pinned_release(&mut cluster, back).result,
            StackReleaseResult::Installed
        );
        assert_eq!(live(&cluster, object).spec.stopped(), owner_stops);
        assert_eq!(cluster.serving(object).len(), usize::from(!owner_stops));
    }
}

#[test]
fn rollback_after_a_stopped_release_recovers_its_temporarily_stopped_copy() {
    let (mut cluster, base) = fixture(1);
    let object = cluster.service();
    install_good(&mut cluster, &base, "old", 30001);
    let good = install_good(&mut cluster, &base, "good", 30002);
    let host = cluster.serving(object)[0].1;
    let (large, _) = release_spec(base, "large", false);
    let began = apply(&mut cluster, bigger(large, 2), 30003);
    let stopping = step(&mut cluster, &began);
    assert!(live(&cluster, object).spec.stopped());
    cluster.silent_hosts.insert(host);
    let stopped = drive_pinned_release(&mut cluster, stopping);
    assert!(matches!(stopped.result, StackReleaseResult::Stopped { .. }));
    assert!(live(&cluster, object).spec.stopped());
    cluster.silent_hosts.clear();
    for _ in 0..30 {
        flush(&mut cluster, 4);
    }
    let back = release(send(&mut cluster, rollback(None)));
    assert_eq!(back.restored_from, Some(2));
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    assert_eq!(live(&cluster, object).spec, good);
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn restoring_after_capacity_disappears_has_its_own_progress_limit() {
    let (mut cluster, base) = fixture(3);
    let object = cluster.service();
    let base = with_health_check(base);
    install_good(&mut cluster, &base, "older", 30201);
    install_good(&mut cluster, &base, "good", 30202);
    cluster.settle(3);
    let (bad, _) = release_spec(base, "bad", false);
    let started = apply(&mut cluster, bad, 30203);
    let mut updating = step(&mut cluster, &started);
    let generation = live(&cluster, object).generation;
    let mut interrupted = false;
    let mut filled_at = None;
    let mut last_progress = None;
    for _ in 0..530 {
        if !matches!(updating.result, StackReleaseResult::Installing { .. }) {
            break;
        }
        updating = step(&mut cluster, &updating);
        if let Some(active) = active_release(&cluster) {
            last_progress = active.progress.progress_at;
        }
        flush(&mut cluster, 2);
        if !interrupted
            && live(&cluster, object).observed.iter().any(|report| {
                report.replica < 3
                    && report.generation == generation
                    && report.state == ReplicaState::Ready
            })
        {
            interrupted = true;
            cluster.launches.insert(generation, Launch::Crash);
        }
        if filled_at.is_none()
            && updating
                .steps
                .last()
                .is_some_and(|step| step.action == crate::StackReleaseStepAction::Restoring)
        {
            filled_at = Some(now(&cluster));
            for host in HOSTS {
                cluster.resize(host, 0);
            }
        }
    }
    assert!(interrupted);
    let filled_at = filled_at.expect("the first rollout fails and begins recovery");
    assert!(
        matches!(
            updating.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseServiceUnready,
                recovery_error: Some(ErrorCode::ReleaseNoRoom),
                ..
            }
        ),
        "{updating:?}"
    );
    let last_progress = last_progress.expect("recovery records its last progress");
    assert!(last_progress >= filled_at - 2);
    assert!((600..=602).contains(&(updating.steps.last().unwrap().at - last_progress)));
    assert_eq!(
        updating.pending.unwrap().reason,
        crate::StackReleasePendingReason::ExtraCapacity
    );
    assert!(!cluster.serving(object).is_empty());
}

#[test]
fn short_release_sequences_preserve_serving_settings_and_bound_stalls() {
    let seeds = std::env::var("CANAVERAL_RELEASE_SEQUENCE_SEEDS")
        .ok()
        .map_or(24, |count| count.parse::<u64>().unwrap());
    for seed in 1..=seeds {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut choose = |count| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % count
        };
        let copies = 1 + (seed % 3) as u16;
        let (mut cluster, base) = fixture(copies);
        let object = cluster.service();
        let initial = install_good(&mut cluster, &base, "initial", 31300);
        let mut last_file = initial;
        let mut active = None;
        let mut epoch = 1;
        let stack = Uuid::new_v5(
            &object.collection.project().unwrap().project_id,
            b"stack/shop",
        );
        let active_key =
            RecordKey::Subject(Subject::Object(obj(Collection::ActiveStackReleases, stack)));
        let mut budget = [0; 3];
        for (index, host) in HOSTS.into_iter().enumerate() {
            budget[index] = 32 * (cluster.reserved(host) as u64 + 12);
        }

        for turn in 1..=9 {
            let action = choose(11_u64);
            let mut crash = false;
            let outcome = match action {
                0..=3 => {
                    if action != 2 {
                        let label = if action == 1 {
                            "crash"
                        } else if action == 3 {
                            "larger"
                        } else {
                            "good"
                        };
                        let (spec, _) = release_spec(
                            base.clone(),
                            label,
                            live(&cluster, object).spec.stopped(),
                        );
                        last_file = if action == 3 { bigger(spec, 4) } else { spec };
                    }
                    let PermanentConfig::Service(service) = &last_file.workload else {
                        unreachable!()
                    };
                    crash = service.containers[0]
                        .args
                        .as_deref()
                        .is_some_and(|args| args == ["crash"]);
                    let mut request = apply_target(object.id, last_file.clone(), 31300 + turn);
                    let StackReleaseAction::Apply { services, .. } = &mut request else {
                        unreachable!()
                    };
                    services[0].overwrite = true;
                    send(&mut cluster, request)
                }
                4 => send(&mut cluster, rollback(None)),
                5 => send(&mut cluster, rollback(Some(1))),
                6 | 7 => {
                    let _outcome = cluster
                        .edit(serde_json::json!({"workload":{"config":{"stopped":action == 6}}}));
                    Applied::Empty
                }
                8 => {
                    let host = HOSTS[choose(3) as usize];
                    if !cluster.silent_hosts.remove(&host) {
                        cluster.silent_hosts.insert(host);
                    }
                    Applied::Empty
                }
                9 => {
                    epoch += 1;
                    Applied::Empty
                }
                _ => {
                    for (index, host) in HOSTS.into_iter().enumerate() {
                        let cpu = if choose(2) == 0 {
                            32 * cluster.reserved(host) as u64
                        } else {
                            budget[index]
                        };
                        cluster.resize(host, cpu);
                    }
                    Applied::Empty
                }
            };
            if let Applied::StackRelease(release) = outcome {
                active = Some(*release);
            }
            for _ in 0..[2, 4, 9][choose(3) as usize] {
                if let Some(release) = active.take() {
                    active = advance_sequence(&mut cluster, release, epoch, &active_key, seed);
                    // Fail only the intended settings. A later recovery gets its
                    // own generation and can still use the host.
                    let row = live(&cluster, object);
                    if crash && row.spec == last_file {
                        cluster.launches.insert(row.generation, Launch::Crash);
                    }
                }
                flush(&mut cluster, 4);
            }
        }
        // Restore capacity and contact and drain anything the sequence left in flight.
        cluster.silent_hosts.clear();
        for (index, host) in HOSTS.into_iter().enumerate() {
            cluster.resize(host, budget[index]);
        }
        for _ in 0..340 {
            let Some(release) = active.take() else { break };
            active = advance_sequence(&mut cluster, release, epoch, &active_key, seed);
            flush(&mut cluster, 4);
        }
        assert!(active.is_none(), "seed {seed} never ended: {active:?}");
        permanent::check_invariants(&cluster.tx).unwrap();
    }
}

fn advance_sequence(
    cluster: &mut Cluster,
    current: StackRelease,
    epoch: u64,
    active_key: &RecordKey,
    seed: u64,
) -> Option<StackRelease> {
    let StackReleaseResult::Installing { position } = current.result else {
        panic!("seed {seed} retained a terminal release");
    };
    let object = cluster.service();
    let before = live(cluster, object);
    let serving = cluster.serving(object);
    let next = release(send(
        cluster,
        StackReleaseAction::Advance {
            number: current.number,
            position,
            epoch,
        },
    ));
    match next.result {
        StackReleaseResult::Installing { .. } => {
            let Some(Record::StackReleaseActive(active)) = cluster.tx.get(active_key).unwrap()
            else {
                panic!("seed {seed} lost the active release");
            };
            if let Some(last) = active.progress.progress_at {
                assert!(now(cluster) - last < 600, "seed {seed} stalled at {next:?}");
            }
            if active.progress.waiting.is_none()
                && active.progress.room_since.is_some()
                && !before.spec.stopped()
            {
                assert_eq!(live(cluster, object).spec, before.spec, "seed {seed}");
                assert_eq!(cluster.serving(object), serving, "seed {seed}");
            }
            Some(next)
        }
        StackReleaseResult::Installed => {
            for member in &next.services {
                let service = Object {
                    id: member.service,
                    ..object
                };
                let expected =
                    container::history::release_version(&cluster.tx, service, member.revision)
                        .unwrap();
                let row = live(cluster, service);
                assert_eq!(row.spec, expected.spec, "seed {seed}");
                if !row.spec.stopped() && next.changed_services.contains(&member.name) {
                    assert_eq!(
                        cluster.serving(service).len(),
                        usize::from(row.spec.replica_count()),
                        "seed {seed} reported Installed without live copies: {next:?}"
                    );
                    assert_eq!(
                        storage::pinned_images(&cluster.tx, service, row.generation).unwrap(),
                        expected.images,
                        "seed {seed} retained the wrong images"
                    );
                }
            }
            None
        }
        StackReleaseResult::Stopped { .. } => None,
        StackReleaseResult::Replaced { .. } => panic!("seed {seed} advanced a replaced release"),
    }
}

fn active_release(cluster: &Cluster) -> Option<StackReleaseActive> {
    let project = cluster.service().collection.project().unwrap();
    let stack = Uuid::new_v5(&project.project_id, b"stack/shop");
    let key = RecordKey::Subject(Subject::Object(obj(Collection::ActiveStackReleases, stack)));
    match cluster.tx.get(&key).unwrap() {
        Some(Record::StackReleaseActive(active)) => Some(*active),
        None => None,
        other => panic!("unexpected active release: {other:?}"),
    }
}
