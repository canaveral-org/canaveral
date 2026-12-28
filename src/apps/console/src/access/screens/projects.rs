//! The projects of one organisation. Projects belong to an organisation, so
//! the screen first offers the organisations the account can see, then shows a
//! card with a small picture of each project of the one chosen. An owner of the
//! organisation creates one.

use std::{collections::BTreeMap, rc::Rc};

use canaveral_sdk::types::{Id, OrganisationRole, Project};
use gpui_kit::{
    div, AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Live, ProjectLists, Session},
    kit::{self, MainAction, Picture, Symbol},
    model::{live::LiveState, look::Tone, route::Route, text, text::projects as words},
    project_canvas::outline::Outline,
};

use super::{
    change_dialog::{self, Change, ChangeDialog, FieldSpec},
    scope::ProjectChoice,
    Navigate,
};

/// How many projects are read for a picture of what is in them. More would be
/// a lot to ask every few seconds, so the rest have a card without one.
const MOST_READ: usize = 12;

/// What is in these projects, while it is read again and again.
struct Reading {
    projects: Vec<Id>,
    _lists: Entity<Live<BTreeMap<Id, Option<ProjectLists>>>>,
    _observing: Subscription,
}

pub struct ProjectsScreen {
    session: Entity<Session>,
    /// The organisation chosen, and its projects. Every screen of a project's
    /// workloads shares it.
    choice: Entity<ProjectChoice>,
    reading: Option<Reading>,
    /// What was read of each last, or that this person may not look into it.
    outlines: BTreeMap<Id, Option<Outline>>,
    /// Whether the last read failed.
    failed: bool,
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
                cx.observe(&session, |this, session, cx| {
                    // Someone else may see less.
                    if session.read(cx).state().me().is_none() {
                        this.reading = None;
                        this.outlines.clear();
                    }
                    cx.notify();
                }),
                cx.observe(&choice, |_, _, cx| cx.notify()),
            ],
            session,
            choice,
            reading: None,
            outlines: BTreeMap::new(),
            failed: false,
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

    /// Reads what is in the projects, while their cards are on screen.
    fn look_into(&mut self, cx: &mut Context<Self>) {
        let choice = self.choice.read(cx);
        let (Some(organisation), Some(projects)) = (choice.organisation(), choice.projects())
        else {
            return;
        };
        let Some(projects) = projects.read(cx).state().loaded() else {
            return;
        };
        let ids = projects.iter().map(|project| project.id);
        let ids: Vec<_> = ids.take(MOST_READ).collect();
        let reading = self.reading.as_ref();
        if reading.is_some_and(|reading| reading.projects == ids) {
            return;
        }
        let lists = api::project_lists(organisation, ids.clone(), cx);
        let observing = cx.observe(&lists, |this, lists, cx| {
            match lists.read(cx).state() {
                LiveState::Loaded(read) => {
                    this.failed = false;
                    this.outlines = read
                        .iter()
                        .map(|(id, lists)| (*id, lists.as_ref().map(Outline::new)))
                        .collect();
                }
                // What was read before is still the best there is.
                LiveState::Failed(_) => this.failed = true,
                _ => {}
            }
            cx.notify();
        });
        self.reading = Some(Reading {
            projects: ids,
            _lists: lists,
            _observing: observing,
        });
    }

    /// Stops reading what is in the projects while another screen shows. The
    /// cards keep their pictures.
    pub fn rest(&mut self) {
        self.reading = None;
    }

    /// The card of a project. One that is not `looked_into` has only its name.
    fn card(&self, organisation: Id, project: &Project, looked_into: bool, cx: &App) -> AnyElement {
        let read = self.outlines.get(&project.id);
        let outline = read.and_then(Option::as_ref);
        let standing = match read {
            Some(Some(outline)) => Some(outline.standing()),
            Some(None) => Some((Tone::Idle, words::NOT_ADMIN.to_owned())),
            None if self.failed && looked_into => Some((Tone::Idle, words::NOT_READ.to_owned())),
            None => None,
        };
        let counts = outline.map(Outline::counts).unwrap_or_default();
        let health = outline.and_then(Outline::health);
        let mut name = vec![words::open(project)];
        name.extend(standing.iter().map(|(_, word)| word.clone()));
        name.extend(health.clone());
        name.extend(counts.iter().map(|(.., words)| words.clone()));
        let navigate = self.navigate.clone();
        let route = Route::ProjectCanvas(organisation, project.id);
        let id = |part: &str| ElementId::Name(format!("{part}-{}", project.id).into());
        let counts = counts
            .into_iter()
            .map(|(kind, count, _)| kit::count(kind, count, cx));
        let title = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(kit::card_title(project.name.clone()))
            .child(div().flex().flex_none().gap_3().children(counts));
        // This line is there before its words are, so nothing moves.
        let state = div()
            .flex()
            .justify_between()
            .gap_3()
            .h_5()
            .children(standing.map(|(tone, word)| kit::status(id("standing"), tone, word, cx)))
            .children(health.map(|health| kit::quiet(health, cx)));
        let mut inside = Vec::new();
        if looked_into {
            let picture = match read {
                Some(Some(outline)) => Picture::Of(outline.miniature.clone()),
                Some(None) => Picture::Locked,
                None => Picture::Unknown,
            };
            inside.push(kit::miniature(picture, cx).into_any_element());
        }
        inside.push(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(title)
                .children(looked_into.then_some(state))
                .into_any_element(),
        );
        kit::card(
            id("open"),
            name.join(", "),
            Some(Rc::new(move |window, cx| navigate(route, window, cx))),
            inside,
        )
        .into_any_element()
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
                    self.card(organisation, project, index < MOST_READ, cx)
                });
                kit::large_cards("projects", words::LIST, cards.collect()).into_any_element()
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
