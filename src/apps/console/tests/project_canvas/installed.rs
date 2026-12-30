use canaveral_sdk::{
    types::{SecretPatch, VolumeCreate, VolumePlacement, VolumePlacementLocal, VolumeState},
    ErrorCode, ListOptions, Secret, Uuid,
};
use gpui_kit::AppContext as _;

use super::{choose, click, common, press, visit, Route, TestAppContext, Thing};
use common::daemon::{leaves, next_poll, shows, Installation};

fn type_at_focus(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, value: &str) {
    use gpui_kit::test::TestWindowExt as _;
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input(value, cx);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_secret_can_be_saved_replaced_and_deleted_from_the_canvas(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let service = installation.service(organisation, project);
    let server = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(organisation, project),
    );
    let canvas = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(organisation, project)
            .unwrap()
            .clone()
    });
    choose(cx, window, &canvas, Thing::Service(service));
    click(cx, window, "Variables");
    common::click_far_in_panel(cx, window, "add-secret");
    common::choose_menu_item(cx, window, canaveral_console::model::text::secrets::NEW);
    type_at_focus(cx, window, "fixture-secret");
    press(cx, window, &["tab"]);
    type_at_focus(cx, window, "fixture value");
    click(cx, window, "submit");

    let list = || {
        installation
            .read(server.list_secrets(organisation, project, ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
    };
    let created = list().pop().expect("the secret was saved");
    let id = created.id;
    assert_eq!(created.name, "fixture-secret");
    shows(cx, window, "fixture-secret");
    assert!(!common::spoken(cx, window).contains("fixture value"));
    click(cx, window, "cancel");

    common::click_far_in_panel(cx, window, "add-secret");
    common::choose_menu_item(cx, window, canaveral_console::model::text::secrets::NEW);
    type_at_focus(cx, window, "fixture-secret");
    press(cx, window, &["tab"]);
    type_at_focus(cx, window, "duplicate value");
    click(cx, window, "submit");
    shows(cx, window, "This already exists.");
    assert_eq!(list().as_slice(), std::slice::from_ref(&created));
    click(cx, window, "cancel");

    choose(cx, window, &canvas, Thing::Secret(id));
    click(cx, window, "replace");
    type_at_focus(cx, window, "replacement value");
    click(cx, window, "submit");
    let replacement = list().pop().unwrap();
    assert!(replacement.version > created.version);
    assert!(!common::spoken(cx, window).contains("replacement value"));
    shows(cx, window, &replacement.name);

    installation
        .read(server.replace_secret(
            organisation,
            project,
            id,
            replacement.version,
            SecretPatch {
                value_base64: Secret::new("SDK value".into()).to_base64(),
            },
        ))
        .unwrap();
    next_poll(cx);
    click(cx, window, "delete");
    super::type_name_to_remove(cx, window, "fixture-secret");
    click(cx, window, "submit");
    assert_eq!(list().len(), 1);
    super::deploy(cx, window);
    assert!(list().is_empty());
    assert!(!common::spoken(cx, window).contains("fixture-secret"));
}

#[gpui_kit::test]
async fn the_canvas_follows_volume_records_and_explains_the_missing_machine(
    cx: &mut TestAppContext,
) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let service = installation.service(organisation, project);
    let server = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(
        cx,
        window,
        &shell,
        Route::ProjectCanvas(organisation, project),
    );
    let canvas = cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .project_canvas(organisation, project)
            .unwrap()
            .clone()
    });
    choose(cx, window, &canvas, Thing::Service(service));
    click(cx, window, "Settings");
    shows(cx, window, super::errors::NO_MACHINE_HOLDS.what.as_ref());

    let nodes = installation
        .read(server.list_nodes(ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value
        .items;
    let id = Uuid::new_v4();
    let create = |id, name: &str| {
        installation
            .read(server.create_volume(
                organisation,
                project,
                id,
                VolumeCreate {
                    manager: None,
                    name: Some(name.into()),
                    placement: VolumePlacement::Local(VolumePlacementLocal {
                        kind: "local".into(),
                        node_id: nodes[0].id,
                    }),
                    size_bytes: 1 << 30,
                    snapshot_id: None,
                },
            ))
            .unwrap();
    };
    create(id, "fixture-volume");
    let read = || {
        installation
            .read(server.get_volume(organisation, project, id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    next_poll(cx);
    shows(cx, window, &read().spec.name);
    choose(cx, window, &canvas, Thing::Volume(id));
    create(Uuid::new_v4(), "taken-volume");
    next_poll(cx);
    shows(cx, window, "taken-volume");
    click(cx, window, "rename");
    press(cx, window, &["secondary-a"]);
    type_at_focus(cx, window, "taken-volume");
    click(cx, window, "submit");
    shows(cx, window, "Another volume in this project has this name.");
    assert_eq!(read().spec.name, "fixture-volume");
    press(cx, window, &["secondary-a"]);
    type_at_focus(cx, window, "renamed-volume");
    click(cx, window, "submit");
    let changed = read();
    assert_eq!(changed.spec.name, "renamed-volume");
    shows(cx, window, &changed.spec.name);

    click(cx, window, "remove");
    super::type_name_to_remove(cx, window, "renamed-volume");
    click(cx, window, "submit");
    assert_ne!(read().state, VolumeState::Deleting);
    super::deploy(cx, window);
    match installation.read(server.get_volume(organisation, project, id)) {
        Ok(response) => assert_eq!(response.value().unwrap().value.state, VolumeState::Deleting),
        Err(error) => assert_eq!(error.code(), Some(&ErrorCode::NotFound)),
    }
    leaves(cx, window, "renamed-volume");
}
