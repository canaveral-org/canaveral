//! A small tile for something that runs: its colour, its name and how it is.

use gpui_kit::{
    component::{ActiveTheme as _, Icon as Glyph, IconName},
    div,
    prelude::FluentBuilder as _,
    px, App, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _,
};

use super::mark::mark;
use crate::model::tone::Tone;

/// `glyph` says what it is where it is not an app, and `count` how many there
/// are where that is more than one.
pub fn tile(
    name: impl Into<SharedString>,
    color: Hsla,
    glyph: Option<IconName>,
    count: usize,
    tone: Tone,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    div()
        .flex()
        .items_center()
        .gap(super::points(6.))
        .h(super::points(24.))
        .max_w_full()
        .pr(super::points(8.))
        .rounded(px(5.))
        .overflow_hidden()
        .bg(cx.theme().foreground.opacity(0.06))
        .child(div().flex_none().w(super::points(3.)).h_full().bg(color))
        .when_some(glyph, |this, glyph| {
            this.child(Glyph::new(glyph).size(super::points(12.)).text_color(quiet))
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(super::points(12.))
                .child(name.into()),
        )
        .when(count > 1, |this| {
            let count = SharedString::from(format!("×{count}"));
            this.child(
                div()
                    .text_size(super::points(11.))
                    .text_color(quiet)
                    .child(count),
            )
        })
        .child(mark(tone, 6.))
}

/// The tile where there is no room for its name: a square, open where nobody
/// knows how it is, and with a mark where something is wrong.
pub fn square(color: Hsla, tone: Tone) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(super::points(2.))
        .child(
            div()
                .size(super::points(9.))
                .rounded(px(2.5))
                .border_1()
                .border_color(color)
                .when(tone != Tone::Idle, |this| this.bg(color)),
        )
        .when(tone >= Tone::Warning, |this| this.child(mark(tone, 6.)))
}
