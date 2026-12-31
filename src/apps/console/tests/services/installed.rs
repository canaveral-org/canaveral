use std::{
    thread,
    time::{Duration, Instant},
};

use canaveral_sdk::{ErrorCode, ListOptions, types::RemotePlacementStep};

use super::{Route, TestAppContext, change, click, common, retype, scroll_settings_to, visit};
use common::daemon::{Installation, leaves, next_poll, shows};

#[gpui_kit::test]
async fn the_console_can_read_after_an_idle_connection(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let service = installation.service(organisation, project);
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    visit(cx, window, &shell, Route::Services);
    let list = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .services()
            .unwrap()
            .read(cx)
            .services()
            .unwrap()
            .clone()
    });

    thread::sleep(Duration::from_secs(15));
    list.update(cx, |live, cx| live.reload(cx));
    common::settle(cx);
    cx.update(|cx| {
        let list = list.read(cx);
        assert!(
            list.state()
                .loaded()
                .is_some_and(|services| services.iter().any(|entry| entry.id == service))
        );
    });
}

#[gpui_kit::test]
async fn the_console_can_write_after_an_idle_connection(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    visit(cx, window, &shell, Route::Services);
    click(cx, window, "new-service-json");
    let field = cx.update(|cx| {
        let list = shell.read(cx).screens().services().unwrap().read(cx);
        list.dialog().unwrap().read(cx).fields()[0].clone()
    });
    let spec = common::daemon::service_spec();
    retype(cx, window, &field, &spec.to_string());

    thread::sleep(Duration::from_secs(15));
    submit_change(cx, window);
    let response = installation
        .read(
            installation
                .client
                .list_services(organisation, project, ListOptions::default()),
        )
        .unwrap()
        .value()
        .unwrap();
    assert_eq!(response.value.items.len(), 1);
    assert_eq!(response.value.items[0].spec.name, "fixture-web");
}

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

#[gpui_kit::test]
async fn a_command_line_change_is_visible_within_two_seconds(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let service = installation.service(organisation, project);
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(
        cx,
        window,
        &shell,
        Route::Service(organisation, project, service),
    );
    click(cx, window, "Settings");
    scroll_settings_to(cx, window, "stop-or-start");
    shows_button(cx, window, "Stop");
    // Someone looks at the page for a moment. The clock of the test stands still
    // while the CLI runs, and a page that was only just read waits two seconds.
    cx.executor().advance_clock(Duration::from_secs(3));
    common::settle(cx);
    let output = installation
        .cli()
        .args([
            "service",
            "--organisation",
            &organisation.to_string(),
            "--project",
            &project.to_string(),
            "stop",
            &service.to_string(),
        ])
        .output()
        .expect("start the CLI built beside the test daemon");
    assert!(
        output.status.success(),
        "stop through the CLI: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let started = Instant::now();
    let mut advanced = Duration::ZERO;
    while started.elapsed() < Duration::from_secs(2) {
        cx.run_until_parked();
        let tree = common::walk::Tree::read(cx, window);
        if tree
            .nodes
            .iter()
            .any(|node| node.role == "Button" && node.name == "Start")
        {
            return;
        }
        let elapsed = started.elapsed();
        cx.executor().advance_clock(elapsed - advanced);
        advanced = elapsed;
        thread::sleep(Duration::from_millis(10));
    }
    panic!("the Console did not show the CLI's change within two seconds");
}

fn submit_change(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
    click(cx, window, "submit");
    assert!(
        !common::dialog_open(cx, window),
        "one confirmation must be enough for a service write"
    );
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
