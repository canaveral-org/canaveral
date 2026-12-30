//! Everything that a project's canvas shows, read as one: a canvas with only
//! half of its answers would show lines and blocks as gone that are not.

use std::collections::BTreeMap;

use canaveral_sdk::types::{
    CanvasPlace, PermanentRouteConfigListener, ProjectCanvas, VolumeResource,
};
use gpui_kit::WeakEntity;
#[cfg(not(target_arch = "wasm32"))]
use tokio::task::JoinSet;

use super::*;

/// How many things are read at the same time.
const AT_ONCE: usize = 6;

/// The things of a project.
#[derive(Clone, Debug, Default)]
pub struct ProjectThings {
    /// Each as a read of that service alone gives it. The list leaves out
    /// where the copies are and which addresses are published.
    pub services: Vec<ServiceResource>,
    /// What the API sent as the spec of each service. An edit starts from it, so
    /// that what this version does not know stays.
    pub specs: BTreeMap<Id, Value>,
    pub vms: Vec<VmResource>,
    pub volumes: Vec<VolumeResource>,
    pub routes: Vec<RouteResource>,
    /// Raw specs so changing a destination preserves fields from newer APIs.
    pub route_specs: BTreeMap<Id, Value>,
    /// None for someone who may not see them, or on a cluster from before
    /// there were any.
    pub secrets: Vec<SecretResource>,
    /// The claims of the hostnames that the routes listen on. A route whose
    /// claim is not here has none.
    pub hostnames: Vec<HostnameStatus>,
}

impl ProjectThings {
    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
            && self.vms.is_empty()
            && self.volumes.is_empty()
            && self.routes.is_empty()
            && self.secrets.is_empty()
    }
}

/// The things of a project: its routes, then its services and virtual
/// machines, then its volumes and secrets, so whatever one of them names was
/// there to be read after it.
pub fn project_things(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<ProjectThings>> {
    let read: Read<ProjectThings> = Arc::new(move |client| {
        let client = client.clone();
        Box::pin(async move {
            let routes = items(&client, move |client, page| {
                client.list_routes(organisation, project, page)
            })
            .await?;
            let route_specs = routes
                .iter()
                .map(|route| route["spec"].clone())
                .collect::<Vec<_>>();
            let routes: Vec<RouteResource> = decoded(routes)?;
            let route_specs = routes
                .iter()
                .map(|route| route.id)
                .zip(route_specs)
                .collect();
            let hostnames = hostnames(&client, organisation, project, &routes).await?;
            let (services, specs) = services(&client, organisation, project).await?;
            let vms = items(&client, move |client, page| {
                client.list_vms(organisation, project, page)
            })
            .await?;
            let volumes = items(&client, move |client, page| {
                client.list_volumes(organisation, project, page)
            })
            .await?;
            let secrets = secrets(&client, organisation, project).await?;
            Ok(ProjectThings {
                services,
                specs,
                vms: decoded(vms)?,
                volumes: decoded(volumes)?,
                routes,
                route_specs,
                secrets,
                hostnames,
            })
        })
    });
    let things = cx.new(|cx| Live::new(read, |_| false, cx).described(errors::describe_services));
    cx.set_global(Shown(organisation, project, things.downgrade()));
    things
}

/// The canvas opened last. It has a list of its own beside the shared ones, so
/// a change made beside it reads both again.
struct Shown(Id, Id, WeakEntity<Live<ProjectThings>>);

impl Global for Shown {}

/// Reads the canvas of a project again, if it is open.
pub fn reload_things(organisation: Id, project: Id, cx: &mut App) {
    if let Some(Shown(shown, shown_project, things)) = cx.try_global::<Shown>() {
        if (*shown, *shown_project) == (organisation, project) {
            let _ = things.clone().update(cx, |things, cx| things.reload(cx));
        }
    }
}

async fn items<R: 'static>(
    client: &CanaveralClient,
    page: impl Fn(&CanaveralClient, ListOptions) -> Call<R> + Send + Sync + 'static,
) -> Result<Vec<Value>, Error> {
    let client = client.clone();
    let pages = collect_pages(move |cursor| {
        let limit = None;
        page(&client, ListOptions { cursor, limit })
    });
    Ok(pages.await?.items)
}

fn decoded<T: Decode>(items: Vec<Value>) -> Result<Vec<T>, Error> {
    let items = items.into_iter();
    items
        .map(|item| T::decode(item).ok_or_else(|| invalid(200)))
        .collect()
}

async fn secrets(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<Vec<SecretResource>, Error> {
    let listed = items(client, move |client, page| {
        client.list_secrets(organisation, project, page)
    });
    match listed.await {
        Err(error)
            if matches!(
                error.code(),
                Some(ErrorCode::Forbidden | ErrorCode::NotFound)
            ) =>
        {
            Ok(Vec::new())
        }
        listed => decoded(listed?),
    }
}

/// The services of a project, and the spec of each as the API sent it.
async fn services(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<(Vec<ServiceResource>, BTreeMap<Id, Value>), Error> {
    let listed = items(client, move |client, page| {
        client.list_services(organisation, project, page)
    })
    .await?;
    let ids: Result<Vec<Id>, _> = listed
        .iter()
        .map(|item| {
            let id = item.get("id").and_then(Value::as_str);
            id.and_then(|id| id.parse().ok()).ok_or(invalid(200))
        })
        .collect();
    let read: Vec<Value> = each(ids?, |id| {
        client.get_service(organisation, project, id, GetServiceOptions::default())
    })
    .await?;
    let sent: Vec<_> = read.iter().map(|service| service["spec"].clone()).collect();
    let services: Vec<ServiceResource> = decoded(read)?;
    let specs = services.iter().map(|service| service.id).zip(sent);
    let specs = specs.collect();
    Ok((services, specs))
}

/// The claims of the routes that listen on a hostname.
async fn hostnames(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
    routes: &[RouteResource],
) -> Result<Vec<HostnameStatus>, Error> {
    let claimed: Vec<Id> = routes
        .iter()
        .filter(|route| {
            let listener = &route.spec.workload.config.listener;
            matches!(listener, PermanentRouteConfigListener::Https(_))
        })
        .map(|route| route.id)
        .collect();
    each(claimed, |id| client.get_hostname(organisation, project, id)).await
}

/// Reads each of `ids` by itself. What does not exist, or no longer, is left
/// out.
#[cfg(not(target_arch = "wasm32"))]
async fn each<R: 'static, T: Decode + Send + 'static>(
    ids: Vec<Id>,
    read: impl Fn(Id) -> Call<R>,
) -> Result<Vec<T>, Error> {
    let mut waiting = ids.into_iter();
    // Dropping the set stops the reads that are still on their way.
    let mut reads = JoinSet::new();
    let mut found = Vec::new();
    loop {
        while reads.len() < AT_ONCE {
            let Some(id) = waiting.next() else {
                break;
            };
            let call = read(id);
            reads.spawn(read_one::<R, T>(call));
        }
        let Some(read) = reads.join_next().await else {
            break;
        };
        let read = read.unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()));
        found.extend(read?);
    }
    Ok(found)
}

#[cfg(target_arch = "wasm32")]
async fn each<R: 'static, T: Decode + Send + 'static>(
    ids: Vec<Id>,
    read: impl Fn(Id) -> Call<R>,
) -> Result<Vec<T>, Error> {
    use futures_util::{stream, StreamExt, TryStreamExt};

    stream::iter(ids.into_iter().map(|id| read_one(read(id))))
        .buffer_unordered(AT_ONCE)
        .try_filter_map(|thing| async { Ok(thing) })
        .try_collect()
        .await
}

async fn read_one<R: 'static, T: Decode>(call: Call<R>) -> Result<Option<T>, Error> {
    match call.await {
        Ok(response) => T::decode(response.data)
            .map(Some)
            .ok_or_else(|| invalid(response.status)),
        Err(error) if error.code() == Some(&ErrorCode::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Where the blocks of a project's canvas stand: `getProjectCanvas`. A cluster
/// from before that call answers that it is not there, and keeps no places.
pub(in crate::api) async fn read_places(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<Option<Vec<CanvasPlace>>, Error> {
    match client.get_project_canvas(organisation, project).await {
        Ok(response) => serde_json::from_value::<ProjectCanvas>(response.data)
            .map(|canvas| Some(canvas.places))
            .map_err(|_| invalid(response.status)),
        Err(error) if error.code() == Some(&ErrorCode::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use canaveral_sdk::testing::{FakeApi, FakeResponse};

    use super::*;

    #[test]
    fn a_canvas_read_skips_disappeared_resources_and_surfaces_other_refusals() {
        let api = FakeApi::new();
        let client = api.client();
        let read = || {
            client.get_service(
                Id::nil(),
                Id::nil(),
                Id::nil(),
                GetServiceOptions::default(),
            )
        };
        api.reply("getService", FakeResponse::problem(404, "not_found"));
        api.reply("getService", FakeResponse::problem(403, "forbidden"));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert!(read_one::<_, Value>(read()).await.unwrap().is_none());
            let refusal = read_one::<_, Value>(read()).await.unwrap_err();
            assert_eq!(refusal.code(), Some(&ErrorCode::Forbidden));
        });
    }
}

/// The same, for a canvas that is on screen.
pub fn project_places(
    organisation: Id,
    project: Id,
    cx: &mut App,
) -> Entity<Live<Option<Vec<CanvasPlace>>>> {
    let read: Read<Option<Vec<CanvasPlace>>> = Arc::new(move |client| {
        let client = client.clone();
        Box::pin(async move { read_places(&client, organisation, project).await })
    });
    cx.new(|cx| Live::new(read, |_| false, cx))
}
