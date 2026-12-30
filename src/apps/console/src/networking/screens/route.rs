//! One route, reached from the Routes screen: its spec under plain labels,
//! its edit, management and deletion, and what it publishes. An HTTPS route
//! has a hostname claim, with the TXT record that proves it, verification and
//! withdrawal; a TCP route has a publication, which is reserved and
//! withdrawn.

use std::rc::Rc;

use canaveral_sdk::types::{
    HostnameState, HostnameStatus, Id, IngressStatus, Node, PermanentRouteConfigBackend,
    RouteResource,
};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, Render, Subscription,
    WeakEntity, Window,
};

use crate::{
    api::{self, live, Kind, Live, Published, Session, WithSpec},
    kit::{self, ButtonKind, ButtonState, Gap, OnSelect},
    model::{
        live::LiveState,
        look::{Kind as LookKind, Tone},
        route::Route,
        specs,
        text::{permanent as shared, routes as words},
    },
};

use super::{
    change_dialog::{self, Change, ChangeDialog, Done, Form},
    permanent::{self, field, Reload},
    routes::{
        known_services, route_choices, route_fields, route_form, service_names, standing,
        target_id, Services, Shown,
    },
    Navigate,
};

/// What the route publishes, read once its listener is known.
enum Ingress {
    Hostname(Entity<Live<Option<HostnameStatus>>>),
    Publication(Entity<Live<IngressStatus>>),
}

/// What was read, as `published` makes it, none in it where that failed and
/// nothing while it is on its way.
fn answer<T>(
    state: &LiveState<T>,
    published: impl Fn(Option<&T>) -> Published,
) -> Option<Option<Published>> {
    match state {
        LiveState::Loaded(read) => Some(Some(published(Some(read)))),
        LiveState::Empty => Some(Some(published(None))),
        LiveState::Failed(_) => Some(None),
        LiveState::SignedOut | LiveState::Loading => None,
    }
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
    machines: Option<(Entity<Live<Vec<Node>>>, Subscription)>,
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
                cx.observe(&session, |this, _, cx| this.follow_machines(cx)),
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
            machines: None,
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
                let observing = cx.observe(&hostname, |this, _, cx| this.follow_machines(cx));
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

    fn follow_machines(&mut self, cx: &mut Context<Self>) {
        let has_machines = self
            .hostname()
            .and_then(|hostname| hostname.read(cx).state().loaded())
            .and_then(Option::as_ref)
            .is_some_and(|claim| !claim.ready_nodes.is_empty());
        let operator = self
            .session
            .read(cx)
            .state()
            .me()
            .is_some_and(|me| me.account.operator);
        if !has_machines || !operator {
            self.machines = None;
        } else if self.machines.is_none() {
            let machines = live::nodes(cx);
            let observing = cx.observe(&machines, |_, _, cx| cx.notify());
            self.machines = Some((machines, observing));
        }
        cx.notify();
    }

    fn served_by(&self, cx: &Context<Self>) -> Option<String> {
        let ready = &self
            .hostname()?
            .read(cx)
            .state()
            .loaded()?
            .as_ref()?
            .ready_nodes;
        if ready.is_empty() {
            return None;
        }
        let known = self
            .machines
            .as_ref()
            .and_then(|(live, _)| live.read(cx).state().loaded());
        let mut names: Vec<_> = ready
            .iter()
            .filter_map(|id| known?.iter().find(|machine| machine.id == *id))
            .map(|machine| machine.name.clone())
            .collect();
        match ready.len() - names.len() {
            0 => {}
            1 => names.push("1 machine".into()),
            count => names.push(format!("{count} machines")),
        }
        Some(names.join(", "))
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
        let (place, version, reload) = (self.place(), read.revision.clone(), self.reload());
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
                api::edit_route(
                    place,
                    version.clone(),
                    &spec,
                    &entry,
                    move |cx| reload(cx),
                    cx,
                )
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
            permanent::fixed(read.revision),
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
            permanent::fixed(read.revision),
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
            permanent::fixed(read.revision),
            self.reload(),
            (self.navigate.clone(), Route::Routes),
        );
        let form = Form::default().with_consequences(words::DELETE_LOST, words::DELETE_KEPT);
        self.open(change, form, Some(done), window, cx);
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
            "",
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_hostname(place, status.generation, move |cx| reload(cx), cx)
            }),
        );
        let form =
            Form::default().with_consequences(words::WITHDRAW_HOSTNAME_INTRO, words::WITHDRAW_KEPT);
        self.open(change, form, None, window, cx);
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
            "",
            Vec::new(),
            words::WITHDRAW,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::withdraw_publication(place, generation, move |cx| reload(cx), cx)
            }),
        );
        let form = Form::default()
            .with_consequences(words::WITHDRAW_PUBLICATION_INTRO, words::WITHDRAW_KEPT);
        self.open(change, form, None, window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// How the route does, by the same rule as on its card.
    fn standing(&self, route: &RouteResource, cx: &App) -> Option<(Tone, String)> {
        let read = match self.ingress.as_ref() {
            None => None,
            Some(Ingress::Hostname(live)) => answer(live.read(cx).state(), |claim| {
                Published::Hostname(claim.cloned().flatten().map(Box::new))
            }),
            Some(Ingress::Publication(live)) => answer(live.read(cx).state(), |status| {
                Published::Port(status.cloned())
            }),
        };
        let services = known_services(&self.services, cx);
        standing(route, read.as_ref().map(Option::as_ref), services)
    }

    pub(crate) fn heading(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let route = &self.route.read(cx).state().loaded()?.resource;
        let name = words::detail_title(route);
        let claim = self
            .hostname()
            .and_then(|live| live.read(cx).state().loaded())
            .and_then(Option::as_ref);
        let publication = self
            .publication()
            .and_then(|live| live.read(cx).state().loaded());
        let edit = kit::button_of(
            "edit",
            shared::EDIT,
            ButtonKind::Usual,
            ButtonState::Ready,
            cx.listener(|this, _, window, cx| this.edit(window, cx)),
        )
        .named(shared::edit_name(&name));
        let mut commands = vec![
            (
                shared::EDIT_TEXT,
                Self::edit_as_json as fn(&mut Self, &mut Window, &mut Context<Self>),
            ),
            (shared::WHO_MANAGES, Self::manage),
        ];
        if let Some(claim) = claim {
            if !matches!(
                claim.state,
                HostnameState::Withdrawing | HostnameState::Released
            ) {
                if claim.state != HostnameState::Pending {
                    commands.push((words::VERIFY, Self::verify));
                }
                commands.push((words::WITHDRAW, Self::withdraw_hostname));
            }
        }
        if publication.is_some_and(|publication| publication.claim_generation.is_some()) {
            commands.push((words::WITHDRAW, Self::withdraw_publication));
        }
        commands.push((shared::REMOVE, Self::delete));
        let entries = commands.into_iter().map(|(label, command)| {
            let screen = cx.weak_entity();
            let select: OnSelect = Rc::new(move |window, cx| {
                let _ = screen.update(cx, |this, cx| command(this, window, cx));
            });
            (label.into(), select)
        });
        let more = kit::more(
            "address-more",
            crate::model::text::row_actions(&name),
            true,
            entries.collect(),
        );
        Some(
            kit::detail_heading(
                LookKind::Address,
                name,
                self.standing(route, cx),
                vec![edit.into_any_element(), more.into_any_element()],
                cx,
            )
            .into_any_element(),
        )
    }

    fn dns_record(&self, status: &HostnameStatus, cx: &Context<Self>) -> AnyElement {
        let instruction = format!(
            "Add this record where you manage DNS for {}",
            status.hostname
        );
        let fields = [
            ("type", "Type", "TXT"),
            ("name", "Name", status.txt_name.as_str()),
            ("value", "Value", status.txt_value.as_str()),
        ];
        let rows = fields
            .into_iter()
            .map(|(id, name, value)| {
                let value = value.to_owned();
                let copy = kit::copy_button(
                    "copy-record",
                    value.clone(),
                    format!("Copy record {}", name.to_lowercase()),
                );
                let text = kit::spoken("record-text", value.clone(), value);
                kit::SettingRow::with_value(id, name, kit::copy_line(text, copy))
            })
            .collect();
        let record = kit::setting_rows("dns-record", "DNS record", rows, cx);
        let mut content =
            vec![
                kit::wide_section("dns-instruction", instruction.clone(), record, cx)
                    .into_any_element(),
            ];
        content.extend(
            words::last_check(status)
                .map(|check| kit::quiet_line("last-check", check, cx).into_any_element()),
        );
        content.push(
            kit::button_of(
                "verify",
                words::VERIFY,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.verify(window, cx)),
            )
            .into_any_element(),
        );
        kit::setting_card("dns-proof", instruction, content).into_any_element()
    }

    /// What there is to say of the claim that was read, below its state.
    fn hostname_notes(&self, status: &HostnameStatus, cx: &Context<Self>) -> Vec<String> {
        let route = self.route.read(cx).state().loaded();
        let standing = route.and_then(|read| self.standing(&read.resource, cx));
        let works = standing.is_some_and(|(tone, _)| tone == Tone::Active);
        words::hostname_notice(status, works)
    }

    fn hostname_section(
        &self,
        hostname: &Entity<Live<Option<HostnameStatus>>>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let state = hostname.read(cx).state();
        let read = state.loaded().and_then(Option::as_ref);
        let read = read.filter(|status| status.state != HostnameState::Pending);
        let notes = read.map(|status| self.hostname_notes(status, cx));
        if notes.as_ref().is_some_and(Vec::is_empty) {
            return None;
        }
        let notes = notes.unwrap_or_default();
        let claim = matches!(state, LiveState::Empty | LiveState::Loaded(None)).then(|| {
            kit::button_of(
                "claim",
                words::CLAIM,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.claim(window, cx)),
            )
        });
        let reload = hostname.clone();
        let content = kit::live(
            "hostname-data",
            state,
            kit::LiveText {
                loading: words::HOSTNAME_LOADING,
                empty: vec![words::NO_HOSTNAME.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |status| match status {
                Some(status) if status.state == HostnameState::Pending => {
                    self.dns_record(status, cx)
                }
                Some(_) => kit::paragraphs("hostname-notice", notes, cx).into_any_element(),
                None => kit::paragraphs("no-hostname", vec![words::NO_HOSTNAME.into()], cx)
                    .into_any_element(),
            },
            cx,
        );
        let section = kit::column("hostname", Gap::Related)
            .child(content)
            .children(claim);
        Some(section.into_any_element())
    }

    fn publication_section(
        &self,
        publication: &Entity<Live<IngressStatus>>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let state = publication.read(cx).state();
        let publish = state
            .loaded()
            .is_some_and(|status| status.claim_generation.is_none())
            .then(|| {
                kit::button_of(
                    "publish",
                    words::PUBLISH,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(|this, _, window, cx| this.publish(window, cx)),
                )
            });
        let reload = publication.clone();
        let content = kit::live(
            "publication-data",
            state,
            kit::LiveText {
                loading: words::PUBLICATION_LOADING,
                empty: vec![words::NO_PUBLICATION.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |status| {
                kit::paragraphs("publication-notice", words::publication_notice(status), cx)
                    .into_any_element()
            },
            cx,
        );
        kit::column("publication", Gap::Related)
            .child(content)
            .children(publish)
            .into_any_element()
    }

    fn settings(&self, route: &RouteResource, cx: &Context<Self>) -> AnyElement {
        let config = &route.spec.workload.config;
        let services = service_names(&self.services, cx);
        let (destination, name) = match &config.backend {
            PermanentRouteConfigBackend::Service(service) => (
                Route::Service(self.organisation, self.project, service.service_id),
                words::backend(route, &services),
            ),
            PermanentRouteConfigBackend::Environment(environment) => (
                Route::Ephemeral(self.organisation, self.project, environment.request_id),
                format!("Borrowed environment, port {}", environment.port),
            ),
        };
        let navigate = self.navigate.clone();
        let send_to = kit::detail_link(
            "open-backend",
            name,
            Rc::new(move |window, cx| {
                navigate(destination, window, cx);
            }),
        );
        let mut rows = vec![
            kit::SettingRow::with_value("backend", words::BACKEND, send_to),
            kit::SettingRow::new(
                "audience",
                words::AUDIENCE,
                words::audience(&config.audience),
            ),
        ];
        rows.extend(
            self.served_by(cx)
                .map(|machines| kit::SettingRow::new("served-by", "Served by", machines)),
        );
        kit::wide_section(
            "route-settings",
            words::SETTINGS_SECTION,
            kit::setting_rows("route-fields", words::SETTINGS_SECTION, rows, cx),
            cx,
        )
        .into_any_element()
    }
}

impl Render for RouteScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let loaded = self.loaded(cx);
        let ingress = loaded.as_ref().and_then(|_| match &self.ingress {
            Some(Ingress::Hostname(hostname)) => self.hostname_section(&hostname.clone(), cx),
            Some(Ingress::Publication(publication)) => {
                Some(self.publication_section(&publication.clone(), cx))
            }
            None => None,
        });
        let route = self.route.clone();
        let services = service_names(&self.services, cx);
        let technical = loaded.as_ref().map(|read| {
            let mut fields = words::technical(&read.resource, &services);
            let claim = self
                .hostname()
                .and_then(|live| live.read(cx).state().loaded())
                .and_then(Option::as_ref);
            if let Some(claim) = claim {
                fields.extend(words::hostname_technical(claim));
            }
            let publication = self
                .publication()
                .and_then(|live| live.read(cx).state().loaded());
            if let Some(publication) = publication {
                fields.extend(words::publication(publication));
                fields.push(words::publication_technical(publication));
            }
            let fields = kit::fields("route-technical-fields", fields, cx);
            kit::technical("route-technical", fields, window, cx).into_any_element()
        });
        let details = kit::live(
            "route-data",
            self.route.read(cx).state(),
            kit::LiveText {
                loading: words::ROUTE_LOADING,
                empty: vec![words::ROUTE_MISSING.into()],
            },
            move |_, _, cx| route.update(cx, |live, cx| live.try_again(cx)),
            |read| self.settings(&read.resource, cx),
            cx,
        );
        kit::page("route-page")
            .children(ingress)
            .child(details)
            .children(technical)
            .into_any_element()
    }
}
