//! Controls and floating surfaces laid over a drawing.

use gpui_kit::{
    assets::IconName,
    base::StyledExt as _,
    component::{
        button::{Button, ButtonVariants as _},
        Disableable as _, Sizable as _,
    },
    div,
    prelude::FluentBuilder as _,
    px, AnyElement, App, Bounds, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::{card, look::hsla, measure, palette, ButtonKind, OnSelect};

pub(crate) fn over_panel(changes: Option<AnyElement>) -> Option<impl IntoElement> {
    changes.map(|changes| {
        div()
            .flex()
            .flex_none()
            .justify_center()
            .p(measure::LG)
            .child(changes)
    })
}

pub(crate) fn map_height(window: &Window) -> f32 {
    if window.viewport_size().height >= px(measure::CANVAS_GRID * 20.) {
        measure::CANVAS_MAP_HEIGHT
    } else {
        0.
    }
}

pub(crate) fn actions_below_bar(window: &Window, beside_panel: bool, cx: &App) -> bool {
    let panel = if beside_panel {
        measure::PANEL
    } else {
        measure::NONE
    };
    let pixels = |size: gpui_kit::Rems| size.to_pixels(window.rem_size());
    let occupied = pixels(measure::BAR) + pixels(panel) + measure::WINDOW_MARGIN;
    super::in_points(window.viewport_size().width - occupied, cx) < 720.
}

/// A command in a small group of icon controls.
pub(crate) struct Tool {
    pub id: &'static str,
    pub name: &'static str,
    pub icon: IconName,
    pub on_press: OnSelect,
}

impl Tool {
    fn render(self) -> impl IntoElement {
        let on_press = self.on_press;
        Button::new(self.id)
            .ghost()
            .small()
            .icon(self.icon)
            .tooltip(self.name)
            .w(px(2. * measure::CANVAS_GRID))
            .h(px(2. * measure::CANVAS_GRID))
            .on_click(move |_, window, cx| on_press(window, cx))
    }
}

/// The viewport keeps its whole area. Controls take up space only where drawn.
pub(crate) fn viewport(
    work: impl IntoElement,
    (actions, below): (AnyElement, bool),
    changes: Option<AnyElement>,
    (tools, map_height): (Vec<Vec<Tool>>, f32),
    measured_changes: impl Fn(Bounds<Pixels>, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let groups = tools.into_iter().map(|group| {
        card::surface(cx)
            .flex()
            .flex_col()
            .children(group.into_iter().map(Tool::render))
    });
    let tools = div()
        .id("canvas-tools")
        .test_support()
        .occlude()
        .absolute()
        .left(px(measure::CANVAS_GRID))
        .bottom(px(measure::CANVAS_GRID
            + map_height
            + if map_height > 0. { 8. } else { 0. }))
        .flex()
        .flex_col()
        .gap(measure::SM)
        .children(groups);
    let actions = div()
        .id("canvas-actions")
        .test_support()
        .occlude()
        .absolute()
        .when(below, |actions| actions.bottom(px(measure::CANVAS_GRID)))
        .when(!below, |actions| actions.top_0())
        .right(px(measure::CANVAS_GRID))
        .child(actions);
    let changes = changes.map(|changes| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .on_children_prepainted(move |children, _, cx| {
                if let Some(bounds) = children.first() {
                    measured_changes(*bounds, cx);
                }
            })
            .child(changes)
    });
    div()
        .relative()
        .size_full()
        .child(work)
        .children(changes)
        .child(actions)
        .child(tools)
}

/// The main changes action and the way to review it.
pub(crate) fn changes(
    title: SharedString,
    (details, review, deploy): (&'static str, &'static str, &'static str),
    ready: bool,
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
        .w(measure::CANVAS_CHANGE_BAR)
        .max_w_full()
        .min_h(measure::CONTROL_LARGE)
        .px(measure::SM)
        .gap(measure::SM)
        .flex()
        .flex_wrap()
        .items_center()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(measure::XS)
                .font_semibold()
                .child(
                    gpui_kit::svg()
                        .path("icons/pencil.svg")
                        .size(measure::ICON)
                        .text_color(hsla(palette(cx).change)),
                )
                .child(div().truncate().child(title)),
        )
        .child(super::button::action_sized(
            "review",
            details,
            Some(review.into()),
            true,
            true,
            move |_, window, cx| on_details(window, cx),
        ))
        .child(
            super::button::button_kind("canvas-deploy", ButtonKind::Main)
                .small()
                .label(deploy)
                .disabled(!ready)
                .on_click(move |_, window, cx| on_deploy(window, cx)),
        )
}
