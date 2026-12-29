//! A SQLite database: a connection gives one service a folder on a volume,
//! and the same host work that runs any service with a volume runs it.

use super::*;
use crate::{DatabaseData, DatabaseFile, DatabaseMount};

fn sqlite(object: Object, name: &str, file: Option<DatabaseFile>) -> Mutation {
    Mutation::CreateDatabase {
        object,
        spec: DatabaseSpec {
            name: name.into(),
            engine: DatabaseEngine::Sqlite,
            server: None,
            file,
        },
        launch: None,
    }
}

fn at(path: Option<&str>, container: Option<&str>) -> DatabaseMount {
    DatabaseMount {
        path: path.map(Into::into),
        container: container.map(Into::into),
        file: DatabaseFile::default(),
    }
}

/// Every container that has a volume of `service`, with the path.
fn folders(value: &PermanentResource) -> Vec<(String, Uuid, Option<String>)> {
    let PermanentConfig::Service(service) = &value.spec.workload else {
        panic!("not a service");
    };
    service
        .containers
        .iter()
        .flat_map(|member| {
            let folder = |volume: &ServiceVolumeRef| {
                (member.name.clone(), volume.id, volume.destination.clone())
            };
            member.volumes.iter().map(folder)
        })
        .collect()
}

impl Served {
    fn sqlite() -> Self {
        let mut f = Self::hosts();
        let database = f.database;
        let created = database_reply(f.send(None, sqlite(database, "notes", None)));
        assert_eq!((created.data, created.runtime), (None, None));
        assert_eq!(f.phase(), DatabasePhase::Declared);
        f
    }

    fn app(&mut self, number: u128, replicas: u16) -> Object {
        let app = object(self.project, PermanentKind::Service, number);
        let mut desired = spec(PermanentKind::Service, 1);
        let PermanentConfig::Service(service) = &mut desired.workload else {
            unreachable!()
        };
        service.replicas = replicas;
        desired.name = format!("app-{number}");
        resource_reply(self.send(None, create(app, desired, PermanentManager::Direct)));
        let resolved = remote(
            &mut self.tx,
            CONTROL,
            RemotePlacement::ResolveImages {
                failure: None,
                object: app,
                generation: 1,
                images: Some(images()),
            },
        );
        resource_reply(resolved);
        app
    }

    fn connect(&mut self, app: Option<Object>, mount: Option<DatabaseMount>) -> Applied {
        let object = self.database;
        let version = self.read().version;
        let bind = Mutation::BindDatabase {
            object,
            service_id: app.map(|app| app.id),
            mount,
        };
        self.send(Some(version), bind)
    }

    /// Runs the current generation of `app`, with its folder when it has one.
    fn run_app(&mut self, app: Object) -> PermanentWork {
        for host in [HOST, SECOND] {
            attest(&mut self.tx, host);
        }
        let node = reserve_replica(&mut self.tx, app, 0);
        let offer = RemotePlacement::Offer {
            object: app,
            replica: 0,
            generation: stored(&self.tx, app).generation,
            node,
        };
        let Applied::PermanentPermit(permit) = remote(&mut self.tx, CONTROL, offer) else {
            panic!("no permit");
        };
        let work = PermanentWork {
            object: app,
            replica: 0,
            permit,
        };
        if !stored(&self.tx, app).spec.volume_ids().is_empty() {
            let grant = Mutation::GrantVolumeAttachments { work };
            assert_eq!(self.by(Actor::Node(node), None, grant), Applied::Empty);
            self.storage(VolumeOperation::Attach {
                exposure: VolumeExposure::Path,
            });
        }
        self.report(work, 1, RemoteResult::Accepted);
        self.report(work, 2, RemoteResult::Started);
        work
    }

    /// The host proves the end of a copy and lets go of the folder it had.
    fn end_app(&mut self, work: PermanentWork) {
        let held = self
            .copy()
            .and_then(|copy| copy.attachment)
            .is_some_and(|attachment| attachment.work == work);
        self.report(work, 3, RemoteResult::Absent);
        let offer = RemotePlacement::Offer {
            object: work.object,
            replica: 0,
            generation: work.permit.generation,
            node: work.node(),
        };
        let _ = remote(&mut self.tx, CONTROL, offer.clone());
        attest(&mut self.tx, work.node());
        if held {
            self.storage(VolumeOperation::Detach);
            let _ = remote(&mut self.tx, CONTROL, offer);
        }
        self.release(work.object);
        confirm_network_cleanup(&mut self.tx, work.object, work.node());
    }

    fn place_data(&mut self) {
        self.allocate();
        assert_eq!(self.phase(), DatabasePhase::Ready);
    }

    fn app_edit(&mut self, app: Object, patch: serde_json::Value) -> Applied {
        let version = stored(&self.tx, app).version;
        let edit = Mutation::EditPermanent {
            object: app,
            manager: PermanentManager::Direct,
            patch,
        };
        self.send(Some(version), edit)
    }
}

#[test]
fn a_connection_gives_a_running_service_the_folder_where_it_runs() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    let before = f.run_app(app);
    let volume_id = f.database.id;
    let mount = at(Some("/files"), Some("worker"));
    let connected = database_reply(f.connect(Some(app), Some(mount.clone())));
    assert_eq!(connected.service_id, Some(app.id));
    assert_eq!(connected.spec.file, Some(DatabaseFile::default()));
    assert_eq!(
        connected.data,
        Some(DatabaseData {
            node_id: before.node().node_id,
            deleting: false
        })
    );
    let value = stored(&f.tx, app);
    let path = Some("/files".to_string());
    assert_eq!(
        folders(&value),
        [("worker".into(), volume_id, path.clone())]
    );
    assert_eq!((value.generation, value.drift), (2, None));
    // The same version of the application starts again, without a registry.
    assert_eq!(
        storage::pinned_images(&f.tx, app, 2).unwrap(),
        Some(images())
    );
    let status = f.read().status.unwrap();
    assert_eq!((status.phase, status.path), (DatabasePhase::Starting, path));

    // Asking again changes nothing, also without naming the folder.
    for again in [mount, at(None, None)] {
        let same = database_reply(f.connect(Some(app), Some(again)));
        assert_eq!(same.version, connected.version);
        assert_eq!(stored(&f.tx, app), value);
    }

    f.place_data();
    assert_eq!(f.copy().unwrap().node, before.node());
    f.end_app(before);
    let work = f.run_app(app);
    assert_eq!(work.permit.generation, 2);
    assert_eq!(f.copy().unwrap().attachment.unwrap().work, work);

    // The folder moves within the service, and the data stays the same.
    let copy = f.copy().unwrap().id;
    database_reply(f.connect(Some(app), Some(at(Some("/data"), Some("web")))));
    assert_eq!(
        folders(&stored(&f.tx, app)),
        [("web".into(), volume_id, Some("/data".into()))]
    );
    f.end_app(work);
    f.run_app(app);
    assert_eq!(f.copy().unwrap().id, copy);
}

#[test]
fn a_database_has_one_running_copy_of_one_service() {
    let mut f = Served::sqlite();
    let many = f.app(1_800, 2);
    let before = f.tx.change_bounds().unwrap();
    let busy = Applied::Rejected(ErrorCode::VolumeWriterBusy);
    assert_eq!(f.connect(Some(many), Some(at(None, None))), busy);
    assert_eq!(f.tx.change_bounds().unwrap(), before);
    assert_eq!(folders(&stored(&f.tx, many)), []);

    let app = f.app(1_801, 1);
    database_reply(f.connect(Some(app), Some(at(None, None))));
    assert_eq!(f.read().status.unwrap().path.as_deref(), Some("/data"));
    let more = serde_json::json!({"workload": {"config": {"replicas": 2}}});
    assert_eq!(f.app_edit(app, more), busy);

    // The next service gets the data only when the first one let go of it.
    f.place_data();
    let work = f.run_app(app);
    let next = f.app(1_802, 1);
    let data = f.read().data;
    database_reply(f.connect(Some(next), Some(at(Some("/db"), None))));
    assert_eq!(folders(&stored(&f.tx, app)), []);
    assert_eq!(folders(&stored(&f.tx, next)).len(), 1);
    assert_eq!(f.read().data, data);
    for host in [HOST, SECOND] {
        attest(&mut f.tx, host);
    }
    assert!(matches!(
        placement(&f.tx, next, 0),
        View::ServicePlacement {
            decision: PlacementDecision::Blocked {
                reason: ErrorCode::VolumeWriterBusy,
                ..
            },
            ..
        }
    ));
    f.end_app(work);
    let work = f.run_app(next);
    assert_eq!(f.copy().unwrap().attachment.unwrap().work, work);
}

#[test]
fn a_new_version_of_the_application_keeps_its_database() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    database_reply(f.connect(Some(app), Some(at(None, None))));
    f.place_data();
    let old = f.run_app(app);
    let copy = f.copy().unwrap().id;
    let edited = |f: &Served, edit: fn(&mut Vec<ServiceContainer>)| {
        let PermanentConfig::Service(mut service) = stored(&f.tx, app).spec.workload else {
            unreachable!()
        };
        edit(&mut service.containers);
        serde_json::json!({"workload": {"config": {"containers": service.containers}}})
    };
    let newer = edited(&f, |members| members[0].args = Some(vec!["v2".into()]));
    assert_eq!(resource_reply(f.app_edit(app, newer)).generation, 3);
    resource_reply(remote(
        &mut f.tx,
        CONTROL,
        RemotePlacement::ResolveImages {
            failure: None,
            object: app,
            generation: 3,
            images: Some(images()),
        },
    ));
    f.end_app(old);
    f.run_app(app);
    assert_eq!(f.copy().unwrap().id, copy);

    // An edit neither drops the folder nor takes one of another database.
    let conflict = Applied::Rejected(ErrorCode::PermanentManagementConflict);
    let dropped = edited(&f, |members| members[0].volumes.clear());
    assert_eq!(f.app_edit(app, dropped), conflict);
    let other = f.app(1_801, 1);
    let taken = edited(&f, |_| ());
    assert_eq!(f.app_edit(other, taken), conflict);
    for (version, direct) in [
        (1, Mutation::DeleteVolume { object: f.volume() }),
        (
            1,
            Mutation::GrowVolume {
                object: f.volume(),
                size_bytes: 2 * GIB,
            },
        ),
        (
            1,
            Mutation::EditVolume {
                object: f.volume(),
                name: Some("mine".into()),
                size_bytes: None,
                manager: PermanentManager::Direct,
            },
        ),
    ] {
        let version = f.copy().map_or(version, |_| f.volume_version());
        assert_eq!(f.send(Some(version), direct), conflict);
    }

    // The version before the new one has the folder too. The first does not.
    let version = stored(&f.tx, app).version;
    let back = |generation| Mutation::RollBackService {
        object: app,
        generation,
        manager: PermanentManager::Direct,
    };
    assert_eq!(f.send(Some(version), back(1)), conflict);
    resource_reply(f.send(Some(version), back(2)));
    let service = stored(&f.tx, app);
    assert_eq!(folders(&service).len(), 1);
    let PermanentConfig::Service(service) = service.spec.workload else {
        unreachable!()
    };
    assert_eq!(service.containers[0].args, None);
}

#[test]
fn a_database_is_deleted_only_once_its_snapshot_is_made() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    let nested = at(Some("/srv/notes"), None);
    database_reply(f.connect(Some(app), Some(nested)));
    assert_eq!(
        folders(&stored(&f.tx, app))[0].2.as_deref(),
        Some("/srv/notes")
    );
    f.place_data();
    let work = f.run_app(app);
    database_reply(f.connect(None, None));
    f.end_app(work);
    let host = f.host();
    f.can_snapshot(host);
    let object = volume_snapshot_object(f.project, id(1_900));
    let volume_id = f.volume().id;
    let take = Mutation::CreateVolumeSnapshot { object, volume_id };
    let made = f.send(None, take);
    assert!(
        matches!(made, Applied::Resource(Resource::VolumeSnapshot(_))),
        "{made:?}"
    );
    let refused = Applied::Rejected(ErrorCode::VolumeSnapshotInProgress);
    assert_eq!(f.delete(), refused);
    assert!(!f.read().data.unwrap().deleting);
    f.snapshot_made(host, object);
    assert!(database_reply(f.delete()).data.unwrap().deleting);
}

impl Served {
    fn volume_version(&self) -> Version {
        let View::Resource(volume) = read_resource(&self.tx, self.owner, self.volume()).unwrap()
        else {
            panic!("no volume");
        };
        volume.version()
    }
}

#[test]
fn a_database_is_deleted_with_its_data_once_no_service_has_it() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    database_reply(f.connect(Some(app), Some(at(None, None))));
    f.place_data();
    let work = f.run_app(app);
    assert_eq!(f.delete(), Applied::Rejected(ErrorCode::ParentNotEmpty));

    let copy = f.copy().unwrap().id;
    let free = database_reply(f.connect(None, None));
    assert_eq!(free.service_id, None);
    assert!(free.data.is_some());
    assert_eq!(folders(&stored(&f.tx, app)), []);
    assert_eq!(f.read().status.unwrap().path, None);
    // The old copy may still write.
    assert_eq!(f.delete(), Applied::Rejected(ErrorCode::VolumeWriterBusy));
    f.end_app(work);
    // The data outlives the connection.
    database_reply(f.connect(Some(app), Some(at(None, None))));
    let work = f.run_app(app);
    assert_eq!(f.copy().unwrap().id, copy);
    database_reply(f.connect(None, None));
    f.end_app(work);

    let deleting = database_reply(f.delete());
    assert!(deleting.data.unwrap().deleting);
    assert_eq!(f.phase(), DatabasePhase::Deleting);
    let version = deleting.version;
    assert_eq!(database_reply(f.delete()).version, version);
    assert_eq!(
        f.connect(Some(app), Some(at(None, None))),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    let again = database_object(f.project, id(1_601));
    let recreate = sqlite(again, "notes", None);
    assert_eq!(
        f.send(None, recreate.clone()),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    assert_eq!(f.storage(VolumeOperation::Delete), Applied::Empty);
    for gone in [f.database, f.volume()] {
        assert_eq!(
            read_resource(&f.tx, f.owner, gone),
            Err(ErrorCode::NotFound)
        );
    }
    database_reply(f.send(None, recreate));
}

#[test]
fn a_database_leaves_without_a_node_when_none_has_its_data() {
    // No node made the folder yet.
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    database_reply(f.connect(Some(app), Some(at(None, None))));
    database_reply(f.connect(None, None));
    assert_eq!(f.delete(), Applied::Empty);

    // The node was lost, and an operator gives up its copy.
    let mut lost = Served::sqlite();
    let app = lost.app(1_800, 1);
    database_reply(lost.connect(Some(app), Some(at(None, None))));
    lost.place_data();
    let node = lost.copy().unwrap().node;
    let version = fixture_node(&lost.tx, node).version;
    let remove = Mutation::RemoveNode { node, force: true };
    let operator = Actor::Session(verifier(1));
    assert_eq!(lost.by(operator, Some(version), remove), Applied::Empty);
    lost.seq += 1;
    fence(&mut lost.tx, lost.seq, node);
    let status = lost.read().status.unwrap();
    assert_eq!(status.phase, DatabasePhase::NotReady);
    assert_eq!(status.reason.as_deref(), Some("host_removed"));
    database_reply(lost.connect(None, None));
    database_reply(lost.delete());
    lost.discard();

    for f in [f, lost] {
        for gone in [f.database, f.volume()] {
            assert_eq!(
                read_resource(&f.tx, f.owner, gone),
                Err(ErrorCode::NotFound)
            );
        }
    }
}

#[test]
fn a_folder_goes_where_the_other_volumes_of_the_service_are() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    let mut mounted = stored(&f.tx, app).spec;
    let PermanentConfig::Service(service) = &mut mounted.workload else {
        unreachable!()
    };
    // `SECOND` has this volume, and would not be the first choice.
    service.containers[0].volumes.push(ServiceVolumeRef {
        id: id(1_500),
        destination: Some("/data".into()),
    });
    let patch = serde_json::json!({"workload": {"config": {"containers": service.containers}}});
    resource_reply(f.app_edit(app, patch));
    assert_eq!(
        f.connect(Some(app), Some(at(None, None))),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    let connected = database_reply(f.connect(Some(app), Some(at(Some("/db"), None))));
    assert_eq!(connected.data.unwrap().node_id, SECOND.node_id);

    // Data on the other node cannot join this service.
    f.database = database_object(f.project, id(1_602));
    let database = f.database;
    database_reply(f.send(None, sqlite(database, "elsewhere", None)));
    let other = f.app(1_801, 1);
    let elsewhere = database_reply(f.connect(Some(other), Some(at(None, None))));
    assert_eq!(elsewhere.data.unwrap().node_id, HOST.node_id);
    let before = f.tx.change_bounds().unwrap();
    assert_eq!(
        f.connect(Some(app), Some(at(Some("/more"), None))),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    assert_eq!(f.tx.change_bounds().unwrap(), before);
}

#[test]
fn a_connection_refuses_what_it_cannot_carry_out() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    let invalid = Applied::Rejected(ErrorCode::InvalidRequest);
    for (path, container) in [
        (Some("data"), None),
        (Some("/var"), None),
        (Some("/run/notes"), None),
        (None, Some("absent")),
    ] {
        assert_eq!(f.connect(Some(app), Some(at(path, container))), invalid);
    }
    let tiny = DatabaseFile { size_bytes: 4096 };
    let small_room = DatabaseMount {
        file: tiny,
        ..at(None, None)
    };
    assert_eq!(f.connect(Some(app), Some(small_room)), invalid);
    let large = DatabaseFile {
        size_bytes: 30 * GIB,
    };
    let large_room = DatabaseMount {
        file: large,
        ..at(None, None)
    };
    assert_eq!(
        f.connect(Some(app), Some(large_room)),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    assert_eq!(f.read().version, 1);

    let next = database_object(f.project, id(1_603));
    assert_eq!(f.send(None, sqlite(next, "tiny", Some(tiny))), invalid);
    // The settings and the folder of a file mean nothing to a server.
    let mut served = postgresql(next, "orders", small());
    if let Mutation::CreateDatabase { spec, .. } = &mut served {
        spec.file = Some(DatabaseFile::default());
    }
    assert_eq!(f.send(None, served), invalid);
    database_reply(f.send(None, postgresql(next, "orders", small())));
    f.database = next;
    for mount in [at(Some("/data"), None), at(None, Some("web"))] {
        assert_eq!(f.connect(Some(app), Some(mount)), invalid);
    }
    database_reply(f.connect(Some(app), Some(at(None, None))));
    assert_eq!(folders(&stored(&f.tx, app)), []);
}

/// An entry of earlier software keeps its meaning, and the connection it
/// recorded becomes a real one when somebody connects again.
#[test]
fn a_recorded_connection_gets_its_folder_when_it_is_made_again() {
    let mut f = Served::sqlite();
    let app = f.app(1_800, 1);
    let recorded = database_reply(f.connect(Some(app), None));
    assert_eq!((recorded.service_id, recorded.data), (Some(app.id), None));
    assert_eq!(recorded.spec.file, None);
    assert_eq!(f.phase(), DatabasePhase::Declared);
    assert_eq!(stored(&f.tx, app).generation, 1);

    let connected = database_reply(f.connect(Some(app), Some(at(None, None))));
    assert_eq!(connected.version, recorded.version + 1);
    assert!(connected.data.is_some());
    assert_eq!(folders(&stored(&f.tx, app)).len(), 1);
    // The service counts one database, however often it was connected.
    database_reply(f.connect(None, None));
    let version = stored(&f.tx, app).version;
    let gone = f.send(Some(version), Mutation::DeletePermanent { object: app });
    assert_eq!(resource_reply(gone).state, PermanentState::Deleting);
}
