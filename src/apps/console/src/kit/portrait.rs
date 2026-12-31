//! The same initials beside a person and below the sidebar.

use gpui_kit::{
    App, Div, IntoElement, ParentElement as _, Rems, Styled as _, component::StyledExt as _, div,
    prelude::FluentBuilder as _,
};

use super::{Symbol, look::hsla, measure, palette};

pub(super) fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .take(2)
        .collect()
}

pub(super) fn circle(size: Rems, cx: &App) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(measure::ROUND)
        .border_1()
        .border_color(hsla(palette(cx).control_edge))
}

pub(super) fn avatar(name: &str, size: Rems, cx: &App) -> impl IntoElement {
    let letters = initials(name);
    circle(size, cx)
        .text_size(measure::DETAIL)
        .font_semibold()
        .when(letters.is_empty(), |this| {
            this.child(Symbol::Account.icon().size(measure::ICON))
        })
        .child(letters)
}
