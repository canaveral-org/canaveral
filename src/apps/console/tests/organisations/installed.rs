use std::fs;

use canaveral_console::api;
use canaveral_sdk::{
    stored::SessionStore,
    types::{OrganisationRole, OwnerSetup},
    ApiOrigin, CanaveralClient, ClientOptions, Credentials, Secret,
};
use gpui_kit::TestAppContext;

use super::common::{
    self,
    daemon::{set_up_account, Daemon},
};

/// The person who gets the setup credential owns the new organisation, and
/// the operator who made it does not.
#[gpui_kit::test]
async fn a_new_organisation_belongs_to_who_redeems_its_credential(cx: &mut TestAppContext) {
    let work = common::private_folder();
    let (daemon, address) = Daemon::start(work.path());
    let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
    let anonymous =
        CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous())).unwrap();
    let session_file = work.path().join("session.json");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let bootstrap = Secret::new(
            fs::read_to_string(work.path().join("state/operator-setup.token")).unwrap(),
        );
        let (_, token) = set_up_account(&anonymous, bootstrap.expose(), "Fixture operator").await;
        SessionStore::new(session_file.clone())
            .save(&origin, token.expose())
            .unwrap();
    });

    let connection = api::Connection::from_settings(api::Settings {
        api: Some(origin.to_string().into()),
        session_file: Some(session_file),
        ..api::Settings::default()
    });
    let (window, shell) = super::on_organisations_of(cx, connection).await;
    common::click(cx, window, "new-organisation");
    let field = cx.update(|cx| {
        let screen = shell.read(cx).screens().organisations().unwrap().read(cx);
        screen.dialog().unwrap().read(cx).fields()[0].clone()
    });
    common::retype(cx, window, &field, "Fixture organisation");
    common::click(cx, window, "owner-invited");
    common::click(cx, window, "submit");
    common::click(cx, window, "copy");
    let credential = cx.read_from_clipboard().and_then(|item| item.text());
    let credential = Secret::new(credential.expect("the setup credential is copied"));
    common::click(cx, window, "saved");
    let tree = common::spoken(cx, window);
    assert!(
        tree.contains("Fixture organisation, 1 member, 0 projects"),
        "{tree}"
    );
    // The operator is no member of it.
    let state = common::state(cx);
    let operator = state.me().expect("the operator stays signed in");
    assert!(operator.memberships.is_empty());

    runtime.block_on(async {
        let (owner, token) = set_up_account(&anonymous, credential.expose(), "First owner").await;
        let owned =
            anonymous.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());
        let me = owned
            .get_me()
            .await
            .expect("read the owner's account")
            .value()
            .unwrap()
            .value;
        assert_eq!(me.account.id, owner);
        assert_eq!(me.memberships.len(), 1);
        assert_eq!(me.memberships[0].role, OrganisationRole::Owner);
        let organisation = owned
            .get_organisation(me.memberships[0].organisation_id)
            .await
            .expect("read the owner's organisation")
            .value()
            .unwrap()
            .value;
        assert_eq!(organisation.name, "Fixture organisation");
        assert_eq!(organisation.owner_setup, OwnerSetup::Complete);
    });
    drop(daemon);
}
