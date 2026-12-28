//! A service that is being made here: its form beside the canvas, and its
//! block on the canvas until the project has the service itself. The form is
//! kept once it was opened, so closing the panel loses nothing that was typed.

use canaveral_sdk::types::Id;
use gpui_kit::{AnyElement, App, AppContext as _, Entity, IntoElement as _, Window};

use super::text as words;
use crate::{
    canvas::{BlockPosition, BlockVisual},
    kit,
    screens::{new_service::NewServiceScreen, Navigate},
};

#[derive(Default)]
pub struct Adding {
    form: Option<Entity<NewServiceScreen>>,
    open: bool,
    /// The block of the service, from when the form opens until the project
    /// has the service.
    block: Option<BlockVisual>,
    /// The spot that was chosen for it, until it is drawn there.
    pub at: Option<BlockPosition>,
    /// The service was made, and the project was not read since.
    made: Option<Id>,
    /// Someone waits for that service, so it is selected when it is there.
    awaited: bool,
}

impl Adding {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn form(&self) -> Option<&Entity<NewServiceScreen>> {
        self.form.as_ref()
    }

    pub fn block(&self) -> Option<&BlockVisual> {
        self.block.as_ref()
    }

    pub fn made(&self) -> Option<Id> {
        self.made
    }

    pub fn awaited(&self) -> bool {
        self.awaited
    }

    /// Opens the form for a service of `project`. It leaves through
    /// `navigate`.
    pub fn open(
        &mut self,
        project: (Id, Id),
        navigate: Navigate,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.open, self.made) = (true, None);
        if let Some(form) = &self.form {
            let image = form.read(cx).image().clone();
            image.focus(window, cx);
        } else {
            let form =
                cx.new(|cx| NewServiceScreen::new(project, navigate, window, cx).beside_canvas());
            self.form = Some(form);
        }
        self.follow(cx);
    }

    /// Makes the block say what the form says now, and answers whether that is
    /// something else than before.
    pub fn follow(&mut self, cx: &App) -> bool {
        let form = self.form.as_ref().filter(|_| self.open);
        // An empty form after its service was made says nothing of that one.
        let Some(block) = form.and_then(|form| form.read(cx).block(cx)) else {
            return false;
        };
        let block = Some(block);
        let changed = self.block != block;
        self.block = block;
        changed
    }

    /// The service was made, and its block waits for the project to have it.
    /// Nobody is taken to one that is not `awaited`.
    pub fn finish(&mut self, service: Id, awaited: bool, cx: &mut App) {
        (self.made, self.awaited) = (Some(service), awaited);
        if let Some(block) = &mut self.block {
            block.draft = false;
            block.state = Some(words::just_made());
        }
        self.close(cx);
    }

    /// The project was read after the service was made.
    pub fn settle(&mut self) {
        if self.made.take().is_some() {
            self.block = None;
        }
    }

    pub fn close(&mut self, cx: &mut App) {
        (self.open, self.at) = (false, None);
        self.give_up(cx);
        self.leave(cx);
    }

    /// Takes the block away when its form is closed and no service comes of
    /// it. Answers whether there was one. The spot of a service that is on its
    /// way stays taken.
    pub fn give_up(&mut self, cx: &App) -> bool {
        let coming = |form: &Entity<NewServiceScreen>| form.read(cx).is_sending();
        let kept = self.open || self.made.is_some() || self.form.as_ref().is_some_and(coming);
        !kept && self.block.take().is_some()
    }

    /// Nobody sees the form for now, so what it makes is not waited for.
    pub fn leave(&self, cx: &mut App) {
        if let Some(form) = &self.form {
            form.update(cx, |form, cx| form.leave(cx));
        }
    }

    /// The panel with the form, while it is open.
    pub fn panel(
        &self,
        close: impl Fn(&mut Window, &mut App) + 'static,
        low: bool,
        cx: &App,
    ) -> Option<AnyElement> {
        let form = self.form.clone().filter(|_| self.open)?;
        let name = words::NEW_SERVICE;
        let panel = kit::side_panel_of("add-service-panel", name, close, form, low, cx);
        Some(panel.into_any_element())
    }
}
