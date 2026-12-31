use std::fs;

use canaveral_console::{api, model::route::Route};
use canaveral_sdk::{
    ApiOrigin, CanaveralClient, ClientOptions, CredentialKind, Credentials, Secret, Uuid,
    generate_credential,
    stored::SessionStore,
    types::{OrganisationPut, ProjectPut, SetupGrant},
};
use gpui_kit::TestAppContext;

use super::common::{
    self,
    daemon::{Daemon, create_organisation, set_up_account},
};

/// An operator sees every organisation, and may read the projects of their
/// own only. Another organisation comes first by name here.
#[gpui_kit::test]
async fn an_operator_starts_in_an_organisation_of_their_own(cx: &mut TestAppContext) {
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
        let (owner, token) =
            set_up_account(&anonymous, bootstrap.expose(), "Fixture operator").await;
        let operator =
            anonymous.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());
        SessionStore::new(session_file.clone())
            .save(&origin, token.expose())
            .unwrap();
        let own = create_organisation(&operator, owner, "Second organisation").await;
        operator
            .create_project(
                own,
                Uuid::new_v4(),
                ProjectPut {
                    first_owner_id: Uuid::new_v4(),
                    name: "Fixture project".into(),
                },
            )
            .await
            .expect("create the fixture project");
        // Someone else owns the organisation that is listed first.
        let setup = generate_credential(CredentialKind::Setup).unwrap();
        operator
            .create_organisation(
                Uuid::new_v4(),
                OrganisationPut {
                    first_owner_id: Uuid::new_v4(),
                    name: "First organisation".into(),
                    setup: Some(Some(SetupGrant {
                        id: Uuid::new_v4(),
                        token: setup.expose().to_owned(),
                        ttl_seconds: None,
                    })),
                },
            )
            .await
            .expect("create the other organisation");
        set_up_account(&anonymous, setup.expose(), "Fixture owner").await;
    });

    let connection = api::Connection::from_settings(api::Settings {
        api: Some(origin.to_string().into()),
        session_file: Some(session_file),
        ..api::Settings::default()
    });
    let (window, shell) = super::launch(cx, connection).await;
    assert_eq!(super::route(cx, &shell), Route::Projects);
    common::visit(cx, window, &shell, Route::Projects);
    common::settle(cx);
    let tree = common::spoken(cx, window);
    assert!(tree.contains("Organisation, Second organisation"), "{tree}");
    assert!(tree.contains("Open project Fixture project"), "{tree}");
    common::visit(cx, window, &shell, Route::VirtualMachines);
    common::settle(cx);
    let tree = common::spoken(cx, window);
    assert!(tree.contains("Project, Fixture project"), "{tree}");
    let empty = canaveral_console::model::text::vms::EMPTY;
    assert!(tree.contains(empty), "{tree}");
    drop(daemon);
}
