use super::*;
use canaveral_domain::persistence::Transaction;
use canaveral_domain::{Change, CommandRules, Organisation, OrganisationState, OwnerSetup};
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    trace::{TraceEvent, TraceEventCodes},
    StatementStatus,
};
use std::sync::Mutex;

#[derive(Debug, Default)]
struct ApplyWork {
    statements: usize,
    rows_read: usize,
    rows_written: u64,
    record_bytes_read: usize,
    record_bytes_written: usize,
    full_scan_steps: i32,
    record_read_prepares: usize,
    execute: Duration,
    commit: Duration,
    elapsed: Duration,
}

fn measure(
    connection: &mut Connection,
    cache: usize,
    label: &str,
    command: Command,
) -> StorageResult<(ApplyWork, Outcome)> {
    connection.flush_prepared_statement_cache();
    connection.set_prepared_statement_cache_capacity(cache);
    let work = Arc::new(Mutex::new(ApplyWork::default()));
    let authorizer = work.clone();
    connection
        .authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Read {
                    table_name: "records",
                    column_name: "data"
                }
            ) {
                authorizer.lock().unwrap().record_read_prepares += 1;
            }
            Authorization::Allow
        }))
        .unwrap();
    let trace = work.clone();
    connection
        .trace_v2(
            TraceEventCodes::SQLITE_TRACE_PROFILE | TraceEventCodes::SQLITE_TRACE_ROW,
            Some(move |event: TraceEvent<'_>| {
                let mut work = trace.lock().unwrap();
                match event {
                    TraceEvent::Profile(statement, time) => {
                        if statement.sql() != "COMMIT" {
                            work.statements += 1;
                            work.execute += time;
                            work.full_scan_steps +=
                                statement.get_status(StatementStatus::FullscanStep);
                        }
                    }
                    TraceEvent::Row(_) => work.rows_read += 1,
                    _ => {}
                }
            }),
        )
        .unwrap();
    let started = Instant::now();
    let rows_before = connection.total_changes();
    let bytes = records::RowBytes::default();
    let tx = connection.transaction().map_err(database::sql_error)?;
    // Measure the production domain apply without the whole-table assertion
    // that the test-only Raft apply runs after every command.
    let outcome = canaveral_domain::apply_under(
        &mut Rows::new(&tx, None).with_byte_counts(&bytes),
        command,
        CommandRules::CURRENT,
    )?;
    let commit = Instant::now();
    tx.commit().map_err(database::sql_error)?;
    {
        let mut work = work.lock().unwrap();
        work.commit = commit.elapsed();
        work.elapsed = started.elapsed();
    }
    connection
        .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    connection
        .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    let mut work = Arc::try_unwrap(work).unwrap().into_inner().unwrap();
    work.rows_written = connection.total_changes() - rows_before;
    work.record_bytes_read = bytes.read.get();
    work.record_bytes_written = bytes.written.get();
    eprintln!("{label} capacity={cache} {work:?}");
    Ok((work, outcome))
}

fn organisation(id: u128) -> Mutation {
    Mutation::CreateOrganisation {
        organisation_id: Uuid::from_u128(id),
        name: "Measured organisation".into(),
        first_owner_id: Uuid::from_u128(id + 100),
        setup: None,
    }
}

fn project(id: u128) -> Mutation {
    Mutation::CreateProject {
        project: ProjectScope {
            organisation_id: Uuid::from_u128(101),
            project_id: Uuid::from_u128(id),
        },
        name: "Measured project".into(),
        first_owner_id: Uuid::from_u128(id + 100),
    }
}

#[tokio::test]
async fn project_apply_reuses_point_reads_and_does_not_scan_unrelated_state() {
    let dir = tempdir().unwrap();
    let store = create(&dir.path().join("store.db")).await;
    bootstrap(&store).await;
    store
        .propose(command(operator(), 90, None, organisation(101)))
        .await
        .unwrap();
    let service_project = project_roles::seed_project(&store).await;
    let service_id = 910;
    let Mutation::CreatePermanent {
        object: service_key,
        ..
    } = project_roles::create_service(service_project, service_id)
    else {
        unreachable!()
    };
    store
        .propose(command(
            operator(),
            91,
            None,
            project_roles::create_service(service_project, service_id),
        ))
        .await
        .unwrap();
    let node_id = store.identity().node_id;
    let (small, small_cached, large, large_cached) = store
        .database
        .run(move |handle| {
            let connection = &mut handle.connection;
            let mut results = Vec::new();
            let mut populated = 0;
            for size in [100, 1_000] {
                let tx = connection.transaction().map_err(database::sql_error)?;
                let mut rows = Rows::new(&tx, None);
                let node = rows.node(node_id)?.unwrap();
                let Some(Record::Resource(Resource::Permanent(service))) =
                    rows.get(&RecordKey::Subject(Subject::Object(service_key)))?
                else {
                    panic!("seed service did not apply")
                };
                for id in populated..size {
                    let id = Uuid::from_u128(10_000 + id);
                    let object = Object {
                        collection: Collection::Organisations,
                        id,
                    };
                    let resource = Resource::Organisation(Organisation {
                        id,
                        name: "Unrelated organisation".into(),
                        state: OrganisationState::Active,
                        created_at: AT,
                        version: 1,
                        member_count: 0,
                        project_count: 0,
                        owner_setup: OwnerSetup::Complete,
                    });
                    let subject = Subject::Object(object);
                    rows.put(
                        RecordKey::Subject(subject),
                        Record::Resource(resource.clone()),
                    )?;
                    rows.append_change(subject, Change::Upsert { resource })?;

                    let mut other_node = node.clone();
                    other_node.id = id;
                    let subject = Subject::Object(Object {
                        collection: Collection::Nodes,
                        id,
                    });
                    rows.put(
                        RecordKey::Subject(subject),
                        Record::Resource(Resource::Node(other_node)),
                    )?;

                    let mut other_service = service.clone();
                    other_service.id = id;
                    other_service.project = ProjectScope {
                        organisation_id: id,
                        project_id: id,
                    };
                    let subject = Subject::Object(Object {
                        collection: Collection::Permanent {
                            project: other_service.project,
                            resource_kind: PermanentKind::Service,
                        },
                        id,
                    });
                    rows.put(
                        RecordKey::Subject(subject),
                        Record::Resource(Resource::Permanent(other_service)),
                    )?;
                }
                tx.commit().map_err(database::sql_error)?;
                populated = size;
                for cache in [0, 16] {
                    let id = 1000 + results.len() as u64;
                    let profile = command(operator(), id, None, project(u128::from(id)));
                    let (work, outcome) = measure(connection, cache, "CreateProject", profile)?;
                    assert!(
                        matches!(
                            outcome,
                            Outcome::V1(Applied::Resource(Resource::Project(_)))
                        ),
                        "{outcome:?}"
                    );
                    results.push(work);
                    for (offset, label, mutation) in [
                        (
                            2_000,
                            "CreateOrganisation",
                            organisation(u128::from(id + 2_000)),
                        ),
                        (
                            4_000,
                            "CreateService",
                            project_roles::create_service(service_project, u128::from(id + 4_000)),
                        ),
                    ] {
                        let (_, outcome) = measure(
                            connection,
                            cache,
                            label,
                            command(operator(), id + offset, None, mutation),
                        )?;
                        assert!(
                            matches!(outcome, Outcome::V1(Applied::Resource(_))),
                            "{label}: {outcome:?}"
                        );
                    }
                    let actor = canaveral_domain::NodeActor {
                        node_id,
                        incarnation: node.cluster.incarnation,
                    };
                    let report = Mutation::ReportInventory {
                        node_id,
                        incarnation: actor.incarnation,
                        inventory: NodeInventory {
                            reported_at: AT + id - 999,
                            ..node.inventory.clone()
                        },
                    };
                    let (_, outcome) = measure(
                        connection,
                        cache,
                        "ReportInventory",
                        command(Actor::Node(actor), id + 6_000, None, report),
                    )?;
                    assert!(
                        matches!(outcome, Outcome::V1(Applied::Resource(Resource::Node(_)))),
                        "{outcome:?}"
                    );
                    let tick = Mutation::AdvanceClock {
                        expected_at: AT + id - 1000,
                        elapsed_seconds: 1,
                    };
                    let (_, outcome) = measure(
                        connection,
                        cache,
                        "AdvanceClock",
                        command(Actor::Internal, id + 8_000, None, tick),
                    )?;
                    assert_eq!(outcome, Applied::Empty.into());
                }
            }
            let [small, small_cached, large, large_cached] = results.try_into().unwrap();
            Ok((small, small_cached, large, large_cached))
        })
        .await
        .unwrap();

    for (before, after) in [(&small, &small_cached), (&large, &large_cached)] {
        assert_eq!(
            (before.statements, before.rows_read, before.rows_written),
            (after.statements, after.rows_read, after.rows_written)
        );
        assert_eq!(after.full_scan_steps, 0);
        assert!(before.record_read_prepares >= 2 * after.record_read_prepares);
    }
    assert_eq!(
        (
            small_cached.statements,
            small_cached.rows_read,
            small_cached.rows_written
        ),
        (
            large_cached.statements,
            large_cached.rows_read,
            large_cached.rows_written
        )
    );
    store.shutdown().await.unwrap();
}
