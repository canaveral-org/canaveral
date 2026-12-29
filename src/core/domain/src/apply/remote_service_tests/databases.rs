//! A database with a server: one command makes its record, volume and
//! service, and the same host work that runs any service runs it.

use super::*;

const GIB: u64 = 1 << 30;

struct Served {
    tx: MemoryTransaction,
    owner: Actor,
    project: ProjectScope,
    database: Object,
    seq: u64,
}

fn capable(tx: &mut MemoryTransaction, actor: NodeActor, disk: u64) {
    let mut node = fixture_node(tx, actor);
    node.cluster.roles.host.insert(HostRole::Volume);
    node.inventory = inventory([8, 8 * GIB, disk, 0], AT);
    node.inventory.features = SERVICE_FEATURES.map(String::from).into();
    node.cluster.budgets = NodeBudgets {
        permanent: amounts([4_000, 4 * GIB, 0, 0]),
        volume_bytes: disk / 2,
        ..NodeBudgets::default()
    };
    put_node(tx, node);
}

fn postgresql(object: Object, name: &str, server: DatabaseServer) -> Mutation {
    Mutation::CreateDatabase {
        object,
        spec: DatabaseSpec {
            name: name.into(),
            engine: DatabaseEngine::Postgresql,
            server: Some(server),
        },
        launch: Some(Box::new(postgresql_launch())),
    }
}

fn small() -> DatabaseServer {
    DatabaseServer {
        size_bytes: GIB,
        ..DatabaseServer::default()
    }
}

fn database_reply(reply: Applied) -> Database {
    let Applied::Resource(Resource::Database(value)) = reply else {
        panic!("expected a database, got {reply:?}");
    };
    *value
}

impl Served {
    /// Two hosts that can run a server. `SECOND` already holds a volume.
    fn hosts() -> Self {
        let (mut tx, _, owner, project) = fixture_with_project();
        for host in [HOST, SECOND] {
            if mutation::cluster_view::node_at(&tx, host).is_err() {
                put_node(&mut tx, node(host, false));
            }
            let mut node = fixture_node(&tx, host);
            node.cluster.roles.host.insert(HostRole::Container);
            node.cluster.tenancy = NodeTenancy::Dedicated {
                organisation_id: project.organisation_id,
            };
            node.cluster.identity.enrolment_public_key = Some(HOST_KEY.into());
            node.cluster.identity.mesh_public_key =
                STANDARD.encode([host.node_id.as_bytes()[15]; 32]);
            node.cluster.identity.endpoints = vec!["wg://192.0.2.7:51820".into()];
            put_node(&mut tx, node);
            capable(&mut tx, host, 40 * GIB);
            attest(&mut tx, host);
        }
        provision_service_volume(
            &mut tx,
            owner,
            volume_object(project, id(1_500)),
            id(1_501),
            1,
        );
        Self {
            tx,
            owner,
            project,
            database: database_object(project, id(1_600)),
            seq: 100,
        }
    }

    fn running() -> Self {
        let mut f = Self::hosts();
        let database = f.database;
        database_reply(f.send(None, postgresql(database, "orders", small())));
        f
    }

    fn by(&mut self, actor: Actor, version: Option<Version>, mutation: Mutation) -> Applied {
        self.seq += 1;
        run(&mut self.tx, command(actor, self.seq, version, mutation))
    }

    fn send(&mut self, version: Option<Version>, mutation: Mutation) -> Applied {
        self.by(self.owner, version, mutation)
    }

    fn read(&self) -> Database {
        let View::Resource(Resource::Database(value)) =
            read_resource(&self.tx, self.owner, self.database).unwrap()
        else {
            panic!("no database");
        };
        *value
    }

    fn phase(&self) -> DatabasePhase {
        self.read().status.unwrap().phase
    }

    fn service(&self) -> Object {
        object(
            self.project,
            PermanentKind::Service,
            self.read().runtime.unwrap().service_id.as_u128(),
        )
    }

    fn volume(&self) -> Object {
        volume_object(self.project, self.database.id)
    }

    fn host(&self) -> NodeActor {
        let node = self.read().runtime.unwrap().node_id;
        *[HOST, SECOND].iter().find(|h| h.node_id == node).unwrap()
    }

    fn set_running(&mut self, running: bool) -> Applied {
        let start = running.then(|| {
            Box::new(DatabaseStart {
                server: small(),
                launch: postgresql_launch(),
            })
        });
        let object = self.database;
        let version = self.read().version;
        self.send(
            Some(version),
            Mutation::SetDatabaseRunning { object, start },
        )
    }

    fn delete(&mut self) -> Applied {
        let object = self.database;
        let version = self.read().version;
        self.send(Some(version), Mutation::DeleteDatabase { object })
    }

    fn can_snapshot(&mut self, host: NodeActor) {
        let mut node = fixture_node(&self.tx, host);
        let feature = VOLUME_SNAPSHOT_FEATURE.to_owned();
        node.inventory.features.insert(feature);
        put_node(&mut self.tx, node);
    }

    fn snapshot_made(&mut self, host: NodeActor, object: Object) {
        let report = VolumeSnapshotReport::Created {
            result: VolumeSnapshotResult {
                taken_at: AT,
                stored_bytes: 4_096,
                shares_data: false,
                paused_milliseconds: Some(5),
                took_seconds: 1,
            },
        };
        let report = Mutation::ReportVolumeSnapshot { object, report };
        assert_eq!(self.by(Actor::Node(host), None, report), Applied::Empty);
    }

    fn copy(&self) -> Option<VolumeCopy> {
        let View::VolumeCopy { copy, .. } = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::VolumeCopy {
                object: self.volume(),
            },
        )
        .unwrap() else {
            panic!("no volume view");
        };
        copy.map(|copy| *copy)
    }

    /// One storage step of the host, from the request to its report.
    fn storage(&mut self, operation: VolumeOperation) -> Applied {
        let (object, copy) = (self.volume(), self.copy().unwrap());
        let host = Actor::Node(copy.node);
        let started = self.by(
            host,
            None,
            Mutation::BeginVolumeOperation {
                object,
                copy_id: copy.id,
                generation: 1,
                epoch: copy.epoch,
                operation,
            },
        );
        let Applied::VolumeDispatch(pending) = started else {
            panic!("{operation:?} did not start: {started:?}");
        };
        let event = match operation {
            VolumeOperation::Provision => VolumeEvent::Provisioned { size_bytes: GIB },
            VolumeOperation::Attach { .. } => VolumeEvent::Attached,
            VolumeOperation::Detach => VolumeEvent::Detached {
                proof_id: pending.proof_id,
            },
            VolumeOperation::Delete => VolumeEvent::Deleted,
            other => panic!("unused step {other:?}"),
        };
        let report = VolumeReport {
            operation_id: pending.operation_id,
            copy_id: copy.id,
            generation: pending.generation,
            epoch: pending.epoch,
            sequence: copy.observed_sequence + 1,
            consumer: pending.consumer,
            event,
        };
        let reply = self.by(host, None, Mutation::ReportVolume { object, report });
        assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
        attest(&mut self.tx, copy.node);
        reply
    }

    fn allocate(&mut self) {
        let object = self.volume();
        let View::VolumeAllocation(Some(plan)) = read_as(
            &self.tx,
            Actor::Node(CONTROL),
            QueryKind::PlanVolume { object },
        )
        .unwrap() else {
            panic!("no allocation");
        };
        let reply = self.by(
            Actor::Node(CONTROL),
            Some(plan.volume_version),
            Mutation::AllocateVolume {
                object,
                copy_id: id(1_700),
                node: plan.node,
                expected_ledger: plan.ledger_revision,
            },
        );
        assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
        self.storage(VolumeOperation::Provision);
    }

    fn report(&mut self, work: PermanentWork, sequence: Version, result: RemoteResult) {
        let progress = RemoteProgress {
            work,
            sequence,
            result,
        };
        let enrolment_key = HOST_KEY.into();
        let reply = remote(
            &mut self.tx,
            CONTROL,
            RemotePlacement::Report {
                progress,
                enrolment_key,
            },
        );
        assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
    }

    /// The host attaches the volume and starts the server.
    fn launch(&mut self) -> PermanentWork {
        let (service, host) = (self.service(), self.host());
        attest(&mut self.tx, host);
        assert_eq!(place_replica(&mut self.tx, service, 0), host);
        let permit = permanent::report_permit(&self.tx, service, 0)
            .unwrap()
            .unwrap();
        let work = PermanentWork {
            object: service,
            replica: 0,
            permit,
        };
        let grant = Mutation::GrantVolumeAttachments { work };
        assert_eq!(self.by(Actor::Node(host), None, grant), Applied::Empty);
        self.storage(VolumeOperation::Attach {
            exposure: VolumeExposure::Path,
        });
        let offered = dispatch(&self.tx, host, None).0.unwrap();
        assert_eq!(offered.work, work);
        // The image was pinned with the database, so no catalogue is asked.
        assert_eq!(
            offered.images[&postgresql_launch().image.key()].platform,
            RegistryPlatform::Arm64
        );
        self.report(work, 1, RemoteResult::Accepted);
        self.report(work, 2, RemoteResult::Started);
        work
    }

    fn release(&mut self, object: Object) {
        let release = RemotePlacement::Release { object, replica: 0 };
        let reply = remote(&mut self.tx, CONTROL, release);
        assert!(!matches!(reply, Applied::Rejected(_)), "{reply:?}");
    }

    /// The host proves the end of the server and lets go of its volume.
    fn leave(&mut self, work: PermanentWork) {
        let (host, service) = (self.host(), work.object);
        self.report(work, 3, RemoteResult::Absent);
        let offer = RemotePlacement::Offer {
            object: service,
            replica: 0,
            generation: 1,
            node: host,
        };
        assert_eq!(remote(&mut self.tx, CONTROL, offer.clone()), Applied::Empty);
        attest(&mut self.tx, host);
        self.storage(VolumeOperation::Detach);
        let _ = remote(&mut self.tx, CONTROL, offer);
        self.release(service);
        if self.read().runtime.unwrap().state != DatabaseState::Running {
            // The next pass ends the stop, or removes the deleted service.
            self.release(service);
        }
        confirm_network_cleanup(&mut self.tx, service, host);
    }

    /// The host passes the health check of the server.
    fn answer(&mut self, work: PermanentWork) {
        let sample = ServiceProbeReport {
            version: 1,
            container: 0,
            sequence: 1,
            passed: true,
        };
        self.report(work, 3, RemoteResult::Probe { sample });
        assert_eq!(self.phase(), DatabasePhase::Running);
    }

    fn remove_host(&mut self) {
        let node = self.host();
        let version = fixture_node(&self.tx, node).version;
        let remove = Mutation::RemoveNode { node, force: true };
        let operator = Actor::Session(verifier(1));
        assert_eq!(self.by(operator, Some(version), remove), Applied::Empty);
    }

    /// The host never comes back, and the cluster shut it out.
    fn lose_host(&mut self) {
        let host = self.host();
        self.remove_host();
        self.seq += 1;
        fence(&mut self.tx, self.seq, host);
        assert!(self.copy().unwrap().stale);
    }

    /// The fence proves the end of a server that can no longer report it.
    fn confirm_server_gone(&mut self, object: Object) {
        let confirm = Mutation::ConfirmPermanentRemoval { object };
        let reply = self.by(Actor::Node(CONTROL), None, confirm);
        assert_eq!(reply, Applied::Empty);
    }

    /// An operator gives up the copy on a lost host.
    fn discard(&mut self) {
        let (object, copy) = (self.volume(), self.copy().unwrap());
        let discard = Mutation::DiscardVolumeCopy {
            object,
            copy_id: copy.id,
            epoch: copy.epoch,
        };
        let operator = Actor::Session(verifier(1));
        assert_eq!(self.by(operator, None, discard), Applied::Empty);
    }
}

#[test]
fn a_created_database_has_a_volume_and_a_pinned_server_on_one_node() {
    let mut f = Served::hosts();
    let object = f.database;
    let created = database_reply(f.send(None, postgresql(object, "orders", small())));
    let runtime = created.runtime.clone().unwrap();
    // `SECOND` already holds a volume, so the emptier node gets this one.
    assert_eq!(runtime.node_id, HOST.node_id);
    assert_eq!(runtime.state, DatabaseState::Running);
    assert_eq!(runtime.service_id, database_service_id(object));
    assert_eq!((created.version, created.status), (1, None));

    let View::Resource(Resource::Volume(volume)) =
        read_resource(&f.tx, f.owner, f.volume()).unwrap()
    else {
        panic!("no volume");
    };
    assert_eq!(volume.spec.size_bytes, GIB);
    assert_eq!(
        volume.spec.placement,
        VolumePlacement::Local {
            node_id: HOST.node_id
        }
    );
    let service = stored(&f.tx, f.service());
    assert_eq!(service.spec.name, "orders-db");
    assert_eq!(service.spec.volume_ids(), BTreeSet::from([object.id]));
    let PermanentConfig::Service(spec) = &service.spec.workload else {
        panic!("not a service");
    };
    assert_eq!(spec.engine, Some(ServiceEngine::Postgresql));
    // The recipe sizes itself by the settings of this database.
    let command = spec.containers[0].command.as_ref().unwrap();
    assert!(command.ends_with(&[(512_u64 << 20).to_string(), GIB.to_string()]));

    let status = f.read().status.unwrap();
    assert_eq!(status.phase, DatabasePhase::Starting);
    assert_eq!(status.address.as_deref(), Some("orders-db.cvl"));
    f.allocate();
    let work = f.launch();
    // It keeps its room at the level that is meant for databases.
    let queue = QueryKind::ProjectWorkQueue(f.project);
    let View::WorkQueue(queue) = read_as(&f.tx, f.owner, queue).unwrap() else {
        panic!("not a work queue");
    };
    let levels: Vec<_> = queue.running.iter().map(|row| row.work.level.id).collect();
    assert_eq!(levels, [canaveral_domain_cluster::CRITICAL]);
    // The process runs, but no health check has passed yet.
    assert_eq!(f.phase(), DatabasePhase::NotReady);
    let sample = |sequence, passed| RemoteResult::Probe {
        sample: ServiceProbeReport {
            version: 1,
            container: 0,
            sequence,
            passed,
        },
    };
    f.report(work, 3, sample(1, true));
    assert_eq!(f.phase(), DatabasePhase::Running);
    assert_eq!(f.read().status.unwrap().reason, None);
}

/// A host on earlier software would run the server as an ordinary service.
#[test]
fn a_database_goes_only_to_a_host_that_can_run_one() {
    let mut f = Served::hosts();
    let object = f.database;
    let earlier = [SERVICE_IMAGE_FEATURE, SERVICE_ENVIRONMENT_FEATURE];
    for host in [HOST, SECOND] {
        report_features(&mut f.tx, host, &earlier);
    }
    assert_eq!(
        f.send(None, postgresql(object, "orders", small())),
        Applied::Rejected(ErrorCode::NoEligibleNode)
    );
    // `SECOND` holds a volume, so it is chosen only for what it can run.
    report_features(&mut f.tx, SECOND, &SERVICE_FEATURES);
    let created = database_reply(f.send(None, postgresql(object, "orders", small())));
    assert_eq!(created.runtime.unwrap().node_id, SECOND.node_id);
}

#[test]
fn a_database_that_fits_nowhere_leaves_nothing_behind() {
    let mut f = Served::hosts();
    let object = f.database;
    let before = f.tx.clone();
    let unfit = [
        // More disk than any node offers, and more memory.
        DatabaseServer {
            size_bytes: 21 * GIB,
            ..small()
        },
        DatabaseServer {
            memory_bytes: 5 * GIB,
            ..small()
        },
        // The control node runs no services.
        DatabaseServer {
            node_id: Some(CONTROL.node_id),
            ..small()
        },
    ];
    for server in unfit {
        assert_eq!(
            f.send(None, postgresql(object, "orders", server)),
            Applied::Rejected(ErrorCode::NoEligibleNode),
            "{server:?}"
        );
    }
    // A pin of another image is no pin of this one.
    let mut other = postgresql_launch();
    for pin in &mut other.images {
        pin.name.repository = "library/other".into();
    }
    let mut foreign = postgresql_launch();
    foreign
        .images
        .retain(|image| image.platform == RegistryPlatform::Amd64);
    let Mutation::CreateDatabase { spec, .. } = postgresql(object, "orders", small()) else {
        unreachable!()
    };
    for launch in [foreign, other] {
        let refused = Mutation::CreateDatabase {
            object,
            spec: spec.clone(),
            launch: Some(Box::new(launch)),
        };
        assert_eq!(
            f.send(None, refused),
            Applied::Rejected(ErrorCode::NoEligibleNode)
        );
    }
    for bad in [
        DatabaseServer {
            size_bytes: GIB + 1,
            ..small()
        },
        DatabaseServer {
            memory_bytes: 64 << 20,
            ..small()
        },
    ] {
        assert_eq!(
            f.send(None, postgresql(object, "orders", bad)),
            Applied::Rejected(ErrorCode::InvalidRequest)
        );
    }
    // Its service would be called `<name>-db`, which must stay a label.
    assert_eq!(
        f.send(None, postgresql(object, &"a".repeat(61), small())),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    assert_eq!(
        f.tx.change_bounds().unwrap(),
        before.change_bounds().unwrap()
    );
    // A node an owner names is used although the other has fewer volumes.
    let chosen = DatabaseServer {
        node_id: Some(SECOND.node_id),
        ..small()
    };
    database_reply(f.send(None, postgresql(object, "orders", chosen)));
    assert_eq!(f.host(), SECOND);
}

#[test]
fn a_stopped_database_keeps_its_data_and_starts_again_on_it() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    let copy = f.copy().unwrap();
    let stopped = database_reply(f.set_running(false));
    assert_eq!(stopped.runtime.unwrap().state, DatabaseState::Stopped);
    assert_eq!(f.phase(), DatabasePhase::Stopping);
    assert_eq!(f.read().status.unwrap().address, None);
    f.leave(work);
    assert_eq!(f.phase(), DatabasePhase::Stopped);
    let kept = f.copy().unwrap();
    assert_eq!((kept.id, kept.node), (copy.id, copy.node));
    assert!(kept.attachment.is_none());
    // Asking twice changes nothing.
    let version = f.read().version;
    assert_eq!(database_reply(f.set_running(false)).version, version);

    let started = database_reply(f.set_running(true)).runtime.unwrap();
    assert_eq!(started.state, DatabaseState::Running);
    assert_eq!(started.service_id, work.object.id);
    let next = f.launch();
    assert_ne!(next, work);
    assert_eq!(f.copy().unwrap().attachment.unwrap().work, next);
    assert_eq!(f.copy().unwrap().id, copy.id);
}

/// Two servers must never share the data, and a start takes the recipe that
/// the asking version of Canaveral knows.
#[test]
fn a_start_during_a_stop_waits_for_the_old_server_and_takes_the_newer_recipe() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    database_reply(f.set_running(false));
    let mut launch = postgresql_launch();
    launch.engine_version = "18.8".into();
    let digest = format!("sha256:{}", "8".repeat(64));
    let ServiceImage::Registry(image) = &mut launch.image else {
        panic!("the database image has no name");
    };
    image.digest.clone_from(&digest);
    for pin in &mut launch.images {
        pin.root.digest.clone_from(&digest);
    }
    let key = launch.image.key();
    let start = Some(Box::new(DatabaseStart {
        server: small(),
        launch,
    }));
    let (object, version) = (f.database, f.read().version);
    let started = database_reply(f.send(
        Some(version),
        Mutation::SetDatabaseRunning { object, start },
    ));
    assert_eq!(started.runtime.unwrap().engine_version, "18.8");
    let service = f.service();
    let generation = stored(&f.tx, service).generation;
    assert!(generation > work.permit.generation);
    // The old server still holds the data.
    assert_eq!(f.copy().unwrap().attachment.unwrap().work, work);
    let host = f.host();
    attest(&mut f.tx, host);
    let offer = RemotePlacement::Offer {
        object: service,
        replica: 0,
        generation,
        node: host,
    };
    assert!(!matches!(
        remote(&mut f.tx, CONTROL, offer),
        Applied::PermanentPermit(_)
    ));
    f.leave(work);
    let images = storage::pinned_images(&f.tx, service, generation).unwrap();
    assert!(images.unwrap().contains_key(&key));
}

const VERIFIER: &str = "SCRAM-SHA-256$4096:c2FsdA==$c3RvcmVk:c2VydmVy";

fn credentials(password: u128, url: u128) -> DatabaseCredentials {
    let new = |fill: u128| NewSecret {
        id: id(fill),
        sealed: service_secrets::sealed(1),
    };
    DatabaseCredentials {
        user: "app".into(),
        database: "app".into(),
        password: new(password),
        url: new(url),
        verifier: VERIFIER.into(),
        launch: postgresql_launch(),
    }
}

impl Served {
    /// A running database, two applications and the key that seals secrets.
    fn with_applications() -> (Self, [Object; 2]) {
        let mut f = Self::running();
        let key_id = service_secrets::KEY;
        let mut register = command(f.owner, 0, None, Mutation::RegisterSecretsKey { key_id });
        (register.actor, register.operation) = (Actor::Internal, None);
        assert_eq!(run(&mut f.tx, register), Applied::Empty);
        let apps = [1_800, 1_801].map(|app| object(f.project, PermanentKind::Service, app));
        for app in apps {
            let mut spec = spec(PermanentKind::Service, 1);
            spec.name = format!("app-{}", app.id.as_u128());
            resource_reply(f.send(None, create(app, spec, PermanentManager::Direct)));
        }
        (f, apps)
    }

    fn connect(&mut self, app: Option<Object>, new: Option<DatabaseCredentials>) -> Applied {
        let version = self.read().version;
        let bind = Mutation::BindDatabase {
            object: self.database,
            service_id: app.map(|app| app.id),
            credentials: new.map(Box::new),
        };
        self.send(Some(version), bind)
    }

    fn containers(&self, service: Object) -> Vec<ServiceContainer> {
        let service = permanent::row(&self.tx, service).ok().unwrap();
        let PermanentConfig::Service(service) = service.spec.workload else {
            panic!("not a service");
        };
        service.containers
    }

    /// Whether every container of `service` reads exactly these secrets.
    fn reads(&self, service: Object, secrets: &[u128]) -> bool {
        self.containers(service).iter().all(|container| {
            let named = container.secrets.iter().map(|secret| secret.id);
            named.eq(secrets.iter().map(|secret| id(*secret)))
        })
    }

    fn secret_name(&self, secret: u128) -> Result<String, ErrorCode> {
        let object = secret_object(self.project, id(secret));
        match read_resource(&self.tx, self.owner, object)? {
            View::Resource(Resource::Secret(secret)) => Ok(secret.name),
            other => panic!("not a secret: {other:?}"),
        }
    }

    /// The exact images that the current settings of `service` start with.
    fn images(&self, service: Object) -> Option<ServiceImages> {
        let generation = permanent::row(&self.tx, service).ok().unwrap().generation;
        storage::pinned_images(&self.tx, service, generation).unwrap()
    }

    fn server_process(&self) -> Vec<String> {
        self.containers(self.service())[0].command.clone().unwrap()
    }
}

#[test]
fn a_connected_application_gets_a_login_that_nobody_else_has() {
    let (mut f, [app, other]) = Served::with_applications();
    let bare = f.server_process();
    let generation = |f: &Served, object| permanent::row(&f.tx, object).ok().unwrap().generation;
    let before = (generation(&f, app), generation(&f, f.service()));
    let bound = database_reply(f.connect(Some(app), Some(credentials(1, 2))));
    let login = bound.login.unwrap();
    assert_eq!(login.secrets(), [id(1), id(2)]);
    assert_eq!(
        (login.user.as_str(), login.database.as_str()),
        ("app", "app")
    );
    assert_eq!(f.secret_name(1).unwrap(), "orders-db-password");
    assert_eq!(f.secret_name(2).unwrap(), "orders-db-url");
    assert!(f.reads(app, &[1, 2]) && f.reads(other, &[]));
    // Both start again: one to read its login, the other to accept it.
    let after = (generation(&f, app), generation(&f, f.service()));
    assert_eq!(after, (before.0 + 1, before.1 + 1));
    // The server gets only what it checks the password against.
    assert!(f.reads(f.service(), &[]));
    assert_eq!(f.server_process(), [&bare[..], &[VERIFIER.into()]].concat());

    // The same connection again makes nothing new.
    let again = database_reply(f.connect(Some(app), Some(credentials(3, 4))));
    assert_eq!(again.login.unwrap().secrets(), [id(1), id(2)]);
    assert_eq!(f.secret_name(3), Err(ErrorCode::NotFound));

    // A server that stops and starts keeps the login.
    for running in [false, true] {
        database_reply(f.set_running(running));
        assert_eq!(f.server_process().last().unwrap(), VERIFIER);
    }

    // The next application gets another password under the same names.
    let bound = database_reply(f.connect(Some(other), Some(credentials(3, 4))));
    assert_eq!(bound.login.unwrap().secrets(), [id(3), id(4)]);
    assert!(f.reads(app, &[]) && f.reads(other, &[3, 4]));
    assert_eq!(f.secret_name(1), Err(ErrorCode::NotFound));
    assert_eq!(f.secret_name(3).unwrap(), "orders-db-password");

    let free = database_reply(f.connect(None, None));
    assert_eq!((free.login, free.service_id), (None, None));
    assert!(f.reads(other, &[]));
    assert_eq!(f.server_process(), bare);
    for gone in [3, 4] {
        assert_eq!(f.secret_name(gone), Err(ErrorCode::NotFound));
    }
    let count = f.tx.get(&RecordKey::SecretCount(f.project)).unwrap();
    assert_eq!(count, None, "the project keeps no secret of the database");
}

#[test]
fn an_application_keeps_its_login_until_it_is_disconnected() {
    let (mut f, [app, other]) = Served::with_applications();
    database_reply(f.connect(Some(app), Some(credentials(1, 2))));
    let edit = |f: &mut Served, app, secrets: &[u128]| {
        let row = permanent::row(&f.tx, app).ok().unwrap();
        let mut desired = row.spec;
        let PermanentConfig::Service(service) = &mut desired.workload else {
            panic!("not a service");
        };
        for container in &mut service.containers {
            container.secrets = secrets
                .iter()
                .map(|secret| SecretRef { id: id(*secret) }.into())
                .collect();
        }
        let edit = Mutation::EditPermanent {
            object: app,
            manager: PermanentManager::Direct,
            patch: serde_json::to_value(&desired).unwrap(),
        };
        f.send(Some(row.version), edit)
    };
    // A caller that does not repeat it, such as a stack file, changes nothing.
    let generation = permanent::row(&f.tx, app).ok().unwrap().generation;
    let edited = resource_reply(edit(&mut f, app, &[]));
    assert_eq!(edited.generation, generation);
    assert!(f.reads(app, &[1, 2]));

    // Its password can only change together with the server's.
    let secret = secret_object(f.project, id(1));
    let changes = [
        Mutation::ReplaceSecret {
            object: secret,
            revision: 2,
            sealed: service_secrets::sealed(2),
        },
        Mutation::DeleteSecret { object: secret },
    ];
    for change in changes {
        assert_eq!(
            f.send(Some(1), change),
            Applied::Rejected(ErrorCode::PermanentManagementConflict)
        );
    }

    // Somebody gave it to a second service: that has to let go first.
    resource_reply(edit(&mut f, other, &[2]));
    assert_eq!(
        f.connect(None, None),
        Applied::Rejected(ErrorCode::SecretInUse)
    );
    resource_reply(edit(&mut f, other, &[]));
    database_reply(f.connect(None, None));
}

/// A connection says nothing about images, so no registry has to answer before
/// the server and the application run again.
#[test]
fn connecting_and_disconnecting_start_the_same_images_again() {
    let (mut f, [app, _]) = Served::with_applications();
    let server = f.service();
    let mut plan = Plan::new(Applied::Empty);
    let generation = permanent::row(&f.tx, app).ok().unwrap().generation;
    let resolved = f.images(server).unwrap();
    storage::pin_images(&mut plan, app, generation, resolved.clone());
    for (key, value) in plan.writes {
        f.tx.put(key, value).unwrap();
    }
    database_reply(f.connect(Some(app), Some(credentials(1, 2))));
    assert_eq!(f.images(app).as_ref(), Some(&resolved));
    assert_eq!(f.images(server).as_ref(), Some(&resolved));
    database_reply(f.connect(None, None));
    assert_eq!(f.images(app).as_ref(), Some(&resolved));
    assert_eq!(f.images(server).as_ref(), Some(&resolved));
}

/// The kept settings of an application do not name a login, which can be gone
/// when it goes back to them. It keeps the one it has then.
#[test]
fn going_back_to_an_earlier_version_keeps_the_login_of_today() {
    let (mut f, [app, _]) = Served::with_applications();
    let rename = |f: &mut Served, name: &str| {
        let row = permanent::row(&f.tx, app).ok().unwrap();
        let edit = Mutation::EditPermanent {
            object: app,
            manager: PermanentManager::Direct,
            patch: serde_json::json!({ "name": name }),
        };
        resource_reply(f.send(Some(row.version), edit));
        row.generation
    };
    let back = |f: &mut Served, generation| {
        let row = permanent::row(&f.tx, app).ok().unwrap();
        let back = Mutation::RollBackService {
            object: app,
            generation,
            manager: PermanentManager::Direct,
        };
        resource_reply(f.send(Some(row.version), back))
    };
    let bare = rename(&mut f, "second");
    database_reply(f.connect(Some(app), Some(credentials(1, 2))));
    let connected = rename(&mut f, "third");
    assert_eq!(back(&mut f, bare).spec.name, "app-1800");
    assert!(f.reads(app, &[1, 2]));

    // Another login by now, and then none.
    database_reply(f.connect(None, None));
    database_reply(f.connect(Some(app), Some(credentials(3, 4))));
    assert_eq!(back(&mut f, connected).spec.name, "second");
    assert!(f.reads(app, &[3, 4]));
    database_reply(f.connect(None, None));
    back(&mut f, connected);
    assert!(f.reads(app, &[]));
}

#[test]
fn a_connection_takes_only_a_complete_login() {
    let (mut f, [app, _]) = Served::with_applications();
    let good = || credentials(1, 2);
    let mut quoted = good();
    quoted.verifier = "SCRAM-SHA-256$4096:a$b:c' superuser".into();
    let mut other = good();
    other.verifier = "md5c3RvcmVk".into();
    let refused = [
        (Some(app), quoted),
        (Some(app), other),
        (Some(app), credentials(1, 1)),
        (None, good()),
    ];
    for (app, login) in refused {
        assert_eq!(
            f.connect(app, Some(login)),
            Applied::Rejected(ErrorCode::InvalidRequest)
        );
    }
    let taken = Mutation::CreateSecret {
        object: secret_object(f.project, id(9)),
        name: "orders-db-url".into(),
        sealed: service_secrets::sealed(1),
    };
    assert!(matches!(f.send(None, taken), Applied::Resource(_)));
    assert_eq!(
        f.connect(Some(app), Some(good())),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    assert_eq!(f.read().service_id, None);
    assert!(f.reads(app, &[]));
}

#[test]
fn a_deleted_database_goes_with_its_server_and_data_once_nothing_uses_it() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    let (object, volume) = (f.database, f.volume());
    let app = super::object(f.project, PermanentKind::Service, 1_800);
    let direct = create(
        app,
        spec(PermanentKind::Service, 1),
        PermanentManager::Direct,
    );
    resource_reply(f.send(None, direct));
    let bind = |service_id| Mutation::BindDatabase {
        object,
        service_id,
        credentials: None,
    };
    database_reply(f.send(Some(1), bind(Some(app.id))));
    assert_eq!(f.delete(), Applied::Rejected(ErrorCode::ParentNotEmpty));
    database_reply(f.send(Some(2), bind(None)));

    let deleting = database_reply(f.delete());
    assert_eq!(deleting.runtime.unwrap().state, DatabaseState::Deleting);
    assert_eq!(f.phase(), DatabasePhase::Deleting);
    for refused in [f.set_running(true), f.set_running(false)] {
        assert_eq!(refused, Applied::Rejected(ErrorCode::PermanentBusy));
    }
    let version = f.read().version;
    assert_eq!(
        f.send(Some(version), bind(Some(app.id))),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    f.leave(work);
    // The host still has to remove the data, so the name stays taken.
    assert_eq!(f.phase(), DatabasePhase::Deleting);
    assert_eq!(
        f.set_running(true),
        Applied::Rejected(ErrorCode::PermanentBusy)
    );
    let version = f.read().version;
    assert_eq!(database_reply(f.delete()).version, version);
    let again = database_object(f.project, id(1_601));
    assert_eq!(
        f.send(None, postgresql(again, "orders", small())),
        Applied::Rejected(ErrorCode::AlreadyExists)
    );
    assert_eq!(f.storage(VolumeOperation::Delete), Applied::Empty);
    for gone in [object, volume] {
        assert_eq!(
            read_resource(&f.tx, f.owner, gone),
            Err(ErrorCode::NotFound)
        );
    }
    database_reply(f.send(None, postgresql(again, "orders", small())));
}

/// The data leaves in a step that nobody asks for again, so a copy of it must
/// not be in the way then.
#[test]
fn a_database_is_deleted_only_when_no_snapshot_of_it_is_being_made() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    let host = f.host();
    f.can_snapshot(host);
    let volume_id = f.volume().id;
    let object = volume_snapshot_object(f.project, id(1_900));
    let take = Mutation::CreateVolumeSnapshot { object, volume_id };
    let Applied::Resource(Resource::VolumeSnapshot(made)) = f.send(None, take) else {
        panic!("no snapshot of a running database");
    };
    assert_eq!(made.state, VolumeSnapshotState::Creating);
    let refused = Applied::Rejected(ErrorCode::VolumeSnapshotInProgress);
    assert_eq!(f.delete(), refused);
    let state = f.read().runtime.unwrap().state;
    assert_eq!(state, DatabaseState::Running);

    f.snapshot_made(host, object);
    database_reply(f.delete());
    // The server may still run, but its data is on the way out.
    let object = volume_snapshot_object(f.project, id(1_901));
    let take = Mutation::CreateVolumeSnapshot { object, volume_id };
    let refused = Applied::Rejected(ErrorCode::VolumeNotReady);
    assert_eq!(f.send(None, take), refused);
    f.leave(work);
    assert_eq!(f.storage(VolumeOperation::Delete), Applied::Empty);
    // The snapshot outlives the database it was made of.
    let object = volume_snapshot_object(f.project, id(1_900));
    assert!(read_resource(&f.tx, f.owner, object).is_ok());
}

/// With a copy, a service of that key could read the files without the
/// password of the database, also long after the database is gone.
#[test]
fn a_key_that_may_not_use_a_database_gets_no_copy_of_its_data() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    let host = f.host();
    f.can_snapshot(host);
    let verifier = verifier(41);
    let project = f.project;
    let key = Mutation::CreateProjectKey {
        project,
        key_id: id(1_950),
        name: "Deploy key".into(),
        actions: vec![KeyAction::PermanentWrite],
        verifier,
    };
    let key_made = f.send(None, key);
    assert!(matches!(key_made, Applied::Resource(_)), "{key_made:?}");
    let key = Actor::ProjectKey(verifier);
    let volume = f.volume();
    let object = volume_snapshot_object(project, id(1_900));
    let take = || Mutation::CreateVolumeSnapshot {
        object,
        volume_id: volume.id,
    };
    let bind = Mutation::BindDatabase {
        object: f.database,
        service_id: None,
        credentials: None,
    };
    let refused = f.by(key, Some(1), bind);
    assert_eq!(refused, Applied::Rejected(ErrorCode::NotFound));
    assert_eq!(f.by(key, None, take()), refused);
    let preview = QueryKind::VolumeSnapshotPreview { object: volume };
    // A schedule makes copies too, and gives up earlier ones.
    let version = |f: &Served| {
        let View::Resource(value) = read_resource(&f.tx, f.owner, volume).unwrap() else {
            panic!("no volume");
        };
        Some(value.version())
    };
    let schedule = |times| Mutation::SetVolumeSnapshotSchedule {
        object: volume,
        times,
    };
    let daily = Some(VolumeSnapshotTimes {
        every_hours: 24,
        keep: 7,
    });
    for times in [daily, None] {
        let now = version(&f);
        assert_eq!(f.by(key, now, schedule(times)), refused);
        let set = f.send(now, schedule(times));
        assert!(matches!(set, Applied::Resource(_)), "{set:?}");
    }
    let hidden = read_as(&f.tx, key, preview.clone());
    assert_eq!(hidden, Err(ErrorCode::NotFound));
    assert!(read_as(&f.tx, f.owner, preview).is_ok());

    let Applied::Resource(Resource::VolumeSnapshot(made)) = f.send(None, take()) else {
        panic!("the owner may");
    };
    assert!(made.volume.database);
    // A snapshot from before databases had servers holds none.
    let earlier = serde_json::json!({"id": volume.id, "name": "data"});
    let earlier: VolumeSnapshotSource = serde_json::from_value(earlier).unwrap();
    assert!(!earlier.database);
    f.snapshot_made(host, object);
    let restore = |number| Mutation::CreateVolume {
        object: volume_object(project, id(number)),
        spec: VolumeSpec {
            name: format!("copy-{number}"),
            size_bytes: GIB,
            placement: VolumePlacement::Scheduled,
        },
        manager: PermanentManager::Direct,
        snapshot_id: Some(object.id),
    };
    assert_eq!(f.by(key, None, restore(1_910)), refused);
    database_reply(f.delete());
    f.leave(work);
    assert_eq!(f.storage(VolumeOperation::Delete), Applied::Empty);
    // The snapshot still knows what it holds.
    assert_eq!(f.by(key, None, restore(1_911)), refused);
    let restored = f.send(None, restore(1_912));
    assert!(matches!(restored, Applied::Resource(_)), "{restored:?}");
}

/// The volume of a database refuses a direct delete, so whichever step is
/// last has to finish the deletion.
#[test]
fn a_deletion_ends_without_the_node_once_its_copy_is_given_up() {
    let give_up: [fn(&mut Served, PermanentWork); 3] = [
        // Only the data was left when the node was lost.
        |f, work| {
            database_reply(f.delete());
            f.leave(work);
            f.lose_host();
            f.discard();
        },
        // The server leaves first, and then the copy.
        |f, work| {
            f.lose_host();
            database_reply(f.delete());
            f.confirm_server_gone(work.object);
            assert_eq!(f.phase(), DatabasePhase::Deleting);
            f.discard();
        },
        // The copy leaves first, and then the server.
        |f, work| {
            f.lose_host();
            f.discard();
            assert_ne!(f.phase(), DatabasePhase::Running);
            database_reply(f.delete());
            f.confirm_server_gone(work.object);
        },
    ];
    for (case, give_up) in give_up.into_iter().enumerate() {
        let mut f = Served::running();
        f.allocate();
        let work = f.launch();
        give_up(&mut f, work);
        for gone in [f.database, f.volume(), work.object] {
            assert_eq!(
                read_resource(&f.tx, f.owner, gone),
                Err(ErrorCode::NotFound),
                "case {case}: {gone:?}"
            );
        }
        // The name is free again.
        let again = database_object(f.project, id(1_601));
        database_reply(f.send(None, postgresql(again, "orders", small())));
    }
}

#[test]
fn a_running_database_says_that_its_node_is_out_of_reach() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    f.answer(work);
    let status = |f: &Served| {
        let status = f.read().status.unwrap();
        (status.phase, status.reason)
    };
    let later = maintenance::clock(&f.tx).unwrap().at + 5;
    maintenance::advance(&mut f.tx, later).unwrap();
    assert_eq!(
        status(&f),
        (DatabasePhase::NotReady, Some("volume_not_ready".into()))
    );
    let host = f.host();
    attest(&mut f.tx, host);
    assert_eq!(status(&f), (DatabasePhase::Running, None));
    // In contact, but it has said nothing about the server for a minute.
    maintenance::advance(&mut f.tx, later + 60).unwrap();
    attest(&mut f.tx, host);
    assert_eq!(
        status(&f),
        (DatabasePhase::NotReady, Some("execution_unreported".into()))
    );
    let lost = (DatabasePhase::NotReady, Some("volume_not_ready".into()));
    f.remove_host();
    assert_eq!(status(&f), lost);
    f.discard();
    // The machine was installed again under its old ID: it is in contact, but
    // it has no data.
    let mut empty = fixture_node(&f.tx, host);
    empty.cluster.state = NodeState::Active;
    empty.cluster.incarnation += 1;
    put_node(&mut f.tx, empty);
    let next = NodeActor {
        incarnation: host.incarnation + 1,
        ..host
    };
    attest(&mut f.tx, next);
    assert_eq!(status(&f), lost);
    assert_eq!(f.read().status.unwrap().address, None);
}

#[test]
fn a_database_says_how_full_its_disk_is_also_after_a_stop() {
    let mut f = Served::running();
    f.allocate();
    let work = f.launch();
    assert_eq!(f.read().status.unwrap().disk, None);
    let measure = |f: &mut Served, available_bytes| {
        let (object, copy) = (f.volume(), f.copy().unwrap());
        let report = Mutation::ReportVolumeUsage {
            object,
            copy_id: copy.id,
            epoch: copy.epoch,
            usage: VolumeUsage {
                total_bytes: 1000,
                used_bytes: 1000 - available_bytes,
                available_bytes,
            },
        };
        assert_eq!(f.by(Actor::Node(copy.node), None, report), Applied::Empty);
    };
    for (available_bytes, nearly_full) in [(100, false), (99, true)] {
        measure(&mut f, available_bytes);
        let expected = DatabaseDisk {
            used_bytes: 1000 - available_bytes,
            available_bytes,
            nearly_full,
        };
        assert_eq!(f.read().status.unwrap().disk, Some(expected));
    }
    f.set_running(false);
    f.leave(work);
    let stopped = f.read().status.unwrap();
    assert_eq!(stopped.phase, DatabasePhase::Stopped);
    assert!(stopped.disk.unwrap().nearly_full);
}

#[test]
fn a_database_that_never_ran_is_deleted_without_a_host() {
    let mut f = Served::running();
    let (object, service) = (f.database, f.service());
    database_reply(f.delete());
    let release = RemotePlacement::Release {
        object: service,
        replica: 0,
    };
    let _ = remote(&mut f.tx, CONTROL, release);
    assert_eq!(
        read_resource(&f.tx, f.owner, object),
        Err(ErrorCode::NotFound)
    );
}

#[test]
fn the_server_and_data_of_a_database_change_only_through_it() {
    let mut f = Served::running();
    let (service, volume) = (f.service(), f.volume());
    let current = stored(&f.tx, service);
    let conflict = Applied::Rejected(ErrorCode::PermanentManagementConflict);
    let edit = Mutation::EditPermanent {
        object: service,
        manager: PermanentManager::Direct,
        patch: serde_json::json!({"name": "mine"}),
    };
    let back = Mutation::RollBackService {
        object: service,
        generation: 1,
        manager: PermanentManager::Direct,
    };
    let grow = Mutation::GrowVolume {
        object: volume,
        size_bytes: 2 * GIB,
    };
    let relocate = Mutation::StartVolumeMove {
        object: volume,
        id: id(1_801),
        copy_id: id(1_802),
        node_id: SECOND.node_id,
        keep_seconds: 60,
    };
    let preview = QueryKind::VolumeMovePreview {
        object: volume,
        node_id: SECOND.node_id,
    };
    let View::VolumeMovePreview(preview) = read_as(&f.tx, f.owner, preview).unwrap() else {
        panic!("no preview");
    };
    assert_eq!(preview.block, Some(VolumeMoveBlock::PlacementUnsupported));
    let bind = Mutation::BindDatabase {
        object: f.database,
        service_id: Some(service.id),
        credentials: None,
    };
    for (version, mutation) in [
        (current.version, edit),
        (current.version, back),
        (
            current.version,
            Mutation::DeletePermanent { object: service },
        ),
        (1, grow),
        (1, relocate),
        (1, Mutation::DeleteVolume { object: volume }),
        (1, bind),
    ] {
        assert_eq!(
            f.send(Some(version), mutation.clone()),
            conflict,
            "{mutation:?}"
        );
    }
    // Nor may another service open the data, or pose as a server.
    let app = object(f.project, PermanentKind::Service, 1_800);
    let mut reader = spec(PermanentKind::Service, 1);
    let PermanentConfig::Service(member) = &mut reader.workload else {
        unreachable!()
    };
    member.replicas = 1;
    member.containers[0].volumes.push(ServiceVolumeRef {
        id: volume.id,
        destination: Some("/data".into()),
    });
    assert_eq!(
        f.send(None, create(app, reader, PermanentManager::Direct)),
        conflict
    );
    let mut posing = current.spec.clone();
    posing.name = "posing".into();
    assert_eq!(
        f.send(None, create(app, posing, PermanentManager::Direct)),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    assert_eq!(stored(&f.tx, service), current);
}

#[test]
fn a_database_that_was_only_declared_gets_its_server_on_the_first_start() {
    let mut f = Served::hosts();
    let object = f.database;
    let declared = |object, engine| Mutation::CreateDatabase {
        object,
        spec: DatabaseSpec {
            name: format!("declared-{}", object.id.as_u128()),
            engine,
            server: None,
        },
        launch: None,
    };
    database_reply(f.send(None, declared(object, DatabaseEngine::Postgresql)));
    assert_eq!(f.phase(), DatabasePhase::Declared);
    assert_eq!(database_reply(f.set_running(false)).version, 1);
    let started = database_reply(f.set_running(true));
    assert_eq!(started.spec.server, Some(small()));
    assert_eq!(f.host(), HOST);
    f.allocate();
    f.launch();

    // SQLite has no server, and its record leaves at once.
    f.database = database_object(f.project, id(1_602));
    let sqlite = f.database;
    let mut sized = declared(sqlite, DatabaseEngine::Sqlite);
    if let Mutation::CreateDatabase { spec, .. } = &mut sized {
        spec.server = Some(small());
    }
    assert_eq!(
        f.send(None, sized),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    database_reply(f.send(None, declared(sqlite, DatabaseEngine::Sqlite)));
    assert_eq!(
        f.set_running(true),
        Applied::Rejected(ErrorCode::InvalidRequest)
    );
    assert_eq!(f.delete(), Applied::Empty);
    assert_eq!(
        read_resource(&f.tx, f.owner, sqlite),
        Err(ErrorCode::NotFound)
    );
}
