//! The services that are planned here: each has its form beside the canvas and
//! its block on it, and nothing of it is in the project before it is applied.
//! It has the ID that the service gets, so its block stays where it is, and
//! trying again never makes it twice.

use std::collections::BTreeMap;

use canaveral_sdk::types::Id;
use gpui_kit::{AnyElement, App, Entity, IntoElement as _, Subscription, Window};

use super::text as words;
use crate::{
    canvas::{BlockPosition, BlockVisual},
    kit,
    model::{
        errors::{self, Wording},
        service_create::ServiceEntry,
    },
    screens::new_service::NewServiceScreen,
};

#[derive(Debug, PartialEq)]
enum Stage {
    Draft,
    Sending,
    /// It is a draft again, and this is why.
    Failed {
        why: String,
        /// What was refused, as far as it could be sent.
        tried: Option<Box<ServiceEntry>>,
        /// The answer was lost, so it may be in the project all the same.
        lost: bool,
    },
    /// The project does not show it yet.
    Made {
        /// It was read once without it. That may have begun before the service
        /// was made.
        missed: bool,
    },
}

impl Stage {
    fn is_made(&self) -> bool {
        matches!(self, Self::Made { .. })
    }
}

struct Planned {
    form: Entity<NewServiceScreen>,
    /// It waits with the other changes. Before that it is only on the canvas
    /// while its form is open.
    added: bool,
    block: BlockVisual,
    stage: Stage,
    /// Each way it was sent and not refused. More than one when an answer was
    /// lost and it was sent again.
    sent: Vec<ServiceEntry>,
    _changed: Subscription,
}

impl Planned {
    /// The block as the form describes it now, and what became of it here.
    fn drawn(&self, cx: &App) -> BlockVisual {
        let mut block = self.form.read(cx).block(cx);
        if let Stage::Failed { lost, .. } = self.stage {
            block.state = Some(words::not_made_yet(lost));
        }
        block
    }
}

#[derive(Default)]
pub struct Adding {
    planned: BTreeMap<Id, Planned>,
    /// The one whose form is beside the canvas.
    open: Option<Id>,
    /// The spot that was chosen for one, until it is drawn there.
    pub at: Option<(Id, BlockPosition)>,
}

impl Adding {
    /// The form that is open, or else the one that was left before its service
    /// was added.
    pub fn form(&self) -> Option<&Entity<NewServiceScreen>> {
        let shown = self.open.or(self.unfinished());
        shown.map(|id| &self.planned[&id].form)
    }

    /// The service that was not added to the changes yet. What was typed for it
    /// is there again the next time.
    pub fn unfinished(&self) -> Option<Id> {
        let mut planned = self.planned.iter();
        planned.find_map(|(id, planned)| (!planned.added).then_some(*id))
    }

    pub fn opened(&self) -> Option<Id> {
        self.open
    }

    pub fn has(&self, id: Id) -> bool {
        self.planned.contains_key(&id)
    }

    pub fn is_added(&self, id: Id) -> bool {
        self.planned.get(&id).is_some_and(|planned| planned.added)
    }

    /// The services that wait with the other changes, or are on their way.
    pub fn added(&self) -> impl Iterator<Item = Id> + '_ {
        let waits = |planned: &Planned| planned.added && !planned.stage.is_made();
        let planned = self.planned.iter();
        planned.filter_map(move |(id, planned)| waits(planned).then_some(*id))
    }

    pub fn is_sending(&self) -> bool {
        let mut planned = self.planned.values();
        planned.any(|planned| planned.stage == Stage::Sending)
    }

    /// The blocks that are on the canvas and not in the project.
    pub fn blocks(&self) -> impl Iterator<Item = (Id, &BlockVisual)> {
        let shown = |id: &Id, planned: &Planned| planned.added || self.open == Some(*id);
        let planned = self.planned.iter();
        planned.filter_map(move |(id, planned)| shown(id, planned).then_some((*id, &planned.block)))
    }

    pub fn name(&self, id: Id) -> Option<&str> {
        self.planned.get(&id).map(|one| one.block.label.as_str())
    }

    /// The service as its form describes it, or what is in the way.
    pub fn described(&self, id: Id, cx: &App) -> Result<ServiceEntry, Wording> {
        let form = self.planned.get(&id).map(|planned| &planned.form);
        form.map_or(Err(errors::IMAGE_MISSING), |form| {
            form.read(cx).described(cx)
        })
    }

    pub fn failures(&self) -> impl Iterator<Item = &str> {
        let planned = self.planned.values();
        planned.filter_map(|planned| match &planned.stage {
            Stage::Failed { why, .. } => Some(why.as_str()),
            _ => None,
        })
    }

    pub fn plan(
        &mut self,
        id: Id,
        form: Entity<NewServiceScreen>,
        changed: Subscription,
        cx: &App,
    ) {
        let block = form.read(cx).block(cx);
        let planned = Planned {
            form,
            added: false,
            block,
            stage: Stage::Draft,
            sent: Vec::new(),
            _changed: changed,
        };
        self.planned.insert(id, planned);
    }

    /// Opens the form of a planned service. The keyboard goes to it when
    /// `window` is given.
    pub fn open(&mut self, id: Id, window: Option<&mut Window>, cx: &mut App) {
        let Some(planned) = self.planned.get(&id) else {
            return;
        };
        self.open = Some(id);
        if let Some(window) = window {
            let image = planned.form.read(cx).image().clone();
            image.focus(window, cx);
        }
    }

    pub fn close(&mut self) {
        (self.open, self.at) = (None, None);
    }

    /// Makes each block say what its form says now, and answers whether that is
    /// something else than before.
    pub fn follow(&mut self, cx: &App) -> bool {
        let mut changed = false;
        for planned in self.planned.values_mut() {
            if planned.stage.is_made() {
                continue;
            }
            let block = planned.drawn(cx);
            changed |= planned.block != block;
            planned.block = block;
        }
        changed
    }

    /// The service of the form that is open waits with the other changes now.
    /// Why it was refused before counts no more once it is another.
    pub fn add(&mut self, id: Id, cx: &mut App) {
        let Some(planned) = self.planned.get_mut(&id) else {
            return;
        };
        planned.added = true;
        let now = planned.form.read(cx).typed(cx);
        let other = match &planned.stage {
            Stage::Failed { tried, lost, .. } => !lost && tried.as_deref() != now.as_ref(),
            _ => false,
        };
        planned.form.update(cx, |form, cx| form.set_added(cx));
        if other {
            self.turn(id, Stage::Draft, None, cx);
        }
    }

    /// Nobody wants the service any more. One that is on its way stays.
    pub fn take_back(&mut self, id: Id) {
        let planned = self.planned.get(&id);
        if planned.is_some_and(|one| matches!(one.stage, Stage::Draft | Stage::Failed { .. })) {
            self.remove(id);
        }
    }

    fn remove(&mut self, id: Id) {
        self.planned.remove(&id);
        if self.open == Some(id) {
            self.close();
        }
    }

    pub fn send(&mut self, id: Id, cx: &mut App) {
        if let Some(planned) = self.planned.get_mut(&id) {
            let entry = planned.form.read(cx).typed(cx);
            planned.sent.extend(entry);
        }
        self.turn(id, Stage::Sending, None, cx);
    }

    /// Whether an answer for this service was lost before the last one.
    pub fn may_be_made(&self, id: Id) -> bool {
        self.planned.get(&id).is_some_and(|one| one.sent.len() > 1)
    }

    /// The service was not made with what its form says, so it waits again. After
    /// a lost answer it may still be there as it was sent before.
    pub fn refuse(&mut self, id: Id, why: Wording, cx: &mut App) {
        let Some(planned) = self.planned.get_mut(&id) else {
            return;
        };
        let tried = match planned.stage {
            Stage::Sending => planned.sent.pop().map(Box::new),
            _ => None,
        };
        let (name, lost) = (&planned.block.label, !planned.sent.is_empty());
        let failed = Stage::Failed {
            why: match lost {
                true => format!("{} {} {}", words::maybe_created(name), why.what, why.then),
                false => words::not_created(name, &why),
            },
            tried,
            lost,
        };
        self.turn(id, failed, Some(why), cx);
    }

    /// Nobody knows whether the service was made, so it waits again. Its ID was
    /// `taken` when the last way it was sent is surely not the one.
    pub fn lose(&mut self, id: Id, taken: bool, cx: &mut App) {
        let Some(planned) = self.planned.get_mut(&id) else {
            return;
        };
        if taken {
            planned.sent.pop();
        }
        let failed = Stage::Failed {
            why: words::maybe_created(&planned.block.label),
            tried: None,
            lost: true,
        };
        self.turn(id, failed, Some(errors::PLANNED_MAY_EXIST), cx);
    }

    /// The service was made, and its block waits for the project to have it.
    pub fn made(&mut self, id: Id, cx: &mut App) {
        self.turn(id, Stage::Made { missed: false }, None, cx);
        if let Some(planned) = self.planned.get_mut(&id) {
            // This is the one that was made, whatever was sent before.
            planned.sent.drain(..planned.sent.len().saturating_sub(1));
            planned.block.draft = false;
            planned.block.state = Some(words::just_made());
        }
    }

    /// The form can be changed again unless its service is on its way or made,
    /// and says what went wrong.
    fn turn(&mut self, id: Id, stage: Stage, problem: Option<Wording>, cx: &mut App) {
        if let Some(planned) = self.planned.get_mut(&id) {
            let locked = stage == Stage::Sending || stage.is_made();
            planned.form.update(cx, |form, cx| match locked {
                true => form.set_sending(cx),
                false => form.set_editing(problem, cx),
            });
            planned.stage = stage;
        }
    }

    /// The project was read, and has these services. Answers which of them were
    /// planned here, and whether each is surely as its form says: after a lost
    /// answer someone may have changed that. One that was made and is not there
    /// the second time was removed right away.
    pub fn read(&mut self, services: impl IntoIterator<Item = Id>, cx: &App) -> Vec<(Id, bool)> {
        let there = services.into_iter().filter_map(|id| {
            let planned = self.planned.get(&id)?;
            let now = planned.form.read(cx).typed(cx);
            let same = planned.sent.iter().all(|sent| now.as_ref() == Some(sent));
            Some((id, same))
        });
        let there: Vec<_> = there.collect();
        let mut over: Vec<_> = there.iter().map(|(id, _)| *id).collect();
        for (id, planned) in &mut self.planned {
            match &mut planned.stage {
                Stage::Made { missed: true } => over.push(*id),
                Stage::Made { missed } => *missed = true,
                _ => {}
            }
        }
        for id in over {
            self.remove(id);
        }
        there
    }

    /// The panel with the form that is open.
    pub fn panel(
        &self,
        close: impl Fn(&mut Window, &mut App) + 'static,
        low: bool,
        cx: &App,
    ) -> Option<AnyElement> {
        let form = self.planned.get(&self.open?)?.form.clone();
        let name = words::NEW_SERVICE;
        let panel = kit::side_panel_of("add-service-panel", name, close, form, low, cx);
        Some(panel.into_any_element())
    }
}
