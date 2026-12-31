//! Text that someone can select or copy.

use super::{measure, theme};
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    SharedString, Styled as _, TestSupportExt as _, Window,
    component::ActiveTheme as _,
    component::{
        clipboard::Clipboard,
        input::{IndentInline, OutdentInline, Textarea, TextareaState},
    },
    div,
};

/// Puts text on the system clipboard.
pub fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.to_owned()));
}

/// A small button that copies `value`, and shows for a moment that it did.
pub fn copy_button(
    id: impl Into<ElementId>,
    value: impl Into<SharedString>,
    name: impl Into<SharedString>,
) -> impl IntoElement {
    Clipboard::new(id).value(value).accessibility_label(name)
}

/// Keeps the copy button beside the text, even when the text wraps.
pub fn copy_line(text: impl IntoElement, copy: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .gap(measure::SM)
        .min_w_0()
        .child(div().min_w_0().flex_1().child(text))
        .child(div().flex_none().child(copy))
}

/// A credential shown once, with a viewport that can scroll inside its dialog.
pub fn secret_box(text: String, cx: &App) -> impl IntoElement {
    let text = SharedString::from(text);
    let code = div()
        .min_w_0()
        .whitespace_normal()
        .font_family(theme::mono(cx))
        .text_size(measure::MONO)
        .child(text.clone());
    div()
        .id("secret-box")
        .test_support()
        .h(measure::SECRET_BOX)
        .min_w_0()
        .flex()
        .flex_col()
        .rounded(measure::CONTROL_CORNER)
        .bg(cx.theme().muted)
        .child(super::scrolling(
            "secret-viewport",
            div()
                .p(measure::SM)
                .child(super::spoken("secret", text, code)),
        ))
}

/// A short piece of program output that can be selected with the mouse
/// or keyboard, with the original line breaks.
#[derive(IntoElement)]
pub struct SelectableCode {
    pub id: &'static str,
    pub name: &'static str,
    pub text: String,
}

impl RenderOnce for SelectableCode {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id, cx, |window, cx| {
            TextareaState::new(window, cx)
                .rows(self.text.lines().count().clamp(1, 6))
                .default_value(self.text.clone())
        });
        if state.read(cx).value().as_ref() != self.text {
            state.update(cx, |state, cx| {
                state.set_rows(self.text.lines().count().clamp(1, 6), cx);
                state.set_value(self.text, window, cx);
            });
        }
        div()
            .id(self.id)
            .capture_action(|_: &IndentInline, window, cx| {
                window.focus_next(cx);
                cx.stop_propagation();
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                window.focus_prev(cx);
                cx.stop_propagation();
            })
            .child(
                Textarea::new(&state)
                    .readonly(true)
                    .appearance(false)
                    .bordered(false)
                    .font_family(theme::mono(cx))
                    .aria_label(self.name),
            )
    }
}
