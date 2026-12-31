use canaveral_sdk::{ListOptions, Uuid, types::DatabaseSpec};

use super::{Route, TestAppContext, common, dialog, retype, visit};
use common::daemon::{Installation, next_poll, shows};

#[gpui_kit::test]
async fn sqlite_database_records_follow_creation_and_deletion(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let service = installation.service(organisation, project);
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Databases);
    common::click(cx, window, "new-database");
    let creation = dialog(cx, &shell);
    let name = cx.update(|cx| creation.read(cx).fields()[0].clone());
    retype(cx, window, &name, "fixture-db");
    common::click(cx, window, "engine-sqlite");
    common::click(cx, window, "submit");

    let list = || {
        installation
            .read(client.list_databases(organisation, project, ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
    };
    let created = list().pop().expect("the SQLite record was created");
    assert_eq!(created.spec.name, "fixture-db");
    shows(cx, window, "fixture-db, SQLite, Not connected");
    let action = |cx: &mut TestAppContext, verb: &str| {
        common::row_action(
            cx,
            window,
            &format!("database-{}", created.id),
            &format!("{verb}-{}", created.id),
        );
    };

    action(cx, "connect");
    common::click(cx, window, format!("service-{service}"));
    common::click(cx, window, "submit");
    let read = || {
        installation
            .read(client.get_database(organisation, project, created.id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    assert_eq!(read().service_id, Some(service));
    shows(cx, window, "fixture-db, SQLite, Connected to fixture-web");

    action(cx, "delete");
    let deletion = dialog(cx, &shell);
    let name = cx.update(|cx| deletion.read(cx).fields()[0].clone());
    retype(cx, window, &name, "fixture-db");
    common::click(cx, window, "submit");
    shows(cx, window, super::errors::DATABASE_CONNECTED.what.as_ref());
    assert_eq!(read().service_id, Some(service));
    common::click(cx, window, "cancel");

    action(cx, "disconnect");
    common::click(cx, window, "submit");
    assert_eq!(read().service_id, None);
    shows(cx, window, "fixture-db, SQLite, Not connected");

    let external = Uuid::new_v4();
    let body: DatabaseSpec =
        serde_json::from_value(serde_json::json!({"name":"sdk-db","engine":"sqlite"})).unwrap();
    installation
        .read(client.create_database(organisation, project, external, body))
        .unwrap();
    next_poll(cx);
    assert!(
        list()
            .iter()
            .any(|database| database.id == external && database.spec.name == "sdk-db")
    );
    shows(cx, window, "sdk-db, SQLite, Not connected");

    action(cx, "delete");
    let deletion = dialog(cx, &shell);
    let name = cx.update(|cx| deletion.read(cx).fields()[0].clone());
    retype(cx, window, &name, "fixture-db");
    common::click(cx, window, "submit");
    assert!(list().iter().all(|database| database.id != created.id));
    assert!(!common::spoken(cx, window).contains("fixture-db"));
}
