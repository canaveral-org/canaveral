//! Opening a store from before only project owners could build (schema 57).
//! Its log entries keep the rule they were written under.

use super::*;
use crate::format::{before_gate, SCHEMA_VERSION, SNAPSHOT_FORMAT};
use crate::raft::Prepared;
use canaveral_domain::{
    CommandRules, ImageRef, PermanentConfig, PermanentManager, PermanentSpec, PermanentState,
    ProjectRole, Resources, RestartPolicy, ServiceContainer, ServiceSpec,
};

pub(crate) const MEMBER: Uuid = Uuid::from_u128(810);

fn mark(value: u8) -> Verifier {
    serde_json::from_value(serde_json::to_value([value; 32]).unwrap()).unwrap()
}

fn service(project: ProjectScope, id: u128) -> Object {
    Object {
        collection: Collection::Permanent {
            project,
            resource_kind: PermanentKind::Service,
        },
        id: Uuid::from_u128(id),
    }
}

pub(crate) fn create_service(project: ProjectScope, id: u128) -> Mutation {
    Mutation::CreatePermanent {
        object: service(project, id),
        spec: Box::new(PermanentSpec {
            schema_version: 1,
            name: format!("app-{id}"),
            workload: PermanentConfig::Service(ServiceSpec {
                architecture: "aarch64".into(),
                replicas: 1,
                engine: None,
                containers: vec![ServiceContainer {
                    name: "web".into(),
                    image: ImageRef {
                        id: Uuid::from_u128(840),
                    }
                    .into(),
                    resources: Resources {
                        cpu_millicores: 100,
                        ..Resources::default()
                    },
                    ports: vec![],
                    health_check: None,
                    restart_policy: RestartPolicy::Never,
                    volumes: vec![],
                    secrets: vec![],
                    command: None,
                    args: None,
                    environment: None,
                    model: None,
                    temporary_folders: None,
                }],
                stopped: false,
                internet_access: false,
            }),
        }),
        manager: PermanentManager::Direct,
    }
}

async fn resource(store: &SqliteStore, command: Command) -> Outcome {
    let outcome = store.propose(command).await.unwrap();
    assert!(
        matches!(outcome, Outcome::V1(Applied::Resource(_))),
        "{outcome:?}"
    );
    outcome
}

/// Signs in a new project member with `role`, in an organisation and project
/// that the operator owns.
pub(crate) async fn seed_member(
    store: &SqliteStore,
    project: ProjectScope,
    role: ProjectRole,
) -> Actor {
    let member = Actor::Session(mark(82));
    let setup = SetupGrant {
        id: Uuid::from_u128(811),
        verifier: mark(81),
        expires_at: AT + 1000,
    };
    let account_id = setup.verifier.setup_account_id();
    for (seq, actor, version, mutation) in [
        (
            8000,
            operator(),
            None,
            Mutation::CreateOrganisationMember {
                organisation_id: project.organisation_id,
                member_id: MEMBER,
                role: canaveral_domain::OrganisationRole::Member,
                setup: setup.clone(),
            },
        ),
        (
            8001,
            Actor::Setup(setup.verifier),
            None,
            Mutation::RedeemSetup {
                account_id,
                display_name: "Member".into(),
                password: PasswordHash::prepare(PASSWORD).unwrap(),
            },
        ),
        (
            8002,
            operator(),
            None,
            Mutation::CreateProjectMember {
                project,
                member_id: MEMBER,
                organisation_member_id: MEMBER,
                role,
            },
        ),
    ] {
        let command = command(actor, seq, version, mutation);
        if seq == 8002 && role == ProjectRole::Viewer {
            let entry = Prepared::Command {
                command: Box::new(command),
                forwarded_by: None,
                rules: CommandRules::OwnersBuild,
            };
            let outcome = store.raft.client_write(entry).await.unwrap().data.unwrap();
            assert!(matches!(
                outcome,
                Outcome::V1(Applied::Resource(Resource::ProjectMember(_)))
            ));
        } else {
            resource(store, command).await;
        }
    }
    let signed_in = store
        .propose(command(
            Actor::Internal,
            8003,
            None,
            Mutation::SignIn {
                account_id,
                checked_version: 1,
                session_id: Uuid::from_u128(812),
                verifier: mark(82),
                expires_at: AT + 1000,
            },
        ))
        .await
        .unwrap();
    assert!(matches!(signed_in, Outcome::V1(Applied::Session(_))));
    member
}

pub(crate) async fn seed_project(store: &SqliteStore) -> ProjectScope {
    let project = ProjectScope {
        organisation_id: Uuid::from_u128(801),
        project_id: Uuid::from_u128(802),
    };
    for (seq, mutation) in [
        (
            7000,
            Mutation::CreateOrganisation {
                organisation_id: project.organisation_id,
                name: "Fixture organisation".into(),
                first_owner_id: Uuid::from_u128(803),
                setup: None,
            },
        ),
        (
            7001,
            Mutation::CreateProject {
                project,
                name: "Fixture project".into(),
                first_owner_id: Uuid::from_u128(804),
            },
        ),
    ] {
        resource(store, command(operator(), seq, None, mutation)).await;
    }
    project
}

/// A log entry as a version before schema 58 proposed it.
pub(crate) fn earlier_entry(command: Command) -> Prepared {
    Prepared::Command {
        command: Box::new(command),
        forwarded_by: None,
        rules: CommandRules::MembersBuild,
    }
}

/// Copies the closed store at `from`, with nothing left in its WAL.
pub(crate) fn copy_closed(from: &Path, to: &Path) {
    let db = Connection::open(from).unwrap();
    let busy: i64 = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(busy, 0);
    drop(db);
    for suffix in ["-wal", "-shm"] {
        let mut stale = to.as_os_str().to_owned();
        stale.push(suffix);
        let _ = std::fs::remove_file(stale);
    }
    std::fs::copy(from, to).unwrap();
}

/// Gives the closed store at `rows` the log and vote of the one at `log`.
/// Appends and votes are flushed before they are answered; the rows an apply
/// wrote after them are not, so a power cut can leave exactly this.
pub(crate) fn keep_only_the_log(rows: &Path, log: &Path) {
    let db = Connection::open(rows).unwrap();
    db.execute("ATTACH DATABASE ?1 AS durable", [log.to_str().unwrap()])
        .unwrap();
    db.execute_batch(
        "BEGIN IMMEDIATE;
         INSERT INTO raft_log SELECT * FROM durable.raft_log
             WHERE position > (SELECT max(position) FROM raft_log);
         INSERT OR REPLACE INTO raft_state
             SELECT * FROM durable.raft_state WHERE key = 'vote';
         COMMIT;",
    )
    .unwrap();
    let applied = raft::last_applied(&db).unwrap().unwrap();
    let tail = raft::durable_tail(&db).unwrap().unwrap();
    assert!(applied.index < tail.index, "nothing is left to replay");
}

pub(crate) fn set_schema(path: &Path, version: u32) {
    Connection::open(path)
        .unwrap()
        .pragma_update(None, "user_version", version)
        .unwrap();
}

/// The stored entry that names `id`, as text.
pub(crate) fn logged(path: &Path, id: u128) -> Option<String> {
    let db = Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT entry FROM raft_log ORDER BY position")
        .unwrap();
    let entries: Vec<Vec<u8>> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    entries
        .into_iter()
        .map(|entry| String::from_utf8(entry).unwrap())
        .find(|entry| entry.contains(&Uuid::from_u128(id).to_string()))
}

/// The state a member left at schema 57 is kept: what they built, their
/// receipts and their role. From schema 58 on they can borrow, and
/// since `before_shown_apps` they no longer see what was built. Neither a retry
/// of an earlier build nor a new one is accepted from them.
#[tokio::test]
async fn an_upgrade_keeps_a_members_work_and_ends_their_right_to_build() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let (_, project, _, spec) = seed_ephemeral_queue(&store).await;
    let member = seed_member(&store, project, ProjectRole::Admin).await;
    let member_grant = |role| Mutation::EditProjectMember {
        project,
        member_id: MEMBER,
        role,
    };

    // The rows a member's build left at schema 57, which allowed it.
    let theirs = command(member, 8004, None, create_service(project, 820));
    resource(&store, theirs.clone()).await;
    let admins = command(operator(), 8005, None, create_service(project, 821));
    let admins_receipt = resource(&store, admins.clone()).await;
    let demote = command(operator(), 8006, Some(1), member_grant(ProjectRole::Member));
    resource(&store, demote).await;
    snapshot::build(&store.database).await.unwrap();
    let marker = store.marker();
    store.shutdown().await.unwrap();

    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", before_gate::SCHEMA_VERSION)
        .unwrap();
    drop(db);

    let store = SqliteStore::open(&path, marker).await.unwrap();
    let forbidden = Outcome::from(Applied::Rejected(ErrorCode::Forbidden));
    let bounds = |store: &SqliteStore| {
        let database = store.database.clone();
        async move {
            database
                .snapshot(|rows| rows.change_bounds())
                .await
                .unwrap()
        }
    };
    let before = bounds(&store).await;
    assert_eq!(store.propose(admins).await.unwrap(), admins_receipt);
    assert_eq!(store.propose(theirs).await.unwrap(), forbidden);
    assert_eq!(
        store
            .propose(command(member, 8007, None, create_service(project, 822)))
            .await
            .unwrap(),
        forbidden
    );
    assert_eq!(bounds(&store).await, before);
    let read = |actor, kind| {
        store.read(Query {
            actor,
            at: AT,
            kind,
        })
    };
    let kept = service(project, 820);
    let get = QueryKind::Get(Subject::Object(kept));
    let View::Resource(Resource::Permanent(value)) =
        read(operator(), get.clone()).await.unwrap().unwrap().value
    else {
        panic!("the member's service is gone");
    };
    assert_eq!(value.state, PermanentState::Desired);
    for kind in [get, QueryKind::ServiceOutput(kept)] {
        assert_eq!(
            read(member, kind).await.unwrap().err(),
            Some(ErrorCode::NotFound)
        );
    }
    resource(
        &store,
        command(
            member,
            8008,
            None,
            Mutation::SubmitEphemeral {
                project,
                request_id: Uuid::from_u128(830),
                spec,
            },
        ),
    )
    .await;
    let current = snapshot::current(&store.database).await.unwrap();
    assert!(current.is_some());
    store.shutdown().await.unwrap();

    // The earlier binary, which would let the member build, stays out.
    let version: u32 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert_eq!(
        database::require_supported_schema(version, before_gate::SCHEMA_VERSION),
        Err(OpenError::NewerSchema {
            found: SCHEMA_VERSION,
            supported: before_gate::SCHEMA_VERSION,
        })
    );
    assert_ne!(SNAPSHOT_FORMAT, before_gate::SNAPSHOT_FORMAT);
}

/// Schema 57 answered a member's build once its log entry was flushed, before
/// its rows were. When a power cut takes the rows and the store is upgraded,
/// replaying that entry still gives the acknowledged result, while the member's
/// new commands are refused, also when those are replayed in turn.
#[tokio::test]
async fn an_acknowledged_build_survives_an_upgrade_that_lost_its_rows() {
    let directory = tempdir().unwrap();
    let path = |name: &str| {
        let directory = directory.path().join(name);
        std::fs::create_dir_all(&directory).unwrap();
        directory.join("store.db")
    };
    let (kept, lost, lost_again) = (path("kept"), path("lost"), path("lost-again"));
    let store = create(&kept).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let member = seed_member(&store, project, ProjectRole::Member).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&kept, &lost);
    copy_closed(&kept, &lost_again);

    let store = SqliteStore::open(&kept, marker).await.unwrap();
    let built = command(member, 8100, None, create_service(project, 820));
    let acknowledged = store
        .raft
        .client_write(earlier_entry(built.clone()))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        matches!(acknowledged, Outcome::V1(Applied::Resource(_))),
        "{acknowledged:?}"
    );
    // A member could also change what was there.
    let Outcome::V1(Applied::Resource(Resource::Permanent(original))) = acknowledged else {
        unreachable!()
    };
    let edited = store
        .raft
        .client_write(earlier_entry(command(
            member,
            8099,
            Some(original.version),
            Mutation::EditPermanent {
                object: service(project, 820),
                patch: serde_json::json!({"name": "renamed"}),
                manager: PermanentManager::Direct,
            },
        )))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        matches!(&edited, Outcome::V1(Applied::Resource(Resource::Permanent(value)))
            if value.spec.name == "renamed"),
        "{edited:?}"
    );
    // The earlier rule also let a member hold the permission to publish.
    let permission = Mutation::SetIngressPermission {
        member: Object {
            collection: Collection::ProjectMembers { project },
            id: MEMBER,
        },
        allowed: true,
    };
    let permitted = store
        .raft
        .client_write(earlier_entry(command(
            operator(),
            8101,
            None,
            permission.clone(),
        )))
        .await
        .unwrap()
        .data
        .unwrap();
    assert!(
        !matches!(permitted, Outcome::V1(Applied::Rejected(_))),
        "{permitted:?}"
    );
    let expected = committed_rows(&store).await;
    store.shutdown().await.unwrap();
    assert!(!logged(&kept, 820).unwrap().contains("owners_build"));

    keep_only_the_log(&lost, &kept);
    set_schema(&lost, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    let forbidden = Outcome::from(Applied::Rejected(ErrorCode::Forbidden));
    let service = |actor| Query {
        actor,
        at: AT,
        kind: QueryKind::Get(Subject::Object(service(project, 820))),
    };
    assert!(store.read(service(operator())).await.unwrap().is_ok());
    assert_eq!(
        store.read(service(member)).await.unwrap().err(),
        Some(ErrorCode::NotFound)
    );
    assert_eq!(committed_rows(&store).await, expected);

    for (seq, refused) in [(8100, 820), (8102, 822)] {
        let build = command(member, seq, None, create_service(project, refused));
        assert_eq!(store.propose(build).await.unwrap(), forbidden);
    }
    let grant = command(operator(), 8103, None, permission);
    assert_eq!(
        store.propose(grant).await.unwrap(),
        Applied::Rejected(ErrorCode::IngressInvalid).into()
    );
    let upgraded = committed_rows(&store).await;
    store.shutdown().await.unwrap();
    assert!(logged(&lost, 822)
        .unwrap()
        .contains("fence_removed_ephemerals"));

    // Both kinds of entry replayed together, after a cut on schema 58.
    keep_only_the_log(&lost_again, &lost);
    let store = SqliteStore::open(&lost_again, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, upgraded);
    store.shutdown().await.unwrap();
}

pub(crate) fn schema_59_entry(command: Command) -> Prepared {
    Prepared::Command {
        command: Box::new(command),
        forwarded_by: None,
        rules: CommandRules::OwnersBuild,
    }
}

pub(crate) async fn role_history(store: &SqliteStore, project: ProjectScope) -> Vec<Resource> {
    let value = store
        .database
        .snapshot(move |rows| {
            canaveral_domain::read_view(
                rows,
                Query {
                    actor: operator(),
                    at: AT,
                    kind: QueryKind::List {
                        collection: Collection::ProjectRoleChanges { project },
                        after: None,
                        limit: 50,
                    },
                },
            )
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    let View::Page(page) = value else {
        panic!("missing history");
    };
    assert!(page.watch.is_none());
    page.items
}

#[tokio::test]
async fn schema_59_replays_lost_viewer_member_and_owner_entries_without_new_history() {
    use crate::format::before_admins_build;
    let directory = tempdir().unwrap();
    let kept = directory.path().join("store.db");
    let lost = directory.path().join("lost.db");
    let store = create(&kept).await;
    bootstrap(&store).await;
    let (_, project, _, spec) = seed_ephemeral_queue(&store).await;
    let person = seed_member(&store, project, ProjectRole::Viewer).await;
    let before = role_history(&store, project).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&kept, &lost);

    let store = SqliteStore::open(&kept, marker).await.unwrap();
    let edit = |seq, version, role| {
        command(
            operator(),
            seq,
            Some(version),
            Mutation::EditProjectMember {
                project,
                member_id: MEMBER,
                role,
            },
        )
    };
    let viewer = command(
        person,
        8100,
        None,
        Mutation::SubmitEphemeral {
            project,
            request_id: Uuid::from_u128(830),
            spec: spec.clone(),
        },
    );
    let member = command(person, 8102, None, create_service(project, 820));
    let owner = command(person, 8104, None, create_service(project, 821));
    let mut admitted = Vec::new();
    for entry in [
        viewer.clone(),
        edit(8101, 1, ProjectRole::Member),
        member,
        edit(8103, 2, ProjectRole::Admin),
        owner.clone(),
    ] {
        let reply = store
            .raft
            .client_write(schema_59_entry(entry))
            .await
            .unwrap();
        admitted.push(reply.data.unwrap());
    }
    assert_eq!(admitted[0], Applied::Rejected(ErrorCode::Forbidden).into());
    assert_eq!(admitted[2], Applied::Rejected(ErrorCode::Forbidden).into());
    assert!(matches!(
        admitted[4],
        Outcome::V1(Applied::Resource(Resource::Permanent(_)))
    ));
    assert_eq!(role_history(&store, project).await, before);
    let expected = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&lost, &kept);
    set_schema(&lost, before_admins_build::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, expected);
    assert_eq!(role_history(&store, project).await, before);
    assert_eq!(store.propose(owner).await.unwrap(), admitted[4]);
    assert!(matches!(
        resource(&store, edit(8105, 3, ProjectRole::Member)).await,
        Outcome::V1(Applied::Resource(Resource::ProjectMember(_)))
    ));
    assert_eq!(role_history(&store, project).await.len(), before.len() + 1);
    store.shutdown().await.unwrap();
}

#[tokio::test]
async fn role_changes_survive_removal_restart_and_snapshot_install() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    seed_member(&store, project, ProjectRole::Viewer).await;
    let other = ProjectScope {
        project_id: Uuid::from_u128(805),
        ..project
    };
    let wall_time = AT + 23 * 60;
    let Command::V2(mut create_other) = command(
        operator(),
        8109,
        None,
        Mutation::CreateProject {
            project: other,
            name: "Other project".into(),
            first_owner_id: Uuid::from_u128(806),
        },
    );
    create_other.at = wall_time;
    let Outcome::V1(Applied::Resource(Resource::Project(other_project))) =
        resource(&store, Command::V2(create_other)).await
    else {
        panic!("missing project");
    };
    assert_eq!(other_project.created_at, AT);

    let legacy = command(
        operator(),
        8110,
        None,
        Mutation::CreateProjectMember {
            project: other,
            member_id: MEMBER,
            organisation_member_id: MEMBER,
            role: ProjectRole::Viewer,
        },
    );
    let legacy = store
        .raft
        .client_write(schema_59_entry(legacy))
        .await
        .unwrap();
    assert!(matches!(
        legacy.data,
        Some(Outcome::V1(Applied::Resource(Resource::ProjectMember(_))))
    ));
    let removed = command(
        operator(),
        8111,
        Some(1),
        Mutation::Delete {
            object: Object {
                collection: Collection::ProjectMembers { project: other },
                id: MEMBER,
            },
        },
    );
    assert_eq!(store.propose(removed).await.unwrap(), Applied::Empty.into());

    let Command::V2(mut promote) = command(
        operator(),
        8112,
        Some(1),
        Mutation::EditProjectMember {
            project,
            member_id: MEMBER,
            role: ProjectRole::Admin,
        },
    );
    promote.at = wall_time - 60;
    resource(&store, Command::V2(promote)).await;
    let key = Object {
        collection: Collection::ProjectMembers { project },
        id: MEMBER,
    };
    let removed = command(operator(), 8106, Some(2), Mutation::Delete { object: key });
    assert_eq!(
        store.propose(removed.clone()).await.unwrap(),
        Applied::Empty.into()
    );
    assert_eq!(store.propose(removed).await.unwrap(), Applied::Empty.into());
    let seat = Object {
        collection: Collection::OrganisationMembers {
            organisation_id: project.organisation_id,
        },
        id: MEMBER,
    };
    assert_eq!(
        store
            .propose(command(
                operator(),
                8107,
                Some(2),
                Mutation::Delete { object: seat }
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let history = role_history(&store, project).await;
    assert_eq!(history.len(), 3);
    let Resource::ProjectRoleChange(last) = &history[0] else {
        panic!("missing removal");
    };
    assert_eq!((last.from, last.to), (Some(ProjectRole::Admin), None));
    let Resource::ProjectRoleChange(promoted) = &history[1] else {
        panic!("missing promotion");
    };
    assert_eq!(
        (promoted.from, promoted.to),
        (Some(ProjectRole::Member), Some(ProjectRole::Admin))
    );
    assert_eq!(promoted.changed_at, wall_time - 60);
    assert_eq!(last.changed_at, AT);
    let Resource::ProjectRoleChange(first) = &history[2] else {
        panic!("missing first admin");
    };
    let other_history = role_history(&store, other).await;
    let [Resource::ProjectRoleChange(other_removal), Resource::ProjectRoleChange(other_first)] =
        other_history.as_slice()
    else {
        panic!("missing history for the other project");
    };
    assert_eq!(other_first.changed_at, wall_time);
    assert_eq!(
        (other_removal.from, other_removal.to),
        (Some(ProjectRole::Member), None)
    );
    assert_eq!(other_first.id, first.id);
    assert_eq!(other_removal.id, promoted.id);
    assert_eq!(promoted.id.as_u128(), first.id.as_u128() - 1);
    assert_eq!(last.id.as_u128(), promoted.id.as_u128() - 1);
    assert_eq!(last.display_name.as_deref(), Some("Member"));
    let marker = store.marker();
    store.shutdown().await.unwrap();

    let store = SqliteStore::open(&path, marker).await.unwrap();
    assert_eq!(role_history(&store, project).await, history);
    let installed = tempdir().unwrap();
    let receiver = SqliteStore::create_empty_member(
        installed.path().join("store.db"),
        StoreMarker {
            node_id: Uuid::new_v4(),
            ..marker
        },
    )
    .await
    .unwrap();
    let image = snapshot::build(&store.database).await.unwrap();
    snapshot::install(&receiver.database, image.meta, image.snapshot)
        .await
        .unwrap();
    assert_eq!(role_history(&receiver, project).await, history);
    assert_eq!(role_history(&receiver, other).await, other_history);
    receiver.shutdown().await.unwrap();
    let object = Object {
        collection: Collection::Projects {
            organisation_id: project.organisation_id,
        },
        id: project.project_id,
    };
    assert_eq!(
        store
            .propose(command(
                operator(),
                8108,
                Some(1),
                Mutation::Delete { object }
            ))
            .await
            .unwrap(),
        Applied::Empty.into()
    );
    let collection = Collection::ProjectRoleChanges { project };
    let saved = store
        .database
        .snapshot(move |rows| rows.objects(collection, None, 50))
        .await
        .unwrap();
    assert_eq!(saved.len(), history.len() + 1);
    assert_eq!(
        store
            .read(Query {
                actor: operator(),
                at: AT,
                kind: QueryKind::List {
                    collection,
                    after: None,
                    limit: 50
                },
            })
            .await
            .unwrap(),
        Err(ErrorCode::NotFound)
    );
    store.shutdown().await.unwrap();
}
