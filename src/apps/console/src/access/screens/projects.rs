//! The projects of one organisation. Projects belong to an organisation, so
//! the screen first offers the organisations the account can see, then shows a
//! card with a small picture of each project of the one chosen. An owner of the
//! organisation creates one.

use std::rc::Rc;

use canaveral_sdk::types::{Id, OrganisationRole};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Session},
    kit::{self, MainAction, Symbol},
    model::{live::LiveState, text, text::projects as words},
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    project_cards::{ProjectCards, MOST_READ},
    scope::ProjectChoice,
    Navigate,
};

pub struct ProjectsScreen {
    session: Entity<Session>,
    /// The organisation chosen, and its projects. Every screen of a project's
    /// workloads shares it.
    choice: Entity<ProjectChoice>,
    cards: Entity<ProjectCards>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
}

impl ProjectsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let cards = cx.new(|_| ProjectCards::new(navigate));
        Self {
            _observing: [
                cx.observe(&session, |this, session, cx| {
                    // Someone else may see less.
                    if session.read(cx).state().me().is_none() {
                        this.cards.update(cx, |cards, _| cards.forget());
                    }
                    cx.notify();
                }),
                cx.observe(&choice, |_, _, cx| cx.notify()),
                cx.observe(&cards, |_, _, cx| cx.notify()),
            ],
            session,
            choice,
            cards,
            dialog: None,
        }
    }

    pub fn choice(&self) -> &Entity<ProjectChoice> {
        &self.choice
    }

    /// The dialog that creates a project, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Whether the signed-in account owns `organisation`: only an owner
    /// creates a project in it.
    fn owns(&self, organisation: Id, cx: &App) -> bool {
        self.session.read(cx).state().me().is_some_and(|me| {
            me.memberships.iter().any(|membership| {
                membership.organisation_id == organisation
                    && membership.role == OrganisationRole::Owner
            })
        })
    }

    /// "New project", for an owner of the organisation chosen.
    pub fn main_action(this: &Entity<Self>, cx: &App) -> Option<MainAction> {
        let screen = this.read(cx);
        if !screen.owns(screen.choice.read(cx).organisation()?, cx) {
            return None;
        }
        let this = this.clone();
        Some(MainAction {
            id: "new-project",
            label: words::NEW,
            enabled: true,
            on_click: Rc::new(move |window, cx| {
                this.update(cx, |this, cx| this.create(window, cx));
            }),
        })
    }

    /// Opens the dialog that creates a project in the organisation chosen.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(organisation) = self.choice.read(cx).organisation() else {
            return;
        };
        let change = Change::new(
            words::NEW,
            words::NEW_INTRO,
            vec![FieldSpec {
                id: "project-name",
                label: text::NAME,
                kind: Default::default(),
                secret: false,
                value: String::new(),
            }],
            words::CREATE,
            Box::new(move |values, cx| {
                api::create_project(
                    organisation,
                    &values.text[0],
                    move |cx| live::reload_projects(organisation, cx),
                    cx,
                )
            }),
        );
        self.dialog = Some(change_dialog::open(change, window, cx).downgrade());
    }

    /// Reads what is in the projects, while their cards are on screen.
    fn look_into(&self, cx: &mut Context<Self>) {
        let choice = self.choice.read(cx);
        let (Some(organisation), Some(projects)) = (choice.organisation(), choice.projects())
        else {
            return;
        };
        let Some(projects) = projects.read(cx).state().loaded() else {
            return;
        };
        let ids = projects.iter().map(|project| project.id);
        let ids = ids.take(MOST_READ).collect();
        self.cards
            .update(cx, |cards, cx| cards.look_into(organisation, ids, cx));
    }

    /// Stops reading what is in the projects while another screen shows.
    pub fn rest(&self, cx: &mut App) {
        self.cards.update(cx, |cards, _| cards.rest());
    }

    fn list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.choice.read(cx);
        let (organisation, projects) = (choice.organisation()?, choice.projects()?);
        let state = projects.read(cx).state();
        if *state == LiveState::Empty {
            // The button is in the bar above.
            let text = if self.owns(organisation, cx) {
                words::EMPTY_THEN
            } else {
                words::EMPTY
            };
            let title = words::EMPTY_TITLE;
            let empty = kit::empty("no-projects", Symbol::Projects, title, text, None, cx);
            return Some(empty.into_any_element());
        }
        let reload = projects.clone();
        let shown = kit::live(
            "projects-data",
            state,
            kit::LiveText {
                loading: words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |projects| {
                let cards = projects.iter().enumerate();
                let cards = cards.map(|(index, project)| {
                    let shown = self.cards.read(cx);
                    shown.card(organisation, project, index < MOST_READ, cx)
                });
                let looked_into = projects.iter().take(MOST_READ);
                let unread = self.cards.read(cx);
                let unread = unread.unread(looked_into.map(|project| project.id));
                div()
                    .child(kit::large_cards("projects", words::LIST, cards.collect()))
                    .children(unread)
                    .into_any_element()
            },
            cx,
        );
        Some(shown.into_any_element())
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        self.look_into(cx);
        let instead = ProjectChoice::no_organisation(&self.choice, cx);
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(instead)
            .children(list)
            .into_any_element()
    }
}
