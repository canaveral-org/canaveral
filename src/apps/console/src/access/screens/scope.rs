//! The choice of an organisation and one of its projects, which the screens
//! of a project's workloads start with. Every screen shares the one choice, so
//! a person who goes from a project's routes to its databases stays in that
//! project. Only organisations the person belongs to are offered: the API lets
//! an operator list the others, but not read their projects. Where the
//! person was last, or else the first of each, is chosen once they are read, and
//! kept while it is still there. A screen
//! observes the choice and reads what belongs to the project chosen.

use canaveral_sdk::types::{Id, OrganisationListItem, Project};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, Global, IntoElement, Subscription, div,
};

use crate::{
    api::{Live, Session, live},
    kit::{self, Pick},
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

    pub(crate) fn existing(cx: &App) -> Option<&Entity<Self>> {
        cx.try_global::<Shared>().map(|shared| &shared.0)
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
        let last = self.session.read(cx).last_project();
        let last = last.and_then(|(last, _)| items.iter().find(|item| item.id == last));
        match last.or(items.first()) {
            Some(first) => self.choose_organisation(first.id, cx),
            None => {
                self.projects = None;
                self.project = None;
            }
        }
    }

    /// Lists the projects of `organisation`, and chooses one of them.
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
        let last = self.session.read(cx).last_project();
        let last = last.filter(|(organisation, _)| *organisation == projects.organisation);
        let last = last.and_then(|(_, last)| items.iter().find(|item| item.id == last));
        match last.or(items.first()).map(|item| item.id) {
            Some(first) => self.choose_project(first, cx),
            None => {
                self.project = None;
                cx.notify();
            }
        }
    }

    /// Chooses a project of the organisation chosen.
    pub fn choose_project(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.project != Some(project) {
            self.project = Some(project);
            if let Some(organisation) = self.organisation() {
                let session = self.session.read(cx);
                session.keep_project(organisation, project);
            }
            cx.notify();
        }
    }

    /// The menus of the organisation and, `with_project`, the project, for the
    /// bar above a screen. With one of them there is nothing to choose.
    pub fn menus(this: &Entity<Self>, with_project: bool, cx: &App) -> Vec<AnyElement> {
        let choice = this.read(cx);
        let organisation = choice.organisation_menu(this, cx);
        let project = with_project
            .then(|| choice.project_menu(this, cx))
            .flatten();
        organisation.into_iter().chain(project).collect()
    }

    fn organisation_menu(&self, this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let offered = self.offered(cx)?;
        let items = self.organisations.read(cx).state().loaded()?;
        if items.len() < 2 || offered.is_empty() {
            return None;
        }
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let options = items.iter().map(|item| Pick {
            label: item.name.clone(),
            refused: (!offered.iter().any(|offered| offered.id == item.id))
                .then_some(words::NOT_A_MEMBER),
        });
        let selected = ids.iter().position(|id| Some(*id) == self.organisation());
        let this = this.clone();
        let menu = kit::pick(
            "organisation-choice",
            words::ORGANISATION,
            options.collect(),
            selected,
            move |index, _, cx| {
                this.update(cx, |this, cx| this.choose_organisation(ids[index], cx));
            },
        );
        Some(menu.into_any_element())
    }

    fn project_menu(&self, this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let items = self.projects()?.read(cx).state().loaded()?;
        if let [only] = items.as_slice() {
            // Nothing to choose, but it says whose things these are.
            let name = kit::quiet_name(only.name.clone(), cx);
            let spoken = format!("{}, {}", words::PROJECT, only.name);
            return Some(kit::spoken("project", spoken, name).into_any_element());
        }
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let options = items.iter().map(|item| Pick {
            label: item.name.clone(),
            refused: None,
        });
        let selected = ids.iter().position(|id| Some(*id) == self.project);
        let this = this.clone();
        let menu = kit::pick(
            "project-choice",
            words::PROJECT,
            options.collect(),
            selected,
            move |index, _, cx| {
                this.update(cx, |this, cx| this.choose_project(ids[index], cx));
            },
        );
        Some(menu.into_any_element())
    }

    /// Why there is no organisation to look into, while there is none: they are
    /// being read, the person belongs to none, or they could not be read.
    pub fn no_organisation(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let choice = this.read(cx);
        let Some(items) = choice.offered(cx) else {
            let organisations = choice.organisations.clone();
            let state = organisations.read(cx).state();
            let organisations = organisations.clone();
            let shown = kit::live(
                "organisations-data",
                state,
                kit::LiveText {
                    loading: text::LOADING_ORGANISATIONS,
                    empty: Vec::new(),
                },
                move |_, _, cx| organisations.update(cx, |live, cx| live.try_again(cx)),
                |_| div().into_any_element(),
                cx,
            );
            return Some(shown.into_any_element());
        };
        items.is_empty().then(|| {
            kit::paragraphs(
                "no-organisation",
                words::NO_ORGANISATION.map(Into::into).into(),
                cx,
            )
            .into_any_element()
        })
    }

    /// The same for a project: what a screen of one shows instead of it.
    pub fn instead(this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        if let Some(why) = Self::no_organisation(this, cx) {
            return Some(why);
        }
        let live = this.read(cx).projects()?.clone();
        let state = live.read(cx).state();
        if state.loaded().is_some() {
            return None;
        }
        let reload = live.clone();
        let shown = kit::live(
            "projects-data",
            state,
            kit::LiveText {
                loading: words::LOADING_PROJECTS,
                empty: words::NO_PROJECT.map(Into::into).into(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
            |_| div().into_any_element(),
            cx,
        );
        Some(shown.into_any_element())
    }
}
