//! The old-reader gate, and edits logged by the versions before it.

use super::epoch::set_fixture_epoch;
use super::*;
use crate::format::{
    before_client_ports, before_database_files as before_gate, before_hostname_backends,
    before_service_inputs, before_service_stop, before_volume_destinations, before_volume_names,
    ALPN, RAFT_FORMAT, SCHEMA_VERSION, SNAPSHOT_FORMAT, VM_DISPATCH_ALPN,
};
use std::io::{Read, Seek};

const PROJECT: ProjectScope = ProjectScope {
    organisation_id: Uuid::from_u128(801),
    project_id: Uuid::from_u128(802),
};

/// What a binary from before the gate does with a store's schema: the same
/// check as this build's, against its own newest schema.
fn earlier_binary_opens(version: u32) -> Result<(), OpenError> {
    database::require_supported_schema(version, before_gate::SCHEMA_VERSION)
}

/// What a binary from before the gate does with a snapshot or an offered
/// protocol: it accepts only its exact marker and its own ALPNs.
fn earlier_binary_installs(image: &[u8]) -> bool {
    image.starts_with(before_gate::SNAPSHOT_FORMAT.as_bytes())
}

fn earlier_binary_negotiates(offered: &[u8]) -> bool {
    offered == before_gate::ALPN || offered == before_gate::VM_DISPATCH_ALPN
}

#[test]
fn the_formats_change_together_at_the_old_reader_gate() {
    assert_eq!(SCHEMA_VERSION, before_gate::SCHEMA_VERSION + 1);
    assert_ne!(SNAPSHOT_FORMAT, before_gate::SNAPSHOT_FORMAT);
    assert_eq!(SNAPSHOT_FORMAT.len(), before_gate::SNAPSHOT_FORMAT.len());
    for offered in [ALPN, VM_DISPATCH_ALPN] {
        assert!(!earlier_binary_negotiates(offered));
    }
    // Older entries remain readable. The schema prevents old readers.
    assert_eq!(RAFT_FORMAT, 47);
    assert_eq!(
        earlier_binary_opens(SCHEMA_VERSION),
        Err(OpenError::NewerSchema {
            found: SCHEMA_VERSION,
            supported: before_gate::SCHEMA_VERSION,
        })
    );
}

/// Every store this build writes, including one that has moved to a new
/// epoch, is at the gated schema, and every image it builds carries the
/// gated marker. Earlier binaries refuse both before reading any state.
#[tokio::test]
async fn an_earlier_binary_refuses_a_store_and_snapshot_of_a_new_epoch() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = create(&path).await;
    bootstrap(&store).await;
    let next = StoreMarker {
        epoch: 2,
        ..store.marker()
    };
    store.shutdown().await.unwrap();
    set_fixture_epoch(&path, 2, Some(2));
    let reopened = Database::open(path.clone(), OpenMode::Existing(next.into()), false).unwrap();
    let mut image = snapshot::build(&reopened).await.unwrap();
    reopened.close().await.unwrap();

    let version: u32 = Connection::open(&path)
        .unwrap()
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    assert!(matches!(
        earlier_binary_opens(version),
        Err(OpenError::NewerSchema { .. })
    ));

    let mut bytes = Vec::new();
    image.snapshot.rewind().unwrap();
    image.snapshot.read_to_end(&mut bytes).unwrap();
    assert!(bytes.starts_with(SNAPSHOT_FORMAT.as_bytes()));
    assert!(!earlier_binary_installs(&bytes));
}

/// A pre-upgrade edit was rejected because the field was unknown. Losing
/// the applied rows must not turn it into a successful request on restart.
#[tokio::test]
async fn service_volume_edits_replay_the_rule_of_the_original_entry() {
    // Schema 58 stored a raw patch inside the owners_build envelope.
    service_edits_replay(
        "owners_build",
        before_volume_destinations::SCHEMA_VERSION,
        |service| service.containers[0].volumes[0].destination = Some("/data".into()),
    )
    .await;
}

/// The same for the image and variables that schema 61 added.
#[tokio::test]
async fn service_image_and_environment_edits_replay_the_rule_of_the_original_entry() {
    use canaveral_domain::{EnvironmentVariable, RegistryImageRef, ServiceImage};

    service_edits_replay(
        "admins_build",
        before_service_inputs::SCHEMA_VERSION,
        |service| {
            service.containers[0].image = ServiceImage::Registry(RegistryImageRef {
                registry: "docker.io".into(),
                repository: "library/nginx".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                tag: Some("1.29".into()),
            });
        },
    )
    .await;
    service_edits_replay(
        "admins_build",
        before_service_inputs::SCHEMA_VERSION,
        |service| {
            service.containers[0].environment = Some(vec![EnvironmentVariable {
                name: "LOG_LEVEL".into(),
                value: "info".into(),
            }]);
        },
    )
    .await;
}

/// The same for the stop that schema 62 added.
#[tokio::test]
async fn service_stop_edits_replay_the_rule_of_the_original_entry() {
    service_edits_replay(
        "service_inputs",
        before_service_stop::SCHEMA_VERSION,
        |service| service.stopped = true,
    )
    .await;
}

/// The same for the paths, temporary folders and commands that schema 83
/// allows.
#[tokio::test]
async fn service_folder_and_command_edits_replay_the_rule_of_the_original_entry() {
    type Change = fn(&mut canaveral_domain::ServiceSpec);
    let changes: [Change; 3] = [
        |service| service.containers[0].volumes[0].destination = Some("/var/lib/data".into()),
        |service| service.containers[0].temporary_folders = Some(vec!["/var/cache/web".into()]),
        |service| service.containers[0].command = Some(vec!["server".into()]),
    ];
    for change in changes {
        service_edits_replay("settings", before_gate::SCHEMA_VERSION, change).await;
    }
}

/// The same for the ports that schema 67 opens to clients, and closes.
#[tokio::test]
async fn client_port_edits_replay_the_rule_of_the_original_entry() {
    for clients in [true, false] {
        service_edits_replay(
            "route_redirects",
            before_client_ports::SCHEMA_VERSION,
            |service| {
                service.containers[0]
                    .ports
                    .push(canaveral_domain::ServicePort {
                        name: "http".into(),
                        port: 8080,
                        clients: Some(clients),
                    });
            },
        )
        .await;
    }
}

/// The same for the internet access that schema 72 added.
#[tokio::test]
async fn service_internet_edits_replay_the_rule_of_the_original_entry() {
    service_edits_replay("host_drain", before_gate::SCHEMA_VERSION, |service| {
        service.internet_access = true;
    })
    .await;
}

/// The same for the HTTP health path that schema 88 added. An AI model has the
/// same rule, and naming one needs a model.
#[tokio::test]
async fn service_health_path_edits_replay_the_rule_of_the_original_entry() {
    service_edits_replay("service_folders", before_gate::SCHEMA_VERSION, |service| {
        let container = &mut service.containers[0];
        container.ports = vec![canaveral_domain::ServicePort {
            name: "http".into(),
            port: 8080,
            clients: None,
        }];
        container.health_check = Some(canaveral_domain::HealthCheck {
            port: "http".into(),
            path: Some("/health".into()),
            interval_seconds: 5,
            timeout_seconds: 2,
            failure_threshold: 3,
            success_threshold: 1,
        });
    })
    .await;
}

/// `envelope` is the log encoding of a raw patch at `schema`, the last
/// format that refused what `change` writes.
async fn service_edits_replay(
    envelope: &str,
    schema: u32,
    change: impl FnOnce(&mut canaveral_domain::ServiceSpec),
) {
    use canaveral_domain::{PermanentConfig, ServiceVolumeRef};

    let mut create = super::project_roles::create_service(PROJECT, 820);
    let Mutation::CreatePermanent { spec, .. } = &mut create else {
        unreachable!()
    };
    let PermanentConfig::Service(service) = &mut spec.workload else {
        unreachable!()
    };
    service.containers[0].volumes.push(ServiceVolumeRef {
        id: Uuid::from_u128(841),
        destination: None,
    });
    let mut wanted = service.clone();
    change(&mut wanted);
    let patch = serde_json::json!({"workload":{"config":wanted}});
    let updated = raw_edit_replays(envelope, vec![create], patch, schema).await;
    let PermanentConfig::Service(service) = updated else {
        unreachable!()
    };
    assert_eq!(service, wanted);
}

/// The same for the redirect choice that schema 66 added.
#[tokio::test]
async fn route_redirect_edits_replay_the_rule_of_the_original_entry() {
    use canaveral_domain::{
        PermanentConfig, PermanentManager, PermanentSpec, RouteAudience, RouteBackend,
        RouteListener, RouteSpec,
    };

    let mut service = super::project_roles::create_service(PROJECT, 820);
    let Mutation::CreatePermanent { object, spec, .. } = &mut service else {
        unreachable!()
    };
    let PermanentConfig::Service(config) = &mut spec.workload else {
        unreachable!()
    };
    config.containers[0]
        .ports
        .push(canaveral_domain::ServicePort {
            name: "http".into(),
            port: 8080,
            clients: None,
        });
    let hostname = "app.example.com".to_owned();
    let route = Mutation::CreatePermanent {
        object: canaveral_domain::Object {
            collection: Collection::Permanent {
                project: PROJECT,
                resource_kind: PermanentKind::Route,
            },
            id: Uuid::from_u128(821),
        },
        spec: Box::new(PermanentSpec {
            schema_version: 1,
            name: "web".into(),
            workload: PermanentConfig::Route(RouteSpec {
                listener: RouteListener::Https {
                    hostname: hostname.clone(),
                    redirect_http: None,
                },
                backend: RouteBackend::Service {
                    service_id: object.id,
                    port: "http".into(),
                },
                audience: RouteAudience::Public,
            }),
        }),
        manager: PermanentManager::Direct,
    };
    let patch = serde_json::json!({"workload":{"config":{"listener":{"redirectHttp":false}}}});
    let schema = before_hostname_backends::SCHEMA_VERSION;
    let updated = raw_edit_replays("service_stop", vec![service, route], patch, schema).await;
    let PermanentConfig::Route(route) = updated else {
        unreachable!()
    };
    assert_eq!(
        route.listener,
        RouteListener::Https {
            hostname,
            redirect_http: Some(false),
        }
    );
}

/// Replays a refused edit of the last of `creates`, logged in `envelope`, and
/// returns what the new rule makes of the same edit.
async fn raw_edit_replays(
    envelope: &str,
    creates: Vec<Mutation>,
    patch: serde_json::Value,
    schema: u32,
) -> canaveral_domain::PermanentConfig {
    use super::project_roles::{copy_closed, keep_only_the_log, seed_project, set_schema};

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, lost, replay) = (path("source"), path("lost"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    assert_eq!(seed_project(&store).await, PROJECT);
    let mut target = None;
    for (seq, create) in (8000..).zip(creates) {
        let Mutation::CreatePermanent {
            object, manager, ..
        } = &create
        else {
            unreachable!()
        };
        let edit = Mutation::EditPermanent {
            object: *object,
            manager: *manager,
            patch: patch.clone(),
        };
        let created = store
            .propose(command(operator(), seq, None, create))
            .await
            .unwrap();
        let Outcome::V1(Applied::Resource(Resource::Permanent(original))) = created else {
            panic!("resource was refused: {created:?}")
        };
        target = Some((original, edit));
    }
    let (original, edit) = target.unwrap();
    let edit = |seq| command(operator(), seq, Some(original.version), edit.clone());
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &lost);
    copy_closed(&source, &replay);

    let store = SqliteStore::open(&source, marker).await.unwrap();
    let old = serde_json::json!({envelope:{"command":edit(8101)}});
    let entry: crate::raft::Prepared = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&entry).unwrap(), old);
    let outcome = store.raft.client_write(entry).await.unwrap().data.unwrap();
    assert_eq!(outcome, Applied::Rejected(ErrorCode::InvalidRequest).into());
    let rejected = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&lost, &source);
    set_schema(&lost, schema);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rejected);
    let changed = store.propose(edit(8102)).await.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Permanent(updated))) = changed else {
        panic!("new edit was refused: {changed:?}")
    };
    assert_eq!(updated.version, original.version + 1);
    let accepted = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    // With only the initial rows and both entries, the result is identical.
    keep_only_the_log(&replay, &lost);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, accepted);
    store.shutdown().await.unwrap();
    updated.spec.workload.clone()
}

/// Volumes had no name before schema 70. An entry from then must give the
/// rows it gave, and the volume must read with the same name everywhere.
#[tokio::test]
async fn volumes_from_before_names_replay_the_same_and_get_a_name() {
    use super::project_roles::{copy_closed, keep_only_the_log, logged, seed_project, set_schema};
    use canaveral_domain::{
        default_volume_name, volume_object, PermanentManager, VolumePlacement, VolumeSpec,
    };

    const VOLUME: u128 = 851;
    let dir = tempdir().unwrap();
    let (source, lost) = (dir.path().join("source.db"), dir.path().join("lost.db"));
    let store = create(&source).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &lost);

    let object = volume_object(project, Uuid::from_u128(VOLUME));
    let create = |object, name: &str| Mutation::CreateVolume {
        snapshot_id: None,
        object,
        spec: VolumeSpec {
            name: name.into(),
            size_bytes: 4096,
            placement: VolumePlacement::Scheduled,
        },
        manager: PermanentManager::Direct,
    };
    let volume = |outcome| match outcome {
        Outcome::V1(Applied::Resource(Resource::Volume(volume))) => volume,
        other => panic!("volume was refused: {other:?}"),
    };
    let store = SqliteStore::open(&source, marker).await.unwrap();
    let earlier = command(operator(), 8200, None, create(object, ""));
    let created = volume(store.propose(earlier).await.unwrap());
    let name = default_volume_name(object.id);
    assert_eq!(created.spec.name, name);
    let grow = Mutation::GrowVolume {
        object,
        size_bytes: 8192,
    };
    let earlier = command(operator(), 8201, Some(created.version), grow);
    let grown = volume(store.propose(earlier).await.unwrap());
    assert_eq!((grown.spec.size_bytes, &grown.spec.name), (8192, &name));
    let rows = committed_rows(&store).await;
    store.shutdown().await.unwrap();
    // The entry is what an earlier schema wrote: it knows no name and no manager.
    let entry = logged(&source, VOLUME).unwrap();
    assert!(
        !entry.contains(r#""name""#) && !entry.contains("manager"),
        "{entry}"
    );

    keep_only_the_log(&lost, &source);
    set_schema(&lost, before_volume_names::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rows);
    // The derived name is taken, although no name row holds it.
    let other = volume_object(project, Uuid::from_u128(VOLUME + 1));
    let outcome = store
        .propose(command(operator(), 8202, None, create(other, &name)))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        Applied::Rejected(ErrorCode::VolumeNameTaken).into()
    );
    store.shutdown().await.unwrap();
}

/// A version before the gate refused to drain a host that runs services.
/// Losing the applied rows must not turn that entry into a drain on restart.
#[tokio::test]
async fn host_drains_replay_the_rule_of_the_original_entry() {
    use super::project_roles::{copy_closed, keep_only_the_log, set_schema};
    use canaveral_domain::{HostRole, NodeActor, NodeRoles};

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, lost, replay) = (path("source"), path("lost"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    let node = NodeActor {
        node_id: store.identity().node_id,
        incarnation: 1,
    };
    let configured = store
        .propose(command(
            operator(),
            8200,
            Some(1),
            Mutation::ConfigureNode {
                node,
                name: None,
                roles: Some(NodeRoles {
                    control: true,
                    host: [HostRole::Container].into_iter().collect(),
                }),
                tenancy: None,
                budgets: None,
            },
        ))
        .await
        .unwrap();
    let Outcome::V1(Applied::Resource(Resource::Node(host))) = configured else {
        panic!("the container host was refused: {configured:?}")
    };
    let drain = |seq| {
        command(
            operator(),
            seq,
            Some(host.version),
            Mutation::SetNodeDraining {
                node,
                draining: true,
            },
        )
    };
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &lost);
    copy_closed(&source, &replay);

    // Schema 70 stored a drain inside the vm_settings envelope.
    let store = SqliteStore::open(&source, marker).await.unwrap();
    let old = serde_json::json!({"vm_settings":{"command":drain(8201)}});
    let entry: crate::raft::Prepared = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&entry).unwrap(), old);
    let outcome = store.raft.client_write(entry).await.unwrap().data.unwrap();
    assert_eq!(outcome, Applied::Rejected(ErrorCode::NoRole).into());
    let rejected = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&lost, &source);
    set_schema(&lost, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&lost, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rejected);
    let drained = store.propose(drain(8202)).await.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Node(drained))) = drained else {
        panic!("the new drain was refused: {drained:?}")
    };
    assert!(drained.cluster.placement.draining);
    let accepted = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    // With only the initial rows and both entries, the result is identical.
    keep_only_the_log(&replay, &lost);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, accepted);
    store.shutdown().await.unwrap();
}

/// An entry from before databases had servers creates only the record, also
/// when a later version replays it: every voter must still hold the same rows.
#[tokio::test]
async fn an_earlier_database_entry_still_only_declares_the_database() {
    use super::project_roles::{copy_closed, keep_only_the_log, seed_project, set_schema};
    use canaveral_domain::database_object;

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, replay) = (path("source"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &replay);

    let object = database_object(project, Uuid::from_u128(860));
    // The encoding of schema 63, written out.
    let mut entry =
        serde_json::to_value(command(operator(), 8200, None, Mutation::SignOut)).expect("command");
    entry["command"]["mutation"] = serde_json::json!({
        "kind": "create_database",
        "object": object,
        "spec": {"name": "watchlist", "engine": "postgresql"},
    });
    let entry = serde_json::json!({"service_stop": {"command": entry}});
    let store = SqliteStore::open(&source, marker).await.unwrap();
    let prepared: crate::raft::Prepared = serde_json::from_value(entry.clone()).unwrap();
    assert_eq!(serde_json::to_value(&prepared).unwrap(), entry);
    let outcome = store
        .raft
        .client_write(prepared)
        .await
        .unwrap()
        .data
        .unwrap();
    let Outcome::V1(Applied::Resource(Resource::Database(database))) = outcome else {
        panic!("database was refused: {outcome:?}")
    };
    assert_eq!((database.runtime, database.spec.server), (None, None));
    let rows = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&replay, &source);
    set_schema(&replay, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rows);
    store.shutdown().await.unwrap();
}

/// Schema 89 kept nothing of the settings that an edit replaced. Its entries
/// still leave nothing, on a voter that applied them before the upgrade and
/// on one that replays them after it.
#[tokio::test]
async fn service_edits_from_before_versions_replay_without_one() {
    use super::project_roles::{
        copy_closed, create_service, keep_only_the_log, seed_project, set_schema,
    };

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, replay) = (path("source"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    assert_eq!(seed_project(&store).await, PROJECT);
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &replay);

    let store = SqliteStore::open(&source, marker).await.unwrap();
    let create = create_service(PROJECT, 820);
    let Mutation::CreatePermanent { object, .. } = &create else {
        unreachable!()
    };
    let object = *object;
    let edit = |seq, version, name: &str| {
        let edit = Mutation::EditPermanent {
            object,
            manager: canaveral_domain::PermanentManager::Direct,
            patch: serde_json::json!({ "name": name }),
        };
        command(operator(), seq, Some(version), edit)
    };
    for entry in [
        command(operator(), 8200, None, create),
        edit(8201, 1, "earlier"),
    ] {
        let old = serde_json::json!({"service_models":{"command":entry}});
        let entry: crate::raft::Prepared = serde_json::from_value(old).unwrap();
        let outcome = store.raft.client_write(entry).await.unwrap().data.unwrap();
        assert!(matches!(
            outcome,
            Outcome::V1(Applied::Resource(Resource::Permanent(_)))
        ));
    }
    let versions = |view: View| match view {
        View::ServiceVersions(versions) => *versions,
        other => panic!("expected versions, got {other:?}"),
    };
    let query = || Query {
        actor: operator(),
        at: AT,
        kind: QueryKind::ServiceVersions(object),
    };
    let kept = store.read(query()).await.unwrap().unwrap().value;
    assert!(versions(kept).versions.is_empty());
    let before = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&replay, &source);
    set_schema(&replay, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, before);
    store.propose(edit(8202, 2, "later")).await.unwrap();
    let kept = store.read(query()).await.unwrap().unwrap().value;
    let kept = versions(kept).versions;
    assert_eq!((kept.len(), kept[0].spec.name.as_str()), (1, "earlier"));
    store.shutdown().await.unwrap();
}
/// A connection from before SQLite databases had a folder only records the
/// service, also when a later version replays it. A new one gives the folder.
#[tokio::test]
async fn an_earlier_connection_only_records_the_service() {
    use super::project_roles::{
        copy_closed, create_service, keep_only_the_log, seed_project, set_schema,
    };
    use canaveral_domain::{database_object, DatabaseEngine, DatabaseSpec};

    let dir = tempdir().unwrap();
    let path = |name| {
        let parent = dir.path().join(name);
        fs::create_dir(&parent).unwrap();
        parent.join("store.db")
    };
    let (source, replay) = (path("source"), path("replay"));
    let store = create(&source).await;
    bootstrap(&store).await;
    let project = seed_project(&store).await;
    let object = database_object(project, Uuid::from_u128(860));
    let service = create_service(project, 820);
    let Mutation::CreatePermanent { object: app, .. } = &service else {
        unreachable!()
    };
    let service_id = app.id;
    let declared = Mutation::CreateDatabase {
        object,
        spec: DatabaseSpec {
            name: "notes".into(),
            engine: DatabaseEngine::Sqlite,
            server: None,
            file: None,
        },
        launch: None,
    };
    for (seq, create) in [(8200, service), (8201, declared)] {
        let created = store.propose(command(operator(), seq, None, create)).await;
        let created = created.unwrap();
        assert!(
            matches!(created, Outcome::V1(Applied::Resource(_))),
            "{created:?}"
        );
    }
    let marker = store.marker();
    store.shutdown().await.unwrap();
    copy_closed(&source, &replay);

    // The encoding of schema 63, written out.
    let mut entry = serde_json::to_value(command(operator(), 8202, Some(1), Mutation::SignOut))
        .expect("command");
    entry["command"]["mutation"] = serde_json::json!({
        "kind": "bind_database",
        "object": object,
        "serviceId": service_id,
    });
    let entry = serde_json::json!({"service_stop": {"command": entry}});
    let store = SqliteStore::open(&source, marker).await.unwrap();
    let prepared: crate::raft::Prepared = serde_json::from_value(entry.clone()).unwrap();
    assert_eq!(serde_json::to_value(&prepared).unwrap(), entry);
    let written = store.raft.client_write(prepared).await.unwrap();
    let outcome = written.data.unwrap();
    let Outcome::V1(Applied::Resource(Resource::Database(database))) = outcome else {
        panic!("connection was refused: {outcome:?}")
    };
    assert_eq!(database.service_id, Some(service_id));
    assert_eq!((database.spec.file, database.data), (None, None));
    let rows = committed_rows(&store).await;
    store.shutdown().await.unwrap();

    keep_only_the_log(&replay, &source);
    set_schema(&replay, before_gate::SCHEMA_VERSION);
    let store = SqliteStore::open(&replay, marker).await.unwrap();
    store.barrier().await.unwrap();
    assert_eq!(committed_rows(&store).await, rows);
    store.shutdown().await.unwrap();
}
