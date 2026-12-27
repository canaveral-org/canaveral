//! getServiceLogs: the lines that nodes hold in memory, read through the
//! same relay and with the same access checks as the output tails (D44).
use super::output::{gather, read};
use crate::api::*;
use crate::container_output::{LogRead, Read, ReplicaOutput, Tail};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use canaveral_domain::container_output::{
    escape_controls, LogPage, LogPosition, LogStream, LOG_PAGE_BYTES,
};
use std::collections::BTreeMap;

/// The most text and line costs in one response, shared by its replicas.
const RESPONSE_BYTES: u32 = 4 * LOG_PAGE_BYTES;

#[derive(Deserialize)]
struct Options {
    replica: Option<u16>,
    cursor: Option<String>,
}

/// Where a reader is in the output of each replica. A client sees it as an
/// opaque string.
#[derive(Default)]
struct Positions(BTreeMap<u16, LogPosition>);

impl Positions {
    const VERSION: u8 = 1;
    const ENTRY: usize = 2 + 16 + 8;

    fn decode(cursor: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
        let (&Self::VERSION, entries) = bytes.split_first()? else {
            return None;
        };
        let (entries, []) = entries.as_chunks::<{ Self::ENTRY }>() else {
            return None;
        };
        let mut positions = BTreeMap::new();
        for entry in entries {
            let replica = u16::from_be_bytes(entry[..2].try_into().ok()?);
            let position = LogPosition {
                run: Uuid::from_bytes(entry[2..18].try_into().ok()?),
                next: u64::from_be_bytes(entry[18..].try_into().ok()?),
            };
            if replica >= MAX_SERVICE_REPLICAS || positions.insert(replica, position).is_some() {
                return None;
            }
        }
        Some(Self(positions))
    }

    fn encode(&self) -> String {
        let mut bytes = vec![Self::VERSION];
        for (replica, position) in &self.0 {
            bytes.extend(replica.to_be_bytes());
            bytes.extend(position.run.as_bytes());
            bytes.extend(position.next.to_be_bytes());
        }
        URL_SAFE_NO_PAD.encode(bytes)
    }
}

pub(super) async fn get<S: Store>(
    state: &State<S>,
    actor: Actor,
    object: Object,
    query: Option<&str>,
) -> ApiResult<Response> {
    let options: Options = serde_urlencoded::from_str(query.unwrap_or_default())
        .map_err(|_| ErrorCode::InvalidRequest)?;
    if options
        .replica
        .is_some_and(|replica| replica >= MAX_SERVICE_REPLICAS)
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut positions = match &options.cursor {
        Some(cursor) => Positions::decode(cursor).ok_or(ErrorCode::InvalidRequest)?,
        None => Positions::default(),
    };
    let wanted = |replica| options.replica.is_none_or(|only| only == replica);
    let service = read(state, actor, QueryKind::ServiceOutput(object)).await?;
    let count = service
        .replica_steps
        .iter()
        .filter(|step| wanted(step.replica))
        .count()
        .max(1);
    let bytes = LOG_PAGE_BYTES.min(RESPONSE_BYTES / count as u32);
    let (service, outputs, _permit) = gather(state, actor, object, service, |slot| {
        wanted(slot.replica).then_some(Read {
            slot,
            prefer_exit: false,
            log: Some(LogRead {
                from: positions.0.get(&slot.replica).copied(),
                bytes,
            }),
        })
    })
    .await?;
    let mut more = false;
    let mut replicas = Vec::new();
    for output in outputs {
        if !wanted(output.replica) {
            continue;
        }
        if let Tail::Log { page } = &output.tail {
            positions.0.insert(output.replica, page.next);
            more |= page.more;
        }
        let node = service.replica_steps.iter().find_map(|step| {
            let RemotePlacementStep::Placed { node_id } = step.remote_placement else {
                return None;
            };
            (step.replica == output.replica).then_some(node_id)
        });
        replicas.push(replica_body(output, node));
    }
    // A replica that is gone needs no place in the cursor.
    positions
        .0
        .retain(|replica, _| *replica < service.spec.replica_count());
    Ok(Json(json!({
        "replicas": replicas, "cursor": positions.encode(), "more": more,
    }))
    .into_response())
}

fn replica_body(output: ReplicaOutput, node: Option<Uuid>) -> serde_json::Value {
    let (state, page) = match output.tail {
        Tail::Log { page } => ("available", Some(page)),
        Tail::HostUnreachable => ("host_unreachable", None),
        Tail::OutputBusy => ("output_busy", None),
        Tail::HostOutdated => ("host_outdated", None),
        Tail::TailGone | Tail::Running { .. } | Tail::Exited { .. } => ("no_output", None),
    };
    let mut body = json!({
        "replica": output.replica, "state": state,
        "dropped": page.as_ref().is_some_and(|page| page.dropped),
        "runs": page.map(runs_body).unwrap_or_default(),
    });
    if let Some(node) = node {
        body["nodeId"] = json!(node);
    }
    body
}

fn runs_body(page: LogPage) -> Vec<serde_json::Value> {
    page.runs
        .into_iter()
        .map(|run| {
            let lines: Vec<_> = run
                .lines
                .into_iter()
                .map(|line| {
                    json!({
                        "atMillis": line.at.min(MAX_API_INTEGER), "container": line.container,
                        "stream": match line.stream {
                            LogStream::Stdout => "stdout",
                            LogStream::Stderr => "stderr",
                        },
                        "text": escape_controls(&line.text), "partial": line.partial,
                    })
                })
                .collect();
            json!({
                "id": run.id, "state": if run.exited { "exited" } else { "running" },
                "lines": lines,
            })
        })
        .collect()
}
