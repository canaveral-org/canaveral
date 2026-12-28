//! The choice of an organisation and one of its projects, which the screens
//! of a project's workloads start with. Every screen shares the one choice, so
//! a person who goes from a project's routes to its databases stays in that
//! project. Only organisations the person belongs to are offered: the API lets
//! an operator list the others, but not read their projects. The first of each
//! is chosen once they are read, and kept while it is still there. A screen
//! observes the choice and reads what belongs to the project chosen.

use canaveral_sdk::types::{Id, OrganisationListItem, Project};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, Entity, Global, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window,
};

use crate::{
    api::{live, Live, Session},
    kit,
    model::{live::LiveState, text, text::permanent as words},
};

/// The projects of the organisation chosen.
struct Projects {
    organisation: Id,
    live: Entity<Live<Vec<Project>>>,
    _observing: Subscription,
}

pub struct ProjectChoice {
    session: Entity<Session>,
    organisations: Entity<Live<Vec<OrganisationListItem>>>,
    projects: Option<Projects>,
    project: Option<Id>,
    _observing: [Subscription; 2],
}

struct Shared(Entity<ProjectChoice>);

impl Global for Shared {}

impl ProjectChoice {
    /// The choice that every screen shares. The first call creates it.
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(Shared(choice)) = cx.try_global::<Shared>() {
            return choice.clone();
        }
        let choice = cx.new(Self::new);
        cx.set_global(Shared(choice.clone()));
        choice
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let organisations = live::organisations(cx);
        let mut this = Self {
            _observing: [
                // The account's memberships come with the session.
                cx.observe(&session, |this, _, cx| {
                    this.choose_first_organisation(cx);
                    cx.notify();
                }),
                cx.observe(&organisations, |this, _, cx| {
                    this.choose_first_organisation(cx);
                    cx.notify();
                }),
            ],
            session,
            organisations,
            projects: None,
            project: None,
        };
        this.choose_first_organisation(cx);
        this
    }

    /// The organisations that the choice is made from, as they are read.
    pub fn organisations(&self) -> &Entity<Live<Vec<OrganisationListItem>>> {
        &self.organisations
    }

    /// The organisations that the person belongs to, once they are read.
    fn offered(&self, cx: &App) -> Option<Vec<OrganisationListItem>> {
        let me = self.session.read(cx).state().me()?;
        let items = match self.organisations.read(cx).state() {
            LiveState::Loaded(items) => items.as_slice(),
            LiveState::Empty => &[],
            _ => return None,
        };
        Some(
            items
                .iter()
                .filter(|item| {
                    me.memberships
                        .iter()
                        .any(|membership| membership.organisation_id == item.id)
                })
                .cloned()
                .collect(),
        )
    }

    /// The organisation chosen, if any.
    pub fn organisation(&self) -> Option<Id> {
        self.projects.as_ref().map(|projects| projects.organisation)
    }

    /// The projects of the organisation chosen.
    pub fn projects(&self) -> Option<&Entity<Live<Vec<Project>>>> {
        self.projects.as_ref().map(|projects| &projects.live)
    }

    /// The organisation and the project chosen, once both are.
    pub fn chosen(&self) -> Option<(Id, Id)> {
        Some((self.organisation()?, self.project?))
    }

    fn choose_first_organisation(&mut self, cx: &mut Context<Self>) {
        let Some(items) = self.offered(cx) else {
            return;
        };
        let kept = self.organisation();
        if kept.is_some_and(|kept| items.iter().any(|item| item.id == kept)) {
            return;
        }
        match items.first() {
            Some(first) => self.choose_organisation(first.id, cx),
            None => {
                self.projects = None;
                self.project = None;
            }
        }
    }

    /// Lists the projects of `organisation`, and chooses the first.
    pub fn choose_organisation(&mut self, organisation: Id, cx: &mut Context<Self>) {
        if self.organisation() == Some(organisation) {
            return;
        }
        let projects = live::projects(organisation, cx);
        let observing = cx.observe(&projects, |this, _, cx| {
            this.choose_first_project(cx);
            cx.notify();
        });
        self.projects = Some(Projects {
            organisation,
            live: projects,
            _observing: observing,
        });
        self.project = None;
        self.choose_first_project(cx);
        cx.notify();
    }

    fn choose_first_project(&mut self, cx: &mut Context<Self>) {
        let Some(projects) = &self.projects else {
            return;
        };
        let items = match projects.live.read(cx).state() {
            LiveState::Loaded(items) => items.clone(),
            LiveState::Empty => Vec::new(),
            _ => return,
        };
        if self
            .project
            .is_some_and(|kept| items.iter().any(|item| item.id == kept))
        {
            return;
        }
        self.project = items.first().map(|item| item.id);
        cx.notify();
    }

    /// Chooses a project of the organisation chosen.
    pub fn choose_project(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project != Some(project) {
            self.project = Some(project);
            cx.notify();
        }
    }

    /// The picker of the organisation, or what there is instead of one.
    /// `this` is the choice itself.
    pub fn organisation_picker(&self, this: Entity<Self>, cx: &App) -> AnyElement {
        let Some(items) = self.offered(cx) else {
            let organisations = self.organisations.clone();
            return kit::live(
                "organisations-data",
                self.organisations.read(cx).state(),
                kit::LiveText {
                    loading: text::LOADING_ORGANISATIONS,
                    empty: Vec::new(),
                },
                move |_, _, cx| organisations.update(cx, |live, cx| live.reload(cx)),
                |_| div().into_any_element(),
                cx,
            )
            .into_any_element();
        };
        if items.is_empty() {
            return kit::paragraphs(
                "no-organisation",
                words::NO_ORGANISATION.map(Into::into).into(),
                cx,
            )
            .into_any_element();
        }
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let selected = self
            .organisation()
            .and_then(|chosen| ids.iter().position(|id| *id == chosen));
        kit::picker(
            "organisation-choice",
            words::ORGANISATION,
            items.into_iter().map(|item| item.name).collect(),
            selected,
            move |index, _, cx| {
                if let Some(id) = ids.get(index).copied() {
                    this.update(cx, |this, cx| this.choose_organisation(id, cx));
                }
            },
            cx,
        )
        .into_any_element()
    }

    fn project_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let projects = self.projects.as_ref()?;
        let reload = projects.live.clone();
        let this = cx.entity();
        let chosen = self.project;
        Some(
            kit::live(
                "projects-data",
                projects.live.read(cx).state(),
                kit::LiveText {
                    loading: words::LOADING_PROJECTS,
                    empty: words::NO_PROJECT.map(Into::into).into(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
                |items| {
                    let ids: Vec<_> = items.iter().map(|item| item.id).collect();
                    let selected =
                        chosen.and_then(|chosen| ids.iter().position(|id| *id == chosen));
                    kit::picker(
                        "project-choice",
                        words::PROJECT,
                        items.iter().map(|item| item.name.clone()).collect(),
                        selected,
                        move |index, _, cx| {
                            if let Some(id) = ids.get(index).copied() {
                                this.update(cx, |this, cx| this.choose_project(id, cx));
                            }
                        },
                        cx,
                    )
                    .into_any_element()
                },
                cx,
            )
            .into_any_element(),
        )
    }
}

impl Render for ProjectChoice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let organisations = self.organisation_picker(cx.entity(), cx);
        let projects = self.project_picker(cx);
        div()
            .flex()
            .flex_wrap()
            .gap_4()
            .child(organisations)
            .children(projects)
    }
}
