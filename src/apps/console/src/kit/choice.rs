//! A visible choice or check in a form.

use super::measure;
use super::quiet;
use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
    component::{
        ActiveTheme as _, Disableable as _,
        checkbox::Checkbox,
        label::Label,
        radio::{Radio, RadioGroup},
    },
    div,
};

/// More options than this stand side by side.
const MANY_OPTIONS: usize = 8;

/// One of a few choices, such as a role, with a visible name that is also
/// its name for a screen reader. Each option is an id and its words. The
/// choices are one Tab stop: the arrow keys move between them and choose,
/// and Space chooses the one with the focus. Many short ones stand side by
/// side, so that they do not push the rest of a form away.
pub fn choice(
    id: impl Into<ElementId>,
    name: &'static str,
    options: Vec<(String, String)>,
    selected: Option<usize>,
    on_change: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let group = if options.len() > MANY_OPTIONS {
        RadioGroup::horizontal("options")
    } else {
        RadioGroup::vertical("options")
    };
    let group = group
        .selected_index(selected)
        .on_click(move |index, window, cx| on_change(*index, window, cx))
        .children(
            options
                .into_iter()
                .map(|(id, label)| Radio::new(SharedString::from(id)).label(label)),
        );
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(name)
        .flex()
        .flex_col()
        .gap(measure::XS)
        .max_w(measure::EDIT_CONTENT)
        .child(
            Label::new(name)
                .id("label")
                .text_size(measure::BODY)
                .text_color(cx.theme().muted_foreground),
        )
        .child(group)
}

/// A box to tick, with its words as its name.
pub(crate) fn check(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div().flex().child(
        Checkbox::new(id)
            .label(label.into())
            // Its words wrap where they do not fit on one line.
            .min_w_0()
            .checked(checked)
            .on_click(move |checked, window, cx| on_change(*checked, window, cx)),
    )
}

pub fn choice_check(
    id: impl Into<ElementId>,
    label: String,
    checked: bool,
    unavailable: Option<&'static str>,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let name = unavailable.map_or_else(|| label.clone(), |reason| format!("{label}. {reason}"));
    div()
        .flex()
        .flex_col()
        .gap(measure::XS)
        .child(
            Checkbox::new(id)
                .label(label)
                .accessibility_label(name)
                .min_w_0()
                .checked(checked)
                .disabled(unavailable.is_some())
                .on_click(on_change),
        )
        .children(unavailable.map(|reason| quiet(reason, cx)))
}
