//! A single line of health, with room kept for a short count on small cards.

use gpui_kit::{
    div, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

use super::{colors, mark, measure};
use crate::model::look::Tone;

pub fn caption(
    id: impl Into<ElementId>,
    tone: Tone,
    words: String,
    count: Option<String>,
    cx: &App,
) -> impl IntoElement {
    let label = count
        .as_ref()
        .map_or_else(|| words.clone(), |count| format!("{count}, {words}"));
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(label)
        .flex()
        .items_center()
        .min_w_0()
        .h(measure::ICON_LARGE)
        .overflow_hidden()
        .text_size(measure::DETAIL)
        .text_color(colors(cx).quiet)
        .child(
            div()
                .mr(measure::SM)
                .flex_none()
                .child(mark::mark(tone, measure::STATUS_MARK)),
        )
        .children(count.map(|count| {
            div()
                .mr(measure::XS)
                .min_w_0()
                .truncate()
                .child(format!("{count},"))
        }))
        .child(
            div()
                .id("caption-cause")
                .test_support()
                .min_w(measure::PREVIEW_CAUSE)
                .max_w_full()
                .flex_1()
                .truncate()
                .child(words),
        )
}
