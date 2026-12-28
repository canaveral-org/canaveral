use super::*;
use canaveral_store::SqliteStore;

const CONTENT: &[u8] = b"not really weights";

/// A publisher on loopback that serves `CONTENT` once `open` says so.
async fn publisher(open: tokio::sync::watch::Receiver<bool>) -> Publisher {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let publisher = Publisher::loopback(listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut open = open.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                if open.wait_for(|open| *open).await.is_err() {
                    return;
                }
                let length = CONTENT.len();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(CONTENT).await;
            });
        }
    });
    publisher
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Arc<SqliteStore>,
    operator: Actor,
    node: NodeActor,
}

impl Fixture {
    async fn new() -> Self {
        let directory = private_scratch();
        let db = directory.path().join("store.sqlite3");
        let (store, operator) = control::tests::fixture(directory.path(), &db).await;
        let node = NodeActor {
            node_id: store.identity().node_id,
            incarnation: 1,
        };
        Self {
            directory,
            store,
            operator,
            node,
        }
    }

    fn link(&self) -> Link<'_> {
        Link::Control {
            store: &self.store,
            signal: None,
            node: self.node,
        }
    }

    fn worker(&self, publisher: Publisher) -> Worker {
        let shelf = Shelf::open(&self.directory.path().join(FOLDER)).unwrap();
        Worker::new(shelf.keeping_free(0), publisher)
    }

    async fn change(&self, mutation: Mutation, version: Option<Version>) -> Applied {
        let Outcome::V1(outcome) = self
            .store
            .propose(Command::V2(CommandV2 {
                actor: self.operator,
                at: now(),
                operation: Some(Operation {
                    id: Uuid::new_v4(),
                    fingerprint: Fingerprint::of(Uuid::new_v4().as_bytes()),
                }),
                if_match: version,
                mutation,
            }))
            .await
            .unwrap();
        assert!(!matches!(outcome, Applied::Rejected(_)), "{outcome:?}");
        outcome
    }

    async fn add(&self, id: Uuid) {
        let spec = ModelSpec {
            repository: "example/tiny".into(),
            revision: "0".repeat(40),
            license: None,
            files: vec![ModelFile {
                path: "tiny.gguf".into(),
                size_bytes: CONTENT.len() as u64,
                sha256: Digest::of(CONTENT).to_string(),
            }],
        };
        let nodes = vec![self.node.node_id];
        let spec = Box::new(spec);
        self.change(Mutation::AddModel { id, spec, nodes }, None)
            .await;
    }

    async fn model(&self, id: Uuid) -> Option<Model> {
        let query = Query {
            actor: self.operator,
            at: now(),
            kind: QueryKind::Get(Subject::Object(Object {
                collection: Collection::Models,
                id,
            })),
        };
        match self.store.read(query).await.unwrap() {
            Ok(Versioned {
                value: View::Resource(Resource::Model(model)),
                ..
            }) => Some(*model),
            Err(ErrorCode::NotFound) => None,
            other => panic!("{other:?}"),
        }
    }

    async fn copy(&self, id: Uuid) -> ModelCopy {
        self.model(id).await.unwrap().copies[0]
    }
}

#[tokio::test]
async fn a_machine_downloads_reports_and_deletes_what_operators_say() {
    let fixture = Fixture::new().await;
    let (open, gate) = tokio::sync::watch::channel(false);
    let mut worker = fixture.worker(publisher(gate).await);
    let link = fixture.link();
    let id = Uuid::from_u128(1);
    fixture.add(id).await;

    worker.round(&link).await.unwrap();
    assert_eq!(
        fixture.copy(id).await.progress,
        ModelProgress::Downloading { received_bytes: 0 }
    );
    open.send_replace(true);
    worker.wait().await;
    worker.round(&link).await.unwrap();
    assert_eq!(fixture.copy(id).await.progress, ModelProgress::Ready);
    let path = worker.shelf.path(id).unwrap().join("tiny.gguf");
    assert_eq!(std::fs::read(&path).unwrap(), CONTENT);

    // Nothing changed, so nothing is written.
    let version = fixture.model(id).await.unwrap().version;
    worker.round(&link).await.unwrap();
    assert_eq!(fixture.model(id).await.unwrap().version, version);

    // A use that starts while an operator removes the model protects it.
    let user = Uuid::from_u128(7);
    let remove = Mutation::RemoveModel { id };
    fixture.change(remove, Some(version)).await;
    worker.shelf.hold(id, user).unwrap().unwrap();
    worker.round(&link).await.unwrap();
    let copy = fixture.copy(id).await;
    assert!(copy.in_use && copy.removing && path.exists());

    worker.shelf.release(id, user).unwrap();
    worker.round(&link).await.unwrap();
    assert_eq!(fixture.model(id).await, None);
    assert!(!path.exists());
    assert!(worker.shelf.list().unwrap().is_empty());
}

#[tokio::test]
async fn a_removal_stops_the_download_and_a_failure_waits_before_the_next_try() {
    let fixture = Fixture::new().await;
    let (_open, gate) = tokio::sync::watch::channel(false);
    let mut worker = fixture.worker(publisher(gate).await);
    let link = fixture.link();
    let (stopped, refused) = (Uuid::from_u128(1), Uuid::from_u128(2));
    fixture.add(stopped).await;
    worker.round(&link).await.unwrap();
    assert!(worker.current.is_some());
    let version = fixture.model(stopped).await.unwrap().version;
    let remove = Mutation::RemoveModel { id: stopped };
    fixture.change(remove, Some(version)).await;
    worker.round(&link).await.unwrap();
    assert!(worker.current.is_none());
    assert_eq!(fixture.model(stopped).await, None);

    fixture.add(refused).await;
    worker.failed(refused, DownloadError::Unreachable);
    worker.round(&link).await.unwrap();
    assert!(worker.current.is_none(), "it waits before the next try");
    assert_eq!(
        fixture.copy(refused).await.progress,
        ModelProgress::Refused {
            reason: ModelRefusal::PublisherUnavailable
        }
    );
    worker.failed.get_mut(&refused).unwrap().until = Instant::now();
    worker.round(&link).await.unwrap();
    assert!(worker.current.is_some());
}

#[tokio::test]
async fn a_machine_sees_all_of_its_models_and_only_those() {
    let fixture = Fixture::new().await;
    for id in 1..=u128::from(PAGE) * 2 + 1 {
        fixture.add(Uuid::from_u128(id)).await;
    }
    let told = fixture.link().told().await.unwrap();
    assert_eq!(told.len(), usize::from(PAGE) * 2 + 1);
    let other = Link::Control {
        store: &fixture.store,
        signal: None,
        node: NodeActor {
            node_id: Uuid::from_u128(99),
            incarnation: 1,
        },
    };
    assert!(other.told().await.unwrap().is_empty());
}

#[test]
fn a_page_of_the_largest_models_fits_in_one_reply() {
    let spec = ModelSpec {
        repository: format!("{}/{}", "o".repeat(96), "n".repeat(96)),
        revision: "0".repeat(40),
        license: Some("\"".repeat(256)),
        files: (0..MAX_MODEL_FILES)
            .map(|index| ModelFile {
                path: format!("{}{index:02}", "p".repeat(254)),
                size_bytes: 1 << 40,
                sha256: "a".repeat(64),
            })
            .collect(),
    };
    let told = Told {
        id: Uuid::max(),
        spec,
        copy: ModelCopy::waiting(Uuid::max()),
    };
    let reply = super::super::Reply::ModelsV1 {
        reply: Reply::Models {
            models: vec![told; PAGE.into()],
            next: Some(Uuid::max()),
        },
    };
    assert!(serde_json::to_vec(&reply).unwrap().len() < REPLY_LIMIT);
    let report = ModelReport::Held {
        progress: ModelProgress::Downloading {
            received_bytes: 1 << 53,
        },
        in_use: false,
    };
    let request = super::super::Request::ModelsV1 {
        request: Request::Report {
            reports: vec![(Uuid::max(), report); MAX_REPORTS],
        },
    };
    assert!(serde_json::to_vec(&request).unwrap().len() < REQUEST_LIMIT);
}

#[test]
fn only_exact_hosts_or_names_under_a_domain_can_be_allowed() {
    let hosts = |hosts: &[&str]| {
        let hosts = hosts.iter().map(|&host| host.into()).collect();
        Downloads::new(Some(hosts), None)
    };
    assert_eq!(Downloads::new(None, None).unwrap().hosts, DOWNLOAD_HOSTS);
    assert!(hosts(&["files.example.com", ".example.com"]).is_ok());
    for host in [
        "",
        ".",
        "com",
        ".com",
        "*.example.com",
        "https://example.com",
        "Example.com",
    ] {
        assert!(hosts(&[host]).is_err(), "{host}");
    }
}
