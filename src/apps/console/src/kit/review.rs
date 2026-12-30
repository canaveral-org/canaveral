//! Groups, rows and actions for reviewing changes in a dialog.

use gpui_kit::{
    component::{Disableable as _, Sizable as _, StyledExt as _},
    div,
    prelude::FluentBuilder as _,
    AnyElement, App, ClickEvent, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
};

use super::{
    button::{button_kind, ButtonKind},
    card, column, line, measure, paragraphs, quiet_line, row, Gap, Symbol,
};

/// One resource and the changes that concern it.
pub(crate) fn group(
    index: usize,
    name: String,
    symbol: Symbol,
    notes: Vec<String>,
    rows: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let heading = line("review-group-heading", Gap::Small)
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(name.clone())
        .text_size(measure::HEADING)
        .font_semibold()
        .child(symbol.icon().size(measure::ICON).flex_none())
        .child(name.clone());
    column(("review-group", index), Gap::Small)
        .role(Role::Group)
        .aria_label(name)
        .child(heading)
        .children(
            notes
                .into_iter()
                .enumerate()
                .map(|(index, note)| quiet_line(("review-group-note", index), note, cx)),
        )
        .child(column("review-rows", Gap::None).children(rows))
}

/// One change with room for its sentence and right-aligned actions.
pub(crate) fn change(
    index: usize,
    texts: Vec<String>,
    path: Option<&str>,
    actions: Vec<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    let sentence = if let Some((path, first)) = path.zip(texts.first()) {
        let unbroken = path.replace('/', "/\u{2060}");
        div()
            .flex()
            .flex_col()
            .gap(measure::XS)
            .child(
                div()
                    .id("review-path")
                    .role(Role::Label)
                    .aria_label(first.clone())
                    .child(first.replacen(path, &unbroken, 1)),
            )
            .children((texts.len() > 1).then(|| paragraphs("changes", texts[1..].to_vec(), cx)))
            .into_any_element()
    } else {
        paragraphs("changes", texts, cx).into_any_element()
    };
    line(("review-row", index), Gap::Small)
        .test_support()
        .justify_between()
        .py(measure::XS)
        .when(index > 0, |row| {
            row.border_t_1().border_color(card::edge(cx))
        })
        .child(
            div()
                .id("review-sentence")
                .test_support()
                .min_w_0()
                .max_w_full()
                .flex_grow_1()
                .flex_basis(measure::REVIEW_SENTENCE)
                .child(sentence),
        )
        .when(!actions.is_empty(), |row| {
            row.child(
                line("review-row-actions", Gap::Small)
                    .ml_auto()
                    .flex_none()
                    .max_w_full()
                    .justify_end()
                    .children(actions),
            )
        })
}

pub(crate) fn quiet_button(
    id: impl Into<ElementId>,
    label: &'static str,
    name: Option<String>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    button_kind(id, ButtonKind::Quiet)
        .small()
        .label(label)
        .when_some(name, |button, name| button.accessibility_label(name))
        .disabled(!enabled)
        .on_click(on_click)
}

/// Two decisions together, with the action for all changes at the far edge.
pub(crate) fn actions(
    deploy: AnyElement,
    later: AnyElement,
    take_all: AnyElement,
    cx: &App,
) -> impl IntoElement {
    line("review-footer", Gap::Small)
        .test_support()
        .justify_between()
        .border_t_1()
        .border_color(card::edge(cx))
        .pt(measure::MD)
        .child(row("review-decision", vec![deploy, later]))
        .child(div().ml_auto().flex_none().child(take_all))
}
