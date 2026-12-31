//! The shared columns of a resource list, with its actions at the right.

use gpui_kit::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
    prelude::FluentBuilder as _, relative,
};

use crate::model::{format, look::Tone, text};

use super::{
    Description, Identity, OnSelect, Symbol, look::hsla, measure, menu::RowAction, palette,
};

pub struct Item {
    id: ElementId,
    description: Description,
    name: String,
    value: Option<(String, String)>,
    time: Option<u64>,
    badge: Option<&'static str>,
    open: Option<(OnSelect, Option<String>)>,
    actions: Vec<RowAction>,
    action_subject: Option<String>,
    below: Vec<AnyElement>,
}

impl Item {
    pub fn new(id: impl Into<ElementId>, symbol: Symbol, title: String, detail: String) -> Self {
        Self::described(
            id,
            Description {
                identity: Identity::Symbol(symbol),
                name: title,
                detail,
                state: None,
            },
        )
    }

    pub fn described(id: impl Into<ElementId>, description: Description) -> Self {
        let name = description.spoken();
        Self {
            id: id.into(),
            description,
            name,
            value: None,
            time: None,
            badge: None,
            open: None,
            actions: Vec::new(),
            action_subject: None,
            below: Vec::new(),
        }
    }

    pub fn named(mut self, name: String) -> Self {
        self.name = name;
        self
    }

    pub fn state(mut self, state: Option<(Tone, String)>) -> Self {
        self.description.state = state;
        self
    }

    pub fn value(mut self, value: String, source: String) -> Self {
        self.name.push_str(", ");
        self.name.push_str(&value);
        if !source.is_empty() {
            self.name.push_str(", ");
            self.name.push_str(&source);
        }
        self.value = Some((value, source));
        self
    }

    pub fn badge(mut self, label: &'static str) -> Self {
        self.name = format!("{}, {label}", self.name);
        self.badge = Some(label);
        self
    }

    pub(crate) fn at(mut self, time: u64) -> Self {
        self.time = Some(time);
        self.description.detail = format::moment(time);
        self.name = self.description.spoken();
        self
    }

    pub fn open(mut self, open: OnSelect) -> Self {
        self.open = Some((open, None));
        self
    }

    pub(crate) fn open_as(mut self, name: String, open: OnSelect) -> Self {
        self.open = Some((open, Some(name)));
        self
    }

    pub fn actions(mut self, actions: Vec<RowAction>) -> Self {
        self.actions = actions;
        self
    }

    pub(crate) fn action_subject(mut self, subject: String) -> Self {
        self.action_subject = Some(subject);
        self
    }

    pub fn below(mut self, below: Vec<AnyElement>) -> Self {
        self.below = below;
        self
    }

    fn render(self, index: usize, has_states: bool, has_actions: bool, cx: &App) -> AnyElement {
        let edge = hsla(palette(cx).edge);
        let picture = self.description.picture(cx);
        let menu_name = (!self.actions.is_empty()).then(|| {
            text::row_actions(
                self.action_subject
                    .as_deref()
                    .unwrap_or(&self.description.name),
            )
        });
        let detail = match self.time {
            Some(time) => super::time_label("row-time", time, format::now(), cx).into_any_element(),
            None => div()
                .id("row-detail")
                .test_support()
                .min_w_0()
                .truncate()
                .text_size(measure::DETAIL)
                .text_color(hsla(palette(cx).quiet))
                .child(self.description.detail)
                .into_any_element(),
        };
        let name = div()
            .id("row-name-column")
            .test_support()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(measure::LG)
            .children(
                picture.map(|icon| div().id("row-icon").test_support().flex_none().child(icon)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(measure::XS)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .min_w_0()
                            .gap(measure::SM)
                            .child(
                                div()
                                    .min_w_0()
                                    .child(super::card_title(self.description.name)),
                            )
                            .children(self.badge.map(|label| super::badge("row-badge", label, cx))),
                    )
                    .child(detail),
            );
        let body = div()
            .flex()
            .flex_1()
            .items_center()
            .min_w_0()
            .gap(measure::MD)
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
                        self.description
                            .state
                            .map(|(tone, state)| super::status("state", tone, state, cx).wraps()),
                    )
                    .children(self.value.map(|(value, source)| {
                        super::column("row-value", super::Gap::None)
                            .text_size(measure::BODY)
                            .items_end()
                            .child(div().child(value))
                            .children((!source.is_empty()).then(|| super::quiet(source, cx)))
                    })),
            );
        let content = match self.open {
            Some((open, name)) => super::pressable(
                self.id.clone(),
                name.unwrap_or_else(|| self.name.clone()),
                body,
                move |_, window, cx| {
                    open(window, cx);
                },
            )
            .into_any_element(),
            None => body.id(self.id.clone()).test_support().into_any_element(),
        };
        let menu = menu_name.map(|label| {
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
                    .left(-measure::SM)
                    .right(-measure::SM)
                    .rounded(measure::CARD_CORNER)
                    .group_hover("resource-row", move |style| style.bg(hover)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .min_h(measure::ROW)
                    .when(has_actions, |row| row.gap(measure::SM))
                    .py(measure::XS)
                    .child(content)
                    .child(
                        div()
                            .id("row-actions-column")
                            .test_support()
                            .flex_none()
                            .flex()
                            .justify_end()
                            .w(if has_actions {
                                measure::BAR_BUTTON
                            } else {
                                measure::NONE
                            })
                            .children(menu),
                    ),
            )
            .children(
                self.below
                    .into_iter()
                    .map(|detail| div().pb(measure::MD).child(detail)),
            )
            .into_any_element()
    }
}

pub fn items(id: &'static str, name: &'static str, rows: Vec<Item>, cx: &App) -> impl IntoElement {
    let has_states = rows
        .iter()
        .any(|row| row.description.state.is_some() || row.value.is_some());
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
pub(crate) fn leading_items(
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
        .gap(measure::SM)
        .child(items(id, name, rows, cx))
        .children(extra)
}
