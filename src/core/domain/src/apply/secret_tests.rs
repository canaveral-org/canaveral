//! Project secrets through real apply: who may do what, which sealed values
//! are accepted, and which services may name a secret.

use super::{database_tests::Fixture, *};

const KEY: SecretsKeyId = SecretsKeyId([9; 32]);

pub(super) fn sealed(key: SecretsKeyId, fill: u8) -> SealedSecret {
    let padded = SECRET_PADDING_BYTES;
    let mut bytes = vec![fill; SealedSecret::HEADER_BYTES + padded + SealedSecret::TAG_BYTES];
    bytes[0] = SealedSecret::FORMAT;
    bytes[1..=SealedSecret::KEY_ID_BYTES].copy_from_slice(&key.0);
    SealedSecret::new(bytes).unwrap()
}

fn create(object: Object, name: &str) -> Mutation {
    Mutation::CreateSecret {
        object,
        name: name.into(),
        sealed: sealed(KEY, 1),
    }
}

fn replace(object: Object, revision: Version, fill: u8) -> Mutation {
    Mutation::ReplaceSecret {
        object,
        revision,
        sealed: sealed(KEY, fill),
    }
}

fn register(f: &mut Fixture, key_id: SecretsKeyId) -> Applied {
    run(
        &mut f.tx,
        CommandV2 {
            actor: Actor::Internal,
            at: AT,
            operation: None,
            if_match: None,
            mutation: Mutation::RegisterSecretsKey { key_id },
        },
    )
}

fn with_key() -> Fixture {
    let mut f = Fixture::new();
    assert_eq!(register(&mut f, KEY), Applied::Empty);
    f
}

fn secret(reply: Applied) -> Secret {
    let Applied::Resource(Resource::Secret(value)) = reply else {
        panic!("expected a secret, got {reply:?}");
    };
    *value
}

fn stored(f: &Fixture, object: Object) -> Option<Record> {
    f.tx.get(&RecordKey::SecretValue(object)).unwrap()
}

fn project_key(f: &mut Fixture, mark: u8, actions: &[KeyAction]) -> Actor {
    let put = Mutation::CreateProjectKey {
        project: f.project,
        key_id: id(900 + u128::from(mark)),
        name: "Test key".into(),
        actions: actions.to_vec(),
        verifier: verifier(mark),
    };
    assert!(matches!(
        f.send(f.owner, None, put),
        Applied::Resource(Resource::ProjectKey(_))
    ));
    Actor::ProjectKey(verifier(mark))
}

fn service(project: ProjectScope, number: u128) -> Object {
    obj(
        Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id(number),
    )
}

fn create_service(object: Object, secrets: &[Uuid]) -> Mutation {
    let mut spec = permanent_tests::spec(PermanentKind::Service, 1);
    let PermanentConfig::Service(config) = &mut spec.workload else {
        unreachable!()
    };
    config.containers[0].secrets = secrets
        .iter()
        .map(|id| SecretRef { id: *id }.into())
        .collect();
    Mutation::CreatePermanent {
        object,
        manager: PermanentManager::Direct,
        spec: Box::new(spec),
    }
}

fn edit(object: Object, patch: serde_json::Value) -> Mutation {
    Mutation::EditPermanent {
        object,
        patch,
        manager: PermanentManager::Direct,
    }
}

fn version(reply: &Applied) -> Version {
    match reply {
        Applied::Resource(value) => value.version(),
        Applied::PermanentReceipt { version } => *version,
        _ => panic!("expected a write, got {reply:?}"),
    }
}

#[test]
fn only_admins_and_secret_keys_manage_or_see_secrets() {
    let mut f = with_key();
    let builder = project_key(
        &mut f,
        40,
        &[
            KeyAction::ProjectRead,
            KeyAction::EphemeralUse,
            KeyAction::PermanentWrite,
            KeyAction::SecretUse,
        ],
    );
    let writer = project_key(&mut f, 41, &[KeyAction::SecretWrite]);
    let object = secret_object(f.project, id(800));
    let list = QueryKind::List {
        collection: object.collection,
        after: None,
        limit: 10,
    };
    let get = QueryKind::Get(Subject::Object(object));
    let watches = [f.owner, f.member, f.viewer, builder].map(|actor| {
        let watch = WatchScope::Project { project: f.project };
        let point = read_view(
            &f.tx,
            Query {
                actor,
                at: AT,
                kind: QueryKind::WatchCheckpoint(watch),
            },
        )
        .unwrap()
        .unwrap();
        let View::WatchCheckpoint(grant) = point.value else {
            panic!("expected a watch checkpoint");
        };
        let scope = Scope {
            actor,
            watch,
            grant,
            at: AT,
            limit: 10,
        };
        (scope, point.cursor)
    });

    let refused = [f.member, f.viewer, f.other, builder];
    for actor in refused {
        assert!(
            matches!(
                f.send(actor, None, create(object, "token")),
                Applied::Rejected(ErrorCode::Forbidden | ErrorCode::NotFound)
            ),
            "{actor:?}"
        );
    }
    let created = secret(f.send(writer, None, create(object, "token")));
    assert_eq!((created.version, created.name.as_str()), (1, "token"));
    for actor in refused {
        // Not even the existence of the secret shows.
        assert_eq!(
            read_as(&f.tx, actor, get.clone()),
            Err(ErrorCode::NotFound),
            "{actor:?}"
        );
        assert!(read_as(&f.tx, actor, list.clone()).is_err(), "{actor:?}");
        for change in [replace(object, 2, 2), Mutation::DeleteSecret { object }] {
            assert_eq!(
                f.send(actor, Some(1), change),
                Applied::Rejected(ErrorCode::NotFound),
                "{actor:?}"
            );
        }
    }
    for actor in [f.owner, writer] {
        assert_eq!(
            read_as(&f.tx, actor, get.clone()),
            Ok(View::Resource(Resource::Secret(Box::new(created.clone()))))
        );
        let View::Page(page) = read_as(&f.tx, actor, list.clone()).unwrap() else {
            panic!("expected a page");
        };
        assert_eq!(page.items, [Resource::Secret(Box::new(created.clone()))]);
        assert_eq!(page.watch.is_some(), actor == f.owner);
    }
    for (scope, cursor) in watches {
        let batch = scan_changes(&f.tx, scope, cursor).unwrap().unwrap();
        let seen = batch
            .records
            .iter()
            .filter(|record| record.subject == Subject::Object(object))
            .count();
        assert_eq!(seen, usize::from(scope.actor == f.owner));
    }
    assert_eq!(
        read_as(&f.tx, f.owner, QueryKind::SecretsKey),
        Err(ErrorCode::Forbidden)
    );
}

#[test]
fn the_first_key_stays_and_only_its_values_are_stored() {
    let mut f = Fixture::new();
    let object = secret_object(f.project, id(800));
    let unavailable = Applied::Rejected(ErrorCode::SecretsKeyUnavailable);
    assert_eq!(f.send(f.owner, None, create(object, "token")), unavailable);

    let other = SecretsKeyId([8; 32]);
    assert_eq!(register(&mut f, KEY), Applied::Empty);
    assert_eq!(register(&mut f, KEY), Applied::Empty);
    assert_eq!(register(&mut f, other), unavailable);
    assert_eq!(
        read_as(&f.tx, Actor::Internal, QueryKind::SecretsKey),
        Ok(View::SecretsKey(Some(SecretsKeyState {
            key_id: KEY,
            rotation: None
        })))
    );
    let register_key = Mutation::RegisterSecretsKey { key_id: other };
    assert!(matches!(
        f.send(f.owner, None, register_key),
        Applied::Rejected(_)
    ));

    let foreign = |object| Mutation::CreateSecret {
        object,
        name: "token".into(),
        sealed: sealed(other, 1),
    };
    assert_eq!(f.send(f.owner, None, foreign(object)), unavailable);
    assert_eq!(stored(&f, object), None);
    secret(f.send(f.owner, None, create(object, "token")));
    let replacement = Mutation::ReplaceSecret {
        object,
        revision: 2,
        sealed: sealed(other, 2),
    };
    assert_eq!(f.send(f.owner, Some(1), replacement), unavailable);
    assert_eq!(
        stored(&f, object),
        Some(Record::SecretValue {
            revision: 1,
            sealed: sealed(KEY, 1),
            unreadable: false,
        })
    );
}

#[test]
fn secrets_key_replacement_resumes_each_phase_with_concurrent_secret_edits() {
    let operator = fixture().1;
    let next = SecretsKeyId([8; 32]);
    let nodes = vec![id(1), id(2), id(3)];
    for seed in 0..1_024 {
        let mut rng = Rng(333 + seed);
        let mut f = with_key();
        let objects = [801, 802, 803].map(|number| secret_object(f.project, id(number)));
        for (index, object) in objects.into_iter().enumerate() {
            secret(f.send(f.owner, None, create(object, &format!("old-{index}"))));
        }
        let request = command(operator, 812, None, Mutation::ReplaceSecretsKey);
        let read = |f: &Fixture| {
            let Ok(View::SecretsKey(Some(state))) =
                read_as(&f.tx, Actor::Internal, QueryKind::SecretsKey)
            else {
                panic!("no secrets key state");
            };
            state
        };
        let submit = |f: &mut Fixture, step| {
            let command = Command::V2(CommandV2 {
                actor: Actor::Internal,
                at: AT,
                operation: None,
                if_match: None,
                mutation: Mutation::ChangeSecretsKey { step },
            });
            let outcome = apply_under(&mut f.tx, command, CommandRules::CURRENT).unwrap();
            assert_eq!(outcome, Outcome::V1(Applied::Empty), "seed {seed}");
        };
        // A restart reconstructs only committed rows. The new controller can
        // submit a request whose first reply disappeared after commitment.
        let restart = |f: &mut Fixture| {
            f.tx = MemoryTransaction::from_rows(f.tx.rows().clone());
        };
        assert_eq!(run(&mut f.tx, request.clone()), Applied::Empty);
        restart(&mut f);
        assert_eq!(run(&mut f.tx, request.clone()), Applied::Empty);
        assert_eq!(read(&f).sealing(), KEY);
        submit(
            &mut f,
            SecretsKeyStep::Distribute {
                from: KEY,
                to: next,
            },
        );
        restart(&mut f);
        let missing = rng.next(3) as usize;
        let ready = nodes
            .iter()
            .copied()
            .filter(|node| *node != nodes[missing])
            .collect();
        submit(
            &mut f,
            SecretsKeyStep::Prepared {
                to: next,
                ready,
                waiting: vec![nodes[missing]],
                old_key_lost: false,
            },
        );
        restart(&mut f);
        assert_eq!(read(&f).sealing(), KEY);
        assert_eq!(read(&f).rotation.unwrap().waiting, [nodes[missing]]);
        submit(
            &mut f,
            SecretsKeyStep::Prepared {
                to: next,
                ready: nodes.clone(),
                waiting: vec![],
                old_key_lost: false,
            },
        );
        restart(&mut f);

        assert_eq!(read(&f).sealing(), next);
        assert_eq!(
            run(
                &mut f.tx,
                command(
                    Actor::Internal,
                    813,
                    None,
                    Mutation::ChangeSecretsKey {
                        step: SecretsKeyStep::Finish { to: next },
                    }
                )
            ),
            Applied::Rejected(ErrorCode::SecretsKeyChanging),
            "seed {seed}: a voter must keep the previous key while a value needs it"
        );
        assert_eq!(read(&f).key_id, KEY);
        assert_eq!(
            f.send(
                f.owner,
                None,
                create(secret_object(f.project, id(805)), "late")
            ),
            Applied::Rejected(ErrorCode::SecretsKeyChanging)
        );
        let old = |f: &Fixture| match read_as(
            &f.tx,
            Actor::Internal,
            QueryKind::OldSecretValues {
                after: None,
                limit: 16,
            },
        ) {
            Ok(View::OldSecretValues(values)) => values,
            _ => panic!("missing rotation work"),
        };
        // Track the current revision independently of the resealing commands.
        let mut expected = BTreeMap::from(objects.map(|object| (object, 1)));
        let added = secret_object(f.project, id(806));
        secret(f.send(
            f.owner,
            None,
            Mutation::CreateSecret {
                object: added,
                name: "created-during-rotation".into(),
                sealed: sealed(next, 2),
            },
        ));
        expected.insert(added, 1);
        let readable = |f: &Fixture, expected: &BTreeMap<Object, u64>| {
            let state = read(f);
            for (object, revision) in expected {
                let Some(Record::SecretValue {
                    revision: at,
                    sealed,
                    ..
                }) = stored(f, *object)
                else {
                    panic!("seed {seed}: the latest value disappeared");
                };
                assert_eq!(at, *revision, "seed {seed}");
                assert!(state.allows(sealed.key_id()), "seed {seed}");
                assert!(
                    sealed.key_id() == KEY || sealed.key_id() == next,
                    "seed {seed}"
                );
            }
        };
        let mut values = old(&f);
        let first = values.swap_remove(rng.next(3) as usize);
        if rng.next(2) == 0 {
            expected.insert(first.object, 2);
            secret(f.send(
                f.owner,
                Some(1),
                Mutation::ReplaceSecret {
                    object: first.object,
                    revision: 2,
                    sealed: sealed(next, 3),
                },
            ));
        } else {
            expected.remove(&first.object);
            assert_eq!(
                f.send(
                    f.owner,
                    Some(1),
                    Mutation::DeleteSecret {
                        object: first.object
                    }
                ),
                Applied::Empty
            );
        }
        readable(&f, &expected);
        values.push(first);
        for value in values {
            let step = SecretsKeyStep::Reseal {
                object: value.object,
                revision: value.revision,
                sealed: sealed(next, 4),
            };
            submit(&mut f, step.clone());
            restart(&mut f);
            submit(&mut f, step);
            readable(&f, &expected);
        }
        assert!(old(&f).is_empty());
        assert_eq!(
            read(&f).change(),
            Some(SecretsKeyChange::Sealing { to: next, left: 0 })
        );
        submit(&mut f, SecretsKeyStep::Finish { to: next });
        restart(&mut f);
        assert!(!read(&f).allows(KEY));
        submit(
            &mut f,
            SecretsKeyStep::Retired {
                to: next,
                ready: vec![nodes[0]],
                waiting: nodes[1..].to_vec(),
            },
        );
        restart(&mut f);
        assert_eq!(
            read(&f).change(),
            Some(SecretsKeyChange::Retiring { from: KEY })
        );
        submit(
            &mut f,
            SecretsKeyStep::Retired {
                to: next,
                ready: nodes.clone(),
                waiting: vec![],
            },
        );
        restart(&mut f);
        assert_eq!(run(&mut f.tx, request), Applied::Empty);
        assert_eq!(read(&f).change(), Some(SecretsKeyChange::Complete));
        assert_eq!(
            f.send(
                f.owner,
                None,
                create(secret_object(f.project, id(807)), "retired-key")
            ),
            Applied::Rejected(ErrorCode::SecretsKeyUnavailable),
        );
        readable(&f, &expected);
    }
}

#[test]
fn secrets_key_replacement_lists_only_values_that_need_reentry() {
    let (mut f, operator) = (with_key(), fixture().1);
    let expired = secret_object(f.project, id(831));
    let entered = secret_object(f.project, id(832));
    for (object, name) in [(expired, "expired"), (entered, "entered")] {
        secret(f.send(f.owner, None, create(object, name)));
    }
    let request = 833;
    let next = SecretsKeyId([8; 32]);
    assert_eq!(
        run(
            &mut f.tx,
            command(operator, request, None, Mutation::ReplaceSecretsKey)
        ),
        Applied::Empty,
    );
    let step = |tx: &mut MemoryTransaction, step| {
        assert_eq!(
            run(
                tx,
                CommandV2 {
                    actor: Actor::Internal,
                    at: AT,
                    operation: None,
                    if_match: None,
                    mutation: Mutation::ChangeSecretsKey { step },
                }
            ),
            Applied::Empty
        );
    };
    step(
        &mut f.tx,
        SecretsKeyStep::Distribute {
            from: KEY,
            to: next,
        },
    );
    step(
        &mut f.tx,
        SecretsKeyStep::Prepared {
            to: next,
            ready: vec![id(1)],
            waiting: Vec::new(),
            old_key_lost: true,
        },
    );
    step(
        &mut f.tx,
        SecretsKeyStep::Waiting {
            request: id(u128::from(request)),
            problem: SecretsRotationProblem {
                node: id(1),
                reason: SecretsRotationReason::KeyUnavailableOnLeader,
            },
        },
    );
    step(
        &mut f.tx,
        SecretsKeyStep::Unreadable {
            object: expired,
            revision: 1,
        },
    );
    let Ok(View::SecretsKeyStatus(resumed)) = read_as(&f.tx, operator, QueryKind::SecretsKeyStatus)
    else {
        panic!("no status after the unreadable value was recorded");
    };
    assert_eq!(resumed.reason, Some("previous_key_lost"));
    assert!(resumed.reason_node.is_none());
    secret(f.send(
        f.owner,
        Some(1),
        Mutation::ReplaceSecret {
            object: entered,
            revision: 2,
            sealed: sealed(next, 2),
        },
    ));
    let Ok(View::SecretsKeyStatus(status)) = read_as(&f.tx, operator, QueryKind::SecretsKeyStatus)
    else {
        panic!("no status for the installation operator");
    };
    assert_eq!(status.request, Some(id(u128::from(request))));
    assert_eq!(status.remaining, Some(1));
    let Some(Resource::Project(project)) =
        object_resource(&f.tx, project_object(f.project)).unwrap()
    else {
        panic!("no project record");
    };
    assert_eq!(
        status.reentry,
        [SecretReentry {
            project: f.project,
            project_name: project.name,
            id: expired.id,
            name: "expired".into()
        }]
    );
    assert!(read_as(&f.tx, f.owner, QueryKind::SecretsKeyStatus).is_err());
    let json = serde_json::to_string(&status).unwrap();
    assert!(!json.contains("sealed"));
    assert!(!json.contains("keyId"));
}

/// The value is bound to the revision the control node expected. If another
/// replace won, storing it would leave a value that never opens.
#[test]
fn a_replace_stores_only_a_value_sealed_for_the_next_revision() {
    let mut f = with_key();
    let object = secret_object(f.project, id(800));
    secret(f.send(f.owner, None, create(object, "token")));
    assert_eq!(
        f.send(f.owner, None, replace(object, 2, 2)),
        Applied::Rejected(ErrorCode::PreconditionRequired)
    );
    for revision in [0, 1, 3] {
        assert_eq!(
            f.send(f.owner, Some(1), replace(object, revision, 2)),
            Applied::Rejected(ErrorCode::InvalidRequest),
            "{revision}"
        );
    }
    // Two replaces that both read version 1.
    assert_eq!(
        secret(f.send(f.owner, Some(1), replace(object, 2, 2))).version,
        2
    );
    assert_eq!(
        f.send(f.owner, Some(1), replace(object, 2, 3)),
        Applied::PermanentVersionConflict { version: 2 }
    );
    assert_eq!(
        stored(&f, object),
        Some(Record::SecretValue {
            revision: 2,
            sealed: sealed(KEY, 2),
            unreadable: false,
        })
    );
}

#[test]
fn names_are_unique_and_a_deleted_secret_leaves_no_value() {
    let mut f = with_key();
    let object = secret_object(f.project, id(800));
    for name in ["", "-edge", "edge-", "Mixed", "a/b", "..", &"a".repeat(64)] {
        assert_eq!(
            f.send(f.owner, None, create(object, name)),
            Applied::Rejected(ErrorCode::InvalidRequest),
            "{name:?}"
        );
    }
    let nil = secret_object(f.project, Uuid::nil());
    assert_eq!(
        f.send(f.owner, None, create(nil, "token")),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    secret(f.send(f.owner, None, create(object, "token")));
    let second = secret_object(f.project, id(801));
    for duplicate in [create(second, "token"), create(object, "other")] {
        assert_eq!(
            f.send(f.owner, None, duplicate),
            Applied::Rejected(ErrorCode::AlreadyExists)
        );
    }
    let elsewhere = secret_object(f.foreign_project, id(800));
    secret(f.send(f.other, None, create(elsewhere, "token")));

    let delete_project = Mutation::Delete {
        object: project_object(f.project),
    };
    assert_eq!(
        f.send(f.owner, Some(1), delete_project),
        Applied::Rejected(ErrorCode::ParentNotEmpty)
    );
    let delete = Mutation::DeleteSecret { object };
    assert_eq!(
        f.send(f.owner, None, delete.clone()),
        Applied::Rejected(ErrorCode::PreconditionRequired)
    );
    assert_eq!(
        f.send(f.owner, Some(2), delete.clone()),
        Applied::PermanentVersionConflict { version: 1 }
    );
    assert_eq!(f.send(f.owner, Some(1), delete), Applied::Empty);
    assert_eq!(stored(&f, object), None);
    assert!(stored(&f, elsewhere).is_some());
    // The name is free again. The ID is not, so no value is ever sealed twice
    // for the same ID and revision.
    assert_eq!(
        f.send(f.owner, None, create(object, "token")),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    secret(f.send(f.owner, None, create(second, "token")));
}

#[test]
fn a_project_keeps_a_bounded_number_of_secrets() {
    let mut f = with_key();
    let [first, second, third] = [800, 801, 802].map(|n| secret_object(f.project, id(n)));
    secret(f.send(f.owner, None, create(first, "first")));
    let count = RecordKey::SecretCount(f.project);
    assert_eq!(f.tx.get(&count), Ok(Some(Record::SecretCount(1))));
    f.tx.put(count.clone(), Record::SecretCount(MAX_PROJECT_SECRETS - 1))
        .unwrap();
    secret(f.send(f.owner, None, create(second, "second")));
    assert_eq!(
        f.send(f.owner, None, create(third, "third")),
        Applied::Rejected(ErrorCode::SecretQuota)
    );
    let delete = Mutation::DeleteSecret { object: first };
    assert_eq!(f.send(f.owner, Some(1), delete), Applied::Empty);
    secret(f.send(f.owner, None, create(third, "third")));
    assert_eq!(
        f.tx.get(&count),
        Ok(Some(Record::SecretCount(MAX_PROJECT_SECRETS)))
    );
}

/// Keys issued before secrets existed carry `permanent:write` alone. They keep
/// working for every service that names no secret, and reach no other.
#[test]
fn a_service_that_names_a_secret_needs_its_own_permission() {
    let mut f = with_key();
    let secret_id = id(800);
    secret(f.send(
        f.owner,
        None,
        create(secret_object(f.project, secret_id), "token"),
    ));
    let read = KeyAction::ProjectRead;
    let old = project_key(&mut f, 40, &[read, KeyAction::PermanentWrite]);
    let new = project_key(
        &mut f,
        41,
        &[read, KeyAction::PermanentWrite, KeyAction::SecretUse],
    );
    let use_only = project_key(&mut f, 42, &[read, KeyAction::SecretUse]);
    let forbidden = Applied::Rejected(ErrorCode::Forbidden);

    let plain = service(f.project, 700);
    let built = f.send(old, None, create_service(plain, &[]));
    let containers = |secrets: serde_json::Value| {
        let mut spec =
            serde_json::to_value(permanent_tests::spec(PermanentKind::Service, 1)).unwrap();
        let containers = &mut spec["workload"]["config"]["containers"];
        containers[0]["secrets"] = secrets;
        serde_json::json!({"workload": {"config": {"containers": containers.clone()}}})
    };
    let add = edit(plain, containers(serde_json::json!([{"id": secret_id}])));
    let at = Some(version(&built));
    assert_eq!(f.send(old, at, add.clone()), forbidden);
    assert_eq!(
        f.send(
            old,
            None,
            create_service(service(f.project, 701), &[secret_id])
        ),
        forbidden
    );
    assert_eq!(
        f.send(use_only, at, add.clone()),
        Applied::Rejected(ErrorCode::NotFound)
    );
    let named = f.send(new, at, add);
    let at = Some(version(&named));

    // Any change could swap the image, so none is open to the old key.
    for patch in [
        serde_json::json!({"name": "renamed"}),
        containers(serde_json::json!([])),
    ] {
        assert_eq!(f.send(old, at, edit(plain, patch)), forbidden);
    }
    let renamed = f.send(
        f.owner,
        at,
        edit(plain, serde_json::json!({"name": "renamed"})),
    );
    let cleared = f.send(
        new,
        Some(version(&renamed)),
        edit(plain, containers(serde_json::json!([]))),
    );
    version(&f.send(
        old,
        Some(version(&cleared)),
        edit(plain, serde_json::json!({"name": "again"})),
    ));
}

#[test]
fn a_reference_stays_inside_its_project_and_holds_the_secret() {
    let mut f = with_key();
    put_node(&mut f.tx, node(CONTROL, true));
    let own = secret_object(f.project, id(800));
    let foreign = secret_object(f.foreign_project, id(801));
    secret(f.send(f.owner, None, create(own, "token")));
    secret(f.send(f.other, None, create(foreign, "token")));
    let app = service(f.project, 700);
    // Another project's secret and none at all are the same answer.
    for missing in [foreign.id, id(899)] {
        assert_eq!(
            f.send(f.owner, None, create_service(app, &[own.id, missing])),
            Applied::Rejected(ErrorCode::SecretUnresolved)
        );
    }
    let built = f.send(f.owner, None, create_service(app, &[own.id]));
    let delete = Mutation::DeleteSecret { object: own };
    let in_use = Applied::Rejected(ErrorCode::SecretInUse);
    assert_eq!(f.send(f.owner, Some(1), delete.clone()), in_use);
    // A new value is fine while a service names the secret.
    secret(f.send(f.owner, Some(1), replace(own, 2, 2)));

    // The service counts until it is really gone.
    let remove = Mutation::DeletePermanent { object: app };
    version(&f.send(f.owner, Some(version(&built)), remove));
    assert_eq!(f.send(f.owner, Some(2), delete.clone()), in_use);
    let confirm = command(
        Actor::Node(CONTROL),
        11_000,
        None,
        Mutation::ConfirmPermanentRemoval { object: app },
    );
    let gone = run(&mut f.tx, confirm);
    assert!(!matches!(gone, Applied::Rejected(_)), "{gone:?}");
    assert_eq!(f.send(f.owner, Some(2), delete), Applied::Empty);
}

/// A kept version of a service does not hold on to a secret, and going back to
/// one asks for the same permission as an edit.
#[test]
fn going_back_to_a_version_that_names_a_secret_is_checked_like_an_edit() {
    let mut f = with_key();
    let own = secret_object(f.project, id(800));
    secret(f.send(f.owner, None, create(own, "token")));
    let actions = [KeyAction::ProjectRead, KeyAction::PermanentWrite];
    let writer = project_key(&mut f, 40, &actions);
    let app = service(f.project, 700);
    let built = f.send(f.owner, None, create_service(app, &[own.id]));
    let mut spec = serde_json::to_value(permanent_tests::spec(PermanentKind::Service, 1)).unwrap();
    let containers = spec["workload"]["config"]["containers"].take();
    let without = serde_json::json!({"workload": {"config": {"containers": containers}}});
    let cleared = f.send(f.owner, Some(version(&built)), edit(app, without));
    let at = Some(version(&cleared));
    let back = Mutation::RollBackService {
        object: app,
        generation: 1,
        manager: PermanentManager::Direct,
    };
    assert_eq!(
        f.send(writer, at, back.clone()),
        Applied::Rejected(ErrorCode::Forbidden)
    );
    let delete = Mutation::DeleteSecret { object: own };
    assert_eq!(f.send(f.owner, Some(1), delete), Applied::Empty);
    assert_eq!(
        f.send(f.owner, at, back),
        Applied::Rejected(ErrorCode::SecretUnresolved)
    );
}

/// Before schema 68 a service could name any ID. An entry logged then keeps
/// the answer it got, and such a service can still be changed and removed.
#[test]
fn an_entry_logged_before_secrets_existed_keeps_its_result() {
    let mut f = with_key();
    let old = project_key(&mut f, 40, &[KeyAction::PermanentWrite]);
    let app = service(f.project, 700);
    let missing = id(899);
    let entry = command(old, 30_000, None, create_service(app, &[missing]));
    let mut current = f.tx.clone();
    assert!(matches!(
        run(&mut current, entry.clone()),
        Applied::Rejected(_)
    ));
    let Outcome::V1(built) =
        apply_under(&mut f.tx, Command::V2(entry), CommandRules::ServiceStop).unwrap();
    let rename = |name: &str| edit(app, serde_json::json!({ "name": name }));
    let logged = command(old, 30_001, Some(version(&built)), rename("before"));
    let Outcome::V1(renamed) =
        apply_under(&mut f.tx, Command::V2(logged), CommandRules::ServiceEdit).unwrap();
    let after = f.send(f.owner, Some(version(&renamed)), rename("after"));
    version(&after);
}

/// Before a secret could have an environment variable, an edit with one
/// was refused as an unknown field. Its entry keeps that answer.
#[test]
fn an_edit_logged_before_secrets_had_variables_stays_refused() {
    let mut f = with_key();
    let (app, secret) = (service(f.project, 700), secret_object(f.project, id(701)));
    version(&f.send(f.owner, None, create(secret, "database")));
    let built = version(&f.send(f.owner, None, create_service(app, &[secret.id])));
    let mut spec = serde_json::to_value(&permanent::row(&f.tx, app).ok().unwrap().spec).unwrap();
    spec["workload"]["config"]["containers"][0]["secrets"][0]["environmentVariable"] =
        "DATABASE_URL".into();
    let edit = edit(app, spec);
    let entry = command(f.owner, 30_000, Some(built), edit.clone());
    for rules in [
        CommandRules::MembersBuild,
        CommandRules::OwnersBuild,
        CommandRules::ServiceEdit,
        CommandRules::AdminsBuild,
        CommandRules::ServiceInputs,
        CommandRules::ServiceStop,
        CommandRules::RouteRedirects,
        CommandRules::ServiceClients,
        CommandRules::ServiceSecrets,
        CommandRules::VmSettings,
        CommandRules::HostDrain,
        CommandRules::ServiceInternet,
    ] {
        let mut replayed = f.tx.clone();
        let Outcome::V1(answer) =
            apply_under(&mut replayed, Command::V2(entry.clone()), rules).unwrap();
        assert_eq!(
            answer,
            Applied::Rejected(ErrorCode::InvalidRequest),
            "{rules:?}"
        );
    }
    version(&f.send(f.owner, Some(built), edit));
}

/// The canvas holds where a secret is, by its ID, and forgets it with the
/// secret.
#[test]
fn a_secret_keeps_its_place_on_the_canvas_until_it_is_deleted() {
    let mut f = with_key();
    let object = secret_object(f.project, id(780));
    let other = secret_object(f.project, id(782));
    secret(f.send(f.owner, None, create(object, "api-token")));
    secret(f.send(f.owner, None, create(other, "mail-token")));
    let place = |number| CanvasPlace {
        kind: CanvasKind::Secret,
        id: id(number),
        x: 340,
        y: 20,
    };
    let put = |f: &mut Fixture, places: &[CanvasPlace]| {
        let moved = Mutation::PlaceCanvasBlocks {
            project: f.project,
            places: places.to_vec(),
        };
        assert_eq!(f.send(f.owner, None, moved), Applied::Empty);
        match read_as(&f.tx, f.owner, QueryKind::ProjectCanvas(f.project)) {
            Ok(View::ProjectCanvas(canvas)) => canvas.places,
            other => panic!("expected a canvas, got {other:?}"),
        }
    };
    assert_eq!(put(&mut f, &[place(780), place(781)]), [place(780)]);
    let delete = Mutation::DeleteSecret { object };
    assert_eq!(f.send(f.owner, Some(1), delete), Applied::Empty);
    assert_eq!(put(&mut f, &[place(782)]), [place(782)]);
}
