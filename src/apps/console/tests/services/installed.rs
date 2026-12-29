use canaveral_sdk::{
    types::{PermanentPatch, RemotePlacementStep},
    ErrorCode, ListOptions,
};

use super::{change, click, common, errors, retype, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn service_changes_persist_without_an_executor(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let server = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Services);
    click(cx, window, "new-service-json");
    let field = cx.update(|cx| {
        let list = shell.read(cx).screens().services().unwrap().read(cx);
        list.dialog().unwrap().read(cx).fields()[0].clone()
    });
    let mut spec = common::daemon::service_spec();
    let valid_name = spec["name"].clone();
    spec["name"] = serde_json::json!("Invalid service name");
    retype(cx, window, &field, &spec.to_string());
    click(cx, window, "submit");
    shows(
        cx,
        window,
        "The installation refused the request as invalid.",
    );
    spec["name"] = valid_name;
    retype(cx, window, &field, &spec.to_string());
    click(cx, window, "submit");
    let list = || {
        installation
            .read(server.list_services(organisation, project, ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
    };
    let created = list().pop().expect("the service was saved");
    let id = created.id;
    let read = || {
        installation
            .read(server.get_service(organisation, project, id, Default::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    assert_eq!(created.spec.name, "fixture-web");
    assert_eq!(created.spec.workload.config.replicas, 1);
    shows(cx, window, &created.spec.name);
    click(cx, window, format!("open-{id}"));
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::Service(organisation, project, id)
    );
    let waiting = read();
    assert!(waiting.observed.is_empty());
    let step = &waiting
        .replica_steps
        .as_ref()
        .expect("placement of the copy")[0]
        .remote_placement;
    match step {
        RemotePlacementStep::Pending(_) => {
            shows(cx, window, "Copy 1: waiting. A machine is being chosen.")
        }
        RemotePlacementStep::Blocked(blocked) => {
            let reason = canaveral_console::model::text::permanent::block_reason(&blocked.reason);
            next_poll(cx);
            shows(cx, window, &format!("Not placed: {reason}."));
        }
        RemotePlacementStep::Placed(_) => panic!("a control-only node cannot take the service"),
    }

    change(cx, window, "change-size");
    click(cx, window, "more");
    submit_change(cx, window);
    assert_eq!(read().spec.workload.config.replicas, 2);
    shows(cx, window, "2 copies");

    click(cx, window, "stop-or-start");
    submit_change(cx, window);
    let stopped = read();
    assert_eq!(stopped.spec.workload.config.stopped, Some(true));
    shows(cx, window, r#""label": "Start""#);

    click(cx, window, "stop-or-start");
    submit_change(cx, window);
    let running = read();
    assert!(!running.spec.workload.config.stopped.unwrap_or(false));
    assert_eq!(running.spec.workload.config.replicas, 2);
    shows(cx, window, r#""label": "Stop""#);

    let mut spec = running.spec;
    spec.workload.config.stopped = Some(true);
    installation
        .read(server.edit_service(
            organisation,
            project,
            id,
            running.version,
            PermanentPatch {
                manager: None,
                spec: serde_json::from_value(serde_json::to_value(spec).unwrap()).unwrap(),
            },
        ))
        .unwrap();
    next_poll(cx);
    assert_eq!(read().spec.workload.config.stopped, Some(true));
    shows(cx, window, r#""label": "Start""#);

    change(cx, window, "remove");
    submit_change(cx, window);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Services);
    match installation.read(server.get_service(organisation, project, id, Default::default())) {
        Ok(response) => assert_eq!(
            response.value().unwrap().value.state,
            canaveral_sdk::types::PermanentState::Deleting
        ),
        Err(error) => assert_eq!(error.code(), Some(&ErrorCode::NotFound)),
    }
}

// Reconciliation can update the service between reading it and confirming a change.
// Retry only the version conflict that the Console explicitly offers to retry.
fn submit_change(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
    for _ in 0..3 {
        click(cx, window, "submit");
        if !common::dialog_open(cx, window) {
            return;
        }
        shows(cx, window, errors::SERVICE_MOVED.what.as_ref());
    }
    panic!("the service kept changing during confirmation");
}
