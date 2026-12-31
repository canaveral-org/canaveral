//! Text fields and input that belongs to a form.

use super::measure;
use super::{in_points, scroll_to, text_size, theme};
use crate::model::text::{PASTE_LOST, pasted};
use canaveral_sdk::Secret;
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _,
        input::{
            IndentInline, Input, InputEvent, InputState, OutdentInline, Textarea, TextareaState,
        },
        label::Label,
    },
    div,
    prelude::FluentBuilder as _,
};
use std::{cell::RefCell, rc::Rc};

/// A text field with a visible label, which is also its name for a
/// screen reader. A secret field hides what is typed and does not expose it.
/// A clone is the same field.
#[derive(Clone)]
pub struct Field {
    id: &'static str,
    label: &'static str,
    state: FieldState,
    /// The area to scroll the field into view in, the next time it is drawn.
    reveal: Rc<RefCell<Option<Reveal>>>,
}

enum Reveal {
    In(ScrollHandle),
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "only the desktop app opens a field this way")
    )]
    Nearest,
}

#[derive(Clone)]
enum FieldState {
    Line {
        input: Entity<InputState>,
        secret: bool,
        pasted: Entity<Option<Pasted>>,
    },
    Multiline(Entity<TextareaState>),
}

/// A text with line breaks or tabs for a field of one line. The field leaves
/// them out, which breaks a private key or a settings file without a word.
struct Pasted {
    whole: Secret,
    /// What the field holds for it.
    line: Secret,
}

/// Whether `now` still is `before` for the most part, and not another text that
/// took its place. An edit leaves what is in front of it and behind it.
fn is_edited(before: &str, now: &str) -> bool {
    let front = before.bytes().zip(now.bytes());
    let front = front.take_while(|(one, other)| one == other).count();
    let behind = before.bytes().rev().zip(now.bytes().rev());
    let behind = behind.take_while(|(one, other)| one == other).count();
    front + behind > before.len() / 2
}

impl Field {
    pub fn new(
        id: &'static str,
        label: &'static str,
        secret: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let state = cx.new(|cx| InputState::new(window, cx).masked(secret));
        Self {
            id,
            label,
            state: FieldState::Line {
                input: state,
                secret,
                pasted: cx.new(|_| None),
            },
            reveal: Rc::default(),
        }
    }

    pub fn multiline(
        id: &'static str,
        label: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let rows = |window: &Window, cx: &App| {
            ((in_points(super::height(window, cx), cx) / 80.).floor() as usize).clamp(3, 16)
        };
        let state = cx.new(|cx| {
            cx.observe_window_bounds(window, move |state: &mut TextareaState, window, cx| {
                state.set_rows(rows(window, cx), cx);
            })
            .detach();
            cx.observe_global_in::<text_size::TextSize>(window, move |state, window, cx| {
                state.set_rows(rows(window, cx), cx);
            })
            .detach();
            TextareaState::new(window, cx).rows(rows(window, cx))
        });
        Self {
            id,
            label,
            state: FieldState::Multiline(state),
            reveal: Rc::default(),
        }
    }

    pub fn value(&self, cx: &App) -> String {
        match &self.state {
            FieldState::Line { input, pasted, .. } => Self::whole(input, pasted, cx).map_or_else(
                || input.read(cx).value().to_string(),
                |whole| whole.expose().to_owned(),
            ),
            FieldState::Multiline(input) => input.read(cx).value().to_string(),
        }
    }

    /// The pasted text as it was, while the field holds nothing else.
    fn whole<'a>(
        input: &Entity<InputState>,
        pasted: &Entity<Option<Pasted>>,
        cx: &'a App,
    ) -> Option<&'a Secret> {
        let pasted = pasted.read(cx).as_ref()?;
        let same = input.read(cx).value() == pasted.line.expose();
        same.then_some(&pasted.whole)
    }

    /// What is said of a pasted text: that it is kept as it was, or that an edit
    /// in the field took its line breaks or tabs away.
    fn note(&self, cx: &App) -> Option<String> {
        let FieldState::Line {
            input,
            pasted: saved,
            ..
        } = &self.state
        else {
            return None;
        };
        if let Some(whole) = Self::whole(input, saved, cx) {
            return Some(pasted(whole.expose()));
        }
        let pasted = saved.read(cx).as_ref()?;
        let state = input.read(cx);
        is_edited(pasted.line.expose(), &state.value()).then(|| PASTE_LOST.into())
    }

    /// Pastes into a secret field. A line break at the end of a password was
    /// only copied with it. A text with other line breaks or with tabs takes the
    /// place of what the field holds, and is kept as it is.
    fn paste(&self, text: &str, window: &mut Window, cx: &mut App) -> bool {
        let FieldState::Line {
            input,
            pasted: saved,
            ..
        } = &self.state
        else {
            return false;
        };
        let line = text.trim_end_matches(['\r', '\n']);
        if line.contains(['\r', '\n', '\t']) {
            let several = line.contains(['\r', '\n']);
            let whole = if several { text } else { line };
            // Words on two lines stay two words for who edits them here.
            let shown = whole.replace("\r\n", " ").replace(['\r', '\n'], " ");
            self.set(&shown, window, cx);
            // What the field made of it, which is not always what it was given.
            let held = input.read(cx).value().to_string();
            let pasted = Pasted {
                whole: Secret::new(whole.to_owned()),
                line: Secret::new(held),
            };
            saved.update(cx, |held, cx| {
                *held = Some(pasted);
                cx.notify();
            });
            return true;
        }
        if line.len() == text.len() {
            return false;
        }
        let line = line.to_owned();
        input.update(cx, |state, cx| state.replace(line, window, cx));
        true
    }

    /// Replaces what the field holds, such as a name to edit.
    pub fn set(&self, text: &str, window: &mut Window, cx: &mut App) {
        let text = text.to_owned();
        match &self.state {
            FieldState::Line { input, pasted, .. } => {
                pasted.update(cx, |pasted, _| *pasted = None);
                input.update(cx, |state, cx| state.set_value(text, window, cx));
            }
            FieldState::Multiline(input) => {
                input.update(cx, |state, cx| state.set_value(text, window, cx));
            }
        }
    }

    /// Empties the field, with its undo history.
    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        self.set("", window, cx);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match &self.state {
            FieldState::Line { input, .. } => input.update(cx, |state, cx| state.focus(window, cx)),
            FieldState::Multiline(input) => input.update(cx, |state, cx| state.focus(window, cx)),
        }
    }

    fn handle(&self, cx: &App) -> FocusHandle {
        match &self.state {
            FieldState::Line { input, .. } => input.focus_handle(cx),
            FieldState::Multiline(input) => input.focus_handle(cx),
        }
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.handle(cx).is_focused(window)
    }

    /// Whether the window shows the field now, in view or not.
    pub fn is_drawn(&self, window: &Window, cx: &App) -> bool {
        self.handle(cx).is_rendered(window)
    }

    /// Scrolls `area` to the field when it is drawn again.
    pub fn reveal_in(&self, area: &ScrollHandle) {
        *self.reveal.borrow_mut() = Some(Reveal::In(area.clone()));
    }

    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "only the desktop app opens a field this way")
    )]
    /// Gives a newly opened field focus and asks its scrolling ancestor to show it.
    pub(crate) fn focus_and_reveal(&self, window: &mut Window, cx: &mut App) {
        *self.reveal.borrow_mut() = Some(Reveal::Nearest);
        self.focus(window, cx);
    }

    /// Calls `submit` on Enter, or on Command/Ctrl+Enter in a multiline field.
    pub fn on_submit<V: 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<V>,
        submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Subscription {
        match &self.state {
            FieldState::Line { input, .. } => {
                cx.subscribe_in(input, window, move |view, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        submit(view, window, cx);
                    }
                })
            }
            FieldState::Multiline(input) => {
                cx.subscribe_in(input, window, move |view, _, event, window, cx| {
                    if matches!(
                        event,
                        InputEvent::PressEnter {
                            secondary: true,
                            ..
                        }
                    ) {
                        submit(view, window, cx);
                    }
                })
            }
        }
    }

    /// Calls `changed` whenever what the field holds changes.
    pub fn on_change<V: 'static>(
        &self,
        cx: &mut Context<V>,
        changed: impl Fn(&mut V, &mut Context<V>) + 'static,
    ) -> Subscription {
        let on_change = move |view: &mut V, event: &InputEvent, cx: &mut Context<V>| {
            if matches!(event, InputEvent::Change) {
                changed(view, cx);
            }
        };
        match &self.state {
            FieldState::Line { input, .. } => {
                cx.subscribe(input, move |view, _, event, cx| on_change(view, event, cx))
            }
            FieldState::Multiline(input) => {
                cx.subscribe(input, move |view, _, event, cx| on_change(view, event, cx))
            }
        }
    }

    pub fn render(&self, cx: &App) -> impl IntoElement {
        self.render_in(false, cx)
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub(crate) fn render_in(&self, full: bool, cx: &App) -> impl IntoElement {
        self.render_with_error(full, None, cx)
    }

    pub fn render_with_error(
        &self,
        full: bool,
        error: Option<&'static str>,
        cx: &App,
    ) -> impl IntoElement {
        let note = self.note(cx);
        let input = match &self.state {
            FieldState::Line { input, secret, .. } => Input::new(input)
                .id("input")
                .aria_label(self.label)
                .when(*secret, |input| {
                    let field = self.clone();
                    input.on_paste(move |pasted, window, cx| {
                        pasted
                            .text()
                            .is_some_and(|text| field.paste(&text, window, cx))
                    })
                })
                .into_any_element(),
            FieldState::Multiline(input) => Textarea::new(input)
                .font_family(theme::mono(cx))
                .aria_label(self.label)
                .into_any_element(),
        };
        let reveal = self.reveal.clone();
        div()
            .on_children_prepainted(move |children, window, cx| match reveal.take() {
                Some(Reveal::In(area)) => scroll_to(&area, children, false, window, cx),
                Some(Reveal::Nearest) => {
                    if let Some(bounds) = children
                        .into_iter()
                        .reduce(|first, next| first.union(&next))
                    {
                        window.defer(cx, move |window, cx| {
                            window.dispatch_action(Box::new(super::RevealBounds(bounds)), cx);
                        });
                    }
                }
                None => {}
            })
            .id(self.id)
            .flex()
            .flex_col()
            .gap(measure::XS)
            .min_w_0()
            .when(!full, |field| field.max_w(measure::EDIT_CONTENT))
            .when(matches!(self.state, FieldState::Multiline(_)), |field| {
                field
                    .capture_action(|_: &IndentInline, window, cx| {
                        window.focus_next(cx);
                        cx.stop_propagation();
                    })
                    .capture_action(|_: &OutdentInline, window, cx| {
                        window.focus_prev(cx);
                        cx.stop_propagation();
                    })
            })
            .child(
                Label::new(self.label)
                    .id("label")
                    .text_size(measure::BODY)
                    .text_color(cx.theme().muted_foreground),
            )
            .child(input)
            .children(error.map(|error| {
                div()
                    .id("field-error")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(error)
                    .text_size(measure::BODY)
                    .text_color(cx.theme().foreground)
                    .child(error)
            }))
            .children(note.map(|note| {
                Label::new(note)
                    .id("lines")
                    .text_size(measure::BODY)
                    .text_color(cx.theme().muted_foreground)
            }))
    }
}
