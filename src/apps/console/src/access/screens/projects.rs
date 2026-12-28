//! The projects of one organisation. Projects belong to an organisation, so
//! the screen first offers the organisations the account can see, then lists
//! the projects of the one chosen. An owner of the organisation creates one.

use std::rc::Rc;

use canaveral_sdk::types::{Id, OrganisationRole};
use gpui_kit::{
    div, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Session},
    kit::{self, ListRow, MainAction},
    model::{route::Route, text, text::projects as words},
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    scope::ProjectChoice,
    Navigate,
};

pub struct ProjectsScreen {
    session: Entity<Session>,
    /// The organisation chosen, and its projects. Every screen of a project's
    /// workloads shares it.
    choice: Entity<ProjectChoice>,
    navigate: Navigate,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 2],
}

impl ProjectsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        Self {
            _observing: [
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.observe(&choice, |_, _, cx| cx.notify()),
            ],
            session,
            choice,
            navigate,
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

    fn list(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let choice = self.choice.read(cx);
        let (organisation, projects) = (choice.organisation()?, choice.projects()?);
        let reload = projects.clone();
        let navigate = self.navigate.clone();
        Some(
            kit::live(
                "projects-data",
                projects.read(cx).state(),
                kit::LiveText {
                    loading: words::LOADING,
                    empty: vec![words::EMPTY.into()],
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |projects| {
                    let rows = projects
                        .iter()
                        .map(|project| {
                            let navigate = navigate.clone();
                            let route = Route::ProjectCanvas(organisation, project.id);
                            ListRow {
                                main: project.name.clone(),
                                beside: words::row_detail(project),
                                name: words::row_name(project),
                                current: false,
                                actions: vec![kit::action(
                                    ElementId::Name(format!("open-{}", project.id).into()),
                                    words::OPEN,
                                    Some(words::open(project)),
                                    true,
                                    move |_, window, cx| navigate(route, window, cx),
                                )
                                .into_any_element()],
                            }
                        })
                        .collect();
                    kit::rows("projects", words::LIST, rows, cx).into_any_element()
                },
                cx,
            )
            .into_any_element(),
        )
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let choice = self.choice.read(cx);
        let picker = choice.organisation_picker(self.choice.clone(), cx);
        let list = self.list(cx);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .max_w_128()
            .child(picker)
            .children(list)
            .into_any_element()
    }
}
