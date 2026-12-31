//! A field to look for something, for a view that lists what it finds below.

use super::measure;
use std::rc::Rc;

use gpui_kit::{
    Action, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Role, Styled as _, Subscription,
    Window,
    component::{
        ActiveTheme as _, Sizable as _,
        input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp},
    },
    div,
    prelude::FluentBuilder as _,
    svg,
};

/// A key that is for the list and not for the text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchKey {
    Next,
    Previous,
    Choose,
    Close,
}

/// The text a person looks for. The view that made it draws it.
pub struct SearchField {
    label: &'static str,
    state: Entity<InputState>,
    compact: bool,
    clear: Option<(&'static str, FocusHandle)>,
    _changed: Subscription,
}

impl SearchField {
    /// `on_change` is called after the text changed.
    pub fn new<V: 'static>(
        label: &'static str,
        placeholder: &'static str,
        on_change: impl Fn(&mut V, &mut Context<V>) + 'static,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Self {
        let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let changed = cx.subscribe(&state, move |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                on_change(view, cx);
            }
        });
        Self {
            label,
            state,
            compact: false,
            clear: None,
            _changed: changed,
        }
    }

    /// Gives this search a keyboard-reachable clear button when it holds text.
    pub(crate) fn with_clear(mut self, id: &'static str, cx: &App) -> Self {
        self.clear = Some((id, cx.focus_handle().tab_stop(true)));
        self
    }

    pub fn set_compact(&mut self, compact: bool) {
        self.compact = compact;
    }

    pub fn value(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.clean(window, cx));
    }

    pub fn has_text(&self, cx: &App) -> bool {
        !self.state.read(cx).value().is_empty()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.state.focus_handle(cx).contains_focused(window, cx)
    }

    pub fn render<V: 'static>(
        &self,
        on_key: impl Fn(&mut V, SearchKey, &mut Window, &mut Context<V>) + 'static,
        cx: &Context<V>,
    ) -> impl IntoElement {
        let on_key = Rc::new(on_key);
        let icon = svg()
            .path("icons/search.svg")
            .size(measure::LG)
            .flex_none()
            .text_color(cx.theme().muted_foreground);
        // The field would take these keys itself, so they are caught before it.
        div()
            .capture_action(key::<MoveDown, V>(SearchKey::Next, &on_key, cx))
            .capture_action(key::<MoveUp, V>(SearchKey::Previous, &on_key, cx))
            .capture_action(key::<Enter, V>(SearchKey::Choose, &on_key, cx))
            .capture_action(key::<Escape, V>(SearchKey::Close, &on_key, cx))
            .child(
                Input::new(&self.state)
                    .when(self.compact, |input| input.small())
                    .id("search")
                    .role(Role::SearchInput)
                    .aria_label(self.label)
                    .prefix(icon)
                    .when_some(
                        self.clear.as_ref().filter(|_| self.has_text(cx)),
                        |input, (id, focus)| {
                            let state = self.state.clone();
                            input.suffix(super::button::icon_button_sized(
                                id,
                                super::Icon::Close,
                                "Clear search",
                                true,
                                focus,
                                true,
                                move |_, window, cx| {
                                    state.update(cx, |state, cx| {
                                        state.clean(window, cx);
                                        state.focus(window, cx);
                                    });
                                },
                            ))
                        },
                    ),
            )
    }
}

fn key<A: Action, V: 'static>(
    key: SearchKey,
    on_key: &Rc<impl Fn(&mut V, SearchKey, &mut Window, &mut Context<V>) + 'static>,
    cx: &Context<V>,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let (view, on_key) = (cx.weak_entity(), on_key.clone());
    move |_, window, cx| {
        cx.stop_propagation();
        // A view that is gone has no list to move in.
        let _ = view.update(cx, |view, cx| on_key(view, key, window, cx));
    }
}
