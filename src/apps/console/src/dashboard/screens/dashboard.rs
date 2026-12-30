//! The dashboard: the apps that projects show to their members. For someone
//! who is only a member it is the one screen about them. An admin also gets
//! what an app needs from them, and can look at it as a member does.

use std::collections::HashMap;

use canaveral_sdk::types::{AppState, Id};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, ClickEvent, Context, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Subscription,
    Window,
};

use super::{change_dialog::ChangeDialog, sending::Sending, show_app::TileEditor};
use crate::{
    api::{self, Live, LocalPortState, LocalPorts, MutationId, Mutations, Session},
    kit::{self, AppTile, ButtonKind, ButtonState},
    model::{
        apps::{self, Opening, ProjectApps, Tile},
        errors::Wording,
        text::apps as words,
    },
};

/// A change that one of the tiles sends.
type Send = fn((Id, Id, Id), &mut App) -> Result<MutationId, Wording>;

pub struct DashboardScreen {
    session: Entity<Session>,
    projects: Entity<Live<Vec<ProjectApps>>>,
    /// Whether an admin looks at it as a member does.
    as_member: bool,
    /// Who looks at it. Nothing that they chose here is for someone else.
    account: Option<Id>,
    /// The last change that a tile sent.
    sending: Sending,
    /// The button that sent it, and its app.
    sent: Option<(ElementId, Id)>,
    /// The app whose tile an admin changes, from when they choose to.
    changing: Option<(Id, Entity<TileEditor>, Subscription)>,
    _observing: [Subscription; 4],
}

impl DashboardScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let projects = api::shown_apps(cx);
        let mutations = Mutations::global(cx);
        let account = account(&session, cx);
        Self {
            _observing: [
                cx.observe(&session, |this, _, cx| this.follow(cx)),
                cx.observe(&projects, |this, _, cx| this.read(cx)),
                cx.observe(&LocalPorts::global(cx), |_, _, cx| cx.notify()),
                cx.observe(&mutations, |this, _, cx| {
                    if this.sending.settled(cx) {
                        cx.notify();
                    }
                }),
            ],
            session,
            projects,
            as_member: false,
            account,
            sent: None,
            sending: Sending::default(),
            changing: None,
        }
    }

    pub fn projects(&self) -> &Entity<Live<Vec<ProjectApps>>> {
        &self.projects
    }

    /// The dialog that changes a tile, while it is open.
    pub fn dialog(&self, cx: &App) -> Option<Entity<ChangeDialog>> {
        self.changing.as_ref()?.1.read(cx).dialog()
    }

    /// Someone goes to another screen: a dialog that still waits does not open
    /// there.
    pub fn leave(&mut self, cx: &App) {
        let changing = self.changing.as_ref();
        if changing.is_some_and(|(_, editor, _)| editor.read(cx).dialog().is_none()) {
            self.changing = None;
        }
    }

    /// Follows who is signed in.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let account = account(&self.session, cx);
        if account.is_some() && account != self.account {
            self.account = account;
            self.as_member = false;
            self.sending = Sending::default();
            self.sent = None;
            self.changing = None;
        }
        cx.notify();
    }

    /// Someone who no longer chooses what members see has no other view to come
    /// back from.
    fn read(&mut self, cx: &mut Context<Self>) {
        let live = self.projects.read(cx);
        let projects = live.state();
        let answered = projects.has_answered();
        let loaded = projects.items();
        if answered
            && !loaded
                .into_iter()
                .flatten()
                .any(|project| project.apps.manages)
        {
            self.as_member = false;
        }
        if loaded.is_some() || live.refused() {
            let shown: HashMap<_, _> = loaded
                .into_iter()
                .flatten()
                .flat_map(|project| {
                    project.apps.items.iter().filter_map(|app| {
                        let port = app.port.clone()?;
                        let works = matches!(apps::opening(app), Opening::Private(_));
                        Some((place(Tile { project, app }), (port, works)))
                    })
                })
                .collect();
            let closed = LocalPorts::global(cx).update(cx, |ports, cx| {
                ports.keep_apps(
                    |place, port| {
                        let (shown, works) = shown.get(&place)?;
                        (shown == port).then_some(*works)
                    },
                    cx,
                )
            });
            if !closed.is_empty() {
                kit::announce(
                    &format!("{}. {}", closed.join(", "), words::DISCONNECTED),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn view_as_member(&mut self, as_member: bool, cx: &mut Context<Self>) {
        self.as_member = as_member;
        cx.notify();
    }

    /// A button of a tile that sends `change`.
    fn sends(
        &self,
        id: &str,
        label: &'static str,
        tile: Tile,
        change: Send,
        cx: &Context<Self>,
    ) -> AnyElement {
        let button = control(id, tile);
        kit::button_of(
            button.clone(),
            label,
            ButtonKind::Usual,
            ButtonState::available(
                self.may_send(&button),
                "Wait for the current app change to finish.",
            ),
            self.on_send(button, place(tile), change, cx),
        )
        .named(words::on(label, &tile.app.name))
        .into_any_element()
    }

    /// Whether a button works now. One change goes at a time, and the button
    /// that sent it keeps the focus until the answer.
    fn may_send(&self, button: &ElementId) -> bool {
        let sent = self.sent.as_ref();
        !self.sending.is_sending() || sent.is_some_and(|(sent, _)| sent == button)
    }

    fn on_send(
        &self,
        button: ElementId,
        place: (Id, Id, Id),
        change: Send,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let screen = cx.weak_entity();
        move |_, _, cx| {
            let _ = screen.update(cx, |this, cx| {
                if !this.sending.is_sending() {
                    this.sent = Some((button.clone(), place.2));
                    this.sending.send(|cx| change(place, cx), cx);
                    cx.notify();
                }
            });
        }
    }

    fn private_actions(
        &self,
        tile: Tile,
        port: &str,
        works: bool,
        notes: &mut Vec<String>,
        actions: &mut Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> Option<Wording> {
        if !api::OPENS_PORTS {
            notes.push(words::NEEDS_DESKTOP.into());
            return None;
        }
        let service = place(tile);
        let ports = LocalPorts::global(cx);
        let state = ports.read(cx).state(service, port);
        let (label, status, problem) = match state {
            Some(LocalPortState::Opening) => (Some(words::OPEN), Some(words::CONNECTING), None),
            Some(LocalPortState::Open { waiting, .. }) => (
                Some(words::OPEN),
                Some(
                    waiting
                        .as_ref()
                        .map_or(words::CONNECTED, |why| why.what.as_ref()),
                ),
                None,
            ),
            Some(LocalPortState::Closed(why)) if works => {
                (Some(crate::model::text::TRY_AGAIN), None, Some(why))
            }
            // Trying again has no use until the app works.
            Some(LocalPortState::Closed(_)) => (None, Some(words::DISCONNECTED), None),
            None => (Some(words::OPEN), None, None),
        };
        let may_open = works
            || matches!(
                state,
                Some(LocalPortState::Open {
                    waiting: Some(_),
                    ..
                })
            );
        if let Some(label) = label.filter(|_| may_open) {
            let port = port.to_owned();
            let app = tile.app.name.clone();
            actions.push(
                kit::open_button(
                    control("open", tile),
                    label,
                    words::on(label, &app),
                    move |_, _, cx| api::open_app_port(service, &port, app.clone(), cx),
                )
                .into_any_element(),
            );
        }
        if matches!(
            state,
            Some(LocalPortState::Opening | LocalPortState::Open { .. })
        ) {
            let port = port.to_owned();
            let app = tile.app.name.clone();
            let name = words::on(words::DISCONNECT, &app);
            actions.push(
                kit::button_of(
                    control("close-connection", tile),
                    words::DISCONNECT,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    move |_, _, cx| {
                        api::close_local_port(service, &port, cx);
                        kit::announce(&format!("{app}. {}", words::DISCONNECTED), cx);
                    },
                )
                .named(name)
                .into_any_element(),
            );
        }
        if let Some(status) = status {
            notes.push(status.into());
        }
        actions.push(
            kit::announcement(
                control("connection-status", tile),
                status.map_or_else(String::new, |status| format!("{}. {status}", tile.app.name)),
            )
            .into_any_element(),
        );
        problem.cloned()
    }

    fn tile(&self, tile: Tile, favourite: bool, manages: bool, cx: &Context<Self>) -> AnyElement {
        let Tile { project, app } = tile;
        let now = project.apps.clock;
        let mut problem = None;
        let mut notes = Vec::new();
        let mut actions = Vec::new();
        match apps::opening(app) {
            Opening::Address(url) => {
                let url = url.to_owned();
                actions.push(
                    kit::open_button(
                        control("open", tile),
                        words::OPEN,
                        words::on(words::OPEN, &app.name),
                        move |_, _, cx| cx.open_url(&url),
                    )
                    .into_any_element(),
                );
            }
            Opening::Private(port) => {
                problem = self.private_actions(tile, port, true, &mut notes, &mut actions, cx);
            }
            Opening::NoAddress => notes.push(words::NO_ADDRESS.into()),
            Opening::Unavailable => {
                if let Some(port) = app.port.as_deref() {
                    problem = self.private_actions(tile, port, false, &mut notes, &mut actions, cx);
                }
            }
        }
        if manages {
            if let Some(report) = words::reported(app, now) {
                notes.push(report);
                let clear = words::CLEAR;
                actions.push(self.sends("clear", clear, tile, api::clear_app_report, cx));
            }
            let place = place(tile);
            let changing = self.changing.as_ref().filter(|(id, ..)| *id == app.id);
            let editor = changing.map(|(_, editor, _)| editor.read(cx));
            let reading = editor.is_some_and(TileEditor::is_reading);
            if reading {
                notes.push(words::READING_TARGETS.into());
            }
            problem = editor.and_then(TileEditor::problem).cloned().or(problem);
            actions.push(
                kit::button_of(
                    control("change", tile),
                    words::CHANGE,
                    ButtonKind::Usual,
                    ButtonState::Ready,
                    cx.listener(move |this, _, window, cx| {
                        if !reading {
                            let editor = cx.new(|cx| TileEditor::open(place, window, cx));
                            let observing = cx.observe(&editor, |_, _, cx| cx.notify());
                            this.changing = Some((place.2, editor, observing));
                            cx.notify();
                        }
                    }),
                )
                .named(words::on(words::CHANGE, &app.name))
                .into_any_element(),
            );
        } else if let Some(told) = words::told(app, now) {
            notes.push(told);
        } else if app.state == AppState::Broken {
            actions.push(self.sends("report", words::REPORT, tile, api::report_app, cx));
        } else if app.state == AppState::Works {
            let report = words::REPORT_WORKING;
            actions.push(self.sends("report", report, tile, api::report_app, cx));
        }
        if self.sent.as_ref().is_some_and(|(_, sent)| *sent == app.id) {
            problem = self.sending.problem().cloned().or(problem);
        }
        let (star, change): (_, Send) = if app.favourite {
            (words::NOT_FAVOURITE, |place, cx| {
                api::set_app_favourite(place, false, cx)
            })
        } else {
            (words::FAVOURITE, |place, cx| {
                api::set_app_favourite(place, true, cx)
            })
        };
        let button = control("favourite", tile);
        let star = kit::star(
            button.clone(),
            words::on(star, &app.name),
            app.favourite,
            self.may_send(&button),
            self.on_send(button, place(tile), change, cx),
        );
        let shown = AppTile {
            icon: app.icon.clone(),
            name: app.name.clone(),
            description: app.description.clone(),
            tone: apps::tone(app),
            state: words::state(app, now),
            project: favourite.then(|| project.name.clone()),
            notes,
            problem,
        };
        let star = Some(star.into_any_element());
        shown
            .with(control("tile", tile), actions, star, cx)
            .into_any_element()
    }

    fn group(&self, project: &ProjectApps, cx: &Context<Self>) -> Option<AnyElement> {
        let manages = project.apps.manages && !self.as_member;
        let tiles = apps::tiles(project, false);
        if tiles.is_empty() && !project.apps.items.is_empty() {
            // Every app of the project is a favourite, above.
            return None;
        }
        let content = if tiles.is_empty() {
            kit::paragraphs("no-apps", words::no_apps(project, manages), cx).into_any_element()
        } else {
            let tiles = tiles.into_iter();
            let tiles = tiles.map(|tile| self.tile(tile, false, manages, cx));
            kit::grid(
                "apps",
                words::APPS,
                tiles.collect(),
                kit::GridSize::Standard,
            )
            .into_any_element()
        };
        Some(
            kit::wide_section(
                SharedString::from(format!(
                    "project-{}-{}",
                    project.organisation, project.project
                )),
                project.name.clone(),
                content,
                cx,
            )
            .into_any_element(),
        )
    }

    /// Lets an admin look at it as a member does, and come back. It stands
    /// beside the title.
    pub fn tools(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let mut projects = self.projects.read(cx).state().loaded()?.iter();
        if !projects.any(|project| project.apps.manages) {
            return None;
        }
        let as_member = self.as_member;
        let label = if as_member {
            words::AS_ADMIN
        } else {
            words::AS_MEMBER
        };
        let toggle = cx.listener(move |this, _, _, cx| this.view_as_member(!as_member, cx));
        Some(
            kit::button_of(
                "view-as-member",
                label,
                ButtonKind::Usual,
                ButtonState::Ready,
                toggle,
            )
            .into_any_element(),
        )
    }

    fn content(
        &self,
        projects: &[ProjectApps],
        open: Entity<bool>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let favourites = apps::favourites(projects);
        let favourites = (!favourites.is_empty()).then(|| {
            let tiles = favourites.into_iter().map(|tile| {
                let manages = tile.project.apps.manages && !self.as_member;
                self.tile(tile, true, manages, cx)
            });
            kit::wide_section(
                "favourites",
                words::FAVOURITES,
                kit::grid(
                    "apps",
                    words::APPS,
                    tiles.collect(),
                    kit::GridSize::Standard,
                ),
                cx,
            )
        });
        let note = [words::AS_MEMBER_NOTE, words::AS_MEMBER_NOTE_THEN];
        let note = self
            .as_member
            .then(|| kit::page_note("as-member", note.map(Into::into).into(), cx));
        let admin = !self.as_member && projects.iter().any(|project| project.apps.manages);
        let (empty, shown): (Vec<_>, Vec<_>) = projects
            .iter()
            .partition(|project| admin && project.apps.items.is_empty());
        let empty = (!empty.is_empty()).then(|| {
            let label = words::empty_projects(empty.len());
            let groups = empty
                .into_iter()
                .filter_map(|project| self.group(project, cx))
                .collect::<Vec<_>>();
            kit::disclosure_in(
                "empty-app-projects",
                label.clone(),
                label,
                open,
                kit::column("empty-projects", kit::Gap::Sections).children(groups),
                cx,
            )
        });
        kit::page("apps")
            .children(note)
            .children(favourites)
            .children(
                shown
                    .into_iter()
                    .filter_map(|project| self.group(project, cx)),
            )
            .children(empty)
            .into_any_element()
    }
}

fn account(session: &Entity<Session>, cx: &App) -> Option<Id> {
    session.read(cx).state().me().map(|me| me.account.id)
}

fn place(tile: Tile) -> (Id, Id, Id) {
    let Tile { project, app } = tile;
    (project.organisation, project.project, app.id)
}

/// The id of a control of one tile.
fn control(id: &str, tile: Tile) -> ElementId {
    ElementId::Name(format!("{id}-{}", tile.app.id).into())
}

impl Render for DashboardScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let open = window.use_keyed_state("apps-empty-projects", cx, |_, _| false);
        let reload = self.projects.clone();
        div()
            .id("dashboard")
            .child(kit::live(
                "dashboard-data",
                self.projects.read(cx).state(),
                kit::LiveText {
                    loading: words::LOADING,
                    empty: vec![words::NO_PROJECT.into(), words::NO_PROJECT_THEN.into()],
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
                |projects| self.content(projects, open, cx),
                cx,
            ))
            .into_any_element()
    }
}
