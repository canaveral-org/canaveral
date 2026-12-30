//! Titles, sections, and details of a thing.

use super::{layout, measure, text_size};
use gpui_kit::{
    component::{label::Label, ActiveTheme as _, StyledExt as _},
    div,
    prelude::FluentBuilder as _,
    AnyElement, App, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _,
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
pub fn row(id: impl Into<ElementId>, children: Vec<gpui_kit::AnyElement>) -> impl IntoElement {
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
pub fn section_with(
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
pub fn beside(work: impl IntoElement, details: Option<AnyElement>, _: &App) -> impl IntoElement {
    layout::split(work, details)
}

/// Names and their values, one pair to a row.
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

/// A list of rows, each with a main text and a quieter one beside it.
pub fn list(
    id: &'static str,
    name: &'static str,
    rows: Vec<(String, &'static str)>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let rows = rows
        .into_iter()
        .enumerate()
        .map(move |(index, (main, beside))| {
            div()
                .id(index)
                .role(Role::ListItem)
                .aria_label(SharedString::from(format!("{main}, {beside}")))
                .flex()
                .justify_between()
                .gap(measure::LG)
                .py(measure::SM)
                .child(Label::new(main).id("main").min_w_0())
                .child(
                    Label::new(beside)
                        .id("beside")
                        .flex_none()
                        .text_color(quiet),
                )
        });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .children(rows)
}

/// A row of [`rows`].
pub struct ListRow {
    pub main: String,
    pub beside: String,
    /// What a screen reader reads for the row.
    pub name: String,
    /// The row in use has a tone and a dot, as in the navigation.
    pub current: bool,
    /// Buttons at the end of the row.
    pub actions: Vec<gpui_kit::AnyElement>,
}

/// A list of rows, each with a main text, a quieter one below it and buttons.
pub fn rows(
    id: &'static str,
    name: &'static str,
    rows: Vec<ListRow>,
    cx: &App,
) -> impl IntoElement {
    let quiet = cx.theme().muted_foreground;
    let tone = cx.theme().sidebar_accent;
    let dot = cx.theme().sidebar_accent_foreground;
    let large = text_size::percent(cx) > 100;
    let rows = rows.into_iter().enumerate().map(move |(index, row)| {
        div()
            .id(index)
            .role(Role::ListItem)
            .aria_label(SharedString::from(row.name))
            .flex()
            .items_center()
            .justify_between()
            .gap(measure::LG)
            .px(measure::SM)
            .py(measure::SM)
            .rounded_md()
            .when(row.current, |this| this.bg(tone))
            // Larger text puts the buttons below what they are for.
            .when(large, |this| this.flex_wrap())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(measure::SM)
                    .min_w_0()
                    .when(row.current, |this| {
                        this.child(div().flex_none().size_1p5().rounded_full().bg(dot))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(Label::new(row.main).id("main"))
                            .child(
                                Label::new(row.beside)
                                    .id("beside")
                                    .text_sm()
                                    .text_color(quiet),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .max_w_full()
                    .when(large, |this| this.flex_wrap())
                    .gap(measure::SM)
                    .children(row.actions),
            )
    });
    div()
        .id(id)
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap(measure::XS)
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
