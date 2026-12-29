use canaveral_sdk::{
    types::{EphemeralRequestRefusal, EphemeralState},
    Body, Uuid,
};
use serde_json::json;

use super::{common, visit, words, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn the_queue_explains_a_request_refused_without_an_executor(cx: &mut TestAppContext) {
    let installation = Installation::new();
    let organisation = installation.organisation();
    let project = installation.project(organisation);
    let client = &installation.client;
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Queue);

    let id = Uuid::new_v4();
    let image = "fixture/sandbox";
    installation.read(client.submit_ephemeral(organisation, project, id, Body::raw(json!({
        "kind": "linux_sandbox", "workloadKind": "general",
        "image": image, "imageSource": "installation", "architecture": "aarch64",
        "resources": { "cpuMillicores": 1000, "memoryBytes": 1073741824, "diskBytes": 1073741824, "gpuMemoryBytes": 0 },
        "durationSeconds": 3600, "access": [], "priority": 1, "preemptible": false
    })))).unwrap();
    let refused = installation
        .read(client.get_ephemeral(organisation, project, id))
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert_eq!(refused.state, EphemeralState::Refused);
    assert_eq!(
        refused.refusal,
        Some(EphemeralRequestRefusal::EphemeralUnsatisfiable)
    );
    assert!(refused.lease.is_none());
    let queue = installation
        .read(client.get_ephemeral_queue())
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert_eq!(queue.waiting, 0);
    next_poll(cx);
    shows(cx, window, &words::waiting(queue.waiting));
    common::click(cx, window, format!("open-{id}"));
    shows(cx, window, words::NO_LEASE);
    shows(
        cx,
        window,
        "no machine of the installation could ever take it",
    );
}
