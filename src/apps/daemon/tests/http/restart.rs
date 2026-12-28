use super::*;
use std::{collections::VecDeque, sync::Mutex};

/// What goes wrong with one proposal.
enum Fault {
    Nothing,
    /// Someone renames the service just before it.
    Renamed(&'static str),
    /// It is made, but the answer is lost.
    AnswerLost,
    /// The answer is lost, and it is made only after the next lookup of an
    /// operation.
    Late,
    /// It is not made.
    Unreachable,
    /// The daemon gets no further.
    Halted,
}

/// A store with a queue of faults, one for each proposal, and none after that.
struct Faulty {
    store: Arc<MemoryStore>,
    owner: Actor,
    service: Object,
    faults: Mutex<VecDeque<Fault>>,
    late: Mutex<Option<Command>>,
}

impl Store for Faulty {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.store.ephemeral_clock_available().await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        let fault = self.faults.lock().unwrap().pop_front();
        match fault {
            None | Some(Fault::Nothing) => {}
            Some(Fault::Renamed(name)) => {
                let current = read(&self.store, self.owner, self.service).await.version;
                let rename = Mutation::EditPermanent {
                    object: self.service,
                    patch: json!({"name": name}),
                    manager: PermanentManager::Direct,
                };
                proposal(&self.store, self.owner, rename, Some(current), time()).await;
            }
            Some(Fault::AnswerLost) => {
                self.store.propose(command).await?;
                return Err(StoreError::Unavailable);
            }
            Some(Fault::Late) => {
                *self.late.lock().unwrap() = Some(command);
                return Err(StoreError::Unavailable);
            }
            Some(Fault::Unreachable) => return Err(StoreError::Unavailable),
            Some(Fault::Halted) => std::future::pending().await,
        }
        self.store.propose(command).await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        let lookup = matches!(
            query.kind,
            QueryKind::Replay(_) | QueryKind::ReplayWithRoom { .. }
        );
        let view = self.store.read(query).await;
        if lookup {
            let late = self.late.lock().unwrap().take();
            if let Some(command) = late {
                self.store.propose(command).await?;
            }
        }
        view
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

async fn read(store: &MemoryStore, actor: Actor, service: Object) -> Box<PermanentResource> {
    let query = Query {
        actor,
        at: time(),
        kind: QueryKind::Get(Subject::Object(service)),
    };
    match store.read(query).await.unwrap().unwrap().value {
        View::Resource(Resource::Permanent(service)) => service,
        _ => panic!("no service"),
    }
}

struct Restarts {
    f: Fixture,
    service: Object,
    path: String,
}

impl Restarts {
    async fn new() -> Self {
        let mut f = Fixture::build().await;
        seed_permanent_matrix(&mut f, PermanentKind::Service).await;
        let service = Object {
            collection: Collection::Permanent {
                project: f.project,
                resource_kind: PermanentKind::Service,
            },
            id: id(995),
        };
        let path = format!("{}/services/{}/restart", f.project_path(), id(995));
        Self { f, service, path }
    }

    fn owner(&self) -> Actor {
        session_actor(self.f.auth("project_admin"))
    }

    async fn serve(&self, faults: impl IntoIterator<Item = Fault>) -> Server {
        let store = Faulty {
            store: Arc::clone(&self.f.s),
            owner: self.owner(),
            service: self.service,
            faults: Mutex::new(faults.into_iter().collect()),
            late: Mutex::new(None),
        };
        let config = ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        };
        Server::start_with(Arc::new(store), config).await
    }

    async fn restart(&self, server: &Server, actor: &str, operation: Uuid) -> Reply {
        let auth = self.f.auth(actor);
        server
            .send_id(Method::POST, &self.path, auth, None, None, operation)
            .await
    }

    async fn now(&self) -> Box<PermanentResource> {
        read(&self.f.s, self.owner(), self.service).await
    }

    async fn change(&self, mutation: Mutation) {
        let version = self.now().await.version;
        proposal(&self.f.s, self.owner(), mutation, Some(version), time()).await;
    }
}

#[tokio::test]
async fn a_restart_replaces_every_copy_and_keeps_the_settings() {
    let test = Restarts::new().await;
    let server = test.serve([]).await;
    let mut before = test.now().await;
    for actor in ["project_admin", "permanent_key"] {
        let operation = Uuid::new_v4();
        let reply = test.restart(&server, actor, operation).await;
        reply.assert_status(200);
        let after = test.now().await;
        // Copies of another generation are other copies.
        assert_eq!(after.generation, before.generation + 1, "{actor}");
        assert_eq!(after.spec, before.spec);
        assert_eq!((after.managed_by, after.drift), (before.managed_by, None));
        assert_eq!(reply.json(), json!({"version": after.version}));
        // The same request again is the same restart.
        let again = test.restart(&server, actor, operation).await;
        again.assert_status(200);
        assert_eq!(again.json(), reply.json());
        assert_eq!(test.now().await, after);
        before = after;
    }
    server.stop().await;
}

#[tokio::test]
async fn a_restart_ends_with_a_running_service_whatever_happens_in_between() {
    let test = Restarts::new().await;
    let server = test
        .serve([
            Fault::Renamed("one"),
            Fault::AnswerLost,
            Fault::Renamed("two"),
            Fault::Unreachable,
            Fault::AnswerLost,
        ])
        .await;
    let before = test.now().await;
    let reply = test.restart(&server, "project_admin", Uuid::new_v4()).await;
    reply.assert_status(200);
    let after = test.now().await;
    assert!(!after.spec.stopped());
    assert_eq!(after.spec.name, "two");
    assert!(after.generation > before.generation);
    assert_eq!(reply.json()["version"], after.version);
    server.stop().await;
}

#[tokio::test]
async fn an_edit_that_is_made_late_is_not_taken_for_one_of_someone_else() {
    let test = Restarts::new().await;
    let server = test.serve([Fault::Late, Fault::Late]).await;
    let before = test.now().await;
    let reply = test.restart(&server, "project_admin", Uuid::new_v4()).await;
    reply.assert_status(200);
    let after = test.now().await;
    assert!(!after.spec.stopped());
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!(reply.json(), json!({"version": after.version}));
    server.stop().await;
}

#[tokio::test]
async fn a_service_is_not_stopped_without_room_to_start_it_again() {
    // One for the stop and sixteen for a start that meets changes.
    const ROOM: u16 = 17;
    let test = Restarts::new().await;
    let server = test.serve([]).await;
    let command = |if_match| CommandV2 {
        actor: test.owner(),
        at: time(),
        operation: Some(Operation {
            id: Uuid::new_v4(),
            fingerprint: Fingerprint::of(b"room"),
        }),
        if_match,
        mutation: Mutation::EditPermanent {
            object: test.service,
            patch: json!({"name": "web"}),
            manager: PermanentManager::Direct,
        },
    };
    let spend = async || {
        let version = test.now().await.version;
        let command = Command::V2(command(Some(version)));
        let Outcome::V1(applied) = test.f.s.propose(command).await.unwrap();
        applied
    };
    let room = async |receipts| {
        let command = Box::new(command(None));
        let query = Query {
            actor: test.owner(),
            at: time(),
            kind: QueryKind::ReplayWithRoom { command, receipts },
        };
        test.f.s.read(query).await.unwrap()
    };
    while room(ROOM + 3).await.is_ok() {
        spend().await;
    }
    // Enough for two restarts, which use two each. The third finds too little,
    // also when all three come at once.
    let operations = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let [one, two, three] =
        operations.map(|operation| test.restart(&server, "project_admin", operation));
    let (one, two, three) = tokio::join!(one, two, three);
    let (done, refused): (Vec<_>, Vec<_>) = operations
        .into_iter()
        .zip([one, two, three])
        .partition(|(_, reply)| reply.status == 200);
    assert_eq!((done.len(), refused.len()), (2, 1));
    for (_, reply) in refused {
        reply.code(ErrorCode::ReceiptQuotaExceeded);
    }
    assert!(!test.now().await.spec.stopped());
    let (operation, done) = &done[0];
    let before = test.now().await;
    test.restart(&server, "project_admin", Uuid::new_v4())
        .await
        .code(ErrorCode::ReceiptQuotaExceeded);
    assert_eq!(test.now().await, before);
    // What was done is still answered.
    let again = test.restart(&server, "project_admin", *operation).await;
    again.assert_status(200);
    assert_eq!(again.json(), done.json());
    // The refusals took nothing, and the count is that of the store.
    let refused = Applied::Rejected(ErrorCode::ReceiptQuotaExceeded);
    for _ in 0..ROOM - 2 {
        assert!(matches!(spend().await, Applied::Resource(_)));
    }
    assert_eq!(spend().await, refused);
    server.stop().await;
}

#[tokio::test]
async fn the_same_request_finishes_a_restart_that_was_cut_off() {
    let test = Restarts::new().await;
    let operation = Uuid::new_v4();
    // The stop is made and the start is not.
    let halted = test
        .serve([Fault::Renamed("web"), Fault::Nothing, Fault::Halted])
        .await;
    {
        let cut = test.restart(&halted, "project_admin", operation);
        let stopped = async {
            while !test.now().await.spec.stopped() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = cut => panic!("the restart was not cut off"),
            () = stopped => {}
        }
    }
    let server = test.serve([]).await;
    // Another restart finds a stopped service.
    test.restart(&server, "project_admin", Uuid::new_v4())
        .await
        .code(ErrorCode::PermanentBusy);
    assert!(test.now().await.spec.stopped());
    test.restart(&server, "project_admin", operation)
        .await
        .assert_status(200);
    assert!(!test.now().await.spec.stopped());
    server.stop().await;
}

#[tokio::test]
async fn a_service_that_does_not_run_is_not_restarted() {
    let test = Restarts::new().await;
    let server = test.serve([]).await;
    let refused = async || {
        let before = test.now().await;
        test.restart(&server, "project_admin", Uuid::new_v4())
            .await
            .code(ErrorCode::PermanentBusy);
        assert_eq!(test.now().await, before);
    };
    test.change(Mutation::EditPermanent {
        object: test.service,
        patch: json!({"workload": {"config": {"stopped": true}}}),
        manager: PermanentManager::Direct,
    })
    .await;
    refused().await;
    test.change(Mutation::DeletePermanent {
        object: test.service,
    })
    .await;
    refused().await;
    server.stop().await;
}

#[tokio::test]
async fn a_restart_is_no_change_to_what_a_stack_manages() {
    let test = Restarts::new().await;
    let server = test.serve([]).await;
    let manager = PermanentManager::Stack { id: id(996) };
    test.change(Mutation::ManagePermanent {
        object: test.service,
        manager,
    })
    .await;
    let before = test.now().await;
    // Only an admin may write as a stack. A key is not told more.
    test.restart(&server, "permanent_key", Uuid::new_v4())
        .await
        .code(ErrorCode::NotFound);
    assert_eq!(test.now().await, before);
    test.restart(&server, "project_admin", Uuid::new_v4())
        .await
        .assert_status(200);
    let after = test.now().await;
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!((after.managed_by, after.drift), (manager, None));
    server.stop().await;
}
