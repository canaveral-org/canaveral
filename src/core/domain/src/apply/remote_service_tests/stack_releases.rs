use super::{moves::Cluster, *};
use crate::{
    RegistryImageRef, StackRelease, StackReleaseAction, StackReleaseResult, StackReleaseTarget,
};

const NAME: &str = "shop";

#[path = "stack_releases/recovery.rs"]
mod recovery;

pub(super) fn release_spec(
    mut spec: PermanentSpec,
    argument: &str,
    stopped: bool,
) -> (PermanentSpec, ServiceImages) {
    let descriptor = images().into_values().next().unwrap();
    let reference = ServiceImage::Registry(RegistryImageRef {
        registry: descriptor.name.registry.clone(),
        repository: descriptor.name.repository.clone(),
        digest: descriptor.root.digest.clone(),
        tag: None,
    });
    let key = reference.key();
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.stopped = stopped;
    for member in &mut service.containers {
        member.image = reference.clone();
        member.args = Some(vec![argument.into()]);
    }
    (spec, [(key, descriptor)].into())
}

pub(super) fn send(cluster: &mut Cluster, action: StackReleaseAction) -> Applied {
    let project = cluster.service().collection.project().unwrap();
    let actor = if matches!(action, StackReleaseAction::Advance { .. }) {
        Actor::Internal
    } else {
        cluster.owner
    };
    cluster.command(
        actor,
        None,
        Mutation::StackRelease {
            project,
            name: NAME.into(),
            action,
        },
    )
}

pub(super) fn release(result: Applied) -> StackRelease {
    let Applied::StackRelease(release) = result else {
        panic!("{result:?}")
    };
    *release
}

pub(super) fn step(cluster: &mut Cluster, release: &StackRelease) -> StackRelease {
    let StackReleaseResult::Installing { position } = release.result else {
        panic!("{release:?}")
    };
    self::release(send(
        cluster,
        StackReleaseAction::Advance {
            number: release.number,
            position,
            epoch: 1,
        },
    ))
}

fn finish(cluster: &mut Cluster, mut release: StackRelease) -> StackRelease {
    for _ in 0..80 {
        if !matches!(release.result, StackReleaseResult::Installing { .. }) {
            return release;
        }
        cluster.tick(4);
        cluster.control();
        cluster.hosts();
        release = step(cluster, &release);
    }
    panic!("release stalled: {release:?}");
}

#[test]
fn a_stopped_stack_release_leaves_the_old_copies_and_never_touches_the_next_service() {
    let hosts = [HOST, SECOND, THIRD];
    let mut cluster = Cluster::new(&hosts, 2);
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    let object = cluster.service();
    let before = permanent::row(&cluster.tx, object).ok().unwrap();
    let permits = [0, 1].map(|slot| cluster.view(object, slot).permit.unwrap());
    let (broken, images) = release_spec(before.spec.clone(), "broken", false);
    let mut later = broken.clone();
    later.name = "later".into();
    let intent = id(12201);
    let later_id = id(12202);
    let request = StackReleaseAction::Apply {
        intent,
        services: vec![
            StackReleaseTarget {
                overwrite: false,
                service: object.id,
                adopt: true,
                spec: broken,
            },
            StackReleaseTarget {
                overwrite: false,
                service: later_id,
                adopt: false,
                spec: later,
            },
        ],
        removals: vec![],
        confirm: true,
        preview: false,
        resources: Vec::new(),
    };
    let began = release(send(&mut cluster, request.clone()));
    assert_eq!(began, release(send(&mut cluster, request)));
    assert_eq!(began.number, 1);
    assert_eq!(began.changed_services, ["fixture", "later"]);
    let waiting = step(&mut cluster, &began);
    let new = permanent::row(&cluster.tx, object).ok().unwrap().generation;
    cluster.launches.insert(new, super::moves::Launch::Crash);
    cluster.step(RemotePlacement::ResolveImages {
        object,
        generation: new,
        images: Some(images),
        failure: None,
    });
    let mut attempted = false;
    for _ in 0..32 {
        cluster.tick(4);
        cluster.control();
        attempted |= cluster
            .moves()
            .standins
            .values()
            .any(|copy| copy.generation == new);
        cluster.hosts();
        assert_eq!(
            [0, 1].map(|slot| cluster.view(object, slot).permit.unwrap()),
            permits
        );
    }
    assert!(attempted);
    let stopped = finish(&mut cluster, waiting);
    assert!(matches!(stopped.result, StackReleaseResult::Stopped {
        service, reason: ErrorCode::ReleaseServiceUnready, recovery_error: None,
    } if service == "fixture"));
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        before.spec
    );
    assert_eq!(
        [0, 1].map(|slot| cluster.view(object, slot).permit.unwrap()),
        permits
    );
    let later = Object {
        id: later_id,
        ..object
    };
    assert!(permanent::row(&cluster.tx, later).is_err());
}

fn history(cluster: &Cluster) -> Vec<StackRelease> {
    let View::StackReleases(history) = read_as(
        &cluster.tx,
        cluster.owner,
        QueryKind::StackReleases {
            project: cluster.service().collection.project().unwrap(),
            name: NAME.into(),
        },
    )
    .unwrap() else {
        unreachable!()
    };
    *history
}

pub(super) fn apply_target(service: Uuid, spec: PermanentSpec, intent: u128) -> StackReleaseAction {
    let adopt = spec.name == "fixture";
    StackReleaseAction::Apply {
        intent: id(intent),
        services: vec![StackReleaseTarget {
            overwrite: false,
            service,
            spec,
            adopt,
        }],
        removals: Vec::new(),
        confirm: true,
        preview: false,
        resources: Vec::new(),
    }
}

#[test]
fn a_competing_install_and_rollback_replace_the_pending_release() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let object = cluster.service();
    let original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let project = object.collection.project().unwrap();
    let owner = identify(
        &cluster.tx,
        cluster.owner,
        maintenance::clock(&cluster.tx).unwrap().at,
    )
    .unwrap();
    let Identity::Person {
        account: owner_id, ..
    } = owner
    else {
        unreachable!()
    };
    let (corrector, corrector_id) = put_person(&mut cluster.tx, 24, false);
    put_tenant(
        &mut cluster.tx,
        project,
        &[
            (owner_id, OrganisationRole::Owner, ProjectRole::Admin),
            (corrector_id, OrganisationRole::Member, ProjectRole::Admin),
        ],
    );
    let (a, _) = release_spec(original.clone(), "a", false);
    let (b, _) = release_spec(original.clone(), "b", false);
    let request = apply_target(object.id, a, 12301);
    let began = release(send(&mut cluster, request.clone()));
    assert_eq!(release(send(&mut cluster, request)), began);
    let corrected = release(cluster.command(
        corrector,
        None,
        Mutation::StackRelease {
            project,
            name: NAME.into(),
            action: apply_target(object.id, b, 12302),
        },
    ));
    assert!(
        matches!(corrected.created_by, Some(crate::ServiceChangeActor::Person { account_id, .. }) if account_id == corrector_id)
    );
    let rollback = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(rollback.restored_from, Some(0));
    let listed = history(&cluster);
    assert_eq!(listed.len(), 4);
    for (old, next) in [(&listed[2], &corrected), (&listed[1], &rollback)] {
        assert_eq!(
            old.result,
            StackReleaseResult::Replaced {
                number: next.number,
                at: next.created_at,
                by: next.created_by.clone(),
            }
        );
        assert!(matches!(
            next.created_by,
            Some(crate::ServiceChangeActor::Person { .. })
        ));
    }
    assert_eq!(listed[2].services[0].images.len(), 2);
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        original
    );
}

#[test]
fn a_release_preflights_every_service_before_changing_any() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let object = cluster.service();
    let template = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (mut first, _) = release_spec(template.clone(), "first", true);
    first.name = "first".into();
    let (mut second, _) = release_spec(template, "second", true);
    second.name = "second".into();
    let first_id = id(12308);
    let second_id = id(12309);
    let action = |intent, candidate| StackReleaseAction::Apply {
        intent: id(intent),
        services: vec![
            StackReleaseTarget {
                overwrite: false,
                service: first_id,
                spec: first.clone(),
                adopt: false,
            },
            StackReleaseTarget {
                overwrite: false,
                service: second_id,
                spec: candidate,
                adopt: false,
            },
        ],
        removals: Vec::new(),
        confirm: true,
        preview: false,
        resources: Vec::new(),
    };
    let mut missing_volume = second.clone().with_replica_count(1);
    let PermanentConfig::Service(service) = &mut missing_volume.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(crate::ServiceVolumeRef {
        id: id(12310),
        destination: Some("/data".into()),
    });
    assert!(matches!(send(&mut cluster, action(12311, missing_volume)),
        Applied::StackReleaseRefused { reason: ErrorCode::ServiceVersionVolumeMissing, detail }
            if detail.contains(&id(12310).to_string()) && detail.contains("second")));
    let mut missing_secret = second;
    let PermanentConfig::Service(service) = &mut missing_secret.workload else {
        unreachable!()
    };
    service.containers[0].secrets.push(crate::ServiceSecretRef {
        id: id(12312),
        environment_variable: None,
    });
    assert!(matches!(send(&mut cluster, action(12313, missing_secret)),
        Applied::StackReleaseRefused { reason: ErrorCode::SecretUnresolved, detail }
            if detail.contains(&id(12312).to_string())));
    assert!(history(&cluster).is_empty());
    assert!(
        permanent::row(
            &cluster.tx,
            Object {
                id: first_id,
                ..object
            }
        )
        .is_err()
    );
}

#[test]
fn an_incompatible_multi_copy_release_leaves_every_live_copy_in_place() {
    let mut cluster = Cluster::new(&[HOST, SECOND, THIRD], 3);
    let object = cluster.service();
    let original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (mut next, _) = release_spec(original, "larger", false);
    let PermanentConfig::Service(service) = &mut next.workload else {
        unreachable!()
    };
    service.containers[0].resources.memory_bytes += 1024 * 1024;
    let before = cluster.serving(object);
    let mut request = apply_target(object.id, next, 12321);
    let StackReleaseAction::Apply { confirm, .. } = &mut request else {
        unreachable!()
    };
    *confirm = false;
    assert_eq!(
        send(&mut cluster, request.clone()),
        Applied::Rejected(ErrorCode::ServiceReleaseRequiresStop)
    );
    assert!(history(&cluster).is_empty());
    let StackReleaseAction::Apply { confirm, .. } = &mut request else {
        unreachable!()
    };
    *confirm = true;
    let began = release(send(&mut cluster, request));
    assert_eq!(began.interrupted_services, ["fixture"]);
    assert_eq!(cluster.serving(object), before);
}

#[test]
fn a_missing_image_stops_a_new_service_and_records_why() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let original = permanent::row(&cluster.tx, cluster.service())
        .ok()
        .unwrap()
        .spec;
    let (mut candidate, _) = release_spec(original, "missing", false);
    candidate.name = "missing".into();
    let object = Object {
        id: id(12332),
        ..cluster.service()
    };
    let began = release(send(
        &mut cluster,
        apply_target(object.id, candidate, 12331),
    ));
    let waiting = step(&mut cluster, &began);
    let generation = permanent::row(&cluster.tx, object).ok().unwrap().generation;
    cluster.step(RemotePlacement::ResolveImages {
        object,
        generation,
        images: None,
        failure: Some("fixture registry did not find the image".into()),
    });
    for _ in 0..31 {
        cluster.tick(4);
    }
    let stopped = step(&mut cluster, &waiting);
    assert!(matches!(
        stopped.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ImageRegistryUnavailable,
            recovery_error: None,
            ..
        }
    ));
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().state,
        PermanentState::Deleting
    );
    assert!(
        !serde_json::to_string(&stopped)
            .unwrap()
            .contains("fixture registry")
    );
}

#[test]
fn install_and_rollback_wait_for_spare_room_then_roll_one_copy_at_a_time() {
    fn roll(cluster: &mut Cluster, mut active: StackRelease) -> StackRelease {
        let object = cluster.service();
        for _ in 0..90 {
            if active.result != (StackReleaseResult::Installing { position: 0 }) {
                break;
            }
            cluster.tick(4);
            cluster.control();
            assert!(cluster.serving(object).len() >= 3, "{:?}", cluster.moves());
            cluster.hosts();
            assert!(cluster.serving(object).len() >= 3, "{:?}", cluster.moves());
            active = step(cluster, &active);
        }
        assert_eq!(active.result, StackReleaseResult::Installed, "{active:?}");
        cluster.settle(3);
        assert_eq!(cluster.serving(object).len(), 3);
        active
    }

    let hosts = [HOST, SECOND, THIRD];
    let mut cluster = Cluster::new(&hosts, 3);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (a, images) = release_spec(original.clone(), "a", false);
    let (b, _) = release_spec(original, "b", false);

    for (number, spec) in [(1_u64, &a), (2, &b)] {
        let before = cluster.serving(object);
        let request = apply_target(object.id, spec.clone(), 12400 + u128::from(number));
        let began = release(send(&mut cluster, request));
        let mut waiting = step(&mut cluster, &began);
        assert_eq!(cluster.serving(object), before);
        let generation = permanent::row(&cluster.tx, object).ok().unwrap().generation;
        cluster.step(RemotePlacement::ResolveImages {
            object,
            generation,
            images: Some(images.clone()),
            failure: None,
        });
        if number == 1 {
            let permits = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
            for _ in 0..8 {
                cluster.tick(4);
                cluster.control();
                cluster.hosts();
                waiting = step(&mut cluster, &waiting);
                assert_eq!(cluster.serving(object).len(), 3);
                assert_eq!(
                    [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
                    permits
                );
                assert_eq!(
                    waiting.result,
                    StackReleaseResult::Installing { position: 0 }
                );
            }
            let shown = shown(&cluster.tx, cluster.owner, object);
            assert!(
                shown
                    .conditions
                    .iter()
                    .any(|condition| condition.reason == "waiting_for_room")
            );
            cluster.resize(HOST, 32 * (cluster.reserved(HOST) as u64 + 1));
        }
        roll(&mut cluster, waiting);
    }
    assert_eq!(
        history(&cluster)
            .iter()
            .map(|release| release.current)
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    let before = cluster.serving(object);
    let rollback = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    let waiting = step(&mut cluster, &rollback);
    assert_eq!(cluster.serving(object), before);
    let restored = roll(&mut cluster, waiting);
    assert_eq!(restored.restored_from, Some(1));
    assert_eq!(restored.result, StackReleaseResult::Installed);
    assert_eq!(cluster.serving(object).len(), 3);
    assert_eq!(permanent::row(&cluster.tx, object).ok().unwrap().spec, a);
}

#[test]
fn a_maximum_size_release_installs_on_a_two_mib_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let mut cluster = Cluster::new(&[HOST, SECOND], 2);
            let object = cluster.service();
            let template = permanent::row(&cluster.tx, object).ok().unwrap().spec;
            let (template, _) = release_spec(template.with_replica_count(1), "version", true);
            let services = (0..crate::MAX_RELEASE_SERVICES)
                .map(|service| {
                    let mut spec = template.clone();
                    spec.name = format!("worker-{service}");
                    StackReleaseTarget {
                        overwrite: false,
                        service: id(13000 + service as u128),
                        spec,
                        adopt: false,
                    }
                })
                .collect();
            let mut active = release(send(
                &mut cluster,
                StackReleaseAction::Apply {
                    intent: id(13100),
                    services,
                    removals: Vec::new(),
                    confirm: true,
                    preview: false,
                    resources: Vec::new(),
                },
            ));
            for _ in 0..2 * crate::MAX_RELEASE_SERVICES {
                active = step(&mut cluster, &active);
            }
            assert_eq!(active.result, StackReleaseResult::Installed);
            assert_eq!(active.services.len(), crate::MAX_RELEASE_SERVICES);
            assert!(history(&cluster)[0].current);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn history_discards_the_oldest_release_and_unpins_its_settings() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let template = permanent::row(&cluster.tx, cluster.service())
        .ok()
        .unwrap()
        .spec;
    let object = Object {
        id: id(13200),
        ..cluster.service()
    };
    for number in 0..crate::MAX_STACK_RELEASES + 2 {
        let (mut version, _) = release_spec(template.clone(), &number.to_string(), true);
        version.name = "worker".into();
        let active = release(send(
            &mut cluster,
            apply_target(object.id, version, 13201 + number as u128),
        ));
        assert_eq!(
            finish(&mut cluster, active).result,
            StackReleaseResult::Installed
        );
    }
    let history = history(&cluster);
    assert_eq!(history.len(), crate::MAX_STACK_RELEASES);
    assert_eq!(history[0].number, crate::MAX_STACK_RELEASES as u64 + 2);
    assert_eq!(history.last().unwrap().number, 3);
    assert_eq!(history.iter().filter(|release| release.current).count(), 1);
    let Some(Record::ServiceHistory(pins)) =
        cluster.tx.get(&RecordKey::ServiceHistory(object)).unwrap()
    else {
        unreachable!()
    };
    assert_eq!(pins.release_versions.len(), crate::MAX_STACK_RELEASES);
}

#[test]
fn waiting_for_a_service_does_not_spend_the_installers_receipts() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let object = cluster.service();
    let template = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (version, _) = release_spec(template, "waiting", false);
    let active = release(send(&mut cluster, apply_target(object.id, version, 13300)));
    let waiting = step(&mut cluster, &active);
    for _ in 0..=RECEIPT_QUOTA {
        assert_eq!(step(&mut cluster, &waiting), waiting);
    }
}

#[test]
fn releases_keep_their_service_settings_after_the_ordinary_history_ages_out() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let template = permanent::row(&cluster.tx, cluster.service())
        .ok()
        .unwrap()
        .spec;
    let service_id = id(12210);
    let (mut original, _) = release_spec(template, "original", true);
    original.name = "worker".into();
    let apply = |spec, intent| StackReleaseAction::Apply {
        intent: id(intent),
        services: vec![StackReleaseTarget {
            overwrite: false,
            service: service_id,
            adopt: false,
            spec,
        }],
        removals: vec![],
        confirm: true,
        preview: false,
        resources: Vec::new(),
    };
    let request = apply(original.clone(), 12211);
    let began = release(send(&mut cluster, request.clone()));
    let first = finish(&mut cluster, began);
    assert_eq!(first.result, StackReleaseResult::Installed);
    assert_eq!(send(&mut cluster, request), Applied::Empty);
    let object = Object {
        id: service_id,
        ..cluster.service()
    };
    let manager = permanent::row(&cluster.tx, object).ok().unwrap().managed_by;
    for number in 0..(MAX_SERVICE_VERSIONS + 3) {
        let version = permanent::row(&cluster.tx, object).ok().unwrap().version;
        let mut spec = original.clone();
        let PermanentConfig::Service(service) = &mut spec.workload else {
            unreachable!()
        };
        service.containers[0].args = Some(vec![number.to_string()]);
        let patch = serde_json::json!({"workload":{"config":service}});
        assert!(matches!(
            cluster.command(
                cluster.owner,
                Some(version),
                Mutation::EditPermanent {
                    object,
                    manager,
                    patch
                }
            ),
            Applied::Resource(_)
        ));
    }

    let View::ServiceVersions(service) = read_as(
        &cluster.tx,
        cluster.owner,
        QueryKind::ServiceVersions(object),
    )
    .unwrap() else {
        unreachable!()
    };
    assert_eq!(service.versions.len(), MAX_SERVICE_VERSIONS);
    assert!(
        service
            .versions
            .iter()
            .all(|version| version.spec != original)
    );
    let removing = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(12212),
            services: Vec::new(),
            removals: vec!["worker".into()],
            confirm: true,
            preview: false,
            resources: Vec::new(),
        },
    ));
    assert_eq!(
        finish(&mut cluster, removing).result,
        StackReleaseResult::Installed
    );
    cluster.settle(0);
    assert!(permanent::row(&cluster.tx, object).is_err());
    let rollback = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: Some(first.number),
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    let restored = finish(&mut cluster, rollback);
    assert_eq!(restored.restored_from, Some(1));
    assert_eq!(restored.number, 3);
    assert_eq!(restored.result, StackReleaseResult::Installed);
    let project = object.collection.project().unwrap();
    let stack = Uuid::new_v5(&project.project_id, b"stack/shop");
    let replacement = Object {
        id: Uuid::new_v5(&stack, b"service/worker/0"),
        ..object
    };
    assert_eq!(
        permanent::row(&cluster.tx, replacement).ok().unwrap().spec,
        original
    );
}

#[test]
fn the_controller_attributes_service_progress_to_the_installer() {
    let mut cluster = Cluster::new(&[HOST], 1);
    let object = cluster.service();
    let owner = identify(
        &cluster.tx,
        cluster.owner,
        maintenance::clock(&cluster.tx).unwrap().at,
    )
    .unwrap();
    let Identity::Person { account, .. } = owner else {
        panic!("fixture owner")
    };
    let original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (version, _) = release_spec(original, "stopped", true);
    let began = release(send(&mut cluster, apply_target(object.id, version, 13321)));
    let project = object.collection.project().unwrap();
    assert_eq!(
        cluster.command(
            cluster.owner,
            None,
            Mutation::StackRelease {
                project,
                name: NAME.into(),
                action: StackReleaseAction::Advance {
                    number: began.number,
                    position: 0,
                    epoch: 1
                },
            }
        ),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    let ended = finish(&mut cluster, began);
    let Some(crate::ServiceChangeActor::Person { account_id, .. }) = &ended.created_by else {
        panic!("{ended:?}");
    };
    assert_eq!(*account_id, account);
    assert!(!ended.steps.is_empty());
    assert!(ended.steps.iter().all(|step| step.by == ended.created_by));
}

#[test]
fn default_rollback_skips_rolled_back_releases_and_preserves_run_state() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let object = cluster.service();
    let project = object.collection.project().unwrap();
    let mut original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let PermanentConfig::Service(service) = &mut original.workload else {
        unreachable!()
    };
    service.containers[0].ports.push(crate::ServicePort {
        name: "http".into(),
        port: 8080,
        clients: Some(true),
    });
    let (first, _) = release_spec(original.clone(), "first", true);
    let (bad, _) = release_spec(original, "bad", true);
    for (number, version) in [(1, first.clone()), (2, bad)] {
        let began = release(send(
            &mut cluster,
            apply_target(object.id, version, 13330 + number as u128),
        ));
        assert_eq!(finish(&mut cluster, began).number, number);
    }
    let before = permanent::row(&cluster.tx, object).ok().unwrap();
    let PermanentConfig::Service(mut edited) = before.spec.workload else {
        unreachable!()
    };
    edited.containers[0].ports[0].clients = None;
    let result = cluster.command(
        cluster.owner,
        Some(before.version),
        Mutation::EditPermanent {
            object,
            manager: PermanentManager::Direct,
            patch: serde_json::json!({"workload":{"config":{"replicas":1,"containers":edited.containers}}}),
        },
    );
    assert!(matches!(result, Applied::Resource(_)), "{result:?}");
    let began = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(began.restored_from, Some(1));
    let ended = finish(&mut cluster, began);
    assert_eq!(ended.result, StackReleaseResult::Installed);
    let mut desired = first;
    let after = permanent::row(&cluster.tx, object).ok().unwrap();
    desired.keep_run_state(&after.spec);
    assert_eq!(after.spec, desired);
    let PermanentConfig::Service(after) = after.spec.workload else {
        unreachable!()
    };
    assert!(after.stopped);
    assert_eq!(after.replicas, 1);
    assert!(!after.containers[0].ports[0].open_to_clients());
    assert!(
        history(&cluster)
            .iter()
            .any(|release| release.number == 2 && release.rolled_back)
    );

    let repeat = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(repeat.restored_from, Some(0));
    assert_ne!(repeat.restored_from, Some(2));
    assert!(
        read_as(
            &cluster.tx,
            Actor::Internal,
            QueryKind::ActiveStackReleases { after: None }
        )
        .is_ok()
    );
    assert!(object.collection.project() == Some(project));
}

#[test]
fn deleting_an_empty_project_removes_release_history_and_pinned_settings() {
    let mut cluster = Cluster::new(&[HOST], 1);
    let object = cluster.service();
    let project = object.collection.project().unwrap();
    let original = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (version, _) = release_spec(original, "saved", true);
    let began = release(send(&mut cluster, apply_target(object.id, version, 13347)));
    assert_eq!(
        finish(&mut cluster, began).result,
        StackReleaseResult::Installed
    );
    let removing = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(13348),
            services: Vec::new(),
            removals: vec!["fixture".into()],
            confirm: true,
            preview: false,
            resources: Vec::new(),
        },
    ));
    assert_eq!(
        finish(&mut cluster, removing).result,
        StackReleaseResult::Installed
    );
    assert!(permanent::row(&cluster.tx, object).is_err());
    let stack = Uuid::new_v5(&project.project_id, b"stack/shop");
    let key = RecordKey::StackReleaseHistory(project, stack);
    assert!(cluster.tx.get(&key).unwrap().is_some());
    let owner = cluster.owner;
    assert_eq!(
        cluster.command(
            owner,
            Some(1),
            Mutation::Delete {
                object: project_object(project)
            }
        ),
        Applied::Empty
    );
    assert!(cluster.tx.get(&key).unwrap().is_none());
    assert!(
        cluster
            .tx
            .get(&RecordKey::ServiceHistory(object))
            .unwrap()
            .is_none()
    );
    assert!(
        cluster
            .tx
            .objects(Collection::ProjectStackReleases { project }, None, 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_new_leader_requires_ten_fresh_seconds_from_a_single_copy() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    let object = cluster.service();
    for host in [HOST, SECOND] {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    let before = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (mut version, images) = release_spec(before, "new", false);
    version.name = "single".into();
    let candidate = Object {
        id: id(13381),
        ..object
    };
    let began = release(send(
        &mut cluster,
        apply_target(candidate.id, version, 13382),
    ));
    let waiting = step(&mut cluster, &began);
    let generation = permanent::row(&cluster.tx, candidate)
        .ok()
        .unwrap()
        .generation;
    cluster.step(RemotePlacement::ResolveImages {
        object: candidate,
        generation,
        images: Some(images),
        failure: None,
    });
    for _ in 0..15 {
        cluster.tick(1);
        cluster.control();
        cluster.hosts();
        if cluster.serving(candidate).len() == 1 {
            break;
        }
    }
    assert_eq!(cluster.serving(candidate).len(), 1);
    let observed = step(&mut cluster, &waiting);
    assert_eq!(observed.result, waiting.result);
    for _ in 0..3 {
        cluster.tick(4);
        cluster.control();
        cluster.hosts();
    }
    let advance = StackReleaseAction::Advance {
        number: began.number,
        position: 0,
        epoch: 2,
    };
    assert_eq!(
        release(send(&mut cluster, advance.clone())).result,
        waiting.result
    );
    for elapsed in [4, 4, 2] {
        cluster.tick(elapsed);
        cluster.control();
        cluster.hosts();
    }
    assert_eq!(
        release(send(&mut cluster, advance)).result,
        StackReleaseResult::Installed
    );
}

#[test]
fn a_hand_edit_between_release_steps_is_visible_and_can_be_overwritten() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 2);
    let object = cluster.service();
    let before = permanent::row(&cluster.tx, object).ok().unwrap();
    let (next, _) = release_spec(before.spec.clone(), "changed", true);
    let request = apply_target(object.id, next, 13391);
    let began = release(send(&mut cluster, request.clone()));
    let edit = cluster.command(
        cluster.owner,
        Some(before.version),
        Mutation::EditPermanent {
            object,
            manager: PermanentManager::Direct,
            patch: serde_json::json!({"workload":{"config":{"replicas":1}}}),
        },
    );
    assert!(matches!(edit, Applied::Resource(_)), "{edit:?}");
    assert!(matches!(
        step(&mut cluster, &began).result,
        StackReleaseResult::Stopped { service, reason: ErrorCode::PermanentManagementConflict, .. }
            if service == "fixture"
    ));
    let mut request = request;
    let StackReleaseAction::Apply { services, .. } = &mut request else {
        unreachable!()
    };
    services[0].overwrite = true;
    let corrected = release(send(&mut cluster, request));
    assert_eq!(
        finish(&mut cluster, corrected).result,
        StackReleaseResult::Installed
    );
}

#[test]
fn a_taken_route_is_refused_before_any_service_removal() {
    let mut cluster = Cluster::new(&[HOST], 1);
    let object = cluster.service();
    let project = object.collection.project().unwrap();
    let manager = PermanentManager::Stack {
        id: Uuid::new_v5(&project.project_id, b"stack/shop"),
    };
    let before = permanent::row(&cluster.tx, object).ok().unwrap();
    assert!(matches!(
        cluster.command(
            cluster.owner,
            Some(before.version),
            Mutation::ManagePermanent { object, manager }
        ),
        Applied::Resource(_)
    ));
    let route = Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Route,
        },
        id: id(13399),
    };
    let occupied = Object {
        id: id(13398),
        ..route
    };
    cluster
        .tx
        .put(
            RecordKey::IngressPort(9000),
            Record::PermanentObject(occupied),
        )
        .unwrap();
    let mut desired = spec(PermanentKind::Route, 0);
    desired.name = "public".into();
    let PermanentConfig::Route(config) = &mut desired.workload else {
        unreachable!()
    };
    config.listener = RouteListener::Tcp { port: 9000 };
    assert_eq!(
        send(
            &mut cluster,
            StackReleaseAction::Apply {
                intent: id(13397),
                services: Vec::new(),
                removals: vec!["fixture".into()],
                confirm: true,
                preview: false,
                resources: vec![crate::StackReleaseResource {
                    name: desired.name.clone(),
                    object: route,
                    operations: vec![Mutation::CreatePermanent {
                        object: route,
                        spec: Box::new(desired),
                        manager
                    }],
                    expected_state: None,
                }],
            }
        ),
        Applied::Rejected(ErrorCode::IngressPortTaken)
    );
    assert!(history(&cluster).is_empty());
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().state,
        PermanentState::Desired
    );
}

#[test]
fn a_health_window_includes_startup_grace_and_slow_probes() {
    let mut service = spec(PermanentKind::Service, 0);
    let PermanentConfig::Service(config) = &mut service.workload else {
        unreachable!()
    };
    config.containers[0].health_check = Some(HealthCheck {
        port: "http".into(),
        path: None,
        start_period_seconds: 150,
        interval_seconds: 60,
        timeout_seconds: 5,
        failure_threshold: 3,
        success_threshold: 2,
    });
    assert_eq!(crate::apply::stack_releases::health_window(&service), 470);
}

fn without_spare_room() -> (Cluster, PermanentSpec, PermanentSpec, ServiceImages) {
    let hosts = [HOST, SECOND, THIRD];
    let mut cluster = Cluster::new(&hosts, 3);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 2));
    }
    let before = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (a, images) = release_spec(before.clone(), "a", false);
    let (b, _) = release_spec(before, "b", false);
    let began = release(send(
        &mut cluster,
        apply_target(object.id, a.clone(), 13401),
    ));
    let waiting = step(&mut cluster, &began);
    let generation = permanent::row(&cluster.tx, object).ok().unwrap().generation;
    cluster.step(RemotePlacement::ResolveImages {
        object,
        generation,
        images: Some(images.clone()),
        failure: None,
    });
    let installed = finish(&mut cluster, waiting);
    assert_eq!(installed.result, StackReleaseResult::Installed);
    cluster.settle(3);
    for host in hosts {
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    (cluster, a, b, images)
}

fn request_room(
    cluster: &mut Cluster,
    wanted: PermanentSpec,
    images: ServiceImages,
) -> StackRelease {
    let object = cluster.service();
    let began = release(send(cluster, apply_target(object.id, wanted, 13402)));
    let waiting = step(cluster, &began);
    let generation = permanent::row(&cluster.tx, object).ok().unwrap().generation;
    cluster.step(RemotePlacement::ResolveImages {
        object,
        generation,
        images: Some(images),
        failure: None,
    });
    cluster.control();
    cluster.hosts();
    step(cluster, &waiting)
}

#[test]
fn the_preview_warns_when_no_node_has_room_for_a_replacement_copy() {
    let (mut cluster, _, next, _) = without_spare_room();
    let object = cluster.service();
    let before = history(&cluster);
    let mut action = apply_target(object.id, next, 13403);
    let StackReleaseAction::Apply { preview, .. } = &mut action else {
        unreachable!()
    };
    *preview = true;
    let preview = release(send(&mut cluster, action));
    assert_eq!(preview.room_risks, ["fixture"]);
    assert_eq!(history(&cluster), before);
}

#[test]
fn waiting_for_room_reports_progress_and_does_not_spend_the_readiness_budget() {
    let (mut cluster, _, next, images) = without_spare_room();
    let object = cluster.service();
    let before = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
    let mut waiting = request_room(&mut cluster, next, images);
    for _ in 0..15 {
        cluster.tick(4);
        cluster.control();
        cluster.hosts();
        waiting = step(&mut cluster, &waiting);
    }
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    let pending = history(&cluster)[0].pending.clone().unwrap();
    assert_eq!(
        pending.reason,
        crate::StackReleasePendingReason::ExtraCapacity
    );
    assert_eq!(pending.name.as_deref(), Some("fixture"));
    assert_eq!(
        waiting
            .steps
            .iter()
            .filter(|step| {
                step.service == "fixture"
                    && step.action == crate::StackReleaseStepAction::WaitingForRoom
            })
            .count(),
        1
    );
    assert_eq!(
        [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
        before
    );
}

#[test]
fn ten_minutes_without_room_ends_a_release_without_stopping_the_current_copies() {
    let (mut cluster, original, next, images) = without_spare_room();
    let object = cluster.service();
    let previous = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
    let mut waiting = request_room(&mut cluster, next, images);
    for _ in 0..119 {
        cluster.tick(5);
        cluster.control();
        cluster.hosts();
    }
    waiting = step(&mut cluster, &waiting);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    cluster.tick(5);
    cluster.control();
    cluster.hosts();
    waiting = step(&mut cluster, &waiting);
    let ended = finish(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoRoom,
            recovery_error: None,
            ..
        }
    ));
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        original
    );
    assert_eq!(
        [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
        previous
    );
}

#[test]
fn an_update_and_rollback_record_executor_capacity_while_waiting_and_on_stop() {
    use crate::StackReleasePendingReason::ExecutorCapacity;

    for rollback in [false, true] {
        let (mut cluster, _, next, images) = without_spare_room();
        let object = cluster.service();
        let project = object.collection.project().unwrap();
        for host in [HOST, SECOND, THIRD] {
            cluster.resize(host, 1_000);
        }
        if rollback {
            let update = request_room(&mut cluster, next.clone(), images.clone());
            assert_eq!(
                finish(&mut cluster, update).result,
                StackReleaseResult::Installed
            );
            cluster.settle(3);
        }
        for host in [HOST, SECOND, THIRD] {
            occupy_executor_slots(&mut cluster.tx, host, project);
        }
        let before = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
        let mut waiting = if rollback {
            let back = release(send(
                &mut cluster,
                StackReleaseAction::RollBack {
                    to: Some(1),
                    remove: false,
                    preview: false,
                    confirm: true,
                },
            ));
            assert_eq!(back.restored_from, Some(1));
            step(&mut cluster, &back)
        } else {
            request_room(&mut cluster, next, images)
        };
        for _ in 0..4 {
            if waiting
                .steps
                .iter()
                .any(|step| step.action == crate::StackReleaseStepAction::WaitingForRoom)
            {
                break;
            }
            cluster.tick(1);
            cluster.control();
            cluster.hosts();
            waiting = step(&mut cluster, &waiting);
        }
        assert!(matches!(
            waiting.result,
            StackReleaseResult::Installing { .. }
        ));
        let pending = history(&cluster)[0].pending.clone().unwrap();
        assert_eq!(pending.reason, ExecutorCapacity, "rollback: {rollback}");
        assert_eq!(pending.name.as_deref(), Some("fixture"));
        for _ in 0..120 {
            cluster.tick(5);
            cluster.control();
            cluster.hosts();
        }
        waiting = step(&mut cluster, &waiting);
        let ended = finish(&mut cluster, waiting);
        assert!(matches!(
            ended.result,
            StackReleaseResult::Stopped {
                reason: ErrorCode::ReleaseNoRoom,
                recovery_error: None,
                ..
            }
        ));
        assert_eq!(
            history(&cluster)[0].pending.as_ref().unwrap().reason,
            ExecutorCapacity
        );
        assert_eq!(
            [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
            before
        );
    }
}

#[test]
fn availability_changes_do_not_reset_the_progress_limit() {
    let (mut cluster, _, next, images) = without_spare_room();
    let object = cluster.service();
    let before = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
    let mut waiting = request_room(&mut cluster, next, images);
    for _ in 0..60 {
        cluster.tick(5);
        cluster.hosts();
    }
    for host in [HOST, SECOND, THIRD] {
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 2));
    }
    // Room is available, but no replacement has been placed or started.
    waiting = step(&mut cluster, &waiting);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    for _ in 0..60 {
        cluster.tick(5);
        cluster.hosts();
    }
    waiting = step(&mut cluster, &waiting);
    let ended = drive_pinned_release(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoProgress,
            ..
        }
    ));
    assert_eq!(
        [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
        before
    );
}

#[test]
fn a_release_without_a_runtime_attempt_stops_after_ten_minutes_without_progress() {
    let (mut cluster, original, next, images) = without_spare_room();
    let object = cluster.service();
    for host in [HOST, SECOND, THIRD] {
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 2));
    }
    let previous = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
    let began = release(send(&mut cluster, apply_target(object.id, next, 13402)));
    let waiting = step(&mut cluster, &began);
    let generation = permanent::row(&cluster.tx, object).ok().unwrap().generation;
    cluster.step(RemotePlacement::ResolveImages {
        object,
        generation,
        images: Some(images),
        failure: None,
    });
    let mut waiting = step(&mut cluster, &waiting);
    // Control takes no placement action for this service. The old copies
    // are still reporting and nothing is downloading or probing.
    for _ in 0..119 {
        cluster.tick(5);
        cluster.hosts();
    }
    waiting = step(&mut cluster, &waiting);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    cluster.tick(5);
    cluster.hosts();
    waiting = step(&mut cluster, &waiting);
    let ended = finish(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoProgress,
            recovery_error: None,
            ..
        }
    ));
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        original
    );
    assert_eq!(
        [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
        previous
    );
}

// The release starts the new settings before a host can take a placement
// action. Resolve the fixture pin for each generation created by the release.
pub(super) fn resolve_fixture_images(cluster: &mut Cluster) {
    let descriptor = images().into_values().next().unwrap();
    let project = cluster.service().collection.project().unwrap();
    let live = Collection::PermanentLive {
        project,
        resource_kind: PermanentKind::Service,
    };
    for (_, record) in cluster.tx.objects(live, None, 200).unwrap() {
        let Record::Resource(Resource::Permanent(row)) = record else {
            panic!("fixture service")
        };
        if row.spec.stopped()
            || row.state != PermanentState::Desired
            || row.conditions.iter().any(|condition| {
                condition.reason == crate::apply::container::placement::IMAGE_RESOLUTION_UNCONFIRMED
                    && condition.message.is_some()
            })
        {
            continue;
        }
        let object = Object {
            id: row.id,
            ..cluster.service()
        };
        let PermanentConfig::Service(service) = &row.spec.workload else {
            panic!("fixture service")
        };
        let image = &service.containers[0].image;
        if matches!(image, ServiceImage::Registry(_))
            && storage::pinned_images(&cluster.tx, object, row.generation)
                .unwrap()
                .is_none()
        {
            cluster.step(RemotePlacement::ResolveImages {
                object,
                generation: row.generation,
                images: Some([(image.key(), descriptor.clone())].into()),
                failure: None,
            });
        }
    }
}

pub(super) fn drive_pinned_release(cluster: &mut Cluster, release: StackRelease) -> StackRelease {
    drive_release_with(cluster, release, |_, _| {}, |_| {})
}

pub(super) fn drive_release_with(
    cluster: &mut Cluster,
    mut release: StackRelease,
    mut before_images: impl FnMut(&mut Cluster, &StackRelease),
    mut volumes: impl FnMut(&mut Cluster),
) -> StackRelease {
    for _ in 0..340 {
        if !matches!(release.result, StackReleaseResult::Installing { .. }) {
            return release;
        }
        release = step(cluster, &release);
        before_images(cluster, &release);
        resolve_fixture_images(cluster);
        cluster.tick(4);
        cluster.control();
        volumes(cluster);
        cluster.hosts();
    }
    panic!("release stalled: {release:?}");
}

#[test]
fn a_release_installs_when_two_hosts_refuse_new_copies() {
    let hosts = [HOST, SECOND, THIRD];
    for replicas in [2, 3] {
        let mut cluster = Cluster::pending(&hosts, replicas);
        for host in hosts {
            cluster.resize(host, 1_000);
            report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        }
        cluster.settle(0);
        let object = cluster.service();
        assert_eq!(cluster.serving(object).len(), usize::from(replicas));
        cluster.refusing_launches.extend([HOST, THIRD]);
        let before = permanent::row(&cluster.tx, object).ok().unwrap();
        let (next, _) = release_spec(before.spec, "v2", false);
        let began = release(send(
            &mut cluster,
            apply_target(object.id, next.clone(), 20203),
        ));
        let installed = drive_pinned_release(&mut cluster, began);
        assert_eq!(
            installed.result,
            StackReleaseResult::Installed,
            "{installed:?}"
        );
        assert_eq!(permanent::row(&cluster.tx, object).ok().unwrap().spec, next);
        assert_eq!(
            cluster
                .serving(object)
                .iter()
                .map(|(_, node)| *node)
                .collect::<Vec<_>>(),
            vec![SECOND; usize::from(replicas)]
        );
    }
}

#[test]
fn rollback_undoes_a_stop_that_the_running_release_requested() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 1);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    for host in hosts {
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 2));
    }
    let base = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (first, _) = release_spec(base, "v1", false);
    let began = release(send(
        &mut cluster,
        apply_target(object.id, first.clone(), 20201),
    ));
    assert_eq!(
        drive_pinned_release(&mut cluster, began).result,
        StackReleaseResult::Installed
    );

    let mut next = first.clone();
    let PermanentConfig::Service(service) = &mut next.workload else {
        panic!("fixture service")
    };
    service.containers[0].resources.cpu_millicores *= 2;
    let began = release(send(&mut cluster, apply_target(object.id, next, 20202)));
    step(&mut cluster, &began);
    assert!(
        permanent::row(&cluster.tx, object)
            .ok()
            .unwrap()
            .spec
            .stopped()
    );
    let back = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(back.restored_from, Some(1));
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        first
    );
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn stop_first_waits_for_room_without_stopping_the_serving_copy() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 1);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let row = permanent::row(&cluster.tx, object).ok().unwrap();
    let (mut next, _) = release_spec(row.spec.clone(), "larger", false);
    let PermanentConfig::Service(service) = &mut next.workload else {
        panic!("fixture service")
    };
    service.containers[0].resources.cpu_millicores *= 4;
    let permit = cluster.view(object, 0).permit;
    let began = release(send(&mut cluster, apply_target(object.id, next, 23400)));
    assert_eq!(began.room_risks, ["fixture"]);
    let waiting = step(&mut cluster, &began);
    assert_eq!(
        waiting.steps.last().unwrap().action,
        crate::StackReleaseStepAction::WaitingForRoom
    );
    let ended = drive_pinned_release(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoRoom,
            ..
        }
    ));
    assert_eq!(cluster.view(object, 0).permit, permit);
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        row.spec
    );
}

#[test]
fn a_new_service_in_a_full_cluster_does_not_wait_forever() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 1);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * cluster.reserved(host) as u64);
    }
    let base = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (mut spec, _) = release_spec(base, "new", false);
    spec.name = "newcomer".into();
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(23300),
            services: vec![StackReleaseTarget {
                service: id(23301),
                adopt: false,
                overwrite: false,
                spec,
            }],
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ));
    assert_eq!(began.room_risks, ["newcomer"]);
    let mut waiting = step(&mut cluster, &began);
    resolve_fixture_images(&mut cluster);
    cluster.tick(4);
    cluster.control();
    cluster.hosts();
    waiting = step(&mut cluster, &waiting);
    assert_eq!(
        history(&cluster)[0].pending.as_ref().unwrap().reason,
        crate::StackReleasePendingReason::ExtraCapacity
    );
    let ended = drive_pinned_release(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoRoom,
            ..
        }
    ));
    assert_eq!(cluster.serving(object).len(), 1);
}

#[test]
fn an_accepted_container_that_never_starts_does_not_wait_forever() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 1);
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    let row = permanent::row(&cluster.tx, cluster.service()).ok().unwrap();
    let (mut spec, _) = release_spec(row.spec, "never-starts", false);
    spec.name = "newcomer".into();
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(21001),
            services: vec![StackReleaseTarget {
                service: id(21002),
                adopt: false,
                overwrite: false,
                spec,
            }],
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ));
    let waiting = step(&mut cluster, &began);
    cluster.launches.insert(1, super::moves::Launch::Hang);
    let ended = drive_pinned_release(&mut cluster, waiting);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoProgress,
            ..
        }
    ));
}

#[test]
fn an_offline_volume_deletion_is_reported_as_pending_after_installing_the_stack() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    give_volume_room(&mut cluster.tx, 1 << 20);
    let object = cluster.service();
    let project = object.collection.project().unwrap();
    let volume = volume_object(project, id(20310));
    provision_service_volume(&mut cluster.tx, cluster.owner, volume, id(20311), 9000);
    let Some(Record::Resource(Resource::Volume(row))) = cluster
        .tx
        .get(&RecordKey::Subject(Subject::Object(volume)))
        .unwrap()
    else {
        panic!("fixture volume");
    };
    let before = permanent::row(&cluster.tx, object).ok().unwrap();
    let (spec, _) = release_spec(before.spec, "v1", true);
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(20501),
            services: vec![StackReleaseTarget {
                service: object.id,
                adopt: true,
                overwrite: false,
                spec,
            }],
            removals: Vec::new(),
            resources: vec![crate::StackReleaseResource {
                name: row.spec.name.clone(),
                object: volume,
                operations: vec![Mutation::DeleteVolume { object: volume }],
                expected_state: None,
            }],
            confirm: true,
            preview: false,
        },
    ));
    cluster.silent_hosts.insert(SECOND);
    let ended = drive_pinned_release(&mut cluster, began);
    assert_eq!(ended.result, StackReleaseResult::Installed);
    assert!(
        ended
            .steps
            .iter()
            .any(|entry| entry.service == row.spec.name
                && entry.action == crate::StackReleaseStepAction::DeletionPending)
    );
    let Some(Record::Resource(Resource::Volume(row))) = cluster
        .tx
        .get(&RecordKey::Subject(Subject::Object(volume)))
        .unwrap()
    else {
        panic!("volume deletion should keep going");
    };
    assert_eq!(row.state, crate::VolumeState::Deleting);
}

#[test]
fn observed_download_bytes_extend_the_wait_but_repeated_bytes_do_not() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 1);
    let primary = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 2));
    }
    let object = Object {
        id: id(21012),
        ..primary
    };
    let (mut spec, _) = release_spec(
        permanent::row(&cluster.tx, primary).ok().unwrap().spec,
        "pulling",
        false,
    );
    spec.name = "pulling".into();
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(21011),
            services: vec![StackReleaseTarget {
                service: object.id,
                adopt: false,
                overwrite: false,
                spec,
            }],
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ));
    let mut waiting = step(&mut cluster, &began);
    cluster.launches.insert(1, super::moves::Launch::Hang);
    resolve_fixture_images(&mut cluster);
    let work = (0..20)
        .find_map(|_| {
            cluster.tick(4);
            cluster.control();
            cluster.hosts();
            waiting = step(&mut cluster, &waiting);
            container::progress(&OwnerView::reader(&cluster.tx), object, 0)
                .unwrap()
                .filter(|entry| entry.result == RemoteResult::Accepted)
                .map(|entry| entry.work)
        })
        .expect("the host accepted the launch");
    for _ in 0..60 {
        cluster.tick(5);
        cluster.hosts();
    }
    cluster.report(work, RemoteResult::Downloading { bytes: 42 });
    waiting = step(&mut cluster, &waiting);
    for _ in 0..70 {
        cluster.tick(5);
        cluster.hosts();
    }
    waiting = step(&mut cluster, &waiting);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Installing { .. }
    ));
    cluster.report(work, RemoteResult::Downloading { bytes: 42 });
    waiting = step(&mut cluster, &waiting);
    for _ in 0..50 {
        cluster.tick(5);
        cluster.hosts();
    }
    waiting = step(&mut cluster, &waiting);
    assert!(matches!(
        waiting.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoProgress,
            ..
        }
    ));
}

#[test]
fn a_host_that_stays_offline_does_not_hold_a_release_open() {
    let hosts = [HOST, SECOND];
    let mut cluster = Cluster::new(&hosts, 2);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    let before = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (updated, _) = release_spec(before, "new", false);
    let began = release(send(&mut cluster, apply_target(object.id, updated, 20701)));
    let waiting = step(&mut cluster, &began);
    cluster.silent_hosts.extend(hosts);
    let ended = drive_pinned_release(&mut cluster, waiting);
    assert!(matches!(ended.result, StackReleaseResult::Stopped { .. }));
}

#[test]
fn a_busy_service_cannot_keep_resetting_the_release_deadline() {
    let hosts = [HOST, SECOND, THIRD];
    let mut cluster = Cluster::new(&hosts, 2);
    let object = cluster.service();
    for host in hosts {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
    }
    let base = permanent::row(&cluster.tx, object).ok().unwrap().spec;
    let (first, _) = release_spec(base, "v1", false);
    let began = release(send(
        &mut cluster,
        apply_target(object.id, first.clone(), 29001),
    ));
    assert_eq!(
        drive_pinned_release(&mut cluster, began).result,
        StackReleaseResult::Installed
    );
    let host = cluster
        .serving(object)
        .into_iter()
        .find(|(slot, _)| *slot == 1)
        .unwrap()
        .1;
    cluster.silent_hosts.insert(host);
    let current = permanent::row(&cluster.tx, object).ok().unwrap();
    let owner = cluster.owner;
    assert!(matches!(
        cluster.command(
            owner,
            Some(current.version),
            Mutation::EditPermanent {
                object,
                manager: current.managed_by,
                patch: serde_json::json!({"workload":{"config":{"replicas":1}}}),
            }
        ),
        Applied::Resource(_)
    ));
    let (next, _) = release_spec(first.with_replica_count(1), "v2", false);
    let began = release(send(&mut cluster, apply_target(object.id, next, 29002)));
    let ended = drive_pinned_release(&mut cluster, began);
    assert!(matches!(
        ended.result,
        StackReleaseResult::Stopped {
            reason: ErrorCode::ReleaseNoProgress,
            ..
        }
    ));
}

#[test]
fn rollback_can_recreate_a_service_that_the_stack_adopted_then_removed() {
    let mut cluster = Cluster::new(&[HOST], 1);
    let adopted = cluster.service();
    report_features(&mut cluster.tx, HOST, &[SERVICE_IMAGE_FEATURE]);
    let row = permanent::row(&cluster.tx, adopted).ok().unwrap();
    let (spec, _) = release_spec(row.spec, "adopted", true);
    let began = release(send(
        &mut cluster,
        apply_target(adopted.id, spec.clone(), 26501),
    ));
    assert_eq!(
        drive_pinned_release(&mut cluster, began).result,
        StackReleaseResult::Installed
    );

    let action = StackReleaseAction::Apply {
        intent: id(26502),
        services: Vec::new(),
        resources: Vec::new(),
        removals: vec!["fixture".into()],
        confirm: true,
        preview: false,
    };
    let removing = release(send(&mut cluster, action));
    assert_eq!(
        drive_pinned_release(&mut cluster, removing).result,
        StackReleaseResult::Installed
    );
    assert!(permanent::row(&cluster.tx, adopted).is_err());
    let back = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: Some(1),
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    let project = adopted.collection.project().unwrap();
    let live = Collection::PermanentLive {
        project,
        resource_kind: PermanentKind::Service,
    };
    assert!(
        cluster
            .tx
            .objects(live, None, 10)
            .unwrap()
            .iter()
            .any(|(_, record)| {
                matches!(record, Record::Resource(Resource::Permanent(row)) if row.spec == spec)
            })
    );
}

#[test]
fn default_rollback_restores_the_latest_good_release_after_partial_installation() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    for host in [HOST, SECOND] {
        report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        cluster.resize(host, 32 * (cluster.reserved(host) as u64 + 4));
    }
    let first = cluster.service();
    let second = Object {
        id: id(20104),
        ..first
    };
    let base = permanent::row(&cluster.tx, first).ok().unwrap().spec;
    let install = |cluster: &mut Cluster, number, argument, stopped| {
        let (web, _) = release_spec(base.clone(), argument, false);
        let (mut worker, _) = release_spec(base.clone(), argument, stopped);
        worker.name = "worker".into();
        release(send(
            cluster,
            StackReleaseAction::Apply {
                intent: id(number),
                services: vec![
                    StackReleaseTarget {
                        service: first.id,
                        adopt: true,
                        overwrite: false,
                        spec: web,
                    },
                    StackReleaseTarget {
                        service: second.id,
                        adopt: false,
                        overwrite: false,
                        spec: worker,
                    },
                ],
                removals: Vec::new(),
                resources: Vec::new(),
                confirm: true,
                preview: false,
            },
        ))
    };
    for (number, argument) in [(20101, "v1"), (20102, "v2")] {
        let began = install(&mut cluster, number, argument, true);
        assert_eq!(
            drive_pinned_release(&mut cluster, began).result,
            StackReleaseResult::Installed
        );
    }
    let began = install(&mut cluster, 20103, "v3", false);
    let mut injected = false;
    let failed = drive_release_with(
        &mut cluster,
        began,
        |cluster, release| {
            if !injected
                && release.steps.last().is_some_and(|step| {
                    step.service == "worker"
                        && step.action == crate::StackReleaseStepAction::Started
                })
            {
                injected = true;
                let row = permanent::row(&cluster.tx, second).ok().unwrap();
                cluster
                    .launches
                    .insert(row.generation, super::moves::Launch::Crash);
            }
        },
        |_| {},
    );
    assert!(matches!(failed.result, StackReleaseResult::Stopped {
        service, reason: ErrorCode::ReleaseServiceUnready, recovery_error: None,
    } if service == "worker"));
    let (partial, _) = release_spec(base.clone(), "v3", false);
    assert_eq!(
        permanent::row(&cluster.tx, first).ok().unwrap().spec,
        partial
    );

    let back = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: None,
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(back.restored_from, Some(2));
    assert_eq!(
        drive_pinned_release(&mut cluster, back).result,
        StackReleaseResult::Installed
    );
    let (last_good, _) = release_spec(base, "v2", false);
    assert_eq!(
        permanent::row(&cluster.tx, first).ok().unwrap().spec,
        last_good
    );
}

fn fixture_volume_work(cluster: &mut Cluster) {
    let actor = Actor::Node(SECOND);
    let View::RemoteVolumeWork {
        step: Some(step), ..
    } = read_as(
        &cluster.tx,
        actor,
        QueryKind::RemoteVolumeWork {
            after: None,
            enrolment_key: HOST_KEY.into(),
            controller: CONTROL,
            time: SAMPLE,
        },
    )
    .unwrap()
    else {
        return;
    };
    let (operation, copies) = match *step {
        RemoteVolumeWork::Grant { work } => {
            assert_eq!(
                cluster.command(actor, None, Mutation::GrantVolumeAttachments { work }),
                Applied::Empty
            );
            return;
        }
        RemoteVolumeWork::Prepare { copies, .. } => (
            VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            },
            copies,
        ),
        RemoteVolumeWork::Release { copies, .. } => (VolumeOperation::Detach, copies),
        RemoteVolumeWork::Grow { .. } => panic!("the fixture volume does not grow"),
    };
    for copy in copies {
        let dispatched = cluster.command(
            actor,
            None,
            Mutation::BeginVolumeOperation {
                object: copy.object,
                copy_id: copy.copy_id,
                generation: copy.generation,
                epoch: copy.epoch,
                operation,
            },
        );
        let Applied::VolumeDispatch(dispatch) = dispatched else {
            panic!("volume operation was not dispatched: {dispatched:?}");
        };
        let View::VolumeCopy {
            copy: Some(row), ..
        } = read_as(
            &cluster.tx,
            actor,
            QueryKind::VolumeCopy {
                object: copy.object,
            },
        )
        .unwrap()
        else {
            panic!("fixture volume copy")
        };
        let event = match operation {
            VolumeOperation::Attach { .. } => VolumeEvent::Attached,
            VolumeOperation::Detach => VolumeEvent::Detached {
                proof_id: dispatch.proof_id,
            },
            _ => panic!("unexpected volume operation"),
        };
        assert!(matches!(
            cluster.command(
                actor,
                None,
                Mutation::ReportVolume {
                    object: copy.object,
                    report: VolumeReport {
                        operation_id: dispatch.operation_id,
                        copy_id: copy.copy_id,
                        generation: dispatch.generation,
                        epoch: dispatch.epoch,
                        sequence: row.observed_sequence + 1,
                        consumer: dispatch.consumer,
                        event
                    },
                }
            ),
            Applied::Resource(Resource::Volume(_))
        ));
    }
}

#[test]
fn a_volume_returns_to_its_old_writer_after_a_rename_or_a_failed_handoff() {
    for fail in [false, true] {
        let mut cluster = Cluster::new(&[HOST, SECOND], 1);
        for host in [HOST, SECOND] {
            report_features(&mut cluster.tx, host, &[SERVICE_IMAGE_FEATURE]);
        }
        give_volume_room(&mut cluster.tx, 1 << 20);
        let first = cluster.service();
        let project = first.collection.project().unwrap();
        let volume = volume_object(project, id(20310));
        provision_service_volume(&mut cluster.tx, cluster.owner, volume, id(20311), 9000);
        let receiver = Object {
            id: id(20302),
            ..first
        };
        let base = permanent::row(&cluster.tx, first).ok().unwrap().spec;
        let (mut writer, _) = release_spec(base, "writer", false);
        let PermanentConfig::Service(service) = &mut writer.workload else {
            panic!("fixture writer")
        };
        service.containers[0].volumes = vec![crate::ServiceVolumeRef {
            id: volume.id,
            destination: Some("/data".into()),
        }];
        let apply_writer = |cluster: &mut Cluster, object, spec, intent, removals| {
            release(send(
                cluster,
                StackReleaseAction::Apply {
                    intent: id(intent),
                    services: vec![StackReleaseTarget {
                        service: object,
                        adopt: object == first.id,
                        overwrite: false,
                        spec,
                    }],
                    removals,
                    resources: Vec::new(),
                    confirm: true,
                    preview: false,
                },
            ))
        };
        let began = apply_writer(&mut cluster, first.id, writer.clone(), 20320, Vec::new());
        assert_eq!(
            drive_release_with(&mut cluster, began, |_, _| {}, fixture_volume_work).result,
            StackReleaseResult::Installed
        );

        writer.name = "receiver".into();
        let began = apply_writer(
            &mut cluster,
            receiver.id,
            writer,
            20321,
            vec!["fixture".into()],
        );
        assert!(began.room_risks.is_empty(), "{began:?}");
        let mut injected = false;
        let ended = drive_release_with(
            &mut cluster,
            began,
            |cluster, release| {
                if fail
                    && !injected
                    && release.steps.last().is_some_and(|step| {
                        step.service == "receiver"
                            && step.action == crate::StackReleaseStepAction::Started
                    })
                {
                    injected = true;
                    let row = permanent::row(&cluster.tx, receiver).ok().unwrap();
                    cluster
                        .launches
                        .insert(row.generation, super::moves::Launch::Crash);
                }
            },
            fixture_volume_work,
        );
        let owner = |cluster: &Cluster| {
            let View::VolumeCopy {
                copy: Some(row), ..
            } = read_as(
                &cluster.tx,
                Actor::Node(SECOND),
                QueryKind::VolumeCopy { object: volume },
            )
            .unwrap()
            else {
                panic!("fixture volume copy")
            };
            row.attachment
                .expect("a writer owns the volume")
                .work
                .object
        };
        if fail {
            assert!(matches!(
                ended.result,
                StackReleaseResult::Stopped {
                    reason: ErrorCode::ReleaseServiceUnready,
                    recovery_error: None,
                    ..
                }
            ));
            assert_eq!(owner(&cluster), first);
            assert!(ended.steps.iter().any(|step| step.service == "fixture"
                && step.action == crate::StackReleaseStepAction::Restored));
        } else {
            assert_eq!(ended.result, StackReleaseResult::Installed);
            assert_eq!(owner(&cluster), receiver);
            let back = release(send(
                &mut cluster,
                StackReleaseAction::RollBack {
                    to: None,
                    remove: false,
                    preview: false,
                    confirm: true,
                },
            ));
            assert_eq!(back.removed_services, ["receiver"]);
            assert_eq!(
                drive_release_with(&mut cluster, back, |_, _| {}, fixture_volume_work).result,
                StackReleaseResult::Installed
            );
            assert!(permanent::row(&cluster.tx, receiver).is_err());
            assert_eq!(
                permanent::row(&cluster.tx, owner(&cluster))
                    .ok()
                    .unwrap()
                    .spec
                    .name,
                "fixture"
            );
        }
    }
}

#[test]
fn history_pressure_discards_the_stack_that_has_been_gone_longest() {
    let mut cluster = Cluster::new(&[HOST], 1);
    let project = cluster.service().collection.project().unwrap();
    let (base, _) = release_spec(
        permanent::row(&cluster.tx, cluster.service())
            .ok()
            .unwrap()
            .spec,
        "v1",
        true,
    );
    let owner = cluster.owner;
    let push = |cluster: &mut Cluster, stack: u128, services, removals| {
        cluster.command(
            owner,
            None,
            Mutation::StackRelease {
                project,
                name: format!("shop-{stack}"),
                action: StackReleaseAction::Apply {
                    intent: id(30000 + stack),
                    services,
                    removals,
                    confirm: true,
                    preview: false,
                    resources: Vec::new(),
                },
            },
        )
    };
    let advance = |cluster: &mut Cluster, n: u128, release: &StackRelease| {
        let StackReleaseResult::Installing { position } = release.result else {
            panic!("release in progress")
        };
        self::release(cluster.command(
            Actor::Internal,
            None,
            Mutation::StackRelease {
                project,
                name: format!("shop-{n}"),
                action: StackReleaseAction::Advance {
                    number: release.number,
                    position,
                    epoch: 1,
                },
            },
        ))
    };
    let target = |n: u128| {
        let mut spec = base.clone();
        spec.name = format!("worker-{n}");
        StackReleaseTarget {
            service: id(31000 + n),
            spec,
            adopt: false,
            overwrite: false,
        }
    };
    for n in 0..64 {
        let began = release(push(&mut cluster, n, vec![target(n)], Vec::new()));
        if n < 2 {
            let waiting = advance(&mut cluster, n, &began);
            assert_eq!(
                advance(&mut cluster, n, &waiting).result,
                StackReleaseResult::Installed
            );
        }
    }
    // Remove the second-created stack first so creation order would pick incorrectly.
    for n in [1, 0] {
        let removing = release(push(
            &mut cluster,
            n,
            Vec::new(),
            vec![format!("worker-{n}")],
        ));
        let waiting = advance(&mut cluster, n, &removing);
        let object = Object {
            id: target(n).service,
            ..cluster.service()
        };
        assert!(matches!(
            cluster.command(
                Actor::Node(CONTROL),
                None,
                Mutation::ConfirmPermanentRemoval { object }
            ),
            Applied::Resource(_) | Applied::Empty
        ));
        assert_eq!(
            advance(&mut cluster, n, &waiting).result,
            StackReleaseResult::Installed
        );
        cluster.tick(1);
    }
    assert!(matches!(
        push(&mut cluster, 64, vec![target(64)], Vec::new()),
        Applied::StackRelease(_)
    ));
    let view = |n| match read_as(
        &cluster.tx,
        owner,
        QueryKind::StackReleases {
            project,
            name: format!("shop-{n}"),
        },
    )
    .unwrap()
    {
        View::StackReleases(releases) => releases,
        _ => panic!("stack history"),
    };
    assert!(view(1).is_empty());
    assert_eq!(view(0).len(), 2);
    assert!(matches!(
        push(&mut cluster, 65, vec![target(65)], Vec::new()),
        Applied::StackRelease(_)
    ));
    assert_eq!(
        push(&mut cluster, 66, vec![target(66)], Vec::new()),
        Applied::Rejected(ErrorCode::StackHistoryFull)
    );
}

#[test]
fn rolling_back_in_a_full_cluster_reuses_copies_with_the_target_settings() {
    let (mut cluster, original, next, images) = without_spare_room();
    let object = cluster.service();
    let before = [0, 1, 2].map(|slot| cluster.view(object, slot).permit);
    request_room(&mut cluster, next, images);
    let began = release(send(
        &mut cluster,
        StackReleaseAction::RollBack {
            to: Some(1),
            remove: false,
            preview: false,
            confirm: true,
        },
    ));
    assert_eq!(
        finish(&mut cluster, began).result,
        StackReleaseResult::Installed
    );
    assert_eq!(
        permanent::row(&cluster.tx, object).ok().unwrap().spec,
        original
    );
    assert_eq!(
        [0, 1, 2].map(|slot| cluster.view(object, slot).permit),
        before
    );
}

#[test]
fn the_previous_writer_stops_before_a_receiver_that_comes_first_in_the_file() {
    let mut cluster = Cluster::new(&[HOST, SECOND], 1);
    let donor = cluster.service();
    let project = donor.collection.project().unwrap();
    let manager = PermanentManager::Stack {
        id: Uuid::new_v5(&project.project_id, b"stack/shop"),
    };
    let volume = Object {
        collection: Collection::Volumes { project },
        id: id(13411),
    };
    assert!(matches!(
        cluster.command(
            cluster.owner,
            None,
            Mutation::CreateVolume {
                object: volume,
                spec: VolumeSpec {
                    name: "shared".into(),
                    size_bytes: 4096,
                    placement: VolumePlacement::Scheduled
                },
                manager,
                snapshot_id: None,
            }
        ),
        Applied::Resource(Resource::Volume(_))
    ));
    let current = permanent::row(&cluster.tx, donor).ok().unwrap();
    assert!(matches!(
        cluster.command(
            cluster.owner,
            Some(current.version),
            Mutation::ManagePermanent {
                object: donor,
                manager,
            }
        ),
        Applied::Resource(_)
    ));
    let (fresh_donor, _) = release_spec(current.spec.clone(), "without-volume", false);
    let mut mounted = fresh_donor.clone();
    let PermanentConfig::Service(service) = &mut mounted.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(crate::ServiceVolumeRef {
        id: volume.id,
        destination: Some("/data".into()),
    });
    let current = permanent::row(&cluster.tx, donor).ok().unwrap();
    let edited = cluster.command(
        cluster.owner,
        Some(current.version),
        Mutation::EditPermanent {
            object: donor,
            patch: serde_json::to_value(&mounted).unwrap(),
            manager,
        },
    );
    assert!(matches!(edited, Applied::Resource(_)), "{edited:?}");
    let receiver = Object {
        id: id(13412),
        ..donor
    };
    mounted.name = "receiver".into();
    let began = release(send(
        &mut cluster,
        StackReleaseAction::Apply {
            intent: id(13413),
            services: vec![
                StackReleaseTarget {
                    service: receiver.id,
                    adopt: false,
                    overwrite: false,
                    spec: mounted,
                },
                StackReleaseTarget {
                    service: donor.id,
                    adopt: false,
                    overwrite: false,
                    spec: fresh_donor,
                },
            ],
            removals: Vec::new(),
            resources: Vec::new(),
            confirm: true,
            preview: false,
        },
    ));
    assert_eq!(began.interrupted_services, ["fixture"]);
    let parking = step(&mut cluster, &began);
    assert!(parking.steps.iter().any(|entry| entry.service == "fixture"
        && entry.action == crate::StackReleaseStepAction::Parking));
    assert!(
        permanent::row(&cluster.tx, donor)
            .ok()
            .unwrap()
            .spec
            .stopped()
    );
    assert!(permanent::row(&cluster.tx, receiver).is_err());
}
