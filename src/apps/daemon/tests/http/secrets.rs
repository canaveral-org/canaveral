//! Project secrets over HTTP. The daemon's own custody is tested beside it;
//! this fixture seals under one fixed key, so these tests see what the API
//! lets reach the key and what it answers.

use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use canaverald::{Sealing, SecretCustody, SecretIntent};
use std::sync::atomic::{AtomicUsize, Ordering};

const KEY: SecretsKeyId = SecretsKeyId([9; 32]);

/// How often this thread's server asked for a value to be sealed, and the
/// values, which are synthetic.
#[derive(Default)]
pub(super) struct FixtureCustody(AtomicUsize, std::sync::Mutex<Vec<String>>);

impl SecretCustody for FixtureCustody {
    fn seal<'a>(&'a self, intent: SecretIntent<'a>) -> Sealing<'a> {
        self.0.fetch_add(1, Ordering::Relaxed);
        if let Ok(value) = std::str::from_utf8(intent.value) {
            self.1.lock().unwrap().push(value.to_owned());
        }
        let mut bytes = vec![0; SealedSecret::HEADER_BYTES + SealedSecret::TAG_BYTES];
        bytes.resize(bytes.len() + SECRET_PADDING_BYTES, 0);
        bytes[0] = SealedSecret::FORMAT;
        bytes[1..=SealedSecret::KEY_ID_BYTES].copy_from_slice(&KEY.0);
        // Real sealing differs on every call too.
        bytes[SealedSecret::KEY_ID_BYTES + 1..][..16].copy_from_slice(Uuid::new_v4().as_bytes());
        let tag = Fingerprint::of(
            &serde_json::to_vec(&(
                intent.secret_id,
                intent.operation_id,
                intent.revision,
                intent.name,
                intent.value,
            ))
            .unwrap(),
        );
        Box::pin(std::future::ready(Ok((
            SealedSecret::new(bytes).unwrap(),
            Fingerprint::from_keyed_tag(tag.bytes()),
        ))))
    }
}

pub(super) async fn register_key(f: &Fixture) {
    let command = CommandV2 {
        actor: Actor::Internal,
        at: time(),
        operation: None,
        if_match: None,
        mutation: Mutation::RegisterSecretsKey { key_id: KEY },
    };
    assert_eq!(
        f.s.propose(Command::V2(command)).await.unwrap(),
        Applied::Empty.into()
    );
}

pub(super) fn body(name: &str) -> Value {
    json!({"name": name, "valueBase64": STANDARD.encode("synthetic value")})
}

/// The keys the matrix compares, and secrets for the reads and changes.
pub(super) async fn seed_matrix(f: &mut Fixture, create: bool) {
    register_key(f).await;
    let owner = session_actor(f.auth("project_admin"));
    for (name, number, actions) in [
        ("secret_key", 990, vec![KeyAction::SecretWrite]),
        (
            "secret_use_key",
            991,
            vec![
                KeyAction::ProjectRead,
                KeyAction::EphemeralUse,
                KeyAction::PermanentWrite,
                KeyAction::SecretUse,
            ],
        ),
    ] {
        let token = key(&f.s, owner, f.project, number, actions).await;
        f.auth.insert(name, Auth::key(&token));
    }
    if create {
        return;
    }
    let server = f.serve().await;
    for number in 995..=998 {
        server
            .send(
                Method::PUT,
                &format!("{}/secrets/{}", f.project_path(), id(number)),
                f.auth("project_admin"),
                Some(body(&format!("seeded-{number}"))),
                None,
            )
            .await
            .assert_status(201);
    }
    server.stop().await;
}

/// Every form this codebase could write `value` in.
fn forms(value: &str) -> Vec<Vec<u8>> {
    let bytes = value.as_bytes();
    let decimal = serde_json::to_string(bytes).unwrap();
    vec![
        bytes.to_vec(),
        STANDARD.encode(bytes).into_bytes(),
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            .into_bytes(),
        decimal.trim_matches(['[', ']']).as_bytes().to_vec(),
    ]
}

fn assert_absent(what: &str, bytes: &[u8], values: &[String]) {
    for needle in values.iter().flat_map(|value| forms(value)) {
        assert!(
            !bytes.windows(needle.len()).any(|window| window == needle),
            "{what} repeats a secret value"
        );
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_secret_value_goes_in_once_and_never_comes_back() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _logs = tracing::subscriber::set_default(subscriber);
    // With one subscriber alone, a log line that another test's thread reaches
    // first is off for this thread too.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());

    let f = Fixture::build().await;
    register_key(&f).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let base = format!("{}/secrets", f.project_path());
    let path = format!("{base}/{}", id(6000));
    let values = [Uuid::new_v4(), Uuid::new_v4()].map(|value| value.simple().to_string());
    let put = |value: &str| json!({"name": "token", "valueBase64": STANDARD.encode(value)});
    let patch = |value: &str| json!({"valueBase64": STANDARD.encode(value)});
    let mut replies = Vec::new();

    let first = || {
        server.send_id(
            Method::PUT,
            &path,
            owner,
            Some(put(&values[0])),
            None,
            id(6001),
        )
    };
    let created = first().await;
    created.assert_status(201);
    assert_eq!(created.headers["etag"], "\"1\"");
    assert_eq!(
        created.json(),
        json!({"id": id(6000), "project": f.project, "name": "token", "version": 1})
    );
    // The same request again gets the same answer, although it seals to
    // other bytes. The same operation with another value is refused.
    let again = first().await;
    assert_eq!(again.bytes, created.bytes);
    let other = server
        .send_id(
            Method::PUT,
            &path,
            owner,
            Some(put(&values[1])),
            None,
            id(6001),
        )
        .await;
    other.code(ErrorCode::OperationConflict);
    replies.extend([created, again, other]);

    let missing = server
        .send(Method::PATCH, &path, owner, Some(patch(&values[1])), None)
        .await;
    missing.code(ErrorCode::PreconditionRequired);
    let replaced = server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(patch(&values[1])),
            Some(1),
        )
        .await;
    replaced.assert_status(200);
    assert_eq!(replaced.headers["etag"], "\"2\"");
    let stale = server
        .send(
            Method::PATCH,
            &path,
            owner,
            Some(patch(&values[0])),
            Some(1),
        )
        .await;
    stale.code(ErrorCode::VersionConflict);
    replies.extend([missing, replaced, stale]);

    // Refusals say what is wrong, not what was sent.
    let refused = ErrorCode::InvalidRequest;
    let unpadded = STANDARD.encode(&values[0]).trim_end_matches('=').to_owned();
    for (body, code) in [
        (
            json!({"name": "other", "valueBase64": values[0].clone() + "!"}),
            refused,
        ),
        (json!({"name": "other", "valueBase64": unpadded}), refused),
        (json!({"name": "other", "valueBase64": ""}), refused),
        (
            json!({"name": "other", "valueBase64": [values[0]]}),
            refused,
        ),
        (json!({"name": "other", "value": values[0]}), refused),
        (
            json!({"name": values[0].clone() + "_", "valueBase64": "YQ=="}),
            refused,
        ),
        (
            json!({"name": "other", "valueBase64": STANDARD.encode(values[0].repeat(1025))}),
            ErrorCode::PayloadTooLarge,
        ),
        (
            json!({"name": "other", "valueBase64": STANDARD.encode(values[0].repeat(2048))}),
            ErrorCode::PayloadTooLarge,
        ),
    ] {
        let path = format!("{base}/{}", id(6002));
        let reply = server
            .send(Method::PUT, &path, owner, Some(body), None)
            .await;
        reply.code(code);
        replies.push(reply);
    }
    // The longest value fits, base64 and all.
    let longest = server
        .send(
            Method::PUT,
            &format!("{base}/{}", id(6003)),
            owner,
            Some(
                json!({"name": "longest", "valueBase64": STANDARD.encode(values[0].repeat(1024))}),
            ),
            None,
        )
        .await;
    longest.assert_status(201);
    replies.push(longest);

    for path in [&base, &path] {
        replies.push(server.send(Method::GET, path, owner, None, None).await);
    }
    for reply in &replies {
        assert_absent("a response", &reply.bytes, &values);
        assert_absent(
            "a header",
            format!("{:?}", reply.headers).as_bytes(),
            &values,
        );
    }
    server.stop().await;
    let logs = logs.0.lock().unwrap();
    assert!(!logs.is_empty());
    assert_absent("the log", &logs, &values);
}

async fn bind() -> BoundListener {
    let config = ListenConfig {
        bind: ([127, 0, 0, 1], 0).into(),
        ..ListenConfig::default()
    };
    BoundListener::bind(config).await.unwrap()
}

/// A server that seals with `custody`, which the test keeps in view.
async fn serve_with(f: &Fixture, custody: Arc<FixtureCustody>) -> Server {
    let mut diagnostics = Server::fixture_diagnostics::<_, false>(
        f.s.as_ref(),
        Arc::new(hostname_cases::TxtFixture::default()),
    )
    .await;
    diagnostics.secrets = Some(custody);
    Server::launch(bind().await, f.s.clone(), Some(diagnostics))
}

#[tokio::test]
async fn only_a_caller_who_may_write_secrets_reaches_the_key() {
    let mut f = Fixture::build().await;
    seed_matrix(&mut f, true).await;
    let custody = Arc::new(FixtureCustody::default());
    let server = serve_with(&f, custody.clone()).await;
    let base = format!("{}/secrets", f.project_path());
    let path = format!("{base}/{}", id(6000));
    for actor in ["member", "viewer", "secret_use_key", "foreign_project_key"] {
        for (method, version) in [(Method::PUT, None), (Method::PATCH, Some(1))] {
            let body = if version.is_none() {
                body("token")
            } else {
                json!({"valueBase64": "YQ=="})
            };
            let reply = server
                .send(method, &path, f.auth(actor), Some(body), version)
                .await;
            assert!(
                matches!(reply.status, 403 | 404),
                "{actor}: {}",
                reply.status
            );
        }
    }
    assert_eq!(custody.0.load(Ordering::Relaxed), 0);
    let writer = f.auth("secret_key");
    server
        .send(Method::PUT, &path, writer, Some(body("token")), None)
        .await
        .assert_status(201);
    assert_eq!(custody.0.load(Ordering::Relaxed), 1);
    server.stop().await;

    // A control node without a key says so and keeps nothing.
    let server = Server::launch(bind().await, f.s.clone(), None);
    let other = format!("{base}/{}", id(6001));
    server
        .send(Method::PUT, &other, writer, Some(body("other")), None)
        .await
        .code(ErrorCode::SecretsKeyUnavailable);
    let kept = server.send(Method::GET, &base, writer, None, None).await;
    assert_eq!(kept.json()["items"].as_array().unwrap().len(), 1);
    server.stop().await;
}

#[tokio::test]
async fn a_service_names_only_secrets_of_its_project_and_holds_them() {
    let mut f = Fixture::build().await;
    seed_matrix(&mut f, false).await;
    let server = f.serve().await;
    let owner = f.auth("project_admin");
    let secret = format!("{}/secrets/{}", f.project_path(), id(995));
    let service = |number| format!("{}/services/{}", f.project_path(), id(number));
    let naming = |number| {
        let mut spec = json!(permanent_spec(PermanentKind::Service));
        spec["workload"]["config"]["containers"][0]["secrets"] = json!([{"id": id(number)}]);
        json!({"spec": spec})
    };
    server
        .send(Method::PUT, &service(6000), owner, Some(naming(9999)), None)
        .await
        .code(ErrorCode::SecretUnresolved);
    let token = key(
        &f.s,
        session_actor(owner),
        f.project,
        992,
        vec![KeyAction::ProjectRead, KeyAction::PermanentWrite],
    )
    .await;
    // Such a key could make services before secrets existed. It gained nothing.
    server
        .send(
            Method::PUT,
            &service(6000),
            &Auth::key(&token),
            Some(naming(995)),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    server
        .send(
            Method::PUT,
            &service(6000),
            f.auth("secret_use_key"),
            Some(naming(995)),
            None,
        )
        .await
        .assert_status(201);
    server
        .send(Method::DELETE, &secret, owner, None, Some(1))
        .await
        .code(ErrorCode::SecretInUse);
    server
        .send(
            Method::DELETE,
            &format!("{}/secrets/{}", f.project_path(), id(996)),
            owner,
            None,
            Some(1),
        )
        .await
        .assert_status(204);
    server.stop().await;
}

#[tokio::test]
async fn connecting_an_application_gives_it_a_password_that_nobody_is_shown() {
    let mut f = Fixture::build().await;
    seed_matrix(&mut f, true).await;
    seed_permanent_matrix(&mut f, PermanentKind::Service).await;
    seed_database_host(&f).await;
    let custody = Arc::new(FixtureCustody::default());
    let server = serve_with(&f, custody.clone()).await;
    let owner = f.auth("project_admin");
    let path = format!("{}/databases/{}", f.project_path(), id(6080));
    let application = format!("{}/services/{}", f.project_path(), id(995));
    let secrets = format!("{}/secrets", f.project_path());
    let create = json!({"name": "orders", "engine": "postgresql"});
    server
        .send(Method::PUT, &path, owner, Some(create), None)
        .await
        .assert_status(201);

    let to = json!({"serviceId": id(995)});
    let connect = |auth, version, operation| {
        let body = Some(to.clone());
        server.send_id(Method::PATCH, &path, auth, body, Some(version), operation)
    };
    // Who may only look, or not even that, does not reach the key.
    for (caller, code) in [
        ("viewer", ErrorCode::Forbidden),
        ("secret_use_key", ErrorCode::NotFound),
    ] {
        let refused = connect(f.auth(caller), 1, id(6081)).await;
        refused.code(code);
    }
    assert_eq!(custody.0.load(Ordering::Relaxed), 0);

    let connected = connect(owner, 1, id(6082)).await;
    connected.assert_status(200);
    let login = connected.json()["login"].clone();
    assert_eq!(login["user"], "app");
    assert_eq!(login["database"], "app");
    let again = connect(owner, 1, id(6082)).await;
    assert_eq!(again.bytes, connected.bytes);
    assert_eq!(custody.0.load(Ordering::Relaxed), 2);
    let first = custody.1.lock().unwrap().clone();
    let (password, url) = (&first[0], &first[1]);
    assert_eq!(
        *url,
        format!("postgresql://app:{password}@orders-db.cvl:5432/app")
    );

    let get = |path: &str| {
        let path = path.to_owned();
        let server = &server;
        async move { server.send(Method::GET, &path, owner, None, None).await }
    };
    let service = get(&application).await;
    let given = |reply: &Reply| {
        let service = reply.json();
        service["spec"]["workload"]["config"]["containers"][0]["secrets"].clone()
    };
    let names = [&login["passwordSecretId"], &login["urlSecretId"]];
    for id in names {
        assert!(given(&service)
            .as_array()
            .unwrap()
            .iter()
            .any(|secret| secret["id"] == *id));
    }
    let held = get(&secrets).await;
    let listed: Vec<_> = held.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|secret| secret["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(listed.len(), 2);
    for name in ["orders-db-password", "orders-db-url"] {
        assert!(listed.iter().any(|listed| listed == name), "{listed:?}");
    }
    // The login belongs to the connection. Nobody changes half of it.
    let half = format!("{secrets}/{}", login["passwordSecretId"].as_str().unwrap());
    let changed = server
        .send(
            Method::PATCH,
            &half,
            owner,
            Some(json!({"valueBase64": STANDARD.encode("half a login")})),
            Some(1),
        )
        .await;
    changed.code(ErrorCode::PermanentManagementConflict);

    let database = get(&path).await;
    let version = database.json()["version"].as_u64().unwrap();
    let nobody = Some(json!({"serviceId": null}));
    let disconnected = server
        .send(Method::PATCH, &path, owner, nobody, Some(version))
        .await;
    disconnected.assert_status(200);
    assert_eq!(disconnected.json()["login"], Value::Null);
    let after = get(&application).await;
    assert!(given(&after).as_array().is_none_or(Vec::is_empty));
    let left = get(&secrets).await;
    assert_eq!(left.json()["items"], json!([]));

    // Connecting again makes another password.
    let version = disconnected.json()["version"].as_u64().unwrap();
    let returned = connect(owner, version, id(6083)).await;
    returned.assert_status(200);
    let values = custody.1.lock().unwrap().clone();
    assert!(!values[2..].contains(password));
    for reply in [
        connected,
        again,
        service,
        held,
        changed,
        database,
        disconnected,
        after,
        left,
        returned,
    ] {
        assert_absent("a response", &reply.bytes, &values);
    }
    server.stop().await;
}
