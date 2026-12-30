use super::*;

const RETENTION: &str = "paused_microvm.retention";

fn item<'a>(list: &'a Value, key: &str) -> &'a Value {
    let items = list["items"].as_array().unwrap();
    items.iter().find(|item| item["key"] == key).unwrap()
}

/// CVRL-311: one list for the API, a choice per level, a clear refusal, one
/// step back to our default and a record of every change.
#[tokio::test]
async fn settings_are_listed_changed_reset_and_recorded() {
    let f = Fixture::build().await;
    let server = f.serve().await;
    let cluster = "/installation/settings".to_owned();
    let project = format!("{}/settings", f.project_path());
    let (operator, admin) = (f.auth("operator"), f.auth("project_admin"));
    let api = &server;
    let get =
        |path: String, auth| async move { api.send(Method::GET, &path, auth, None, None).await };
    let patch = |path: String, auth, body: Value, version| async move {
        api.send(Method::PATCH, &path, auth, Some(body), Some(version))
            .await
    };

    let list = get(cluster.clone(), operator).await;
    list.assert_status(200);
    assert_eq!(list.headers["etag"], "\"1\"");
    let list = list.json();
    let resolvers = item(&list, "internet_access.dns_resolvers");
    assert_eq!(resolvers["value"], json!(["1.1.1.1", "9.9.9.9"]));
    assert_eq!(resolvers["source"], "default");
    for key in [
        "internet_access.dns_resolvers",
        RETENTION,
        "paused_microvm.disk_budget",
    ] {
        assert_eq!(item(&list, key)["takesEffect"], "live");
    }
    assert_eq!(
        item(&list, "machine_join.roles")["takesEffect"],
        "new_joins"
    );
    for setting in list["items"].as_array().unwrap() {
        for text in ["name", "explanation", "allowed"] {
            assert!(!setting[text].as_str().unwrap().is_empty(), "{setting}");
        }
    }

    for (body, code) in [
        (
            json!({"key": "no.such.setting", "value": 1}),
            ErrorCode::SettingUnknown,
        ),
        (
            json!({"key": RETENTION, "value": "30 days"}),
            ErrorCode::SettingType,
        ),
        (
            json!({"key": RETENTION, "value": 0}),
            ErrorCode::SettingOutOfRange,
        ),
        (
            json!({"key": RETENTION, "value": 366}),
            ErrorCode::SettingOutOfRange,
        ),
        (
            json!({"key": "internet_access.dns_resolvers", "value": ["192.168.0.1"]}),
            ErrorCode::SettingOutOfRange,
        ),
        (json!({"key": RETENTION}), ErrorCode::InvalidRequest),
        (
            json!({"key": RETENTION, "reset": true, "value": 3}),
            ErrorCode::InvalidRequest,
        ),
    ] {
        patch(cluster.clone(), operator, body, 1).await.code(code);
    }
    patch(
        project.clone(),
        admin,
        json!({"key": "machine_join.roles", "reset": true}),
        1,
    )
    .await
    .code(ErrorCode::SettingLevel);
    // The same rule holds for the join defaults under their own address: a
    // reserve that does not fit would read back as our zero defaults.
    let zero = Resources {
        cpu_millicores: 0,
        memory_bytes: 0,
        disk_bytes: 0,
        gpu_memory_bytes: 0,
    };
    let budgets = NodeBudgets {
        failover_reserve: Some(Resources {
            cpu_millicores: 1,
            ..zero
        }),
        ..NodeBudgets::default()
    };
    let roles = json!({"control": false, "host": []});
    patch(
        "/installation/node-defaults".into(),
        operator,
        json!({"roles": roles, "budgets": budgets}),
        1,
    )
    .await
    .code(ErrorCode::InvalidFailoverReserve);
    patch(
        cluster.clone(),
        operator,
        json!({"key": "machine_join.budgets", "value": budgets}),
        1,
    )
    .await
    .code(ErrorCode::InvalidFailoverReserve);

    let limits = json!({"key": RETENTION, "value": 20, "limits": {"minimum": 2, "maximum": 30}});
    patch(cluster.clone(), operator, limits, 1)
        .await
        .assert_status(204);
    patch(
        cluster.clone(),
        operator,
        json!({"key": RETENTION, "value": 21}),
        1,
    )
    .await
    .code(ErrorCode::VersionConflict);
    let seen = get(project.clone(), admin).await.json();
    let seen = item(&seen, RETENTION);
    assert_eq!(
        (&seen["value"], &seen["source"]),
        (&json!(20), &json!("cluster"))
    );
    assert_eq!(
        (&seen["minimum"], &seen["maximum"]),
        (&json!(2), &json!(30))
    );
    patch(
        project.clone(),
        admin,
        json!({"key": RETENTION, "value": 31}),
        1,
    )
    .await
    .code(ErrorCode::SettingOutsideLimits);
    patch(
        project.clone(),
        admin,
        json!({"key": RETENTION, "value": 5}),
        1,
    )
    .await
    .assert_status(204);
    let changed = get(project.clone(), admin).await;
    assert_eq!(changed.headers["etag"], "\"2\"");
    assert_eq!(item(&changed.json(), RETENTION)["source"], "project");
    patch(
        project.clone(),
        admin,
        json!({"key": RETENTION, "reset": true}),
        2,
    )
    .await
    .assert_status(204);
    let reset = get(project, admin).await.json();
    assert_eq!(item(&reset, RETENTION)["value"], 20);
    assert_eq!(item(&reset, RETENTION)["chosen"], Value::Null);

    let history = get(format!("{}/setting-changes", f.project_path()), admin).await;
    history.assert_status(200);
    let history = history.json();
    let values: Vec<_> = history["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            (
                change["from"]["value"].clone(),
                change["to"]["value"].clone(),
            )
        })
        .collect();
    assert_eq!(values, [(json!(5), Value::Null), (Value::Null, json!(5))]);
    let history = get("/installation/setting-changes?limit=1".into(), operator)
        .await
        .json();
    assert_eq!(
        history["items"][0]["to"]["limits"],
        json!({"minimum": 2, "maximum": 30})
    );
    server.stop().await;
}
