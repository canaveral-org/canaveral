//! getServiceMetrics: what each copy of a service really uses.
//!
//! It asks for the same access as the output of the service. Which machine
//! holds a copy comes from committed state, never from what a machine sent.

use super::output::{placement_routes, read};
use crate::{
    api::*,
    metrics::{describe_copy, options, Hub},
};
use std::collections::BTreeMap;

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    object: Object,
    query: Option<&str>,
) -> ApiResult<Response> {
    let options = options(query)?;
    let service = read(state, actor, QueryKind::ServiceOutput(object)).await?;
    let routes = placement_routes(state, object, &service).await;
    let mut machines = BTreeMap::new();
    for (node, _) in routes.values() {
        if machines.contains_key(node) {
            continue;
        }
        let found = state
            .read(
                Actor::Internal,
                QueryKind::LocalNode {
                    node_id: node.node_id,
                },
            )
            .await?;
        if let View::Resource(Resource::Node(found)) = found.value {
            // Another enrolment of the machine does not hold this copy.
            if found.cluster.incarnation == node.incarnation {
                machines.insert(*node, found);
            }
        }
    }
    let (unheard, now) = (Hub::default(), now());
    let hub = state
        .diagnostics
        .as_ref()
        .map_or(&unheard, |diagnostics| diagnostics.metrics.as_ref());
    let copies: Vec<_> = service
        .replica_steps
        .iter()
        .map(|step| {
            let node_id = match step.remote_placement {
                RemotePlacementStep::Placed { node_id } => Some(node_id),
                _ => None,
            };
            let place = routes
                .get(&step.replica)
                .and_then(|(node, slot)| Some((machines.get(node)?, *slot)));
            describe_copy(hub, step.replica, node_id, place, options, now)
        })
        .collect();
    Ok(Json(json!({ "now": now, "copies": copies })).into_response())
}
