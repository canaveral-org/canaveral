use super::*;

#[tokio::test]
async fn project_membership_scopes_administration_and_borrowing() {
    let f = Fixture::build().await;
    project_member(
        &f.s,
        session_actor(f.auth("organisation_owner")),
        f.empty_project,
        3,
        ProjectRole::Admin,
    )
    .await;
    seed_ephemeral_matrix(&f, "submitEphemeral").await;
    let server = f.serve().await;
    let person = f.auth("member");
    let member_project = f.project_path();
    let owner_project = format!(
        "/organisations/{}/projects/{}",
        f.org, f.empty_project.project_id
    );

    let member_path = |project: &str| format!("{project}/members/{}", id(1050));
    let grant = json!({"organisationMemberId": id(9), "role": "member"});
    server
        .send(
            Method::PUT,
            &member_path(&member_project),
            person,
            Some(grant.clone()),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    let added = server
        .send(
            Method::PUT,
            &member_path(&owner_project),
            person,
            Some(grant),
            None,
        )
        .await;
    added.assert_status(201);
    assert_eq!(added.json()["role"], "member");

    let key_path = |project: &str| format!("{project}/keys/{}", id(1051));
    let token = credential(CredentialKind::ProjectKey);
    let key = json!({"name": "Builder", "token": token, "actions": ["permanent:write"]});
    server
        .send(
            Method::PUT,
            &key_path(&member_project),
            person,
            Some(key.clone()),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);
    let created = server
        .send(
            Method::PUT,
            &key_path(&owner_project),
            person,
            Some(key),
            None,
        )
        .await;
    created.assert_status(201);
    assert_eq!(created.json()["actions"], json!(["permanent:write"]));

    let builder = Auth::key(&token);
    let service = |project: &str| format!("{project}/services/{}", id(1052));
    let spec = json!({"spec": permanent_spec(PermanentKind::Service)});
    server
        .send(
            Method::PUT,
            &service(&member_project),
            &builder,
            Some(spec.clone()),
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    server
        .send(
            Method::PUT,
            &service(&owner_project),
            &builder,
            Some(spec),
            None,
        )
        .await
        .assert_status(201);

    // Both roles can request a sandbox. The same request ID names independent
    // requests in the two projects.
    let request = |project: &str| format!("{project}/ephemeral-requests/{}", id(1053));
    server
        .send(
            Method::PUT,
            &request(&owner_project),
            &builder,
            Some(relative_submission()),
            None,
        )
        .await
        .code(ErrorCode::NotFound);
    for (path, scope) in [
        (&member_project, f.project),
        (&owner_project, f.empty_project),
    ] {
        let path = request(path);
        let reply = server
            .send(
                Method::PUT,
                &path,
                person,
                Some(relative_submission()),
                None,
            )
            .await;
        reply.assert_status(201);
        let waiting = reply.json();
        assert_eq!(waiting["state"], "waiting");
        assert_eq!(waiting["project"], json!(scope));
        let cancelled = server
            .send(
                Method::PUT,
                &format!("{path}/cancel"),
                person,
                Some(json!({"generation": waiting["generation"]})),
                None,
            )
            .await;
        cancelled.assert_status(200);
        assert_eq!(cancelled.json()["state"], "cancelled");
    }
    server.stop().await;
}

#[tokio::test]
async fn legacy_viewer_uses_member_access_without_invalidating_its_watch() {
    let f = Fixture::build().await;
    seed_ephemeral_matrix(&f, "submitEphemeral").await;
    let server = f.serve().await;
    let admin = f.auth("project_admin");
    let viewer = f.auth("viewer");
    let base = f.project_path();
    let member_id = id(54);
    let path = format!("{base}/members/{member_id}");
    let history = format!("{base}/role-changes");

    let given = server.send(Method::GET, &path, admin, None, None).await;
    given.assert_status(200);
    assert_eq!(given.json()["role"], "member");
    let members = server
        .send(Method::GET, &format!("{base}/members"), admin, None, None)
        .await
        .json();
    assert!(
        members["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| { entry["id"] == json!(member_id) && entry["role"] == "member" })
    );

    let before = server.send(Method::GET, &history, admin, None, None).await;
    before.assert_status(200);
    let mut viewer_watch = server.watch(&watch_path("project", &f), viewer).await;
    assert_eq!(frame(&mut viewer_watch).await["type"], "checkpoint");
    let mut admin_watch = server.watch(&watch_path("project", &f), admin).await;
    assert_eq!(frame(&mut admin_watch).await["type"], "checkpoint");

    let operation = Uuid::new_v4();
    for _ in 0..2 {
        let reply = server
            .send_id(
                Method::PATCH,
                &path,
                admin,
                Some(json!({"role":"member"})),
                Some(1),
                operation,
            )
            .await;
        reply.assert_status(200);
        assert_eq!(reply.json(), given.json());
    }
    assert_eq!(
        server
            .send(Method::GET, &history, admin, None, None)
            .await
            .json(),
        before.json(),
    );

    server
        .send(
            Method::PATCH,
            "/me",
            viewer,
            Some(json!({"displayName":"Legacy member"})),
            Some(1),
        )
        .await
        .assert_status(200);
    let update = frame(&mut admin_watch).await;
    assert_eq!(update["subject"]["id"], json!(member_id));
    assert_eq!(update["resource"]["role"], "member");
    assert_eq!(update["resource"]["displayName"], "Legacy member");
    server
        .send(
            Method::PATCH,
            &base,
            f.auth("organisation_owner"),
            Some(json!({"name":"After edit"})),
            Some(1),
        )
        .await
        .assert_status(200);
    assert_eq!(frame(&mut viewer_watch).await["subject"]["kind"], "project");
    server
        .send(
            Method::PUT,
            &format!("{base}/services/{}", id(1200)),
            viewer,
            Some(json!({"spec": permanent_spec(PermanentKind::Service)})),
            None,
        )
        .await
        .code(ErrorCode::Forbidden);

    let request = format!("{base}/ephemeral-requests/{}", id(1200));
    let submitted = server
        .send(
            Method::PUT,
            &request,
            viewer,
            Some(relative_submission()),
            None,
        )
        .await;
    submitted.assert_status(201);
    server
        .send(
            Method::PUT,
            &format!("{request}/cancel"),
            viewer,
            Some(json!({"generation": submitted.json()["generation"]})),
            None,
        )
        .await
        .assert_status(200);
    server.stop().await;
}

#[tokio::test]
async fn role_history_lists_committed_changes_for_project_admins_only() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let admin = f.auth("project_admin");
    let org_owner = f.auth("organisation_owner");
    let base = f.project_path();
    let history = format!("{base}/role-changes");
    for actor in [
        "member",
        "organisation_owner",
        "foreign_organisation_owner",
        "operator",
        "project_key",
    ] {
        let response = server
            .send(Method::GET, &history, f.auth(actor), None, None)
            .await;
        assert!(
            matches!(response.status, 403 | 404),
            "{actor}: {}",
            response.status
        );
    }
    let initial = server
        .send(Method::GET, &history, admin, None, None)
        .await
        .json();
    let admin_member = format!("{base}/members/{}", id(52));
    server
        .send(
            Method::PATCH,
            &admin_member,
            admin,
            Some(json!({"role":"member"})),
            Some(1),
        )
        .await
        .code(ErrorCode::LastAdmin);
    server
        .send(Method::DELETE, &admin_member, admin, None, Some(1))
        .await
        .code(ErrorCode::LastAdmin);

    let affected = id(3);
    let member_path = format!("{base}/members/{}", id(53));
    let promote = Uuid::new_v4();
    for _ in 0..2 {
        server
            .send_id(
                Method::PATCH,
                &member_path,
                admin,
                Some(json!({"role":"admin"})),
                Some(1),
                promote,
            )
            .await
            .assert_status(200);
    }
    server
        .send(
            Method::PATCH,
            &member_path,
            admin,
            Some(json!({"role":"member"})),
            Some(2),
        )
        .await
        .assert_status(200);
    server
        .send(Method::DELETE, &member_path, admin, None, Some(3))
        .await
        .assert_status(204);
    let before_renames = server
        .send(Method::GET, &history, admin, None, None)
        .await
        .json();
    for (auth, name) in [
        (f.auth("member"), "Renamed member"),
        (admin, "Renamed admin"),
    ] {
        server
            .send(
                Method::PATCH,
                "/me",
                auth,
                Some(json!({"displayName":name})),
                Some(1),
            )
            .await
            .assert_status(200);
    }
    let org_member = format!("/organisations/{}/members/{affected}", f.org);
    let seat = server
        .send(Method::GET, &org_member, org_owner, None, None)
        .await;
    seat.assert_status(200);
    server
        .send(
            Method::DELETE,
            &org_member,
            org_owner,
            None,
            seat.json()["version"].as_u64(),
        )
        .await
        .assert_status(204);

    let mut page_path = format!("{history}?limit=1");
    let mut ids = Vec::new();
    for (from, to) in [
        (json!("member"), Value::Null),
        (json!("admin"), json!("member")),
        (json!("member"), json!("admin")),
    ] {
        let page = server
            .send(Method::GET, &page_path, admin, None, None)
            .await;
        page.assert_status(200);
        let body = page.json();
        let [record] = body["items"].as_array().unwrap().as_slice() else {
            panic!("expected one role change");
        };
        assert_eq!(record["project"], json!(f.project));
        assert_eq!(record["organisationMemberId"], json!(affected));
        assert_eq!(record["displayName"], "Test account");
        assert_eq!(
            record["changedBy"],
            json!({"organisationMemberId":id(2), "displayName":"Test account"})
        );
        assert_eq!(record["from"], from);
        assert_eq!(record["to"], to);
        assert!(record.get("projectMemberId").is_none());
        assert!(record.get("accountId").is_none());
        let at = record["changedAt"].as_u64().unwrap();
        assert_ne!(at, 0);
        ids.push(record["id"].as_str().unwrap().to_owned());
        assert!(body["watchCursor"].is_null());
        page_path = format!(
            "{history}?limit=1&cursor={}",
            body["nextCursor"].as_str().unwrap()
        );
    }
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    let all = server
        .send(Method::GET, &history, admin, None, None)
        .await
        .json();
    assert_eq!(all, before_renames);
    let all = all["items"].as_array().unwrap();
    assert_eq!(&all[3..], initial["items"].as_array().unwrap());
    assert!(all.iter().any(|change| change["from"].is_null()
        && change["to"] == "member"
        && change["organisationMemberId"] == json!(affected)));
    let first_admin = all.last().unwrap();
    assert_eq!(first_admin["from"], Value::Null);
    assert_eq!(first_admin["to"], "admin");
    assert_eq!(first_admin["organisationMemberId"], json!(id(1)));
    assert_eq!(
        first_admin["changedBy"]["organisationMemberId"],
        json!(id(1))
    );
    server.stop().await;
}

/// Requests from before the roles were renamed keep working. An earlier
/// client may still call an admin an owner and a member a viewer.
#[tokio::test]
async fn earlier_role_words_grant_the_current_roles() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let owner = f.auth("organisation_owner");
    let scope = ProjectScope {
        organisation_id: f.org,
        project_id: id(1060),
    };
    let project = format!("/organisations/{}/projects/{}", f.org, scope.project_id);
    let create = json!({"name": "Earlier client", "firstOwnerId": id(1061)});
    server
        .send(Method::PUT, &project, owner, Some(create), None)
        .await
        .assert_status(201);

    let member = format!("{project}/members/{}", id(1062));
    let grant = json!({"organisationMemberId": id(9), "role": "viewer"});
    let granted = server
        .send(Method::PUT, &member, owner, Some(grant), None)
        .await;
    granted.assert_status(201);
    assert_eq!(granted.json()["role"], "member");
    // The API shows a stored viewer as a member too, so look at the store.
    let token = owner.0.as_deref().unwrap().strip_prefix("Bearer ").unwrap();
    let stored =
        f.s.read(Query {
            actor: Actor::Session(verifier(CredentialKind::Session, token)),
            at: time(),
            kind: QueryKind::Get(Subject::Object(Object {
                collection: Collection::ProjectMembers { project: scope },
                id: id(1062),
            })),
        })
        .await
        .unwrap()
        .unwrap()
        .value;
    assert!(
        matches!(&stored, View::Resource(Resource::ProjectMember(value)) if value.role == ProjectRole::Member),
        "{stored:?}"
    );

    for (version, asked, given) in [(1, "owner", "admin"), (2, "viewer", "member")] {
        let edit = json!({"role": asked});
        let edited = server
            .send(Method::PATCH, &member, owner, Some(edit), Some(version))
            .await;
        edited.assert_status(200);
        assert_eq!(edited.json()["role"], given, "{asked}");
    }
    for unknown in ["auditor", "Admin"] {
        let edit = json!({"role": unknown});
        server
            .send(Method::PATCH, &member, owner, Some(edit), Some(3))
            .await
            .code(ErrorCode::InvalidRequest);
    }
    let history = server
        .send(
            Method::GET,
            &format!("{project}/role-changes"),
            owner,
            None,
            None,
        )
        .await
        .json();
    for change in history["items"].as_array().unwrap() {
        for role in [&change["from"], &change["to"]] {
            assert!(
                role.is_null() || role == "admin" || role == "member",
                "{change}"
            );
        }
    }
    server.stop().await;
}

/// Who may do what in a project, written down apart from the contract. The
/// tenant matrix sends every request as each actor, but takes what to expect
/// from the contract, so it would follow a contract that gives members more.
#[test]
fn project_actions_match_the_role_table() {
    const MEMBER_AND_ADMIN: [&str; 6] = [
        "read_project",
        "read_apps",
        "use_apps",
        "read_ephemeral",
        "use_ephemeral",
        "connect_client",
    ];
    const ADMIN_ONLY: [&str; 21] = [
        "read_client_history",
        "read_permanent",
        "read_volume",
        "read_database",
        "manage_apps",
        "write_permanent",
        "manage_permanent",
        "write_volume",
        "write_database",
        "read_service_output",
        "operate_vm",
        "read_secret",
        "write_secret",
        "publish_ingress",
        "read_project_members",
        "manage_project_members",
        "read_grant_candidates",
        "read_project_keys",
        "manage_project_keys",
        "manage_project_ephemeral",
        "manage_project_settings",
    ];
    // An organisation owner, the operator or a lease key, without a role.
    const NEITHER: [&str; 5] = [
        "manage_projects",
        "manage_cluster",
        "edit_node",
        "configure_ingress",
        "invoke_capability",
    ];
    let mut seen = BTreeSet::new();
    for (method, path, operation) in operations() {
        if !path.contains("/projects/{") {
            continue;
        }
        let name = operation["operationId"].as_str().unwrap();
        for policy in operation["x-authorization"].as_array().unwrap() {
            let action = policy["action"].as_str().unwrap();
            let allowed = |role: &str| {
                let actors = policy["actors"].as_array().unwrap();
                actors.iter().any(|actor| actor == role)
            };
            if action == "read_me" && policy["scope"] == "visible" {
                assert_eq!((name, method), ("listOwnClientHistory", "get"));
                for person in ["member", "project_admin", "operator", "organisation_owner"] {
                    assert!(allowed(person), "{name}: {person}");
                }
                continue;
            }
            let expected = if MEMBER_AND_ADMIN.contains(&action) {
                // All that a member can change is what they borrow, their
                // favourites and whether an app is reported.
                assert!(
                    method == "get" || ["use_ephemeral", "use_apps"].contains(&action),
                    "{name}"
                );
                (true, true)
            } else if ADMIN_ONLY.contains(&action) {
                (false, true)
            } else {
                assert!(NEITHER.contains(&action), "{name}: {action} has no row");
                assert_eq!(
                    allowed("organisation_owner"),
                    action == "manage_projects",
                    "{name}: {action}"
                );
                (false, false)
            };
            assert_eq!(
                (allowed("member"), allowed("project_admin")),
                expected,
                "{name}: {action}"
            );
            // The operator never sees the inside of a project.
            if expected.1 {
                assert!(!allowed("operator"), "{name}: {action}");
            }
            // An organisation owner sees that a project exists and who could join
            // it. Anything else needs a role in the project.
            if expected.1 && !["read_project", "read_grant_candidates"].contains(&action) {
                assert!(!allowed("organisation_owner"), "{name}: {action}");
            }
            seen.insert(action);
        }
    }
    let known = MEMBER_AND_ADMIN.iter().chain(&ADMIN_ONLY).chain(&NEITHER);
    assert_eq!(seen, known.copied().collect());
}
