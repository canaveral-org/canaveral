//! What a screen reader says by itself, without the person going there.

use gpui_kit::{
    component::live_region::LiveRegion, div, App, ElementId, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Styled as _, TestSupportExt as _,
};

use crate::model::{errors::Wording, text};

/// Text that is only read out, each time it changes.
pub fn announcement(id: impl Into<ElementId>, text: impl Into<SharedString>) -> impl IntoElement {
    LiveRegion::new(id, text)
        .absolute()
        .size_0()
        .overflow_hidden()
}

/// What went wrong and what to do about it. It is read out when it appears.
pub fn problem(id: &'static str, wording: &Wording, cx: &App) -> impl IntoElement {
    let said = format!("{} {}", wording.what, wording.then);
    div()
        .id(id)
        .test_support()
        .child(super::paragraphs(
            "text",
            text::wording_paragraphs(wording),
            cx,
        ))
        .child(announcement("said", said))
}

/// What was announced last, which the window reads out.
#[derive(Default)]
pub struct Announced(SharedString);

impl Global for Announced {}

/// Reads this out once, for a change whose own place on the screen is gone,
/// such as a dialog that closed because it is done.
pub fn announce(text: &str, cx: &mut App) {
    let last = &cx.default_global::<Announced>().0;
    // Only a change is read out, so the same words again differ by a space.
    let again = last.as_ref() == text;
    let text = format!("{text}{}", if again { " " } else { "" });
    cx.set_global(Announced(text.into()));
}

/// The place in the window that reads out what [`announce`] gets.
pub fn announced(cx: &App) -> impl IntoElement {
    let text = cx.try_global::<Announced>().map(|last| last.0.clone());
    announcement("announced", text.unwrap_or_default())
}
