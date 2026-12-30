//! One appearance for each tab of a page or panel.

use gpui_kit::{
    base::ObservedElement, component::ActiveTheme as _, div, App, Div, FocusHandle,
    InteractiveElement as _, ParentElement as _, Role, Stateful, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _,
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
        .relative()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .text_size(match space {
            TabSpace::Standard => measure::BODY,
            TabSpace::Compact => measure::DETAIL,
        })
        .text_color(if current { colors.ink } else { colors.quiet })
        .focus_visible(move |style| style.border_color(ring))
        .child(label)
        .children(current.then(|| {
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(measure::DOUBLE_EDGE)
                .bg(colors.ink)
        }))
}
