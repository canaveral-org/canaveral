use canaveral_sdk::{types::NamePatch, ErrorCode, ListOptions};

use super::{click, common, dialog_open, retype, route, spoken, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn a_real_project_opens_and_follows_changes_until_it_is_deleted(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let server = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Projects);

    click(cx, window, "new-project");
    let field = cx.update(|cx| {
        let list = shell.read(cx).screens().projects().unwrap().read(cx);
        list.dialog().unwrap().read(cx).fields()[0].clone()
    });
    retype(cx, window, &field, "Console project");
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    let projects = installation
        .read(server.list_projects(organisation, ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert_eq!(projects.items.len(), 1);
    let id = projects.items[0].id;
    let project = || {
        installation
            .read(server.get_project(organisation, id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let original = project();
    assert_eq!(original.name, "Console project");
    shows(cx, window, &format!("Open project {}", original.name));
    click(cx, window, format!("open-{id}"));
    assert_eq!(route(cx, &shell), Route::ProjectCanvas(organisation, id));
    visit(cx, window, &shell, Route::Project(organisation, id));

    click(cx, window, "rename-project");
    let field = cx.update(|cx| {
        let detail = shell
            .read(cx)
            .screens()
            .project(organisation, id)
            .unwrap()
            .read(cx);
        detail.dialog().unwrap().read(cx).fields()[0].clone()
    });
    retype(cx, window, &field, "Stale edit");
    installation
        .read(server.edit_project(
            organisation,
            id,
            original.version,
            NamePatch {
                name: "Edited through SDK".into(),
            },
        ))
        .unwrap();
    click(cx, window, "submit");
    shows(
        cx,
        window,
        canaveral_console::model::errors::CHANGED_MEANWHILE
            .what
            .as_ref(),
    );
    assert_eq!(project().name, "Edited through SDK");
    click(cx, window, "cancel");

    click(cx, window, "rename-project");
    let field = cx.update(|cx| {
        let detail = shell
            .read(cx)
            .screens()
            .project(organisation, id)
            .unwrap()
            .read(cx);
        detail.dialog().unwrap().read(cx).fields()[0].clone()
    });
    retype(cx, window, &field, "Renamed in Console");
    click(cx, window, "submit");
    let renamed = project();
    assert_eq!(renamed.name, "Renamed in Console");
    assert_eq!(common::screen_title(cx, window), "Settings");
    shows(cx, window, &format!("{}, project menu", renamed.name));

    visit(cx, window, &shell, Route::Projects);
    installation
        .read(server.edit_project(
            organisation,
            id,
            renamed.version,
            NamePatch {
                name: "Live project name".into(),
            },
        ))
        .unwrap();
    next_poll(cx);
    shows(cx, window, &format!("Open project {}", project().name));

    visit(cx, window, &shell, Route::Project(organisation, id));
    click(cx, window, "settings-section-4");
    click(cx, window, "delete-project");
    let field = cx.update(|cx| {
        let detail = shell
            .read(cx)
            .screens()
            .project(organisation, id)
            .unwrap()
            .read(cx);
        detail.dialog().unwrap().read(cx).fields()[0].clone()
    });
    common::type_into(cx, window, &field, "Live project name");
    click(cx, window, "submit");
    assert_eq!(route(cx, &shell), Route::Projects);
    assert!(!spoken(cx, window).contains("Live project name"));
    let error = installation
        .read(server.get_project(organisation, id))
        .unwrap_err();
    assert_eq!(error.code(), Some(&ErrorCode::NotFound));
}
