use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts the reads made for a caller. The server's own are left out, and with
/// them the lookup of a lease key.
struct Reads {
    store: Arc<MemoryStore>,
    count: AtomicUsize,
}

impl Store for Reads {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.store.ephemeral_clock_available().await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.store.propose(command).await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        if query.actor != Actor::Internal {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
        self.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

fn unknown(n: usize) -> Auth {
    if n.is_multiple_of(2) {
        Auth::bearer(&credential(CredentialKind::Session))
    } else {
        Auth::key(&credential(CredentialKind::ProjectKey))
    }
}

fn path(name: &str, f: &Fixture) -> String {
    let (_, template, _) = operations()
        .find(|(_, _, operation)| operation["operationId"] == name)
        .unwrap();
    route_case(template, name, "member", f).path
}

#[tokio::test]
async fn unknown_credentials_are_limited_and_known_ones_are_not() {
    let f = Fixture::build().await;
    let store = Arc::new(Reads {
        store: Arc::clone(&f.s),
        count: AtomicUsize::new(0),
    });
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    let me = |auth: Auth| {
        let server = &server;
        async move { server.send(Method::GET, "/me", &auth, None, None).await }
    };
    me(f.auth("member").clone()).await.assert_status(200);
    let project = f.project_path();
    let key = || server.send(Method::GET, &project, f.auth("project_key"), None, None);
    let with_key = key().await.status;
    assert!(matches!(with_key, 200 | 403 | 404), "{with_key}");

    // More than the burst passes, because some comes back in the meantime.
    let mut refused = 0;
    loop {
        store.count.store(0, Ordering::SeqCst);
        let reply = me(unknown(refused)).await;
        if reply.status == 429 {
            assert_eq!(reply.headers["retry-after"], "1");
            reply.code(ErrorCode::RateLimited);
            assert_eq!(
                store.count.load(Ordering::SeqCst),
                0,
                "a limited request read"
            );
            break;
        }
        reply.code(ErrorCode::Unauthenticated);
        refused += 1;
        assert!(refused < 5000, "unknown credentials are not limited");
    }
    assert!(refused >= 200, "limited after {refused}");

    // The same address, over its limit: who is signed in works on.
    for _ in 0..300 {
        me(f.auth("member").clone()).await.assert_status(200);
        assert_eq!(key().await.status, with_key);
        let limited = me(unknown(0)).await.status;
        assert!(matches!(limited, 401 | 429), "{limited}");
    }
    // So does who signs in only now.
    let session = server
        .send(
            Method::PUT,
            &format!("/auth/sessions/{}", Uuid::new_v4()),
            &Auth::default(),
            Some(login_body(f.operator_account, PASSWORD)),
            None,
        )
        .await;
    session.assert_status(201);
    let signed_in = Auth::bearer(session.json()["token"].as_str().unwrap());
    let mut refused = 0;
    while me(unknown(refused)).await.status != 429 {
        refused += 1;
        assert!(refused < 5000, "unknown credentials are not limited");
    }
    me(signed_in).await.assert_status(200);

    // Every other way in shares the limit, and answers as its contract says.
    let watch = watch_path("project", &f);
    let lease = path("getCapabilities", &f);
    let claim = path("issueLeaseKey", &f);
    let connect = path("connectService", &f);
    let hidden = path("getNodeDefaults", &f);
    let mut limited = [0; 4];
    for n in 0..200 {
        let key = Auth(Some(format!(
            "LeaseKey {}",
            credential(CredentialKind::LeaseKey)
        )));
        let body = Some(json!({"generation": 1}));
        for (count, (reply, otherwise)) in limited.iter_mut().zip([
            (
                server.send(Method::GET, &lease, &key, None, None).await,
                404,
            ),
            (
                // This server's clock never moves, which a claim that is not
                // limited finds first.
                server
                    .send(Method::PUT, &claim, &unknown(n), body, None)
                    .await,
                ErrorCode::EphemeralClockUnavailable.status(),
            ),
            (server.watch_request(&watch, &unknown(n), None).await, 101),
            (server.connect_request(&connect, &unknown(n)).await, 401),
        ]) {
            assert!(
                reply.status == 429 || reply.status == otherwise,
                "{} instead of {otherwise}",
                reply.status
            );
            if reply.status == 429 {
                reply.code(ErrorCode::RateLimited);
                // Other limits ask for a minute.
                assert_eq!(reply.headers["retry-after"], "1");
                *count += 1;
            }
        }
        server
            .send(Method::GET, &hidden, &unknown(n), None, None)
            .await
            .code(ErrorCode::NotFound);
    }
    assert!(limited.iter().all(|count| *count > 0), "{limited:?}");

    // One that was not seen before gets in as soon as something came back.
    let deadline = Instant::now() + Duration::from_secs(5);
    while me(f.auth("operator").clone()).await.status != 200 {
        assert!(Instant::now() < deadline, "the limit does not end");
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    server.stop().await;
}

#[tokio::test]
async fn a_request_without_a_credential_reads_nothing() {
    let f = Fixture::build().await;
    let store = Arc::new(Reads {
        store: Arc::clone(&f.s),
        count: AtomicUsize::new(0),
    });
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    for (method, template, operation) in operations() {
        let name = operation["operationId"].as_str().unwrap();
        // Sign-in and setup take their credential from the body and have their
        // own limit. The change stream refuses after its handshake.
        if matches!(name, "signIn" | "redeemSetup" | "watchResources") {
            continue;
        }
        let template = template.replace("{capabilityOperation}", "files.list");
        let case = route_case(&template, name, "unauthenticated", &f);
        let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap();
        let reply = server
            .send(
                method,
                &case.path,
                f.auth("unauthenticated"),
                case.body,
                Some(1),
            )
            .await;
        assert!(
            matches!(reply.status, 401 | 404),
            "{name}: {}",
            reply.status
        );
        let reads = store.count.swap(0, Ordering::SeqCst);
        assert_eq!(reads, 0, "{name} read for a caller without a credential");
    }
    server.stop().await;
}
