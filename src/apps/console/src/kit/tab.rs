//! One appearance for each tab of a page or panel.

use gpui_kit::{
    base::ObservedElement, component::ActiveTheme as _, div, point, App, BoxShadow, Div,
    FocusHandle, InteractiveElement as _, ParentElement as _, Role, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

use super::{colors, measure};

#[derive(Clone, Copy)]
pub enum TabSpace {
    Standard,
    Compact,
}

pub(super) fn tab(
    label: &'static str,
    current: bool,
    focus: &FocusHandle,
    space: TabSpace,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colors = colors(cx);
    let ring = cx.theme().ring;
    div()
        .id(label)
        .test_support()
        .role(Role::Tab)
        .aria_label(label)
        .aria_selected(current)
        .track_focus(focus)
        .flex_none()
        .cursor_pointer()
        .py(match space {
            TabSpace::Standard => measure::XS,
            TabSpace::Compact => measure::EDGE_INSET,
        })
        .border_b_2()
        .border_color(if current {
            colors.ink
        } else {
            gpui_kit::transparent_black()
        })
        .text_size(measure::BODY)
        .text_color(if current { colors.ink } else { colors.quiet })
        .focus_visible(move |style| {
            style.shadow(vec![BoxShadow {
                color: ring,
                offset: point(measure::ORIGIN, measure::ORIGIN),
                blur_radius: measure::ORIGIN,
                spread_radius: measure::EDGE,
                inset: false,
            }])
        })
        .child(label)
}
