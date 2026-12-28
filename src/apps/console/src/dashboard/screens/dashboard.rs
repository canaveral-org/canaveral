//! The dashboard: the apps that projects show to their members. For someone
//! who is only a member it is the one screen about them. An admin also gets
//! what an app needs from them, and can look at it as a member does.

use canaveral_sdk::types::{AppState, Id};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
};

use super::{change_dialog::ChangeDialog, sending::Sending, show_app::TileEditor};
use crate::{
    api::{self, Live, MutationId, Mutations, Session},
    kit::{self, AppTile},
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
    /// The last change that a tile sent.
    sending: Sending,
    /// The tile that an admin changes, while what it can open is read.
    changing: Option<Entity<TileEditor>>,
    _observing: [Subscription; 3],
}

impl DashboardScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let projects = api::shown_apps(cx);
        let mutations = Mutations::global(cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&projects, |_, _, cx| cx.notify()),
                cx.observe(&mutations, |this, _, cx| {
                    if this.sending.settled(cx) {
                        cx.notify();
                    }
                }),
            ],
            session,
            projects,
            as_member: false,
            sending: Sending::default(),
            changing: None,
        }
    }

    pub fn projects(&self) -> &Entity<Live<Vec<ProjectApps>>> {
        &self.projects
    }

    /// The dialog that changes a tile, while it is open.
    pub fn dialog(&self, cx: &App) -> Option<Entity<ChangeDialog>> {
        self.changing.as_ref()?.read(cx).dialog()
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
        let place = place(tile);
        kit::action(
            control(id, tile),
            label,
            Some(words::on(label, &tile.app.name)),
            !self.sending.is_sending(),
            cx.listener(move |this, _, _, cx| {
                this.sending.send(|cx| change(place, cx), cx);
                cx.notify();
            }),
        )
        .into_any_element()
    }

    fn tile(&self, tile: Tile, favourite: bool, manages: bool, cx: &Context<Self>) -> AnyElement {
        let Tile { project, app } = tile;
        let now = project.apps.clock;
        let broken = app.state == AppState::Broken;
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
            Opening::NoAddress => notes.push(words::NO_ADDRESS.into()),
            Opening::Unavailable => {}
        }
        if manages {
            if let Some(report) = words::reported(app, now) {
                notes.push(report);
                let clear = words::CLEAR;
                actions.push(self.sends("clear", clear, tile, api::clear_app_report, cx));
            }
            let place = place(tile);
            actions.push(
                kit::action(
                    control("change", tile),
                    words::CHANGE,
                    Some(words::on(words::CHANGE, &app.name)),
                    true,
                    cx.listener(move |this, _, window, cx| {
                        this.changing = Some(cx.new(|cx| TileEditor::open(place, window, cx)));
                    }),
                )
                .into_any_element(),
            );
        } else if let Some(told) = words::told(app, now) {
            notes.push(told);
        } else if broken {
            actions.push(self.sends("report", words::REPORT, tile, api::report_app, cx));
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
        let place = place(tile);
        let star = kit::star(
            control("favourite", tile),
            words::on(star, &app.name),
            app.favourite,
            !self.sending.is_sending(),
            cx.listener(move |this, _, _, cx| {
                this.sending.send(|cx| change(place, cx), cx);
                cx.notify();
            }),
        );
        let shown = AppTile {
            icon: app.icon.clone(),
            name: app.name.clone(),
            description: app.description.clone(),
            tone: apps::tone(app),
            state: words::state(app, now),
            project: favourite.then(|| project.name.clone()),
            notes,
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
            kit::cards("apps", words::APPS, tiles.collect()).into_any_element()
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
        Some(kit::action("view-as-member", label, None, true, toggle).into_any_element())
    }

    fn content(&self, projects: &[ProjectApps], cx: &Context<Self>) -> AnyElement {
        let favourites = apps::favourites(projects);
        let favourites = (!favourites.is_empty()).then(|| {
            let tiles = favourites.into_iter().map(|tile| {
                let manages = tile.project.apps.manages && !self.as_member;
                self.tile(tile, true, manages, cx)
            });
            kit::wide_section(
                "favourites",
                words::FAVOURITES,
                kit::cards("apps", words::APPS, tiles.collect()),
                cx,
            )
        });
        let note = [words::AS_MEMBER_NOTE, words::AS_MEMBER_NOTE_THEN];
        let note = self
            .as_member
            .then(|| kit::note("as-member", note.map(Into::into).into(), cx));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .children(note)
            .children(self.sending.problem(cx))
            .children(favourites)
            .children(
                projects
                    .iter()
                    .filter_map(|project| self.group(project, cx)),
            )
            .into_any_element()
    }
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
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
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |projects| self.content(projects, cx),
                cx,
            ))
            .into_any_element()
    }
}
