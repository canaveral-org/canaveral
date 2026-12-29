//! The apps that projects show to their members, as `canaveral app` reads and
//! changes them.

use std::{collections::HashMap, sync::Arc};

use canaveral_sdk::{
    collect_pages,
    types::{AppFavourite, AppTile, Id, OrganisationListItem, Project, ShownApps},
    Call, CanaveralClient, Error, ErrorCode, ListOptions,
};
use gpui_kit::{App, AppContext as _, Entity, Global, WeakEntity};
use serde_json::Value;

use super::{
    changes::{client, send},
    live::{invalid, Answer, Live},
    MutationId,
};
use crate::model::{apps::ProjectApps, errors::Wording};

/// What is read now, so that a change of an app reads it again.
#[derive(Default)]
struct Reads {
    every: Option<WeakEntity<Live<Vec<ProjectApps>>>>,
    /// Those of one project, by its organisation and itself.
    projects: HashMap<(Id, Id), WeakEntity<Live<ShownApps>>>,
}

impl Global for Reads {}

/// The apps of every project that the account has a role in:
/// `listOrganisations`, `listProjects` and `listShownApps`. The API sends no
/// change of them, so they are read again every so often. The window and the
/// dashboard share them.
pub fn shown_apps(cx: &mut App) -> Entity<Live<Vec<ProjectApps>>> {
    let shared = cx.default_global::<Reads>().every.clone();
    if let Some(live) = shared.and_then(|live| live.upgrade()) {
        return live;
    }
    let live = cx.new(|cx| {
        let read = |client: &CanaveralClient| -> Answer<_> { Box::pin(read(client.clone())) };
        Live::new(Arc::new(read), Vec::is_empty, cx).always_there()
    });
    cx.default_global::<Reads>().every = Some(live.downgrade());
    live
}

/// The apps of one project: `listShownApps`.
pub fn project_apps(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<ShownApps>> {
    let place = (organisation, project);
    let shared = cx.default_global::<Reads>().projects.get(&place);
    if let Some(live) = shared.and_then(WeakEntity::upgrade) {
        return live;
    }
    let live = cx.new(|cx| {
        let read = move |client: &CanaveralClient| -> Answer<_> {
            let call = client.list_shown_apps(organisation, project);
            Box::pin(async move { shown(call.await?.data) })
        };
        Live::new(Arc::new(read), |_| false, cx)
    });
    let projects = &mut cx.default_global::<Reads>().projects;
    projects.retain(|_, live| live.upgrade().is_some());
    projects.insert(place, live.downgrade());
    live
}

/// Reads what is on screen again. The tiles stay meanwhile, with the focus on
/// the button that was pressed.
fn reload(cx: &mut App) {
    let reads = cx.default_global::<Reads>();
    let every = reads.every.clone();
    let projects: Vec<_> = reads.projects.values().cloned().collect();
    if let Some(live) = every.and_then(|live| live.upgrade()) {
        live.update(cx, |live, cx| live.refresh(cx));
    }
    for live in projects.iter().filter_map(WeakEntity::upgrade) {
        live.update(cx, |live, cx| live.refresh(cx));
    }
}

async fn read(client: CanaveralClient) -> Result<Vec<ProjectApps>, Error> {
    let organisations: Vec<OrganisationListItem> = {
        let client = client.clone();
        let list = move |page| client.list_organisations(page);
        every(list, |item| serde_json::from_value(item).ok()).await?
    };
    let mut found = Vec::new();
    let mut unheard = None;
    for organisation in organisations.into_iter().map(|item| item.id) {
        let projects: Vec<Project> = {
            let client = client.clone();
            let list = move |page| client.list_projects(organisation, page);
            match every(list, |item| serde_json::from_value(item).ok()).await {
                Ok(projects) => projects,
                // Someone was removed from it between two reads.
                Err(error) if is_gone(&error) => continue,
                Err(error) => return Err(error),
            }
        };
        for project in projects {
            match client.list_shown_apps(organisation, project.id).await {
                Ok(response) => found.push(ProjectApps {
                    organisation,
                    project: project.id,
                    name: project.name,
                    apps: shown(response.data)?,
                }),
                // An owner of the organisation sees projects that they have
                // no role in, and a role can end between two reads.
                Err(error) if error.code() == Some(&ErrorCode::Forbidden) => {}
                Err(error) if error.code() == Some(&ErrorCode::NotFound) => unheard = Some(error),
                Err(error) => return Err(error),
            }
        }
    }
    match unheard {
        // None of the projects knows of apps: the cluster is from before them.
        Some(error) if found.is_empty() => Err(error),
        _ => Ok(found),
    }
}

fn is_gone(error: &Error) -> bool {
    matches!(
        error.code(),
        Some(ErrorCode::Forbidden | ErrorCode::NotFound)
    )
}

fn shown(answer: Value) -> Result<ShownApps, Error> {
    serde_json::from_value(answer).map_err(|_| invalid(200))
}

/// Every page of a list.
async fn every<T, R: 'static>(
    page: impl Fn(ListOptions) -> Call<R> + Send + Sync + 'static,
    read: fn(Value) -> Option<T>,
) -> Result<Vec<T>, Error> {
    let list = move |cursor| {
        page(ListOptions {
            cursor,
            limit: None,
        })
    };
    let items = collect_pages(list).await?.items.into_iter();
    items
        .map(|item| read(item).ok_or_else(|| invalid(200)))
        .collect()
}

/// Shows a service to the members of its project, or changes its tile:
/// `showApp`.
pub fn show_app(
    (organisation, project, service): (Id, Id, Id),
    tile: AppTile,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.show_app(organisation, project, service, tile);
    Ok(send(call, false, reload, cx))
}

/// Stops showing an app: `hideApp`.
pub fn hide_app(
    (organisation, project, service): (Id, Id, Id),
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.hide_app(organisation, project, service);
    Ok(send(call, false, reload, cx))
}

/// Chooses an app as one's own favourite, or no longer: `setAppFavourite`.
pub fn set_app_favourite(
    (organisation, project, service): (Id, Id, Id),
    favourite: bool,
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let body = AppFavourite { favourite };
    let call = client(cx)?.set_app_favourite(organisation, project, service, body);
    Ok(send(call, false, reload, cx))
}

/// Tells the admins of the project that an app does not work: `reportApp`.
pub fn report_app(
    (organisation, project, service): (Id, Id, Id),
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.report_app(organisation, project, service);
    Ok(send(call, false, reload, cx))
}

/// Clears what a member told about an app: `clearAppReport`.
pub fn clear_app_report(
    (organisation, project, service): (Id, Id, Id),
    cx: &mut App,
) -> Result<MutationId, Wording> {
    let call = client(cx)?.clear_app_report(organisation, project, service);
    Ok(send(call, false, reload, cx))
}
