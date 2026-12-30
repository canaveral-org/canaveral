//! The projects of one organisation. Projects belong to an organisation, so
//! the screen first offers the organisations the account can see, then shows a
//! card with a small picture of each project of the one chosen. An owner of the
//! organisation creates one.

use std::{cmp::Reverse, rc::Rc};

use canaveral_sdk::types::{Id, OrganisationRole, Project};
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, WeakEntity, Window,
};

use crate::{
    api::{self, live, Session},
    home::screen::{HealthScreen, Summary},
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
    health: Option<Entity<HealthScreen>>,
    navigate: Navigate,
    filter: Option<(kit::Field, Subscription)>,
    sort: Sort,
    page: usize,
    dialog: Option<WeakEntity<ChangeDialog>>,
    _observing: [Subscription; 3],
}

#[derive(Clone, Copy, Default)]
enum Sort {
    #[default]
    Recent,
    New,
    Name,
}

impl Sort {
    const ALL: [Self; 3] = [Self::Recent, Self::New, Self::Name];

    fn label(self) -> &'static str {
        match self {
            Self::Recent => words::SORT_RECENT,
            Self::New => words::SORT_NEW,
            Self::Name => words::SORT_NAME,
        }
    }

    fn order(self, projects: &mut Vec<&Project>, last: Option<Id>, query: &str) {
        let query = query.trim().to_lowercase();
        projects.retain(|project| project.name.to_lowercase().contains(&query));
        match self {
            Self::Recent => projects.sort_by_key(|project| {
                (
                    Some(project.id) != last,
                    Reverse(project.created_at),
                    project.id,
                )
            }),
            Self::New => projects.sort_by_key(|project| (Reverse(project.created_at), project.id)),
            Self::Name => {
                projects.sort_by_cached_key(|project| (project.name.to_lowercase(), project.id))
            }
        }
    }
}

impl ProjectsScreen {
    pub fn new(navigate: Navigate, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let choice = ProjectChoice::shared(cx);
        let cards = cx.new(|_| ProjectCards::new(navigate.clone()));
        Self {
            _observing: [
                cx.observe(&session, |this, session, cx| {
                    // Someone else may see less.
                    if session.read(cx).state().me().is_none() {
                        this.cards.update(cx, |cards, _| cards.forget());
                    }
                    cx.notify();
                }),
                cx.observe(&choice, |this, _, cx| {
                    if this.choice.read(cx).organisation() != this.cards.read(cx).organisation() {
                        this.filter = None;
                        this.page = 0;
                    }
                    cx.notify();
                }),
                cx.observe(&cards, |_, _, cx| cx.notify()),
            ],
            session,
            choice,
            cards,
            health: None,
            navigate,
            filter: None,
            sort: Sort::default(),
            page: 0,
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

    /// Stops reading what is in the projects while another screen shows.
    pub fn rest(&self, cx: &mut App) {
        self.cards.update(cx, |cards, _| cards.rest());
    }

    fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choice = self.choice.read(cx);
        let (organisation, projects) = (choice.organisation()?, choice.projects()?);
        let state = projects.read(cx).state().clone();
        if state == LiveState::Empty {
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
        if let LiveState::Loaded(projects) = &state {
            return Some(self.show_projects(organisation, projects, window, cx));
        }
        let reload = projects.clone();
        let shown = kit::live(
            "projects-data",
            &state,
            kit::LiveText {
                loading: words::LOADING,
                empty: Vec::new(),
            },
            move |_, _, cx| reload.update(cx, |live, cx| live.reload(cx)),
            |_| div().into_any_element(),
            cx,
        );
        Some(shown.into_any_element())
    }

    fn show_projects(
        &mut self,
        organisation: Id,
        projects: &[Project],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let total = projects.len();
        let can_filter = total > MOST_READ;
        if can_filter && self.filter.is_none() {
            let field = kit::Field::new("projects-filter", words::FILTER, false, window, cx);
            let changed = field.on_change(cx, |this, cx| {
                this.page = 0;
                cx.notify();
            });
            self.filter = Some((field, changed));
        }
        let filter = self
            .filter
            .as_ref()
            .filter(|_| can_filter)
            .map(|(field, _)| field.clone());
        let query = filter
            .as_ref()
            .map_or_else(String::new, |field| field.value(cx));
        let last = self.choice.read(cx).chosen().map(|(_, project)| project);
        let mut ordered: Vec<_> = projects.iter().collect();
        self.sort.order(&mut ordered, last, &query);
        let count = ordered.len();
        self.page = self.page.min(count.saturating_sub(1) / MOST_READ);
        let start = self.page * MOST_READ;
        let end = (start + MOST_READ).min(count);
        let shown = &ordered[start..end];
        let ids = shown.iter().map(|project| project.id);
        self.cards.update(cx, |cards, cx| {
            cards.look_into(organisation, ids.collect(), cx)
        });
        let cards = self.cards.read(cx);
        let unread = cards.unread(shown.iter().map(|project| project.id));
        let tiles = shown
            .iter()
            .map(|project| cards.card(organisation, project, cx))
            .collect();
        let owner = cx.weak_entity();
        let sort = can_filter.then(|| {
            kit::menu::pick(
                "projects-sort",
                words::SORT,
                Sort::ALL
                    .map(|sort| kit::menu::Pick {
                        label: sort.label().into(),
                        refused: None,
                    })
                    .into(),
                Some(self.sort as usize),
                move |index, _, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.sort = Sort::ALL[index];
                        this.page = 0;
                        cx.notify();
                    });
                },
            )
        });
        let found = if count == 0 {
            let clear = filter.clone().map(|field| {
                kit::button(
                    "clear-projects-filter",
                    words::CLEAR_FILTER,
                    move |_, window, cx| {
                        field.clear(window, cx);
                        field.focus(window, cx);
                    },
                )
                .into_any_element()
            });
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs(
                    "no-projects-found",
                    vec![words::no_match(query.trim())],
                    cx,
                ))
                .children(clear)
                .into_any_element()
        } else {
            kit::large_cards("projects", words::LIST, tiles).into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_3()
                    .child(kit::counted(Symbol::Projects, words::count(total), cx))
                    .children(sort),
            )
            .children(filter.as_ref().map(|field| field.render(cx)))
            .child(found)
            .children(unread)
            .children((count > MOST_READ).then(|| self.pages(start, end, count, cx)))
            .into_any_element()
    }

    fn pages(
        &self,
        start: usize,
        end: usize,
        count: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(kit::action(
                "previous-projects",
                words::PREVIOUS_PAGE,
                None,
                start > 0,
                cx.listener(|this, _, _, cx| {
                    this.page = this.page.saturating_sub(1);
                    cx.notify();
                }),
            ))
            .child(kit::quiet(words::page(start + 1, end, count), cx))
            .child(kit::action(
                "next-projects",
                words::NEXT_PAGE,
                None,
                end < count,
                cx.listener(|this, _, _, cx| {
                    this.page += 1;
                    cx.notify();
                }),
            ))
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let instead = ProjectChoice::no_organisation(&self.choice, cx);
        let list = self.list(window, cx);
        let organisations = self.choice.read(cx).organisations();
        if self.health.is_none() && !matches!(organisations.read(cx).state(), LiveState::Loading) {
            let navigate = self.navigate.clone();
            self.health = Some(cx.new(|cx| HealthScreen::new(Summary::Projects, navigate, cx)));
        }
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(self.health.clone())
            .children(instead)
            .children(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(number: u64, name: &str, created: u64) -> Project {
        let id = format!("9b000000-0000-4000-8000-{number:012}");
        serde_json::from_value(json!({
            "id": id, "name": name, "createdAt": created, "version": 1,
            "project": { "organisationId": "7e000000-0000-4000-8000-000000000001", "projectId": id },
        })).unwrap()
    }

    #[test]
    fn projects_can_be_sorted_and_filtered_without_losing_the_selected_project() {
        let selected = project(1, "Example Web", 1);
        let newest = project(2, "Example Docs", 3);
        let other = project(3, "Workshop", 2);
        let items = [&selected, &newest, &other];
        let order = |sort: Sort, query| {
            let mut shown = items.to_vec();
            sort.order(&mut shown, Some(selected.id), query);
            shown
                .into_iter()
                .map(|project| project.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(Sort::Recent, ""), [selected.id, newest.id, other.id]);
        assert_eq!(order(Sort::New, ""), [newest.id, other.id, selected.id]);
        assert_eq!(order(Sort::Name, " eXaMpLe "), [newest.id, selected.id]);
        assert!(order(Sort::Recent, "unlisted").is_empty());
    }
}
