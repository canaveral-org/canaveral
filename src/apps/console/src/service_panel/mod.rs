//! One service to look at: how it does, its copies on the machines they run
//! on, where it is reached, its volumes, and what can be done with it. It is
//! the panel beside a project's canvas, and the service's own screen.
//!
//! The canvas opens it with [`open`] and draws what that returns:
//!
//! ```ignore
//! let place = (organisation, project, service);
//! let panel = service_panel::open(place, navigate, close, cx);
//! // Later, in a column that can shrink:
//! div().w(kit::points(service_panel::WIDTH)).h_full().child(panel.clone())
//! ```
//!
//! The panel reads the service itself and keeps reading while it is kept, so
//! the canvas drops it when the selection changes.

mod deployments;
mod log_view;
pub mod model;
mod secrets;
mod variables;
mod view;
mod volumes;

use std::{collections::BTreeSet, rc::Rc};

use canaveral_sdk::types::{
    DatabaseResource, Id, RouteResource, SecretResource, ServiceResource, ServiceVersions,
    VmResource, VolumeResource,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, ScrollHandle, Subscription,
    Window,
};

use crate::{
    api::{live, Live, Place},
    model::{live::LiveState, route::Route, usage::Usage, volume_use},
    screens::{service::ServiceScreen, Navigate},
};

/// The width that suits the panel beside a canvas, in points.
pub const WIDTH: f32 = 520.;
const INSET: f32 = 24.;
const TABS: usize = model::text::TAB_NAMES.len();
const SETTINGS: usize = model::text::SETTING_NAMES.len();

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    Deployments,
    Variables,
    Metrics,
    Logs,
    Settings,
}

impl Tab {
    const ALL: [Self; TABS] = [
        Self::Deployments,
        Self::Variables,
        Self::Metrics,
        Self::Logs,
        Self::Settings,
    ];
}

/// Called when the panel is no longer wanted: someone closed it, or removed
/// the service. The canvas then drops the panel and its selection.
pub type Close = Rc<dyn Fn(&mut Window, &mut App)>;

type ChangeAccess = Rc<dyn Fn(&App) -> bool>;

/// The panel of one service, for beside the canvas. `navigate` goes to the
/// screens that the panel leads to, such as the service's own.
pub fn open(place: Place, navigate: Navigate, close: Close, cx: &mut App) -> Entity<ServicePanel> {
    cx.new(|cx| ServicePanel::new(place, navigate, Some(close), cx))
}

/// The same panel as the service's own screen. Its title is above it.
pub(crate) fn screen(place: Place, navigate: Navigate, cx: &mut App) -> Entity<ServicePanel> {
    cx.new(|cx| ServicePanel::new(place, navigate, None, cx))
}

struct HistoryRead {
    epoch: u64,
    at: u64,
    versions: ServiceVersions,
}

pub struct ServicePanel {
    place: Place,
    /// What is read of the service, and the dialogs that change it.
    service: Entity<ServiceScreen>,
    /// The routes of its project, of which some may lead to it.
    routes: Entity<Live<Vec<RouteResource>>>,
    /// The services of its project, of which another may have its name.
    services: Entity<Live<Vec<ServiceResource>>>,
    /// The volumes of its project, once the service turns out to use one or to
    /// be able to.
    volumes: Option<Entity<Live<Vec<VolumeResource>>>>,
    /// The secrets of its project by name, for whoever may see them.
    secrets: Entity<Live<Vec<SecretResource>>>,
    /// The virtual machines of its project, once there is a volume that it can
    /// have unless one of them does.
    vms: Option<Entity<Live<Vec<VmResource>>>>,
    /// What its copies use, for the settings they have. Other settings start
    /// other copies, which use something else.
    usage: Option<(u64, Entity<Live<Usage>>, Subscription)>,
    /// The use as it was read last, also when a later read failed.
    used: Option<Usage>,
    /// That the cluster answered once, so a 404 means that the service is gone.
    measures: bool,
    /// How it closes, when it is beside a canvas.
    beside: Option<Close>,
    take_over: Option<Close>,
    change_unavailable: Option<&'static str>,
    access: Option<ChangeAccess>,
    members: Option<Entity<Live<Vec<canaveral_sdk::types::ProjectMember>>>>,
    database_volumes: Option<Option<BTreeSet<Id>>>,
    navigate: Navigate,
    /// What can be changed is shown.
    changing: bool,
    tab: Tab,
    tabs: [FocusHandle; TABS],
    setting: usize,
    settings: [FocusHandle; SETTINGS],
    settings_scroll: ScrollHandle,
    volume_focus: std::collections::BTreeMap<Id, FocusHandle>,
    as_text: bool,
    databases: Option<(Entity<Live<Vec<DatabaseResource>>>, Subscription)>,
    versions: Entity<Live<ServiceVersions>>,
    history: Option<HistoryRead>,
    version_generation: Option<u64>,
    logs: Option<(Entity<log_view::LogView>, Subscription)>,
    /// The technical details are open.
    technical: Entity<bool>,
    /// The button that showed it. The focus returns there after a change.
    change_button: Option<FocusHandle>,
    focus: FocusHandle,
    /// Of the buttons in its head.
    buttons: [FocusHandle; 2],
    _observing: Vec<Subscription>,
}

impl ServicePanel {
    fn new(
        place: Place,
        navigate: Navigate,
        beside: Option<Close>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (organisation, project, id) = place;
        // The dialogs leave for the list once the service is removed. Beside
        // a canvas there is no list to go to, and the panel closes instead.
        let leave: Navigate = match beside.clone() {
            Some(close) => Rc::new(move |_: Route, window, cx| close(window, cx)),
            None => navigate.clone(),
        };
        let service = cx.new(|cx| ServiceScreen::new(organisation, project, id, leave, cx));
        let routes = live::routes(organisation, project, cx);
        let services = live::service_resources(organisation, project, cx);
        let secrets = live::secrets(organisation, project, cx);
        let technical = cx.new(|_| false);
        let versions = live::service_versions(place, cx);
        Self {
            _observing: vec![
                cx.observe(&service, |this, _, cx| this.follow(cx)),
                cx.observe(&routes, |_, _, cx| cx.notify()),
                cx.observe(&services, |this, _, cx| this.follow(cx)),
                cx.observe(&secrets, |_, _, cx| cx.notify()),
                cx.observe(&technical, |_, _, cx| cx.notify()),
                cx.observe(&versions, |this, _, cx| this.keep_history(cx)),
            ],
            place,
            service,
            routes,
            services,
            volumes: None,
            secrets,
            vms: None,
            usage: None,
            used: None,
            measures: false,
            beside,
            take_over: None,
            change_unavailable: None,
            access: None,
            members: None,
            database_volumes: None,
            navigate,
            changing: false,
            tab: Tab::Deployments,
            tabs: std::array::from_fn(|_| cx.focus_handle()),
            setting: 0,
            settings: std::array::from_fn(|_| cx.focus_handle()),
            settings_scroll: ScrollHandle::new(),
            volume_focus: Default::default(),
            as_text: false,
            databases: None,
            versions,
            history: None,
            version_generation: None,
            logs: None,
            technical,
            change_button: None,
            focus: cx.focus_handle(),
            buttons: [cx.focus_handle(), cx.focus_handle()],
        }
    }

    pub fn service(&self) -> &Entity<ServiceScreen> {
        &self.service
    }

    pub(crate) fn tab(&self) -> Tab {
        self.tab
    }

    pub(crate) fn restore_tab(&mut self, tab: Tab) {
        self.tab = tab;
    }

    fn keep_history(&mut self, cx: &mut Context<Self>) {
        let session = self.service.read(cx).session();
        let epoch = session.read(cx).epoch();
        let versions = self.versions.read(cx);
        if let Some((epoch, versions)) = epoch.zip(versions.state().loaded()) {
            self.history = Some(HistoryRead {
                epoch,
                at: crate::model::format::now(),
                versions: versions.clone(),
            });
        } else if versions.refused() || self.history.as_ref().map(|read| read.epoch) != epoch {
            self.history = None;
        }
        cx.notify();
    }

    fn activate(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        if tab != Tab::Variables {
            self.databases = None;
        }
        if tab != Tab::Logs {
            self.logs = None;
        } else {
            self.start_logs(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn showing_logs(&self, cx: &App) -> bool {
        self.logs.as_ref().is_some_and(|(logs, _)| {
            logs.read(cx).authorized(cx) && !self.service.read(cx).service().read(cx).refused()
        })
    }

    /// Dropping the reader cancels both a pending request and its timer.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        let databases = self.databases.take();
        if self.logs.take().is_some() || databases.is_some() {
            cx.notify();
        }
    }

    pub(crate) fn pause_logs(&self, paused: bool, cx: &mut App) {
        if let Some((logs, _)) = &self.logs {
            logs.update(cx, |logs, cx| logs.set_paused(paused, cx));
        }
    }

    pub(crate) fn set_change_unavailable(
        &mut self,
        why: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.pause_logs(why.is_some(), cx);
        if self.change_unavailable != why {
            self.change_unavailable = why;
            let tile = self.service.read(cx).tile().clone();
            tile.update(cx, |tile, cx| tile.set_change_unavailable(why, cx));
            cx.notify();
        }
    }

    pub(crate) fn set_database_volumes(
        &mut self,
        volumes: Option<BTreeSet<Id>>,
        cx: &mut Context<Self>,
    ) {
        if self.database_volumes.as_ref() != Some(&volumes) {
            self.database_volumes = Some(volumes);
            cx.notify();
        }
    }

    pub(crate) fn check_access(&mut self, check: ChangeAccess) {
        self.access = Some(check);
    }

    fn may_change_now(&self, cx: &App) -> bool {
        if let Some(check) = &self.access {
            return check(cx);
        }
        let session = self.service.read(cx).session();
        let state = session.read(cx).state();
        let Some(me) = state.me() else { return false };
        let Some(membership) = me
            .memberships
            .iter()
            .find(|member| member.organisation_id == self.place.0)
        else {
            return false;
        };
        if self
            .members
            .as_ref()
            .is_some_and(|members| members.read(cx).refused())
        {
            return false;
        }
        // A service may be opened from a scope that cannot list project members.
        // In that case the mutation API still checks the role.
        self.members
            .as_ref()
            .and_then(|members| members.read(cx).state().items())
            .is_none_or(|members| {
                members.iter().any(|member| {
                    member.organisation_member_id == membership.id
                        && member.role == canaveral_sdk::types::ProjectRole::Admin
                })
            })
    }

    pub(crate) fn offer_takeover(&mut self, take_over: Close) {
        self.take_over = Some(take_over);
    }

    fn managed_on_canvas(&self, service: &ServiceResource) -> Option<String> {
        self.beside.as_ref()?;
        crate::project_canvas::text::manager(&service.managed_by)
            .map(crate::project_canvas::text::changed_there)
    }

    /// Reads what the copies use, and the volumes once the service names one.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if let Some((logs, _)) = &self.logs {
            let service = self.service.read(cx);
            if service.service().read(cx).refused() || !logs.read(cx).authorized(cx) {
                self.logs = None;
                self.tab = Tab::Deployments;
            } else if let Some(read) = service.shown(cx) {
                let sources = model::logs::Sources::new(&read.resource, service.nodes(cx));
                logs.update(cx, |logs, cx| logs.sources(sources, cx));
            }
        }
        let service = self.service.read(cx);
        let read = service.service().read(cx).state().loaded();
        let signed_in = service.signed_in(cx);
        let generation = read.map(|read| read.resource.generation);
        let wants_volumes = read.is_some_and(|read| {
            let containers = &read.resource.spec.workload.config.containers;
            // One that can get a volume is offered those of the project.
            volume_use::takes(&read.resource)
                || containers.iter().any(|one| !one.volumes.is_empty())
        });
        if let Some(generation) = generation {
            if self.tab == Tab::Deployments
                && self
                    .version_generation
                    .replace(generation)
                    .is_some_and(|before| before != generation)
            {
                self.versions.update(cx, |live, cx| live.reload(cx));
            }
        }
        if !signed_in {
            // Someone else may sign in, who may not read this.
            (self.usage, self.used) = (None, None);
        } else if let Some(generation) =
            generation.filter(|new| self.usage.as_ref().is_none_or(|(of, ..)| of != new))
        {
            let (organisation, project, id) = self.place;
            let usage = live::service_usage(organisation, project, id, cx);
            let observing = cx.observe(&usage, |this, usage, cx| {
                let usage = usage.read(cx);
                if let LiveState::Loaded(used) = usage.state() {
                    this.used = Some(used.clone());
                    this.measures = true;
                } else if usage.refused() || matches!(usage.state(), LiveState::Loading) {
                    // What was read before is no longer theirs to see, or from
                    // before the panel was off screen, which may be hours ago.
                    this.used = None;
                }
                cx.notify();
            });
            self.usage = Some((generation, usage, observing));
            self.used = None;
        }
        if self.volumes.is_none() && wants_volumes {
            let (organisation, project, _) = self.place;
            let volumes = live::volumes(organisation, project, cx);
            self._observing
                .push(cx.observe(&volumes, |this, _, cx| this.follow(cx)));
            self.volumes = Some(volumes);
        }
        let service = self.service.read(cx);
        let read = service.service().read(cx).state().loaded();
        let offers = read.is_some_and(|read| {
            volume_use::takes(&read.resource) && !self.offers(&read.resource, &[], cx).is_empty()
        });
        if self.vms.is_none() && offers {
            let (organisation, project, _) = self.place;
            let vms = live::vms(organisation, project, cx);
            self._observing
                .push(cx.observe(&vms, |_, _, cx| cx.notify()));
            self.vms = Some(vms);
        }
        cx.notify();
    }

    fn close(&self, window: &mut Window, cx: &mut App) {
        if let Some(close) = self.beside.clone() {
            close(window, cx);
        } else {
            window.dispatch_action(Box::new(crate::shell::GoBack), cx);
        }
    }
}

impl Focusable for ServicePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
