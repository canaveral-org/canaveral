//! A change that a button sends without a dialog: one at a time, with what
//! went wrong said beside it.

use gpui_kit::{div, AnyElement, App, IntoElement, ParentElement as _};

use crate::{
    api::{MutationId, MutationState, Mutations},
    kit,
    model::{
        errors::{self, Wording},
        text,
    },
};

#[derive(Default)]
pub struct Sending {
    change: Option<MutationId>,
    problem: Option<Wording>,
}

impl Sending {
    pub fn is_sending(&self) -> bool {
        self.change.is_some()
    }

    /// Sends a change, unless one is on its way.
    pub fn send(
        &mut self,
        send: impl FnOnce(&mut App) -> Result<MutationId, Wording>,
        cx: &mut App,
    ) {
        if self.is_sending() {
            return;
        }
        match send(cx) {
            Ok(id) => {
                self.change = Some(id);
                self.problem = None;
            }
            Err(wording) => self.problem = Some(wording),
        }
    }

    /// Takes in what became of the change. Call it when the changes of the
    /// application did something. Says whether there is something new to draw.
    pub fn settled(&mut self, cx: &mut App) -> bool {
        let Some(id) = self.change else {
            return false;
        };
        let mutations = Mutations::global(cx);
        self.problem = match mutations.read(cx).state(id) {
            Some(MutationState::Sending) => return false,
            Some(MutationState::Failed(error)) => Some(errors::describe_change(error)),
            Some(MutationState::Done(_)) | None => None,
        };
        self.change = None;
        mutations.update(cx, |mutations, _| mutations.forget(id));
        true
    }

    /// Why the last change was not made.
    pub fn problem(&self, cx: &App) -> Option<AnyElement> {
        let wording = self.problem.as_ref()?;
        Some(
            div()
                .child(kit::paragraphs(
                    "problem",
                    text::wording_paragraphs(wording),
                    cx,
                ))
                .child(kit::announcement(
                    "problem-announcement",
                    wording.what.clone(),
                ))
                .into_any_element(),
        )
    }
}
