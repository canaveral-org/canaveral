//! The result list shown under the search field.

use gpui_kit::{
    component::{scroll::ScrollableElement as _, ActiveTheme as _, StyledExt as _},
    div, AnyElement, App, ClickEvent, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _,
};

use super::{look::hsla, palette, points};

pub fn group(title: &'static str) -> impl IntoElement {
    div()
        .mx_2()
        .py_1()
        .text_size(points(12.))
        .font_semibold()
        .child(title)
}

pub fn result(
    index: usize,
    name: String,
    detail: String,
    chosen: bool,
    on_click: impl Fn(&ClickEvent, &mut gpui_kit::Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let label = if detail.is_empty() {
        name.clone()
    } else {
        format!("{name}, {detail}")
    };
    div()
        .id(("find-result", index))
        .test_support()
        .role(Role::ListBoxOption)
        .aria_label(SharedString::from(label))
        .aria_selected(chosen)
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .min_h(points(32.))
        .px_2()
        .rounded(gpui_kit::px(7.))
        .cursor_pointer()
        .bg(if chosen {
            hsla(palette(cx).selected)
        } else {
            gpui_kit::transparent_black()
        })
        .hover(|style| style.bg(hsla(palette(cx).hover)))
        .text_sm()
        .on_click(on_click)
        .child(div().min_w_0().truncate().child(name))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
}

pub fn results(
    name: &'static str,
    rows: Vec<AnyElement>,
    scroll: &ScrollHandle,
    height: gpui_kit::Pixels,
) -> impl IntoElement {
    div()
        .id("find-results")
        .role(Role::ListBox)
        .aria_label(name)
        .max_h(height)
        .track_scroll(scroll)
        .overflow_y_scrollbar()
        .children(rows)
}
