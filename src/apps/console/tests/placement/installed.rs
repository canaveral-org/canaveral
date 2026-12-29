use canaveral_sdk::{
    types::{HostRoleV1, NodePatch, PlacementDecision, PlacementDecisionBlockedReason},
    ExplainPlacementBucket, ExplainPlacementOptions,
};

use super::{common, fill, visit, Route, TestAppContext};
use common::daemon::{next_poll, shows, Installation};

#[gpui_kit::test]
async fn placement_explains_that_a_control_only_installation_cannot_run_a_vm(
    cx: &mut TestAppContext,
) {
    let installation = Installation::new();
    let (window, shell) = common::open(cx, installation.connection.clone()).await;
    common::settle(cx);
    visit(cx, window, &shell, Route::Placement);
    common::choose(cx, window, "role", "A virtual machine");
    common::choose(cx, window, "architecture", "ARM, 64-bit");
    fill(cx, window, &shell, &["1000", "1 GB", "1 GB", "0"]);
    common::click_far(cx, window, "explain");

    let explanation = installation
        .read(
            installation
                .client
                .explain_placement(ExplainPlacementOptions {
                    architecture: "aarch64".into(),
                    role: HostRoleV1::Vm,
                    bucket: ExplainPlacementBucket::Permanent,
                    cpu_millicores: 1000,
                    memory_bytes: 1_073_741_824,
                    disk_bytes: 1_073_741_824,
                    gpu_memory_bytes: 0,
                    organisation_id: None,
                    workload_kind: None,
                    preemptible: None,
                    failover: Some(false),
                    required_node: None,
                    excluded_nodes: Vec::new(),
                }),
        )
        .unwrap()
        .value()
        .unwrap()
        .value;
    assert!(
        matches!(explanation.decision, PlacementDecision::Blocked(ref decision)
        if decision.reason == PlacementDecisionBlockedReason::NoRole),
        "{explanation:?}"
    );
    shows(cx, window, "No machine would take it.");
    shows(
        cx,
        window,
        super::errors::code(&super::ErrorCode::NoRole).what.as_ref(),
    );

    let client = &installation.client;
    assert_eq!(explanation.nodes.len(), 1);
    let result = &explanation.nodes[0];
    assert!(
        matches!(&result.decision, PlacementDecision::Blocked(blocked)
        if blocked.reason == PlacementDecisionBlockedReason::NoRole)
    );
    let node = installation
        .read(client.get_node(result.node.node_id))
        .unwrap()
        .value()
        .unwrap()
        .value;
    let reason = "Would not take it. The node does not have the role this needs.";
    shows(cx, window, &format!("{}, {reason}", node.name));

    installation
        .read(client.edit_node(
            node.id,
            node.version,
            NodePatch {
                name: Some("Renamed during placement".into()),
                roles: None,
                budgets: None,
                tenancy: None,
            },
        ))
        .unwrap();
    let changed = installation
        .read(client.get_node(node.id))
        .unwrap()
        .value()
        .unwrap()
        .value;
    next_poll(cx);
    shows(cx, window, &format!("{}, {reason}", changed.name));
}
