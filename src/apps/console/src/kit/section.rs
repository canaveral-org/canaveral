//! Titles, sections, and details of a thing.

use super::{layout, measure};
use gpui_kit::{
    component::{label::Label, ActiveTheme as _, StyledExt as _},
    div, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

pub fn title(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("screen-title")
        .test_support()
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .text_size(measure::PAGE_TITLE)
        .font_semibold()
        .child(text)
}

/// Controls side by side, such as the buttons of a form.
pub(crate) fn row(
    id: impl Into<ElementId>,
    children: Vec<gpui_kit::AnyElement>,
) -> impl IntoElement {
    layout::line(id, layout::Gap::Small).children(children)
}

/// A titled part of a screen.
pub fn section(
    id: &'static str,
    title: &'static str,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    wide_section(id, title, content, cx).max_w(measure::PARAGRAPH)
}

/// A titled part of a screen or a card that uses its whole width.
pub fn wide_section(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    content: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let title = title.into();
    part(id, title.clone())
        .child(heading(title, cx))
        .child(content)
}

/// The same with what can be done to it, such as adding one more, in the line
/// of its title. It goes on below the title where there is no room.
pub(crate) fn section_with(
    id: &'static str,
    title: &'static str,
    action: impl IntoElement,
    content: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let head = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(measure::LG)
        .gap_y(measure::SM)
        .child(heading(title, cx))
        .child(action);
    part(id, title.into()).child(head).child(content)
}

fn part(id: impl Into<ElementId>, title: SharedString) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(title)
        .flex()
        .flex_col()
        .gap(measure::MD)
}

fn heading(title: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    Label::new(title)
        .id("title")
        .text_size(measure::HEADING)
        .font_semibold()
        .text_color(cx.theme().muted_foreground)
}

/// The work, with its details at the right of it when there are any.
pub fn fields(id: &'static str, pairs: Vec<(&'static str, String)>, cx: &App) -> impl IntoElement {
    table(id, pairs, cx)
}

/// Details with the same value column on each line.
pub fn table(id: &'static str, pairs: Vec<(&'static str, String)>, cx: &App) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = pairs
        .into_iter()
        .enumerate()
        .map(move |(index, (name, value))| {
            div()
                .id(index)
                .role(Role::Row)
                .flex()
                .items_start()
                .gap(measure::LG)
                .child(
                    Label::new(name)
                        .id("name")
                        .w(measure::FIELD_NAME)
                        .flex_none()
                        .text_size(measure::DETAIL)
                        .text_color(quiet),
                )
                .child(
                    Label::new(value)
                        .id("value")
                        .min_w_0()
                        .text_size(measure::BODY),
                )
        });
    layout::column(id, layout::Gap::Small)
        .role(Role::Table)
        .children(rows)
}

/// Controls that belong together, such as boxes to tick, under a visible
/// name that is also their name for a screen reader.
pub fn group(
    id: &'static str,
    name: &'static str,
    children: Vec<gpui_kit::AnyElement>,
    cx: &App,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap(measure::SM)
        .child(heading(name, cx))
        .children(children)
}
