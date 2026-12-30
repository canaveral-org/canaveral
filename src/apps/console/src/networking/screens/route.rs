//! One route, reached from the Routes screen: its spec under plain labels,
//! its edit, management and deletion, and what it publishes. An HTTPS route
//! has a hostname claim, with the TXT record that proves it, verification and
//! withdrawal; a TCP route has a publication, which is reserved and
//! withdrawn.

use std::rc::Rc;

use canaveral_sdk::types::{HostnameState, HostnameStatus, Id, IngressStatus, RouteResource};
use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Subscription, WeakEntity,
    Window,
};

use crate::{
    api::{self, live, Kind, Live, Session, WithSpec},
    kit::{self, ButtonKind, ButtonState, Gap},
    model::{
        route::Route,
        specs,
        text::{permanent as shared, routes as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, field, Reload},
    routes::{route_choices, route_fields, route_form, service_names, target_id, Services, Shown},
    Navigate,
};

/// What the route publishes, read once its listener is known.
enum Ingress {
    Hostname(Entity<Live<Option<HostnameStatus>>>),
    Publication(Entity<Live<IngressStatus>>),
}

pub struct RouteScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    route: Entity<Live<WithSpec<RouteResource>>>,
    services: Services,
    ingress: Option<Ingress>,
    _ingress_observing: Option<Subscription>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
}

impl RouteScreen {
    pub fn new(
        organisation: Id,
        project: Id,
        id: Id,
        navigate: Navigate,
        cx: &mut Context<Self>,
    ) -> Self {
        let session = Session::global(cx);
        let route = live::route(organisation, project, id, cx);
        let services = live::services(organisation, project, cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&route, |this, _, cx| {
                    this.follow(cx);
                    cx.notify();
                }),
                cx.observe(&services, |_, _, cx| cx.notify()),
            ],
            organisation,
            project,
            id,
            session,
            route,
            services,
            ingress: None,
            _ingress_observing: None,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn route(&self) -> &Entity<Live<WithSpec<RouteResource>>> {
        &self.route
    }

    /// The services of the project, whose names the route shows.
    pub fn services(&self) -> &Services {
        &self.services
    }

    /// The hostname claim of an HTTPS route, once the route is read.
    pub fn hostname(&self) -> Option<&Entity<Live<Option<HostnameStatus>>>> {
        match &self.ingress {
            Some(Ingress::Hostname(live)) => Some(live),
            _ => None,
        }
    }

    /// The publication of a TCP route, once the route is read.
    pub fn publication(&self) -> Option<&Entity<Live<IngressStatus>>> {
        match &self.ingress {
            Some(Ingress::Publication(live)) => Some(live),
            _ => None,
        }
    }

    /// The dialog that changes the route, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads what the route publishes once its listener is known, and again
    /// when an edit changes it.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(https) = self
            .route
            .read(cx)
            .state()
            .loaded()
            .map(|read| words::is_https(&read.resource))
        else {
            return;
        };
        let place = (self.organisation, self.project, self.id);
        match (&self.ingress, https) {
            (Some(Ingress::Hostname(_)), true) | (Some(Ingress::Publication(_)), false) => {}
            (_, true) => {
                let hostname = live::hostname(place.0, place.1, place.2, cx);
                let observing = cx.observe(&hostname, |_, _, cx| cx.notify());
                self.ingress = Some(Ingress::Hostname(hostname));
                self._ingress_observing = Some(observing);
            }
            (_, false) => {
                let publication = live::publication(place.0, place.1, place.2, cx);
                let observing = cx.observe(&publication, |_, _, cx| cx.notify());
                self.ingress = Some(Ingress::Publication(publication));
                self._ingress_observing = Some(observing);
            }
        }
    }

    fn open(
        &mut self,
        change: Change,
        form: Form,
        done: Option<Done>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = change_dialog::open_form(change, form, done, window, cx);
        self.dialog = Some(dialog.downgrade());
        if let Some(read) = self.loaded(cx) {
            change_dialog::about(&self.dialog, read.resource.spec.name, cx);
        }
    }

    fn place(&self) -> api::Place {
        (self.organisation, self.project, self.id)
    }

    /// Reads the route again, the list it is in and what it publishes.
    fn reload(&self) -> Reload {
        let (organisation, project, route) = (self.organisation, self.project, self.route.clone());
        let hostname = self.hostname().cloned();
        let publication = self.publication().cloned();
        Rc::new(move |cx| {
            route.update(cx, |live, cx| live.reload(cx));
            live::reload_routes(organisation, project, cx);
            if let Some(hostname) = &hostname {
                hostname.update(cx, |live, cx| live.reload(cx));
            }
            if let Some(publication) = &publication {
                publication.update(cx, |live, cx| live.reload(cx));
            }
        })
    }

    fn loaded(&self, cx: &Context<Self>) -> Option<WithSpec<RouteResource>> {
        self.route.read(cx).state().loaded().cloned()
    }

    /// Opens the form that edits the route, filled in as it was read.
    pub fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let mut fill = specs::route_fill(&read.resource.spec);
        let id = fill.target.clone();
        if let Ok(id) = id.parse() {
            fill.target = service_names(&self.services, cx).of(id);
        }
        let shown = Shown {
            backend: fill.backend,
            text: fill.target.clone(),
            id,
        };
        let services = self.services.clone();
        let form = route_choices(&fill);
        let (place, version, reload) = (self.place(), read.resource.version, self.reload());
        let spec = read.spec;
        let change = Change::new(
            words::EDIT_TITLE,
            words::EDIT_INTRO,
            route_fields(fill),
            shared::SAVE,
            Box::new(move |values, cx| {
                let target = target_id(values, Some(&shown), &services, cx)?;
                let entry = specs::route(&route_form(values, &target))?;
                let reload = reload.clone();
                api::edit_route(place, version, &spec, &entry, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that edits the spec as JSON.
    pub fn edit_as_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let change = permanent::edit_as_json(
            Kind::Route,
            words::EDIT_JSON_TITLE,
            self.place(),
            permanent::fixed(read.resource.version),
            api::spec_text(&read.spec),
            self.reload(),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that changes who manages the route.
    pub fn manage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, form) = permanent::manage(
            Kind::Route,
            self.place(),
            permanent::fixed(read.resource.version),
            self.reload(),
        );
        self.open(change, form, None, window, cx);
    }

    /// Opens the dialog that deletes the route, then goes back to the list.
    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (change, done) = permanent::delete(
            Kind::Route,
            (words::DELETE_TITLE, words::DELETE_INTRO),
            self.place(),
            permanent::fixed(read.resource.version),
            self.reload(),
            (self.navigate.clone(), Route::Routes),
        );
        self.open(change, Form::default(), Some(done), window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// Opens the dialog that claims the route's hostname, on the route's
    /// generation.
    pub fn claim(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, generation, reload) = (self.place(), read.resource.generation, self.reload());
        let change = Change::new(
            words::CLAIM_TITLE,
            words::CLAIM_INTRO,
            vec![field("claim-nodes", words::NODES, String::new())],
            words::CLAIM,
            Box::new(move |values, cx| {
                let nodes = specs::nodes(&values.text[0]).map_err(|error| error.at(0))?;
                let reload = reload.clone();
                api::claim_hostname(place, generation, nodes, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// The claim that was read, if any.
    fn claim_read(&self, cx: &Context<Self>) -> Option<HostnameStatus> {
        self.hostname()?
            .read(cx)
            .state()
            .loaded()
            .cloned()
            .flatten()
    }

    /// Opens the dialog that verifies the hostname, on the claim's generation.
    pub fn verify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.claim_read(cx) else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change {
            // The API also accepts a check that finds no proof.
            outcome: Some(words::checked),
            ..Change::new(
                words::VERIFY_TITLE,
                words::VERIFY_INTRO,
                Vec::new(),
                words::VERIFY,
                Box::new(move |_, cx| {
                    let reload = reload.clone();
                    api::verify_hostname(place, status.generation, move |cx| reload(cx), cx)
                }),
            )
        };
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that withdraws the hostname claim.
    pub fn withdraw_hostname(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.claim_read(cx) else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change::new(
            words::WITHDRAW_HOSTNAME_TITLE,
            words::WITHDRAW_HOSTNAME_INTRO,
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_hostname(place, status.generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
        change_dialog::takes_away(&self.dialog, status.hostname, cx);
    }

    /// Opens the dialog that publishes the TCP port, on the route's
    /// generation.
    pub fn publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(read) = self.loaded(cx) else {
            return;
        };
        let (place, generation, reload) = (self.place(), read.resource.generation, self.reload());
        let change = Change::new(
            words::PUBLISH_TITLE,
            words::PUBLISH_INTRO,
            vec![field("publish-binds", words::BINDS, String::new())],
            words::PUBLISH,
            Box::new(move |values, cx| {
                let binds = specs::binds(&values.text[0]).map_err(|error| error.at(0))?;
                let reload = reload.clone();
                api::publish(place, generation, binds, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
    }

    /// Opens the dialog that withdraws the publication, on the claim's
    /// generation.
    pub fn withdraw_publication(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self
            .publication()
            .and_then(|live| live.read(cx).state().loaded())
            .and_then(|status| status.claim_generation)
        else {
            return;
        };
        let (place, reload) = (self.place(), self.reload());
        let change = Change::new(
            words::WITHDRAW_PUBLICATION_TITLE,
            words::WITHDRAW_PUBLICATION_INTRO,
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_publication(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, Form::default(), None, window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    fn actions(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        kit::row(
            "route-changes",
            vec![
                kit::button_of(
                    "edit",
                    shared::EDIT,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.edit(window, cx)),
                )
                .named(shared::edit_name(name))
                .into_any_element(),
                kit::button_of(
                    "edit-json",
                    shared::EDIT_JSON,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.edit_as_json(window, cx)),
                )
                .into_any_element(),
                kit::button_of(
                    "manage",
                    shared::MANAGE,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.manage(window, cx)),
                )
                .into_any_element(),
                kit::button_of(
                    "delete",
                    shared::DELETE,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.delete(window, cx)),
                )
                .into_any_element(),
            ],
        )
        .into_any_element()
    }

    fn hostname_section(
        &self,
        hostname: &Entity<Live<Option<HostnameStatus>>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = hostname.read(cx).state().loaded().cloned().flatten();
        let answered = hostname.read(cx).state().has_answered();
        let mut buttons = Vec::new();
        match &status {
            None if answered => buttons.push(
                kit::button_of(
                    "claim",
                    words::CLAIM,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.claim(window, cx)),
                )
                .into_any_element(),
            ),
            Some(status) => {
                let open = !matches!(
                    status.state,
                    HostnameState::Withdrawing | HostnameState::Released
                );
                if open {
                    buttons.push(
                        kit::button_of(
                            "verify",
                            words::VERIFY,
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            cx.listener(|this, _, window, cx| this.verify(window, cx)),
                        )
                        .into_any_element(),
                    );
                    buttons.push(
                        kit::button_of(
                            "withdraw-hostname",
                            words::WITHDRAW_HOSTNAME,
                            ButtonKind::Usual,
                            ButtonState::Ready,
                            cx.listener(|this, _, window, cx| this.withdraw_hostname(window, cx)),
                        )
                        .into_any_element(),
                    );
                }
            }
            None => {}
        }
        let reload = hostname.clone();
        let content = kit::live(
            "hostname-data",
            hostname.read(cx).state(),
            kit::LiveText {
                loading: words::HOSTNAME_LOADING,
                empty: vec![words::NO_HOSTNAME.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |status| {
                let Some(status) = status else {
                    return kit::column("no-hostname-details", Gap::None).into_any_element();
                };
                kit::column("hostname-details", Gap::Related)
                    .children(
                        (status.state == HostnameState::Pending)
                            .then(|| kit::note("proof", words::proof(status), cx)),
                    )
                    .child(kit::table("hostname-fields", words::hostname(status), cx))
                    .into_any_element()
            },
            cx,
        );
        kit::section(
            "hostname",
            words::HOSTNAME_SECTION,
            kit::column("hostname-content", Gap::Related)
                .children((!buttons.is_empty()).then(|| kit::row("hostname-actions", buttons)))
                .child(content),
            cx,
        )
        .into_any_element()
    }

    fn publication_section(
        &self,
        publication: &Entity<Live<IngressStatus>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = publication.read(cx).state().loaded().cloned();
        let mut buttons = Vec::new();
        if let Some(status) = &status {
            buttons.push(match status.claim_generation {
                None => kit::button_of(
                    "publish",
                    words::PUBLISH,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.publish(window, cx)),
                )
                .into_any_element(),
                Some(_) => kit::button_of(
                    "withdraw-publication",
                    words::WITHDRAW_PUBLICATION,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.withdraw_publication(window, cx)),
                )
                .into_any_element(),
            });
        }
        let reload = publication.clone();
        let content = kit::live(
            "publication-data",
            publication.read(cx).state(),
            kit::LiveText {
                loading: words::PUBLICATION_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |status| {
                kit::table("publication-fields", words::publication(status), cx).into_any_element()
            },
            cx,
        );
        kit::section(
            "publication",
            words::PUBLICATION_SECTION,
            kit::column("publication-content", Gap::Related)
                .children((!buttons.is_empty()).then(|| kit::row("publication-actions", buttons)))
                .child(content),
            cx,
        )
        .into_any_element()
    }
}

impl Render for RouteScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let name = self
            .route
            .read(cx)
            .state()
            .loaded()
            .map(|read| read.resource.spec.name.clone());
        let actions = name.map(|name| self.actions(&name, cx));
        let ingress = match &self.ingress {
            Some(Ingress::Hostname(hostname)) => Some(self.hostname_section(&hostname.clone(), cx)),
            Some(Ingress::Publication(publication)) => {
                Some(self.publication_section(&publication.clone(), cx))
            }
            None => None,
        };
        let route = self.route.clone();
        let services = service_names(&self.services, cx);
        let details = kit::live(
            "route-data",
            self.route.read(cx).state(),
            kit::LiveText {
                loading: words::ROUTE_LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| route.update(cx, |live, cx| live.reload(cx)),
            |read| {
                kit::table(
                    "route-fields",
                    words::details(&read.resource, &services),
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        kit::page("route-page")
            .child(kit::section(
                "details",
                words::DETAILS_SECTION,
                kit::column("route-details", Gap::Related)
                    .children(actions)
                    .child(details),
                cx,
            ))
            .children(ingress)
            .into_any_element()
    }
}
