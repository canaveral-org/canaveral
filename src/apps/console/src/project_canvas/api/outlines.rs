//! What is in several projects at once, for a small picture of each.

use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::Arc};

use canaveral_sdk::{
    types::{
        CanvasPlace, DatabaseResource, Id, RouteResource, SecretResource, ServiceResource,
        VmResource, VolumeResource,
    },
    Error,
};
use gpui_kit::{App, AppContext as _, Entity, Global, WeakEntity};
use tokio::sync::Semaphore;

use super::{
    followers::Filter,
    live::{read_places, Live, PicturePolls},
    map::{shared_all, visible},
    pacing::OVERVIEW_REPORT_INTERVAL,
    shared_reads::ReadClient,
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
    pub(crate) fn len(&self) -> usize {
        self.services.len()
            + self.vms.len()
            + self.volumes.len()
            + self.routes.len()
            + self.databases.len()
            + self.secrets.len()
    }

    pub(crate) fn has_lines(&self) -> bool {
        self.len() <= 12
    }
}

/// What came of a look into one project.
#[derive(Clone, Debug)]
pub enum Look {
    Into(ProjectLists),
    /// This person may not look into it.
    Locked,
}

struct Pictures {
    opened: HashMap<(Id, Id), WeakEntity<Live<Look>>>,
    slots: Arc<Semaphore>,
    polls: Rc<RefCell<PicturePolls>>,
}

impl Global for Pictures {}

/// The same picture is used on Home, Projects and in their other windows.
pub fn project_picture(organisation: Id, project: Id, cx: &mut App) -> Entity<Live<Look>> {
    if cx.try_global::<Pictures>().is_none() {
        cx.set_global(Pictures {
            opened: HashMap::new(),
            slots: Arc::new(Semaphore::new(4)),
            polls: Rc::default(),
        });
    }
    let pictures = cx.global::<Pictures>();
    let key = (organisation, project);
    if let Some(live) = pictures.opened.get(&key).and_then(WeakEntity::upgrade) {
        return live;
    }
    let slots = pictures.slots.clone();
    let polls = pictures.polls.clone();
    let live = cx.new(|cx| {
        let mut live = Live::shared(
            Arc::new(move |client: &ReadClient| {
                let (client, slots) = (client.clone(), slots.clone());
                Box::pin(async move {
                    let _slot = slots
                        .acquire()
                        .await
                        .expect("the picture reader has a slot");
                    match visible(lists(&client, organisation, project).await) {
                        Ok(Some(lists)) => Ok(Look::Into(lists)),
                        Ok(None) => Ok(Look::Locked),
                        Err(error) => Err(error),
                    }
                })
            }),
            |_| false,
            cx,
        )
        .watch_interval(OVERVIEW_REPORT_INTERVAL);
        live.share_picture_polls(polls);
        live.watching(
            Filter::project(
                key,
                &[
                    "project", "service", "route", "vm", "volume", "database", "secret",
                ],
                None,
            ),
            cx,
        )
    });
    let pictures = cx.global_mut::<Pictures>();
    pictures.opened.retain(|_, live| live.upgrade().is_some());
    pictures.opened.insert(key, live.downgrade());
    live
}

/// First the routes, then the services and virtual machines, then the volumes,
/// so whatever one of them names was there to be read after it.
async fn lists(client: &ReadClient, organisation: Id, project: Id) -> Result<ProjectLists, Error> {
    let routes = shared_all(
        client,
        move |api, page| api.list_routes(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let services = shared_all(
        client,
        move |api, page| api.list_services(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let vms = shared_all(
        client,
        move |api, page| api.list_vms(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let volumes = shared_all(
        client,
        move |api, page| api.list_volumes(organisation, project, page),
        |value| serde_json::from_value(value).ok(),
    )
    .await?;
    let databases = visible(
        shared_all(
            client,
            move |api, page| api.list_databases(organisation, project, page),
            |value| serde_json::from_value(value).ok(),
        )
        .await,
    )?
    .unwrap_or_default();
    let secrets = visible(
        shared_all(
            client,
            move |api, page| api.list_secrets(organisation, project, page),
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
    if lists.len() > 0 && lists.has_lines() {
        let places = read_places(client, organisation, project).await?;
        lists.places = places.unwrap_or_default();
    }
    Ok(lists)
}
