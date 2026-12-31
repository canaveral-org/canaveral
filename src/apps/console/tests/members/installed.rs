use canaveral_sdk::{
    ListOptions, Secret,
    types::{OrganisationMemberPatch, OrganisationRole, ProjectRole},
};

use super::{Route, TestAppContext, click, common, errors, screen, visit};
use common::daemon::{Installation, next_poll, set_up_account, shows};

#[gpui_kit::test]
async fn an_owner_invites_a_person_and_changes_their_project_and_organisation_access(
    cx: &mut TestAppContext,
) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Organisation(organisation));
    let members = || {
        installation
            .read(client.list_organisation_members(organisation, ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
    };
    let owner = members().pop().unwrap();
    common::row_action(
        cx,
        window,
        &format!("member-{}", owner.id),
        &format!("remove-{}", owner.id),
    );
    click(cx, window, "submit");
    shows(cx, window, errors::LAST_OWNER.what.as_ref());
    assert_eq!(members().as_slice(), std::slice::from_ref(&owner));
    click(cx, window, "cancel");

    click(cx, window, "add-member");
    click(cx, window, "organisation-role-member");
    click(cx, window, "submit");
    click(cx, window, "copy");
    let token = Secret::new(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .expect("copy the invitation"),
    );
    click(cx, window, "saved");
    let pending = members()
        .into_iter()
        .find(|member| member.account_id.is_none())
        .expect("the pending invitation");
    assert_eq!(pending.role, OrganisationRole::Member);
    let anonymous = client.with_credentials(canaveral_sdk::Credentials::anonymous());
    let (account, _) =
        installation.read(set_up_account(&anonymous, token.expose(), "Invited person"));
    let member = || {
        installation
            .read(client.get_organisation_member(organisation, pending.id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    assert_eq!(member().account_id, Some(account));
    next_poll(cx);
    // The existing screen must follow redemption of the invitation.
    let detail = screen(cx, &shell, &organisation.to_string());
    assert_eq!(
        cx.update(|cx| detail
            .read(cx)
            .members()
            .unwrap()
            .read(cx)
            .state()
            .loaded()
            .unwrap()
            .iter()
            .find(|row| row.id == pending.id)
            .cloned()),
        Some(member())
    );
    shows(cx, window, "Invited person, Member");
    common::row_action(
        cx,
        window,
        &format!("member-{}", pending.id),
        &format!("change-role-{}", pending.id),
    );
    click(cx, window, "organisation-role-owner");
    click(cx, window, "submit");
    assert_eq!(member().role, OrganisationRole::Owner);
    shows(cx, window, "Invited person, Owner");

    visit(cx, window, &shell, Route::Project(organisation, project));
    click(cx, window, "settings-section-1");
    click(cx, window, "grant-access");
    click(cx, window, format!("candidate-{}", pending.id));
    click(cx, window, "project-role-member");
    click(cx, window, "submit");
    let grant = || {
        installation
            .read(client.list_project_members(organisation, project, ListOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
            .items
            .into_iter()
            .find(|row| row.organisation_member_id == pending.id)
    };
    let added = grant().unwrap();
    assert_eq!(added.role, ProjectRole::Member);
    click(cx, window, "settings-section-1");
    shows(cx, window, "Invited person, Member");
    common::row_action(
        cx,
        window,
        &format!("grant-{}", added.id),
        &format!("grant-role-{}", added.id),
    );
    click(cx, window, "project-role-admin");
    click(cx, window, "submit");
    assert_eq!(grant().unwrap().role, ProjectRole::Admin);
    shows(cx, window, "Invited person, Admin");
    click(cx, window, "settings-section-1");
    common::row_action(
        cx,
        window,
        &format!("grant-{}", added.id),
        &format!("grant-remove-{}", added.id),
    );
    click(cx, window, "submit");
    assert!(grant().is_none());
    assert!(!common::spoken(cx, window).contains("Invited person, Admin"));

    visit(cx, window, &shell, Route::Organisation(organisation));
    let promoted = member();
    installation
        .read(client.edit_organisation_member(
            organisation,
            pending.id,
            promoted.version,
            OrganisationMemberPatch {
                role: OrganisationRole::Member,
            },
        ))
        .unwrap();
    next_poll(cx);
    assert_eq!(member().role, OrganisationRole::Member);
    shows(cx, window, "Invited person, Member");
    common::row_action(
        cx,
        window,
        &format!("member-{}", pending.id),
        &format!("remove-{}", pending.id),
    );
    click(cx, window, "submit");
    let error = installation
        .read(client.get_organisation_member(organisation, pending.id))
        .unwrap_err();
    assert_eq!(error.code(), Some(&canaveral_sdk::ErrorCode::NotFound));
    assert!(!common::spoken(cx, window).contains("Invited person, Member"));
}
