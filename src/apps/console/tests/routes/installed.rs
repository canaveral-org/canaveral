use canaveral_sdk::{
    types::{PermanentPatch, PermanentState},
    ErrorCode, ListOptions,
};
use serde_json::json;

use super::{click, common, field, list_dialog, retype, shared, visit, Route, TestAppContext};
use common::daemon::{leaves, next_poll, shows, Installation};

#[gpui_kit::test]
async fn a_route_record_can_be_changed_without_publishing_it(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let server = &installation.client;
    let service = installation.service(organisation, project);
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Routes);
    click(cx, window, "new-route");
    let creation = list_dialog(cx, &shell);
    for (index, text) in [
        "fixture-route",
        "fixture-route.invalid",
        "fixture-web",
        "http",
    ]
    .into_iter()
    .enumerate()
    {
        let input = field(cx, &creation, index);
        retype(cx, window, &input, text);
    }
    click(cx, window, "submit");
    shows(cx, window, "That hostname is reserved.");
    let hostname = field(cx, &creation, 1);
    retype(cx, window, &hostname, "fixture-route.example.com");
    click(cx, window, "submit");
    let routes = installation
        .read(server.list_routes(organisation, project, ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value
        .items;
    assert_eq!(routes.len(), 1, "{:?}", super::stage(cx, &creation));
    let created = &routes[0];
    let id = created.id;
    assert_eq!(created.spec.name, "fixture-route");
    let spec = serde_json::to_value(&created.spec).unwrap();
    assert_eq!(
        spec["workload"]["config"]["backend"]["serviceId"],
        json!(service)
    );
    shows(cx, window, &created.spec.name);
    click(cx, window, format!("open-{id}"));
    click(cx, window, "edit");
    let detail = cx.update(|cx| {
        let detail = shell
            .read(cx)
            .screens()
            .route(organisation, project, id)
            .unwrap()
            .read(cx);
        detail.dialog().unwrap()
    });
    let name = field(cx, &detail, 0);
    retype(cx, window, &name, "renamed-route");
    click(cx, window, "submit");
    let read = || {
        installation
            .read(server.get_route(organisation, project, id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let changed = read();
    assert_eq!(changed.spec.name, "renamed-route");
    // The address is the heading, and the name of the record a detail.
    assert_eq!(
        common::screen_title(cx, window),
        "fixture-route.example.com"
    );
    let tree = common::walk::Tree::read(cx, window);
    let technical = tree
        .nodes
        .iter()
        .find(|node| node.name == "Technical details")
        .expect("the address has a technical details control");
    assert!(common::walk::go_to(cx, window, technical));
    common::press(cx, window, &["enter"]);
    shows(cx, window, "Name: renamed-route");

    let mut spec = serde_json::to_value(changed.spec).unwrap();
    spec["name"] = json!("sdk-route");
    installation
        .read(server.edit_route(
            organisation,
            project,
            id,
            changed.version,
            PermanentPatch {
                manager: None,
                spec: serde_json::from_value(spec).unwrap(),
            },
        ))
        .unwrap();
    next_poll(cx);
    assert_eq!(read().spec.name, "sdk-route");
    shows(cx, window, "Name: sdk-route");
    common::choose(cx, window, "address-more", shared::REMOVE);
    click(cx, window, "submit");
    assert_eq!(cx.update(|cx| shell.read(cx).route()), Route::Routes);
    match installation.read(server.get_route(organisation, project, id)) {
        Ok(response) => assert_eq!(
            response.value().unwrap().value.state,
            PermanentState::Deleting
        ),
        Err(error) => assert_eq!(error.code(), Some(&ErrorCode::NotFound)),
    }
    leaves(cx, window, "sdk-route");
}
