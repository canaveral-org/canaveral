//! What a route publishes: the hostname claim of an HTTPS route and the
//! publication of a TCP one, as `canaveral ingress project` makes them. A
//! claim and a publication are made on the route's generation; verifying and
//! withdrawing a claim, and withdrawing a publication, on the claim's own
//! generation.

use std::{collections::BTreeMap, sync::Arc};

use canaveral_sdk::{
    Error, ErrorCode,
    types::{
        ClaimHostname, HostnameStatus, Id, IngressPublish, IngressPublishBindsItem, IngressStatus,
    },
};
use gpui_kit::{App, AppContext as _, Entity};

use super::{
    MutationId,
    changes::{client, send},
    live::Live,
    map::each,
    permanent::Place,
    shared_reads::ReadClient,
};
use crate::model::{errors::Wording, ingress};

/// What a route publishes, or none where it publishes nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Published {
    Hostname(Option<Box<HostnameStatus>>),
    Port(Option<IngressStatus>),
}

/// What each of `routes` publishes, by its ID and whether it has a hostname:
/// `getHostname` or `getIngressPublication` for each. None is with a route whose
/// answer could not be read, or that this person may not see.
pub fn published(
    organisation: Id,
    project: Id,
    routes: Vec<(Id, bool)>,
    cx: &mut App,
) -> Entity<Live<BTreeMap<Id, Option<Published>>>> {
    cx.new(|cx| {
        Live::shared(
            Arc::new(move |client: &ReadClient| {
                let (client, routes) = (client.clone(), routes.clone());
                Box::pin(async move {
                    let read = each(routes, |(id, has_hostname)| {
                        let client = client.clone();
                        async move {
                            let published = if has_hostname {
                                let call = client.get_hostname(organisation, project, id);
                                let read =
                                    client.get(call).await.and_then(|answer| answer.decode());
                                found(read)?.map(|claim| Published::Hostname(claim.map(Box::new)))
                            } else {
                                let call =
                                    client.get_ingress_publication(organisation, project, id);
                                let read =
                                    client.get(call).await.and_then(|answer| answer.decode());
                                found(read)?.map(Published::Port)
                            };
                            Ok((id, published))
                        }
                    });
                    Ok(read.await?.into_iter().collect::<BTreeMap<_, _>>())
                })
            }),
            |_| false,
            cx,
        )
        .while_unsettled(|routes| {
            routes.values().flatten().any(|published| match published {
                Published::Hostname(status) => {
                    status.as_deref().is_some_and(ingress::hostname_unsettled)
                }
                Published::Port(status) => {
                    status.as_ref().is_some_and(ingress::publication_unsettled)
                }
            })
        })
    })
}

/// What was read, none in it where there is nothing, and none at all where only
/// this answer could not be read. A failure that the others would meet too, such
/// as no connection or too much work for the server, is one of all of them, so
/// that the next read waits longer.
fn found<T>(answer: Result<T, Error>) -> Result<Option<Option<T>>, Error> {
    match answer {
        Ok(value) => Ok(Some(Some(value))),
        Err(error) => match error.code() {
            Some(ErrorCode::NotFound) => Ok(Some(None)),
            _ => match &error {
                Error::Api(problem) if !matches!(problem.status, 401 | 429 | 503) => Ok(None),
                Error::InvalidResponse(_) | Error::ResponseTooLarge { .. } => Ok(None),
                _ => Err(error),
            },
        },
    }
}

/// Claims the exact hostname of an HTTPS route, served by `nodes`:
/// `claimHostname`, on the route's generation.
pub fn claim_hostname(
    (organisation, project, route): Place,
    route_generation: u64,
    nodes: Vec<Id>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.claim_hostname(
        organisation,
        project,
        route,
        ClaimHostname {
            nodes,
            route_generation,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Makes the installation look up the hostname's TXT record and commit what
/// it finds: `verifyHostname`, on the claim's generation. Each verification
/// is a new operation, as the contract asks for a new observation.
pub fn verify_hostname(
    (organisation, project, route): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.verify_hostname(organisation, project, route, generation);
    Ok(send(call, true, reload, cx))
}

/// Withdraws the hostname claim: `withdrawHostname`, on the claim's
/// generation.
pub fn withdraw_hostname(
    (organisation, project, route): Place,
    generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.withdraw_hostname(organisation, project, route, generation);
    Ok(send(call, true, reload, cx))
}

/// Reserves a TCP publication on `binds`, each a node and its addresses:
/// `publishIngress`, on the route's generation.
pub fn publish(
    (organisation, project, route): Place,
    route_generation: u64,
    binds: Vec<(Id, Vec<String>)>,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let binds = binds
        .into_iter()
        .map(|(node_id, addresses)| IngressPublishBindsItem { addresses, node_id })
        .collect();
    let call = client(cx)?.publish_ingress(
        organisation,
        project,
        route,
        IngressPublish {
            binds,
            route_generation,
        },
    );
    Ok(send(call, true, reload, cx))
}

/// Withdraws a TCP publication: `withdrawIngress`, on the claim's
/// generation.
pub fn withdraw_publication(
    (organisation, project, route): Place,
    claim_generation: u64,
    reload: impl Fn(&mut App) + 'static,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.withdraw_ingress(organisation, project, route, claim_generation);
    Ok(send(call, true, reload, cx))
}
