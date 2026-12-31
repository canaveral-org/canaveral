use super::*;
use canaverald::{MembershipRefusal, control_membership::ServicesAtRisk};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Counts the proposals. A durable store writes each one to its log and
/// copies it to every control node, also when apply then refuses it.
pub(super) struct Counted {
    store: Arc<MemoryStore>,
    proposals: AtomicUsize,
}

impl Counted {
    pub(super) fn new(store: &Arc<MemoryStore>) -> Arc<Self> {
        Arc::new(Self {
            store: Arc::clone(store),
            proposals: AtomicUsize::new(0),
        })
    }

    /// The proposals since the last call.
    pub(super) fn take(&self) -> usize {
        self.proposals.swap(0, Ordering::SeqCst)
    }
}

impl Store for Counted {
    async fn ephemeral_clock_available(&self) -> StorageResult<bool> {
        self.store.ephemeral_clock_available().await
    }

    async fn propose(&self, command: Command) -> StorageResult<Outcome> {
        self.proposals.fetch_add(1, Ordering::SeqCst);
        self.store.propose(command).await
    }

    async fn read(&self, query: Query) -> ReadResult<Versioned<View>> {
        self.store.read(query).await
    }

    async fn changes(&self, scope: Scope, cursor: Cursor) -> ReadResult<Batch> {
        self.store.changes(scope, cursor).await
    }
}

const EARLIER_VERSION: u128 = 0xc011;
const NO_ADDRESS: u128 = 0xc012;

/// The refusal that the fixture gives to these two changes of the control nodes.
pub(super) fn held_back(operation: Uuid) -> Option<MembershipRefusal> {
    let machine = "Example machine".to_owned();
    let services = match operation.as_u128() {
        EARLIER_VERSION => ServicesAtRisk::EarlierVersion(machine),
        NO_ADDRESS => ServicesAtRisk::NoAddress(machine),
        _ => return None,
    };
    Some(MembershipRefusal {
        services: Some(services),
        ..ErrorCode::ParentNotEmpty.into()
    })
}

#[tokio::test]
async fn a_change_held_back_by_services_names_the_machine_and_the_way_out() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    for (operation, way_out) in [
        (EARLIER_VERSION, "Update it before"),
        (NO_ADDRESS, "--enrolment-address"),
    ] {
        let revision = json!({"term":1,"index":0,"leader":id(1)});
        // `send` accepts no explanation, and here it is the point.
        let reply = server
            .request(
                Method::PUT,
                "/installation/control-membership",
                f.auth("operator"),
            )
            .header("Operation-Id", Uuid::from_u128(operation).to_string())
            .json(&json!({"action":"apply","expectedRevision":revision}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 409);
        let problem: Value = reply.json().await.unwrap();
        assert_eq!(problem["code"], ErrorCode::ParentNotEmpty.code());
        let detail = problem["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("Example machine"), "{problem}");
        assert!(detail.contains(way_out), "{problem}");
    }
}

#[tokio::test]
async fn a_refused_change_never_reaches_the_log() {
    let f = Fixture::build().await;
    let store = Counted::new(&f.s);
    let server = Server::start_with(
        Arc::clone(&store),
        ListenConfig {
            bind: ([127, 0, 0, 1], 0).into(),
            ..ListenConfig::default()
        },
    )
    .await;
    // A lease key is only issued while the clock runs. It ticks past the count,
    // and the server must see it move after its own first look at it.
    let server = capability_routes::keep_clock(server, Arc::clone(&f.s)).await;
    let installation = "/installation";
    let seen = server
        .send(Method::GET, installation, f.auth("operator"), None, None)
        .await;
    seen.assert_status(200);
    capability_routes::advance_clock(&*f.s).await;
    store.take();
    let mut written = Vec::new();
    let mut accepted_or_failed = Vec::new();
    let mut refused = 0;
    for (method, template, operation) in operations() {
        let name = operation["operationId"].as_str().unwrap();
        // Both take their credential from the body, and are checked below.
        // A capability call never proposes and takes no other credential
        // than a lease key.
        if method == "get" || matches!(name, "signIn" | "redeemSetup" | "invokeCapability") {
            continue;
        }
        let accepted = operation["x-authorization"][0]["actors"]
            .as_array()
            .unwrap();
        for actor in [
            "unauthenticated",
            "revoked_session",
            "member",
            "key_lacking_action",
            "foreign_organisation_owner",
            "foreign_project_key",
        ] {
            if accepted.iter().any(|entry| entry == actor) {
                continue;
            }
            let mut case = route_case(template, name, actor, &f);
            if name == "issueLeaseKey" {
                case.body = Some(json!({"generation": 1}));
            }
            if name.ends_with("RecoveryKey") {
                let mut body = json!({"publicKey": "A".repeat(43)});
                if name == "rotateRecoveryKey" {
                    body["nonce"] = json!(id(3));
                    body["signature"] = json!("A".repeat(86));
                }
                case.body = Some(body);
            }
            let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap();
            let send = || {
                let (auth, body) = (f.auth(actor), case.body.clone());
                server.send(method.clone(), &case.path, auth, body, Some(1))
            };
            let mut reply = send().await;
            // The clock runs once the server has seen it advance.
            for _ in 0..100 {
                if name != "issueLeaseKey" || reply.status != 503 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                reply = send().await;
            }
            if !matches!(reply.status, 401 | 403 | 404) {
                accepted_or_failed.push(format!("{name} answered {actor} with {}", reply.status));
            }
            refused += 1;
            if store.take() != 0 {
                written.push(format!("{name} by {actor}"));
            }
        }
    }
    assert!(accepted_or_failed.is_empty(), "{accepted_or_failed:#?}");
    assert!(refused > 200, "only {refused} refusals were checked");
    assert!(written.is_empty(), "reached the log: {written:#?}");

    let session = format!("/auth/sessions/{}", Uuid::new_v4());
    let unknown = setup_body(&credential(CredentialKind::Setup));
    for (path, body) in [
        (
            session.as_str(),
            login_body(f.operator_account, "not the password"),
        ),
        ("/auth/setup", unknown),
    ] {
        server
            .send(
                Method::PUT,
                path,
                f.auth("unauthenticated"),
                Some(body),
                None,
            )
            .await
            .code(ErrorCode::InvalidCredentials);
    }
    let accept = json!({"token": credential(CredentialKind::Setup)});
    server
        .send(
            Method::PUT,
            "/auth/setup",
            f.auth("member"),
            Some(accept),
            None,
        )
        .await
        .code(ErrorCode::InvalidCredentials);
    assert_eq!(store.proposals.load(Ordering::SeqCst), 0);

    // An accepted change is one proposal, and its retry is none.
    let body = json!({"displayName": "Another name"});
    let operation = Uuid::new_v4();
    for _ in 0..2 {
        server
            .send_id(
                Method::PATCH,
                "/me",
                f.auth("member"),
                Some(body.clone()),
                Some(1),
                operation,
            )
            .await
            .assert_status(200);
        assert_eq!(store.proposals.load(Ordering::SeqCst), 1);
    }
    server.stop().await;
}
