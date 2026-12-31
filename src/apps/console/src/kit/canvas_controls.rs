//! Controls and floating surfaces laid over a drawing.

use gpui_kit::{
    AnyElement, App, Bounds, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    assets::IconName,
    base::StyledExt as _,
    component::{Disableable as _, Sizable as _},
    div,
    prelude::FluentBuilder as _,
};

use super::{ButtonKind, OnSelect, card, look::hsla, measure, palette};

pub fn over_panel(changes: Option<AnyElement>) -> Option<impl IntoElement> {
    changes.map(|changes| {
        div()
            .flex()
            .flex_none()
            .justify_center()
            .p(measure::LG)
            .child(changes)
    })
}

fn actions_room(window: &Window, beside_panel: bool, cx: &App) -> f32 {
    let panel = if beside_panel {
        measure::PANEL
    } else {
        measure::NONE
    };
    let pixels = |size: gpui_kit::Rems| size.to_pixels(window.rem_size());
    let occupied = pixels(measure::BAR) + pixels(panel) + measure::WINDOW_MARGIN;
    super::in_points(window.viewport_size().width - occupied, cx)
}

pub struct Actions {
    pub views: &'static str,
    pub canvas: &'static str,
    pub list: &'static str,
    pub new: &'static str,
    pub new_name: &'static str,
    pub enabled: bool,
    pub primary: bool,
    pub show_list: OnSelect,
    pub add: OnSelect,
}

impl Actions {
    fn render(self, icons: bool, cx: &App) -> impl IntoElement {
        let show = self.show_list;
        let add = self.add;
        let view = |label: &'static str, icon, chosen| {
            super::button::view_choice(label, chosen)
                .small()
                .h_full()
                .text_size(measure::DETAIL)
                .when(icons, |button| {
                    button.w(measure::BAR_BUTTON).icon(icon).tooltip(label)
                })
                .when(!icons, |button| button.label(label))
        };
        let new = if self.primary {
            ButtonKind::Main
        } else {
            ButtonKind::Usual
        };
        let switch = card::surface(cx)
            .id("views")
            .test_support()
            .occlude()
            .role(Role::Group)
            .aria_label(self.views)
            .h(measure::BAR_BUTTON)
            .flex()
            .gap(measure::XS)
            .child(view(self.canvas, IconName::Network, true))
            .child(
                view(self.list, IconName::List, false)
                    .on_click(move |_, window, cx| show(window, cx)),
            );
        div()
            .flex()
            .items_center()
            .gap(measure::SM)
            .child(switch)
            .child(
                super::button::button_kind("add-service", new)
                    .small()
                    .h(measure::BAR_BUTTON)
                    .text_size(measure::DETAIL)
                    .when(!self.primary, |button| button.bg(hsla(palette(cx).raised)))
                    .when(icons, |button| {
                        button
                            .w(measure::BAR_BUTTON)
                            .icon(IconName::Plus)
                            .tooltip(self.new_name)
                    })
                    .when(!icons, |button| button.label(self.new))
                    .accessibility_label(self.new_name)
                    .disabled(!self.enabled)
                    .on_click(move |_, window, cx| add(window, cx)),
            )
    }
}

pub fn focus_outline(cx: &App) -> impl IntoElement {
    div()
        .id("canvas-focus")
        .test_support()
        .absolute()
        .inset(measure::WINDOW_MARGIN / 4.)
        .rounded(measure::FRAME_CORNER)
        .border_1()
        .border_color(hsla(palette(cx).focus))
}

/// A command in a small group of icon controls.
pub struct Tool {
    pub id: &'static str,
    pub name: &'static str,
    pub icon: IconName,
    pub on_press: OnSelect,
}

impl Tool {
    fn render(self, compact: bool) -> impl IntoElement {
        let on_press = self.on_press;
        super::button::button_kind(self.id, ButtonKind::Quiet)
            .small()
            .icon(self.icon)
            .tooltip(self.name)
            .w_full()
            .h(if compact {
                measure::CANVAS_TOOL_COMPACT
            } else {
                measure::BAR_BUTTON
            })
            .on_click(move |_, window, cx| on_press(window, cx))
    }
}

/// The viewport keeps its whole area. Controls take up space only where drawn.
pub fn viewport(
    work: impl IntoElement,
    actions: Actions,
    changes: Option<AnyElement>,
    tools: Vec<Vec<Tool>>,
    measured_controls: impl Fn(Bounds<Pixels>, Bounds<Pixels>, &mut App) + 'static,
    (beside_panel, window): (bool, &Window),
    cx: &App,
) -> impl IntoElement {
    let compact = changes.is_some() && super::is_low(window, cx);
    let groups = tools.into_iter().map(|group| {
        card::surface(cx)
            .w(measure::BAR_BUTTON)
            .flex()
            .flex_col()
            .children(group.into_iter().map(|tool| tool.render(compact)))
    });
    let tools = div()
        .id("canvas-tools")
        .test_support()
        .occlude()
        .absolute()
        .left(measure::LG)
        .bottom(measure::LG)
        .flex()
        .flex_col()
        .gap(measure::SM)
        .children(groups);
    let room = actions_room(window, beside_panel, cx);
    let icons = room
        < if changes.is_some() {
            measure::CANVAS_ACTION_LABEL_WITH_BAR_MIN
        } else {
            measure::CANVAS_ACTION_LABEL_MIN
        };
    let below = changes.is_some() && room < measure::CANVAS_ACTION_BESIDE_BAR_MIN;
    let beside = changes.is_some() && !below;
    let actions = div()
        .id("canvas-actions")
        .test_support()
        .occlude()
        .when(beside, |actions| {
            actions.absolute().top_0().right(measure::LG)
        })
        .when(!beside, |actions| actions.mr(measure::LG))
        .child(actions.render(icons, cx));
    let reserved = if !beside {
        measure::LG
    } else if icons {
        measure::CANVAS_ACTION_ICON_SPACE
    } else {
        measure::CANVAS_ACTION_LABEL_SPACE
    };
    let changes = changes.map(|changes| {
        div()
            .w_full()
            .px(reserved)
            .flex()
            .justify_center()
            .child(changes)
    });
    let top = div()
        .absolute()
        .top(measure::LG)
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_end()
        .gap(measure::SM)
        .children(changes)
        .child(actions);
    div()
        .relative()
        .size_full()
        .child(work)
        .child(top)
        .child(tools)
        .on_children_prepainted(move |children, _, cx| {
            if let [_, top, tools] = children.as_slice() {
                measured_controls(*top, *tools, cx);
            }
        })
}

/// The main changes action and the way to review it.
pub fn changes(
    title: SharedString,
    (details, review, deploy): (&'static str, &'static str, &'static str),
    (ready, grow): (bool, bool),
    on_details: OnSelect,
    on_deploy: OnSelect,
    cx: &App,
) -> impl IntoElement {
    card::surface(cx)
        .id("canvas-changes")
        .test_support()
        .occlude()
        .role(Role::Group)
        .aria_label(title.clone())
        .shadow_md()
        .when(!grow, |bar| bar.w(measure::CANVAS_CHANGE_BAR))
        .max_w_full()
        .min_h(measure::CONTROL_LARGE)
        .py(measure::XS)
        .pl(measure::canvas_change_inset(super::text_size::scale(cx)))
        .pr(measure::DENSE_INSET)
        .gap(measure::SM)
        .flex()
        .when(super::text_size::percent(cx) > 100, |bar| bar.flex_wrap())
        .items_center()
        .child(
            div()
                .flex()
                .flex_shrink_1()
                .when(!grow, |title| title.flex_1())
                .min_w_0()
                .items_start()
                .gap(measure::XS)
                .text_size(measure::BODY)
                .font_semibold()
                .child(
                    gpui_kit::svg()
                        .path("icons/pencil.svg")
                        .id("canvas-change-icon")
                        .test_support()
                        .size(measure::ICON)
                        .mt(measure::CANVAS_CHANGE_ICON_INSET)
                        .flex_none()
                        .text_color(hsla(palette(cx).change)),
                )
                .child(
                    div()
                        .id("canvas-changes-title")
                        .test_support()
                        .min_w_0()
                        .flex_shrink_1()
                        .line_height(measure::CANVAS_CHANGE_LINE)
                        .whitespace_normal()
                        .when(super::text_size::percent(cx) == 100, |title| {
                            title.line_clamp(measure::CANVAS_CHANGE_LINES)
                        })
                        .child(title),
                ),
        )
        .child(
            super::button::button_kind("review", ButtonKind::Usual)
                .small()
                .h(measure::CANVAS_CHANGE_BUTTON)
                .text_size(measure::DETAIL)
                .bg(gpui_kit::transparent_black())
                .border_color(card::edge(cx))
                .label(details)
                .accessibility_label(review)
                .on_click(move |_, window, cx| on_details(window, cx)),
        )
        .child(
            super::button::button_kind("canvas-deploy", ButtonKind::Main)
                .small()
                .h(measure::CANVAS_CHANGE_BUTTON)
                .text_size(measure::DETAIL)
                .font_semibold()
                .label(deploy)
                .disabled(!ready)
                .on_click(move |_, window, cx| on_deploy(window, cx)),
        )
}
