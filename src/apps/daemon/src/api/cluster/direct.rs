//! The API of the system of one machine, answered by that machine. It has the
//! same routes and answers as on a control node. The caller showed a key that
//! this machine knows, so there is no account, and no other machine.

use super::{
    system::{asked, looked, own, replied, wants},
    *,
};
use crate::node_system::{self, Answer, AskFailure, Outcome, direct::Operator, runtimes};
use axum::{
    Router,
    extract::{Extension, FromRequestParts, Path},
    routing::{MethodFilter, on},
};
use std::{path::Path as FilePath, sync::Arc};

const SERVED: &[Endpoint] = &[
    Endpoint::NodeSystem,
    Endpoint::NodeServices,
    Endpoint::NodeLog,
    Endpoint::NodeHardware,
    Endpoint::RestartNode,
    Endpoint::ShutDownNode,
    Endpoint::UpdateNodeSystem,
    Endpoint::NodeUpdateSettings,
    Endpoint::NodeRuntimes,
    Endpoint::GoBackNodeSystem,
    Endpoint::RestartNodeService,
    Endpoint::NodeNetwork,
    Endpoint::SetNodeNetwork,
    Endpoint::KeepNodeNetwork,
];

/// `socket` is where the system of this machine takes requests.
pub fn machine_router(machine: Uuid, socket: &FilePath) -> Router {
    let socket: Arc<FilePath> = socket.into();
    let served = |&&(_, endpoint): &&Binding| SERVED.contains(&endpoint);
    let routes = BINDINGS.iter().filter(served);
    let router = routes.fold(Router::new(), |router, &(id, endpoint)| {
        let mut operations = canaveral_api::OPERATIONS.iter();
        let operation = operations
            .find(|operation| operation.id == id)
            .expect("every endpoint has an operation");
        let method = Method::from_bytes(operation.method.as_str().as_bytes())
            .expect("contract method is valid");
        let filter = MethodFilter::try_from(method).expect("routable method");
        let socket = socket.clone();
        router.route(
            operation.path,
            on(filter, move |Extension(operator), request| {
                answer(endpoint, machine, socket.clone(), operator, request)
            }),
        )
    });
    Router::new()
        .nest("/api/v1", router)
        .fallback(|| async { crate::ApiError::from(ErrorCode::NotFound) })
}

async fn answer(
    endpoint: Endpoint,
    machine: Uuid,
    socket: Arc<FilePath>,
    Operator(operator): Operator,
    request: Request,
) -> ApiResult<Response> {
    let (mut parts, body) = request.into_parts();
    let Path(ids) = Path::<Ids>::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| ErrorCode::InvalidRequest)?;
    if ids.node_id != Some(machine) {
        return Err(ErrorCode::NotFound.into());
    }
    let looks = parts.method == Method::GET;
    let request = if looks {
        wants(endpoint, parts.uri.query())?
    } else {
        let id = crate::api::operation_id(&parts.headers)?;
        asked(endpoint, id, Request::from_parts(parts, body)).await?
    };
    if !looks {
        tracing::info!(operator, ?request, "an operator asks something directly");
    }
    if let node_system::Request::ChooseRuntimes(choice) = &request {
        // A stopped virtual machine has its place here, and nothing on the
        // machine shows that.
        let needed = [runtimes::CONTAINERS, runtimes::VMS];
        let gone = |id: &&String| needed.contains(&id.as_str()) && !choice.runtimes.contains(id);
        if let Some(id) = choice.replaces.iter().find(gone) {
            return Ok(replied(&Outcome::Answered(Answer::InUse(format!(
                "{id}: only the cluster knows what still needs it. Take it away without --direct."
            )))));
        }
    }
    let outcome = match node_system::ask(&socket, request).await {
        Ok(answer) => Outcome::Answered(answer),
        Err(AskFailure::Absent) => Outcome::Undelivered,
        Err(AskFailure::Unanswered) => Outcome::Unanswered,
    };
    Ok(match (endpoint, outcome) {
        (Endpoint::NodeSystem, Outcome::Answered(Answer::Status(system))) => {
            own(machine, Some(*system))
        }
        (Endpoint::NodeSystem, _) => own(machine, None),
        (_, outcome) if looks => looked(machine, outcome),
        (_, outcome) => replied(&outcome),
    })
}
