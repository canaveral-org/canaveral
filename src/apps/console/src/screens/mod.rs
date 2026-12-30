//! Screens that show data from the API. A screen gets it from
//! [`crate::api`] and renders it with [`crate::kit`].
//!
//! [`Screens`] keeps one entity per route, created on its first visit,
//! so a screen that is never opened reads nothing. Of the organisations it
//! keeps only the last one visited, and so of the projects: the list and that
//! one do not read again as the person goes back and forth, and one left for
//! another reads nothing more. The same holds for the nodes, the services, the
//! virtual machines, the ephemeral requests and the routes. The Databases screen
//! has no screen of one database: its changes are made from the list.

#[path = "../access/screens/account.rs"]
pub mod account;
#[path = "../access/screens/appearance.rs"]
pub mod appearance;
pub mod change_dialog;
#[cfg_attr(not(target_arch = "wasm32"), path = "../access/screens/connection.rs")]
#[cfg_attr(target_arch = "wasm32", path = "../access/screens/connection_web.rs")]
pub mod connection;
#[path = "../dashboard/screens/dashboard.rs"]
pub mod dashboard;
#[path = "../storage/screens/databases.rs"]
pub mod databases;
#[path = "../compute/screens/ephemeral.rs"]
pub mod ephemeral;
#[path = "../cluster/screens/installation.rs"]
pub mod installation;
#[path = "../cluster/screens/map.rs"]
pub mod map;
#[path = "../compute/screens/new_service.rs"]
pub mod new_service;
#[path = "../storage/screens/new_volume.rs"]
pub mod new_volume;
#[path = "../cluster/screens/node.rs"]
pub mod node;
#[path = "../cluster/screens/nodes.rs"]
pub mod nodes;
#[path = "../access/screens/organisation.rs"]
pub mod organisation;
#[path = "../access/screens/organisations.rs"]
pub mod organisations;
#[path = "../compute/screens/permanent.rs"]
pub mod permanent;
#[path = "../cluster/screens/placement.rs"]
pub mod placement;
#[path = "../access/screens/project.rs"]
pub mod project;
#[path = "../access/screens/project_cards.rs"]
pub mod project_cards;
#[path = "../access/screens/project_charts.rs"]
mod project_charts;
#[path = "../access/screens/project_logs.rs"]
mod project_logs;
#[path = "../access/screens/project_services.rs"]
mod project_services;
#[path = "../access/screens/projects.rs"]
pub mod projects;
#[path = "../compute/screens/queue.rs"]
pub mod queue;
#[path = "../networking/screens/route.rs"]
pub mod route;
#[path = "../networking/screens/routes.rs"]
pub mod routes;
#[path = "../access/screens/scope.rs"]
pub mod scope;
#[path = "../access/screens/secret_dialog.rs"]
pub mod secret_dialog;
#[path = "../storage/screens/secrets.rs"]
pub mod secrets;
#[path = "../dashboard/screens/sending.rs"]
mod sending;
#[path = "../compute/screens/service.rs"]
pub mod service;
#[path = "../compute/screens/service_size.rs"]
pub mod service_size;
#[path = "../compute/screens/services.rs"]
pub mod services;
#[path = "../cluster/screens/settings.rs"]
pub mod settings;
#[path = "../dashboard/screens/show_app.rs"]
pub mod show_app;
#[path = "../compute/screens/sizing.rs"]
pub mod sizing;
#[path = "../access/screens/start.rs"]
#[cfg(not(target_arch = "wasm32"))]
pub mod start;
#[path = "../compute/screens/vm.rs"]
pub mod vm;
#[path = "../compute/screens/vms.rs"]
pub mod vms;
#[path = "../storage/screens/volume.rs"]
pub mod volume;

use std::rc::Rc;

use canaveral_sdk::types::Id;
use gpui_kit::{AnyElement, App, AppContext as _, Context, Entity, IntoElement as _, Window};

use crate::{
    api::Session,
    home::screen::{HealthScreen, Summary},
    kit::{self, MainAction},
    model::{route::Route, settings::SettingsPlace, text},
    project_canvas::screen::ProjectCanvas,
    service_panel::{self, ServicePanel},
    shell::GoTo,
};

use self::{
    account::AccountScreen, connection::ConnectionScreen, dashboard::DashboardScreen,
    databases::DatabasesScreen, ephemeral::EphemeralScreen, installation::InstallationScreen,
    new_service::NewServiceScreen, node::NodeScreen, nodes::NodesScreen,
    organisation::OrganisationScreen, organisations::OrganisationsScreen,
    placement::PlacementScreen, project::ProjectScreen, project_charts::ProjectCharts,
    project_logs::ProjectLogs, projects::ProjectsScreen, queue::QueueScreen, route::RouteScreen,
    routes::RoutesScreen, scope::ProjectChoice, service::ServiceScreen, services::ServicesScreen,
    settings::SettingsScreen, vm::VmScreen, vms::VmsScreen,
};

/// Goes to a screen, as the navigation does.
pub type Navigate = Rc<dyn Fn(Route, &mut Window, &mut App)>;

/// The service on screen.
struct OneService {
    place: (Id, Id, Id),
    panel: Entity<ServicePanel>,
    /// What the panel reads, to reach it without the panel.
    service: Entity<ServiceScreen>,
}

/// The screens that are built, each made on its first visit.
pub struct Screens {
    navigate: Navigate,
    cluster_summary: Option<Entity<HealthScreen>>,
    connection: Entity<ConnectionScreen>,
    account: Option<Entity<AccountScreen>>,
    appearance: Option<Entity<appearance::AppearanceScreen>>,
    showing_appearance: bool,
    installation: Option<Entity<InstallationScreen>>,
    organisations: Option<Entity<OrganisationsScreen>>,
    /// The last organisation visited.
    organisation: Option<(Id, Entity<OrganisationScreen>)>,
    nodes: Option<Entity<NodesScreen>>,
    /// The last node visited.
    node: Option<(Id, Entity<NodeScreen>)>,
    placement: Option<Entity<PlacementScreen>>,
    settings: Option<Entity<SettingsScreen>>,
    projects: Option<Entity<ProjectsScreen>>,
    /// The last project visited, with its organisation.
    project: Option<((Id, Id), Entity<ProjectScreen>)>,
    charts: Option<((Id, Id), Entity<ProjectCharts>)>,
    logs: Option<((Id, Id), Entity<ProjectLogs>)>,
    /// The canvas of the last project visited, with its organisation.
    canvas: Option<((Id, Id), Entity<ProjectCanvas>)>,
    services: Option<Entity<ServicesScreen>>,
    /// The last service visited, with its organisation and project.
    service: Option<OneService>,
    /// The form for a service of the last project that one was made in.
    new_service: Option<((Id, Id), Entity<NewServiceScreen>)>,
    vms: Option<Entity<VmsScreen>>,
    /// The last virtual machine visited, with its organisation and project.
    vm: Option<((Id, Id, Id), Entity<VmScreen>)>,
    queue: Option<Entity<QueueScreen>>,
    /// The last ephemeral request visited.
    ephemeral: Option<((Id, Id, Id), Entity<EphemeralScreen>)>,
    routes: Option<Entity<RoutesScreen>>,
    /// The last route visited.
    route: Option<((Id, Id, Id), Entity<RouteScreen>)>,
    databases: Option<Entity<DatabasesScreen>>,
    dashboard: Option<Entity<DashboardScreen>>,
}

impl Screens {
    /// The Connection screen is made at once: it is where the window opens.
    pub fn new<V: 'static>(navigate: Navigate, window: &mut Window, cx: &mut Context<V>) -> Self {
        Self {
            navigate,
            cluster_summary: None,
            connection: cx.new(|cx| ConnectionScreen::new(window, cx)),
            account: None,
            appearance: None,
            showing_appearance: false,
            installation: None,
            organisations: None,
            organisation: None,
            nodes: None,
            node: None,
            placement: None,
            settings: None,
            projects: None,
            project: None,
            charts: None,
            logs: None,
            canvas: None,
            services: None,
            service: None,
            new_service: None,
            vms: None,
            vm: None,
            queue: None,
            ephemeral: None,
            routes: None,
            route: None,
            databases: None,
            dashboard: None,
        }
    }

    /// The dashboard, once it has been visited.
    pub fn dashboard(&self) -> Option<&Entity<DashboardScreen>> {
        self.dashboard.as_ref()
    }

    /// The screen of `route`, made now if this is its first visit.
    pub fn content(&mut self, route: Route, window: &mut Window, cx: &mut App) -> AnyElement {
        if !matches!(route, Route::ProjectCharts(..)) {
            self.charts = None;
        }
        if !matches!(route, Route::ProjectLogs(..)) {
            self.logs = None;
        }
        let showing_appearance = route == Route::Appearance;
        if self.showing_appearance && !showing_appearance {
            kit::theme::dismiss_notice(cx);
        }
        self.showing_appearance = showing_appearance;
        if !matches!(route, Route::ProjectCanvas(..)) {
            change_dialog::canvas_owner(window, None, cx);
        }
        if let (Some((_, form)), false) =
            (&self.new_service, matches!(route, Route::NewService(..)))
        {
            form.update(cx, |form, _| form.leave());
        }
        if let (Some((_, canvas)), false) =
            (&self.canvas, matches!(route, Route::ProjectCanvas(..)))
        {
            canvas.update(cx, |canvas, cx| canvas.leave(cx));
        }
        if let (Some(nodes), false) = (&self.nodes, matches!(route, Route::Nodes | Route::Node(_)))
        {
            nodes.update(cx, |nodes, cx| nodes.leave(cx));
        }
        if let (Some(dashboard), false) = (&self.dashboard, route == Route::Dashboard) {
            dashboard.update(cx, |dashboard, cx| dashboard.leave(cx));
        }
        if let Some(kept) = &self.service {
            let (organisation, project, id) = kept.place;
            if route != Route::Service(organisation, project, id) {
                kept.panel.update(cx, |panel, cx| panel.leave(cx));
                let tile = kept.service.read(cx).tile().clone();
                tile.update(cx, |tile, cx| tile.leave(cx));
            }
        }
        match route {
            Route::Connection => self.connection.clone().into_any_element(),
            Route::Dashboard => self
                .dashboard
                .get_or_insert_with(|| cx.new(DashboardScreen::new))
                .clone()
                .into_any_element(),
            Route::Account | Route::Invitations => {
                let screen = self
                    .account
                    .get_or_insert_with(|| {
                        let navigate = self.navigate.clone();
                        cx.new(|cx| AccountScreen::new(navigate, cx))
                    })
                    .clone();
                screen.update(cx, |screen, cx| {
                    screen.show_invitations(route == Route::Invitations, cx)
                });
                screen.into_any_element()
            }
            Route::Appearance => self
                .appearance
                .get_or_insert_with(|| cx.new(|_| appearance::AppearanceScreen))
                .clone()
                .into_any_element(),
            Route::Installation => self
                .installation
                .get_or_insert_with(|| cx.new(InstallationScreen::new))
                .clone()
                .into_any_element(),
            Route::Organisations => {
                let navigate = self.navigate.clone();
                self.organisations
                    .get_or_insert_with(|| cx.new(|cx| OrganisationsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Organisation(id) => {
                // Another organisation replaces the one kept, which stops
                // reading.
                if self
                    .organisation
                    .as_ref()
                    .is_none_or(|(kept, _)| *kept != id)
                {
                    self.organisation = Some((id, cx.new(|cx| OrganisationScreen::new(id, cx))));
                }
                let (_, screen) = self.organisation.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Nodes => self.map(None, cx),
            Route::ClusterSummary => {
                let navigate = self.navigate.clone();
                self.cluster_summary
                    .get_or_insert_with(|| {
                        cx.new(|cx| HealthScreen::new(Summary::Cluster, navigate, cx))
                    })
                    .clone()
                    .into_any_element()
            }
            Route::Node(id) => {
                // Another node replaces the one kept, which stops reading.
                if self.node.as_ref().is_none_or(|(kept, _)| *kept != id) {
                    let navigate = self.navigate.clone();
                    self.node = Some((id, cx.new(|cx| NodeScreen::new(id, navigate, cx))));
                }
                let (_, screen) = self.node.clone().expect("just kept");
                self.map(Some((id, screen)), cx)
            }
            Route::Placement => self
                .placement
                .get_or_insert_with(|| cx.new(PlacementScreen::new))
                .clone()
                .into_any_element(),
            Route::Settings => self
                .settings
                .get_or_insert_with(|| cx.new(|cx| SettingsScreen::new(SettingsPlace::Cluster, cx)))
                .clone()
                .into_any_element(),
            Route::Projects | Route::Home => {
                let navigate = self.navigate.clone();
                self.projects
                    .get_or_insert_with(|| cx.new(|cx| ProjectsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::ProjectCharts(organisation, project) => {
                let place = (organisation, project);
                if self.charts.as_ref().is_none_or(|(kept, _)| *kept != place) {
                    self.charts = Some((place, cx.new(|cx| ProjectCharts::new(place, cx))));
                }
                self.charts
                    .as_ref()
                    .expect("opened charts")
                    .1
                    .clone()
                    .into_any_element()
            }
            Route::ProjectLogs(organisation, project) => {
                let place = (organisation, project);
                if self.logs.as_ref().is_none_or(|(kept, _)| *kept != place) {
                    self.logs = Some((place, cx.new(|cx| ProjectLogs::new(place, window, cx))));
                }
                self.logs
                    .as_ref()
                    .expect("opened logs")
                    .1
                    .clone()
                    .into_any_element()
            }
            Route::ProjectCanvas(organisation, project) => {
                let canvas = self.open_canvas(organisation, project, cx);
                change_dialog::canvas_owner(window, Some(canvas.clone()), cx);
                canvas.into_any_element()
            }
            Route::Project(organisation, project) => {
                // Another project replaces the one kept, which stops reading.
                let key = (organisation, project);
                if self.project.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| ProjectScreen::new(organisation, project, navigate, cx));
                    self.project = Some((key, screen));
                }
                let (_, screen) = self.project.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Services => {
                let navigate = self.navigate.clone();
                self.services
                    .get_or_insert_with(|| cx.new(|cx| ServicesScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Service(organisation, project, id) => {
                // Another service replaces the one kept.
                let key = (organisation, project, id);
                if self.service.as_ref().is_none_or(|kept| kept.place != key) {
                    let panel = service_panel::screen(key, self.navigate.clone(), cx);
                    let service = panel.read(cx).service().clone();
                    self.service = Some(OneService {
                        place: key,
                        panel,
                        service,
                    });
                }
                let kept = self.service.as_ref().expect("just kept");
                kept.panel.clone().into_any_element()
            }
            Route::NewService(organisation, project) => {
                // The form of another project replaces the one kept.
                let key = (organisation, project);
                if self
                    .new_service
                    .as_ref()
                    .is_none_or(|(kept, _)| *kept != key)
                {
                    let navigate = self.navigate.clone();
                    let screen = cx.new(|cx| NewServiceScreen::new(key, navigate, window, cx));
                    self.new_service = Some((key, screen));
                }
                let (_, screen) = self.new_service.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::VirtualMachines => {
                let navigate = self.navigate.clone();
                self.vms
                    .get_or_insert_with(|| cx.new(|cx| VmsScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::Vm(organisation, project, id) => {
                // Another virtual machine replaces the one kept.
                let key = (organisation, project, id);
                if self.vm.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| VmScreen::new(organisation, project, id, navigate, cx));
                    self.vm = Some((key, screen));
                }
                let (_, screen) = self.vm.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Queue | Route::Limits => {
                let navigate = self.navigate.clone();
                let screen = self
                    .queue
                    .get_or_insert_with(|| cx.new(|cx| QueueScreen::new(navigate, cx)))
                    .clone();
                screen.update(cx, |screen, cx| {
                    screen.show_limits(route == Route::Limits, cx)
                });
                screen.into_any_element()
            }
            Route::Ephemeral(organisation, project, id) => {
                // Another request replaces the one kept.
                let key = (organisation, project, id);
                if self.ephemeral.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let screen = cx.new(|cx| EphemeralScreen::new(organisation, project, id, cx));
                    self.ephemeral = Some((key, screen));
                }
                let (_, screen) = self.ephemeral.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Routes => {
                let navigate = self.navigate.clone();
                self.routes
                    .get_or_insert_with(|| cx.new(|cx| RoutesScreen::new(navigate, cx)))
                    .clone()
                    .into_any_element()
            }
            Route::RouteDetail(organisation, project, id) => {
                // Another route replaces the one kept.
                let key = (organisation, project, id);
                if self.route.as_ref().is_none_or(|(kept, _)| *kept != key) {
                    let navigate = self.navigate.clone();
                    let screen =
                        cx.new(|cx| RouteScreen::new(organisation, project, id, navigate, cx));
                    self.route = Some((key, screen));
                }
                let (_, screen) = self.route.as_ref().expect("just kept");
                screen.clone().into_any_element()
            }
            Route::Databases | Route::Database(..) => {
                let navigate = self.navigate.clone();
                let screen = self
                    .databases
                    .get_or_insert_with(|| cx.new(|cx| DatabasesScreen::new(navigate, cx)));
                let target = match route {
                    Route::Database(organisation, project, id) => Some((organisation, project, id)),
                    _ => None,
                };
                screen.update(cx, |screen, cx| screen.show(target, cx));
                screen.clone().into_any_element()
            }
        }
    }

    /// Tells a screen that was kept that someone comes back to it.
    pub fn reopened(&self, route: Route, cx: &mut App) {
        let Route::ProjectCanvas(organisation, project) = route else {
            return;
        };
        if let Some(screen) = self.project_canvas(organisation, project).cloned() {
            screen.update(cx, |screen, cx| screen.reopened(cx));
        }
    }

    /// The canvas of a project. It is made when it is not the one kept.
    pub fn open_canvas(
        &mut self,
        organisation: Id,
        project: Id,
        cx: &mut App,
    ) -> Entity<ProjectCanvas> {
        // Another project replaces the one kept, which stops reading.
        let key = (organisation, project);
        if let Some((_, screen)) = self.canvas.as_ref().filter(|(kept, _)| *kept == key) {
            return screen.clone();
        }
        let navigate = self.navigate.clone();
        let screen = cx.new(|cx| ProjectCanvas::new(organisation, project, navigate, cx));
        self.canvas = Some((key, screen.clone()));
        screen
    }

    /// The canvas of a project, if it is the one kept.
    pub fn project_canvas(&self, organisation: Id, project: Id) -> Option<&Entity<ProjectCanvas>> {
        self.canvas
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project))
            .map(|(_, screen)| screen)
    }

    pub(crate) fn detail_heading(&self, route: Route, cx: &mut App) -> Option<AnyElement> {
        Session::global(cx).read(cx).state().me()?;
        match route {
            Route::Vm(organisation, project, id) => self
                .vm(organisation, project, id)?
                .update(cx, |screen, cx| screen.heading(cx)),
            Route::Ephemeral(organisation, project, id) => self
                .ephemeral(organisation, project, id)?
                .update(cx, |screen, cx| screen.heading(cx)),
            Route::RouteDetail(organisation, project, id) => self
                .route(organisation, project, id)?
                .update(cx, |screen, cx| screen.heading(cx)),
            Route::Database(..) => self
                .databases()?
                .update(cx, |screen, cx| screen.heading(cx)),
            _ => None,
        }
    }

    /// The name of the thing that `route` shows, once it has been read. A
    /// screen that shows a list has none.
    pub fn name(&self, route: Route, cx: &App) -> Option<String> {
        match route {
            Route::Organisation(id) => {
                let read = self.organisation(id)?.read(cx).organisation().read(cx);
                read.detail_name(cx).map(str::to_owned)
            }
            // It is the same map, and the panel has the name of the node.
            Route::Node(_) => Some(Route::Nodes.title().into()),
            Route::Project(organisation, project) => {
                let screen = self.project(organisation, project)?.read(cx);
                screen.project().read(cx).detail_name(cx).map(str::to_owned)
            }
            Route::Service(organisation, project, id) => {
                let service = self.service(organisation, project, id)?;
                service
                    .read(cx)
                    .service()
                    .read(cx)
                    .detail_name(cx)
                    .map(str::to_owned)
            }
            Route::Vm(organisation, project, id) => {
                let read = self.vm(organisation, project, id)?.read(cx).vm().read(cx);
                read.detail_name(cx).map(str::to_owned)
            }
            Route::RouteDetail(organisation, project, id) => {
                let screen = self.route(organisation, project, id)?.read(cx);
                let read = screen.route().read(cx);
                read.detail_name(cx).map(str::to_owned)
            }
            Route::Ephemeral(organisation, project, id) => {
                let screen = self.ephemeral(organisation, project, id)?.read(cx);
                let read = screen.request().read(cx);
                read.detail_name(cx).map(str::to_owned)
            }
            Route::ProjectCanvas(organisation, project) => {
                self.project_canvas(organisation, project)?.read(cx).name()
            }
            _ => None,
        }
    }

    pub(crate) fn showing_service_settings(&self, route: Route, cx: &App) -> bool {
        let Route::Service(org, project, service) = route else {
            return false;
        };
        self.service.as_ref().is_some_and(|kept| {
            kept.place == (org, project, service)
                && kept.panel.read(cx).tab() == service_panel::Tab::Settings
        })
    }

    pub(crate) fn showing_service_logs(&self, route: Route, cx: &App) -> bool {
        match route {
            Route::Service(org, project, service) => self.service.as_ref().is_some_and(|kept| {
                kept.place == (org, project, service) && kept.panel.read(cx).showing_logs(cx)
            }),
            Route::ProjectCanvas(org, project) => {
                self.canvas.as_ref().is_some_and(|(place, canvas)| {
                    *place == (org, project) && canvas.read(cx).showing_service_logs(cx)
                })
            }
            _ => false,
        }
    }

    pub fn queue(&self) -> Option<&Entity<QueueScreen>> {
        self.queue.as_ref()
    }

    /// The screen of an ephemeral request, if it is the one kept.
    pub fn ephemeral(
        &self,
        organisation: Id,
        project: Id,
        id: Id,
    ) -> Option<&Entity<EphemeralScreen>> {
        self.ephemeral
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    pub fn routes(&self) -> Option<&Entity<RoutesScreen>> {
        self.routes.as_ref()
    }

    /// The screen of a route, if it is the one kept.
    pub fn route(&self, organisation: Id, project: Id, id: Id) -> Option<&Entity<RouteScreen>> {
        self.route
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    pub fn databases(&self) -> Option<&Entity<DatabasesScreen>> {
        self.databases.as_ref()
    }

    pub fn connection(&self) -> &Entity<ConnectionScreen> {
        &self.connection
    }

    /// The Account screen, once it has been visited.
    pub fn account(&self) -> Option<&Entity<AccountScreen>> {
        self.account.as_ref()
    }

    pub fn installation(&self) -> Option<&Entity<InstallationScreen>> {
        self.installation.as_ref()
    }

    pub fn organisations(&self) -> Option<&Entity<OrganisationsScreen>> {
        self.organisations.as_ref()
    }

    /// The map of the cluster, with a node open beside it or none.
    fn map(&mut self, open: Option<(Id, Entity<NodeScreen>)>, cx: &mut App) -> AnyElement {
        let navigate = self.navigate.clone();
        let nodes = self
            .nodes
            .get_or_insert_with(|| cx.new(|cx| NodesScreen::new(navigate, cx)));
        nodes.update(cx, |nodes, cx| nodes.show(open, cx));
        nodes.clone().into_any_element()
    }

    pub fn nodes(&self) -> Option<&Entity<NodesScreen>> {
        self.nodes.as_ref()
    }

    /// The screen of node `id`, if it is the one kept.
    pub fn node(&self, id: Id) -> Option<&Entity<NodeScreen>> {
        self.node
            .as_ref()
            .filter(|(kept, _)| *kept == id)
            .map(|(_, screen)| screen)
    }

    pub fn settings(&self) -> Option<&Entity<SettingsScreen>> {
        self.settings.as_ref()
    }

    pub fn placement(&self) -> Option<&Entity<PlacementScreen>> {
        self.placement.as_ref()
    }

    /// Lets a screen that `route` leaves behind stop what only its cards need.
    pub fn left_for(&self, route: Route, cx: &mut App) {
        if let Some(projects) = self.projects().filter(|_| route != Route::Projects) {
            projects.update(cx, |screen, cx| screen.rest(cx));
        }
        if let Some(routes) = self.routes().filter(|_| route != Route::Routes) {
            routes.update(cx, |screen, _| screen.rest());
        }
    }

    pub fn projects(&self) -> Option<&Entity<ProjectsScreen>> {
        self.projects.as_ref()
    }

    /// The screen of project `project` of `organisation`, if it is the one
    /// kept.
    pub fn project(&self, organisation: Id, project: Id) -> Option<&Entity<ProjectScreen>> {
        self.project
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project))
            .map(|(_, screen)| screen)
    }

    pub fn services(&self) -> Option<&Entity<ServicesScreen>> {
        self.services.as_ref()
    }

    /// The screen of a service, if it is the one kept.
    pub fn service(&self, organisation: Id, project: Id, id: Id) -> Option<&Entity<ServiceScreen>> {
        self.service
            .as_ref()
            .filter(|kept| kept.place == (organisation, project, id))
            .map(|kept| &kept.service)
    }

    /// The form for a service of a project, if it is the one kept.
    pub fn new_service(&self, organisation: Id, project: Id) -> Option<&Entity<NewServiceScreen>> {
        self.new_service
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project))
            .map(|(_, screen)| screen)
    }

    /// Where a screen looks, such as the organisation and the project, to be
    /// changed beside its title.
    pub fn place(&self, route: Route, cx: &App) -> Vec<AnyElement> {
        let choice = match route {
            Route::Projects => self.projects().map(|screen| screen.read(cx).choice()),
            Route::Services => self.services().map(|screen| screen.read(cx).choice()),
            Route::VirtualMachines => self.vms().map(|screen| screen.read(cx).choice()),
            Route::Queue | Route::Limits => self.queue().map(|screen| screen.read(cx).choice()),
            Route::Routes => self.routes().map(|screen| screen.read(cx).choice()),
            Route::Databases => self.databases().map(|screen| screen.read(cx).choice()),
            _ => None,
        };
        let signed_in = Session::global(cx).read(cx).state().me().is_some();
        let choice = choice.filter(|_| signed_in);
        // The projects are what the first screen lists, so it has no menu of them.
        let with_project = route != Route::Projects;
        choice.map_or_else(Vec::new, |choice| {
            ProjectChoice::menus(choice, with_project, cx)
        })
    }

    /// What a screen puts beside its title.
    pub fn tools(&self, route: Route, cx: &mut App) -> Option<AnyElement> {
        match route {
            Route::ProjectCanvas(organisation, project) => {
                let screen = self.project_canvas(organisation, project)?.clone();
                Some(screen.update(cx, |screen, cx| screen.tools(cx)))
            }
            Route::Services => ServicesScreen::tools(self.services()?, cx),
            Route::VirtualMachines => VmsScreen::tools(self.vms()?, cx),
            Route::Routes => RoutesScreen::tools(self.routes()?, cx),
            Route::Databases | Route::Database(..) => DatabasesScreen::tools(self.databases()?, cx),
            Route::Dashboard => {
                let screen = self.dashboard()?.clone();
                screen.update(cx, |screen, cx| screen.tools(cx))
            }
            _ => None,
        }
    }

    /// The one thing that a screen is most often opened to do, for the bar
    /// above it. A screen has none when there is nothing to do, or when the
    /// person may not do it.
    pub fn main_action(&self, route: Route, cx: &App) -> Option<MainAction> {
        match route {
            Route::Appearance => self
                .appearance
                .as_ref()
                .map(appearance::AppearanceScreen::main_action),
            Route::Projects => ProjectsScreen::main_action(self.projects()?, cx),
            Route::Services => ServicesScreen::main_action(self.services()?, cx),
            Route::VirtualMachines => VmsScreen::main_action(self.vms()?, cx),
            Route::Routes => RoutesScreen::main_action(self.routes()?, cx),
            Route::Databases => DatabasesScreen::main_action(self.databases()?, cx),
            Route::Organisations => OrganisationsScreen::main_action(self.organisations()?, cx),
            _ => None,
        }
    }

    pub fn vms(&self) -> Option<&Entity<VmsScreen>> {
        self.vms.as_ref()
    }

    /// The screen of a virtual machine, if it is the one kept.
    pub fn vm(&self, organisation: Id, project: Id, id: Id) -> Option<&Entity<VmScreen>> {
        self.vm
            .as_ref()
            .filter(|(kept, _)| *kept == (organisation, project, id))
            .map(|(_, screen)| screen)
    }

    /// The screen of organisation `id`, if it is the one kept.
    pub fn organisation(&self, id: Id) -> Option<&Entity<OrganisationScreen>> {
        self.organisation
            .as_ref()
            .filter(|(kept, _)| *kept == id)
            .map(|(_, screen)| screen)
    }
}

/// What a screen that reads from the API shows while nobody is signed in: the
/// way to sign in, or Try again when connecting again could help.
pub(crate) fn signed_out(session: &Entity<Session>, cx: &App) -> AnyElement {
    signed_out_saying(text::unavailable(session.read(cx).state()), session, cx)
}

/// [`signed_out`], in the words of the screen.
fn signed_out_saying(texts: Vec<String>, session: &Entity<Session>, cx: &App) -> AnyElement {
    let state = session.read(cx).state();
    let session = session.clone();
    let sign_in = state.can_sign_in();
    let action = if sign_in {
        Some(text::GO_TO_SIGN_IN)
    } else {
        state.can_retry().then_some(text::TRY_AGAIN)
    };
    kit::signed_out(
        texts,
        action,
        move |_, window, cx| {
            if sign_in {
                window.dispatch_action(Box::new(GoTo(Route::Connection)), cx);
            } else {
                session.update(cx, |session, cx| session.retry_connection(cx));
            }
        },
        cx,
    )
    .into_any_element()
}
