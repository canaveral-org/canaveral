//! The shared columns of a resource list, with its actions at the right.

use gpui_kit::{
    div, prelude::FluentBuilder as _, relative, AnyElement, App, ElementId,
    InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

use crate::model::{look::Tone, text};

use super::{look::hsla, menu::RowAction, palette, points, OnSelect, Symbol};

pub struct Item {
    id: ElementId,
    symbol: Symbol,
    title: String,
    detail: String,
    name: String,
    state: Option<(Tone, String)>,
    open: Option<OnSelect>,
    actions: Vec<RowAction>,
    below: Vec<AnyElement>,
}

impl Item {
    pub fn new(id: impl Into<ElementId>, symbol: Symbol, title: String, detail: String) -> Self {
        let name = if detail.is_empty() {
            title.clone()
        } else {
            format!("{title}, {detail}")
        };
        Self {
            id: id.into(),
            symbol,
            title,
            detail,
            name,
            state: None,
            open: None,
            actions: Vec::new(),
            below: Vec::new(),
        }
    }

    pub fn named(mut self, name: String) -> Self {
        self.name = name;
        self
    }

    pub fn state(mut self, state: Option<(Tone, String)>) -> Self {
        self.state = state;
        self
    }

    pub fn open(mut self, open: OnSelect) -> Self {
        self.open = Some(open);
        self
    }

    pub fn actions(mut self, actions: Vec<RowAction>) -> Self {
        self.actions = actions;
        self
    }

    pub fn below(mut self, below: Vec<AnyElement>) -> Self {
        self.below = below;
        self
    }

    fn render(self, index: usize, has_states: bool, has_actions: bool, cx: &App) -> AnyElement {
        let edge = hsla(palette(cx).edge);
        let name = div()
            .id("row-name-column")
            .test_support()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_4()
            .child(
                div()
                    .id("row-icon")
                    .test_support()
                    .flex_none()
                    .child(super::symbol_tile(self.symbol, cx)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(super::card_title(self.title.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(points(12.5))
                            .text_color(hsla(palette(cx).quiet))
                            .child(self.detail),
                    ),
            );
        let body = div()
            .flex()
            .flex_1()
            .items_center()
            .min_w_0()
            .gap_3()
            .child(name)
            .child(
                div()
                    .id("row-state-column")
                    .test_support()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .w(if has_states {
                        relative(0.35)
                    } else {
                        relative(0.)
                    })
                    .min_w_0()
                    .children(
                        self.state
                            .map(|(tone, state)| super::status("state", tone, state, cx).wraps()),
                    ),
            );
        let content = match self.open {
            Some(open) => super::pressable(
                self.id.clone(),
                self.name.clone(),
                body,
                move |_, window, cx| {
                    open(window, cx);
                },
            )
            .into_any_element(),
            None => body.id(self.id.clone()).test_support().into_any_element(),
        };
        let menu = (!self.actions.is_empty()).then(|| {
            let label = text::row_actions(&self.name);
            super::menu::row_actions(
                ElementId::Name(format!("actions-{}", self.id).into()),
                label,
                self.actions,
            )
        });
        let hover = hsla(palette(cx).hover);
        div()
            .id(index)
            .role(Role::ListItem)
            .aria_label(self.name)
            .flex()
            .flex_col()
            .relative()
            .group("resource-row")
            .border_b_1()
            .border_color(edge)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(points(-8.))
                    .right(points(-8.))
                    .rounded_lg()
                    .group_hover("resource-row", move |style| style.bg(hover)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .min_h(points(56.))
                    .when(has_actions, |row| row.gap_2())
                    .py_2()
                    .child(content)
                    .child(
                        div()
                            .id("row-actions-column")
                            .test_support()
                            .flex_none()
                            .flex()
                            .justify_end()
                            .w(points(if has_actions { 32. } else { 0. }))
                            .children(menu),
                    ),
            )
            .children(
                self.below
                    .into_iter()
                    .map(|detail| div().pb_3().child(detail)),
            )
            .into_any_element()
    }
}

pub fn items(id: &'static str, name: &'static str, rows: Vec<Item>, cx: &App) -> impl IntoElement {
    let has_states = rows.iter().any(|row| row.state.is_some());
    let has_actions = rows.iter().any(|row| !row.actions.is_empty());
    let rows = rows
        .into_iter()
        .enumerate()
        .map(|(index, item)| item.render(index, has_states, has_actions, cx));
    div()
        .id(id)
        .test_support()
        .role(Role::List)
        .aria_label(name)
        .flex()
        .flex_col()
        .w_full()
        .border_t_1()
        .border_color(hsla(palette(cx).edge))
        .children(rows)
}

/// Lead with the most important items and let the rest expand in place.
pub fn leading_items(
    id: &'static str,
    name: &'static str,
    more_label: &'static str,
    mut rows: Vec<Item>,
    first: usize,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) -> impl IntoElement {
    let remaining = rows.split_off(first.min(rows.len()));
    let extra = (!remaining.is_empty()).then(|| {
        let more = items("remaining", name, remaining, cx);
        super::disclosure("more-items", more_label, more, window, cx)
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(items(id, name, rows, cx))
        .children(extra)
}
