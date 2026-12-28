//! The cards of projects, each with a small picture of what is in it, and the
//! reads behind them. The list of projects and Home both show them.

use std::{collections::BTreeMap, rc::Rc};

use canaveral_sdk::types::{Id, Project};
use gpui_kit::{
    div, prelude::FluentBuilder as _, AnyElement, App, Context, ElementId, Entity, IntoElement,
    ParentElement as _, Styled as _, Subscription,
};

use crate::{
    api::{self, Live, Look},
    kit::{self, Picture},
    model::{live::LiveState, look::Tone, route::Route, text::projects as words},
    project_canvas::outline::Outline,
};

use super::Navigate;

/// How many projects are read for a picture of what is in them. More would be
/// a lot to ask every few seconds, so the rest have a card without one.
pub const MOST_READ: usize = 12;

/// What is in these projects, while it is read again and again.
struct Reading {
    projects: Vec<Id>,
    _lists: Entity<Live<BTreeMap<Id, Look>>>,
    _observing: Subscription,
}

/// What the card of a project knows of it.
enum Seen {
    Of(Outline),
    /// What was in it before. The last read failed, so it may be different now.
    Old(Outline),
    /// This person may not look into it.
    Locked,
    NotRead,
}

impl Seen {
    /// What is left of `before` once a read failed.
    fn failed(before: Option<Seen>) -> Self {
        match before {
            Some(Self::Of(outline) | Self::Old(outline)) => Self::Old(outline),
            _ => Self::NotRead,
        }
    }

    fn outline(&self) -> Option<&Outline> {
        match self {
            Self::Of(outline) | Self::Old(outline) => Some(outline),
            Self::Locked | Self::NotRead => None,
        }
    }

    /// How the project does, as far as that is known now.
    fn standing(&self) -> (Tone, String) {
        match self {
            Self::Of(outline) => outline.standing(),
            Self::Old(_) => (Tone::Idle, words::OLD.into()),
            Self::Locked => (Tone::Idle, words::NOT_ADMIN.into()),
            Self::NotRead => (Tone::Idle, words::NOT_READ.into()),
        }
    }
}

pub struct ProjectCards {
    reading: Option<Reading>,
    seen: BTreeMap<Id, Seen>,
    navigate: Navigate,
}

impl ProjectCards {
    pub fn new(navigate: Navigate) -> Self {
        Self {
            reading: None,
            seen: BTreeMap::new(),
            navigate,
        }
    }

    /// Forgets what is in the projects, for when someone else may see less.
    pub fn forget(&mut self) {
        self.reading = None;
        self.seen.clear();
    }

    /// Reads what is in the projects, while their cards are on screen.
    pub fn look_into(&mut self, organisation: Id, ids: Vec<Id>, cx: &mut Context<Self>) {
        let reading = self.reading.as_ref();
        if reading.is_some_and(|reading| reading.projects == ids) {
            return;
        }
        let lists = api::project_lists(organisation, ids.clone(), cx);
        let observing = cx.observe(&lists, |this, lists, cx| {
            match lists.read(cx).state() {
                LiveState::Loaded(read) => {
                    let mut before = std::mem::take(&mut this.seen);
                    let seen = read.iter().map(|(id, look)| {
                        let seen = match look {
                            Look::Into(lists) => Seen::Of(Outline::new(lists)),
                            Look::Locked => Seen::Locked,
                            Look::Failed => Seen::failed(before.remove(id)),
                        };
                        (*id, seen)
                    });
                    this.seen = seen.collect();
                }
                LiveState::Failed(_) => {
                    let projects = this.reading.iter().flat_map(|reading| &reading.projects);
                    for id in projects {
                        let before = this.seen.remove(id);
                        this.seen.insert(*id, Seen::failed(before));
                    }
                }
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

    /// Reads out how many of these projects could not be read.
    pub fn unread(&self, projects: impl Iterator<Item = Id>) -> Option<impl IntoElement> {
        let seen = projects.filter_map(|id| self.seen.get(&id));
        let unread = seen.filter(|seen| matches!(seen, Seen::Old(_) | Seen::NotRead));
        let unread = words::unread(unread.count())?;
        Some(kit::announcement("unread-said", unread))
    }

    /// The card of a project. One that is not `looked_into` has only its name.
    pub fn card(
        &self,
        organisation: Id,
        project: &Project,
        looked_into: bool,
        cx: &App,
    ) -> AnyElement {
        let seen = self.seen.get(&project.id).filter(|_| looked_into);
        let standing = seen.map(Seen::standing);
        let counts = seen.and_then(Seen::outline);
        let counts = counts.map(Outline::counts).unwrap_or_default();
        let health = match seen {
            Some(Seen::Of(outline)) => outline.health(),
            _ => None,
        };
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
            let picture = match seen {
                Some(Seen::Of(outline) | Seen::Old(outline)) => {
                    Picture::Of(outline.miniature.clone())
                }
                Some(Seen::Locked) => Picture::Locked,
                Some(Seen::NotRead) | None => Picture::Unknown,
            };
            // As the canvas does while what it shows may be old.
            let is_old = matches!(seen, Some(Seen::Old(_)));
            let picture = div()
                .when(is_old, |picture| {
                    picture.opacity(kit::system::faded(0.5, cx))
                })
                .child(kit::miniature(picture, cx));
            inside.push(picture.into_any_element());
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
}
