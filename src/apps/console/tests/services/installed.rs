use canaveral_sdk::{
    types::{PermanentPatch, RemotePlacementStep},
    ErrorCode, ListOptions,
};

use super::{
    change, click, common, errors, retype, scroll_settings_to, visit, Route, TestAppContext,
};
use common::daemon::{leaves, next_poll, shows, Installation};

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
    let valid = spec.clone();
    // The Console leaves the name of a container to the API.
    spec["workload"]["config"]["containers"][0]["name"] = "Invalid container name".into();
    retype(cx, window, &field, &spec.to_string());
    click(cx, window, "submit");
    shows(
        cx,
        window,
        canaveral_console::model::errors::code(&ErrorCode::InvalidRequest)
            .what
            .as_ref(),
    );
    retype(cx, window, &field, &valid.to_string());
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
        RemotePlacementStep::Pending(_) => shows(
            cx,
            window,
            "Copy 1: choosing a machine. A machine is being chosen.",
        ),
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

    scroll_settings_to(cx, window, "stop-or-start");
    click(cx, window, "stop-or-start");
    submit_change(cx, window);
    let stopped = read();
    assert_eq!(stopped.spec.workload.config.stopped, Some(true));
    shows_button(cx, window, "Start");

    scroll_settings_to(cx, window, "stop-or-start");
    click(cx, window, "stop-or-start");
    submit_change(cx, window);
    let running = read();
    assert!(!running.spec.workload.config.stopped.unwrap_or(false));
    assert_eq!(running.spec.workload.config.replicas, 2);
    shows_button(cx, window, "Stop");

    let mut current = running;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut spec = serde_json::to_value(&current.spec).unwrap();
        spec["workload"]["config"]["stopped"] = serde_json::json!(true);
        let outcome = installation.read(server.edit_service(
            organisation,
            project,
            id,
            current.version,
            PermanentPatch {
                manager: None,
                spec: serde_json::from_value(spec).unwrap(),
            },
        ));
        match outcome {
            Ok(_) => break,
            Err(error) if error.code() == Some(&ErrorCode::VersionConflict) && attempts < 3 => {
                current = read();
            }
            Err(error) => panic!("stop through the SDK: {error}"),
        }
    }
    next_poll(cx);
    assert_eq!(read().spec.workload.config.stopped, Some(true));
    shows_button(cx, window, "Start");

    scroll_settings_to(cx, window, "remove");
    click(cx, window, "remove");
    submit_change(cx, window);
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Services);
    match installation.read(server.get_service(organisation, project, id, Default::default())) {
        Ok(response) => assert_eq!(
            response.value().unwrap().value.state,
            canaveral_sdk::types::PermanentState::Deleting
        ),
        Err(error) => assert_eq!(error.code(), Some(&ErrorCode::NotFound)),
    }
    leaves(cx, window, "fixture-web");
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

fn shows_button(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, name: &str) {
    let tree = common::walk::Tree::read(cx, window);
    assert!(
        tree.nodes
            .iter()
            .any(|node| node.role == "Button" && node.name == name),
        "the service screen is missing its {name} button"
    );
}
