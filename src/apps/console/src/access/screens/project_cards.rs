//! The cards of projects, each with a small picture of what is in it, and the
//! reads behind them.

use std::{collections::BTreeMap, rc::Rc};

use canaveral_sdk::types::{Id, Project};
use gpui_kit::{AnyElement, App, Context, ElementId, Entity, IntoElement, Subscription};

use crate::{
    api::{self, Live, Look},
    kit::{self, Picture},
    model::{live::LiveState, look::Tone, route::Route, text::projects as words},
    project_canvas::outline::Outline,
};

use super::Navigate;

/// How many project pictures are read at a time.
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
    organisation: Option<Id>,
    seen: BTreeMap<Id, Seen>,
    navigate: Navigate,
}

impl ProjectCards {
    pub fn new(navigate: Navigate) -> Self {
        Self {
            reading: None,
            organisation: None,
            seen: BTreeMap::new(),
            navigate,
        }
    }

    /// Forgets what is in the projects, for when someone else may see less.
    pub fn forget(&mut self) {
        self.reading = None;
        self.organisation = None;
        self.seen.clear();
    }

    pub fn organisation(&self) -> Option<Id> {
        self.organisation
    }

    /// Reads what is in the projects, while their cards are on screen.
    pub fn look_into(&mut self, organisation: Id, ids: Vec<Id>, cx: &mut Context<Self>) {
        if self.organisation != Some(organisation) {
            self.forget();
            self.organisation = Some(organisation);
        }
        if ids.is_empty() {
            self.rest();
            return;
        }
        let reading = self.reading.as_ref();
        if reading.is_some_and(|reading| reading.projects == ids) {
            return;
        }
        self.seen.retain(|id, _| ids.contains(id));
        let lists = api::project_lists(organisation, ids.clone(), cx);
        let observing = cx.observe(&lists, |this, lists, cx| {
            match lists.read(cx).state() {
                LiveState::Loaded(read) => {
                    for (&id, look) in read {
                        let seen = match look {
                            Look::Into(lists) => Seen::Of(Outline::new(lists)),
                            Look::Locked => Seen::Locked,
                            Look::Failed => Seen::failed(this.seen.remove(&id)),
                        };
                        this.seen.insert(id, seen);
                    }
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

    /// The card of a project, with its picture and a single line of health.
    pub fn card(&self, organisation: Id, project: &Project, cx: &App) -> AnyElement {
        let seen = self
            .seen
            .get(&project.id)
            .filter(|_| self.organisation == Some(organisation));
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
        let empty = matches!(seen, Some(Seen::Of(outline)) if outline.miniature.blocks.is_empty());
        if empty {
            name.push(words::EMPTY_CANVAS.into());
        }
        let visible = standing.map(|(tone, standing)| {
            let (line, shorter) = match seen {
                _ if empty => (words::EMPTY_CANVAS.into(), None),
                Some(Seen::Of(outline)) => {
                    let count = outline.healthy_count();
                    match outline.attention.first() {
                        Some((name, issue, _)) => {
                            let cause = words::cause(name, issue);
                            (
                                count.as_ref().map_or_else(
                                    || cause.clone(),
                                    |count| format!("{cause}, {count}"),
                                ),
                                count,
                            )
                        }
                        None if tone == Tone::Active => (count.unwrap_or(standing), None),
                        None => (standing, None),
                    }
                }
                _ => (standing, None),
            };
            (tone, line, shorter)
        });
        let description = kit::Description::project(
            project.name.clone(),
            visible
                .as_ref()
                .map(|(tone, words, _)| (*tone, words.clone())),
        );
        let state = visible.map(|(tone, words, shorter)| {
            kit::caption(id("standing"), tone, words, shorter, cx).into_any_element()
        });
        let picture = match seen {
            Some(Seen::Of(outline) | Seen::Old(outline)) => Picture::Of(outline.miniature.clone()),
            Some(Seen::Locked) => Picture::Locked,
            Some(Seen::NotRead) | None => Picture::Unknown,
        };
        let preview = kit::project_picture(picture, matches!(seen, Some(Seen::Old(_))), state, cx);
        kit::card(
            id("open"),
            name.join(", "),
            Some(Rc::new(move |window, cx| navigate(route, window, cx))),
            vec![preview.into_any_element()],
        )
        .project_preview(description.name)
        .into_any_element()
    }
}
