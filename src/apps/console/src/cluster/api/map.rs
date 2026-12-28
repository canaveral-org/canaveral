//! What the map of the cluster reads besides the nodes: what is reserved on
//! each, and what runs in every project that the account can see. The API has
//! no read of all that at once, so these make several, a few at a time.

use std::{
    collections::HashMap,
    future::{poll_fn, Future},
    sync::{Arc, Mutex, PoisonError},
    task::Poll,
};

use canaveral_sdk::{
    collect_pages,
    types::{
        HostnameStatus, Id, NodeMetrics, NodeMetricsList, NodeUsage, OrganisationListItem,
        PermanentRouteConfigListener, Project, RouteResource, ServiceMetrics, ServiceResource,
        VmResource,
    },
    Call, CanaveralClient, Error, ErrorCode, GetNodeMetricsOptions, GetServiceMetricsOptions,
    GetServiceOptions, ListNodeMetricsOptions, ListOptions,
};
use gpui_kit::{App, AppContext as _, Entity};
use serde_json::Value;

use super::live::{invalid, Answer, Live};
use crate::model::{
    fills::Uses,
    map::Work,
    usage::{self, MachineHour},
};

/// How many reads are out at the same time.
const AT_ONCE: usize = 6;

/// The type of an answer, as the generated types read it.
fn typed<T>(value: Value, status: u16, read: fn(Value) -> Option<T>) -> Result<T, Error> {
    read(value).ok_or_else(|| invalid(status))
}

pub(super) async fn one<T, R: Send + 'static>(
    call: Call<R>,
    read: fn(Value) -> Option<T>,
) -> Result<T, Error> {
    let response = call.await?;
    typed(response.data, response.status, read)
}

/// Every page of a list.
pub(super) async fn all<T, R: 'static>(
    page: impl Fn(ListOptions) -> Call<R> + Send + Sync + 'static,
    read: fn(Value) -> Option<T>,
) -> Result<Vec<T>, Error> {
    let page = move |cursor| {
        page(ListOptions {
            cursor,
            limit: None,
        })
    };
    let items = collect_pages(page).await?.items;
    items
        .into_iter()
        .map(|item| typed(item, 200, read))
        .collect()
}

/// `None` for what the account may not see, or what is gone by now.
pub(super) fn visible<T>(answer: Result<T, Error>) -> Result<Option<T>, Error> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(error) => match error.code() {
            Some(ErrorCode::Forbidden | ErrorCode::NotFound) => Ok(None),
            _ => Err(error),
        },
    }
}

/// Reads each of `items`, a few at a time, and keeps their order. The first
/// failure ends it, and so does dropping it.
pub(super) async fn each<I, T, F>(items: Vec<I>, read: impl Fn(I) -> F) -> Result<Vec<T>, Error>
where
    F: Future<Output = Result<T, Error>>,
{
    let mut left = items.into_iter().enumerate();
    let mut running = Vec::new();
    let mut done = Vec::new();
    loop {
        while running.len() < AT_ONCE {
            let Some((index, item)) = left.next() else {
                break;
            };
            running.push((index, Box::pin(read(item))));
        }
        if running.is_empty() {
            break;
        }
        let (at, answer) = poll_fn(|cx| {
            for (at, (_, read)) in running.iter_mut().enumerate() {
                if let Poll::Ready(answer) = read.as_mut().poll(cx) {
                    return Poll::Ready((at, answer));
                }
            }
            Poll::Pending
        })
        .await;
        let (index, _) = running.remove(at);
        done.push((index, answer?));
    }
    done.sort_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, value)| value).collect())
}

/// What is reserved on each of `nodes`: `getNodeUsage` for each. A node that
/// is gone by now is left out.
pub fn node_usages(nodes: Vec<Id>, cx: &mut App) -> Entity<Live<HashMap<Id, NodeUsage>>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(move |client: &CanaveralClient| {
                let (client, nodes) = (client.clone(), nodes.clone());
                Box::pin(async move {
                    let read = each(nodes, |id| {
                        let call = client.get_node_usage(id);
                        async move {
                            let usage = one(call, |value| serde_json::from_value(value).ok());
                            Ok(visible(usage.await)?.map(|usage: NodeUsage| (id, usage)))
                        }
                    });
                    Ok(read.await?.into_iter().flatten().collect())
                })
            }),
            |_| false,
            cx,
        )
        .while_seen()
    })
}

/// What each machine uses now, as it was measured last: `listNodeMetrics`.
pub fn node_metrics(cx: &mut App) -> Entity<Live<HashMap<Id, NodeMetrics>>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(|client: &CanaveralClient| {
                let call = client.list_node_metrics(ListNodeMetricsOptions::default());
                Box::pin(async move {
                    let list: NodeMetricsList =
                        one(call, |value| serde_json::from_value(value).ok()).await?;
                    Ok(list.nodes.into_iter().map(|of| (of.node_id, of)).collect())
                })
            }),
            |_| false,
            cx,
        )
        .always_there()
        .while_seen()
    })
}

/// What a machine used during the last hour: `getNodeMetrics`. After the first
/// read, only what is new is asked for.
pub fn machine_hour(node: Id, cx: &mut App) -> Entity<Live<MachineHour>> {
    let known = Arc::new(Mutex::new(MachineHour::default()));
    let read = Arc::new(move |client: &CanaveralClient| -> Answer<MachineHour> {
        let known = known.clone();
        let since = known.lock().unwrap_or_else(PoisonError::into_inner).since();
        let options = GetNodeMetricsOptions {
            step: Some(usage::STEP),
            since,
        };
        let call = client.get_node_metrics(node, options);
        Box::pin(async move {
            let answer = one(call, |value| serde_json::from_value(value).ok()).await?;
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            known.add(answer);
            Ok(known.clone())
        })
    });
    cx.new(|cx| Live::new(read, |_| false, cx).while_seen())
}

/// What each copy of the `services` uses now: `getServiceMetrics` for each,
/// by its organisation, its project and itself. The API gives it to an admin of
/// the project, and what it does not give is left out.
pub fn service_uses(services: Vec<(Id, Id, Id)>, cx: &mut App) -> Entity<Live<Uses>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(move |client: &CanaveralClient| {
                let (client, services) = (client.clone(), services.clone());
                Box::pin(async move {
                    let read = each(services, |(organisation, project, id)| {
                        // Without options it is the newest value alone.
                        let options = GetServiceMetricsOptions::default();
                        let call = client.get_service_metrics(organisation, project, id, options);
                        async move {
                            let uses = one(call, |value| serde_json::from_value(value).ok());
                            Ok(visible(uses.await)?.map(|uses: ServiceMetrics| (id, uses)))
                        }
                    });
                    Ok(read.await?.into_iter().flatten().collect())
                })
            }),
            |_| false,
            cx,
        )
        .while_seen()
    })
}

/// The addresses of a project, and the claim of each that has a hostname.
async fn addresses(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<(Vec<RouteResource>, Vec<HostnameStatus>), Error> {
    let lists = client.clone();
    let routes = all(
        move |page| lists.list_routes(organisation, project, page),
        |value| serde_json::from_value::<RouteResource>(value).ok(),
    );
    let routes = visible(routes.await)?.unwrap_or_default();
    let mut hostnames = Vec::new();
    for route in &routes {
        let listener = &route.spec.workload.config.listener;
        if matches!(listener, PermanentRouteConfigListener::Https(_)) {
            let call = client.get_hostname(organisation, project, route.id);
            let read = one(call, |value| serde_json::from_value(value).ok());
            hostnames.extend(visible(read.await)?);
        }
    }
    Ok((routes, hostnames))
}

/// What one project runs, or nothing where the account cannot see inside.
async fn project_work(
    client: CanaveralClient,
    organisation: Id,
    project: Id,
    name: String,
    with_addresses: bool,
) -> Result<Option<Work>, Error> {
    // Before the services, so whatever an address names was there to be read.
    let (routes, hostnames) = if with_addresses {
        addresses(&client, organisation, project).await?
    } else {
        Default::default()
    };
    let lists = client.clone();
    let services = all(
        move |page| lists.list_services(organisation, project, page),
        |value| serde_json::from_value::<ServiceResource>(value).ok(),
    );
    let Some(listed) = visible(services.await)? else {
        return Ok(None);
    };
    let lists = client.clone();
    let vms = all(
        move |page| lists.list_vms(organisation, project, page),
        |value| serde_json::from_value::<VmResource>(value).ok(),
    );
    let known_vms = visible(vms.await)?.unwrap_or_default();
    let lists = client.clone();
    let volumes = all(
        move |page| lists.list_volumes(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    );
    let volumes = visible(volumes.await)?.unwrap_or_default();
    // Only the read of one of them says where it is.
    let mut vms = Vec::new();
    for vm in known_vms {
        let call = client.get_vm(organisation, project, vm.id);
        let read = one(call, |value| serde_json::from_value(value).ok());
        vms.extend(visible(read.await)?);
    }
    let mut services = Vec::new();
    for service in listed {
        let call = client.get_service(
            organisation,
            project,
            service.id,
            GetServiceOptions::default(),
        );
        let read = one(call, |value| serde_json::from_value(value).ok());
        services.extend(visible(read.await)?);
    }
    Ok(Some(Work {
        services,
        vms,
        volumes,
        routes,
        hostnames,
        projects: HashMap::from([(project, name)]),
        hidden: 0,
    }))
}

async fn work(client: CanaveralClient, with_addresses: bool) -> Result<Work, Error> {
    let lists = client.clone();
    let organisations = all(
        move |page| lists.list_organisations(page),
        |value| serde_json::from_value::<OrganisationListItem>(value).ok(),
    );
    let organisations = organisations.await?;
    let counted: u64 = organisations.iter().map(|item| item.project_count).sum();
    let projects = each(organisations, |organisation| {
        let lists = client.clone();
        let organisation = organisation.id;
        async move {
            let projects = all(
                move |page| lists.list_projects(organisation, page),
                |value| serde_json::from_value::<Project>(value).ok(),
            );
            let projects = visible(projects.await)?.unwrap_or_default();
            Ok(projects
                .into_iter()
                .map(|project| (organisation, project.id, project.name))
                .collect::<Vec<_>>())
        }
    });
    let projects: Vec<_> = projects.await?.into_iter().flatten().collect();
    let read = each(projects, |(organisation, project, name)| {
        project_work(client.clone(), organisation, project, name, with_addresses)
    });
    let mut found = Work::default();
    let mut seen = 0;
    for project in read.await?.into_iter().flatten() {
        seen += 1;
        found.services.extend(project.services);
        found.vms.extend(project.vms);
        found.volumes.extend(project.volumes);
        found.routes.extend(project.routes);
        found.hostnames.extend(project.hostnames);
        found.projects.extend(project.projects);
    }
    found.hidden = counted.saturating_sub(seen);
    Ok(found)
}

/// What runs in every project that the account can see, with where it runs.
pub fn cluster_work(cx: &mut App) -> Entity<Live<Work>> {
    live_work(false, cx)
}

/// The same with the addresses of every project, for who says how all of it
/// does.
pub fn all_work(cx: &mut App) -> Entity<Live<Work>> {
    live_work(true, cx)
}

fn live_work(with_addresses: bool, cx: &mut App) -> Entity<Live<Work>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(move |client: &CanaveralClient| {
                Box::pin(work(client.clone(), with_addresses))
            }),
            |_| false,
            cx,
        )
        .while_seen()
    })
}
