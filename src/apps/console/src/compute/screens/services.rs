//! The services of a project: the containers that the cluster keeps running.
//! The screen first offers the organisations and their projects, then lists
//! the services of the project chosen with how their copies do.

use std::rc::Rc;

use canaveral_sdk::types::{Id, ServiceResource};
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{live, Kind, Live, Session},
    kit::{self, MainAction, OnSelect, Symbol},
    model::{
        errors, look,
        route::Route,
        text::{permanent as shared, services as words},
    },
};

use super::{
    change_dialog::{self, ChangeDialog},
    permanent,
    scope::ProjectChoice,
    Navigate,
};

/// The project chosen, and its services.
struct Chosen {
    key: (Id, Id),
    services: Entity<Live<Vec<ServiceResource>>>,
    _observing: Subscription,
}

pub struct ServicesScreen {
    session: Entity<Session>,
    choice: Entity<ProjectChoice>,
    chosen: Option<Chosen>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl ServicesScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let mut this = Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&choice, |this, _, cx| this.follow(cx)),
            ],
            session,
            choice,
            chosen: None,
            navigate,
            dialog: None,
        };
        this.follow(cx);
        this
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The services of the project chosen.
    pub fn services(&self) -> Option<&Entity<Live<Vec<ServiceResource>>>> {
        self.chosen.as_ref().map(|chosen| &chosen.services)
    }

    /// The dialog that creates a service, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// "New service", once a project is chosen.
    pub fn main_action(this: &Entity<Self>, cx: &App) -> Option<MainAction> {
        let screen = this.read(cx);
        let (organisation, project) = screen.chosen.as_ref()?.key;
        let navigate = screen.navigate.clone();
        Some(MainAction {
            id: "new-service",
            label: words::NEW,
            enabled: true,
            on_click: Rc::new(move |window, cx| {
                navigate(Route::NewService(organisation, project), window, cx);
            }),
        })
    }

    /// Opens the dialog that creates a service from JSON.
    pub fn create_from_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.chosen.as_ref().map(|chosen| chosen.key) else {
            return;
        };
        let mut change = permanent::create_from_json(Kind::Service, words::NEW_JSON_TITLE, key);
        change.describe = errors::describe_service_change;
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
    }

    /// "New from JSON" for the bar above, once a project is chosen. The form for
    /// a new service is the main action.
    pub fn tools(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        this.read(cx).chosen.as_ref()?;
        let this = this.clone();
        let from_json = kit::Tool {
            id: "new-service-json",
            symbol: kit::Symbol::Json,
            label: shared::NEW_JSON,
            on_press: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create_from_json(window, cx));
            }),
        };
        Some(from_json.into_any_element())
    }

    /// Reads the services of the project chosen, once it changes.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let chosen = self.choice.read(cx).chosen();
        if chosen == self.chosen.as_ref().map(|chosen| chosen.key) {
            return;
        }
        self.chosen = chosen.map(|key @ (organisation, project)| {
            let services = live::service_resources(organisation, project, cx);
            Chosen {
                key,
                _observing: cx.observe(&services, |_, _, cx| cx.notify()),
                services,
            }
        });
        cx.notify();
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Chosen { key, services, .. } = self.chosen.as_ref()?;
        let (organisation, project) = *key;
        let reload = services.clone();
        let navigate = self.navigate.clone();
        let list = kit::live(
            "services-data",
            services.read(cx).state(),
            kit::LiveText {
                loading: words::LOADING,
                empty: vec![words::EMPTY.into(), words::EMPTY_THEN.into()],
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |services| {
                let cards = services
                    .iter()
                    .map(|service| {
                        let navigate = navigate.clone();
                        let to = Route::Service(organisation, project, service.id);
                        card(
                            service,
                            Rc::new(move |window, cx| navigate(to, window, cx)),
                            cx,
                        )
                    })
                    .collect();
                kit::cards("services", words::LIST, cards).into_any_element()
            },
            cx,
        );
        Some(list.into_any_element())
    }
}

/// A service by its name, how it does, and a square for each of its copies.
fn card(service: &ServiceResource, open: OnSelect, cx: &App) -> AnyElement {
    let (tone, state, copies) = words::standing(service);
    let id = |part: &str| ElementId::Name(format!("{part}-{}", service.id).into());
    let ports = words::ports_of(service).unwrap_or_else(|| look::Kind::Service.word().into());
    kit::card(
        id("open"),
        format!("{}, {}", words::open(service), words::status(service)),
        Some(open),
        vec![
            kit::card_head(
                Symbol::Kind(look::Kind::Service),
                service.spec.name.clone(),
                ports,
                cx,
            )
            .into_any_element(),
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(kit::status(id("state"), tone, state, cx))
                .child(kit::copies(
                    id("copies"),
                    words::status(service),
                    &copies,
                    look::Kind::Service,
                    cx,
                ))
                .into_any_element(),
        ],
    )
    .into_any_element()
}

impl Render for ServicesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(ProjectChoice::instead(&self.choice, cx))
            .children(list)
            .into_any_element()
    }
}
