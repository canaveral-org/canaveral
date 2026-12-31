use canaveral_sdk::{
    CredentialKind, Credentials, Error, ErrorCode, GetServiceLogsOptions, GetServiceOptions, Uuid,
    generate_credential,
    types::{
        CanvasKind, CanvasPlace, DatabaseBinding, DatabaseSpec, OrganisationMemberPut,
        OrganisationRole, PermanentManagement, PermanentPatch, PermanentWriteManager,
        PermanentWriteManagerDirect, PermanentWriteManagerStack, ProjectCanvas, ProjectMemberPatch,
        ProjectMemberPut, ProjectRole, RouteWrite, ServiceWrite, SetupGrant,
    },
};

use super::{TestAppContext, common, json};
use common::daemon::{Installation, service_spec, set_up_account};

fn check<T>(
    action: &str,
    member: Result<T, Error>,
    admin: Result<T, Error>,
    denial: ErrorCode,
) -> T {
    assert_eq!(
        member.err().and_then(|error| error.code().cloned()),
        Some(denial),
        "{action} as a project member",
    );
    admin.unwrap_or_else(|error| panic!("{action} as a project admin: {:?}", error.code()))
}

#[gpui_kit::test]
async fn the_daemon_checks_canvas_operations_for_a_member_and_an_admin(_: &mut TestAppContext) {
    let lab = Installation::new();
    let admin = &lab.client;
    let organisation = lab.organisation();
    let project = lab.project(organisation);
    let account = Uuid::new_v4();
    let setup = generate_credential(CredentialKind::Setup).unwrap();
    lab.read(admin.create_organisation_member(
        organisation,
        account,
        OrganisationMemberPut {
            role: OrganisationRole::Member,
            setup: SetupGrant {
                id: Uuid::new_v4(),
                token: setup.expose().to_owned(),
                ttl_seconds: None,
            },
        },
    ))
    .unwrap();
    let anonymous = admin.with_credentials(Credentials::anonymous());
    let (_, token) = lab.read(set_up_account(&anonymous, setup.expose(), "Canvas member"));
    let viewer = admin.with_credentials(Credentials::bearer(token.expose().to_owned()).unwrap());
    let seat = Uuid::new_v4();
    let seat_version = lab
        .read(admin.create_project_member(
            organisation,
            project,
            seat,
            ProjectMemberPut {
                organisation_member_id: account,
                role: ProjectRole::Member,
            },
        ))
        .unwrap()
        .value()
        .unwrap()
        .value
        .version;

    check(
        "read the project drawing",
        lab.read(viewer.get_project_canvas(organisation, project)),
        lab.read(admin.get_project_canvas(organisation, project)),
        ErrorCode::Forbidden,
    );
    let service = Uuid::new_v4();
    let mut spec = service_spec();
    let body = ServiceWrite {
        manager: Some(PermanentWriteManager::Stack(PermanentWriteManagerStack {
            id: Uuid::new_v4(),
            kind: "stack".into(),
        })),
        spec: serde_json::from_value(spec.clone()).unwrap(),
    };
    check(
        "create a service",
        lab.read(viewer.create_service(organisation, project, service, body.clone())),
        lab.read(admin.create_service(organisation, project, service, body)),
        ErrorCode::Forbidden,
    );
    let read_service = || {
        lab.read(admin.get_service(organisation, project, service, GetServiceOptions::default()))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let created = read_service();
    let logs = GetServiceLogsOptions {
        replica: None,
        cursor: None,
    };
    check(
        "read the service logs",
        lab.read(viewer.get_service_logs(organisation, project, service, logs.clone())),
        lab.read(admin.get_service_logs(organisation, project, service, logs)),
        ErrorCode::NotFound,
    );
    let places = ProjectCanvas {
        places: vec![CanvasPlace {
            id: service,
            kind: CanvasKind::Service,
            x: 64,
            y: 80,
        }],
    };
    check(
        "move the service on the drawing",
        lab.read(viewer.place_canvas_blocks(organisation, project, places.clone())),
        lab.read(admin.place_canvas_blocks(organisation, project, places)),
        ErrorCode::Forbidden,
    );
    let management = PermanentManagement {
        manager: PermanentWriteManager::Direct(PermanentWriteManagerDirect {
            kind: "direct".into(),
        }),
    };
    let direct = check(
        "take over the stack service",
        lab.read(viewer.manage_service(
            organisation,
            project,
            service,
            created.version,
            management.clone(),
        )),
        lab.read(admin.manage_service(organisation, project, service, created.version, management)),
        ErrorCode::NotFound,
    )
    .value()
    .unwrap()
    .value;
    spec["workload"]["config"]["internetAccess"] = json!(false);
    let changed = PermanentPatch {
        manager: None,
        spec: serde_json::from_value(spec).unwrap(),
    };
    check(
        "edit the service",
        lab.read(viewer.edit_service(
            organisation,
            project,
            service,
            direct.version,
            changed.clone(),
        )),
        lab.read(admin.edit_service(organisation, project, service, direct.version, changed)),
        ErrorCode::NotFound,
    );

    let database = Uuid::new_v4();
    let database_spec: DatabaseSpec =
        serde_json::from_value(json!({"name":"fixture-db","engine":"sqlite"})).unwrap();
    lab.read(admin.create_database(organisation, project, database, database_spec))
        .unwrap();
    let read_database = || {
        lab.read(admin.get_database(organisation, project, database))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    let database_record = read_database();
    let binding = DatabaseBinding {
        service_id: Some(service),
    };
    check(
        "connect the service to its database",
        lab.read(viewer.bind_database(
            organisation,
            project,
            database,
            database_record.version,
            binding.clone(),
        )),
        lab.read(admin.bind_database(
            organisation,
            project,
            database,
            database_record.version,
            binding,
        )),
        ErrorCode::NotFound,
    );
    let bound = read_database();
    assert_eq!(bound.service_id, Some(service));

    let address = Uuid::new_v4();
    let route: RouteWrite = serde_json::from_value(json!({
        "spec": { "name": "fixture-address", "schemaVersion": 1,
            "workload": { "kind": "route", "config": {
                "audience": "public",
                "listener": { "kind": "https", "hostname": "fixture.example.com" },
                "backend": { "kind": "service", "serviceId": service, "port": "http" }
            }}}
    }))
    .unwrap();
    check(
        "create a public address for the service",
        lab.read(viewer.create_route(organisation, project, address, route.clone())),
        lab.read(admin.create_route(organisation, project, address, route)),
        ErrorCode::Forbidden,
    );
    let public = lab
        .read(admin.get_route(organisation, project, address))
        .unwrap()
        .value()
        .unwrap()
        .value;
    lab.read(admin.delete_route(organisation, project, address, public.version))
        .unwrap();
    lab.read(admin.bind_database(
        organisation,
        project,
        database,
        bound.version,
        DatabaseBinding { service_id: None },
    ))
    .unwrap();
    let version = read_service().version;
    check(
        "remove the service",
        lab.read(viewer.delete_service(organisation, project, service, version)),
        lab.read(admin.delete_service(organisation, project, service, version)),
        ErrorCode::NotFound,
    );
    let promotion = ProjectMemberPatch {
        role: ProjectRole::Admin,
    };
    let promoted = check(
        "decide who is a project admin",
        lab.read(viewer.edit_project_member(
            organisation,
            project,
            seat,
            seat_version,
            promotion.clone(),
        )),
        lab.read(admin.edit_project_member(organisation, project, seat, seat_version, promotion)),
        ErrorCode::NotFound,
    )
    .value()
    .unwrap()
    .value;
    assert_eq!(promoted.role, ProjectRole::Admin);
    assert!(
        lab.read(viewer.get_project_canvas(organisation, project))
            .is_ok()
    );
}
