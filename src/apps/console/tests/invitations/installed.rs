use std::{fs, net::TcpStream, time::Duration};

use crate::common::private_folder;
use canaveral_console::{api, model::route::Route};
use canaveral_sdk::{
    generate_credential,
    stored::SessionStore,
    types::{Id, OrganisationMember, OrganisationMemberPut, OrganisationRole, SetupGrant},
    ApiOrigin, CanaveralClient, ClientOptions, CredentialKind, Credentials, Secret, Uuid,
};
use gpui_kit::TestAppContext;

use super::common::daemon::{create_organisation, set_up_account, Daemon};

async fn invite_member(operator: &CanaveralClient, organisation: Id) -> (Id, Secret) {
    let invitation = generate_credential(CredentialKind::Setup).unwrap();
    let member_id = Uuid::new_v4();
    let member: OrganisationMember = operator
        .create_organisation_member(
            organisation,
            member_id,
            OrganisationMemberPut {
                role: OrganisationRole::Member,
                setup: SetupGrant {
                    id: Uuid::new_v4(),
                    token: invitation.expose().to_owned(),
                    ttl_seconds: None,
                },
            },
        )
        .await
        .unwrap_or_else(|_| panic!("issue the fixture invitation"))
        .decode()
        .unwrap();
    assert_eq!(member.account_id, None);
    (member_id, invitation)
}

#[gpui_kit::test]
async fn accepting_a_real_invitation_updates_account_membership(cx: &mut TestAppContext) {
    let work = private_folder();
    let (daemon, address) = Daemon::start(work.path());
    let origin = ApiOrigin::new(format!("http://{address}").parse().unwrap()).unwrap();
    let anonymous =
        CanaveralClient::new(ClientOptions::new(origin.clone(), Credentials::anonymous())).unwrap();
    let session_file = work.path().join("session.json");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (operator, invitee, organisation) = runtime.block_on(async {
        let bootstrap = Secret::new(
            fs::read_to_string(work.path().join("state/operator-setup.token")).unwrap(),
        );
        let (owner, token) =
            set_up_account(&anonymous, bootstrap.expose(), "Fixture operator").await;
        let operator =
            anonymous.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());

        let existing = create_organisation(&operator, owner, "Existing organisation").await;
        let (_, setup) = invite_member(&operator, existing).await;
        let (invitee, token) = set_up_account(&anonymous, setup.expose(), "Fixture invitee").await;
        SessionStore::new(session_file.clone())
            .save(&origin, token.expose())
            .unwrap();

        let organisation = create_organisation(&operator, owner, "Target organisation").await;
        (operator, invitee, organisation)
    });

    let connection = api::Connection::from_settings(api::Settings {
        api: Some(origin.to_string().into()),
        session_file: Some(session_file),
        ..api::Settings::default()
    });
    let (window, shell) = super::common::open(cx, connection).await;
    super::common::settle(cx);
    super::common::visit(cx, window, &shell, Route::Account);
    let before = super::common::state(cx);
    let account = before.me().expect("signed-in fixture invitee");
    assert_eq!(account.account.id, invitee);
    assert_eq!(account.memberships.len(), 1);
    assert_ne!(account.memberships[0].organisation_id, organisation);
    assert!(super::common::spoken(cx, window).contains("Existing organisation, Member"));

    let (member_id, invitation) = runtime.block_on(invite_member(&operator, organisation));
    super::open_invitation_dialog(cx, window, &shell, invitation.expose());
    drop(invitation);
    super::common::click(cx, window, "submit");
    assert!(
        !super::common::dialog_open(cx, window),
        "the invitation dialog should close"
    );
    assert!(super::common::spoken(cx, window).contains("Target organisation, Member"));

    let member = runtime.block_on(async {
        operator
            .get_organisation_member(organisation, member_id)
            .await
            .expect("read the resulting membership from the daemon")
            .value()
            .unwrap()
            .value
    });
    assert_eq!(member.account_id, Some(invitee));
    assert_eq!(member.organisation_id, organisation);
    assert_eq!(member.role, OrganisationRole::Member);
    let updated = super::common::state(cx);
    let account = updated.me().expect("the invitee stays signed in");
    assert_eq!(account.account.id, invitee);
    assert!(account.memberships.contains(&member));

    drop(daemon);
    let connection = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    assert_eq!(
        connection.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    work.close()
        .expect("remove the daemon's temporary state and session");
}
