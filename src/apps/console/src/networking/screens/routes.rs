//! The routes of a project. The screen first offers the organisations and
//! their projects, then lists the routes of the project chosen: where each
//! listens, where it sends, its state and its publication. It creates one
//! from a form or from JSON.

use std::{collections::BTreeMap, rc::Rc};

use canaveral_sdk::types::{Id, PermanentRouteConfigBackend, PermanentState, RouteResource};
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, Kind, Live, Published, Session, live},
    kit::{self, MainAction, OnSelect, Symbol},
    model::{
        databases::ServiceName,
        errors::{self, Wording},
        live::LiveState,
        look::{self, Tone},
        route::Route,
        specs::{self, RouteFill, RouteForm},
        text,
        text::{nodes::Names, permanent as shared, routes as words},
    },
    project_canvas::text as canvas,
};

use super::{
    Navigate,
    change_dialog::{self, Change, ChangeDialog, ChoiceSpec, FieldSpec, Form, Values},
    permanent::{self, field},
    scope::ProjectChoice,
};

/// The choice of [`words::BACKEND`] that is a service.
const SERVICE_BACKEND: usize = 0;

/// What the routes publish. The list does not tell, so each is asked for.
enum Reach {
    NotRead,
    /// Of each route that was asked for, or none where that could not be read.
    Of(BTreeMap<Id, Option<Published>>),
    Failed,
}

impl Reach {
    /// How a route does, in the words of the canvas, or nothing before its first
    /// answer. `services` are those of the project, once they are read.
    fn state(
        &self,
        route: &RouteResource,
        services: Option<&[ServiceName]>,
    ) -> Option<(Tone, String)> {
        let read = match self {
            Self::NotRead => None,
            Self::Of(read) => read.get(&route.id).map(Option::as_ref),
            Self::Failed => Some(None),
        };
        standing(route, read, services)
    }
}

/// How a route does, in the words of the canvas, for its card and its page.
/// `read` is what it publishes: nothing before the first answer, and none in it
/// where that could not be read.
pub(super) fn standing(
    route: &RouteResource,
    read: Option<Option<&Published>>,
    services: Option<&[ServiceName]>,
) -> Option<(Tone, String)> {
    if route.state == PermanentState::Deleting {
        let state = canvas::removing();
        return Some((state.tone, state.text));
    }
    let mut stopped = false;
    let backend = &route.spec.workload.config.backend;
    if let (PermanentRouteConfigBackend::Service(to), Some(services)) = (backend, services) {
        match services.iter().find(|known| known.id == to.service_id) {
            Some(service) if service.lacks_port(&to.port) => {
                let gone = canvas::port_gone(&service.name, &to.port);
                return Some((Tone::Danger, gone));
            }
            Some(service) => stopped = service.stopped,
            None => return Some((Tone::Danger, words::SERVICE_GONE.into())),
        }
    }
    let state = match read? {
        Some(Published::Hostname(claim)) => canvas::hostname_state(claim.as_deref(), stopped),
        Some(Published::Port(status)) => canvas::port_state(status.as_ref(), stopped),
        None => return Some((Tone::Idle, words::STATE_UNREAD.into())),
    };
    Some((state.tone, state.text))
}

/// The routes that are asked for what they publish, while they are on screen.
struct Reading {
    routes: Vec<(Id, bool)>,
    published: Entity<Live<BTreeMap<Id, Option<Published>>>>,
    _observing: Subscription,
}

/// The project chosen, and its routes.
struct Chosen {
    key: (Id, Id),
    routes: Entity<Live<Vec<RouteResource>>>,
    /// The names of the services that the routes send to.
    services: Services,
    _observing: [Subscription; 2],
}

pub type Services = Entity<Live<Vec<ServiceName>>>;

/// The services, once they are read. Without them nobody can say that the one
/// behind a route is gone.
pub(super) fn known_services<'a>(services: &Services, cx: &'a App) -> Option<&'a [ServiceName]> {
    services.read(cx).state().items()
}

/// The names of the services read, by their ID.
pub(super) fn service_names(services: &Services, cx: &App) -> Names {
    let services = services.read(cx).state().loaded();
    services
        .into_iter()
        .flatten()
        .map(|service| (service.id, service.name.clone()))
        .collect()
}

/// Where the route sends as its form showed it at first.
pub(super) struct Shown {
    pub(super) backend: Option<usize>,
    pub(super) text: String,
    pub(super) id: String,
}

/// The ID of where the form sends: an ephemeral request by its ID, a service
/// by its ID or its name. What the form showed at first stays the same
/// service, also when it has another name by now or can't be read.
pub(super) fn target_id(
    values: &Values,
    shown: Option<&Shown>,
    services: &Services,
    cx: &App,
) -> Result<String, Wording> {
    let (typed, backend) = (&values.text[2], values.choices[1]);
    if let Some(shown) = shown {
        if shown.backend == backend && shown.text == *typed {
            return Ok(shown.id.clone());
        }
    }
    let typed = typed.trim();
    if backend != Some(SERVICE_BACKEND) {
        return Ok(typed.to_owned());
    }
    let id: Option<Id> = typed.parse().ok();
    let read = services.read(cx).state();
    if !read.has_answered() {
        return id
            .map(|id| id.to_string())
            .ok_or(errors::SERVICES_UNREAD.at(2));
    }
    let services = read.loaded().map_or(&[][..], Vec::as_slice);
    if services.iter().any(|service| Some(service.id) == id) {
        return Ok(typed.to_owned());
    }
    // Services that share a name are listed with their IDs behind it.
    let shared = |service: &ServiceName| service.name == format!("{typed} ({})", service.id);
    if services.iter().any(shared) {
        return Err(errors::SERVICE_NAME_SHARED.at(2));
    }
    let mut named = services
        .iter()
        .filter(|service| service.name.trim() == typed);
    Ok(match (named.next(), named.next()) {
        (Some(service), None) => service.id.to_string(),
        _ => typed.to_owned(),
    })
}

pub struct RoutesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    reading: Option<Reading>,
    reach: Reach,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl RoutesScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |this, session, cx| {
                    // The next person may not see what this one saw.
                    if session.read(cx).state().me().is_none() {
                        this.rest();
                    }
                    cx.notify();
                }),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            chosen: None,
            reading: None,
            reach: Reach::NotRead,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The routes of the project chosen.
    pub fn routes(&self) -> Option<&Entity<Live<Vec<RouteResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.routes)
    }

    /// The services of the project chosen, whose names the routes show.
    pub fn services(&self) -> Option<&Services> {
        self.chosen.as_ref().map(|chosen| &chosen.services)
    }

    /// The dialog that creates a route, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the routes of the project chosen, once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.rest();
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let routes = live::routes(organisation, project, cx);
            let services = live::services(organisation, project, cx);
            Chosen {
                key,
                _observing: [
                    cx.observe(&routes, |_, _, cx| cx.notify()),
                    cx.observe(&services, |_, _, cx| cx.notify()),
                ],
                routes,
                services,
            }
        });
        cx.notify();
    }

    /// Asks for what the routes publish, one request for each, while they are on
    /// screen.
    fn look_into(&mut self, organisation: Id, project: Id, cx: &mut Context<Self>) {
        let routes = match self.routes().map(|routes| routes.read(cx).state()) {
            Some(LiveState::Loaded(routes)) if !routes.is_empty() => routes,
            // The same routes are likely back in a moment.
            Some(LiveState::Loading) => return,
            _ => return self.rest(),
        };
        let routes = routes.iter().map(|it| (it.id, words::is_https(it)));
        let routes: Vec<_> = routes.collect();
        if self.reading.as_ref().is_some_and(|it| it.routes == routes) {
            return;
        }
        let published = api::published(organisation, project, routes.clone(), cx);
        let observing = cx.observe(&published, |this, published, cx| {
            match published.read(cx).state() {
                LiveState::Loaded(read) => this.reach = Reach::Of(read.clone()),
                LiveState::Failed(_) => this.reach = Reach::Failed,
                _ => return,
            }
            cx.notify();
        });
        self.reading = Some(Reading {
            routes,
            published,
            _observing: observing,
        });
    }

    /// Stops asking for it while another screen shows. By the time this one
    /// shows again the answers are old, so they are asked for anew.
    pub fn rest(&mut self) {
        self.reading = None;
        self.reach = Reach::NotRead;
    }

    /// "New route" for the bar above, once a project is chosen.
    pub fn main_action(this: &Entity<Self>, cx: &App) -> Option<MainAction> {
        this.read(cx).chosen.as_ref()?;
        let this = this.clone();
        Some(MainAction {
            id: "new-route",
            label: words::NEW,
            enabled: true,
            on_click: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create(window, cx));
            }),
        })
    }

    /// "New from JSON" for the bar above, once a project is chosen.
    pub fn tools(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        this.read(cx).chosen.as_ref()?;
        let this = this.clone();
        let from_json = kit::Tool {
            id: "new-route-json",
            symbol: Symbol::Json,
            label: shared::NEW_JSON,
            on_press: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create_from_json(window, cx));
            }),
        };
        Some(from_json.into_any_element())
    }

    /// Opens the dialog that creates a route from its form.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else {
            return;
        };
        let ((organisation, project), services) = (chosen.key, chosen.services.clone());
        let reload = permanent::reload_list(Kind::Route, organisation, project);
        let fill = RouteFill {
            name: String::new(),
            listener: Some(0),
            address: String::new(),
            backend: Some(0),
            target: String::new(),
            port: String::new(),
            audience: Some(0),
        };
        let form = route_choices(&fill);
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            route_fields(fill),
            shared::CREATE,
            Box::new(move |values, cx| {
                let target = target_id(values, None, &services, cx)?;
                let entry = specs::route(&route_form(values, &target))?;
                let reload = reload.clone();
                api::create_route(organisation, project, &entry, move |cx| reload(cx), cx)
            }),
        );
        let dialog = change_dialog::open_form(change, form, None, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// Opens the dialog that creates a route from JSON.
    pub fn create_from_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let change = permanent::create_from_json(Kind::Route, words::NEW_JSON_TITLE, key);
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    fn list(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen {
            key,
            routes,
            services,
            ..
        } = self.chosen.as_ref()?;
        let (key, routes, services) = (*key, routes.clone(), services.clone());
        let (organisation, project) = key;
        let reload = routes.clone();
        let navigate = self.navigate.clone();
        self.look_into(organisation, project, cx);
        if let Some(reading) = &self.reading {
            reading.published.read(cx).displayed();
        }
        let reach = &self.reach;
        let known = known_services(&services, cx);
        let list = kit::live(
            "routes-data",
            routes.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |routes| {
                let cards = routes.iter().map(|route| {
                    let navigate = navigate.clone();
                    let to = Route::RouteDetail(organisation, project, route.id);
                    card(
                        route,
                        words::leads_to(route, known),
                        reach.state(route, known),
                        Rc::new(move |window, cx| navigate(to, window, cx)),
                    )
                });
                kit::items("routes", words::LIST, cards.collect(), cx).into_any_element()
            },
            cx,
        );
        Some(list.into_any_element())
    }
}

/// A route by its address, with a line to where it leads, how it does and who
/// may reach it.
fn card(
    route: &RouteResource,
    leads: Result<(String, String), &'static str>,
    state: Option<(Tone, String)>,
    open: OnSelect,
) -> kit::Item {
    let (address, detail) = words::address(route);
    let leads = match leads {
        Ok((to, port)) => words::destination(&to, &port),
        Err(nothing) => nothing.to_owned(),
    };
    let audience = words::audience(&route.spec.workload.config.audience);
    let name = std::iter::once(words::open(route))
        .chain([words::listener(route), leads.clone()])
        .chain(state.as_ref().map(|(_, state)| state.clone()))
        .chain([audience.clone()])
        .collect::<Vec<_>>()
        .join(", ");
    kit::Item::new(
        ElementId::Name(format!("open-{}", route.id).into()),
        Symbol::Kind(look::Kind::Address),
        address,
        [detail, leads, audience].join(" · "),
    )
    .named(name)
    .state(state)
    .open(open)
}

/// The text fields of the form of a route, in order.
pub(super) fn route_fields(fill: RouteFill) -> Vec<FieldSpec> {
    vec![
        field("route-name", text::NAME, fill.name),
        field("route-address", words::ADDRESS, fill.address),
        field("route-target", words::TARGET, fill.target),
        field("route-port", words::PORT, fill.port),
    ]
}

/// The choices of the form of a route: where it listens, where it sends and
/// who may reach it.
pub(super) fn route_choices(fill: &RouteFill) -> Form {
    Form {
        choices: vec![
            ChoiceSpec {
                id: "route-listener",
                name: words::LISTENER,
                options: vec![
                    ("listener-https".into(), words::HTTPS.into()),
                    ("listener-tcp".into(), words::TCP.into()),
                ],
                selected: fill.listener,
            },
            ChoiceSpec {
                id: "route-backend",
                name: words::BACKEND,
                options: vec![
                    ("backend-service".into(), words::SERVICE.into()),
                    ("backend-environment".into(), words::ENVIRONMENT.into()),
                ],
                selected: fill.backend,
            },
            ChoiceSpec {
                id: "route-audience",
                name: words::AUDIENCE,
                options: words::audience_options(),
                selected: fill.audience,
            },
        ],
        ..Form::default()
    }
}

/// What the form of a route holds, to check, with the ID of where it sends.
pub(super) fn route_form<'a>(values: &'a Values, target: &'a str) -> RouteForm<'a> {
    RouteForm {
        name: &values.text[0],
        address: &values.text[1],
        target,
        port: &values.text[3],
        listener: values.choices[0],
        backend: values.choices[1],
        audience: values.choices[2],
    }
}

impl Render for RoutesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        kit::page("routes")
            .children(ProjectChoice::instead(&self.choice, cx))
            .children(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn route(listener: serde_json::Value) -> RouteResource {
        let id = "6d000000-0000-4000-8000-000000000001";
        let organisation = "9a000000-0000-4000-8000-000000000001";
        serde_json::from_value(json!({
            "id": id, "version": 2, "generation": 3, "state": "desired",
            "managedBy": { "kind": "direct" }, "drift": null, "conditions": [], "observed": [],
            "ingressRoutes": null,
            "project": { "organisationId": organisation, "projectId": organisation },
            "spec": { "name": "example-web", "schemaVersion": 1, "workload": {
                "kind": "route", "config": {
                    "listener": listener,
                    "backend": { "kind": "service", "serviceId": id, "port": "http" },
                    "audience": "public",
                },
            } },
        }))
        .unwrap()
    }

    #[test]
    fn a_route_nobody_asked_about_yet_has_no_state() {
        let route = route(json!({ "kind": "https", "hostname": "app.example.com" }));
        // The answer is of the routes that were there before this one.
        assert_eq!(Reach::Of(BTreeMap::new()).state(&route, None), None);
        let unread = Reach::Of(BTreeMap::from([(route.id, None)]));
        let expected = (Tone::Idle, words::STATE_UNREAD.to_owned());
        assert_eq!(unread.state(&route, None), Some(expected));
    }

    /// What stands in the way has the colour of a warning, also at a port.
    #[test]
    fn a_port_with_trouble_does_not_look_like_one_in_order() {
        let route = route(json!({ "kind": "tcp", "port": 5432 }));
        let tone = |state: &str, reason: &str| {
            let status = serde_json::from_value(json!({
                "routeId": route.id, "state": state, "reason": reason, "port": 5432,
                "claimGeneration": 6,
            }));
            let published = Published::Port(Some(status.unwrap()));
            standing(&route, Some(Some(&published)), None).unwrap().0
        };
        assert_eq!(tone("serving", "serving"), Tone::Active);
        assert_eq!(tone("pending", "no_ready_replica"), Tone::Warning);
        assert_eq!(tone("pending", "listener_address_in_use"), Tone::Danger);
    }
}
