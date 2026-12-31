//! The members of an organisation, their setup credentials and the audit of
//! those credentials, against a fake API with made-up data.

mod common;

use canaveral_console::{
    model::{errors, route::Route, text, text::members as words},
    screens::{change_dialog::Stage, organisation::OrganisationScreen},
    shell::Shell,
};
use canaveral_sdk::testing::FakeResponse;
use common::{
    ADA_IN_LAB, Fixture, GRACE, GRACE_SETUP, LAB, PENDING, click, dialog_open, open, operations,
    press, settle, spoken, visit,
};
use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{Value, json};

/// Example Works, where Ada Example is a member, not an owner.
const WORKS: &str = "7e000000-0000-4000-8000-000000000002";

/// Ada Example, signed in, on the screen of Example Lab, which she owns.
async fn on_lab(cx: &mut TestAppContext, fixture: &Fixture) -> (AnyWindowHandle, Entity<Shell>) {
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture.api.reply(
        "getOrganisation",
        FakeResponse::new(200, common::organisation()),
    );
    fixture.answer_owner_reads();
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(LAB.parse().unwrap()),
    );
    (window, shell)
}

fn screen(cx: &mut TestAppContext, shell: &Entity<Shell>, id: &str) -> Entity<OrganisationScreen> {
    cx.update(|cx| {
        shell
            .read(cx)
            .screens()
            .organisation(id.parse().unwrap())
            .expect("the organisation is on screen")
            .clone()
    })
}

fn stage(cx: &mut TestAppContext, shell: &Entity<Shell>) -> Stage {
    let screen = screen(cx, shell, LAB);
    cx.update(|cx| {
        let dialog = screen.read(cx).dialog().expect("a dialog is open");
        dialog.read(cx).stage().clone()
    })
}

/// The answers to what a change to the members reads again.
fn answer_reload(fixture: &Fixture) {
    fixture.api.reply(
        "getOrganisation",
        FakeResponse::new(200, common::organisation()),
    );
    fixture.answer_owner_reads();
    fixture
        .api
        .reply("getMe", FakeResponse::new(200, common::me()));
}

/// The last request of `operation`.
fn request(fixture: &Fixture, operation: &str) -> canaveral_sdk::testing::FakeRequest {
    fixture
        .api
        .requests()
        .into_iter()
        .rfind(|request| request.operation == operation)
        .unwrap_or_else(|| panic!("no {operation}"))
}

fn count(fixture: &Fixture, operation: &str) -> usize {
    operations(fixture)
        .iter()
        .filter(|sent| *sent == operation)
        .count()
}

fn member(id: &str, role: &str) -> Value {
    json!({
        "id": id, "createdAt": 1_765_800_000, "version": 1, "organisationId": LAB,
        "accountId": null, "displayName": null, "role": role,
    })
}

#[gpui_kit::test]
async fn an_owner_sees_the_members_and_the_audit(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_lab(cx, &fixture).await;
    assert_eq!(common::screen_title(cx, window), "Example Lab");
    let tree = spoken(cx, window);
    for expected in [
        "Ada Example, Owner",
        "Grace Example, Member",
        "Member not set up yet, Member",
        "Invited 15 December 2025",
        "Setup credential for Grace Example, Issued 15 December 2025",
        "More for Grace Example",
        "More for the setup credential for Grace Example",
        "Used 15 December 2025",
        "Setup credential for Member not set up yet, Issued 15 December 2025",
        words::EXPIRED,
        words::ADD,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    common::open_row_menu(cx, window, &format!("member-{GRACE}"));
    let menu = spoken(cx, window);
    for expected in ["Change the role of Grace Example", "Remove Grace Example"] {
        assert!(menu.contains(expected), "lacks {expected}: {menu}");
    }
    assert!(!menu.contains("New setup credential for Grace Example"));
    common::press(cx, window, &["escape"]);
    common::open_row_menu(cx, window, &format!("member-{PENDING}"));
    let menu = spoken(cx, window);
    assert!(menu.contains("New setup credential for Member not set up yet"));
    // A member who has set up their account needs no new credential.
    assert!(!tree.contains("New setup credential for Grace Example"));
    // Only an operator issues the first owner's setup.
    assert!(!tree.contains(words::FIRST_OWNER_SETUP), "{tree}");
}

#[gpui_kit::test]
async fn someone_who_is_not_an_owner_reads_no_members(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    let mut works = common::organisation();
    works["id"] = json!(WORKS);
    works["name"] = json!("Example Works");
    fixture
        .api
        .reply("getOrganisation", FakeResponse::new(200, works));
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(WORKS.parse().unwrap()),
    );
    assert!(spoken(cx, window).contains(words::OWNERS_ONLY));
    assert_eq!(count(&fixture, "listOrganisationMembers"), 0);
    assert_eq!(count(&fixture, "listSetupAudit"), 0);
}

#[gpui_kit::test]
async fn a_new_member_gets_a_setup_credential_shown_once(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    click(cx, window, "add-member");
    assert!(dialog_open(cx, window));
    // A role is needed, and nothing is sent without one.
    click(cx, window, "submit");
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHOICE_MISSING))
    );
    assert_eq!(count(&fixture, "createOrganisationMember"), 0);

    click(cx, window, "organisation-role-member");
    fixture.api.reply(
        "createOrganisationMember",
        FakeResponse::new(
            201,
            member("6a1b2c3d-0000-4000-8000-000000000006", "member"),
        )
        .header("canaveral-expires-at", "1765843200"),
    );
    answer_reload(&fixture);
    click(cx, window, "submit");

    let create = request(&fixture, "createOrganisationMember");
    assert!(create.operation_id.is_some());
    assert_eq!(create.body["role"], "member");
    let credential = create.body["setup"]["token"].as_str().unwrap().to_owned();
    assert!(credential.starts_with("cnv_setup_"), "{credential}");
    assert!(create.body["setup"]["id"].is_string());

    // The change dialog has made way for the credential, shown once.
    assert!(dialog_open(cx, window));
    let tree = spoken(cx, window);
    for expected in [
        credential.as_str(),
        words::SETUP_CREDENTIAL,
        text::dialogs::SHOWN_ONCE,
        "It expires on 16 December 2025, 00:00 UTC.",
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    click(cx, window, "copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(credential.as_str()));
    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
    assert!(!spoken(cx, window).contains(credential.as_str()));
    // The members, the audit and the organisation are read again.
    assert_eq!(count(&fixture, "listOrganisationMembers"), 2);
    assert_eq!(count(&fixture, "listSetupAudit"), 2);
    assert_eq!(count(&fixture, "getOrganisation"), 2);
}

#[gpui_kit::test]
async fn a_refused_member_shows_no_credential(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    click(cx, window, "add-member");
    click(cx, window, "organisation-role-owner");
    fixture.api.reply(
        "createOrganisationMember",
        FakeResponse::problem(403, "forbidden"),
    );
    click(cx, window, "submit");
    let credential = request(&fixture, "createOrganisationMember").body["setup"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(matches!(stage(cx, &shell), Stage::Editing(Some(_))));
    assert!(!spoken(cx, window).contains(credential.as_str()));
}

#[gpui_kit::test]
async fn a_role_changed_meanwhile_is_read_again(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    common::row_action(
        cx,
        window,
        &format!("member-{GRACE}"),
        &format!("change-role-{GRACE}"),
    );
    click(cx, window, "organisation-role-owner");
    fixture.api.reply(
        "editOrganisationMember",
        FakeResponse::problem(412, "version_conflict"),
    );
    answer_reload(&fixture);
    click(cx, window, "submit");
    let edit = request(&fixture, "editOrganisationMember");
    assert_eq!(edit.body, json!({ "role": "owner" }));
    assert_eq!(edit.expected_version, Some(2));
    assert!(edit.path.ends_with(GRACE), "{}", edit.path);
    assert_eq!(
        stage(cx, &shell),
        Stage::Editing(Some(errors::CHANGED_MEANWHILE))
    );
    assert_eq!(count(&fixture, "listOrganisationMembers"), 2);
    assert!(spoken(cx, window).contains(errors::CHANGED_MEANWHILE.what.as_ref()));
}

#[gpui_kit::test]
async fn the_last_owner_cannot_be_removed(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    common::row_action(
        cx,
        window,
        &format!("member-{ADA_IN_LAB}"),
        &format!("remove-{ADA_IN_LAB}"),
    );
    let tree = spoken(cx, window);
    assert!(tree.contains(words::REMOVE_INTRO), "{tree}");
    fixture.api.reply(
        "deleteOrganisationMember",
        FakeResponse::problem(409, "last_owner"),
    );
    click(cx, window, "submit");
    let delete = request(&fixture, "deleteOrganisationMember");
    assert_eq!(delete.expected_version, Some(1));
    assert_eq!(stage(cx, &shell), Stage::Editing(Some(errors::LAST_OWNER)));
    assert!(spoken(cx, window).contains(errors::LAST_OWNER.what.as_ref()));
    // A refusal reads nothing again.
    assert_eq!(count(&fixture, "listOrganisationMembers"), 1);

    // Another member is removed, and the members are read again.
    press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
    common::row_action(
        cx,
        window,
        &format!("member-{GRACE}"),
        &format!("remove-{GRACE}"),
    );
    fixture.api.reply(
        "deleteOrganisationMember",
        FakeResponse::new(204, Value::Null),
    );
    answer_reload(&fixture);
    click(cx, window, "submit");
    assert!(!dialog_open(cx, window));
    assert!(
        request(&fixture, "deleteOrganisationMember")
            .path
            .ends_with(GRACE)
    );
    assert_eq!(count(&fixture, "listOrganisationMembers"), 2);
}

#[gpui_kit::test]
async fn a_setup_credential_dialog_names_its_pending_member(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    common::row_action(
        cx,
        window,
        &format!("member-{PENDING}"),
        &format!("new-setup-{PENDING}"),
    );
    assert!(spoken(cx, window).contains(words::NEW_SETUP_INTRO));
    let organisation = screen(cx, &shell, LAB);
    cx.update(|cx| {
        let dialog = organisation.read(cx).dialog().unwrap();
        assert_eq!(dialog.read(cx).note()[0], "Member not set up yet");
    });
    fixture
        .api
        .reply("issueSetupCredential", FakeResponse::new(204, Value::Null));
    answer_reload(&fixture);
    click(cx, window, "submit");
    let issue = request(&fixture, "issueSetupCredential");
    assert_eq!(issue.body["memberId"], PENDING);
    let credential = issue.body["token"].as_str().unwrap().to_owned();
    // A new setup ID for each credential.
    assert!(issue.path.contains("/setup-credentials/"), "{}", issue.path);
    let tree = spoken(cx, window);
    assert!(tree.contains(&credential), "{tree}");
    // This answer carries no expiry, so none is made up.
    assert!(!tree.contains("It expires"), "{tree}");
    click(cx, window, "saved");
    assert!(!dialog_open(cx, window));
}

#[gpui_kit::test]
async fn only_an_operator_issues_the_first_owner_setup(cx: &mut TestAppContext) {
    let mut works = common::organisation();
    works["id"] = json!(WORKS);
    works["name"] = json!("Example Works");
    works["ownerSetup"] = json!("pending");

    // Someone who is not an operator is not offered it.
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture
        .api
        .reply("getOrganisation", FakeResponse::new(200, works.clone()));
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(WORKS.parse().unwrap()),
    );
    assert!(!spoken(cx, window).contains(words::FIRST_OWNER_SETUP));
    drop(fixture);

    // An operator is; a refusal says the organisation has its owner.
    let fixture = Fixture::signed_in();
    fixture.answer_operator();
    let (window, shell) = open(cx, fixture.connection()).await;
    settle(cx);
    fixture
        .api
        .reply("getOrganisation", FakeResponse::new(200, works));
    visit(
        cx,
        window,
        &shell,
        Route::Organisation(WORKS.parse().unwrap()),
    );
    click(cx, window, "first-owner-setup");
    fixture.api.reply(
        "issueFirstOwnerSetup",
        FakeResponse::problem(409, "first_owner_setup_complete"),
    );
    click(cx, window, "submit");
    let issue = request(&fixture, "issueFirstOwnerSetup");
    assert!(issue.body["id"].is_string());
    let credential = issue.body["token"].as_str().unwrap().to_owned();
    let wording = errors::code(&canaveral_sdk::ErrorCode::FirstOwnerSetupComplete);
    let tree = spoken(cx, window);
    assert!(tree.contains(wording.what.as_ref()), "{tree}");
    assert!(!tree.contains(&credential));
}

#[gpui_kit::test]
async fn nobody_is_called_a_former_member_before_the_members_are_read(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, shell) = on_lab(cx, &fixture).await;
    let tree = spoken(cx, window);
    assert!(
        tree.contains("Setup credential for Grace Example"),
        "{tree}"
    );
    fixture.api.reply(
        "listOrganisationMembers",
        FakeResponse::problem(403, "permission_denied"),
    );
    let screen = screen(cx, &shell, LAB);
    cx.update(|cx| {
        let members = screen.read(cx).members().unwrap().clone();
        members.update(cx, |members, cx| members.reload(cx));
    });
    settle(cx);
    let tree = spoken(cx, window);
    assert!(tree.contains("Setup credential for Member "), "{tree}");
    for wrong in ["former member", "not a member"] {
        assert!(!tree.contains(wrong), "{wrong}: {tree}");
    }
}

/// The card cuts off so long a name, so its details have all of it.
#[gpui_kit::test]
async fn an_invitation_of_a_former_member_says_whose_it_was(cx: &mut TestAppContext) {
    let gone = "6a1b2c3d-0000-4000-8000-0000000000ff";
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let mut audit = common::setup_audit();
    audit["items"][0]["memberId"] = json!(gone);
    let record = audit["items"][0].clone();
    for (operation, body) in [("listSetupAudit", audit), ("getSetupAudit", record)] {
        fixture.api.reply(operation, FakeResponse::new(200, body));
    }
    let (window, _) = on_lab(cx, &fixture).await;
    common::row_action(
        cx,
        window,
        &format!("audit-{GRACE_SETUP}"),
        &format!("audit-details-{GRACE_SETUP}"),
    );
    let tree = spoken(cx, window);
    let expected = format!("For: A former member ({gone})");
    assert!(tree.contains(&expected), "lacks {expected}: {tree}");
}

#[gpui_kit::test]
async fn an_audit_record_shows_its_details(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_lab(cx, &fixture).await;
    let record = common::setup_audit()["items"][0].clone();
    fixture
        .api
        .reply("getSetupAudit", FakeResponse::new(200, record));
    common::row_action(
        cx,
        window,
        &format!("audit-{GRACE_SETUP}"),
        &format!("audit-details-{GRACE_SETUP}"),
    );
    settle(cx);
    assert!(
        request(&fixture, "getSetupAudit")
            .path
            .ends_with(GRACE_SETUP)
    );
    let tree = spoken(cx, window);
    for expected in [
        "For: Grace Example",
        "Issued by: Ada Example",
        "Issued: 15 December 2025, 00:00 UTC",
        "Expires: 16 December 2025, 00:00 UTC",
        "Outcome: Used by Grace Example on 15 December 2025",
        GRACE_SETUP,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    common::open_row_menu(cx, window, &format!("audit-{GRACE_SETUP}"));
    let menu = spoken(cx, window);
    assert!(menu.contains("Hide the details of the setup credential for Grace Example"));
    common::press(cx, window, &["escape"]);
    // The same button closes them again.
    common::row_action(
        cx,
        window,
        &format!("audit-{GRACE_SETUP}"),
        &format!("audit-details-{GRACE_SETUP}"),
    );
    let tree = spoken(cx, window);
    assert!(!tree.contains("Issued by: Ada Example"), "{tree}");
    assert_eq!(count(&fixture, "getSetupAudit"), 1);
}

#[gpui_kit::test]
async fn a_role_is_chosen_from_the_keyboard(cx: &mut TestAppContext) {
    let fixture = Fixture::signed_in();
    fixture.answer_me();
    let (window, _) = on_lab(cx, &fixture).await;
    click(cx, window, "add-member");
    let tree = spoken(cx, window);
    for expected in [
        r#""role": "RadioGroup""#,
        r#""label": "Role""#,
        r#""label": "Owner""#,
        r#""label": "Member""#,
        words::ADD_INTRO,
    ] {
        assert!(tree.contains(expected), "lacks {expected}: {tree}");
    }
    // The dialog opens on its button. Shift-Tab goes back into the choice,
    // on its first option, and Down moves to and chooses the next.
    assert_eq!(common::focused(cx, window), words::ADD_SUBMIT);
    press(cx, window, &["shift-tab"]);
    assert_eq!(common::focused(cx, window), "Owner");
    press(cx, window, &["down"]);
    assert_eq!(common::focused(cx, window), "Member");
    fixture.api.reply(
        "createOrganisationMember",
        FakeResponse::new(
            201,
            member("6a1b2c3d-0000-4000-8000-000000000007", "member"),
        ),
    );
    answer_reload(&fixture);
    click(cx, window, "submit");
    assert_eq!(
        request(&fixture, "createOrganisationMember").body["role"],
        "member"
    );
    click(cx, window, "saved");
    // Escape closes a change dialog.
    click(cx, window, "add-member");
    press(cx, window, &["escape"]);
    assert!(!dialog_open(cx, window));
}

#[cfg(feature = "daemon-integration")]
#[path = "members/installed.rs"]
mod installed;
