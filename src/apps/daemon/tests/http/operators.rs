//! Inviting and removing operators, and changing a password, over HTTP.

use super::*;

const NEW_PASSWORD: &str = "canaveral changed credential password sentinel";

fn invitation(token: &str) -> Option<Value> {
    Some(json!({"token": token, "ttlSeconds": 1800}))
}

fn password_body(current: &str, new: &str) -> Option<Value> {
    Some(json!({"currentPassword": current, "newPassword": new}))
}

async fn put(server: &Server, path: &str, auth: &Auth, body: Option<Value>) -> Reply {
    server.send(Method::PUT, path, auth, body, None).await
}

async fn get(server: &Server, path: &str, auth: &Auth) -> Reply {
    server.send(Method::GET, path, auth, None, None).await
}

async fn sign_in(server: &Server, account: Uuid, password: &str) -> Reply {
    put(
        server,
        &format!("/auth/sessions/{}", Uuid::new_v4()),
        &Auth::default(),
        Some(login_body(account, password)),
    )
    .await
}

#[tokio::test]
async fn an_operator_invites_another_and_only_operators_can() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let operator = f.auth("operator");
    let token = credential(CredentialKind::Setup);
    let path = format!("/operators/{}", id(860));
    for caller in [
        "member",
        "organisation_owner",
        "foreign_organisation_owner",
        "project_key",
    ] {
        let auth = f.auth(caller);
        put(&server, &path, auth, invitation(&token))
            .await
            .code(ErrorCode::NotFound);
        get(&server, "/operators", auth)
            .await
            .code(ErrorCode::NotFound);
        get(&server, &format!("/operators/{}", f.operator_account), auth)
            .await
            .code(ErrorCode::NotFound);
    }
    put(&server, &path, &Auth::default(), invitation(&token))
        .await
        .code(ErrorCode::Unauthenticated);
    // A refused invitation leaves a credential that opens nothing.
    put(
        &server,
        "/auth/setup",
        &Auth::default(),
        Some(setup_body(&token)),
    )
    .await
    .code(ErrorCode::InvalidCredentials);

    let lease = credential(CredentialKind::LeaseKey);
    for note in [token.as_str(), lease.as_str()] {
        let mut body = invitation(&token).unwrap();
        body["note"] = json!(format!("see {note}"));
        put(&server, &path, operator, Some(body))
            .await
            .code(ErrorCode::InvalidRequest);
    }
    let mut body = invitation(&token).unwrap();
    body["note"] = json!("For the second operator");
    let invited = put(&server, &path, operator, Some(body)).await;
    invited.assert_status(201);
    assert!(invited.headers.contains_key("canaveral-expires-at"));
    assert_eq!(invited.json()["state"], "invited");
    assert_eq!(invited.json()["createdBy"], f.operator_account.to_string());

    let account = put(
        &server,
        "/auth/setup",
        &Auth::default(),
        Some(setup_body(&token)),
    )
    .await;
    account.assert_status(201);
    assert_eq!(account.json()["operator"], true);
    put(
        &server,
        "/auth/setup",
        &Auth::default(),
        Some(setup_body(&token)),
    )
    .await
    .code(ErrorCode::InvalidCredentials);

    let listed = get(&server, "/operators", operator).await.json();
    let listed = listed["items"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|row| row["state"] == "active"));
    let names: BTreeSet<_> = listed
        .iter()
        .map(|row| row["displayName"].as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([Some("Test account"), Some("Test person")])
    );
    server.stop().await;
}

#[tokio::test]
async fn a_removed_operator_loses_access_and_the_last_one_stays() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let operator = f.auth("operator");
    let first = format!("/operators/{}", f.operator_account);
    let remove = |path: String, auth: Auth, version| {
        let server = &server;
        async move {
            server
                .send(Method::DELETE, &path, &auth, None, version)
                .await
        }
    };
    remove(first.clone(), operator.clone(), Some(1))
        .await
        .code(ErrorCode::LastOperator);

    let token = credential(CredentialKind::Setup);
    let second = format!("/operators/{}", id(860));
    put(&server, &second, operator, invitation(&token))
        .await
        .assert_status(201);
    let accepted = put(
        &server,
        "/auth/setup",
        f.auth("member"),
        Some(json!({"token": token})),
    )
    .await;
    accepted.assert_status(201);
    let member = f.auth("member").clone();
    let mut watch = server
        .watch(&watch_path("installation", &f), operator)
        .await;
    assert_eq!(frame(&mut watch).await["type"], "checkpoint");
    remove(first.clone(), operator.clone(), None)
        .await
        .code(ErrorCode::PreconditionRequired);
    remove(first, member.clone(), Some(1))
        .await
        .assert_status(204);
    revoked(&mut watch).await;
    for path in ["/nodes", "/operators"] {
        get(&server, path, operator).await.code(ErrorCode::NotFound);
        get(&server, path, &member).await.assert_status(200);
    }
    remove(second, member, Some(2))
        .await
        .code(ErrorCode::LastOperator);
    server.stop().await;
}

#[tokio::test]
async fn a_session_without_the_password_cannot_change_it() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let account = f.operator_account;
    // Two sessions of one account: the second one stands for a stolen one.
    let (own, stolen) = (f.auth("operator"), f.auth("operator_member"));
    let path = "/me/password";
    for (body, code) in [
        (
            password_body("a wrong password", NEW_PASSWORD),
            ErrorCode::InvalidCredentials,
        ),
        (password_body("", NEW_PASSWORD), ErrorCode::InvalidRequest),
        (
            password_body(PASSWORD, "too short"),
            ErrorCode::InvalidRequest,
        ),
        (
            Some(json!({"newPassword": NEW_PASSWORD})),
            ErrorCode::InvalidRequest,
        ),
    ] {
        put(&server, path, stolen, body).await.code(code);
    }
    for caller in ["unauthenticated", "revoked_session"] {
        put(
            &server,
            path,
            f.auth(caller),
            password_body(PASSWORD, NEW_PASSWORD),
        )
        .await
        .code(ErrorCode::Unauthenticated);
    }
    put(
        &server,
        path,
        f.auth("project_key"),
        password_body(PASSWORD, NEW_PASSWORD),
    )
    .await
    .code(ErrorCode::Forbidden);
    get(&server, "/me", own).await.assert_status(200);

    let mut watch = server.watch(&watch_path("installation", &f), stolen).await;
    assert_eq!(frame(&mut watch).await["type"], "checkpoint");
    let operation = Uuid::new_v4();
    // The second time stands for a retry after a lost response.
    for _ in 0..2 {
        let body = password_body(PASSWORD, NEW_PASSWORD);
        server
            .send_id(Method::PUT, path, own, body, None, operation)
            .await
            .assert_status(204);
    }
    // A retry never confirms a password that was not set.
    let other = password_body(PASSWORD, "canaveral other changed password sentinel");
    server
        .send_id(Method::PUT, path, own, other, None, operation)
        .await
        .code(ErrorCode::OperationConflict);
    revoked(&mut watch).await;
    let me = get(&server, "/me", own).await.json();
    assert!(me["passwordChange"]["changedAt"].as_u64().unwrap() > 0);
    get(&server, "/me", stolen)
        .await
        .code(ErrorCode::Unauthenticated);
    get(&server, "/me", own).await.assert_status(200);
    sign_in(&server, account, PASSWORD)
        .await
        .code(ErrorCode::InvalidCredentials);
    sign_in(&server, account, NEW_PASSWORD)
        .await
        .assert_status(201);
    server.stop().await;
}

#[tokio::test]
async fn a_busy_session_cannot_block_the_password_change() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    // Two sessions of one account: the second one stands for a stolen one.
    let (own, stolen) = (f.auth("operator"), f.auth("operator_member"));
    let me = get(&server, "/me", own).await.json();
    let mut version = me["account"]["version"].as_u64().unwrap();
    let edit = |auth, version| {
        let body = Some(json!({"displayName": "Busy name"}));
        server.send(Method::PATCH, "/me", auth, body, Some(version))
    };
    // The setup of the test already used a part of the account's budget.
    for _ in 0..RECEIPT_QUOTA {
        if edit(stolen, version).await.status == 200 {
            version += 1;
        }
    }
    for auth in [stolen, own] {
        edit(auth, version)
            .await
            .code(ErrorCode::ReceiptQuotaExceeded);
    }
    let body = password_body(PASSWORD, NEW_PASSWORD);
    put(&server, "/me/password", own, body)
        .await
        .assert_status(204);
    get(&server, "/me", stolen)
        .await
        .code(ErrorCode::Unauthenticated);
    server.stop().await;
}

/// Guessing the current password counts towards the same limit as signing in.
#[tokio::test]
async fn password_change_guesses_are_limited_like_sign_ins() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let own = f.auth("operator");
    for _ in 0..5 {
        put(
            &server,
            "/me/password",
            own,
            password_body("wrong", NEW_PASSWORD),
        )
        .await
        .code(ErrorCode::InvalidCredentials);
    }
    put(
        &server,
        "/me/password",
        own,
        password_body(PASSWORD, NEW_PASSWORD),
    )
    .await
    .code(ErrorCode::RateLimited);
    sign_in(&server, f.operator_account, PASSWORD)
        .await
        .code(ErrorCode::RateLimited);
    server.stop().await;
}
