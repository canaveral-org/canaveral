//! What is in several projects at once, for a small picture of each.

use std::{collections::BTreeMap, sync::Arc};

use canaveral_sdk::{
    types::{
        CanvasPlace, DatabaseResource, Id, RouteResource, SecretResource, ServiceResource,
        VmResource, VolumeResource,
    },
    CanaveralClient, Error,
};
use gpui_kit::{App, AppContext as _, Entity};

use super::{
    expired,
    live::{read_places, Live},
    map::{all, visible},
};

/// The things of a project as their lists give them. The list of services
/// leaves out where each copy is.
#[derive(Clone, Debug, Default)]
pub struct ProjectLists {
    pub services: Vec<ServiceResource>,
    pub vms: Vec<VmResource>,
    pub volumes: Vec<VolumeResource>,
    pub routes: Vec<RouteResource>,
    pub databases: Vec<DatabaseResource>,
    pub secrets: Vec<SecretResource>,
    /// Where people put them on the canvas of the project.
    pub places: Vec<CanvasPlace>,
}

impl ProjectLists {
    fn is_empty(&self) -> bool {
        self.services.is_empty()
            && self.vms.is_empty()
            && self.volumes.is_empty()
            && self.routes.is_empty()
            && self.databases.is_empty()
            && self.secrets.is_empty()
    }
}

/// What came of a look into one project.
#[derive(Clone, Debug)]
pub enum Look {
    Into(ProjectLists),
    /// This person may not look into it.
    Locked,
    /// It could not be read, which says nothing about the others.
    Failed,
}

/// What is in each of `projects`. The projects are read one after the other,
/// because this is repeated while their cards are on screen.
pub fn project_lists(
    organisation: Id,
    projects: Vec<Id>,
    cx: &mut App,
) -> Entity<Live<BTreeMap<Id, Look>>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(move |client: &CanaveralClient| {
                let (client, projects) = (client.clone(), projects.clone());
                Box::pin(async move {
                    let mut read = BTreeMap::new();
                    for project in projects {
                        let lists = lists(&client, organisation, project).await;
                        let look = match visible(lists) {
                            Ok(Some(lists)) => Look::Into(lists),
                            Ok(None) => Look::Locked,
                            Err(error) if is_of_all(&error) => return Err(error),
                            Err(_) => Look::Failed,
                        };
                        read.insert(project, look);
                    }
                    Ok(read)
                })
            }),
            |_| false,
            cx,
        )
    })
}

/// Whether the next project would fail in the same way: the session has ended,
/// nothing answers, or the API asks to wait.
fn is_of_all(error: &Error) -> bool {
    expired(error)
        || error.retry_after().is_some()
        || matches!(error, Error::Transport(_) | Error::Closed { .. })
}

/// First the routes, then the services and virtual machines, then the volumes,
/// so whatever one of them names was there to be read after it.
async fn lists(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<ProjectLists, Error> {
    let api = client.clone();
    let routes = all(
        move |page| api.list_routes(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let api = client.clone();
    let services = all(
        move |page| api.list_services(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let api = client.clone();
    let vms = all(
        move |page| api.list_vms(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let api = client.clone();
    let volumes = all(
        move |page| api.list_volumes(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let api = client.clone();
    let databases = visible(
        all(
            move |page| api.list_databases(organisation, project, page),
            |value| serde_json::from_value(value).ok(),
        )
        .await,
    )?
    .unwrap_or_default();
    let api = client.clone();
    let secrets = visible(
        all(
            move |page| api.list_secrets(organisation, project, page),
            |value| serde_json::from_value(value).ok(),
        )
        .await,
    )?
    .unwrap_or_default();
    let mut lists = ProjectLists {
        services,
        vms,
        volumes,
        routes,
        databases,
        secrets,
        places: Vec::new(),
    };
    if !lists.is_empty() {
        let places = read_places(client, organisation, project).await?;
        lists.places = places.unwrap_or_default();
    }
    Ok(lists)
}
