//! One ephemeral request, reached from the Queue screen: what it asks for,
//! its lease, what holds it back, and the changes it allows: cancel while it
//! waits, and renew or release while it holds a lease. The person who borrowed a
//! simulator with it can open its screen.

use std::rc::Rc;

use canaveral_sdk::types::{EphemeralPlacement, EphemeralRequest, EphemeralState, Id};
use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, WeakEntity, Window,
};
#[cfg(not(target_arch = "wasm32"))]
use gpui_kit::{Focusable as _, div, px};

use crate::{
    api::{self, Live, Session, live},
    kit::{self, ButtonKind, ButtonState, Gap},
    model::{look::Kind, specs, text::queue as words},
};
#[cfg(not(target_arch = "wasm32"))]
use crate::{
    api::{SimulatorScreen, SimulatorState},
    kit::screen::Input,
};

use super::{
    change_dialog::{self, Change, ChangeDialog},
    permanent::{Reload, field},
};

/// How tall a simulator's screen is drawn at most.
#[cfg(not(target_arch = "wasm32"))]
const SCREEN_HEIGHT: f32 = 640.;

pub struct EphemeralScreen {
    organisation: Id,
    project: Id,
    id: Id,
    session: Entity<Session>,
    request: Entity<Live<EphemeralRequest>>,
    placement: Entity<Live<EphemeralPlacement>>,
    dialog: Option<WeakEntity<ChangeDialog>>,
    #[cfg(not(target_arch = "wasm32"))]
    screen: Option<OpenScreen>,
    _observing: [Subscription; 3],
}

/// The screen of a borrowed simulator while a person has it open.
#[cfg(not(target_arch = "wasm32"))]
struct OpenScreen {
    connection: Entity<SimulatorScreen>,
    view: Entity<kit::screen::Screen>,
    /// Who opened it: nobody else may go on using it.
    epoch: Option<u64>,
    _pictures: Subscription,
}

impl EphemeralScreen {
    pub fn new(organisation: Id, project: Id, id: Id, cx: &mut Context<Self>) -> Self {
        let session = Session::global(cx);
        let request = live::ephemeral_request(organisation, project, id, cx);
        let placement = live::ephemeral_placement(organisation, project, id, cx);
        Self {
            _observing: [
                cx.observe(&session, |_this, _session, cx| {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        let epoch = _session.read(cx).epoch();
                        _this.screen.take_if(|screen| screen.epoch != epoch);
                    }
                    cx.notify();
                }),
                cx.observe(&request, |_, _, cx| cx.notify()),
                cx.observe(&placement, |_, _, cx| cx.notify()),
            ],
            organisation,
            project,
            id,
            session,
            request,
            placement,
            dialog: None,
            #[cfg(not(target_arch = "wasm32"))]
            screen: None,
        }
    }

    pub fn request(&self) -> &Entity<Live<EphemeralRequest>> {
        &self.request
    }

    pub fn placement(&self) -> &Entity<Live<EphemeralPlacement>> {
        &self.placement
    }

    /// The dialog that changes the request, while it is open.
    pub fn dialog(&self) -> Option<Entity<ChangeDialog>> {
        self.dialog.as_ref()?.upgrade()
    }

    /// Reads the request again, what holds it back and the list it is in.
    fn reload(&self) -> Reload {
        let (organisation, project) = (self.organisation, self.project);
        let (request, placement) = (self.request.clone(), self.placement.clone());
        Rc::new(move |cx| {
            request.update(cx, |live, cx| live.reload(cx));
            placement.update(cx, |live, cx| live.reload(cx));
            live::reload_ephemeral_requests(organisation, project, cx);
        })
    }

    fn generation(&self, cx: &Context<Self>) -> Option<u64> {
        Some(self.request.read(cx).state().loaded()?.generation)
    }

    fn open(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = change_dialog::open(change, window, cx);
        self.dialog = Some(dialog.downgrade());
        if let Some(request) = self.request.read(cx).state().loaded() {
            let name = words::name(request);
            change_dialog::about(&self.dialog, name, cx);
        }
    }

    /// Opens the dialog that cancels the waiting request.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::CANCEL_TITLE,
            words::CANCEL_INTRO,
            Vec::new(),
            words::CANCEL,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::cancel_ephemeral(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// Opens the dialog that renews the lease for a lifetime typed in it.
    pub fn renew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::RENEW_TITLE,
            words::RENEW_INTRO,
            vec![field("renew-lifetime", words::LIFETIME, String::new())],
            words::RENEW_SUBMIT,
            Box::new(move |values, cx| {
                let seconds = specs::lifetime(&values.text[0]).map_err(|error| error.at(0))?;
                let reload = reload.clone();
                api::renew_ephemeral(place, generation, seconds, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
    }

    /// Opens the dialog that releases the lease.
    pub fn release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.generation(cx) else {
            return;
        };
        let (place, reload) = ((self.organisation, self.project, self.id), self.reload());
        let change = Change::new(
            words::RELEASE_TITLE,
            words::RELEASE_INTRO,
            Vec::new(),
            words::RELEASE_SUBMIT,
            Box::new(move |_, cx| {
                let reload = reload.clone();
                api::release_ephemeral(place, generation, move |cx| reload(cx), cx)
            }),
        );
        self.open(change, window, cx);
        change_dialog::destructive(&self.dialog, cx);
    }

    /// What the connection to the simulator says, while its screen is open.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn screen(&self) -> Option<&Entity<SimulatorScreen>> {
        self.screen.as_ref().map(|screen| &screen.connection)
    }

    /// Connects to the borrowed simulator and puts the keyboard on its screen.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.request.read(cx).state().loaded().cloned() else {
            return;
        };
        let Some(lease) = &request.lease else {
            return;
        };
        let connection = SimulatorScreen::open(&request, lease.id, cx);
        let inputs = connection.clone();
        let view = kit::screen::Screen::build(
            words::screen_name(&request),
            move |input, cx| {
                let connection = inputs.read(cx);
                match input {
                    Input::Keys(presses) => connection.keys(presses),
                    Input::Pointer { at, buttons } => connection.point(at, buttons),
                }
            },
            window,
            cx,
        );
        window.focus(&view.focus_handle(cx), cx);
        self.screen = Some(OpenScreen {
            _pictures: cx.observe(&connection, |this, connection, cx| {
                if let (SimulatorState::Shown(picture), Some(screen)) =
                    (connection.read(cx).state().clone(), &this.screen)
                {
                    screen.view.update(cx, |view, cx| {
                        view.show(picture.width, picture.height, picture.pixels.clone(), cx);
                    });
                }
                cx.notify();
            }),
            connection,
            view,
            epoch: self.session.read(cx).epoch(),
        });
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn close_screen(&mut self, cx: &mut Context<Self>) {
        self.screen = None;
        cx.notify();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn screen_part(&self, cx: &mut Context<Self>) -> AnyElement {
        let part = div().flex().flex_col().gap_3();
        let closed = |texts: Vec<String>, cx: &mut Context<Self>| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kit::paragraphs("screen-text", texts, cx))
                .child(kit::action(
                    "open-screen",
                    words::OPEN_SCREEN,
                    None,
                    true,
                    cx.listener(|this, _, window, cx| this.open_screen(window, cx)),
                ))
        };
        let Some(screen) = &self.screen else {
            return closed(vec![words::SCREEN_INTRO.into()], cx).into_any_element();
        };
        let connection = screen.connection.read(cx);
        // A whole phone fits in the window that the Console opens with. Until the first
        // picture tells the shape, the screen is as wide as a phone.
        let (shown, shape) = match connection.state().clone() {
            SimulatorState::Ended(wording) => {
                return part
                    .child(kit::announcement("screen-state", wording.what.to_string()))
                    .child(closed(vec![wording.what.into(), wording.then.into()], cx))
                    .into_any_element();
            }
            SimulatorState::Shown(picture) => {
                (true, f32::from(picture.width) / f32::from(picture.height))
            }
            SimulatorState::Connecting => (false, 0.46),
        };
        let (said, text) = if shown {
            (words::SCREEN_OPEN, words::SCREEN_KEYS)
        } else {
            (words::SCREEN_CONNECTING, words::SCREEN_CONNECTING)
        };
        let buttons = connection.buttons().iter();
        let buttons: Vec<_> = buttons
            .filter_map(|name| Some((name.clone(), words::button(name)?)))
            .collect();
        let close = kit::action(
            "close-screen",
            words::CLOSE_SCREEN,
            None,
            true,
            cx.listener(|this, _, _, cx| this.close_screen(cx)),
        );
        let buttons = buttons.into_iter().map(|(name, label)| {
            kit::action(
                gpui_kit::SharedString::from(format!("press-{name}")),
                label,
                None,
                shown,
                cx.listener(move |this, _, _, cx| {
                    if let Some(screen) = &this.screen {
                        screen.connection.read(cx).press(name.clone());
                    }
                }),
            )
            .into_any_element()
        });
        let actions = std::iter::once(close.into_any_element()).chain(buttons);
        part.child(kit::announcement("screen-state", said))
            .child(kit::row("screen-actions", actions.collect()))
            .child(
                div()
                    .w_full()
                    .max_w(px(SCREEN_HEIGHT * shape))
                    .child(screen.view.clone()),
            )
            .child(kit::paragraphs("screen-text", vec![text.into()], cx))
            .into_any_element()
    }

    pub(crate) fn heading(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let request = self.request.read(cx).state().loaded()?;
        let (tone, mut standing) = words::standing(request);
        if request.refusal.is_some() {
            standing = words::state(&request.state);
        }
        let standing = format!("{} · {standing}", words::kind(&request.spec.kind));
        let waiting = (request.state == EphemeralState::Waiting).then(|| {
            kit::button_of(
                "cancel-request",
                words::CANCEL,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.cancel(window, cx)),
            )
            .into_any_element()
        });
        let give_back = Self::is_borrowed(request).then(|| {
            kit::button_of(
                "release",
                words::RELEASE,
                ButtonKind::Usual,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.release(window, cx)),
            )
            .into_any_element()
        });
        Some(
            kit::detail_heading(
                Kind::Vm,
                request.spec.image.clone(),
                Some((tone, standing)),
                waiting.into_iter().chain(give_back).collect(),
                cx,
            )
            .into_any_element(),
        )
    }

    fn is_borrowed(request: &EphemeralRequest) -> bool {
        request
            .lease
            .as_ref()
            .is_some_and(|lease| lease.ended_as.is_none())
    }

    fn what_now(&self, request: &EphemeralRequest, cx: &Context<Self>) -> Option<AnyElement> {
        if request.state == EphemeralState::Waiting {
            let reload = self.placement.clone();
            let explanation = kit::live(
                "placement-data",
                self.placement.read(cx).state(),
                kit::LiveText {
                    loading: words::PLACEMENT_LOADING,
                    empty: Vec::new(),
                },
                move |_, _, cx| reload.update(cx, |live, cx| live.try_again(cx)),
                |placement| {
                    kit::paragraphs("placement-text", words::placement(placement), cx)
                        .into_any_element()
                },
                cx,
            );
            return Some(explanation.into_any_element());
        }

        let notes = words::borrowed_time(request);
        if notes.is_empty() {
            return None;
        }
        let can_keep = Self::is_borrowed(request)
            && !matches!(
                request.state,
                EphemeralState::Pausing | EphemeralState::Paused | EphemeralState::Resuming
            );
        let renew = can_keep.then(|| {
            kit::inline_button(
                "renew",
                words::RENEW,
                ButtonState::Ready,
                cx.listener(|this, _, window, cx| this.renew(window, cx)),
            )
        });
        Some(
            kit::line("borrowed-time", Gap::Related)
                .child(
                    kit::column("borrowed-note", Gap::None)
                        .max_w_full()
                        .child(kit::paragraphs("time", notes, cx)),
                )
                .children(renew)
                .into_any_element(),
        )
    }
}

impl Render for EphemeralScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.session.read(cx).state().me().is_none() {
            return super::signed_out(&self.session, cx);
        }
        let read = self.request.read(cx).state().loaded().cloned();
        let overview = read.as_ref().and_then(|request| self.what_now(request, cx));
        let simulator = read.as_ref().is_some_and(words::simulator);
        #[cfg(not(target_arch = "wasm32"))]
        let screen = (simulator || self.screen.is_some()).then(|| self.screen_part(cx));
        #[cfg(target_arch = "wasm32")]
        let screen = simulator
            .then(|| kit::paragraphs("screen-text", vec![words::SCREEN_DESKTOP.into()], cx));
        let technical = read.as_ref().map(|request| {
            let fields = kit::fields(
                "request-technical-fields",
                words::request_technical(request),
                cx,
            );
            kit::technical("request-technical", fields, window, cx).into_any_element()
        });
        let request = self.request.clone();
        let details = kit::live(
            "request-data",
            self.request.read(cx).state(),
            kit::LiveText {
                loading: words::REQUEST_LOADING,
                empty: vec![words::REQUEST_MISSING.into()],
            },
            move |_, _, cx| request.update(cx, |live, cx| live.try_again(cx)),
            |request| {
                let rows = words::details(request)
                    .into_iter()
                    .map(|(name, value)| kit::SettingRow::new(name, name, value))
                    .collect();
                kit::wide_section(
                    "request-settings",
                    words::SETTINGS_SECTION,
                    kit::setting_rows("request-fields", words::SETTINGS_SECTION, rows, cx),
                    cx,
                )
                .into_any_element()
            },
            cx,
        );
        kit::page("request-page")
            .children(overview)
            .children(screen.map(|screen| {
                kit::wide_section("simulator-screen", words::SCREEN_SECTION, screen, cx)
            }))
            .child(details)
            .children(technical)
            .into_any_element()
    }
}
