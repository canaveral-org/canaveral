//! getNodeSystem and what an operator can ask of the operating system of one
//! machine: restartNode, shutDownNode, updateNodeSystem, setNodeUpdateSettings,
//! setNodeRuntimes, goBackNodeSystem, restartNodeService, setNodeNetwork and keepNodeNetwork.
//! listNodeServices, readNodeLog, getNodeHardware and getNodeNetwork ask it to
//! look.

use super::*;
use crate::node_system::{
    Answer, CURRENT, GoBack, Hours, Hub, Install, Order, Outcome, ServiceOrder, System, Track,
    UpdateSettings, details::LogRequest, network, runtimes,
};
use axum::{Json, response::IntoResponse};
use canaveral_domain::{HeldWork, WorkKind};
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
input!(Settings {
    boot_id: Uuid,
    track: Track,
    install: Option<Install>,
    night_hours: Option<Hours>,
    take_older: Option<bool>,
});
input!(Runtimes {
    boot_id: Uuid,
    replaces: Vec<String>,
    runtimes: Vec<String>,
});
input!(Named {
    service: String,
    start_id: Option<String>,
});
input!(NewNetwork {
    boot_id: Uuid,
    settings: Option<network::Settings>,
});
input!(KeptNetwork { change_id: Uuid });
input!(Previous {
    boot_id: Uuid,
    version: String,
});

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

/// Asks one machine about itself. Nothing of the answer stays here.
pub(super) async fn look<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    actor: Actor,
    ids: &Ids,
    query: Option<&str>,
) -> ApiResult<Response> {
    diagnostics::require_operator(state, actor, Action::ReadNode).await?;
    let node = existing(state, actor, ids).await?;
    let request = wants(endpoint, query)?;
    let outcome = match hub(state) {
        Some(hub) => hub.ask(node, request, crate::now()).await,
        None => Outcome::Unknown,
    };
    Ok(looked(node.node_id, outcome))
}

/// The report of the machine that answers this itself.
pub(super) fn own(node_id: Uuid, system: Option<System>) -> Response {
    let now = crate::now();
    Json(Report {
        node_id,
        now,
        state: if system.is_some() { "current" } else { "none" },
        reported_at: system.is_some().then_some(now),
        message: match system {
            Some(_) => None,
            None => Some("The operating system of this machine does not answer."),
        },
        system,
    })
    .into_response()
}

/// What a read asks of a machine.
pub(super) fn wants(
    endpoint: Endpoint,
    query: Option<&str>,
) -> ApiResult<crate::node_system::Request> {
    use crate::node_system::Request as Ask;
    Ok(match endpoint {
        Endpoint::NodeSystem => Ask::Status {},
        Endpoint::NodeServices => Ask::Services {},
        Endpoint::NodeLog => Ask::Log(log_request(query)?),
        Endpoint::NodeHardware => Ask::Hardware {},
        Endpoint::NodeNetwork => Ask::Network {},
        _ => return Err(ErrorCode::Internal.into()),
    })
}

/// What a machine showed, as an answer of the API.
pub(super) fn looked(node_id: Uuid, outcome: Outcome) -> Response {
    let mut reply = serde_json::json!({ "nodeId": node_id, "outcome": "answered" });
    match outcome {
        Outcome::Answered(Answer::Services(services)) => {
            reply["services"] = serde_json::json!(services);
        }
        Outcome::Answered(Answer::Log(log)) => reply["lines"] = serde_json::json!(log.lines),
        Outcome::Answered(Answer::Hardware(hardware)) => {
            reply["hardware"] = serde_json::json!(hardware);
        }
        Outcome::Answered(Answer::Network(network)) => {
            reply["network"] = serde_json::json!(network);
        }
        outcome => {
            let (outcome, message) = match outcome {
                Outcome::Answered(Answer::Unsupported) => (
                    "unsupported",
                    "The operating system of this machine cannot show this.",
                ),
                Outcome::Answered(Answer::Refused) => {
                    ("refused", "The machine could not look at this.")
                }
                Outcome::Unknown => (
                    "undelivered",
                    "The machine has not reported its operating system in the last minute.",
                ),
                Outcome::Undelivered => {
                    ("undelivered", "The machine did not collect the question.")
                }
                _ => ("unknown", "The machine did not answer in time."),
            };
            reply["outcome"] = outcome.into();
            reply["message"] = message.into();
        }
    }
    Json(reply).into_response()
}

fn log_request(query: Option<&str>) -> ApiResult<LogRequest> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Options {
        service: Option<String>,
        lines: Option<u16>,
    }
    let options: Options = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let request = LogRequest {
        service: options.service,
        lines: options.lines.unwrap_or(100),
    };
    if !request.valid() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(request)
}

/// Asks one machine for a change, after the operator check.
pub(in crate::api) async fn change<S: Store>(
    state: &State<S>,
    endpoint: Endpoint,
    actor: Actor,
    ids: &Ids,
    operation_id: Uuid,
    request: Request,
) -> ApiResult<Response> {
    let node = existing(state, actor, ids).await?;
    let request = asked(endpoint, operation_id, request).await?;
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
    let outcome = match (held(state, actor, node, &request).await?, hub(state)) {
        (Some(why), _) => Outcome::Answered(Answer::InUse(why)),
        (None, Some(hub)) => hub.ask(node, request, crate::now()).await,
        (None, None) => Outcome::Unknown,
    };
    let word = describe(&outcome).0;
    tracing::info!(node_id = %node.node_id, %operation_id, outcome = word, "a machine was asked");
    Ok(replied(&outcome))
}

/// Why the cluster lets no runtime go that this request takes out. What goes
/// is what the request says it replaces, because the last report can be older
/// than the last choice, and the machine refuses any other. The machine then
/// still looks at what runs there.
async fn held<S: Store>(
    state: &State<S>,
    actor: Actor,
    node: NodeActor,
    request: &crate::node_system::Request,
) -> ApiResult<Option<String>> {
    let crate::node_system::Request::ChooseRuntimes(choice) = request else {
        return Ok(None);
    };
    let known = hub(state)
        .and_then(|hub| hub.read(node))
        .and_then(|(system, _)| system.runtimes)
        .unwrap_or_default();
    let mut gone: Vec<(&str, &str)> = known
        .iter()
        .filter(|runtime| runtime.state == "active" || choice.replaces.contains(&runtime.id))
        .map(|runtime| {
            (
                &*runtime.id,
                runtime.title.as_ref().unwrap_or(&runtime.id).as_str(),
            )
        })
        .collect();
    for id in &choice.replaces {
        if !gone.iter().any(|(known, _)| known == id) {
            gone.push((id, id));
        }
    }
    gone.retain(|(id, _)| !choice.runtimes.iter().any(|stays| stays == id));
    if gone.is_empty() {
        return Ok(None);
    }
    let query = QueryKind::NodeWork {
        node_id: node.node_id,
    };
    let View::NodeWork(held) = state.read(actor, query).await?.value else {
        return Err(ErrorCode::Internal.into());
    };
    Ok(gone.iter().find_map(|(id, title)| keeps(id, title, &held)))
}

/// Why the runtime `id` has to stay, or `None` when nothing needs it.
fn keeps(id: &str, title: &str, held: &HeldWork) -> Option<String> {
    let needs: fn(&WorkKind) -> bool = match id {
        runtimes::CONTAINERS => |kind| matches!(kind, WorkKind::App),
        runtimes::VMS => |kind| !matches!(kind, WorkKind::App),
        // No work of the cluster runs in any other one.
        _ => return None,
    };
    let work: Vec<_> = held.work.iter().filter(|work| needs(&work.kind)).collect();
    if work.is_empty() {
        // New work could come before the machine restarts.
        return (!held.draining)
            .then(|| format!("{title}: this machine still takes new work. Drain it first."));
    }
    let mut names: Vec<_> = work
        .iter()
        .filter_map(|work| work.name.as_deref())
        .collect();
    names.sort_unstable();
    names.dedup();
    let more = if names.len() > 5 { " and more" } else { "" };
    names.truncate(5);
    let names = if names.is_empty() {
        String::new()
    } else {
        format!(", for {}{more}", names.join(", "))
    };
    let count = match work.len() {
        1 => "1 place".to_owned(),
        count => format!("{count} places"),
    };
    Some(format!(
        "{title}: this machine still holds {count} for work that needs it{names}. Drain the machine, and delete or move what stays."
    ))
}

/// What became of a request, as an answer of the API.
pub(super) fn replied(outcome: &Outcome) -> Response {
    let (outcome, message) = describe(outcome);
    Json(serde_json::json!({ "outcome": outcome, "message": message })).into_response()
}

/// What the body of this request asks of a machine.
pub(super) async fn asked(
    endpoint: Endpoint,
    operation_id: Uuid,
    request: Request,
) -> ApiResult<crate::node_system::Request> {
    use crate::node_system::Request as Ask;
    Ok(match endpoint {
        Endpoint::RestartNode | Endpoint::ShutDownNode | Endpoint::UpdateNodeSystem => {
            let Start { boot_id } = body(request).await?;
            let order = Order {
                boot_id,
                operation_id,
            };
            match endpoint {
                Endpoint::RestartNode => Ask::Restart(order),
                Endpoint::ShutDownNode => Ask::ShutDown(order),
                _ => Ask::Update(order),
            }
        }
        Endpoint::NodeUpdateSettings => {
            let new: Settings = body(request).await?;
            let settings = UpdateSettings {
                boot_id: new.boot_id,
                operation_id,
                track: new.track,
                install: new.install,
                night_hours: new.night_hours,
                take_older: new.take_older.unwrap_or(false),
            };
            if !settings.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ask::UpdateSettings(settings)
        }
        Endpoint::NodeRuntimes => {
            let Runtimes {
                boot_id,
                replaces,
                runtimes,
            } = body(request).await?;
            let choice = runtimes::Choice {
                boot_id,
                operation_id,
                replaces,
                runtimes,
            };
            if !choice.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ask::ChooseRuntimes(choice)
        }
        Endpoint::GoBackNodeSystem => {
            let Previous { boot_id, version } = body(request).await?;
            let order = GoBack {
                boot_id,
                operation_id,
                version,
            };
            if !order.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ask::GoBack(order)
        }
        Endpoint::RestartNodeService => {
            let Named { service, start_id } = body(request).await?;
            let order = ServiceOrder {
                operation_id,
                service,
                start_id,
            };
            if !order.valid() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ask::RestartService(order)
        }
        Endpoint::SetNodeNetwork => {
            let NewNetwork { boot_id, settings } = body(request).await?;
            if settings.as_ref().is_some_and(|new| !new.valid()) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ask::TryNetwork(network::Try {
                boot_id,
                operation_id,
                settings,
            })
        }
        Endpoint::KeepNodeNetwork => {
            let KeptNetwork { change_id } = body(request).await?;
            Ask::KeepNetwork(network::Keep {
                operation_id,
                change_id,
            })
        }
        _ => return Err(ErrorCode::Internal.into()),
    })
}

fn describe(outcome: &Outcome) -> (&'static str, &str) {
    match outcome {
        Outcome::Answered(Answer::Accepted) => ("accepted", "The machine does it now."),
        Outcome::Answered(Answer::Changed) => (
            "changed",
            "The machine changed since you looked, for example because it restarted or somebody else chose something. This request did nothing.",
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
            "The machine is about to restart or shut down, or still tries other network settings. Nothing was added.",
        ),
        Outcome::Answered(Answer::Refused) => (
            "refused",
            "The machine could not start it. Nothing was done.",
        ),
        Outcome::Answered(Answer::Unsuitable(why)) => ("unsuitable", why),
        Outcome::Answered(Answer::InUse(why)) => ("in_use", why),
        Outcome::Undelivered => (
            "undelivered",
            "The machine did not collect the request. This request did nothing.",
        ),
        // A machine never answers such a request with what it looks like.
        Outcome::Unanswered
        | Outcome::Answered(
            Answer::Status(_)
            | Answer::Services(_)
            | Answer::Log(_)
            | Answer::Hardware(_)
            | Answer::Network(_),
        ) => (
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
