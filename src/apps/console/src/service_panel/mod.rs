//! One service to look at: how it does, its copies on the machines they run
//! on, where it is reached, its volumes, and what can be done with it. It is
//! the panel beside a project's canvas, and the service's own screen.
//!
//! The canvas opens it with [`open`] and draws what that returns:
//!
//! ```ignore
//! let place = (organisation, project, service);
//! let panel = service_panel::open(place, navigate, close, cx);
//! // Later, in a column of any width from service_panel::NARROWEST up:
//! div().w(px(service_panel::WIDTH)).h_full().child(panel.clone())
//! ```
//!
//! The panel reads the service itself and keeps reading while it is kept, so
//! the canvas drops it when the selection changes.

use std::rc::Rc;

use gpui_kit::{
    div, App, AppContext as _, Context, Entity, FocusHandle, Focusable, IntoElement,
    ParentElement as _, Render, Styled as _, Window,
};

use crate::{
    api::Place,
    model::route::Route,
    screens::{service::ServiceScreen, Navigate},
};

/// The width that suits the panel beside a canvas, in points.
pub const WIDTH: f32 = 360.;
/// Below this width the panel is cut off.
pub const NARROWEST: f32 = 320.;

/// Called when the panel is no longer wanted: someone closed it, or removed
/// the service. The canvas then drops the panel and its selection.
pub type Close = Rc<dyn Fn(&mut Window, &mut App)>;

/// The panel of one service, for beside the canvas. `navigate` goes to the
/// screens that the panel leads to, such as the service's own.
pub fn open(place: Place, navigate: Navigate, close: Close, cx: &mut App) -> Entity<ServicePanel> {
    cx.new(|cx| ServicePanel::new(place, navigate, Some(close), cx))
}

pub struct ServicePanel {
    /// What is read of the service, and the dialogs that change it.
    service: Entity<ServiceScreen>,
    focus: FocusHandle,
}

impl ServicePanel {
    fn new(place: Place, navigate: Navigate, close: Option<Close>, cx: &mut Context<Self>) -> Self {
        let (organisation, project, id) = place;
        // The dialogs leave for the list once the service is removed. Beside
        // a canvas there is no list to go to, and the panel closes instead.
        let leave: Navigate = match close {
            Some(close) => Rc::new(move |_: Route, window, cx| close(window, cx)),
            None => navigate,
        };
        Self {
            service: cx.new(|cx| ServiceScreen::new(organisation, project, id, leave, cx)),
            focus: cx.focus_handle(),
        }
    }

    pub fn service(&self) -> &Entity<ServiceScreen> {
        &self.service
    }
}

impl Focusable for ServicePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ServicePanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.service.clone())
    }
}
