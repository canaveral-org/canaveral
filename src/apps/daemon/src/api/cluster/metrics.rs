//! listNodeMetrics and getNodeMetrics: what machines really use.

use super::*;
use crate::metrics::{describe_machine, options, Hub};
use axum::{response::IntoResponse, Json};

pub(super) async fn all<S: Store>(
    state: &State<S>,
    actor: Actor,
    query: Option<&str>,
) -> ApiResult<Response> {
    diagnostics::require_operator(state, actor, Action::ReadNode).await?;
    let options = options(query)?;
    let (unheard, now) = (Hub::default(), crate::now());
    let hub = hub(state, &unheard);
    let mut nodes = Vec::new();
    let mut after = None;
    loop {
        let page = state
            .read(
                actor,
                QueryKind::List {
                    collection: Collection::Nodes,
                    after,
                    limit: canaveral_domain::MAX_PAGE_SIZE,
                },
            )
            .await?;
        let View::Page(page) = page.value else {
            return Err(ErrorCode::Internal.into());
        };
        for item in &page.items {
            let Resource::Node(node) = item else {
                return Err(ErrorCode::Internal.into());
            };
            nodes.push(describe_machine(hub, node, options, now));
        }
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    Ok(Json(serde_json::json!({ "nodes": nodes })).into_response())
}

pub(super) async fn one<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
    query: Option<&str>,
) -> ApiResult<Response> {
    diagnostics::require_operator(state, actor, Action::ReadNode).await?;
    let options = options(query)?;
    let node = state
        .read(
            actor,
            QueryKind::Get(Subject::Object(Endpoint::Node.object(ids)?)),
        )
        .await?;
    let View::Resource(Resource::Node(node)) = node.value else {
        return Err(ErrorCode::Internal.into());
    };
    let unheard = Hub::default();
    let report = describe_machine(hub(state, &unheard), &node, options, crate::now());
    Ok(Json(report).into_response())
}

/// What this control node heard, or nothing on a server without machines.
fn hub<'a, S: Store>(state: &'a State<S>, unheard: &'a Hub) -> &'a Hub {
    state
        .diagnostics
        .as_ref()
        .map_or(unheard, |diagnostics| diagnostics.metrics.as_ref())
}
