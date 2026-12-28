//! What is in several projects at once, for a small picture of each.

use std::{collections::BTreeMap, sync::Arc};

use canaveral_sdk::{
    types::{Id, RouteResource, ServiceResource, VolumeResource},
    CanaveralClient, Error,
};
use gpui_kit::{App, AppContext as _, Entity};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    live::Live,
    map::{all, visible},
};

/// The things of a project as their lists give them. The list of services
/// leaves out where each copy is.
#[derive(Clone, Debug, Default)]
pub struct ProjectLists {
    pub services: Vec<ServiceResource>,
    pub volumes: Vec<VolumeResource>,
    pub routes: Vec<RouteResource>,
}

/// What is in each of `projects`, or nothing for one that this person may not
/// look into. A project takes three requests however much is in it, and the
/// projects are read one after the other, because this is repeated while their
/// cards are on screen.
pub fn project_lists(
    organisation: Id,
    projects: Vec<Id>,
    cx: &mut App,
) -> Entity<Live<BTreeMap<Id, Option<ProjectLists>>>> {
    cx.new(|cx| {
        Live::new(
            Arc::new(move |client: &CanaveralClient| {
                let (client, projects) = (client.clone(), projects.clone());
                Box::pin(async move {
                    let mut read = BTreeMap::new();
                    for project in projects {
                        let lists = lists(&client, organisation, project).await;
                        read.insert(project, visible(lists)?);
                    }
                    Ok(read)
                })
            }),
            |_| false,
            cx,
        )
    })
}

fn typed<T: DeserializeOwned>(value: Value) -> Option<T> {
    serde_json::from_value(value).ok()
}

/// First the routes, then the services, then the volumes, so whatever one of
/// them names was there to be read after it.
async fn lists(
    client: &CanaveralClient,
    organisation: Id,
    project: Id,
) -> Result<ProjectLists, Error> {
    let api = client.clone();
    let routes = all(
        move |page| api.list_routes(organisation, project, page),
        typed,
    )
    .await?;
    let api = client.clone();
    let services = all(
        move |page| api.list_services(organisation, project, page),
        typed,
    )
    .await?;
    let api = client.clone();
    let volumes = all(
        move |page| api.list_volumes(organisation, project, page),
        typed,
    )
    .await?;
    Ok(ProjectLists {
        services,
        volumes,
        routes,
    })
}
