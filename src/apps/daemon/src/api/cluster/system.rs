//! getNodeSystem, restartNode and updateNodeSystem: the operating system of
//! one machine.

use super::*;
use crate::node_system::{Answer, Hub, Order, Outcome, System, CURRENT};
use axum::{response::IntoResponse, Json};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    node_id: Uuid,
    now: u64,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reported_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<System>,
}

input!(Start { boot_id: Uuid });

pub(super) async fn read<S: Store>(
    state: &State<S>,
    actor: Actor,
    ids: &Ids,
) -> ApiResult<Response> {
    diagnostics::require_operator(state, actor, Action::ReadNode).await?;
    let node = existing(state, actor, ids).await?;
    let now = crate::now();
    let heard = hub(state).and_then(|hub| hub.read(node));
    let (state, message) = match &heard {
        Some((_, at)) if at + CURRENT >= now => ("current", None),
        Some(_) => (
            "outdated",
            Some("The machine has not reported for a while. It may be off, restarting or cut off."),
        ),
        None => (
            "none",
            Some("The machine has not reported its operating system. Only Canaveral OS does."),
        ),
    };
    let (system, reported_at) = heard.unzip();
    Ok(Json(Report {
        node_id: node.node_id,
        now,
        state,
        reported_at,
        message,
        system,
    })
    .into_response())
}

/// Restarts or updates one machine, after the operator check.
pub(in crate::api) async fn change<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    actor: Actor,
    ids: &Ids,
    operation_id: Uuid,
    request: Request,
) -> ApiResult<Response> {
    let node = existing(state, actor, ids).await?;
    let Start { boot_id } = body(request).await?;
    let order = Order {
        boot_id,
        operation_id,
    };
    let request = match endpoint {
        Endpoint::RestartNode => crate::node_system::Request::Restart(order),
        Endpoint::UpdateNodeSystem => crate::node_system::Request::Update(order),
        _ => return Err(ErrorCode::Internal.into()),
    };
    // Who asked: the account, never the credential. This comes first, because
    // nothing after it runs when the caller goes away.
    let account = account(state, actor).await;
    tracing::info!(
        node_id = %node.node_id,
        %operation_id,
        account = account.map(tracing::field::display),
        ?request,
        "an operator asks something of a machine"
    );
    let outcome = match hub(state) {
        Some(hub) => hub.ask(node, request, crate::now()).await,
        None => Outcome::Unknown,
    };
    let (outcome, message) = describe(&outcome);
    tracing::info!(node_id = %node.node_id, %operation_id, outcome, "a machine was asked");
    Ok(Json(serde_json::json!({ "outcome": outcome, "message": message })).into_response())
}

fn describe(outcome: &Outcome) -> (&'static str, &'static str) {
    match outcome {
        Outcome::Answered(Answer::Accepted) => ("accepted", "The machine does it now."),
        Outcome::Answered(Answer::Changed) => (
            "changed",
            "The machine restarted since you looked. This request did nothing.",
        ),
        Outcome::Answered(Answer::Unsupported) => (
            "unsupported",
            "The operating system of this machine cannot do this. Nothing was done.",
        ),
        Outcome::Unknown => (
            "undelivered",
            "The machine has not reported its operating system in the last minute. This request did nothing.",
        ),
        Outcome::Answered(Answer::Busy) => (
            "busy",
            "The machine is about to restart already. Nothing was added.",
        ),
        Outcome::Answered(Answer::Refused) => {
            ("refused", "The machine could not start it. Nothing was done.")
        }
        Outcome::Undelivered => (
            "undelivered",
            "The machine did not collect the request. This request did nothing.",
        ),
        // A machine never answers a request with its status.
        Outcome::Unanswered | Outcome::Answered(Answer::Status(_)) => (
            "unknown",
            "The machine collected the request and did not answer. It may do it.",
        ),
    }
}

/// The node with its present incarnation, or not found.
async fn existing<S: Store>(state: &State<S>, actor: Actor, ids: &Ids) -> ApiResult<NodeActor> {
    let node = state
        .read(
            actor,
            QueryKind::Get(Subject::Object(Endpoint::Node.object(ids)?)),
        )
        .await?;
    let View::Resource(Resource::Node(node)) = node.value else {
        return Err(ErrorCode::Internal.into());
    };
    Ok(NodeActor {
        node_id: node.id,
        incarnation: node.cluster.incarnation,
    })
}

async fn account<S: Store>(state: &State<S>, actor: Actor) -> Option<Uuid> {
    match state.read(actor, QueryKind::Me).await.ok()?.value {
        View::Me(me) => Some(me.account.id),
        _ => None,
    }
}

fn hub<S: Store>(state: &State<S>) -> Option<&Hub> {
    state
        .diagnostics
        .as_ref()
        .map(|diagnostics| diagnostics.systems.as_ref())
}
