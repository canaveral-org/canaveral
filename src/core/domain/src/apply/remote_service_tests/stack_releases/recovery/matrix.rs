use super::*;
use crate::apply::container::placement::project_status;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkerState {
    Changed,
    Proven,
    Unproven,
    Kept,
    OwnerStopped,
    ReleaseStopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
    Install,
    SameFile,
    Rollback,
    RollbackAgain,
    Replacement,
    Failure,
}

fn worker(base: &PermanentSpec, argument: &str, stopped: bool) -> PermanentSpec {
    let (mut spec, _) = release_spec(base.clone(), argument, stopped);
    spec.name = "worker".into();
    spec
}

fn file(
    cluster: &mut Cluster,
    base: &PermanentSpec,
    web: &str,
    worker: Option<PermanentSpec>,
    intent: u128,
) -> StackRelease {
    let object = cluster.service();
    let (web, _) = release_spec(base.clone(), web, false);
    let mut specs = vec![(object, web)];
    if let Some(worker) = worker {
        // Put it first so a later failure cannot hide whether it was repaired.
        specs.insert(
            0,
            (
                Object {
                    id: id(40001),
                    ..object
                },
                worker,
            ),
        );
    }
    with_services(cluster, specs, intent)
}

fn change_stop(cluster: &mut Cluster, object: Object) {
    let row = live(cluster, object);
    let result = cluster.command(
        cluster.owner,
        Some(row.version),
        Mutation::EditPermanent {
            object,
            manager: row.managed_by,
            patch: serde_json::json!({"workload":{"config":{"stopped":true}}}),
        },
    );
    assert!(matches!(result, Applied::Resource(_)), "{result:?}");
}

fn ready(cluster: &Cluster, object: Object, context: &str) {
    let mut row = live(cluster, object);
    assert_eq!(
        cluster.serving(object).len(),
        usize::from(row.spec.replica_count()),
        "{context}"
    );
    assert!(
        project_status(
            &cluster.tx,
            &environment::Quota,
            &environment::Holds,
            object,
            &mut row,
        )
        .is_ok(),
        "{context}"
    );
    assert!(
        (0..row.spec.replica_count()).all(|slot| row.observed.iter().any(|report| {
            report.replica == slot
                && report.generation == row.generation
                && report.state == ReplicaState::Ready
        })),
        "{context}"
    );
}

fn verify(state: WorkerState, event: Event, copies: u16, saved_volume: bool) {
    let context = format!("{state:?} and {event:?}, {copies} copies, volume {saved_volume}");
    let (mut cluster, base) = fixture(copies);
    let web = cluster.service();
    let object = Object {
        id: id(40001),
        ..web
    };
    let mut worker_base = base.clone();
    let volume = saved_volume.then(|| {
        give_volume_room(&mut cluster.tx, 1 << 20);
        let project = web.collection.project().unwrap();
        let volume = volume_object(project, id(31450));
        provision_service_volume(&mut cluster.tx, cluster.owner, volume, id(31451), 9000);
        let PermanentConfig::Service(service) = &mut worker_base.workload else {
            unreachable!()
        };
        service.containers[0].volumes.push(crate::ServiceVolumeRef {
            id: volume.id,
            destination: Some("/data".into()),
        });
        volume
    });
    let initial_worker = worker(&worker_base, "worker-v1", false);
    let extra = matches!(state, WorkerState::Kept | WorkerState::ReleaseStopped);
    let initial = file(
        &mut cluster,
        &base,
        "web-v1",
        (!extra).then(|| initial_worker.clone()),
        31400,
    );
    assert_eq!(
        drive_release_with(&mut cluster, initial, |_, _| {}, fixture_volume_work).result,
        StackReleaseResult::Installed,
        "{context}"
    );

    let current_worker = match state {
        WorkerState::Changed | WorkerState::Kept | WorkerState::ReleaseStopped => {
            worker(&worker_base, "worker-v2", false)
        }
        _ => initial_worker.clone(),
    };
    let current = file(
        &mut cluster,
        &base,
        "web-v2",
        Some(current_worker.clone()),
        31401,
    );
    assert_eq!(
        drive_release_with(&mut cluster, current, |_, _| {}, fixture_volume_work).result,
        StackReleaseResult::Installed,
        "{context}"
    );
    let current_web = live(&cluster, web).spec;
    let saved = volume.map(|volume| required(&cluster.tx, volume).ok().unwrap());

    match state {
        WorkerState::Changed => {}
        WorkerState::Proven | WorkerState::Kept => {
            cluster
                .launches
                .insert(live(&cluster, object).generation, Launch::Crash);
            for _ in 0..4 {
                flush(&mut cluster, 4);
            }
            assert!(cluster.serving(object).is_empty(), "{context}");
        }
        WorkerState::Unproven => {
            let away = file(
                &mut cluster,
                &base,
                "abandoned",
                Some(worker(&worker_base, "worker-away", false)),
                31402,
            );
            let away = step(&mut cluster, &away);
            assert!(
                matches!(away.result, StackReleaseResult::Installing { .. }),
                "{context}"
            );
            let back = file(
                &mut cluster,
                &base,
                "abandoned",
                Some(initial_worker.clone()),
                31403,
            );
            let _ = step(&mut cluster, &back);
            let row = live(&cluster, object);
            assert_eq!(row.spec, initial_worker, "{context}");
            assert_ne!(
                container::history::stack_ready(&cluster.tx, object)
                    .unwrap()
                    .unwrap()
                    .version
                    .generation,
                row.generation,
                "{context}"
            );
        }
        WorkerState::OwnerStopped => {
            change_stop(&mut cluster, object);
            for _ in 0..4 {
                flush(&mut cluster, 4);
            }
            assert!(live(&cluster, object).spec.stopped(), "{context}");
        }
        WorkerState::ReleaseStopped => {
            let abandoned = file(
                &mut cluster,
                &base,
                "abandoned",
                Some(bigger(current_worker.clone(), 2)),
                31402,
            );
            let _ = step(&mut cluster, &abandoned);
            assert!(live(&cluster, object).spec.stopped(), "{context}");
            assert!(
                container::history::stack_stopped(&cluster.tx, object).unwrap(),
                "{context}"
            );
        }
    }

    let rolling_back = matches!(event, Event::Rollback | Event::RollbackAgain);
    let expected_worker = match state {
        WorkerState::Changed if rolling_back => initial_worker,
        WorkerState::Changed => worker(&worker_base, "worker-v3", false),
        WorkerState::OwnerStopped => live(&cluster, object).spec,
        _ => current_worker,
    };
    let wanted_worker = (!extra).then(|| expected_worker.clone());
    let wanted_web = if event == Event::Failure {
        "bad-web"
    } else {
        "web-v3"
    };
    let begin = |cluster: &mut Cluster, intent| {
        if rolling_back {
            release(send(cluster, rollback(Some(1))))
        } else {
            file(cluster, &base, wanted_web, wanted_worker.clone(), intent)
        }
    };
    let replaced = match event {
        Event::SameFile | Event::RollbackAgain => {
            let first = begin(&mut cluster, 31404);
            let mut first = step(&mut cluster, &first);
            if state == WorkerState::ReleaseStopped {
                for _ in 0..15 {
                    if !live(&cluster, object).spec.stopped() {
                        break;
                    }
                    flush(&mut cluster, 4);
                    first = step(&mut cluster, &first);
                }
                assert!(!live(&cluster, object).spec.stopped(), "{context}");
                assert!(cluster.serving(object).is_empty(), "{context}");
            }
            assert!(
                matches!(first.result, StackReleaseResult::Installing { .. }),
                "{context}"
            );
            Some(first.number)
        }
        Event::Replacement => Some(
            file(
                &mut cluster,
                &base,
                "competing",
                wanted_worker.clone(),
                31404,
            )
            .number,
        ),
        _ => None,
    };
    let final_release = if event == Event::RollbackAgain {
        release(send(&mut cluster, rollback(None)))
    } else {
        begin(&mut cluster, 31405)
    };
    if rolling_back {
        assert_eq!(final_release.restored_from, Some(1), "{context}");
    }
    if let Some(replaced) = replaced {
        assert!(history(&cluster).iter().any(|entry| entry.number == replaced && matches!(entry.result, StackReleaseResult::Replaced { number, .. } if number == final_release.number)), "{context}");
    }
    if extra {
        assert_eq!(final_release.kept_services, ["worker"], "{context}");
    }
    if matches!(state, WorkerState::Unproven | WorkerState::ReleaseStopped) {
        assert!(
            final_release
                .changed_services
                .iter()
                .any(|member| member == "worker"),
            "{context}"
        );
    }
    let (failed_web, _) = release_spec(base.clone(), "bad-web", false);
    let expected_web = if event == Event::Failure {
        current_web
    } else {
        release_spec(
            base,
            if rolling_back { "web-v1" } else { wanted_web },
            false,
        )
        .0
    };
    let ignores_workers = matches!(state, WorkerState::Kept | WorkerState::Proven);
    let ended = drive_release_with(
        &mut cluster,
        final_release,
        |cluster, observed| {
            let row = live(cluster, web);
            if event == Event::Failure && row.spec == failed_web {
                cluster.launches.insert(row.generation, Launch::Crash);
            }
            if observed.result == StackReleaseResult::Installed {
                ready(cluster, web, &context);
                if !ignores_workers {
                    ready(cluster, object, &context);
                }
            }
        },
        fixture_volume_work,
    );
    if event == Event::Failure {
        assert!(
            matches!(ended.result, StackReleaseResult::Stopped { ref service, recovery_error: None, .. } if service == "fixture"),
            "{context}: {ended:?}"
        );
    } else {
        assert_eq!(
            ended.result,
            StackReleaseResult::Installed,
            "{context}: {ended:?}"
        );
    }
    let history = history(&cluster);
    assert_eq!(history[0].number, ended.number, "{context}");
    assert_eq!(history[0].result, ended.result, "{context}");
    assert_eq!(
        history
            .iter()
            .find(|entry| entry.number == 2)
            .unwrap()
            .rolled_back,
        rolling_back,
        "{context}"
    );
    assert_eq!(live(&cluster, web).spec, expected_web, "{context}");
    assert_eq!(live(&cluster, object).spec, expected_worker, "{context}");
    // The failed web step ends the release before the final readiness check.
    // The worker is serving its restored settings, but still needs that proof.
    assert_eq!(
        container::history::stack_stopped(&cluster.tx, object).unwrap(),
        state == WorkerState::ReleaseStopped && event == Event::Failure,
        "{context}"
    );
    if ignores_workers {
        assert!(
            !ended.steps.iter().any(|step| step.service == "worker"),
            "{context}"
        );
    } else {
        ready(&cluster, object, &context);
    }
    if let Some(volume) = volume {
        let Some(Resource::Volume(mut before)) = saved else {
            panic!("the saved volume was missing: {context}");
        };
        let Some(Resource::Volume(after)) = required(&cluster.tx, volume).ok() else {
            panic!("the saved volume did not survive rollback: {context}");
        };
        // The detach and reattach update the revision. The volume and its
        // original attached copy must be identical after the rollback.
        before.version = after.version;
        assert_eq!(before, after, "{context}");
    }
}

#[test]
fn readiness_replacement_and_recovery_across_service_states() {
    for state in [
        WorkerState::Changed,
        WorkerState::Proven,
        WorkerState::Unproven,
        WorkerState::Kept,
        WorkerState::OwnerStopped,
        WorkerState::ReleaseStopped,
    ] {
        for event in [
            Event::Install,
            Event::SameFile,
            Event::Rollback,
            Event::RollbackAgain,
            Event::Replacement,
            Event::Failure,
        ] {
            for copies in [1, 3] {
                verify(state, event, copies, false);
            }
        }
    }
}

#[test]
fn stopping_and_restoring_a_kept_writer_preserves_the_saved_volume() {
    verify(WorkerState::ReleaseStopped, Event::Rollback, 1, true);
}

#[test]
fn the_owner_can_keep_a_service_stopped_before_its_queued_restart() {
    let (mut cluster, base) = fixture(1);
    let object = Object {
        id: id(40001),
        ..cluster.service()
    };
    let saved = worker(&base, "worker-v1", false);
    let first = file(&mut cluster, &base, "web", Some(saved.clone()), 31420);
    assert_eq!(
        drive_pinned_release(&mut cluster, first).result,
        StackReleaseResult::Installed
    );
    let stopping = file(&mut cluster, &base, "web", Some(bigger(saved, 2)), 31421);
    let _ = step(&mut cluster, &stopping);
    assert!(container::history::stack_stopped(&cluster.tx, object).unwrap());

    let next = file(&mut cluster, &base, "web-v2", None, 31422);
    assert_eq!(next.kept_services, ["worker"]);
    assert_eq!(next.services[0].name, "worker");
    change_stop(&mut cluster, object);
    let ended = drive_pinned_release(&mut cluster, next);
    assert!(matches!(ended.result, StackReleaseResult::Stopped {
        ref service, reason: ErrorCode::PermanentManagementConflict, ..
    } if service == "worker"));
    assert!(live(&cluster, object).spec.stopped());
    assert!(cluster.serving(object).is_empty());
    assert!(!container::history::stack_stopped(&cluster.tx, object).unwrap());
}
