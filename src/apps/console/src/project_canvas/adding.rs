//! The form for a new service, beside the canvas. It is kept once it was
//! opened, so closing the panel loses nothing that was typed.

use canaveral_sdk::types::Id;
use gpui_kit::{AnyElement, App, AppContext as _, Entity, IntoElement as _, Window};

use super::text as words;
use crate::{
    canvas::BlockPosition,
    kit,
    screens::{new_service::NewServiceScreen, Navigate},
};

/// A service that was made here and is not on the canvas yet.
#[derive(Clone, Copy, Debug)]
pub struct Made {
    pub service: Id,
    /// The spot that was chosen for it.
    pub at: Option<BlockPosition>,
}

#[derive(Default)]
pub struct Adding {
    form: Option<Entity<NewServiceScreen>>,
    open: bool,
    at: Option<BlockPosition>,
    pub made: Option<Made>,
}

impl Adding {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn form(&self) -> Option<&Entity<NewServiceScreen>> {
        self.form.as_ref()
    }

    /// Opens the form for a service of `project`, whose block goes to `at`.
    /// The form leaves through `navigate`.
    pub fn open(
        &mut self,
        project: (Id, Id),
        at: Option<BlockPosition>,
        navigate: Navigate,
        window: &mut Window,
        cx: &mut App,
    ) {
        (self.open, self.at) = (true, at);
        if let Some(form) = &self.form {
            let image = form.read(cx).image().clone();
            image.focus(window, cx);
        } else {
            let form = cx.new(|cx| NewServiceScreen::new(project, navigate, window, cx));
            self.form = Some(form);
        }
    }

    /// The service was made. It goes to the spot that the form was opened for.
    pub fn made(&mut self, service: Id, cx: &mut App) {
        let at = self.at;
        self.close(cx);
        self.made = Some(Made { service, at });
    }

    pub fn close(&mut self, cx: &mut App) {
        (self.open, self.at) = (false, None);
        self.leave(cx);
    }

    /// Nobody sees the form for now, so what it makes is not waited for.
    pub fn leave(&self, cx: &mut App) {
        if let Some(form) = &self.form {
            form.update(cx, |form, _| form.leave());
        }
    }

    /// The panel with the form, while it is open.
    pub fn panel(
        &self,
        close: impl Fn(&mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Option<AnyElement> {
        let form = self.form.clone().filter(|_| self.open)?;
        let form = vec![form.into_any_element()];
        let panel = kit::side_panel("add-service-panel", words::NEW_SERVICE, close, form, cx);
        Some(panel.into_any_element())
    }
}
