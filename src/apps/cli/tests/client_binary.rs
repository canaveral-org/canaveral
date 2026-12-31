use axum::{
    Router,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use canaveral_sdk::{ApiOrigin, CredentialKind, generate_credential, stored::SessionStore};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output},
};

#[test]
fn version_uses_the_installed_command_name() {
    let output = Command::new(env!("CARGO_BIN_EXE_canaveral"))
        .arg("--version")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        format!("canaveral {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
    );
}

/// The contract of this checkout, as a daemon built from it serves it.
fn contract() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core/api/openapi.json");
    std::fs::read_to_string(path).unwrap()
}

async fn canaveral(session_file: &Path, args: &[&str]) -> Output {
    let session_file = session_file.to_owned();
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json"])
            .args(args)
            .env_clear()
            .env("CANAVERAL_CORE_SESSION_FILE", session_file)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn openapi_prints_the_served_contract() {
    let token = generate_credential(CredentialKind::Session).unwrap();
    let bearer = format!("Bearer {}", token.expose());
    let routes = Router::new().route(
        "/api/v1/openapi.json",
        get(move |headers: HeaderMap| async move {
            if headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                == Some(bearer.as_str())
            {
                ([(header::CONTENT_TYPE, "application/json")], contract()).into_response()
            } else {
                let problem =
                    r#"{"code":"unauthenticated","status":401,"title":"Authentication required"}"#;
                (StatusCode::UNAUTHORIZED, problem).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

    let directory = tempfile::tempdir().unwrap();
    let signed_in = directory.path().join("session.json");
    SessionStore::new(signed_in.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let output = canaveral(&signed_in, &["--api", &api, "openapi"]).await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let served: Value = serde_json::from_str(&contract()).unwrap();
    assert_eq!(printed, served);

    // A caller that never signed in gets the API's refusal, not a contract.
    let signed_out = directory.path().join("none.json");
    let output = canaveral(&signed_out, &["--api", &api, "openapi"]).await;
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(problem["code"], "unauthenticated");
}

/// A pipe gets the JSON that it always got, `--json` is short for
/// `--output json`, and only a request puts a table in a pipe.
#[tokio::test(flavor = "multi_thread")]
async fn a_pipe_gets_json_unless_it_asks_for_a_table() {
    let page = serde_json::json!({
        "items": [{"id": "00000000-0000-0000-0000-000000000001", "name": "Shop", "state": "active",
            "ownerSetup": "complete", "projectCount": 2, "memberCount": 3}],
        "nextCursor": null, "watchCursor": "7",
    });
    let served = page.clone();
    let routes = Router::new().route(
        "/api/v1/organisations",
        get(move || async move { axum::Json(served) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let signed_in = directory.path().join("session.json");
    let token = generate_credential(CredentialKind::Session).unwrap();
    SessionStore::new(signed_in.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let run = |options: &'static [&'static str]| {
        let (api, signed_in) = (api.clone(), signed_in.clone());
        async move {
            let output = tokio::task::spawn_blocking(move || {
                Command::new(env!("CARGO_BIN_EXE_canaveral"))
                    .args(["--api", &api, "org", "list"])
                    .args(options)
                    .env_clear()
                    .env("CANAVERAL_CORE_SESSION_FILE", signed_in)
                    .output()
                    .unwrap()
            })
            .await
            .unwrap();
            let errors = String::from_utf8_lossy(&output.stderr).into_owned();
            assert!(output.status.success(), "{errors}");
            String::from_utf8(output.stdout).unwrap()
        }
    };
    let pretty = serde_json::to_string_pretty(&page).unwrap() + "\n";
    assert_eq!(run(&[]).await, pretty);
    assert_eq!(run(&["--output", "text"]).await, pretty);
    assert_eq!(run(&["--output", "json"]).await, format!("{page}\n"));
    assert_eq!(run(&["--json"]).await, format!("{page}\n"));
    assert_eq!(
        run(&["--output", "table"]).await,
        "NAME  STATE   PROJECTS  MEMBERS  ID\n\
         Shop  active  2         3        00000000-0000-0000-0000-000000000001\n"
    );
}

/// `node drain` and `node undrain` send the versioned placement PUT with
/// the given Operation-Id, and print the current node the API returns.
#[tokio::test(flavor = "multi_thread")]
async fn node_drain_and_undrain_send_the_versioned_placement_put() {
    use axum::{body::Bytes, extract::Path as Segment, routing::put};
    use std::sync::{Arc, Mutex};

    let token = generate_credential(CredentialKind::Session).unwrap();
    let seen: Arc<Mutex<Vec<(String, Value, Value)>>> = Arc::default();
    let record = seen.clone();
    let routes = Router::new().route(
        "/api/v1/nodes/{node}/placement",
        put(
            move |Segment(node): Segment<String>, headers: HeaderMap, body: Bytes| async move {
                let header = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned)
                };
                let request: Value = serde_json::from_slice(&body).unwrap();
                record.lock().unwrap().push((
                    node.clone(),
                    serde_json::json!({
                        "if-match": header("if-match"),
                        "operation-id": header("operation-id"),
                    }),
                    request.clone(),
                ));
                let node = serde_json::json!({
                    "id": node,
                    "version": 8,
                    "cluster": {"placement": {"fenced": false, "draining": request["draining"]}},
                });
                (
                    [
                        (header::CONTENT_TYPE, "application/json"),
                        (header::ETAG, "\"8\""),
                    ],
                    node.to_string(),
                )
                    .into_response()
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let signed_in = directory.path().join("session.json");
    SessionStore::new(signed_in.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();

    let node = "00000000-0000-0000-0000-000000000926";
    let operation = "00000000-0000-0000-0000-0000000000d1";
    let output = canaveral(
        &signed_in,
        &[
            "--api",
            &api,
            "--operation-id",
            operation,
            "node",
            "drain",
            node,
            "--version",
            "7",
        ],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(printed["cluster"]["placement"]["draining"], true);
    assert_eq!(printed["version"], 8);
    let output = canaveral(
        &signed_in,
        &["--api", &api, "node", "undrain", node, "--version", "8"],
    )
    .await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let seen = seen.lock().unwrap().clone();
    let [
        (drained, drain_headers, drain),
        (undrained, undrain_headers, undrain),
    ] = <[_; 2]>::try_from(seen).unwrap();
    assert_eq!((drained.as_str(), undrained.as_str()), (node, node));
    assert_eq!(
        drain_headers,
        serde_json::json!({"if-match": "\"7\"", "operation-id": operation})
    );
    assert_eq!(drain, serde_json::json!({"draining": true}));
    assert_eq!(undrain_headers["if-match"], "\"8\"");
    let generated = undrain_headers["operation-id"].as_str().unwrap();
    assert!(generated.parse::<uuid::Uuid>().is_ok() && generated != operation);
    assert_eq!(undrain, serde_json::json!({"draining": false}));
}

/// `recovery-key approve` signs on an offline machine: with no profile, no
/// session, no home directory and no reachable installation.
#[cfg(unix)]
#[test]
fn recovery_key_approve_signs_offline() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::os::unix::fs::PermissionsExt;
    use uuid::Uuid;

    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let installation = Uuid::from_u128(10);
    let directory = tempfile::tempdir().unwrap();
    let key_file = directory.path().join("recovery.key");
    std::fs::write(
        &key_file,
        format!(
            "installation: {installation}\nprivate-key: {}\n",
            URL_SAFE_NO_PAD.encode(key.to_bytes())
        ),
    )
    .unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let manifest = directory.path().join("manifest.json");
    let nodes = |ids: &[u128]| -> Vec<Uuid> { ids.iter().copied().map(Uuid::from_u128).collect() };
    std::fs::write(
        &manifest,
        serde_json::json!({
            "installationId": installation,
            "epoch": 1,
            "candidate": Uuid::from_u128(1),
            "activation": { "term": 2, "leader": Uuid::from_u128(1), "index": 4 },
            "voters": nodes(&[1, 2]),
            "lost": nodes(&[2]),
        })
        .to_string(),
    )
    .unwrap();
    let run = |minutes: &str| {
        Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args(["--output", "json", "--api", "https://127.0.0.1:9"])
            .args(["recovery-key", "approve", "--key-file"])
            .arg(&key_file)
            .arg("--manifest")
            .arg(&manifest)
            .args(["--expires-in-minutes", minutes])
            .env_clear()
            .output()
            .unwrap()
    };
    let output = run("10");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let signed = canaveral_domain::SignedRecoveryApproval::from_json(&output.stdout).unwrap();
    assert!(canaveral_domain::verify_approval(
        &key.verifying_key().to_bytes(),
        &signed
    ));
    assert_eq!((signed.approval.epoch, signed.approval.new_epoch), (1, 2));
    assert_eq!(signed.approval.expires_at - signed.approval.created_at, 600);
    // The prompt states the risk of a false list, and no key material leaks.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("powered off or disconnected"), "{stderr}");
    let private = URL_SAFE_NO_PAD.encode(key.to_bytes());
    assert!(!String::from_utf8_lossy(&output.stdout).contains(&private));
    assert!(!stderr.contains(&private));
    // A refusal is reported without signing anything.
    let refused = run("61");
    assert!(!refused.status.success());
    assert!(!String::from_utf8_lossy(&refused.stdout).contains("\"signature\""));
}

/// A closed terminal ends the reader of the messages and then the run, often
/// with two signals. The request must be withdrawn all the same.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_terminal_closed_withdraws_its_request() {
    use std::{
        process::Stdio,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let requests = Arc::clone(&seen);
    let routes = Router::new().fallback(move |method: axum::http::Method, uri: axum::http::Uri| {
        let requests = Arc::clone(&requests);
        async move {
            // Both signals come before the first answer.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut requests = requests.lock().unwrap();
            let name = uri.path().rsplit('/').next().unwrap().to_owned();
            requests.push(format!("{method} {name}"));
            let cancelled = requests.iter().any(|request| request == "PUT cancel");
            let state = if cancelled { "cancelled" } else { "waiting" };
            axum::Json(serde_json::json!({
                "state": state, "generation": 1, "fits": false, "reason": "unavailable",
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session.json");
    let token = generate_credential(CredentialKind::Session).unwrap();
    SessionStore::new(session.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let id = "00000000-0000-0000-0000-000000000001";
    let mut run = Command::new(env!("CARGO_BIN_EXE_canaveral"))
        .args(["--api", &api, "environment"])
        .args(["--organisation", id, "--project", id])
        .args(["run", "--image", "small", "--", "true"])
        .env_clear()
        .env("CANAVERAL_CORE_SESSION_FILE", &session)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(run.stderr.take());
    let limit = Instant::now() + Duration::from_secs(30);
    // It waits for a node once it asked why it waits.
    while !seen.lock().unwrap().contains(&"GET placement".to_owned()) {
        assert!(Instant::now() < limit, "{:?}", seen.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for _ in 0..2 {
        let signalled = Command::new("/bin/kill")
            .args(["-HUP", &run.id().to_string()])
            .status()
            .unwrap();
        assert!(signalled.success());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let ended = loop {
        if let Some(ended) = run.try_wait().unwrap() {
            break ended;
        }
        assert!(Instant::now() < limit, "{:?}", seen.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let seen = seen.lock().unwrap();
    assert!(seen.contains(&"PUT cancel".to_owned()), "{seen:?}");
    assert_eq!(ended.code(), Some(129), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_withdrawal_reports_how_to_cancel_the_request() {
    use axum::{Json, extract::Path as Parameter, routing::put};
    use std::sync::{Arc, Mutex};

    let id = "00000000-0000-4000-8000-000000000001";
    let path = format!("/api/v1/organisations/{id}/projects/{id}/ephemeral-requests/{{request}}");
    for (status, code) in [
        (StatusCode::UNAUTHORIZED, "unauthenticated"),
        (StatusCode::FORBIDDEN, "permission_denied"),
    ] {
        let cancelled = Arc::new(Mutex::new(Vec::new()));
        let attempts = Arc::clone(&cancelled);
        let routes = Router::new()
            .route(
                &path,
                get(|| async { Json(serde_json::json!({"state": "waiting", "generation": 4})) })
                    .put(|| async {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [(header::RETRY_AFTER, "60")],
                            Json(serde_json::json!({"code": "unavailable", "status": 503})),
                        )
                    }),
            )
            .route(
                &format!("{path}/cancel"),
                put(move |Parameter(request): Parameter<uuid::Uuid>| {
                    let attempts = Arc::clone(&attempts);
                    async move {
                        attempts.lock().unwrap().push(request);
                        (
                            status,
                            Json(serde_json::json!({"code": code, "status": status.as_u16()})),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("session.json");
        let token = generate_credential(CredentialKind::Session).unwrap();
        SessionStore::new(session.clone())
            .save(
                &ApiOrigin::new(api.parse().unwrap()).unwrap(),
                token.expose(),
            )
            .unwrap();
        let output = canaveral(
            &session,
            &[
                "--api",
                &api,
                "environment",
                "-o",
                id,
                "-p",
                id,
                "run",
                "--image",
                "small",
                "--",
                "true",
            ],
        )
        .await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(7), "{stderr}");
        let attempts = cancelled.lock().unwrap();
        let [request] = attempts.as_slice() else {
            panic!("expected one cancellation: {attempts:?}");
        };
        assert!(
            stderr.contains(&format!("Request {request} may still exist")),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("cancel {request} --generation <generation>")),
            "{stderr}"
        );
    }
}

/// An address that refuses the connection got nothing. One that takes the
/// request and hangs up may have made the change.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_says_whether_it_may_have_been_made() {
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session.json");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let token = generate_credential(CredentialKind::Session).unwrap();
    SessionStore::new(session.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let id = "00000000-0000-4000-8000-000000000001";
    let delete = [
        "--api",
        &api,
        "service",
        "-o",
        id,
        "-p",
        id,
        "delete",
        id,
        "--version",
        "1",
    ];
    let hang_up = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let read = tokio::io::AsyncReadExt::read(&mut stream, &mut request).await;
        assert!(read.unwrap() > 0);
    });
    let cut = canaveral(&session, &delete).await;
    hang_up.await.unwrap();
    let refused = canaveral(&session, &delete).await;
    for (output, exit, code) in [(cut, 8, "outcome_unknown"), (refused, 7, "network_error")] {
        assert_eq!(output.status.code(), Some(exit));
        let problem: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(problem["code"], code);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn store_retries_show_the_operation_only_in_person_output() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let requests = seen.clone();
    let routes = Router::new().route(
        "/api/v1/organisations/{org}/projects/{project}/services/{service}",
        axum::routing::delete(move |headers: HeaderMap| {
            let requests = requests.clone();
            async move {
                let mut requests = requests.lock().unwrap();
                requests.push(headers["operation-id"].to_str().unwrap().to_owned());
                if !requests.len().is_multiple_of(3) {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        axum::Json(serde_json::json!({"code": "unavailable", "status": 503})),
                    )
                        .into_response()
                } else {
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({"version": 2})),
                    )
                        .into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let directory = tempfile::tempdir().unwrap();
    let session = directory.path().join("session.json");
    let token = generate_credential(CredentialKind::Session).unwrap();
    SessionStore::new(session.clone())
        .save(
            &ApiOrigin::new(api.parse().unwrap()).unwrap(),
            token.expose(),
        )
        .unwrap();
    let id = "00000000-0000-4000-8000-000000000001";

    for format in ["table", "json"] {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_canaveral"))
            .args([
                "--output",
                format,
                "--api",
                &api,
                "service",
                "-o",
                id,
                "-p",
                id,
                "delete",
                id,
                "--version",
                "1",
            ])
            .env_clear()
            .env("CANAVERAL_CORE_SESSION_FILE", &session)
            .output()
            .await
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let requests = seen.lock().unwrap();
        let attempts = &requests[requests.len() - 3..];
        assert!(attempts.iter().all(|id| id == &attempts[0]));
        if format == "table" {
            assert_eq!(
                stderr,
                format!("Store unavailable. Retrying operation {}\n", attempts[0])
            );
        } else {
            assert!(stderr.is_empty(), "{stderr}");
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                serde_json::json!({"version": 2})
            );
        }
    }
}
