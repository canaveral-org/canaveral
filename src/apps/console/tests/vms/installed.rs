use canaveral_sdk::{
    types::{OwnSystemImageSpec, OwnSystemImageSpecFormat, PermanentPatch, PermanentState},
    ErrorCode, ListOptions, Uuid,
};
use serde_json::json;

use super::{click, common, field, list_dialog, retype, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, wait_for_screen, Installation};

#[gpui_kit::test]
async fn vm_specs_can_be_created_edited_and_deleted_without_booting(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let server = &installation.client;
    let image = Uuid::new_v4();
    installation
        .read(server.add_system_image(
            organisation,
            project,
            image,
            OwnSystemImageSpec {
                name: "Fixture system image".into(),
                architecture: canaveral_sdk::types::OwnSystemImageSpecArchitecture::Aarch64,
                source: "https://images.example.invalid/base.qcow2".into(),
                checksum: format!("sha256:{}", "ab".repeat(32)),
                download_bytes: None,
                format: OwnSystemImageSpecFormat::Qcow2,
            },
        ))
        .unwrap();
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::VirtualMachines);
    click(cx, window, "new-vm-json");
    let dialog = list_dialog(cx, &shell);
    let input = field(cx, &dialog, 0);
    let mut spec = json!({
        "name": "Name with spaces", "schemaVersion": 1,
        "workload": { "kind": "vm", "config": {
            "architecture": "aarch64", "boot": { "platform": "linux", "image": { "id": image } },
            "resources": { "cpuMillicores": 1000, "memoryBytes": 1073741824, "diskBytes": 2147483648_u64, "gpuMemoryBytes": 0 },
            "secrets": [], "volumes": []
        }}
    });
    retype(cx, window, &input, &spec.to_string());
    click(cx, window, "submit");
    shows(
        cx,
        window,
        canaveral_console::model::errors::code(&ErrorCode::InvalidRequest)
            .what
            .as_ref(),
    );
    spec["name"] = json!("fixture-vm");
    retype(cx, window, &input, &spec.to_string());
    click(cx, window, "submit");
    let vms = installation
        .read(server.list_vms(organisation, project, ListOptions::default()))
        .unwrap()
        .value()
        .unwrap()
        .value
        .items;
    assert_eq!(vms.len(), 1, "{:?}", super::stage(cx, &dialog));
    let id = vms[0].id;
    let read = || {
        installation
            .read(server.get_vm(organisation, project, id))
            .unwrap()
            .value()
            .unwrap()
            .value
    };
    assert_eq!(read().spec.name, "fixture-vm");
    shows(cx, window, "Open virtual machine fixture-vm");
    click(cx, window, format!("open-{id}"));
    click(cx, window, "edit");
    let input = cx.update(|cx| {
        let detail = shell
            .read(cx)
            .screens()
            .vm(organisation, project, id)
            .unwrap()
            .read(cx);
        detail.dialog().unwrap().read(cx).fields()[0].clone()
    });
    retype(cx, window, &input, "renamed-vm");
    click(cx, window, "submit");
    let changed = read();
    assert_eq!(changed.spec.name, "renamed-vm");
    assert_eq!(common::screen_title(cx, window), changed.spec.name);

    let mut spec = serde_json::to_value(changed.spec).unwrap();
    spec["name"] = json!("sdk-vm");
    installation
        .read(server.edit_vm(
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
    assert_eq!(common::screen_title(cx, window), read().spec.name);
    click(cx, window, "delete");
    click(cx, window, "submit");
    assert_eq!(
        cx.update(|cx| shell.read(cx).route()),
        Route::VirtualMachines
    );
    match installation.read(server.get_vm(organisation, project, id)) {
        Ok(response) => assert_eq!(
            response.value().unwrap().value.state,
            PermanentState::Deleting
        ),
        Err(error) => assert_eq!(error.code(), Some(&ErrorCode::NotFound)),
    }
    let name = "sdk-vm";
    wait_for_screen(cx, &format!("{name} to disappear"), |cx| {
        !common::walk::Tree::read(cx, window)
            .nodes
            .iter()
            .any(|node| node.role != "Status" && node.name.contains(name))
    });
}
